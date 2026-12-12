// Synthetic tick-roster test cases.
use dayz_world::{Error, PlayerTicks, RosterEntry, StepKind, TickInput};

// C34 expresses clocks and guards as separate arrays. The crate pairs them
// structurally; this test-only adapter rejects unpaired arrays before calling it.
fn pair_inputs(clocks: &[i64], guards: &[(bool, bool)]) -> Result<Vec<TickInput>, Error> {
    if clocks.len() != guards.len() {
        return Err(Error::InputCount);
    }
    Ok(clocks
        .iter()
        .zip(guards)
        .map(|(&clock, &(selected, alive))| TickInput {
            clock,
            selected,
            alive,
        })
        .collect())
}

#[test]
fn c34_empty_cursor_preserved() {
    let mut store = PlayerTicks::new(1, 7_u32).unwrap();
    let roster = vec![];
    let inputs = pair_inputs(&[], &[]);
    assert_eq!(store.cursor(), 7_u32);
    let report = store.tick(&roster, &inputs.unwrap()).unwrap();
    assert_eq!(report.final_cursor, 7_u32);
    assert!(!report.original_operations_run);
    assert_eq!(report.steps.len(), 0);
}

#[test]
fn c34_one_first_at_zero() {
    let mut store = PlayerTicks::new(1, 0_u32).unwrap();
    let id_a = store.insert(f32::from_bits(0xbf800000_u32)).unwrap();
    let roster = vec![RosterEntry::Record(id_a)];
    let inputs = pair_inputs(&[0_i64], &[(false, false)]);
    assert_eq!(store.cursor(), 0_u32);
    assert_eq!(store.last_tick(id_a).unwrap().to_bits(), 0xbf800000_u32);
    let report = store.tick(&roster, &inputs.unwrap()).unwrap();
    assert_eq!(report.final_cursor, 1_u32);
    assert!(!report.original_operations_run);
    assert_eq!(report.steps.len(), 1);
    assert_eq!(report.steps[0].roster_index, 0);
    assert_eq!(
        report.steps[0].kind,
        StepKind::EarlyReturn {
            record: id_a,
            previous_bits: 0xbf800000_u32,
            current_bits: 0x00000000_u32,
            delta_bits: 0x00000000_u32
        }
    );
    assert_eq!(store.last_tick(id_a).unwrap().to_bits(), 0x00000000_u32);
}

#[test]
fn c34_one_first_at_max_clock() {
    let mut store = PlayerTicks::new(1, 0_u32).unwrap();
    let id_a = store.insert(f32::from_bits(0xbf800000_u32)).unwrap();
    let roster = vec![RosterEntry::Record(id_a)];
    let inputs = pair_inputs(&[16777216_i64], &[(false, true)]);
    assert_eq!(store.cursor(), 0_u32);
    assert_eq!(store.last_tick(id_a).unwrap().to_bits(), 0xbf800000_u32);
    let report = store.tick(&roster, &inputs.unwrap()).unwrap();
    assert_eq!(report.final_cursor, 1_u32);
    assert!(!report.original_operations_run);
    assert_eq!(report.steps.len(), 1);
    assert_eq!(report.steps[0].roster_index, 0);
    assert_eq!(
        report.steps[0].kind,
        StepKind::EarlyReturn {
            record: id_a,
            previous_bits: 0xbf800000_u32,
            current_bits: 0x4b800000_u32,
            delta_bits: 0x00000000_u32
        }
    );
    assert_eq!(store.last_tick(id_a).unwrap().to_bits(), 0x4b800000_u32);
}

#[test]
fn c34_one_same_clock() {
    let mut store = PlayerTicks::new(1, 0_u32).unwrap();
    let id_a = store.insert(f32::from_bits(0x447a0000_u32)).unwrap();
    let roster = vec![RosterEntry::Record(id_a)];
    let inputs = pair_inputs(&[1000_i64], &[(true, false)]);
    assert_eq!(store.cursor(), 0_u32);
    assert_eq!(store.last_tick(id_a).unwrap().to_bits(), 0x447a0000_u32);
    let report = store.tick(&roster, &inputs.unwrap()).unwrap();
    assert_eq!(report.final_cursor, 1_u32);
    assert!(!report.original_operations_run);
    assert_eq!(report.steps.len(), 1);
    assert_eq!(report.steps[0].roster_index, 0);
    assert_eq!(
        report.steps[0].kind,
        StepKind::EarlyReturn {
            record: id_a,
            previous_bits: 0x447a0000_u32,
            current_bits: 0x447a0000_u32,
            delta_bits: 0x00000000_u32
        }
    );
    assert_eq!(store.last_tick(id_a).unwrap().to_bits(), 0x447a0000_u32);
}

