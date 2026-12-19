//! Shared by the Windows coordinator and portable vehicle integration tests.
use dayz_enforce::{
    WeaponRuntimeState,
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
    traversal::Feature,
    wire_codec::{CreateLocation, hash37_lower},
};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet, VecDeque};
use std::hash::{BuildHasherDefault, Hasher};

const FX_SEED: u64 = 0x517c_c1b7_2722_0a95;

/// Zero-dependency fast hasher with upper-bit avalanche for trusted internal vehicle maps/sets.
#[derive(Default, Clone, Copy, Debug)]
pub(super) struct FxHasher {
    hash: u64,
}

impl FxHasher {
    #[inline(always)]
    fn add_to_hash(&mut self, word: u64) {
        self.hash = (self.hash.rotate_left(5) ^ word).wrapping_mul(FX_SEED);
    }
}

impl Hasher for FxHasher {
    #[inline]
    fn write(&mut self, mut bytes: &[u8]) {
        while bytes.len() >= 8 {
            let chunk = u64::from_ne_bytes([
                bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5], bytes[6], bytes[7],
            ]);
            self.add_to_hash(chunk);
            bytes = &bytes[8..];
        }
        if bytes.len() >= 4 {
            let chunk = u32::from_ne_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
            self.add_to_hash(u64::from(chunk));
            bytes = &bytes[4..];
        }
        if bytes.len() >= 2 {
            let chunk = u16::from_ne_bytes([bytes[0], bytes[1]]);
            self.add_to_hash(u64::from(chunk));
            bytes = &bytes[2..];
        }
        if let Some(&b) = bytes.first() {
            self.add_to_hash(u64::from(b));
        }
    }

    #[inline(always)]
    fn write_u8(&mut self, i: u8) {
        self.add_to_hash(u64::from(i));
    }

    #[inline(always)]
    fn write_u16(&mut self, i: u16) {
        self.add_to_hash(u64::from(i));
    }

    #[inline(always)]
    fn write_u32(&mut self, i: u32) {
        self.add_to_hash(u64::from(i));
    }

    #[inline(always)]
    fn write_u64(&mut self, i: u64) {
        self.add_to_hash(i);
    }

    #[inline(always)]
    fn write_usize(&mut self, i: usize) {
        self.add_to_hash(i as u64);
    }

    #[inline(always)]
    fn write_i32(&mut self, i: i32) {
        self.add_to_hash(i as u32 as u64);
    }

    #[inline(always)]
    fn write_i64(&mut self, i: i64) {
        self.add_to_hash(i as u64);
    }

    #[inline(always)]
    fn finish(&self) -> u64 {
        self.hash ^ (self.hash >> 32)
    }
}

pub(super) type FxBuildHasher = BuildHasherDefault<FxHasher>;
pub(super) type FxHashMap<K, V> = HashMap<K, V, FxBuildHasher>;
pub(super) type FxHashSet<K> = HashSet<K, FxBuildHasher>;

const UA_CAR_FORWARD: u32 = hash37_lower("UACarForward");
const UA_BOAT_FORWARD: u32 = hash37_lower("UABoatForward");
const UA_CAR_BACK: u32 = hash37_lower("UACarBack");
const UA_BOAT_BACK: u32 = hash37_lower("UABoatBack");
const UA_CAR_LEFT: u32 = hash37_lower("UACarLeft");
const UA_BOAT_LEFT: u32 = hash37_lower("UABoatLeft");
const UA_CAR_RIGHT: u32 = hash37_lower("UACarRight");
const UA_BOAT_RIGHT: u32 = hash37_lower("UABoatRight");
const UA_CAR_HANDBRAKE: u32 = hash37_lower("UACarHandbrake");
const UA_CAR_SHIFT_GEAR_UP: u32 = hash37_lower("UACarShiftGearUp");
const UA_CAR_SHIFT_GEAR_DOWN: u32 = hash37_lower("UACarShiftGearDown");
const UA_CAR_HORN: u32 = hash37_lower("UACarHorn");

#[inline]
pub(super) fn controls(frame: &PlayerInputFrame, chunk: &NetworkInputChunk) -> VehicleDriverInput {
    let mut input = VehicleDriverInput {
        throttle: frame.forward.max(0.),
        brake: (-frame.forward).max(0.),
        steer: frame.strafe,
        handbrake: frame.walk || frame.requested_stance == Some(PlayerStance::Crouch),
        ..Default::default()
    };
    for samples in [
        chunk.bit_001.as_deref(),
        chunk.bit_002.as_deref(),
        chunk.bit_004.as_deref(),
        chunk.bit_040.as_deref(),
        chunk.bit_080.as_deref(),
        chunk.bit_100.as_deref(),
        chunk.bit_200.as_deref(),
    ]
    .into_iter()
    .flatten()
    {
        for sample in samples {
            match sample.id as u32 {
                UA_CAR_FORWARD | UA_BOAT_FORWARD => input.throttle = sample.to_unit_f32(),
                UA_CAR_BACK | UA_BOAT_BACK => input.brake = sample.to_unit_f32(),
                UA_CAR_LEFT | UA_BOAT_LEFT => input.steer -= sample.to_unit_f32(),
                UA_CAR_RIGHT | UA_BOAT_RIGHT => input.steer += sample.to_unit_f32(),
                UA_CAR_HANDBRAKE => input.handbrake = sample.to_unit_f32() > 0.5,
                UA_CAR_SHIFT_GEAR_UP => input.shift_up = sample.to_unit_f32() > 0.5,
                UA_CAR_SHIFT_GEAR_DOWN => input.shift_down = sample.to_unit_f32() > 0.5,
                UA_CAR_HORN => input.horn_long = sample.to_unit_f32() > 0.5,
                _ => {}
            }
        }
    }
    input
}

