//! Bounded profile-zero state prefix; no packet return, clock or callback.
//! The 32-DWORD window bound and explicit seeds are Rust policies.

const WINDOW_LIMIT: usize = 32;
const TRACKED: usize = 1024;
const RING: usize = 8;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PrefixCreateError {
    WindowLimit,
    AllocationFailed,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PrefixError {
    WindowIndex,
    TimestampIndex,
    MissingMarker,
    RingIndex,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PrefixEffect {
    None,
    Timestamp { index: usize, marker_written: bool },
    RingStored { index: usize },
    RingFull,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PrefixOutcome {
    ContinueToSelection,
    ReturnRequired(PrefixEffect),
}

/// Supplied seed is a Rust state fixture, not an observed native update producer.
pub struct PrefixSeed<'a> {
    pub threshold: u32,
    pub window_low: u32,
    pub window_high: u32,
    pub window: &'a [u32],
    pub counter_a: u32,
    pub counter_b: u32,
    pub tracking_limit: u32,
    pub ring_head: i32,
    pub ring_tail: i32,
}

pub struct MatchedPrefix {
    threshold: u32,
    window_low: u32,
    window_high: u32,
    window: Vec<u32>,
    counter_a: u32,
    counter_b: u32,
    tracking_limit: u32,
    timestamps: Vec<u32>,
    markers: Vec<Option<u8>>,
    ring: [Option<u32>; RING],
    ring_head: i32,
    ring_tail: i32,
}
impl MatchedPrefix {
    pub fn observed_initial() -> Result<Self, PrefixCreateError> {
        Self::from_seed(PrefixSeed {
            threshold: 1,
            window_low: 0,
            window_high: 0,
            window: &[],
            counter_a: 1,
            counter_b: 1,
            tracking_limit: 1,
            ring_head: 0,
            ring_tail: 0,
        })
    }
    pub fn from_seed(seed: PrefixSeed<'_>) -> Result<Self, PrefixCreateError> {
        if seed.window.len() > WINDOW_LIMIT {
            return Err(PrefixCreateError::WindowLimit);
        }
        let mut window = Vec::new();
        window
            .try_reserve_exact(seed.window.len())
            .map_err(|_| PrefixCreateError::AllocationFailed)?;
        window.extend_from_slice(seed.window);
        let mut timestamps = Vec::new();
        timestamps
            .try_reserve_exact(TRACKED)
            .map_err(|_| PrefixCreateError::AllocationFailed)?;
        timestamps.resize(TRACKED, 0);
        let mut markers = Vec::new();
        markers
            .try_reserve_exact(TRACKED)
            .map_err(|_| PrefixCreateError::AllocationFailed)?;
        markers.resize(TRACKED, None);
        Ok(Self {
            threshold: seed.threshold,
            window_low: seed.window_low,
            window_high: seed.window_high,
            window,
            counter_a: seed.counter_a,
            counter_b: seed.counter_b,
            tracking_limit: seed.tracking_limit,
            timestamps,
            markers,
            ring: [None; RING],
            ring_head: seed.ring_head,
            ring_tail: seed.ring_tail,
        })
    }
    pub fn window(&self) -> &[u32] {
        &self.window
    }
    pub fn timestamps(&self) -> &[u32] {
        &self.timestamps
    }
    pub fn markers(&self) -> &[Option<u8>] {
        &self.markers
    }
    pub fn ring(&self) -> &[Option<u32>; RING] {
        &self.ring
    }
    pub fn ring_positions(&self) -> (i32, i32) {
        (self.ring_head, self.ring_tail)
    }

    /// The two fields represent input+8 and the materialized packet getter;
    /// a real owner must derive both from its actual bytes, not guess values.
    pub fn apply(
        &mut self,
        input_field: u32,
        packet_field: u32,
        packet_timestamp: u32,
        flags: u16,
        marker: Option<u8>,
    ) -> Result<PrefixOutcome, PrefixError> {
        if input_field >= self.threshold {
            let x = input_field as i32;
            if x < self.window_low as i32 || x >= self.window_high as i32 {
                return Ok(PrefixOutcome::ContinueToSelection);
            }
            let diff = input_field.wrapping_sub(self.window_low);
            let word_index = (diff as i32) >> 5;
            let index = usize::try_from(word_index).map_err(|_| PrefixError::WindowIndex)?;
            let word = self.window.get(index).ok_or(PrefixError::WindowIndex)?;
            if word & (1_u32 << (diff & 31)) == 0 {
                return Ok(PrefixOutcome::ContinueToSelection);
            }
        }
        if packet_field < self.threshold {
            return Ok(PrefixOutcome::ReturnRequired(PrefixEffect::None));
        }
        if packet_field >= self.tracking_limit {
            let value = packet_field.wrapping_add(self.counter_a.wrapping_sub(self.counter_b));
            let adjusted = if (value as i32) < 0 {
                value.wrapping_add(1024)
            } else {
                value
            };
            let index =
                usize::try_from(adjusted as i32).map_err(|_| PrefixError::TimestampIndex)?;
            let target = self
                .timestamps
                .get_mut(index)
                .ok_or(PrefixError::TimestampIndex)?;
            *target = packet_timestamp;
            let marker_written = if flags & 0x8000 != 0 {
                let byte = marker.ok_or(PrefixError::MissingMarker)?;
                self.markers[index] = Some(byte);
                true
            } else {
                false
            };
            return Ok(PrefixOutcome::ReturnRequired(PrefixEffect::Timestamp {
                index,
                marker_written,
            }));
        }
        let head = usize::try_from(self.ring_head).map_err(|_| PrefixError::RingIndex)?;
        let tail = usize::try_from(self.ring_tail).map_err(|_| PrefixError::RingIndex)?;
        if head >= RING || tail >= RING {
            return Err(PrefixError::RingIndex);
        }
        let next = if tail + 1 < RING { tail + 1 } else { 0 };
        if next == head {
            return Ok(PrefixOutcome::ReturnRequired(PrefixEffect::RingFull));
        }
        self.ring[tail] = Some(packet_field);
        self.ring_tail = next as i32;
        Ok(PrefixOutcome::ReturnRequired(PrefixEffect::RingStored {
            index: tail,
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn seed<'a>(window: &'a [u32]) -> PrefixSeed<'a> {
        PrefixSeed {
            threshold: 1,
            window_low: 0,
            window_high: 32,
            window,
            counter_a: 1,
            counter_b: 1,
            tracking_limit: 1,
            ring_head: 0,
            ring_tail: 0,
        }
    }
    #[test]
    fn observed_initial_and_fallible_window_limit() {
        let state = MatchedPrefix::observed_initial().unwrap();
        assert!(state.window().is_empty());
        assert!(state.timestamps().iter().all(|v| *v == 0));
        assert!(state.markers().iter().all(Option::is_none));
        assert_eq!(state.ring(), &[None; 8]);
        assert_eq!(state.ring_positions(), (0, 0));
        assert!(matches!(
            MatchedPrefix::from_seed(seed(&[0; 33])),
            Err(PrefixCreateError::WindowLimit)
        ));
    }
    #[test]
    fn initial_zero_returns_and_one_continues_without_touching_unreachable_state() {
        let mut state = MatchedPrefix::observed_initial().unwrap();
        assert_eq!(
            state.apply(0, 0, 4, 0x8000, None),
            Ok(PrefixOutcome::ReturnRequired(PrefixEffect::None))
        );
        assert_eq!(
            state.apply(1, 1, 4, 0x8000, None),
            Ok(PrefixOutcome::ContinueToSelection)
        );
        assert_eq!(state.ring_positions(), (0, 0));
        assert!(state.markers().iter().all(Option::is_none));
    }
    #[test]
    fn signed_window_unsigned_threshold_bit_and_reachable_index() {
        let mut s = seed(&[1 << 5]);
        s.threshold = 1;
        s.window_low = 0x8000_0000;
        s.window_high = 0x8000_0020;
        let mut state = MatchedPrefix::from_seed(s).unwrap();
        assert_eq!(
            state.apply(0x7fff_ffff, 0, 0, 0, None),
            Ok(PrefixOutcome::ContinueToSelection)
        );
        assert_eq!(
            state.apply(0x8000_0004, 0, 0, 0, None),
            Ok(PrefixOutcome::ContinueToSelection)
        );
        assert_eq!(
            state.apply(0x8000_0005, 0, 77, 0, None),
            Ok(PrefixOutcome::ReturnRequired(PrefixEffect::None))
        );
        let mut s = seed(&[]);
        s.threshold = 0;
        s.window_high = 64;
        let mut state = MatchedPrefix::from_seed(s).unwrap();
        assert_eq!(
            state.apply(32, 0, 0, 0, None),
            Err(PrefixError::WindowIndex)
        );
    }
    #[test]
    fn timestamp_sign_adjustment_and_missing_marker_preserves_timestamp() {
        let mut s = seed(&[]);
        s.threshold = 10;
        s.tracking_limit = 1;
        s.counter_a = 0;
        s.counter_b = 2;
        let mut state = MatchedPrefix::from_seed(s).unwrap();
        // input zero reaches early; packet one plus -2 becomes -1, adjusted to 1023.
        assert_eq!(
            state.apply(0, 1, 123, 0x8000, None),
            Ok(PrefixOutcome::ReturnRequired(PrefixEffect::None))
        );
        // Keep packet above threshold and choose counter delta yielding -1.
        let mut s = seed(&[]);
        s.threshold = 10;
        s.tracking_limit = 1;
        s.counter_a = 0;
        s.counter_b = 11;
        let mut state = MatchedPrefix::from_seed(s).unwrap();
        assert_eq!(
            state.apply(0, 10, 123, 0x8000, None),
            Err(PrefixError::MissingMarker)
        );
        assert_eq!(state.timestamps()[1023], 123);
        assert_eq!(state.markers()[1023], None);
        assert_eq!(
            state.apply(0, 10, 456, 0x8000, Some(9)),
            Ok(PrefixOutcome::ReturnRequired(PrefixEffect::Timestamp {
                index: 1023,
                marker_written: true
            }))
        );
        assert_eq!(state.timestamps()[1023], 456);
        assert_eq!(state.markers()[1023], Some(9));
        let mut s = seed(&[]);
        s.threshold = 10;
        s.tracking_limit = 1;
        let mut state = MatchedPrefix::from_seed(s).unwrap();
        assert_eq!(
            state.apply(0, 1024, 44, 0, None),
            Err(PrefixError::TimestampIndex)
        );
        assert!(state.timestamps().iter().all(|v| *v == 0));
    }
    #[test]
    fn ring_wrap_full_invalid_and_storage_reuse() {
        let mut s = seed(&[]);
        s.threshold = 10;
        s.tracking_limit = 100;
        s.ring_head = 2;
        s.ring_tail = 7;
        let mut state = MatchedPrefix::from_seed(s).unwrap();
        let timestamps = state.timestamps().as_ptr();
        let markers = state.markers().as_ptr();
        assert_eq!(
            state.apply(0, 20, 0, 0, None),
            Ok(PrefixOutcome::ReturnRequired(PrefixEffect::RingStored {
                index: 7
            }))
        );
        assert_eq!(state.ring()[7], Some(20));
        assert_eq!(state.ring_positions(), (2, 0));
        assert_eq!(
            state.apply(0, 21, 0, 0, None),
            Ok(PrefixOutcome::ReturnRequired(PrefixEffect::RingStored {
                index: 0
            }))
        );
        assert_eq!(
            state.apply(0, 22, 0, 0, None),
            Ok(PrefixOutcome::ReturnRequired(PrefixEffect::RingFull))
        );
        assert_eq!(state.ring()[1], None);
        assert_eq!(state.ring_positions(), (2, 1));
        assert_eq!(state.timestamps().as_ptr(), timestamps);
        assert_eq!(state.markers().as_ptr(), markers);
        let mut bad = seed(&[]);
        bad.threshold = 10;
        bad.tracking_limit = 100;
        bad.ring_tail = 8;
        let mut state = MatchedPrefix::from_seed(bad).unwrap();
        assert_eq!(state.apply(0, 20, 0, 0, None), Err(PrefixError::RingIndex));
        assert_eq!(state.ring(), &[None; 8]);
    }
}
