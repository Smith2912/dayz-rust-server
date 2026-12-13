//! Bounded owned handshake records and distinct pending/established maps.
//! Association values are explicit inputs, never casts of a Rust SessionId.

use crate::{AdmitError, CreateError, SessionId, SessionRegistry, peer_index::FixedPeerIndex};
use dayz_transport::{
    handshake_record::{
        EstablishedAssociation, HandlerOutput, HandshakePeer, HandshakeRecord, PendingSelector,
    },
    state_one::{StateOneBackend, StateOneError, process_state_one},
    state_two::{StateTwoBackend, StateTwoError, process_state_two},
};
use std::net::SocketAddr;

pub mod admission_gate;
pub mod ack;
pub mod miss_admission;
pub mod post_ccca_wire;
mod start;
pub use start::{NewStateOne, StartStateOneError, StartedStateOne};
mod receive;
pub use receive::{OwnedReceiveOutcome, OwnerReceiveError};
mod start_two;
pub use start_two::{NewStateTwo, StartStateTwoError, StartedStateTwo};
mod control;
pub use control::{ControlUpdate, ControlUpdateError};

#[cfg(any(windows, target_os = "linux"))]
pub mod server_input_windows;
#[cfg(any(windows, target_os = "linux", test))]
mod steam_listing;
#[cfg(any(windows, target_os = "linux"))]
pub mod steam_auth_windows;
#[cfg(any(windows, target_os = "linux"))]
pub mod input_driver_windows;
#[cfg(any(windows, target_os = "linux"))]
pub mod manager_windows;
#[cfg(any(windows, target_os = "linux"))]
pub mod service_windows;

#[cfg(any(windows, target_os = "linux"))]
pub mod materializing_service_windows;

#[cfg(any(windows, target_os = "linux"))]
pub mod matched_service_windows;

#[cfg(any(windows, target_os = "linux"))]
mod dispatch_windows;
#[cfg(any(windows, target_os = "linux"))]
pub use dispatch_windows::{
    HandshakeInputRequest, InputContinuation, InputError, InputOutcome, PendingAdmission,
    PendingDispatchError, PendingDispatchOutcome, WindowsHandshakeCrypto,
};