#[test]
fn c34_three_wrap_mixed_seed() {
    let mut store = PlayerTicks::new(3, 1_u32).unwrap();
    let id_a = store.insert(f32::from_bits(0xbf800000_u32)).unwrap();
    let id_b = store.insert(f32::from_bits(0x447a0000_u32)).unwrap();
    let id_c = store.insert(f32::from_bits(0x41880000_u32)).unwrap();
    let roster = vec![
        RosterEntry::Record(id_a),
        RosterEntry::Record(id_b),
        RosterEntry::Record(id_c),
    ];
    let inputs = pair_inputs(
        &[1016_i64, 17_i64, 5000_i64],
        &[(false, true), (true, false), (false, false)],
    );
    assert_eq!(store.cursor(), 1_u32);
    assert_eq!(store.last_tick(id_a).unwrap().to_bits(), 0xbf800000_u32);
    assert_eq!(store.last_tick(id_b).unwrap().to_bits(), 0x447a0000_u32);
    assert_eq!(store.last_tick(id_c).unwrap().to_bits(), 0x41880000_u32);
    let report = store.tick(&roster, &inputs.unwrap()).unwrap();
    assert_eq!(report.final_cursor, 1_u32);
    assert!(!report.original_operations_run);
    assert_eq!(report.steps.len(), 3);
    assert_eq!(report.steps[0].roster_index, 1);
    assert_eq!(
        report.steps[0].kind,
        StepKind::EarlyReturn {
            record: id_b,
            previous_bits: 0x447a0000_u32,
            current_bits: 0x447e0000_u32,
            delta_bits: 0x3c83126f_u32
        }
    );
    assert_eq!(report.steps[1].roster_index, 2);
    assert_eq!(
        report.steps[1].kind,
        StepKind::EarlyReturn {
            record: id_c,
            previous_bits: 0x41880000_u32,
            current_bits: 0x41880000_u32,
            delta_bits: 0x00000000_u32
        }
    );
    assert_eq!(report.steps[2].roster_index, 0);
    assert_eq!(
        report.steps[2].kind,
        StepKind::EarlyReturn {
            record: id_a,
            previous_bits: 0xbf800000_u32,
            current_bits: 0x459c4000_u32,
            delta_bits: 0x00000000_u32
        }
    );
    assert_eq!(store.last_tick(id_a).unwrap().to_bits(), 0x459c4000_u32);
    assert_eq!(store.last_tick(id_b).unwrap().to_bits(), 0x447e0000_u32);
    assert_eq!(store.last_tick(id_c).unwrap().to_bits(), 0x41880000_u32);
}

#[test]
fn c34_exact_five() {
    let mut store = PlayerTicks::new(5, 0_u32).unwrap();
    let id_a = store.insert(f32::from_bits(0x41200000_u32)).unwrap();
    let id_b = store.insert(f32::from_bits(0x41a00000_u32)).unwrap();
    let id_c = store.insert(f32::from_bits(0x41f00000_u32)).unwrap();
    let id_d = store.insert(f32::from_bits(0x42200000_u32)).unwrap();
    let id_e = store.insert(f32::from_bits(0x42480000_u32)).unwrap();
    let roster = vec![
        RosterEntry::Record(id_a),
        RosterEntry::Record(id_b),
        RosterEntry::Record(id_c),
        RosterEntry::Record(id_d),
        RosterEntry::Record(id_e),
    ];
    let inputs = pair_inputs(
        &[11_i64, 22_i64, 33_i64, 44_i64, 55_i64],
        &[
            (false, true),
            (true, false),
            (false, false),
            (false, true),
            (true, false),
        ],
    );
    assert_eq!(store.cursor(), 0_u32);
    assert_eq!(store.last_tick(id_a).unwrap().to_bits(), 0x41200000_u32);
    assert_eq!(store.last_tick(id_b).unwrap().to_bits(), 0x41a00000_u32);
    assert_eq!(store.last_tick(id_c).unwrap().to_bits(), 0x41f00000_u32);
    assert_eq!(store.last_tick(id_d).unwrap().to_bits(), 0x42200000_u32);
    assert_eq!(store.last_tick(id_e).unwrap().to_bits(), 0x42480000_u32);
    let report = store.tick(&roster, &inputs.unwrap()).unwrap();
    assert_eq!(report.final_cursor, 5_u32);
    assert!(!report.original_operations_run);
    assert_eq!(report.steps.len(), 5);
    assert_eq!(report.steps[0].roster_index, 0);
    assert_eq!(
        report.steps[0].kind,
        StepKind::EarlyReturn {
            record: id_a,
            previous_bits: 0x41200000_u32,
            current_bits: 0x41300000_u32,
            delta_bits: 0x3a83126f_u32
        }
    );
    assert_eq!(report.steps[1].roster_index, 1);
    assert_eq!(
        report.steps[1].kind,
        StepKind::EarlyReturn {
            record: id_b,
            previous_bits: 0x41a00000_u32,
            current_bits: 0x41b00000_u32,
            delta_bits: 0x3b03126f_u32
        }
    );
    assert_eq!(report.steps[2].roster_index, 2);
    assert_eq!(
        report.steps[2].kind,
        StepKind::EarlyReturn {
            record: id_c,
            previous_bits: 0x41f00000_u32,
            current_bits: 0x42040000_u32,
            delta_bits: 0x3b449ba6_u32
        }
    );
    assert_eq!(report.steps[3].roster_index, 3);
    assert_eq!(
        report.steps[3].kind,
        StepKind::EarlyReturn {
            record: id_d,
            previous_bits: 0x42200000_u32,
            current_bits: 0x42300000_u32,
            delta_bits: 0x3b83126f_u32
        }
    );
    assert_eq!(report.steps[4].roster_index, 4);
    assert_eq!(
        report.steps[4].kind,
        StepKind::EarlyReturn {
            record: id_e,
            previous_bits: 0x42480000_u32,
            current_bits: 0x425c0000_u32,
            delta_bits: 0x3ba3d70b_u32
        }
    );
    assert_eq!(store.last_tick(id_a).unwrap().to_bits(), 0x41300000_u32);
    assert_eq!(store.last_tick(id_b).unwrap().to_bits(), 0x41b00000_u32);
    assert_eq!(store.last_tick(id_c).unwrap().to_bits(), 0x42040000_u32);
    assert_eq!(store.last_tick(id_d).unwrap().to_bits(), 0x42300000_u32);
    assert_eq!(store.last_tick(id_e).unwrap().to_bits(), 0x425c0000_u32);
}

