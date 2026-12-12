//! Bounded Rust model of the recovered local RSA public-key producer.
//!
//! The exporter is supplied by the caller; this module does not implement a
//! native handle, key generation, handshake, socket, or provider ABI.

use crate::local_reply::{LocalReplySafetyError, local_reply_footer};

/// Fixed native export scratch capacity modeled by this helper.
pub const EXPORT_SCRATCH_BYTES: usize = 1024;

/// Rust safety rejections, distinct from native status codes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RsaPublicSafetyError {
    /// Caller count cannot select a valid prefix of the output slice.
    InvalidCapacity,
    /// Header-derived component bytes extend beyond the fixed scratch buffer.
    MalformedExport,
}

/// Produce the recovered local exponent/modulus layout from one opaque export.
///
/// The exporter receives initialized scratch and an initially zero result-size
/// field. Its reported size is deliberately ignored as in the recovered body.
/// Provider panic and external side effects are outside transactional guarantees.
pub fn export_rsa_public<F>(
    output: &mut [u8],
    count: &mut u64,
    exporter: F,
) -> Result<u32, RsaPublicSafetyError>
where
    F: FnOnce(&mut [u8; EXPORT_SCRATCH_BYTES], &mut u32) -> i32,
{
    let capacity = usize::try_from(*count).map_err(|_| RsaPublicSafetyError::InvalidCapacity)?;
    if capacity > output.len() {
        return Err(RsaPublicSafetyError::InvalidCapacity);
    }

    let mut scratch = [0_u8; EXPORT_SCRATCH_BYTES];
    let mut reported_size = 0_u32;
    if exporter(&mut scratch, &mut reported_size) < 0 {
        return Ok(6);
    }
    let exponent_len = u32::from_le_bytes([scratch[8], scratch[9], scratch[10], scratch[11]]);
    let modulus_len = u32::from_le_bytes([scratch[12], scratch[13], scratch[14], scratch[15]]);
    let required = 8_u64 + u64::from(exponent_len) + u64::from(modulus_len);
    if *count < required {
        return Ok(3);
    }

    let source_end = 24_u64 + u64::from(exponent_len) + u64::from(modulus_len);
    if source_end > EXPORT_SCRATCH_BYTES as u64 {
        return Err(RsaPublicSafetyError::MalformedExport);
    }
    // The preceding checks establish both source and destination bounds.
    let exp = usize::try_from(exponent_len).map_err(|_| RsaPublicSafetyError::MalformedExport)?;
    let source_end =
        usize::try_from(source_end).map_err(|_| RsaPublicSafetyError::MalformedExport)?;
    let destination_end =
        usize::try_from(required).map_err(|_| RsaPublicSafetyError::InvalidCapacity)?;
    let exponent_be = exponent_len.to_be_bytes();
    let modulus_be = modulus_len.to_be_bytes();
    *count = required;
    output[3] = exponent_be[3];
    output[0] = exponent_be[0];
    output[1] = exponent_be[1];
    output[2] = exponent_be[2];
    output[4] = modulus_be[0];
    output[5] = modulus_be[1];
    output[7] = modulus_be[3];
    output[6] = modulus_be[2];
    output[8..8 + exp].copy_from_slice(&scratch[24..24 + exp]);
    output[8 + exp..destination_end].copy_from_slice(&scratch[24 + exp..source_end]);
    Ok(0)
}

/// Distinguishes producer and footer safety rejections from native return codes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RsaPublicReplyError {
    Producer(RsaPublicSafetyError),
    Footer(LocalReplySafetyError),
}

