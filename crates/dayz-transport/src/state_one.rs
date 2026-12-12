//! Bounded state-1 branch from the retained N1 handler rendering.
//!
//! Operations and owned resources are explicit seams. This is not a native
//! ABI, full state machine, packet format, or authentication assertion.
use crate::handshake_record::{HandlerOutput, HandshakeRecord};
use std::sync::atomic::{Ordering, compiler_fence};

/// Additional Rust safety and explicit dependency failures.
#[derive(Debug, PartialEq, Eq)]
pub enum StateOneError<E> {
    InvalidCapacity,
    InvalidState,
    InvalidSerializedLength,
    MissingPublicKey,
    MissingPeerKey,
    Backend(E),
}

/// Required owned operations for the rendered state-1 branch.
pub trait StateOneBackend {
    type Key;
    type Public;
    type Error;
    fn import_public(
        &mut self,
        output: &mut Option<Self::Public>,
        payload: &[u8],
    ) -> Result<u64, Self::Error>;
    fn generate(&mut self, output: &mut Option<Self::Key>) -> Result<u32, Self::Error>;
    fn serialize(
        &mut self,
        key: &Self::Key,
        output: &mut [u8],
        count: &mut u64,
    ) -> Result<u32, Self::Error>;
    fn encrypt(
        &mut self,
        key: &Self::Public,
        output: &mut [u8],
        count: &mut u64,
        capacity: u64,
    ) -> Result<u32, Self::Error>;
    fn release_public(&mut self, key: Self::Public);
    fn release_peer(&mut self, key: Self::Key);
}

struct Scratch([u8; 512]);
impl Drop for Scratch {
    fn drop(&mut self) {
        for byte in &mut self.0 {
            // SAFETY: each byte is uniquely borrowed from this live array.
            // This only attempts to clear this owned copy, not spills or copies.
            unsafe { std::ptr::write_volatile(byte, 0) };
        }
        compiler_fence(Ordering::SeqCst);
    }
}

fn release_public<B: StateOneBackend>(backend: &mut B, public: &mut Option<B::Public>) {
    if let Some(key) = public.take() {
        backend.release_public(key);
    }
}
fn release_peer<B: StateOneBackend>(backend: &mut B, record: &mut HandshakeRecord<B::Key>) {
    if let Some(key) = record.key.take() {
        backend.release_peer(key);
    }
}