#[inline]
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

#[inline]
pub(super) fn blocked(
    index: &StaticBuildingColliderIndex,
    old: VehicleBody,
    next: VehicleBody,
) -> bool {
    if old.position == next.position && old.yaw == next.yaw {
        return false;
    }
    // Broadphase the 6 swept bumper segments against static WRP colliders ONCE per substep
    // so open-road driving avoids 6x `segment_intersects_static` calls + door RwLock reads.
    let check_static = if index.is_empty() {
        false
    } else {
        let mid = [
            (old.position[0] + next.position[0]) * 0.5,
            (old.position[1] + next.position[1]) * 0.5 + 0.65,
            (old.position[2] + next.position[2]) * 0.5,
        ];
        let dx = next.position[0] - old.position[0];
        let dy = next.position[1] - old.position[1];
        let dz = next.position[2] - old.position[2];
        let hw = old.half_width.max(next.half_width);
        let hl = old.half_length.max(next.half_length);
        let sweep_r =
            0.5 * (dx * dx + dy * dy + dz * dz).sqrt() + (hw * hw + hl * hl).sqrt() + 0.1;
        if sweep_r.is_finite() && sweep_r <= 50_000.0 {
            index.has_collider_near(mid, sweep_r)
        } else {
            true
        }
    };
    old.blocked(next, |mut a, mut b| {
        if a == b {
            return false;
        }
        if index.features.barrier_crossed(a, b).is_some() {
            return true;
        }
        a[1] += 0.65;
        b[1] += 0.65;
        (check_static && index.segment_intersects_static(a, b))
            || (index.features.at(Feature::Tree, b, None, 0.1).is_some()
                && index.features.at(Feature::Tree, a, None, 0.1).is_none())
            || (index.features.at(Feature::Rock, b, None, 0.1).is_some()
                && index.features.at(Feature::Rock, a, None, 0.1).is_none())
    })
}

// Keep the original VH01 prefix readable by older servers. Parent references
// are local indices (0 is the vehicle), never runtime network IDs.
#[derive(Clone, Copy, Serialize, Deserialize)]
enum Slot {
    Part(i32, Option<usize>),
    Cargo(bool, u8, u8, u8, bool),
}
#[derive(Serialize, Deserialize)]
struct Child(
    usize,
    String,
    Slot,
    f32,
    Option<f32>,
    f32,
    // VC01 records end after wetness.
    #[serde(default, skip_serializing_if = "Option::is_none")] Option<ItemState>,
);

#[derive(Serialize, Deserialize)]
enum ItemState {
    Magazine(u16),
    Weapon {
        durability_hp: f32,
        chambered: bool,
        chamber_fired_out: bool,
        chamber_ammo: Option<String>,
        internal_ammo_count: u16,
        fire_mode_idx: u8,
        is_jammed: bool,
        jam_chance: f32,
        fsm_state_id: i32,
        magazine: Option<usize>,
        optic: Option<usize>,
        suppressor: Option<usize>,
    },
}

/// Zero-copy borrowed mirror of [`Child`] for allocation-free serialization.
#[derive(Serialize)]
struct ChildRef<'a>(
    usize,
    &'a str,
    Slot,
    f32,
    Option<f32>,
    f32,
    #[serde(skip_serializing_if = "Option::is_none")] Option<ItemStateRef<'a>>,
);

/// Zero-copy borrowed mirror of [`ItemState`] for allocation-free serialization.
#[derive(Serialize)]
enum ItemStateRef<'a> {
    Magazine(u16),
    Weapon {
        durability_hp: f32,
        chambered: bool,
        chamber_fired_out: bool,
        chamber_ammo: Option<&'a str>,
        internal_ammo_count: u16,
        fire_mode_idx: u8,
        is_jammed: bool,
        jam_chance: f32,
        fsm_state_id: i32,
        magazine: Option<usize>,
        optic: Option<usize>,
        suppressor: Option<usize>,
    },
}

/// Exact fingerprint of a vehicle's persisted state and nested inventory tree.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct VehiclePersistDigest {
    pub state_hash: u64,
    pub children_hash: u64,
}

/// Reusable scratch buffers for zero-allocation vehicle BFS traversal & saving.
#[derive(Default)]
pub(super) struct VehicleSaveScratch {
    bfs_queue: VecDeque<NetId>,
    visited: FxHashSet<NetId>,
    indices: FxHashMap<NetId, usize>,
    saved_children: Vec<NetId>,
}

impl VehicleSaveScratch {
    #[inline]
    #[allow(dead_code)]
    pub(super) fn saved_children(&self) -> &[NetId] {
        &self.saved_children
    }
}

