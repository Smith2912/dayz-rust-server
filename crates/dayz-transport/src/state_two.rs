//! Bounded state-2 branch from the retained N1 handler rendering.
//!
//! Providers are explicit caller-owned dependencies; no native ABI, complete
//! handshake, listener, readiness, or authentication claim is implied.
use std::sync::atomic::{Ordering, compiler_fence};

pub use crate::handshake_record::{HandlerOutput, RecordMetadata};
/// Retained source-compatible name for the now-shared owned record.
pub type StateTwoRecord<K> = crate::handshake_record::HandshakeRecord<K>;

/// Additional Rust boundary and explicit dependency failures.
#[derive(Debug, PartialEq, Eq)]
pub enum StateTwoError<E> {
    InvalidCapacity,
    InvalidState,
    InvalidDecodedLength,
    MissingKey,
    Backend(E),
}

/// Required operations associated with the rendered state-2 branch.
pub trait StateTwoBackend {
    type Key;
    type Error;
    fn public_reply(&mut self, output: &mut [u8], count: &mut u64) -> Result<u64, Self::Error>;
    fn decode(
        &mut self,
        buffer: &mut [u8],
        count: &mut u64,
        capacity: u64,
    ) -> Result<u64, Self::Error>;
    fn import(
        &mut self,
        output: &mut Option<Self::Key>,
        payload: &[u8],
    ) -> Result<u64, Self::Error>;
    fn reply(
        &mut self,
        key: &mut Self::Key,
        output: &mut [u8],
        count: &mut u64,
    ) -> Result<u64, Self::Error>;
}

struct Scratch([u8; 512]);
impl Drop for Scratch {
    fn drop(&mut self) {
        for byte in &mut self.0 {
            // SAFETY: each byte is uniquely borrowed from this live array.
            // This attempts to clear only this owned copy, not spills or copies.
            unsafe { std::ptr::write_volatile(byte, 0) };
        }
        compiler_fence(Ordering::SeqCst);
    }
}

