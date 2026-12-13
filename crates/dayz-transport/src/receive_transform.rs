//! Bounded local receive transform from the retained N4 body.
//!
//! All cryptographic operations are supplied by an explicit backend. This
//! module supplies no default keys, lookup, packet framing, or native ABI.

/// Signed backend status and output size from one completed operation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CryptoResult {
    pub status: i32,
    pub bytes: u32,
}

/// Required owner of the digest and block operations.
///
/// Implementations perform the actual cryptographic work and retain their own
/// lifecycle and key ownership. There is no default success implementation.
pub trait ReceiveCryptoBackend {
    fn digest(&mut self, input: &[u8], output: &mut [u8; 32]) -> CryptoResult;
    fn encrypt_block(&mut self, block: &mut [u8; 16]) -> CryptoResult;

    /// XOR `payload` in place with the AES-CTR keystream derived from
    /// `prefix || state_bytes || (start_counter + i).to_be_bytes()`.
    ///
    /// The default implementation delegates block-by-block to `encrypt_block`,
    /// preserving exact call order and partial-effect semantics for mock and
    /// fallback backends.
    fn xor_ctr_stream(
        &mut self,
        prefix: [u8; 4],
        state_bytes: [u8; 8],
        start_counter: u32,
        payload: &mut [u8],
    ) -> bool {
        let mut counter = start_counter;
        let mut offset = 0;
        while offset < payload.len() {
            let mut block = [0_u8; 16];
            block[..4].copy_from_slice(&prefix);
            block[4..12].copy_from_slice(&state_bytes);
            block[12..].copy_from_slice(&counter.to_be_bytes());
            counter = counter.wrapping_add(1);
            let encrypted = self.encrypt_block(&mut block);
            if encrypted.status < 0 || encrypted.bytes != 16 {
                return false;
            }
            let size = (payload.len() - offset).min(16);
            for (byte, key) in payload[offset..offset + size].iter_mut().zip(block) {
                *byte ^= key;
            }
            offset += size;
        }
        true
    }
}

/// Independently supplied record bytes used in each local block.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReceiveTransformParameters {
    pub prefix: [u8; 4],
    /// Initial big-endian counter bytes, not a mutable record field.
    pub counter: [u8; 4],
}

/// The caller's count cannot safely describe the supplied physical buffer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReceiveTransformError {
    InvalidLength,
}

