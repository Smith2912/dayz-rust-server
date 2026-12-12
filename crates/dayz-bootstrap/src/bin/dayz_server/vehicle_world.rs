//! Shared by the Windows coordinator and portable vehicle integration tests.
use dayz_enforce::{
    player_sim::{PlayerInputFrame, PlayerStance},
    vehicles::{
        VehicleBody, VehicleDriverInput, VehicleRuntimeState, VehicleSurface,
        encode_vehicle_payload,
    },
};
use dayz_world::{
    NetId, StaticBuildingColliderIndex, TerrainHeightfield, WorldReplicationRuntime,
    entity::{EntityKind, NetworkObjectSpec},
    replication_wire::NetworkInputChunk,
    wire_codec::{CreateLocation, hash37_lower},
};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

pub(super) fn controls(frame: &PlayerInputFrame, chunk: &NetworkInputChunk) -> VehicleDriverInput {
    let mut input = VehicleDriverInput {
        throttle: frame.forward.max(0.),
        brake: (-frame.forward).max(0.),
        steer: frame.strafe,
        handbrake: frame.walk || frame.requested_stance == Some(PlayerStance::Crouch),
        ..Default::default()
    };
    for sample in [
        &chunk.bit_001,
        &chunk.bit_002,
        &chunk.bit_004,
        &chunk.bit_040,
        &chunk.bit_080,
        &chunk.bit_100,
        &chunk.bit_200,
    ]
    .into_iter()
    .flatten()
    .flatten()
    {
        let v = sample.to_unit_f32();
        let is = |key: &str| sample.id as u32 == hash37_lower(key);
        if is("UACarForward") || is("UABoatForward") {
            input.throttle = v;
        }
        if is("UACarBack") || is("UABoatBack") {
            input.brake = v;
        }
        if is("UACarLeft") || is("UABoatLeft") {
            input.steer -= v;
        }
        if is("UACarRight") || is("UABoatRight") {
            input.steer += v;
        }
        if is("UACarHandbrake") {
            input.handbrake = v > 0.5;
        }
        if is("UACarShiftGearUp") {
            input.shift_up = v > 0.5;
        }
        if is("UACarShiftGearDown") {
            input.shift_down = v > 0.5;
        }
        if is("UACarHorn") {
            input.horn_long = v > 0.5;
        }
    }
    input
}

pub(super) fn surface(
    terrain: Option<&TerrainHeightfield>,
    index: &StaticBuildingColliderIndex,
    fallback: f32,
    x: f32,
    z: f32,
) -> Option<VehicleSurface> {
    let bed = match terrain {
        Some(t) => t.height_at(x, z).ok()?,
        None => fallback,
    };
    let water = index.features.water([x, bed, z], bed).map(|w| w.level);
    Some(VehicleSurface { bed, water })
}

pub(super) fn blocked(
    index: &StaticBuildingColliderIndex,
    old: VehicleBody,
    next: VehicleBody,
) -> bool {
    old.blocked(next, |mut a, mut b| {
        if index.features.barrier_crossed(a, b).is_some() {
            return true;
        }
        a[1] += 0.65;
        b[1] += 0.65;
        use dayz_world::traversal::Feature;
        index.segment_intersects_static(a, b)
            || [Feature::Tree, Feature::Rock].into_iter().any(|kind| {
                index.features.at(kind, b, None, 0.1).is_some()
                    && index.features.at(kind, a, None, 0.1).is_none()
            })
    })
}

// Keep the original VH01 prefix readable by older servers. Parent references
// are local indices (0 is the vehicle), never runtime network IDs.
#[derive(Serialize, Deserialize)]
enum Slot {
    Part(i32, Option<usize>),
    Cargo(bool, u8, u8, u8, bool),
}
#[derive(Serialize, Deserialize)]
struct Child(usize, String, Slot, f32, Option<f32>, f32);