#[test]
fn c34_seven_wrap_one_uncastable() {
    let mut store = PlayerTicks::new(5, 5_u32).unwrap();
    let id_a = store.insert(f32::from_bits(0x42c80000_u32)).unwrap();
    let id_b = store.insert(f32::from_bits(0x42ca0000_u32)).unwrap();
    let id_c = store.insert(f32::from_bits(0x43fa0000_u32)).unwrap();
    let id_d = store.insert(f32::from_bits(0x42c60000_u32)).unwrap();
    let id_e = store.insert(f32::from_bits(0x447a0000_u32)).unwrap();
    let roster = vec![
        RosterEntry::Record(id_a),
        RosterEntry::Uncastable,
        RosterEntry::Record(id_b),
        RosterEntry::Record(id_c),
        RosterEntry::Uncastable,
        RosterEntry::Record(id_d),
        RosterEntry::Record(id_e),
    ];
    let inputs = pair_inputs(
        &[100_i64, 2000_i64, 102_i64, 101_i64],
        &[(true, false), (false, true), (false, false), (true, false)],
    );
    assert_eq!(store.cursor(), 5_u32);
    assert_eq!(store.last_tick(id_a).unwrap().to_bits(), 0x42c80000_u32);
    assert_eq!(store.last_tick(id_b).unwrap().to_bits(), 0x42ca0000_u32);
    assert_eq!(store.last_tick(id_c).unwrap().to_bits(), 0x43fa0000_u32);
    assert_eq!(store.last_tick(id_d).unwrap().to_bits(), 0x42c60000_u32);
    assert_eq!(store.last_tick(id_e).unwrap().to_bits(), 0x447a0000_u32);
    let report = store.tick(&roster, &inputs.unwrap()).unwrap();
    assert_eq!(report.final_cursor, 3_u32);
    assert!(!report.original_operations_run);
    assert_eq!(report.steps.len(), 5);
    assert_eq!(report.steps[0].roster_index, 5);
    assert_eq!(
        report.steps[0].kind,
        StepKind::EarlyReturn {
            record: id_d,
            previous_bits: 0x42c60000_u32,
            current_bits: 0x42c80000_u32,
            delta_bits: 0x3a83126f_u32
        }
    );
    assert_eq!(report.steps[1].roster_index, 6);
    assert_eq!(
        report.steps[1].kind,
        StepKind::EarlyReturn {
            record: id_e,
            previous_bits: 0x447a0000_u32,
            current_bits: 0x44fa0000_u32,
            delta_bits: 0x3f800000_u32
        }
    );
    assert_eq!(report.steps[2].roster_index, 0);
    assert_eq!(
        report.steps[2].kind,
        StepKind::EarlyReturn {
            record: id_a,
            previous_bits: 0x42c80000_u32,
            current_bits: 0x42cc0000_u32,
            delta_bits: 0x3b03126f_u32
        }
    );
    assert_eq!(report.steps[3].roster_index, 1);
    assert_eq!(report.steps[3].kind, StepKind::Uncastable);
    assert_eq!(report.steps[4].roster_index, 2);
    assert_eq!(
        report.steps[4].kind,
        StepKind::EarlyReturn {
            record: id_b,
            previous_bits: 0x42ca0000_u32,
            current_bits: 0x42ca0000_u32,
            delta_bits: 0x00000000_u32
        }
    );
    assert_eq!(store.last_tick(id_a).unwrap().to_bits(), 0x42cc0000_u32);
    assert_eq!(store.last_tick(id_b).unwrap().to_bits(), 0x42ca0000_u32);
    assert_eq!(store.last_tick(id_c).unwrap().to_bits(), 0x43fa0000_u32);
    assert_eq!(store.last_tick(id_d).unwrap().to_bits(), 0x42c80000_u32);
    assert_eq!(store.last_tick(id_e).unwrap().to_bits(), 0x44fa0000_u32);
}