/// Process only the rendered state-1 branch with explicit owned dependencies.
///
/// Callback effects are preserved on failure; explicit release ordering follows
/// the selected branch. Panics and external side effects are not transactional.
pub fn process_state_one<B: StateOneBackend>(
    backend: &mut B,
    record: &mut HandshakeRecord<B::Key>,
    input: &[u8],
    output: &mut [u8],
    count: &mut u64,
    result: &mut Option<HandlerOutput>,
) -> Result<u64, StateOneError<B::Error>> {
    let capacity = usize::try_from(*count).map_err(|_| StateOneError::InvalidCapacity)?;
    if capacity > output.len() {
        return Err(StateOneError::InvalidCapacity);
    }
    if record.state != 1 {
        return Err(StateOneError::InvalidState);
    }
    if input.is_empty() {
        if capacity < 2 {
            return Ok(3);
        }
        output[..2].fill(0);
        *count = 2;
        *result = Some(HandlerOutput {
            kind: 1,
            metadata: record.metadata,
        });
        return Ok(0);
    }
    let Some(payload_len) = input.len().checked_sub(2) else {
        return Ok(4);
    };
    let high = input[payload_len];
    let encoded = (usize::from(high & 0x0f) << 8) | usize::from(input[payload_len + 1]);
    if high >> 4 != 1 || encoded != payload_len {
        return Ok(4);
    }

    let mut public = None;
    let status = backend
        .import_public(&mut public, &input[..payload_len])
        .map_err(StateOneError::Backend)?;
    if status as u32 != 0 {
        return Ok(status);
    }
    if public.is_none() {
        return Err(StateOneError::MissingPublicKey);
    }
    match backend.generate(&mut record.key) {
        Ok(0) => {}
        Ok(code) => {
            release_public(backend, &mut public);
            return Ok(u64::from(code));
        }
        Err(error) => {
            release_public(backend, &mut public);
            return Err(StateOneError::Backend(error));
        }
    }

    let mut scratch = Scratch([0; 512]);
    let mut local_count = 512_u64;
    let status = match record.key.as_ref() {
        Some(key) => backend.serialize(key, &mut scratch.0, &mut local_count),
        None => {
            release_peer(backend, record);
            release_public(backend, &mut public);
            return Err(StateOneError::MissingPeerKey);
        }
    };
    match status {
        Ok(0) => {}
        Ok(code) => {
            release_peer(backend, record);
            release_public(backend, &mut public);
            return Ok(if code == 3 { 6 } else { u64::from(code) });
        }
        Err(error) => {
            release_peer(backend, record);
            release_public(backend, &mut public);
            return Err(StateOneError::Backend(error));
        }
    }

    let length = match usize::try_from(local_count) {
        Ok(length) if length <= scratch.0.len() => length,
        _ => {
            release_public(backend, &mut public);
            release_peer(backend, record);
            return Err(StateOneError::InvalidSerializedLength);
        }
    };
    if capacity < length {
        release_public(backend, &mut public);
        release_peer(backend, record);
        return Ok(3);
    }
    output[..length].copy_from_slice(&scratch.0[..length]);
    // length <= 512 from the physical guard, so length+2 cannot overflow.
    if capacity < length + 2 {
        release_public(backend, &mut public);
        release_peer(backend, record);
        return Ok(3);
    }
    if length >= 4096 {
        release_public(backend, &mut public);
        release_peer(backend, record);
        return Ok(6);
    }
    output[length] = 0x20 | ((length >> 8) as u8 & 0x0f);
    output[length + 1] = length as u8;
    let mut encrypted_count = (length + 2) as u64;
    let status = backend.encrypt(
        public.as_ref().expect("checked public key"),
        &mut output[..capacity],
        &mut encrypted_count,
        *count,
    );
    // Only success publishes the provider-updated local count.
    if matches!(&status, Ok(0)) {
        *count = encrypted_count;
    }
    release_public(backend, &mut public);
    match status {
        Ok(0) => {
            record.state = 3;
            *result = Some(HandlerOutput {
                kind: 1,
                metadata: record.metadata,
            });
            Ok(0)
        }
        Ok(code) => {
            release_peer(backend, record);
            Ok(u64::from(code))
        }
        Err(error) => {
            release_peer(backend, record);
            Err(StateOneError::Backend(error))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::handshake_record::RecordMetadata;

    const META: RecordMetadata = RecordMetadata {
        association: 9,
        route: [1; 8],
        auxiliary: [2; 8],
    };
    const OLD: HandlerOutput = HandlerOutput {
        kind: 99,
        metadata: META,
    };
    struct Fake {
        events: Vec<&'static str>,
        import_status: u64,
        generate_status: u32,
        serialize_status: u32,
        encrypt_status: u32,
        public: bool,
        peer: bool,
        serialized_count: u64,
        error: Option<&'static str>,
    }
    impl Fake {
        fn new() -> Self {
            Self {
                events: Vec::new(),
                import_status: 0,
                generate_status: 0,
                serialize_status: 0,
                encrypt_status: 0,
                public: true,
                peer: true,
                serialized_count: 3,
                error: None,
            }
        }
    }
    impl StateOneBackend for Fake {
        type Key = u32;
        type Public = u32;
        type Error = &'static str;
        fn import_public(
            &mut self,
            output: &mut Option<u32>,
            payload: &[u8],
        ) -> Result<u64, Self::Error> {
            self.events.push("import");
            assert_eq!(payload, &[0xab]);
            if self.public {
                *output = Some(11);
            }
            if self.error == Some("import") {
                Err("import")
            } else {
                Ok(self.import_status)
            }
        }
        fn generate(&mut self, output: &mut Option<u32>) -> Result<u32, Self::Error> {
            self.events.push("generate");
            if self.peer {
                *output = Some(22);
            } else {
                *output = None;
            }
            if self.error == Some("generate") {
                Err("generate")
            } else {
                Ok(self.generate_status)
            }
        }
        fn serialize(
            &mut self,
            key: &u32,
            output: &mut [u8],
            count: &mut u64,
        ) -> Result<u32, Self::Error> {
            self.events.push("serialize");
            assert_eq!(*key, 22);
            assert_eq!(output.len(), 512);
            assert_eq!(*count, 512);
            output[..3].copy_from_slice(&[5, 6, 7]);
            *count = self.serialized_count;
            if self.error == Some("serialize") {
                Err("serialize")
            } else {
                Ok(self.serialize_status)
            }
        }
        fn encrypt(
            &mut self,
            key: &u32,
            output: &mut [u8],
            count: &mut u64,
            capacity: u64,
        ) -> Result<u32, Self::Error> {
            self.events.push("encrypt");
            assert_eq!(*key, 11);
            assert_eq!(output.len() as u64, capacity);
            assert_eq!(&output[..5], &[5, 6, 7, 0x20, 3]);
            assert_eq!(*count, 5);
            output[0] = 0x91;
            *count = 4;
            if self.error == Some("encrypt") {
                Err("encrypt")
            } else {
                Ok(self.encrypt_status)
            }
        }
        fn release_public(&mut self, key: u32) {
            assert_eq!(key, 11);
            self.events.push("release_public");
        }
        fn release_peer(&mut self, key: u32) {
            assert_eq!(key, 22);
            self.events.push("release_peer");
        }
    }
    fn make_record() -> HandshakeRecord<u32> {
        HandshakeRecord {
            reset_words: [17, 23],
            state: 1,
            key: Some(4),
            metadata: META,
        }
    }
    const VALID: &[u8] = &[0xab, 0x10, 1];

    #[test]
    fn guards_empty_and_invalid_suffix_have_no_callbacks() {
        let mut backend = Fake::new();
        let mut record = make_record();
        let mut out = [0xee; 6];
        let mut count = 7;
        let mut result = Some(OLD);
        assert_eq!(
            process_state_one(
                &mut backend,
                &mut record,
                VALID,
                &mut out,
                &mut count,
                &mut result
            ),
            Err(StateOneError::InvalidCapacity)
        );
        count = 6;
        record.state = 2;
        assert_eq!(
            process_state_one(
                &mut backend,
                &mut record,
                VALID,
                &mut out,
                &mut count,
                &mut result
            ),
            Err(StateOneError::InvalidState)
        );
        record.state = 1;
        count = 1;
        assert_eq!(
            process_state_one(
                &mut backend,
                &mut record,
                &[],
                &mut out,
                &mut count,
                &mut result
            ),
            Ok(3)
        );
        count = 6;
        assert_eq!(
            process_state_one(
                &mut backend,
                &mut record,
                &[0xab, 0x20, 1],
                &mut out,
                &mut count,
                &mut result
            ),
            Ok(4)
        );
        assert_eq!(
            process_state_one(
                &mut backend,
                &mut record,
                &[0xab, 0x10, 0],
                &mut out,
                &mut count,
                &mut result
            ),
            Ok(4)
        );
        assert!(backend.events.is_empty());
        assert_eq!(record.key, Some(4));
        assert_eq!(result, Some(OLD));
        assert_eq!(out, [0xee; 6]);
        assert_eq!(
            process_state_one(
                &mut backend,
                &mut record,
                &[],
                &mut out,
                &mut count,
                &mut result
            ),
            Ok(0)
        );
        assert_eq!(count, 2);
        assert_eq!(&out[..2], &[0, 0]);
        assert_eq!(
            result,
            Some(HandlerOutput {
                kind: 1,
                metadata: META
            })
        );
        assert_eq!(record.state, 1);
    }

    #[test]
    fn import_failure_and_missing_public_do_not_invent_release() {
        let mut backend = Fake::new();
        backend.import_status = 0x1234_0000_0000_0003;
        let mut record = make_record();
        let mut out = [0xee; 6];
        let mut count = 6;
        let mut result = Some(OLD);
        assert_eq!(
            process_state_one(
                &mut backend,
                &mut record,
                VALID,
                &mut out,
                &mut count,
                &mut result
            ),
            Ok(0x1234_0000_0000_0003)
        );
        assert_eq!(backend.events, ["import"]);
        assert_eq!(record.key, Some(4));
        assert_eq!(result, Some(OLD));
        let mut backend = Fake::new();
        backend.public = false;
        assert_eq!(
            process_state_one(
                &mut backend,
                &mut record,
                VALID,
                &mut out,
                &mut count,
                &mut result
            ),
            Err(StateOneError::MissingPublicKey)
        );
        assert_eq!(backend.events, ["import"]);
    }

    #[test]
    fn generation_failure_releases_public_only_and_retains_partial_peer() {
        let mut backend = Fake::new();
        backend.generate_status = 6;
        let mut record = make_record();
        let mut out = [0xee; 6];
        let mut count = 6;
        let mut result = Some(OLD);
        assert_eq!(
            process_state_one(
                &mut backend,
                &mut record,
                VALID,
                &mut out,
                &mut count,
                &mut result
            ),
            Ok(6)
        );
        assert_eq!(backend.events, ["import", "generate", "release_public"]);
        assert_eq!(record.key, Some(22));
        assert_eq!(record.state, 1);
        assert_eq!(result, Some(OLD));
        let mut backend = Fake::new();
        backend.error = Some("generate");
        let mut record = make_record();
        assert_eq!(
            process_state_one(
                &mut backend,
                &mut record,
                VALID,
                &mut out,
                &mut count,
                &mut result
            ),
            Err(StateOneError::Backend("generate"))
        );
        assert_eq!(backend.events, ["import", "generate", "release_public"]);
        assert_eq!(record.key, Some(22));
    }

    #[test]
    fn serialization_failure_releases_peer_before_public() {
        let mut backend = Fake::new();
        backend.serialize_status = 3;
        let mut record = make_record();
        let mut out = [0xee; 6];
        let mut count = 6;
        let mut result = Some(OLD);
        assert_eq!(
            process_state_one(
                &mut backend,
                &mut record,
                VALID,
                &mut out,
                &mut count,
                &mut result
            ),
            Ok(6)
        );
        assert_eq!(
            backend.events,
            [
                "import",
                "generate",
                "serialize",
                "release_peer",
                "release_public"
            ]
        );
        assert_eq!(record.key, None);
        assert_eq!(record.state, 1);
        assert_eq!(out, [0xee; 6]);
        assert_eq!(count, 6);
        assert_eq!(result, Some(OLD));
    }

    #[test]
    fn missing_peer_and_typed_serialization_error_follow_cleanup_order() {
        let mut backend = Fake::new();
        backend.peer = false;
        let mut record = make_record();
        let mut out = [0xee; 6];
        let mut count = 6;
        let mut result = Some(OLD);
        assert_eq!(
            process_state_one(
                &mut backend,
                &mut record,
                VALID,
                &mut out,
                &mut count,
                &mut result
            ),
            Err(StateOneError::MissingPeerKey)
        );
        assert_eq!(backend.events, ["import", "generate", "release_public"]);
        assert_eq!(record.key, None);
        assert_eq!(result, Some(OLD));
        let mut backend = Fake::new();
        backend.error = Some("serialize");
        let mut record = make_record();
        assert_eq!(
            process_state_one(
                &mut backend,
                &mut record,
                VALID,
                &mut out,
                &mut count,
                &mut result
            ),
            Err(StateOneError::Backend("serialize"))
        );
        assert_eq!(
            backend.events,
            [
                "import",
                "generate",
                "serialize",
                "release_peer",
                "release_public"
            ]
        );
        assert_eq!(record.key, None);
        assert_eq!(result, Some(OLD));
    }

    #[test]
    fn post_serialization_failure_releases_public_before_peer_and_keeps_copy() {
        let mut backend = Fake::new();
        let mut record = make_record();
        let mut out = [0xee; 6];
        let mut count = 4;
        let mut result = Some(OLD);
        assert_eq!(
            process_state_one(
                &mut backend,
                &mut record,
                VALID,
                &mut out,
                &mut count,
                &mut result
            ),
            Ok(3)
        );
        assert_eq!(
            backend.events,
            [
                "import",
                "generate",
                "serialize",
                "release_public",
                "release_peer"
            ]
        );
        assert_eq!(&out[..4], &[5, 6, 7, 0xee]);
        assert_eq!(count, 4);
        assert_eq!(record.key, None);
        assert_eq!(result, Some(OLD));
        let mut backend = Fake::new();
        backend.serialized_count = 513;
        let mut record = make_record();
        count = 6;
        out.fill(0xee);
        assert_eq!(
            process_state_one(
                &mut backend,
                &mut record,
                VALID,
                &mut out,
                &mut count,
                &mut result
            ),
            Err(StateOneError::InvalidSerializedLength)
        );
        assert_eq!(
            backend.events,
            [
                "import",
                "generate",
                "serialize",
                "release_public",
                "release_peer"
            ]
        );
        assert_eq!(out, [0xee; 6]);
        assert_eq!(count, 6);
    }

    #[test]
    fn encryption_failure_retains_output_but_not_published_count_or_result() {
        let mut backend = Fake::new();
        backend.encrypt_status = 6;
        let mut record = make_record();
        let mut out = [0xee; 6];
        let mut count = 6;
        let mut result = Some(OLD);
        assert_eq!(
            process_state_one(
                &mut backend,
                &mut record,
                VALID,
                &mut out,
                &mut count,
                &mut result
            ),
            Ok(6)
        );
        assert_eq!(
            backend.events,
            [
                "import",
                "generate",
                "serialize",
                "encrypt",
                "release_public",
                "release_peer"
            ]
        );
        assert_eq!(out, [0x91, 6, 7, 0x20, 3, 0xee]);
        assert_eq!(count, 6);
        assert_eq!(record.state, 1);
        assert_eq!(record.key, None);
        assert_eq!(result, Some(OLD));
    }

    #[test]
    fn successful_call_publishes_count_state_and_result_after_public_release() {
        let mut backend = Fake::new();
        backend.import_status = 0x1234_0000_0000_0000;
        let mut record = make_record();
        let mut out = [0xee; 6];
        let mut count = 6;
        let mut result = None;
        assert_eq!(
            process_state_one(
                &mut backend,
                &mut record,
                VALID,
                &mut out,
                &mut count,
                &mut result
            ),
            Ok(0)
        );
        assert_eq!(
            backend.events,
            [
                "import",
                "generate",
                "serialize",
                "encrypt",
                "release_public"
            ]
        );
        assert_eq!(count, 4);
        assert_eq!(record.state, 3);
        assert_eq!(record.key, Some(22));
        assert_eq!(
            result,
            Some(HandlerOutput {
                kind: 1,
                metadata: META
            })
        );
    }
}