pub(super) fn save(
    world: &WorldReplicationRuntime,
    hp: &HashMap<NetId, f32>,
    root: NetId,
    v: &VehicleRuntimeState,
) -> Vec<u8> {
    let mut payload = encode_vehicle_payload(v);
    let mut indices = HashMap::from([(root, 0)]);
    let mut records = Vec::new();
    for id in world.collect_children_bfs(root, world.registry().active_count()) {
        let Some(obj) = world.registry().get(id) else {
            continue;
        };
        let Some(&parent) = obj.parent_net_id.as_ref().and_then(|n| indices.get(n)) else {
            continue;
        };
        if obj.kind != EntityKind::Item {
            continue;
        }
        let slot = match world.item_location(id) {
            Some(CreateLocation::Attachment { slot_id, .. }) => Slot::Part(
                *slot_id,
                v.parts
                    .wheel_oids
                    .iter()
                    .position(|o| *o == Some(obj.object_id)),
            ),
            Some(CreateLocation::Cargo {
                cargo_idx,
                row,
                col,
                flip,
                ..
            }) => Slot::Cargo(false, *cargo_idx, *row, *col, *flip),
            Some(CreateLocation::ProxyCargo {
                cargo_idx,
                row,
                col,
                flip,
                ..
            }) => Slot::Cargo(true, *cargo_idx, *row, *col, *flip),
            _ => continue,
        };
        records.push(Child(
            parent,
            obj.shape.clone(),
            slot,
            hp.get(&id).copied().unwrap_or(100.),
            world.item_quantity(id).map(|q| q.quantity),
            world.item_wetness(id),
        ));
        indices.insert(id, records.len());
    }
    payload.extend_from_slice(b"VC01");
    payload.push(v.parts.headlight_bulbs);
    serde_json::to_writer(&mut payload, &records).expect("vehicle inventory uses primitive fields");
    payload
}

pub(super) fn restore(
    world: &mut WorldReplicationRuntime,
    hp: &mut HashMap<NetId, f32>,
    root: NetId,
    v: &mut VehicleRuntimeState,
    payload: &[u8],
) {
    let Some(&wheels) = payload.get(7) else {
        return;
    };
    let offset = 40 + 4 * usize::from(wheels);
    let Some(extra) = payload.get(offset..).and_then(|s| s.strip_prefix(b"VC01")) else {
        return;
    };
    let Some((&bulbs, bytes)) = extra.split_first() else {
        return;
    };
    let Ok(records) = serde_json::from_slice::<Vec<Child>>(bytes) else {
        return;
    };
    v.parts.headlight_bulbs = bulbs.min(2);
    let mut parents = vec![(root, v.object_id)];
    for Child(parent, name, slot, health, quantity, wet) in records {
        let Some(&(nid, parent_net_id)) = parents.get(parent) else {
            break;
        };
        let wheel = if let Slot::Part(_, index) = slot {
            index
        } else {
            None
        };
        let loc = match slot {
            Slot::Part(slot_id, _) => CreateLocation::Attachment {
                parent_net_id,
                slot_id,
            },
            Slot::Cargo(false, cargo_idx, row, col, flip) => CreateLocation::Cargo {
                parent_net_id,
                cargo_idx,
                row,
                col,
                flip,
            },
            Slot::Cargo(true, cargo_idx, row, col, flip) => CreateLocation::ProxyCargo {
                parent_net_id,
                cargo_idx,
                row,
                col,
                flip,
            },
        };
        let Ok(id) = world.spawn_world_object(
            NetworkObjectSpec {
                kind: EntityKind::Item,
                shape: name.clone(),
                position: v.position,
                parent_net_id: Some(nid),
                ..Default::default()
            },
            0,
        ) else {
            break;
        };
        let oid = world.registry().get(id).unwrap().object_id;
        parents.push((id, oid));
        if parent == 0 && matches!(loc, CreateLocation::Attachment { .. }) {
            if let Some(i) = wheel
                && let Some(id) = v.parts.wheel_oids.get_mut(i)
            {
                *id = Some(oid);
            }
            // VH01 already contains the effective wheel and radiator condition.
            v.parts.attached_items.push((oid, name, health / 100.));
        }
        world.set_item_location(id, loc);
        world.set_item_wetness(id, wet);
        hp.insert(id, health);
        let (level, ruined) = dayz_enforce::combat::health_level_0_to_4(health, 100.);
        let _ = world.set_entity_health(id, level, ruined, 0);
        if let Some(q) = quantity {
            let _ = world.set_item_quantity(id, q, 0);
        }
    }
}

