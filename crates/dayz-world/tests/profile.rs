use dayz_world::{Error, PlayerTicks, RosterEntry, StepKind, TickInput};

fn input(clock: i64) -> TickInput {
    TickInput {
        clock,
        selected: false,
        alive: true,
    }
}

#[test]
fn empty_and_cardinality_are_atomic() {
    let mut store = PlayerTicks::new(1, u32::MAX).unwrap();
    let id = store.insert(-1.0).unwrap();
    let report = store.tick(&[], &[]).unwrap();
    assert_eq!(report.final_cursor, u32::MAX);
    assert!(report.steps.is_empty());
    assert!(!report.original_operations_run);
    assert_eq!(store.tick(&[], &[input(1)]), Err(Error::InputCount));
    assert_eq!(
        store.tick(&[RosterEntry::Record(id)], &[]),
        Err(Error::InputCount)
    );
    assert_eq!(store.cursor(), u32::MAX);
    assert_eq!(store.last_tick(id), Ok(-1.0));
}

#[test]
fn wrapping_selects_five_and_updates_only_selected_records() {
    let mut store = PlayerTicks::new(7, 5).unwrap();
    let ids: Vec<_> = (0..7).map(|_| store.insert(-1.0).unwrap()).collect();
    let roster: Vec<_> = ids.iter().copied().map(RosterEntry::Record).collect();
    let report = store
        .tick(&roster, &[input(5), input(6), input(7), input(8), input(9)])
        .unwrap();
    assert_eq!(
        report
            .steps
            .iter()
            .map(|s| s.roster_index)
            .collect::<Vec<_>>(),
        [5, 6, 0, 1, 2]
    );
    assert_eq!(report.final_cursor, 3);
    for (i, expected) in [
        (0, 7.0),
        (1, 8.0),
        (2, 9.0),
        (3, -1.0),
        (4, -1.0),
        (5, 5.0),
        (6, 6.0),
    ] {
        assert_eq!(store.last_tick(ids[i]), Ok(expected));
    }
    assert!(
        report
            .steps
            .iter()
            .all(|s| matches!(s.kind, StepKind::EarlyReturn { delta_bits: 0, .. }))
    );
}

#[test]
fn uncastable_first_tick_and_subsequent_tick_follow_input_order() {
    let mut store = PlayerTicks::new(2, 0).unwrap();
    let a = store.insert(-1.0).unwrap();
    let b = store.insert(0.0).unwrap();
    let roster = [
        RosterEntry::Record(a),
        RosterEntry::Uncastable,
        RosterEntry::Record(b),
    ];
    let report = store.tick(&roster, &[input(100), input(1000)]).unwrap();
    assert!(matches!(report.steps[1].kind, StepKind::Uncastable));
    assert!(
        matches!(report.steps[0].kind, StepKind::EarlyReturn { previous_bits, current_bits, delta_bits, .. }
        if previous_bits == (-1.0_f32).to_bits() && current_bits == 100.0_f32.to_bits() && delta_bits == 0)
    );
    assert!(
        matches!(report.steps[2].kind, StepKind::EarlyReturn { delta_bits, .. } if delta_bits == 1.0_f32.to_bits())
    );
    assert_eq!(store.cursor(), 3);
    assert_eq!(store.last_tick(a), Ok(100.0));
    assert_eq!(store.last_tick(b), Ok(1000.0));
}

#[test]
fn preflight_rejects_without_partial_changes() {
    let mut store = PlayerTicks::new(2, 0).unwrap();
    let a = store.insert(10.0).unwrap();
    let b = store.insert(20.0).unwrap();
    let roster = [RosterEntry::Record(a), RosterEntry::Record(b)];
    for (inputs, error) in [
        (
            vec![
                input(11),
                TickInput {
                    clock: 21,
                    selected: true,
                    alive: true,
                },
            ],
            Error::UnsupportedGuard,
        ),
        (vec![input(11), input(19)], Error::ClockRegressed),
        (vec![input(11), input(-1)], Error::ClockOutOfRange),
        (vec![input(11), input(16_777_217)], Error::ClockOutOfRange),
        (vec![input(11)], Error::InputCount),
        (vec![input(11), input(21), input(99)], Error::InputCount),
    ] {
        assert_eq!(store.tick(&roster, &inputs), Err(error));
        assert_eq!(store.cursor(), 0);
        assert_eq!(store.last_tick(a), Ok(10.0));
        assert_eq!(store.last_tick(b), Ok(20.0));
    }
    assert_eq!(
        store.tick(&[RosterEntry::Record(a), RosterEntry::Record(a)], &[]),
        Err(Error::DuplicateHandle)
    );
    assert_eq!(store.cursor(), 0);
}

