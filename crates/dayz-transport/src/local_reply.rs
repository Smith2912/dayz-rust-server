//! Local reply footer under the bounded R20 source contract.
//!
//! This is a safe Rust model of one recovered local helper, not a native ABI,
//! provider implementation, handshake encoder, or server readiness claim.

/// A caller capacity cannot safely select a prefix of the provided buffer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LocalReplySafetyError;

/// Current-build manager inner plain output (0x140901250), selected by +0x70.
/// Copies before footer-capacity/12-bit checks, retaining the copy on failure.
/// Returns inner native status 0/3/6; the outer manager maps nonzero to 2.
/// This does not select a peer, prepare a checksum, send, or admit a client.
pub fn plain_manager_output(
    input: &[u8],
    output: &mut [u8],
    count: &mut u64,
) -> Result<u32, LocalReplySafetyError> {
    let capacity = usize::try_from(*count).map_err(|_| LocalReplySafetyError)?;
    if capacity > output.len() {
        return Err(LocalReplySafetyError);
    }
    if capacity < input.len() {
        return Ok(3);
    }
    output[..input.len()].copy_from_slice(input);
    let with_footer = input.len().checked_add(2).ok_or(LocalReplySafetyError)?;
    if capacity < with_footer {
        return Ok(3);
    }
    if input.len() > 0xfff {
        return Ok(6);
    }
    output[input.len() + 1] = input.len() as u8;
    output[input.len()] = 0x60 | ((input.len() >> 8) as u8 & 0x0f);
    *count = with_footer as u64;
    Ok(0)
}

/// Invoke one opaque provider, then apply the recovered local reply footer.
///
/// The provider receives only the caller's logical-capacity prefix and a
/// separate local count initialized from `count`. Its writes are retained on
/// error; its local count is published only after both footer bytes are written.
/// `Ok` carries the modeled native return register, while `Err` is a separate
/// Rust safety rejection before the provider is called. A provider panic or
/// external side effect is outside this function's transactional guarantee.
pub fn local_reply_footer<F>(
    output: &mut [u8],
    count: &mut u64,
    provider: F,
) -> Result<u64, LocalReplySafetyError>
where
    F: FnOnce(&mut [u8], &mut u64) -> u64,
{
    let capacity = usize::try_from(*count).map_err(|_| LocalReplySafetyError)?;
    if capacity > output.len() {
        return Err(LocalReplySafetyError);
    }

    let mut local_count = *count;
    let result = provider(&mut output[..capacity], &mut local_count);
    if result as u32 != 0 {
        return Ok(result);
    }

    let with_footer = local_count.wrapping_add(2);
    if *count < with_footer {
        return Ok(3);
    }
    if local_count > 0xfff {
        return Ok(6);
    }

    // local_count <= 0xfff means conversion and addition are representable;
    // the capacity comparison proves both indices lie in the logical prefix.
    let index = usize::try_from(local_count).map_err(|_| LocalReplySafetyError)?;
    if index.checked_add(1).filter(|&i| i < capacity).is_none() {
        return Err(LocalReplySafetyError);
    }
    output[index + 1] = local_count as u8;
    output[index] = 0x10 | ((local_count >> 8) as u8 & 0x0f);
    *count = with_footer;
    Ok(0)
}

#[cfg(test)]
mod tests {
    use super::{LocalReplySafetyError, local_reply_footer};
    use std::cell::Cell;

    #[test]
    fn plain_output_round_trips_existing_receive_fallback_at_length_boundaries() {
        for size in [0, 1, 24, 32, 255, 256, 2046, 2048, 4095] {
            let input: Vec<u8> = (0..size).map(|i| (i % 251) as u8).collect();
            let mut output = vec![0xaa; size + 5];
            let mut count = (size + 2) as u64;
            assert_eq!(
                super::plain_manager_output(&input, &mut output, &mut count),
                Ok(0)
            );
            assert_eq!(count, (size + 2) as u64);
            assert_eq!(
                crate::local_receive::local_fallback_payload(&output[..count as usize]),
                Some(input.as_slice())
            );
            assert_eq!(&output[size + 2..], &[0xaa; 3]);
        }
    }

    #[test]
    fn plain_output_preserves_native_copy_and_rejection_order() {
        let input = vec![0x35; 4096];
        // No copy below input count; copy before footer/12-bit checks otherwise.
        for (capacity, status, copied) in [
            (4095, 3, false),
            (4096, 3, true),
            (4097, 3, true),
            (4098, 6, true),
        ] {
            let mut output = vec![0xaa; 4100];
            let mut count = capacity;
            assert_eq!(
                super::plain_manager_output(&input, &mut output, &mut count),
                Ok(status)
            );
            assert_eq!(count, capacity);
            assert!(
                output[..4096]
                    .iter()
                    .all(|&b| b == if copied { 0x35 } else { 0xaa })
            );
            assert_eq!(&output[4096..], &[0xaa; 4]);
        }
        let mut output = [0xaa; 4];
        let mut count = 5;
        assert_eq!(
            super::plain_manager_output(&[1], &mut output, &mut count),
            Err(LocalReplySafetyError)
        );
        assert_eq!(output, [0xaa; 4]);
        assert_eq!(count, 5);
    }

