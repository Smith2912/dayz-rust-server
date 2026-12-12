//! R31's exact output-hash helper, independent of handle ownership.
//! Only AL is modeled; other RAX bits are not a normalized status.

pub(crate) trait HashOutputBackend {
    fn length(&mut self, bytes: &mut u32, reported: &mut u32) -> i32;
    fn data(&mut self, input: &[u8], length: u32) -> i32;
    fn finish(&mut self, output: &mut [u8], length: u32) -> i32;
}

/// The SDK provider is responsible for its own partial output and hash state.
/// The output slice is a Rust physical bound; native R31 has no such guard.
pub(crate) fn output_hash<B: HashOutputBackend>(
    backend: &mut B,
    input: &[u8],
    output: &mut [u8],
    count: &mut u64,
) -> u8 {
    let mut length = 0;
    let mut reported = 0;
    if backend.length(&mut length, &mut reported) < 0 || u64::from(length) > *count {
        return 0;
    }
    // Additional Rust safety boundary, unreachable for our SHA256/32-byte owner.
    if length as usize > output.len() {
        return 0;
    }
    *count = u64::from(length);
    if backend.data(input, input.len() as u32) < 0 {
        return 0;
    }
    u8::from(backend.finish(output, length) >= 0)
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Synthetic {
        length: u32,
        property_status: i32,
        data_status: i32,
        finish_status: i32,
        calls: Vec<&'static str>,
    }
    impl Synthetic {
        fn new() -> Self {
            Self {
                length: 32,
                property_status: 0,
                data_status: 0,
                finish_status: 0,
                calls: vec![],
            }
        }
    }
    impl HashOutputBackend for Synthetic {
        fn length(&mut self, bytes: &mut u32, reported: &mut u32) -> i32 {
            assert_eq!((*bytes, *reported), (0, 0));
            self.calls.push("property");
            *bytes = self.length;
            *reported = 999; // Ignored in native R31, not a digest-size check.
            self.property_status
        }
        fn data(&mut self, input: &[u8], length: u32) -> i32 {
            self.calls.push("data");
            assert_eq!(input, b"message");
            assert_eq!(length, 7);
            self.data_status
        }
        fn finish(&mut self, output: &mut [u8], length: u32) -> i32 {
            self.calls.push("finish");
            output[..length as usize].fill(0x6b);
            self.finish_status
        }
    }
    #[test]
    fn rejected_property_or_capacity_preserves_count_and_skips_hashing() {
        for (status, capacity) in [(-1, 64), (0, 31)] {
            let mut backend = Synthetic::new();
            backend.property_status = status;
            let mut output = [0xaa; 64];
            let mut count = capacity;
            assert_eq!(
                output_hash(&mut backend, b"message", &mut output, &mut count),
                0
            );
            assert_eq!(count, capacity);
            assert_eq!(output, [0xaa; 64]);
            assert_eq!(backend.calls, ["property"]);
        }
    }
    #[test]
    fn data_failure_retains_published_length_and_skips_finish() {
        let mut backend = Synthetic::new();
        backend.data_status = -1;
        let mut output = [0xaa; 64];
        let mut count = 64;
        assert_eq!(
            output_hash(&mut backend, b"message", &mut output, &mut count),
            0
        );
        assert_eq!(count, 32);
        assert_eq!(output, [0xaa; 64]);
        assert_eq!(backend.calls, ["property", "data"]);
    }
    #[test]
    fn finish_effects_and_published_length_survive_failure() {
        for status in [-1, 0, 1] {
            let mut backend = Synthetic::new();
            backend.finish_status = status;
            let mut output = [0xaa; 64];
            let mut count = 64;
            assert_eq!(
                output_hash(&mut backend, b"message", &mut output, &mut count),
                u8::from(status >= 0)
            );
            assert_eq!(count, 32);
            assert_eq!(output[..32], [0x6b; 32]);
            assert_eq!(output[32..], [0xaa; 32]);
            assert_eq!(backend.calls, ["property", "data", "finish"]);
        }
    }
    #[test]
    fn zero_digest_length_and_unreported_size_are_not_extra_native_rejections() {
        let mut backend = Synthetic::new();
        backend.length = 0;
        let mut output = [0xaa; 32];
        let mut count = 32;
        assert_eq!(
            output_hash(&mut backend, b"message", &mut output, &mut count),
            1
        );
        assert_eq!(count, 0);
        assert_eq!(output, [0xaa; 32]);
        assert_eq!(backend.calls, ["property", "data", "finish"]);
    }
    #[test]
    fn physical_output_bound_is_an_additional_rust_guard() {
        let mut backend = Synthetic::new();
        let mut output = [0xaa; 31];
        let mut count = 64;
        assert_eq!(
            output_hash(&mut backend, b"message", &mut output, &mut count),
            0
        );
        assert_eq!(count, 64);
        assert_eq!(backend.calls, ["property"]);
    }
}
