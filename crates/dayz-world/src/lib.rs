//! Controlled, Rust-owned tick state. No native player, callback or ABI is modeled.
pub mod blood_modifier;
pub mod bubble;
pub mod ce_mapgroups;
pub mod combat_spatial;
pub mod creature_ai;
pub mod economy;
pub mod entity;
pub mod fast_hash;
pub mod grid_sample;
mod disposable;
pub mod disposable_play;
pub mod disposable_reconnect;
pub mod net_id;
pub mod navmesh;
pub mod replication_wire;
pub mod terrain;
pub mod wire_codec;
pub mod world_runtime;
pub mod wrp32;
pub mod wrp32_record;
pub mod traversal;
mod static_mesh;
pub mod wrp_doors;
pub mod wrp_loader;

pub use bubble::{
    BubbleError, BubbleTickOutcome, ClientBubble, DEFAULT_BUBBLE_RADIUS, DEFERRED_SYNC_DIVISOR,
    DeferredSyncItem, DeferredSyncKind, REFRESH_DIST_SQ_THRESHOLD, REFRESH_INTERVAL_SECS,
    SpatialGrid,
};
pub use ce_mapgroups::{
    CeLootSpawner, MapGroupContainer, MapGroupInstance, MapGroupPoint, MapGroupProto,
    chernarus_tier_for_pos, instance_orientation_matrix, loot_orientation_matrix,
    parse_mapgrouppos_xml, parse_mapgroupproto_xml, transform_mapgroup_point,
};
pub use combat_spatial::{
    CombatHitZone, HitColliderKind, MeleeHit, RayHit, closest_ray_entity_hit, has_line_of_sight,
    has_line_of_sight_with_static, query_melee_cone_into, raycast_spatial_grid_into,
    raycast_spatial_grid_with_terrain_into,
};
pub use creature_ai::{
    AiBrainState, AiCombatHit, AiPlayerTarget, AiTickOutcome, CreatureAgent, CreatureAiEvent,
    CreatureAiWorld, CreatureKind, CreatureSpawnZone,
};
pub use disposable::{DisposableWorld, WorldCommitError, WorldId, WorldSnapshot};
pub use economy::{
    CeMergeOutcome, CentralEconomySpawner, EconomyError, EconomySpawnPlan, LootFlags,
    LootSpawnBubble, LootSpawnPolicy, LootTypeSpec, SpawnedLootItem,
    default_chernarus_loot_bubbles, default_loot_bubbles_for_bounds, parse_modded_types_xml,
    register_modded_loot_types, register_modded_types_xml,
};
pub use entity::{
    DELETED_OR_PENDING_MASK, EntityError, EntityKind, EntityLifecycle, EntityRegistry,
    FLAG_DELETED, FLAG_PENDING_DELETE, MIN_SERVER_STATE_FOR_CREATE,
    MIN_SERVER_STATE_FOR_DELETE, NetworkObject, NetworkObjectSpec,
};
pub use net_id::{
    MAX_VALID_OBJECT_ID, NULL_NET_ID, NetId, NetIdAllocator, NetIdError, ObjectIdAllocator,
};
pub use navmesh::{
    DetourNavMesh, NavMeshError, NavMeshSetHeader, NavMoveResult, NavPathResult, NavPolyRef,
    POLY_AREA_BUILDING, POLY_AREA_DOOR_CLOSED, POLY_AREA_DOOR_OPENED, POLY_AREA_GROUND,
    POLY_FLAG_DOOR, POLY_FLAG_UNREACHABLE, TileKey, resolve_nav_surface_y,
};
pub use replication_wire::{
    AttachObjectMsg, CreateHelicopterMsg, DetachObjectMsg, MessageDescriptor, MessageRegistry,
    NETWORK_MESSAGES, NetworkMessageType, UpdateHelicopterMsg, UpdatePositionHelicopterMsg,
    erpc_name, input_udt_name, sync_juncture_name,
    BuildingDoorState, CreateBuildingMsg, CreateDayZCreatureMsg, CreateEntityAiMsg,
    CreateObjectDestructedMsg, CreatePawnMsg, CreateShotMsg, CreateTransportMsg, CreateWeaponMsg,
    DAMAGE_VALUE_TYPE_BLOOD, DAMAGE_VALUE_TYPE_HEALTH, DEFAULT_ANIMAL_INITIAL_STATE_BYTES,
    DEFAULT_COALESCE_MTU_BYTES, DEFAULT_DAYZ_PLAYER_INITIAL_STATE_BYTES,
    DEFAULT_INFECTED_INITIAL_STATE_BYTES, DEFAULT_PLAYER_INPUT_FOR_REMOTES_BYTES,
    DOOR_STATE_CLOSED, DOOR_STATE_OPEN, ERPC_BS_SKINNED_STATE, ERPC_CHECK_PULSE,
    ERPC_DAMAGE_VALUE_SYNC, ERPC_ITEM_SOUND_PLAY, ERPC_ITEM_SOUND_STOP, ERPC_PLAYER_STAT,
    ERPC_PLAYER_SYMPTOM_OFF, ERPC_PLAYER_SYMPTOM_ON, ERPC_SHOCK, ERPC_STAMINA,
    ERPC_SYMPTOM_PARAM_SYNC, ERPC_SYNC_DISPLAY_STATUS, ERPC_SYNC_EVENT, ERPC_SYNC_THERMOMETER,
    ERPC_USER_ACTION_MESSAGE, INPUT_UDT_INVENTORY, INPUT_UDT_INVENTORY_CHECK,
    INPUT_UDT_ITEM_MANIPULATION, INPUT_UDT_STANDARD_ACTION_START, INPUT_UDT_USER_MUTE_XBOX,
    MSG_ASK_FOR_CRASH_SERVER, MSG_BLOCK_PLAYERS_REQUEST, MSG_CREATE_BOAT, MSG_CREATE_BUILDING,
    MSG_CREATE_CAR, MSG_CREATE_ENTITY_AI, MSG_CREATE_PAWN, MSG_CREATE_SHOT,
    MSG_CREATE_TRANSPORT, MSG_CREATE_WEAPON, MSG_MUTE_ALL_REQUEST,
    MSG_MUTE_PLAYERS_PLATFORM_REQUEST, MSG_PAS_BROADCASTER_STATE, MSG_PAS_RECEIVER_STATE,
    MSG_RESET_BLOCK_LIST_REQUEST, MSG_RESET_MUTE_LIST_PLATFORM_REQUEST, MSG_TRANSMITTER_STATE,
    MSG_UPDATE_BUILDING, MSG_UPDATE_CAR, MSG_UPDATE_ENTITY_AI, MSG_UPDATE_INVENTORY_ITEM,
    MSG_UPDATE_ITEM_RADIO, MSG_UPDATE_ITEM_TRANSMITTER, MSG_UPDATE_MAGAZINE, MSG_UPDATE_PERSON,
    MSG_UPDATE_POSITION_PAWN_INCREMENTAL, MSG_UPDATE_POSITION_TRANSPORT_INCREMENTAL,
    MSG_UPDATE_POSITION_WEAPON, MSG_UPDATE_SHOT, MSG_UPDATE_TRANSPORT, MSG_UPDATE_WEAPON,
    MSG_VOICE_LEVEL, MSG_VOICE_ON, MSG_VON_DPID, MSG_VON_MUTE, MissionHeaderMsg, MissionParamsMsg,
    OVERSIZE_RELIABLE_PROMOTE_BYTES, PasBroadcasterStateMsg, PasReceiverStateMsg,
    PlayerIdsListMsg, RELIABLE_COALESCE_MTU_BYTES, ReplicationMessage, SJ_ACTION_ACK_ACCEPT,
    SJ_INVENTORY, SJ_INVENTORY_FAILURE, SJ_INVENTORY_REPAIR, SJ_STAMINA, SYNC_EVENT_ENTITY_KILL,
    ScriptRpcMsg, ServerTimeMsg, SyncJunctureMsg, TransmitterStateMsg,
    UNRELIABLE_COALESCE_MTU_BYTES, UpdateBuildingMsg, UpdateDayZCreatureAIIncrementalMsg,
    UpdateDayZCreatureIncrementalMsg, UpdateDayZCreatureMsg, UpdateEntityAiMsg,
    UpdateInventoryItemMsg, UpdatePersonMsg, UpdatePositionPawnIncrementalMsg,
    UpdatePositionTransportIncrementalMsg, UpdatePositionWeaponMsg, UpdateShotMsg,
    UpdateTransportMsg, UpdateVehicleMsg, UpdateWeaponMsg,
    VOICE_LEVEL_NORMAL, VOICE_LEVEL_WHISPER, VOICE_LEVEL_YELL, VON_INPUT_RANGE_DEFAULTS,
    VoiceLevelMsg, VoiceOnMsg, VonDpidMsg, VonMuteMsg, WeatherInitMsg, WeatherPropertyInitMsg,
    WeatherPropertyMsg, WeatherStormMsg, WeatherUpdateMsg, WeatherWindMsg,
    coalesce_framed_packets_into_mtu_batches, coalesce_framed_packets_into_mtu_batches_into,
    coalesce_messages_into_mtu_batches,
    decode_door_states, decode_door_states_2bit, decode_message_packet, encode_door_states,
    encode_door_states_2bit, encode_message_packet, encode_message_packet_into,
    is_firearm_weapon_class, is_magazine_item_class, is_radio_item_class,
    is_transmitter_item_class, item_update_msg_id, merge_addon_lists, merge_mission_addons,
};
pub use terrain::{
    GridCoord, SurfaceNormal, SurfaceSample, TerrainError, TerrainHeightfield, WorldBounds,
};
pub use wire_codec::moves::{MoveBatch, MoveRecords, PlayerMove, TransportMove};
pub use wire_codec::{
    ANIMAL_INITIAL_STATE_BYTES, ANIMAL_UPDATE_STATE_BYTES, AnimalAnimCommand, AnimalUpdateState,
    BARREL_HOLES_NET_SYNC_VAR_COUNT, BARREL_NET_SYNC_VAR_COUNT,
    BOAT_SCRIPT_NET_SYNC_VAR_COUNT, CAR_SCRIPT_NET_SYNC_VAR_COUNT, CHEMLIGHT_NET_SYNC_VAR_COUNT,
    CreateLocation, CreatureAgrKind, ENERGY_ITEM_NO_QTY_NET_SYNC_VAR_COUNT,
    HEATPACK_NET_SYNC_VAR_COUNT, INFECTED_INITIAL_STATE_BYTES, INFECTED_UPDATE_STATE_BYTES,
    InfectedAnimCommand, InfectedUpdateState, PLAYER_UPDATE_STATE_BYTES, ParamsReader,
    ParamsWriter, QStreamReader, QStreamWriter, ROADFLARE_NET_SYNC_VAR_COUNT,
    ZOMBIE_MIND_STATE_ALERTED, ZOMBIE_MIND_STATE_CALM, ZOMBIE_MIND_STATE_CHASE,
    ZOMBIE_MIND_STATE_DEAD, ZOMBIE_MIND_STATE_DISTURBED, ZOMBIE_MIND_STATE_FIGHT,
    ZOMBIE_NET_SYNC_VAR_COUNT, decode_animal_update_state,
    decode_animal_update_state_with_transform, decode_create_location,
    decode_creature_initial_state, decode_creature_update_state,
    decode_dayz_player_initial_state, decode_dayz_player_update_state,
    decode_ground_create_location, decode_infected_update_state, decode_latest_move_pos,
    decode_latest_move_pose, decode_player_input_for_remotes, decode_zombie_script_sync,
    decode_zombie_script_sync_with_speed,
    encode_animal_update_state, encode_animal_update_state_with_transform,
    encode_attachment_create_location, encode_barrel_holes_script_sync,
    encode_barrel_script_sync, encode_boat_script_sync, encode_car_script_sync,
    encode_cargo_create_location, encode_chemlight_script_sync, encode_create_location,
    encode_creature_initial_state, encode_creature_update_state,
    encode_dayz_player_initial_state, encode_dayz_player_update_state,
    encode_energy_manager_script_sync, encode_ground_create_location, encode_hands_create_location,
    encode_heatpack_script_sync, encode_infected_update_state, encode_latest_move_pos,
    encode_latest_move_pose, encode_player_input_for_remotes, encode_proxy_cargo_create_location,
    encode_retail_dayz_player_latest_move, encode_retail_latest_move_pose,
    encode_roadflare_script_sync, encode_zombie_script_sync, encode_zombie_script_sync_with_speed,
    hash37_lower, quat_from_matrix3,
    quat_from_yaw, write_network_id_array,
};
pub use wrp_doors::{
    StaticBuildingCollider, StaticBuildingColliderIndex, StaticBuildingDoorIndex,
    StaticBuildingInstance, StaticBuildingModel, load_item_rotation_flags, parse_odol_model_bbox,
};
pub use world_runtime::{
    ClientOutboundBatch, DEFAULT_PARALLEL_AUTO_FORCE_REFRESH_CLIENTS,
    DEFAULT_PARALLEL_AUTO_INITIAL_BURST_CLIENTS, DEFAULT_PARALLEL_AUTO_TRACKED_THRESHOLD,
    DEFAULT_PARALLEL_REPLICATION_CUTOFF, PlayerSpawnRequest, ReplicationCapacityStats,
    ReplicationTickProfile, ReplicationWorkerProfile, SpawnedPlayerResult, WorldReplicationRuntime,
    WorldRuntimeError, is_boat_vehicle_class, is_car_vehicle_class,
};
pub use wrp_loader::{
    LoadedWrp, MAX_WRP_PREFIX_BYTES, WorldMapSpec, WrpHeaderInfo, WrpLoadError,
    load_chernarus_from_server_root, load_world_from_roots, load_wrp_from_bytes,
    load_wrp_from_file, load_wrp_from_pbo, parse_wrp_header,
};

