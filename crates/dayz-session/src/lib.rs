//! Bounded, single-owner session admission for a future server instance.
//!
//! Handles are internal identities, never native DayZ session UIDs or wire tokens.
//! Admission does not authenticate a peer. The scoped handshake coordinator uses
//! explicit owned crypto; no complete protocol, listener or client acceptance follows.
use std::fmt;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicU64, Ordering};

pub mod battleye;
pub mod handshake;
pub mod outer_association;
mod peer_index;
pub mod rate_limiter;
pub mod rcon;
pub mod service_owners;
pub mod von;

static NEXT_OWNER: AtomicU64 = AtomicU64::new(1);

/// Opaque identity scoped to one registry and one occupation of a slot.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct SessionId {
    owner: u64,
    slot: u32,
    generation: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CreateError {
    InvalidCapacity,
    AllocationFailed,
    IdentityExhausted,
}

impl fmt::Display for CreateError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "session registry creation failed: {self:?}")
    }
}

impl std::error::Error for CreateError {}

/// Admission failures return ownership of the caller's payload.
#[derive(Debug, PartialEq, Eq)]
pub enum AdmitError<T> {
    DuplicatePeer { existing: SessionId, value: T },
    Full { value: T },
}

enum State<T> {
    Vacant { next: Option<u32> },
    Occupied { peer: SocketAddr, value: T },
    Retired,
}

struct Slot<T> {
    generation: u64,
    state: State<T>,
}

/// Fixed slot budget with a pre-reserved peer index and no internal locks.
///
/// A network/session owner must serialize mutations through `&mut self`. Worker
/// results can carry IDs; lookups reject results for removed or replaced sessions.
/// Payload-owned memory and external queues need their own budgets.
pub struct SessionRegistry<T> {
    owner: u64,
    slots: Vec<Slot<T>>,
    peers: Vec<(SocketAddr, u32)>,
    free: Option<u32>,
    retired: usize,
}