#[inline]
fn hash_opt_usize(h: &mut FxHasher, v: Option<usize>) {
    match v {
        Some(x) => {
            h.write_u8(1);
            h.write_usize(x);
        }
        None => h.write_u8(0),
    }
}

#[inline]
fn hash_opt_f32(h: &mut FxHasher, v: Option<f32>) {
    match v {
        Some(x) => {
            h.write_u8(1);
            h.write_u32(x.to_bits());
        }
        None => h.write_u8(0),
    }
}

#[inline]
fn persist_state_hash(persisted_oid: u64, v: &VehicleRuntimeState) -> u64 {
    let mut h = FxHasher::default();
    h.write_u64(persisted_oid);
    h.write_usize(v.classname.len());
    h.write(v.classname.as_bytes());
    h.write_u32(v.position[0].to_bits());
    h.write_u32(v.position[1].to_bits());
    h.write_u32(v.position[2].to_bits());
    h.write_u32(v.yaw.to_bits());
    h.write_u32(v.chassis_health01.to_bits());
    h.write_u32(v.engine_health01.to_bits());
    h.write_u32(v.fluids.fuel_l.to_bits());
    h.write_u32(v.fluids.coolant_l.to_bits());
    h.write_u32(v.fluids.oil_l.to_bits());
    let flags = u8::from(v.headlights_on)
        | (u8::from(v.parts.has_battery) << 1)
        | (u8::from(v.parts.has_ignition_plug) << 2)
        | (u8::from(v.parts.has_radiator) << 3);
    h.write_u8(flags);
    h.write_u8(v.parts.doors_open_mask);
    h.write_u8(v.parts.headlight_bulbs);
    h.write_u32(v.parts.battery_health01.to_bits());
    h.write_u32(v.parts.ignition_plug_health01.to_bits());
    h.write_u32(v.parts.radiator_health01.to_bits());
    h.write_usize(v.parts.wheel_healths.len());
    for &wh in &v.parts.wheel_healths {
        h.write_u32(wh.to_bits());
    }
    h.write_usize(v.parts.wheel_oids.len());
    for &wo in &v.parts.wheel_oids {
        match wo {
            Some(oid) => {
                h.write_u8(1);
                h.write_u64(oid);
            }
            None => h.write_u8(0),
        }
    }
    h.finish()
}