use std::sync::atomic::{AtomicU64, Ordering};

const MAX_RECORDS: usize = 1024;
const MAX_CLOCK: i64 = 16_777_216;
const MAX_ATTEMPTS: usize = 5;
static NEXT_OWNER: AtomicU64 = AtomicU64::new(1);

/// Process-local identity scoped to one store and one slot occupation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct RecordId {
    owner: u64,
    slot: usize,
    generation: u64,
}

/// Every error leaves the requested operation's state unchanged.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Error {
    InvalidCapacity,
    AllocationFailed,
    OwnerExhausted,
    CapacityFull,
    GenerationExhausted,
    InvalidSeed,
    InvalidHandle,
    DuplicateHandle,
    RosterTooLarge,
    InputCount,
    ClockOutOfRange,
    ClockRegressed,
    UnsupportedGuard,
}

#[derive(Debug)]
struct Slot {
    generation: u64,
    last_tick: Option<f32>,
    next_free: Option<usize>,
}

/// Explicit caller-supplied roster entry, not a native cast or pointer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RosterEntry {
    Record(RecordId),
    Uncastable,
}

/// Clock and guard facts for a selected castable record, in selection order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TickInput {
    pub clock: i64,
    pub selected: bool,
    pub alive: bool,
}

/// A source-profile step. Values are exact Rust f32 bits.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StepKind {
    Uncastable,
    EarlyReturn {
        record: RecordId,
        previous_bits: u32,
        current_bits: u32,
        delta_bits: u32,
    },
}

