//! Gameplay rules shared by the Windows server and portable tests.
use dayz_enforce::{
    FireplaceState, FoodStageType, mission_server::ItemSlot, player_sim::InventoryItemState,
};
use dayz_world::{NetId, WorldReplicationRuntime, entity::EntityKind};
use std::collections::HashMap;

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
    pub(crate) elapsed_ms: u64,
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
            elapsed_ms: 0,
            watered: None,
            fertilized: false,
            treated: false,
        })
    }
    pub(crate) fn tick(&mut self, now: u64, rain: bool) -> bool {
        let before = self.yield_at(self.watered.unwrap_or(now));
        if rain && self.watered.is_none() {
            self.watered = Some(now);
        }
        if let Some(last) = self.watered
            && now >= last
        {
            self.elapsed_ms = self.elapsed_ms.saturating_add(now - last);
            self.watered = Some(now);
        }
        before == 0 && self.yield_at(now) > 0
    }

    pub(crate) fn yield_at(self, now: u64) -> u8 {
        let Some(start) = self.watered else { return 0 };
        let growth = if self.fertilized { 300_000 } else { 600_000 };
        if self.elapsed_ms.saturating_add(now.saturating_sub(start)) < growth {
            0
        } else {
            2 + self.fertilized as u8 + self.treated as u8
        }
    }
}

pub(crate) type Plot = [Option<Crop>; 9];

pub(crate) fn encode_plot(plot: &Plot, now: u64) -> Vec<u8> {
    let mut bytes = b"GP01".to_vec();
    for slot in plot {
        let Some(mut crop) = *slot else {
            bytes.push(0);
            continue;
        };
        crop.tick(now, false);
        bytes.push(crop.seed.len() as u8);
        bytes.extend_from_slice(crop.seed.as_bytes());
        bytes.push(
            u8::from(crop.watered.is_some())
                | (u8::from(crop.fertilized) << 1)
                | (u8::from(crop.treated) << 2),
        );
        bytes.extend_from_slice(&crop.elapsed_ms.to_le_bytes());
    }
    bytes
}