/// Quantity is stored in millilitres, tanks in litres.
pub(super) fn fill(v: &mut VehicleRuntimeState, action: i32, item: &str, ml: f32) -> Option<f32> {
    if !ml.is_finite() || ml <= 0. {
        return None;
    }
    let litres = ml / 1000.;
    let used = match (action, item) {
        (186, "canistergasoline" | "gasolinecanister") => {
            v.fluids.fill_fuel(&v.spec, litres.min(10.))
        }
        (204, "waterbottle" | "canteen" | "pot") if v.parts.has_radiator => {
            v.fluids.fill_coolant(&v.spec, litres.min(5.))
        }
        (205, "canisteroil" | "motoroil") => v.fluids.fill_oil(&v.spec, litres.min(2.)),
        _ => return None,
    };
    (used > 0.).then_some((ml - used * 1000.).max(0.))
}

#[cfg(test)]
mod tests {
    use super::*;
    use dayz_enforce::{VehiclePartsState, vehicles::decode_vehicle_payload};
    use dayz_world::{StaticBuildingCollider, replication_wire::InputU8Sample, traversal::Feature};

    fn spawn(world: &mut WorldReplicationRuntime, shape: &str, parent: Option<NetId>) -> NetId {
        world
            .spawn_world_object(
                NetworkObjectSpec {
                    kind: if parent.is_some() {
                        EntityKind::Item
                    } else {
                        EntityKind::Vehicle
                    },
                    shape: shape.to_owned(),
                    position: [20., 10., 20.],
                    parent_net_id: parent,
                    ..Default::default()
                },
                0,
            )
            .unwrap()
    }

    #[test]
    fn vehicle_inventory_restores_wheels_and_nested_cargo_with_new_ids() {
        let mut world = WorldReplicationRuntime::new(10, 500.).unwrap();
        let root = spawn(&mut world, "OffroadHatchback", None);
        let oid = world.registry().get(root).unwrap().object_id;
        let mut v =
            VehicleRuntimeState::new_with_defaults(oid, "OffroadHatchback", [20., 10., 20.], 0.);
        v.parts = VehiclePartsState::empty(&v.spec);
        let mut hp = HashMap::new();
        for (slot, health) in [(1, 0.), (2, 67.)] {
            let id = spawn(&mut world, "HatchbackWheel", Some(root));
            world.set_item_location(
                id,
                CreateLocation::Attachment {
                    parent_net_id: oid,
                    slot_id: slot,
                },
            );
            hp.insert(id, health);
            v.parts.attach_part(
                &v.spec,
                world.registry().get(id).unwrap().object_id,
                "HatchbackWheel",
                health / 100.,
            );
        }
        let bag = spawn(&mut world, "DryBag_Blue", Some(root));
        world.set_item_location(
            bag,
            CreateLocation::Cargo {
                parent_net_id: oid,
                cargo_idx: 2,
                row: 1,
                col: 3,
                flip: true,
            },
        );
        let bag_oid = world.registry().get(bag).unwrap().object_id;
        let can = spawn(&mut world, "CanisterGasoline", Some(bag));
        world.set_item_location(
            can,
            CreateLocation::Cargo {
                parent_net_id: bag_oid,
                cargo_idx: 0,
                row: 0,
                col: 0,
                flip: false,
            },
        );
        world.set_item_quantity(can, 5000., 10).unwrap();
        world.set_item_wetness(can, 0.5);
        v.position[2] += 500.;
        world
            .update_entity_transform(root, v.position, None, 10)
            .unwrap();
        assert_eq!(world.registry().get(can).unwrap().position, v.position);
        let data = save(&world, &hp, root, &v);
        let copy = spawn(&mut world, "OffroadHatchback", None);
        let new_oid = world.registry().get(copy).unwrap().object_id;
        let mut restored =
            VehicleRuntimeState::new_with_defaults(new_oid, "OffroadHatchback", v.position, 0.);
        restored.apply_persisted_snapshot(&decode_vehicle_payload(&data).unwrap());
        restore(&mut world, &mut hp, copy, &mut restored, &data);
        assert_eq!(restored.parts.wheel_healths, vec![0., 0.67, 0., 0.]);
        assert_eq!(restored.parts.headlight_bulbs, 0);
        assert_eq!(restored.parts.attached_items.len(), 2);
        let ids = world.collect_children_bfs(copy, 10);
        assert_eq!(ids.len(), 4);
        let new_bag = world.registry().get(ids[2]).unwrap();
        assert_eq!(
            world.item_location(new_bag.net_id),
            Some(&CreateLocation::Cargo {
                parent_net_id: new_oid,
                cargo_idx: 2,
                row: 1,
                col: 3,
                flip: true
            })
        );
        assert_eq!(
            world.registry().get(ids[3]).unwrap().parent_net_id,
            Some(new_bag.net_id)
        );
        assert_eq!(world.item_quantity(ids[3]).unwrap().quantity, 5000.);
        assert_eq!(world.item_wetness(ids[3]), 0.5);
        assert_eq!(hp[&ids[1]], 67.);
        restored.parts.detach_part(
            &restored.spec,
            world.registry().get(ids[0]).unwrap().object_id,
        );
        assert_eq!(restored.parts.wheel_healths[1], 0.67);
        let old = encode_vehicle_payload(&v);
        restore(&mut world, &mut hp, copy, &mut restored, &old);
        assert_eq!(world.collect_children_bfs(copy, 10), ids);
    }

