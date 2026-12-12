//! Bounded post-manager envelope checks from the retained R35 callback.
//!
//! The hash operation is required caller-supplied behavior; this module does
//! not define the hash, perform a service callback, or qualify wire framing.

/// The local branch selected after envelope checks, not an acceptance claim.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EnvelopeDecision {
    Dispatch,
    Alternate,
    Discard,
}

/// Additional Rust physical storage and logical-length checks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EnvelopeSafetyError {
    HeaderStorage,
    InvalidLength,
}

/// Validate one supplied manager output using the required hash operation.
///
/// On a matching bounded branch, the saved DWORD is zeroed before hashing.
/// It is restored only on a hash match; mismatch leaves it zero. Hash callback
/// panic or external side effects are not rolled back. No service is invoked.
pub fn validate_processed_envelope<F>(
    output: &mut [u8],
    count: u64,
    alternate_flag: bool,
    hash: F,
) -> Result<EnvelopeDecision, EnvelopeSafetyError>
where
    F: FnOnce(&[u8], u32) -> u32,
{
    if output.len() < 2 {
        return Err(EnvelopeSafetyError::HeaderStorage);
    }
    let length = usize::try_from(count).map_err(|_| EnvelopeSafetyError::InvalidLength)?;
    if length > output.len() {
        return Err(EnvelopeSafetyError::InvalidLength);
    }
    let first_word = u16::from_le_bytes([output[0], output[1]]);
    if u64::from(first_word) != count || count < 24 {
        return Ok(if count <= 2048 {
            EnvelopeDecision::Alternate
        } else {
            EnvelopeDecision::Discard
        });
    }
    if count > 2048 {
        return Ok(EnvelopeDecision::Discard);
    }

    let saved = [output[4], output[5], output[6], output[7]];
    let expected = u32::from_le_bytes(saved);
    output[4..8].fill(0);
    if hash(&output[..length], 0) != expected {
        return Ok(EnvelopeDecision::Discard);
    }
    if alternate_flag {
        let flags = u16::from_le_bytes([output[2], output[3]]) | 2;
        output[2..4].copy_from_slice(&flags.to_le_bytes());
    }
    output[4..8].copy_from_slice(&saved);
    Ok(EnvelopeDecision::Dispatch)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    fn frame(count: usize, flags: u16, saved: u32) -> Vec<u8> {
        let mut output = vec![0x5a; count.max(2)];
        output[..2].copy_from_slice(&(count as u16).to_le_bytes());
        if count >= 8 {
            output[2..4].copy_from_slice(&flags.to_le_bytes());
            output[4..8].copy_from_slice(&saved.to_le_bytes());
        }
        output
    }

    #[test]
    fn physical_guards_precede_header_and_hash() {
        let called = Cell::new(false);
        let mut short = [0xaa; 1];
        assert_eq!(
            validate_processed_envelope(&mut short, 2, false, |_, _| {
                called.set(true);
                0
            }),
            Err(EnvelopeSafetyError::HeaderStorage)
        );
        assert_eq!(short, [0xaa]);
        let mut output = [0xaa; 2];
        assert_eq!(
            validate_processed_envelope(&mut output, 3, false, |_, _| {
                called.set(true);
                0
            }),
            Err(EnvelopeSafetyError::InvalidLength)
        );
        assert_eq!(
            validate_processed_envelope(&mut output, u64::MAX, false, |_, _| {
                called.set(true);
                0
            }),
            Err(EnvelopeSafetyError::InvalidLength)
        );
        assert!(!called.get());
        assert_eq!(output, [0xaa; 2]);
    }

    #[test]
    fn zero_one_and_23_take_alternate_using_real_header_storage() {
        for count in [0_usize, 1, 23] {
            let mut output = frame(count, 0, 0);
            let original = output.clone();
            assert_eq!(
                validate_processed_envelope(&mut output, count as u64, true, |_, _| panic!(
                    "alternate must not hash"
                )),
                Ok(EnvelopeDecision::Alternate)
            );
            assert_eq!(output, original);
        }
    }

    #[test]
    fn matching_24_hash_sees_zero_field_exact_span_and_seed() {
        let mut output = frame(24, 0x1234, 0x7856_3412);
        let original = output.clone();
        let calls = Cell::new(0);
        assert_eq!(
            validate_processed_envelope(&mut output, 24, false, |bytes, seed| {
                calls.set(calls.get() + 1);
                assert_eq!(seed, 0);
                assert_eq!(bytes.len(), 24);
                assert_eq!(&bytes[4..8], &[0; 4]);
                assert_eq!(&bytes[2..4], &0x1234_u16.to_le_bytes());
                0x7856_3412
            }),
            Ok(EnvelopeDecision::Dispatch)
        );
        assert_eq!(calls.get(), 1);
        assert_eq!(output, original);
    }

    #[test]
    fn mismatch_keeps_zero_field_and_never_changes_flags() {
        let mut output = frame(24, 0x1200, 0x7856_3412);
        let mut expected = output.clone();
        expected[4..8].fill(0);
        assert_eq!(
            validate_processed_envelope(&mut output, 24, true, |_, _| 9),
            Ok(EnvelopeDecision::Discard)
        );
        assert_eq!(output, expected);
    }

    #[test]
    fn matching_flag_is_added_after_single_hash_and_saved_field_restored() {
        let mut output = frame(24, 0x1200, 0x7856_3412);
        let calls = Cell::new(0);
        assert_eq!(
            validate_processed_envelope(&mut output, 24, true, |bytes, _| {
                calls.set(calls.get() + 1);
                assert_eq!(&bytes[2..4], &0x1200_u16.to_le_bytes());
                assert_eq!(&bytes[4..8], &[0; 4]);
                0x7856_3412
            }),
            Ok(EnvelopeDecision::Dispatch)
        );
        assert_eq!(calls.get(), 1);
        assert_eq!(&output[2..4], &0x1202_u16.to_le_bytes());
        assert_eq!(&output[4..8], &0x7856_3412_u32.to_le_bytes());
    }

    #[test]
    fn max_and_full_count_boundaries_do_not_truncate() {
        let mut maximum = frame(2048, 0, 7);
        assert_eq!(
            validate_processed_envelope(&mut maximum, 2048, false, |bytes, _| {
                assert_eq!(bytes.len(), 2048);
                7
            }),
            Ok(EnvelopeDecision::Dispatch)
        );
        let mut mismatch = frame(2048, 0, 7);
        mismatch[0] = 1;
        assert_eq!(
            validate_processed_envelope(&mut mismatch, 2048, false, |_, _| panic!(
                "alternate must not hash"
            )),
            Ok(EnvelopeDecision::Alternate)
        );
        let mut over = frame(2049, 0, 7);
        let original = over.clone();
        assert_eq!(
            validate_processed_envelope(&mut over, 2049, true, |_, _| panic!(
                "oversize must not hash"
            )),
            Ok(EnvelopeDecision::Discard)
        );
        assert_eq!(over, original);
        let mut full = frame(65560, 0, 7);
        let original = full.clone();
        assert_eq!(u16::from_le_bytes([full[0], full[1]]), 24);
        assert_eq!(
            validate_processed_envelope(&mut full, 65560, true, |_, _| panic!(
                "full count must not hash"
            )),
            Ok(EnvelopeDecision::Discard)
        );
        assert_eq!(full, original);
    }
}