pub(crate) fn decode_plot(bytes: &[u8], now: u64) -> Option<Plot> {
    let mut data = bytes.strip_prefix(b"GP01")?;
    let mut plot = [None; 9];
    for slot in &mut plot {
        let (&len, rest) = data.split_first()?;
        data = rest;
        if len == 0 {
            continue;
        }
        let (name, rest) = data.split_at_checked(len as usize)?;
        let mut crop = Crop::plant(&std::str::from_utf8(name).ok()?.to_ascii_lowercase())?;
        let (&flags, rest) = rest.split_first()?;
        if flags > 7 {
            return None;
        }
        crop.watered = (flags & 1 != 0).then_some(now);
        crop.fertilized = flags & 2 != 0;
        crop.treated = flags & 4 != 0;
        crop.elapsed_ms = u64::from_le_bytes(rest.get(..8)?.try_into().ok()?);
        *slot = Some(crop);
        data = &rest[8..];
    }
    data.is_empty().then_some(plot)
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

pub(crate) fn root_entity_in(
    world: &WorldReplicationRuntime,
    mut net_id: NetId,
) -> Option<(NetId, EntityKind, [f32; 3])> {
    for _ in 0..16 {
        let obj = world.registry().get(net_id)?;
        if !obj.is_active() {
            return None;
        }
        if let Some(parent) = obj.parent_net_id {
            net_id = parent;
        } else {
            return Some((obj.net_id, obj.kind, obj.position));
        }
    }
    None
}

pub(crate) fn refresh_cooking_slots(
    world: &WorldReplicationRuntime,
    stages: &HashMap<u64, FoodStageType>,
    fp_net_id: NetId,
    fp: &mut FireplaceState,
) {
    let pos = fp.position;
    // Attached cookware follows the live inventory hierarchy on every tick.
    let registry = world.registry();

    for &pan in registry.children_of(fp_net_id) {
        let Some(container) = registry.get(pan) else {
            continue;
        };
        let method = match container.shape.to_ascii_lowercase().as_str() {
            "pot" if world.item_quantity(pan).is_some_and(|q| q.quantity > 0.) => {
                dayz_enforce::CookingMethodType::Boiling
            }
            "pot" | "fryingpan" => dayz_enforce::CookingMethodType::Baking,
            _ => continue,
        };
        for &food in registry.children_of(pan) {
            if !world
                .item_quantity(food)
                .is_some_and(|q| q.has_food_stage && q.quantity > 0.)
            {
                continue;
            }
            let Some(item) = registry.get(food) else {
                continue;
            };

            fp.attach_food_on_stick(item.object_id, &item.shape);
            if let Some(slot) = fp
                .cooking_slots
                .iter_mut()
                .find(|s| s.item_oid == item.object_id)
            {
                slot.method = method;
                slot.in_cookware = true;
                if let Some(stage) = stages.get(&item.object_id) {
                    slot.stage = *stage;
                }
            }
        }
    }
    fp.cooking_slots.retain(|slot| {
        let Some(item) = world.registry().get_by_object_id(slot.item_oid) else {
            return false;
        };
        if slot.in_cookware {
            return item
                .parent_net_id
                .and_then(|id| registry.get(id))
                .is_some_and(|pan| {
                    pan.parent_net_id == Some(fp_net_id)
                        && matches!(pan.shape.to_ascii_lowercase().as_str(), "pot" | "fryingpan")
                });
        }
        root_entity_in(world, item.net_id).is_some_and(|(root, _, p)| {
            if root != fp_net_id
                && world
                    .registry()
                    .get(root)
                    .is_some_and(|o| o.shape.eq_ignore_ascii_case("Fireplace"))
            {
                return false;
            }
            (0..3).map(|i| (p[i] - pos[i]).powi(2)).sum::<f32>() <= 25.0
        })
    });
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
    fn rainfall_and_restart_preserve_only_elapsed_growth() {
        let mut slots = [None; 9];
        slots[8] = Crop::plant("pepperseeds");
        slots[8].as_mut().unwrap().tick(100, true);
        slots[0] = Crop::plant("tomatoseeds");
        let bytes = encode_plot(&slots, 300_100);
        assert!(decode_plot(&bytes[..bytes.len() - 1], 1).is_none());
        let mut restored = decode_plot(&bytes, 1).unwrap();
        assert_eq!(restored[0].unwrap().yield_at(999_999), 0);
        let pepper = restored[8].as_mut().unwrap();
        assert!(!pepper.tick(300_000, false));
        assert!(pepper.tick(300_001, false));
        assert!(!pepper.tick(300_002, false));
        assert_eq!(pepper.yield_at(300_002), 2);
    }

    #[test]
    fn cooking_uses_live_pot_contents_and_stops_on_removal() {
        use dayz_world::{entity::NetworkObjectSpec, wire_codec::CreateLocation};
        let mut world = WorldReplicationRuntime::default();
        let mut spawn = |name: &str, parent| {
            world
                .spawn_world_object(
                    NetworkObjectSpec {
                        kind: EntityKind::Item,
                        shape: name.into(),
                        parent_net_id: parent,
                        ..Default::default()
                    },
                    0,
                )
                .unwrap()
        };
        let fire = spawn("Fireplace", None);
        let pan = spawn("Pot", Some(fire));
        let food = spawn("Potato", Some(pan));
        spawn("Nail", Some(pan));
        let mut fp = FireplaceState::new(world.registry().get(fire).unwrap().object_id, [0.; 3]);
        fp.try_ignite(true, 0., 0.).unwrap();
        refresh_cooking_slots(&world, &HashMap::new(), fire, &mut fp);
        assert_eq!(fp.cooking_slots.len(), 1);
        fp.tick(30., 0., 15.);
        assert_eq!(fp.cooking_slots[0].stage, FoodStageType::Boiled);
        world
            .move_inventory_item(
                food,
                CreateLocation::Ground {
                    position: [0.; 3],
                    quat: [0., 0., 0., 1.],
                },
                30000,
            )
            .unwrap();
        refresh_cooking_slots(&world, &HashMap::new(), fire, &mut fp);
        assert!(fp.cooking_slots.is_empty());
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
