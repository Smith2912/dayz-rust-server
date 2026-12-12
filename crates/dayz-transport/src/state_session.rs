//! Bounded local state-3/state-4 migration branches from retained pseudocode.
//!
//! Crypto, owned association and pending removal are explicit dependencies.
//! These types do not establish native ABI, packet framing or authentication.
use crate::handshake_record::{EstablishedAssociation, HandlerOutput, HandshakeRecord};
use std::sync::atomic::{Ordering, compiler_fence};

/// The last completed migration phase when a map operation failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MigrationPhase {
    StateThreeValidated,
    StateFivePublished,
    StateSixPublished,
    StateSixAssociated,
}

/// Explicit safety, dependency and partial-migration failures.
#[derive(Debug, PartialEq, Eq)]
pub enum StateSessionError<E> {
    InvalidCapacity,
    InvalidState,
    MissingKey,
    InvalidTransformedLength,
    Backend(E),
    Migration { phase: MigrationPhase, error: E },
}

/// Required crypto and owner-map operations; no default success is supplied.
pub trait StateSessionBackend {
    type Key;
    type Error;
    fn transform(
        &mut self,
        key: &mut Self::Key,
        output: &mut [u8],
        count: &mut u64,
        capacity: u64,
    ) -> Result<u64, Self::Error>;
    fn decode(
        &mut self,
        output: &mut [u8],
        count: &mut u64,
        capacity: u64,
    ) -> Result<u64, Self::Error>;
    fn reply(
        &mut self,
        key: &mut Self::Key,
        output: &mut [u8],
        count: &mut u64,
    ) -> Result<u64, Self::Error>;
    fn associate_established(
        &mut self,
        association: EstablishedAssociation,
    ) -> Result<(), Self::Error>;
    fn remove_pending(&mut self) -> Result<bool, Self::Error>;
}

struct Scratch([u8; 512]);
impl Drop for Scratch {
    fn drop(&mut self) {
        for byte in &mut self.0 {
            // SAFETY: each byte is uniquely borrowed from this live array.
            // Only this owned copy is targeted, not spills or callback copies.
            unsafe { std::ptr::write_volatile(byte, 0) };
        }
        compiler_fence(Ordering::SeqCst);
    }
}

fn suffix_length(bytes: &[u8], length: u64, selector: u8) -> Result<Option<usize>, ()> {
    let length = usize::try_from(length).map_err(|_| ())?;
    if length > bytes.len() {
        return Err(());
    }
    if length < 2 {
        return Ok(None);
    }
    let high = bytes[length - 2];
    let payload = (usize::from(high & 0x0f) << 8) | usize::from(bytes[length - 1]);
    Ok((high >> 4 == selector && payload == length - 2).then_some(payload))
}

/// Execute only the rendered state-3 branch; caller output/count are unused.
pub fn process_state_three<B: StateSessionBackend>(
    backend: &mut B,
    record: &mut HandshakeRecord<B::Key>,
    input: &[u8],
    _output: &mut [u8],
    _count: &mut u64,
    result: &mut Option<HandlerOutput>,
) -> Result<u64, StateSessionError<B::Error>> {
    if record.state != 3 {
        return Err(StateSessionError::InvalidState);
    }
    if input.len() > 512 {
        return Ok(4);
    }
    let mut scratch = Scratch([0; 512]);
    scratch.0[..input.len()].copy_from_slice(input);
    let mut local_count = input.len() as u64;
    let key = record.key.as_mut().ok_or(StateSessionError::MissingKey)?;
    let status = backend
        .transform(key, &mut scratch.0, &mut local_count, 512)
        .map_err(StateSessionError::Backend)?;
    if status as u32 != 0 {
        return Ok(status);
    }
    if suffix_length(&scratch.0, local_count, 3)
        .map_err(|_| StateSessionError::InvalidTransformedLength)?
        .is_none()
    {
        return Ok(4);
    }
    backend
        .associate_established(EstablishedAssociation(record.metadata.association as u16))
        .map_err(|error| StateSessionError::Migration {
            phase: MigrationPhase::StateThreeValidated,
            error,
        })?;
    record.state = 5;
    record.reset_words = [0, 0];
    backend
        .remove_pending()
        .map_err(|error| StateSessionError::Migration {
            phase: MigrationPhase::StateFivePublished,
            error,
        })?;
    *result = Some(HandlerOutput {
        kind: 0,
        metadata: record.metadata,
    });
    Ok(0)
}