fn hash_child_records(version: &[u8; 4], records: &[ChildRef<'_>]) -> u64 {
    let mut h = FxHasher::default();
    h.write(version);
    h.write_usize(records.len());
    for ChildRef(parent, shape, slot, health, qty, wet, state) in records {
        h.write_usize(*parent);
        h.write_usize(shape.len());
        h.write(shape.as_bytes());
        match *slot {
            Slot::Part(slot_id, wheel) => {
                h.write_u8(1);
                h.write_i32(slot_id);
                hash_opt_usize(&mut h, wheel);
            }
            Slot::Cargo(proxy, cargo_idx, row, col, flip) => {
                h.write_u8(2);
                h.write_u8(u8::from(proxy));
                h.write_u8(cargo_idx);
                h.write_u8(row);
                h.write_u8(col);
                h.write_u8(u8::from(flip));
            }
        }
        h.write_u32(health.to_bits());
        hash_opt_f32(&mut h, *qty);
        h.write_u32(wet.to_bits());
        match state {
            None => h.write_u8(0),
            Some(ItemStateRef::Magazine(count)) => {
                h.write_u8(1);
                h.write_u16(*count);
            }
            Some(ItemStateRef::Weapon {
                durability_hp,
                chambered,
                chamber_fired_out,
                chamber_ammo,
                internal_ammo_count,
                fire_mode_idx,
                is_jammed,
                jam_chance,
                fsm_state_id,
                magazine,
                optic,
                suppressor,
            }) => {
                h.write_u8(2);
                h.write_u32(durability_hp.to_bits());
                h.write_u8(
                    u8::from(*chambered)
                        | (u8::from(*chamber_fired_out) << 1)
                        | (u8::from(*is_jammed) << 2),
                );
                match chamber_ammo {
                    Some(ammo) => {
                        h.write_u8(1);
                        h.write_usize(ammo.len());
                        h.write(ammo.as_bytes());
                    }
                    None => h.write_u8(0),
                }
                h.write_u16(*internal_ammo_count);
                h.write_u8(*fire_mode_idx);
                h.write_u32(jam_chance.to_bits());
                h.write_i32(*fsm_state_id);
                hash_opt_usize(&mut h, *magazine);
                hash_opt_usize(&mut h, *optic);
                hash_opt_usize(&mut h, *suppressor);
            }
        }
    }
    h.finish()
}

#[inline]
fn is_attachment(world: &WorldReplicationRuntime, parent: NetId, child: NetId) -> bool {
    world
        .registry()
        .get(child)
        .is_some_and(|obj| obj.parent_net_id == Some(parent))
        && matches!(
            world.item_location(child),
            Some(CreateLocation::Attachment { .. })
        )
}

fn collect_child_records<'a>(
    scratch: &mut VehicleSaveScratch,
    world: &'a WorldReplicationRuntime,
    hp: &HashMap<NetId, f32>,
    weapons: &'a HashMap<NetId, WeaponRuntimeState>,
    magazines: &HashMap<NetId, u16>,
    root: NetId,
    v: &VehicleRuntimeState,
    records: &mut Vec<ChildRef<'a>>,
) -> &'static [u8; 4] {
    scratch.bfs_queue.clear();
    scratch.visited.clear();
    scratch.indices.clear();
    scratch.saved_children.clear();
    records.clear();

    let reg = world.registry();
    let max_items = reg.active_count();
    let mut visited_count = 0usize;
    scratch.indices.insert(root, 0);
    scratch.visited.insert(root);
    scratch.bfs_queue.push_back(root);

    'bfs: while let Some(parent_id) = scratch.bfs_queue.pop_front() {
        for &id in reg.children_of(parent_id) {
            if visited_count >= max_items {
                break 'bfs;
            }
            let Some(obj) = reg.get(id) else {
                continue;
            };
            if !obj.is_active() || !scratch.visited.insert(id) {
                continue;
            }
            visited_count += 1;
            scratch.bfs_queue.push_back(id);

            let Some(&parent) = obj
                .parent_net_id
                .as_ref()
                .and_then(|n| scratch.indices.get(n))
            else {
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
            records.push(ChildRef(
                parent,
                obj.shape.as_str(),
                slot,
                hp.get(&id).copied().unwrap_or(100.),
                world.item_quantity(id).map(|q| q.quantity),
                world.item_wetness(id),
                None,
            ));
            let local_idx = records.len();
            scratch.indices.insert(id, local_idx);
            scratch.saved_children.push(id);
        }
    }

    // Attachments come after their owner in breadth-first order.
    scratch.indices.remove(&root);
    let mut version = b"VC01";
    if !scratch.saved_children.is_empty() && (!weapons.is_empty() || !magazines.is_empty()) {
        for (rec_idx, &id) in scratch.saved_children.iter().enumerate() {
            let state = &mut records[rec_idx].6;
            let Some(w) = weapons.get(&id) else {
                if let Some(&count) = magazines.get(&id) {
                    *state = Some(ItemStateRef::Magazine(count));
                    version = b"VC02";
                }
                continue;
            };
            version = b"VC02";
            let local = |oid: Option<u64>| {
                let child = reg.get_by_object_id(oid?)?.net_id;
                scratch
                    .indices
                    .get(&child)
                    .copied()
                    .filter(|_| is_attachment(world, id, child))
            };
            *state = Some(ItemStateRef::Weapon {
                durability_hp: w.durability_hp,
                chambered: w.chambered,
                chamber_fired_out: w.chamber_fired_out,
                chamber_ammo: w.chamber_ammo.as_deref(),
                internal_ammo_count: w.internal_ammo_count,
                fire_mode_idx: w.fire_mode_idx,
                is_jammed: w.is_jammed,
                jam_chance: w.jam_chance,
                fsm_state_id: w.fsm_state_id,
                magazine: local(w.attached_mag_oid),
                optic: local(w.attached_optic_oid),
                suppressor: local(w.attached_suppressor_oid),
            });
        }
    }
    version
}

/// Compute a vehicle's persisted state + nested inventory digest without serializing JSON.
#[allow(dead_code)]
pub(super) fn compute_persist_digest(
    scratch: &mut VehicleSaveScratch,
    world: &WorldReplicationRuntime,
    hp: &HashMap<NetId, f32>,
    weapons: &HashMap<NetId, WeaponRuntimeState>,
    magazines: &HashMap<NetId, u16>,
    persisted_oid: u64,
    root: NetId,
    v: &VehicleRuntimeState,
) -> VehiclePersistDigest {
    let state_hash = persist_state_hash(persisted_oid, v);
    if world.registry().children_of(root).is_empty() {
        scratch.saved_children.clear();
        return VehiclePersistDigest {
            state_hash,
            children_hash: 0,
        };
    }
    let mut records = Vec::with_capacity(world.registry().children_of(root).len());
    let version = collect_child_records(scratch, world, hp, weapons, magazines, root, v, &mut records);
    let children_hash = if records.is_empty() {
        0
    } else {
        hash_child_records(version, &records)
    };
    VehiclePersistDigest {
        state_hash,
        children_hash,
    }
}

