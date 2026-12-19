//! Authoritative `.423` server-side gameplay RPC handlers:
//! - `InteractBuilding(100)`
//! - `InventoryCommand(122)`
//! - `ScriptRPC(101)`
//! - `RequestRespawn(131)`
//! - `LogoutRequest(132)` / `LogoutResponse(133)`

use crate::{
    anti_cheat::{
        AntiCheatPolicy, AntiCheatTelemetry, InventoryValidationError, InventoryValidator,
    },
    combat::{
        ArmorProfile, HitDamageRequest, PveKillOutcome, PvpHitOutcome, resolve_hit_against_player,
        resolve_pve_creature_hit,
    },
    fast_hash::FxHashMap,
    mission_server::{
        CharacterCreateRequest, CharacterRecord, DisconnectOutcome, DisconnectRequest, ItemSlot,
        KickReason, MissionError, MissionLifecycle, PlayerIdentity, PlayerLifecycleState,
        SpawnLoadout, VanillaChernarusMission, Vec3,
    },
    player_sim::{InventoryCommandOp, PlayerEntityState, PlayerSimError},
    players_db::{PlayersDbBackend, PlayersDbError},
};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    fmt,
};

pub const DEFAULT_INTERACT_RADIUS_M: f32 = 5.0;
pub const DEFAULT_DOOR_RELAY_RADIUS_M: f32 = 100.0;
pub const DEFAULT_BUBBLE_RADIUS_M: f32 = 20.0;
pub const DEFAULT_CHAT_DIRECT_RADIUS_M: f32 = 40.0;
pub const MAX_CHAT_MESSAGE_LEN: usize = 256;
pub const DEFAULT_MAX_SCRIPT_RPC_BYTES: usize = 4096;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GameplayRpcError {
    Mission(MissionError),
    Sim(PlayerSimError),
    Db(PlayersDbError),
    BuildingNotFound { building_net_id: u64 },
    DoorOutOfRange { building_net_id: u64, door_index: u32, door_count: u32 },
    DoorLocked { building_net_id: u64, door_index: u32 },
    OutOfRange { distance_m_bits: u32, max_m_bits: u32 },
    PlayerIncapacitated { uid: String },
    InvalidRadius,
    InvalidSpawnPosition,
    RpcPayloadTooLarge { rpc_type: i32, len: usize, max: usize },
    InvalidLogoutRequestType(i32),
    GroundItemNotFound { object_net_id: u64 },
    InvalidChatMessage(&'static str),
    InventoryValidation(InventoryValidationError),
}

impl fmt::Display for GameplayRpcError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Mission(e) => write!(f, "{e}"),
            Self::Sim(e) => write!(f, "{e}"),
            Self::Db(e) => write!(f, "{e}"),
            Self::BuildingNotFound { building_net_id } => {
                write!(f, "building NetId {building_net_id} not found")
            }
            Self::DoorOutOfRange {
                building_net_id,
                door_index,
                door_count,
            } => write!(
                f,
                "door {door_index} out of range for building {building_net_id} (count={door_count})"
            ),
            Self::DoorLocked {
                building_net_id,
                door_index,
            } => write!(
                f,
                "door {door_index} on building {building_net_id} is locked"
            ),
            Self::OutOfRange { .. } => write!(f, "player outside interaction radius"),
            Self::PlayerIncapacitated { uid } => {
                write!(f, "player `{uid}` is dead, unconscious, or restrained")
            }
            Self::InvalidRadius => write!(f, "radius must be finite and > 0"),
            Self::InvalidSpawnPosition => write!(f, "respawn position and yaw must be finite"),
            Self::RpcPayloadTooLarge { rpc_type, len, max } => {
                write!(f, "ScriptRPC({rpc_type}) payload {len} exceeds max {max}")
            }
            Self::InvalidLogoutRequestType(t) => {
                write!(f, "invalid LogoutRequest type {t} (expected 0 or 1)")
            }
            Self::GroundItemNotFound { object_net_id } => {
                write!(f, "ground item NetId {object_net_id} not found")
            }
            Self::InvalidChatMessage(reason) => {
                write!(f, "invalid chat message: {reason}")
            }
            Self::InventoryValidation(e) => write!(f, "{e}"),
        }
    }
}

impl std::error::Error for GameplayRpcError {}

impl From<MissionError> for GameplayRpcError {
    fn from(e: MissionError) -> Self {
        Self::Mission(e)
    }
}

impl From<PlayerSimError> for GameplayRpcError {
    fn from(e: PlayerSimError) -> Self {
        Self::Sim(e)
    }
}

impl From<PlayersDbError> for GameplayRpcError {
    fn from(e: PlayersDbError) -> Self {
        Self::Db(e)
    }
}

