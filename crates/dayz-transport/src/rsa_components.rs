//! Bounded public-component parser for the retained R30 input body.
//!
//! Record availability and actual SDK import belong to the caller. This module
//! does not infer peer ownership, a native ABI, or a complete network frame.

/// A native-accepted mathematical layout cannot fit the bounded Rust scratch.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RsaComponentsSafetyError {
    ScratchExtent,
}

fn component_extent(
    n: u64,
    exponent: u32,
    modulus: u32,
) -> Result<Option<usize>, RsaComponentsSafetyError> {
    if n <= 8 || u64::from(exponent) + 8 + u64::from(modulus) != n {
        return Ok(None);
    }
    if exponent.wrapping_add(modulus) >= 1001 {
        return Ok(None);
    }
    let actual = u64::from(exponent) + u64::from(modulus);
    if actual > 1000 {
        return Err(RsaComponentsSafetyError::ScratchExtent);
    }
    Ok(Some(actual as usize))
}

/// Construct a bounded public blob from supplied local component bytes.
///
/// `Ok(None)` models the retained invalid-input branch. `ScratchExtent` is an
/// additional Rust safety error, not a native return. No nonempty component or
/// key-validity policy is added; the independent SDK import remains the caller's.
pub fn public_blob_from_components(
    input: &[u8],
    blob: &mut [u8; 1024],
) -> Result<Option<usize>, RsaComponentsSafetyError> {
    if input.len() <= 8 {
        return Ok(None);
    }
    let exponent = u32::from_be_bytes([input[0], input[1], input[2], input[3]]);
    let modulus = u32::from_be_bytes([input[4], input[5], input[6], input[7]]);
    let n = u64::try_from(input.len()).map_err(|_| RsaComponentsSafetyError::ScratchExtent)?;
    let Some(extent) = component_extent(n, exponent, modulus)? else {
        return Ok(None);
    };
    blob[..4].copy_from_slice(b"RSA1");
    blob[4..8].copy_from_slice(&2048_u32.to_le_bytes());
    blob[8..12].copy_from_slice(&exponent.to_le_bytes());
    blob[12..16].copy_from_slice(&modulus.to_le_bytes());
    blob[16..24].fill(0);
    blob[24..24 + extent].copy_from_slice(&input[8..]);
    Ok(Some(24 + extent))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exact_public_header_and_component_bytes() {
        let input = [0, 0, 0, 3, 0, 0, 0, 2, 1, 0, 1, 0xab, 0xcd];
        let mut blob = [0xee; 1024];
        assert_eq!(public_blob_from_components(&input, &mut blob), Ok(Some(29)));
        assert_eq!(&blob[..8], &[b'R', b'S', b'A', b'1', 0, 8, 0, 0]);
        assert_eq!(&blob[8..16], &[3, 0, 0, 0, 2, 0, 0, 0]);
        assert_eq!(&blob[16..24], &[0; 8]);
        assert_eq!(&blob[24..29], &[1, 0, 1, 0xab, 0xcd]);
        assert_eq!(blob[29], 0xee);
    }

    #[test]
    fn accepts_empty_component_but_not_empty_total_or_bad_lengths() {
        let mut blob = [0xee; 1024];
        assert_eq!(public_blob_from_components(&[0; 8], &mut blob), Ok(None));
        assert_eq!(blob, [0xee; 1024]);
        assert_eq!(
            public_blob_from_components(&[0, 0, 0, 0, 0, 0, 0, 1, 0xab], &mut blob),
            Ok(Some(25))
        );
        assert_eq!(blob[24], 0xab);
        let original = blob;
        assert_eq!(
            public_blob_from_components(&[0, 0, 0, 1, 0, 0, 0, 1, 0xab], &mut blob),
            Ok(None)
        );
        assert_eq!(blob, original);
    }

    #[test]
    fn native_wrapping_predicate_precedes_rust_scratch_rejection() {
        assert_eq!(component_extent(1008, 400, 600), Ok(Some(1000)));
        assert_eq!(component_extent(1009, 400, 601), Ok(None));
        // Native widened total matches, but its u32 sum wraps below 1001.
        assert_eq!(
            component_extent(8 + u64::from(u32::MAX) + 1, u32::MAX, 1),
            Err(RsaComponentsSafetyError::ScratchExtent)
        );
        assert_eq!(component_extent(9, u32::MAX, 1), Ok(None));
    }
}