#[test]
fn ownership_capacity_seed_and_generation_rules() {
    assert!(matches!(
        PlayerTicks::new(0, 0),
        Err(Error::InvalidCapacity)
    ));
    assert!(matches!(
        PlayerTicks::new(1025, 0),
        Err(Error::InvalidCapacity)
    ));
    assert!(PlayerTicks::new(1024, 0).is_ok());
    let mut left = PlayerTicks::new(1, 0).unwrap();
    let mut right = PlayerTicks::new(1, 0).unwrap();
    for bad in [f32::NAN, f32::INFINITY, -2.0, 0.5, 16_777_218.0] {
        assert_eq!(left.insert(bad), Err(Error::InvalidSeed));
    }
    let old = left.insert(-1.0).unwrap();
    assert_eq!(left.insert(0.0), Err(Error::CapacityFull));
    assert_eq!(right.last_tick(old), Err(Error::InvalidHandle));
    assert_eq!(left.remove(old), Ok(-1.0));
    let new = left.insert(16_777_216.0).unwrap();
    assert_ne!(old, new);
    assert_eq!(left.last_tick(old), Err(Error::InvalidHandle));
    assert_eq!(
        right.tick(&[RosterEntry::Record(new)], &[input(16_777_216)]),
        Err(Error::InvalidHandle)
    );
    assert_eq!(
        left.tick(&[RosterEntry::Record(old)], &[input(0)]),
        Err(Error::InvalidHandle)
    );
    let result = left
        .tick(&[RosterEntry::Record(new)], &[input(16_777_216)])
        .unwrap();
    assert!(matches!(
        result.steps[0].kind,
        StepKind::EarlyReturn { delta_bits: 0, .. }
    ));
}

#[test]
fn exact_five_larger_rosters_and_unselected_duplicate_are_bounded() {
    let mut store = PlayerTicks::new(6, 0).unwrap();
    let ids: Vec<_> = (0..6).map(|_| store.insert(0.0).unwrap()).collect();
    let roster: Vec<_> = ids.iter().copied().map(RosterEntry::Record).collect();
    assert_eq!(
        store
            .tick(&roster[..5], &[input(1); 5])
            .unwrap()
            .steps
            .len(),
        5
    );
    assert_eq!(store.cursor(), 5);
    let before: Vec<_> = ids.iter().map(|id| store.last_tick(*id).unwrap()).collect();
    let mut duplicate = roster.clone();
    duplicate.push(roster[0]);
    assert_eq!(
        store.tick(&duplicate, &[input(2); 5]),
        Err(Error::DuplicateHandle)
    );
    assert_eq!(store.cursor(), 5);
    assert_eq!(
        ids.iter()
            .map(|id| store.last_tick(*id).unwrap())
            .collect::<Vec<_>>(),
        before
    );
    assert_eq!(
        store.tick(&vec![RosterEntry::Uncastable; 1025], &[]),
        Err(Error::RosterTooLarge)
    );
}

#[test]
fn negative_zero_seed_is_preserved_until_a_tick_writes() {
    let mut store = PlayerTicks::new(1, 0).unwrap();
    let record = store.insert(-0.0).unwrap();
    assert_eq!(
        store.last_tick(record).unwrap().to_bits(),
        (-0.0_f32).to_bits()
    );
    let report = store
        .tick(&[RosterEntry::Record(record)], &[input(0)])
        .unwrap();
    assert!(matches!(report.steps[0].kind,
        StepKind::EarlyReturn { previous_bits, current_bits: 0, delta_bits: 0, .. }
        if previous_bits == (-0.0_f32).to_bits()));
    assert_eq!(
        store.last_tick(record).unwrap().to_bits(),
        0.0_f32.to_bits()
    );
}
