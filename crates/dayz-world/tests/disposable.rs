use dayz_world::{DisposableWorld, WorldCommitError};

#[test]
fn date_is_owned_exactly_and_changes_only_on_explicit_set() {
    let initial = [i32::MIN, -1, 0, 99, i32::MAX];
    let mut world = DisposableWorld::new(initial);
    let identity = world.owner_id();
    assert_eq!(world.date(), initial);
    world.set_date([2026, 9, 20, 12, 34]);
    assert_eq!(world.date(), [2026, 9, 20, 12, 34]);
    assert_eq!(world.owner_id(), identity);
    world.set_date(initial);
    assert_eq!(world.date(), initial);
}

#[test]
fn snapshots_reject_intervening_or_foreign_writes_without_mutation() {
    let mut world = DisposableWorld::new([1, 2, 3, 4, 5]);
    let snapshot = world.snapshot();
    assert_eq!(snapshot.date(), world.date());
    assert_eq!(snapshot.owner_id(), world.owner_id());

    world.set_date([6, 7, 8, 9, 10]);
    let before = world.date();
    let current = world.snapshot();
    assert_eq!(
        world.compare_and_apply(&snapshot, [99; 5]),
        Err(WorldCommitError::StaleSnapshot)
    );
    assert_eq!(world.date(), before);
    assert_eq!(world.compare_and_apply(&current, [11; 5]), Ok(()));
    assert_eq!(world.date(), [11; 5]);
    assert_eq!(
        world.compare_and_apply(&current, [12; 5]),
        Err(WorldCommitError::StaleSnapshot)
    );
    assert_eq!(world.date(), [11; 5]);

    let other = DisposableWorld::new([0; 5]);
    let before = world.date();
    let current = world.snapshot();
    assert_eq!(
        world.compare_and_apply(&other.snapshot(), [3; 5]),
        Err(WorldCommitError::WrongOwner)
    );
    assert_eq!(world.date(), before);
    assert_eq!(world.compare_and_apply(&current, before), Ok(()));
    assert_eq!(
        world.compare_and_apply(&current, before),
        Err(WorldCommitError::StaleSnapshot)
    );
    let same_value = world.snapshot();
    world.set_date(world.date());
    assert_eq!(
        world.compare_and_apply(&same_value, [20; 5]),
        Err(WorldCommitError::StaleSnapshot)
    );
    assert_eq!(world.date(), before);
}

#[test]
fn owners_are_isolated_and_old_identity_cannot_alias_a_new_world() {
    let mut first = DisposableWorld::new([1, 2, 3, 4, 5]);
    let second = DisposableWorld::new([1, 2, 3, 4, 5]);
    let old = first.owner_id();
    let old_snapshot = first.snapshot();
    let old_copy = old.clone();
    assert_eq!(old, old_copy);
    assert_ne!(old, second.owner_id());
    first.set_date([6, 7, 8, 9, 10]);
    assert_eq!(second.date(), [1, 2, 3, 4, 5]);
    drop(first);
    let mut replacement = DisposableWorld::new([1, 2, 3, 4, 5]);
    assert_ne!(old, replacement.owner_id());
    assert_ne!(second.owner_id(), replacement.owner_id());
    assert_eq!(old, old_copy);
    assert_eq!(
        replacement.compare_and_apply(&old_snapshot, [9; 5]),
        Err(WorldCommitError::WrongOwner)
    );
    assert_eq!(replacement.date(), [1, 2, 3, 4, 5]);
}