#[test]
fn c34_four_three_uncastable() {
    let mut store = PlayerTicks::new(1, 0_u32).unwrap();
    let id_a = store.insert(f32::from_bits(0x41a00000_u32)).unwrap();
    let roster = vec![
        RosterEntry::Uncastable,
        RosterEntry::Record(id_a),
        RosterEntry::Uncastable,
        RosterEntry::Uncastable,
    ];
    let inputs = pair_inputs(&[25_i64], &[(false, true)]);
    assert_eq!(store.cursor(), 0_u32);
    assert_eq!(store.last_tick(id_a).unwrap().to_bits(), 0x41a00000_u32);
    let report = store.tick(&roster, &inputs.unwrap()).unwrap();
    assert_eq!(report.final_cursor, 4_u32);
    assert!(!report.original_operations_run);
    assert_eq!(report.steps.len(), 4);
    assert_eq!(report.steps[0].roster_index, 0);
    assert_eq!(report.steps[0].kind, StepKind::Uncastable);
    assert_eq!(report.steps[1].roster_index, 1);
    assert_eq!(
        report.steps[1].kind,
        StepKind::EarlyReturn {
            record: id_a,
            previous_bits: 0x41a00000_u32,
            current_bits: 0x41c80000_u32,
            delta_bits: 0x3ba3d70b_u32
        }
    );
    assert_eq!(report.steps[2].roster_index, 2);
    assert_eq!(report.steps[2].kind, StepKind::Uncastable);
    assert_eq!(report.steps[3].roster_index, 3);
    assert_eq!(report.steps[3].kind, StepKind::Uncastable);
    assert_eq!(store.last_tick(id_a).unwrap().to_bits(), 0x41c80000_u32);
}

#[test]
fn c34_max_cursor_wrap() {
    let mut store = PlayerTicks::new(1, 4294967295_u32).unwrap();
    let id_a = store.insert(f32::from_bits(0x3f800000_u32)).unwrap();
    let roster = vec![RosterEntry::Record(id_a)];
    let inputs = pair_inputs(&[2_i64], &[(true, false)]);
    assert_eq!(store.cursor(), 4294967295_u32);
    assert_eq!(store.last_tick(id_a).unwrap().to_bits(), 0x3f800000_u32);
    let report = store.tick(&roster, &inputs.unwrap()).unwrap();
    assert_eq!(report.final_cursor, 1_u32);
    assert!(!report.original_operations_run);
    assert_eq!(report.steps.len(), 1);
    assert_eq!(report.steps[0].roster_index, 0);
    assert_eq!(
        report.steps[0].kind,
        StepKind::EarlyReturn {
            record: id_a,
            previous_bits: 0x3f800000_u32,
            current_bits: 0x40000000_u32,
            delta_bits: 0x3a83126f_u32
        }
    );
    assert_eq!(store.last_tick(id_a).unwrap().to_bits(), 0x40000000_u32);
}

#[test]
fn c34_boundary_adjacent() {
    let mut store = PlayerTicks::new(1, 0_u32).unwrap();
    let id_a = store.insert(f32::from_bits(0x4b7fffff_u32)).unwrap();
    let roster = vec![RosterEntry::Record(id_a)];
    let inputs = pair_inputs(&[16777216_i64], &[(false, true)]);
    assert_eq!(store.cursor(), 0_u32);
    assert_eq!(store.last_tick(id_a).unwrap().to_bits(), 0x4b7fffff_u32);
    let report = store.tick(&roster, &inputs.unwrap()).unwrap();
    assert_eq!(report.final_cursor, 1_u32);
    assert!(!report.original_operations_run);
    assert_eq!(report.steps.len(), 1);
    assert_eq!(report.steps[0].roster_index, 0);
    assert_eq!(
        report.steps[0].kind,
        StepKind::EarlyReturn {
            record: id_a,
            previous_bits: 0x4b7fffff_u32,
            current_bits: 0x4b800000_u32,
            delta_bits: 0x3a83126f_u32
        }
    );
    assert_eq!(store.last_tick(id_a).unwrap().to_bits(), 0x4b800000_u32);
}

