//! Recovered R38/R39 post-manager hash for explicit non-null input slices.
//!
//! This models the exact table/byte/complement arithmetic, not a guessed named
//! CRC variant or authentication. Native NULL-input returns0 are outside this
//! slice API. A compile-time immutable table replaces native lazy global state
//! as Rust policy; no native initializer concurrency/lifetime is asserted.
//! Current 1.30.164289.70 arithmetic/table are independently qualified by N201
//! 0x1403c08d0 and N202 0x1403c09d0; this does not qualify native concurrency.

use crate::processed_envelope::{
    EnvelopeDecision, EnvelopeSafetyError, validate_processed_envelope,
};

const fn make_table() -> [u32; 256] {
    let mut table = [0; 256];
    let mut index = 0;
    while index < 256 {
        let mut value = (index as u32) << 24;
        let mut bit = 0;
        while bit < 8 {
            let top = value & 0x8000_0000 != 0;
            value = value.wrapping_shl(1);
            if top {
                value ^= 0x04c1_1db7;
            }
            bit += 1;
        }
        table[index] = value;
        index += 1;
    }
    table
}

const TABLE: [u32; 256] = make_table();

/// Exact recovered arithmetic for the supplied readable prefix and u32 seed.
/// Empty non-null input returns seed; the native pointer-null special case
/// is deliberately not conflated with an empty Rust slice.
pub fn processed_output_hash(input: &[u8], seed: u32) -> u32 {
    let mut state = !seed;
    for &byte in input {
        state = TABLE[(state >> 24) as usize] ^ ((state << 8) | u32::from(byte));
    }
    !state
}

/// Run the retained local envelope checks with the actual recovered hash.
/// Dispatch/Alternate remain local branch decisions, not delivered messages.
pub fn validate_processed_output(
    output: &mut [u8],
    count: u64,
    alternate_flag: bool,
) -> Result<EnvelopeDecision, EnvelopeSafetyError> {
    validate_processed_envelope(output, count, alternate_flag, processed_output_hash)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn division_reference(input: &[u8], seed: u32) -> u32 {
        let mut remainder = u64::from(!seed);
        for &byte in input {
            remainder = (remainder << 8) | u64::from(byte);
            for power in (32..40).rev() {
                if remainder & (1_u64 << power) != 0 {
                    remainder ^= 0x1_04c1_1db7_u64 << (power - 32);
                }
            }
        }
        !(remainder as u32)
    }

    #[test]
    fn table_stream_matches_independent_polynomial_division_across_seeds_and_extents() {
        let input: Vec<u8> = (0..=255).cycle().take(2048).collect();
        for seed in [0, 1, 0x1234_5678, u32::MAX] {
            for count in [0, 1, 2, 7, 8, 9, 23, 24, 31, 32, 33, 255, 256, 2047, 2048] {
                assert_eq!(
                    processed_output_hash(&input[..count], seed),
                    division_reference(&input[..count], seed)
                );
            }
        }
        assert_eq!(processed_output_hash(&[], 0x1234_5678), 0x1234_5678);
    }

    #[test]
    fn matches_retained_python_long_division_goldens() {
        // R40-hash-reference.py/json use polynomial long division, no table.
        assert_eq!(processed_output_hash(&[], 0), 0);
        assert_eq!(processed_output_hash(b"123456789", 0), 0xb995_a485);
        assert_eq!(
            processed_output_hash(b"123456789", 0x1234_5678),
            0xdbf0_353e
        );
        assert_eq!(
            processed_output_hash(&(0..=255).collect::<Vec<u8>>(), u32::MAX),
            0xc733_da32
        );
        assert_eq!(processed_output_hash(&[0xff; 33], 1), 0x3cc6_4bc4);
    }

    #[test]
    fn actual_hash_envelope_composition_keeps_native_mutation_order() {
        let mut output = [0_u8; 24];
        output[..2].copy_from_slice(&24_u16.to_le_bytes());
        let digest = processed_output_hash(&output, 0);
        assert_eq!(digest, 0xeded_3b7b);
        output[4..8].copy_from_slice(&digest.to_le_bytes());
        let original = output;
        assert_eq!(
            validate_processed_output(&mut output, 24, false),
            Ok(EnvelopeDecision::Dispatch)
        );
        assert_eq!(output, original);
        assert_eq!(
            validate_processed_output(&mut output, 24, true),
            Ok(EnvelopeDecision::Dispatch)
        );
        assert_eq!(&output[2..4], &2_u16.to_le_bytes());
        assert_eq!(
            &output[4..8],
            &digest.to_le_bytes(),
            "no recomputation after internal flag mutation"
        );
        output = original;
        output[23] ^= 1;
        assert_eq!(
            validate_processed_output(&mut output, 24, false),
            Ok(EnvelopeDecision::Discard)
        );
        assert_eq!(&output[4..8], &[0; 4]);
        assert_eq!(output[23], 1);
    }
}
