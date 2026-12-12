//! One Rust-owned character and item for a disposable internal play fixture.

use std::sync::Arc;

/// Process-local identity for the single item in one fixture.
#[derive(Debug, Clone)]
pub struct ItemId(Arc<()>);

impl ItemId {
    fn matches(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

#[derive(Debug)]
struct Character {
    fixture_item: ItemId,
    position: [i32; 3],
    inventory_item: Option<u32>,
}

/// Character storage for one internal session generation.
///
/// The session owner initializes a fresh slot on admission and resolves the
/// current session mutably before supplying its slot to fixture operations.
#[derive(Debug, Default)]
pub struct CharacterSlot(Option<Character>);

impl CharacterSlot {
    pub fn position(&self) -> Option<[i32; 3]> {
        self.0.as_ref().map(|character| character.position)
    }

    pub fn inventory_item(&self) -> Option<u32> {
        self.0.as_ref()?.inventory_item
    }
}

/// Errors leave the fixture and character unchanged.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlayError {
    CharacterAlreadySpawned,
    FixtureOccupied,
    CharacterMissing,
    ForeignCharacter,
    ForeignItem,
    ItemAlreadyPickedUp,
}

/// An explicitly supplied fixture position and item value, each stored verbatim.
///
/// One character may be spawned for the lifetime of the fixture. The sole item
/// starts in the world and can move to that character's sole inventory slot.
#[derive(Debug)]
pub struct DisposablePlay {
    spawn_point: [i32; 3],
    item_id: ItemId,
    world_item: Option<u32>,
    spawned: bool,
}

impl DisposablePlay {
    pub fn new(spawn_point: [i32; 3], fixture_item: u32) -> Self {
        Self {
            spawn_point,
            item_id: ItemId(Arc::new(())),
            world_item: Some(fixture_item),
            spawned: false,
        }
    }

    pub fn item_id(&self) -> ItemId {
        self.item_id.clone()
    }

    pub fn world_item(&self) -> Option<u32> {
        self.world_item
    }

    pub fn spawn(&mut self, slot: &mut CharacterSlot) -> Result<(), PlayError> {
        if slot.0.is_some() {
            return Err(PlayError::CharacterAlreadySpawned);
        }
        if self.spawned {
            return Err(PlayError::FixtureOccupied);
        }
        slot.0 = Some(Character {
            fixture_item: self.item_id(),
            position: self.spawn_point,
            inventory_item: None,
        });
        self.spawned = true;
        Ok(())
    }

    pub fn pickup(&mut self, slot: &mut CharacterSlot, item: &ItemId) -> Result<(), PlayError> {
        let character = slot.0.as_mut().ok_or(PlayError::CharacterMissing)?;
        if !self.item_id.matches(&character.fixture_item) {
            return Err(PlayError::ForeignCharacter);
        }
        if !self.item_id.matches(item) {
            return Err(PlayError::ForeignItem);
        }
        let value = self
            .world_item
            .take()
            .ok_or(PlayError::ItemAlreadyPickedUp)?;
        character.inventory_item = Some(value);
        Ok(())
    }
}