/// Serialize the vehicle payload only when its persisted state/inventory digest differs from
/// `prev_digest` (or when `needs_ce_retire` reports a child still registered as standalone CE loot).
/// Populates `scratch.saved_children()` with all covered child IDs.
#[allow(clippy::too_many_arguments)]
pub(super) fn save_with_scratch_if_changed(
    scratch: &mut VehicleSaveScratch,
    world: &WorldReplicationRuntime,
    hp: &HashMap<NetId, f32>,
    weapons: &HashMap<NetId, WeaponRuntimeState>,
    magazines: &HashMap<NetId, u16>,
    persisted_oid: u64,
    root: NetId,
    v: &VehicleRuntimeState,
    prev_digest: Option<VehiclePersistDigest>,
    mut needs_ce_retire: impl FnMut(NetId) -> bool,
) -> Option<(Vec<u8>, VehiclePersistDigest)> {
    let state_hash = persist_state_hash(persisted_oid, v);
    let direct_children = world.registry().children_of(root);
    if direct_children.is_empty() {
        scratch.saved_children.clear();
        let digest = VehiclePersistDigest {
            state_hash,
            children_hash: 0,
        };
        if prev_digest == Some(digest) {
            return None;
        }
        let mut payload = encode_vehicle_payload(v);
        payload.reserve(7);
        payload.extend_from_slice(b"VC01");
        payload.push(v.parts.headlight_bulbs);
        payload.extend_from_slice(b"[]");
        return Some((payload, digest));
    }

    let mut records = Vec::with_capacity(direct_children.len());
    let version = collect_child_records(scratch, world, hp, weapons, magazines, root, v, &mut records);
    let children_hash = if records.is_empty() {
        0
    } else {
        hash_child_records(version, &records)
    };
    let digest = VehiclePersistDigest {
        state_hash,
        children_hash,
    };
    let force_ce = scratch
        .saved_children
        .iter()
        .any(|&child_id| needs_ce_retire(child_id));
    if !force_ce && prev_digest == Some(digest) {
        return None;
    }

    let mut payload = encode_vehicle_payload(v);
    if records.is_empty() {
        payload.reserve(7);
        payload.extend_from_slice(version);
        payload.push(v.parts.headlight_bulbs);
        payload.extend_from_slice(b"[]");
    } else {
        payload.reserve(5 + records.len() * 64);
        payload.extend_from_slice(version);
        payload.push(v.parts.headlight_bulbs);
        serde_json::to_writer(&mut payload, &records)
            .expect("vehicle inventory uses primitive fields");
    }
    Some((payload, digest))
}

/// Return the payload and the child IDs it covers, so the caller can retire
/// their standalone records once the store accepts the vehicle.
#[allow(dead_code)]
pub(super) fn save(
    world: &WorldReplicationRuntime,
    hp: &HashMap<NetId, f32>,
    weapons: &HashMap<NetId, WeaponRuntimeState>,
    magazines: &HashMap<NetId, u16>,
    root: NetId,
    v: &VehicleRuntimeState,
) -> (Vec<u8>, impl Iterator<Item = NetId> + use<>) {
    let mut scratch = VehicleSaveScratch::default();
    let (payload, _) = save_with_scratch_if_changed(
        &mut scratch,
        world,
        hp,
        weapons,
        magazines,
        v.object_id,
        root,
        v,
        None,
        |_| false,
    )
    .expect("unconditional vehicle save must produce payload");
    (payload, scratch.saved_children.into_iter())
}

