//! Extended channel feedback. Unlike the header history, the first bit
//! describes the lowest sequence, and only complete 32-sequence words count.

pub const EXTENDED_ACK_CONTROL_ID: u32 = 0xb18a_c212;
pub const MIN_ACK_LEN: usize = 20;
const PREFIX: usize = 16;
pub const HISTORY_BITS: u32 = 256;
pub const MAX_LOCAL_ACK_LEN: usize = PREFIX + HISTORY_BITS as usize / 8;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ExtendedAck<'a> {
    pub rx_bandwidth_bps: u32,
    pub ack_high: u32,
    pub ack_low: u32,
    words: &'a [u8],
}

impl<'a> ExtendedAck<'a> {
    pub fn decode(payload: &'a [u8]) -> Option<Self> {
        if payload.len() < MIN_ACK_LEN || payload.len() % 4 != 0 {
            return None;
        }
        let word = |offset| u32::from_le_bytes(payload[offset..offset + 4].try_into().unwrap());
        if word(0) != EXTENDED_ACK_CONTROL_ID {
            return None;
        }
        let (ack_high, ack_low) = (word(8), word(12));
        let span = u64::from(ack_high.checked_sub(ack_low)?) + 1;
        if span < 32 && !(span == 1 && ack_low <= 1) {
            return None;
        }
        // Ignore spare capacity and any final incomplete sequence range.
        // Use a wide span even when the supplied bounds are 0..=u32::MAX.
        let length = (span / 32) as usize * 4;
        let words = payload[PREFIX..].get(..length)?;
        Some(Self {
            rx_bandwidth_bps: word(4),
            ack_high,
            ack_low,
            words,
        })
    }

    pub fn acknowledged(&self, seq: u32) -> Option<bool> {
        let k = seq.checked_sub(self.ack_low)?;
        let byte = self.words.get((k / 8) as usize)?;
        Some(byte & (1 << (k % 8)) != 0)
    }
}

/// Retain four header histories per generation, including before the first
/// extended report arrives. Sequence zero is reserved by the channel.
#[derive(Default)]
pub struct ReceiveHistory {
    pub(super) newest: u32,
    low: u32,
    recent: [u64; 4],
}

impl ReceiveHistory {
    pub(super) fn offset(&self, seq: u32) -> Option<u32> {
        let distance = self.newest.wrapping_sub(seq);
        (self.newest != 0 && distance < 1 << 31).then_some(distance)
    }

    pub fn contains(&self, seq: u32) -> bool {
        self.offset(seq).is_some_and(|k| self.bits_at(k) & 1 != 0)
    }

    pub(super) fn bits_at(&self, k: u32) -> u64 {
        let index = (k / 64) as usize;
        let shift = k % 64;
        let Some(&first) = self.recent.get(index) else {
            return 0;
        };
        let mut bits = first >> shift;
        if shift != 0
            && let Some(next) = self.recent.get(index + 1)
        {
            bits |= next << (64 - shift);
        }
        bits
    }

    pub fn record(&mut self, seq: u32) {
        if seq == 0 {
            return;
        }
        if let Some(k) = self.offset(seq) {
            if k < HISTORY_BITS {
                self.recent[(k / 64) as usize] |= 1 << (k % 64);
                self.low = self.low.min(seq);
            }
            return;
        }
        let shift = seq.wrapping_sub(self.newest);
        if self.newest == 0 || seq < self.newest {
            self.low = seq;
        }
        self.low = self.low.max(seq.saturating_sub(HISTORY_BITS - 1));
        if shift == 1 {
            self.recent[3] = (self.recent[3] << 1) | (self.recent[2] >> 63);
            self.recent[2] = (self.recent[2] << 1) | (self.recent[1] >> 63);
            self.recent[1] = (self.recent[1] << 1) | (self.recent[0] >> 63);
            self.recent[0] = (self.recent[0] << 1) | 1;
            self.newest = seq;
            return;
        }
        let old = self.recent;
        for (index, dest) in self.recent.iter_mut().enumerate() {
            *dest = 0;
            if let Some(src) = index.checked_sub((shift / 64) as usize) {
                *dest = old[src] << (shift % 64);
                if src > 0 && shift % 64 != 0 {
                    *dest |= old[src - 1] >> (64 - shift % 64);
                }
            }
        }
        self.recent[0] |= 1;
        self.newest = seq;
    }

