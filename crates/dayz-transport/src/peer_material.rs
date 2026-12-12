//! Bounded peer-material operation from the retained R28 bodies.
//!
//! Randomness and actual key construction are required caller-owned backend
//! operations. This does not implement a native pool, ABI, or peer association.

use std::sync::atomic::{Ordering, compiler_fence};

/// Backend outcomes distinct from the native local status values.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PeerMaterialBuildError {
    Exhausted,
    Failed,
}

/// Explicit RNG and owned-key factory; no default success is provided.
///
/// `create` owns its reservation, key creation, and failure rollback policy.
/// Backend effects and panics are not transactional guarantees of this core.
pub trait PeerMaterialFactory {
    type Key;
    fn random(&mut self, output: &mut [u8]) -> i32;
    fn create(
        &mut self,
        material: &[u8; 72],
        odd_value: u64,
    ) -> Result<Self::Key, PeerMaterialBuildError>;
}

/// Import exactly 72 caller-supplied bytes after obtaining an eight-byte opaque odd value.
///
/// The input is borrowed without making a second material copy. The output
/// slot is replaced only on success; provider side effects are not rolled back.
pub fn import_peer_material<F: PeerMaterialFactory>(
    factory: &mut F,
    input: &[u8],
    output: &mut Option<F::Key>,
) -> u32 {
    let Ok(material) = <&[u8; 72]>::try_from(input) else {
        return 4;
    };
    let mut random = [0_u8; 8];
    if factory.random(&mut random) < 0 {
        return 6;
    }
    let odd_value = u64::from_le_bytes(random) | 1;
    match factory.create(material, odd_value) {
        Ok(key) => {
            *output = Some(key);
            0
        }
        Err(PeerMaterialBuildError::Exhausted) => 2,
        Err(PeerMaterialBuildError::Failed) => 6,
    }
}

/// Owned temporary whose destructor attempts to clear its 72 material bytes.
struct TemporaryMaterial([u8; 72]);

impl Drop for TemporaryMaterial {
    fn drop(&mut self) {
        for byte in &mut self.0 {
            // SAFETY: each byte is uniquely borrowed from this live array.
            // Volatile stores and a compiler fence request clearing of this
            // array only; copies, spills, and external backend state may remain.
            unsafe { std::ptr::write_volatile(byte, 0) };
        }
        compiler_fence(Ordering::SeqCst);
    }
}

