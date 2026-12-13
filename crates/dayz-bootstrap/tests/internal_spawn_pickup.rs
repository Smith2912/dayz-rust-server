#![cfg(any(windows, target_os = "linux"))]

use dayz_session::{SessionId, SessionRegistry};
use dayz_world::disposable_play::{CharacterSlot, DisposablePlay, ItemId, PlayError};
use std::net::SocketAddr;

const POSITION: [i32; 3] = [17, -3, 42];
const ITEM: u32 = 81;
type Sessions = SessionRegistry<CharacterSlot>;

#[derive(Debug, PartialEq, Eq)]
enum CommandError {
    InvalidSession,
    Play(PlayError),
}

fn admit(sessions: &mut Sessions, port: u16) -> SessionId {
    let peer = SocketAddr::from(([127, 0, 0, 1], port));
    sessions.admit(peer, CharacterSlot::default()).unwrap()
}

fn spawn(
    sessions: &mut Sessions,
    owner: SessionId,
    world: &mut DisposablePlay,
) -> Result<(), CommandError> {
    let slot = sessions
        .get_mut(owner)
        .ok_or(CommandError::InvalidSession)?;
    world.spawn(slot).map_err(CommandError::Play)
}

fn pickup(
    sessions: &mut Sessions,
    owner: SessionId,
    world: &mut DisposablePlay,
    item: &ItemId,
) -> Result<(), CommandError> {
    let slot = sessions
        .get_mut(owner)
        .ok_or(CommandError::InvalidSession)?;
    world.pickup(slot, item).map_err(CommandError::Play)
}

#[test]
fn a_live_session_spawns_once_and_moves_the_fixture_item_once() {
    let mut sessions = Sessions::new(2).unwrap();
    let owner = admit(&mut sessions, 4000);
    let other = admit(&mut sessions, 4001);
    let mut world = DisposablePlay::new(POSITION, ITEM);
    let item = world.item_id();

    assert_eq!(spawn(&mut sessions, owner, &mut world), Ok(()));
    assert_eq!(sessions.get(owner).unwrap().position(), Some(POSITION));
    assert_eq!(sessions.get(owner).unwrap().inventory_item(), None);
    assert_eq!(world.world_item(), Some(ITEM));
    assert_eq!(
        spawn(&mut sessions, other, &mut world),
        Err(CommandError::Play(PlayError::FixtureOccupied))
    );
    assert_eq!(sessions.get(other).unwrap().position(), None);

    assert_eq!(pickup(&mut sessions, owner, &mut world, &item), Ok(()));
    assert_eq!(world.world_item(), None);
    assert_eq!(sessions.get(owner).unwrap().inventory_item(), Some(ITEM));
    assert_eq!(
        spawn(&mut sessions, owner, &mut world),
        Err(CommandError::Play(PlayError::CharacterAlreadySpawned))
    );
    assert_eq!(
        pickup(&mut sessions, owner, &mut world, &item),
        Err(CommandError::Play(PlayError::ItemAlreadyPickedUp))
    );
    assert_eq!(world.world_item(), None);
    assert_eq!(sessions.get(owner).unwrap().position(), Some(POSITION));
    assert_eq!(sessions.get(owner).unwrap().inventory_item(), Some(ITEM));
}

#[test]
fn stale_or_foreign_requests_leave_character_and_item_custody_unchanged() {
    let mut sessions = Sessions::new(2).unwrap();
    let stale = admit(&mut sessions, 4000);
    assert!(sessions.remove(stale).is_some());
    let owner = admit(&mut sessions, 4000);
    let other = admit(&mut sessions, 4001);
    let mut foreign_sessions = Sessions::new(1).unwrap();
    let foreign = admit(&mut foreign_sessions, 4000);
    let mut world = DisposablePlay::new(POSITION, ITEM);
    let mut other_world = DisposablePlay::new([1, 2, 3], ITEM);
    let item = world.item_id();
    let foreign_item = other_world.item_id();

    for invalid in [stale, foreign] {
        assert_eq!(
            spawn(&mut sessions, invalid, &mut world),
            Err(CommandError::InvalidSession)
        );
    }
    assert_eq!(
        pickup(&mut sessions, owner, &mut world, &item),
        Err(CommandError::Play(PlayError::CharacterMissing))
    );
    assert_eq!(spawn(&mut sessions, owner, &mut world), Ok(()));
    assert_eq!(spawn(&mut sessions, other, &mut other_world), Ok(()));
    assert_eq!(
        spawn(
            &mut sessions,
            owner,
            &mut DisposablePlay::new([4, 5, 6], ITEM)
        ),
        Err(CommandError::Play(PlayError::CharacterAlreadySpawned))
    );

    for invalid in [stale, foreign] {
        assert_eq!(
            pickup(&mut sessions, invalid, &mut world, &item),
            Err(CommandError::InvalidSession)
        );
    }
    assert_eq!(
        pickup(&mut sessions, other, &mut world, &item),
        Err(CommandError::Play(PlayError::ForeignCharacter))
    );
    assert_eq!(
        pickup(&mut sessions, owner, &mut world, &foreign_item),
        Err(CommandError::Play(PlayError::ForeignItem))
    );
    assert_eq!(world.world_item(), Some(ITEM));
    assert_eq!(other_world.world_item(), Some(ITEM));
    assert_eq!(sessions.get(owner).unwrap().position(), Some(POSITION));
    assert_eq!(sessions.get(other).unwrap().position(), Some([1, 2, 3]));
    assert_eq!(sessions.get(owner).unwrap().inventory_item(), None);
    assert_eq!(sessions.get(other).unwrap().inventory_item(), None);

    assert_eq!(pickup(&mut sessions, owner, &mut world, &item), Ok(()));
    assert_eq!(
        pickup(&mut sessions, other, &mut other_world, &foreign_item),
        Ok(())
    );
}