    #[test]
    fn vehicle_rejects_incompatible_parts_and_conserves_liquids() {
        let mut v = VehicleRuntimeState::new_with_defaults(1, "OffroadHatchback", [0.; 3], 0.);
        v.parts = VehiclePartsState::empty(&v.spec);
        for (i, part) in ["TruckBattery", "GlowPlug", "Motorbike_01_Wheel_1"]
            .into_iter()
            .enumerate()
        {
            v.parts.attach_part(&v.spec, 10 + i as u64, part, 1.);
        }
        assert!(v.parts.attached_items.is_empty());
        assert!(v.try_start_engine().is_err());
        v.parts.attach_part(&v.spec, 2, "CarBattery", 1.);
        v.parts.attach_part(&v.spec, 3, "SparkPlug", 1.);
        v.try_start_engine().unwrap();
        v.fluids.fuel_l = 39.5;
        assert_eq!(fill(&mut v, 186, "waterbottle", 1000.), None);
        assert_eq!(fill(&mut v, 186, "canistergasoline", 2000.), Some(1500.));
        assert_eq!(fill(&mut v, 186, "canistergasoline", 1500.), None);
        v.fluids.coolant_l = 0.;
        assert_eq!(fill(&mut v, 204, "canteen", 1000.), None);
        v.parts.attach_part(&v.spec, 4, "CarRadiator", 1.);
        assert_eq!(fill(&mut v, 204, "canteen", 1000.), Some(0.));
        assert_eq!(v.fluids.coolant_l, 1.);
        v.fluids.oil_l = 3.75;
        assert_eq!(fill(&mut v, 205, "canisteroil", 1000.), Some(750.));
    }

    #[test]
    fn vehicle_network_controls_drive_into_thin_world_obstacle() {
        let terrain = TerrainHeightfield::from_heights(128, 128, 1., vec![10.; 128 * 128]).unwrap();
        let mut index = StaticBuildingColliderIndex::from_colliders(vec![StaticBuildingCollider {
            building_oid: 1,
            min: [19., 10., 65.],
            max: [21., 15., 65.02],
        }]);
        index.features.insert(
            Feature::Pond,
            StaticBuildingCollider {
                building_oid: 2,
                min: [50., 10., 10.],
                max: [80., 13., 60.],
            },
        );
        let get = |x, z| surface(Some(&terrain), &index, 0., x, z);
        assert_eq!(get(61., 20.).unwrap().water, Some(13.));
        assert!(get(-1., 0.).is_none());
        let mut v =
            VehicleRuntimeState::new_with_defaults(1, "OffroadHatchback", [20., 10., 20.], 0.);
        v.enter_seat(2, None);
        v.try_start_engine().unwrap();
        let chunk = NetworkInputChunk {
            bit_001: Some(vec![InputU8Sample::from_unit_f32(
                hash37_lower("UACarForward") as i32,
                1.,
            )]),
            ..Default::default()
        };
        let drive = controls(&PlayerInputFrame::idle(0), &chunk);
        assert_eq!(drive.throttle, 1.);
        assert!((0..40).any(|_| {
            v.step_in_world(0.25, drive, get, |a, b| blocked(&index, a, b))
                .crew_dirty
        }));
        assert!(v.position[2] > 62. && v.position[2] + v.body().half_length < 65.);
    }
}
