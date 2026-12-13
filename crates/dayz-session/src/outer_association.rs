//! Bounded owned representation of the two ordered outer association stores.
//!
//! Bounds, duplicate handling and allocation are Rust policies, not native ABI.
use crate::peer_index::FixedPeerIndex;
use dayz_transport::handshake_record::HandshakePeer;

/// An indexed publication, retaining all eight peer bytes and full metadata.
#[derive(Debug, Clone, Copy)]
pub struct OuterAssociationRow {
    pub peer: HandshakePeer,
    pub metadata: u32,
    pub present: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OuterCreateError {
    InvalidCapacity,
    AllocationFailed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OuterInsertCause {
    Full,
    PeerInUse,
    MetadataInUse,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OuterRegistrationError {
    IndexOutOfBounds,
    SlotInUse,
    AfterSlot(OuterInsertCause),
}

/// Two preallocated stores under exclusive mutable ownership.
pub struct OuterAssociations {
    indexed: Vec<Option<OuterAssociationRow>>,
    peers: Vec<(HandshakePeer, u32)>,
    peer_index: FixedPeerIndex,
    map_capacity: usize,
    indexed_len: usize,
}

impl OuterAssociations {
    pub fn new(indexed_capacity: usize, map_capacity: usize) -> Result<Self, OuterCreateError> {
        if indexed_capacity > 65_536 || map_capacity > indexed_capacity {
            return Err(OuterCreateError::InvalidCapacity);
        }
        let mut indexed = Vec::new();
        indexed
            .try_reserve_exact(indexed_capacity)
            .map_err(|_| OuterCreateError::AllocationFailed)?;
        indexed.resize(indexed_capacity, None);
        let mut peers = Vec::new();
        peers
            .try_reserve_exact(map_capacity)
            .map_err(|_| OuterCreateError::AllocationFailed)?;
        let peer_index = FixedPeerIndex::try_with_max_entries(map_capacity)
            .map_err(|_| OuterCreateError::AllocationFailed)?;
        Ok(Self {
            indexed,
            peers,
            peer_index,
            map_capacity,
            indexed_len: 0,
        })
    }

    /// Publish the indexed row first; a later map failure leaves it published.
    pub fn register(
        &mut self,
        peer: HandshakePeer,
        metadata: u32,
    ) -> Result<(), OuterRegistrationError> {
        let index = usize::from(metadata as u16);
        let slot = self
            .indexed
            .get_mut(index)
            .ok_or(OuterRegistrationError::IndexOutOfBounds)?;
        if let Some(row) = slot {
            if row.metadata != metadata || !row.peer.same_identity(peer) {
                return Err(OuterRegistrationError::SlotInUse);
            }
        } else {
            self.indexed_len += 1;
        }
        *slot = Some(OuterAssociationRow {
            peer,
            metadata,
            present: 1,
        });
        if self
            .peer_index
            .get(peer, |i| self.peers[i].0)
            .is_some()
        {
            return Err(OuterRegistrationError::AfterSlot(
                OuterInsertCause::PeerInUse,
            ));
        }
        if self.peers.iter().any(|(_, existing)| *existing == metadata) {
            return Err(OuterRegistrationError::AfterSlot(
                OuterInsertCause::MetadataInUse,
            ));
        }
        if self.peers.len() == self.map_capacity {
            return Err(OuterRegistrationError::AfterSlot(OuterInsertCause::Full));
        }
        let vec_idx = self.peers.len();
        self.peers.push((peer, metadata));
        self.peer_index.insert(peer, vec_idx);
        Ok(())
    }

    pub fn indexed(&self, index: u16) -> Option<OuterAssociationRow> {
        self.indexed.get(usize::from(index)).copied().flatten()
    }

    #[inline]
    pub fn by_peer(&self, peer: HandshakePeer) -> Option<u32> {
        let idx = self.peer_index.get(peer, |i| self.peers[i].0)?;
        Some(self.peers[idx].1)
    }

    pub fn len(&self) -> usize {
        self.peers.len()
    }
    pub fn is_empty(&self) -> bool {
        self.peers.is_empty()
    }
    pub fn indexed_len(&self) -> usize {
        self.indexed_len
    }

    /// Remove only matching full metadata and six-byte peer identity, including partial rows.
    pub fn remove_matches(&mut self, peer: HandshakePeer, metadata: u32) -> bool {
        let mut removed = false;
        if let Some(slot) = self.indexed.get_mut(usize::from(metadata as u16))
            && slot
                .as_ref()
                .is_some_and(|row| row.metadata == metadata && row.peer.same_identity(peer))
        {
            *slot = None;
            self.indexed_len -= 1;
            removed = true;
        }
        if let Some(index) = self
            .peer_index
            .get(peer, |i| self.peers[i].0)
            .filter(|&i| self.peers[i].1 == metadata)
        {
            let peers = &self.peers;
            self.peer_index.remove_entry(peer, index, |i| peers[i].0);
            let last = self.peers.len() - 1;
            self.peers.swap_remove(index);
            if index != last {
                let moved_peer = self.peers[index].0;
                self.peer_index.update_index(moved_peer, last, index);
            }
            removed = true;
        }
        removed
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn peer(id: u8, padding: u8) -> HandshakePeer {
        HandshakePeer::V4([id, 2, 3, 4, 5, 6, padding, padding])
    }

    #[test]
    fn capacities_and_full_metadata_are_checked() {
        assert!(matches!(
            OuterAssociations::new(65_537, 0),
            Err(OuterCreateError::InvalidCapacity)
        ));
        assert!(matches!(
            OuterAssociations::new(1, 2),
            Err(OuterCreateError::InvalidCapacity)
        ));
        let mut empty = OuterAssociations::new(0, 0).unwrap();
        assert_eq!(
            empty.register(peer(1, 0), 0),
            Err(OuterRegistrationError::IndexOutOfBounds)
        );
        let mut store = OuterAssociations::new(4, 4).unwrap();
        store.register(peer(1, 7), 0xabcd_0002).unwrap();
        let row = store.indexed(2).unwrap();
        assert_eq!(row.metadata, 0xabcd_0002);
        assert_eq!(row.peer.auxiliary(), peer(1, 7).auxiliary());
        assert_eq!(row.present, 1);
        assert_eq!(store.by_peer(peer(1, 9)), Some(0xabcd_0002));
        assert_eq!(store.len(), 1);
        assert_eq!(store.indexed_len(), 1);
    }

    #[test]
    fn slot_conflicts_are_preflighted_and_identical_slot_republishes_padding() {
        let mut store = OuterAssociations::new(3, 3).unwrap();
        store.register(peer(1, 7), 0x10001).unwrap();
        assert_eq!(
            store.register(peer(1, 8), 0x20001),
            Err(OuterRegistrationError::SlotInUse)
        );
        assert_eq!(
            store.register(peer(2, 8), 0x10001),
            Err(OuterRegistrationError::SlotInUse)
        );
        assert_eq!(store.indexed(1).unwrap().peer.auxiliary(), peer(1, 7).auxiliary());
        assert_eq!(
            store.register(peer(1, 9), 0x10001),
            Err(OuterRegistrationError::AfterSlot(
                OuterInsertCause::PeerInUse
            ))
        );
        assert_eq!(store.indexed(1).unwrap().peer.auxiliary(), peer(1, 9).auxiliary());
        assert_eq!(store.by_peer(peer(1, 0)), Some(0x10001));
    }

    #[test]
    fn duplicate_and_full_fail_after_publication_and_partial_cleanup_is_exact() {
        let mut store = OuterAssociations::new(4, 1).unwrap();
        store.register(peer(1, 0), 0x10000).unwrap();
        assert_eq!(
            store.register(peer(1, 4), 0x20001),
            Err(OuterRegistrationError::AfterSlot(
                OuterInsertCause::PeerInUse
            ))
        );
        assert_eq!(store.indexed(1).unwrap().metadata, 0x20001);
        assert_eq!(
            store.register(peer(2, 0), 0x30002),
            Err(OuterRegistrationError::AfterSlot(OuterInsertCause::Full))
        );
        assert_eq!(store.indexed(2).unwrap().metadata, 0x30002);
        assert!(!store.remove_matches(peer(2, 0), 0x40002));
        assert!(!store.remove_matches(peer(3, 0), 0x30002));
        assert!(store.remove_matches(peer(2, 9), 0x30002));
        assert!(store.remove_matches(peer(1, 9), 0x20001));
        assert_eq!(store.by_peer(peer(1, 5)), Some(0x10000));
        assert_eq!(store.indexed_len(), 1);
        assert_eq!(store.len(), 1);
        assert!(store.remove_matches(peer(1, 9), 0x10000));
        assert!(store.is_empty());
        assert_eq!(store.indexed_len(), 0);
    }

    #[test]
    fn operations_do_not_grow_preallocated_vectors() {
        let mut store = OuterAssociations::new(8, 4).unwrap();
        let before = (
            store.indexed.as_ptr(),
            store.indexed.capacity(),
            store.peers.as_ptr(),
            store.peers.capacity(),
        );
        for i in 0..4 {
            store.register(peer(i, 0), u32::from(i)).unwrap();
        }
        for i in 0..4 {
            assert_eq!(store.by_peer(peer(i, 1)), Some(u32::from(i)));
            assert!(store.remove_matches(peer(i, 2), u32::from(i)));
        }
        for i in 0..4 {
            store.register(peer(i, 3), u32::from(i)).unwrap();
        }
        assert_eq!(
            before,
            (
                store.indexed.as_ptr(),
                store.indexed.capacity(),
                store.peers.as_ptr(),
                store.peers.capacity()
            )
        );
    }
}
