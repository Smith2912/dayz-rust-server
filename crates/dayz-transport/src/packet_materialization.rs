//! Bounded owned packet bytes and current-build materialization effects.
//!
//! Allocation limits and bounds are Rust safety policy, not native pool parity.
const HEADER: usize = 24;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PacketCreateError {
    CapacityOverflow,
    CapacityLimit,
    AllocationFailed,
}
#[derive(Debug, PartialEq, Eq)]
pub enum MaterializeError<E> {
    ShortSource,
    InvalidDeclaredCount,
    Clock(E),
}

/// Rust bounds policy for normal-path outbound buffer construction.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OutboundPayloadError {
    LengthOverflow,
    CountOutOfRange,
    CapacityExceeded,
}

/// Rust preconditions for the recovered peer's 2048-byte checksum path.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PacketChecksumError {
    InvalidDeclaredCount,
    PeerCapacityExceeded,
}

/// Required caller-owned clock; no implicit successful clock implementation.
pub trait PacketClock {
    type Error;
    fn elapsed_micros(&mut self) -> Result<u64, Self::Error>;
}

pub struct PacketBuffer {
    buffer: Vec<u8>,
    used: usize,
    timestamps: [u64; 2],
}
impl PacketBuffer {
    pub fn try_new(requested_count: usize, max_capacity: usize) -> Result<Self, PacketCreateError> {
        let capacity = requested_count
            .checked_add(HEADER)
            .ok_or(PacketCreateError::CapacityOverflow)?;
        if capacity > max_capacity {
            return Err(PacketCreateError::CapacityLimit);
        }
        let mut buffer = Vec::new();
        buffer
            .try_reserve_exact(capacity)
            .map_err(|_| PacketCreateError::AllocationFailed)?;
        buffer.resize(capacity, 0);
        let mut packet = Self {
            buffer,
            used: 0,
            timestamps: [0, 0],
        };
        packet.reset();
        Ok(packet)
    }

    /// Clear the owned extent and initialize the observed header fields.
    pub fn reset(&mut self) {
        self.buffer.fill(0);
        self.buffer[..2].copy_from_slice(&(HEADER as u16).to_le_bytes());
        self.buffer[12..16].copy_from_slice(&1_u32.to_le_bytes());
        self.used = HEADER;
        self.timestamps = [0, 0];
    }

    /// Clear only the 24-byte header prefix and initialize the observed header fields.
    /// Hot outbound callers that overwrite the payload via `set_outbound_payload`
    /// avoid zeroing the entire backing buffer.
    #[inline]
    pub fn reset_header(&mut self) {
        self.buffer[..HEADER].fill(0);
        self.buffer[..2].copy_from_slice(&(HEADER as u16).to_le_bytes());
        self.buffer[12..16].copy_from_slice(&1_u32.to_le_bytes());
        self.used = HEADER;
        self.timestamps = [0, 0];
    }

    /// Validate first, then copy and publish used count before sampling the clock.
    /// Clock errors retain the new bytes/count and the previous timestamps.
    pub fn materialize<C: PacketClock>(
        &mut self,
        source: &[u8],
        clock: &mut C,
    ) -> Result<(), MaterializeError<C::Error>> {
        if source.len() < HEADER {
            return Err(MaterializeError::ShortSource);
        }
        let count = usize::from(u16::from_le_bytes([source[0], source[1]]));
        if count < HEADER || count > source.len() || count > self.buffer.len() {
            return Err(MaterializeError::InvalidDeclaredCount);
        }
        self.buffer[..count].copy_from_slice(&source[..count]);
        self.used = count;
        let elapsed = clock.elapsed_micros().map_err(MaterializeError::Clock)?;
        self.timestamps = [elapsed, elapsed];
        Ok(())
    }
    /// Apply the observed low-word header mask. This only changes buffer bytes.
    pub fn apply_outbound_flags(&mut self, mask: u16, value: u16) {
        let old = u16::from_le_bytes([self.buffer[2], self.buffer[3]]);
        let flags = (old & (mask | 0x25c0)) | (value & 0xda3f);
        self.buffer[2..4].copy_from_slice(&flags.to_le_bytes());
    }

