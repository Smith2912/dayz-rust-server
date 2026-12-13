//! Fixed-capacity, zero-growth open-addressed FxHash index for `HandshakePeer` identities.
//!
//! Uses backward-shift deletion so lookup/insert/remove remain O(1) without tombstones
//! or heap reallocation across unlimited connect/disconnect churn.

use dayz_transport::handshake_record::HandshakePeer;

const FX_SEED: u64 = 0x517c_c1b7_2722_0a95;
const EMPTY: u32 = u32::MAX;

#[inline]
fn fx_step(h: u64, word: u64) -> u64 {
    (h.rotate_left(5) ^ word).wrapping_mul(FX_SEED)
}

/// Fast non-cryptographic hash matching `HandshakePeer::same_identity` exactly:
/// ignores the 2 trailing padding bytes on IPv4 and hashes all IPv6 endpoint fields
/// (address, port, flowinfo, scope_id).
#[inline]
pub(crate) fn hash_peer(peer: HandshakePeer) -> u64 {
    match peer {
        HandshakePeer::V4(b) => {
            let word = u64::from(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
                | (u64::from(u16::from_le_bytes([b[4], b[5]])) << 32);
            fx_step(1, word)
        }
        HandshakePeer::V6(addr) => {
            let oct = addr.ip().octets();
            let lo = u64::from_le_bytes([
                oct[0], oct[1], oct[2], oct[3], oct[4], oct[5], oct[6], oct[7],
            ]);
            let hi = u64::from_le_bytes([
                oct[8], oct[9], oct[10], oct[11], oct[12], oct[13], oct[14], oct[15],
            ]);
            let mut h = fx_step(2, lo);
            h = fx_step(h, hi);
            h = fx_step(h, u64::from(addr.port()) | (u64::from(addr.flowinfo()) << 32));
            fx_step(h, u64::from(addr.scope_id()))
        }
    }
}

/// Fixed-capacity open-addressed hash table mapping `HandshakePeer` identity to a
/// `u32` index into an external dense `Vec`. Never reallocates after construction.
pub(crate) struct FixedPeerIndex {
    slots: Vec<u32>,
    mask: usize,
    len: usize,
}

impl FixedPeerIndex {
    pub(crate) fn try_with_max_entries(max_entries: usize) -> Result<Self, ()> {
        if max_entries == 0 {
            return Ok(Self {
                slots: Vec::new(),
                mask: 0,
                len: 0,
            });
        }
        // Load factor <= 0.5 guarantees short probe runs even at 100% capacity.
        let Some(table_len) = max_entries
            .checked_mul(2)
            .and_then(|n| n.max(8).checked_next_power_of_two())
        else {
            return Err(());
        };
        let mut slots = Vec::new();
        slots.try_reserve_exact(table_len).map_err(|_| ())?;
        slots.resize(table_len, EMPTY);
        Ok(Self {
            slots,
            mask: table_len - 1,
            len: 0,
        })
    }

    #[inline]
    pub(crate) fn len(&self) -> usize {
        self.len
    }

    #[inline]
    pub(crate) fn clear(&mut self) {
        if self.len != 0 {
            self.slots.fill(EMPTY);
            self.len = 0;
        }
    }

    #[inline]
    pub(crate) fn get<F>(&self, peer: HandshakePeer, key_at: F) -> Option<usize>
    where
        F: Fn(usize) -> HandshakePeer,
    {
        if self.len == 0 || self.slots.is_empty() {
            return None;
        }
        let mask = self.mask;
        let mut pos = (hash_peer(peer) as usize) & mask;
        loop {
            let entry = self.slots[pos];
            if entry == EMPTY {
                return None;
            }
            let idx = entry as usize;
            if key_at(idx).same_identity(peer) {
                return Some(idx);
            }
            pos = (pos + 1) & mask;
        }
    }

    /// Insert `vec_idx` for `peer` (caller guarantees `peer` is not already present
    /// and `self.len < capacity`).
    #[inline]
    pub(crate) fn insert(&mut self, peer: HandshakePeer, vec_idx: usize) {
        debug_assert!(!self.slots.is_empty());
        let mask = self.mask;
        let mut pos = (hash_peer(peer) as usize) & mask;
        while self.slots[pos] != EMPTY {
            pos = (pos + 1) & mask;
        }
        self.slots[pos] = vec_idx as u32;
        self.len += 1;
    }

    /// Update the stored backing-vector index for `peer` from `old_idx` to `new_idx`
    /// (used after `Vec::swap_remove`).
    #[inline]
    pub(crate) fn update_index(&mut self, peer: HandshakePeer, old_idx: usize, new_idx: usize) {
        if self.slots.is_empty() {
            return;
        }
        let old = old_idx as u32;
        let new = new_idx as u32;
        let mask = self.mask;
        let mut pos = (hash_peer(peer) as usize) & mask;
        loop {
            let entry = self.slots[pos];
            if entry == EMPTY {
                return;
            }
            if entry == old {
                self.slots[pos] = new;
                return;
            }
            pos = (pos + 1) & mask;
        }
    }

    /// Remove the entry matching `(peer, vec_idx)` using backward-shift deletion.
    /// Returns `true` if removed.
    #[inline]
    pub(crate) fn remove_entry<F>(&mut self, peer: HandshakePeer, vec_idx: usize, key_at: F) -> bool
    where
        F: Fn(usize) -> HandshakePeer,
    {
        if self.len == 0 || self.slots.is_empty() {
            return false;
        }
        let target = vec_idx as u32;
        let mask = self.mask;
        let mut pos = (hash_peer(peer) as usize) & mask;
        loop {
            let entry = self.slots[pos];
            if entry == EMPTY {
                return false;
            }
            if entry == target {
                self.backward_shift_delete(pos, key_at);
                self.len -= 1;
                return true;
            }
            pos = (pos + 1) & mask;
        }
    }

    /// Remove the slot at `hole` and pull subsequent displaced entries back so
    /// probe chains remain intact with zero tombstones.
    #[inline]
    fn backward_shift_delete<F>(&mut self, mut hole: usize, key_at: F)
    where
        F: Fn(usize) -> HandshakePeer,
    {
        let mask = self.mask;
        let mut cur = (hole + 1) & mask;
        loop {
            let entry = self.slots[cur];
            if entry == EMPTY {
                self.slots[hole] = EMPTY;
                return;
            }
            let ideal = (hash_peer(key_at(entry as usize)) as usize) & mask;
            // `cur` can move into `hole` iff `hole` lies cyclically in `[ideal, cur)`.
            let dist_cur = cur.wrapping_sub(ideal) & mask;
            let dist_hole = hole.wrapping_sub(ideal) & mask;
            if dist_hole < dist_cur {
                self.slots[hole] = entry;
                hole = cur;
            }
            cur = (cur + 1) & mask;
        }
    }

    /// Rebuild the index from scratch over `0..count` (used only in whitebox tests
    /// that mutate the backing vector directly).
    pub(crate) fn rebuild<F>(&mut self, count: usize, key_at: F)
    where
        F: Fn(usize) -> HandshakePeer,
    {
        self.clear();
        if self.slots.is_empty() {
            return;
        }
        for idx in 0..count {
            self.insert(key_at(idx), idx);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::{Ipv6Addr, SocketAddrV6};

    #[test]
    fn fixed_peer_index_handles_heavy_churn_padding_and_ipv6_scopes_without_growth() {
        let mut backing: Vec<HandshakePeer> = Vec::with_capacity(64);
        let mut index = FixedPeerIndex::try_with_max_entries(64).unwrap();
        let table_ptr = index.slots.as_ptr();
        let table_cap = index.slots.capacity();

        // Populate 64 peers (mix of IPv4 with non-zero padding and IPv6 with distinct scopes).
        for i in 0..48u16 {
            let p = HandshakePeer::V4([10, 0, (i >> 8) as u8, i as u8, 0x09, 0x02, i as u8, 0xFF]);
            let idx = backing.len();
            backing.push(p);
            index.insert(p, idx);
        }
        for i in 0..16u32 {
            let p = HandshakePeer::V6(SocketAddrV6::new(
                Ipv6Addr::new(0xfe80, 0, 0, 0, 0, 0, 0, 1),
                2302,
                0,
                i + 1,
            ));
            let idx = backing.len();
            backing.push(p);
            index.insert(p, idx);
        }

        // Verify IPv4 padding bytes [6..8] are ignored on lookup.
        for i in 0..48u16 {
            let query = HandshakePeer::V4([10, 0, (i >> 8) as u8, i as u8, 0x09, 0x02, 0, 0]);
            assert_eq!(index.get(query, |j| backing[j]), Some(usize::from(i)));
        }

        // Heavy churn: remove & reinsert thousands of times with swap_remove + backward shift.
        for round in 0..1000u32 {
            let remove_idx = (round as usize * 17) % backing.len();
            let removed = backing[remove_idx];
            assert!(index.remove_entry(removed, remove_idx, |j| backing[j]));
            let last = backing.len() - 1;
            backing.swap_remove(remove_idx);
            if remove_idx != last {
                let moved = backing[remove_idx];
                index.update_index(moved, last, remove_idx);
            }
            assert_eq!(index.get(removed, |j| backing[j]), None);

            let fresh = HandshakePeer::V4([
                192,
                168,
                ((round >> 8) & 0xFF) as u8,
                (round & 0xFF) as u8,
                ((round >> 4) & 0xFF) as u8,
                0x34,
                0xAB,
                0xCD,
            ]);
            let new_idx = backing.len();
            backing.push(fresh);
            index.insert(fresh, new_idx);

            for (j, &peer) in backing.iter().enumerate() {
                assert_eq!(index.get(peer, |k| backing[k]), Some(j));
            }
        }
        assert_eq!(index.slots.as_ptr(), table_ptr);
        assert_eq!(index.slots.capacity(), table_cap);
    }
}