/// Ordered roster position and its modeled result.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Step {
    pub roster_index: usize,
    pub kind: StepKind,
}

/// Completed controlled call; no original engine or callback operation ran.
#[derive(Debug, PartialEq, Eq)]
pub struct TickReport {
    pub steps: Vec<Step>,
    pub final_cursor: u32,
    pub original_operations_run: bool,
}

/// Single-owner bounded record store. Mutations require exclusive access.
#[derive(Debug)]
pub struct PlayerTicks {
    owner: u64,
    cursor: u32,
    slots: Vec<Slot>,
    free: Option<usize>,
}

fn valid_seed(value: f32) -> bool {
    value == -1.0
        || (value.is_finite() && (0.0..=MAX_CLOCK as f32).contains(&value) && value.fract() == 0.0)
}

impl PlayerTicks {
    /// Preallocate 1..=1024 records and explicitly seed the cursor.
    pub fn new(capacity: usize, cursor: u32) -> Result<Self, Error> {
        if !(1..=MAX_RECORDS).contains(&capacity) {
            return Err(Error::InvalidCapacity);
        }
        let mut slots = Vec::new();
        slots
            .try_reserve_exact(capacity)
            .map_err(|_| Error::AllocationFailed)?;
        let owner = NEXT_OWNER
            .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |v| v.checked_add(1))
            .map_err(|_| Error::OwnerExhausted)?;
        for index in 0..capacity {
            slots.push(Slot {
                generation: 1,
                last_tick: None,
                next_free: (index + 1 < capacity).then_some(index + 1),
            });
        }
        Ok(Self {
            owner,
            cursor,
            slots,
            free: Some(0),
        })
    }

    /// Insert an explicitly seeded record without growing the store.
    pub fn insert(&mut self, last_tick: f32) -> Result<RecordId, Error> {
        if !valid_seed(last_tick) {
            return Err(Error::InvalidSeed);
        }
        let index = self.free.ok_or(Error::CapacityFull)?;
        let slot = &mut self.slots[index];
        self.free = slot.next_free.take();
        slot.last_tick = Some(last_tick);
        Ok(RecordId {
            owner: self.owner,
            slot: index,
            generation: slot.generation,
        })
    }

    fn index(&self, id: RecordId) -> Result<usize, Error> {
        if id.owner != self.owner {
            return Err(Error::InvalidHandle);
        }
        let slot = self.slots.get(id.slot).ok_or(Error::InvalidHandle)?;
        if slot.generation != id.generation || slot.last_tick.is_none() {
            return Err(Error::InvalidHandle);
        }
        Ok(id.slot)
    }

    /// Inspect an owned live record; stale and foreign handles reject.
    pub fn last_tick(&self, id: RecordId) -> Result<f32, Error> {
        self.slots[self.index(id)?]
            .last_tick
            .ok_or(Error::InvalidHandle)
    }

    /// Remove a record. Generation exhaustion rejects without changing it.
    pub fn remove(&mut self, id: RecordId) -> Result<f32, Error> {
        let index = self.index(id)?;
        let slot = &mut self.slots[index];
        let next = slot
            .generation
            .checked_add(1)
            .ok_or(Error::GenerationExhausted)?;
        let value = slot.last_tick.take().ok_or(Error::InvalidHandle)?;
        slot.generation = next;
        slot.next_free = self.free;
        self.free = Some(index);
        Ok(value)
    }

    /// Current controlled cursor.
    pub fn cursor(&self) -> u32 {
        self.cursor
    }

    /// Run one controlled call; all checks and report allocation precede mutation.
    pub fn tick(
        &mut self,
        roster: &[RosterEntry],
        inputs: &[TickInput],
    ) -> Result<TickReport, Error> {
        if roster.len() > MAX_RECORDS {
            return Err(Error::RosterTooLarge);
        }
        let mut seen = [false; MAX_RECORDS];
        for entry in roster {
            if let RosterEntry::Record(id) = *entry {
                let index = self.index(id)?;
                if seen[index] {
                    return Err(Error::DuplicateHandle);
                }
                seen[index] = true;
            }
        }
        let count = roster.len();
        let attempts = count.min(MAX_ATTEMPTS);
        let mut staged = [None; MAX_ATTEMPTS];
        let mut cursor = self.cursor;
        let mut input_index = 0;
        for place in staged.iter_mut().take(attempts) {
            if cursor as usize >= count {
                cursor = 0;
            }
            let selected_index = cursor as usize;
            let kind = match roster[selected_index] {
                RosterEntry::Uncastable => StepKind::Uncastable,
                RosterEntry::Record(id) => {
                    let input = inputs.get(input_index).ok_or(Error::InputCount)?;
                    input_index += 1;
                    if !(0..=MAX_CLOCK).contains(&input.clock) {
                        return Err(Error::ClockOutOfRange);
                    }
                    if input.selected && input.alive {
                        return Err(Error::UnsupportedGuard);
                    }
                    let previous = self.last_tick(id)?;
                    let current = input.clock as f32;
                    if previous >= 0.0 && current < previous {
                        return Err(Error::ClockRegressed);
                    }
                    let mut delta = (current - previous) * 0.001_f32;
                    if previous < 0.0 {
                        delta = 0.0;
                    }
                    StepKind::EarlyReturn {
                        record: id,
                        previous_bits: previous.to_bits(),
                        current_bits: current.to_bits(),
                        delta_bits: delta.to_bits(),
                    }
                }
            };
            *place = Some(Step {
                roster_index: selected_index,
                kind,
            });
            cursor += 1; // After wrapping, cursor is at most roster.len() <= 1024.
        }
        if input_index != inputs.len() {
            return Err(Error::InputCount);
        }
        let mut steps = Vec::new();
        steps
            .try_reserve_exact(attempts)
            .map_err(|_| Error::AllocationFailed)?;
        for step in staged.into_iter().take(attempts).flatten() {
            steps.push(step);
        }
        for step in &steps {
            // Apply the selected index (including wrap), record write, then
            // increment. No callbacks or fallible operations occur here.
            self.cursor = step.roster_index as u32;
            if let StepKind::EarlyReturn {
                record,
                current_bits,
                ..
            } = step.kind
            {
                self.slots[record.slot].last_tick = Some(f32::from_bits(current_bits));
            }
            self.cursor += 1;
        }
        debug_assert_eq!(self.cursor, cursor);
        self.cursor = cursor;
        Ok(TickReport {
            steps,
            final_cursor: cursor,
            original_operations_run: false,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exhausted_generation_rejects_removal_without_resurrection() {
        let mut store = PlayerTicks::new(1, 0).unwrap();
        let original = store.insert(9.0).unwrap();
        store.slots[original.slot].generation = u64::MAX;
        let final_handle = RecordId {
            generation: u64::MAX,
            ..original
        };
        assert_eq!(store.last_tick(original), Err(Error::InvalidHandle));
        assert_eq!(store.remove(final_handle), Err(Error::GenerationExhausted));
        assert_eq!(store.last_tick(final_handle), Ok(9.0));
        assert_eq!(store.insert(1.0), Err(Error::CapacityFull));
    }
}