    /// Copy a normal-path payload, with Rust bounds checked before any mutation.
    /// The native diagnostic/clamp branch and subsequent context dispatch are not modeled.
    pub fn set_outbound_payload(&mut self, payload: &[u8]) -> Result<(), OutboundPayloadError> {
        let used = payload
            .len()
            .checked_add(HEADER)
            .ok_or(OutboundPayloadError::LengthOverflow)?;
        u32::try_from(payload.len()).map_err(|_| OutboundPayloadError::CountOutOfRange)?;
        u32::try_from(used).map_err(|_| OutboundPayloadError::CountOutOfRange)?;
        if used > self.buffer.len() {
            return Err(OutboundPayloadError::CapacityExceeded);
        }
        self.buffer[HEADER..used].copy_from_slice(payload);
        self.used = used;
        let header_length = used.min(u16::MAX as usize) as u16;
        self.buffer[..2].copy_from_slice(&header_length.to_le_bytes());
        Ok(())
    }

    /// Publish channel fields for the full 64-bit history format.
    pub fn set_outbound_channel_state(&mut self, sequence: u32, acknowledgment: u32, history: u64) {
        self.buffer[8..12].copy_from_slice(&sequence.to_le_bytes());
        self.buffer[12..16].copy_from_slice(&acknowledgment.to_le_bytes());
        self.buffer[16..24].copy_from_slice(&history.to_le_bytes());
    }

    /// Prepare the current peer's checksum before manager output.
    /// Bounds are Rust policy; this performs no send or context selection.
    pub fn prepare_peer_checksum(&mut self) -> Result<u32, PacketChecksumError> {
        let count = usize::from(u16::from_le_bytes([self.buffer[0], self.buffer[1]]));
        if count < HEADER || count != self.used {
            return Err(PacketChecksumError::InvalidDeclaredCount);
        }
        if count > 2048 {
            return Err(PacketChecksumError::PeerCapacityExceeded);
        }
        self.buffer[4..8].fill(0);
        let hash = crate::processed_hash::processed_output_hash(&self.buffer[..count], 0);
        self.buffer[4..8].copy_from_slice(&hash.to_le_bytes());
        Ok(hash)
    }