impl<T> SessionRegistry<T> {
    /// Reserve all registry storage up front. Capacity must fit a nonzero u32.
    pub fn new(capacity: usize) -> Result<Self, CreateError> {
        let count = u32::try_from(capacity).map_err(|_| CreateError::InvalidCapacity)?;
        if count == 0 {
            return Err(CreateError::InvalidCapacity);
        }
        let mut slots = Vec::new();
        slots
            .try_reserve_exact(capacity)
            .map_err(|_| CreateError::AllocationFailed)?;
        let mut peers = Vec::new();
        peers
            .try_reserve_exact(capacity)
            .map_err(|_| CreateError::AllocationFailed)?;
        let owner = NEXT_OWNER
            .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |id| id.checked_add(1))
            .map_err(|_| CreateError::IdentityExhausted)?;
        for index in 0..count {
            slots.push(Slot {
                generation: 1,
                state: State::Vacant {
                    next: (index + 1 < count).then_some(index + 1),
                },
            });
        }
        Ok(Self {
            owner,
            slots,
            peers,
            free: Some(0),
            retired: 0,
        })
    }

    pub fn capacity(&self) -> usize {
        self.slots.len()
    }

    pub fn len(&self) -> usize {
        self.peers.len()
    }

    pub fn is_empty(&self) -> bool {
        self.peers.is_empty()
    }

    /// Slots that can still be admitted, excluding slots retired on counter overflow.
    pub fn available(&self) -> usize {
        self.capacity() - self.len() - self.retired
    }

    pub fn session_for_peer(&self, peer: SocketAddr) -> Option<SessionId> {
        let index = self
            .peers
            .binary_search_by_key(&peer, |entry| entry.0)
            .ok()?;
        Some(self.id_for_slot(self.peers[index].1))
    }

    /// Admit an untrusted peer without growing the configured registry budget.
    /// Duplicate detection takes precedence over capacity rejection.
    pub fn admit(&mut self, peer: SocketAddr, value: T) -> Result<SessionId, AdmitError<T>> {
        let peer_index = match self.peers.binary_search_by_key(&peer, |entry| entry.0) {
            Ok(index) => {
                return Err(AdmitError::DuplicatePeer {
                    existing: self.id_for_slot(self.peers[index].1),
                    value,
                });
            }
            Err(index) => index,
        };
        let Some(index) = self.free else {
            return Err(AdmitError::Full { value });
        };
        let slot = &mut self.slots[index as usize];
        let State::Vacant { next } = slot.state else {
            unreachable!("free list only contains vacant slots");
        };
        self.free = next;
        slot.state = State::Occupied { peer, value };
        self.peers.insert(peer_index, (peer, index));
        Ok(SessionId {
            owner: self.owner,
            slot: index,
            generation: slot.generation,
        })
    }

    pub fn get(&self, id: SessionId) -> Option<&T> {
        match &self.slot(id)?.state {
            State::Occupied { value, .. } => Some(value),
            _ => None,
        }
    }

    pub fn get_mut(&mut self, id: SessionId) -> Option<&mut T> {
        self.slot(id)?;
        match &mut self.slots[id.slot as usize].state {
            State::Occupied { value, .. } => Some(value),
            _ => None,
        }
    }

    pub fn peer(&self, id: SessionId) -> Option<SocketAddr> {
        match self.slot(id)?.state {
            State::Occupied { peer, .. } => Some(peer),
            _ => None,
        }
    }

    /// Release a session, invalidating its handle before returning its payload.
    /// Generation overflow retires the slot permanently rather than reusing an ID.
    pub fn remove(&mut self, id: SessionId) -> Option<T> {
        self.slot(id)?;
        let slot = &mut self.slots[id.slot as usize];
        let State::Occupied { peer, value } = std::mem::replace(&mut slot.state, State::Retired)
        else {
            return None;
        };
        let peer_index = self
            .peers
            .binary_search_by_key(&peer, |entry| entry.0)
            .expect("occupied slot has a peer index entry");
        self.peers.remove(peer_index);
        if let Some(generation) = slot.generation.checked_add(1) {
            slot.generation = generation;
            slot.state = State::Vacant { next: self.free };
            self.free = Some(id.slot);
        } else {
            self.retired += 1;
        }
        Some(value)
    }

    fn id_for_slot(&self, slot: u32) -> SessionId {
        SessionId {
            owner: self.owner,
            slot,
            generation: self.slots[slot as usize].generation,
        }
    }

    fn slot(&self, id: SessionId) -> Option<&Slot<T>> {
        if id.owner != self.owner {
            return None;
        }
        let slot = self.slots.get(id.slot as usize)?;
        (slot.generation == id.generation && matches!(slot.state, State::Occupied { .. }))
            .then_some(slot)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn peer(port: u16) -> SocketAddr {
        SocketAddr::from(([127, 0, 0, 1], port))
    }

    #[test]
    fn admission_preserves_payload_and_enforces_capacity() {
        let mut registry = SessionRegistry::new(1).unwrap();
        let id = registry.admit(peer(1), String::from("first")).unwrap();
        assert_eq!(registry.peer(id), Some(peer(1)));
        assert_eq!(registry.session_for_peer(peer(1)), Some(id));
        assert_eq!(registry.len(), 1);
        assert_eq!(registry.available(), 0);
        assert_eq!(
            registry.admit(peer(2), String::from("returned")),
            Err(AdmitError::Full {
                value: String::from("returned")
            })
        );
        assert_eq!(
            registry.admit(peer(1), String::from("duplicate")),
            Err(AdmitError::DuplicatePeer {
                existing: id,
                value: String::from("duplicate")
            })
        );
        registry.get_mut(id).unwrap().push_str(" updated");
        assert_eq!(registry.get(id).map(String::as_str), Some("first updated"));
    }

    #[test]
    fn reconnect_rejects_stale_work_and_duplicate_removal() {
        let mut registry = SessionRegistry::new(1).unwrap();
        let old = registry.admit(peer(1), 10).unwrap();
        assert_eq!(registry.remove(old), Some(10));
        assert_eq!(registry.remove(old), None);
        assert_eq!(registry.session_for_peer(peer(1)), None);
        let current = registry.admit(peer(1), 20).unwrap();
        assert_ne!(old, current);
        assert_eq!(registry.get(old), None);
        assert_eq!(registry.get_mut(old), None);
        assert_eq!(registry.peer(old), None);
        assert_eq!(registry.remove(old), None);
        assert_eq!(registry.get(current), Some(&20));
    }

    #[test]
    fn handles_cannot_cross_server_instances_or_recreated_registries() {
        let mut first = SessionRegistry::new(1).unwrap();
        let old = first.admit(peer(1), 10).unwrap();
        drop(first);
        let mut second = SessionRegistry::new(1).unwrap();
        let current = second.admit(peer(1), 20).unwrap();
        assert_ne!(old, current);
        assert_eq!(second.get(old), None);
        assert_eq!(second.get_mut(old), None);
        assert_eq!(second.remove(old), None);
        assert_eq!(second.get(current), Some(&20));
    }

    #[test]
    fn churn_keeps_other_sessions_and_storage_budget() {
        let mut registry = SessionRegistry::new(3).unwrap();
        let steady = registry.admit(peer(1), 1).unwrap();
        let other_steady = registry.admit(peer(20_000), 2).unwrap();
        let slots_capacity = registry.slots.capacity();
        let peers_capacity = registry.peers.capacity();
        for value in 0..10_000 {
            let id = registry.admit(peer(value as u16 + 2), value).unwrap();
            assert_eq!(registry.remove(id), Some(value));
            assert_eq!(registry.get(steady), Some(&1));
            assert_eq!(registry.get(other_steady), Some(&2));
            assert_eq!(registry.available(), 1);
        }
        assert_eq!(registry.slots.capacity(), slots_capacity);
        assert_eq!(registry.peers.capacity(), peers_capacity);
        assert_eq!(registry.remove(steady), Some(1));
        assert_eq!(registry.remove(other_steady), Some(2));
        assert!(registry.is_empty());
        assert_eq!(registry.available(), 3);
    }

    #[test]
    fn generation_exhaustion_retires_slot_without_aliasing() {
        let mut registry = SessionRegistry::new(2).unwrap();
        registry.slots[0].generation = u64::MAX;
        let exhausted = registry.admit(peer(1), 1).unwrap();
        assert_eq!(registry.remove(exhausted), Some(1));
        assert_eq!(registry.get(exhausted), None);
        let current = registry.admit(peer(2), 2).unwrap();
        assert_ne!(current.slot, exhausted.slot);
        assert_eq!(registry.available(), 0);
        assert_eq!(
            registry.admit(peer(3), 3),
            Err(AdmitError::Full { value: 3 })
        );
        assert_eq!(registry.remove(current), Some(2));
        assert_eq!(registry.available(), 1);
    }

    #[test]
    fn invalid_capacity_and_out_of_range_handles_are_rejected() {
        assert!(matches!(
            SessionRegistry::<()>::new(0),
            Err(CreateError::InvalidCapacity)
        ));
        if usize::BITS > 32 {
            assert!(matches!(
                SessionRegistry::<()>::new(u32::MAX as usize + 1),
                Err(CreateError::InvalidCapacity)
            ));
        }
        let mut registry = SessionRegistry::new(1).unwrap();
        let id = registry.admit(peer(1), ()).unwrap();
        let invalid = SessionId {
            slot: u32::MAX,
            ..id
        };
        assert_eq!(registry.get(invalid), None);
        assert_eq!(registry.remove(invalid), None);
    }

    #[test]
    fn ipv4_ipv6_and_ports_are_distinct_peers() {
        let mut registry = SessionRegistry::new(3).unwrap();
        let ipv4 = registry.admit(peer(1), 1).unwrap();
        let other_port = registry.admit(peer(2), 2).unwrap();
        let ipv6: SocketAddr = "[::1]:1".parse().unwrap();
        let ipv6_id = registry.admit(ipv6, 3).unwrap();
        assert_eq!(registry.session_for_peer(ipv6), Some(ipv6_id));
        assert_eq!(registry.get(ipv4), Some(&1));
        assert_eq!(registry.get(other_port), Some(&2));
        assert_eq!(registry.get(ipv6_id), Some(&3));
    }
}

#[cfg(target_os = "linux")]
mod linux_library;
