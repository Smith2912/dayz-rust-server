//! Controlled, bounded model of the CCCA callback prefix; not a native callback.
use crate::server_callback_prefix::{
    HostObservation, MessageObservation, PrefixDecision, RecognizedId, SourceObservation,
    server_callback_prefix,
};

const RECORD_SIZE: usize = 24;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Observation<T> {
    Unavailable,
    Known(T),
}

pub enum TableSeed<'a> {
    Unavailable,
    Records {
        bytes: &'a [u8],
        count: usize,
        capacity: usize,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SeedError {
    CapacityOverflow,
    CountExceedsCapacity,
    InvalidRecordBytes,
    AllocationFailed,
}

struct RecordTable {
    records: Vec<[u8; RECORD_SIZE]>,
    limit: usize,
}

pub struct ControlledServerState {
    enabled: Observation<u8>,
    comparison: Observation<u32>,
    table: Option<RecordTable>,
    table_b: Option<RecordTable>,
    global_slot: GlobalSlotObservation,
}

impl ControlledServerState {
    /// Caller-selected seed, not evidence of live state or materialization success.
    pub fn try_new(
        enabled: Observation<u8>,
        comparison: Observation<u32>,
        table: TableSeed<'_>,
    ) -> Result<Self, SeedError> {
        let table = match table {
            TableSeed::Unavailable => None,
            TableSeed::Records {
                bytes,
                count,
                capacity,
            } => {
                if capacity > i32::MAX as usize
                    || capacity
                        .checked_mul(RECORD_SIZE)
                        .filter(|n| *n <= isize::MAX as usize)
                        .is_none()
                {
                    return Err(SeedError::CapacityOverflow);
                }
                if count > capacity {
                    return Err(SeedError::CountExceedsCapacity);
                }
                if count.checked_mul(RECORD_SIZE) != Some(bytes.len()) {
                    return Err(SeedError::InvalidRecordBytes);
                }
                let mut records = Vec::new();
                records
                    .try_reserve_exact(capacity)
                    .map_err(|_| SeedError::AllocationFailed)?;
                for chunk in bytes.chunks_exact(RECORD_SIZE) {
                    let mut record = [0; RECORD_SIZE];
                    record.copy_from_slice(chunk);
                    records.push(record);
                }
                Some(RecordTable {
                    records,
                    limit: capacity,
                })
            }
        };
        Ok(Self {
            enabled,
            comparison,
            table,
            table_b: None,
            global_slot: GlobalSlotObservation::Unavailable,
        })
    }

    /// Connected mode owns both tables and an explicit, non-native observation.
    pub fn try_new_connected(
        enabled: Observation<u8>,
        comparison: Observation<u32>,
        table_a: TableSeed<'_>,
        table_b: TableSeed<'_>,
        global_slot: GlobalSlotObservation,
    ) -> Result<Self, SeedError> {
        let mut state = Self::try_new(enabled, comparison, table_a)?;
        // Reuse the same validated allocation path, including capacity limits.
        let second = Self::try_new(Observation::Unavailable, Observation::Unavailable, table_b)?;
        state.table_b = second.table;
        state.global_slot = global_slot;
        Ok(state)
    }
    pub fn records_b(&self) -> Option<&[[u8; RECORD_SIZE]]> {
        self.table_b.as_ref().map(|table| table.records.as_slice())
    }
    pub fn global_slot(&self) -> GlobalSlotObservation {
        self.global_slot
    }

    pub fn enabled(&self) -> Observation<u8> {
        self.enabled
    }
    pub fn comparison(&self) -> Observation<u32> {
        self.comparison
    }
    pub fn records(&self) -> Option<&[[u8; RECORD_SIZE]]> {
        self.table.as_ref().map(|table| table.records.as_slice())
    }
    pub fn record_limit(&self) -> Option<usize> {
        self.table.as_ref().map(|table| table.limit)
    }
    pub fn allocated_capacity(&self) -> Option<usize> {
        self.table.as_ref().map(|table| table.records.capacity())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Removal {
    pub index: usize,
    pub record: [u8; RECORD_SIZE],
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LocalExclusion {
    LengthBeforeRecheck,
    LengthAtRecheck,
    NoSourceMatch,
    KeyMismatch,
    ComparisonMismatch,
    SignFlag,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StateDependency {
    Enabled,
    Table,
    Comparison,
}

/// Explicit observation; no native pointer is dereferenced.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GlobalSlotObservation {
    Unavailable,
    KnownNull,
    KnownNonNull(Observation<u8>),
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GlobalGate {
    Zero,
    NonZero,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConnectedStop {
    SecondTableUnavailable,
    SlotUnavailable,
    ByteUnavailable,
    BeforeLaterComparison,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConnectedDecision {
    Earlier(ControlledDecision),
    Stopped {
        source8: [u8; 8],
        removal: Removal,
        filtered_a: usize,
        filtered_b: Option<usize>,
        slot: Option<GlobalSlotObservation>,
        gate: Option<GlobalGate>,
        stop: ConnectedStop,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ControlledDecision {
    Prefix(PrefixDecision),
    OtherBranch(PrefixDecision),
    Excluded {
        reason: LocalExclusion,
        raw_return: u32,
        recheck_reached: bool,
        removal: Option<Removal>,
    },
    Unavailable {
        dependency: StateDependency,
        recheck_reached: bool,
        removal: Option<Removal>,
    },
    HelperUnresolved {
        source8: [u8; 8],
        removal: Removal,
    },
}

fn excluded(
    reason: LocalExclusion,
    recheck_reached: bool,
    removal: Option<Removal>,
) -> ControlledDecision {
    ControlledDecision::Excluded {
        reason,
        raw_return: 14,
        recheck_reached,
        removal,
    }
}

/// Caller must ensure the packet passed its required materialization/clock phase.
/// This function neither establishes that phase nor performs native dispatch.
pub fn controlled_server_prefix(
    state: &mut ControlledServerState,
    host: HostObservation,
    message: MessageObservation<'_>,
    source: SourceObservation,
) -> ControlledDecision {
    let packet = match &message {
        MessageObservation::Packet(packet) => Some(*packet),
        _ => None,
    };
    let prefix = server_callback_prefix(host, message, source);
    let source8 = match prefix {
        PrefixDecision::RecognizedUnresolved {
            branch: RecognizedId::Idccca5e62,
            source8,
            ..
        } => source8,
        PrefixDecision::RecognizedUnresolved { .. } => {
            return ControlledDecision::OtherBranch(prefix);
        }
        _ => return ControlledDecision::Prefix(prefix),
    };
    // N131 can reach CCCA only with a packet. The shared borrow is stable here.
    let payload = &packet.expect("recognized prefix requires a packet").bytes()[24..];
    let enabled = match state.enabled {
        Observation::Known(value) => value != 0,
        Observation::Unavailable => {
            return ControlledDecision::Unavailable {
                dependency: StateDependency::Enabled,
                recheck_reached: false,
                removal: None,
            };
        }
    };
    if payload.len() != 0x105 && !(enabled && payload.len() == 0x101) {
        return excluded(LocalExclusion::LengthBeforeRecheck, false, None);
    }
    if payload.len() != 0x105 {
        return excluded(LocalExclusion::LengthAtRecheck, true, None);
    }
    let crate::client_control_payload::ClientControlPayload::Idccca5e62(view) =
        crate::client_control_payload::ClientControlPayload::decode(payload)
            .expect("recognized ID and exact payload length")
    else {
        unreachable!("prefix selected CCCA")
    };
    let key = view.word_at_101();
    let table = match state.table.as_mut() {
        Some(table) => table,
        None => {
            return ControlledDecision::Unavailable {
                dependency: StateDependency::Table,
                recheck_reached: true,
                removal: None,
            };
        }
    };
    let Some(index) = table
        .records
        .iter()
        .position(|record| record[..6] == source8[..6])
    else {
        return excluded(LocalExclusion::NoSourceMatch, true, None);
    };
    let record = table.records[index];
    if u32::from_le_bytes(record[8..12].try_into().expect("record width")) != key {
        return excluded(LocalExclusion::KeyMismatch, true, None);
    }
    table.records.remove(index);
    let removal = Removal { index, record };
    let comparison = match state.comparison {
        Observation::Known(value) => value,
        Observation::Unavailable => {
            return ControlledDecision::Unavailable {
                dependency: StateDependency::Comparison,
                recheck_reached: true,
                removal: Some(removal),
            };
        }
    };
    let payload_comparison = view.word_at_4();
    if payload_comparison != comparison {
        return excluded(LocalExclusion::ComparisonMismatch, true, Some(removal));
    }
    let value = view.word_at_fb();
    if value.wrapping_sub(20) & 0x8000_0000 != 0 {
        return excluded(LocalExclusion::SignFlag, true, Some(removal));
    }
    ControlledDecision::HelperUnresolved { source8, removal }
}

/// Extends the existing prefix only after its exact gates, retaining partial effects.
pub fn connected_server_prefix(
    state: &mut ControlledServerState,
    host: HostObservation,
    message: MessageObservation<'_>,
    source: SourceObservation,
) -> ConnectedDecision {
    let result = controlled_server_prefix(state, host, message, source);
    let (source8, removal) = match result {
        ControlledDecision::HelperUnresolved { source8, removal } => (source8, removal),
        other => return ConnectedDecision::Earlier(other),
    };
    let a = state.table.as_mut().expect("earlier gate requires table A");
    let before_a = a.records.len();
    a.records.retain(|record| record[..6] != source8[..6]);
    let filtered_a = before_a - a.records.len();
    let Some(b) = state.table_b.as_mut() else {
        return ConnectedDecision::Stopped {
            source8,
            removal,
            filtered_a,
            filtered_b: None,
            slot: None,
            gate: None,
            stop: ConnectedStop::SecondTableUnavailable,
        };
    };
    let before_b = b.records.len();
    b.records.retain(|record| record[..6] != source8[..6]);
    let filtered_b = Some(before_b - b.records.len());
    let slot = state.global_slot;
    let stop = match slot {
        GlobalSlotObservation::Unavailable => ConnectedStop::SlotUnavailable,
        GlobalSlotObservation::KnownNonNull(Observation::Unavailable) => {
            ConnectedStop::ByteUnavailable
        }
        _ => ConnectedStop::BeforeLaterComparison,
    };
    let gate = match slot {
        GlobalSlotObservation::KnownNull
        | GlobalSlotObservation::KnownNonNull(Observation::Known(0)) => Some(GlobalGate::Zero),
        GlobalSlotObservation::KnownNonNull(Observation::Known(_)) => Some(GlobalGate::NonZero),
        _ => None,
    };
    ConnectedDecision::Stopped {
        source8,
        removal,
        filtered_a,
        filtered_b,
        slot: Some(slot),
        gate,
        stop,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::packet_materialization::{MaterializeError, PacketBuffer, PacketClock};

    struct Clock;
    impl PacketClock for Clock {
        type Error = ();
        fn elapsed_micros(&mut self) -> Result<u64, ()> {
            Ok(0)
        }
    }
    fn packet(len: usize, value: u32, comparison: u32, key: u32) -> PacketBuffer {
        let mut bytes = vec![0; 24 + len];
        let count = bytes.len() as u16;
        bytes[..2].copy_from_slice(&count.to_le_bytes());
        bytes[2..4].copy_from_slice(&1u16.to_le_bytes());
        if len >= 4 {
            bytes[24..28].copy_from_slice(&0xccca_5e62u32.to_le_bytes());
        }
        if len >= 8 {
            bytes[28..32].copy_from_slice(&comparison.to_le_bytes());
        }
        if len >= 0xff {
            bytes[24 + 0xfb..24 + 0xff].copy_from_slice(&value.to_le_bytes());
        }
        if len >= 0x105 {
            bytes[24 + 0x101..24 + 0x105].copy_from_slice(&key.to_le_bytes());
        }
        let mut packet = PacketBuffer::try_new(len, 1024).unwrap();
        packet.materialize(&bytes, &mut Clock).unwrap();
        packet
    }
    fn record(source: [u8; 6], key: u32, marker: u8) -> [u8; 24] {
        let mut r = [marker; 24];
        r[..6].copy_from_slice(&source);
        r[8..12].copy_from_slice(&key.to_le_bytes());
        r
    }
    fn state(
        enabled: Observation<u8>,
        comparison: Observation<u32>,
        records: &[[u8; 24]],
    ) -> ControlledServerState {
        let bytes: Vec<u8> = records.iter().flatten().copied().collect();
        ControlledServerState::try_new(
            enabled,
            comparison,
            TableSeed::Records {
                bytes: &bytes,
                count: records.len(),
                capacity: records.len() + 2,
            },
        )
        .unwrap()
    }
    fn run(
        state: &mut ControlledServerState,
        packet: &PacketBuffer,
        source: [u8; 8],
    ) -> ControlledDecision {
        controlled_server_prefix(
            state,
            HostObservation::Present,
            MessageObservation::Packet(packet),
            SourceObservation::Observed(source),
        )
    }

    #[test]
    fn n133_guard_order_and_unknowns() {
        let mut s = ControlledServerState::try_new(
            Observation::Unavailable,
            Observation::Unavailable,
            TableSeed::Unavailable,
        )
        .unwrap();
        let p = packet(0x105, 20, 9, 7);
        assert_eq!(
            controlled_server_prefix(
                &mut s,
                HostObservation::Unavailable,
                MessageObservation::Packet(&p),
                SourceObservation::Unavailable
            ),
            ControlledDecision::Prefix(PrefixDecision::Unavailable(
                crate::server_callback_prefix::Unavailable::Host
            ))
        );
        assert!(matches!(
            controlled_server_prefix(
                &mut s,
                HostObservation::Present,
                MessageObservation::Packet(&p),
                SourceObservation::Unavailable
            ),
            ControlledDecision::Prefix(PrefixDecision::Unavailable(
                crate::server_callback_prefix::Unavailable::Source8 { .. }
            ))
        ));
        assert_eq!(
            run(&mut s, &p, [1; 8]),
            ControlledDecision::Unavailable {
                dependency: StateDependency::Enabled,
                recheck_reached: false,
                removal: None
            }
        );
        let mut s = ControlledServerState::try_new(
            Observation::Known(1),
            Observation::Known(9),
            TableSeed::Unavailable,
        )
        .unwrap();
        assert_eq!(
            run(&mut s, &p, [1; 8]),
            ControlledDecision::Unavailable {
                dependency: StateDependency::Table,
                recheck_reached: true,
                removal: None
            }
        );
    }

    #[test]
    fn n133_length_gates() {
        let p = packet(0x101, 20, 9, 7);
        for (enabled, reason, reached) in [
            (0, LocalExclusion::LengthBeforeRecheck, false),
            (1, LocalExclusion::LengthAtRecheck, true),
        ] {
            let mut s = state(Observation::Known(enabled), Observation::Unavailable, &[]);
            assert_eq!(run(&mut s, &p, [1; 8]), excluded(reason, reached, None));
        }
    }

    #[test]
    fn n133_first_source_mismatch_stops_and_removals_preserve_tail() {
        let src = [1, 2, 3, 4, 5, 6];
        let a = record(src, 8, 0xa1);
        let b = record(src, 7, 0xb2);
        let p = packet(0x105, 20, 9, 7);
        let mut s = state(Observation::Known(1), Observation::Known(9), &[a, b]);
        assert_eq!(
            run(&mut s, &p, [1, 2, 3, 4, 5, 6, 0xf1, 0xf2]),
            excluded(LocalExclusion::KeyMismatch, true, None)
        );
        assert_eq!(s.records().unwrap(), &[a, b]);
        for index in 0..3 {
            let mut records = [
                record([9; 6], 7, 0xa1),
                record([8; 6], 7, 0xb2),
                record([7; 6], 7, 0xc3),
            ];
            records[index] = record(src, 7, 0xd4);
            let mut s = state(Observation::Known(1), Observation::Known(9), &records);
            let cap = s.allocated_capacity();
            let source8 = [1, 2, 3, 4, 5, 6, 0xf1, 0xf2];
            assert_eq!(
                run(&mut s, &p, source8),
                ControlledDecision::HelperUnresolved {
                    source8,
                    removal: Removal {
                        index,
                        record: records[index]
                    }
                }
            );
            let expected: Vec<_> = records
                .iter()
                .enumerate()
                .filter_map(|(i, r)| (i != index).then_some(*r))
                .collect();
            assert_eq!(s.records().unwrap(), expected);
            assert_eq!(s.allocated_capacity(), cap);
        }
    }

    #[test]
    fn n133_partial_effects_and_sign_vectors() {
        let src = [1, 2, 3, 4, 5, 6];
        let r = record(src, 7, 0x91);
        let source8 = [1, 2, 3, 4, 5, 6, 0xaa, 0xbb];
        for (value, reject) in [
            (0, true),
            (19, true),
            (20, false),
            (0x7fff_ffff, false),
            (0x8000_0000, false),
            (0x8000_0014, true),
            (0xffff_ffff, true),
        ] {
            let mut s = state(Observation::Known(1), Observation::Known(9), &[r]);
            let result = run(&mut s, &packet(0x105, value, 9, 7), source8);
            let removal = Removal {
                index: 0,
                record: r,
            };
            assert_eq!(
                result,
                if reject {
                    excluded(LocalExclusion::SignFlag, true, Some(removal))
                } else {
                    ControlledDecision::HelperUnresolved { source8, removal }
                }
            );
            assert!(s.records().unwrap().is_empty());
        }
        for comparison in [Observation::Unavailable, Observation::Known(10)] {
            let mut s = state(Observation::Known(1), comparison, &[r]);
            let removal = Some(Removal {
                index: 0,
                record: r,
            });
            let expected = if comparison == Observation::Unavailable {
                ControlledDecision::Unavailable {
                    dependency: StateDependency::Comparison,
                    recheck_reached: true,
                    removal,
                }
            } else {
                excluded(LocalExclusion::ComparisonMismatch, true, removal)
            };
            assert_eq!(run(&mut s, &packet(0x105, 20, 9, 7), source8), expected);
            assert!(s.records().unwrap().is_empty());
        }
    }

    #[test]
    fn n133_seed_bounds_and_materialization_phase() {
        assert!(matches!(
            ControlledServerState::try_new(
                Observation::Unavailable,
                Observation::Unavailable,
                TableSeed::Records {
                    bytes: &[],
                    count: 0,
                    capacity: usize::MAX
                }
            ),
            Err(SeedError::CapacityOverflow)
        ));
        assert!(matches!(
            ControlledServerState::try_new(
                Observation::Unavailable,
                Observation::Unavailable,
                TableSeed::Records {
                    bytes: &[],
                    count: 1,
                    capacity: 0
                }
            ),
            Err(SeedError::CountExceedsCapacity)
        ));
        assert!(matches!(
            ControlledServerState::try_new(
                Observation::Unavailable,
                Observation::Unavailable,
                TableSeed::Records {
                    bytes: &[0; 23],
                    count: 1,
                    capacity: 1
                }
            ),
            Err(SeedError::InvalidRecordBytes)
        ));
        let mut p = PacketBuffer::try_new(1, 64).unwrap();
        assert_eq!(
            p.materialize(&[0; 23], &mut Clock),
            Err(MaterializeError::ShortSource)
        );
        let mut truncated = [0; 24];
        truncated[..2].copy_from_slice(&25u16.to_le_bytes());
        assert_eq!(
            p.materialize(&truncated, &mut Clock),
            Err(MaterializeError::InvalidDeclaredCount)
        );
        // The old buffer remains accessible; the caller must gate the next phase.
        assert_eq!(p.used(), 24);
    }
    #[test]
    fn n133_known_empty_and_no_source_precede_later_state() {
        let target = [1, 2, 3, 4, 5, 6, 0xab, 0xcd];
        for rows in [vec![], vec![record([9; 6], 7, 0x71)]] {
            for enabled in [0, 255] {
                let mut s = state(Observation::Known(enabled), Observation::Unavailable, &rows);
                let p = packet(0x105, 20, 9, 7);
                let bytes_before = p.bytes().to_vec();
                assert_eq!(
                    run(&mut s, &p, target),
                    excluded(LocalExclusion::NoSourceMatch, true, None)
                );
                assert_eq!(s.records().unwrap(), rows);
                assert_eq!(p.bytes(), bytes_before);
            }
        }
    }

    #[test]
    fn n133_other_recognized_branch_stays_unresolved_without_state_access() {
        let mut bytes = vec![0; 28];
        bytes[..2].copy_from_slice(&28u16.to_le_bytes());
        bytes[2..4].copy_from_slice(&1u16.to_le_bytes());
        bytes[24..28].copy_from_slice(&0x1110_44ecu32.to_le_bytes());
        let mut p = PacketBuffer::try_new(4, 28).unwrap();
        p.materialize(&bytes, &mut Clock).unwrap();
        let mut s = ControlledServerState::try_new(
            Observation::Unavailable,
            Observation::Unavailable,
            TableSeed::Unavailable,
        )
        .unwrap();
        let source8 = [1, 2, 3, 4, 5, 6, 7, 8];
        assert!(
            matches!(run(&mut s, &p, source8), ControlledDecision::OtherBranch(PrefixDecision::RecognizedUnresolved { branch: RecognizedId::Id111044ec, source8: actual, .. }) if actual == source8)
        );
        assert_eq!(s.enabled(), Observation::Unavailable);
        assert_eq!(s.comparison(), Observation::Unavailable);
        assert!(s.records().is_none());
    }
    #[test]
    fn n175_connected_seeds_validate_bounds_and_no_growth() {
        assert!(matches!(
            ControlledServerState::try_new_connected(
                Observation::Known(1),
                Observation::Known(1),
                TableSeed::Records {
                    bytes: &[1; 23],
                    count: 1,
                    capacity: 1
                },
                TableSeed::Unavailable,
                GlobalSlotObservation::KnownNull
            ),
            Err(SeedError::InvalidRecordBytes)
        ));
        assert!(matches!(
            ControlledServerState::try_new_connected(
                Observation::Known(1),
                Observation::Known(1),
                TableSeed::Unavailable,
                TableSeed::Records {
                    bytes: &[],
                    count: 1,
                    capacity: 0
                },
                GlobalSlotObservation::KnownNull
            ),
            Err(SeedError::CountExceedsCapacity)
        ));
        let source = [1, 2, 3, 4, 5, 6, 7, 8];
        let mut alt = source;
        alt[6] = 99;
        let rec = record(source[..6].try_into().unwrap(), 19, 1);
        let second = record(source[..6].try_into().unwrap(), 22, 2);
        let data = [rec, second].concat();
        let mut state = ControlledServerState::try_new_connected(
            Observation::Known(1),
            Observation::Known(7),
            TableSeed::Records {
                bytes: &data,
                count: 2,
                capacity: 4,
            },
            TableSeed::Records {
                bytes: &data,
                count: 2,
                capacity: 4,
            },
            GlobalSlotObservation::KnownNull,
        )
        .unwrap();
        let cap_a = state.table.as_ref().unwrap().records.capacity();
        let cap_b = state.table_b.as_ref().unwrap().records.capacity();
        let pkt = packet(0x105, 20, 7, 19);
        let r = connected_server_prefix(
            &mut state,
            HostObservation::Present,
            MessageObservation::Packet(&pkt),
            SourceObservation::Observed(alt),
        );
        assert!(
            matches!(r,ConnectedDecision::Stopped { source8,filtered_a:1,filtered_b:Some(2),.. } if source8==alt)
        );
        for _ in 0..10 {
            let _ = connected_server_prefix(
                &mut state,
                HostObservation::Present,
                MessageObservation::Packet(&pkt),
                SourceObservation::Observed(alt),
            );
        }
        assert_eq!(state.table.as_ref().unwrap().records.capacity(), cap_a);
        assert_eq!(state.table_b.as_ref().unwrap().records.capacity(), cap_b);
    }
}
