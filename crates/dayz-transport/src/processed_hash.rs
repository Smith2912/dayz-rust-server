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

const fn make_tables() -> [[u32; 256]; 8] {
    let mut tables = [[0u32; 256]; 8];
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
        tables[0][index] = value;
        index += 1;
    }
    let mut t = 1;
    while t < 8 {
        let mut i = 0;
        while i < 256 {
            let prev = tables[t - 1][i];
            tables[t][i] = tables[0][(prev >> 24) as usize] ^ (prev << 8);
            i += 1;
        }
        t += 1;
    }
    tables
}

const TABLES: [[u32; 256]; 8] = make_tables();

#[inline(never)]
fn processed_output_hash_slice8(mut state: u32, input: &[u8]) -> u32 {
    let (chunks, mut rem) = input.as_chunks::<8>();
    for chunk in chunks {
        let w1 = u32::from_be_bytes([chunk[4], chunk[5], chunk[6], chunk[7]]);
        state = TABLES[7][(state >> 24) as usize]
            ^ TABLES[6][((state >> 16) & 0xff) as usize]
            ^ TABLES[5][((state >> 8) & 0xff) as usize]
            ^ TABLES[4][(state & 0xff) as usize]
            ^ TABLES[3][chunk[0] as usize]
            ^ TABLES[2][chunk[1] as usize]
            ^ TABLES[1][chunk[2] as usize]
            ^ TABLES[0][chunk[3] as usize]
            ^ w1;
    }
    if rem.len() >= 4 {
        let w0 = u32::from_be_bytes([rem[0], rem[1], rem[2], rem[3]]);
        state = TABLES[3][(state >> 24) as usize]
            ^ TABLES[2][((state >> 16) & 0xff) as usize]
            ^ TABLES[1][((state >> 8) & 0xff) as usize]
            ^ TABLES[0][(state & 0xff) as usize]
            ^ w0;
        rem = &rem[4..];
    }
    for &byte in rem {
        state = TABLES[0][(state >> 24) as usize] ^ ((state << 8) | u32::from(byte));
    }
    !state
}

/// Exact recovered arithmetic for the supplied readable prefix and u32 seed.
/// Empty non-null input returns seed; the native pointer-null special case
/// is deliberately not conflated with an empty Rust slice.
#[inline]
pub fn processed_output_hash(input: &[u8], seed: u32) -> u32 {
    let mut state = !seed;
    if input.len() < 8 {
        for &byte in input {
            state = TABLES[0][(state >> 24) as usize] ^ ((state << 8) | u32::from(byte));
        }
        return !state;
    }
    processed_output_hash_slice8(state, input)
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