/// Verify and transform a bounded local buffer using the supplied backend.
///
/// The shortened count is published before verification. A later backend error
/// keeps that count and any already-XORed chunks; the trailing bytes remain in
/// the physical buffer. Statuses are local return values, not authentication or
/// complete wire-protocol claims. Backend panic/external effects are not rolled back.
pub fn transform_receive<B: ReceiveCryptoBackend>(
    backend: &mut B,
    parameters: &ReceiveTransformParameters,
    buffer: &mut [u8],
    count: &mut u64,
) -> Result<u32, ReceiveTransformError> {
    let length = usize::try_from(*count).map_err(|_| ReceiveTransformError::InvalidLength)?;
    if length > buffer.len() {
        return Err(ReceiveTransformError::InvalidLength);
    }
    if length < 41 {
        return Ok(4);
    }

    let payload_len = length - 40;
    let mut trailer = [0_u8; 8];
    trailer.copy_from_slice(&buffer[payload_len..payload_len + 8]);
    *count = payload_len as u64;

    // Native BCryptHashData receives ULONG; retain the observed truncation.
    let hash_len = ((length - 32) as u32) as usize;
    let mut digest = [0_u8; 32];
    let hash = backend.digest(&buffer[..hash_len], &mut digest);
    if hash.status < 0 || hash.bytes != 32 {
        return Ok(6);
    }
    if digest != buffer[length - 32..length] {
        return Ok(4);
    }

    let counter = u32::from_be_bytes(parameters.counter);
    if !backend.xor_ctr_stream(parameters.prefix, trailer, counter, &mut buffer[..payload_len]) {
        return Ok(6);
    }
    Ok(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    struct SyntheticBackend {
        digest: [u8; 32],
        digest_result: CryptoResult,
        block_result: CryptoResult,
        fail_at: Option<usize>,
        calls: Vec<&'static str>,
        hashed: Vec<u8>,
        blocks: Vec<[u8; 16]>,
    }

    impl SyntheticBackend {
        fn new(digest: [u8; 32]) -> Self {
            Self {
                digest,
                digest_result: CryptoResult {
                    status: 0,
                    bytes: 32,
                },
                block_result: CryptoResult {
                    status: 0,
                    bytes: 16,
                },
                fail_at: None,
                calls: Vec::new(),
                hashed: Vec::new(),
                blocks: Vec::new(),
            }
        }
    }

    impl ReceiveCryptoBackend for SyntheticBackend {
        fn digest(&mut self, input: &[u8], output: &mut [u8; 32]) -> CryptoResult {
            self.calls.push("digest");
            self.hashed.extend_from_slice(input);
            *output = self.digest;
            self.digest_result
        }

        fn encrypt_block(&mut self, block: &mut [u8; 16]) -> CryptoResult {
            self.calls.push("block");
            self.blocks.push(*block);
            block.fill(0xa5);
            if self.fail_at == Some(self.blocks.len()) {
                CryptoResult {
                    status: -1,
                    bytes: 16,
                }
            } else {
                self.block_result
            }
        }
    }

    fn sample(payload_len: usize) -> Vec<u8> {
        let mut data = vec![0x33; payload_len];
        data.extend_from_slice(&[0x10, 0x21, 0x32, 0x43, 0x54, 0x65, 0x76, 0x87]);
        data.extend_from_slice(&[0x44; 32]);
        data
    }

    fn params(counter: [u8; 4]) -> ReceiveTransformParameters {
        ReceiveTransformParameters {
            prefix: [0x91, 0x82, 0x73, 0x64],
            counter,
        }
    }

    #[test]
    fn guards_reject_before_backend_or_mutation() {
        let mut backend = SyntheticBackend::new([0x44; 32]);
        let mut data = [0x77; 41];
        let mut count = 40;
        assert_eq!(
            transform_receive(&mut backend, &params([0; 4]), &mut data, &mut count),
            Ok(4)
        );
        assert_eq!(count, 40);
        assert_eq!(data, [0x77; 41]);
        count = 42;
        assert_eq!(
            transform_receive(&mut backend, &params([0; 4]), &mut data, &mut count),
            Err(ReceiveTransformError::InvalidLength)
        );
        assert_eq!(count, 42);
        count = u64::MAX;
        assert_eq!(
            transform_receive(&mut backend, &params([0; 4]), &mut data, &mut count),
            Err(ReceiveTransformError::InvalidLength)
        );
        assert_eq!(count, u64::MAX);
        assert_eq!(data, [0x77; 41]);
        assert!(backend.calls.is_empty());
    }

    #[test]
    fn verified_blocks_use_exact_layout_counter_wrap_and_tail() {
        let mut data = sample(33);
        let original = data.clone();
        let mut count = data.len() as u64;
        let mut backend = SyntheticBackend::new([0x44; 32]);
        assert_eq!(
            transform_receive(&mut backend, &params([0xff; 4]), &mut data, &mut count),
            Ok(0)
        );
        assert_eq!(count, 33);
        assert_eq!(backend.calls, ["digest", "block", "block", "block"]);
        assert_eq!(backend.hashed, original[..41]);
        for (index, expected) in [[0xff; 4], [0; 4], [0, 0, 0, 1]].iter().enumerate() {
            assert_eq!(&backend.blocks[index][..4], &[0x91, 0x82, 0x73, 0x64]);
            assert_eq!(&backend.blocks[index][4..12], &original[33..41]);
            assert_eq!(&backend.blocks[index][12..], expected);
        }
        assert!(data[..33].iter().all(|&v| v == (0x33 ^ 0xa5)));
        assert_eq!(&data[33..], &original[33..]);
    }

    #[test]
    fn minimum_length_verifies_before_xor() {
        let mut data = sample(1);
        let original = data.clone();
        let mut count = 41;
        let mut backend = SyntheticBackend::new([0x44; 32]);
        assert_eq!(
            transform_receive(&mut backend, &params([0, 0, 0, 7]), &mut data, &mut count),
            Ok(0)
        );
        assert_eq!(count, 1);
        assert_eq!(backend.hashed, original[..9]);
        assert_eq!(backend.calls, ["digest", "block"]);
        assert_eq!(data[0], 0x33 ^ 0xa5);
        assert_eq!(&data[1..], &original[1..]);
    }

    #[test]
    fn positive_backend_status_and_physical_tail_are_preserved() {
        let mut data = sample(1);
        data.extend_from_slice(&[0x77; 3]);
        let mut count = 41;
        let mut backend = SyntheticBackend::new([0x44; 32]);
        backend.digest_result.status = 1;
        backend.block_result.status = 1;
        assert_eq!(
            transform_receive(&mut backend, &params([0; 4]), &mut data, &mut count),
            Ok(0)
        );
        assert_eq!(count, 1);
        assert_eq!(&data[41..], &[0x77; 3]);
        assert_eq!(backend.hashed.len(), 9);
    }

    #[test]
    fn hash_failures_and_mismatch_publish_count_but_never_xor() {
        for (hash_result, digest, expected) in [
            (
                CryptoResult {
                    status: -1,
                    bytes: 32,
                },
                [0x44; 32],
                6,
            ),
            (
                CryptoResult {
                    status: 0,
                    bytes: 31,
                },
                [0x44; 32],
                6,
            ),
            (
                CryptoResult {
                    status: 1,
                    bytes: 32,
                },
                [0x45; 32],
                4,
            ),
        ] {
            let mut data = sample(17);
            let original = data.clone();
            let mut count = data.len() as u64;
            let mut backend = SyntheticBackend::new(digest);
            backend.digest_result = hash_result;
            assert_eq!(
                transform_receive(&mut backend, &params([0; 4]), &mut data, &mut count),
                Ok(expected)
            );
            assert_eq!(count, 17);
            assert_eq!(data, original);
            assert_eq!(backend.calls, ["digest"]);
        }
    }

    #[test]
    fn later_block_failure_keeps_only_prior_xor_and_shortened_count() {
        let mut data = sample(33);
        let original = data.clone();
        let mut count = data.len() as u64;
        let mut backend = SyntheticBackend::new([0x44; 32]);
        backend.fail_at = Some(2);
        assert_eq!(
            transform_receive(&mut backend, &params([0; 4]), &mut data, &mut count),
            Ok(6)
        );
        assert_eq!(count, 33);
        assert_eq!(backend.calls, ["digest", "block", "block"]);
        assert!(data[..16].iter().all(|&v| v == (0x33 ^ 0xa5)));
        assert_eq!(&data[16..], &original[16..]);
    }

    #[test]
    fn wrong_block_length_does_not_xor_failing_block() {
        let mut data = sample(1);
        let original = data.clone();
        let mut count = 41;
        let mut backend = SyntheticBackend::new([0x44; 32]);
        backend.block_result = CryptoResult {
            status: 0,
            bytes: 15,
        };
        assert_eq!(
            transform_receive(&mut backend, &params([0; 4]), &mut data, &mut count),
            Ok(6)
        );
        assert_eq!(count, 1);
        assert_eq!(data, original);
        assert_eq!(backend.calls, ["digest", "block"]);
    }
}
