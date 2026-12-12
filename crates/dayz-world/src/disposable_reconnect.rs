//! Move-only custody for a picked-up character in a disposable play fixture.

use crate::disposable_play::CharacterSlot;

/// Owns the exact character slot moved out of a fixture session. The fixture
/// harness owns session retirement and destination authorization.
#[derive(Debug)]
pub struct DormantCharacter(CharacterSlot);

impl DormantCharacter {
    /// Leave the source untouched until it holds the picked-up fixture item.
    pub fn take_after_pickup(source: &mut CharacterSlot) -> Option<Self> {
        source.inventory_item()?;
        Some(Self(std::mem::take(source)))
    }

    /// Move into an empty, caller-resolved slot. Return custody if occupied.
    pub fn restore(self, destination: &mut CharacterSlot) -> Result<(), Self> {
        if destination.position().is_some() {
            return Err(self);
        }
        *destination = self.0;
        Ok(())
    }
}
