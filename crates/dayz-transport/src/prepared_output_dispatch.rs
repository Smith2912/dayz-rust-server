//! Offline handoff of one caller-prepared frame.

use std::num::NonZeroU8;

use crate::local_receive::local_fallback_payload;

const MAX_FRAME_LEN: usize = 2048;
const MIN_PLAIN_PACKET_LEN: usize = 24;
const PLAIN_FOOTER_LEN: usize = 2;

/// The caller supplies the mode explicitly, independent of the frame bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PreparedOutputMode {
    /// Zero selector with the local plain footer.
    Plain,
    /// The caller attests that the final frame is ready for output with this
    /// full nonzero selector. Dispatch checks only the supplied extent.
    CallerAttestedOpaque { selector: NonZeroU8 },
}

#[derive(Debug, PartialEq, Eq)]
pub enum PreparedDispatchError<E> {
    InvalidExtent { length: usize },
    InvalidPlainFooter,
    PlainCountMismatch { declared: usize, actual: usize },
    Output(E),
}

/// Caller-owned effects for one prepared output handoff.
pub trait PreparedOutputSink {
    type Success;
    type Error;

    /// Attempt output with the exact initialized frame and opaque destination.
    fn attempt(
        &mut self,
        mode: PreparedOutputMode,
        destination: [u8; 8],
        frame: &[u8],
    ) -> Result<Self::Success, Self::Error>;

    fn handle_result(&mut self, result: &Result<Self::Success, Self::Error>);
    fn retire(&mut self);
}

/// Validate before effects, then attempt once, handle the result, and retire.
/// Both ordinary output returns (success and error) go through result handling
/// and retirement. The returned status belongs to the sink.
pub fn dispatch_prepared_output<S: PreparedOutputSink>(
    mode: PreparedOutputMode,
    destination: [u8; 8],
    frame: &[u8],
    sink: &mut S,
) -> Result<S::Success, PreparedDispatchError<S::Error>> {
    let min_frame_len = match mode {
        PreparedOutputMode::Plain => MIN_PLAIN_PACKET_LEN + PLAIN_FOOTER_LEN,
        PreparedOutputMode::CallerAttestedOpaque { .. } => 1,
    };
    if !(min_frame_len..=MAX_FRAME_LEN).contains(&frame.len()) {
        return Err(PreparedDispatchError::InvalidExtent {
            length: frame.len(),
        });
    }

    if mode == PreparedOutputMode::Plain {
        let packet =
            local_fallback_payload(frame).ok_or(PreparedDispatchError::InvalidPlainFooter)?;
        let declared = usize::from(u16::from_le_bytes([packet[0], packet[1]]));
        if declared != packet.len() {
            return Err(PreparedDispatchError::PlainCountMismatch {
                declared,
                actual: packet.len(),
            });
        }
    }

    let result = sink.attempt(mode, destination, frame);
    sink.handle_result(&result);
    sink.retire();
    result.map_err(PreparedDispatchError::Output)
}

#[cfg(test)]
mod tests {
    use super::*;

    const DESTINATION: [u8; 8] = [0x01, 0xf2, 0x03, 0xe4, 0x05, 0xd6, 0x07, 0xc8];
    const PLAIN: PreparedOutputMode = PreparedOutputMode::Plain;
    const OPAQUE: PreparedOutputMode = PreparedOutputMode::CallerAttestedOpaque {
        selector: NonZeroU8::new(0xa4).unwrap(),
    };

    #[derive(Debug, PartialEq, Eq)]
    enum Event {
        Attempt(PreparedOutputMode, [u8; 8], Vec<u8>),
        Handle(Result<u8, &'static str>),
        Retire,
    }

    struct RecordingSink {
        result: Result<u8, &'static str>,
        events: Vec<Event>,
    }

    impl PreparedOutputSink for RecordingSink {
        type Success = u8;
        type Error = &'static str;

        fn attempt(
            &mut self,
            mode: PreparedOutputMode,
            destination: [u8; 8],
            frame: &[u8],
        ) -> Result<Self::Success, Self::Error> {
            self.events
                .push(Event::Attempt(mode, destination, frame.to_vec()));
            self.result
        }