#[test]
fn c34_boundary_long_elapsed() {
    let mut store = PlayerTicks::new(1, 0_u32).unwrap();
    let id_a = store.insert(f32::from_bits(0x00000000_u32)).unwrap();
    let roster = vec![RosterEntry::Record(id_a)];
    let inputs = pair_inputs(&[16777216_i64], &[(true, false)]);
    assert_eq!(store.cursor(), 0_u32);
    assert_eq!(store.last_tick(id_a).unwrap().to_bits(), 0x00000000_u32);
    let report = store.tick(&roster, &inputs.unwrap()).unwrap();
    assert_eq!(report.final_cursor, 1_u32);
    assert!(!report.original_operations_run);
    assert_eq!(report.steps.len(), 1);
    assert_eq!(report.steps[0].roster_index, 0);
    assert_eq!(
        report.steps[0].kind,
        StepKind::EarlyReturn {
            record: id_a,
            previous_bits: 0x00000000_u32,
            current_bits: 0x4b800000_u32,
            delta_bits: 0x4683126f_u32
        }
    );
    assert_eq!(store.last_tick(id_a).unwrap().to_bits(), 0x4b800000_u32);
}

#[test]
fn c34_two_records_two_calls() {
    let mut store = PlayerTicks::new(2, 0_u32).unwrap();
    let id_a = store.insert(f32::from_bits(0xbf800000_u32)).unwrap();
    let id_b = store.insert(f32::from_bits(0xbf800000_u32)).unwrap();
    let roster = vec![RosterEntry::Record(id_a), RosterEntry::Record(id_b)];
    let inputs = pair_inputs(&[100_i64, 100_i64], &[(false, true), (true, false)]);
    assert_eq!(store.cursor(), 0_u32);
    assert_eq!(store.last_tick(id_a).unwrap().to_bits(), 0xbf800000_u32);
    assert_eq!(store.last_tick(id_b).unwrap().to_bits(), 0xbf800000_u32);
    let report = store.tick(&roster, &inputs.unwrap()).unwrap();
    assert_eq!(report.final_cursor, 2_u32);
    assert!(!report.original_operations_run);
    assert_eq!(report.steps.len(), 2);
    assert_eq!(report.steps[0].roster_index, 0);
    assert_eq!(
        report.steps[0].kind,
        StepKind::EarlyReturn {
            record: id_a,
            previous_bits: 0xbf800000_u32,
            current_bits: 0x42c80000_u32,
            delta_bits: 0x00000000_u32
        }
    );
    assert_eq!(report.steps[1].roster_index, 1);
    assert_eq!(
        report.steps[1].kind,
        StepKind::EarlyReturn {
            record: id_b,
            previous_bits: 0xbf800000_u32,
            current_bits: 0x42c80000_u32,
            delta_bits: 0x00000000_u32
        }
    );
    assert_eq!(store.last_tick(id_a).unwrap().to_bits(), 0x42c80000_u32);
    assert_eq!(store.last_tick(id_b).unwrap().to_bits(), 0x42c80000_u32);
    let roster = vec![RosterEntry::Record(id_a), RosterEntry::Record(id_b)];
    let inputs = pair_inputs(&[101_i64, 125_i64], &[(true, false), (false, true)]);
    assert_eq!(store.cursor(), 2_u32);
    assert_eq!(store.last_tick(id_a).unwrap().to_bits(), 0x42c80000_u32);
    assert_eq!(store.last_tick(id_b).unwrap().to_bits(), 0x42c80000_u32);
    let report = store.tick(&roster, &inputs.unwrap()).unwrap();
    assert_eq!(report.final_cursor, 2_u32);
    assert!(!report.original_operations_run);
    assert_eq!(report.steps.len(), 2);
    assert_eq!(report.steps[0].roster_index, 0);
    assert_eq!(
        report.steps[0].kind,
        StepKind::EarlyReturn {
            record: id_a,
            previous_bits: 0x42c80000_u32,
            current_bits: 0x42ca0000_u32,
            delta_bits: 0x3a83126f_u32
        }
    );
    assert_eq!(report.steps[1].roster_index, 1);
    assert_eq!(
        report.steps[1].kind,
        StepKind::EarlyReturn {
            record: id_b,
            previous_bits: 0x42c80000_u32,
            current_bits: 0x42fa0000_u32,
            delta_bits: 0x3ccccccd_u32
        }
    );
    assert_eq!(store.last_tick(id_a).unwrap().to_bits(), 0x42ca0000_u32);
    assert_eq!(store.last_tick(id_b).unwrap().to_bits(), 0x42fa0000_u32);
}