#[cfg(any(windows, target_os = "linux"))]
mod windows;
#[cfg(any(windows, target_os = "linux"))]
pub use windows::MigrationCryptoError;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HandshakeCreateError {
    Registry(CreateError),
    InvalidEstablishedCapacity,
    AllocationFailed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HandshakeAdmissionKind {
    DuplicateSocket { existing: SessionId },
    DuplicatePeer { existing: SessionId },
    PendingSelectorInUse,
    Full,
}

/// A rejected admission returns the caller's full record and any owned key.
#[derive(Debug)]
pub struct HandshakeAdmissionError<K> {
    pub kind: HandshakeAdmissionKind,
    pub record: HandshakeRecord<K>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BindingError {
    Full,
    DuplicatePeer,
    AssociationInUse,
    CustodyConflict,
}

#[derive(Debug, PartialEq, Eq)]
pub enum OwnerStateError<E> {
    UnknownSession,
    MissingKey,
    Processing(E),
}

struct Entry<K> {
    peer: HandshakePeer,
    pending: PendingSelector,
    record: HandshakeRecord<K>,
    #[cfg(any(windows, target_os = "linux"))]
    join_challenge: Option<(std::num::NonZeroU32, std::time::Instant)>,
    #[cfg(any(windows, target_os = "linux"))]
    last_accepted_join_challenge: Option<(std::num::NonZeroU32, u32)>,
    #[cfg(any(windows, target_os = "linux"))]
    pending_player: Option<manager_windows::PendingPlayer>,
    // Explicit independent Rust initialization; native C+80 provenance unknown.
    control_word: u64,
}

#[derive(Clone, Copy)]
struct Binding<S> {
    peer: HandshakePeer,
    selector: S,
    id: SessionId,
}

struct Bindings {
    pending: Vec<Binding<PendingSelector>>,
    pending_index: FixedPeerIndex,
    established: Vec<Binding<EstablishedAssociation>>,
    established_index: FixedPeerIndex,
    established_limit: usize,
}

#[derive(Clone, Copy)]
struct Selection {
    peer: HandshakePeer,
    pending: PendingSelector,
    id: SessionId,
}

impl Bindings {
    #[inline]
    fn find_pending_index(&self, peer: HandshakePeer) -> Option<usize> {
        if self.pending_index.len() == self.pending.len() {
            return self.pending_index.get(peer, |i| self.pending[i].peer);
        }
        self.pending
            .iter()
            .position(|row| row.peer.same_identity(peer))
    }

    #[inline]
    fn find_pending(&self, peer: HandshakePeer) -> Option<Binding<PendingSelector>> {
        self.find_pending_index(peer).map(|i| self.pending[i])
    }

    #[inline]
    fn find_established_index(&self, peer: HandshakePeer) -> Option<usize> {
        if self.established_index.len() == self.established.len() {
            return self
                .established_index
                .get(peer, |i| self.established[i].peer);
        }
        self.established
            .iter()
            .position(|row| row.peer.same_identity(peer))
    }

    #[inline]
    fn find_established(&self, peer: HandshakePeer) -> Option<Binding<EstablishedAssociation>> {
        self.find_established_index(peer)
            .map(|i| self.established[i])
    }

    #[cfg(test)]
    fn rebuild_established_index(&mut self) {
        let established = &self.established;
        self.established_index
            .rebuild(established.len(), |i| established[i].peer);
    }

    fn push_pending(&mut self, binding: Binding<PendingSelector>) {
        if self.pending_index.len() != self.pending.len() {
            let pending = &self.pending;
            self.pending_index
                .rebuild(pending.len(), |i| pending[i].peer);
        }
        let idx = self.pending.len();
        self.pending.push(binding);
        self.pending_index.insert(binding.peer, idx);
    }

    fn associate(
        &mut self,
        selection: Selection,
        association: EstablishedAssociation,
    ) -> Result<(), BindingError> {
        if self.find_established(selection.peer).is_some() {
            return Err(BindingError::DuplicatePeer);
        }
        if self
            .established
            .iter()
            .any(|row| row.selector == association)
        {
            return Err(BindingError::AssociationInUse);
        }
        if self.established.len() >= self.established_limit {
            return Err(BindingError::Full);
        }
        if self.established_index.len() != self.established.len() {
            let established = &self.established;
            self.established_index
                .rebuild(established.len(), |i| established[i].peer);
        }
        let idx = self.established.len();
        self.established.push(Binding {
            peer: selection.peer,
            selector: association,
            id: selection.id,
        });
        self.established_index.insert(selection.peer, idx);
        Ok(())
    }

    fn remove_pending(&mut self, selection: Selection) -> Result<bool, BindingError> {
        let Some(index) = self.find_pending_index(selection.peer) else {
            return Ok(false);
        };
        let row = self.pending[index];
        if row.selector != selection.pending || row.id != selection.id {
            return Err(BindingError::CustodyConflict);
        }
        let synced = self.pending_index.len() == self.pending.len();
        if synced {
            let pending = &self.pending;
            self.pending_index
                .remove_entry(row.peer, index, |i| pending[i].peer);
            let last = self.pending.len() - 1;
            self.pending.swap_remove(index);
            if index != last {
                let moved = self.pending[index].peer;
                self.pending_index.update_index(moved, last, index);
            }
        } else {
            self.pending.swap_remove(index);
            let pending = &self.pending;
            self.pending_index
                .rebuild(pending.len(), |i| pending[i].peer);
        }
        Ok(true)
    }

    fn remove_session_bindings(&mut self, id: SessionId, peer: HandshakePeer) {
        if self.pending_index.len() == self.pending.len() {
            if let Some(index) = self
                .pending_index
                .get(peer, |i| self.pending[i].peer)
                .filter(|&i| self.pending[i].id == id)
            {
                let pending = &self.pending;
                self.pending_index
                    .remove_entry(pending[index].peer, index, |i| pending[i].peer);
                let last = self.pending.len() - 1;
                self.pending.swap_remove(index);
                if index != last {
                    let moved = self.pending[index].peer;
                    self.pending_index.update_index(moved, last, index);
                }
            }
        } else {
            self.pending.retain(|row| row.id != id);
            let pending = &self.pending;
            self.pending_index
                .rebuild(pending.len(), |i| pending[i].peer);
        }

        if self.established_index.len() == self.established.len() {
            if let Some(index) = self
                .established_index
                .get(peer, |i| self.established[i].peer)
                .filter(|&i| self.established[i].id == id)
            {
                let established = &self.established;
                self.established_index
                    .remove_entry(established[index].peer, index, |i| established[i].peer);
                let last = self.established.len() - 1;
                self.established.swap_remove(index);
                if index != last {
                    let moved = self.established[index].peer;
                    self.established_index.update_index(moved, last, index);
                }
            }
        } else {
            self.established.retain(|row| row.id != id);
            let established = &self.established;
            self.established_index
                .rebuild(established.len(), |i| established[i].peer);
        }
    }
}

/// One serialized owner of real records and two pre-reserved logical indexes.
///
/// Duplicate refusal, bounds and stable IDs are Rust custody policies, not native
/// allocator/table behavior. Payloads, crypto factories and queues need their
/// own budgets. Admission itself does not authenticate a client or create sockets.
pub struct HandshakeOwner<K> {
    sessions: SessionRegistry<Entry<K>>,
    bindings: Bindings,
    pending_limit: usize,
    miss_poison: Option<miss_admission::MissPoison>,
}

impl<K> HandshakeOwner<K> {
    pub fn new(
        record_capacity: usize,
        established_capacity: usize,
    ) -> Result<Self, HandshakeCreateError> {
        if established_capacity > record_capacity {
            return Err(HandshakeCreateError::InvalidEstablishedCapacity);
        }
        let sessions =
            SessionRegistry::new(record_capacity).map_err(HandshakeCreateError::Registry)?;
        let mut pending = Vec::new();
        let mut established = Vec::new();
        pending
            .try_reserve_exact(record_capacity)
            .map_err(|_| HandshakeCreateError::AllocationFailed)?;
        established
            .try_reserve_exact(established_capacity)
            .map_err(|_| HandshakeCreateError::AllocationFailed)?;
        let pending_index = FixedPeerIndex::try_with_max_entries(record_capacity)
            .map_err(|_| HandshakeCreateError::AllocationFailed)?;
        let established_index = FixedPeerIndex::try_with_max_entries(established_capacity)
            .map_err(|_| HandshakeCreateError::AllocationFailed)?;
        Ok(Self {
            sessions,
            bindings: Bindings {
                pending,
                pending_index,
                established,
                established_index,
                established_limit: established_capacity,
            },
            pending_limit: record_capacity,
            miss_poison: None,
        })
    }

    /// Source is an explicitly supplied endpoint; this API proves no fresh receipt.
    /// The peer-byte adapter initializes owned padding instead of carrying native
    /// stack bytes or using a previous source after WouldBlock.
    pub fn admit(
        &mut self,
        source: SocketAddr,
        pending: PendingSelector,
        record: HandshakeRecord<K>,
    ) -> Result<SessionId, HandshakeAdmissionError<K>> {
        if let Some(existing) = self.sessions.session_for_peer(source) {
            return Err(HandshakeAdmissionError {
                kind: HandshakeAdmissionKind::DuplicateSocket { existing },
                record,
            });
        }
        let peer = HandshakePeer::from(source);
        if let Some(existing) = self
            .bindings
            .find_pending(peer)
            .map(|row| row.id)
            .or_else(|| self.bindings.find_established(peer).map(|row| row.id))
        {
            return Err(HandshakeAdmissionError {
                kind: HandshakeAdmissionKind::DuplicatePeer { existing },
                record,
            });
        }
        if self
            .bindings
            .pending
            .iter()
            .any(|row| row.selector == pending)
        {
            return Err(HandshakeAdmissionError {
                kind: HandshakeAdmissionKind::PendingSelectorInUse,
                record,
            });
        }
        if self.bindings.pending.len() >= self.pending_limit {
            return Err(HandshakeAdmissionError {
                kind: HandshakeAdmissionKind::Full,
                record,
            });
        }
        let entry = Entry {
            peer,
            pending,
            record,
            #[cfg(any(windows, target_os = "linux"))]
            join_challenge: None,
            #[cfg(any(windows, target_os = "linux"))]
            last_accepted_join_challenge: None,
            #[cfg(any(windows, target_os = "linux"))]
            pending_player: None,
            control_word: 0,
        };
        let id = match self.sessions.admit(source, entry) {
            Ok(id) => id,
            Err(AdmitError::DuplicatePeer { existing, value }) => {
                return Err(HandshakeAdmissionError {
                    kind: HandshakeAdmissionKind::DuplicateSocket { existing },
                    record: value.record,
                });
            }
            Err(AdmitError::Full { value }) => {
                return Err(HandshakeAdmissionError {
                    kind: HandshakeAdmissionKind::Full,
                    record: value.record,
                });
            }
        };
        self.bindings.push_pending(Binding {
            peer,
            selector: pending,
            id,
        });
        Ok(id)
    }

    pub fn record(&self, id: SessionId) -> Option<&HandshakeRecord<K>> {
        self.sessions.get(id).map(|entry| &entry.record)
    }

    pub fn len(&self) -> usize {
        self.sessions.len()
    }
    pub fn is_empty(&self) -> bool {
        self.sessions.is_empty()
    }
    pub fn pending_len(&self) -> usize {
        self.bindings.pending.len()
    }
    pub fn established_len(&self) -> usize {
        self.bindings.established.len()
    }

    #[inline]
    pub fn pending_for_source(&self, source: SocketAddr) -> Option<(PendingSelector, SessionId)> {
        let peer = HandshakePeer::from(source);
        let row = self.bindings.find_pending(peer)?;
        let entry = self.sessions.get(row.id)?;
        (entry.peer.same_identity(row.peer) && entry.pending == row.selector)
            .then_some((row.selector, row.id))
    }

    #[inline]
    pub fn established_for_source(
        &self,
        source: SocketAddr,
    ) -> Option<(EstablishedAssociation, SessionId)> {
        let peer = HandshakePeer::from(source);
        let row = self.bindings.find_established(peer)?;
        let entry = self.sessions.get(row.id)?;
        (entry.peer.same_identity(row.peer)
            && EstablishedAssociation(entry.record.metadata.association as u16) == row.selector)
            .then_some((row.selector, row.id))
    }

    /// Detach the exact connection's routes, then retire its state and slot.
    pub fn remove(&mut self, id: SessionId) -> Option<HandshakeRecord<K>> {
        let peer = self.sessions.get(id)?.peer;
        self.bindings.remove_session_bindings(id, peer);
        #[cfg(any(windows, target_os = "linux"))]
        {
            let entry = self.sessions.get_mut(id)?;
            entry.join_challenge = None;
            entry.last_accepted_join_challenge = None;
            entry.pending_player = None;
        }
        self.sessions.remove(id).map(|entry| entry.record)
    }

    pub fn process_state_one<B: StateOneBackend<Key = K>>(
        &mut self,
        id: SessionId,
        backend: &mut B,
        input: &[u8],
        output: &mut [u8],
        count: &mut u64,
        result: &mut Option<HandlerOutput>,
    ) -> Result<u64, OwnerStateError<StateOneError<B::Error>>> {
        let entry = self
            .sessions
            .get_mut(id)
            .ok_or(OwnerStateError::UnknownSession)?;
        process_state_one(backend, &mut entry.record, input, output, count, result)
            .map_err(OwnerStateError::Processing)
    }

    pub fn process_state_two<B: StateTwoBackend<Key = K>>(
        &mut self,
        id: SessionId,
        backend: &mut B,
        input: &[u8],
        output: &mut [u8],
        count: &mut u64,
        result: &mut Option<HandlerOutput>,
    ) -> Result<u64, OwnerStateError<StateTwoError<B::Error>>> {
        let entry = self
            .sessions
            .get_mut(id)
            .ok_or(OwnerStateError::UnknownSession)?;
        process_state_two(backend, &mut entry.record, input, output, count, result)
            .map_err(OwnerStateError::Processing)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dayz_transport::handshake_record::RecordMetadata;

    fn source(port: u16) -> SocketAddr {
        SocketAddr::new([127, 0, 0, 1].into(), port)
    }
    fn record(value: u32) -> HandshakeRecord<u32> {
        HandshakeRecord {
            state: 1,
            key: Some(value),
            metadata: RecordMetadata {
                association: value,
                route: [0; 8],
                auxiliary: [0; 8],
            },
            reset_words: [17, 23],
        }
    }

    #[test]
    fn ipv6_scope_and_high_address_bits_survive_binding_and_cleanup() {
        use crate::service_owners::ServiceKey;
        let peers: [SocketAddr; 4] = [
            "[fe80::1%3]:2302",
            "[fe80::1%4]:2302",
            "[fe80:1::1%3]:2302",
            "0.0.0.1:2302",
        ]
        .map(|s| s.parse().unwrap());
        let mut owner = HandshakeOwner::new(4, 4).unwrap();
        for (i, peer) in peers.into_iter().enumerate() {
            let selector = PendingSelector(i as u16);
            let id = owner.admit(peer, selector, record(i as u32)).unwrap();
            owner
                .bindings
                .associate(
                    Selection {
                        id,
                        pending: selector,
                        peer: HandshakePeer::from(peer),
                    },
                    EstablishedAssociation(i as u16),
                )
                .unwrap();
            for previous in &peers[..i] {
                assert_ne!(ServiceKey::from(peer), ServiceKey::from(*previous));
            }
        }
        for (i, peer) in peers.into_iter().enumerate() {
            let (association, id) = owner.established_for_source(peer).unwrap();
            assert_eq!(association, EstablishedAssociation(i as u16));
            owner.remove(id).unwrap();
            assert!(owner.established_for_source(peer).is_none());
        }
    }

    #[test]
    fn bounded_admission_returns_keys_and_keeps_selectors_distinct() {
        let mut owner = HandshakeOwner::new(2, 1).unwrap();
        let id = owner
            .admit(source(1), PendingSelector(7), record(91))
            .unwrap();
        let error = owner
            .admit(source(2), PendingSelector(7), record(92))
            .unwrap_err();
        assert_eq!(error.kind, HandshakeAdmissionKind::PendingSelectorInUse);
        assert_eq!(error.record.key, Some(92));
        assert_eq!(
            owner.pending_for_source(source(1)),
            Some((PendingSelector(7), id))
        );
        assert_eq!(owner.record(id).unwrap().metadata.association, 91);
        let duplicate = owner
            .admit(source(1), PendingSelector(8), record(93))
            .unwrap_err();
        assert_eq!(
            duplicate.kind,
            HandshakeAdmissionKind::DuplicateSocket { existing: id }
        );
        assert_eq!(duplicate.record.key, Some(93));
        owner
            .admit(source(2), PendingSelector(8), record(92))
            .unwrap();
        let full = owner
            .admit(source(3), PendingSelector(9), record(94))
            .unwrap_err();
        assert_eq!(full.kind, HandshakeAdmissionKind::Full);
        assert_eq!(full.record.key, Some(94));
    }

    #[test]
    fn removal_invalidates_ids_and_purges_both_maps_without_dropping_returned_key() {
        let mut owner = HandshakeOwner::new(1, 1).unwrap();
        let id = owner
            .admit(source(1), PendingSelector(3), record(51))
            .unwrap();
        let entry = owner.sessions.get(id).unwrap();
        let selection = Selection {
            peer: entry.peer,
            pending: entry.pending,
            id,
        };
        owner
            .bindings
            .associate(selection, EstablishedAssociation(51))
            .unwrap();
        let value = owner.remove(id).unwrap();
        assert_eq!(value.key, Some(51));
        assert_eq!(
            (owner.len(), owner.pending_len(), owner.established_len()),
            (0, 0, 0)
        );
        assert!(owner.record(id).is_none());
        let new = owner
            .admit(source(1), PendingSelector(3), record(52))
            .unwrap();
        assert_ne!(id, new);
        assert!(owner.remove(id).is_none());
        assert_eq!(owner.record(new).unwrap().key, Some(52));
        let mut other = HandshakeOwner::new(1, 1).unwrap();
        other
            .admit(source(1), PendingSelector(3), record(53))
            .unwrap();
        assert!(other.record(new).is_none());
    }

    #[test]
    fn map_actions_validate_identity_and_never_replace_conflicts() {
        let mut owner = HandshakeOwner::new(2, 1).unwrap();
        let id = owner
            .admit(source(1), PendingSelector(3), record(51))
            .unwrap();
        let second = owner
            .admit(source(2), PendingSelector(4), record(52))
            .unwrap();
        let selection = Selection {
            peer: HandshakePeer::from(source(1)),
            pending: PendingSelector(3),
            id,
        };
        let wrong = Selection {
            id: second,
            ..selection
        };
        assert_eq!(
            owner.bindings.remove_pending(wrong),
            Err(BindingError::CustodyConflict)
        );
        assert_eq!(owner.pending_len(), 2);
        owner
            .bindings
            .associate(selection, EstablishedAssociation(51))
            .unwrap();
        assert_eq!(
            owner
                .bindings
                .associate(selection, EstablishedAssociation(52)),
            Err(BindingError::DuplicatePeer)
        );
        let other = Selection {
            peer: HandshakePeer::from(source(2)),
            pending: PendingSelector(4),
            id: second,
        };
        assert_eq!(
            owner.bindings.associate(other, EstablishedAssociation(51)),
            Err(BindingError::AssociationInUse)
        );
        assert_eq!(
            owner.bindings.associate(other, EstablishedAssociation(52)),
            Err(BindingError::Full)
        );
        assert_eq!(owner.bindings.remove_pending(selection), Ok(true));
        assert_eq!(owner.bindings.remove_pending(selection), Ok(false));
        assert_eq!(
            owner.established_for_source(source(1)),
            Some((EstablishedAssociation(51), id))
        );
    }

    #[test]
    fn peer_adapter_preserves_only_proved_identity_and_maps_never_grow() {
        let peer = HandshakePeer::from(source(0x1234));
        assert_eq!(peer.auxiliary(), [127, 0, 0, 1, 0x34, 0x12, 0, 0]);
        let mut alias = peer.auxiliary();
        alias[6..].copy_from_slice(&[5, 6]);
        assert!(peer.same_identity(HandshakePeer::V4(alias)));
        let mut owner = HandshakeOwner::new(1, 1).unwrap();
        let pending_cap = owner.bindings.pending.capacity();
        let established_cap = owner.bindings.established.capacity();
        for value in 1..100 {
            let id = owner
                .admit(source(1), PendingSelector(7), record(value))
                .unwrap();
            let selection = Selection {
                peer: HandshakePeer::from(source(1)),
                pending: PendingSelector(7),
                id,
            };
            owner
                .bindings
                .associate(selection, EstablishedAssociation(value as u16))
                .unwrap();
            owner.bindings.remove_pending(selection).unwrap();
            owner.remove(id).unwrap();
        }
        assert_eq!(owner.bindings.pending.capacity(), pending_cap);
        assert_eq!(owner.bindings.established.capacity(), established_cap);
    }

    #[test]
    fn lookup_refuses_a_live_id_bound_to_a_different_record_or_selector() {
        let mut owner = HandshakeOwner::new(2, 2).unwrap();
        let first = owner
            .admit(source(1), PendingSelector(3), record(51))
            .unwrap();
        let second = owner
            .admit(source(2), PendingSelector(4), record(52))
            .unwrap();
        owner.bindings.pending[0].id = second;
        assert_eq!(owner.pending_for_source(source(1)), None);
        owner.bindings.pending[0].id = first;
        owner.bindings.pending[0].selector = PendingSelector(999);
        assert_eq!(owner.pending_for_source(source(1)), None);
        let selection = Selection {
            peer: HandshakePeer::from(source(1)),
            pending: PendingSelector(3),
            id: first,
        };
        owner
            .bindings
            .associate(selection, EstablishedAssociation(52))
            .unwrap();
        assert_eq!(owner.established_for_source(source(1)), None);
        assert_eq!(owner.record(second).unwrap().key, Some(52));
    }
}
