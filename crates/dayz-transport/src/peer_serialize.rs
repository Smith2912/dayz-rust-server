//! Bounded local peer-material serialization from the retained R29 body.
//!
//! The exporter is a required caller-owned operation; no key or ABI is inferred.
use std::sync::atomic::{Ordering, compiler_fence};

/// The caller count cannot safely select a prefix of the output slice.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PeerSerializeSafetyError;

struct Secret<const N: usize>([u8; N]);
impl<const N: usize> Drop for Secret<N> {
    fn drop(&mut self) {
        for byte in &mut self.0 {
            // SAFETY: each byte is uniquely borrowed from this live array.
            // This attempts to clear this owned copy, not spills or caller data.
            unsafe { std::ptr::write_volatile(byte, 0) };
        }
        compiler_fence(Ordering::SeqCst);
    }
}

/// Serialize one exported AES key and supplied local fields into 72 bytes.
///
/// The exporter receives initialized scratch and an initially zero result-size
/// field. As in the retained body, its reported size, magic and version are not
/// inspected. External callback effects and panic are not rolled back.
pub fn serialize_peer_material<F>(
    output: &mut [u8],
    count: &mut u64,
    mac: &[u8; 32],
    prefix: [u8; 4],
    counter: [u8; 4],
    export: F,
) -> Result<u32, PeerSerializeSafetyError>
where
    F: FnOnce(&mut [u8; 128], &mut u32) -> i32,
{
    let capacity = usize::try_from(*count).map_err(|_| PeerSerializeSafetyError)?;
    if capacity > output.len() {
        return Err(PeerSerializeSafetyError);
    }
    let mut scratch = Secret([0_u8; 128]);
    let mut exported_key = Secret([0_u8; 32]);
    let mut reported = 0_u32;
    if export(&mut scratch.0, &mut reported) < 0 {
        return Ok(6);
    }
    let key_len = u32::from_le_bytes([scratch.0[8], scratch.0[9], scratch.0[10], scratch.0[11]]);
    if key_len > 32 {
        return Ok(3);
    }
    let key_len = key_len as usize;
    exported_key.0[..key_len].copy_from_slice(&scratch.0[12..12 + key_len]);
    if key_len != 32 {
        return Ok(6);
    }
    if capacity < 72 {
        return Ok(3);
    }
    *count = 72;
    output[..32].copy_from_slice(&exported_key.0);
    output[32..64].copy_from_slice(mac);
    output[64..68].copy_from_slice(&prefix);
    output[68..72].copy_from_slice(&counter);
    Ok(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    fn exporter(length: u32, status: i32) -> impl FnOnce(&mut [u8; 128], &mut u32) -> i32 {
        move |scratch, reported| {
            assert!(scratch.iter().all(|&b| b == 0));
            assert_eq!(*reported, 0);
            scratch[..8].fill(0xff); // Neither header magic nor version is checked.
            scratch[8..12].copy_from_slice(&length.to_le_bytes());
            scratch[12..44].fill(0x42);
            *reported = 1; // Deliberately not the material extent.
            status
        }
    }

    #[test]
    fn success_serializes_exact_fields_and_ignores_report_header() {
        let mut output = [0xee; 75];
        let mut count = 75;
        assert_eq!(
            serialize_peer_material(
                &mut output,
                &mut count,
                &[0x22; 32],
                [1, 2, 3, 4],
                [5, 6, 7, 8],
                exporter(32, 1)
            ),
            Ok(0)
        );
        assert_eq!(count, 72);
        assert_eq!(&output[..32], &[0x42; 32]);
        assert_eq!(&output[32..64], &[0x22; 32]);
        assert_eq!(&output[64..72], &[1, 2, 3, 4, 5, 6, 7, 8]);
        assert_eq!(&output[72..], &[0xee; 3]);
    }

    #[test]
    fn status_precedence_preserves_output_and_count() {
        for (length, status, capacity, expected) in [
            (33, -1, 0, 6),
            (u32::MAX, 0, 0, 3),
            (33, 0, 0, 3),
            (0, 0, 0, 6),
            (31, 0, 0, 6),
            (32, 0, 71, 3),
            (32, -1, 72, 6),
        ] {
            let mut output = [0xee; 72];
            let mut count = capacity;
            assert_eq!(
                serialize_peer_material(
                    &mut output,
                    &mut count,
                    &[0; 32],
                    [0; 4],
                    [0; 4],
                    exporter(length, status)
                ),
                Ok(expected)
            );
            assert_eq!(count, capacity);
            assert_eq!(output, [0xee; 72]);
        }
    }

    #[test]
    fn invalid_physical_capacity_never_calls_export() {
        let mut output = [0xee; 2];
        let mut count = 3;
        let called = Cell::new(false);
        let result =
            serialize_peer_material(&mut output, &mut count, &[0; 32], [0; 4], [0; 4], |_, _| {
                called.set(true);
                0
            });
        assert_eq!(result, Err(PeerSerializeSafetyError));
        assert!(!called.get());
        assert_eq!(count, 3);
        assert_eq!(output, [0xee; 2]);
        count = u64::MAX;
        assert_eq!(
            serialize_peer_material(&mut output, &mut count, &[0; 32], [0; 4], [0; 4], |_, _| {
                called.set(true);
                0
            }),
            Err(PeerSerializeSafetyError)
        );
        assert!(!called.get());
        assert_eq!(count, u64::MAX);
    }
}