    /// Encode the most recent whole words fitting the supplied payload budget.
    pub fn encode_into(&self, bandwidth: u32, out: &mut [u8]) -> Option<usize> {
        if out.len() < MIN_ACK_LEN {
            return None;
        }
        let count = if self.newest == 0 {
            0
        } else {
            ((self.newest - self.low + 1).div_ceil(32) as usize).min((out.len() - PREFIX) / 4)
        };
        let span = count as u32 * 32;
        let high = self.newest.max(span);
        let low = if count == 0 { 0 } else { high - span + 1 };
        let len = PREFIX + count.max(1) * 4;
        out[..len].fill(0);
        for (dst, field) in
            out.chunks_exact_mut(4)
                .zip([EXTENDED_ACK_CONTROL_ID, bandwidth, high, low])
        {
            dst.copy_from_slice(&field.to_le_bytes());
        }
        for k in 0..span {
            if self.contains(low + k) {
                out[PREFIX + (k / 8) as usize] |= 1 << (k % 8);
            }
        }
        Some(len)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ONE: [u8; 20] = [
        0x12, 0xc2, 0x8a, 0xb1, 0, 0xfa, 0, 0, 132, 0, 0, 0, 101, 0, 0, 0, 0xef, 0xf7, 0xff, 0xff,
    ];
    const TWO: [u8; 24] = [
        0x12, 0xc2, 0x8a, 0xb1, 0x48, 0xe8, 1, 0, 64, 0, 0, 0, 1, 0, 0, 0, 0xff, 0xff, 0xff, 0xff,
        0xff, 0, 0, 0,
    ];

    #[test]
    fn clean_room_wire_examples_round_trip() {
        for (wire, rate, low, high) in [
            (ONE.as_slice(), 64000, 101, 132),
            (TWO.as_slice(), 125000, 1, 64),
        ] {
            let ack = ExtendedAck::decode(wire).unwrap();
            assert_eq!(
                (ack.rx_bandwidth_bps, ack.ack_low, ack.ack_high),
                (rate, low, high)
            );
            let mut history = ReceiveHistory::default();
            for seq in low..=high {
                let received = if low == 1 {
                    seq <= 40
                } else {
                    !matches!(seq, 105 | 112)
                };
                assert_eq!(ack.acknowledged(seq), Some(received));
                if received {
                    history.record(seq);
                }
            }
            assert_eq!(ack.acknowledged(low - 1), None);
            assert_eq!(ack.acknowledged(high + 1), None);
            let mut buf = [0xaa; MAX_LOCAL_ACK_LEN];
            let n = history.encode_into(rate, &mut buf).unwrap();
            assert_eq!(&buf[..n], wire);
            assert!(buf[n..].iter().all(|&byte| byte == 0xaa));
        }
    }

    #[test]
    fn limits_empty_ranges_and_invalid_feedback() {
        for len in 0..TWO.len() {
            assert!(ExtendedAck::decode(&TWO[..len]).is_none());
        }
        let mut buf = ONE;
        for (low, high) in [(2_u32, 1_u32), (2, 2), (7, 37), (0, u32::MAX), (1, 64)] {
            buf[8..12].copy_from_slice(&high.to_le_bytes());
            buf[12..16].copy_from_slice(&low.to_le_bytes());
            assert!(ExtendedAck::decode(&buf).is_none());
        }
        let mut history = ReceiveHistory::default();
        assert_eq!(history.encode_into(0, &mut buf[..19]), None);
        assert_eq!(history.encode_into(0, &mut buf), Some(20));
        assert_eq!(ExtendedAck::decode(&buf).unwrap().acknowledged(0), None);
        buf[8] = 1;
        buf[12] = 1;
        assert_eq!(ExtendedAck::decode(&buf).unwrap().acknowledged(1), None);
        buf[0] ^= 1;
        assert!(ExtendedAck::decode(&buf).is_none());
        for seq in 1..=132 {
            history.record(seq);
        }
        history.encode_into(0, &mut buf).unwrap();
        let ack = ExtendedAck::decode(&buf).unwrap();
        assert_eq!((ack.ack_low, ack.ack_high), (101, 132));
    }

    #[test]
    fn reordered_history_matches_a_sequence_set_through_large_gaps_and_wrap() {
        let mut history = ReceiveHistory::default();
        let mut seen = std::collections::HashSet::new();
        let mut head = u32::MAX - 100;
        for shift in [0, 1, 63, 64, 65, 127, 128, 191, 192, 255, 256, 1024] {
            head = head.wrapping_add(shift);
            for seq in [head, head.wrapping_sub(63), head.wrapping_sub(255)] {
                seen.insert(seq);
                history.record(seq);
            }
            for k in 0..=256 {
                let seq = head.wrapping_sub(k);
                assert_eq!(history.contains(seq), k < 256 && seen.contains(&seq));
            }
        }
    }
}