#[test]
fn c34_max_roster_uncastable() {
    let mut store = PlayerTicks::new(1, 1023_u32).unwrap();
    let roster = vec![RosterEntry::Uncastable; 1024];
    let inputs = pair_inputs(&[], &[]);
    assert_eq!(store.cursor(), 1023_u32);
    let report = store.tick(&roster, &inputs.unwrap()).unwrap();
    assert_eq!(report.final_cursor, 4_u32);
    assert!(!report.original_operations_run);
    assert_eq!(report.steps.len(), 5);
    assert_eq!(report.steps[0].roster_index, 1023);
    assert_eq!(report.steps[0].kind, StepKind::Uncastable);
    assert_eq!(report.steps[1].roster_index, 0);
    assert_eq!(report.steps[1].kind, StepKind::Uncastable);
    assert_eq!(report.steps[2].roster_index, 1);
    assert_eq!(report.steps[2].kind, StepKind::Uncastable);
    assert_eq!(report.steps[3].roster_index, 2);
    assert_eq!(report.steps[3].kind, StepKind::Uncastable);
    assert_eq!(report.steps[4].roster_index, 3);
    assert_eq!(report.steps[4].kind, StepKind::Uncastable);
}

#[test]
fn c34_unsupported_guard_atomic() {
    let mut store = PlayerTicks::new(3, 0_u32).unwrap();
    let id_a = store.insert(f32::from_bits(0x41200000_u32)).unwrap();
    let id_b = store.insert(f32::from_bits(0x41a00000_u32)).unwrap();
    let roster = vec![RosterEntry::Record(id_a), RosterEntry::Record(id_b)];
    let inputs = pair_inputs(&[15_i64, 25_i64], &[(false, true), (true, true)]);
    assert_eq!(
        store.tick(&roster, &inputs.unwrap()),
        Err(Error::UnsupportedGuard)
    );
    assert_eq!(store.cursor(), 0_u32);
    assert_eq!(store.last_tick(id_a).unwrap().to_bits(), 0x41200000_u32);
    assert_eq!(store.last_tick(id_b).unwrap().to_bits(), 0x41a00000_u32);
}

#[test]
fn c34_clock_regression_atomic() {
    let mut store = PlayerTicks::new(3, 0_u32).unwrap();
    let id_a = store.insert(f32::from_bits(0x41200000_u32)).unwrap();
    let id_b = store.insert(f32::from_bits(0x41a00000_u32)).unwrap();
    let roster = vec![RosterEntry::Record(id_a), RosterEntry::Record(id_b)];
    let inputs = pair_inputs(&[15_i64, 19_i64], &[(false, true), (false, true)]);
    assert_eq!(
        store.tick(&roster, &inputs.unwrap()),
        Err(Error::ClockRegressed)
    );
    assert_eq!(store.cursor(), 0_u32);
    assert_eq!(store.last_tick(id_a).unwrap().to_bits(), 0x41200000_u32);
    assert_eq!(store.last_tick(id_b).unwrap().to_bits(), 0x41a00000_u32);
}

#[test]
fn c34_missing_clock() {
    let mut store = PlayerTicks::new(3, 0_u32).unwrap();
    let id_a = store.insert(f32::from_bits(0x41200000_u32)).unwrap();
    let id_b = store.insert(f32::from_bits(0x41a00000_u32)).unwrap();
    let roster = vec![RosterEntry::Record(id_a), RosterEntry::Record(id_b)];
    let inputs = pair_inputs(&[15_i64], &[(false, true), (false, true)]);
    let _ = &roster; // Unpaired arrays cannot be represented by the crate API.
    assert_eq!(inputs, Err(Error::InputCount));
    assert_eq!(store.cursor(), 0_u32);
    assert_eq!(store.last_tick(id_a).unwrap().to_bits(), 0x41200000_u32);
    assert_eq!(store.last_tick(id_b).unwrap().to_bits(), 0x41a00000_u32);
}

#[test]
fn c34_extra_clock() {
    let mut store = PlayerTicks::new(3, 0_u32).unwrap();
    let id_a = store.insert(f32::from_bits(0x41200000_u32)).unwrap();
    let id_b = store.insert(f32::from_bits(0x41a00000_u32)).unwrap();
    let roster = vec![RosterEntry::Record(id_a), RosterEntry::Record(id_b)];
    let inputs = pair_inputs(&[15_i64, 25_i64, 30_i64], &[(false, true), (false, true)]);
    let _ = &roster; // Unpaired arrays cannot be represented by the crate API.
    assert_eq!(inputs, Err(Error::InputCount));
    assert_eq!(store.cursor(), 0_u32);
    assert_eq!(store.last_tick(id_a).unwrap().to_bits(), 0x41200000_u32);
    assert_eq!(store.last_tick(id_b).unwrap().to_bits(), 0x41a00000_u32);
}