impl From<InventoryValidationError> for GameplayRpcError {
    fn from(e: InventoryValidationError) -> Self {
        Self::InventoryValidation(e)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum DoorState {
    Closed,
    Open,
}

impl DoorState {
    pub fn toggled(self) -> Self {
        match self {
            Self::Closed => Self::Open,
            Self::Open => Self::Closed,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BuildingState {
    pub building_net_id: u64,
    pub position: Vec3,
    pub door_count: u32,
    pub locked_doors: BTreeSet<u32>,
    pub door_states: BTreeMap<u32, DoorState>,
}

impl BuildingState {
    pub fn new(building_net_id: u64, position: Vec3, door_count: u32) -> Self {
        Self {
            building_net_id,
            position,
            door_count,
            locked_doors: BTreeSet::new(),
            door_states: BTreeMap::new(),
        }
    }

    pub fn door_state(&self, door_index: u32) -> DoorState {
        self.door_states
            .get(&door_index)
            .copied()
            .unwrap_or(DoorState::Closed)
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct InteractBuildingRequest {
    pub sender_uid: String,
    pub building_net_id: u64,
    pub door_index: u32,
    pub max_interact_radius_m: f32,
    pub relay_radius_m: f32,
}

impl InteractBuildingRequest {
    pub fn new(sender_uid: impl Into<String>, building_net_id: u64, door_index: u32) -> Self {
        Self {
            sender_uid: sender_uid.into(),
            building_net_id,
            door_index,
            max_interact_radius_m: DEFAULT_INTERACT_RADIUS_M,
            relay_radius_m: DEFAULT_DOOR_RELAY_RADIUS_M,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InteractBuildingOutcome {
    pub building_net_id: u64,
    pub door_index: u32,
    pub new_state: DoorState,
    pub relay_target_uids: Vec<String>,
    pub relay_target_network_ids: Vec<u64>,
}

/// Broadcast descriptor produced from `InteractBuilding(100)` for multi-client replication.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DoorBroadcastDescriptor {
    pub building_net_id: u64,
    pub door_index: u32,
    pub new_state: DoorState,
    pub target_uids: Vec<String>,
    pub target_network_ids: Vec<u64>,
}

impl InteractBuildingOutcome {
    pub fn to_broadcast_descriptor(&self) -> DoorBroadcastDescriptor {
        DoorBroadcastDescriptor {
            building_net_id: self.building_net_id,
            door_index: self.door_index,
            new_state: self.new_state,
            target_uids: self.relay_target_uids.clone(),
            target_network_ids: self.relay_target_network_ids.clone(),
        }
    }
}

/// Authoritative world ground item tracked for `InventoryCommand(122)` pickup/drop.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GroundItemEntry {
    pub object_net_id: u64,
    pub classname: String,
    pub position: Vec3,
    pub health01: f32,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum InventoryCommandAction {
    Pickup {
        slot: ItemSlot,
        classname: String,
        health01: f32,
        quickbar_slot: Option<u8>,
    },
    /// Authoritative ground-to-inventory pickup removing `ground_net_id` from world ground state.
    PickupFromGround {
        ground_net_id: u64,
        to_slot: ItemSlot,
        quickbar_slot: Option<u8>,
        max_pickup_radius_m: f32,
    },
    Drop {
        slot: ItemSlot,
        classname: String,
    },
    /// Authoritative inventory-to-ground drop spawning `new_ground_net_id` at `drop_position`.
    DropToGround {
        from_slot: ItemSlot,
        classname: String,
        new_ground_net_id: u64,
        drop_position: Vec3,
    },
    Equip {
        classname: String,
        from_slot: ItemSlot,
        to_slot: ItemSlot,
        quickbar_slot: Option<u8>,
    },
    Transfer {
        classname: String,
        from_slot: ItemSlot,
        to_slot: ItemSlot,
        quickbar_slot: Option<u8>,
    },
    Consume {
        slot: ItemSlot,
        classname: String,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct InventoryCommandRequest {
    pub sender_uid: String,
    pub object_net_id: u64,
    pub xuid: u64,
    pub xuid_flags: i32,
    pub signed_to_live: bool,
    pub bubble_radius_m: f32,
    pub action: InventoryCommandAction,
    pub raw_buff: Vec<u8>,
}

impl InventoryCommandRequest {
    pub fn new(
        sender_uid: impl Into<String>,
        object_net_id: u64,
        action: InventoryCommandAction,
    ) -> Self {
        Self {
            sender_uid: sender_uid.into(),
            object_net_id,
            xuid: 0,
            xuid_flags: 0,
            signed_to_live: true,
            bubble_radius_m: DEFAULT_BUBBLE_RADIUS_M,
            action,
            raw_buff: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InventoryCommandOutcome {
    pub object_net_id: u64,
    pub sender_uid: String,
    pub relay_target_uids: Vec<String>,
    pub relay_target_network_ids: Vec<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScriptRpcSpec {
    pub name: String,
    pub max_payload_bytes: usize,
}

const SCRIPT_RPC_FAST_SLOTS: usize = 64;

/// Allowlisted `ScriptRPC(101)` dispatch table (`rpcType` -> metadata & payload bound).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScriptRpcAllowlist {
    fast: [Option<ScriptRpcSpec>; SCRIPT_RPC_FAST_SLOTS],
    overflow: FxHashMap<i32, ScriptRpcSpec>,
}

impl Default for ScriptRpcAllowlist {
    fn default() -> Self {
        Self::empty()
    }
}

impl ScriptRpcAllowlist {
    pub fn empty() -> Self {
        Self {
            fast: std::array::from_fn(|_| None),
            overflow: FxHashMap::default(),
        }
    }

    /// Standard non-destructive vanilla DayZ `ERPCs` subset.
    pub fn vanilla_defaults() -> Self {
        let mut list = Self::empty();
        // Representative vanilla gameplay/UI sync RPC IDs (extendable by mission config)
        list.allow(0, "ERPC_SYNC_ITEM_VAR", 512);
        list.allow(1, "ERPC_SYNC_STAT", 1024);
        list.allow(2, "ERPC_WRITE_NOTE", 1024);
        list.allow(3, "ERPC_WRITE_NOTE_CLIENT", 1024);
        list.allow(10, "ERPC_ITEM_REPAIR", 1024);
        list.allow(108, "ERPC_CODE_LOCK_REQUEST", 256);
        list.allow(110, "ERPC_CODE_LOCK_UI_ACTION", 128);
        // 101 is the ScriptRPC envelope ID. ERPC 101 is a developer command.
        list
    }

    pub fn allow(&mut self, rpc_type: i32, name: impl Into<String>, max_payload_bytes: usize) {
        let spec = ScriptRpcSpec {
            name: name.into(),
            max_payload_bytes,
        };
        if (0..SCRIPT_RPC_FAST_SLOTS as i32).contains(&rpc_type) {
            self.fast[rpc_type as usize] = Some(spec);
        } else {
            self.overflow.insert(rpc_type, spec);
        }
    }

    pub fn disallow(&mut self, rpc_type: i32) -> bool {
        if (0..SCRIPT_RPC_FAST_SLOTS as i32).contains(&rpc_type) {
            self.fast[rpc_type as usize].take().is_some()
        } else {
            self.overflow.remove(&rpc_type).is_some()
        }
    }

    #[inline]
    pub fn get(&self, rpc_type: i32) -> Option<&ScriptRpcSpec> {
        if (0..SCRIPT_RPC_FAST_SLOTS as i32).contains(&rpc_type) {
            self.fast[rpc_type as usize].as_ref()
        } else {
            self.overflow.get(&rpc_type)
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScriptRpcRequest {
    pub sender_uid: String,
    pub rpc_type: i32,
    pub rpc_target: u64,
    pub rpc_params: Vec<u8>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum ScriptRpcOutcome {
    Dispatched {
        rpc_type: i32,
        handler_name: String,
        rpc_target: u64,
        payload_len: usize,
    },
    DroppedUnknown {
        rpc_type: i32,
        reason: &'static str,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RespawnRequest {
    pub identity: PlayerIdentity,
    pub spawn_position: Vec3,
    pub spawn_yaw: f32,
    pub cooldown_secs: f32,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RespawnOutcome {
    pub uid: String,
    pub old_entity_id: u64,
    pub killed_db_id: Option<i64>,
    pub new_record: CharacterRecord,
    pub new_loadout: SpawnLoadout,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum LogoutRequestType {
    /// `type == 0`: cancel pending logout unless already disconnected.
    Cancel = 0,
    /// `type == 1`: initiate/acknowledge logout countdown timer (15s default).
    Initiate = 1,
}

impl LogoutRequestType {
    pub fn from_i32(value: i32) -> Result<Self, GameplayRpcError> {
        match value {
            0 => Ok(Self::Cancel),
            1 => Ok(Self::Initiate),
            other => Err(GameplayRpcError::InvalidLogoutRequestType(other)),
        }
    }
}

/// Wire-ready `LogoutResponse(133)` state payload.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct LogoutResponsePayload {
    /// `1` = countdown running, `0` = logout completed immediately, `-1` = cancelled.
    pub status: i32,
    pub remaining_secs: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum LogoutRpcOutcome {
    CountdownStarted {
        uid: String,
        remaining_secs: u32,
        response: LogoutResponsePayload,
    },
    Completed {
        uid: String,
        killed_on_disconnect: bool,
        saved_to_hive: bool,
        response: LogoutResponsePayload,
    },
    Cancelled {
        uid: String,
        was_pending: bool,
        response: LogoutResponsePayload,
    },
    CancelIgnoredDisconnected {
        uid: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LogoutFlushResult {
    pub uid: String,
    pub db_id: i64,
    pub killed_on_disconnect: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ChatChannel {
    Direct = 0,
    Global = 4,
    Vehicle = 5,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ChatBroadcastRequest {
    pub sender_uid: String,
    pub channel: ChatChannel,
    pub quality: f32,
    pub text: String,
    pub direct_radius_m: f32,
}

impl ChatBroadcastRequest {
    pub fn global(sender_uid: impl Into<String>, text: impl Into<String>) -> Self {
        Self {
            sender_uid: sender_uid.into(),
            channel: ChatChannel::Global,
            quality: 1.0,
            text: text.into(),
            direct_radius_m: DEFAULT_CHAT_DIRECT_RADIUS_M,
        }
    }

    pub fn direct(sender_uid: impl Into<String>, text: impl Into<String>) -> Self {
        Self {
            sender_uid: sender_uid.into(),
            channel: ChatChannel::Direct,
            quality: 1.0,
            text: text.into(),
            direct_radius_m: DEFAULT_CHAT_DIRECT_RADIUS_M,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ChatBroadcastOutcome {
    pub sender_uid: String,
    pub sender_name: String,
    pub channel: ChatChannel,
    pub quality: f32,
    pub text: String,
    pub target_uids: Vec<String>,
    pub target_network_ids: Vec<u64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct GameplayRpcTelemetry {
    pub interact_building_count: u64,
    pub interact_building_rejected: u64,
    pub inventory_command_count: u64,
    pub inventory_command_rejected: u64,
    pub script_rpc_dispatched: u64,
    pub script_rpc_dropped_unknown: u64,
    pub respawn_count: u64,
    pub logout_started_count: u64,
    pub logout_cancelled_count: u64,
    pub logout_ignored_cancel_count: u64,
    pub logout_flushed_to_db_count: u64,
    pub chat_broadcast_count: u64,
    pub chat_rejected_count: u64,
    pub pve_hits_count: u64,
    pub pve_kills_count: u64,
    pub pvp_hits_count: u64,
    pub pvp_kills_count: u64,
}

/// Authoritative server gameplay RPC router & state holder.
#[derive(Debug, Clone, Default)]
pub struct GameplayRpcHandler {
    buildings: FxHashMap<u64, BuildingState>,
    ground_items: FxHashMap<u64, GroundItemEntry>,
    script_rpc_allowlist: ScriptRpcAllowlist,
    inventory_validator: InventoryValidator,
    telemetry: GameplayRpcTelemetry,
}

impl GameplayRpcHandler {
    pub fn new() -> Self {
        Self {
            buildings: FxHashMap::default(),
            ground_items: FxHashMap::default(),
            script_rpc_allowlist: ScriptRpcAllowlist::vanilla_defaults(),
            inventory_validator: InventoryValidator::new(AntiCheatPolicy::default()),
            telemetry: GameplayRpcTelemetry::default(),
        }
    }

    pub fn with_allowlist(script_rpc_allowlist: ScriptRpcAllowlist) -> Self {
        Self {
            buildings: FxHashMap::default(),
            ground_items: FxHashMap::default(),
            script_rpc_allowlist,
            inventory_validator: InventoryValidator::new(AntiCheatPolicy::default()),
            telemetry: GameplayRpcTelemetry::default(),
        }
    }

    pub fn with_anti_cheat_policy(policy: AntiCheatPolicy) -> Self {
        Self {
            buildings: FxHashMap::default(),
            ground_items: FxHashMap::default(),
            script_rpc_allowlist: ScriptRpcAllowlist::vanilla_defaults(),
            inventory_validator: InventoryValidator::new(policy),
            telemetry: GameplayRpcTelemetry::default(),
        }
    }

    pub fn inventory_validator(&self) -> &InventoryValidator {
        &self.inventory_validator
    }

    pub fn inventory_validator_mut(&mut self) -> &mut InventoryValidator {
        &mut self.inventory_validator
    }

    pub fn anti_cheat_telemetry(&self) -> AntiCheatTelemetry {
        self.inventory_validator.telemetry()
    }

    pub fn register_ground_item(&mut self, item: GroundItemEntry) {
        self.ground_items.insert(item.object_net_id, item);
    }

    pub fn unregister_ground_item(&mut self, object_net_id: u64) {
        self.ground_items.remove(&object_net_id);
    }

    pub fn ground_item(&self, object_net_id: u64) -> Option<&GroundItemEntry> {
        self.ground_items.get(&object_net_id)
    }

    pub fn ground_items_len(&self) -> usize {
        self.ground_items.len()
    }

    pub fn register_building(&mut self, building: BuildingState) {
        self.buildings.insert(building.building_net_id, building);
    }

    pub fn building(&self, building_net_id: u64) -> Option<&BuildingState> {
        self.buildings.get(&building_net_id)
    }

    pub fn allowlist_mut(&mut self) -> &mut ScriptRpcAllowlist {
        &mut self.script_rpc_allowlist
    }

    pub fn telemetry(&self) -> GameplayRpcTelemetry {
        self.telemetry
    }

    /// `InteractBuilding(100)`: validates proximity/lock/bounds, toggles door state,
    /// and selects `Ready` clients within `relay_radius_m`.
    pub fn handle_interact_building(
        &mut self,
        mission: &VanillaChernarusMission,
        request: InteractBuildingRequest,
    ) -> Result<InteractBuildingOutcome, GameplayRpcError> {
        if !request.max_interact_radius_m.is_finite()
            || request.max_interact_radius_m <= 0.0
            || !request.relay_radius_m.is_finite()
            || request.relay_radius_m <= 0.0
        {
            self.telemetry.interact_building_rejected += 1;
            return Err(GameplayRpcError::InvalidRadius);
        }

        let Some(sender) = mission.player_sim(&request.sender_uid) else {
            self.telemetry.interact_building_rejected += 1;
            return Err(GameplayRpcError::Mission(MissionError::PlayerNotFound {
                uid: request.sender_uid,
            }));
        };
        if !sender.is_alive() || sender.is_unconscious || sender.is_restrained {
            self.telemetry.interact_building_rejected += 1;
            return Err(GameplayRpcError::PlayerIncapacitated {
                uid: request.sender_uid,
            });
        }
        let sender_pos = sender.position;

        let Some(building) = self.buildings.get_mut(&request.building_net_id) else {
            self.telemetry.interact_building_rejected += 1;
            return Err(GameplayRpcError::BuildingNotFound {
                building_net_id: request.building_net_id,
            });
        };
        if request.door_index >= building.door_count {
            self.telemetry.interact_building_rejected += 1;
            return Err(GameplayRpcError::DoorOutOfRange {
                building_net_id: request.building_net_id,
                door_index: request.door_index,
                door_count: building.door_count,
            });
        }
        if building.locked_doors.contains(&request.door_index) {
            self.telemetry.interact_building_rejected += 1;
            return Err(GameplayRpcError::DoorLocked {
                building_net_id: request.building_net_id,
                door_index: request.door_index,
            });
        }

        let dist_sq = distance_sq_3d(sender_pos, building.position);
        let max_r = request.max_interact_radius_m;
        if dist_sq > max_r * max_r {
            let dist = dist_sq.sqrt();
            self.telemetry.interact_building_rejected += 1;
            return Err(GameplayRpcError::OutOfRange {
                distance_m_bits: dist.to_bits(),
                max_m_bits: max_r.to_bits(),
            });
        }

        let next_state = building.door_state(request.door_index).toggled();
        building.door_states.insert(request.door_index, next_state);
        let building_pos = building.position;

        let relay_sq = request.relay_radius_m * request.relay_radius_m;
        let (relay_target_uids, relay_target_network_ids) =
            collect_ready_targets_within(mission, None, building_pos, relay_sq);

        self.telemetry.interact_building_count += 1;
        Ok(InteractBuildingOutcome {
            building_net_id: request.building_net_id,
            door_index: request.door_index,
            new_state: next_state,
            relay_target_uids,
            relay_target_network_ids,
        })
    }

    /// `InteractBuilding(100)` convenience wrapper emitting a deterministic [`DoorBroadcastDescriptor`].
    pub fn handle_interact_building_broadcast(
        &mut self,
        mission: &VanillaChernarusMission,
        request: InteractBuildingRequest,
    ) -> Result<DoorBroadcastDescriptor, GameplayRpcError> {
        let outcome = self.handle_interact_building(mission, request)?;
        Ok(outcome.to_broadcast_descriptor())
    }

    /// `InventoryCommand(122)`: validates reach (`<= 4.5m`), ownership/anti-dupe custody,
    /// capacity, and item policy against `VanillaChernarusMission`, mutates `PlayerEntityState`,
    /// and computes bubble relay targets.
    pub fn handle_inventory_command(
        &mut self,
        mission: &mut VanillaChernarusMission,
        request: InventoryCommandRequest,
    ) -> Result<InventoryCommandOutcome, GameplayRpcError> {
        if !request.bubble_radius_m.is_finite() || request.bubble_radius_m <= 0.0 {
            self.telemetry.inventory_command_rejected += 1;
            return Err(GameplayRpcError::InvalidRadius);
        }

        let Some(sender_entry) = mission.player_entry(&request.sender_uid) else {
            self.telemetry.inventory_command_rejected += 1;
            return Err(GameplayRpcError::Mission(MissionError::PlayerNotFound {
                uid: request.sender_uid,
            }));
        };
        let sender_pos = sender_entry.record.position;
        let sender_pos_arr = [sender_pos.x, sender_pos.y, sender_pos.z];
        let current_inv_len = sender_entry.sim.inventory.len();
        let sender_uid_str = request.sender_uid.as_str();

        let mut picked_ground_entry: Option<GroundItemEntry> = None;
        let mut drop_ground_entry: Option<GroundItemEntry> = None;
        let mut acquired_take_id: Option<u64> = None;
        let mut claim_owner_id: Option<u64> = None;

        let op = match request.action {
            InventoryCommandAction::Pickup {
                slot,
                classname,
                health01,
                quickbar_slot,
            } => {
                if let Err(e) = self
                    .inventory_validator
                    .check_ownership_or_unclaimed(request.object_net_id, sender_uid_str)
                {
                    self.telemetry.inventory_command_rejected += 1;
                    return Err(GameplayRpcError::InventoryValidation(e));
                }
                if let Err(e) =
                    self.inventory_validator
                        .validate_stack_and_capacity(current_inv_len, 1, true)
                {
                    self.telemetry.inventory_command_rejected += 1;
                    return Err(GameplayRpcError::InventoryValidation(e));
                }
                if request.object_net_id != 0 {
                    claim_owner_id = Some(request.object_net_id);
                }
                InventoryCommandOp::AddItem {
                    slot,
                    classname,
                    health01,
                    quickbar_slot,
                }
            }
            InventoryCommandAction::PickupFromGround {
                ground_net_id,
                to_slot,
                quickbar_slot,
                max_pickup_radius_m,
            } => {
                if !max_pickup_radius_m.is_finite() || max_pickup_radius_m <= 0.0 {
                    self.telemetry.inventory_command_rejected += 1;
                    return Err(GameplayRpcError::InvalidRadius);
                }
                let Some(entry) = self.ground_items.get(&ground_net_id) else {
                    self.telemetry.inventory_command_rejected += 1;
                    return Err(GameplayRpcError::GroundItemNotFound {
                        object_net_id: ground_net_id,
                    });
                };
                if let Err(e) = self.inventory_validator.try_acquire_take(
                    ground_net_id,
                    sender_uid_str,
                    sender_pos_arr,
                    [entry.position.x, entry.position.y, entry.position.z],
                    None,
                    Some(max_pickup_radius_m),
                ) {
                    self.telemetry.inventory_command_rejected += 1;
                    return Err(GameplayRpcError::InventoryValidation(e));
                }
                if let Err(e) =
                    self.inventory_validator
                        .validate_stack_and_capacity(current_inv_len, 1, true)
                {
                    self.inventory_validator.release_in_flight(ground_net_id);
                    self.telemetry.inventory_command_rejected += 1;
                    return Err(GameplayRpcError::InventoryValidation(e));
                }
                acquired_take_id = Some(ground_net_id);
                let removed = self
                    .ground_items
                    .remove(&ground_net_id)
                    .expect("ground item verified present");
                let classname = removed.classname.clone();
                let health01 = removed.health01;
                picked_ground_entry = Some(removed);
                InventoryCommandOp::AddItem {
                    slot: to_slot,
                    classname,
                    health01,
                    quickbar_slot,
                }
            }
            InventoryCommandAction::Drop { slot, classname } => {
                if let Err(e) = self
                    .inventory_validator
                    .check_ownership_or_unclaimed(request.object_net_id, sender_uid_str)
                {
                    self.telemetry.inventory_command_rejected += 1;
                    return Err(GameplayRpcError::InventoryValidation(e));
                }
                InventoryCommandOp::DropItem { slot, classname }
            }
            InventoryCommandAction::DropToGround {
                from_slot,
                classname,
                new_ground_net_id,
                drop_position,
            } => {
                if !drop_position.is_finite() {
                    self.telemetry.inventory_command_rejected += 1;
                    return Err(GameplayRpcError::InvalidSpawnPosition);
                }
                if let Err(e) = self.inventory_validator.check_reach(
                    sender_pos_arr,
                    [drop_position.x, drop_position.y, drop_position.z],
                    None,
                ) {
                    self.telemetry.inventory_command_rejected += 1;
                    return Err(GameplayRpcError::InventoryValidation(e));
                }
                if new_ground_net_id == 0 {
                    self.telemetry.inventory_command_rejected += 1;
                    return Err(GameplayRpcError::InventoryValidation(
                        InventoryValidationError::InvalidObjectId,
                    ));
                }
                if self.ground_items.contains_key(&new_ground_net_id) {
                    self.telemetry.inventory_command_rejected += 1;
                    return Err(GameplayRpcError::InventoryValidation(
                        InventoryValidationError::DoubleTakeConflict {
                            object_id: new_ground_net_id,
                        },
                    ));
                }
                if request.object_net_id != new_ground_net_id
                    && let Err(e) = self
                        .inventory_validator
                        .check_ownership_or_unclaimed(request.object_net_id, sender_uid_str)
                {
                    self.telemetry.inventory_command_rejected += 1;
                    return Err(GameplayRpcError::InventoryValidation(e));
                }
                let item_health = sender_entry
                    .sim
                    .inventory
                    .iter()
                    .find(|i| i.slot == from_slot && i.classname == classname)
                    .map_or(1.0, |i| i.health01);
                drop_ground_entry = Some(GroundItemEntry {
                    object_net_id: new_ground_net_id,
                    classname: classname.clone(),
                    position: drop_position,
                    health01: item_health,
                });
                InventoryCommandOp::DropItem {
                    slot: from_slot,
                    classname,
                }
            }
            InventoryCommandAction::Equip {
                classname,
                from_slot,
                to_slot,
                quickbar_slot,
            }
            | InventoryCommandAction::Transfer {
                classname,
                from_slot,
                to_slot,
                quickbar_slot,
            } => {
                if let Err(e) = self
                    .inventory_validator
                    .check_ownership_or_unclaimed(request.object_net_id, sender_uid_str)
                {
                    self.telemetry.inventory_command_rejected += 1;
                    return Err(GameplayRpcError::InventoryValidation(e));
                }
                InventoryCommandOp::MoveToSlot {
                    classname,
                    from_slot,
                    to_slot,
                    quickbar_slot,
                }
            }
            InventoryCommandAction::Consume { slot, classname } => {
                if let Err(e) = self
                    .inventory_validator
                    .check_ownership_or_unclaimed(request.object_net_id, sender_uid_str)
                {
                    self.telemetry.inventory_command_rejected += 1;
                    return Err(GameplayRpcError::InventoryValidation(e));
                }
                InventoryCommandOp::UseConsumable { slot, classname }
            }
        };

        if let Err(e) = mission.apply_inventory_command(sender_uid_str, op) {
            if let Some(take_id) = acquired_take_id {
                self.inventory_validator.release_in_flight(take_id);
            }
            if let Some(entry) = picked_ground_entry {
                // Rollback ground removal if player inventory validation/capacity failed.
                self.ground_items.insert(entry.object_net_id, entry);
            }
            self.telemetry.inventory_command_rejected += 1;
            return Err(GameplayRpcError::Sim(e));
        }

        if let Some(take_id) = acquired_take_id {
            self.inventory_validator
                .commit_custody(take_id, Some(sender_uid_str));
        } else if let Some(owner_id) = claim_owner_id {
            self.inventory_validator
                .commit_custody(owner_id, Some(sender_uid_str));
        }

        if let Some(dropped) = drop_ground_entry {
            self.inventory_validator
                .commit_custody(dropped.object_net_id, None);
            self.ground_items.insert(dropped.object_net_id, dropped);
        }

        // Relay guaranteed to every other Ready client inside NetworkBubble (`REPORT.md` §5.2).
        let bubble_sq = request.bubble_radius_m * request.bubble_radius_m;
        let (relay_target_uids, relay_target_network_ids) = collect_ready_targets_within(
            mission,
            Some(sender_uid_str),
            sender_pos,
            bubble_sq,
        );

        self.telemetry.inventory_command_count += 1;
        Ok(InventoryCommandOutcome {
            object_net_id: request.object_net_id,
            sender_uid: request.sender_uid,
            relay_target_uids,
            relay_target_network_ids,
        })
    }

    /// Authoritative `ChatMessage(12)` validation and multi-client broadcast target selection.
    pub fn handle_chat_message(
        &mut self,
        mission: &VanillaChernarusMission,
        request: ChatBroadcastRequest,
    ) -> Result<ChatBroadcastOutcome, GameplayRpcError> {
        let Some(sender) = mission.player(&request.sender_uid) else {
            self.telemetry.chat_rejected_count += 1;
            return Err(GameplayRpcError::Mission(MissionError::PlayerNotFound {
                uid: request.sender_uid,
            }));
        };
        if request.text.is_empty()
            || request.text.len() > MAX_CHAT_MESSAGE_LEN
            || request.text.bytes().any(|b| b.is_ascii_control())
        {
            self.telemetry.chat_rejected_count += 1;
            return Err(GameplayRpcError::InvalidChatMessage(
                "message must be 1..=256 non-control bytes",
            ));
        }
        if !request.quality.is_finite() || !(0.0..=1.0).contains(&request.quality) {
            self.telemetry.chat_rejected_count += 1;
            return Err(GameplayRpcError::InvalidChatMessage(
                "quality must be finite in [0.0, 1.0]",
            ));
        }

        let (target_uids, target_network_ids) = match request.channel {
            ChatChannel::Direct => {
                if !request.direct_radius_m.is_finite() || request.direct_radius_m <= 0.0 {
                    self.telemetry.chat_rejected_count += 1;
                    return Err(GameplayRpcError::InvalidRadius);
                }
                let r_sq = request.direct_radius_m * request.direct_radius_m;
                collect_ready_targets_within(mission, None, sender.position, r_sq)
            }
            ChatChannel::Global | ChatChannel::Vehicle => {
                collect_ready_targets_within(mission, None, sender.position, f32::INFINITY)
            }
        };

        self.telemetry.chat_broadcast_count += 1;
        Ok(ChatBroadcastOutcome {
            sender_uid: request.sender_uid,
            sender_name: sender.name.clone(),
            channel: request.channel,
            quality: request.quality,
            text: request.text,
            target_uids,
            target_network_ids,
        })
    }

    /// `ScriptRPC(101)`: checks allowlist + payload cap and safely drops unknown RPCs.
    pub fn handle_script_rpc(
        &mut self,
        mission: &VanillaChernarusMission,
        request: ScriptRpcRequest,
    ) -> Result<ScriptRpcOutcome, GameplayRpcError> {
        if mission.player(&request.sender_uid).is_none() {
            return Err(GameplayRpcError::Mission(MissionError::PlayerNotFound {
                uid: request.sender_uid,
            }));
        }

        let Some(spec) = self.script_rpc_allowlist.get(request.rpc_type) else {
            self.telemetry.script_rpc_dropped_unknown += 1;
            return Ok(ScriptRpcOutcome::DroppedUnknown {
                rpc_type: request.rpc_type,
                reason: "rpc_type not in allowlist",
            });
        };

        if request.rpc_params.len() > spec.max_payload_bytes {
            return Err(GameplayRpcError::RpcPayloadTooLarge {
                rpc_type: request.rpc_type,
                len: request.rpc_params.len(),
                max: spec.max_payload_bytes,
            });
        }

        self.telemetry.script_rpc_dispatched += 1;
        Ok(ScriptRpcOutcome::Dispatched {
            rpc_type: request.rpc_type,
            handler_name: spec.name.clone(),
            rpc_target: request.rpc_target,
            payload_len: request.rpc_params.len(),
        })
    }

    /// `RequestRespawn(131)`: marks incapacitated/dead character dead (and kills DB row if present),
    /// removes old character, and creates + equips a fresh survivor at `spawn_position`.
    pub fn handle_request_respawn(
        &mut self,
        mission: &mut VanillaChernarusMission,
        request: RespawnRequest,
        mut db: Option<&mut dyn PlayersDbBackend>,
    ) -> Result<RespawnOutcome, GameplayRpcError> {
        if !request.spawn_position.is_finite() || !request.spawn_yaw.is_finite() {
            return Err(GameplayRpcError::InvalidSpawnPosition);
        }

        let uid = request.identity.uid.clone();
        let old_record = mission
            .player(&uid)
            .ok_or_else(|| MissionError::PlayerNotFound { uid: uid.clone() })?
            .clone();
        if old_record.network_id != request.identity.network_id {
            return Err(GameplayRpcError::Mission(MissionError::IdentityMismatch {
                uid,
            }));
        }

        mission.request_player_respawn(&uid, request.cooldown_secs)?;

        let existing_db_id = mission.player_sim(&uid).and_then(|s| s.db_player_id);
        let killed_db_id = if let Some(ref mut backend) = db {
            let id = match existing_db_id {
                Some(id) => id,
                None => backend.lookup_or_create_by_uid(&uid)?.id(),
            };
            backend.kill_player(id)?;
            Some(id)
        } else {
            existing_db_id
        };

        // Remove dead character cleanly before spawning fresh character.
        mission.on_client_disconnected(DisconnectRequest {
            identity: request.identity.clone(),
            logout_time_secs: Some(0),
            auth_failed: false,
            kick_reason: KickReason::None,
        })?;

        let new_record = mission.create_character(CharacterCreateRequest::new(
            request.identity.clone(),
            request.spawn_position,
            request.spawn_yaw,
        ))?;
        let new_loadout = mission.starting_equip_setup(&uid, false)?;
        mission.on_client_ready(&request.identity)?;
        if let (Some(db_id), Some(sim)) = (killed_db_id, mission.player_sim_mut(&uid)) {
            sim.db_player_id = Some(db_id);
        }

        self.telemetry.respawn_count += 1;
        Ok(RespawnOutcome {
            uid,
            old_entity_id: old_record.entity_id,
            killed_db_id,
            new_record,
            new_loadout,
        })
    }

    /// Resolves an authoritative PvE hit against a creature and records kill telemetry.
    pub fn resolve_pve_hit(
        &mut self,
        creature_id: u64,
        health: &mut f32,
        max_health: f32,
        armor: &ArmorProfile,
        req: &HitDamageRequest,
    ) -> PveKillOutcome {
        let out = resolve_pve_creature_hit(creature_id, health, max_health, armor, req);
        self.telemetry.pve_hits_count += 1;
        if out.killed {
            self.telemetry.pve_kills_count += 1;
        }
        out
    }

    /// Resolves an authoritative PvP hit against a player in `mission`, updating `vitals` &
    /// `is_unconscious` and tracking hit/kill telemetry.
    pub fn resolve_pvp_hit(
        &mut self,
        mission: &mut VanillaChernarusMission,
        attacker_uid: Option<&str>,
        victim_uid: &str,
        victim_armor: &mut ArmorProfile,
        req: &HitDamageRequest,
    ) -> Result<PvpHitOutcome, GameplayRpcError> {
        let Some(sim) = mission.player_sim_mut(victim_uid) else {
            return Err(GameplayRpcError::Mission(MissionError::PlayerNotFound {
                uid: victim_uid.to_string(),
            }));
        };
        let normalized_victim_uid = sim.uid.clone();
        let damage = resolve_hit_against_player(&mut sim.vitals, victim_armor, req);
        sim.is_unconscious = damage.unconscious;
        let victim_alive = sim.vitals.is_alive();

        self.telemetry.pvp_hits_count += 1;
        if damage.killed {
            self.telemetry.pvp_kills_count += 1;
        }

        Ok(PvpHitOutcome {
            attacker_uid: attacker_uid.map(str::to_string),
            victim_uid: normalized_victim_uid,
            damage,
            victim_alive,
            victim_unconscious: damage.unconscious,
            killed: damage.killed,
        })
    }

    /// Executes `handle_request_respawn` (killing dead DB row + creating fresh survivor) and
    /// immediately saves the fresh respawned character state into `db`.
    pub fn respawn_and_persist(
        &mut self,
        mission: &mut VanillaChernarusMission,
        request: RespawnRequest,
        db: &mut dyn PlayersDbBackend,
        script_version: u32,
    ) -> Result<RespawnOutcome, GameplayRpcError> {
        let outcome = self.handle_request_respawn(mission, request, Some(db))?;
        mission.save_player_to_db(&outcome.uid, db, script_version)?;
        Ok(outcome)
    }

    /// `LogoutRequest(132)` -> `LogoutResponse(133)`:
    /// - `type == 0`: cancels pending logout unless already disconnected (`CancelIgnoredDisconnected`).
    /// - `type == 1`: starts 15s logout countdown (or disconnects & flushes immediately).
    #[allow(clippy::too_many_arguments)]
    pub fn handle_logout_request(
        &mut self,
        mission: &mut VanillaChernarusMission,
        identity: PlayerIdentity,
        request_type: i32,
        auth_failed: bool,
        kick_reason: KickReason,
        mut db: Option<&mut dyn PlayersDbBackend>,
        script_version: u32,
    ) -> Result<LogoutRpcOutcome, GameplayRpcError> {
        let req_type = LogoutRequestType::from_i32(request_type)?;
        match req_type {
            LogoutRequestType::Cancel => {
                if mission.player(&identity.uid).is_none() {
                    self.telemetry.logout_ignored_cancel_count += 1;
                    return Ok(LogoutRpcOutcome::CancelIgnoredDisconnected {
                        uid: identity.uid,
                    });
                }
                if let Some(rec) = mission.player(&identity.uid)
                    && rec.network_id != identity.network_id
                {
                    return Err(GameplayRpcError::Mission(MissionError::IdentityMismatch {
                        uid: identity.uid,
                    }));
                }
                let was_pending = mission.cancel_logout(&identity.uid)?;
                self.telemetry.logout_cancelled_count += 1;
                Ok(LogoutRpcOutcome::Cancelled {
                    uid: identity.uid,
                    was_pending,
                    response: LogoutResponsePayload {
                        status: -1,
                        remaining_secs: 0,
                    },
                })
            }
            LogoutRequestType::Initiate => {
                let req = DisconnectRequest {
                    identity: identity.clone(),
                    logout_time_secs: None,
                    auth_failed,
                    kick_reason,
                };
                let outcome = if let Some(ref mut backend) = db {
                    mission.disconnect_and_persist(req, *backend, script_version)?
                } else {
                    mission.on_client_disconnected(req)?
                };

                match outcome {
                    DisconnectOutcome::QueuedLogout {
                        uid,
                        logout_time_secs,
                    } => {
                        self.telemetry.logout_started_count += 1;
                        Ok(LogoutRpcOutcome::CountdownStarted {
                            uid,
                            remaining_secs: logout_time_secs,
                            response: LogoutResponsePayload {
                                status: 1,
                                remaining_secs: logout_time_secs,
                            },
                        })
                    }
                    DisconnectOutcome::ImmediateDisconnect {
                        uid,
                        killed_on_disconnect,
                        saved_to_hive,
                    } => {
                        if saved_to_hive && db.is_some() {
                            self.telemetry.logout_flushed_to_db_count += 1;
                        }
                        Ok(LogoutRpcOutcome::Completed {
                            uid,
                            killed_on_disconnect,
                            saved_to_hive,
                            response: LogoutResponsePayload {
                                status: 0,
                                remaining_secs: 0,
                            },
                        })
                    }
                }
            }
        }
    }

    /// Advances `mission.on_update(timeslice_secs)` and flushes any expired logout timers
    /// directly to `db`. Fast-skips when zero players are disconnecting.
    pub fn tick_logouts(
        &mut self,
        mission: &mut VanillaChernarusMission,
        timeslice_secs: f32,
        db: &mut dyn PlayersDbBackend,
        script_version: u32,
    ) -> Result<Vec<LogoutFlushResult>, GameplayRpcError> {
        if mission.disconnecting_count() == 0 {
            mission.on_update(timeslice_secs)?;
            return Ok(Vec::new());
        }

        // Pre-snapshot players whose countdown will expire on this tick without cloning all UIDs.
        let mut expiring: FxHashMap<String, (PlayerEntityState, bool)> = FxHashMap::default();
        for (uid, rec, sim) in mission.iter_player_sims() {
            if let PlayerLifecycleState::Disconnecting {
                remaining_secs,
                kick_reason,
            } = rec.state
                && remaining_secs - timeslice_secs <= 0.0
            {
                let killed = (rec.is_unconscious || rec.is_restrained)
                    && !matches!(
                        kick_reason,
                        KickReason::ServerExit
                            | KickReason::KickAllAdmin
                            | KickReason::KickAllServer
                            | KickReason::ServerShutdown
                    );
                expiring.insert(uid.to_string(), (sim.clone(), killed));
            }
        }

        let summary = mission.on_update(timeslice_secs)?;
        let mut flushed = Vec::with_capacity(summary.completed_logouts.len());

        for uid in summary.completed_logouts {
            if let Some((mut sim, killed_on_disconnect)) = expiring.remove(&uid) {
                let db_id = match sim.db_player_id {
                    Some(id) => id,
                    None => db.lookup_or_create_by_uid(&sim.uid)?.id(),
                };
                if killed_on_disconnect || !sim.is_alive() {
                    db.kill_player(db_id)?;
                } else {
                    sim.db_player_id = Some(db_id);
                    let blob = sim.to_blob_v2(script_version)?.to_bytes()?;
                    db.save_player(db_id, &blob)?;
                }
                self.telemetry.logout_flushed_to_db_count += 1;
                flushed.push(LogoutFlushResult {
                    uid,
                    db_id,
                    killed_on_disconnect,
                });
            }
        }

        Ok(flushed)
    }
}

/// Zero-allocation sorted `network_id` collector into caller-owned `out`.
pub fn collect_ready_network_ids_within_into(
    mission: &VanillaChernarusMission,
    exclude_uid: Option<&str>,
    origin: Vec3,
    radius_sq: f32,
    out: &mut Vec<u64>,
) {
    out.clear();
    for (uid, rec) in mission.iter_players() {
        if exclude_uid == Some(uid) {
            continue;
        }
        if rec.state == PlayerLifecycleState::Ready
            && (radius_sq.is_infinite() || distance_sq_3d(rec.position, origin) <= radius_sq)
        {
            out.push(rec.network_id);
        }
    }
    out.sort_unstable();
}

fn collect_ready_targets_within(
    mission: &VanillaChernarusMission,
    exclude_uid: Option<&str>,
    origin: Vec3,
    radius_sq: f32,
) -> (Vec<String>, Vec<u64>) {
    let mut matches: Vec<(&str, u64)> = Vec::new();
    for (uid, rec) in mission.iter_players() {
        if exclude_uid == Some(uid) {
            continue;
        }
        if rec.state == PlayerLifecycleState::Ready
            && (radius_sq.is_infinite() || distance_sq_3d(rec.position, origin) <= radius_sq)
        {
            matches.push((uid, rec.network_id));
        }
    }
    matches.sort_unstable_by(|a, b| a.0.cmp(b.0));
    let mut uids = Vec::with_capacity(matches.len());
    let mut net_ids = Vec::with_capacity(matches.len());
    for (uid, net_id) in matches {
        uids.push(uid.to_string());
        net_ids.push(net_id);
    }
    (uids, net_ids)
}

#[inline]
fn distance_sq_3d(a: Vec3, b: Vec3) -> f32 {
    let dx = a.x - b.x;
    let dy = a.y - b.y;
    let dz = a.z - b.z;
    dx * dx + dy * dy + dz * dz
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mission_server::WorldDate;

    #[test]
    fn rpc_inventory_validator_reach_custody_and_door_broadcast_toggle() {
        let mut mission = VanillaChernarusMission::default();
        mission
            .on_init(WorldDate::new(2026, 9, 20, 12, 0))
            .expect("init");

        let alice = PlayerIdentity::new("alice", 10, "Alice");
        let bob = PlayerIdentity::new("bob", 20, "Bob");
        mission
            .create_character(CharacterCreateRequest::new(
                alice.clone(),
                Vec3::new(1000.0, 10.0, 1000.0),
                0.0,
            ))
            .expect("alice spawn");
        mission.on_client_ready(&alice).expect("alice ready");

        mission
            .create_character(CharacterCreateRequest::new(
                bob.clone(),
                Vec3::new(1002.0, 10.0, 1000.0),
                0.0,
            ))
            .expect("bob spawn");
        mission.on_client_ready(&bob).expect("bob ready");

        let mut rpc = GameplayRpcHandler::new();
        rpc.register_building(BuildingState::new(700, Vec3::new(1001.0, 10.0, 1000.0), 2));
        rpc.register_ground_item(GroundItemEntry {
            object_net_id: 9001,
            classname: "Apple".to_string(),
            position: Vec3::new(1005.0, 10.0, 1000.0), // 5.0m from alice (>4.5m), 3.0m from bob
            health01: 1.0,
        });

        // >4.5m pickup denied even if caller requests 10.0m pickup radius
        assert!(matches!(
            rpc.handle_inventory_command(
                &mut mission,
                InventoryCommandRequest::new(
                    "alice",
                    9001,
                    InventoryCommandAction::PickupFromGround {
                        ground_net_id: 9001,
                        to_slot: ItemSlot::Food,
                        quickbar_slot: None,
                        max_pickup_radius_m: 10.0,
                    },
                ),
            ),
            Err(GameplayRpcError::InventoryValidation(
                InventoryValidationError::OutOfReach { .. }
            ))
        ));

        // Bob (3.0m away) picks up 9001 cleanly; custody transfers to bob
        rpc.handle_inventory_command(
            &mut mission,
            InventoryCommandRequest::new(
                "bob",
                9001,
                InventoryCommandAction::PickupFromGround {
                    ground_net_id: 9001,
                    to_slot: ItemSlot::Food,
                    quickbar_slot: None,
                    max_pickup_radius_m: 5.0,
                },
            ),
        )
        .expect("bob pickup");

        // Alice cannot manipulate/consume object 9001 owned by bob
        assert!(matches!(
            rpc.handle_inventory_command(
                &mut mission,
                InventoryCommandRequest::new(
                    "alice",
                    9001,
                    InventoryCommandAction::Consume {
                        slot: ItemSlot::Food,
                        classname: "Apple".to_string(),
                    },
                ),
            ),
            Err(GameplayRpcError::InventoryValidation(
                InventoryValidationError::NotOwner { object_id: 9001 }
            ))
        ));

        // Door broadcast toggle emits deterministic Closed -> Open -> Closed descriptors
        let d1 = rpc
            .handle_interact_building_broadcast(&mission, InteractBuildingRequest::new("alice", 700, 1))
            .expect("open door");
        assert_eq!(d1.new_state, DoorState::Open);
        assert_eq!(d1.target_uids, vec!["alice", "bob"]);
        assert_eq!(d1.target_network_ids, vec![10, 20]);

        let d2 = rpc
            .handle_interact_building_broadcast(&mission, InteractBuildingRequest::new("bob", 700, 1))
            .expect("close door");
        assert_eq!(d2.new_state, DoorState::Closed);
        assert!(rpc.anti_cheat_telemetry().inventory_denials >= 2);
    }

    #[test]
    fn pve_creature_kill_pvp_kill_and_respawn_players_bin_roundtrip() {
        use crate::{
            combat::{BallisticProfile, HitZone},
            player_sim::DbLoadPlayerResult,
            storage_file::FilePlayersDb,
        };
        use std::{
            fs,
            path::PathBuf,
            sync::atomic::{AtomicU64, Ordering},
        };

        static SEQ: AtomicU64 = AtomicU64::new(1);
        let dir = std::env::temp_dir().join(format!(
            "dayz_enforce_w11_combat_respawn_{}_{}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("mkdir");
        struct Cleanup(PathBuf);
        impl Drop for Cleanup {
            fn drop(&mut self) {
                let _ = fs::remove_dir_all(&self.0);
            }
        }
        let _cleanup = Cleanup(dir.clone());

        let mut db = FilePlayersDb::open(&dir).expect("open players.bin");
        let mut mission = VanillaChernarusMission::default();
        mission
            .on_init(WorldDate::new(2026, 9, 20, 12, 0))
            .expect("init");

        let hunter = PlayerIdentity::new("hunter_uid_1", 101, "Hunter");
        let prey = PlayerIdentity::new("prey_uid_2", 102, "Prey");
        let inland_pos = Vec3::new(6050.0, 12.0, 2100.0);
        let coastal_spawn = Vec3::new(12950.0, 6.0, 8120.0);

        mission
            .create_character(CharacterCreateRequest::new(hunter.clone(), inland_pos, 0.0))
            .expect("create hunter");
        mission.starting_equip_setup(&hunter.uid, false).expect("equip hunter");
        mission.on_client_ready(&hunter).expect("hunter ready");

        mission
            .create_character(CharacterCreateRequest::new(prey.clone(), inland_pos, 0.5))
            .expect("create prey");
        mission.starting_equip_setup(&prey.uid, false).expect("equip prey");
        mission.on_client_ready(&prey).expect("prey ready");

        let mut rpc = GameplayRpcHandler::new();

        // 1. PvE infected multi-hit -> lethal headshot kill + loot drop eligibility
        let mut zed_hp = 100.0;
        let torso_shot = HitDamageRequest::from_ballistic(
            Some(101),
            5001,
            HitZone::Torso,
            BallisticProfile::pistol_9mm(),
            15.0,
            11,
        );
        let pve_hit1 = rpc.resolve_pve_hit(5001, &mut zed_hp, 100.0, &ArmorProfile::none(), &torso_shot);
        assert!(!pve_hit1.killed);
        assert!(!pve_hit1.loot_drop_eligible);
        assert!(zed_hp > 0.0);

        let head_shot = HitDamageRequest::from_ballistic(
            Some(101),
            5001,
            HitZone::Head,
            BallisticProfile::rifle_556(),
            15.0,
            12,
        );
        let pve_kill = rpc.resolve_pve_hit(5001, &mut zed_hp, 100.0, &ArmorProfile::none(), &head_shot);
        assert!(pve_kill.killed);
        assert!(pve_kill.loot_drop_eligible);
        assert!(pve_kill.damage.is_destroyed);
        assert_eq!(pve_kill.damage.global_health_level, 4);

        // 2. PvP lethal headshot against prey -> RequestRespawn + players.bin disk roundtrip
        let mut prey_armor = ArmorProfile::none();
        let pvp_shot = HitDamageRequest::from_ballistic(
            Some(101),
            102,
            HitZone::Head,
            BallisticProfile::rifle_556(),
            20.0,
            77,
        );
        let pvp_out = rpc
            .resolve_pvp_hit(
                &mut mission,
                Some(&hunter.uid),
                &prey.uid,
                &mut prey_armor,
                &pvp_shot,
            )
            .expect("resolve pvp");
        assert!(pvp_out.killed);
        assert!(!pvp_out.victim_alive);
        assert_eq!(pvp_out.damage.global_health_level, 4);

        let respawn_out = rpc
            .respawn_and_persist(
                &mut mission,
                RespawnRequest {
                    identity: prey.clone(),
                    spawn_position: coastal_spawn,
                    spawn_yaw: 1.25,
                    cooldown_secs: 5.0,
                },
                &mut db,
                0x6A,
            )
            .expect("respawn_and_persist");
        assert_eq!(respawn_out.new_record.position, coastal_spawn);
        db.flush_if_dirty().expect("flush players.bin");

        let tel = rpc.telemetry();
        assert_eq!(tel.pve_hits_count, 2);
        assert_eq!(tel.pve_kills_count, 1);
        assert_eq!(tel.pvp_hits_count, 1);
        assert_eq!(tel.pvp_kills_count, 1);
        assert_eq!(tel.respawn_count, 1);

        // Reload from persisted players.bin and verify fresh alive vitals + coastal spawn pos
        let mut reopened_db = FilePlayersDb::open(&dir).expect("reopen players.bin");
        let mut mission_reload = VanillaChernarusMission::default();
        mission_reload
            .on_init(WorldDate::new(2026, 9, 20, 12, 0))
            .expect("init reload");
        let loaded = mission_reload
            .load_player_from_db(prey, &mut reopened_db)
            .expect("load respawned prey");
        let DbLoadPlayerResult::LoadedExisting {
            lookup_status,
            record,
            sim,
            ..
        } = loaded
        else {
            panic!("expected alive respawned player persisted in players.bin");
        };
        assert_eq!(lookup_status, 1);
        assert_eq!(record.position, coastal_spawn);
        assert!(sim.vitals.is_alive());
        assert_eq!(sim.vitals.health, 100.0);
        assert_eq!(sim.vitals.blood, 5000.0);
        assert_eq!(sim.vitals.shock, 0.0);
    }

    #[test]
    fn vanilla_defaults_allow_note_and_codelock_rpcs() {
        let allow = ScriptRpcAllowlist::vanilla_defaults();
        assert!(allow.get(3).is_some());
        assert!(allow.get(108).is_some());
        assert!(allow.get(110).is_some());
    }
}
