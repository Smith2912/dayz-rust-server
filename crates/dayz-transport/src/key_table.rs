//! Fixed-capacity opaque-key storage under the frozen N10 contract.
//!
//! N9's saved bodies support the local equality, copy and counter effects.
//! Owned arrays/value inputs exclude native aliasing; finite exhaustion and
//! pre-maintenance suspension are Rust policies, not recovered native errors.

const CAPACITY: u8 = 16;
const MASK: u8 = CAPACITY - 1;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct OpaqueKey8(pub(crate) [u8; 8]);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct OpaquePayload2(pub(crate) [u8; 2]);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Table16Parts {
    pub(crate) controls: [u8; 16],
    pub(crate) slots: [[u8; 12]; 16],
    pub(crate) live: u32,
    pub(crate) secondary: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct LookupHit {
    pub(crate) slot: Option<u8>,
    pub(crate) probes: u8,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct InsertHit {
    pub(crate) slot: u8,
    pub(crate) probes: u8,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ProbeExhausted;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum InsertStop {
    NeedsMaintenance { requested_capacity: u32 },
    ProbeExhausted,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct KeyTable16 {
    parts: Table16Parts,
}

impl KeyTable16 {
    pub(crate) fn new(seed_slots: [[u8; 12]; 16]) -> Self {
        Self::from_parts(Table16Parts {
            controls: [0x80; 16],
            slots: seed_slots,
            live: 0,
            secondary: 0,
        })
    }

    /// All array/counter bit patterns are admitted without native invariants.
    pub(crate) fn from_parts(parts: Table16Parts) -> Self {
        Self { parts }
    }

    pub(crate) fn snapshot(&self) -> Table16Parts {
        self.parts
    }

    pub(crate) fn lookup(&self, key: OpaqueKey8, hash: u64) -> Result<LookupHit, ProbeExhausted> {
        if self.parts.live == 0 {
            return Ok(LookupHit {
                slot: None,
                probes: 0,
            });
        }

        let fingerprint = (hash & 0x7f) as u8;
        let mut slot = ((hash >> 7) & u64::from(MASK)) as u8;
        for probes in 1..=CAPACITY {
            let index = usize::from(slot);
            let control = self.parts.controls[index];
            if control == fingerprint && self.parts.slots[index][..6] == key.0[..6] {
                return Ok(LookupHit {
                    slot: Some(slot),
                    probes,
                });
            }
            if control == 0x80 {
                return Ok(LookupHit { slot: None, probes });
            }
            slot = (slot + 1) & MASK;
        }
        Err(ProbeExhausted)
    }

    /// Inserts without deduplication; every stop preserves the complete state.
    pub(crate) fn insert_raw(
        &mut self,
        key: OpaqueKey8,
        payload: OpaquePayload2,
    ) -> Result<InsertHit, InsertStop> {
        let sum = self.parts.live.wrapping_add(self.parts.secondary);
        if (sum as f32) / f32::from(CAPACITY) > f32::from_bits(0x3f33_3333) {
            let requested_capacity =
                if (self.parts.live as f32) / f32::from(CAPACITY) > f32::from_bits(0x3ecc_cccd) {
                    32
                } else {
                    16
                };
            // Suspend before the unresolved native maintenance helper.
            return Err(InsertStop::NeedsMaintenance { requested_capacity });
        }

        let first = u32::from_le_bytes([key.0[0], key.0[1], key.0[2], key.0[3]]);
        let second = u16::from_le_bytes([key.0[4], key.0[5]]);
        let hash = first ^ u32::from(second);
        let mut slot = ((hash >> 7) & u32::from(MASK)) as u8;
        for probes in 1..=CAPACITY {
            let index = usize::from(slot);
            if self.parts.controls[index] & 0x80 != 0 {
                // Retain logical native order; exclusive access hides partial writes.
                self.parts.controls[index] = (hash & 0x7f) as u8;
                self.parts.live = self.parts.live.wrapping_add(1);
                self.parts.slots[index][..8].copy_from_slice(&key.0);
                self.parts.slots[index][8..10].copy_from_slice(&payload.0);
                return Ok(InsertHit { slot, probes });
            }
            slot = (slot + 1) & MASK;
        }
        Err(InsertStop::ProbeExhausted)
    }
}

/// Bounded rebuild output data; it does not provide 32-slot lookup/insertion.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Table32Parts {
    pub(crate) controls: [u8; 32],
    pub(crate) slots: [[u8; 12]; 32],
    pub(crate) live: u32,
    pub(crate) secondary: u32,
}

// The frozen variants own fixed arrays; boxing would violate the no-heap policy.
#[allow(clippy::large_enum_variant)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RebuiltTable {
    Capacity16(Table16Parts),
    Capacity32(Table32Parts),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RebuildStop {
    UnsupportedCapacity { requested_capacity: u32 },
    ProbeExhausted { source_slot: u8 },
}

/// Rebuilds an immutable sixteen-slot snapshot into initialized owned storage.
///
/// Capacity admission, seeded unused slots and finite exhaustion are Rust
/// policies. No native allocation, aliasing, publication or cleanup is modeled.
pub(crate) fn rebuild16(
    source: &Table16Parts,
    requested_capacity: u32,
    seed_slots: [[u8; 12]; 32],
) -> Result<RebuiltTable, RebuildStop> {
    let mut destination = match requested_capacity {
        16 => {
            let mut slots = [[0; 12]; 16];
            slots.copy_from_slice(&seed_slots[..16]);
            RebuiltTable::Capacity16(Table16Parts {
                controls: [0x80; 16],
                slots,
                live: source.live,
                secondary: 0,
            })
        }
        32 => RebuiltTable::Capacity32(Table32Parts {
            controls: [0x80; 32],
            slots: seed_slots,
            live: source.live,
            secondary: 0,
        }),
        _ => return Err(RebuildStop::UnsupportedCapacity { requested_capacity }),
    };

    let (controls, slots): (&mut [u8], &mut [[u8; 12]]) = match &mut destination {
        RebuiltTable::Capacity16(parts) => (&mut parts.controls[..], &mut parts.slots[..]),
        RebuiltTable::Capacity32(parts) => (&mut parts.controls[..], &mut parts.slots[..]),
    };
    let mask = controls.len() - 1;
    for (source_index, &control) in source.controls.iter().enumerate() {
        if control & 0x80 != 0 {
            continue;
        }
        let old_slot = &source.slots[source_index];
        let first = u32::from_le_bytes([old_slot[0], old_slot[1], old_slot[2], old_slot[3]]);
        let second = u16::from_le_bytes([old_slot[4], old_slot[5]]);
        let hash = first ^ u32::from(second);
        let mut slot = ((hash >> 7) as usize) & mask;
        let mut vacant = None;
        for _ in 0..controls.len() {
            if controls[slot] & 0x80 != 0 {
                vacant = Some(slot);
                break;
            }
            slot = (slot + 1) & mask;
        }
        let Some(slot) = vacant else {
            // Defensive finite stop: fresh capacity >=16 has room for <=16 entries.
            return Err(RebuildStop::ProbeExhausted {
                source_slot: source_index as u8,
            });
        };
        // Keep the observed logical fingerprint, eight-byte, four-byte order.
        controls[slot] = (hash & 0x7f) as u8;
        slots[slot][..8].copy_from_slice(&old_slot[..8]);
        slots[slot][8..12].copy_from_slice(&old_slot[8..12]);
    }
    Ok(destination)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;

    // Synthetic unit test expectations for KeyTable16.
    const ORACLES: &str = include_str!("../fixtures/key_table_oracles.json");

    fn bytes<const N: usize>(value: &Value) -> [u8; N] {
        let hex = value.as_str().expect("literal hex string");
        assert_eq!(hex.len(), N * 2);
        std::array::from_fn(|i| u8::from_str_radix(&hex[i * 2..i * 2 + 2], 16).unwrap())
    }

    fn number<T: TryFrom<u64>>(value: &Value) -> T {
        value.as_u64().unwrap().try_into().ok().unwrap()
    }

    fn initial_parts(initial: &Value) -> Table16Parts {
        let mut parts = Table16Parts {
            controls: [bytes::<1>(&initial["controls_fill"])[0]; 16],
            slots: [[bytes::<1>(&initial["slot_fill"])[0]; 12]; 16],
            live: number(&initial["live"]),
            secondary: number(&initial["secondary"]),
        };
        // Sparse literal fixture expansion only, with no key/hash/probe logic.
        apply_array_overrides(&mut parts.controls, &initial["control_overrides"], |v| {
            bytes::<1>(v)[0]
        });
        apply_array_overrides(&mut parts.slots, &initial["slot_overrides"], bytes::<12>);
        parts
    }

    fn apply_array_overrides<T: Copy>(
        array: &mut [T; 16],
        overrides: &Value,
        decode: impl Fn(&Value) -> T,
    ) {
        if let Some(overrides) = overrides.as_object() {
            for (index, value) in overrides {
                array[index.parse::<usize>().unwrap()] = decode(value);
            }
        }
    }

    fn apply_expected_delta(parts: &mut Table16Parts, expected: &Value) {
        if expected["unchanged"].as_bool() == Some(true) {
            assert!(expected["delta"].is_null());
            return;
        }
        let delta = &expected["delta"];
        assert!(delta.is_object());
        apply_array_overrides(&mut parts.controls, &delta["controls"], |v| {
            bytes::<1>(v)[0]
        });
        apply_array_overrides(&mut parts.slots, &delta["slots"], bytes::<12>);
        if !delta["live"].is_null() {
            parts.live = number(&delta["live"]);
        }
        if !delta["secondary"].is_null() {
            parts.secondary = number(&delta["secondary"]);
        }
    }

    fn run_operation(table: &mut KeyTable16, expected_parts: &mut Table16Parts, step: &Value) {
        let key = OpaqueKey8(bytes(&step["key"]));
        let expected = &step["expected"];
        match step["operation"].as_str().unwrap() {
            "lookup" => {
                let hash = u64::from_str_radix(step["hash_hex"].as_str().unwrap(), 16).unwrap();
                let literal_result = match expected["result"].as_str().unwrap() {
                    "found" => Ok(LookupHit {
                        slot: Some(number(&expected["slot"])),
                        probes: number(&expected["probes"]),
                    }),
                    "missing" => Ok(LookupHit {
                        slot: None,
                        probes: number(&expected["probes"]),
                    }),
                    "ProbeExhausted" => Err(ProbeExhausted),
                    other => panic!("unknown literal lookup result: {other}"),
                };
                assert_eq!(table.lookup(key, hash), literal_result);
            }
            "insert_raw" => {
                let literal_result = match expected["result"].as_str().unwrap() {
                    "inserted" => Ok(InsertHit {
                        slot: number(&expected["slot"]),
                        probes: number(&expected["probes"]),
                    }),
                    "NeedsMaintenance" => Err(InsertStop::NeedsMaintenance {
                        requested_capacity: number(&expected["requested_capacity"]),
                    }),
                    "ProbeExhausted" => Err(InsertStop::ProbeExhausted),
                    other => panic!("unknown literal insertion result: {other}"),
                };
                assert_eq!(
                    table.insert_raw(key, OpaquePayload2(bytes(&step["payload"]))),
                    literal_result
                );
            }
            other => panic!("unknown fixture operation: {other}"),
        }
        // The expected state is advanced only by literal deltas, never by a
        // candidate snapshot. Followups therefore cannot hide prior corruption.
        apply_expected_delta(expected_parts, expected);
        assert_eq!(table.snapshot(), *expected_parts);
    }

    fn run_case(index: usize) {
        let oracles: Value = serde_json::from_str(ORACLES).unwrap();
        assert_eq!(oracles["cases"].as_array().unwrap().len(), 17);
        let case = &oracles["cases"][index];
        let mut expected_parts = initial_parts(&case["initial"]);
        let mut table = KeyTable16::from_parts(expected_parts);
        assert_eq!(table.snapshot(), expected_parts);
        run_operation(&mut table, &mut expected_parts, case);
        if !case["followup"].is_null() {
            run_operation(&mut table, &mut expected_parts, &case["followup"]);
        }
    }

    #[test]
    fn constructor_preserves_seed_slots() {
        let oracles: Value = serde_json::from_str(ORACLES).unwrap();
        let oracle = &oracles["constructor_oracle"];
        let table = KeyTable16::new([[bytes::<1>(&oracle["seed_slots_fill"])[0]; 12]; 16]);
        let expected = &oracle["expected"];
        assert_eq!(
            table.snapshot(),
            Table16Parts {
                controls: [bytes::<1>(&expected["controls_fill"])[0]; 16],
                slots: [[bytes::<1>(&expected["slots_fill"])[0]; 12]; 16],
                live: number(&expected["live"]),
                secondary: number(&expected["secondary"]),
            }
        );
    }

    macro_rules! fixture_tests {
        ($($name:ident => $index:literal),+ $(,)?) => {
            $(#[test] fn $name() { run_case($index); })+
        };
    }

    fixture_tests! {
        f01_live_zero => 0,
        f02_six_byte_equality => 1,
        f03_dword_collision => 2,
        f04_word_collision => 3,
        f05_empty_stop => 4,
        f06_other_controls => 5,
        f07_reuse_copy_and_padding => 6,
        f08_other_negative_reuse => 7,
        f09_wrap_and_followup => 8,
        f10_duplicate_and_followup => 9,
        f11_supplied_hash_and_followup => 10,
        f12_lookup_exhaustion => 11,
        f13_insertion_exhaustion => 12,
        f14_below_maintenance => 13,
        f15_same_capacity_maintenance => 14,
        f16_double_capacity_maintenance => 15,
        f17_counter_wrap_and_followup => 16,
    }

    mod rebuild {
        use super::*;

        const REBUILD_ORACLES: &str =
            include_str!("../fixtures/key_table_rebuild_oracles.json");

        fn literal_slots32(value: &Value) -> [[u8; 12]; 32] {
            let mut slots = [[bytes::<1>(&value["slot_fill"])[0]; 12]; 32];
            if let Some(overrides) = value["slot_overrides"].as_object() {
                for (index, value) in overrides {
                    slots[index.parse::<usize>().unwrap()] = bytes(value);
                }
            }
            slots
        }

        fn literal_parts32(value: &Value) -> Table32Parts {
            let mut controls = [bytes::<1>(&value["controls_fill"])[0]; 32];
            if let Some(overrides) = value["control_overrides"].as_object() {
                for (index, value) in overrides {
                    controls[index.parse::<usize>().unwrap()] = bytes::<1>(value)[0];
                }
            }
            Table32Parts {
                controls,
                slots: literal_slots32(value),
                live: number(&value["live"]),
                secondary: number(&value["secondary"]),
            }
        }

        fn run_rebuild_case(index: usize) {
            let oracles: Value = serde_json::from_str(REBUILD_ORACLES).unwrap();
            assert_eq!(oracles["cases"].as_array().unwrap().len(), 16);
            let case = &oracles["cases"][index];
            let source = initial_parts(&case["source"]);
            let expected_source = initial_parts(&case["source"]);
            if !case["n10_before"].is_null() {
                let mut table = KeyTable16::from_parts(source);
                let mut expected = expected_source;
                run_operation(&mut table, &mut expected, &case["n10_before"]);
                assert_eq!(table.snapshot(), expected_source);
            }

            let expected = &case["expected"];
            assert_eq!(expected["source_unchanged"].as_bool(), Some(true));
            let literal_result = match expected["result"].as_str().unwrap() {
                "Capacity16" => Ok(RebuiltTable::Capacity16(initial_parts(expected))),
                "Capacity32" => Ok(RebuiltTable::Capacity32(literal_parts32(expected))),
                "UnsupportedCapacity" => {
                    assert_eq!(expected["no_output"].as_bool(), Some(true));
                    Err(RebuildStop::UnsupportedCapacity {
                        requested_capacity: number(&expected["requested_capacity"]),
                    })
                }
                other => panic!("unknown literal rebuild result: {other}"),
            };
            let actual = rebuild16(
                &source,
                number(&case["requested_capacity"]),
                literal_slots32(&case["seed"]),
            );
            // Complete enum/array/counter equality, including every unused seed byte.
            assert_eq!(actual, literal_result);
            assert_eq!(source, expected_source);

            if !case["n10_followup"].is_null() {
                let Ok(RebuiltTable::Capacity16(actual_parts)) = actual else {
                    panic!("followup requires actual capacity16 output");
                };
                let Ok(RebuiltTable::Capacity16(mut expected_parts)) = literal_result else {
                    panic!("followup requires literal capacity16 expectation");
                };
                let mut table = KeyTable16::from_parts(actual_parts);
                run_operation(&mut table, &mut expected_parts, &case["n10_followup"]);
                assert_eq!(source, expected_source);
            }
        }

        macro_rules! rebuild_fixture_tests {
            ($($name:ident => $index:literal),+ $(,)?) => {
                $(#[test] fn $name() { run_rebuild_case($index); })+
            };
        }

        rebuild_fixture_tests! {
            r01_empty_sixteen => 0,
            r02_empty_thirtytwo => 1,
            r03_negative_controls => 2,
            r04_recomputed_fingerprint_and_twelve_bytes => 3,
            r05_word_hash => 4,
            r06_sixteen_collision => 5,
            r07_thirtytwo_split => 6,
            r08_duplicate_source_order => 7,
            r09_sixteen_wrap => 8,
            r10_thirtytwo_wrap => 9,
            r11_full_sixteen_and_lookup_stop => 10,
            r12_live_zero_and_lookup_stop => 11,
            r13_unused_seeds => 12,
            r14_zero_capacity_stop => 13,
            r15_sixtyfour_capacity_stop => 14,
            r16_compaction_and_pending_insert => 15,
        }
    }
}
