//! Gameplay rules shared by the Windows server and portable tests.
use dayz_enforce::{mission_server::ItemSlot, player_sim::InventoryItemState};

pub(crate) fn is_gas_mask(lowercase_class: &str) -> bool {
    ["gasmask", "gp5", "airbornemask", "respirator"]
        .iter()
        .any(|tag| lowercase_class.contains(tag))
}

// The live attachment takes precedence, including when it is ruined.
// Only apply wear to the simulation inventory if it is the source of protection.
pub(crate) fn protected_from_gas(
    world_mask: Option<bool>,
    inventory: &mut [InventoryItemState],
    dt_secs: f32,
) -> bool {
    if let Some(protected) = world_mask {
        return protected;
    }
    let Some(mask) = inventory.iter_mut().find(|item| {
        item.slot == ItemSlot::Mask
            && item.parent_slot_idx.is_none()
            && item.health01 > 0.0
            && is_gas_mask(&item.classname.to_ascii_lowercase())
    }) else {
        return false;
    };
    mask.health01 = (mask.health01 - 0.003 * dt_secs).max(0.0);
    true
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct Crop {
    pub(crate) seed: &'static str,
    pub(crate) produce: &'static str,
    pub(crate) watered: Option<u64>,
    pub(crate) fertilized: bool,
    pub(crate) treated: bool,
}

impl Crop {
    pub(crate) fn plant(class: &str) -> Option<Self> {
        let (seed, produce) = match class {
            "tomatoseeds" => ("TomatoSeeds", "Tomato"),
            "zucchiniseeds" => ("ZucchiniSeeds", "Zucchini"),
            "pepperseeds" => ("PepperSeeds", "GreenBellPepper"),
            "pumpkinseeds" => ("PumpkinSeeds", "Pumpkin"),
            "potatoseed" => ("PotatoSeed", "Potato"),
            _ => return None,
        };
        Some(Self {
            seed,
            produce,
            watered: None,
            fertilized: false,
            treated: false,
        })
    }
    pub(crate) fn yield_at(self, now: u64) -> u8 {
        let Some(start) = self.watered else { return 0 };
        let growth = if self.fertilized { 300_000 } else { 600_000 };
        if now.saturating_sub(start) < growth {
            0
        } else {
            2 + self.fertilized as u8 + self.treated as u8
        }
    }
}

pub(crate) fn transfer(source: f32, destination: f32, capacity: f32) -> Option<(f32, f32)> {
    if ![source, destination, capacity]
        .iter()
        .all(|v| v.is_finite() && *v >= 0.)
    {
        return None;
    }
    let amount = source.min(capacity - destination);
    (amount > 0.).then_some((source - amount, destination + amount))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn gas_protection_uses_equipped_mask_and_respects_live_condition() {
        let mut inventory = [InventoryItemState::basic(
            ItemSlot::Mask,
            "GasMask".into(),
            1.0,
            None,
        )];
        assert!(!protected_from_gas(Some(false), &mut inventory, 1.0));
        assert!(protected_from_gas(Some(true), &mut inventory, 1.0));
        assert_eq!(inventory[0].health01, 1.0);
        assert!(protected_from_gas(None, &mut inventory, 1.0));
        assert!((inventory[0].health01 - 0.997).abs() < 1e-6);
        inventory[0].slot = ItemSlot::Body;
        assert!(!protected_from_gas(None, &mut inventory, 1.0));
        inventory[0].slot = ItemSlot::Mask;
        inventory[0].health01 = 0.0;
        assert!(!protected_from_gas(None, &mut inventory, 1.0));
    }

    #[test]
    fn cultivation_needs_water_and_time() {
        assert!(Crop::plant("tomato").is_none());
        let mut crop = Crop::plant("tomatoseeds").unwrap();
        assert_eq!((crop.seed, crop.produce), ("TomatoSeeds", "Tomato"));
        assert_eq!(crop.yield_at(1_000_000), 0);
        crop.watered = Some(100);
        assert_eq!(crop.yield_at(600_099), 0);
        assert_eq!(crop.yield_at(600_100), 2);
        crop.fertilized = true;
        crop.treated = true;
        assert_eq!(crop.yield_at(300_100), 4);
    }
    #[test]
    fn liquids_preserve_total_and_capacity() {
        assert_eq!(transfer(500., 900., 1000.), Some((400., 1000.)));
        assert_eq!(transfer(150., 0., 2000.), Some((0., 150.)));
        assert!(transfer(0., 200., 1000.).is_none());
        assert!(transfer(5., 1000., 1000.).is_none());
        assert!(transfer(f32::NAN, 0., 1000.).is_none());
    }
}