pub(super) fn restore(
    world: &mut WorldReplicationRuntime,
    hp: &mut HashMap<NetId, f32>,
    weapons: &mut HashMap<NetId, WeaponRuntimeState>,
    magazines: &mut HashMap<NetId, u16>,
    root: NetId,
    v: &mut VehicleRuntimeState,
    payload: &[u8],
) {
    let Some(&wheels) = payload.get(7) else {
        return;
    };
    let offset = 40 + 4 * usize::from(wheels);
    let Some(extra) = payload
        .get(offset..)
        .and_then(|s| s.strip_prefix(b"VC02").or_else(|| s.strip_prefix(b"VC01")))
    else {
        return;
    };
    let Some((&bulbs, bytes)) = extra.split_first() else {
        return;
    };
    let Ok(records) = serde_json::from_slice::<Vec<Child>>(bytes) else {
        return;
    };
    v.parts.headlight_bulbs = bulbs.min(2);
    let mut parents = Vec::with_capacity(records.len() + 1);
    parents.push((root, v.object_id));
    let mut pending = Vec::new();
    for Child(parent, name, slot, health, quantity, wet, state) in records {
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
        if let Some(state) = state {
            pending.push((id, state));
        }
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
    // Resolve forward references only after all surviving children have new IDs.
    for (id, state) in pending {
        let resolve = |index: Option<usize>| {
            let &(child, oid) = parents.get(index?)?;
            is_attachment(world, id, child).then_some(oid)
        };
        match state {
            ItemState::Magazine(count) => {
                magazines.insert(id, count);
            }
            ItemState::Weapon {
                durability_hp,
                chambered,
                chamber_fired_out,
                chamber_ammo,
                internal_ammo_count,
                fire_mode_idx,
                is_jammed,
                jam_chance,
                fsm_state_id,
                magazine,
                optic,
                suppressor,
            } => {
                let classname = &world.registry().get(id).unwrap().shape;
                weapons.insert(
                    id,
                    WeaponRuntimeState {
                        durability_hp,
                        chambered,
                        chamber_fired_out,
                        chamber_ammo,
                        internal_ammo_count,
                        fire_mode_idx,
                        is_jammed,
                        jam_chance,
                        fsm_state_id,
                        attached_mag_oid: resolve(magazine),
                        attached_optic_oid: resolve(optic),
                        attached_suppressor_oid: resolve(suppressor),
                        ..WeaponRuntimeState::new(classname, false)
                    },
                );
            }
        }
    }
}

/// Quantity is stored in millilitres, tanks in litres.
#[inline]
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

/// Apply action-specific or targeted part/wheel repair to `v` and sync the updated health
/// of any repaired attached child items into `hp` and `world`. Returns the vehicle's
/// overall normalized health (`chassis_health01.min(engine_health01)`).
pub(super) fn repair_vehicle_and_sync_parts(
    world: &mut WorldReplicationRuntime,
    hp: &mut HashMap<NetId, f32>,
    v: &mut VehicleRuntimeState,
    action_id: i32,
    target_part_oid: Option<u64>,
    component_idx: Option<i32>,
    part_name: Option<&str>,
    delta: f32,
    now_ms: u64,
) -> f32 {
    let repaired_part_oids: Vec<u64> = match action_id {
        226 | 228 | 229 => {
            v.repair_engine(delta);
            Vec::new()
        }
        222..=225 | 227 => {
            v.repair_chassis(delta);
            v.parts
                .attached_items
                .iter()
                .filter(|(_, cls, _)| cls.to_ascii_lowercase().contains("radiator"))
                .map(|(oid, _, _)| *oid)
                .collect()
        }
        _ => v.repair_targeted_part(delta, target_part_oid, component_idx, part_name),
    };

    for part_oid in repaired_part_oids {
        let Some(new_hp01) = v
            .parts
            .attached_items
            .iter()
            .find(|(oid, _, _)| *oid == part_oid)
            .map(|(_, _, h)| (*h).clamp(0.0, 1.0))
        else {
            continue;
        };
        if let Some(part_net_id) = world.registry().get_by_object_id(part_oid).map(|o| o.net_id) {
            let hp100 = (new_hp01 * 100.0).clamp(0.0, 100.0);
            hp.insert(part_net_id, hp100);
            let (level, ruined) = dayz_enforce::combat::health_level_0_to_4(hp100, 100.0);
            let _ = world.set_entity_health(part_net_id, level, ruined, now_ms);
        }
    }

    v.chassis_health01.min(v.engine_health01)
}
#[cfg(test)]
mod tests {
    use super::*;
    use dayz_enforce::{VehiclePartsState, vehicles::decode_vehicle_payload};
    use dayz_world::{StaticBuildingCollider, replication_wire::InputU8Sample};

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
        let mut weapons = HashMap::new();
        let mut magazines = HashMap::new();
        let (data, _) = save(&world, &hp, &weapons, &magazines, root, &v);
        assert!(data[encode_vehicle_payload(&v).len()..].starts_with(b"VC01"));
        let copy = spawn(&mut world, "OffroadHatchback", None);
        let new_oid = world.registry().get(copy).unwrap().object_id;
        let mut restored =
            VehicleRuntimeState::new_with_defaults(new_oid, "OffroadHatchback", v.position, 0.);
        restored.apply_persisted_snapshot(&decode_vehicle_payload(&data).unwrap());
        restore(
            &mut world,
            &mut hp,
            &mut weapons,
            &mut magazines,
            copy,
            &mut restored,
            &data,
        );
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
        restore(
            &mut world,
            &mut hp,
            &mut weapons,
            &mut magazines,
            copy,
            &mut restored,
            &old,
        );
        assert_eq!(world.collect_children_bfs(copy, 10), ids);
    }

    #[test]
    fn vehicle_cargo_restores_item_state_and_remaps_only_direct_attachments() {
        let mut world = WorldReplicationRuntime::new(20, 500.).unwrap();
        let root = spawn(&mut world, "OffroadHatchback", None);
        let oid = |world: &WorldReplicationRuntime, id| world.registry().get(id).unwrap().object_id;
        let v = VehicleRuntimeState::new_with_defaults(
            oid(&world, root),
            "OffroadHatchback",
            [20., 10., 20.],
            0.,
        );
        let bag = spawn(&mut world, "Bag", Some(root));
        let item = spawn(&mut world, "TestItem", Some(bag));
        for (child, parent) in [(bag, root), (item, bag)] {
            world.set_item_location(
                child,
                CreateLocation::Cargo {
                    parent_net_id: oid(&world, parent),
                    cargo_idx: 0,
                    row: 0,
                    col: 0,
                    flip: false,
                },
            );
        }
        let mag = spawn(&mut world, "TestMagazine", Some(item));
        let optic = spawn(&mut world, "TestOptic", Some(item));
        for (child, slot_id) in [(mag, 1), (optic, 2)] {
            world.set_item_location(
                child,
                CreateLocation::Attachment {
                    parent_net_id: oid(&world, item),
                    slot_id,
                },
            );
        }
        let mut state = WeaponRuntimeState {
            durability_hp: 43.5,
            chamber_ammo: Some("TestRound".into()),
            internal_ammo_count: 3,
            is_jammed: true,
            fire_mode_idx: 1,
            fsm_state_id: 7,
            attached_mag_oid: Some(oid(&world, mag)),
            attached_optic_oid: Some(oid(&world, optic)),
            attached_suppressor_oid: Some(oid(&world, bag)), // stale reference
            last_shot_ms: 1234,
            ..WeaponRuntimeState::new("TestItem", true)
        };
        let mut hp = HashMap::from([(item, 55.)]);
        let (data, saved) = save(
            &world,
            &hp,
            &HashMap::from([(item, state.clone())]),
            &HashMap::from([(mag, 0)]),
            root,
            &v,
        );
        let saved: std::collections::HashSet<_> = saved.collect();
        assert_eq!(saved, [bag, item, mag, optic].into_iter().collect());
        assert!(data[encode_vehicle_payload(&v).len()..].starts_with(b"VC02"));

        // Keep the original objects alive so no ID can be reused.
        let copy = spawn(&mut world, "OffroadHatchback", None);
        let mut restored = VehicleRuntimeState::new_with_defaults(
            oid(&world, copy),
            "OffroadHatchback",
            v.position,
            0.,
        );
        let mut weapons = HashMap::new();
        let mut magazines = HashMap::new();
        restore(
            &mut world,
            &mut hp,
            &mut weapons,
            &mut magazines,
            copy,
            &mut restored,
            &data,
        );
        let ids = world.collect_children_bfs(copy, 10);
        assert_eq!(ids.len(), 4);
        let new_item = ids[1];
        assert_ne!(item, new_item);
        assert_eq!(hp[&new_item], 55.);
        state.attached_mag_oid = Some(oid(&world, ids[2]));
        state.attached_optic_oid = Some(oid(&world, ids[3]));
        state.attached_suppressor_oid = None;
        state.last_shot_ms = 0;
        assert_eq!(weapons, HashMap::from([(new_item, state)]));
        assert_eq!(magazines, HashMap::from([(ids[2], 0)]));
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

    #[test]
    fn controls_precomputed_hashes_cover_all_car_and_boat_inputs() {
        let sample = |name: &str, v: f32| InputU8Sample::from_unit_f32(hash37_lower(name) as i32, v);
        let chunk = NetworkInputChunk {
            bit_001: Some(vec![
                sample("UAMoveForward", 1.0), // unrelated input ignored
                sample("UACarForward", 0.75),
                sample("UACarLeft", 0.25),
            ]),
            bit_002: Some(vec![
                sample("UACarRight", 0.75),
                sample("UACarHandbrake", 1.0),
            ]),
            bit_040: Some(vec![
                sample("UACarShiftGearUp", 1.0),
                sample("UACarHorn", 1.0),
            ]),
            bit_100: Some(vec![
                sample("UABoatBack", 0.5),
                sample("UACarShiftGearDown", 0.0),
            ]),
            ..Default::default()
        };
        let out = controls(&PlayerInputFrame::idle(0), &chunk);
        assert!((out.throttle - 0.75).abs() < 0.02);
        assert!((out.brake - 0.5).abs() < 0.02);
        assert!((out.steer - 0.5).abs() < 0.02);
        assert!(out.handbrake);
        assert!(out.shift_up);
        assert!(!out.shift_down);
        assert!(out.horn_long);
    }

    #[test]
    fn blocked_broadphase_preserves_static_barrier_tree_and_rock_parity() {
        let mut index = StaticBuildingColliderIndex::from_colliders(vec![StaticBuildingCollider {
            building_oid: 1,
            min: [19., 10., 65.],
            max: [21., 15., 65.05],
        }]);
        index.features.insert(
            Feature::Barrier,
            StaticBuildingCollider {
                building_oid: 2,
                min: [39., 10., 20.],
                max: [41., 12., 20.1],
            },
        );
        index.features.insert(
            Feature::Tree,
            StaticBuildingCollider {
                building_oid: 3,
                min: [60., 10., 20.],
                max: [61., 14., 21.],
            },
        );
        index.features.insert(
            Feature::Rock,
            StaticBuildingCollider {
                building_oid: 4,
                min: [80., 10., 20.],
                max: [81., 14., 21.],
            },
        );
        let body = |pos: [f32; 3]| VehicleBody {
            position: pos,
            yaw: 0.,
            half_width: 0.88,
            half_length: 2.05,
        };
        // Stationary body never blocks.
        assert!(!blocked(&index, body([20., 10., 63.]), body([20., 10., 63.])));
        // Open road far from static colliders never blocks.
        assert!(!blocked(&index, body([20., 10., 10.]), body([20., 10., 12.])));
        // Sweeping front bumper into thin static wall blocks.
        assert!(blocked(&index, body([20., 10., 62.5]), body([20., 10., 63.5])));
        // Barrier crossed blocks.
        assert!(blocked(&index, body([40., 10., 17.5]), body([40., 10., 18.5])));
        // Tree entry blocks; exiting tree does not.
        assert!(blocked(&index, body([60.5, 10., 17.5]), body([60.5, 10., 18.5])));
        // Rock entry blocks.
        assert!(blocked(&index, body([80.5, 10., 17.5]), body([80.5, 10., 18.5])));
    }

    #[test]
    fn save_with_scratch_skips_unchanged_and_detects_state_or_cargo_mutations() {
        let mut world = WorldReplicationRuntime::new(20, 500.).unwrap();
        let root = spawn(&mut world, "OffroadHatchback", None);
        let oid = world.registry().get(root).unwrap().object_id;
        let mut v = VehicleRuntimeState::new_with_defaults(oid, "OffroadHatchback", [20., 10., 20.], 0.);
        let mut hp = HashMap::new();
        let weapons = HashMap::new();
        let mut magazines = HashMap::new();
        let mut scratch = VehicleSaveScratch::default();

        // Empty vehicle fast path writes exact VH01 + VC01 + bulbs + "[]".
        let (p0, d0) = save_with_scratch_if_changed(
            &mut scratch,
            &world,
            &hp,
            &weapons,
            &magazines,
            oid,
            root,
            &v,
            None,
            |_| false,
        )
        .unwrap();
        let mut expected_empty = encode_vehicle_payload(&v);
        expected_empty.extend_from_slice(b"VC01");
        expected_empty.push(v.parts.headlight_bulbs);
        expected_empty.extend_from_slice(b"[]");
        assert_eq!(p0, expected_empty);
        assert_eq!(
            compute_persist_digest(&mut scratch, &world, &hp, &weapons, &magazines, oid, root, &v),
            d0
        );

        // Non-persisted runtime state (horn, brakes, crash timestamp) does not trigger re-save.
        v.horn_mode = 2;
        v.brakes_pressed = true;
        v.last_crash_ms = 500;
        assert!(
            save_with_scratch_if_changed(
                &mut scratch,
                &world,
                &hp,
                &weapons,
                &magazines,
                oid,
                root,
                &v,
                Some(d0),
                |_| false,
            )
            .is_none()
        );

        // Fuel change invalidates digest.
        v.fluids.fuel_l -= 0.5;
        let (_, d1) = save_with_scratch_if_changed(
            &mut scratch,
            &world,
            &hp,
            &weapons,
            &magazines,
            oid,
            root,
            &v,
            Some(d0),
            |_| false,
        )
        .expect("fuel change must trigger save");
        assert_ne!(d1, d0);

        // Adding a cargo magazine invalidates digest and forces save; unchanged second call skips.
        let mag = spawn(&mut world, "Mag_AKM_30Rnd", Some(root));
        world.set_item_location(
            mag,
            CreateLocation::Cargo {
                parent_net_id: oid,
                cargo_idx: 0,
                row: 0,
                col: 0,
                flip: false,
            },
        );
        hp.insert(mag, 80.0);
        magazines.insert(mag, 27);
        let (p2, d2) = save_with_scratch_if_changed(
            &mut scratch,
            &world,
            &hp,
            &weapons,
            &magazines,
            oid,
            root,
            &v,
            Some(d1),
            |_| false,
        )
        .expect("cargo insertion must trigger save");
        assert_eq!(scratch.saved_children(), &[mag]);
        assert!(p2[encode_vehicle_payload(&v).len()..].starts_with(b"VC02"));
        assert!(
            save_with_scratch_if_changed(
                &mut scratch,
                &world,
                &hp,
                &weapons,
                &magazines,
                oid,
                root,
                &v,
                Some(d2),
                |_| false,
            )
            .is_none()
        );
        // Unretired CE child still forces save so caller can retire it.
        assert!(
            save_with_scratch_if_changed(
                &mut scratch,
                &world,
                &hp,
                &weapons,
                &magazines,
                oid,
                root,
                &v,
                Some(d2),
                |id| id == mag,
            )
            .is_some()
        );
        // Magazine ammo change invalidates digest.
        magazines.insert(mag, 12);
        let (_, d3) = save_with_scratch_if_changed(
            &mut scratch,
            &world,
            &hp,
            &weapons,
            &magazines,
            oid,
            root,
            &v,
            Some(d2),
            |_| false,
        )
        .expect("magazine ammo change must trigger save");
        assert_ne!(d3, d2);
    }

    #[test]
    fn repair_vehicle_and_sync_parts_updates_targeted_wheel_world_health() {
        let mut world = WorldReplicationRuntime::new(20, 500.).unwrap();
        let root = spawn(&mut world, "OffroadHatchback", None);
        let root_oid = world.registry().get(root).unwrap().object_id;
        let mut v =
            VehicleRuntimeState::new_with_defaults(root_oid, "OffroadHatchback", [20., 10., 20.], 0.);
        v.parts = VehiclePartsState::empty(&v.spec);
        let w0 = spawn(&mut world, "HatchbackWheel", Some(root));
        let w1 = spawn(&mut world, "HatchbackWheel", Some(root));
        let w0_oid = world.registry().get(w0).unwrap().object_id;
        let w1_oid = world.registry().get(w1).unwrap().object_id;
        let mut hp = HashMap::from([(w0, 20.0), (w1, 25.0)]);
        v.parts.attach_part(&v.spec, w0_oid, "HatchbackWheel", 0.20);
        v.parts.attach_part(&v.spec, w1_oid, "HatchbackWheel", 0.25);

        let overall = repair_vehicle_and_sync_parts(
            &mut world,
            &mut hp,
            &mut v,
            218,
            Some(w1_oid),
            None,
            None,
            0.35,
            100,
        );
        assert!((overall - 1.0).abs() < 1e-5);
        assert!((hp[&w0] - 20.0).abs() < 1e-4);
        assert!((hp[&w1] - 60.0).abs() < 1e-4);
        assert_eq!(world.registry().get(w1).unwrap().global_health_level, 1);
    }
}

