//! Bounded outbound byte/control flow from retained R30 instructions.
//!
//! The caller supplies all real block and MAC operations; no default crypto,
//! key derivation, native record layout, or wire-packet claim is supplied.
use crate::receive_transform::{ReceiveCryptoBackend, ReceiveTransformParameters};

/// Additional Rust boundary failures, distinct from native local statuses.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SendTransformError {
    InvalidLength,
    InvalidCapacity,
    LengthOverflow,
}

/// Required block backend plus the separately unresolved output-MAC operation.
pub trait SendCryptoBackend: ReceiveCryptoBackend {
    fn output_mac(&mut self, input: &[u8], output: &mut [u8; 32], count: &mut u64) -> u8;
}

// Preserve the native wrapping comparison before the extra Rust overflow guard.
fn expanded_count(length: u64, capacity: u64) -> Result<Option<u64>, SendTransformError> {
    if capacity < length.wrapping_add(40) {
        return Ok(None);
    }
    length
        .checked_add(40)
        .map(Some)
        .ok_or(SendTransformError::LengthOverflow)
}

/// Transform caller bytes in place and append the local state and MAC tail.
///
/// State advances before native zero/capacity checks. The shortened-or-expanded
/// count, output and backend partial effects are never transactionally restored.
/// A backend panic or external side effect is outside this function's guarantees.
pub fn transform_send<B: SendCryptoBackend>(
    backend: &mut B,
    parameters: &ReceiveTransformParameters,
    state: &mut u64,
    buffer: &mut [u8],
    count: &mut u64,
    capacity: u64,
) -> Result<u32, SendTransformError> {
    let length = usize::try_from(*count).map_err(|_| SendTransformError::InvalidLength)?;
    if length > buffer.len() {
        return Err(SendTransformError::InvalidLength);
    }
    let cap = usize::try_from(capacity).map_err(|_| SendTransformError::InvalidCapacity)?;
    if cap > buffer.len() {
        return Err(SendTransformError::InvalidCapacity);
    }
    *state = (*state >> 1)
        ^ if *state & 1 != 0 {
            0xd800_0000_0000_0000
        } else {
            0
        };
    if length == 0 {
        return Ok(4);
    }
    let Some(expanded) = expanded_count(*count, capacity)? else {
        return Ok(3);
    };
    let total = usize::try_from(expanded).map_err(|_| SendTransformError::LengthOverflow)?;
    let hash_end = length
        .checked_add(8)
        .ok_or(SendTransformError::LengthOverflow)?;
    if total > cap || hash_end > total || total - hash_end != 32 {
        return Err(SendTransformError::LengthOverflow);
    }
    let state_bytes = state.to_le_bytes();
    buffer[length..hash_end].copy_from_slice(&state_bytes);
    *count = expanded;
    let mut counter = u32::from_be_bytes(parameters.counter);
    let mut offset = 0;
    while offset < length {
        let mut block = [0_u8; 16];
        block[..4].copy_from_slice(&parameters.prefix);
        block[4..12].copy_from_slice(&state_bytes);
        block[12..].copy_from_slice(&counter.to_be_bytes());
        counter = counter.wrapping_add(1);
        let result = backend.encrypt_block(&mut block);
        if result.status < 0 || result.bytes != 16 {
            return Ok(6);
        }
        let size = (length - offset).min(16);
        for (byte, key) in buffer[offset..offset + size].iter_mut().zip(block) {
            *byte ^= key;
        }
        offset += size;
    }
    let (message, tail) = buffer.split_at_mut(hash_end);
    let mac: &mut [u8; 32] = (&mut tail[..32])
        .try_into()
        .map_err(|_| SendTransformError::LengthOverflow)?;
    let mut mac_count = 32;
    let status = backend.output_mac(message, mac, &mut mac_count);
    Ok(if status != 0 && mac_count == 32 { 0 } else { 6 })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::receive_transform::CryptoResult;

    struct Synthetic {
        blocks: Vec<[u8; 16]>,
        mac_calls: usize,
        hash_input: Vec<u8>,
        fail_block: Option<usize>,
        block_bytes: u32,
        block_status: i32,
        mac_result: u8,
        mac_count: u64,
    }
    impl Synthetic {
        fn new() -> Self {
            Self {
                blocks: Vec::new(),
                mac_calls: 0,
                hash_input: Vec::new(),
                fail_block: None,
                block_bytes: 16,
                block_status: 0,
                mac_result: 1,
                mac_count: 32,
            }
        }
    }
    impl ReceiveCryptoBackend for Synthetic {
        fn digest(&mut self, _: &[u8], _: &mut [u8; 32]) -> CryptoResult {
            panic!("send must not call receive digest")
        }
        fn encrypt_block(&mut self, block: &mut [u8; 16]) -> CryptoResult {
            self.blocks.push(*block);
            block.fill(0xa5);
            CryptoResult {
                status: if self.fail_block == Some(self.blocks.len()) {
                    -1
                } else {
                    self.block_status
                },
                bytes: self.block_bytes,
            }
        }
    }
    impl SendCryptoBackend for Synthetic {
        fn output_mac(&mut self, input: &[u8], output: &mut [u8; 32], count: &mut u64) -> u8 {
            self.mac_calls += 1;
            self.hash_input.extend_from_slice(input);
            assert_eq!(*count, 32);
            output[..3].copy_from_slice(&[0x11, 0x22, 0x33]);
            *count = self.mac_count;
            self.mac_result
        }
    }
    fn params() -> ReceiveTransformParameters {
        ReceiveTransformParameters {
            prefix: [1, 2, 3, 4],
            counter: [0xff; 4],
        }
    }

    #[test]
    fn physical_guards_precede_state_and_native_guards_advance_it() {
        let mut backend = Synthetic::new();
        let mut buffer = [0x55; 42];
        let mut count = 43;
        let mut state = 1;
        assert_eq!(
            transform_send(
                &mut backend,
                &params(),
                &mut state,
                &mut buffer,
                &mut count,
                42
            ),
            Err(SendTransformError::InvalidLength)
        );
        assert_eq!(state, 1);
        assert_eq!(count, 43);
        assert_eq!(buffer, [0x55; 42]);
        count = 1;
        assert_eq!(
            transform_send(
                &mut backend,
                &params(),
                &mut state,
                &mut buffer,
                &mut count,
                43
            ),
            Err(SendTransformError::InvalidCapacity)
        );
        assert_eq!(state, 1);
        count = 0;
        assert_eq!(
            transform_send(
                &mut backend,
                &params(),
                &mut state,
                &mut buffer,
                &mut count,
                42
            ),
            Ok(4)
        );
        assert_eq!(state, 0xd800_0000_0000_0000);
        assert_eq!(count, 0);
        assert_eq!(buffer, [0x55; 42]);
        count = 3;
        state = 2;
        assert_eq!(
            transform_send(
                &mut backend,
                &params(),
                &mut state,
                &mut buffer,
                &mut count,
                42
            ),
            Ok(3)
        );
        assert_eq!(state, 1);
        assert_eq!(count, 3);
        assert_eq!(buffer, [0x55; 42]);
        assert!(backend.blocks.is_empty());
        assert_eq!(backend.mac_calls, 0);
    }

    #[test]
    fn wrapping_comparison_precedes_extra_overflow_guard() {
        assert_eq!(expanded_count(u64::MAX, 38), Ok(None));
        assert_eq!(
            expanded_count(u64::MAX, 39),
            Err(SendTransformError::LengthOverflow)
        );
    }

    #[test]
    fn blocks_state_tail_and_mac_input_follow_exact_order() {
        let mut backend = Synthetic::new();
        let mut buffer = [0x33; 76];
        let mut count = 33;
        let mut state = 1;
        assert_eq!(
            transform_send(
                &mut backend,
                &params(),
                &mut state,
                &mut buffer,
                &mut count,
                76
            ),
            Ok(0)
        );
        let next = 0xd800_0000_0000_0000_u64;
        assert_eq!(state, next);
        assert_eq!(count, 73);
        assert_eq!(backend.blocks.len(), 3);
        for (idx, counter) in [[0xff; 4], [0; 4], [0, 0, 0, 1]].iter().enumerate() {
            assert_eq!(&backend.blocks[idx][..4], &[1, 2, 3, 4]);
            assert_eq!(&backend.blocks[idx][4..12], &next.to_le_bytes());
            assert_eq!(&backend.blocks[idx][12..], counter);
        }
        assert!(buffer[..33].iter().all(|&b| b == (0x33 ^ 0xa5)));
        assert_eq!(&buffer[33..41], &next.to_le_bytes());
        assert_eq!(backend.hash_input, buffer[..41]);
        assert_eq!(&buffer[41..44], &[0x11, 0x22, 0x33]);
        assert_eq!(&buffer[73..], &[0x33; 3]);
        assert_eq!(backend.mac_calls, 1);
    }

    #[test]
    fn positive_block_status_and_nonzero_mac_byte_succeed() {
        let mut backend = Synthetic::new();
        backend.block_status = 1;
        backend.mac_result = 2;
        let mut buffer = [0x33; 41];
        let mut count = 1;
        let mut state = 2;
        assert_eq!(
            transform_send(
                &mut backend,
                &params(),
                &mut state,
                &mut buffer,
                &mut count,
                41
            ),
            Ok(0)
        );
        assert_eq!(count, 41);
        assert_eq!(state, 1);
        assert_eq!(&buffer[9..12], &[0x11, 0x22, 0x33]);
    }

    #[test]
    fn later_block_failure_retains_earlier_xor_and_expanded_count() {
        let mut backend = Synthetic::new();
        backend.fail_block = Some(2);
        let mut buffer = [0x33; 73];
        let mut count = 33;
        let mut state = 2;
        assert_eq!(
            transform_send(
                &mut backend,
                &params(),
                &mut state,
                &mut buffer,
                &mut count,
                73
            ),
            Ok(6)
        );
        assert_eq!(state, 1);
        assert_eq!(count, 73);
        assert_eq!(&buffer[33..41], &1_u64.to_le_bytes());
        assert!(buffer[..16].iter().all(|&b| b == (0x33 ^ 0xa5)));
        assert_eq!(&buffer[16..33], &[0x33; 17]);
        assert_eq!(backend.mac_calls, 0);
    }

    #[test]
    fn block_length_and_mac_failures_keep_direct_output_effects() {
        let mut backend = Synthetic::new();
        backend.block_bytes = 15;
        let mut buffer = [0x33; 41];
        let mut count = 1;
        let mut state = 2;
        assert_eq!(
            transform_send(
                &mut backend,
                &params(),
                &mut state,
                &mut buffer,
                &mut count,
                41
            ),
            Ok(6)
        );
        assert_eq!(buffer[0], 0x33);
        assert_eq!(count, 41);
        assert_eq!(backend.mac_calls, 0);
        for (result, mac_count) in [(0, 32), (1, 31)] {
            let mut backend = Synthetic::new();
            backend.mac_result = result;
            backend.mac_count = mac_count;
            let mut buffer = [0x33; 41];
            let mut count = 1;
            let mut state = 2;
            assert_eq!(
                transform_send(
                    &mut backend,
                    &params(),
                    &mut state,
                    &mut buffer,
                    &mut count,
                    41
                ),
                Ok(6)
            );
            assert_eq!(state, 1);
            assert_eq!(count, 41);
            assert_eq!(buffer[0], 0x33 ^ 0xa5);
            assert_eq!(&buffer[9..12], &[0x11, 0x22, 0x33]);
            assert_eq!(backend.mac_calls, 1);
        }
    }
}