/// Compose the local RSA public producer with the local reply footer.
///
/// The exporter runs at most once. Producer output is retained if the footer
/// subsequently reports insufficient capacity. No wire compatibility is implied.
pub fn local_rsa_public_reply<F>(
    output: &mut [u8],
    count: &mut u64,
    exporter: F,
) -> Result<u64, RsaPublicReplyError>
where
    F: FnOnce(&mut [u8; EXPORT_SCRATCH_BYTES], &mut u32) -> i32,
{
    let mut producer_error = None;
    let result = local_reply_footer(output, count, |prefix, local_count| {
        match export_rsa_public(prefix, local_count, exporter) {
            Ok(code) => u64::from(code),
            Err(error) => {
                producer_error = Some(error);
                // Private stop marker prevents the footer from committing.
                1
            }
        }
    })
    .map_err(RsaPublicReplyError::Footer)?;
    if let Some(error) = producer_error {
        return Err(RsaPublicReplyError::Producer(error));
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    fn export_example(scratch: &mut [u8; EXPORT_SCRATCH_BYTES], reported: &mut u32) -> i32 {
        assert_eq!(*reported, 0);
        assert!(scratch.iter().all(|&v| v == 0));
        scratch[8..12].copy_from_slice(&3_u32.to_le_bytes());
        scratch[12..16].copy_from_slice(&2_u32.to_le_bytes());
        scratch[24..29].copy_from_slice(&[1, 0, 1, 0xab, 0xcd]);
        *reported = 1; // The recovered operation does not consult this value.
        0
    }

    #[test]
    fn known_components_and_positive_status_are_encoded() {
        for status in [0, 1] {
            let mut output = [0xee; 16];
            let mut count = 16;
            assert_eq!(
                export_rsa_public(&mut output, &mut count, |scratch, reported| {
                    export_example(scratch, reported);
                    status
                }),
                Ok(0)
            );
            assert_eq!(count, 13);
            assert_eq!(
                &output[..13],
                &[0, 0, 0, 3, 0, 0, 0, 2, 1, 0, 1, 0xab, 0xcd]
            );
            assert_eq!(&output[13..], &[0xee; 3]);
        }
    }

    #[test]
    fn negative_status_and_capacity_rejection_preserve_output_and_count() {
        let mut output = [0x77; 12];
        let mut count = 12;
        assert_eq!(
            export_rsa_public(&mut output, &mut count, |scratch, reported| {
                export_example(scratch, reported);
                -1
            }),
            Ok(6)
        );
        assert_eq!(count, 12);
        assert_eq!(output, [0x77; 12]);
        assert_eq!(
            export_rsa_public(&mut output, &mut count, export_example),
            Ok(3)
        );
        assert_eq!(count, 12);
        assert_eq!(output, [0x77; 12]);
        let called = Cell::new(false);
        count = 13;
        assert_eq!(
            export_rsa_public(&mut output, &mut count, |_, _| {
                called.set(true);
                0
            }),
            Err(RsaPublicSafetyError::InvalidCapacity)
        );
        assert!(!called.get());
        assert_eq!(count, 13);
        assert_eq!(output, [0x77; 12]);
    }

    #[test]
    fn malformed_source_check_follows_native_capacity_check() {
        let mut output = [0x77; 1009];
        let malformed = |scratch: &mut [u8; EXPORT_SCRATCH_BYTES], _: &mut u32| {
            scratch[8..12].copy_from_slice(&1001_u32.to_le_bytes());
            0
        };
        let mut count = 1008;
        assert_eq!(export_rsa_public(&mut output, &mut count, malformed), Ok(3));
        assert_eq!(count, 1008);
        assert_eq!(output, [0x77; 1009]);
        count = 1009;
        assert_eq!(
            export_rsa_public(&mut output, &mut count, malformed),
            Err(RsaPublicSafetyError::MalformedExport)
        );
        assert_eq!(count, 1009);
        assert_eq!(output, [0x77; 1009]);
    }

    #[test]
    fn length_arithmetic_does_not_wrap_at_u32_width() {
        let mut output = [0x77; 32];
        let mut count = 32;
        let result = export_rsa_public(&mut output, &mut count, |scratch, _| {
            scratch[8..12].copy_from_slice(&u32::MAX.to_le_bytes());
            scratch[12..16].copy_from_slice(&u32::MAX.to_le_bytes());
            0
        });
        assert_eq!(result, Ok(3));
        assert_eq!(count, 32);
        assert_eq!(output, [0x77; 32]);
    }

    #[test]
    fn maximum_scratch_payload_uses_all_1000_bytes() {
        let mut output = [0; 1008];
        let mut count = 1008;
        assert_eq!(
            export_rsa_public(&mut output, &mut count, |scratch, result| {
                assert_eq!(*result, 0);
                scratch[8..12].copy_from_slice(&400_u32.to_le_bytes());
                scratch[12..16].copy_from_slice(&600_u32.to_le_bytes());
                scratch[24..424].fill(0x12);
                scratch[424..].fill(0x34);
                *result = u32::MAX;
                0
            }),
            Ok(0)
        );
        assert_eq!(count, 1008);
        assert_eq!(&output[..8], &[0, 0, 1, 0x90, 0, 0, 2, 0x58]);
        assert!(output[8..408].iter().all(|&b| b == 0x12));
        assert!(output[408..].iter().all(|&b| b == 0x34));
    }

    #[test]
    fn composition_success_and_footer_shortage_preserve_producer_writes() {
        let mut output = [0xee; 15];
        let mut count = 15;
        let called = Cell::new(0);
        assert_eq!(
            local_rsa_public_reply(&mut output, &mut count, |scratch, result| {
                called.set(called.get() + 1);
                export_example(scratch, result)
            }),
            Ok(0)
        );
        assert_eq!(called.get(), 1);
        assert_eq!(count, 15);
        assert_eq!(&output[13..15], &[0x10, 0x0d]);
        output.fill(0xee);
        count = 13;
        assert_eq!(
            local_rsa_public_reply(&mut output, &mut count, |scratch, result| {
                called.set(called.get() + 1);
                export_example(scratch, result)
            }),
            Ok(3)
        );
        assert_eq!(called.get(), 2);
        assert_eq!(count, 13);
        assert_eq!(
            &output[..13],
            &[0, 0, 0, 3, 0, 0, 0, 2, 1, 0, 1, 0xab, 0xcd]
        );
        assert_eq!(&output[13..], &[0xee; 2]);
    }

    #[test]
    fn composition_returns_native_exporter_error_without_footer() {
        let mut output = [0x77; 16];
        let mut count = 16;
        let called = Cell::new(0);
        let result = local_rsa_public_reply(&mut output, &mut count, |scratch, _| {
            called.set(called.get() + 1);
            scratch[0] = 0xab;
            -1
        });
        assert_eq!(result, Ok(6));
        assert_eq!(called.get(), 1);
        assert_eq!(count, 16);
        assert_eq!(output, [0x77; 16]);
    }

    #[test]
    fn composition_preserves_typed_errors_and_invocation_count() {
        let mut output = [0x77; 1009];
        let mut count = 1009;
        let called = Cell::new(0);
        let malformed = |scratch: &mut [u8; EXPORT_SCRATCH_BYTES], _: &mut u32| {
            called.set(called.get() + 1);
            scratch[8..12].copy_from_slice(&1001_u32.to_le_bytes());
            0
        };
        assert_eq!(
            local_rsa_public_reply(&mut output, &mut count, malformed),
            Err(RsaPublicReplyError::Producer(
                RsaPublicSafetyError::MalformedExport
            ))
        );
        assert_eq!(called.get(), 1);
        assert_eq!(count, 1009);
        assert_eq!(output, [0x77; 1009]);
        count = 1010;
        assert_eq!(
            local_rsa_public_reply(&mut output, &mut count, |_, _| {
                called.set(called.get() + 1);
                0
            }),
            Err(RsaPublicReplyError::Footer(LocalReplySafetyError))
        );
        assert_eq!(called.get(), 1);
        assert_eq!(count, 1010);
        assert_eq!(output, [0x77; 1009]);
    }
}