    pub fn bytes(&self) -> &[u8] {
        &self.buffer[..self.used]
    }
    pub fn storage(&self) -> &[u8] {
        &self.buffer
    }
    pub fn capacity(&self) -> usize {
        self.buffer.len()
    }
    pub fn used(&self) -> usize {
        self.used
    }
    pub fn timestamps(&self) -> [u64; 2] {
        self.timestamps
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QpcClockError {
    FrequencyQuery(Option<i32>),
    CounterQuery(Option<i32>),
    ZeroFrequency,
    InvalidCounter,
    CounterRegression,
    OutOfRange,
}

// Separate checked policy from the Windows API for independent vectors.
#[cfg(any(windows, test))]
fn scale_counter(base: i64, current: i64, frequency: i64) -> Result<u64, QpcClockError> {
    if frequency <= 0 {
        return Err(QpcClockError::ZeroFrequency);
    }
    if base < 0 || current < 0 {
        return Err(QpcClockError::InvalidCounter);
    }
    let delta = current
        .checked_sub(base)
        .ok_or(QpcClockError::CounterRegression)?;
    if delta < 0 {
        return Err(QpcClockError::CounterRegression);
    }
    let micros = (delta as f64 / frequency as f64) * 1_000_000.0;
    if !micros.is_finite() || !(0.0..18_446_744_073_709_551_616.0).contains(&micros) {
        return Err(QpcClockError::OutOfRange);
    }
    Ok(micros as u64)
}

#[cfg(any(windows, test))]
struct QpcBasis {
    frequency: i64,
    base: i64,
    previous: i64,
}

#[cfg(any(windows, test))]
impl QpcBasis {
    fn sample(&mut self, current: i64) -> Result<u64, QpcClockError> {
        if current < self.previous {
            return Err(QpcClockError::CounterRegression);
        }
        let micros = scale_counter(self.base, current, self.frequency)?;
        self.previous = current;
        Ok(micros)
    }
}

#[cfg(target_os = "linux")]
#[derive(Default)]
pub struct QpcClock(Option<std::time::Instant>);
#[cfg(target_os = "linux")]
impl QpcClock {
    pub fn new() -> Self {
        Self::default()
    }
}
#[cfg(target_os = "linux")]
impl PacketClock for QpcClock {
    type Error = QpcClockError;
    fn elapsed_micros(&mut self) -> Result<u64, Self::Error> {
        self.0
            .get_or_insert_with(std::time::Instant::now)
            .elapsed()
            .as_micros()
            .try_into()
            .map_err(|_| QpcClockError::OutOfRange)
    }
}

/// Caller-owned, lazy Windows QPC clock. No API call occurs in `new`.
#[cfg(windows)]
pub struct QpcClock {
    basis: Option<QpcBasis>,
}
#[cfg(windows)]
impl QpcClock {
    pub fn new() -> Self {
        Self { basis: None }
    }
}
#[cfg(windows)]
impl Default for QpcClock {
    fn default() -> Self {
        Self::new()
    }
}
#[cfg(windows)]
impl PacketClock for QpcClock {
    type Error = QpcClockError;
    fn elapsed_micros(&mut self) -> Result<u64, Self::Error> {
        use windows_sys::Win32::System::Performance::{
            QueryPerformanceCounter, QueryPerformanceFrequency,
        };
        if self.basis.is_none() {
            let mut frequency = 0_i64;
            // SAFETY: each API receives a valid pointer to a uniquely borrowed i64.
            if unsafe { QueryPerformanceFrequency(&mut frequency) } == 0 {
                return Err(QpcClockError::FrequencyQuery(
                    std::io::Error::last_os_error().raw_os_error(),
                ));
            }
            if frequency <= 0 {
                return Err(QpcClockError::ZeroFrequency);
            }
            let mut base = 0_i64;
            // SAFETY: base points to live writable storage for the duration of the call.
            if unsafe { QueryPerformanceCounter(&mut base) } == 0 {
                return Err(QpcClockError::CounterQuery(
                    std::io::Error::last_os_error().raw_os_error(),
                ));
            }
            if base < 0 {
                return Err(QpcClockError::InvalidCounter);
            }
            self.basis = Some(QpcBasis {
                frequency,
                base,
                previous: base,
            });
        }
        let mut current = 0_i64;
        // SAFETY: current points to live writable storage for the duration of the call.
        if unsafe { QueryPerformanceCounter(&mut current) } == 0 {
            return Err(QpcClockError::CounterQuery(
                std::io::Error::last_os_error().raw_os_error(),
            ));
        }
        self.basis
            .as_mut()
            .expect("basis initialized above")
            .sample(current)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn peer_checksum_plain_output_and_receive_validation_compose() {
        use crate::processed_envelope::EnvelopeDecision;
        for count in [24, 32, 255, 256, 2046, 2048] {
            let mut packet = PacketBuffer::try_new(count, count + HEADER).unwrap();
            let payload: Vec<u8> = (0..count - HEADER).map(|i| (i % 251) as u8).collect();
            packet.set_outbound_payload(&payload).unwrap();
            packet.buffer[4..8].fill(0xaa);
            let timestamps = packet.timestamps();
            let tail = packet.storage()[count..].to_vec();
            let first = packet.prepare_peer_checksum().unwrap();
            assert_eq!(packet.prepare_peer_checksum(), Ok(first));
            assert_eq!(packet.timestamps(), timestamps);
            assert_eq!(&packet.storage()[count..], tail);
            let mut output = vec![0; count + 2];
            let mut produced = output.len() as u64;
            assert_eq!(
                crate::local_reply::plain_manager_output(
                    packet.bytes(),
                    &mut output,
                    &mut produced
                ),
                Ok(0)
            );
            let mut received =
                crate::local_receive::local_fallback_payload(&output[..produced as usize])
                    .unwrap()
                    .to_vec();
            assert_eq!(received, packet.bytes());
            assert_eq!(
                crate::processed_hash::validate_processed_output(
                    &mut received,
                    count as u64,
                    false
                ),
                Ok(EnvelopeDecision::Dispatch)
            );
            received[count - 1] ^= 1;
            assert_eq!(
                crate::processed_hash::validate_processed_output(
                    &mut received,
                    count as u64,
                    false
                ),
                Ok(EnvelopeDecision::Discard)
            );
        }
    }

    #[test]
    fn peer_checksum_rejects_unsafe_extents_without_mutation() {
        let mut packet = PacketBuffer::try_new(2049, 2073).unwrap();
        packet
            .set_outbound_payload(&vec![0x35; 2049 - HEADER])
            .unwrap();
        let saved = packet.storage().to_vec();
        assert_eq!(
            packet.prepare_peer_checksum(),
            Err(PacketChecksumError::PeerCapacityExceeded)
        );
        assert_eq!(packet.storage(), saved);
        for declared in [0_u16, 23, 24, 2048] {
            packet.buffer[..2].copy_from_slice(&declared.to_le_bytes());
            let saved = packet.storage().to_vec();
            assert_eq!(
                packet.prepare_peer_checksum(),
                Err(PacketChecksumError::InvalidDeclaredCount)
            );
            assert_eq!(packet.storage(), saved);
        }
    }
    struct Clock {
        calls: usize,
        result: Result<u64, &'static str>,
    }
    impl PacketClock for Clock {
        type Error = &'static str;
        fn elapsed_micros(&mut self) -> Result<u64, Self::Error> {
            self.calls += 1;
            self.result
        }
    }
    fn input(physical: usize, declared: u16, fill: u8) -> Vec<u8> {
        let mut data = vec![fill; physical];
        data[..2].copy_from_slice(&declared.to_le_bytes());
        data
    }

    #[test]
    fn outbound_masks_and_payload_preserve_unrelated_state() {
        let mut packet = PacketBuffer::try_new(16, 40).unwrap();
        let mut clock = Clock {
            calls: 0,
            result: Ok(77),
        };
        let mut source = input(40, 40, 0xa5);
        source[2..4].copy_from_slice(&0x96a5u16.to_le_bytes());
        packet.materialize(&source, &mut clock).unwrap();
        let pointer = packet.storage().as_ptr();
        let original = packet.storage().to_vec();
        // Fixed vectors from the native mask, applied in sequence from 0x96a5.
        for (mask, value, expected) in [
            (0, 0, 0x0480),
            (0xffff, 0xffff, 0xdebf),
            (0x1234, 0x5678, 0x56bc),
        ] {
            packet.apply_outbound_flags(mask, value);
            assert_eq!(
                u16::from_le_bytes(packet.storage()[2..4].try_into().unwrap()),
                expected
            );
        }
        let flags = packet.storage()[2..4].to_vec();
        packet.set_outbound_payload(&[1, 2, 3]).unwrap();
        assert_eq!(packet.used(), 27);
        assert_eq!(&packet.bytes()[..2], &27u16.to_le_bytes());
        assert_eq!(&packet.bytes()[2..4], flags);
        assert_eq!(&packet.bytes()[4..24], &original[4..24]);
        assert_eq!(&packet.bytes()[24..], &[1, 2, 3]);
        assert_eq!(packet.timestamps(), [77, 77]);
        assert_eq!(packet.storage().as_ptr(), pointer);
        assert_eq!(packet.storage()[27], 0xa5);
        packet.set_outbound_payload(&[]).unwrap();
        assert_eq!(packet.used(), 24);
        assert_eq!(&packet.bytes()[..2], &24u16.to_le_bytes());
        assert_eq!(packet.storage()[24], 1);
        assert_eq!(packet.timestamps(), [77, 77]);
    }
    #[test]
    fn outbound_overcapacity_preserves_prior_flag_effect_and_extent() {
        let mut packet = PacketBuffer::try_new(2, 26).unwrap();
        packet.apply_outbound_flags(0xffff, 0xffff);
        let before = packet.storage().to_vec();
        let used = packet.used();
        let ptr = packet.storage().as_ptr();
        assert_eq!(
            packet.set_outbound_payload(&[1, 2, 3]),
            Err(OutboundPayloadError::CapacityExceeded)
        );
        assert_eq!(packet.storage(), before);
        assert_eq!(packet.used(), used);
        assert_eq!(packet.storage().as_ptr(), ptr);
    }
    #[test]
    fn outbound_header_length_saturates_without_changing_used() {
        let mut packet = PacketBuffer::try_new(65512, 65536).unwrap();
        let ptr = packet.storage().as_ptr();
        let payload = vec![0x71; 65512];
        packet.set_outbound_payload(&payload).unwrap();
        assert_eq!(packet.used(), 65536);
        assert_eq!(&packet.bytes()[..2], &u16::MAX.to_le_bytes());
        assert_eq!(&packet.bytes()[24..], payload);
        assert_eq!(packet.storage().as_ptr(), ptr);
    }

    #[test]
    fn qpc_regression_preserves_previous_sample_and_can_recover() {
        let mut basis = QpcBasis {
            frequency: 1_000_000,
            base: 100,
            previous: 100,
        };
        assert_eq!(basis.sample(200), Ok(100));
        assert_eq!(basis.sample(150), Err(QpcClockError::CounterRegression));
        assert_eq!(basis.previous, 200);
        assert_eq!(basis.sample(199), Err(QpcClockError::CounterRegression));
        assert_eq!(basis.sample(200), Ok(100));
        assert_eq!(basis.sample(201), Ok(101));
    }

    #[test]
    fn qpc_regression_after_copy_retains_packet_extent_and_old_timestamps() {
        struct Sequence {
            basis: QpcBasis,
            counters: std::array::IntoIter<i64, 3>,
        }
        impl PacketClock for Sequence {
            type Error = QpcClockError;
            fn elapsed_micros(&mut self) -> Result<u64, Self::Error> {
                self.basis.sample(self.counters.next().unwrap())
            }
        }
        let mut clock = Sequence {
            basis: QpcBasis {
                frequency: 1_000_000,
                base: 100,
                previous: 100,
            },
            counters: [200, 150, 201].into_iter(),
        };
        let mut packet = PacketBuffer::try_new(8, 32).unwrap();
        packet.materialize(&input(24, 24, 1), &mut clock).unwrap();
        assert_eq!(packet.timestamps(), [100, 100]);
        let changed = input(32, 32, 2);
        assert_eq!(
            packet.materialize(&changed, &mut clock),
            Err(MaterializeError::Clock(QpcClockError::CounterRegression))
        );
        assert_eq!(packet.bytes(), changed);
        assert_eq!(packet.used(), 32);
        assert_eq!(packet.timestamps(), [100, 100]);
        assert_eq!(clock.basis.previous, 200);
        packet.materialize(&input(24, 24, 3), &mut clock).unwrap();
        assert_eq!(packet.used(), 24);
        assert_eq!(packet.timestamps(), [101, 101]);
    }
    #[test]
    fn reset_header_and_creation_bounds() {
        assert!(matches!(
            PacketBuffer::try_new(usize::MAX, usize::MAX),
            Err(PacketCreateError::CapacityOverflow)
        ));
        assert!(matches!(
            PacketBuffer::try_new(1, 24),
            Err(PacketCreateError::CapacityLimit)
        ));
        let mut packet = PacketBuffer::try_new(8, 32).unwrap();
        assert_eq!(packet.capacity(), 32);
        assert_eq!(packet.used(), 24);
        assert_eq!(packet.timestamps(), [0, 0]);
        let mut expected = [0; 32];
        expected[0] = 24;
        expected[12] = 1;
        assert_eq!(packet.storage(), expected);
        let mut clock = Clock {
            calls: 0,
            result: Ok(19),
        };
        packet.materialize(&input(32, 32, 7), &mut clock).unwrap();
        packet.reset();
        assert_eq!(packet.storage(), expected);
        assert_eq!(packet.used(), 24);
        assert_eq!(packet.timestamps(), [0, 0]);
        packet.materialize(&input(32, 32, 9), &mut clock).unwrap();
        packet.reset_header();
        assert_eq!(&packet.storage()[..24], &expected[..24]);
        assert_eq!(&packet.storage()[24..], &[9; 8]);
        assert_eq!(packet.used(), 24);
        assert_eq!(packet.timestamps(), [0, 0]);
    }
    #[test]
    fn invalid_input_has_no_effect_and_does_not_call_clock() {
        let mut packet = PacketBuffer::try_new(8, 32).unwrap();
        let mut clock = Clock {
            calls: 0,
            result: Ok(9),
        };
        let before = packet.storage().to_vec();
        assert_eq!(
            packet.materialize(&[0; 23], &mut clock),
            Err(MaterializeError::ShortSource)
        );
        for source in [input(24, 23, 1), input(24, 25, 1), input(40, 33, 1)] {
            assert_eq!(
                packet.materialize(&source, &mut clock),
                Err(MaterializeError::InvalidDeclaredCount)
            );
        }
        assert_eq!(packet.storage(), before);
        assert_eq!(packet.used(), 24);
        assert_eq!(packet.timestamps(), [0, 0]);
        assert_eq!(clock.calls, 0);
    }
    #[test]
    fn exact_copy_shorter_than_source_tail_and_reuse_stay_in_place() {
        let mut packet = PacketBuffer::try_new(16, 40).unwrap();
        let pointer = packet.storage().as_ptr();
        let capacity = packet.capacity();
        let mut clock = Clock {
            calls: 0,
            result: Ok(42),
        };
        packet
            .materialize(&input(40, 40, 0xa5), &mut clock)
            .unwrap();
        let shorter = input(40, 24, 0x32);
        packet.materialize(&shorter, &mut clock).unwrap();
        assert_eq!(packet.bytes(), &shorter[..24]);
        assert_eq!(&packet.storage()[24..], &[0xa5; 16]);
        assert_eq!(packet.used(), 24);
        assert_eq!(packet.timestamps(), [42, 42]);
        assert_eq!(clock.calls, 2);
        assert_eq!(packet.storage().as_ptr(), pointer);
        assert_eq!(packet.capacity(), capacity);
    }
    #[test]
    fn clock_failure_retains_new_copy_and_old_timestamps() {
        let mut packet = PacketBuffer::try_new(8, 32).unwrap();
        let mut clock = Clock {
            calls: 0,
            result: Ok(17),
        };
        packet.materialize(&input(24, 24, 1), &mut clock).unwrap();
        clock.result = Err("clock");
        let next = input(32, 32, 3);
        assert_eq!(
            packet.materialize(&next, &mut clock),
            Err(MaterializeError::Clock("clock"))
        );
        assert_eq!(packet.bytes(), &next);
        assert_eq!(packet.used(), 32);
        assert_eq!(packet.timestamps(), [17, 17]);
        assert_eq!(clock.calls, 2);
    }
    #[test]
    fn qpc_scaling_independent_vectors_and_rejections() {
        assert_eq!(scale_counter(100, 1600, 1000), Ok(1_500_000));
        assert_eq!(scale_counter(123, 124, 3), Ok(333_333));
        assert_eq!(
            scale_counter(0, 9_007_199_254_740_992, 1_000_000),
            Ok(9_007_199_254_740_992)
        );
        assert_eq!(
            scale_counter(0, i64::MAX, 1),
            Err(QpcClockError::OutOfRange)
        );
        assert_eq!(
            scale_counter(10, 9, 1),
            Err(QpcClockError::CounterRegression)
        );
        assert_eq!(scale_counter(-1, 1, 1), Err(QpcClockError::InvalidCounter));
        assert_eq!(scale_counter(0, 1, 0), Err(QpcClockError::ZeroFrequency));
    }
    #[cfg(windows)]
    #[test]
    fn windows_qpc_is_lazy_and_monotonic_for_two_samples() {
        let mut clock = QpcClock::new();
        assert!(clock.basis.is_none());
        let first = clock.elapsed_micros().unwrap();
        let second = clock.elapsed_micros().unwrap();
        assert!(clock.basis.is_some());
        assert!(second >= first);
    }
}