/// Generate 72 private bytes, then obtain the separate opaque odd value and create a key.
///
/// The generated temporary attempts volatile clearing on every normal return
/// and unwind. No generated serialized material is returned by this function.
pub fn generate_peer_material<F: PeerMaterialFactory>(
    factory: &mut F,
    output: &mut Option<F::Key>,
) -> u32 {
    let mut material = TemporaryMaterial([0_u8; 72]);
    if factory.random(&mut material.0) < 0 {
        return 6;
    }
    import_peer_material(factory, &material.0, output)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Debug, PartialEq, Eq)]
    struct Key {
        material: [u8; 72],
        odd_value: u64,
    }

    struct SyntheticFactory {
        calls: Vec<usize>,
        statuses: Vec<i32>,
        create_calls: usize,
        failure: Option<PeerMaterialBuildError>,
        last_odd_value: Option<u64>,
    }

    impl SyntheticFactory {
        fn new(statuses: &[i32], failure: Option<PeerMaterialBuildError>) -> Self {
            Self {
                calls: Vec::new(),
                statuses: statuses.to_vec(),
                create_calls: 0,
                failure,
                last_odd_value: None,
            }
        }
    }

    impl PeerMaterialFactory for SyntheticFactory {
        type Key = Key;
        fn random(&mut self, output: &mut [u8]) -> i32 {
            self.calls.push(output.len());
            for (index, byte) in output.iter_mut().enumerate() {
                *byte = index as u8 + 2;
            }
            self.statuses[self.calls.len() - 1]
        }
        fn create(
            &mut self,
            material: &[u8; 72],
            odd_value: u64,
        ) -> Result<Key, PeerMaterialBuildError> {
            self.create_calls += 1;
            self.last_odd_value = Some(odd_value);
            if let Some(error) = self.failure {
                return Err(error);
            }
            Ok(Key {
                material: *material,
                odd_value,
            })
        }
    }

    fn old_key() -> Key {
        Key {
            material: [0xaa; 72],
            odd_value: 99,
        }
    }

    #[test]
    fn import_rejects_wrong_length_without_rng_or_slot_change() {
        for size in [0, 71, 73] {
            let input = vec![0x77; size];
            let mut factory = SyntheticFactory::new(&[], None);
            let mut output = Some(old_key());
            assert_eq!(import_peer_material(&mut factory, &input, &mut output), 4);
            assert!(factory.calls.is_empty());
            assert_eq!(factory.create_calls, 0);
            assert_eq!(output, Some(old_key()));
        }
    }

    #[test]
    fn import_uses_signed_status_little_endian_odd_value_and_exact_material() {
        let mut input = [0_u8; 72];
        for (index, byte) in input.iter_mut().enumerate() {
            *byte = index as u8;
        }
        let mut factory = SyntheticFactory::new(&[1], None);
        let mut output = Some(old_key());
        assert_eq!(import_peer_material(&mut factory, &input, &mut output), 0);
        assert_eq!(factory.calls, [8]);
        assert_eq!(factory.create_calls, 1);
        assert_eq!(
            factory.last_odd_value,
            Some(u64::from_le_bytes([2, 3, 4, 5, 6, 7, 8, 9]) | 1)
        );
        assert_eq!(
            output,
            Some(Key {
                material: input,
                odd_value: factory.last_odd_value.unwrap()
            })
        );
    }

    #[test]
    fn import_failures_preserve_output_and_short_circuit_in_order() {
        for (statuses, failure, expected, creates) in [
            (vec![-1], None, 6, 0),
            (vec![0], Some(PeerMaterialBuildError::Exhausted), 2, 1),
            (vec![0], Some(PeerMaterialBuildError::Failed), 6, 1),
        ] {
            let mut factory = SyntheticFactory::new(&statuses, failure);
            let mut output = Some(old_key());
            assert_eq!(
                import_peer_material(&mut factory, &[0x11; 72], &mut output),
                expected
            );
            assert_eq!(factory.calls, [8]);
            assert_eq!(factory.create_calls, creates);
            assert_eq!(output, Some(old_key()));
        }
    }

    #[test]
    fn generation_failure_and_exhaustion_preserve_output_and_rng_order() {
        for (statuses, failure, expected, calls, creates) in [
            (vec![-1], None, 6, vec![72], 0),
            (vec![0, -1], None, 6, vec![72, 8], 0),
            (
                vec![0, 0],
                Some(PeerMaterialBuildError::Exhausted),
                2,
                vec![72, 8],
                1,
            ),
            (
                vec![0, 0],
                Some(PeerMaterialBuildError::Failed),
                6,
                vec![72, 8],
                1,
            ),
        ] {
            let mut factory = SyntheticFactory::new(&statuses, failure);
            let mut output = Some(old_key());
            assert_eq!(generate_peer_material(&mut factory, &mut output), expected);
            assert_eq!(factory.calls, calls);
            assert_eq!(factory.create_calls, creates);
            assert_eq!(output, Some(old_key()));
        }
    }

    #[test]
    fn generation_uses_separate_rng_calls_and_publishes_only_success() {
        let mut factory = SyntheticFactory::new(&[1, 2], None);
        let mut output = Some(old_key());
        assert_eq!(generate_peer_material(&mut factory, &mut output), 0);
        assert_eq!(factory.calls, [72, 8]);
        assert_eq!(factory.create_calls, 1);
        let key = output.expect("synthetic success");
        assert_eq!(
            key.odd_value,
            u64::from_le_bytes([2, 3, 4, 5, 6, 7, 8, 9]) | 1
        );
        assert_eq!(key.material[0], 2);
        assert_eq!(key.material[71], 73);
    }
}