    #[test]
    fn successful_footer_covers_minimum_middle_and_maximum() {
        for (local, high, low) in [
            (0_u64, 0x10, 0x00),
            (0x123, 0x11, 0x23),
            (0xfff, 0x1f, 0xff),
        ] {
            let mut buf = vec![0xaa; local as usize + 4];
            let mut count = local + 2;
            let result = local_reply_footer(&mut buf, &mut count, |prefix, n| {
                assert_eq!(prefix.len(), local as usize + 2);
                assert_eq!(*n, local + 2);
                *n = local;
                0x1234_5678_0000_0000
            });
            assert_eq!(result, Ok(0));
            assert_eq!(count, local + 2);
            assert_eq!(&buf[local as usize..local as usize + 2], &[high, low]);
            assert_eq!(&buf[local as usize + 2..], &[0xaa, 0xaa]);
        }
    }

    #[test]
    fn publishes_provider_count_only_after_success_with_logical_prefix() {
        let mut buf = [0xaa; 10];
        let mut count = 8;
        let result = local_reply_footer(&mut buf, &mut count, |prefix, local| {
            assert_eq!(prefix.len(), 8);
            assert_eq!(*local, 8);
            prefix[0] = 0x42;
            *local = 1;
            0
        });
        assert_eq!(result, Ok(0));
        assert_eq!(count, 3);
        assert_eq!(&buf[..3], &[0x42, 0x10, 0x01]);
        assert_eq!(&buf[8..], &[0xaa, 0xaa]);
    }

    #[test]
    fn provider_error_propagates_full_rax_and_retains_partial_write() {
        let mut buf = [0xaa; 4];
        let mut count = 3;
        let result = local_reply_footer(&mut buf, &mut count, |prefix, n| {
            assert_eq!(prefix.len(), 3);
            prefix[0] = 0x5a;
            *n = u64::MAX;
            0x1234_5678_0000_0001
        });
        assert_eq!(result, Ok(0x1234_5678_0000_0001));
        assert_eq!(count, 3);
        assert_eq!(buf, [0x5a, 0xaa, 0xaa, 0xaa]);
    }

    #[test]
    fn capacity_guard_precedes_4095_limit_and_keeps_provider_writes() {
        let mut buf = vec![0xaa; 4098];
        let mut count = 4097;
        let result = local_reply_footer(&mut buf, &mut count, |prefix, n| {
            prefix[0] = 0x42;
            *n = 4096;
            0
        });
        assert_eq!(result, Ok(3));
        assert_eq!(count, 4097);
        assert_eq!(buf[0], 0x42);
        assert!(buf[4096..].iter().all(|&b| b == 0xaa));
        count = 4098;
        assert_eq!(
            local_reply_footer(&mut buf, &mut count, |_, n| {
                *n = 4096;
                0
            }),
            Ok(6)
        );
        assert_eq!(count, 4098);
        assert!(buf[4096..].iter().all(|&b| b == 0xaa));
    }

    #[test]
    fn wrapping_guard_preserves_order_without_indexing() {
        let mut buf = [0xaa; 1];
        let mut zero = 0;
        assert_eq!(
            local_reply_footer(&mut buf, &mut zero, |_, n| {
                *n = u64::MAX;
                0
            }),
            Ok(3)
        );
        assert_eq!(zero, 0);
        assert_eq!(
            local_reply_footer(&mut buf, &mut zero, |_, n| {
                *n = u64::MAX - 1;
                0
            }),
            Ok(6)
        );
        assert_eq!(zero, 0);
        let mut one = 1;
        assert_eq!(
            local_reply_footer(&mut buf, &mut one, |_, n| {
                *n = u64::MAX;
                0
            }),
            Ok(6)
        );
        assert_eq!(one, 1);
        assert_eq!(buf, [0xaa]);
    }

    #[test]
    fn invalid_capacity_rejects_before_provider_and_preserves_inputs() {
        let mut buf = [0x7a; 2];
        let mut count = 3;
        let called = Cell::new(false);
        assert_eq!(
            local_reply_footer(&mut buf, &mut count, |_, _| {
                called.set(true);
                0
            }),
            Err(LocalReplySafetyError)
        );
        assert!(!called.get());
        assert_eq!(count, 3);
        assert_eq!(buf, [0x7a; 2]);
        count = u64::MAX;
        assert_eq!(
            local_reply_footer(&mut buf, &mut count, |_, _| {
                called.set(true);
                0
            }),
            Err(LocalReplySafetyError)
        );
        assert!(!called.get());
        assert_eq!(count, u64::MAX);
        assert_eq!(buf, [0x7a; 2]);
    }
}