        fn handle_result(&mut self, result: &Result<Self::Success, Self::Error>) {
            self.events.push(Event::Handle(*result));
        }

        fn retire(&mut self) {
            self.events.push(Event::Retire);
        }
    }

    fn plain_frame(packet_len: usize) -> Vec<u8> {
        let count = packet_len as u16;
        let mut frame = vec![0xa5; packet_len];
        frame[..2].copy_from_slice(&count.to_le_bytes());
        let [high, low] = count.to_be_bytes();
        frame.extend([0x60 | high, low]);
        frame
    }

    fn assert_handoff(mode: PreparedOutputMode, frame: &[u8], result: Result<u8, &'static str>) {
        let mut sink = RecordingSink {
            result,
            events: Vec::new(),
        };
        assert_eq!(
            dispatch_prepared_output(mode, DESTINATION, frame, &mut sink),
            result.map_err(PreparedDispatchError::Output)
        );
        assert_eq!(
            sink.events,
            [
                Event::Attempt(mode, DESTINATION, frame.to_vec()),
                Event::Handle(result),
                Event::Retire,
            ]
        );
    }

    fn assert_rejected(
        mode: PreparedOutputMode,
        frame: &[u8],
        error: PreparedDispatchError<&'static str>,
    ) {
        let mut sink = RecordingSink {
            result: Ok(42),
            events: Vec::new(),
        };
        assert_eq!(
            dispatch_prepared_output(mode, DESTINATION, frame, &mut sink),
            Err(error)
        );
        assert!(sink.events.is_empty());
    }

    #[test]
    fn plain_output_preserves_exact_extent_and_destination() {
        for packet_len in [24, 2046] {
            let mut storage = plain_frame(packet_len);
            let frame_len = storage.len();
            storage.extend([0x12, 0x34]);
            assert_handoff(PLAIN, &storage[..frame_len], Ok(42));
        }
    }

    #[test]
    fn mode_is_explicit_and_opaque_extent_is_bounded() {
        let plain = plain_frame(24);
        assert_handoff(PLAIN, &plain, Ok(42));
        assert_handoff(OPAQUE, &plain, Ok(42));

        let opaque = [0x13; 2048];
        assert_handoff(OPAQUE, &opaque[..1], Ok(42));
        assert_handoff(OPAQUE, &opaque, Ok(42));
        assert_rejected(PLAIN, &opaque, PreparedDispatchError::InvalidPlainFooter);
    }

    #[test]
    fn output_error_is_handled_before_retirement_in_both_modes() {
        let frame = plain_frame(24);
        for mode in [PLAIN, OPAQUE] {
            assert_handoff(mode, &frame, Err("sink error"));
        }
    }

    #[test]
    fn malformed_extent_has_no_effects() {
        assert_rejected(
            PLAIN,
            &plain_frame(23),
            PreparedDispatchError::InvalidExtent { length: 25 },
        );
        for mode in [PLAIN, OPAQUE] {
            assert_rejected(
                mode,
                &[],
                PreparedDispatchError::InvalidExtent { length: 0 },
            );
            assert_rejected(
                mode,
                &plain_frame(2047),
                PreparedDispatchError::InvalidExtent { length: 2049 },
            );
        }
    }

    #[test]
    fn malformed_plain_footer_or_count_has_no_effects() {
        let mut frame = plain_frame(24);
        frame[24] = 0x40;
        assert_rejected(PLAIN, &frame, PreparedDispatchError::InvalidPlainFooter);
        frame[24] = 0x60;
        frame[25] = 25;
        assert_rejected(PLAIN, &frame, PreparedDispatchError::InvalidPlainFooter);

        frame[25] = 24;
        for declared in [23_u16, 25] {
            frame[..2].copy_from_slice(&declared.to_le_bytes());
            assert_rejected(
                PLAIN,
                &frame,
                PreparedDispatchError::PlainCountMismatch {
                    declared: usize::from(declared),
                    actual: 24,
                },
            );
        }
    }
}