/// Execute only the rendered state-4 branch with explicit migration callbacks.
///
/// Callback, count and state effects are not rolled back on later failures.
/// The RSA fallback always consumes original input, not transformed output.
pub fn process_state_four<B: StateSessionBackend>(
    backend: &mut B,
    record: &mut HandshakeRecord<B::Key>,
    input: &[u8],
    output: &mut [u8],
    count: &mut u64,
    result: &mut Option<HandlerOutput>,
) -> Result<u64, StateSessionError<B::Error>> {
    let capacity = usize::try_from(*count).map_err(|_| StateSessionError::InvalidCapacity)?;
    if capacity > output.len() {
        return Err(StateSessionError::InvalidCapacity);
    }
    if record.state != 4 {
        return Err(StateSessionError::InvalidState);
    }
    if input.len() > capacity {
        return Ok(3);
    }
    output[..input.len()].copy_from_slice(input);
    let mut local_count = input.len() as u64;
    let key = record.key.as_mut().ok_or(StateSessionError::MissingKey)?;
    let status = backend
        .transform(key, &mut output[..capacity], &mut local_count, *count)
        .map_err(StateSessionError::Backend)?;
    if status as u32 != 0 && status as u32 != 4 {
        return Ok(status);
    }
    if status as u32 == 0
        && let Some(payload) = suffix_length(&output[..capacity], local_count, 4)
            .map_err(|_| StateSessionError::InvalidTransformedLength)?
    {
        *count = payload as u64;
        record.state = 6;
        record.reset_words = [0, 0];
        backend
            .associate_established(EstablishedAssociation(record.metadata.association as u16))
            .map_err(|error| StateSessionError::Migration {
                phase: MigrationPhase::StateSixPublished,
                error,
            })?;
        backend
            .remove_pending()
            .map_err(|error| StateSessionError::Migration {
                phase: MigrationPhase::StateSixAssociated,
                error,
            })?;
        *result = Some(HandlerOutput {
            kind: 2,
            metadata: record.metadata,
        });
        return Ok(0);
    }
    if input.len() > 512 {
        return Ok(4);
    }
    let mut scratch = Scratch([0; 512]);
    scratch.0[..input.len()].copy_from_slice(input);
    let mut decoded_count = input.len() as u64;
    let status = backend
        .decode(&mut scratch.0, &mut decoded_count, 512)
        .map_err(StateSessionError::Backend)?;
    if status as u32 != 0 {
        return Ok(if status as u32 == 3 { 4 } else { status });
    }
    if suffix_length(&scratch.0, decoded_count, 2)
        .map_err(|_| StateSessionError::InvalidTransformedLength)?
        .is_none()
    {
        return Ok(4);
    }
    let key = record.key.as_mut().ok_or(StateSessionError::MissingKey)?;
    let status = backend
        .reply(key, &mut output[..capacity], count)
        .map_err(StateSessionError::Backend)?;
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
    use crate::handshake_record::RecordMetadata;

    const META: RecordMetadata = RecordMetadata {
        association: 0x1234_abcd,
        route: [1; 8],
        auxiliary: [2; 8],
    };
    const OLD: HandlerOutput = HandlerOutput {
        kind: 99,
        metadata: META,
    };
    struct Fake {
        events: Vec<&'static str>,
        transform_status: u64,
        decode_status: u64,
        reply_status: u64,
        transformed: Vec<u8>,
        decoded: Vec<u8>,
        transformed_count: Option<u64>,
        decoded_count: Option<u64>,
        expected_original: Option<Vec<u8>>,
        error: Option<&'static str>,
        remove_value: bool,
    }
    impl Fake {
        fn new() -> Self {
            Self {
                events: Vec::new(),
                transform_status: 0,
                decode_status: 0,
                reply_status: 0,
                transformed: vec![0xab, 0x30, 1],
                decoded: vec![0x20, 0],
                transformed_count: None,
                decoded_count: None,
                expected_original: None,
                error: None,
                remove_value: false,
            }
        }
    }
    impl StateSessionBackend for Fake {
        type Key = u32;
        type Error = &'static str;
        fn transform(
            &mut self,
            key: &mut u32,
            output: &mut [u8],
            count: &mut u64,
            capacity: u64,
        ) -> Result<u64, Self::Error> {
            self.events.push("transform");
            assert_eq!(output.len() as u64, capacity);
            *key += 1;
            output[..self.transformed.len()].copy_from_slice(&self.transformed);
            *count = self
                .transformed_count
                .unwrap_or(self.transformed.len() as u64);
            if self.error == Some("transform") {
                Err("transform")
            } else {
                Ok(self.transform_status)
            }
        }
        fn decode(
            &mut self,
            output: &mut [u8],
            count: &mut u64,
            capacity: u64,
        ) -> Result<u64, Self::Error> {
            self.events.push("decode");
            assert_eq!(output.len(), 512);
            assert_eq!(capacity, 512);
            if let Some(original) = &self.expected_original {
                assert_eq!(&output[..original.len()], original);
            }
            output[..self.decoded.len()].copy_from_slice(&self.decoded);
            *count = self.decoded_count.unwrap_or(self.decoded.len() as u64);
            if self.error == Some("decode") {
                Err("decode")
            } else {
                Ok(self.decode_status)
            }
        }
        fn reply(
            &mut self,
            key: &mut u32,
            output: &mut [u8],
            count: &mut u64,
        ) -> Result<u64, Self::Error> {
            self.events.push("reply");
            *key += 1;
            output[0] = 0x91;
            *count = 1;
            if self.error == Some("reply") {
                Err("reply")
            } else {
                Ok(self.reply_status)
            }
        }
        fn associate_established(
            &mut self,
            association: EstablishedAssociation,
        ) -> Result<(), Self::Error> {
            self.events.push("associate");
            assert_eq!(association, EstablishedAssociation(0xabcd));
            if self.error == Some("associate") {
                Err("associate")
            } else {
                Ok(())
            }
        }
        fn remove_pending(&mut self) -> Result<bool, Self::Error> {
            self.events.push("remove");
            if self.error == Some("remove") {
                Err("remove")
            } else {
                Ok(self.remove_value)
            }
        }
    }
    fn make_record(state: u32) -> HandshakeRecord<u32> {
        HandshakeRecord {
            state,
            key: Some(7),
            metadata: META,
            reset_words: [9, 8],
        }
    }

    #[test]
    fn state_three_ignores_caller_output_count_and_accepts_absent_pending() {
        let mut backend = Fake::new();
        let mut record = make_record(3);
        let mut output = [];
        let mut count = u64::MAX;
        let mut result = Some(OLD);
        assert_eq!(
            process_state_three(
                &mut backend,
                &mut record,
                &[1],
                &mut output,
                &mut count,
                &mut result
            ),
            Ok(0)
        );
        assert_eq!(count, u64::MAX);
        assert_eq!(backend.events, ["transform", "associate", "remove"]);
        assert_eq!(record.state, 5);
        assert_eq!(record.reset_words, [0, 0]);
        assert_eq!(record.key, Some(8));
        assert_eq!(
            result,
            Some(HandlerOutput {
                kind: 0,
                metadata: META
            })
        );
    }

    #[test]
    fn state_three_guards_and_transform_status_preserve_state() {
        let mut backend = Fake::new();
        let mut record = make_record(3);
        record.key = None;
        let mut output = [0xee; 1];
        let mut count = u64::MAX;
        let mut result = Some(OLD);
        assert_eq!(
            process_state_three(
                &mut backend,
                &mut record,
                &[0; 513],
                &mut output,
                &mut count,
                &mut result
            ),
            Ok(4)
        );
        assert!(backend.events.is_empty());
        assert_eq!(
            process_state_three(
                &mut backend,
                &mut record,
                &[1],
                &mut output,
                &mut count,
                &mut result
            ),
            Err(StateSessionError::MissingKey)
        );
        record.key = Some(7);
        backend.transform_status = 0xabcd_0000_0000_0003;
        assert_eq!(
            process_state_three(
                &mut backend,
                &mut record,
                &[1],
                &mut output,
                &mut count,
                &mut result
            ),
            Ok(0xabcd_0000_0000_0003)
        );
        assert_eq!(record.state, 3);
        assert_eq!(record.reset_words, [9, 8]);
        assert_eq!(result, Some(OLD));
        assert_eq!(output, [0xee]);
        backend.transform_status = 0;
        backend.transformed_count = Some(513);
        assert_eq!(
            process_state_three(
                &mut backend,
                &mut record,
                &[1],
                &mut output,
                &mut count,
                &mut result
            ),
            Err(StateSessionError::InvalidTransformedLength)
        );
    }

    #[test]
    fn state_three_reports_both_migration_failure_phases() {
        for (error, phase, expected_state, reset) in [
            ("associate", MigrationPhase::StateThreeValidated, 3, [9, 8]),
            ("remove", MigrationPhase::StateFivePublished, 5, [0, 0]),
        ] {
            let mut backend = Fake::new();
            backend.error = Some(error);
            let mut record = make_record(3);
            let mut output = [];
            let mut count = u64::MAX;
            let mut result = Some(OLD);
            assert_eq!(
                process_state_three(
                    &mut backend,
                    &mut record,
                    &[1],
                    &mut output,
                    &mut count,
                    &mut result
                ),
                Err(StateSessionError::Migration { phase, error })
            );
            assert_eq!(record.state, expected_state);
            assert_eq!(record.reset_words, reset);
            assert_eq!(result, Some(OLD));
        }
    }

    #[test]
    fn state_four_matching_suffix_publishes_before_map_failures() {
        for (error, phase, events) in [
            (
                "associate",
                MigrationPhase::StateSixPublished,
                vec!["transform", "associate"],
            ),
            (
                "remove",
                MigrationPhase::StateSixAssociated,
                vec!["transform", "associate", "remove"],
            ),
        ] {
            let mut backend = Fake::new();
            backend.transformed = vec![0xab, 0x40, 1];
            backend.error = Some(error);
            let mut record = make_record(4);
            let mut output = [0xee; 5];
            let mut count = 5;
            let mut result = Some(OLD);
            assert_eq!(
                process_state_four(
                    &mut backend,
                    &mut record,
                    &[1, 2],
                    &mut output,
                    &mut count,
                    &mut result
                ),
                Err(StateSessionError::Migration { phase, error })
            );
            assert_eq!(backend.events, events);
            assert_eq!(count, 1);
            assert_eq!(record.state, 6);
            assert_eq!(record.reset_words, [0, 0]);
            assert_eq!(record.key, Some(8));
            assert_eq!(result, Some(OLD));
        }
    }

    #[test]
    fn state_four_capacity_copy_and_success_are_ordered() {
        let mut backend = Fake::new();
        backend.transformed = vec![0xab, 0x40, 1];
        let mut record = make_record(4);
        record.key = None;
        let mut output = [0xee; 4];
        let mut count = 1;
        let mut result = Some(OLD);
        assert_eq!(
            process_state_four(
                &mut backend,
                &mut record,
                &[1, 2],
                &mut output,
                &mut count,
                &mut result
            ),
            Ok(3)
        );
        assert_eq!(output, [0xee; 4]);
        assert!(backend.events.is_empty());
        count = 4;
        assert_eq!(
            process_state_four(
                &mut backend,
                &mut record,
                &[1, 2],
                &mut output,
                &mut count,
                &mut result
            ),
            Err(StateSessionError::MissingKey)
        );
        assert_eq!(&output[..2], &[1, 2]);
        record.key = Some(7);
        assert_eq!(
            process_state_four(
                &mut backend,
                &mut record,
                &[1, 2],
                &mut output,
                &mut count,
                &mut result
            ),
            Ok(0)
        );
        assert_eq!(backend.events, ["transform", "associate", "remove"]);
        assert_eq!(count, 1);
        assert_eq!(record.state, 6);
        assert_eq!(
            result,
            Some(HandlerOutput {
                kind: 2,
                metadata: META
            })
        );
    }

    #[test]
    fn fallback_uses_original_input_without_material_length_policy() {
        for transform_status in [0, 0x1234_0000_0000_0004] {
            let mut backend = Fake::new();
            backend.transform_status = transform_status;
            backend.transformed = vec![0xee, 0xee, 0xee];
            backend.expected_original = Some(vec![1, 2, 3]);
            let mut record = make_record(4);
            let mut output = [0xcc; 6];
            let mut count = 6;
            let mut result = Some(OLD);
            assert_eq!(
                process_state_four(
                    &mut backend,
                    &mut record,
                    &[1, 2, 3],
                    &mut output,
                    &mut count,
                    &mut result
                ),
                Ok(0)
            );
            assert_eq!(backend.events, ["transform", "decode", "reply"]);
            assert_eq!(record.state, 4);
            assert_eq!(record.reset_words, [9, 8]);
            assert_eq!(record.key, Some(9));
            assert_eq!(count, 1);
            assert_eq!(
                result,
                Some(HandlerOutput {
                    kind: 3,
                    metadata: META
                })
            );
        }
    }

    #[test]
    fn fallback_status_and_length_errors_preserve_partial_effects() {
        let mut backend = Fake::new();
        backend.transform_status = 4;
        backend.decode_status = 0x1234_0000_0000_0003;
        let mut record = make_record(4);
        let mut output = [0xee; 5];
        let mut count = 5;
        let mut result = Some(OLD);
        assert_eq!(
            process_state_four(
                &mut backend,
                &mut record,
                &[1, 2],
                &mut output,
                &mut count,
                &mut result
            ),
            Ok(4)
        );
        assert_eq!(record.state, 4);
        assert_eq!(count, 5);
        assert_eq!(result, Some(OLD));
        backend.decode_status = 0xabcd_0000_0000_0006;
        assert_eq!(
            process_state_four(
                &mut backend,
                &mut record,
                &[1, 2],
                &mut output,
                &mut count,
                &mut result
            ),
            Ok(0xabcd_0000_0000_0006)
        );
        backend.decode_status = 0;
        backend.decoded_count = Some(513);
        assert_eq!(
            process_state_four(
                &mut backend,
                &mut record,
                &[1, 2],
                &mut output,
                &mut count,
                &mut result
            ),
            Err(StateSessionError::InvalidTransformedLength)
        );
        assert_eq!(record.state, 4);
        assert_eq!(result, Some(OLD));
    }

    #[test]
    fn state_four_invalid_length_and_backend_error_do_not_fallback() {
        let mut backend = Fake::new();
        backend.transformed_count = Some(u64::MAX);
        let mut record = make_record(4);
        let mut output = [0xee; 5];
        let mut count = 5;
        let mut result = Some(OLD);
        assert_eq!(
            process_state_four(
                &mut backend,
                &mut record,
                &[1],
                &mut output,
                &mut count,
                &mut result
            ),
            Err(StateSessionError::InvalidTransformedLength)
        );
        assert_eq!(backend.events, ["transform"]);
        assert_eq!(count, 5);
        backend.transformed_count = None;
        backend.error = Some("transform");
        assert_eq!(
            process_state_four(
                &mut backend,
                &mut record,
                &[1],
                &mut output,
                &mut count,
                &mut result
            ),
            Err(StateSessionError::Backend("transform"))
        );
        assert_eq!(record.state, 4);
        assert_eq!(result, Some(OLD));
    }
    #[test]
    fn state_four_rejects_invalid_inputs_before_callbacks() {
        let mut backend = Fake::new();
        let mut record = make_record(4);
        let mut output = [0xee; 4];
        let mut count = 5;
        let mut result = Some(OLD);
        assert_eq!(
            process_state_four(
                &mut backend,
                &mut record,
                &[1],
                &mut output,
                &mut count,
                &mut result
            ),
            Err(StateSessionError::InvalidCapacity)
        );
        count = 4;
        record.state = 3;
        assert_eq!(
            process_state_four(
                &mut backend,
                &mut record,
                &[1],
                &mut output,
                &mut count,
                &mut result
            ),
            Err(StateSessionError::InvalidState)
        );
        assert!(backend.events.is_empty());
        assert_eq!(output, [0xee; 4]);
        assert_eq!(result, Some(OLD));
    }

    #[test]
    fn fallback_size_and_reply_errors_preserve_prior_effects() {
        let mut backend = Fake::new();
        backend.transform_status = 4;
        let mut record = make_record(4);
        let mut output = [0xee; 520];
        let mut count = 520;
        let mut result = Some(OLD);
        assert_eq!(
            process_state_four(
                &mut backend,
                &mut record,
                &[1; 513],
                &mut output,
                &mut count,
                &mut result
            ),
            Ok(4)
        );
        assert_eq!(backend.events, ["transform"]);
        assert_eq!(&output[..3], &[0xab, 0x30, 1]);
        assert_eq!(count, 520);
        assert_eq!(record.key, Some(8));
        assert_eq!(result, Some(OLD));

        let mut backend = Fake::new();
        backend.transform_status = 4;
        backend.reply_status = 0xabcd_0000_0000_0006;
        let mut record = make_record(4);
        let mut output = [0xee; 5];
        let mut count = 5;
        assert_eq!(
            process_state_four(
                &mut backend,
                &mut record,
                &[1],
                &mut output,
                &mut count,
                &mut result
            ),
            Ok(0xabcd_0000_0000_0006)
        );
        assert_eq!(backend.events, ["transform", "decode", "reply"]);
        assert_eq!(record.state, 4);
        assert_eq!(record.key, Some(9));
        assert_eq!(count, 1);
        assert_eq!(output[0], 0x91);
        assert_eq!(result, Some(OLD));
    }
}
