#![cfg(any(windows, target_os = "linux"))]

use dayz_session::{SessionId, SessionRegistry};
use dayz_world::{
    disposable_play::{CharacterSlot, DisposablePlay, PlayError},
    disposable_reconnect::DormantCharacter,
};
use std::net::SocketAddr;
use std::sync::{Arc, Barrier, Mutex};

const POSITION: [i32; 3] = [17, -3, 42];
const ITEM: u32 = 81;

type Sessions = SessionRegistry<CharacterSlot>;

#[derive(Debug, PartialEq, Eq)]
enum ReconnectError {
    ForeignOwner,
    InvalidSession,
    PickupRequired,
    NoDormantCharacter,
    DestinationUnavailable,
    DestinationOccupied,
}

// The test harness is the only issuer. An address never conveys this authority.
struct FixtureOwner(Arc<()>);

struct Destination {
    owner: Arc<()>,
    session: SessionId,
}

struct Fixture {
    owner: Arc<()>,
    sessions: Sessions,
    original: SessionId,
    world: DisposablePlay,
    dormant: Option<DormantCharacter>,
}

fn peer(port: u16) -> SocketAddr {
    SocketAddr::from(([127, 0, 0, 1], port))
}

impl Fixture {
    fn new(capacity: usize) -> (Self, FixtureOwner) {
        let owner = Arc::new(());
        let mut sessions = Sessions::new(capacity).unwrap();
        let original = sessions
            .admit(peer(4000), CharacterSlot::default())
            .unwrap();
        let mut world = DisposablePlay::new(POSITION, ITEM);
        world.spawn(sessions.get_mut(original).unwrap()).unwrap();
        let fixture = Self {
            owner: Arc::clone(&owner),
            sessions,
            original,
            world,
            dormant: None,
        };
        (fixture, FixtureOwner(owner))
    }

    fn pickup(&mut self) {
        let slot = self.sessions.get_mut(self.original).unwrap();
        self.world.pickup(slot, &self.world.item_id()).unwrap();
    }

    fn check_owner(&self, owner: &Arc<()>) -> Result<(), ReconnectError> {
        if Arc::ptr_eq(&self.owner, owner) {
            Ok(())
        } else {
            Err(ReconnectError::ForeignOwner)
        }
    }

    fn retire(&mut self, owner: &FixtureOwner) -> Result<(), ReconnectError> {
        self.check_owner(&owner.0)?;
        let source = self
            .sessions
            .get_mut(self.original)
            .ok_or(ReconnectError::InvalidSession)?;
        let dormant =
            DormantCharacter::take_after_pickup(source).ok_or(ReconnectError::PickupRequired)?;
        // The same exclusive registry borrow covers the move and retirement.
        self.sessions.remove(self.original).unwrap();
        self.dormant = Some(dormant);
        Ok(())
    }

    fn authorize_destination(
        &mut self,
        owner: &FixtureOwner,
        address: SocketAddr,
    ) -> Result<Destination, ReconnectError> {
        self.check_owner(&owner.0)?;
        self.dormant
            .as_ref()
            .ok_or(ReconnectError::NoDormantCharacter)?;
        let session = self
            .sessions
            .admit(address, CharacterSlot::default())
            .map_err(|_| ReconnectError::DestinationUnavailable)?;
        Ok(Destination {
            owner: Arc::clone(&owner.0),
            session,
        })
    }

    fn restore(&mut self, destination: &Destination) -> Result<(), ReconnectError> {
        self.check_owner(&destination.owner)?;
        let slot = self
            .sessions
            .get_mut(destination.session)
            .ok_or(ReconnectError::InvalidSession)?;
        let dormant = self
            .dormant
            .take()
            .ok_or(ReconnectError::NoDormantCharacter)?;
        if let Err(dormant) = dormant.restore(slot) {
            self.dormant = Some(dormant);
            return Err(ReconnectError::DestinationOccupied);
        }
        Ok(())
    }

    fn assert_restored(&mut self, destination: &Destination) {
        let slot = self.sessions.get_mut(destination.session).unwrap();
        assert_eq!(slot.position(), Some(POSITION));
        assert_eq!(slot.inventory_item(), Some(ITEM));
        assert_eq!(self.world.world_item(), None);
        assert_eq!(
            self.world.pickup(slot, &self.world.item_id()),
            Err(PlayError::ItemAlreadyPickedUp)
        );
        assert!(self.dormant.is_none());
    }
}

