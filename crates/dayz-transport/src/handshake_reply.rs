//! Bounded local handshake-reply call choreography from the retained R29 body.
//! No default provider, native ABI, session state, or wire compatibility is implied.

/// The caller count cannot safely select a prefix of the output slice.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HandshakeReplySafetyError;

/// Write the local prefix and invoke the required provider once.
///
/// Provider output effects survive failure; its separate local count is
/// published only on EAX-zero success. The raw failure RAX is preserved.
pub fn local_handshake_reply<K, F>(
    key: &K,
    output: &mut [u8],
    count: &mut u64,
    provider: F,
) -> Result<u64, HandshakeReplySafetyError>
where
    F: FnOnce(&K, &mut [u8], &mut u64, u64) -> u64,
{
    let capacity = usize::try_from(*count).map_err(|_| HandshakeReplySafetyError)?;
    if capacity > output.len() {
        return Err(HandshakeReplySafetyError);
    }
    if capacity < 2 {
        return Ok(3);
    }
    output[0] = 0x30;
    output[1] = 0;
    let mut local_count = 2_u64;
    let result = provider(key, &mut output[..capacity], &mut local_count, *count);
    if result as u32 != 0 {
        return Ok(result);
    }
    *count = local_count;
    Ok(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    #[test]
    fn guard_shortage_and_invalid_capacity_do_not_call_provider() {
        let mut output = [0xee; 3];
        let mut count = 1;
        let called = Cell::new(false);
        assert_eq!(
            local_handshake_reply(&7, &mut output, &mut count, |_, _, _, _| {
                called.set(true);
                0
            }),
            Ok(3)
        );
        assert_eq!(count, 1);
        assert_eq!(output, [0xee; 3]);
        count = 4;
        assert_eq!(
            local_handshake_reply(&7, &mut output, &mut count, |_, _, _, _| {
                called.set(true);
                0
            }),
            Err(HandshakeReplySafetyError)
        );
        assert!(!called.get());
        assert_eq!(count, 4);
        assert_eq!(output, [0xee; 3]);
    }

    #[test]
    fn eax_success_publishes_actual_local_count_and_full_inputs() {
        let mut output = [0xee; 6];
        let mut count = 4;
        let calls = Cell::new(0);
        assert_eq!(
            local_handshake_reply(
                &17,
                &mut output,
                &mut count,
                |key, prefix, local, capacity| {
                    calls.set(calls.get() + 1);
                    assert_eq!(*key, 17);
                    assert_eq!(prefix, [0x30, 0, 0xee, 0xee]);
                    assert_eq!(*local, 2);
                    assert_eq!(capacity, 4);
                    prefix[2] = 0x45;
                    *local = u64::MAX; // Metadata is not indexed or silently narrowed.
                    0x1234_5678_0000_0000
                }
            ),
            Ok(0)
        );
        assert_eq!(calls.get(), 1);
        assert_eq!(count, u64::MAX);
        assert_eq!(output, [0x30, 0, 0x45, 0xee, 0xee, 0xee]);
    }

    #[test]
    fn eax_failure_preserves_full_rax_and_provider_effects() {
        let mut output = [0xee; 4];
        let mut count = 4;
        assert_eq!(
            local_handshake_reply(&(), &mut output, &mut count, |_, prefix, local, _| {
                prefix[0] = 0x99;
                *local = 1;
                0xabcd_1234_0000_0006
            }),
            Ok(0xabcd_1234_0000_0006)
        );
        assert_eq!(count, 4);
        assert_eq!(output, [0x99, 0, 0xee, 0xee]);
    }
}