/// Execute only the rendered state-2 branch with explicit backend operations.
///
/// Partial callback effects are retained, including key changes on import
/// failure and state 4 before a missing key or reply failure. Output/result
/// publication follows the branch; callback panics and external effects are
/// not transactional. All callbacks receive bounded physical slices.
pub fn process_state_two<B: StateTwoBackend>(
    backend: &mut B,
    record: &mut StateTwoRecord<B::Key>,
    input: &[u8],
    output: &mut [u8],
    count: &mut u64,
    result: &mut Option<HandlerOutput>,
) -> Result<u64, StateTwoError<B::Error>> {
    let capacity = usize::try_from(*count).map_err(|_| StateTwoError::InvalidCapacity)?;
    if capacity > output.len() {
        return Err(StateTwoError::InvalidCapacity);
    }
    if record.state != 2 {
        return Err(StateTwoError::InvalidState);
    }
    if input == [0, 0] {
        let status = backend
            .public_reply(&mut output[..capacity], count)
            .map_err(StateTwoError::Backend)?;
        if status as u32 != 0 {
            return Ok(u64::from(status as u32));
        }
        *result = Some(HandlerOutput {
            kind: 3,
            metadata: record.metadata,
        });
        return Ok(0);
    }
    if input.len() > 512 {
        return Ok(4);
    }
    let mut scratch = Scratch([0; 512]);
    scratch.0[..input.len()].copy_from_slice(input);
    let mut local_count = input.len() as u64;
    let status = backend
        .decode(&mut scratch.0, &mut local_count, 512)
        .map_err(StateTwoError::Backend)?;
    if status as u32 != 0 {
        return Ok(if status as u32 == 3 { 4 } else { status });
    }
    let decoded_len =
        usize::try_from(local_count).map_err(|_| StateTwoError::InvalidDecodedLength)?;
    if decoded_len > scratch.0.len() {
        return Err(StateTwoError::InvalidDecodedLength);
    }
    if decoded_len < 2 {
        return Ok(4);
    }
    let high = scratch.0[decoded_len - 2];
    let payload_len = (usize::from(high & 0x0f) << 8) | usize::from(scratch.0[decoded_len - 1]);
    if high >> 4 != 2 || payload_len != decoded_len - 2 {
        return Ok(4);
    }
    let status = backend
        .import(&mut record.key, &scratch.0[..payload_len])
        .map_err(StateTwoError::Backend)?;
    if status as u32 != 0 {
        return Ok(status);
    }
    record.state = 4;
    let key = record.key.as_mut().ok_or(StateTwoError::MissingKey)?;
    let status = backend
        .reply(key, &mut output[..capacity], count)
        .map_err(StateTwoError::Backend)?;
    if status as u32 != 0 {
        return Ok(status);
    }
    *result = Some(HandlerOutput {
        kind: 3,
        metadata: record.metadata,
    });
    Ok(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    const META: RecordMetadata = RecordMetadata {
        association: 9,
        route: [1; 8],
        auxiliary: [2; 8],
    };
    const OLD: HandlerOutput = HandlerOutput {
        kind: 99,
        metadata: META,
    };

    struct Synthetic {
        calls: Vec<&'static str>,
        public_status: u64,
        decode_status: u64,
        import_status: u64,
        reply_status: u64,
        decoded: Vec<u8>,
        decoded_count: Option<u64>,
        import_key: Option<u32>,
        error: Option<&'static str>,
    }
    impl Synthetic {
        fn new() -> Self {
            Self {
                calls: Vec::new(),
                public_status: 0,
                decode_status: 0,
                import_status: 0,
                reply_status: 0,
                decoded: vec![0xab, 0x20, 1],
                decoded_count: None,
                import_key: Some(7),
                error: None,
            }
        }
    }
    impl StateTwoBackend for Synthetic {
        type Key = u32;
        type Error = &'static str;
        fn public_reply(&mut self, output: &mut [u8], count: &mut u64) -> Result<u64, Self::Error> {
            self.calls.push("public");
            output[0] = 0x81;
            *count = 1;
            if self.error == Some("public") {
                return Err("public");
            }
            Ok(self.public_status)
        }
        fn decode(
            &mut self,
            buffer: &mut [u8],
            count: &mut u64,
            capacity: u64,
        ) -> Result<u64, Self::Error> {
            self.calls.push("decode");
            assert_eq!(buffer.len(), 512);
            assert_eq!(capacity, 512);
            buffer[..self.decoded.len()].copy_from_slice(&self.decoded);
            *count = self.decoded_count.unwrap_or(self.decoded.len() as u64);
            if self.error == Some("decode") {
                return Err("decode");
            }
            Ok(self.decode_status)
        }
        fn import(&mut self, output: &mut Option<u32>, payload: &[u8]) -> Result<u64, Self::Error> {
            self.calls.push("import");
            assert_eq!(payload, &[0xab]);
            *output = self.import_key;
            if self.error == Some("import") {
                return Err("import");
            }
            Ok(self.import_status)
        }
        fn reply(
            &mut self,
            key: &mut u32,
            output: &mut [u8],
            count: &mut u64,
        ) -> Result<u64, Self::Error> {
            self.calls.push("reply");
            *key += 1;
            output[0] = 0x91;
            *count = 1;
            if self.error == Some("reply") {
                return Err("reply");
            }
            Ok(self.reply_status)
        }
    }
    fn make_record() -> StateTwoRecord<u32> {
        StateTwoRecord {
            reset_words: [17, 23],
            state: 2,
            key: Some(4),
            metadata: META,
        }
    }

    #[test]
    fn physical_and_state_guards_precede_all_callbacks() {
        let mut backend = Synthetic::new();
        let mut record = make_record();
        let mut out = [0xee; 2];
        let mut count = 3;
        let mut result = Some(OLD);
        assert_eq!(
            process_state_two(
                &mut backend,
                &mut record,
                &[0, 0],
                &mut out,
                &mut count,
                &mut result
            ),
            Err(StateTwoError::InvalidCapacity)
        );
        assert_eq!(count, 3);
        assert_eq!(out, [0xee; 2]);
        assert_eq!(result, Some(OLD));
        count = 2;
        record.state = 3;
        assert_eq!(
            process_state_two(
                &mut backend,
                &mut record,
                &[0, 0],
                &mut out,
                &mut count,
                &mut result
            ),
            Err(StateTwoError::InvalidState)
        );
        assert!(backend.calls.is_empty());
        assert_eq!(record.key, Some(4));
        assert_eq!(result, Some(OLD));
    }

    #[test]
    fn public_reply_normalizes_low32_and_preserves_callback_effects() {
        let mut backend = Synthetic::new();
        let mut record = make_record();
        let mut out = [0xee; 3];
        let mut count = 2;
        let mut result = Some(OLD);
        backend.public_status = 0xabcd_1234_0000_0005;
        assert_eq!(
            process_state_two(
                &mut backend,
                &mut record,
                &[0, 0],
                &mut out,
                &mut count,
                &mut result
            ),
            Ok(5)
        );
        assert_eq!(count, 1);
        assert_eq!(out, [0x81, 0xee, 0xee]);
        assert_eq!(result, Some(OLD));
        assert_eq!(record.state, 2);
        backend.public_status = 0xabcd_1234_0000_0000;
        count = 2;
        assert_eq!(
            process_state_two(
                &mut backend,
                &mut record,
                &[0, 0],
                &mut out,
                &mut count,
                &mut result
            ),
            Ok(0)
        );
        assert_eq!(
            result,
            Some(HandlerOutput {
                kind: 3,
                metadata: META
            })
        );
        assert_eq!(record.state, 2);
    }

    #[test]
    fn decode_status_mapping_full_width_and_size_guard() {
        let mut backend = Synthetic::new();
        let mut record = make_record();
        let mut out = [0xee; 4];
        let mut count = 4;
        let mut result = Some(OLD);
        assert_eq!(
            process_state_two(
                &mut backend,
                &mut record,
                &[0x11; 513],
                &mut out,
                &mut count,
                &mut result
            ),
            Ok(4)
        );
        assert!(backend.calls.is_empty());
        backend.decode_status = 0xabcd_0000_0000_0003;
        assert_eq!(
            process_state_two(
                &mut backend,
                &mut record,
                &[9],
                &mut out,
                &mut count,
                &mut result
            ),
            Ok(4)
        );
        backend.decode_status = 0xabcd_0000_0000_0006;
        assert_eq!(
            process_state_two(
                &mut backend,
                &mut record,
                &[9],
                &mut out,
                &mut count,
                &mut result
            ),
            Ok(0xabcd_0000_0000_0006)
        );
        assert_eq!(backend.calls, ["decode", "decode"]);
        assert_eq!(result, Some(OLD));
        assert_eq!(record.state, 2);
    }

    #[test]
    fn full_512_byte_input_is_admitted_and_decoded() {
        let mut backend = Synthetic::new();
        let mut record = make_record();
        let mut out = [0xee; 4];
        let mut count = 4;
        let mut result = None;
        assert_eq!(
            process_state_two(
                &mut backend,
                &mut record,
                &[9; 512],
                &mut out,
                &mut count,
                &mut result
            ),
            Ok(0)
        );
        assert_eq!(backend.calls, ["decode", "import", "reply"]);
        assert_eq!(record.state, 4);
        assert_eq!(
            result,
            Some(HandlerOutput {
                kind: 3,
                metadata: META
            })
        );
    }

    #[test]
    fn decoded_length_and_suffix_are_checked_before_import() {
        let mut backend = Synthetic::new();
        let mut record = make_record();
        let mut out = [0xee; 4];
        let mut count = 4;
        let mut result = Some(OLD);
        backend.decoded_count = Some(513);
        assert_eq!(
            process_state_two(
                &mut backend,
                &mut record,
                &[9],
                &mut out,
                &mut count,
                &mut result
            ),
            Err(StateTwoError::InvalidDecodedLength)
        );
        backend.decoded_count = Some(u64::MAX);
        assert_eq!(
            process_state_two(
                &mut backend,
                &mut record,
                &[9],
                &mut out,
                &mut count,
                &mut result
            ),
            Err(StateTwoError::InvalidDecodedLength)
        );
        backend.decoded_count = None;
        backend.decoded = vec![0xab, 0x30, 1];
        assert_eq!(
            process_state_two(
                &mut backend,
                &mut record,
                &[9],
                &mut out,
                &mut count,
                &mut result
            ),
            Ok(4)
        );
        backend.decoded = vec![0xab, 0x20, 0];
        assert_eq!(
            process_state_two(
                &mut backend,
                &mut record,
                &[9],
                &mut out,
                &mut count,
                &mut result
            ),
            Ok(4)
        );
        backend.decoded = vec![0x20];
        assert_eq!(
            process_state_two(
                &mut backend,
                &mut record,
                &[9],
                &mut out,
                &mut count,
                &mut result
            ),
            Ok(4)
        );
        assert!(backend.calls.iter().all(|c| *c == "decode"));
        assert_eq!(record.key, Some(4));
        assert_eq!(result, Some(OLD));
    }

    #[test]
    fn import_failure_preserves_partial_slot_and_full_status() {
        let mut backend = Synthetic::new();
        backend.import_status = 0xabcd_1234_0000_0003;
        let mut record = make_record();
        let mut out = [0xee; 4];
        let mut count = 4;
        let mut result = Some(OLD);
        assert_eq!(
            process_state_two(
                &mut backend,
                &mut record,
                &[9],
                &mut out,
                &mut count,
                &mut result
            ),
            Ok(0xabcd_1234_0000_0003)
        );
        assert_eq!(backend.calls, ["decode", "import"]);
        assert_eq!(record.state, 2);
        assert_eq!(record.key, Some(7));
        assert_eq!(result, Some(OLD));
    }

    #[test]
    fn state_publishes_before_missing_key_or_reply_failure() {
        let mut backend = Synthetic::new();
        backend.import_key = None;
        let mut record = make_record();
        let mut out = [0xee; 4];
        let mut count = 4;
        let mut result = Some(OLD);
        assert_eq!(
            process_state_two(
                &mut backend,
                &mut record,
                &[9],
                &mut out,
                &mut count,
                &mut result
            ),
            Err(StateTwoError::MissingKey)
        );
        assert_eq!(record.state, 4);
        assert_eq!(record.key, None);
        assert_eq!(result, Some(OLD));
        let mut record = make_record();
        backend.import_key = Some(7);
        backend.reply_status = 0x1234_0000_0000_0006;
        count = 4;
        assert_eq!(
            process_state_two(
                &mut backend,
                &mut record,
                &[9],
                &mut out,
                &mut count,
                &mut result
            ),
            Ok(0x1234_0000_0000_0006)
        );
        assert_eq!(record.state, 4);
        assert_eq!(record.key, Some(8));
        assert_eq!(out[0], 0x91);
        assert_eq!(count, 1);
        assert_eq!(result, Some(OLD));
    }

    #[test]
    fn low32_success_publishes_result_and_backend_errors_remain_typed() {
        let mut backend = Synthetic::new();
        backend.decode_status = 0x1234_0000_0000_0000;
        backend.import_status = 0x5678_0000_0000_0000;
        backend.reply_status = 0x9abc_0000_0000_0000;
        let mut record = make_record();
        let mut out = [0xee; 4];
        let mut count = 4;
        let mut result = None;
        assert_eq!(
            process_state_two(
                &mut backend,
                &mut record,
                &[9],
                &mut out,
                &mut count,
                &mut result
            ),
            Ok(0)
        );
        assert_eq!(backend.calls, ["decode", "import", "reply"]);
        assert_eq!(record.state, 4);
        assert_eq!(record.key, Some(8));
        assert_eq!(
            result,
            Some(HandlerOutput {
                kind: 3,
                metadata: META
            })
        );
        let mut backend = Synthetic::new();
        backend.error = Some("import");
        let mut record = make_record();
        count = 4;
        result = Some(OLD);
        assert_eq!(
            process_state_two(
                &mut backend,
                &mut record,
                &[9],
                &mut out,
                &mut count,
                &mut result
            ),
            Err(StateTwoError::Backend("import"))
        );
        assert_eq!(record.state, 2);
        assert_eq!(record.key, Some(7));
        assert_eq!(result, Some(OLD));
    }
}