#[test]
fn c34_missing_guard() {
    let mut store = PlayerTicks::new(3, 0_u32).unwrap();
    let id_a = store.insert(f32::from_bits(0x41200000_u32)).unwrap();
    let id_b = store.insert(f32::from_bits(0x41a00000_u32)).unwrap();
    let roster = vec![RosterEntry::Record(id_a), RosterEntry::Record(id_b)];
    let inputs = pair_inputs(&[15_i64, 25_i64], &[(false, true)]);
    let _ = &roster; // Unpaired arrays cannot be represented by the crate API.
    assert_eq!(inputs, Err(Error::InputCount));
    assert_eq!(store.cursor(), 0_u32);
    assert_eq!(store.last_tick(id_a).unwrap().to_bits(), 0x41200000_u32);
    assert_eq!(store.last_tick(id_b).unwrap().to_bits(), 0x41a00000_u32);
}

#[test]
fn c34_extra_guard() {
    let mut store = PlayerTicks::new(3, 0_u32).unwrap();
    let id_a = store.insert(f32::from_bits(0x41200000_u32)).unwrap();
    let id_b = store.insert(f32::from_bits(0x41a00000_u32)).unwrap();
    let roster = vec![RosterEntry::Record(id_a), RosterEntry::Record(id_b)];
    let inputs = pair_inputs(
        &[15_i64, 25_i64],
        &[(false, true), (false, true), (false, true)],
    );
    let _ = &roster; // Unpaired arrays cannot be represented by the crate API.
    assert_eq!(inputs, Err(Error::InputCount));
    assert_eq!(store.cursor(), 0_u32);
    assert_eq!(store.last_tick(id_a).unwrap().to_bits(), 0x41200000_u32);
    assert_eq!(store.last_tick(id_b).unwrap().to_bits(), 0x41a00000_u32);
}

#[test]
fn c34_negative_clock() {
    let mut store = PlayerTicks::new(2, 0_u32).unwrap();
    let id_a = store.insert(f32::from_bits(0x00000000_u32)).unwrap();
    let roster = vec![RosterEntry::Record(id_a)];
    let inputs = pair_inputs(&[-1_i64], &[(false, true)]);
    assert_eq!(
        store.tick(&roster, &inputs.unwrap()),
        Err(Error::ClockOutOfRange)
    );
    assert_eq!(store.cursor(), 0_u32);
    assert_eq!(store.last_tick(id_a).unwrap().to_bits(), 0x00000000_u32);
}

#[test]
fn c34_clock_above_limit() {
    let mut store = PlayerTicks::new(2, 0_u32).unwrap();
    let id_a = store.insert(f32::from_bits(0x00000000_u32)).unwrap();
    let roster = vec![RosterEntry::Record(id_a)];
    let inputs = pair_inputs(&[16777217_i64], &[(false, true)]);
    assert_eq!(
        store.tick(&roster, &inputs.unwrap()),
        Err(Error::ClockOutOfRange)
    );
    assert_eq!(store.cursor(), 0_u32);
    assert_eq!(store.last_tick(id_a).unwrap().to_bits(), 0x00000000_u32);
}

#[test]
fn c34_duplicate_outside_batch() {
    let mut store = PlayerTicks::new(6, 0_u32).unwrap();
    let id_a = store.insert(f32::from_bits(0x00000000_u32)).unwrap();
    let id_b = store.insert(f32::from_bits(0x00000000_u32)).unwrap();
    let id_c = store.insert(f32::from_bits(0x00000000_u32)).unwrap();
    let id_d = store.insert(f32::from_bits(0x00000000_u32)).unwrap();
    let id_e = store.insert(f32::from_bits(0x00000000_u32)).unwrap();
    let roster = vec![
        RosterEntry::Record(id_a),
        RosterEntry::Record(id_b),
        RosterEntry::Record(id_c),
        RosterEntry::Record(id_d),
        RosterEntry::Record(id_e),
        RosterEntry::Record(id_a),
    ];
    let inputs = pair_inputs(
        &[0_i64, 0_i64, 0_i64, 0_i64, 0_i64],
        &[
            (false, true),
            (false, true),
            (false, true),
            (false, true),
            (false, true),
        ],
    );
    assert_eq!(
        store.tick(&roster, &inputs.unwrap()),
        Err(Error::DuplicateHandle)
    );
    assert_eq!(store.cursor(), 0_u32);
    assert_eq!(store.last_tick(id_a).unwrap().to_bits(), 0x00000000_u32);
    assert_eq!(store.last_tick(id_b).unwrap().to_bits(), 0x00000000_u32);
    assert_eq!(store.last_tick(id_c).unwrap().to_bits(), 0x00000000_u32);
    assert_eq!(store.last_tick(id_d).unwrap().to_bits(), 0x00000000_u32);
    assert_eq!(store.last_tick(id_e).unwrap().to_bits(), 0x00000000_u32);
}