#[test]
fn picked_up_character_moves_once_to_a_fresh_generation() {
    let (mut fixture, owner) = Fixture::new(1);
    let original = fixture.original;
    assert_eq!(fixture.retire(&owner), Err(ReconnectError::PickupRequired));
    assert_eq!(
        fixture.sessions.get(original).unwrap().position(),
        Some(POSITION)
    );

    fixture.pickup();
    fixture.retire(&owner).unwrap();
    assert!(fixture.sessions.get(original).is_none());
    assert!(fixture.sessions.is_empty());
    assert_eq!(fixture.retire(&owner), Err(ReconnectError::InvalidSession));

    let destination = fixture.authorize_destination(&owner, peer(4000)).unwrap();
    assert_ne!(destination.session, original);
    assert!(fixture.sessions.get_mut(original).is_none());
    fixture.restore(&destination).unwrap();
    assert_eq!(
        fixture.restore(&destination),
        Err(ReconnectError::NoDormantCharacter)
    );
    fixture.assert_restored(&destination);
}

#[test]
fn invalid_and_occupied_destinations_preserve_custody() {
    let (mut fixture, owner) = Fixture::new(1);
    let (mut foreign, foreign_owner) = Fixture::new(1);
    fixture.pickup();
    assert_eq!(
        fixture.retire(&foreign_owner),
        Err(ReconnectError::ForeignOwner)
    );
    assert_eq!(
        fixture
            .sessions
            .get(fixture.original)
            .unwrap()
            .inventory_item(),
        Some(ITEM)
    );
    fixture.retire(&owner).unwrap();

    foreign.pickup();
    foreign.retire(&foreign_owner).unwrap();
    let foreign_destination = foreign
        .authorize_destination(&foreign_owner, peer(4000))
        .unwrap();
    assert_eq!(
        fixture.restore(&foreign_destination),
        Err(ReconnectError::ForeignOwner)
    );
    assert!(
        foreign
            .sessions
            .get(foreign_destination.session)
            .unwrap()
            .position()
            .is_none()
    );

    let stale = fixture.authorize_destination(&owner, peer(4000)).unwrap();
    fixture.sessions.remove(stale.session).unwrap();
    let occupied = fixture.authorize_destination(&owner, peer(4000)).unwrap();
    assert_eq!(fixture.restore(&stale), Err(ReconnectError::InvalidSession));
    let mut other_world = DisposablePlay::new([4, 5, 6], 22);
    let other_slot = fixture.sessions.get_mut(occupied.session).unwrap();
    other_world.spawn(other_slot).unwrap();
    other_world
        .pickup(other_slot, &other_world.item_id())
        .unwrap();
    assert_eq!(
        fixture.restore(&occupied),
        Err(ReconnectError::DestinationOccupied)
    );
    for address in [peer(4000), peer(4001)] {
        assert!(matches!(
            fixture.authorize_destination(&owner, address),
            Err(ReconnectError::DestinationUnavailable)
        ));
    }
    let other_slot = fixture.sessions.remove(occupied.session).unwrap();
    assert_eq!(other_slot.position(), Some([4, 5, 6]));
    assert_eq!(other_slot.inventory_item(), Some(22));
    let destination = fixture.authorize_destination(&owner, peer(4001)).unwrap();
    fixture.restore(&destination).unwrap();
    fixture.assert_restored(&destination);
    foreign.restore(&foreign_destination).unwrap();
    foreign.assert_restored(&foreign_destination);
}

#[test]
fn competing_authorized_destinations_have_one_winner() {
    let (mut fixture, owner) = Fixture::new(2);
    fixture.pickup();
    fixture.retire(&owner).unwrap();
    let first = fixture.authorize_destination(&owner, peer(4001)).unwrap();
    let second = fixture.authorize_destination(&owner, peer(4002)).unwrap();
    let fixture = Mutex::new(fixture);
    let start = Barrier::new(2);

    let attempt = |destination: &Destination| {
        start.wait();
        fixture.lock().unwrap().restore(destination)
    };
    let (first_result, second_result) = std::thread::scope(|scope| {
        let first_attempt = scope.spawn(|| attempt(&first));
        let second_result = attempt(&second);
        (first_attempt.join().unwrap(), second_result)
    });

    let (winner, loser) = match (first_result, second_result) {
        (Ok(()), Err(ReconnectError::NoDormantCharacter)) => (&first, &second),
        (Err(ReconnectError::NoDormantCharacter), Ok(())) => (&second, &first),
        results => panic!("expected one restore, got {results:?}"),
    };
    let mut fixture = fixture.into_inner().unwrap();
    fixture.assert_restored(winner);
    let unused = fixture.sessions.get(loser.session).unwrap();
    assert_eq!(unused.position(), None);
    assert_eq!(unused.inventory_item(), None);
}
