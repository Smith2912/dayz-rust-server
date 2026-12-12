//! Bounded, pure prefix of the conditional server fallback callback B.
//! A recognized ID is an unresolved branch, never an admission result.
use crate::packet_materialization::PacketBuffer;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HostObservation {
    Unavailable,
    Absent,
    Present,
}

pub enum MessageObservation<'a> {
    Unavailable,
    Null,
    Packet(&'a PacketBuffer),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SourceObservation {
    Unavailable,
    Observed([u8; 8]),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExclusionReason {
    HostAbsent,
    MessageNull,
    ShortPayload,
    FlagOneClear,
    FlagTwoRestriction,
    UnknownId,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Unavailable {
    Host,
    Message,
    Source8 { id: u32, flags: u16 },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecognizedId {
    Id111044ec,
    Idbbba1564,
    Idccca5e62,
    Ideee191ae,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PrefixDecision {
    Excluded {
        reason: ExclusionReason,
        raw_return: u32,
    },
    Unavailable(Unavailable),
    RecognizedUnresolved {
        branch: RecognizedId,
        id: u32,
        flags: u16,
        source8: [u8; 8],
    },
}

fn exclude(reason: ExclusionReason) -> PrefixDecision {
    PrefixDecision::Excluded {
        reason,
        raw_return: 14,
    }
}

/// Does not invoke a callback or mutate the packet. A shared packet borrow fixes
/// both flag observations and limits the payload to the materialized used count.
pub fn server_callback_prefix(
    host: HostObservation,
    message: MessageObservation<'_>,
    source: SourceObservation,
) -> PrefixDecision {
    match host {
        HostObservation::Unavailable => return PrefixDecision::Unavailable(Unavailable::Host),
        HostObservation::Absent => return exclude(ExclusionReason::HostAbsent),
        HostObservation::Present => {}
    }
    let packet = match message {
        MessageObservation::Unavailable => {
            return PrefixDecision::Unavailable(Unavailable::Message);
        }
        MessageObservation::Null => return exclude(ExclusionReason::MessageNull),
        MessageObservation::Packet(packet) => packet,
    };
    // PacketBuffer construction/materialization maintains at least the 24-byte
    // header and bytes() is restricted to the physically materialized extent.
    let bytes = packet.bytes();
    let payload = &bytes[24..];
    if payload.len() < 4 {
        return exclude(ExclusionReason::ShortPayload);
    }
    let flags = u16::from_le_bytes([bytes[2], bytes[3]]);
    if flags & 1 == 0 {
        return exclude(ExclusionReason::FlagOneClear);
    }
    let id = u32::from_le_bytes([payload[0], payload[1], payload[2], payload[3]]);
    let source8 = match source {
        SourceObservation::Unavailable => {
            return PrefixDecision::Unavailable(Unavailable::Source8 { id, flags });
        }
        SourceObservation::Observed(bytes) => bytes,
    };
    if flags & 2 != 0 && id != 0xeee1_91ae {
        return exclude(ExclusionReason::FlagTwoRestriction);
    }
    let branch = match id {
        0x1110_44ec => RecognizedId::Id111044ec,
        0xbbba_1564 => RecognizedId::Idbbba1564,
        0xccca_5e62 => RecognizedId::Idccca5e62,
        0xeee1_91ae => RecognizedId::Ideee191ae,
        _ => return exclude(ExclusionReason::UnknownId),
    };
    PrefixDecision::RecognizedUnresolved {
        branch,
        id,
        flags,
        source8,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::packet_materialization::{MaterializeError, PacketClock};

    struct Clock;
    impl PacketClock for Clock {
        type Error = ();
        fn elapsed_micros(&mut self) -> Result<u64, ()> {
            Ok(1)
        }
    }
    fn packet(flags: u16, payload: &[u8], tail: &[u8]) -> PacketBuffer {
        let count = 24 + payload.len();
        let mut source = vec![0; count];
        source[..2].copy_from_slice(&(count as u16).to_le_bytes());
        source[2..4].copy_from_slice(&flags.to_le_bytes());
        source[24..].copy_from_slice(payload);
        source.extend_from_slice(tail);
        let mut packet = PacketBuffer::try_new(count + tail.len(), 256).unwrap();
        packet.materialize(&source, &mut Clock).unwrap();
        packet
    }
    fn decide(packet: &PacketBuffer, source: SourceObservation) -> PrefixDecision {
        server_callback_prefix(
            HostObservation::Present,
            MessageObservation::Packet(packet),
            source,
        )
    }
    fn excluded(reason: ExclusionReason) -> PrefixDecision {
        exclude(reason)
    }

    #[test]
    fn n131_host_and_message_order() {
        assert_eq!(
            server_callback_prefix(
                HostObservation::Unavailable,
                MessageObservation::Unavailable,
                SourceObservation::Unavailable
            ),
            PrefixDecision::Unavailable(Unavailable::Host)
        );
        assert_eq!(
            server_callback_prefix(
                HostObservation::Absent,
                MessageObservation::Unavailable,
                SourceObservation::Unavailable
            ),
            excluded(ExclusionReason::HostAbsent)
        );
        assert_eq!(
            server_callback_prefix(
                HostObservation::Present,
                MessageObservation::Unavailable,
                SourceObservation::Unavailable
            ),
            PrefixDecision::Unavailable(Unavailable::Message)
        );
        assert_eq!(
            server_callback_prefix(
                HostObservation::Present,
                MessageObservation::Null,
                SourceObservation::Unavailable
            ),
            excluded(ExclusionReason::MessageNull)
        );
    }

    #[test]
    fn n131_short_and_flag_before_source() {
        assert_eq!(
            decide(&packet(1, &[1, 2, 3], &[]), SourceObservation::Unavailable),
            excluded(ExclusionReason::ShortPayload)
        );
        assert_eq!(
            decide(
                &packet(0, &[1, 2, 3, 4], &[]),
                SourceObservation::Unavailable
            ),
            excluded(ExclusionReason::FlagOneClear)
        );
    }

    #[test]
    fn n131_source_precedes_unknown_and_restriction() {
        for flags in [1, 3] {
            let p = packet(flags, &0x1234_5678u32.to_le_bytes(), &[]);
            assert_eq!(
                decide(&p, SourceObservation::Unavailable),
                PrefixDecision::Unavailable(Unavailable::Source8 {
                    id: 0x1234_5678,
                    flags
                })
            );
            let reason = if flags == 1 {
                ExclusionReason::UnknownId
            } else {
                ExclusionReason::FlagTwoRestriction
            };
            assert_eq!(
                decide(&p, SourceObservation::Observed([0; 8])),
                excluded(reason)
            );
        }
    }

    #[test]
    fn n131_recognized_branches_and_exception_preserve_source() {
        let source8 = [1, 2, 3, 4, 5, 6, 0xa7, 0xb8];
        for (id, branch) in [
            (0x1110_44ecu32, RecognizedId::Id111044ec),
            (0xbbba_1564, RecognizedId::Idbbba1564),
            (0xccca_5e62, RecognizedId::Idccca5e62),
            (0xeee1_91ae, RecognizedId::Ideee191ae),
        ] {
            let flags = if id == 0xeee1_91ae { 3 } else { 1 };
            let p = packet(flags, &id.to_le_bytes(), &[]);
            assert_eq!(
                decide(&p, SourceObservation::Observed(source8)),
                PrefixDecision::RecognizedUnresolved {
                    branch,
                    id,
                    flags,
                    source8
                }
            );
            if flags == 1 {
                let restricted = packet(3, &id.to_le_bytes(), &[]);
                assert_eq!(
                    decide(&restricted, SourceObservation::Observed(source8)),
                    excluded(ExclusionReason::FlagTwoRestriction)
                );
            }
        }
    }

    #[test]
    fn n131_used_extent_and_input_are_stable() {
        let p = packet(1, &[1, 2, 3], &[4, 5, 6, 7, 8]);
        let before = p.bytes().to_vec();
        let storage_before = p.storage().to_vec();
        let used = p.used();
        assert_eq!(
            decide(&p, SourceObservation::Unavailable),
            excluded(ExclusionReason::ShortPayload)
        );
        assert_eq!(p.used(), used);
        assert_eq!(p.bytes(), before);
        assert_eq!(p.storage(), storage_before);
    }

    #[test]
    fn n131_invalid_materialization_is_rejected_before_classification() {
        let mut p = PacketBuffer::try_new(16, 128).unwrap();
        assert_eq!(
            p.materialize(&[0; 23], &mut Clock),
            Err(MaterializeError::ShortSource)
        );
        let mut invalid = [0u8; 24];
        invalid[..2].copy_from_slice(&25u16.to_le_bytes());
        assert_eq!(
            p.materialize(&invalid, &mut Clock),
            Err(MaterializeError::InvalidDeclaredCount)
        );
        invalid[..2].copy_from_slice(&23u16.to_le_bytes());
        assert_eq!(
            p.materialize(&invalid, &mut Clock),
            Err(MaterializeError::InvalidDeclaredCount)
        );
        assert_eq!(p.used(), 24);
    }
}