#[test]
fn c34_stale_outside_batch() {
    let mut store = PlayerTicks::new(6, 0_u32).unwrap();
    let id_old = store.insert(0.0).unwrap();
    store.remove(id_old).unwrap();
    let id_a = store.insert(f32::from_bits(0x00000000_u32)).unwrap();
    let id_b = store.insert(f32::from_bits(0x00000000_u32)).unwrap();
    let id_c = store.insert(f32::from_bits(0x00000000_u32)).unwrap();
    let id_d = store.insert(f32::from_bits(0x00000000_u32)).unwrap();
    let id_e = store.insert(f32::from_bits(0x00000000_u32)).unwrap();
    let roster = vec![
        RosterEntry::Record(id_a),
        RosterEntry::Record(id_b),
        RosterEntry::Record(id_c),
        RosterEntry::Record(id_d),
        RosterEntry::Record(id_e),
        RosterEntry::Record(id_old),
    ];
    let inputs = pair_inputs(
        &[0_i64, 0_i64, 0_i64, 0_i64, 0_i64],
        &[
            (false, true),
            (false, true),
            (false, true),
            (false, true),
            (false, true),
        ],
    );
    assert_eq!(
        store.tick(&roster, &inputs.unwrap()),
        Err(Error::InvalidHandle)
    );
    assert_eq!(store.cursor(), 0_u32);
    assert_eq!(store.last_tick(id_a).unwrap().to_bits(), 0x00000000_u32);
    assert_eq!(store.last_tick(id_b).unwrap().to_bits(), 0x00000000_u32);
    assert_eq!(store.last_tick(id_c).unwrap().to_bits(), 0x00000000_u32);
    assert_eq!(store.last_tick(id_d).unwrap().to_bits(), 0x00000000_u32);
    assert_eq!(store.last_tick(id_e).unwrap().to_bits(), 0x00000000_u32);
}

#[test]
fn c34_foreign_outside_batch() {
    let mut store = PlayerTicks::new(6, 0_u32).unwrap();
    let mut foreign = PlayerTicks::new(1, 0).unwrap();
    let id_f = foreign.insert(0.0).unwrap();
    let id_a = store.insert(f32::from_bits(0x00000000_u32)).unwrap();
    let id_b = store.insert(f32::from_bits(0x00000000_u32)).unwrap();
    let id_c = store.insert(f32::from_bits(0x00000000_u32)).unwrap();
    let id_d = store.insert(f32::from_bits(0x00000000_u32)).unwrap();
    let id_e = store.insert(f32::from_bits(0x00000000_u32)).unwrap();
    let roster = vec![
        RosterEntry::Record(id_a),
        RosterEntry::Record(id_b),
        RosterEntry::Record(id_c),
        RosterEntry::Record(id_d),
        RosterEntry::Record(id_e),
        RosterEntry::Record(id_f),
    ];
    let inputs = pair_inputs(
        &[0_i64, 0_i64, 0_i64, 0_i64, 0_i64],
        &[
            (false, true),
            (false, true),
            (false, true),
            (false, true),
            (false, true),
        ],
    );
    assert_eq!(
        store.tick(&roster, &inputs.unwrap()),
        Err(Error::InvalidHandle)
    );
    assert_eq!(store.cursor(), 0_u32);
    assert_eq!(store.last_tick(id_a).unwrap().to_bits(), 0x00000000_u32);
    assert_eq!(store.last_tick(id_b).unwrap().to_bits(), 0x00000000_u32);
    assert_eq!(store.last_tick(id_c).unwrap().to_bits(), 0x00000000_u32);
    assert_eq!(store.last_tick(id_d).unwrap().to_bits(), 0x00000000_u32);
    assert_eq!(store.last_tick(id_e).unwrap().to_bits(), 0x00000000_u32);
}

#[test]
fn c34_oversize_roster() {
    let mut store = PlayerTicks::new(1, 8_u32).unwrap();
    let roster = vec![RosterEntry::Uncastable; 1025];
    let inputs = pair_inputs(&[], &[]);
    assert_eq!(
        store.tick(&roster, &inputs.unwrap()),
        Err(Error::RosterTooLarge)
    );
    assert_eq!(store.cursor(), 8_u32);
}

#[test]
fn c34_invalid_seed_bit_patterns_are_rejected() {
    let mut store = PlayerTicks::new(1, 0).unwrap();
    assert_eq!(
        store.insert(f32::from_bits(0xbf000000_u32)),
        Err(Error::InvalidSeed)
    );
    assert_eq!(
        store.insert(f32::from_bits(0x3fc00000_u32)),
        Err(Error::InvalidSeed)
    );
    assert_eq!(
        store.insert(f32::from_bits(0x4b800001_u32)),
        Err(Error::InvalidSeed)
    );
    assert_eq!(
        store.insert(f32::from_bits(0x7f800000_u32)),
        Err(Error::InvalidSeed)
    );
    assert_eq!(
        store.insert(f32::from_bits(0xff800000_u32)),
        Err(Error::InvalidSeed)
    );
    assert_eq!(
        store.insert(f32::from_bits(0x7fc00000_u32)),
        Err(Error::InvalidSeed)
    );
    assert!(store.insert(-1.0).is_ok());
}
