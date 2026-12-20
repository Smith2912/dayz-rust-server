mod camp;
mod combat_traps;
mod field;
mod mobility;
mod mp_sync;
mod protection;
use super::{
    vehicle_world::{self, FxHashMap, VehiclePersistDigest, VehicleSaveScratch},
    action_manager::{
        CMD_ACTIONINT_INTERRUPT, DecodedUdt, PlayerActionState, ResolvedActionKind,
        WireInventoryLocation, decode_udt, encode_ack_accept, encode_action_interrupt,
        encode_gesture_request, hex_prefix, opened_food_classname,
        parse_action_end_request_command_id, parse_gesture_params, parse_inventory_udt,
        parse_melee_target_params,
    },
    field_rules::{is_gas_mask, protected_from_gas, refresh_cooking_slots, root_entity_in},
    journal::{
        EVENT_LIMIT, Event, Journal, client_disconnect_event, manager_failure_event,
        matched_control_event, record, segmented_data_event,
    },
    stage5::{
        ActivePlayerSession, ZombieTerritoryZone, activity_from_frame,
        append_hud_and_stamina_sync_packets_with_medical, build_environment_delta_packets,
        build_hud_and_stamina_sync_packets_with_handler,
        build_hud_and_stamina_sync_packets_with_medical, build_scheduler_from_config,
        build_server_time_msg, build_vitals_sync_packets, build_weather_init_msg,
        attach_spawnable_children_for_object, collect_zombie_territory_zones, compute_fall_damage,
        encode_static_door_dr03_payload, environment_from_dedicated_config,
        equip_vehicle_from_spawnable_types, hit_zone_from_combat,
        infected_classname_for_zone, input_window_steps, rewrite_creature_create_packets,
        seed_creatures_into_world, seed_wildlife_into_world, spawn_ce_world_objects_with_restore,
        yaw_to_mat3,
    },
    transport::{Io, LocalTransportAdmission, VonBridge},
};
use dayz_bootstrap::{
    mod_loader::{self, ModEnvironmentScan, ScriptExtractLimits},
    server_runtime_windows::ServerRuntime,
};
use dayz_config::{
    admin_lists::{AccessControlLists, normalize_player_id},
    beta_config::DedicatedServerConfig,
    economy_core::CeFileType,
    mission_economy::MissionEconomy,
    spawn_points::{PlayerSpawnPointsConfig, SpawnBounds, SpawnSelectOptions, SpawnTerrainProbe},
    spawnable_types::SpawnableTypesConfig,
    weather_xml::WeatherConfig,
};
use dayz_enforce::{
    anti_cheat::{
        AntiCheatPolicy, CombatValidationDecision, CombatValidationPolicy, CombatValidator,
        MovementCheckOutcome, MovementStance, MovementValidator,
    },
    combat::{
        AT_WPN_ATTACH_MAGAZINE, AT_WPN_DETACH_MAGAZINE, AT_WPN_LOAD_BULLET,
        AT_WPN_LOAD_MULTI_BULLETS_START, AT_WPN_SET_NEXT_MUZZLE_MODE, AT_WPN_SWAP_MAGAZINE,
        ArmorProfile, BallisticHitValidationInput, BallisticProfile, DamageType,
        HEALTH_LEVEL_RUINED, HitDamageOutcome, HitDamageRequest, HitZone, MeleeAttackKind,
        MeleeHitValidationInput, MeleeProfile, MeleeWeaponSpec, RecentFirearmShot,
        WeaponRemoteEventKind, WeaponRuntimeState, hit_zone_from_index, melee_target_in_front,
        resolve_hit_against_player, resolve_melee_attack_against_creature,
        resolve_melee_attack_against_player,
    },
    environment::{GameDateTime, WorldEnvironment},
    gameplay_rpc::{
        BuildingState, ChatBroadcastRequest, ChatChannel, DoorState, GameplayRpcHandler,
        GroundItemEntry, InteractBuildingRequest, InventoryCommandAction,
        InventoryCommandRequest, LogoutRpcOutcome, RespawnRequest, ScriptRpcOutcome,
        ScriptRpcRequest,
    },
    mission_server::{
        CharacterCreateRequest, DisconnectRequest, ItemSlot, KickReason, MissionLifecycle,
        PlayerIdentity, VanillaChernarusMission, Vec3, WorldDate,
        default_alpha_starting_descriptors,
    },
    player_sim::{
        DbLoadPlayerResult, ID_EMOTE_SURRENDER, MAX_INVENTORY_ITEMS, PersistedInventoryItem,
        PersistedItemLocation, PlayerInputFrame, PlayerStance, TerrainSample,
    },
    players_db::{
        BatchApplyReport, DbBatchCommand, LoadBlobOutcome, LookupOutcome, PlayersDbBackend,
        PlayersDbError,
    },
    scheduler::{
        AdminActionKind, AdminAuditLog, DEFAULT_ADMIN_AUDIT_CAPACITY, ScheduledBroadcast,
        ServerMessageScheduler,
    },
    script_vm::{
        CompiledScriptProgram, DEFAULT_VM_MAX_STEPS, EnforceVmRuntime, ModParamValue,
        ModRpcDecision, ModRpcRouter, VmExecContext, VppAction,
    },
    storage_file::{AsyncFilePlayersDb, FilePlayersDb},
    survival::{
        ActivityLevel, ConsumableActionOutcome, ConsumableEffect, MAX_STAMINA, MedicalAction,
        StaminaHandler, StomachDigestion, SurvivalConfig, SurvivalEngine,
    },
    BaseStructureKind, BaseStructureState, BloodType, CombinationLockState, CraftIngredientInput,
    DiseaseKind, FireplaceFireState, FireplaceState, FoodStageType, SymptomEventKind,
    decode_world_base_structure_payload, decode_world_fireplace_payload, decode_world_weapon_payload,
    encode_world_fireplace_payload,
    encode_world_weapon_payload,
    vehicles::{
        VehicleBody, VehicleDriverInput, VehicleKind, VehicleRuntimeState, decode_vehicle_payload,
    },
    world_storage::{
        AsyncWorldObjectStore, PersistedChildItem, PersistedContainerChild, PersistedWorldObject,
        WorldObjectKind, decode_world_container_payload, decode_world_container_tree_payload,
        encode_world_container_payload, encode_world_container_tree_payload,
    },
};
use dayz_pbo::{
    LoadedModSummary,
    session_verifier::{
        ChallengeFraming, PboSessionVerdict, PboSessionVerifier, PboSessionVerifierConfig,
        PboVerifierStep, SigVerMode,
    },
    verify::PboVerificationEngine,
    wire::PboManifestMessage,
};
use dayz_session::{
    battleye::Protection,
    SessionId,
    handshake::{
        WindowsHandshakeCrypto,
        admission_gate::{AdmissionProgress, ContentVerdict, ContentVerdictEvent},
        input_driver_windows::{
            DatagramIo, DatagramPoll, DriverReceiveError, DriverResult, DriverResultRef,
        },
        manager_windows::{
            ControlNotifier, MatchedControlDisposition, OutputDisposition, OutputDispositionRef,
            ProcessedServices,
        },
        miss_admission::{MissAdmissionPolicy, RetireCommittedAdmission},
        post_ccca_wire::{
            AskForHiveUpdateResponseMessage, ChatMessage, ClientStateMessage, LoginPreloadMessage,
            LoginStatusMessage, LoginTimeMessage, LogoutResponseMessage, MissionHeaderMessage,
            MissionParamsMessage, PlayerClientStateMessage, Stage4ClientMessageRef,
            decode_uleb128, visit_client_messages, GameMessageDecodeError,
        },
        server_input_windows::ServerInputRuntime,
        steam_auth_windows::SteamGameServerAuth,
    },
    rate_limiter::RateLimitDecision,
    rcon::{
        BeRconBanRow, BeRconCommand, BeRconPlayerRow, format_ban_reason, format_bans_response,
        format_kick_reason, format_missions_response, format_players_response,
    },
    von::{
        FLAG_VON_VOICE, VON_CHANNEL_ACK_MAGIC, VON_HEADER_LEN, VON_MESSAGE_MAGIC, VonChannel,
        VonClientVoiceData, VonOpcode, VonRelayConfig, VonRelayEngine, VonRouteOutcome,
        VonVoiceFrame, VonWirePacket, VoiceDevice,
    },
};
use dayz_transport::{
    packet_materialization::PacketBuffer,
    plain_peer_output::PlainPeerDatagram,
};
use dayz_world::{
    traversal::Toss,
    AiBrainState, AiPlayerTarget, CeLootSpawner, CreatureAiEvent, CreatureAiWorld, CreatureKind,
    DetourNavMesh, MeleeHit, NetId, PlayerSpawnRequest, RayHit, StaticBuildingColliderIndex,
    StaticBuildingDoorIndex, TerrainHeightfield, WorldBounds, WorldMapSpec,
    WorldReplicationRuntime,
    bubble::DEFAULT_BUBBLE_RADIUS,
    closest_ray_entity_hit,
    entity::{EntityKind, MIN_SERVER_STATE_FOR_CREATE, NetworkObjectSpec},
    has_line_of_sight_with_static, load_world_from_roots, query_melee_cone_into, resolve_nav_surface_y,
    replication_wire::{
        BacktrackingStateDayZPlayerMsg, BuildingDoorState, FireWeaponMsg, ImpactEffectsMsg,
        InteractBuildingMsg, InventoryCommandMsg, MSG_CREATE_BOAT, MSG_CREATE_CAR,
        MSG_CREATE_DAYZ_CREATURE, MSG_CREATE_DAYZ_PLAYER,
        MSG_FIRE_WEAPON, MSG_IMPACT_EFFECTS_27, MSG_IMPACT_EFFECTS_28, MSG_IMPACT_EFFECTS_SOURCES,
        MSG_SHOT_EVENT, MSG_SHOT_EVENT_BATCH, MSG_UPDATE_DAYZ_PLAYER,
        MSG_UPDATE_ENTITY_AI_INCREMENTAL,
        MSG_UPDATE_POSITION_VEHICLE,
        NetworkMovementMsg, RELIABLE_COALESCE_MTU_BYTES, ReplicationMessage, SJ_ACTION_ACK_ACCEPT,
        SJ_ACTION_INTERRUPT, SJ_ADS_RESET, SJ_GESTURE_REQUEST, SJ_INVENTORY, SJ_INVENTORY_FAILURE,
        SJ_INVENTORY_REPAIR, SJ_QUICKBAR_SET_SHORTCUT, SJ_WEAPON_LIFT, ScriptRpcMsg,
        ShotEventBatchMsg, SyncJunctureMsg,
        UNRELIABLE_COALESCE_MTU_BYTES, UpdateBuildingMsg, UpdateDayZCreatureAIIncrementalMsg,
        UpdateDayZCreatureMsg, UpdateEntityAiIncrementalMsg, UpdatePersonMsg,
        UpdateTransportMsg, UpdateVehicleMsg, MSG_MESSAGES_BATCH,
        decode_message_packet, merge_mission_addons,
    },
    wire_codec::{
        AnimalUpdateState, CreateLocation, INFECTED_CMD_ATTACK, INFECTED_CMD_DEATH,
        INFECTED_CMD_HIT_HEAVY, INFECTED_CMD_HIT_LIGHT, INFECTED_CMD_TURN, InfectedAnimCommand,
        InfectedUpdateState, ParamsWriter, QStreamReader, QStreamWriter, WireReader,
        ZOMBIE_MIND_STATE_CALM, ZOMBIE_MIND_STATE_CHASE, ZOMBIE_MIND_STATE_DEAD,
        ZOMBIE_MIND_STATE_DISTURBED, ZOMBIE_MIND_STATE_FIGHT, decode_dayz_player_update_state,
        encode_animal_update_state_with_transform,
        encode_barrel_holes_script_sync, encode_barrel_script_sync,
        encode_base_building_script_sync, encode_boat_script_sync_array,
        encode_car_script_sync_array,
        encode_chemlight_script_sync, encode_energy_manager_script_sync,
        encode_fence_script_sync, encode_fireplace_script_sync, encode_heatpack_script_sync,
        encode_infected_update_state_with_transform, encode_roadflare_script_sync,
        encode_zombie_script_sync_with_speed, hash37_lower, quat_from_yaw,
        read_presence_mask_u64, write_uleb128_u32, write_uleb128_u64,
    },
    world_runtime::{ClientOutboundBatch, default_item_quantity_for_classname},
};
use std::{
    cell::RefCell,
    collections::{HashMap, HashSet, VecDeque},
    net::{Ipv4Addr, SocketAddr},
    ops::Range,
    path::Path,
    rc::Rc,
    time::Instant,
};

const SERVER_TIME_CADENCE_MS: u64 = 15_000;
const DB_FLUSH_CADENCE_MS: u64 = 5_000;
const RECONCILE_THROTTLE_MS: u64 = 100;
const AI_TICK_INTERVAL_MS: u64 = 50;
const SURVIVAL_TICK_INTERVAL_MS: u64 = 200;
const ACL_POLL_INTERVAL_MS: u64 = 2_000;
const SYNTHETIC_ACTION_INTERVAL_MS: u64 = 1_200;
const SYNTHETIC_COMBAT_INTERVAL_MS: u64 = 500;
const SYNTHETIC_VON_INTERVAL_MS: u64 = 900;
const MAX_INITIAL_CREATURES: usize = 128;
const LIVE_BUBBLE_RADIUS: f32 = 160.0;
const LIVE_INITIAL_CREATURES: usize = 320;
const DEFAULT_SCRIPT_VERSION: u32 = 0x6A;
const SJ_DEATH: u32 = 12;
const STATIC_DOOR_MAX_REACH_M: f32 = 64.0;
const ZONE_SPAWN_INTERVAL_MS: u64 = 2_000;
const ZONE_SPAWN_MIN_PLAYER_DIST_M: f32 = 35.0;
const ZONE_SPAWN_MAX_PLAYER_DIST_M: f32 = 220.0;
const ZONE_DESPAWN_DIST_M: f32 = 280.0;
const LIVE_INFECTED_GLOBAL_CAP: usize = 240;
const CE_RESTOCK_INTERVAL_MS: u64 = 60_000;
const CF_FRAMEWORK_RPC_ID: i32 = 10_042;
const CF_NETWORKED_VARS_RPC_ID: i32 = 435_022;
const VPP_FRAMEWORK_RPC_ID: i32 = 10_420;
const SYNTHETIC_BASE_DPNID: u32 = 0x4000_0001;
const SILENT_OPUS_DTX_FRAME: [u8; 3] = [0xF8, 0xFF, 0xFE];

pub(super) struct SyntheticCompanionPeer {
    pub dpnid: u32,
    pub uid: String,
    pub object_id: u64,
    pub anchor_pos: [f32; 3],
    pub pos: [f32; 3],
    pub angle_rad: f32,
    pub holding_loot: bool,
}

pub(super) const FALLBACK_CHERNARUS_SPAWN_XML: &str = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<playerspawnpoints>
  <fresh>
    <spawn_params>
      <min_dist_infected>30.0</min_dist_infected>
      <max_dist_infected>70.0</max_dist_infected>
      <min_dist_player>25.0</min_dist_player>
      <max_dist_player>70.0</max_dist_player>
      <min_dist_static>0.5</min_dist_static>
      <max_dist_static>2.0</max_dist_static>
    </spawn_params>
    <generator_params>
      <grid_density>4</grid_density>
      <grid_width>40.0</grid_width>
      <grid_height>40.0</grid_height>
      <min_dist_static>0.5</min_dist_static>
      <max_dist_static>2.0</max_dist_static>
      <min_steepness>-45.0</min_steepness>
      <max_steepness>45.0</max_steepness>
    </generator_params>
    <group_params>
      <enablegroups>true</enablegroups>
      <groups_as_regular>false</groups_as_regular>
      <lifetime>360.0</lifetime>
      <counter>-1</counter>
    </group_params>
    <generator_posbubbles>
      <group name="ChernarusCoast">
        <pos x="13400.0" y="6.5" z="6200.0" />
        <pos x="10400.0" y="6.0" z="2200.0" />
      </group>
    </generator_posbubbles>
  </fresh>
</playerspawnpoints>"#;

#[cfg_attr(not(test), allow(dead_code))]
pub(super) fn apply_steam_validation_and_advance<
    I: DatagramIo,
    N: ControlNotifier,
    A: MissAdmissionPolicy + RetireCommittedAdmission,
    C: ProcessedServices,
>(
    steam_id: u64,
    response_code: i32,
    input: &mut ServerInputRuntime<I, N, A, C>,
    stage4: &mut Stage4Coordinator,
    journal: &Journal,
) {
    apply_steam_validation_and_advance_with_owner(
        steam_id,
        steam_id,
        response_code,
        input,
        stage4,
        journal,
    );
}

pub(super) fn apply_steam_validation_and_advance_with_owner<
    I: DatagramIo,
    N: ControlNotifier,
    A: MissAdmissionPolicy + RetireCommittedAdmission,
    C: ProcessedServices,
>(
    steam_id: u64,
    owner_steam_id: u64,
    response_code: i32,
    input: &mut ServerInputRuntime<I, N, A, C>,
    stage4: &mut Stage4Coordinator,
    journal: &Journal,
) {
    let mut effective_response_code = response_code;
    if response_code == 0 && owner_steam_id != 0 && owner_steam_id != steam_id {
        let owner_str = owner_steam_id.to_string();
        if stage4.access_control.is_banned(&owner_str) {
            effective_response_code = 6;
            stage4.bans_enforced += 1;
            record(
                journal,
                Event {
                    stage: "steam_auth_verdict",
                    length: 0,
                    source: None,
                    sha256: None,
                    classification: Some("steam_family_share_owner_banned"),
                    matched_header: Some(serde_json::json!({
                        "steam_id": steam_id,
                        "owner_steam_id": owner_steam_id,
                    })),
                },
            );
        }
    }
    let outcome = input.apply_steam_validation(steam_id, effective_response_code);
    let classification = match &outcome {
        Ok(AdmissionProgress::AwaitingContent) => "steam_approved_awaiting_content",
        Ok(AdmissionProgress::ReadyForAdmission(_)) => "steam_approved_ready_for_admission",
        Ok(AdmissionProgress::Denied) => "steam_denied",
        Ok(_) => "steam_progress_other",
        Err(_) => "steam_correlation_rejected",
    };
    record(
        journal,
        Event {
            stage: "steam_auth_verdict",
            length: 0,
            source: None,
            sha256: None,
            classification: Some(classification),
            matched_header: Some(serde_json::json!({
                "response_code": effective_response_code,
            })),
        },
    );
    let ready_session = match outcome {
        Ok(AdmissionProgress::AwaitingContent) => {
            input.session_for_steam_id(steam_id)
        }
        Ok(AdmissionProgress::ReadyForAdmission(req)) => Some(req.session),
        Ok(AdmissionProgress::Denied) => {
            if let Some(session) = input.session_for_steam_id(steam_id) {
                let _ = input.disconnect(session);
                stage4.on_session_disconnected(session);
            }
            None
        }
        _ => None,
    };
    if let Some(session) = ready_session {
        stage4.try_advance_post_auth_admission(input, session, None, journal);
    }
}

pub(super) fn pump_steam_auth<
    I: DatagramIo,
    N: ControlNotifier,
    A: MissAdmissionPolicy + RetireCommittedAdmission,
    C: ProcessedServices,
>(
    gs: &mut SteamGameServerAuth,
    prev_logged_on: &mut bool,
    input: &mut ServerInputRuntime<I, N, A, C>,
    stage4: &mut Stage4Coordinator,
    journal: &Journal,
) {
    let validations = gs.poll_validate_responses();
    let now_logged_on = gs.is_logged_on();
    if !*prev_logged_on && now_logged_on {
        record(
            journal,
            Event {
                stage: "steam_gameserver_logged_on",
                length: 0,
                source: None,
                sha256: None,
                classification: Some("logged_on"),
                matched_header: Some(serde_json::json!({
                    "steam_id_nonzero": gs.steam_id() != 0,
                    "is_secure": gs.is_secure(),
                })),
            },
        );
    }
    *prev_logged_on = now_logged_on;
    for validation in validations {
        apply_steam_validation_and_advance_with_owner(
            validation.steam_id,
            validation.owner_steam_id,
            validation.response_code,
            input,
            stage4,
            journal,
        );
    }
}

pub(super) enum PlayersDbHandle {
    #[cfg_attr(not(test), allow(dead_code))]
    Sync(FilePlayersDb),
    Async(AsyncFilePlayersDb),
}

impl PlayersDbHandle {
    fn is_dirty(&self) -> bool {
        match self {
            Self::Sync(db) => db.is_dirty(),
            Self::Async(db) => db.is_dirty(),
        }
    }

    fn submit_if_dirty(&mut self) {
        match self {
            Self::Sync(db) => {
                let _ = db.flush_if_dirty();
            }
            Self::Async(db) => {
                let _ = db.submit_if_dirty();
            }
        }
    }

    fn flush_blocking(&mut self) {
        match self {
            Self::Sync(db) => {
                let _ = db.flush_if_dirty();
            }
            Self::Async(db) => {
                let _ = db.flush_blocking();
            }
        }
    }

    fn shutdown_and_flush(self) {
        match self {
            Self::Sync(mut db) => {
                let _ = db.flush_if_dirty();
            }
            Self::Async(db) => {
                let _ = db.shutdown_and_flush();
            }
        }
    }
}

#[inline]
fn session_backtracking_ready(
    client_state: u32,
    on_connect_sent: bool,
    inputs_received: u64,
    client_sim_ready: bool,
    first_playing_ms: Option<u64>,
    first_playing_base_ts: Option<u32>,
    now_ms: u64,
) -> bool {
    if client_state < 9 || !on_connect_sent || inputs_received < 2 {
        return false;
    }
    if client_sim_ready {
        return true;
    }
    let Some(first_ms) = first_playing_ms else {
        return false;
    };
    let elapsed_ms = now_ms.saturating_sub(first_ms);
    if elapsed_ms < 100 {
        return false;
    }
    !(first_playing_base_ts == Some(0) && elapsed_ms < 1_000)
}

impl PlayersDbBackend for PlayersDbHandle {
    fn schema_version(&self) -> (i32, i32) {
        match self {
            Self::Sync(db) => db.schema_version(),
            Self::Async(db) => db.schema_version(),
        }
    }

    fn is_fresh_db(&self) -> bool {
        match self {
            Self::Sync(db) => db.is_fresh_db(),
            Self::Async(db) => db.is_fresh_db(),
        }
    }

    fn lookup_or_create_by_uid(&mut self, uid: &str) -> Result<LookupOutcome, PlayersDbError> {
        match self {
            Self::Sync(db) => db.lookup_or_create_by_uid(uid),
            Self::Async(db) => db.lookup_or_create_by_uid(uid),
        }
    }

    fn load_blob(&self, id: i64) -> Result<LoadBlobOutcome, PlayersDbError> {
        match self {
            Self::Sync(db) => db.load_blob(id),
            Self::Async(db) => db.load_blob(id),
        }
    }

    fn save_player(&mut self, id: i64, data: &[u8]) -> Result<(), PlayersDbError> {
        match self {
            Self::Sync(db) => db.save_player(id, data),
            Self::Async(db) => db.save_player(id, data),
        }
    }

    fn kill_player(&mut self, id: i64) -> Result<(), PlayersDbError> {
        match self {
            Self::Sync(db) => db.kill_player(id),
            Self::Async(db) => db.kill_player(id),
        }
    }

    fn apply_batch(&mut self, commands: &[DbBatchCommand]) -> Result<BatchApplyReport, PlayersDbError> {
        match self {
            Self::Sync(db) => db.apply_batch(commands),
            Self::Async(db) => db.apply_batch(commands),
        }
    }
}

#[cfg(test)]
pub(super) use dayz_bootstrap::ce_events::DynamicEventKind;
use dayz_bootstrap::ce_events::{EventScheduler, initialize_condition};

#[derive(Debug, Clone, Copy, Default)]
pub(super) struct StageTimingAccumulator {
    pub total_us: u64,
    pub count: u64,
    pub max_us: u64,
}

impl StageTimingAccumulator {
    #[inline]
    pub(super) fn record_us(&mut self, us: u64) {
        self.total_us = self.total_us.saturating_add(us);
        self.count = self.count.saturating_add(1);
        if us > self.max_us {
            self.max_us = us;
        }
    }
}

#[derive(Default)]
pub(super) struct CoalesceScratch {
    pub slab: Vec<u8>,
    pub ranges: Vec<Range<usize>>,
    pub chunk: Vec<u8>,
}

impl CoalesceScratch {
    fn with_default_cap() -> Self {
        Self {
            slab: Vec::with_capacity(4096),
            ranges: Vec::with_capacity(16),
            chunk: Vec::with_capacity(1536),
        }
    }
}

type InfectedAnimUpdateItem = (
    u64,
    NetId,
    u64,
    InfectedUpdateState,
    Option<Vec<u8>>,
    i32,
    i32,
    Option<f32>,
    u8,
    [f32; 3],
    f32,
    bool,
);

type AnimalPosUpdateItem = (
    u64,
    NetId,
    u64,
    CreatureKind,
    AnimalUpdateState,
    u8,
    [f32; 3],
    f32,
    bool,
);

type CreatureAgentSnapshot = (
    u64,
    NetId,
    u64,
    bool,
    CreatureKind,
    AiBrainState,
    u32,
    [f32; 3],
    f32,
    [f32; 3],
    f32,
    f32,
);

#[derive(Default)]
pub(super) struct AiCreatureScratch {
    pub visibility: Vec<(u64, f32)>,
    pub attack_started: HashSet<u64>,
    pub agent_snapshots: Vec<CreatureAgentSnapshot>,
    pub active_observers: Vec<[f32; 3]>,
    pub anim_updates: Vec<InfectedAnimUpdateItem>,
    pub animal_updates: Vec<AnimalPosUpdateItem>,
    pub delivered_sessions: Vec<SessionId>,
    pub pkt_slab: Vec<u8>,
    pub session_rel_ranges: HashMap<SessionId, Vec<Range<usize>>>,
    pub session_unrel_ranges: HashMap<SessionId, Vec<Range<usize>>>,
}

#[derive(Default)]
pub(super) struct VehicleStepScratch {
    pub active_ids: Vec<NetId>,
    pub active_bodies: Vec<VehicleBody>,
    pub inactive_bodies: Vec<VehicleBody>,
    pub inactive_cells: Vec<(i64, u32)>,
    pub nearby_bodies: Vec<VehicleBody>,
    pub seats_buf: Vec<Option<u64>>,
    pub dirty_persist: Vec<NetId>,
    pub seat_syncs: Vec<(u64, [f32; 3], f32)>,
    pub crash_injuries: Vec<(u64, f32, f32)>,
    pub netsync_events: Vec<(NetId, u8)>,
    pub spatial_candidates: Vec<NetId>,
    pub untracked_vehicles: Vec<NetId>,
    pub pkt_buf: Vec<u8>,
    pub create_sync_slab: Vec<u8>,
    pub create_sync_cache: FxHashMap<NetId, Range<usize>>,
    pub shutdown_ids: Vec<NetId>,
}

#[derive(Debug, Clone, Copy)]
pub(super) struct ThrownItemEnvelope {
    pub start_pos: [f32; 3],
    pub max_radius_m: f32,
    pub thrown_at_ms: u64,
}

pub(super) struct Stage4Coordinator {
    pub battleye: Option<Protection>,
    pub pbo_engine: Option<PboVerificationEngine>,
    pub pbo_verifiers: HashMap<SessionId, PboSessionVerifier>,
    pub pbo_config: PboSessionVerifierConfig,
    pub pending_pbo_spawn: HashMap<SessionId, SocketAddr>,
    pub last_pbo_reject_code: Option<u32>,
    pub last_pbo_reject_reason: Option<String>,
    pub server_name: String,
    pub mission_name: String,
    pub world_name: String,
    pub bounds: WorldBounds,
    pub has_disk_init_c: bool,
    pub client_mods: Vec<String>,
    pub server_mods: Vec<String>,
    pub mods_loaded: Vec<String>,
    pub client_mods_meta: Vec<(String, Option<i64>)>,
    pub mod_cfg_patches_addons: Vec<String>,
    pub enforce_program: CompiledScriptProgram,
    pub enforce_vm: EnforceVmRuntime,
    pub enforce_ctx: VmExecContext,
    pub has_enforce_on_update: bool,
    pub mod_rpc_router: ModRpcRouter,
    pub synthetic_mod_rpc_sent: bool,
    pub access_control: AccessControlLists,
    pub enable_whitelist: bool,
    pub message_scheduler: ServerMessageScheduler,
    pub scheduled_buf: Vec<ScheduledBroadcast>,
    pub admin_audit: AdminAuditLog,
    pub last_acl_check_ms: u64,
    pub kick_sessions_buf: Vec<(SessionId, String, String)>,
    pub shutdown_requested_reason: Option<String>,
    pub server_locked: bool,
    pub max_ping_ms: u32,
    pub enforce_mission: VanillaChernarusMission,
    pub gameplay_rpc: GameplayRpcHandler,
    pub movement_validator: MovementValidator,
    pub combat_validator: CombatValidator,
    pub anti_cheat_enabled: bool,
    pub von_relay: VonRelayEngine,
    pub von_recipients_buf: Vec<u32>,
    pub von_inner_buf: Vec<u8>,
    pub von_udp_scratch: Vec<u8>,
    pub von_rx_drain_buf: Vec<(SocketAddr, Vec<u8>)>,
    pub von_tx_seq: u32,
    von_packet_buf: Option<PacketBuffer>,
    pub addr_to_dpnid: HashMap<SocketAddr, u32>,
    pub dpnid_to_addr: HashMap<u32, SocketAddr>,
    pub building_object_to_net: HashMap<u64, NetId>,
    pub sample_building: Option<(NetId, u64, [f32; 3])>,
    pub sample_loot: Option<(NetId, u64, [f32; 3])>,
    pub synthetic_props_enabled: bool,
    pub synthetic_peers: Vec<SyntheticCompanionPeer>,
    pub synthetic_last_action_ms: u64,
    pub synthetic_last_von_ms: u64,
    pub synthetic_last_combat_ms: u64,
    pub synthetic_last_respawn_ms: u64,
    pub synthetic_creature_respawn_at_ms: u64,
    pub replication_batches_buf: Vec<ClientOutboundBatch>,
    pub remote_flag_packets_buf: Vec<Vec<u8>>,
    pub coalesce_scratch: CoalesceScratch,
    pub ai_scratch: AiCreatureScratch,
    pub inv_net_to_local_scratch: HashMap<NetId, u32>,
    pub datagram_msg_buf: Vec<u8>,
    pub synth_uid_buf: String,
    pub survival_sync_sessions_buf: Vec<SessionId>,
    pub survival_wetness_updates_buf: Vec<(NetId, f32)>,
    pub force_replication_refresh: bool,
    pub players_db: Option<PlayersDbHandle>,
    pub world_store: Option<AsyncWorldObjectStore>,
    pub world_store_dirty: bool,
    pub last_world_store_flush_ms: u64,
    pub survival_engine: SurvivalEngine,
    pub creature_ai: CreatureAiWorld,
    pub creature_by_object_id: HashMap<u64, u64>,
    pub creature_by_net_id: HashMap<NetId, u64>,
    pub creature_bindings: HashMap<u64, (NetId, u64)>,
    creature_motion_cmd: HashMap<u64, InfectedAnimCommand>,
    animal_last_state: HashMap<u64, AnimalUpdateState>,
    pub creature_last_anim_state: HashMap<u64, (f32, u64)>,
    pub creature_last_mind_state: HashMap<u64, i32>,
    pub creature_last_transform_sync: HashMap<u64, ([f32; 3], f32, u64)>,
    pub creature_last_lod: HashMap<u64, u8>,
    pub session_creature_lod: HashMap<SessionId, HashMap<u64, u8>>,
    pub session_creature_synced: HashMap<SessionId, HashSet<u64>>,
    pub creature_last_script_speed: HashMap<u64, f32>,
    pub creature_settle_until_ms: HashMap<u64, u64>,
    pub creature_dead_anim_until_ms: HashMap<u64, u64>,
    pub static_building_doors: StaticBuildingDoorIndex,
    pub static_building_colliders: StaticBuildingColliderIndex,
    pub(super) synced_doors: HashMap<SessionId, HashSet<u64>>,
    next_door_sync_ms: u64,
    pub static_door_states: HashMap<u64, Vec<bool>>,
    pub closed_door_positions: HashMap<(u64, usize), [f32; 3]>,
    pub open_door_positions: HashMap<(u64, usize), [f32; 3]>,
    pub navmesh_loaded: bool,
    pub navmesh_tiles: usize,
    pub zombie_zones: Vec<ZombieTerritoryZone>,
    pub last_zone_spawn_ms: u64,
    pub zone_spawn_seq: usize,
    pub ce_loot_spawner: Option<CeLootSpawner>,
    pub last_ce_restock_ms: u64,
    pub ce_expired_total: u64,
    pub ce_restocked_total: u64,
    pub spawnable_types: SpawnableTypesConfig,
    pub mission_economy: MissionEconomy,
    pub dynamic_events: EventScheduler,
    pub last_dynamic_event_tick_ms: u64,
    ce_persisted_ids: HashMap<NetId, u64>,
    ce_quantity_ranges: HashMap<String, (i32, i32)>,
    pub open_barrels: HashSet<NetId>,
    pub ai_targets_buf: Vec<AiPlayerTarget>,
    pub ray_hits_buf: Vec<RayHit>,
    pub melee_candidates_buf: Vec<NetId>,
    pub melee_hits_buf: Vec<MeleeHit>,
    pub los_candidates_buf: Vec<NetId>,
    pub vitals_sync_scratch: Vec<Vec<u8>>,
    pub last_ai_tick_ms: u64,
    pub last_survival_tick_ms: u64,
    pub environment: WorldEnvironment,
    pub weather_config: WeatherConfig,
    pub environment_sync_enabled: bool,
    pub weather_pkt_scratch: Vec<Vec<u8>>,
    pub db_dirty: bool,
    pub last_db_flush_ms: u64,
    pub spawn_points: PlayerSpawnPointsConfig,
    pub terrain: Option<TerrainHeightfield>,
    pub world_runtime: WorldReplicationRuntime,
    pub sessions: HashMap<SessionId, ActivePlayerSession>,
    pub session_stomach: HashMap<SessionId, StomachDigestion>,
    pub session_stamina: HashMap<SessionId, StaminaHandler>,
    pub session_stamina_sync_state: HashMap<SessionId, (f32, bool, Option<(f32, f32)>)>,
    pub session_hands_item: HashMap<SessionId, u64>,
    pub session_quickbar: HashMap<SessionId, [u64; 10]>,
    pub paper_notes: HashMap<u64, String>,
    pub last_active_symptom: HashMap<SessionId, i32>,
    pub weapon_states: HashMap<NetId, WeaponRuntimeState>,
    pub magazine_ammo: HashMap<NetId, u16>,
    pub(super) throws: HashMap<NetId, (Toss, f32)>,
    pub(super) recently_thrown_items: HashMap<NetId, ThrownItemEnvelope>,
    field: field::FieldState,
    combat_traps: combat_traps::CombatTrapsState,
    pub item_health: HashMap<NetId, f32>,
    pub item_rotation_flags: HashMap<String, u32>,
    pub active_energy_items: HashMap<NetId, ActiveEnergyItemState>,
    recipes: dayz_enforce::crafting::RecipeCatalog,
    pub fireplaces: HashMap<NetId, FireplaceState>,
    pub base_structures: HashMap<NetId, BaseStructureState>,
    pub vehicles: FxHashMap<NetId, VehicleRuntimeState>,
    pub vehicle_by_object_id: FxHashMap<u64, NetId>,
    pub player_vehicle_seat: FxHashMap<u64, (NetId, usize)>,
    pub vehicle_driver_inputs: FxHashMap<NetId, VehicleDriverInput>,
    pub last_vehicle_tick_ms: u64,
    pub vehicle_scratch: VehicleStepScratch,
    pub vehicle_save_scratch: VehicleSaveScratch,
    pub vehicle_last_persisted: FxHashMap<NetId, VehiclePersistDigest>,
    pub recent_firearm_shots: HashMap<SessionId, VecDeque<RecentFirearmShot>>,
    pub dead_player_corpses: Vec<(NetId, u64)>,
    pub armed_explosives: HashMap<u64, (NetId, [f32; 3], u64, u64, f32)>,
    pub dpnid_to_session: HashMap<u32, SessionId>,
    pub uid_to_session: HashMap<String, SessionId>,
    pub object_id_to_dpnid: HashMap<u64, i32>,
    pub timed_out_buf: Vec<(SessionId, u32)>,
    pub auth_sessions_buf: Vec<SessionId>,
    pub chat_encode_buf: Vec<u8>,
    pub max_client_state_reached: u32,
    pub inputs_received: u64,
    pub batches_coalesced: u64,
    pub replication_batches_dispatched: u64,
    pub replication_reliable_packets_sent: u64,
    pub replication_unreliable_packets_sent: u64,
    pub replication_wire_bytes_sent: u64,
    pub replication_tick_timing: StageTimingAccumulator,
    pub replication_dispatch_timing: StageTimingAccumulator,
    pub persistence_timing: StageTimingAccumulator,
    pub players_spawned: u64,
    pub creatures_spawned: u64,
    pub creatures_replicated: u64,
    pub ai_ticks: u64,
    pub world_objects_persisted: u64,
    pub combat_events: u64,
    pub combat_hits_validated: u64,
    pub combat_anticheat_denials: u64,
    pub kills_recorded: u64,
    pub respawns_completed: u64,
    pub enforce_hooks_executed: u64,
    pub mod_rpcs_handled: u64,
    pub mod_rpcs_denied: u64,
    pub economy_overrides_loaded: u64,
    pub rate_limited_packets: u64,
    pub pbo_verifications_passed: u64,
    pub pbo_verifications_rejected: u64,
    pub rcon_commands_handled: u64,
    pub bans_enforced: u64,
    pub whitelist_rejections: u64,
    pub scheduled_messages_sent: u64,
    pub remote_players_replicated: u64,
    pub movement_updates_broadcast: u64,
    pub door_events_broadcast: u64,
    pub inventory_ops_applied: u64,
    pub malformed_log_count: u32,
    pub ignored_log_count: u32,
    pub udt_log_count: u32,
    pub door_toggle_log_count: u32,
    pub door_fail_log_count: u32,
    pub infected_los_log_count: u32,
    pub server_state: u32,
    pub sig_ver_required: u32,
    pub target_build: &'static str,
    pub started_at: Instant,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ActiveEnergyItemKind {
    Roadflare,
    Chemlight,
    Heatpack,
    Generic,
}

impl ActiveEnergyItemKind {
    fn classify(classname: &str) -> Self {
        let low = classname.to_ascii_lowercase();
        if low.contains("roadflare") {
            Self::Roadflare
        } else if low.contains("chemlight") {
            Self::Chemlight
        } else if low.contains("heatpack") {
            Self::Heatpack
        } else {
            Self::Generic
        }
    }

    fn defaults(self) -> (f32, f32) {
        match self {
            Self::Roadflare => (1200.0, 20.0),
            Self::Chemlight => (10800.0, 100.0),
            Self::Heatpack => (1200.0, 0.0),
            Self::Generic => (3600.0, 0.0),
        }
    }
}

#[derive(Debug, Clone)]
pub(super) struct ActiveEnergyItemState {
    pub object_id: u64,
    pub kind: ActiveEnergyItemKind,
    pub owner_session: Option<SessionId>,
    pub switched_on: bool,
    pub energy_remaining: f32,
    pub energy_max: f32,
    pub qty_max: f32,
    pub burn_elapsed_secs: f32,
    pub radio_channel: u8,
    pub burning_state: i32,
    pub last_sync_ms: u64,
}

fn encode_active_energy_item_sync(state: &ActiveEnergyItemState) -> Vec<u8> {
    let can_work = state.energy_remaining > 0.0;
    let frac = if state.energy_max > 0.0 {
        (state.energy_remaining / state.energy_max).clamp(0.0, 1.0)
    } else {
        0.0
    };
    match state.kind {
        ActiveEnergyItemKind::Roadflare => encode_roadflare_script_sync(
            state.burning_state,
            state.switched_on,
            can_work,
            state.energy_remaining,
            frac * state.qty_max,
        ),
        ActiveEnergyItemKind::Chemlight => {
            let eff = if state.switched_on && can_work {
                if frac < 0.05 {
                    ((frac / 0.05) * 10.0).round() as i32
                } else {
                    10
                }
            } else {
                0
            };
            encode_chemlight_script_sync(
                eff,
                state.switched_on,
                can_work,
                state.energy_remaining,
                frac * state.qty_max,
            )
        }
        ActiveEnergyItemKind::Heatpack => {
            encode_heatpack_script_sync(state.switched_on, can_work, state.energy_remaining)
        }
        ActiveEnergyItemKind::Generic => {
            encode_energy_manager_script_sync(state.switched_on, can_work, state.energy_remaining)
        }
    }
}

fn update_session_rolling_speed(
    sess: &mut ActivePlayerSession,
    pos: [f32; 3],
    inst_h_speed: f32,
    allow_immediate_zero: bool,
    now_ms: u64,
) -> f32 {
    if allow_immediate_zero && inst_h_speed < 0.1 {
        sess.measured_h_speed = 0.0;
        sess.speed_sample_pos = pos;
        sess.speed_sample_ms = now_ms;
        return 0.0;
    }
    if sess.speed_sample_ms == 0 {
        sess.speed_sample_pos = pos;
        sess.speed_sample_ms = now_ms.max(1);
        return sess.measured_h_speed;
    }
    let dt_ms = now_ms.saturating_sub(sess.speed_sample_ms);
    if dt_ms >= 150 {
        let dt_secs = (dt_ms as f32) / 1000.0;
        let dist = (pos[0] - sess.speed_sample_pos[0]).hypot(pos[2] - sess.speed_sample_pos[2]);
        sess.measured_h_speed = dist / dt_secs;
        sess.speed_sample_pos = pos;
        sess.speed_sample_ms = now_ms;
    }
    sess.measured_h_speed
}

fn consumption_rate(effect: ConsumableEffect, capacity: f32) -> f32 {
    match effect {
        ConsumableEffect::Drink { .. } => 100.0,
        ConsumableEffect::Eat { .. } if capacity >= 300.0 => 50.0,
        _ => 25.0,
    }
}

impl Stage4Coordinator {
    pub(super) fn new(
        pbo_engine: Option<PboVerificationEngine>,
        spawn_points: PlayerSpawnPointsConfig,
        terrain: Option<TerrainHeightfield>,
    ) -> Self {
        let mut enforce_mission = VanillaChernarusMission::default();
        let _ = enforce_mission.on_init(WorldDate::new(2026, 10, 25, 9, 0));
        let mut world_runtime =
            WorldReplicationRuntime::new(MIN_SERVER_STATE_FOR_CREATE, DEFAULT_BUBBLE_RADIUS)
                .expect("default world runtime parameters are valid");
        if let Some(tf) = terrain.clone() {
            world_runtime = world_runtime.with_terrain(tf);
        }
        Self {
            pbo_engine,
            battleye: None,
            pbo_verifiers: HashMap::new(),
            pbo_config: PboSessionVerifierConfig {
                mode: SigVerMode::Disabled,
                framing: ChallengeFraming::StructuredEnfusion,
                require_client_gproj_hash: false,
                ..Default::default()
            },
            pending_pbo_spawn: HashMap::new(),
            last_pbo_reject_code: None,
            last_pbo_reject_reason: None,
            server_name: "DayZ Server".to_owned(),
            mission_name: "dayzOffline.chernarusplus".to_owned(),
            world_name: "ChernarusPlus".to_owned(),
            bounds: terrain
                .as_ref()
                .map(TerrainHeightfield::world_bounds)
                .unwrap_or_else(|| WorldMapSpec::chernarus_plus().expected_bounds().unwrap()),
            has_disk_init_c: false,
            client_mods: Vec::new(),
            server_mods: Vec::new(),
            mods_loaded: Vec::new(),
            client_mods_meta: Vec::new(),
            mod_cfg_patches_addons: Vec::new(),
            enforce_program: CompiledScriptProgram::compile_mission_init(
                mod_loader::VANILLA_BUILTIN_INIT_C,
            )
            .expect("builtin init.c compiles"),
            enforce_vm: EnforceVmRuntime::new(DEFAULT_VM_MAX_STEPS),
            enforce_ctx: VmExecContext::default(),
            has_enforce_on_update: false,
            mod_rpc_router: ModRpcRouter::new(Vec::<String>::new()),
            synthetic_mod_rpc_sent: false,
            access_control: AccessControlLists::default(),
            enable_whitelist: false,
            message_scheduler: ServerMessageScheduler::new(Vec::new()),
            scheduled_buf: Vec::with_capacity(8),
            admin_audit: AdminAuditLog::new(DEFAULT_ADMIN_AUDIT_CAPACITY),
            last_acl_check_ms: 0,
            kick_sessions_buf: Vec::with_capacity(8),
            shutdown_requested_reason: None,
            server_locked: false,
            max_ping_ms: 0,
            enforce_mission,
            gameplay_rpc: GameplayRpcHandler::new(),
            movement_validator: MovementValidator::new(AntiCheatPolicy::default()),
            combat_validator: CombatValidator::new(CombatValidationPolicy::default()),
            anti_cheat_enabled: true,
            von_relay: VonRelayEngine::with_capacity(64, VonRelayConfig::default()),
            von_recipients_buf: Vec::with_capacity(64),
            von_inner_buf: Vec::with_capacity(1500),
            von_udp_scratch: Vec::with_capacity(1524),
            von_rx_drain_buf: Vec::with_capacity(32),
            von_tx_seq: 1,
            von_packet_buf: PacketBuffer::try_new(2048, 2072).ok(),
            addr_to_dpnid: HashMap::new(),
            dpnid_to_addr: HashMap::new(),
            building_object_to_net: HashMap::new(),
            sample_building: None,
            sample_loot: None,
            synthetic_props_enabled: true,
            synthetic_peers: Vec::new(),
            synthetic_last_action_ms: 0,
            synthetic_last_von_ms: 0,
            synthetic_last_combat_ms: 0,
            synthetic_last_respawn_ms: 0,
            synthetic_creature_respawn_at_ms: 0,
            replication_batches_buf: Vec::with_capacity(32),
            remote_flag_packets_buf: Vec::with_capacity(16),
            coalesce_scratch: CoalesceScratch::with_default_cap(),
            ai_scratch: AiCreatureScratch::default(),
            inv_net_to_local_scratch: HashMap::with_capacity(64),
            datagram_msg_buf: Vec::with_capacity(2048),
            synth_uid_buf: String::with_capacity(32),
            survival_sync_sessions_buf: Vec::with_capacity(16),
            survival_wetness_updates_buf: Vec::with_capacity(16),
            force_replication_refresh: false,
            players_db: None,
            world_store: None,
            world_store_dirty: false,
            last_world_store_flush_ms: 0,
            survival_engine: SurvivalEngine::default(),
            creature_ai: CreatureAiWorld::new(MAX_INITIAL_CREATURES * 2),
            creature_by_object_id: HashMap::new(),
            creature_by_net_id: HashMap::new(),
            creature_bindings: HashMap::new(),
            creature_motion_cmd: HashMap::new(),
            animal_last_state: HashMap::new(),
            creature_last_anim_state: HashMap::new(),
            creature_last_mind_state: HashMap::new(),
            creature_last_transform_sync: HashMap::new(),
            creature_last_lod: HashMap::new(),
            session_creature_lod: HashMap::new(),
            session_creature_synced: HashMap::new(),
            creature_last_script_speed: HashMap::new(),
            creature_settle_until_ms: HashMap::new(),
            creature_dead_anim_until_ms: HashMap::new(),
            static_building_doors: StaticBuildingDoorIndex::empty(),
            static_building_colliders: StaticBuildingColliderIndex::empty(),
            static_door_states: HashMap::new(),
            synced_doors: HashMap::new(),
            next_door_sync_ms: 0,
            closed_door_positions: HashMap::new(),
            open_door_positions: HashMap::new(),
            navmesh_loaded: false,
            navmesh_tiles: 0,
            zombie_zones: Vec::new(),
            last_zone_spawn_ms: 0,
            zone_spawn_seq: 0,
            ce_loot_spawner: None,
            last_ce_restock_ms: 0,
            ce_expired_total: 0,
            ce_restocked_total: 0,
            spawnable_types: SpawnableTypesConfig::default(),
            mission_economy: MissionEconomy::default(),
            dynamic_events: EventScheduler::default(),
            last_dynamic_event_tick_ms: 0,
            ce_persisted_ids: HashMap::new(),
            ce_quantity_ranges: HashMap::new(),
            open_barrels: HashSet::new(),
            ai_targets_buf: Vec::with_capacity(64),
            ray_hits_buf: Vec::with_capacity(8),
            melee_candidates_buf: Vec::with_capacity(32),
            melee_hits_buf: Vec::with_capacity(8),
            los_candidates_buf: Vec::with_capacity(32),
            vitals_sync_scratch: Vec::with_capacity(6),
            last_ai_tick_ms: 0,
            last_survival_tick_ms: 0,
            environment: WorldEnvironment::chernarus_plus(),
            weather_config: WeatherConfig::default(),
            environment_sync_enabled: false,
            weather_pkt_scratch: Vec::with_capacity(8),
            db_dirty: false,
            last_db_flush_ms: 0,
            spawn_points,
            terrain,
            world_runtime,
            sessions: HashMap::new(),
            session_stomach: HashMap::new(),
            session_stamina: HashMap::new(),
            session_stamina_sync_state: HashMap::new(),
            session_hands_item: HashMap::new(),
            session_quickbar: HashMap::new(),
            paper_notes: HashMap::new(),
            last_active_symptom: HashMap::new(),
            weapon_states: HashMap::new(),
            magazine_ammo: HashMap::new(),
            throws: HashMap::new(),
            recently_thrown_items: HashMap::new(),
            field: Default::default(),
            combat_traps: Default::default(),
            item_health: HashMap::new(),
            item_rotation_flags: HashMap::new(),
            active_energy_items: HashMap::new(),
            recipes: Default::default(),
            fireplaces: HashMap::new(),
            base_structures: HashMap::new(),
            vehicles: FxHashMap::default(),
            vehicle_by_object_id: FxHashMap::default(),
            player_vehicle_seat: FxHashMap::default(),
            vehicle_driver_inputs: FxHashMap::default(),
            last_vehicle_tick_ms: 0,
            vehicle_scratch: VehicleStepScratch::default(),
            vehicle_save_scratch: VehicleSaveScratch::default(),
            vehicle_last_persisted: FxHashMap::default(),
            recent_firearm_shots: HashMap::new(),
            dead_player_corpses: Vec::new(),
            armed_explosives: HashMap::new(),
            dpnid_to_session: HashMap::new(),
            uid_to_session: HashMap::new(),
            object_id_to_dpnid: HashMap::new(),
            timed_out_buf: Vec::new(),
            auth_sessions_buf: Vec::new(),
            chat_encode_buf: Vec::with_capacity(256),
            max_client_state_reached: 0,
            inputs_received: 0,
            batches_coalesced: 0,
            replication_batches_dispatched: 0,
            replication_reliable_packets_sent: 0,
            replication_unreliable_packets_sent: 0,
            replication_wire_bytes_sent: 0,
            replication_tick_timing: StageTimingAccumulator::default(),
            replication_dispatch_timing: StageTimingAccumulator::default(),
            persistence_timing: StageTimingAccumulator::default(),
            players_spawned: 0,
            creatures_spawned: 0,
            creatures_replicated: 0,
            ai_ticks: 0,
            world_objects_persisted: 0,
            combat_events: 0,
            combat_hits_validated: 0,
            combat_anticheat_denials: 0,
            kills_recorded: 0,
            respawns_completed: 0,
            enforce_hooks_executed: 0,
            mod_rpcs_handled: 0,
            mod_rpcs_denied: 0,
            economy_overrides_loaded: 0,
            rate_limited_packets: 0,
            pbo_verifications_passed: 0,
            pbo_verifications_rejected: 0,
            rcon_commands_handled: 0,
            bans_enforced: 0,
            whitelist_rejections: 0,
            scheduled_messages_sent: 0,
            remote_players_replicated: 0,
            movement_updates_broadcast: 0,
            door_events_broadcast: 0,
            inventory_ops_applied: 0,
            malformed_log_count: 0,
            ignored_log_count: 0,
            udt_log_count: 0,
            door_toggle_log_count: 0,
            door_fail_log_count: 0,
            infected_los_log_count: 0,
            server_state: 2,
            sig_ver_required: 0,
            target_build: "1.30.164484.93",
            started_at: Instant::now(),
        }
    }

    pub(super) fn from_server_root(server_root: &Path) -> Self {
        let scan_res = mod_loader::scan_server_mods(server_root, 0, &[], &[]);
        let spawn_path =
            server_root.join("mpmissions/dayzOffline.chernarusplus/cfgplayerspawnpoints.xml");
        let spawn_points = std::fs::read_to_string(&spawn_path)
            .ok()
            .and_then(|xml| PlayerSpawnPointsConfig::parse(&xml).ok())
            .unwrap_or_else(|| {
                PlayerSpawnPointsConfig::parse(FALLBACK_CHERNARUS_SPAWN_XML)
                    .expect("valid fallback spawn config")
            });

        let terrain = load_world_from_roots("ChernarusPlus", std::iter::once(server_root))
            .ok()
            .map(|loaded| loaded.heightfield);
        let mut coord = Self::new(scan_res.engine, spawn_points, terrain);
        coord.pbo_config = scan_res.config;
        coord.mods_loaded = scan_res.mods_loaded;
        coord.mod_cfg_patches_addons = scan_res.client_cfg_patches_addons;
        coord
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub(super) fn from_dedicated_config(
        cfg: &DedicatedServerConfig,
        server_root: Option<&Path>,
        mut players_db: FilePlayersDb,
    ) -> Self {
        players_db.set_auto_flush(false);
        Self::from_dedicated_config_with_db(
            cfg,
            server_root,
            PlayersDbHandle::Sync(players_db),
            None,
            true,
            None,
        )
        .expect("test mission bounds")
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub(super) fn from_dedicated_config_async(
        cfg: &DedicatedServerConfig,
        server_root: Option<&Path>,
        players_db: AsyncFilePlayersDb,
    ) -> Self {
        Self::from_dedicated_config_with_db(
            cfg,
            server_root,
            PlayersDbHandle::Async(players_db),
            None,
            true,
            None,
        )
        .expect("test mission bounds")
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub(super) fn from_dedicated_config_async_with_world_store(
        cfg: &DedicatedServerConfig,
        server_root: Option<&Path>,
        players_db: AsyncFilePlayersDb,
        world_store: AsyncWorldObjectStore,
    ) -> Self {
        Self::from_dedicated_config_with_db(
            cfg,
            server_root,
            PlayersDbHandle::Async(players_db),
            Some(world_store),
            true,
            None,
        )
        .expect("test mission bounds")
    }

    #[cfg(test)]
    pub(super) fn from_dedicated_config_live(
        cfg: &DedicatedServerConfig,
        server_root: Option<&Path>,
        players_db: AsyncFilePlayersDb,
        world_store: AsyncWorldObjectStore,
        synthetic_props_enabled: bool,
    ) -> Self {
        Self::try_from_dedicated_config(
            cfg,
            server_root,
            players_db,
            world_store,
            synthetic_props_enabled,
            None,
        )
        .expect("test mission bounds")
    }

    pub(super) fn try_from_dedicated_config(
        cfg: &DedicatedServerConfig,
        server_root: Option<&Path>,
        players_db: AsyncFilePlayersDb,
        world_store: AsyncWorldObjectStore,
        synthetic_props_enabled: bool,
        size: Option<(u32, u32)>,
    ) -> Result<Self, String> {
        Self::from_dedicated_config_with_db(
            cfg,
            server_root,
            PlayersDbHandle::Async(players_db),
            Some(world_store),
            synthetic_props_enabled,
            size,
        )
    }

    fn from_dedicated_config_with_db(
        cfg: &DedicatedServerConfig,
        server_root: Option<&Path>,
        players_db: PlayersDbHandle,
        world_store: Option<AsyncWorldObjectStore>,
        synthetic_props_enabled: bool,
        size: Option<(u32, u32)>,
    ) -> Result<Self, String> {
        let sig_ver = cfg.verify_signatures();
        let scan_res = match server_root {
            Some(root) => {
                mod_loader::scan_server_mods(root, sig_ver, cfg.mods(), cfg.server_mods())
            }
            None => ModEnvironmentScan::empty(sig_ver),
        };
        let world_raw = super::dedicated::world_name_from_mission_template(cfg.mission_template());
        let world_spec = WorldMapSpec::from_world_name(&world_raw);
        let roots: Vec<&Path> = scan_res
            .resolved_client_mod_paths
            .iter()
            .chain(&scan_res.resolved_server_mod_paths)
            .map(|path| path.as_path())
            .chain(server_root)
            .collect();
        let loaded = world_spec.load_from_roots(roots.iter().copied());
        let (terrain, source) = match loaded {
            Ok((loaded, path)) => (Some(loaded.heightfield), Some(path)),
            Err(dayz_world::WrpLoadError::WrpMemberNotFound) => (None, None),
            Err(e) => return Err(format!("loading {}: {e}", world_spec.world_name)),
        };
        let bounds = if let Some(tf) = &terrain {
            let b = tf.world_bounds();
            if size.is_some_and(|(w, d)| (w as f32, d as f32) != (b.width(), b.depth())) {
                return Err("--world-size conflicts with loaded terrain".into());
            }
            b
        } else {
            let mut fallback = world_spec.clone();
            if let Some((width, depth)) = size {
                fallback = fallback.with_expected_size_m(width as f32, depth as f32);
            }
            fallback.expected_bounds().ok_or_else(|| format!(
                "no readable {} in server or enabled mod paths, provide --world-size=<width>x<depth> for bounds-only operation",
                world_spec.wrp_filename))?
        };
        let mission_rel = if cfg.mission_template().is_empty() {
            "dayzOffline.chernarusplus"
        } else {
            cfg.mission_template()
        };
        let mapgrouppos_path = server_root
            .map(|root| root.join("mpmissions").join(mission_rel).join("mapgrouppos.xml"))
            .filter(|p| p.is_file())
            .or_else(|| {
                let p = cfg.mission_dir().join("mapgrouppos.xml");
                p.is_file().then_some(p)
            });
        let (static_building_doors, static_building_colliders) = source
            .as_deref()
            .filter(|path| {
                path.extension()
                    .is_some_and(|e| e.eq_ignore_ascii_case("pbo"))
            })
            .and_then(|path| {
                let groups = mapgrouppos_path.as_ref()
                    .and_then(|p| std::fs::read_to_string(p).ok())
                    .map(|xml| dayz_world::parse_mapgrouppos_xml(&xml))
                    .unwrap_or_default();
                StaticBuildingDoorIndex::load_from_world_pbo_with_placements(
                    path,
                    &world_spec.wrp_filename,
                    &roots,
                    groups,
                )
                .inspect_err(|e| eprintln!("[world] static placement load failed: {e}"))
                .ok()
            })
            .unwrap_or_else(|| {
                (
                    StaticBuildingDoorIndex::empty(),
                    StaticBuildingColliderIndex::empty(),
                )
            });
        let mut coord = Self::new(scan_res.engine, cfg.spawn_points().clone(), terrain.clone());
        coord.world_name = world_spec.world_name.clone();
        coord.bounds = bounds;
        coord.static_building_doors = static_building_doors;
        coord.static_building_colliders = static_building_colliders;
        if !synthetic_props_enabled {
            let mut live_world =
                WorldReplicationRuntime::new(MIN_SERVER_STATE_FOR_CREATE, LIVE_BUBBLE_RADIUS)
                    .expect("live bubble parameters are valid");
            if let Some(tf) = terrain {
                live_world = live_world.with_terrain(tf);
            }
            coord.world_runtime = live_world;
            coord.creature_ai = CreatureAiWorld::new(LIVE_INITIAL_CREATURES * 2);
            coord.zombie_zones =
                collect_zombie_territory_zones(cfg.zombie_territories(), coord.terrain.as_ref());
            coord.survival_engine = SurvivalEngine::new(SurvivalConfig {
                base_energy_burn_per_sec: 0.20,
                base_water_burn_per_sec: 0.25,
                ..SurvivalConfig::default()
            });
        }
        if !coord.static_building_doors.is_empty() {
            let obstacles: Vec<([f32; 2], f32)> = coord
                .static_building_doors
                .iter_instances()
                .map(|inst| {
                    let cls = coord
                        .static_building_doors
                        .get_building(inst.object_id)
                        .map(|(_, m)| m.class_name.to_ascii_lowercase())
                        .unwrap_or_default();
                    let radius = if cls.contains("shed")
                        || cls.contains("kiosk")
                        || cls.contains("shack")
                        || cls.contains("toilet")
                        || cls.contains("garage")
                        || cls.contains("misc")
                        || cls.contains("out_house")
                        || cls.contains("booth")
                    {
                        2.0
                    } else {
                        3.0
                    };
                    ([inst.position[0], inst.position[2]], radius)
                })
                .collect();
            coord.creature_ai.set_obstacles(obstacles);
        }
        coord
            .creature_ai
            .set_static_colliders(coord.static_building_colliders.clone());
        if let Some(nav) = roots.iter().find_map(|root| {
            DetourNavMesh::open_from_server_root(
                root,
                &world_spec.world_name,
                Some(cfg.persistence_dir()),
            )
            .ok()
            .flatten()
        }) {
            coord.navmesh_loaded = true;
            coord.navmesh_tiles = nav.indexed_tile_count();
            coord.creature_ai.set_navmesh(nav);
        }
        coord.pbo_config = scan_res.config;
        coord.sig_ver_required = sig_ver;
        coord.server_name = cfg.hostname().to_owned();
        coord.mission_name = cfg.mission_template().to_owned();
        coord.client_mods = cfg.mods().to_vec();
        coord.server_mods = cfg.server_mods().to_vec();
        coord.mods_loaded = scan_res.mods_loaded;
        coord.client_mods_meta = scan_res.client_mods_meta;
        coord.mod_cfg_patches_addons = scan_res.client_cfg_patches_addons;
        coord.init_modded_enforce_vm(cfg, server_root, &scan_res.loaded_mods);
        coord.access_control = cfg.access_control().clone();
        coord.enable_whitelist = cfg.enable_whitelist();
        coord.max_ping_ms = cfg.max_ping();
        coord.message_scheduler = build_scheduler_from_config(cfg);
        coord.players_db = Some(players_db);
        if let Some(path) = server_root
            .map(|root| root.join("dta/scripts.pbo"))
            .filter(|p| p.is_file())
        {
            if let Some(catalog) = dayz_enforce::crafting::RecipeCatalog::load(&path) {
                eprintln!(
                    "Crafting has rules for {} of {} installed registrations",
                    catalog.supported(), catalog.registrations()
                );
                coord.recipes = catalog;
            } else {
                eprintln!("Cannot read recipe registrations, disabling world crafting");
                coord.recipes = dayz_enforce::crafting::RecipeCatalog::disabled();
            }
        }
        coord.world_store = world_store;
        coord.weather_config = cfg.weather_config().clone();
        coord.environment = environment_from_dedicated_config(cfg);
        coord.environment_sync_enabled = true;
        let ac_cfg = cfg.anti_cheat();
        let mut ac_policy = AntiCheatPolicy {
            max_reach_meters: ac_cfg.max_reach_meters,
            max_speed_slack: ac_cfg.max_speed_slack,
            kick_threshold: ac_cfg.kick_threshold,
            ..Default::default()
        };
        ac_policy.world_bounds.max_x = coord.bounds.max_x + 250.0;
        ac_policy.world_bounds.max_z = coord.bounds.max_z + 250.0;
        coord.anti_cheat_enabled = ac_cfg.enabled;
        coord.movement_validator = MovementValidator::new(ac_policy);
        coord.combat_validator = CombatValidator::new(CombatValidationPolicy {
            max_melee_range_m: cfg.max_melee_range_m(),
            max_firearm_range_m: cfg.max_firearm_range_m(),
            min_shot_interval_ms: u64::from(cfg.min_shot_interval_ms()),
            min_melee_interval_ms: 0,
            enable_los_check: cfg.enable_los_check(),
        });
        coord.gameplay_rpc = GameplayRpcHandler::with_anti_cheat_policy(ac_policy);
        coord.von_relay = VonRelayEngine::with_capacity(
            cfg.max_players().clamp(1, 120) as usize,
            VonRelayConfig {
                disable_von: cfg.disable_von(),
                von_codec_quality: cfg.von_codec_quality(),
                ..Default::default()
            },
        );
        let item_rotation_flags: HashMap<String, u32> = roots
            .iter()
            .flat_map(|r| [r.join("addons"), r.join("Addons")])
            .find(|p| p.is_dir())
            .map(|dir| dayz_world::load_item_rotation_flags(&dir))
            .unwrap_or_default();
        let restore_res = spawn_ce_world_objects_with_restore(
            cfg.types_db(),
            Some(cfg),
            coord.terrain.as_ref(),
            &mut coord.world_runtime,
            coord.world_store.as_mut(),
            mapgrouppos_path.as_deref(),
            !synthetic_props_enabled,
            !coord.static_building_doors.is_empty(),
            &coord.world_name,
            coord.bounds,
            (!item_rotation_flags.is_empty()).then_some(&item_rotation_flags),
            0,
        );
        coord.ce_loot_spawner = restore_res.ce_spawner;
        coord.item_rotation_flags = item_rotation_flags;
        let restored = super::door_storage::restore_doors(
            &coord.static_building_doors,
            &coord.static_building_colliders,
            restore_res.restored_static_doors,
            &restore_res.restored_door_positions,
        );
        coord.static_door_states = restored.states;
        coord.open_door_positions = restored.open;
        coord.closed_door_positions = restored.closed;
        coord.refresh_door_navigation();
        coord.restore_persisted_gameplay_states(&restore_res.persisted_to_live);
        coord.spawnable_types = cfg.spawnable_types().clone();
        coord.mission_economy = cfg.mission_economy().clone();
        coord.ce_quantity_ranges = cfg
            .types_db()
            .entries()
            .iter()
            .filter(|ty| ty.quantmin >= 0)
            .map(|ty| (ty.name.clone(), (ty.quantmin, ty.quantmax)))
            .collect();
        if let Some(spawner) = coord.ce_loot_spawner.as_mut() {
            let mission = &coord.mission_economy;
            spawner.restock_limit = mission.global("RespawnLimit", f32::MAX) as usize;
            spawner.restock_type_limit = mission.global("RespawnTypes", f32::MAX) as usize;
        }
        let restored: HashSet<_> = restore_res
            .persisted_to_live
            .values()
            .map(|v| v.0)
            .collect();
        let ground_items: Vec<_> = coord
            .world_runtime
            .registry()
            .iter_active()
            .filter(|o| o.kind == EntityKind::Item && o.parent_net_id.is_none())
            .map(|o| o.net_id)
            .collect();
        for id in ground_items {
            if !restored.contains(&id) {
                coord.initialize_ce_item(id, 0);
            } else {
                if let Some(obj) = coord.world_runtime.registry().get(id)
                    && dayz_world::replication_wire::is_magazine_item_class(&obj.shape)
                    && !coord.magazine_ammo.contains_key(&id)
                {
                    let shape = obj.shape.clone();
                    let is_ammo = shape.trim().to_ascii_lowercase().starts_with("ammo_");
                    let count = if is_ammo {
                        Self::default_ammo_or_mag_capacity(&shape)
                    } else {
                        0
                    };
                    let hp = coord.item_health.get(&id).copied().unwrap_or(100.0);
                    coord.magazine_ammo.insert(id, count);
                    if let Some(bullet) =
                        dayz_world::replication_wire::bullet_classname_for_magazine_or_ammo(&shape)
                    {
                        let _ = coord.world_runtime.set_magazine_ammo_sync(
                            id,
                            count,
                            bullet,
                            ((100.0 - hp) / 100.0).clamp(0.0, 1.0),
                            0,
                        );
                    }
                }
                if let Some(&saved_id) = coord.ce_persisted_ids.get(&id) {
                    // Dynamic loot restores its root state separately. Recreate configured
                    // children with a stable seed, without re-rolling the root's condition.
                    coord.attach_ce_children(id, saved_id, 0);
                }
            }
        }
        if !coord.spawnable_types.is_empty() {
            let vehicle_candidates: Vec<_> = coord
                .world_runtime
                .registry()
                .iter_active()
                .filter(|o| {
                    o.kind == EntityKind::Vehicle && coord.spawnable_types.get(&o.shape).is_some()
                })
                .map(|o| o.net_id)
                .collect();
            for veh_nid in vehicle_candidates {
                if !restored.contains(&veh_nid)
                    && let Some(v) = equip_vehicle_from_spawnable_types(
                        &mut coord.world_runtime,
                        coord.world_store.as_mut(),
                        veh_nid,
                        &coord.spawnable_types,
                        0,
                    )
                {
                    let veh_oid = v.object_id;
                    coord.vehicles.insert(veh_nid, v);
                    coord.vehicle_by_object_id.insert(veh_oid, veh_nid);
                    coord.persist_vehicle_state(veh_nid);
                }
            }
        }
        if !synthetic_props_enabled {
            coord.dynamic_events = EventScheduler::new(cfg.events_config(), cfg.types_db());
            coord.tick_dynamic_events(0);
        }
        coord.world_objects_persisted = coord
            .world_store
            .as_ref()
            .map_or(0, |s| s.len() as u64);
        let max_creatures = if synthetic_props_enabled {
            MAX_INITIAL_CREATURES
        } else {
            // In live mode, infected are spawned dynamically around active players from `zombie_zones`.
            64
        };
        let spawned_creatures = if synthetic_props_enabled || coord.zombie_zones.is_empty() {
            seed_creatures_into_world(
                cfg,
                coord.bounds,
                coord.terrain.as_ref(),
                &mut coord.creature_ai,
                &mut coord.world_runtime,
                &mut coord.creature_by_object_id,
                &mut coord.creature_by_net_id,
                max_creatures,
                0,
            )
        } else {
            seed_wildlife_into_world(
                cfg,
                coord.bounds,
                coord.terrain.as_ref(),
                &mut coord.creature_ai,
                &mut coord.world_runtime,
                &mut coord.creature_by_object_id,
                &mut coord.creature_by_net_id,
                48,
                0,
            )
        };
        coord.creatures_spawned = spawned_creatures as u64;
        for agent in coord.creature_ai.agents() {
            if let Some(net_id) = agent.net_id
                && let Some(obj) = coord.world_runtime.registry().get(net_id)
            {
                coord.creature_bindings.insert(agent.id, (net_id, obj.object_id));
            }
        }
        coord.synthetic_props_enabled = synthetic_props_enabled;
        if synthetic_props_enabled {
            let (default_spawn, _) = coord.select_spawn_coords(1);
            coord.ensure_interactive_props_near(default_spawn);
        }
        Ok(coord)
    }

    fn init_modded_enforce_vm(
        &mut self,
        cfg: &DedicatedServerConfig,
        server_root: Option<&Path>,
        loaded_mods: &[LoadedModSummary],
    ) {
        let bundle = mod_loader::assemble_mod_script_bundle(
            cfg,
            server_root,
            loaded_mods,
            &ScriptExtractLimits::default(),
        );
        let (prog, used_disk_init_c) = mod_loader::compile_mod_script_bundle(&bundle);
        self.has_disk_init_c = used_disk_init_c;
        self.has_enforce_on_update = mod_loader::program_has_on_update(&prog);
        self.enforce_program = prog;
        self.mod_rpc_router = mod_loader::build_mod_rpc_router(cfg);

        let ce_files: u64 = cfg
            .economy_core()
            .ce_folders
            .iter()
            .map(|f| f.files.len() as u64)
            .sum();
        let types_overlays = cfg.economy_core().files_of_type(CeFileType::Types).len() as u64;
        self.economy_overrides_loaded = ce_files.max(types_overlays);

        let mission_path = format!("mpmissions\\{}", cfg.mission_template());
        let executed = mod_loader::initialize_mod_vm(
            &self.enforce_program,
            &mut self.enforce_vm,
            &mut self.enforce_ctx,
            &mut self.mod_rpc_router,
            &mission_path,
        );
        self.enforce_hooks_executed += executed;
    }

    fn run_enforce_hook(&mut self, method_name: &str, player_uid: Option<&str>) -> bool {
        if let Some(uid) = player_uid {
            self.enforce_ctx.player_uid = uid.to_owned();
        }
        self.enforce_ctx.starting_inventory.clear();
        self.enforce_ctx.emitted_cf_rpcs.clear();
        let Ok(out) =
            self.enforce_vm
                .run_mission_hook(&self.enforce_program, method_name, &mut self.enforce_ctx)
        else {
            return false;
        };
        if out.executed_layers > 0 {
            self.enforce_hooks_executed += 1;
            true
        } else {
            false
        }
    }

    pub(super) fn total_anticheat_violations(&self) -> u64 {
        self.movement_validator
            .telemetry()
            .violations_total
            .saturating_add(self.gameplay_rpc.anti_cheat_telemetry().violations_total)
            .saturating_add(self.combat_anticheat_denials)
    }

    fn snap_pos_to_terrain(&self, x: f32, fallback_y: f32, z: f32) -> [f32; 3] {
        let y = self
            .terrain
            .as_ref()
            .and_then(|t| t.height_at(x, z).ok())
            .filter(|v| v.is_finite())
            .unwrap_or(fallback_y);
        [x, y, z]
    }

    /// Keep both `CharacterSim` and `CharacterRecord` poses aligned for door/inventory reach checks.
    fn sync_mission_player_pose(&mut self, uid: &str, pos: [f32; 3], yaw: Option<f32>) {
        let vec = Vec3::new(pos[0], pos[1], pos[2]);
        if let Some(sim) = self.enforce_mission.player_sim_mut(uid) {
            sim.position = vec;
            if let Some(y) = yaw {
                sim.yaw = y;
            }
        }
        if let Some(rec) = self.enforce_mission.player_mut(uid) {
            rec.position = vec;
            if let Some(y) = yaw {
                rec.yaw = y;
            }
        }
    }

    fn spawn_grounded_creature(
        &mut self,
        classname: &str,
        pos: [f32; 3],
        patrol_radius: f32,
        now_ms: u64,
    ) -> Option<(NetId, u64, u64)> {
        let mut snapped = self.snap_pos_to_terrain(pos[0], pos[1], pos[2]);
        if let Some(nm) = self.creature_ai.navmesh() {
            let closed_doors = self.creature_ai.closed_doors();
            let open_doors = self.creature_ai.open_doors();
            if let Some((_, nav_pos, poly_area)) = nm
                .find_nearest_poly_with_doors(snapped, [2.0, 6.0, 2.0], closed_doors, open_doors)
                .or_else(|| {
                    nm.find_nearest_poly_with_doors(
                        snapped,
                        [8.0, 6.0, 8.0],
                        closed_doors,
                        open_doors,
                    )
                })
            {
                snapped = [
                    nav_pos[0],
                    resolve_nav_surface_y(
                        nav_pos[0],
                        nav_pos[2],
                        nav_pos[1],
                        poly_area,
                        self.terrain.as_ref(),
                    ),
                    nav_pos[2],
                ];
            }
        }
        let agent_id = self.creature_ai.spawn_agent(
            CreatureKind::Infected,
            classname,
            snapped,
            patrol_radius,
            self.terrain.as_ref(),
        )?;
        let yaw = self
            .creature_ai
            .agent(agent_id)
            .map_or(0.0, |a| a.yaw_radians);
        let Ok(net_id) = self.world_runtime.spawn_world_object(
            NetworkObjectSpec {
                kind: EntityKind::DayZCreature,
                shape: classname.to_owned(),
                position: snapped,
                orientation: yaw_to_mat3(yaw),
                scale: 1.0,
                parent_net_id: None,
                local: false,
                initial_flags: 0,
            },
            now_ms,
        ) else {
            return None;
        };
        let object_id = self.world_runtime.registry().get(net_id)?.object_id;
        self.creature_ai.bind_net_id(agent_id, net_id);
        self.creature_by_net_id.insert(net_id, agent_id);
        self.creature_by_object_id.insert(object_id, agent_id);
        self.creature_bindings.insert(agent_id, (net_id, object_id));
        self.creatures_spawned += 1;
        self.force_replication_refresh = true;
        Some((net_id, object_id, agent_id))
    }

    fn ensure_nearby_creatures_near(&mut self, anchor: [f32; 3], now_ms: u64) {
        let nearby_alive = self
            .creature_ai
            .agents()
            .iter()
            .filter(|agent| {
                if !agent.alive || agent.net_id.is_none() {
                    return false;
                }
                let dx = agent.position[0] - anchor[0];
                let dz = agent.position[2] - anchor[2];
                dx * dx + dz * dz <= 900.0
            })
            .count();
        if nearby_alive >= 2 {
            return;
        }
        // Keep 2 grounded infected 13.5-17.5m away on varied clear flanks around anchor
        // (keeping clear of sample_building at anchor + [5, 0, 5] and avoiding single-point corpse stacking).
        let needed = 2 - nearby_alive;
        let classes = ["ZmbM_CitizenASkinny_Blue", "ZmbM_PatrolNormal_PautRev"];
        for (slot, classname) in classes.into_iter().take(needed).enumerate() {
            let seq = self.creatures_spawned.wrapping_add(slot as u64);
            let angle = (seq as f32) * 2.399_963;
            let radius = 13.5 + ((seq % 5) as f32) * 1.0;
            let mut sx = anchor[0] + angle.cos() * radius;
            let mut sz = anchor[2] + angle.sin() * radius;
            let bldg = [anchor[0] + 5.0, anchor[2] + 5.0];
            if (sx - bldg[0]).hypot(sz - bldg[1]) < 6.0 {
                let opp = angle + std::f32::consts::PI;
                sx = anchor[0] + opp.cos() * radius;
                sz = anchor[2] + opp.sin() * radius;
            }
            let _ = self.spawn_grounded_creature(classname, [sx, anchor[1], sz], 10.0, now_ms);
        }
    }

    fn ensure_interactive_props_near(&mut self, anchor: [f32; 3]) {
        let now_ms = self.elapsed_ms();
        self.ensure_nearby_creatures_near(anchor, now_ms);
        if let Some((_, _, pos)) = self.sample_building {
            let dx = pos[0] - anchor[0];
            let dz = pos[2] - anchor[2];
            if dx * dx + dz * dz <= 400.0 {
                return;
            }
        }
        let b_pos = self.snap_pos_to_terrain(anchor[0] + 5.0, anchor[1], anchor[2] + 5.0);
        let identity = [1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0];
        if let Ok((bldg_net_id, _)) = self.world_runtime.spawn_building(
            b_pos,
            identity,
            "Land_House_1W01",
            vec![BuildingDoorState::closed(false), BuildingDoorState::closed(false)],
            now_ms,
        ) && let Some(obj) = self.world_runtime.registry().get(bldg_net_id)
        {
            let bldg_oid = obj.object_id;
            self.building_object_to_net.insert(bldg_oid, bldg_net_id);
            self.gameplay_rpc.register_building(BuildingState::new(
                bldg_net_id.raw(),
                Vec3::new(b_pos[0], b_pos[1], b_pos[2]),
                2,
            ));
            self.sample_building = Some((bldg_net_id, bldg_oid, b_pos));
        }

        let item_pos = self.snap_pos_to_terrain(anchor[0] + 4.5, anchor[1], anchor[2] + 4.5);
        if let Ok(item_net_id) = self.world_runtime.spawn_world_object(
            NetworkObjectSpec {
                kind: EntityKind::Item,
                shape: "BandageDressing".to_owned(),
                position: item_pos,
                orientation: identity,
                scale: 1.0,
                parent_net_id: None,
                local: false,
                initial_flags: 0,
            },
            now_ms,
        ) && let Some(obj) = self.world_runtime.registry().get(item_net_id)
        {
            let item_oid = obj.object_id;
            self.gameplay_rpc.register_ground_item(GroundItemEntry {
                object_net_id: item_net_id.raw(),
                classname: "BandageDressing".to_owned(),
                position: Vec3::new(item_pos[0], item_pos[1], item_pos[2]),
                health01: 1.0,
            });
            self.sample_loot = Some((item_net_id, item_oid, item_pos));
        }
        self.force_replication_refresh = true;
    }

    pub(super) fn set_synthetic_peers(&mut self, count: usize) {
        let count = count.min(120);
        let (base_anchor, _) = self.select_spawn_coords(0x5A7E_0001);
        self.ensure_interactive_props_near(base_anchor);
        let now_ms = self.elapsed_ms();
        if let Some((_, _, b_pos)) = self.sample_building {
            let synced_anchor = [b_pos[0] - 5.0, b_pos[1], b_pos[2] - 5.0];
            while self.synthetic_peers.len() < count {
                let idx = self.synthetic_peers.len();
                let dpnid = SYNTHETIC_BASE_DPNID + idx as u32;
                let uid = format!("uid-synth-{idx}");
                let name = format!("SurvivorSynth{idx}");
                let angle = (idx as f32) * 0.75;
                let pos = self.snap_pos_to_terrain(
                    synced_anchor[0] + 5.0 + 3.0 * angle.cos(),
                    synced_anchor[1],
                    synced_anchor[2] + 5.0 + 3.0 * angle.sin(),
                );
                let identity = PlayerIdentity::new(&uid, u64::from(dpnid), &name);
                let _ = self.enforce_mission.create_character(CharacterCreateRequest::new(
                    identity.clone(),
                    Vec3::new(pos[0], pos[1], pos[2]),
                    0.0,
                ));
                let _ = self.enforce_mission.starting_equip_setup(&uid, false);
                let _ = self.enforce_mission.on_client_ready(&identity);
                let _ = self.world_runtime.register_client(dpnid);
                if let Ok(spawned) = self.world_runtime.spawn_player(
                    dpnid,
                    PlayerSpawnRequest {
                        full_name: name.clone(),
                        face: "SurvivorM_Mirek".to_owned(),
                        position: pos,
                        yaw_radians: 0.0,
                        stance: 0,
                        snap_to_terrain: true,
                    },
                    now_ms,
                ) {
                    self.von_relay.register_peer(dpnid, spawned.position);
                    self.movement_validator
                        .register_player(u64::from(dpnid), spawned.position);
                    self.object_id_to_dpnid
                        .insert(spawned.object_id, dpnid as i32);
                    self.synthetic_peers.push(SyntheticCompanionPeer {
                        dpnid,
                        uid,
                        object_id: spawned.object_id,
                        anchor_pos: synced_anchor,
                        pos: spawned.position,
                        angle_rad: angle,
                        holding_loot: false,
                    });
                } else {
                    break;
                }
            }
        }
        self.force_replication_refresh = true;
    }

    fn relocate_companions_near_anchor(&mut self, anchor: [f32; 3]) {
        if self.synthetic_peers.is_empty()
            && (!self.synthetic_props_enabled
                || (self.sample_building.is_none() && self.creatures_spawned == 0))
        {
            return;
        }
        self.ensure_interactive_props_near(anchor);
        let b_pos = self
            .sample_building
            .map(|(_, _, p)| p)
            .unwrap_or([anchor[0] + 5.0, anchor[1], anchor[2] + 5.0]);
        let synced_anchor = [b_pos[0] - 5.0, b_pos[1], b_pos[2] - 5.0];
        let now_ms = self.elapsed_ms();
        let coords: Vec<(u32, String, [f32; 3], f32)> = self
            .synthetic_peers
            .iter()
            .enumerate()
            .filter_map(|(idx, peer)| {
                let dx = peer.pos[0] - b_pos[0];
                let dz = peer.pos[2] - b_pos[2];
                if dx * dx + dz * dz <= 16.0 {
                    return None;
                }
                let angle = (idx as f32) * 0.75;
                let target = self.snap_pos_to_terrain(
                    synced_anchor[0] + 5.0 + 3.0 * angle.cos(),
                    synced_anchor[1],
                    synced_anchor[2] + 5.0 + 3.0 * angle.sin(),
                );
                Some((peer.dpnid, peer.uid.clone(), target, angle))
            })
            .collect();
        for (dpnid, uid, pos, angle) in coords {
            if let Some(peer) = self.synthetic_peers.iter_mut().find(|p| p.dpnid == dpnid) {
                peer.anchor_pos = synced_anchor;
                peer.pos = pos;
                peer.angle_rad = angle;
                let _ = self.world_runtime.update_player_state(dpnid, pos, 0.0, 0, now_ms);
                self.von_relay.update_peer_position(dpnid, pos);
                self.movement_validator.register_player(u64::from(dpnid), pos);
                self.sync_mission_player_pose(&uid, pos, None);
                self.force_replication_refresh = true;
            }
        }
    }

    pub(super) fn elapsed_ms(&self) -> u64 {
        self.started_at.elapsed().as_millis().min(u64::MAX as u128) as u64
    }

    pub(super) fn elapsed_us(&self) -> u64 {
        self.started_at.elapsed().as_micros().min(u64::MAX as u128) as u64
    }

    pub(super) fn active_player_count(&self) -> u8 {
        self.sessions
            .values()
            .filter(|s| s.client_state >= 6)
            .count()
            .min(u8::MAX as usize) as u8
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub(super) fn evaluate_content_verdict(
        &self,
        manifest: Option<&PboManifestMessage>,
    ) -> (ContentVerdict, &'static str, usize) {
        let Some(engine) = self.pbo_engine.as_ref() else {
            return (
                ContentVerdict::Rejected { code: 0x70 },
                "catalog_unavailable_denied",
                0,
            );
        };
        if engine.catalog().is_empty() {
            return (
                ContentVerdict::Rejected { code: 0x70 },
                "catalog_empty_denied",
                0,
            );
        }
        if let Some(client_manifest) = manifest {
            let outcome = engine.evaluate_manifest(client_manifest);
            if outcome.approved {
                return (
                    ContentVerdict::Approved,
                    "manifest_approved",
                    outcome.verified_count,
                );
            }
            return (
                ContentVerdict::Rejected {
                    code: outcome.status as u32,
                },
                "manifest_denied",
                outcome.mismatches.len(),
            );
        }
        if self.sig_ver_required == 0 {
            return (
                ContentVerdict::Approved,
                "catalog_verified_sig0",
                engine.catalog().len(),
            );
        }
        (
            ContentVerdict::Rejected { code: 0x71 },
            "manifest_required_denied",
            0,
        )
    }

    pub(super) fn is_identity_banned(&self, steam_id: u64, uid: &str) -> bool {
        let steam_str = steam_id.to_string();
        self.access_control.is_banned(&steam_str) || self.access_control.is_banned(uid)
    }

    pub(super) fn is_identity_whitelisted(&self, steam_id: u64, uid: &str) -> bool {
        if !self.enable_whitelist {
            return true;
        }
        let steam_str = steam_id.to_string();
        self.access_control.is_whitelisted(&steam_str)
            || self.access_control.is_whitelisted(uid)
    }

    pub(super) fn try_advance_post_auth_admission<
        I: DatagramIo,
        N: ControlNotifier,
        A: MissAdmissionPolicy + RetireCommittedAdmission,
        C: ProcessedServices,
    >(
        &mut self,
        server: &mut ServerInputRuntime<I, N, A, C>,
        session: SessionId,
        source: Option<SocketAddr>,
        journal: &Journal,
    ) {
        let Some(auth_req) = server.active_auth_request_details(session) else {
            return;
        };
        let Some((dpid, steam_id, uid, name)) = server.pending_stage4_identity_summary(session)
        else {
            return;
        };

        if !server.is_session_admitted(session) {
            if self.is_identity_banned(steam_id, &uid) {
                self.bans_enforced += 1;
                let now_ms = self.elapsed_ms();
                self.admin_audit.record(
                    now_ms,
                    AdminActionKind::BanReject,
                    "admission",
                    Some(uid.as_str()),
                    None,
                    "banned player denied",
                );
                let _ = server.apply_content_verdict(ContentVerdictEvent {
                    session: auth_req.session,
                    local_key: auth_req.local_key,
                    expected_steam_id: auth_req.expected_steam_id,
                    request_id: auth_req.request_id,
                    verdict: ContentVerdict::Rejected { code: 0x70 },
                });
                record(
                    journal,
                    Event {
                        stage: "acl_ban_rejected",
                        length: 0,
                        source,
                        sha256: None,
                        classification: Some("ban_txt_denied"),
                        matched_header: None,
                    },
                );
                let _ = server.disconnect(session);
                self.on_session_disconnected(session);
                return;
            }
            if self.server_locked {
                let _ = server.apply_content_verdict(ContentVerdictEvent {
                    session: auth_req.session,
                    local_key: auth_req.local_key,
                    expected_steam_id: auth_req.expected_steam_id,
                    request_id: auth_req.request_id,
                    verdict: ContentVerdict::Rejected { code: 0x70 },
                });
                record(
                    journal,
                    Event {
                        stage: "server_locked_rejected",
                        length: 0,
                        source,
                        sha256: None,
                        classification: Some("server_locked"),
                        matched_header: None,
                    },
                );
                let _ = server.disconnect(session);
                self.on_session_disconnected(session);
                return;
            }
            if !self.is_identity_whitelisted(steam_id, &uid) {
                self.whitelist_rejections += 1;
                let now_ms = self.elapsed_ms();
                self.admin_audit.record(
                    now_ms,
                    AdminActionKind::WhitelistReject,
                    "admission",
                    Some(uid.as_str()),
                    None,
                    "non-whitelisted player denied",
                );
                let _ = server.apply_content_verdict(ContentVerdictEvent {
                    session: auth_req.session,
                    local_key: auth_req.local_key,
                    expected_steam_id: auth_req.expected_steam_id,
                    request_id: auth_req.request_id,
                    verdict: ContentVerdict::Rejected { code: 0x70 },
                });
                record(
                    journal,
                    Event {
                        stage: "acl_whitelist_rejected",
                        length: 0,
                        source,
                        sha256: None,
                        classification: Some("whitelist_txt_denied"),
                        matched_header: None,
                    },
                );
                let _ = server.disconnect(session);
                self.on_session_disconnected(session);
                return;
            }
            if self.sig_ver_required > 0
                && self.pbo_engine.as_ref().is_none_or(|e| e.catalog().is_empty())
            {
                self.pbo_verifications_rejected += 1;
                self.record_pbo_rejection(
                    0x70,
                    "server PBO catalog missing or empty with verifySignatures > 0",
                );
                let verdict = ContentVerdict::Rejected { code: 0x70 };
                record_verdict_event(
                    journal,
                    source,
                    "catalog_unavailable_denied",
                    0,
                    &verdict,
                    self.sig_ver_required,
                );
                let _ = server.apply_content_verdict(ContentVerdictEvent {
                    session: auth_req.session,
                    local_key: auth_req.local_key,
                    expected_steam_id: auth_req.expected_steam_id,
                    request_id: auth_req.request_id,
                    verdict,
                });
                let _ = server.disconnect(session);
                self.on_session_disconnected(session);
                return;
            }
            // Retail `1.30.164423` admits Steam+ACL immediately and drives PBO Ch0+Ch1 async at
            // `ClientState = 3`, gating final world spawn (`CreateDayZPlayer`) on `is_approved()`.
            let catalog_count = self.pbo_engine.as_ref().map_or(0, |e| e.catalog().len());
            let verdict = ContentVerdict::Approved;
            let verdict_class = if self.sig_ver_required > 0 {
                "steam_acl_admitted_pending_pbo"
            } else {
                "catalog_verified_sig0"
            };
            record_verdict_event(
                journal,
                source,
                verdict_class,
                catalog_count,
                &verdict,
                self.sig_ver_required,
            );
            let _ = server.apply_content_verdict(ContentVerdictEvent {
                session: auth_req.session,
                local_key: auth_req.local_key,
                expected_steam_id: auth_req.expected_steam_id,
                request_id: auth_req.request_id,
                verdict,
            });
            let _ = server.try_complete_admission(session);
        }
        if !server.is_session_admitted(session) {
            return;
        }
        let now = self.elapsed_ms();
        if let Some(be) = self.battleye.as_mut() {
            let registered = matches!(
                server.session_peer(session),
                Some(SocketAddr::V4(peer)) if be.register(auth_req, peer, &name, now)
            );
            if !registered {
                self.reject_protection(server, session, "registration_failed", journal);
                return;
            }
        }
        if let Ok(Some((bytes, sent_state))) =
                server.try_send_stage4_identity_and_server_state(session, self.server_state)
        {
            record(
                journal,
                Event {
                    stage: "stage4_identity_echo_sent",
                    length: bytes,
                    source,
                    sha256: None,
                    classification: Some("create_identity_echo_and_server_state"),
                    matched_header: Some(serde_json::json!({
                        "server_state": sent_state,
                    })),
                },
            );
            self.ensure_pbo_challenge_started(server, session, dpid, source, journal);
        }
    }

    fn record_pbo_rejection(&mut self, code: u32, reason: impl Into<String>) {
        self.last_pbo_reject_code = Some(code);
        self.last_pbo_reject_reason = Some(reason.into());
    }

    fn ensure_pbo_challenge_started<
        I: DatagramIo,
        N: ControlNotifier,
        A: MissAdmissionPolicy + RetireCommittedAdmission,
        C: ProcessedServices,
    >(
        &mut self,
        server: &mut ServerInputRuntime<I, N, A, C>,
        session: SessionId,
        dpid: i32,
        source: Option<SocketAddr>,
        journal: &Journal,
    ) {
        if !server.is_session_admitted(session) || self.pbo_verifiers.contains_key(&session) {
            return;
        }
        let Some(engine) = self.pbo_engine.as_ref() else {
            if self.sig_ver_required > 0 {
                self.reject_pbo_and_disconnect(
                    server,
                    session,
                    source,
                    0x70,
                    "server PBO engine unavailable at ClientState=3",
                    journal,
                );
            }
            return;
        };
        let mut verifier = PboSessionVerifier::new(engine.clone(), self.pbo_config.clone());
        let now_ms = self.elapsed_ms();
        match verifier.start(dpid.max(1) as u32, now_ms) {
            Ok(step) => {
                for frame in &step.outbound_frames {
                    let _ = server.send_reliable_game_message(session, frame);
                }
                if !step.outbound_frames.is_empty() {
                    record(
                        journal,
                        Event {
                            stage: "pbo_challenge_sent",
                            length: step.outbound_frames.iter().map(Vec::len).sum(),
                            source,
                            sha256: None,
                            classification: Some("ch0_and_ch1_phase_a_sent"),
                            matched_header: Some(serde_json::json!({
                                "frames": step.outbound_frames.len(),
                                "sig_ver": self.sig_ver_required,
                            })),
                        },
                    );
                }
                if let Some(PboSessionVerdict::Rejected { code, reason, .. }) = step.verdict {
                    self.reject_pbo_and_disconnect(server, session, source, code, reason, journal);
                    return;
                }
                self.pbo_verifiers.insert(session, verifier);
            }
            Err(err) => {
                if self.sig_ver_required > 0 {
                    self.reject_pbo_and_disconnect(
                        server,
                        session,
                        source,
                        0x70,
                        format!("PBO challenge start failed: {err}"),
                        journal,
                    );
                }
            }
        }
    }

    fn approved_for_spawn(&self, session: SessionId) -> Result<bool, (u32, String)> {
        if !self.protection_ready(session) {
            return Ok(false);
        }
        if self.sig_ver_required == 0 {
            if let Some(verifier) = self.pbo_verifiers.get(&session)
                && let Some(PboSessionVerdict::Rejected { code, reason, .. }) = verifier.verdict()
            {
                return Err((*code, reason.clone()));
            }
            return Ok(true);
        }
        match self.pbo_verifiers.get(&session) {
            Some(verifier) if verifier.is_approved() => Ok(true),
            Some(verifier) => match verifier.verdict() {
                Some(PboSessionVerdict::Rejected { code, reason, .. }) => {
                    Err((*code, reason.clone()))
                }
                _ => Ok(false),
            },
            None => Err((
                0x70,
                "missing PBO session verifier with verifySignatures > 0".to_owned(),
            )),
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn reject_pbo_and_disconnect<
        I: DatagramIo,
        N: ControlNotifier,
        A: MissAdmissionPolicy + RetireCommittedAdmission,
        C: ProcessedServices,
    >(
        &mut self,
        server: &mut ServerInputRuntime<I, N, A, C>,
        session: SessionId,
        source: Option<SocketAddr>,
        code: u32,
        reason: impl Into<String>,
        journal: &Journal,
    ) {
        let reason = reason.into();
        self.pbo_verifications_rejected += 1;
        self.record_pbo_rejection(code, reason.clone());
        record(
            journal,
            Event {
                stage: "pbo_session_rejected",
                length: 0,
                source,
                sha256: None,
                classification: Some("pbo_verdict_rejected"),
                matched_header: Some(serde_json::json!({
                    "code": code,
                    "reason": reason,
                })),
            },
        );
        let _ = server.disconnect(session);
        self.on_session_disconnected(session);
    }

    fn complete_world_spawn<
        I: DatagramIo,
        N: ControlNotifier,
        A: MissAdmissionPolicy + RetireCommittedAdmission,
        C: ProcessedServices,
    >(
        &mut self,
        server: &mut ServerInputRuntime<I, N, A, C>,
        session: SessionId,
        source: SocketAddr,
        journal: &Journal,
    ) {
        if self.server_state < 4 {
            self.server_state = 4;
        }
        let _ = server.send_stage4_server_state(session, 4);
        let c8 = ClientStateMessage { client_state: 8 }.encode();
        let _ = server.send_reliable_game_message(session, &c8);
        self.spawn_player_in_world(server, session, source, journal);
    }

    fn complete_world_entry_in_game<
        I: DatagramIo,
        N: ControlNotifier,
        A: MissAdmissionPolicy + RetireCommittedAdmission,
        C: ProcessedServices,
    >(
        &mut self,
        server: &mut ServerInputRuntime<I, N, A, C>,
        session: SessionId,
        source: SocketAddr,
        journal: &Journal,
    ) {
        let entry_now_ms = self.elapsed_ms();
        if let Some(sess) = self.sessions.get_mut(&session) {
            sess.source_addr = Some(source);
            if sess.on_connect_sent {
                return;
            }
            sess.spawn_protected_until_ms = entry_now_ms.saturating_add(5_000);
        }
        let entered = server.mark_stage4_world_entered(session, self.server_state);
        if entered.is_ok() {
            eprintln!(
                "[stage4] t={entry_now_ms}ms join_milestone session={session:?} stage=world_entered"
            );
            record(
                journal,
                Event {
                    stage: "client_entered_world",
                    length: 0,
                    source: Some(source),
                    sha256: None,
                    classification: Some("stage5_in_game"),
                    matched_header: None,
                },
            );
        }
        self.send_on_connect_messages(server, session, journal);
        let ready_uid = self.sessions.get(&session).map(|s| s.uid.clone());
        let _ = self.run_enforce_hook("OnClientReady", ready_uid.as_deref());
        if let Some(dpnid_u32) = server
            .pending_stage4_identity_summary(session)
            .map(|(dpnid, _, _, _)| dpnid.max(1) as u32)
            .or_else(|| self.sessions.get(&session).map(|s| s.dpnid.max(1) as u32))
        {
            self.world_runtime.set_client_replication_ready(dpnid_u32, true);
        }
        self.force_replication_refresh = true;
        let now_secs = (self.elapsed_ms() as f64) / 1000.0;
        let mut batches = core::mem::take(&mut self.replication_batches_buf);
        if self
            .world_runtime
            .tick_replication_parallel_into(now_secs, true, &mut batches)
            .is_ok()
        {
            self.dispatch_replication_batches(server, &mut batches, 9, false);
        }
        self.replication_batches_buf = batches;
        self.synced_doors.remove(&session);
        self.sync_static_doors_for_session(server, session);
        if let Some(p_oid) = self.sessions.get(&session).and_then(|s| s.world_object_id)
            && let Some(slots) = self.session_quickbar.get(&session)
        {
            let shortcuts: Vec<(u64, i32)> = slots
                .iter()
                .enumerate()
                .filter_map(|(idx, &oid)| (oid != 0).then_some((oid, idx as i32)))
                .collect();
            if !shortcuts.is_empty()
                && let Ok(pkt) = ReplicationMessage::ScriptRPC(
                    ScriptRpcMsg::init_set_quickbar(p_oid, &shortcuts),
                )
                .encode_framed()
            {
                let _ = server.send_reliable_game_message(session, &pkt);
            }
        }
    }

    fn select_spawn_coords(&self, steam_id: u64) -> ([f32; 3], f32) {
        let options = SpawnSelectOptions {
            bounds: Some(SpawnBounds {
                min_x: self.bounds.min_x,
                min_z: self.bounds.min_z,
                max_x: self.bounds.max_x,
                max_z: self.bounds.max_z,
            }),
            ..Default::default()
        };
        let selected = if let Some(terrain) = self.terrain.as_ref() {
            self.spawn_points
                .select_fresh_spawn_with_terrain(steam_id, &options, |x, z| {
                    terrain.sample_surface(x, z).ok().map(|s| SpawnTerrainProbe {
                        height: s.height,
                        slope_degrees: s.slope_degrees,
                    })
                })
                .or_else(|_| self.spawn_points.select_fresh_spawn(steam_id, &options))
        } else {
            self.spawn_points.select_fresh_spawn(steam_id, &options)
        };
        let (x, y, z) = match selected {
            Ok(pos) => {
                let y = self
                    .terrain
                    .as_ref()
                    .and_then(|t| t.height_at(pos.x, pos.z).ok())
                    .unwrap_or(pos.y);
                (pos.x, y, pos.z)
            }
            Err(_) => {
                let [x, y, z] = self.snap_pos_to_terrain(
                    self.bounds.width() * 0.5,
                    6.5,
                    self.bounds.depth() * 0.5,
                );
                (x, y, z)
            }
        };
        let yaw = ((steam_id % 628) as f32 / 100.0) - core::f32::consts::PI;
        ([x, y, z], yaw)
    }

    pub(super) fn prepare_character_for_session(
        &mut self,
        session: SessionId,
        dpid: i32,
        steam_id: u64,
        uid: &str,
        name: &str,
    ) -> ([f32; 3], f32, bool) {
        if let Some(existing) = self.sessions.get(&session) {
            return (existing.spawn_pos, existing.spawn_yaw, existing.new_character);
        }
        let identity = PlayerIdentity::new(uid, dpid.max(3) as u64, name);
        let fallback_spawn = self.select_spawn_coords(steam_id);
        let mut new_character = true;
        let (pos, yaw) = if let Some(db) = self.players_db.as_mut() {
            match self.enforce_mission.load_player_from_db(identity.clone(), db) {
                Ok(DbLoadPlayerResult::LoadedExisting { record, .. }) => {
                    new_character = false;
                    let _ = self.enforce_mission.on_client_ready(&identity);
                    ([record.position.x, record.position.y, record.position.z], record.yaw)
                }
                Ok(DbLoadPlayerResult::FreshSpawnRequired { db_id, .. }) => {
                    let (pos, yaw) = fallback_spawn;
                    if self
                        .enforce_mission
                        .create_character(CharacterCreateRequest::new(
                            identity.clone(),
                            Vec3::new(pos[0], pos[1], pos[2]),
                            yaw,
                        ))
                        .is_ok()
                    {
                        let _ = self.enforce_mission.starting_equip_setup(&identity.uid, false);
                        let _ = self.enforce_mission.on_client_ready(&identity);
                        if let Some(sim) = self.enforce_mission.player_sim_mut(&identity.uid) {
                            sim.db_player_id = Some(db_id);
                        }
                        let _ = self.enforce_mission.save_player_to_db(
                            &identity.uid,
                            db,
                            DEFAULT_SCRIPT_VERSION,
                        );
                        self.db_dirty = true;
                    }
                    (pos, yaw)
                }
                Err(_) => {
                    let (pos, yaw) = fallback_spawn;
                    let _ = self.create_ephemeral_character(&identity, pos, yaw);
                    (pos, yaw)
                }
            }
        } else {
            let (pos, yaw) = fallback_spawn;
            let _ = self.create_ephemeral_character(&identity, pos, yaw);
            (pos, yaw)
        };

        let (pos, yaw) =
            if self.bounds.contains(pos[0], pos[2]) && pos[1].is_finite() && yaw.is_finite() {
                (pos, yaw)
            } else {
                self.sync_mission_player_pose(uid, fallback_spawn.0, Some(fallback_spawn.1));
                self.db_dirty = true;
                fallback_spawn
            };
        let pos = if let Some(safe) = self
            .dynamic_events
            .safe_login(&self.mission_economy, pos, self.terrain.as_ref())
            .filter(|p| self.bounds.contains(p[0], p[2]))
        {
            self.sync_mission_player_pose(uid, safe, Some(yaw));
            self.db_dirty = true;
            safe
        } else {
            pos
        };
        self.dpnid_to_session.insert(dpid.max(1) as u32, session);
        self.uid_to_session.insert(uid.to_owned(), session);
        self.sessions.insert(
            session,
            ActivePlayerSession {
                session,
                dpnid: dpid,
                uid: uid.to_owned(),
                name: name.to_owned(),
                steam_id,
                world_net_id: None,
                world_object_id: None,
                spawn_pos: pos,
                spawn_yaw: yaw,
                has_authoritative_yaw: true,
                retail_reconciliation_client: false,
                new_character,
                client_state: 6,
                last_server_time_ms: self.elapsed_ms(),
                last_reconcile_ms: 0,
                weather_init_sent: false,
                logout_pending: false,
                stamina: MAX_STAMINA,
                armor: ArmorProfile::none(),
                activity: ActivityLevel::Idle,
                near_heat_source: false,
                heat_source_until_ms: 0,
                last_synced_health: 100.0,
                last_synced_blood: 5000.0,
                last_synced_shock: 0.0,
                last_synced_temp_c: 36.5,
                last_synced_stamina: -1.0,
                last_synced_hud_masks: [-1, -1],
                last_synced_unconscious: false,
                last_synced_broken_legs: 0,
                last_synced_bleeding_bits: 0,
                last_synced_modifier_mask: 0,
                source_addr: None,
                on_connect_sent: false,
                voice_level: 1,
                von_muted: false,
                raised_megaphone: None,
                last_input_ms: 0,
                spawn_protected_until_ms: 0,
                blocked_ids: HashSet::new(),
                muted_ids: HashSet::new(),
                action_state: PlayerActionState::Idle,
                climbing_ladder: false,
                ladder_anchor_pos: None,
                breath_remaining_secs: 25.0,
                udt_trace_count: 0,
                last_processed_input_ts: None,
                last_input_ack_ms: 0,
                sync_juncture_echo_log_count: 0,
                inputs_received: 0,
                client_sim_ready: false,
                first_playing_input_ms: None,
                first_playing_input_base_ts: None,
                seated_vehicle_oid: None,
                seated_seat_index: None,
                fall_peak_y: None,
                fall_descending_ticks: 0,
                speed_sample_pos: pos,
                speed_sample_ms: 0,
                measured_h_speed: 0.0,
                last_hud_resync_ms: 0,
                phase_c_ask_sent: false,
                god_mode: false,
                joined_at_ms: self.elapsed_ms(),
                inventory_dirty: true,
                last_client_pos: None,
                collider_clamp_streak: 0,
                ping_ms: 0,
                high_ping_since_ms: None,
            },
        );
        (pos, yaw, new_character)
    }

    fn create_ephemeral_character(
        &mut self,
        identity: &PlayerIdentity,
        pos: [f32; 3],
        yaw: f32,
    ) -> bool {
        if self.enforce_mission.player(&identity.uid).is_some() {
            return true;
        }
        if self
            .enforce_mission
            .create_character(CharacterCreateRequest::new(
                identity.clone(),
                Vec3::new(pos[0], pos[1], pos[2]),
                yaw,
            ))
            .is_ok()
        {
            let _ = self.enforce_mission.starting_equip_setup(&identity.uid, false);
            let _ = self.enforce_mission.on_client_ready(identity);
            true
        } else {
            false
        }
    }

    fn send_preload_sequence<I: DatagramIo, N: ControlNotifier, A: MissAdmissionPolicy, C: ProcessedServices>(
        &mut self,
        server: &mut ServerInputRuntime<I, N, A, C>,
        session: SessionId,
        source: SocketAddr,
        journal: &Journal,
    ) {
        let Some((dpid, steam_id, uid, name)) = server.pending_stage4_identity_summary(session) else {
            return;
        };
        let (pos, yaw, new_character) =
            self.prepare_character_for_session(session, dpid, steam_id, &uid, &name);
        let status = LoginStatusMessage {
            status: 0,
            data: String::new(),
        };
        let login_time = LoginTimeMessage {
            dpid,
            login_time: 0,
            status: 0,
            data: String::new(),
        };
        let preload = LoginPreloadMessage {
            dpid,
            position: pos,
            yaw,
            new_character,
            respawn: false,
            respawn_time: 0,
            server_version: self.target_build.to_owned(),
        };
        if let Ok(Some(bytes)) =
            server.send_stage4_login_sequence(session, &status, &login_time, &preload)
        {
            record(
                journal,
                Event {
                    stage: "login_preload_sent",
                    length: bytes,
                    source: Some(source),
                    sha256: None,
                    classification: Some("login_status_time_preload"),
                    matched_header: None,
                },
            );
        }
    }

    fn spawn_player_in_world<I: DatagramIo, N: ControlNotifier, A: MissAdmissionPolicy, C: ProcessedServices>(
        &mut self,
        server: &mut ServerInputRuntime<I, N, A, C>,
        session: SessionId,
        source: SocketAddr,
        journal: &Journal,
    ) {
        if !matches!(self.approved_for_spawn(session), Ok(true)) {
            return;
        }
        let Some((dpid, steam_id, uid, name)) = server.pending_stage4_identity_summary(session) else {
            return;
        };
        let (pos, yaw, _) = self.prepare_character_for_session(session, dpid, steam_id, &uid, &name);
        let dpnid_u32 = dpid.max(1) as u32;
        if self.world_runtime.client_bubble(dpnid_u32).is_none() {
            let _ = self.world_runtime.register_client(dpnid_u32);
        }
        if !self.sessions.get(&session).is_some_and(|s| s.client_state >= 9) {
            self.world_runtime.set_client_replication_ready(dpnid_u32, false);
        }
        let already_spawned = self
            .sessions
            .get(&session)
            .is_some_and(|s| s.world_object_id.is_some());
        if already_spawned {
            return;
        }
        let now_ms = self.elapsed_ms();
        let spawn_req = PlayerSpawnRequest {
            full_name: name,
            face: "SurvivorM_Mirek".to_owned(),
            position: pos,
            yaw_radians: yaw,
            stance: 0,
            snap_to_terrain: true,
        };
        let Ok(spawned) = self.world_runtime.spawn_player(dpnid_u32, spawn_req, now_ms) else {
            return;
        };
        self.players_spawned += 1;
        let restored_tree = self
            .enforce_mission
            .player_sim(&uid)
            .map(|s| s.persisted_inventory.clone())
            .unwrap_or_default();
        let (script_items, script_healths) = if restored_tree.is_empty() {
            let _ = self.run_enforce_hook("StartingEquipSetup", Some(&uid));
            let items = if self.has_disk_init_c {
                core::mem::take(&mut self.enforce_ctx.starting_inventory)
            } else {
                self.enforce_ctx.starting_inventory.clear();
                Vec::new()
            };
            let healths = core::mem::take(&mut self.enforce_ctx.item_healths);
            (items, healths)
        } else {
            (Vec::new(), Vec::new())
        };
        self.sync_mission_player_pose(&uid, spawned.position, None);
        if !restored_tree.is_empty() {
            let mut local_to_live: HashMap<u32, (NetId, u64)> = HashMap::new();
            let mut spawned_flags = vec![false; restored_tree.len()];
            for pass in 0..2 {
                for (idx, item) in restored_tree.iter().enumerate() {
                    if spawned_flags[idx] {
                        continue;
                    }
                    let (parent_nid, parent_oid) = match item.parent_local_id {
                        Some(pid) => {
                            if let Some(&live_parent) = local_to_live.get(&pid) {
                                live_parent
                            } else if pass == 0 {
                                continue;
                            } else {
                                (spawned.net_id, spawned.object_id)
                            }
                        }
                        None => (spawned.net_id, spawned.object_id),
                    };
                    if let Ok(item_net_id) = self.world_runtime.spawn_world_object(
                        NetworkObjectSpec {
                            kind: EntityKind::Item,
                            shape: item.classname.clone(),
                            position: spawned.position,
                            orientation: [1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0],
                            scale: 1.0,
                            parent_net_id: Some(parent_nid),
                            local: false,
                            initial_flags: 0,
                        },
                        now_ms,
                    ) {
                        spawned_flags[idx] = true;
                        let live_oid = self
                            .world_runtime
                            .registry()
                            .get(item_net_id)
                            .map(|o| o.object_id)
                            .unwrap_or(0);
                        local_to_live.insert(item.local_id, (item_net_id, live_oid));
                        let loc = match item.location {
                            PersistedItemLocation::Attachment { slot_id } => {
                                CreateLocation::Attachment {
                                    parent_net_id: parent_oid,
                                    slot_id,
                                }
                            }
                            PersistedItemLocation::Cargo {
                                cargo_idx,
                                row,
                                col,
                                flip,
                            } => CreateLocation::Cargo {
                                parent_net_id: parent_oid,
                                cargo_idx,
                                row,
                                col,
                                flip,
                            },
                            PersistedItemLocation::ProxyCargo {
                                cargo_idx,
                                row,
                                col,
                                flip,
                            } => CreateLocation::ProxyCargo {
                                parent_net_id: parent_oid,
                                cargo_idx,
                                row,
                                col,
                                flip,
                            },
                            PersistedItemLocation::Hands => {
                                if live_oid != 0 {
                                    self.session_hands_item.insert(session, live_oid);
                                }
                                CreateLocation::Hands {
                                    parent_net_id: spawned.object_id,
                                }
                            }
                        };
                        self.world_runtime.set_item_location(item_net_id, loc);
                        if let Some(stage) = item.food_stage {
                            self.field.food_stages.insert(live_oid, stage);
                        }
                        if let Some(donor) = item.donor {
                            self.field.blood.insert(live_oid, donor);
                        }
                        if item.contaminated {
                            self.field.contaminated.insert(live_oid);
                        }
                        let hp100 = (item.health01 * 100.0).clamp(0.0, 100.0);
                        self.item_health.insert(item_net_id, hp100);
                        self.world_runtime
                            .set_item_wetness(item_net_id, item.wetness01);
                        if item.health01 < 0.999 {
                            let (lvl, ruined) =
                                dayz_enforce::combat::health_level_0_to_4(hp100, 100.0);
                            let _ = self
                                .world_runtime
                                .set_entity_health(item_net_id, lvl, ruined, now_ms);
                        }
                        if let Some(q) = item.quantity {
                            let _ = self.world_runtime.set_item_quantity(item_net_id, q, now_ms);
                        }
                        let low = item.classname.to_ascii_lowercase();
                        let is_mag_or_ammo = low.starts_with("mag_")
                            || low.contains("_mag")
                            || low.starts_with("ammo_")
                            || low.contains("clip_");
                        if !is_mag_or_ammo
                            && (item.chambered || item.is_jammed || item.ammo_count.is_some())
                        {
                            let mut ws = WeaponRuntimeState::new(&item.classname, item.chambered);
                            ws.is_jammed = item.is_jammed;
                            ws.durability_hp = hp100;
                            if let Some(cnt) = item.ammo_count {
                                ws.internal_ammo_count = cnt;
                            }
                            self.weapon_states.insert(item_net_id, ws);
                        } else if is_mag_or_ammo || item.ammo_count.is_some() {
                            let cnt = item.ammo_count.unwrap_or_else(|| {
                                if low.starts_with("ammo_") {
                                    Self::default_ammo_or_mag_capacity(&item.classname)
                                } else {
                                    0
                                }
                            });
                            self.magazine_ammo.insert(item_net_id, cnt);
                            if let Some(bullet) =
                                dayz_world::replication_wire::bullet_classname_for_magazine_or_ammo(
                                    &item.classname,
                                )
                            {
                                let _ = self.world_runtime.set_magazine_ammo_sync(
                                    item_net_id,
                                    cnt,
                                    bullet,
                                    ((100.0 - hp100) / 100.0).clamp(0.0, 1.0),
                                    self.elapsed_ms(),
                                );
                            }
                            if let Some(parent_ws) = self.weapon_states.get_mut(&parent_nid)
                                && low.starts_with("mag_")
                                && live_oid != 0
                            {
                                parent_ws.attached_mag_oid = Some(live_oid);
                            }
                        }
                        if let Some(energy_rem) = item.energy_remaining {
                            let kind = ActiveEnergyItemKind::classify(&item.classname);
                            let (default_energy, qty_max) = kind.defaults();
                            self.active_energy_items.insert(
                                item_net_id,
                                ActiveEnergyItemState {
                                    object_id: live_oid,
                                    kind,
                                    owner_session: Some(session),
                                    switched_on: item.switched_on,
                                    energy_remaining: energy_rem.clamp(0.0, default_energy),
                                    energy_max: default_energy,
                                    qty_max,
                                    burn_elapsed_secs: 0.0,
                                    radio_channel: 0,
                                    burning_state: if kind == ActiveEnergyItemKind::Roadflare {
                                        if item.switched_on {
                                            1
                                        } else if energy_rem < default_energy {
                                            4
                                        } else {
                                            0
                                        }
                                    } else {
                                        0
                                    },
                                    last_sync_ms: now_ms,
                                },
                            );
                        }
                    }
                }
            }
        } else {
        fn classify_starting_attachment(classname: &str) -> Option<&'static str> {
            let low = classname.to_ascii_lowercase();
            if low.contains("tshirt")
                || low.contains("shirt")
                || low.contains("hoodie")
                || low.contains("jacket")
                || low.contains("coat")
                || low.contains("sweater")
                || low.contains("kurta")
            {
                Some("Body")
            } else if low.contains("jeans")
                || low.contains("pants")
                || low.contains("trousers")
                || low.contains("shorts")
                || low.contains("skirt")
            {
                Some("Legs")
            } else if low.contains("shoes")
                || low.contains("boots")
                || low.contains("sneakers")
                || low.contains("wellies")
            {
                Some("Feet")
            } else if low.contains("backpack")
                || low.contains("taloonbag")
                || low.contains("drybag")
                || low.contains("mountainbag")
                || low.contains("alicebag")
                || low.contains("tortilla")
                || low.contains("smershbag")
            {
                Some("Back")
            } else if low.contains("vest") || low.contains("platecarrier") {
                Some("Vest")
            } else if low.contains("helmet")
                || low.contains("ushanka")
                || low.contains("boonie")
                || low.contains("beanie")
                || low.contains("baseballcap")
            {
                Some("Headgear")
            } else if low.contains("gloves") {
                Some("Gloves")
            } else if low.contains("gasmask") || low.contains("balaclava") {
                Some("Mask")
            } else {
                None
            }
        }

        let mut shirt_container: Option<(NetId, u64)> = None;
        let mut pants_container: Option<(NetId, u64)> = None;
        let mut back_container: Option<(NetId, u64)> = None;
        let mut has_body = false;
        let mut has_legs = false;
        let mut has_feet = false;
        let mut script_pockets: Vec<String> = Vec::new();
        let mut spawn_attachment = |stage4: &mut Self, slot_str: &str, classname: String| {
            if let Ok(item_net_id) = stage4.world_runtime.spawn_world_object(
                NetworkObjectSpec {
                    kind: EntityKind::Item,
                    shape: classname.clone(),
                    position: spawned.position,
                    orientation: [1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0],
                    scale: 1.0,
                    parent_net_id: Some(spawned.net_id),
                    local: false,
                    initial_flags: 0,
                },
                now_ms,
            ) {
                stage4.world_runtime.set_item_location(
                    item_net_id,
                    CreateLocation::Attachment {
                        parent_net_id: spawned.object_id,
                        slot_id: hash37_lower(slot_str) as i32,
                    },
                );
                if let Some((_, hp01)) = script_healths.iter().find(|(c, _)| c == &classname) {
                    stage4.item_health.insert(item_net_id, (*hp01 * 100.0).clamp(0.0, 100.0));
                }
                if let Some(obj) = stage4.world_runtime.registry().get(item_net_id) {
                    if slot_str == "Body" && shirt_container.is_none() {
                        shirt_container = Some((item_net_id, obj.object_id));
                    } else if slot_str == "Legs" && pants_container.is_none() {
                        pants_container = Some((item_net_id, obj.object_id));
                    } else if slot_str == "Back" && back_container.is_none() {
                        back_container = Some((item_net_id, obj.object_id));
                    }
                }
            }
        };

        for cls in script_items {
            if let Some(slot_str) = classify_starting_attachment(&cls) {
                if slot_str == "Body" {
                    has_body = true;
                } else if slot_str == "Legs" {
                    has_legs = true;
                } else if slot_str == "Feet" {
                    has_feet = true;
                }
                spawn_attachment(self, slot_str, cls);
            } else {
                script_pockets.push(cls);
            }
        }

        let mut default_pockets = Vec::new();
        for desc in default_alpha_starting_descriptors() {
            let slot_name = match desc.slot {
                ItemSlot::Body if !has_body => Some("Body"),
                ItemSlot::Legs if !has_legs => Some("Legs"),
                ItemSlot::Feet if !has_feet => Some("Feet"),
                ItemSlot::Body | ItemSlot::Legs | ItemSlot::Feet => None,
                _ => {
                    default_pockets.push(desc);
                    continue;
                }
            };
            if let Some(slot_str) = slot_name {
                spawn_attachment(self, slot_str, desc.classname);
            }
        }

        if !script_pockets.is_empty() {
            let mut shirt_slot = 0u8;
            let mut pants_slot = 0u8;
            let mut back_slot = 0u8;
            for cls in script_pockets {
                let is_fruit = matches!(
                    cls.to_ascii_lowercase().as_str(),
                    "apple" | "pear" | "plum"
                );
                let placement = if !is_fruit
                    && shirt_slot < 2
                    && let Some((nid, oid)) = shirt_container
                {
                    let slot = shirt_slot;
                    shirt_slot = shirt_slot.saturating_add(1);
                    Some((nid, oid, 0u8, slot))
                } else if pants_slot < 12
                    && let Some((nid, oid)) = pants_container
                {
                    let slot = pants_slot;
                    pants_slot = pants_slot.saturating_add(1);
                    Some((nid, oid, slot / 4, slot % 4))
                } else if let Some((nid, oid)) = back_container {
                    let slot = back_slot;
                    back_slot = back_slot.saturating_add(1);
                    Some((nid, oid, slot / 4, slot % 4))
                } else if let Some((nid, oid)) = shirt_container {
                    let slot = shirt_slot;
                    shirt_slot = shirt_slot.saturating_add(1);
                    Some((nid, oid, slot / 3, slot % 3))
                } else {
                    None
                };
                if let Some((container_net_id, container_oid, row, col)) = placement {
                    if let Ok(item_net_id) = self.world_runtime.spawn_world_object(
                        NetworkObjectSpec {
                            kind: EntityKind::Item,
                            shape: cls.clone(),
                            position: spawned.position,
                            orientation: [1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0],
                            scale: 1.0,
                            parent_net_id: Some(container_net_id),
                            local: false,
                            initial_flags: 0,
                        },
                        now_ms,
                    ) {
                        self.world_runtime.set_item_location(
                            item_net_id,
                            CreateLocation::Cargo {
                                parent_net_id: container_oid,
                                cargo_idx: 0,
                                row,
                                col,
                                flip: false,
                            },
                        );
                        if let Some((_, hp01)) = script_healths.iter().find(|(c, _)| c == &cls) {
                            self.item_health
                                .insert(item_net_id, (*hp01 * 100.0).clamp(0.0, 100.0));
                        }
                    }
                } else if let Ok(item_net_id) = self.world_runtime.spawn_world_object(
                    NetworkObjectSpec {
                        kind: EntityKind::Item,
                        shape: cls.clone(),
                        position: spawned.position,
                        orientation: [1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0],
                        scale: 1.0,
                        parent_net_id: Some(spawned.net_id),
                        local: false,
                        initial_flags: 0,
                    },
                    now_ms,
                ) {
                    self.world_runtime.set_item_location(
                        item_net_id,
                        CreateLocation::Attachment {
                            parent_net_id: spawned.object_id,
                            slot_id: hash37_lower("Hands") as i32,
                        },
                    );
                }
            }
        } else {
        let mut fallback_col = 2u8;
        for desc in default_pockets {
            let (target_container, row, col) = match desc.slot {
                ItemSlot::Food => (shirt_container.or(pants_container), 0u8, 0u8),
                ItemSlot::Bandage => (pants_container.or(shirt_container), 0u8, 0u8),
                ItemSlot::Light => (pants_container.or(shirt_container), 0u8, 1u8),
                _ => {
                    let c = fallback_col;
                    fallback_col = fallback_col.saturating_add(1);
                    (pants_container.or(shirt_container), 1u8, c)
                }
            };
            if let Some((container_net_id, container_oid)) = target_container {
                if let Ok(item_net_id) = self.world_runtime.spawn_world_object(
                    NetworkObjectSpec {
                        kind: EntityKind::Item,
                        shape: desc.classname,
                        position: spawned.position,
                        orientation: [1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0],
                        scale: 1.0,
                        parent_net_id: Some(container_net_id),
                        local: false,
                        initial_flags: 0,
                    },
                    now_ms,
                ) {
                    self.world_runtime.set_item_location(
                        item_net_id,
                        CreateLocation::Cargo {
                            parent_net_id: container_oid,
                            cargo_idx: 0,
                            row,
                            col,
                            flip: false,
                        },
                    );
                }
            } else if let Ok(item_net_id) = self.world_runtime.spawn_world_object(
                NetworkObjectSpec {
                    kind: EntityKind::Item,
                    shape: desc.classname,
                    position: spawned.position,
                    orientation: [1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0],
                    scale: 1.0,
                    parent_net_id: Some(spawned.net_id),
                    local: false,
                    initial_flags: 0,
                },
                now_ms,
            ) {
                self.world_runtime.set_item_location(
                    item_net_id,
                    CreateLocation::Attachment {
                        parent_net_id: spawned.object_id,
                        slot_id: hash37_lower("Hands") as i32,
                    },
                );
            }
        }
        }
        }
        let spawn_now_ms = self.elapsed_ms();
        let mut spawned_owner_dpnid = None;
        if let Some(sess) = self.sessions.get_mut(&session) {
            if let Some(old_oid) = sess.world_object_id {
                self.object_id_to_dpnid.remove(&old_oid);
            }
            sess.world_net_id = Some(spawned.net_id);
            sess.world_object_id = Some(spawned.object_id);
            sess.spawn_pos = spawned.position;
            sess.source_addr = Some(source);
            sess.spawn_protected_until_ms = spawn_now_ms.saturating_add(5_000);
            sess.inventory_dirty = true;
            spawned_owner_dpnid = Some(sess.dpnid);
            self.object_id_to_dpnid.insert(spawned.object_id, sess.dpnid);
        }
        self.session_stomach
            .entry(session)
            .or_insert_with(StomachDigestion::new);
        self.session_stamina
            .entry(session)
            .or_insert_with(StaminaHandler::new);
        self.session_stamina_sync_state
            .entry(session)
            .or_insert((MAX_STAMINA, false, None));
        self.recompute_session_armor(session);
        self.movement_validator
            .register_player(u64::from(dpnid_u32), spawned.position);
        self.von_relay.register_peer(dpnid_u32, spawned.position);
        self.addr_to_dpnid.insert(source, dpnid_u32);
        self.dpnid_to_addr.insert(dpnid_u32, source);
        let _ = server.send_reliable_game_message(session, &spawned.create_player_packet);
        if let Some(owner_dpnid) = spawned_owner_dpnid {
            let mut owner_msg = UpdatePersonMsg::remote_player(spawned.object_id, false);
            owner_msg.remote_player = Some(owner_dpnid);
            if let Ok(owner_pkt) = ReplicationMessage::UpdatePerson(owner_msg).encode_framed() {
                let _ = server.send_reliable_game_message(session, &owner_pkt);
            }
        }
        let _ = server.send_reliable_game_message(session, &spawned.select_player_packet);
        self.relocate_companions_near_anchor(spawned.position);
        self.force_replication_refresh = true;
        eprintln!(
            "[stage4] t={spawn_now_ms}ms join_milestone session={session:?} stage=player_spawned oid={:#x} restored_items={}",
            spawned.object_id,
            !restored_tree.is_empty(),
        );
        record(
            journal,
            Event {
                stage: "stage5_player_spawned",
                length: spawned.create_player_packet.len() + spawned.select_player_packet.len(),
                source: Some(source),
                sha256: None,
                classification: Some("create_dayz_player_and_select_player"),
                matched_header: Some(serde_json::json!({
                    "dpnid": dpid,
                    "object_id": spawned.object_id,
                    "net_id": spawned.net_id.raw(),
                })),
            },
        );
    }

    fn broadcast_player_client_state<
        I: DatagramIo,
        N: ControlNotifier,
        A: MissAdmissionPolicy,
        C: ProcessedServices,
    >(
        &mut self,
        server: &mut ServerInputRuntime<I, N, A, C>,
        dpnid: i32,
        client_state: u32,
    ) {
        let payload = PlayerClientStateMessage {
            dpnid,
            client_state,
        }
        .encode();
        server.active_auth_sessions_into(&mut self.auth_sessions_buf);
        for &peer_session in &self.auth_sessions_buf {
            if server.is_session_admitted(peer_session) {
                let _ = server.send_reliable_game_message(peer_session, &payload);
            }
        }
    }

    pub(super) fn sync_player_inventory_to_sim(&mut self, session: SessionId) {
        let Some((uid, player_net_id)) = self
            .sessions
            .get_mut(&session)
            .and_then(|s| {
                s.inventory_dirty = false;
                s.world_net_id.map(|nid| (s.uid.clone(), nid))
            })
        else {
            return;
        };
        let hands_oid = self.session_hands_item.get(&session).copied();
        let mut children = self
            .world_runtime
            .collect_children_bfs(player_net_id, MAX_INVENTORY_ITEMS);
        if let Some(h_oid) = hands_oid
            && let Some(h_obj) = self.world_runtime.registry().get_by_object_id(h_oid)
            && children.len() < MAX_INVENTORY_ITEMS
            && !children.contains(&h_obj.net_id)
        {
            children.push(h_obj.net_id);
        }
        let mut net_to_local = core::mem::take(&mut self.inv_net_to_local_scratch);
        net_to_local.clear();
        let mut next_local_id = 1u32;
        for &child_nid in &children {
            let Some(obj) = self.world_runtime.registry().get(child_nid) else {
                continue;
            };
            if obj.is_active() && matches!(obj.kind, EntityKind::Item) {
                net_to_local.insert(child_nid, next_local_id);
                next_local_id += 1;
            }
        }
        let mut tree = Vec::with_capacity(net_to_local.len());
        for &child_nid in &children {
            let Some(&local_id) = net_to_local.get(&child_nid) else {
                continue;
            };
            let Some(obj) = self.world_runtime.registry().get(child_nid) else {
                continue;
            };
            let parent_local_id = obj
                .parent_net_id
                .filter(|&p| p != player_net_id)
                .and_then(|p| net_to_local.get(&p).copied());
            let location = match self.world_runtime.item_location(child_nid) {
                Some(CreateLocation::Attachment { slot_id, .. }) => {
                    PersistedItemLocation::Attachment { slot_id: *slot_id }
                }
                Some(CreateLocation::Cargo {
                    cargo_idx,
                    row,
                    col,
                    flip,
                    ..
                }) => PersistedItemLocation::Cargo {
                    cargo_idx: *cargo_idx,
                    row: *row,
                    col: *col,
                    flip: *flip,
                },
                Some(CreateLocation::ProxyCargo {
                    cargo_idx,
                    row,
                    col,
                    flip,
                    ..
                }) => PersistedItemLocation::ProxyCargo {
                    cargo_idx: *cargo_idx,
                    row: *row,
                    col: *col,
                    flip: *flip,
                },
                Some(CreateLocation::Hands { .. }) => PersistedItemLocation::Hands,
                Some(CreateLocation::Ground { .. }) | None => {
                    if hands_oid == Some(obj.object_id) {
                        PersistedItemLocation::Hands
                    } else if parent_local_id.is_some() {
                        PersistedItemLocation::Cargo {
                            cargo_idx: 0,
                            row: 0,
                            col: 0,
                            flip: false,
                        }
                    } else {
                        PersistedItemLocation::Attachment {
                            slot_id: hash37_lower(&obj.shape) as i32,
                        }
                    }
                }
            };
            let health01 = self
                .item_health
                .get(&child_nid)
                .copied()
                .map(|hp| (hp / 100.0).clamp(0.0, 1.0))
                .unwrap_or(1.0);
            let quantity = self.world_runtime.item_quantity(child_nid).map(|q| q.quantity);
            let (ammo_count, chambered, is_jammed) =
                if let Some(ws) = self.weapon_states.get(&child_nid) {
                    (
                        Some(ws.internal_ammo_count),
                        ws.has_live_round(),
                        ws.is_jammed,
                    )
                } else if let Some(&cnt) = self.magazine_ammo.get(&child_nid) {
                    (Some(cnt), false, false)
                } else {
                    (None, false, false)
                };
            let (switched_on, energy_remaining) =
                if let Some(en) = self.active_energy_items.get(&child_nid) {
                    (en.switched_on, Some(en.energy_remaining))
                } else {
                    (false, None)
                };
            tree.push(PersistedInventoryItem {
                food_stage: self.field.food_stages.get(&obj.object_id).copied(),
                donor: self.field.blood.get(&obj.object_id).copied(),
                contaminated: self.field.contaminated.contains(&obj.object_id),
                wetness01: self.world_runtime.item_wetness(child_nid),
                local_id,
                parent_local_id,
                classname: obj.shape.clone(),
                location,
                health01,
                quantity,
                ammo_count,
                chambered,
                is_jammed,
                switched_on,
                energy_remaining,
            });
        }
        self.inv_net_to_local_scratch = net_to_local;
        if let Some(sim) = self.enforce_mission.player_sim_mut(&uid) {
            sim.persisted_inventory = tree;
        }
    }

    #[inline]
    pub(super) fn mark_inventory_dirty(&mut self, session: SessionId) {
        if let Some(sess) = self.sessions.get_mut(&session) {
            sess.inventory_dirty = true;
        }
    }

    pub(super) fn sync_dirty_player_inventories_to_sim(&mut self) {
        if !self.sessions.values().any(|s| s.inventory_dirty) {
            return;
        }
        let mut sids = core::mem::take(&mut self.auth_sessions_buf);
        sids.clear();
        for (&sid, sess) in &self.sessions {
            if sess.inventory_dirty {
                sids.push(sid);
            }
        }
        for &sid in &sids {
            self.sync_player_inventory_to_sim(sid);
        }
        sids.clear();
        self.auth_sessions_buf = sids;
    }

    pub(super) fn sync_all_active_player_inventories_to_sim(&mut self) {
        let mut sids = core::mem::take(&mut self.auth_sessions_buf);
        sids.clear();
        sids.extend(self.sessions.keys().copied());
        for &sid in &sids {
            self.sync_player_inventory_to_sim(sid);
        }
        sids.clear();
        self.auth_sessions_buf = sids;
    }

    pub(super) fn on_session_disconnected(&mut self, session: SessionId) {
        if let Some(be) = self.battleye.as_mut() {
            be.remove(session);
        }
        self.sync_player_inventory_to_sim(session);
        self.pbo_verifiers.remove(&session);
        self.pending_pbo_spawn.remove(&session);
        self.session_stomach.remove(&session);
        self.session_stamina.remove(&session);
        self.session_stamina_sync_state.remove(&session);
        self.session_hands_item.remove(&session);
        self.session_quickbar.remove(&session);
        self.last_active_symptom.remove(&session);
        self.recent_firearm_shots.remove(&session);
        self.session_creature_lod.remove(&session);
        self.session_creature_synced.remove(&session);
        self.synced_doors.remove(&session);
        self.stop_cooking(session);
        let Some(sess) = self.sessions.remove(&session) else {
            return;
        };
        if let Some(p_oid) = sess.world_object_id {
            self.object_id_to_dpnid.remove(&p_oid);
            if let Some((veh_net_id, seat_idx)) = self.player_vehicle_seat.remove(&p_oid)
                && let Some(v) = self.vehicles.get_mut(&veh_net_id)
            {
                v.remove_occupant(p_oid);
                if seat_idx == 0 {
                    self.vehicle_driver_inputs.remove(&veh_net_id);
                    v.stop_engine();
                }
            }
        }
        let dpnid_u32 = sess.dpnid.max(1) as u32;
        let _ = self.run_enforce_hook("OnClientDisconnected", Some(&sess.uid));
        self.dpnid_to_session.remove(&dpnid_u32);
        self.uid_to_session.remove(&sess.uid);
        if let Some(addr) = sess.source_addr {
            self.addr_to_dpnid.remove(&addr);
        }
        self.dpnid_to_addr.remove(&dpnid_u32);
        self.movement_validator.remove_player(u64::from(dpnid_u32));
        self.combat_validator.remove_attacker(
            sess.world_net_id
                .map_or(u64::from(dpnid_u32), |id| id.raw()),
        );
        self.von_relay.unregister_peer(dpnid_u32);
        let dead_corpse = self
            .enforce_mission
            .player_sim(&sess.uid)
            .is_some_and(|sim| !sim.is_alive());
        if dead_corpse
            && let Ok(Some(corpse_nid)) = self.world_runtime.detach_dead_player_as_corpse(dpnid_u32)
        {
            let lifetime_ms =
                (self.mission_economy.global("CleanupLifetimeDeadPlayer", 3600.0).max(1.0)
                    * 1000.0) as u64;
            self.dead_player_corpses
                .push((corpse_nid, self.elapsed_ms().saturating_add(lifetime_ms)));
        }
        let _ = self.world_runtime.unregister_client(dpnid_u32);
        self.force_replication_refresh = true;
        let identity = PlayerIdentity::new(&sess.uid, sess.dpnid.max(3) as u64, &sess.name);
        let req = DisconnectRequest {
            identity,
            logout_time_secs: Some(0),
            auth_failed: false,
            kick_reason: KickReason::ServerExit,
        };
        if let Some(db) = self.players_db.as_mut() {
            let _ = self
                .enforce_mission
                .disconnect_and_persist(req, db, DEFAULT_SCRIPT_VERSION);
            self.db_dirty = true;
        } else {
            let _ = self.enforce_mission.on_client_disconnected(req);
        }
    }

    fn save_active_players_to_db(&mut self) {
        self.sync_all_active_player_inventories_to_sim();
        let Some(db) = self.players_db.as_mut() else {
            return;
        };
        let mut uids = Vec::new();
        self.enforce_mission.active_player_uids_into(&mut uids);
        for uid in &uids {
            let _ = self
                .enforce_mission
                .save_player_to_db(uid, db, DEFAULT_SCRIPT_VERSION);
        }
    }

    pub(super) fn flush_persistence_on_shutdown(&mut self) {
        self.checkpoint_camp();
        self.save_active_players_to_db();
        if !self.vehicles.is_empty() {
            let mut veh_ids = core::mem::take(&mut self.vehicle_scratch.shutdown_ids);
            veh_ids.clear();
            veh_ids.extend(self.vehicles.keys().copied());
            for &net_id in &veh_ids {
                self.persist_vehicle_state(net_id);
            }
            self.vehicle_scratch.shutdown_ids = veh_ids;
        }
        if let Some(db) = self.players_db.as_mut() {
            db.flush_blocking();
        }
        if let Some(store) = self.world_store.as_mut() {
            let _ = store.flush_blocking();
            self.world_objects_persisted = store.len() as u64;
        }
        self.db_dirty = false;
        self.world_store_dirty = false;
        let now_ms = self.elapsed_ms();
        self.last_db_flush_ms = now_ms;
        self.last_world_store_flush_ms = now_ms;
    }

    pub(super) fn shutdown_persistence(&mut self) {
        self.checkpoint_camp();
        if !self.vehicles.is_empty() {
            let mut veh_ids = core::mem::take(&mut self.vehicle_scratch.shutdown_ids);
            veh_ids.clear();
            veh_ids.extend(self.vehicles.keys().copied());
            for &id in &veh_ids {
                self.persist_vehicle_state(id);
            }
            self.vehicle_scratch.shutdown_ids = veh_ids;
        }
        self.save_active_players_to_db();
        if let Some(db) = self.players_db.take() {
            db.shutdown_and_flush();
        }
        if let Some(store) = self.world_store.take() {
            self.world_objects_persisted = store.len() as u64;
            let _ = store.shutdown_and_flush();
        }
        self.db_dirty = false;
        self.world_store_dirty = false;
        let now_ms = self.elapsed_ms();
        self.last_db_flush_ms = now_ms;
        self.last_world_store_flush_ms = now_ms;
    }

    fn dispatch_replication_batches<
        I: DatagramIo,
        N: ControlNotifier,
        A: MissAdmissionPolicy,
        C: ProcessedServices,
    >(
        &mut self,
        server: &mut ServerInputRuntime<I, N, A, C>,
        batches: &mut [ClientOutboundBatch],
        min_client_state: u32,
        include_unreliable: bool,
    ) {
        let dispatch_start = Instant::now();
        let transport_before = if server.transport_timing_enabled() {
            Some(server.transport_telemetry())
        } else {
            None
        };
        let mut dispatched_any = false;
        let mut remote_flag_packets = core::mem::take(&mut self.remote_flag_packets_buf);
        let mut coalesce = core::mem::take(&mut self.coalesce_scratch);
        let mut veh_sync_slab = core::mem::take(&mut self.vehicle_scratch.create_sync_slab);
        let mut veh_sync_cache = core::mem::take(&mut self.vehicle_scratch.create_sync_cache);
        if !veh_sync_cache.is_empty() {
            veh_sync_cache.clear();
            veh_sync_slab.clear();
        }

        for batch in batches.iter_mut() {
            let Some(&peer_sess) = self.dpnid_to_session.get(&batch.dpnid) else {
                continue;
            };
            let Some(peer_state) = self.sessions.get(&peer_sess) else {
                continue;
            };
            if peer_state.client_state < min_client_state {
                continue;
            }
            let own_oid = peer_state.world_object_id;
            if !self.creature_by_object_id.is_empty() && !batch.reliable_packets.is_empty() {
                rewrite_creature_create_packets(
                    &mut batch.reliable_packets,
                    &self.creature_by_object_id,
                    &self.creature_ai,
                );
            }
            remote_flag_packets.clear();
            for pkt in &batch.reliable_packets {
                let mut eid_off = 0usize;
                let eid = match pkt.first().copied() {
                    Some(b) if b < 0x80 => {
                        eid_off = 1;
                        Ok(u32::from(b))
                    }
                    _ => decode_uleb128(pkt, &mut eid_off),
                };
                if let Ok(eid) = eid {
                    if !self.vehicles.is_empty()
                        && matches!(eid, MSG_CREATE_CAR | MSG_CREATE_BOAT)
                    {
                        let mut rd = WireReader::new(&pkt[eid_off..]);
                        if read_presence_mask_u64(&mut rd, 18).is_ok()
                            && let Ok(veh_oid) = rd.read_uleb128_u64()
                            && let Some(&veh_nid) = self.vehicle_by_object_id.get(&veh_oid)
                        {
                            if let Some(range) = veh_sync_cache.get(&veh_nid) {
                                remote_flag_packets.push(veh_sync_slab[range.clone()].to_vec());
                            } else if let Some(v) = self.vehicles.get(&veh_nid) {
                                let mut state =
                                    UpdateTransportMsg::lights_update(v.object_id, v.headlights_on);
                                state.crew = Some(v.crew_network_ids());
                                if v.spec.door_count > 0 {
                                    state.vehicle.animations = Some(
                                        (0..v.spec.door_count)
                                            .map(|i| f32::from((v.parts.doors_open_mask >> i) & 1))
                                            .collect(),
                                    );
                                }
                                let packet = if v.kind == VehicleKind::Boat {
                                    ReplicationMessage::UpdateTransport(state)
                                } else {
                                    ReplicationMessage::UpdateCar(state)
                                };
                                let start = veh_sync_slab.len();
                                if packet.encode_framed_into(&mut veh_sync_slab).is_ok() {
                                    let end = veh_sync_slab.len();
                                    veh_sync_cache.insert(veh_nid, start..end);
                                    remote_flag_packets.push(veh_sync_slab[start..end].to_vec());
                                } else {
                                    veh_sync_slab.truncate(start);
                                }
                            }
                        }
                    } else if eid == MSG_CREATE_DAYZ_CREATURE {
                        self.creatures_replicated += 1;
                        if let Ok(ReplicationMessage::CreateDayZCreature(msg)) =
                            ReplicationMessage::decode_framed(pkt)
                            && let Some(&cid) =
                                self.creature_by_object_id.get(&msg.vehicle.object_id)
                        {
                            // Client starts every newly created/re-entered creature at networkLOD 0
                            // and needs its initial stance/idle/mindState + LOD override if >= 1.
                            // `world_runtime.rs` already appends the initial `UpdateDayZCreature(56)` LOD=0 frame.
                            self.session_creature_lod
                                .entry(peer_sess)
                                .or_default()
                                .insert(cid, 0);
                            if let Some(synced) = self.session_creature_synced.get_mut(&peer_sess) {
                                synced.remove(&cid);
                            }
                        }
                    } else if eid == MSG_CREATE_DAYZ_PLAYER
                        && let Ok(ReplicationMessage::CreateDayZPlayer(msg)) =
                            ReplicationMessage::decode_framed(pkt)
                        && Some(msg.vehicle.object_id) != own_oid
                    {
                        let owner_dpnid = self
                            .object_id_to_dpnid
                            .get(&msg.vehicle.object_id)
                            .copied()
                            .or_else(|| {
                                self.sessions
                                    .values()
                                    .find(|s| s.world_object_id == Some(msg.vehicle.object_id))
                                    .map(|s| s.dpnid)
                            })
                            .or_else(|| {
                                self.synthetic_peers
                                    .iter()
                                    .find(|p| p.object_id == msg.vehicle.object_id)
                                    .map(|p| p.dpnid as i32)
                            })
                            .unwrap_or(1);
                        let mut remote_msg =
                            UpdatePersonMsg::remote_player(msg.vehicle.object_id, true);
                        remote_msg.remote_player = Some(owner_dpnid);
                        if let Ok(remote_flag_pkt) =
                            ReplicationMessage::UpdatePerson(remote_msg).encode_framed()
                        {
                            remote_flag_packets.push(remote_flag_pkt);
                            self.remote_players_replicated += 1;
                        }
                    }
                }
            }
            if !remote_flag_packets.is_empty() {
                batch.reliable_packets.extend(remote_flag_packets.drain(..));
            }
            // Replay the current state after CreateEntityAI for late observers.
            if !batch.entered.is_empty()
                && (!self.fireplaces.is_empty()
                    || !self.base_structures.is_empty()
                    || !self.open_barrels.is_empty())
            {
                for id in &batch.entered {
                    if let Some(pkt) = self
                        .fireplaces
                        .get(id)
                        .and_then(Self::fireplace_packet)
                        .or_else(|| {
                            self.base_structures
                                .get(id)
                                .and_then(Self::base_structure_packet)
                        })
                        .or_else(|| self.barrel_packet(*id))
                    {
                        batch.reliable_packets.push(pkt);
                    }
                }
            }
            let (rel_pkts, rel_wire) = Self::send_coalesced_stream_into(
                &mut coalesce,
                &mut self.batches_coalesced,
                server,
                peer_sess,
                &batch.reliable_packets,
                RELIABLE_COALESCE_MTU_BYTES,
                true,
            );
            let mut unrel_pkts = 0u64;
            let mut unrel_wire = 0u64;
            if include_unreliable && !batch.unreliable_packets.is_empty() {
                for pkt in &batch.unreliable_packets {
                    let eid = match pkt.first().copied().map(u32::from) {
                        Some(b) if b < 0x80 => Ok(b),
                        _ => decode_uleb128(pkt, &mut 0),
                    };
                    if let Ok(eid) = eid
                        && (eid == MSG_UPDATE_DAYZ_PLAYER || eid == MSG_UPDATE_POSITION_VEHICLE)
                    {
                        self.movement_updates_broadcast += 1;
                    }
                }
                let (p, w) = Self::send_coalesced_stream_into(
                    &mut coalesce,
                    &mut self.batches_coalesced,
                    server,
                    peer_sess,
                    &batch.unreliable_packets,
                    UNRELIABLE_COALESCE_MTU_BYTES,
                    false,
                );
                unrel_pkts = p;
                unrel_wire = w;
            }
            if rel_pkts > 0 || unrel_pkts > 0 {
                dispatched_any = true;
                self.replication_batches_dispatched += 1;
                self.replication_reliable_packets_sent += rel_pkts;
                self.replication_unreliable_packets_sent += unrel_pkts;
                self.replication_wire_bytes_sent += rel_wire + unrel_wire;
            }
        }

        self.remote_flag_packets_buf = remote_flag_packets;
        self.coalesce_scratch = coalesce;
        if !veh_sync_cache.is_empty() {
            veh_sync_cache.clear();
            veh_sync_slab.clear();
        }
        self.vehicle_scratch.create_sync_slab = veh_sync_slab;
        self.vehicle_scratch.create_sync_cache = veh_sync_cache;

        if dispatched_any {
            let total_ns = dispatch_start
                .elapsed()
                .as_nanos()
                .min(u64::MAX as u128) as u64;
            let transport_ns = transport_before.map_or(0, |before| {
                let after = server.transport_telemetry();
                after
                    .transport_encrypt_ns
                    .saturating_sub(before.transport_encrypt_ns)
                    .saturating_add(
                        after
                            .transport_udp_send_ns
                            .saturating_sub(before.transport_udp_send_ns),
                    )
            });
            let pure_dispatch_us = total_ns.saturating_sub(transport_ns) / 1_000;
            self.replication_dispatch_timing.record_us(pure_dispatch_us);
        }
    }

    fn sync_session_vitals<
        I: DatagramIo,
        N: ControlNotifier,
        A: MissAdmissionPolicy,
        C: ProcessedServices,
    >(
        &mut self,
        server: &mut ServerInputRuntime<I, N, A, C>,
        session: SessionId,
    ) {
        let now_ms = self.elapsed_ms();
        let Some(sess) = self.sessions.get_mut(&session) else {
            return;
        };
        let Some(oid) = sess.world_object_id else {
            return;
        };
        let Some(sim) = self.enforce_mission.player_sim(&sess.uid) else {
            return;
        };
        if now_ms.saturating_sub(sess.last_hud_resync_ms) >= 3_000 {
            sess.last_synced_hud_masks = [-1, -1];
            sess.last_synced_stamina = -1.0;
            sess.last_hud_resync_ms = now_ms;
        }
        let stomach = self.session_stomach.entry(session).or_default();
        let stamina_handler = self.session_stamina.entry(session).or_default();
        sess.stamina = stamina_handler.stamina;
        let (last_cap, last_cd, last_misc) = self
            .session_stamina_sync_state
            .entry(session)
            .or_insert((MAX_STAMINA, false, None));
        build_vitals_sync_packets(
            oid,
            sess.dpnid,
            &sim.vitals,
            &mut sess.last_synced_health,
            &mut sess.last_synced_blood,
            &mut sess.last_synced_shock,
            &mut sess.last_synced_temp_c,
            &mut self.vitals_sync_scratch,
        );
        let _ = build_hud_and_stamina_sync_packets_with_handler;
        let _ = build_hud_and_stamina_sync_packets_with_medical;
        append_hud_and_stamina_sync_packets_with_medical(
            oid,
            &sim.vitals,
            Some(stomach),
            &sim.medical,
            stamina_handler,
            sess.activity,
            &mut sess.last_synced_stamina,
            last_cap,
            last_cd,
            last_misc,
            &mut sess.last_synced_hud_masks,
            &mut self.vitals_sync_scratch,
        );
        let bleed_cnt = sim.vitals.bleeding_sources.min(8);
        let bleeding_bits = if bleed_cnt == 0 {
            0i32
        } else {
            (((1u32 << bleed_cnt) - 1) << 3) as i32
        };
        let bleeding_sync_pkt = (bleeding_bits != sess.last_synced_bleeding_bits).then(|| {
            sess.last_synced_bleeding_bits = bleeding_bits;
            let sync =
                dayz_world::wire_codec::encode_player_bleeding_bits_script_sync(bleeding_bits);
            ReplicationMessage::UpdateEntityAiIncremental(
                UpdateEntityAiIncrementalMsg::script_sync(oid, sync),
            )
            .encode_framed()
            .ok()
        }).flatten();
        let target_net_id_for_bleed = sess.world_net_id;
        if !self.vitals_sync_scratch.is_empty() {
            Self::send_coalesced_stream_into(
                &mut self.coalesce_scratch,
                &mut self.batches_coalesced,
                server,
                session,
                &self.vitals_sync_scratch,
                RELIABLE_COALESCE_MTU_BYTES,
                true,
            );
        }
        if let Some(pkt) = bleeding_sync_pkt {
            if let Some(nid) = target_net_id_for_bleed {
                self.broadcast_bubble_reliable_for_net_id(server, nid, Some(session), &pkt);
            } else {
                let _ = server.send_reliable_game_message(session, &pkt);
            }
        }
    }

    fn despawn_and_broadcast_delete<
        I: DatagramIo,
        N: ControlNotifier,
        A: MissAdmissionPolicy,
        C: ProcessedServices,
    >(
        &mut self,
        server: &mut ServerInputRuntime<I, N, A, C>,
        net_id: NetId,
        extra_session: Option<SessionId>,
    ) {
        if let Some(cid) = self.creature_by_net_id.remove(&net_id) {
            self.clear_creature_sync_state(cid, false);
            self.creature_ai.despawn_agent(cid);
            if let Some((_, oid)) = self.creature_bindings.remove(&cid) {
                self.creature_by_object_id.remove(&oid);
            }
        }
        if self
            .world_runtime
            .registry()
            .get(net_id)
            .is_some_and(|o| o.kind == EntityKind::DayZCreature)
        {
            for child in self
                .world_runtime
                .collect_children_bfs(net_id, MAX_INVENTORY_ITEMS)
                .into_iter()
                .rev()
            {
                self.despawn_and_broadcast_delete(server, child, extra_session);
                self.forget_ce_item(child);
            }
        }
        let despawned_oid = self.world_runtime.registry().get(net_id).map(|o| o.object_id);
        if let Some(oid) = despawned_oid {
            self.armed_explosives.remove(&oid);
            self.combat_traps.remove_entity(oid);
            self.magazine_ammo.remove(&net_id);
            self.weapon_states.remove(&net_id);
            self.field.remove(oid);
            self.fireplaces.remove(&net_id);
            self.base_structures.remove(&net_id);
            self.throws.remove(&net_id);
            self.recently_thrown_items.remove(&net_id);
            self.session_hands_item
                .retain(|_, &mut held_oid| held_oid != oid);
        }
        self.prune_dead_player_corpse(net_id);
        let mut targets: Vec<SessionId> = self
            .sessions
            .values()
            .filter(|s| {
                s.client_state >= 9
                    && self
                        .world_runtime
                        .client_bubble(s.dpnid.max(1) as u32)
                        .is_some_and(|b| b.known_objects().contains(&net_id))
            })
            .map(|s| s.session)
            .collect();
        if let Some(extra) = extra_session
            && !targets.contains(&extra)
        {
            targets.push(extra);
        }
        if let Ok(Some(del_pkt)) = self.world_runtime.despawn_world_object(net_id) {
            for sid in targets {
                let _ = server.send_reliable_game_message(sid, &del_pkt);
            }
        }
    }

    fn fireplace_packet(fp: &FireplaceState) -> Option<Vec<u8>> {
        let sync = encode_fireplace_script_sync(
            fp.fire_state as i32,
            fp.is_burning,
            fp.has_ashes,
            fp.is_oven,
            fp.has_stone_circle,
            fp.roof_above,
            fp.no_ignite,
        );
        ReplicationMessage::UpdateEntityAiIncremental(
            UpdateEntityAiIncrementalMsg::script_sync(fp.entity_oid, sync),
        )
        .encode_framed()
        .ok()
    }

    fn broadcast_fireplace_sync<
        I: DatagramIo,
        N: ControlNotifier,
        A: MissAdmissionPolicy,
        C: ProcessedServices,
    >(
        &self,
        server: &mut ServerInputRuntime<I, N, A, C>,
        fp_net_id: NetId,
        fp: &FireplaceState,
        extra_session: Option<SessionId>,
    ) {
        if let Some(pkt) = Self::fireplace_packet(fp) {
            self.broadcast_bubble_reliable_for_net_id(server, fp_net_id, extra_session, &pkt);
        }
    }

    fn barrel_packet(&self, id: NetId) -> Option<Vec<u8>> {
        if !self.open_barrels.contains(&id) {
            return None;
        }
        let obj = self.world_runtime.registry().get(id)?;
        let sync = if contains_ascii_ignore_case(&obj.shape, b"barrelholes") {
            encode_barrel_holes_script_sync(true, false)
        } else {
            encode_barrel_script_sync(true, false)
        };
        ReplicationMessage::UpdateEntityAiIncremental(
            UpdateEntityAiIncrementalMsg::script_sync(obj.object_id, sync),
        )
        .encode_framed()
        .ok()
    }

    fn execute_toggle_barrel<
        I: DatagramIo,
        N: ControlNotifier,
        A: MissAdmissionPolicy,
        C: ProcessedServices,
    >(
        &mut self,
        server: &mut ServerInputRuntime<I, N, A, C>,
        session: SessionId,
        target_oid: Option<u64>,
        want_open: bool,
        is_holes: bool,
    ) -> &'static str {
        let Some(oid) = target_oid.filter(|&v| v != 0) else {
            return "barrel_missing_target";
        };
        let Some((net_id, object_id, shape, position)) = self
            .world_runtime
            .registry()
            .get_by_object_id(oid)
            .map(|o| (o.net_id, o.object_id, o.shape.clone(), o.position))
        else {
            return "barrel_unknown";
        };
        if !contains_ascii_ignore_case(&shape, b"barrel") {
            return "barrel_invalid_target";
        }
        let Some(player_pos) = self.sessions.get(&session).map(|s| s.spawn_pos) else {
            return "barrel_no_player";
        };
        let d_sq = (player_pos[0] - position[0]).powi(2)
            + (player_pos[1] - position[1]).powi(2)
            + (player_pos[2] - position[2]).powi(2);
        if d_sq > 4.5 * 4.5 {
            return "barrel_out_of_range";
        }
        if want_open {
            self.open_barrels.insert(net_id);
        } else {
            self.open_barrels.remove(&net_id);
        }
        let holes = is_holes || contains_ascii_ignore_case(&shape, b"barrelholes");
        let sync = if holes {
            encode_barrel_holes_script_sync(want_open, !want_open)
        } else {
            encode_barrel_script_sync(want_open, !want_open)
        };
        if let Ok(pkt) = ReplicationMessage::UpdateEntityAiIncremental(
            UpdateEntityAiIncrementalMsg::script_sync(object_id, sync),
        )
        .encode_framed()
        {
            self.broadcast_bubble_reliable_for_net_id(server, net_id, Some(session), &pkt);
        }
        if want_open {
            "barrel_opened"
        } else {
            "barrel_closed"
        }
    }

    fn base_structure_packet(st: &BaseStructureState) -> Option<Vec<u8>> {
        let sync = if st.kind == BaseStructureKind::Fence {
            encode_fence_script_sync(
                st.sync_parts_01,
                st.sync_parts_02,
                st.sync_parts_03,
                st.interacted_part_id,
                st.performed_action_id,
                st.gate_state,
                st.has_base,
                st.is_opened,
            )
        } else {
            encode_base_building_script_sync(
                st.sync_parts_01,
                st.sync_parts_02,
                st.sync_parts_03,
                st.interacted_part_id,
                st.performed_action_id,
                st.has_base,
            )
        };
        ReplicationMessage::UpdateEntityAiIncremental(
            UpdateEntityAiIncrementalMsg::script_sync(st.entity_oid, sync),
        )
        .encode_framed()
        .ok()
    }

    fn broadcast_base_structure_sync<
        I: DatagramIo,
        N: ControlNotifier,
        A: MissAdmissionPolicy,
        C: ProcessedServices,
    >(
        &self,
        server: &mut ServerInputRuntime<I, N, A, C>,
        struct_net_id: NetId,
        st: &BaseStructureState,
        extra_session: Option<SessionId>,
    ) {
        if let Some(pkt) = Self::base_structure_packet(st) {
            self.broadcast_bubble_reliable_for_net_id(server, struct_net_id, extra_session, &pkt);
        }
    }

    fn broadcast_energy_item_sync<
        I: DatagramIo,
        N: ControlNotifier,
        A: MissAdmissionPolicy,
        C: ProcessedServices,
    >(
        &self,
        server: &mut ServerInputRuntime<I, N, A, C>,
        item_net_id: NetId,
        state: &ActiveEnergyItemState,
        extra_session: Option<SessionId>,
    ) {
        let sync = encode_active_energy_item_sync(state);
        if let Ok(pkt) = ReplicationMessage::UpdateEntityAiIncremental(
            UpdateEntityAiIncrementalMsg::script_sync(state.object_id, sync),
        )
        .encode_framed()
        {
            self.broadcast_bubble_reliable_for_net_id(server, item_net_id, extra_session, &pkt);
        }
    }

    fn resolve_target_or_hands_item_oid(
        &self,
        session: SessionId,
        main_item_oid: Option<u64>,
        target_oid: Option<u64>,
    ) -> Option<u64> {
        main_item_oid
            .filter(|&oid| oid != 0)
            .or_else(|| target_oid.filter(|&oid| oid != 0))
            .or_else(|| self.session_hands_item.get(&session).copied())
    }

    fn execute_toggle_energy_item<
        I: DatagramIo,
        N: ControlNotifier,
        A: MissAdmissionPolicy,
        C: ProcessedServices,
    >(
        &mut self,
        server: &mut ServerInputRuntime<I, N, A, C>,
        session: SessionId,
        main_item_oid: Option<u64>,
        target_oid: Option<u64>,
        turn_on: bool,
        now_ms: u64,
    ) -> &'static str {
        let Some(item_oid) = self.resolve_target_or_hands_item_oid(session, main_item_oid, target_oid)
        else {
            return "energy_item_missing";
        };
        let Some((net_id, shape)) = self
            .world_runtime
            .registry()
            .get_by_object_id(item_oid)
            .map(|o| (o.net_id, o.shape.clone()))
        else {
            return "energy_item_unknown";
        };
        let kind = ActiveEnergyItemKind::classify(&shape);
        let (default_energy, qty_max) = kind.defaults();
        let entry = self
            .active_energy_items
            .entry(net_id)
            .or_insert_with(|| ActiveEnergyItemState {
                object_id: item_oid,
                kind,
                owner_session: Some(session),
                switched_on: false,
                energy_remaining: default_energy,
                energy_max: default_energy,
                qty_max,
                burn_elapsed_secs: 0.0,
                radio_channel: 0,
                burning_state: 0,
                last_sync_ms: now_ms,
            });
        entry.owner_session = Some(session);
        if turn_on && entry.energy_remaining <= 0.0 {
            return "energy_item_empty";
        }
        entry.switched_on = turn_on;
        entry.last_sync_ms = now_ms;
        if entry.kind == ActiveEnergyItemKind::Roadflare {
            entry.burning_state = if turn_on { 1 } else { 4 };
        }
        let snapshot = entry.clone();
        self.broadcast_energy_item_sync(server, net_id, &snapshot, Some(session));
        self.sync_session_radio_freq(session);
        if turn_on {
            "energy_item_switched_on"
        } else {
            "energy_item_switched_off"
        }
    }

    fn execute_open_item<
        I: DatagramIo,
        N: ControlNotifier,
        A: MissAdmissionPolicy,
        C: ProcessedServices,
    >(
        &mut self,
        server: &mut ServerInputRuntime<I, N, A, C>,
        session: SessionId,
        main_item_oid: Option<u64>,
        now_ms: u64,
    ) -> &'static str {
        let Some(old_oid) = self.resolve_target_or_hands_item_oid(session, main_item_oid, None) else {
            return "open_item_missing";
        };
        let Some((old_net_id, old_shape)) = self
            .world_runtime
            .registry()
            .get_by_object_id(old_oid)
            .map(|o| (o.net_id, o.shape.clone()))
        else {
            return "open_item_unknown";
        };
        let Some(opened_cls) = opened_food_classname(&old_shape) else {
            return "open_item_non_can";
        };
        let Some((player_net_id, player_oid, player_pos, player_yaw)) = self
            .sessions
            .get(&session)
            .and_then(|s| Some((s.world_net_id?, s.world_object_id?, s.spawn_pos, s.spawn_yaw)))
        else {
            return "open_item_no_player";
        };
        self.despawn_and_broadcast_delete(server, old_net_id, Some(session));
        self.active_energy_items.remove(&old_net_id);
        let spec = NetworkObjectSpec {
            kind: EntityKind::Item,
            shape: opened_cls.to_owned(),
            position: player_pos,
            orientation: yaw_to_mat3(player_yaw),
            scale: 1.0,
            parent_net_id: Some(player_net_id),
            local: false,
            initial_flags: 0,
        };
        let Ok(new_net_id) = self.world_runtime.spawn_world_object(spec, now_ms) else {
            return "open_item_spawn_failed";
        };
        if let Some(q_state) = default_item_quantity_for_classname(opened_cls) {
            self.world_runtime.register_item_quantity(new_net_id, q_state);
        }
        self.world_runtime.set_item_location(
            new_net_id,
            CreateLocation::Hands {
                parent_net_id: player_oid,
            },
        );
        if let Some(new_oid) = self
            .world_runtime
            .registry()
            .get(new_net_id)
            .map(|o| o.object_id)
        {
            self.session_hands_item.insert(session, new_oid);
        }
        self.force_replication_refresh = true;
        self.db_dirty = true;
        "item_opened"
    }

    pub(super) fn apply_player_fall_check<
        I: DatagramIo,
        N: ControlNotifier,
        A: MissAdmissionPolicy,
        C: ProcessedServices,
    >(
        &mut self,
        server: &mut ServerInputRuntime<I, N, A, C>,
        session: SessionId,
        prev_pos: [f32; 3],
        pos: [f32; 3],
        now_ms: u64,
        journal: &Journal,
    ) {
        let Some((uid, dpnid, oid, ready, climbing, seated, prev_peak, prev_ticks)) =
            self.sessions.get(&session).map(|s| {
                (
                    s.uid.clone(),
                    s.dpnid,
                    s.world_object_id,
                    s.client_sim_ready,
                    s.climbing_ladder,
                    s.seated_vehicle_oid.is_some(),
                    s.fall_peak_y,
                    s.fall_descending_ticks,
                )
            })
        else {
            return;
        };
        if !ready || climbing || seated {
            if let Some(s) = self.sessions.get_mut(&session) {
                s.fall_peak_y = None;
                s.fall_descending_ticks = 0;
            }
            return;
        }
        let terrain_h = self
            .terrain
            .as_ref()
            .and_then(|tf| tf.height_at(pos[0], pos[2]).ok())
            .unwrap_or(pos[1]);
        let above_terrain = pos[1] - terrain_h;
        let step_drop = prev_pos[1] - pos[1];
        if pos[1] < prev_pos[1] - 0.04 {
            if above_terrain > 0.65 || step_drop > 0.60 || prev_ticks >= 2 {
                if let Some(s) = self.sessions.get_mut(&session) {
                    s.fall_peak_y = Some(prev_peak.map_or(prev_pos[1], |p| p.max(prev_pos[1])));
                    s.fall_descending_ticks = prev_ticks.saturating_add(1);
                }
            } else if prev_peak.is_some() && above_terrain <= 0.35 && step_drop < 0.45 {
                if let Some(s) = self.sessions.get_mut(&session) {
                    s.fall_peak_y = None;
                    s.fall_descending_ticks = 0;
                }
            }
            return;
        }
        let peak_drop_m = prev_peak.map_or(0.0, |p| (p - pos[1]).max(0.0));
        if (prev_ticks >= 2 || peak_drop_m >= 3.5)
            && let Some(peak_y) = prev_peak
            && pos[1] >= prev_pos[1] - 0.025
        {
            if let Some(s) = self.sessions.get_mut(&session) {
                s.fall_peak_y = None;
                s.fall_descending_ticks = 0;
            }
            let raw_height = (peak_y - pos[1]).max(0.0);
            let eff_height = if self.water_at(pos).is_some_and(|w| w.swimming(pos[1])) {
                raw_height * 0.5
            } else {
                raw_height
            };
            let (health_dmg, shock_dmg, broken_legs, bleed) = compute_fall_damage(eff_height);
            if health_dmg <= 0.0 || self.sessions.get(&session).is_some_and(|s| s.god_mode) {
                return;
            }
            let (alive_after, hp_after, legs_state_opt) = {
                let Some(sim) = self.enforce_mission.player_sim_mut(&uid) else {
                    return;
                };
                if !sim.is_alive() {
                    return;
                }
                sim.vitals.health = (sim.vitals.health - health_dmg).max(0.0);
                sim.vitals.shock = (sim.vitals.shock + shock_dmg).min(100.0);
                if bleed {
                    sim.vitals.bleeding_sources = (sim.vitals.bleeding_sources + 1).min(8);
                }
                let broke = broken_legs && sim.medical.inflict_leg_fracture();
                (
                    sim.vitals.is_alive(),
                    sim.vitals.health,
                    broke.then_some(sim.medical.broken_legs_state),
                )
            };
            eprintln!(
                "[stage4] player_fall_damage uid={uid} height={eff_height:.2} dmg={health_dmg:.1} hp_after={hp_after:.1} broken_legs={broken_legs}"
            );
            if let Ok(dh) = SyncJunctureMsg::damage_hit(1, 0.0, health_dmg, broken_legs, false)
                && let Ok(pkt) = ReplicationMessage::SyncJuncture(dh).encode_framed()
            {
                let _ = server.send_reliable_game_message(session, &pkt);
            }
            if let Some(legs_state) = legs_state_opt {
                if let Some(s) = self.sessions.get_mut(&session) {
                    s.last_synced_broken_legs = legs_state;
                }
                if let Ok(pkt) = ReplicationMessage::SyncJuncture(SyncJunctureMsg::broken_legs(
                    i32::from(legs_state),
                ))
                .encode_framed()
                {
                    let _ = server.send_reliable_game_message(session, &pkt);
                }
            }
            self.sync_session_vitals(server, session);
            if !alive_after {
                self.finalize_player_death(
                    server,
                    session,
                    oid.unwrap_or(0),
                    0,
                    false,
                    now_ms,
                );
            }
            self.db_dirty = true;
            record(
                journal,
                Event {
                    stage: "player_fall_damage",
                    length: 0,
                    source: None,
                    sha256: None,
                    classification: Some(if alive_after { "fall_injury" } else { "fall_fatal" }),
                    matched_header: Some(serde_json::json!({
                        "dpnid": dpnid,
                        "fall_height_m": eff_height,
                        "health_dmg": health_dmg,
                        "broken_legs": broken_legs,
                        "ts_ms": now_ms,
                    })),
                },
            );
        } else if prev_ticks > 0 && pos[1] >= prev_pos[1] - 0.025 {
            if let Some(s) = self.sessions.get_mut(&session) {
                s.fall_peak_y = None;
                s.fall_descending_ticks = 0;
            }
        }
    }

    #[inline]
    fn is_vehicle_active(v: &VehicleRuntimeState) -> bool {
        v.engine_on
            || v.driver_oid().is_some()
            || v.speed_ms != 0.
            || v.last_crash_ms != 0
            || v.horn_mode != 0
            || v.push_sound_active
            || v.velocity[1].abs() > 0.01
    }

    #[inline]
    fn vehicle_cell_coord(x: f32) -> i32 {
        (x * (1.0 / 64.0)).floor() as i32
    }

    #[inline]
    fn pack_vehicle_cell(cx: i32, cz: i32) -> i64 {
        ((cx as i64) << 32) | (cz as u32 as i64)
    }

    #[inline]
    fn seat_world_position_with_ori(
        v: &VehicleRuntimeState,
        seat_idx: usize,
        m: &[f32; 9],
    ) -> [f32; 3] {
        let local = v
            .spec
            .seat_local_offsets
            .get(seat_idx)
            .copied()
            .unwrap_or([0.0, 0.7, 0.0]);
        [
            v.position[0] + local[0] * m[0] + local[1] * m[3] + local[2] * m[6],
            v.position[1] + local[0] * m[1] + local[1] * m[4] + local[2] * m[7],
            v.position[2] + local[0] * m[2] + local[1] * m[5] + local[2] * m[8],
        ]
    }

    #[inline]
    fn session_id_for_player_oid(&self, player_oid: u64) -> Option<SessionId> {
        if let Some(&dpnid) = self.object_id_to_dpnid.get(&player_oid)
            && let Some(&sid) = self.dpnid_to_session.get(&(dpnid.max(1) as u32))
            && self
                .sessions
                .get(&sid)
                .is_some_and(|s| s.world_object_id == Some(player_oid))
        {
            return Some(sid);
        }
        self.sessions
            .values()
            .find(|s| s.world_object_id == Some(player_oid))
            .map(|s| s.session)
    }

    fn broadcast_bubble_reliable_lazy<
        I: DatagramIo,
        N: ControlNotifier,
        A: MissAdmissionPolicy,
        C: ProcessedServices,
    >(
        sessions: &HashMap<SessionId, ActivePlayerSession>,
        world_runtime: &WorldReplicationRuntime,
        server: &mut ServerInputRuntime<I, N, A, C>,
        net_id: NetId,
        extra_session: Option<SessionId>,
        pkt_buf: &mut Vec<u8>,
        mut encode: impl FnMut(&mut Vec<u8>) -> bool,
    ) {
        let mut encoded = false;
        let mut sent_extra = false;
        for sess in sessions.values() {
            let is_extra = extra_session == Some(sess.session);
            if is_extra
                || (sess.client_state >= 9
                    && world_runtime
                        .client_bubble(sess.dpnid.max(1) as u32)
                        .is_some_and(|b| b.known_objects().contains(&net_id)))
            {
                if !encoded {
                    pkt_buf.clear();
                    if !encode(pkt_buf) {
                        return;
                    }
                    encoded = true;
                }
                let _ = server.send_reliable_game_message(sess.session, pkt_buf);
                if is_extra {
                    sent_extra = true;
                }
            }
        }
        if let Some(extra) = extra_session
            && !sent_extra
        {
            if !encoded {
                pkt_buf.clear();
                if !encode(pkt_buf) {
                    return;
                }
            }
            let _ = server.send_reliable_game_message(extra, pkt_buf);
        }
    }

    fn ensure_vehicle_state(&mut self, net_id: NetId) -> Option<u64> {
        if let Some(v) = self.vehicles.get(&net_id) {
            return Some(v.object_id);
        }
        let reg = self.world_runtime.registry();
        let obj = reg.get(net_id)?;
        if obj.kind != EntityKind::Vehicle {
            return None;
        }
        let oid = obj.object_id;
        let yaw = obj.orientation[6].atan2(obj.orientation[8]);
        let mut v =
            VehicleRuntimeState::new_with_defaults(oid, obj.shape.clone(), obj.position, yaw);
        let mut cleared_defaults = false;
        for &cid in reg.children_of(net_id) {
            let Some(c) = reg.get(cid) else {
                continue;
            };
            if !matches!(
                self.world_runtime.item_location(cid),
                Some(CreateLocation::Attachment { .. })
            ) {
                continue;
            }
            if !cleared_defaults {
                v.parts = dayz_enforce::vehicles::VehiclePartsState::empty(&v.spec);
                cleared_defaults = true;
            }
            let hp = self.item_health.get(&cid).copied().unwrap_or(100.0) / 100.0;
            v.parts.attach_part(&v.spec, c.object_id, &c.shape, hp);
        }
        self.vehicles.insert(net_id, v);
        self.vehicle_by_object_id.insert(oid, net_id);
        Some(oid)
    }

    fn find_vehicle_near(
        &mut self,
        target_oid: Option<u64>,
        pos: [f32; 3],
        max_dist: f32,
    ) -> Option<(NetId, u64)> {
        let max_sq = max_dist * max_dist;
        if let Some(toid) = target_oid.filter(|&o| o != 0) {
            let obj = self.world_runtime.registry().get_by_object_id(toid)?;
            let dx = pos[0] - obj.position[0];
            let dy = pos[1] - obj.position[1];
            let dz = pos[2] - obj.position[2];
            if obj.kind != EntityKind::Vehicle
                || !obj.is_active()
                || !(dx * dx + dy * dy + dz * dz <= max_sq)
            {
                return None;
            }
            let net_id = obj.net_id;
            return Some((net_id, self.ensure_vehicle_state(net_id)?));
        }

        let mut candidates = core::mem::take(&mut self.vehicle_scratch.spatial_candidates);
        let mut untracked = core::mem::take(&mut self.vehicle_scratch.untracked_vehicles);
        untracked.clear();
        let query_ok = self
            .world_runtime
            .spatial_grid()
            .query_candidates_into(pos, max_dist, &mut candidates)
            .is_ok();
        let mut best: Option<(NetId, u64, f32)> = None;
        if query_ok {
            let reg = self.world_runtime.registry();
            for &net_id in &candidates {
                if let Some(v) = self.vehicles.get(&net_id) {
                    let dx = v.position[0] - pos[0];
                    let dy = v.position[1] - pos[1];
                    let dz = v.position[2] - pos[2];
                    let d_sq = dx * dx + dy * dy + dz * dz;
                    if d_sq <= max_sq
                        && best.is_none_or(|b| d_sq.total_cmp(&b.2).is_lt())
                    {
                        best = Some((net_id, v.object_id, d_sq));
                    }
                } else if let Some(obj) = reg.get(net_id)
                    && obj.kind == EntityKind::Vehicle
                    && obj.is_active()
                {
                    let dx = obj.position[0] - pos[0];
                    let dy = obj.position[1] - pos[1];
                    let dz = obj.position[2] - pos[2];
                    if dx * dx + dy * dy + dz * dz <= max_sq {
                        untracked.push(net_id);
                    }
                }
            }
            for &net_id in &untracked {
                if self.ensure_vehicle_state(net_id).is_some()
                    && let Some(v) = self.vehicles.get(&net_id)
                {
                    let dx = v.position[0] - pos[0];
                    let dy = v.position[1] - pos[1];
                    let dz = v.position[2] - pos[2];
                    let d_sq = dx * dx + dy * dy + dz * dz;
                    if d_sq <= max_sq
                        && best.is_none_or(|b| d_sq.total_cmp(&b.2).is_lt())
                    {
                        best = Some((net_id, v.object_id, d_sq));
                    }
                }
            }
        }
        self.vehicle_scratch.spatial_candidates = candidates;
        self.vehicle_scratch.untracked_vehicles = untracked;
        best.map(|(nid, oid, _)| (nid, oid))
    }

    fn broadcast_vehicle_crew_sync<
        I: DatagramIo,
        N: ControlNotifier,
        A: MissAdmissionPolicy,
        C: ProcessedServices,
    >(
        &mut self,
        server: &mut ServerInputRuntime<I, N, A, C>,
        vehicle_net_id: NetId,
        extra_session: Option<SessionId>,
    ) {
        let Some(v) = self.vehicles.get(&vehicle_net_id) else {
            return;
        };
        let mut pkt_buf = core::mem::take(&mut self.vehicle_scratch.pkt_buf);
        Self::broadcast_bubble_reliable_lazy(
            &self.sessions,
            &self.world_runtime,
            server,
            vehicle_net_id,
            extra_session,
            &mut pkt_buf,
            |buf| {
                let msg = UpdateTransportMsg::crew_update(v.object_id, v.crew_network_ids());
                let wrapped = if v.kind == VehicleKind::Boat {
                    ReplicationMessage::UpdateTransport(msg)
                } else {
                    ReplicationMessage::UpdateCar(msg)
                };
                wrapped.encode_framed_into(buf).is_ok()
            },
        );
        self.vehicle_scratch.pkt_buf = pkt_buf;
    }

    fn broadcast_vehicle_lights_sync<
        I: DatagramIo,
        N: ControlNotifier,
        A: MissAdmissionPolicy,
        C: ProcessedServices,
    >(
        &mut self,
        server: &mut ServerInputRuntime<I, N, A, C>,
        vehicle_net_id: NetId,
        headlights_on: bool,
        extra_session: Option<SessionId>,
    ) {
        let Some(v) = self.vehicles.get(&vehicle_net_id) else {
            return;
        };
        let mut pkt_buf = core::mem::take(&mut self.vehicle_scratch.pkt_buf);
        Self::broadcast_bubble_reliable_lazy(
            &self.sessions,
            &self.world_runtime,
            server,
            vehicle_net_id,
            extra_session,
            &mut pkt_buf,
            |buf| {
                let mut msg = UpdateTransportMsg::lights_update(v.object_id, headlights_on);
                msg.crew = Some(v.crew_network_ids());
                let wrapped = if v.kind == VehicleKind::Boat {
                    ReplicationMessage::UpdateTransport(msg)
                } else {
                    ReplicationMessage::UpdateCar(msg)
                };
                wrapped.encode_framed_into(buf).is_ok()
            },
        );
        self.vehicle_scratch.pkt_buf = pkt_buf;
    }

    fn broadcast_vehicle_netsync<
        I: DatagramIo,
        N: ControlNotifier,
        A: MissAdmissionPolicy,
        C: ProcessedServices,
    >(
        &mut self,
        server: &mut ServerInputRuntime<I, N, A, C>,
        vehicle_net_id: NetId,
        crash_severity: u8,
        extra_session: Option<SessionId>,
    ) {
        let Some(v) = self.vehicles.get(&vehicle_net_id) else {
            return;
        };
        let mut pkt_buf = core::mem::take(&mut self.vehicle_scratch.pkt_buf);
        Self::broadcast_bubble_reliable_lazy(
            &self.sessions,
            &self.world_runtime,
            server,
            vehicle_net_id,
            extra_session,
            &mut pkt_buf,
            |buf| {
                write_uleb128_u32(buf, MSG_UPDATE_ENTITY_AI_INCREMENTAL);
                buf.push(1);
                write_uleb128_u64(buf, v.object_id);
                match v.kind {
                    VehicleKind::Car | VehicleKind::Truck | VehicleKind::Motorbike => {
                        let sync = encode_car_script_sync_array(
                            i32::from(v.horn_mode),
                            v.last_engine_sound_state,
                            i32::from(v.horn_mode),
                            v.brakes_pressed,
                            crash_severity == 1,
                            crash_severity >= 2,
                            false,
                        );
                        buf.push(sync.len() as u8);
                        buf.extend_from_slice(&sync);
                    }
                    VehicleKind::Boat => {
                        let sync = encode_boat_script_sync_array(
                            v.engine_stalled_no_fuel_signal,
                            v.push_sound_active,
                            crash_severity == 1,
                            crash_severity >= 2,
                            false,
                        );
                        buf.push(sync.len() as u8);
                        buf.extend_from_slice(&sync);
                    }
                }
                true
            },
        );
        self.vehicle_scratch.pkt_buf = pkt_buf;
    }

    pub(super) fn persist_vehicle_state(&mut self, vehicle_net_id: NetId) {
        let _ = self.ensure_vehicle_state(vehicle_net_id);
        let Some(v) = self.vehicles.get(&vehicle_net_id) else {
            return;
        };
        let Some(store) = self.world_store.as_mut() else {
            return;
        };
        let persisted_oid = self
            .ce_persisted_ids
            .get(&vehicle_net_id)
            .copied()
            .unwrap_or(v.object_id);
        let prev_digest = self.vehicle_last_persisted.get(&vehicle_net_id).copied();
        let Some((payload, digest)) = vehicle_world::save_with_scratch_if_changed(
            &mut self.vehicle_save_scratch,
            &self.world_runtime,
            &self.item_health,
            &self.weapon_states,
            &self.magazine_ammo,
            persisted_oid,
            vehicle_net_id,
            v,
            prev_digest,
            |child_id| self.ce_persisted_ids.contains_key(&child_id),
        ) else {
            return;
        };
        let result = store.upsert(PersistedWorldObject {
            object_id: persisted_oid,
            kind: WorldObjectKind::Vehicle,
            classname: v.classname.clone(),
            position: v.position,
            yaw: v.yaw,
            health01: v.chassis_health01,
            state_flags: u32::from(v.parts.doors_open_mask),
            payload,
        });
        if let Err(err) = result {
            eprintln!("[vehicles] could not save {}: {err:?}", v.object_id);
        } else {
            // Otherwise nested cargo and attachments could also respawn as ground loot.
            for &child in self.vehicle_save_scratch.saved_children() {
                if let Some(saved) = self.ce_persisted_ids.remove(&child) {
                    store.remove(saved);
                }
            }
            self.vehicle_last_persisted.insert(vehicle_net_id, digest);
            self.world_store_dirty = true;
        }
    }

    fn sync_seated_player_pose(
        &mut self,
        player_oid: u64,
        seat_pos: [f32; 3],
        yaw: f32,
        now_ms: u64,
    ) {
        let Some(sid) = self.session_id_for_player_oid(player_oid) else {
            return;
        };
        if let Some(sess_mut) = self.sessions.get_mut(&sid) {
            let dpnid_u32 = sess_mut.dpnid.max(1) as u32;
            let vec = Vec3::new(seat_pos[0], seat_pos[1], seat_pos[2]);
            if let Some(sim) = self.enforce_mission.player_sim_mut(&sess_mut.uid) {
                sim.position = vec;
                sim.yaw = yaw;
            }
            if let Some(rec) = self.enforce_mission.player_mut(&sess_mut.uid) {
                rec.position = vec;
                rec.yaw = yaw;
            }
            self.movement_validator
                .register_player(u64::from(dpnid_u32), seat_pos);
            let _ = self
                .world_runtime
                .update_player_state(dpnid_u32, seat_pos, yaw, 0, now_ms);
            self.von_relay.update_peer_position(dpnid_u32, seat_pos);
            sess_mut.spawn_pos = seat_pos;
            sess_mut.spawn_yaw = yaw;
            sess_mut.activity = ActivityLevel::Idle;
            self.db_dirty = true;
        }
    }

    fn clear_player_from_vehicle<
        I: DatagramIo,
        N: ControlNotifier,
        A: MissAdmissionPolicy,
        C: ProcessedServices,
    >(
        &mut self,
        server: Option<&mut ServerInputRuntime<I, N, A, C>>,
        player_oid: u64,
        stop_engine_if_driver: bool,
    ) {
        let Some((veh_net_id, seat_idx)) = self.player_vehicle_seat.remove(&player_oid) else {
            return;
        };
        if seat_idx == 0 {
            self.vehicle_driver_inputs.remove(&veh_net_id);
        }
        let mut engine_stopped = false;
        if let Some(v) = self.vehicles.get_mut(&veh_net_id) {
            v.remove_occupant(player_oid);
            if stop_engine_if_driver && seat_idx == 0 && v.engine_on {
                v.stop_engine();
                engine_stopped = true;
            }
        }
        if let Some(sid) = self.session_id_for_player_oid(player_oid)
            && let Some(sess) = self.sessions.get_mut(&sid)
        {
            sess.seated_vehicle_oid = None;
            sess.seated_seat_index = None;
        }
        if let Some(srv) = server {
            self.broadcast_vehicle_crew_sync(srv, veh_net_id, None);
            if engine_stopped {
                self.broadcast_vehicle_netsync(srv, veh_net_id, 0, None);
            }
        }
    }

    fn execute_vehicle_action<
        I: DatagramIo,
        N: ControlNotifier,
        A: MissAdmissionPolicy,
        C: ProcessedServices,
    >(
        &mut self,
        server: &mut ServerInputRuntime<I, N, A, C>,
        session: SessionId,
        kind: ResolvedActionKind,
        main_item_oid: Option<u64>,
        target_oid: Option<u64>,
        component_idx: Option<i32>,
        part_type: Option<&str>,
        now_ms: u64,
    ) -> &'static str {
        let Some((player_oid, ppos, pyaw, current_veh_oid)) =
            self.sessions.get(&session).map(|s| {
                (
                    s.world_object_id.unwrap_or(0),
                    s.spawn_pos,
                    s.spawn_yaw,
                    s.seated_vehicle_oid,
                )
            })
        else {
            return "vehicle_no_session";
        };
        if player_oid == 0 || !self.can_act(session, 0) {
            return "vehicle_cannot_act";
        }

        match kind {
            ResolvedActionKind::VehicleGetIn => {
                if current_veh_oid.is_some() {
                    return "vehicle_already_seated";
                }
                let Some((veh_net_id, veh_oid)) = self.find_vehicle_near(target_oid, ppos, 4.5)
                else {
                    return "vehicle_get_in_missing";
                };
                let pref = component_idx.and_then(|c| (c >= 0).then_some(c as usize));
                let seated = {
                    let Some(v) = self.vehicles.get_mut(&veh_net_id) else {
                        return "vehicle_get_in_missing";
                    };
                    if v.speed_ms.abs() > 3.0 {
                        return "vehicle_moving";
                    }
                    v.enter_seat(player_oid, pref)
                        .map(|idx| (idx, v.seat_world_position(idx), v.yaw))
                };
                let Some((seat_idx, seat_pos, veh_yaw)) = seated else {
                    return "vehicle_full";
                };
                self.player_vehicle_seat
                    .insert(player_oid, (veh_net_id, seat_idx));
                if let Some(sess_mut) = self.sessions.get_mut(&session) {
                    sess_mut.seated_vehicle_oid = Some(veh_oid);
                    sess_mut.seated_seat_index = Some(seat_idx);
                }
                self.sync_seated_player_pose(player_oid, seat_pos, veh_yaw, now_ms);
                self.broadcast_vehicle_crew_sync(server, veh_net_id, Some(session));
                "vehicle_get_in"
            }
            ResolvedActionKind::VehicleGetOut => {
                let Some((veh_net_id, old_seat)) =
                    self.player_vehicle_seat.get(&player_oid).copied()
                else {
                    return "vehicle_not_seated";
                };
                if old_seat == 0 {
                    self.vehicle_driver_inputs.remove(&veh_net_id);
                }
                let exit_res = {
                    let Some(v) = self.vehicles.get_mut(&veh_net_id) else {
                        return "vehicle_get_out_missing";
                    };
                    v.exit_seat(player_oid)
                        .map(|(seat_idx, pos, spd)| (seat_idx, pos, spd, v.yaw))
                };
                let Some((_seat_idx, mut exit_pos, eject_speed, veh_yaw)) = exit_res else {
                    return "vehicle_not_seated";
                };
                self.player_vehicle_seat.remove(&player_oid);
                if let Some(surface) = vehicle_world::surface(
                    self.terrain.as_ref(),
                    &self.static_building_colliders,
                    exit_pos[1],
                    exit_pos[0],
                    exit_pos[2],
                ) {
                    exit_pos[1] = surface.water.unwrap_or(surface.bed);
                }
                if let Some(sess_mut) = self.sessions.get_mut(&session) {
                    sess_mut.seated_vehicle_oid = None;
                    sess_mut.seated_seat_index = None;
                    sess_mut.fall_peak_y = None;
                    sess_mut.fall_descending_ticks = 0;
                }
                self.sync_seated_player_pose(player_oid, exit_pos, veh_yaw, now_ms);
                if eject_speed > 5.0 {
                    let dmg = ((eject_speed - 5.0) * 4.5).clamp(4.0, 55.0);
                    let shock = (dmg * 1.5).clamp(5.0, 75.0);
                    self.apply_vehicle_trauma_and_sync(
                        server, session, player_oid, dmg, shock, now_ms,
                    );
                }
                self.broadcast_vehicle_crew_sync(server, veh_net_id, Some(session));
                "vehicle_get_out"
            }
            ResolvedActionKind::VehicleSwitchSeat => {
                let Some((veh_net_id, old_seat)) = self.player_vehicle_seat.get(&player_oid).copied()
                else {
                    return "vehicle_not_seated";
                };
                let pref = component_idx.and_then(|c| (c >= 0).then_some(c as usize));
                let switched = {
                    let Some(v) = self.vehicles.get_mut(&veh_net_id) else {
                        return "vehicle_switch_missing";
                    };
                    v.switch_seat(player_oid, pref)
                        .map(|idx| (idx, v.seat_world_position(idx), v.yaw))
                };
                let Some((next_idx, seat_pos, veh_yaw)) = switched else {
                    return "vehicle_seat_occupied";
                };
                if next_idx == 0 || old_seat == 0 {
                    self.vehicle_driver_inputs.remove(&veh_net_id);
                }
                self.player_vehicle_seat
                    .insert(player_oid, (veh_net_id, next_idx));
                if let Some(sess_mut) = self.sessions.get_mut(&session) {
                    sess_mut.seated_seat_index = Some(next_idx);
                }
                self.sync_seated_player_pose(player_oid, seat_pos, veh_yaw, now_ms);
                self.broadcast_vehicle_crew_sync(server, veh_net_id, Some(session));
                "vehicle_switch_seat"
            }
            ResolvedActionKind::VehicleStartEngine => {
                let Some(&(veh_net_id, 0)) = self.player_vehicle_seat.get(&player_oid) else {
                    return "vehicle_not_driver";
                };
                let (started, vpos) = {
                    let Some(v) = self.vehicles.get_mut(&veh_net_id) else {
                        return "vehicle_engine_missing";
                    };
                    (v.try_start_engine().is_ok(), v.position)
                };
                self.broadcast_vehicle_netsync(server, veh_net_id, 0, Some(session));
                if started {
                    self.creature_ai.alert_noise(vpos, 45.0, None);
                    self.persist_vehicle_state(veh_net_id);
                    "vehicle_engine_started"
                } else {
                    "vehicle_engine_start_failed"
                }
            }
            ResolvedActionKind::VehicleStopEngine => {
                let Some((veh_net_id, 0)) = self.player_vehicle_seat.get(&player_oid).copied()
                else {
                    return "vehicle_not_seated";
                };
                if let Some(v) = self.vehicles.get_mut(&veh_net_id) {
                    v.stop_engine();
                }
                self.broadcast_vehicle_netsync(server, veh_net_id, 0, Some(session));
                self.persist_vehicle_state(veh_net_id);
                "vehicle_engine_stopped"
            }
            ResolvedActionKind::VehicleFillFluid { action_id } => {
                let Some((veh_net_id, _)) =
                    self.find_vehicle_near(target_oid.or(current_veh_oid), ppos, 4.5)
                else {
                    return "vehicle_fill_missing";
                };
                let Some((item, name)) =
                    main_item_oid.and_then(|oid| self.accessible(session, oid))
                else {
                    return "vehicle_container_missing";
                };
                let Some(q) = self.world_runtime.item_quantity(item) else {
                    return "vehicle_container_empty";
                };
                let Some(remaining) = self
                    .vehicles
                    .get_mut(&veh_net_id)
                    .and_then(|v| vehicle_world::fill(v, action_id, &name, q.quantity))
                else {
                    return "vehicle_fluid_rejected";
                };
                self.set_volume(server, session, item, remaining, now_ms);
                self.db_dirty = true;
                self.persist_vehicle_state(veh_net_id);
                "vehicle_fluid_filled"
            }
            ResolvedActionKind::VehicleDoor { want_open, .. } => {
                let resolved_nid =
                    if let Some((nid, _)) = self.player_vehicle_seat.get(&player_oid).copied() {
                        Some(nid)
                    } else {
                        self.find_vehicle_near(target_oid, ppos, 4.5).map(|x| x.0)
                    };
                let Some(veh_net_id) = resolved_nid else {
                    return "vehicle_door_missing";
                };
                let door_idx = component_idx.unwrap_or(0).clamp(0, 7) as u8;
                let door_update = if let Some(v) = self.vehicles.get_mut(&veh_net_id) {
                    if door_idx >= v.spec.door_count
                        || ((v.parts.doors_open_mask >> door_idx) & 1 != 0) == want_open
                    {
                        return "vehicle_door_unchanged";
                    }
                    let (_, phases) = v.toggle_door(door_idx);
                    Some((v.object_id, v.kind, v.crew_network_ids(), phases))
                } else {
                    None
                };
                if let Some((object_id, kind, crew, phases)) = door_update {
                    let mut pkt_buf = core::mem::take(&mut self.vehicle_scratch.pkt_buf);
                    let upd = UpdateTransportMsg {
                        vehicle: UpdateVehicleMsg {
                            object_id,
                            animations: Some(phases),
                            ..Default::default()
                        },
                        crew: Some(crew),
                        ..Default::default()
                    };
                    let msg = if kind == VehicleKind::Boat {
                        ReplicationMessage::UpdateTransport(upd)
                    } else {
                        ReplicationMessage::UpdateCar(upd)
                    };
                    Self::broadcast_bubble_reliable_lazy(
                        &self.sessions,
                        &self.world_runtime,
                        server,
                        veh_net_id,
                        Some(session),
                        &mut pkt_buf,
                        |buf| msg.encode_framed_into(buf).is_ok(),
                    );
                    self.vehicle_scratch.pkt_buf = pkt_buf;
                }
                self.persist_vehicle_state(veh_net_id);
                "vehicle_door_toggled"
            }
            ResolvedActionKind::VehicleLights => {
                let Some((veh_net_id, 0)) = self.player_vehicle_seat.get(&player_oid).copied()
                else {
                    return "vehicle_not_seated";
                };
                let lights_on = self
                    .vehicles
                    .get_mut(&veh_net_id)
                    .map(|v| v.toggle_headlights())
                    .unwrap_or(false);
                self.broadcast_vehicle_lights_sync(server, veh_net_id, lights_on, Some(session));
                self.persist_vehicle_state(veh_net_id);
                "vehicle_lights_toggled"
            }
            ResolvedActionKind::VehicleHorn { long_horn } => {
                let Some((veh_net_id, 0)) = self.player_vehicle_seat.get(&player_oid).copied()
                else {
                    return "vehicle_not_seated";
                };
                let vpos = if let Some(v) = self.vehicles.get_mut(&veh_net_id) {
                    v.set_horn(if long_horn { 2 } else { 1 });
                    v.position
                } else {
                    ppos
                };
                self.broadcast_vehicle_netsync(server, veh_net_id, 0, Some(session));
                self.creature_ai.alert_noise(vpos, 65.0, None);
                "vehicle_horn"
            }
            ResolvedActionKind::VehiclePush { .. } => {
                let Some((veh_net_id, _)) = self.find_vehicle_near(target_oid, ppos, 4.5) else {
                    return "vehicle_push_missing";
                };
                if current_veh_oid.is_some() {
                    return "vehicle_push_occupied";
                }
                let (old, old_pitch, old_roll, old_push_sound, boat, valid, ori, next) = {
                    let Some(v) = self.vehicles.get_mut(&veh_net_id) else {
                        return "vehicle_push_missing";
                    };
                    if v.has_any_occupant() || v.speed_ms.abs() > 0.5 {
                        return "vehicle_push_occupied";
                    }
                    let old = v.body();
                    let old_pitch = v.pitch;
                    let old_roll = v.roll;
                    let old_push_sound = v.push_sound_active;
                    let boat = v.kind == VehicleKind::Boat;
                    let colliders = &self.static_building_colliders;
                    let terrain_ref = self.terrain.as_ref();
                    let mut valid = true;
                    let ori = v.push([pyaw.sin(), pyaw.cos()], 0.25, |x, z| {
                        let Some(g) = vehicle_world::surface(
                            terrain_ref,
                            colliders,
                            old.position[1],
                            x,
                            z,
                        ) else {
                            valid = false;
                            return (0., [0., 1., 0.], false);
                        };
                        let y = if boat {
                            g.water.unwrap_or(g.bed)
                        } else {
                            g.bed
                        };
                        (y, [0., 1., 0.], g.water.is_some())
                    });
                    let next = v.body();
                    (old, old_pitch, old_roll, old_push_sound, boat, valid, ori, next)
                };
                let mut vehicle_overlap = false;
                if valid
                    && (next.position[1] - old.position[1]).abs() <= 0.5
                    && !vehicle_world::blocked(&self.static_building_colliders, old, next)
                {
                    if self.vehicles.len() > 1 {
                        let mut candidates =
                            core::mem::take(&mut self.vehicle_scratch.spatial_candidates);
                        if self
                            .world_runtime
                            .spatial_grid()
                            .query_candidates_into(next.position, 10.0, &mut candidates)
                            .is_ok()
                        {
                            vehicle_overlap = candidates.iter().any(|&id| {
                                id != veh_net_id
                                    && self
                                        .vehicles
                                        .get(&id)
                                        .is_some_and(|other| next.overlaps(other.body()))
                            });
                        } else {
                            vehicle_overlap = self
                                .vehicles
                                .iter()
                                .any(|(&id, v)| id != veh_net_id && next.overlaps(v.body()));
                        }
                        self.vehicle_scratch.spatial_candidates = candidates;
                    }
                } else {
                    vehicle_overlap = true;
                }
                if vehicle_overlap {
                    if let Some(v) = self.vehicles.get_mut(&veh_net_id) {
                        v.position = old.position;
                        v.pitch = old_pitch;
                        v.roll = old_roll;
                        v.push_sound_active = old_push_sound;
                    }
                    return "vehicle_push_blocked";
                }
                let _ = self.world_runtime.update_entity_transform(
                    veh_net_id,
                    next.position,
                    Some(ori),
                    now_ms,
                );
                if boat {
                    self.broadcast_vehicle_netsync(server, veh_net_id, 0, Some(session));
                }
                self.persist_vehicle_state(veh_net_id);
                "vehicle_pushed"
            }
            ResolvedActionKind::VehicleRepair { action_id } => {
                self.execute_vehicle_repair(
                    server,
                    session,
                    action_id,
                    main_item_oid,
                    target_oid,
                    component_idx,
                    part_type,
                    ppos,
                    current_veh_oid,
                    now_ms,
                )
            }
            _ => "vehicle_ignored",
        }
    }

    fn step_vehicles<
        I: DatagramIo,
        N: ControlNotifier,
        A: MissAdmissionPolicy,
        C: ProcessedServices,
    >(
        &mut self,
        server: &mut ServerInputRuntime<I, N, A, C>,
        now_ms: u64,
    ) {
        if self.vehicles.is_empty() {
            return;
        }
        let dt_ms = if self.last_vehicle_tick_ms == 0 {
            AI_TICK_INTERVAL_MS
        } else {
            now_ms.saturating_sub(self.last_vehicle_tick_ms)
        };
        if dt_ms == 0 {
            return;
        }
        self.last_vehicle_tick_ms = now_ms;
        let dt_secs = (dt_ms as f32 / 1000.0).min(0.25);

        // Parked-fleet fast path: scan vehicles linearly without hashing or sorting, collecting
        // only active vehicles. When all vehicles are parked, return in O(V) with 0 allocs.
        let mut active_ids = core::mem::take(&mut self.vehicle_scratch.active_ids);
        active_ids.clear();
        for (&net_id, v) in &self.vehicles {
            if Self::is_vehicle_active(v) {
                active_ids.push(net_id);
            }
        }
        if active_ids.is_empty() {
            if !self.vehicle_driver_inputs.is_empty() {
                self.vehicle_driver_inputs.clear();
            }
            self.vehicle_scratch.active_ids = active_ids;
            return;
        }
        active_ids.sort_unstable();

        // Prune any stale driver inputs for vehicles that no longer have a driver.
        if !self.vehicle_driver_inputs.is_empty() {
            let vehicles_ref = &self.vehicles;
            self.vehicle_driver_inputs
                .retain(|nid, _| vehicles_ref.get(nid).is_some_and(|v| v.driver_oid().is_some()));
        }

        let mut active_bodies = core::mem::take(&mut self.vehicle_scratch.active_bodies);
        let mut inactive_bodies = core::mem::take(&mut self.vehicle_scratch.inactive_bodies);
        let mut inactive_cells = core::mem::take(&mut self.vehicle_scratch.inactive_cells);
        let mut nearby_bodies = core::mem::take(&mut self.vehicle_scratch.nearby_bodies);
        let mut seats_buf = core::mem::take(&mut self.vehicle_scratch.seats_buf);
        let mut dirty_persist = core::mem::take(&mut self.vehicle_scratch.dirty_persist);
        let mut seat_syncs = core::mem::take(&mut self.vehicle_scratch.seat_syncs);
        let mut crash_injuries = core::mem::take(&mut self.vehicle_scratch.crash_injuries);
        let mut netsync_events = core::mem::take(&mut self.vehicle_scratch.netsync_events);

        active_bodies.clear();
        inactive_bodies.clear();
        inactive_cells.clear();
        dirty_persist.clear();
        seat_syncs.clear();
        crash_injuries.clear();
        netsync_events.clear();

        let check_vehicle_collisions = self.vehicles.len() > 1;
        if check_vehicle_collisions {
            active_bodies.reserve(active_ids.len());
            for &id in &active_ids {
                if let Some(v) = self.vehicles.get(&id) {
                    active_bodies.push(v.body());
                }
            }
            for v in self.vehicles.values() {
                if !Self::is_vehicle_active(v) {
                    inactive_bodies.push(v.body());
                }
            }
            if inactive_bodies.len() > 64 {
                inactive_cells.reserve(inactive_bodies.len());
                for (idx, b) in inactive_bodies.iter().enumerate() {
                    let key = Self::pack_vehicle_cell(
                        Self::vehicle_cell_coord(b.position[0]),
                        Self::vehicle_cell_coord(b.position[2]),
                    );
                    inactive_cells.push((key, idx as u32));
                }
                inactive_cells.sort_unstable_by_key(|&(k, _)| k);
            }
        }

        for (active_idx, &veh_net_id) in active_ids.iter().enumerate() {
            let Some((driver, start_pos, max_spd)) = self.vehicles.get(&veh_net_id).map(|v| {
                (
                    v.driver_oid(),
                    v.position,
                    v.speed_ms
                        .abs()
                        .max(v.spec.max_speed_ms)
                        .max(v.spec.max_reverse_ms),
                )
            }) else {
                continue;
            };
            let fresh = driver.is_some_and(|oid| {
                self.session_id_for_player_oid(oid).is_some_and(|sid| {
                    self.sessions.get(&sid).is_some_and(|s| {
                        s.seated_seat_index == Some(0)
                            && now_ms.saturating_sub(s.last_input_ms) <= 500
                            && self.can_act(sid, 0)
                    })
                })
            });
            let input = if !self.vehicle_driver_inputs.is_empty() {
                if !fresh {
                    self.vehicle_driver_inputs.remove(&veh_net_id);
                    VehicleDriverInput::default()
                } else {
                    self.vehicle_driver_inputs
                        .get(&veh_net_id)
                        .copied()
                        .unwrap_or_default()
                }
            } else {
                VehicleDriverInput::default()
            };

            // Pre-filter candidate other vehicles ONCE per active vehicle before physics substeps.
            nearby_bodies.clear();
            if check_vehicle_collisions {
                let search_r = max_spd * dt_secs + 9.5;
                if search_r.is_finite() {
                    let vx = start_pos[0];
                    let vz = start_pos[2];
                    for (other_idx, &other) in active_bodies.iter().enumerate() {
                        if other_idx != active_idx
                            && (other.position[0] - vx).abs() <= search_r
                            && (other.position[2] - vz).abs() <= search_r
                        {
                            nearby_bodies.push(other);
                        }
                    }
                    if inactive_bodies.len() <= 64 {
                        for &other in &inactive_bodies {
                            if (other.position[0] - vx).abs() <= search_r
                                && (other.position[2] - vz).abs() <= search_r
                            {
                                nearby_bodies.push(other);
                            }
                        }
                    } else {
                        let min_cx = Self::vehicle_cell_coord(vx - search_r);
                        let max_cx = Self::vehicle_cell_coord(vx + search_r);
                        let min_cz = Self::vehicle_cell_coord(vz - search_r);
                        let max_cz = Self::vehicle_cell_coord(vz + search_r);
                        for cx in min_cx..=max_cx {
                            for cz in min_cz..=max_cz {
                                let key = Self::pack_vehicle_cell(cx, cz);
                                let start = inactive_cells.partition_point(|&(k, _)| k < key);
                                for &(k, body_idx) in &inactive_cells[start..] {
                                    if k != key {
                                        break;
                                    }
                                    let other = inactive_bodies[body_idx as usize];
                                    if (other.position[0] - vx).abs() <= search_r
                                        && (other.position[2] - vz).abs() <= search_r
                                    {
                                        nearby_bodies.push(other);
                                    }
                                }
                            }
                        }
                    }
                } else {
                    for (other_idx, &other) in active_bodies.iter().enumerate() {
                        if other_idx != active_idx {
                            nearby_bodies.push(other);
                        }
                    }
                    nearby_bodies.extend_from_slice(&inactive_bodies);
                }
            }

            let terrain_ref = self.terrain.as_ref();
            let (outcome, new_pos, engine_on, health01, stopped_now) = {
                let Some(v) = self.vehicles.get_mut(&veh_net_id) else {
                    continue;
                };
                let colliders = &self.static_building_colliders;
                let origin_y = v.position[1];
                seats_buf.clear();
                seats_buf.extend_from_slice(&v.seats);
                let nearby = nearby_bodies.as_slice();
                let mut out = v.step_in_world(
                    dt_secs,
                    input,
                    |x, z| vehicle_world::surface(terrain_ref, colliders, origin_y, x, z),
                    |old, next| {
                        vehicle_world::blocked(colliders, old, next)
                            || (!nearby.is_empty()
                                && nearby
                                    .iter()
                                    .any(|other| next.overlaps(*other) && !old.overlaps(*other)))
                    },
                );
                if check_vehicle_collisions {
                    active_bodies[active_idx] = v.body();
                }
                if out.crash_severity > 0 {
                    v.last_crash_ms = now_ms;
                } else if v.last_crash_ms != 0 && now_ms.saturating_sub(v.last_crash_ms) >= 250 {
                    // Clear the one-shot impact sound, including on stopped vehicles.
                    v.last_crash_ms = 0;
                    out.netsync_dirty = true;
                }
                if out.crew_dirty {
                    for (i, &seat_opt) in seats_buf.iter().enumerate() {
                        let Some(oid) = seat_opt else {
                            continue;
                        };
                        let mut pos = v.exit_world_position(i);
                        if let Some(surface) = vehicle_world::surface(
                            terrain_ref,
                            colliders,
                            origin_y,
                            pos[0],
                            pos[2],
                        ) {
                            pos[1] = surface.water.unwrap_or(surface.bed);
                        }
                        seat_syncs.push((oid, pos, v.yaw));
                        if out.crash_severity > 0 {
                            crash_injuries.push((oid, out.occupant_damage, out.occupant_shock));
                        }
                    }
                } else if out.moved || out.crash_severity > 0 {
                    for (i, &seat_opt) in seats_buf.iter().enumerate() {
                        let Some(oid) = seat_opt else {
                            continue;
                        };
                        if out.moved {
                            let pos = Self::seat_world_position_with_ori(v, i, &out.orientation);
                            seat_syncs.push((oid, pos, v.yaw));
                        }
                        if out.crash_severity > 0 {
                            crash_injuries.push((oid, out.occupant_damage, out.occupant_shock));
                        }
                    }
                }
                (
                    out,
                    v.position,
                    v.engine_on,
                    v.chassis_health01.min(v.engine_health01),
                    v.speed_ms == 0.,
                )
            };

            if outcome.crew_dirty {
                self.vehicle_driver_inputs.remove(&veh_net_id);
                for &seat_opt in &seats_buf {
                    let Some(oid) = seat_opt else {
                        continue;
                    };
                    self.player_vehicle_seat.remove(&oid);
                    if let Some(sid) = self.session_id_for_player_oid(oid)
                        && let Some(s) = self.sessions.get_mut(&sid)
                    {
                        s.seated_vehicle_oid = None;
                        s.seated_seat_index = None;
                        s.fall_peak_y = None;
                        s.fall_descending_ticks = 0;
                    }
                }
                self.broadcast_vehicle_crew_sync(server, veh_net_id, None);
            }
            if outcome.moved {
                let _ = self.world_runtime.update_entity_transform(
                    veh_net_id,
                    new_pos,
                    Some(outcome.orientation),
                    now_ms,
                );
                self.movement_updates_broadcast += 1;
            }
            if outcome.crash_severity > 0 || outcome.engine_overheated || outcome.netsync_dirty {
                let (level, ruined) = dayz_enforce::combat::health_level_0_to_4(health01, 1.);
                if self
                    .world_runtime
                    .registry()
                    .get(veh_net_id)
                    .is_some_and(|obj| {
                        obj.global_health_level != level || obj.is_destroyed != ruined
                    })
                {
                    let _ = self
                        .world_runtime
                        .set_entity_health(veh_net_id, level, ruined, now_ms);
                }
            }
            if outcome.netsync_dirty
                || outcome.crash_severity > 0
                || ((outcome.moved || engine_on) && now_ms % 1000 < dt_ms)
                || (outcome.moved && stopped_now)
            {
                dirty_persist.push(veh_net_id);
            }
            if outcome.netsync_dirty {
                netsync_events.push((veh_net_id, outcome.crash_severity));
            }
            if engine_on && (now_ms % 500) < dt_ms {
                self.creature_ai.alert_noise(new_pos, 45.0, None);
            }
        }

        for &(oid, seat_pos, yaw) in &seat_syncs {
            self.sync_seated_player_pose(oid, seat_pos, yaw, now_ms);
        }
        for &(oid, dmg, shock) in &crash_injuries {
            if let Some(sid) = self.session_id_for_player_oid(oid) {
                self.apply_vehicle_trauma_and_sync(server, sid, oid, dmg, shock, now_ms);
            }
        }
        for &(veh_net_id, crash_sev) in &netsync_events {
            self.broadcast_vehicle_netsync(server, veh_net_id, crash_sev, None);
        }
        for &net_id in &dirty_persist {
            self.persist_vehicle_state(net_id);
        }

        self.vehicle_scratch.active_ids = active_ids;
        self.vehicle_scratch.active_bodies = active_bodies;
        self.vehicle_scratch.inactive_bodies = inactive_bodies;
        self.vehicle_scratch.inactive_cells = inactive_cells;
        self.vehicle_scratch.nearby_bodies = nearby_bodies;
        self.vehicle_scratch.seats_buf = seats_buf;
        self.vehicle_scratch.dirty_persist = dirty_persist;
        self.vehicle_scratch.seat_syncs = seat_syncs;
        self.vehicle_scratch.crash_injuries = crash_injuries;
        self.vehicle_scratch.netsync_events = netsync_events;
    }

    fn apply_item_wear_or_consume<
        I: DatagramIo,
        N: ControlNotifier,
        A: MissAdmissionPolicy,
        C: ProcessedServices,
    >(
        &mut self,
        server: &mut ServerInputRuntime<I, N, A, C>,
        session: SessionId,
        item_oid: u64,
        consume_qty: f32,
        consume_all: bool,
        damage_hp: f32,
        now_ms: u64,
    ) {
        let Some((item_net_id, qty_opt)) = self
            .world_runtime
            .registry()
            .get_by_object_id(item_oid)
            .map(|obj| (obj.net_id, self.world_runtime.item_quantity(obj.net_id)))
        else {
            return;
        };

        self.db_dirty = true;
        let mut should_delete = consume_all;
        if consume_qty > 0.0
            && !consume_all
            && let Some(_) = qty_opt
            && let Ok((rem, upd_opt)) =
                self.world_runtime
                    .consume_item_quantity(item_net_id, consume_qty, now_ms)
        {
            if rem <= 0.0 {
                should_delete = true;
            } else if let Some(upd_pkt) = upd_opt {
                self.broadcast_bubble_reliable_for_net_id(
                    server,
                    item_net_id,
                    Some(session),
                    &upd_pkt,
                );
            }
        }

        if !should_delete && damage_hp > 0.0 {
            let hp = self.item_health.entry(item_net_id).or_insert(100.0);
            *hp = (*hp - damage_hp).max(0.0);
            let (level, ruined) = dayz_enforce::combat::health_level_0_to_4(*hp, 100.0);
            let _ = self
                .world_runtime
                .set_entity_health(item_net_id, level, ruined, now_ms);
        }

        if !should_delete {
            self.save_ground_condition(item_net_id, self.field.food_stages.get(&item_oid).copied());
        }
        if should_delete {
            if self.session_hands_item.get(&session) == Some(&item_oid) {
                self.session_hands_item.remove(&session);
            }
            self.item_health.remove(&item_net_id);
            if let Ok(sj_pkt) =
                ReplicationMessage::SyncJuncture(SyncJunctureMsg::delete_item(item_oid))
                    .encode_framed()
            {
                let _ = server.send_reliable_game_message(session, &sj_pkt);
            }
            self.despawn_and_broadcast_delete(server, item_net_id, Some(session));
            if self.ce_persisted_ids.contains_key(&item_net_id) {
                self.forget_ce_item(item_net_id);
            } else if let Some(store) = self.world_store.as_mut() {
                self.world_store_dirty |= store.remove(item_oid).is_some();
            }
        }
    }

    fn set_climbing_ladder(&mut self, session: SessionId, climbing: bool, anchor: Option<[f32; 3]>) {
        if let Some(sess) = self.sessions.get_mut(&session) {
            sess.climbing_ladder = climbing;
            sess.ladder_anchor_pos = if climbing { anchor } else { None };
            if !climbing {
                sess.fall_peak_y = None;
                sess.fall_descending_ticks = 0;
            }
        }
    }

    pub(super) fn execute_wash_hands<
        I: DatagramIo,
        N: ControlNotifier,
        A: MissAdmissionPolicy,
        C: ProcessedServices,
    >(
        &mut self,
        server: &mut ServerInputRuntime<I, N, A, C>,
        session: SessionId,
    ) {
        let Some(uid) = self.sessions.get(&session).map(|s| s.uid.clone()) else {
            return;
        };
        if let Some(sim) = self.enforce_mission.player_sim_mut(&uid) {
            sim.medical.clothing_wetness01 = (sim.medical.clothing_wetness01 + 0.03).clamp(0.0, 1.0);
        }
        self.db_dirty = true;
        self.sync_session_vitals(server, session);
    }

    pub(super) fn execute_eat_snow<
        I: DatagramIo,
        N: ControlNotifier,
        A: MissAdmissionPolicy,
        C: ProcessedServices,
    >(
        &mut self,
        server: &mut ServerInputRuntime<I, N, A, C>,
        session: SessionId,
        water: f32,
        temp_drop_c: f32,
    ) {
        let _ = self.apply_player_consumable(server, session, ConsumableEffect::Drink { water });
        if let Some(uid) = self.sessions.get(&session).map(|s| s.uid.clone())
            && let Some(sim) = self.enforce_mission.player_sim_mut(&uid)
        {
            sim.vitals.temperature_c = (sim.vitals.temperature_c - temp_drop_c).max(34.0);
        }
        self.db_dirty = true;
        self.sync_session_vitals(server, session);
    }

    fn execute_repair_item<
        I: DatagramIo,
        N: ControlNotifier,
        A: MissAdmissionPolicy,
        C: ProcessedServices,
    >(
        &mut self,
        server: &mut ServerInputRuntime<I, N, A, C>,
        session: SessionId,
        main_item_oid: Option<u64>,
        target_oid: Option<u64>,
        now_ms: u64,
    ) {
        let tool_oid = main_item_oid
            .filter(|&o| o != 0)
            .or_else(|| self.session_hands_item.get(&session).copied());
        if let Some(tid) = tool_oid {
            self.apply_item_wear_or_consume(server, session, tid, 0.0, false, 5.0, now_ms);
        }
        let target_oid_val = target_oid.unwrap_or(0);
        if target_oid_val == 0 {
            return;
        }
        let Some(target_net_id) = self
            .world_runtime
            .registry()
            .get_by_object_id(target_oid_val)
            .map(|o| o.net_id)
        else {
            return;
        };
        if self.vehicles.contains_key(&target_net_id) {
            if let Some(v) = self.vehicles.get_mut(&target_net_id) {
                v.repair_engine(0.35);
                v.repair_chassis(0.35);
                v.repair_wheels(0.35);
            }
            self.broadcast_vehicle_netsync(server, target_net_id, 0, Some(session));
            self.persist_vehicle_state(target_net_id);
            self.db_dirty = true;
            return;
        }
        let hp = self.item_health.entry(target_net_id).or_insert(50.0);
        *hp = (*hp + 35.0).clamp(0.0, 100.0);
        let (level, ruined) = dayz_enforce::combat::health_level_0_to_4(*hp, 100.0);
        let _ = self
            .world_runtime
            .set_entity_health(target_net_id, level, ruined, now_ms);
        self.db_dirty = true;
    }

    #[allow(clippy::too_many_arguments)]
    fn step_consumable_action<
        I: DatagramIo,
        N: ControlNotifier,
        A: MissAdmissionPolicy,
        C: ProcessedServices,
    >(
        &mut self,
        server: &mut ServerInputRuntime<I, N, A, C>,
        actor_sid: SessionId,
        target_sid: SessionId,
        eff: ConsumableEffect,
        main_item_oid: Option<u64>,
        dt_secs: f32,
        finished_by_time: bool,
        now_ms: u64,
    ) {
        let Some(item_oid) = main_item_oid else {
            return;
        };
        let Some(obj) = self.world_runtime.registry().get_by_object_id(item_oid) else {
            return;
        };
        let item_net_id = obj.net_id;
        let vessel = field::vessel(&obj.shape);
        let qty = self.world_runtime.item_quantity(item_net_id);
        let is_bandage = matches!(eff, ConsumableEffect::Medical(MedicalAction::Bandage { .. }));
        if is_bandage || qty.is_none() {
            if finished_by_time {
                self.apply_consumed_item_medical_effects(target_sid, item_oid, is_bandage, 1.0);
                let _ = self.apply_player_consumable(server, target_sid, eff);
                self.apply_item_wear_or_consume(
                    server,
                    actor_sid,
                    item_oid,
                    1.0,
                    qty.is_none(),
                    0.0,
                    now_ms,
                );
            }
            return;
        }
        let Some(qty) = qty else { return };
        let rate = consumption_rate(eff, qty.quantity_max);
        let drain = (rate * dt_secs).min(qty.quantity);
        if drain <= 0.0 || qty.quantity_max <= 0.0 {
            return;
        }
        let fraction = drain / qty.quantity_max;
        let portion = match eff {
            ConsumableEffect::Eat {
                energy,
                water,
                blood,
            } => ConsumableEffect::Eat {
                energy: energy * fraction,
                water: water * fraction,
                blood: blood * fraction,
            },
            ConsumableEffect::Drink { water } => ConsumableEffect::Drink {
                water: water * fraction,
            },
            _ => return,
        };
        let Ok((remaining, packet)) =
            self.world_runtime
                .consume_item_quantity(item_net_id, drain, now_ms)
        else {
            return;
        };
        self.apply_consumed_item_medical_effects(target_sid, item_oid, false, fraction);
        let _ = self.apply_player_consumable(server, target_sid, portion);
        if remaining <= 0.01 {
            if let Some(s) = self.sessions.get_mut(&actor_sid) {
                s.action_state = PlayerActionState::Idle;
            }
            if !vessel {
                self.apply_item_wear_or_consume(
                    server, actor_sid, item_oid, 0.0, true, 0.0, now_ms,
                );
                return;
            }
            self.field.contaminated.remove(&item_oid);
        }
        if let Some(pkt) = packet {
            self.broadcast_bubble_reliable_for_net_id(server, item_net_id, Some(actor_sid), &pkt);
        }
    }

    fn restore_persisted_gameplay_states(&mut self, persisted_to_live: &HashMap<u64, (NetId, u64)>) {
        let Some(snapshot) = self.world_store.as_ref().map(|s| s.snapshot_sorted()) else {
            return;
        };
        let mut live_objs: Vec<(NetId, u64, String, [f32; 3])> = Vec::new();
        for obj in self.world_runtime.registry().iter_active() {
            live_objs.push((obj.net_id, obj.object_id, obj.shape.clone(), obj.position));
        }
        for persisted in snapshot {
            let matched = persisted_to_live
                .get(&persisted.object_id)
                .copied()
                .or_else(|| {
                    live_objs
                        .iter()
                        .find(|(_, _, cls, pos)| {
                            cls == &persisted.classname
                                && (pos[0] - persisted.position[0]).abs() < 0.05
                                && (pos[1] - persisted.position[1]).abs() < 0.05
                                && (pos[2] - persisted.position[2]).abs() < 0.05
                        })
                        .map(|&(net_id, live_oid, _, _)| (net_id, live_oid))
                });
            let Some((net_id, live_oid)) = matched else {
                continue;
            };
            match persisted.kind {
                WorldObjectKind::Fireplace => {
                    let mut fp = FireplaceState::new(live_oid, persisted.position);
                    if let Some((
                        is_burning,
                        has_ashes,
                        is_oven,
                        has_stone_circle,
                        roof_above,
                        fire_state_raw,
                        fuel,
                        kindling,
                        wetness,
                    )) = decode_world_fireplace_payload(&persisted.payload)
                    {
                        fp.is_burning = is_burning;
                        fp.has_ashes = has_ashes;
                        fp.is_oven = is_oven;
                        fp.has_stone_circle = has_stone_circle;
                        fp.roof_above = roof_above;
                        fp.fire_state = match fire_state_raw {
                            2 => FireplaceFireState::StartFire,
                            3 => FireplaceFireState::SmallFire,
                            4 => FireplaceFireState::NormalFire,
                            5 => FireplaceFireState::EndFire,
                            6 => FireplaceFireState::ExtinguishingFire,
                            7 => FireplaceFireState::ExtinguishedFire,
                            8 => FireplaceFireState::ReignitedFire,
                            _ => FireplaceFireState::NoFire,
                        };
                        fp.fuel_energy = fuel;
                        fp.kindling_energy = kindling;
                        fp.wetness01 = wetness;
                    }
                    self.ce_persisted_ids.insert(net_id, persisted.object_id);
                    if fp.is_burning {
                        self.field.deployed.insert(live_oid);
                    }
                    self.fireplaces.insert(net_id, fp);
                }
                WorldObjectKind::BaseStructure => {
                    let mut bs = BaseStructureState::new(
                        live_oid,
                        &persisted.classname,
                        persisted.position,
                        persisted.yaw,
                    );
                    if let Some((p1, p2, p3, gate, has_base, is_opened, lock_opt)) =
                        decode_world_base_structure_payload(&persisted.payload)
                    {
                        bs.sync_parts_01 = p1;
                        bs.sync_parts_02 = p2;
                        bs.sync_parts_03 = p3;
                        bs.gate_state = gate;
                        bs.has_base = has_base;
                        bs.is_opened = is_opened;
                        bs.combo_lock = lock_opt.map(|(oid, digits, combo, locked)| {
                            let mut l = CombinationLockState::new(oid, digits, combo);
                            if locked { l.lock(); }
                            l
                        });
                    }
                    self.ce_persisted_ids.insert(net_id, persisted.object_id);
                    bs.restore_supplies(&persisted.payload);
                    let has_lock = bs.combo_lock.is_some();
                    if let Some(cargo_tail) =
                        BaseStructureState::extract_cargo_tail(&persisted.payload, has_lock)
                        && let Some((_, _, tree)) =
                            decode_world_container_tree_payload(cargo_tail)
                    {
                        self.restore_persisted_container_children(
                            net_id,
                            live_oid,
                            persisted.position,
                            &tree,
                            false,
                        );
                    }
                    if bs.kind != BaseStructureKind::Tent || bs.has_base {
                        self.field.deployed.insert(live_oid);
                    }
                    self.base_structures.insert(net_id, bs);
                }
                WorldObjectKind::DynamicLoot => {
                    if self.world_runtime.item_quantity(net_id).is_some_and(|q| q.has_food_stage)
                        && let Some(stage) = FoodStageType::from_ground_flags(persisted.state_flags)
                    {
                        self.field.food_stages.insert(live_oid, stage);
                    }
                    if persisted.classname == "GardenPlot" {
                        self.field.restore_plot(live_oid, &persisted.payload, self.elapsed_ms());
                    }
                    if persisted.classname.eq_ignore_ascii_case("BloodBagIV")
                        && let [b'I', b'V', 1, donor] = persisted.payload.as_slice()
                        && let Some(donor) = BloodType::from_u8(*donor)
                    {
                        self.field.blood.insert(live_oid, donor);
                    }
                    self.ce_persisted_ids.insert(net_id, persisted.object_id);
                    let health = persisted.health01.clamp(0.0, 1.0);
                    self.item_health.insert(net_id, health * 100.0);
                    let (level, ruined) = dayz_enforce::combat::health_level_0_to_4(health, 1.0);
                    let _ = self
                        .world_runtime
                        .set_entity_health(net_id, level, ruined, 0);
                    let (wet, qty, _) =
                        decode_world_container_payload(&persisted.payload).unwrap_or_default();
                    self.world_runtime.set_item_wetness(net_id, wet);
                    if let Some(q) = qty {
                        let _ = self.world_runtime.set_item_quantity(net_id, q, 0);
                    }
                    if self
                        .world_runtime
                        .registry()
                        .get(net_id)
                        .is_some_and(|o| o.parent_net_id.is_none())
                    {
                        self.gameplay_rpc.register_ground_item(GroundItemEntry {
                            object_net_id: net_id.raw(),
                            classname: persisted.classname.clone(),
                            position: Vec3::new(
                                persisted.position[0],
                                persisted.position[1],
                                persisted.position[2],
                            ),
                            health01: health,
                        });
                    }
                    if let Some((chambered, is_jammed, mode_idx, hp, ammo, mag_oid)) =
                        decode_world_weapon_payload(&persisted.payload)
                    {
                        if dayz_world::is_firearm_weapon_class(&persisted.classname) {
                            let mut w = WeaponRuntimeState::new(&persisted.classname, chambered);
                            w.internal_ammo_count = ammo;
                            w.is_jammed = is_jammed;
                            w.fire_mode_idx = mode_idx;
                            w.durability_hp = hp;
                            // WP01 stores the previous world's object ID. Resolve it
                            // before rebuilding the parent link in the live registry.
                            if mag_oid != 0
                                && let Some(&(mag_nid, live_mag_oid)) =
                                    persisted_to_live.get(&mag_oid)
                                && self
                                    .world_runtime
                                    .registry()
                                    .get(mag_nid)
                                    .is_some_and(|mag| {
                                        mag.parent_net_id.is_none()
                                            && mag.shape.to_ascii_lowercase().starts_with("mag_")
                                    })
                                && self
                                    .world_runtime
                                    .move_inventory_item(
                                        mag_nid,
                                        CreateLocation::Attachment {
                                            parent_net_id: live_oid,
                                            slot_id: hash37_lower("magazine") as i32,
                                        },
                                        self.elapsed_ms(),
                                    )
                                    .is_ok()
                            {
                                self.gameplay_rpc.unregister_ground_item(mag_nid.raw());
                                w.attached_mag_oid = Some(live_mag_oid);
                            }
                            self.weapon_states.insert(net_id, w);
                        } else if Self::is_ammo_source(&persisted.classname) {
                            self.magazine_ammo.insert(net_id, ammo);
                            if let Some(bullet) =
                                dayz_world::replication_wire::bullet_classname_for_magazine_or_ammo(
                                    &persisted.classname,
                                )
                            {
                                let _ = self.world_runtime.set_magazine_ammo_sync(
                                    net_id,
                                    ammo,
                                    bullet,
                                    ((100.0 - hp) / 100.0).clamp(0.0, 1.0),
                                    self.elapsed_ms(),
                                );
                            }
                        }
                        self.item_health.insert(net_id, hp);
                    }
                    self.restore_ground_transmitter_state(
                        net_id,
                        live_oid,
                        &persisted.classname,
                        &persisted.payload,
                        self.elapsed_ms(),
                    );
                }
                WorldObjectKind::Vehicle => {
                    let mut v = VehicleRuntimeState::new_with_defaults(
                        live_oid,
                        &persisted.classname,
                        persisted.position,
                        persisted.yaw,
                    );
                    if let Some(snap) = decode_vehicle_payload(&persisted.payload) {
                        v.apply_persisted_snapshot(&snap);
                        vehicle_world::restore(
                            &mut self.world_runtime,
                            &mut self.item_health,
                            &mut self.weapon_states,
                            &mut self.magazine_ammo,
                            net_id,
                            &mut v,
                            &persisted.payload,
                        );
                        self.ce_persisted_ids.insert(net_id, persisted.object_id);
                        if self.world_store.is_some() {
                            let digest = vehicle_world::compute_persist_digest(
                                &mut self.vehicle_save_scratch,
                                &self.world_runtime,
                                &self.item_health,
                                &self.weapon_states,
                                &self.magazine_ammo,
                                persisted.object_id,
                                net_id,
                                &v,
                            );
                            self.vehicle_last_persisted.insert(net_id, digest);
                        }
                    }
                    let health = v.engine_health01.min(v.chassis_health01);
                    self.vehicles.insert(net_id, v);
                    self.vehicle_by_object_id.insert(live_oid, net_id);
                    let (level, ruined) = dayz_enforce::combat::health_level_0_to_4(health, 1.);
                    let _ = self.world_runtime.set_entity_health(net_id, level, ruined, 0);
                }
                WorldObjectKind::StashContainer => {
                    if let Some((wetness01, qty_opt, children)) =
                        decode_world_container_tree_payload(&persisted.payload)
                    {
                        let is_buried_stash =
                            persisted.classname.eq_ignore_ascii_case("UndergroundStash");
                        self.ce_persisted_ids.insert(net_id, persisted.object_id);
                        self.world_runtime.set_item_wetness(net_id, wetness01);
                        if let Some(qty) = qty_opt {
                            let _ = self.world_runtime.set_item_quantity(net_id, qty, 0);
                        }
                        self.item_health
                            .insert(net_id, (persisted.health01 * 100.0).clamp(0.0, 100.0));
                        if is_buried_stash {
                            self.gameplay_rpc.unregister_ground_item(net_id.raw());
                        }
                        self.restore_persisted_container_children(
                            net_id,
                            live_oid,
                            persisted.position,
                            &children,
                            is_buried_stash,
                        );
                        if is_buried_stash
                            && let Some(&first_child_nid) =
                                self.world_runtime.registry().children_of(net_id).first()
                            && let Some(first_child_obj) =
                                self.world_runtime.registry().get(first_child_nid)
                        {
                            self.field
                                .buried
                                .insert(live_oid, first_child_obj.object_id);
                        }
                        self.restore_ground_transmitter_state(
                            net_id,
                            live_oid,
                            &persisted.classname,
                            &persisted.payload,
                            self.elapsed_ms(),
                        );
                    }
                }
                _ => {}
            }
        }
        let extra_vehicles: Vec<(NetId, u64, String, [f32; 3], f32)> = self
            .world_runtime
            .registry()
            .iter_active()
            .filter(|o| o.kind == EntityKind::Vehicle && !self.vehicles.contains_key(&o.net_id))
            .map(|o| {
                let yaw = o.orientation[6].atan2(o.orientation[8]);
                (o.net_id, o.object_id, o.shape.clone(), o.position, yaw)
            })
            .collect();
        for (net_id, oid, cls, pos, yaw) in extra_vehicles {
            self.vehicles.insert(
                net_id,
                VehicleRuntimeState::new_with_defaults(oid, cls, pos, yaw),
            );
            self.vehicle_by_object_id.insert(oid, net_id);
        }
    }

    fn execute_medical_action<
        I: DatagramIo,
        N: ControlNotifier,
        A: MissAdmissionPolicy,
        C: ProcessedServices,
    >(
        &mut self,
        server: &mut ServerInputRuntime<I, N, A, C>,
        actor_session: SessionId,
        action_id: i32,
        kind: ResolvedActionKind,
        main_item_oid: Option<u64>,
        target_oid: Option<u64>,
        now_ms: u64,
        journal: Option<&Journal>,
    ) {
        let Some(target_sess) = self.patient(actor_session, action_id, target_oid) else {
            return;
        };
        let item_oid = main_item_oid
            .filter(|&o| o != 0)
            .or_else(|| self.session_hands_item.get(&actor_session).copied());
        let item_cls = item_oid
            .and_then(|oid| self.world_runtime.registry().get_by_object_id(oid))
            .map(|o| o.shape.clone())
            .unwrap_or_default();

        let (target_uid, target_oid_live) = match self.sessions.get(&target_sess) {
            Some(s) => (s.uid.clone(), s.world_object_id.unwrap_or(0)),
            None => return,
        };

        let mut consume_used_item = false;
        let mut dose = 0.0;
        let mut collected = None;
        let mut emit_broken_legs: Option<u8> = None;
        let mut pulse_feedback: Option<String> = None;

        if let Some(sim) = self.enforce_mission.player_sim_mut(&target_uid) {
            match kind {
                ResolvedActionKind::Treatment => match action_id {
                    4 | 5 => {
                        pulse_feedback =
                            Some(format!("Temperature {:.1} °C", sim.vitals.temperature_c))
                    }
                    94 | 95 => {
                        pulse_feedback =
                            Some(format!("Blood type {}", sim.medical.blood_type.label()));
                        consume_used_item = true;
                    }
                    100 | 101 => {
                        collected = sim.medical.collect_blood(&mut sim.vitals);
                        consume_used_item = collected.is_some();
                    }
                    102 | 103 => {
                        pulse_feedback = Some(format!(
                            "Sample blood type {}",
                            sim.medical.blood_type.label()
                        ));
                        consume_used_item = true;
                    }
                    92 | 93 | 158 if sim.is_unconscious => {
                        let reduction = if action_id == 158 { 25.0 } else { 60.0 };
                        sim.vitals.shock = (sim.vitals.shock - reduction).max(0.0);
                    }
                    _ if sim.medical.apply_medicine(&mut sim.vitals, &item_cls) => {
                        if matches!(action_id, 29..=34) {
                            consume_used_item = true;
                        } else {
                            dose = if matches!(action_id, 6 | 7) {
                                10.0
                            } else {
                                1.0
                            };
                        }
                    }
                    _ => {}
                },
                ResolvedActionKind::Splint => {
                    if sim.medical.apply_splint() {
                        consume_used_item = true;
                        emit_broken_legs = Some(sim.medical.broken_legs_state);
                    }
                }
                ResolvedActionKind::Restrain => {
                    let cls = if item_cls.is_empty() {
                        "Handcuffs".to_owned()
                    } else {
                        item_cls.clone()
                    };
                    sim.medical.apply_restraint(&cls);
                    sim.is_restrained = true;
                    consume_used_item = true;
                }
                ResolvedActionKind::Unrestrain => {
                    if sim.medical.struggle_or_unrestrain(1.0, true) {
                        sim.is_restrained = false;
                    }
                }
                ResolvedActionKind::GiveBloodOrSaline => {
                    let low = item_cls.to_ascii_lowercase();
                    if low.contains("saline") {
                        sim.medical.apply_transfusion(&mut sim.vitals, None, 500.0);
                    } else {
                        let Some(donor_bt) =
                            item_oid.and_then(|oid| self.field.blood.get(&oid).copied())
                        else {
                            return;
                        };
                        sim.medical
                            .apply_transfusion(&mut sim.vitals, Some(donor_bt), 500.0);
                    }
                    consume_used_item = true;
                }
                ResolvedActionKind::CheckPulse => {
                    let desc = if !sim.vitals.is_alive() {
                        "No pulse detected".to_owned()
                    } else if sim.vitals.blood >= 3500.0 && sim.vitals.health >= 50.0 {
                        format!("Pulse: strong / regular (BloodType: {})", sim.medical.blood_type.label())
                    } else {
                        format!("Pulse: weak / irregular (BloodType: {})", sim.medical.blood_type.label())
                    };
                    pulse_feedback = Some(desc);
                    if let Some(j) = journal {
                        record(
                            j,
                            Event {
                                stage: "medical_check_pulse",
                                length: 0,
                                source: None,
                                sha256: None,
                                classification: Some("check_pulse"),
                                matched_header: Some(serde_json::json!({
                                    "target_oid": target_oid_live,
                                    "blood_type": sim.medical.blood_type.label(),
                                    "sick": sim.medical.has_any_disease(),
                                    "broken_legs": sim.medical.broken_legs_state,
                                })),
                            },
                        );
                    }
                }
                _ => {}
            }
        }
        if let Some(donor) = collected {
            let pos = self.sessions[&actor_session].spawn_pos;
            let Some(oid) = self.spawn_product("BloodBagFull", pos, now_ms) else {
                if let Some(sim) = self.enforce_mission.player_sim_mut(&target_uid) {
                    sim.vitals.blood += 500.0;
                }
                return;
            };
            self.field.blood.insert(oid, donor);
        }
        if dose > 0.0
            && let Some(oid) = item_oid
        {
            let tracked = self
                .world_runtime
                .registry()
                .get_by_object_id(oid)
                .and_then(|obj| self.world_runtime.item_quantity(obj.net_id))
                .is_some();
            self.apply_item_wear_or_consume(
                server,
                actor_session,
                oid,
                dose,
                !tracked,
                0.0,
                now_ms,
            );
        }
        if let Some(msg_text) = pulse_feedback {
            let msg = ChatMessage {
                channel: ChatChannel::Global as i32,
                quality: 1.0,
                sender: String::new(),
                text: msg_text,
            };
            self.chat_encode_buf.clear();
            if msg.encode_into(&mut self.chat_encode_buf).is_ok() {
                let _ = server.send_reliable_game_message(actor_session, &self.chat_encode_buf);
            }
        }

        if let Some(legs_state) = emit_broken_legs {
            if let Some(s) = self.sessions.get_mut(&target_sess) {
                s.last_synced_broken_legs = legs_state;
            }
            if let Ok(pkt) = ReplicationMessage::SyncJuncture(SyncJunctureMsg::broken_legs(
                i32::from(legs_state),
            ))
            .encode_framed()
            {
                let _ = server.send_reliable_game_message(target_sess, &pkt);
            }
        }

        if consume_used_item && let Some(oid) = item_oid {
            self.apply_item_wear_or_consume(server, actor_session, oid, 1.0, true, 0.0, now_ms);
        }
        self.db_dirty = true;
        self.sync_session_vitals(server, target_sess);
    }

    pub(super) fn apply_consumed_item_medical_effects(
        &mut self,
        session: SessionId,
        item_oid: u64,
        is_bandage: bool,
        fraction: f32,
    ) {
        let Some(uid) = self.sessions.get(&session).map(|s| s.uid.clone()) else {
            return;
        };
        let Some(item) = self.world_runtime.registry().get_by_object_id(item_oid) else {
            return;
        };
        let low = item.shape.to_ascii_lowercase();
        let Some(sim) = self.enforce_mission.player_sim_mut(&uid) else {
            return;
        };
        if is_bandage && (low == "rag" || low.starts_with("rag_")) {
            sim.medical.trigger_disease(DiseaseKind::WoundInfection, 0.35);
        } else if !is_bandage {
            sim.medical.ingest_with_stage(
                &low,
                self.field.food_stages.get(&item_oid).copied(),
                self.field.contaminated.contains(&item_oid),
                fraction,
            );
        }
    }

    pub(super) fn collect_persisted_container_children(
        &self,
        parent_nid: NetId,
        depth: usize,
        budget: &mut usize,
    ) -> Vec<PersistedContainerChild> {
        if depth >= 16 || *budget == 0 {
            return Vec::new();
        }
        let child_ids: Vec<NetId> = self
            .world_runtime
            .registry()
            .children_of(parent_nid)
            .to_vec();
        let mut out = Vec::with_capacity(child_ids.len());
        for cid in child_ids {
            if *budget == 0 {
                break;
            }
            let Some(cobj) = self.world_runtime.registry().get(cid) else {
                continue;
            };
            if !cobj.is_active() {
                continue;
            }
            *budget -= 1;
            let ch_hp01 = self.item_health.get(&cid).copied().unwrap_or(100.0) / 100.0;
            let ch_qty = self.world_runtime.item_quantity(cid).map(|q| q.quantity);
            let (is_attachment, slot_id) = match self.world_runtime.item_location(cid) {
                Some(CreateLocation::Attachment { slot_id, .. }) => (true, *slot_id),
                _ => (false, 0),
            };
            let food_stage = self
                .field
                .food_stages
                .get(&cobj.object_id)
                .map_or(0, |s| *s as u8);
            let ammo_count = self.magazine_ammo.get(&cid).copied();
            let children = self.collect_persisted_container_children(cid, depth + 1, budget);
            out.push(PersistedContainerChild {
                item: PersistedChildItem {
                    classname: cobj.shape.clone(),
                    health01: ch_hp01,
                    quantity: ch_qty,
                    wetness01: self.world_runtime.item_wetness(cid),
                    is_attachment,
                },
                food_stage,
                ammo_count,
                slot_id,
                children,
            });
        }
        out
    }

    fn restore_persisted_container_children(
        &mut self,
        parent_nid: NetId,
        parent_oid: u64,
        pos: [f32; 3],
        children: &[PersistedContainerChild],
        buried: bool,
    ) {
        for node in children {
            let Ok(child_nid) = self.world_runtime.spawn_world_object(
                NetworkObjectSpec {
                    kind: EntityKind::Item,
                    shape: node.item.classname.clone(),
                    position: pos,
                    orientation: yaw_to_mat3(0.0),
                    scale: 1.0,
                    parent_net_id: Some(parent_nid),
                    local: false,
                    initial_flags: 0,
                },
                0,
            ) else {
                continue;
            };
            let Some(child_oid) = self
                .world_runtime
                .registry()
                .get(child_nid)
                .map(|o| o.object_id)
            else {
                continue;
            };
            let loc = if node.item.is_attachment {
                CreateLocation::Attachment {
                    parent_net_id: parent_oid,
                    slot_id: node.slot_id,
                }
            } else {
                CreateLocation::Cargo {
                    parent_net_id: parent_oid,
                    cargo_idx: 0,
                    row: 0,
                    col: 0,
                    flip: false,
                }
            };
            self.world_runtime.set_item_location(child_nid, loc);
            self.world_runtime
                .set_item_wetness(child_nid, node.item.wetness01);
            if let Some(cq) = node.item.quantity {
                let _ = self.world_runtime.set_item_quantity(child_nid, cq, 0);
            }
            let hp01 = node.item.health01.clamp(0.0, 1.0);
            self.item_health.insert(child_nid, hp01 * 100.0);
            let (level, ruined) = dayz_enforce::combat::health_level_0_to_4(hp01, 1.0);
            let _ = self
                .world_runtime
                .set_entity_health(child_nid, level, ruined, 0);
            if node.food_stage != 0
                && let Some(stage) =
                    FoodStageType::from_ground_flags(0x4653_0100 | u32::from(node.food_stage))
            {
                self.field.food_stages.insert(child_oid, stage);
            }
            if let Some(ammo) = node.ammo_count {
                self.magazine_ammo.insert(child_nid, ammo);
                if let Some(bullet) =
                    dayz_world::replication_wire::bullet_classname_for_magazine_or_ammo(
                        &node.item.classname,
                    )
                {
                    let hp = self.item_health.get(&child_nid).copied().unwrap_or(100.0);
                    let _ = self.world_runtime.set_magazine_ammo_sync(
                        child_nid,
                        ammo,
                        bullet,
                        ((100.0 - hp) / 100.0).clamp(0.0, 1.0),
                        self.elapsed_ms(),
                    );
                }
            }
            if buried || parent_oid != 0 {
                self.gameplay_rpc.unregister_ground_item(child_nid.raw());
            }
            self.restore_persisted_container_children(
                child_nid,
                child_oid,
                pos,
                &node.children,
                buried,
            );
        }
    }

    pub(super) fn persist_container_object(&mut self, net_id: NetId) {
        let Some(obj) = self.world_runtime.registry().get(net_id).cloned() else {
            return;
        };
        let mut budget = 512usize;
        let children = self.collect_persisted_container_children(net_id, 0, &mut budget);
        let Some(store) = self.world_store.as_mut() else {
            return;
        };
        let hp01 = self.item_health.get(&net_id).copied().unwrap_or(100.0) / 100.0;
        let qty = self.world_runtime.item_quantity(net_id).map(|q| q.quantity);
        let mut payload = encode_world_container_tree_payload(
            self.world_runtime.item_wetness(net_id),
            qty,
            &children,
        );
        let yaw = obj.orientation[6].atan2(obj.orientation[8]);
        let saved_id = *self.ce_persisted_ids.entry(net_id).or_insert(obj.object_id);
        if mp_sync::is_ground_transmitter_shape(&obj.shape) {
            if let Some(st) = self.active_energy_items.get(&net_id) {
                mp_sync::append_ground_radio_tag(
                    &mut payload,
                    st.switched_on,
                    st.radio_channel,
                    st.energy_remaining,
                );
            } else if let Some(existing) = store.get(saved_id)
                && let Some((on, ch, energy)) = mp_sync::decode_ground_radio_payload(&existing.payload)
            {
                mp_sync::append_ground_radio_tag(&mut payload, on, ch, energy);
            }
        }
        let _ = store.upsert(PersistedWorldObject {
            object_id: saved_id,
            kind: WorldObjectKind::StashContainer,
            classname: obj.shape,
            position: obj.position,
            yaw,
            health01: hp01,
            state_flags: 0,
            payload,
        });
        self.world_store_dirty = true;
    }

    pub(crate) fn is_persistable_world_container(&self, net_id: NetId) -> bool {
        let Some(obj) = self.world_runtime.registry().get(net_id) else {
            return false;
        };
        if !obj.is_active()
            || obj.parent_net_id.is_some()
            || matches!(
                obj.kind,
                EntityKind::DayZPlayer
                    | EntityKind::Vehicle
                    | EntityKind::DayZCreature
                    | EntityKind::Building
            )
            || super::stage5::is_creature_classname(&obj.shape)
            || self.fireplaces.contains_key(&net_id)
            || self.base_structures.contains_key(&net_id)
        {
            return false;
        }
        self.ce_persisted_ids.contains_key(&net_id)
            || self.field.buried.contains_key(&obj.object_id)
            || !self.world_runtime.registry().children_of(net_id).is_empty()
            || self.open_barrels.contains(&net_id)
    }

    fn persist_root_container_if_needed(&mut self, net_id: NetId) {
        if let Some((root, _, _)) = self.root_entity_of(net_id) {
            if self.base_structures.contains_key(&root) {
                self.save_structure(root);
            } else if self.is_persistable_world_container(root) {
                self.persist_container_object(root);
            }
        } else if self.base_structures.contains_key(&net_id) {
            self.save_structure(net_id);
        } else if self.is_persistable_world_container(net_id) {
            self.persist_container_object(net_id);
        }
    }

    fn persist_weapon_or_mag_state(&mut self, net_id: NetId) {
        let Some(obj) = self.world_runtime.registry().get(net_id).cloned() else {
            return;
        };
        if let Some(w) = self.weapon_states.get(&net_id) {
            self.item_health.insert(net_id, w.durability_hp);
        }
        let root = self.root_entity_of(net_id);
        if let Some((vehicle, EntityKind::Vehicle, _)) = root {
            self.persist_vehicle_state(vehicle);
            return;
        }
        let in_player_inventory = matches!(root, Some((_, EntityKind::DayZPlayer, _)));
        let Some(store) = self.world_store.as_mut() else {
            return;
        };
        // Player inventory is saved as a tree. A second DynamicLoot record
        // would also respawn the same item on the ground after a restart.
        if in_player_inventory {
            let saved_id = self.ce_persisted_ids.remove(&net_id).unwrap_or(obj.object_id);
            self.world_store_dirty |= store.remove(saved_id).is_some();
            return;
        }
        let hp = self.item_health.get(&net_id).copied().unwrap_or(100.0);
        let mut payload = if let Some(w) = self.weapon_states.get(&net_id) {
            // Both ends of the attachment link must use the economy's saved IDs.
            let saved_mag_id = w
                .attached_mag_oid
                .and_then(|oid| self.world_runtime.registry().get_by_object_id(oid))
                .and_then(|mag| self.ce_persisted_ids.get(&mag.net_id).copied())
                .unwrap_or(0);
            encode_world_weapon_payload(
                w.has_live_round(),
                w.is_jammed,
                w.fire_mode_idx,
                w.durability_hp,
                w.internal_ammo_count,
                saved_mag_id,
            )
        } else if let Some(&ammo) = self.magazine_ammo.get(&net_id) {
            encode_world_weapon_payload(false, false, 0, hp, ammo, 0)
        } else {
            return;
        };
        let saved_id = *self.ce_persisted_ids.entry(net_id).or_insert(obj.object_id);
        let wetness = self.world_runtime.item_wetness(net_id);
        let quantity = self.world_runtime.item_quantity(net_id).map(|q| q.quantity);
        if wetness > 0.0 || quantity.is_some() {
            payload.extend(encode_world_container_payload(wetness, quantity, &[]));
        }
        let _ = store.upsert(PersistedWorldObject {
            object_id: saved_id,
            kind: WorldObjectKind::DynamicLoot,
            classname: obj.shape,
            position: obj.position,
            yaw: 0.0,
            health01: hp / 100.0,
            state_flags: 0,
            payload,
        });
        self.world_store_dirty = true;
    }

    fn broadcast_bubble_reliable_for_net_id<
        I: DatagramIo,
        N: ControlNotifier,
        A: MissAdmissionPolicy,
        C: ProcessedServices,
    >(
        &self,
        server: &mut ServerInputRuntime<I, N, A, C>,
        net_id: NetId,
        extra_session: Option<SessionId>,
        pkt: &[u8],
    ) {
        let mut sent_extra = false;
        for sess in self.sessions.values() {
            let is_extra = extra_session == Some(sess.session);
            if is_extra
                || (sess.client_state >= 9
                    && self
                        .world_runtime
                        .client_bubble(sess.dpnid.max(1) as u32)
                        .is_some_and(|b| b.known_objects().contains(&net_id)))
            {
                let _ = server.send_reliable_game_message(sess.session, pkt);
                if is_extra {
                    sent_extra = true;
                }
            }
        }
        if let Some(extra) = extra_session
            && !sent_extra
        {
            let _ = server.send_reliable_game_message(extra, pkt);
        }
    }

    fn broadcast_bubble_excluding_session<
        I: DatagramIo,
        N: ControlNotifier,
        A: MissAdmissionPolicy,
        C: ProcessedServices,
    >(
        &self,
        server: &mut ServerInputRuntime<I, N, A, C>,
        origin: [f32; 3],
        exclude_session: SessionId,
        pkt: &[u8],
    ) {
        let radius_sq = LIVE_BUBBLE_RADIUS * LIVE_BUBBLE_RADIUS;
        for sess in self.sessions.values() {
            if sess.session == exclude_session || sess.client_state < 9 {
                continue;
            }
            let dx = sess.spawn_pos[0] - origin[0];
            let dy = sess.spawn_pos[1] - origin[1];
            let dz = sess.spawn_pos[2] - origin[2];
            if dx * dx + dy * dy + dz * dz <= radius_sq {
                let _ = server.send_reliable_game_message(sess.session, pkt);
            }
        }
    }

    fn is_ammo_source(classname: &str) -> bool {
        let low = classname.to_ascii_lowercase();
        low.starts_with("mag_") || low.starts_with("ammo_") || low.starts_with("clip_")
    }

    fn can_act_in_combat(&self, session: SessionId) -> bool {
        self.sessions
            .get(&session)
            .and_then(|s| self.enforce_mission.player_sim(&s.uid))
            .is_some_and(|sim| {
                sim.is_alive() && !sim.is_unconscious && !sim.is_restrained && !sim.is_surrendered
            })
    }

    // Resolve the item's actual owner. Only loose world items use proximity.
    fn combat_item(&mut self, session: SessionId, oid: u64) -> Option<(NetId, String)> {
        let actor = self.sessions.get(&session)?;
        let item = self.world_runtime.registry().get_by_object_id(oid)?;
        if !item.is_active() || item.is_destroyed || item.kind != EntityKind::Item {
            return None;
        }
        let (root, _, pos) = self.root_entity_of(item.net_id)?;
        if root != actor.world_net_id? {
            // A hands update can precede the parent update in the registry.
            if root != item.net_id
                && !self.session_hands_item.get(&session).is_some_and(|held| {
                    self.world_runtime
                        .registry()
                        .get(root)
                        .is_some_and(|o| o.object_id == *held)
                })
            {
                return None;
            }
            self.gameplay_rpc
                .inventory_validator_mut()
                .check_reach(actor.spawn_pos, pos, None)
                .ok()?;
        }
        Some((item.net_id, item.shape.clone()))
    }

    fn held_firearm(&mut self, session: SessionId) -> Option<(u64, NetId, String)> {
        if !self.can_act_in_combat(session) {
            return None;
        }
        let oid = *self.session_hands_item.get(&session)?;
        let (nid, shape) = self.combat_item(session, oid)?;
        dayz_world::is_firearm_weapon_class(&shape).then_some((oid, nid, shape))
    }

    fn default_magazine_capacity_for_classname(classname: &str) -> u16 {
        let low = classname.trim().to_ascii_lowercase();
        // Retail `addons\weapon_magazines.pbo` overrides where `CfgMagazines::count` differs from `*rnd`.
        if low.contains("ij70") {
            return 12;
        }
        if low.contains("stanagcoupled") {
            return 60;
        }
        if low.contains("arrows_quiver") || low.contains("bolts_quiver") {
            return 5;
        }
        if low.contains("shockcartridge") {
            return 1;
        }
        if let Some((prefix, _)) = low.split_once("rnd")
            && let Ok(count) = prefix
                .rsplit(|c: char| !c.is_ascii_digit())
                .next()
                .unwrap_or("")
                .parse::<u16>()
            && count > 0
        {
            return count;
        }
        if low.contains("cmag") && low.contains("40") {
            40
        } else if low.contains("bizon") {
            64
        } else if low.contains("glock")
            || low.contains("fnx")
            || low.contains("cz75")
            || low.contains("cr75")
        {
            15
        } else if low.contains("ij70") || low.contains("makarov") {
            8
        } else if low.contains("1911") {
            7
        } else if low.contains("clip_762x54") {
            5
        } else {
            30
        }
    }

    fn magazine_count(&self, mag_net_id: NetId, classname: &str) -> u16 {
        if let Some(&cnt) = self.magazine_ammo.get(&mag_net_id) {
            return cnt;
        }
        self.world_runtime
            .item_quantity(mag_net_id)
            .map(|q| q.quantity.max(0.0).round() as u16)
            .unwrap_or_else(|| Self::default_ammo_or_mag_capacity(classname))
    }

    fn initial_weapon_state(&self, nid: NetId, classname: &str) -> WeaponRuntimeState {
        let mut state = WeaponRuntimeState::new(classname, false);
        state.durability_hp = self.item_health.get(&nid).copied().unwrap_or(100.0);
        state
    }

    // Spawned and restored attachments may predate the first weapon action.
    fn attached_magazine(&self, weapon: NetId) -> Option<(NetId, u64, String)> {
        let registry = self.world_runtime.registry();
        registry.children_of(weapon).iter().find_map(|&nid| {
            let item = registry.get(nid)?;
            if item.is_active()
                && !item.is_destroyed
                && item.kind == EntityKind::Item
                && matches!(
                    self.world_runtime.item_location(nid),
                    Some(CreateLocation::Attachment { .. })
                )
                && item.shape.to_ascii_lowercase().starts_with("mag_")
            {
                Some((nid, item.object_id, item.shape.clone()))
            } else {
                None
            }
        })
    }

    pub(super) fn ensure_weapon_state_mut(
        &mut self,
        weapon_net_id: NetId,
        classname: &str,
    ) -> &mut WeaponRuntimeState {
        if !self.weapon_states.contains_key(&weapon_net_id) {
            let state = self.initial_weapon_state(weapon_net_id, classname);
            self.weapon_states.insert(weapon_net_id, state);
        }
        self.weapon_states.get_mut(&weapon_net_id).unwrap()
    }

    fn sync_magazine_quantity_if_tracked<
        I: DatagramIo,
        N: ControlNotifier,
        A: MissAdmissionPolicy,
        C: ProcessedServices,
    >(
        &mut self,
        server: &mut ServerInputRuntime<I, N, A, C>,
        session: SessionId,
        mag_net_id: NetId,
        new_ammo: u16,
        now_ms: u64,
    ) {
        if let Some(shape) = self
            .world_runtime
            .registry()
            .get(mag_net_id)
            .map(|o| o.shape.clone())
            && dayz_world::replication_wire::is_magazine_item_class(&shape)
            && let Some(bullet) =
                dayz_world::replication_wire::bullet_classname_for_magazine_or_ammo(&shape)
        {
            let hp = self.item_health.get(&mag_net_id).copied().unwrap_or(100.0);
            let damage = ((100.0 - hp) / 100.0).clamp(0.0, 1.0);
            if let Ok(pkt) =
                self.world_runtime
                    .set_magazine_ammo_sync(mag_net_id, new_ammo, bullet, damage, now_ms)
            {
                self.broadcast_bubble_reliable_for_net_id(server, mag_net_id, Some(session), &pkt);
            }
        }
        if self.world_runtime.item_quantity(mag_net_id).is_some()
            && let Ok(Some(pkt)) =
                self.world_runtime
                    .set_item_quantity(mag_net_id, f32::from(new_ammo), now_ms)
        {
            self.broadcast_bubble_reliable_for_net_id(server, mag_net_id, Some(session), &pkt);
        }
    }

    fn handle_weapon_action_udt<
        I: DatagramIo,
        N: ControlNotifier,
        A: MissAdmissionPolicy,
        C: ProcessedServices,
    >(
        &mut self,
        server: &mut ServerInputRuntime<I, N, A, C>,
        session: SessionId,
        action_id: i32,
        ack_id: i32,
        target_mag_oid: Option<u64>,
        inv_loc: Option<&WireInventoryLocation>,
        now_ms: u64,
    ) -> &'static str {
        let result =
            self.try_weapon_action(server, session, action_id, target_mag_oid, inv_loc, now_ms);
        let accepted = result.is_some();
        if let Ok(ack_pkt) =
            ReplicationMessage::SyncJuncture(SyncJunctureMsg::weapon_action_ack(ack_id, accepted))
                .encode_framed()
        {
            let _ = server.send_reliable_game_message(session, &ack_pkt);
        }
        let Some(jam_chance) = result else {
            return "weapon_action_rejected";
        };
        if let Ok(jam_junc) = SyncJunctureMsg::weapon_jam_chance(jam_chance)
            && let Ok(jam_pkt) = ReplicationMessage::SyncJuncture(jam_junc).encode_framed()
        {
            let _ = server.send_reliable_game_message(session, &jam_pkt);
        }
        self.db_dirty = true;
        if action_id == AT_WPN_SET_NEXT_MUZZLE_MODE {
            "weapon_fire_mode_changed"
        } else {
            "weapon_action_accepted"
        }
    }

    fn try_weapon_action<
        I: DatagramIo,
        N: ControlNotifier,
        A: MissAdmissionPolicy,
        C: ProcessedServices,
    >(
        &mut self,
        server: &mut ServerInputRuntime<I, N, A, C>,
        session: SessionId,
        action_id: i32,
        target_mag_oid: Option<u64>,
        inv_loc: Option<&WireInventoryLocation>,
        now_ms: u64,
    ) -> Option<f32> {
        if !self.can_act_in_combat(session) {
            return None;
        }
        let (weapon_oid, weapon_nid, shape) = self.held_firearm(session)?;
        let mut weapon = self
            .weapon_states
            .get(&weapon_nid)
            .cloned()
            .unwrap_or_else(|| self.initial_weapon_state(weapon_nid, &shape));
        let previous = self.attached_magazine(weapon_nid).map(|(_, oid, _)| oid);
        weapon.attached_mag_oid = previous;
        let attaching = matches!(action_id, AT_WPN_ATTACH_MAGAZINE | AT_WPN_SWAP_MAGAZINE);
        let loading = matches!(
            action_id,
            AT_WPN_LOAD_BULLET | AT_WPN_LOAD_MULTI_BULLETS_START
        );
        let source_oid = if attaching || loading {
            Some(target_mag_oid?)
        } else {
            previous
        };
        let mut source = None;
        if let Some(oid) = source_oid {
            let (nid, class) = self.combat_item(session, oid)?;
            let class_low = class.to_ascii_lowercase();
            let compat = if attaching {
                dayz_enforce::combat::weapon_compatible_with_magazine(&shape, &class)
            } else if loading {
                if class_low.starts_with("ammo_") {
                    dayz_enforce::combat::weapon_compatible_with_ammo(&shape, &class)
                } else {
                    dayz_enforce::combat::weapon_compatible_with_magazine(&shape, &class)
                }
            } else {
                true
            };
            if !Self::is_ammo_source(&class)
                || (!loading && !class_low.starts_with("mag_"))
                || !compat
                || self.is_entity_under_root(weapon_nid, nid)
                || (attaching
                    && self
                        .world_runtime
                        .registry()
                        .get(nid)?
                        .parent_net_id
                        .and_then(|parent| self.world_runtime.registry().get(parent))
                        .is_some_and(|o| dayz_world::is_firearm_weapon_class(&o.shape)))
            {
                return None;
            }
            source = Some((nid, class));
        }

        // Detach has no target ID. Swap supplies the incoming ID and the
        // destination of the outgoing item (or the incoming attachment slot).
        let mut moves = Vec::with_capacity(2);
        let mut slot_id = hash37_lower("magazine") as i32;
        if matches!(action_id, AT_WPN_SWAP_MAGAZINE | AT_WPN_DETACH_MAGAZINE) {
            let (old_nid, _) = self.combat_item(session, previous?)?;
            let actor = self.sessions.get(&session)?;
            if inv_loc?
                .item_oid()
                .is_some_and(|oid| Some(oid) != previous && Some(oid) != target_mag_oid)
            {
                return None;
            }
            let destination = match inv_loc? {
                WireInventoryLocation::Attachment {
                    parent_oid, slot, ..
                } if attaching && *parent_oid == weapon_oid => {
                    slot_id = *slot;
                    let incoming = source.as_ref()?.0;
                    self.world_runtime
                        .item_location(incoming)
                        .cloned()
                        .unwrap_or(CreateLocation::Ground {
                            position: actor.spawn_pos,
                            quat: quat_from_yaw(actor.spawn_yaw),
                        })
                }
                WireInventoryLocation::Hands { .. } | WireInventoryLocation::Vehicle { .. } => {
                    return None;
                }
                loc => Self::wire_location_to_create_location(
                    loc,
                    actor.spawn_pos,
                    quat_from_yaw(actor.spawn_yaw),
                )?
            };
            match &destination {
                CreateLocation::Ground { position, .. } => {
                    self.gameplay_rpc
                        .inventory_validator_mut()
                        .check_reach(actor.spawn_pos, *position, None)
                        .ok()?;
                }
                CreateLocation::Attachment { parent_net_id, .. }
                | CreateLocation::Cargo { parent_net_id, .. }
                | CreateLocation::ProxyCargo { parent_net_id, .. } => {
                    let parent = self
                        .world_runtime
                        .registry()
                        .get_by_object_id(*parent_net_id)?;
                    if !self.is_entity_under_root(parent.net_id, actor.world_net_id?)
                        || self.is_entity_under_root(parent.net_id, weapon_nid)
                        || source
                            .as_ref()
                            .is_some_and(|(nid, _)| self.is_entity_under_root(parent.net_id, *nid))
                    {
                        return None;
                    }
                }
                CreateLocation::Hands { .. } => return None,
            }
            moves.push((old_nid, destination));
        }
        if attaching {
            moves.push((
                source.as_ref()?.0,
                CreateLocation::Attachment {
                    parent_net_id: weapon_oid,
                    slot_id,
                },
            ));
        }

        let mut count = source
            .as_ref()
            .map(|(nid, class)| self.magazine_count(*nid, class));
        let outcome = weapon.apply_weapon_action(action_id, source_oid, count.as_mut());
        if !outcome.accepted {
            return None;
        }
        for (nid, location) in moves {
            let pkt = self
                .world_runtime
                .move_inventory_item(nid, location, now_ms)
                .ok()?;
            self.broadcast_bubble_reliable_for_net_id(server, nid, Some(session), &pkt);
            if action_id == AT_WPN_SWAP_MAGAZINE && source.as_ref()?.0 != nid {
                self.persist_weapon_or_mag_state(nid);
            }
        }
        self.weapon_states.insert(weapon_nid, weapon);
        if let (Some((nid, class)), Some(new_count)) = (source, count) {
            if loading && new_count == 0 && class.to_ascii_lowercase().starts_with("ammo_") {
                if let Some(oid) = source_oid {
                    if self.session_hands_item.get(&session) == Some(&oid) {
                        self.session_hands_item.remove(&session);
                    }
                    if let Ok(sj_del) =
                        ReplicationMessage::SyncJuncture(SyncJunctureMsg::delete_item(oid))
                            .encode_framed()
                    {
                        let _ = server.send_reliable_game_message(session, &sj_del);
                    }
                }
                self.despawn_and_broadcast_delete(server, nid, Some(session));
                self.forget_ce_item(nid);
            } else {
                self.magazine_ammo.insert(nid, new_count);
                self.sync_magazine_quantity_if_tracked(server, session, nid, new_count, now_ms);
                self.persist_weapon_or_mag_state(nid);
            }
        }
        self.persist_weapon_or_mag_state(weapon_nid);
        self.mark_inventory_dirty(session);
        Some(outcome.jam_chance)
    }

    fn handle_fire_weapon_msg<
        I: DatagramIo,
        N: ControlNotifier,
        A: MissAdmissionPolicy,
        C: ProcessedServices,
    >(
        &mut self,
        server: &mut ServerInputRuntime<I, N, A, C>,
        session: SessionId,
        source: SocketAddr,
        fw: &FireWeaponMsg,
        journal: &Journal,
    ) {
        let now_ms = self.elapsed_ms();
        if !self.can_act_in_combat(session) {
            return;
        }
        let Some((shooter_oid, shooter_dpnid, shooter_pos)) = self
            .sessions
            .get(&session)
            .map(|s| (s.world_object_id.unwrap_or(0), s.dpnid.max(1) as u32, s.spawn_pos))
        else {
            return;
        };

        let Some((weapon_oid, weapon_net_id, weapon_classname)) = self.held_firearm(session) else {
            self.combat_anticheat_denials += 1;
            return;
        };
        if fw.weapon_oid != 0 && fw.weapon_oid != weapon_oid {
            self.combat_anticheat_denials += 1;
            return;
        }

        let mag_info = self.attached_magazine(weapon_net_id);
        let mut mag_cnt = mag_info
            .as_ref()
            .map(|(nid, _, class)| self.magazine_count(*nid, class));
        let weapon = self.ensure_weapon_state_mut(weapon_net_id, &weapon_classname);
        weapon.attached_mag_oid = mag_info.as_ref().map(|(_, oid, _)| *oid);
        let spec = weapon.spec();
        let max_range_m = weapon.effective_max_range_m();
        let res = weapon.try_fire(
            now_ms,
            mag_cnt.as_mut(),
            weapon_oid ^ u64::from(shooter_dpnid),
        );
        let fired_ok = res.fired;
        let jammed = res.jammed;
        let sound_radius_m = res.sound_radius_m;
        if let Ok(jam_junc) = SyncJunctureMsg::weapon_jam_chance(res.new_jam_chance)
            && let Ok(jam_pkt) = ReplicationMessage::SyncJuncture(jam_junc).encode_framed()
        {
            let _ = server.send_reliable_game_message(session, &jam_pkt);
        }

        if fired_ok || jammed {
            self.mark_inventory_dirty(session);
        }
        if fired_ok {
            if let (Some((mag_net_id, _, _)), Some(new_cnt)) = (mag_info, mag_cnt) {
                self.magazine_ammo.insert(mag_net_id, new_cnt);
                self.sync_magazine_quantity_if_tracked(server, session, mag_net_id, new_cnt, now_ms);
                self.persist_weapon_or_mag_state(mag_net_id);
            }
            self.persist_weapon_or_mag_state(weapon_net_id);
            self.db_dirty = true;
            let shots = self.recent_firearm_shots.entry(session).or_default();
            while shots.len() >= 16 {
                shots.pop_front();
            }
            let hits_budget = if spec.caliber_name == "12ga" { 8 } else { 1 };
            shots.push_back(RecentFirearmShot {
                weapon_oid,
                spec,
                origin: shooter_pos,
                max_range_m,
                fired_at_ms: now_ms,
                remaining_hits: hits_budget,
            });
            let _ = self.creature_ai.alert_noise(
                shooter_pos,
                sound_radius_m,
                Some(u64::from(shooter_dpnid)),
            );
            let relay = FireWeaponMsg {
                weapon_oid,
                weapon_type: weapon_classname.clone(),
                pos: shooter_pos,
                ..fw.clone()
            };
            if let Ok(pkt) = ReplicationMessage::FireWeapon(relay).encode_framed() {
                self.broadcast_bubble_excluding_session(server, shooter_pos, session, &pkt);
            }
        } else {
            self.combat_anticheat_denials += 1;
        }

        record(
            journal,
            Event {
                stage: "fire_weapon",
                length: 0,
                source: Some(source),
                sha256: None,
                classification: Some(if fired_ok { "shot_fired" } else { "shot_blocked" }),
                matched_header: Some(serde_json::json!({
                    "shooter_oid": shooter_oid,
                    "weapon_oid": weapon_oid,
                    "weapon": weapon_classname,
                    "fired": fired_ok,
                    "jammed": jammed,
                    "noise_radius_m": sound_radius_m,
                })),
            },
        );
    }

    fn handle_shot_event_batch_msg<
        I: DatagramIo,
        N: ControlNotifier,
        A: MissAdmissionPolicy,
        C: ProcessedServices,
    >(
        &mut self,
        server: &mut ServerInputRuntime<I, N, A, C>,
        session: SessionId,
        source: SocketAddr,
        batch: &ShotEventBatchMsg,
        journal: &Journal,
    ) {
        let now_ms = self.elapsed_ms();
        let Some(actor) = self.sessions.get(&session) else {
            return;
        };
        let Some(shooter_net_id) = actor.world_net_id else {
            return;
        };
        let shooter_dpnid = actor.dpnid.max(1) as u32;
        let shooter_oid = actor.world_object_id.unwrap_or(0);
        let shooter_uid = actor.uid.clone();
        let shooter_pos = actor.spawn_pos;
        if !self.can_act_in_combat(session) {
            self.recent_firearm_shots.remove(&session);
            return;
        }
        let mut relay = ShotEventBatchMsg {
            response: batch.response,
            events: Vec::new(),
        };
        for ev in batch.events.iter().flatten() {
            let requested = ev.hits.iter().flatten().count();
            let Some(shot) = self
                .recent_firearm_shots
                .get_mut(&session)
                .and_then(|shots| {
                    RecentFirearmShot::claim(shots, ev.source_oid, requested, now_ms)
                })
            else {
                self.combat_anticheat_denials += 1;
                continue;
            };
            let mut authorized = dayz_world::replication_wire::ShotEventMsg {
                source_oid: shot.weapon_oid,
                hits: Vec::new(),
                ..*ev
            };
            for hit in ev
                .hits
                .iter()
                .flatten()
                .take(usize::from(shot.remaining_hits))
            {
                if hit.target_oid == 0 {
                    continue;
                }
                let Some(target_obj) = self.world_runtime.registry().get_by_object_id(hit.target_oid)
                else {
                    continue;
                };
                if !target_obj.is_active() || target_obj.is_destroyed {
                    continue;
                }
                let target_net_id = target_obj.net_id;
                let target_pos = self
                    .creature_by_net_id
                    .get(&target_net_id)
                    .and_then(|cid| self.creature_ai.agent(*cid))
                    .map(|a| a.position)
                    .unwrap_or(target_obj.position);
                let hit_zone = hit.components.first().map_or(HitZone::Torso, |&c| {
                    hit_zone_from_index(c as i32, Some(hit.in_pos), target_pos)
                });
                let seed = now_ms ^ hit.target_oid ^ u64::from(shooter_dpnid);
                let val_input = BallisticHitValidationInput {
                    attacker_id: shooter_net_id.raw(),
                    attacker_alive: true,
                    attacker_unconscious: false,
                    shooter_pos: shot.origin,
                    target_id: target_net_id.raw(),
                    target_pos,
                    hit_pos: hit.in_pos,
                    in_speed: hit.in_speed,
                    hit_zone,
                    spec: shot.spec,
                    max_range_m: shot
                        .max_range_m
                        .min(self.combat_validator.policy().max_firearm_range_m),
                    deterministic_seed: seed,
                };
                let Ok(req) = val_input.damage_request() else {
                    self.combat_anticheat_denials += 1;
                    continue;
                };
                let applied = self.validate_and_apply_combat_hit(
                    server,
                    u64::from(shooter_dpnid),
                    Some(shooter_uid.as_str()),
                    true,
                    Some(shooter_net_id),
                    shooter_oid,
                    shot.origin,
                    target_net_id,
                    hit.target_oid,
                    target_pos,
                    Some(&shot),
                    hit_zone,
                    &req,
                    Some(source),
                    journal,
                );

                let Some(outcome) = applied else { continue };
                authorized.hits.push(Some(hit.clone()));
                if !self.creature_by_net_id.contains_key(&target_net_id)
                    && let Some(target_sess) = self
                        .sessions
                        .values()
                        .find(|s| s.world_net_id == Some(target_net_id))
                        .map(|s| s.session)
                {
                    let target_yaw = self.sessions.get(&target_sess).map_or(0.0, |s| {
                        self.enforce_mission
                            .player_sim(&s.uid)
                            .map_or(s.spawn_yaw, |sim| sim.yaw)
                    });
                    let hit_dir_deg = relative_hit_dir_deg(shot.origin, target_pos, target_yaw);
                    if let Ok(dh) = SyncJunctureMsg::damage_hit(
                        1,
                        hit_dir_deg,
                        outcome.health_damage_applied,
                        false,
                        true,
                    )
                        && let Ok(pkt) = ReplicationMessage::SyncJuncture(dh).encode_framed()
                    {
                        let _ = server.send_reliable_game_message(target_sess, &pkt);
                    }
                    if outcome.triggers_leg_fracture() {
                        let broken_state_opt = self
                            .sessions
                            .get(&target_sess)
                            .map(|s| s.uid.clone())
                            .and_then(|uid| {
                                let sim = self.enforce_mission.player_sim_mut(&uid)?;
                                let _ = sim.medical.inflict_leg_fracture();
                                Some(sim.medical.broken_legs_state)
                            });
                        if let Some(legs_state) = broken_state_opt {
                            if let Some(s) = self.sessions.get_mut(&target_sess) {
                                s.last_synced_broken_legs = legs_state;
                            }
                            self.sync_session_vitals(server, target_sess);
                            if let Ok(pkt) = ReplicationMessage::SyncJuncture(
                                SyncJunctureMsg::broken_legs(i32::from(legs_state)),
                            )
                            .encode_framed()
                            {
                                let _ = server.send_reliable_game_message(target_sess, &pkt);
                            }
                        }
                    }
                }
            }
            if requested == 0 || !authorized.hits.is_empty() {
                relay.events.push(Some(authorized));
            }
        }

        if !relay.events.is_empty()
            && let Ok(pkt) = ReplicationMessage::ShotEventBatch(relay).encode_framed()
        {
            self.broadcast_bubble_excluding_session(server, shooter_pos, session, &pkt);
        }
    }

    fn handle_impact_effects_msg<
        I: DatagramIo,
        N: ControlNotifier,
        A: MissAdmissionPolicy,
        C: ProcessedServices,
    >(
        &mut self,
        server: &mut ServerInputRuntime<I, N, A, C>,
        session: SessionId,
        imp: &ImpactEffectsMsg,
    ) {
        let origin = imp.pos.unwrap_or_else(|| {
            self.sessions
                .get(&session)
                .map_or([0.0; 3], |s| s.spawn_pos)
        });
        if let Ok(pkt) = ReplicationMessage::ImpactEffects(imp.clone()).encode_framed() {
            self.broadcast_bubble_excluding_session(server, origin, session, &pkt);
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn broadcast_close_combat_effects<
        I: DatagramIo,
        N: ControlNotifier,
        A: MissAdmissionPolicy,
        C: ProcessedServices,
    >(
        &self,
        server: &mut ServerInputRuntime<I, N, A, C>,
        target_oid: u64,
        component_index: i32,
        ammo_type: &str,
        surface: &str,
        hit_pos: [f32; 3],
        attacker_pos: [f32; 3],
    ) {
        let nx = attacker_pos[0] - hit_pos[0];
        let ny = attacker_pos[1] - hit_pos[1];
        let nz = attacker_pos[2] - hit_pos[2];
        let len = (nx * nx + ny * ny + nz * nz).sqrt();
        let surf_normal = if len >= 1e-4 {
            [nx / len, ny / len, nz / len]
        } else {
            [0.0, 1.0, 0.0]
        };
        let imp = ImpactEffectsMsg {
            msg_type: MSG_IMPACT_EFFECTS_28,
            direct_hit_oid: target_oid,
            component_index,
            ammo_type: ammo_type.to_owned(),
            surface: surface.to_owned(),
            is_water: false,
            pos: Some(hit_pos),
            surf_normal: Some(surf_normal),
            ..Default::default()
        };
        if let Ok(pkt) = ReplicationMessage::ImpactEffects(imp).encode_framed() {
            for sess in self.sessions.values() {
                if sess.client_state >= 9 {
                    let dx = sess.spawn_pos[0] - hit_pos[0];
                    let dz = sess.spawn_pos[2] - hit_pos[2];
                    if dx * dx + dz * dz <= 150.0 * 150.0 {
                        let _ = server.send_reliable_game_message(sess.session, &pkt);
                    }
                }
            }
        }
    }

    fn broadcast_impact_effects<
        I: DatagramIo,
        N: ControlNotifier,
        A: MissAdmissionPolicy,
        C: ProcessedServices,
    >(
        &self,
        server: &mut ServerInputRuntime<I, N, A, C>,
        imp: &ImpactEffectsMsg,
        hit_pos: [f32; 3],
    ) {
        if let Ok(pkt) = ReplicationMessage::ImpactEffects(imp.clone()).encode_framed() {
            for sess in self.sessions.values() {
                if sess.client_state >= 9 {
                    let dx = sess.spawn_pos[0] - hit_pos[0];
                    let dz = sess.spawn_pos[2] - hit_pos[2];
                    if dx * dx + dz * dz <= 150.0 * 150.0 {
                        let _ = server.send_reliable_game_message(sess.session, &pkt);
                    }
                }
            }
        }
    }

    pub(super) fn finalize_player_death<
        I: DatagramIo,
        N: ControlNotifier,
        A: MissAdmissionPolicy,
        C: ProcessedServices,
    >(
        &mut self,
        server: &mut ServerInputRuntime<I, N, A, C>,
        target_session: SessionId,
        killer_oid: u64,
        source_oid: u64,
        is_headshot: bool,
        now_ms: u64,
    ) {
        let (target_net_id, target_oid) = if let Some(sess) = self.sessions.get_mut(&target_session) {
            sess.climbing_ladder = false;
            sess.ladder_anchor_pos = None;
            sess.action_state = PlayerActionState::Idle;
            sess.fall_peak_y = None;
            sess.fall_descending_ticks = 0;
            sess.client_sim_ready = false;
            sess.first_playing_input_ms = None;
            sess.first_playing_input_base_ts = None;
            (sess.world_net_id, sess.world_object_id.unwrap_or(0))
        } else {
            return;
        };
        if target_oid != 0 {
            self.clear_player_from_vehicle(Some(server), target_oid, true);
        }
        if let Some(net_id) = target_net_id {
            let _ = self.world_runtime.mark_entity_destroyed(net_id, now_ms);
        }
        self.kills_recorded += 1;
        self.db_dirty = true;
        if target_oid != 0 {
            self.emit_entity_kill_event(server, target_oid, killer_oid, source_oid, is_headshot);
        }
        eprintln!(
            "[stage4] finalize_player_death session={target_session:?} oid=0x{target_oid:x} killer=0x{killer_oid:x}"
        );
        let mut death_pw = ParamsWriter::with_capacity(12);
        death_pw.write_int(0);
        let _ = death_pw.write_float(0.0);
        if let Ok(death_pkt) = ReplicationMessage::SyncJuncture(SyncJunctureMsg {
            juncture_id: SJ_DEATH,
            params: death_pw.into_bytes(),
        })
        .encode_framed()
        {
            let _ = server.send_reliable_game_message(target_session, &death_pkt);
        }
    }

    fn emit_entity_kill_event<
        I: DatagramIo,
        N: ControlNotifier,
        A: MissAdmissionPolicy,
        C: ProcessedServices,
    >(
        &mut self,
        server: &mut ServerInputRuntime<I, N, A, C>,
        victim_oid: u64,
        killer_oid: u64,
        source_oid: u64,
        is_headshot: bool,
    ) {
        if let Ok(pkt) = ReplicationMessage::ScriptRPC(ScriptRpcMsg::sync_entity_kill(
            victim_oid,
            killer_oid,
            source_oid,
            is_headshot,
        ))
        .encode_framed()
        {
            for &peer_sess in self.sessions.keys() {
                let _ = server.send_reliable_game_message(peer_sess, &pkt);
            }
        }
    }

    fn broadcast_creature_health_update<
        I: DatagramIo,
        N: ControlNotifier,
        A: MissAdmissionPolicy,
        C: ProcessedServices,
    >(
        &self,
        server: &mut ServerInputRuntime<I, N, A, C>,
        net_id: NetId,
        object_id: u64,
        is_destroyed: bool,
        global_health_level: i32,
    ) {
        if let Ok(pkt) = ReplicationMessage::UpdateDayZCreature(
            UpdateDayZCreatureMsg::health_and_lod_update(
                object_id,
                is_destroyed,
                global_health_level,
                None,
                None,
            ),
        )
        .encode_framed()
        {
            for sess in self.sessions.values() {
                if sess.client_state >= 9 {
                    let dpnid_u32 = sess.dpnid.max(1) as u32;
                    if let Some(bubble) = self.world_runtime.client_bubble(dpnid_u32)
                        && bubble.known_objects().contains(&net_id)
                    {
                        let _ = server.send_reliable_game_message(sess.session, &pkt);
                    }
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn broadcast_creature_infected_update<
        I: DatagramIo,
        N: ControlNotifier,
        A: MissAdmissionPolicy,
        C: ProcessedServices,
    >(
        &self,
        server: &mut ServerInputRuntime<I, N, A, C>,
        net_id: NetId,
        object_id: u64,
        state: &InfectedUpdateState,
        script_synchronization: Option<Vec<u8>>,
        position: Option<[f32; 3]>,
        yaw_radians: Option<f32>,
        reliable: bool,
    ) -> usize {
        let update_state = encode_infected_update_state_with_transform(state, position, yaw_radians);
        let Ok(pkt) = ReplicationMessage::UpdateDayZCreatureAIIncremental(
            UpdateDayZCreatureAIIncrementalMsg {
                object_id,
                script_synchronization,
                update_state: Some(update_state),
                update_state_ai: None,
            },
        )
        .encode_framed() else {
            return 0;
        };
        let mut sent = 0usize;
        for sess in self.sessions.values() {
            if sess.client_state >= 9 {
                let dpnid_u32 = sess.dpnid.max(1) as u32;
                if let Some(bubble) = self.world_runtime.client_bubble(dpnid_u32)
                    && bubble.known_objects().contains(&net_id)
                {
                    let res = if reliable {
                        server.send_reliable_game_message(sess.session, &pkt)
                    } else {
                        server.send_unreliable_game_message(sess.session, &pkt)
                    };
                    if res.is_ok() {
                        sent += 1;
                    }
                }
            }
        }
        sent
    }

    #[allow(clippy::too_many_arguments)]
    fn broadcast_infected_death_start<
        I: DatagramIo,
        N: ControlNotifier,
        A: MissAdmissionPolicy,
        C: ProcessedServices,
    >(
        &mut self,
        server: &mut ServerInputRuntime<I, N, A, C>,
        creature_id: u64,
        net_id: NetId,
        object_id: u64,
        death_anim_type: i32,
        hit_dir_deg: f32,
        position: Option<[f32; 3]>,
        yaw_radians: Option<f32>,
    ) {
        let prev_lod = self.creature_last_lod.get(&creature_id).copied().unwrap_or(0);
        let death_state = InfectedUpdateState {
            lod_override: (prev_lod != 0).then_some(0),
            movement_speed: 0.0,
            movement_direction_deg: 0.0,
            variations_stance: Some((creature_id % 4) as i32),
            idle_state: Some(0),
            commands: vec![InfectedAnimCommand {
                command_id: INFECTED_CMD_DEATH,
                int_param: death_anim_type,
                float_param: hit_dir_deg,
            }],
            ..Default::default()
        };
        let sent = self.broadcast_creature_infected_update(
            server,
            net_id,
            object_id,
            &death_state,
            Some(encode_zombie_script_sync_with_speed(
                ZOMBIE_MIND_STATE_DEAD,
                None,
                None,
                Some(-1.0),
            )),
            position,
            yaw_radians,
            true,
        );
        if sent > 0 {
            self.creature_last_lod.insert(creature_id, 0);
            for sess in self.sessions.values() {
                if sess.client_state >= 9 {
                    let dpnid_u32 = sess.dpnid.max(1) as u32;
                    if let Some(bubble) = self.world_runtime.client_bubble(dpnid_u32)
                        && bubble.known_objects().contains(&net_id)
                    {
                        self.session_creature_lod
                            .entry(sess.session)
                            .or_default()
                            .insert(creature_id, 0);
                        self.session_creature_synced
                            .entry(sess.session)
                            .or_default()
                            .insert(creature_id);
                    }
                }
            }
        }
    }

    // One portion travels with the carcass. Claimed items leave the hierarchy
    // and thus survive corpse expiry. Skinning releases any remaining cargo.
    fn mark_creature_dead(&mut self, cid: u64, nid: NetId, now: u64) {
        let Some(body) = self.world_runtime.registry().get(nid) else {
            return;
        };
        if body.is_destroyed {
            return;
        }
        let oid = body.object_id;
        let Some(agent) = self.creature_ai.agent(cid).filter(|a| !a.alive) else {
            return;
        };
        let (kind, position) = (agent.kind, agent.position);
        let _ = self.world_runtime.update_entity_transform(nid, position, None, now);
        let _ = self.world_runtime.mark_entity_destroyed(nid, now);
        self.clear_creature_sync_state(cid, true);
        if kind == CreatureKind::Infected {
            self.creature_dead_anim_until_ms
                .insert(cid, now.saturating_add(3_000));
            return;
        }
        let slot = self.world_runtime.registry().children_of(nid).len();
        if let Ok(item) = self.world_runtime.spawn_world_object(NetworkObjectSpec {
            kind: EntityKind::Item,
            shape: creature_drop_classname(kind).to_owned(),
            position,
            parent_net_id: Some(nid),
            ..Default::default()
        }, now) {
            self.world_runtime.set_item_location(item, CreateLocation::Cargo {
                parent_net_id: oid,
                cargo_idx: 0,
                row: (slot / 4) as u8,
                col: (slot % 4) as u8,
                flip: false,
            });
            self.force_replication_refresh = true;
        }
    }

    fn clear_creature_sync_state(&mut self, creature_id: u64, keep_dead_mind: bool) {
        self.creature_motion_cmd.remove(&creature_id);
        self.animal_last_state.remove(&creature_id);
        self.creature_last_anim_state.remove(&creature_id);
        if keep_dead_mind {
            self.creature_last_mind_state
                .insert(creature_id, ZOMBIE_MIND_STATE_DEAD);
        } else {
            self.creature_last_mind_state.remove(&creature_id);
        }
        self.creature_last_transform_sync.remove(&creature_id);
        self.creature_last_script_speed.remove(&creature_id);
        self.creature_settle_until_ms.remove(&creature_id);
        if !keep_dead_mind {
            self.creature_last_lod.remove(&creature_id);
            self.creature_dead_anim_until_ms.remove(&creature_id);
            for per_session in self.session_creature_lod.values_mut() {
                per_session.remove(&creature_id);
            }
            for per_session in self.session_creature_synced.values_mut() {
                per_session.remove(&creature_id);
            }
        }
    }

    fn step_dynamic_territory_spawner<
        I: DatagramIo,
        N: ControlNotifier,
        A: MissAdmissionPolicy,
        C: ProcessedServices,
    >(
        &mut self,
        server: &mut ServerInputRuntime<I, N, A, C>,
        now_ms: u64,
    ) {
        if self.synthetic_props_enabled || self.zombie_zones.is_empty() {
            return;
        }
        let player_positions: Vec<[f32; 3]> = self
            .sessions
            .values()
            .filter(|s| s.client_state >= 9)
            .filter_map(|s| {
                self.enforce_mission
                    .player_sim(&s.uid)
                    .filter(|sim| sim.vitals.is_alive())
                    .map(|sim| [sim.position.x, sim.position.y, sim.position.z])
            })
            .collect();
        if player_positions.is_empty() {
            return;
        }

        // 1. Despawn idle/wander/alert infected beyond `ZONE_DESPAWN_DIST_M` from all players.
        let far_ids: Vec<u64> = self
            .creature_ai
            .agents()
            .iter()
            .filter(|a| {
                a.alive
                    && a.zone_index.is_some()
                    && !matches!(a.brain, AiBrainState::Chase | AiBrainState::Attack)
                    && player_positions.iter().all(|p| {
                        let dx = a.position[0] - p[0];
                        let dz = a.position[2] - p[2];
                        dx * dx + dz * dz > ZONE_DESPAWN_DIST_M * ZONE_DESPAWN_DIST_M
                    })
            })
            .map(|a| a.id)
            .collect();
        for cid in far_ids {
            if let Some(&(net_id, _)) = self.creature_bindings.get(&cid) {
                self.despawn_and_broadcast_delete(server, net_id, None);
            } else {
                self.creature_ai.despawn_agent(cid);
            }
        }

        // 2. Spawn infected in active territory zones within `ZONE_SPAWN_MAX_PLAYER_DIST_M`.
        let mut active_infected = self
            .creature_ai
            .agents()
            .iter()
            .filter(|a| a.alive && a.kind == CreatureKind::Infected)
            .count();
        if active_infected >= LIVE_INFECTED_GLOBAL_CAP {
            return;
        }

        let zone_count = self.zombie_zones.len();
        for z_idx in 0..zone_count {
            if active_infected >= LIVE_INFECTED_GLOBAL_CAP {
                break;
            }
            let zone = self.zombie_zones[z_idx].clone();
            let near_player = player_positions.iter().any(|p| {
                let dx = zone.center[0] - p[0];
                let dz = zone.center[2] - p[2];
                dx * dx + dz * dz <= ZONE_SPAWN_MAX_PLAYER_DIST_M * ZONE_SPAWN_MAX_PLAYER_DIST_M
            });
            if !near_player {
                continue;
            }
            let existing_in_zone = self
                .creature_ai
                .agents()
                .iter()
                .filter(|a| a.alive && a.zone_index == Some(z_idx))
                .count();
            if existing_in_zone >= zone.target_count {
                continue;
            }
            let needed = (zone.target_count - existing_in_zone).min(2);
            for _ in 0..needed {
                if active_infected >= LIVE_INFECTED_GLOBAL_CAP {
                    break;
                }
                self.zone_spawn_seq = self.zone_spawn_seq.wrapping_add(1);
                let seq = self.zone_spawn_seq;
                let angle = (seq as f32) * 2.399_963;
                let frac = (((seq * 37) % 100) as f32 + 15.0) / 115.0;
                let dist = frac.sqrt() * zone.radius;
                let px = zone.center[0] + angle.cos() * dist;
                let pz = zone.center[2] + angle.sin() * dist;
                let too_close = player_positions.iter().any(|p| {
                    let dx = px - p[0];
                    let dz = pz - p[2];
                    dx * dx + dz * dz < ZONE_SPAWN_MIN_PLAYER_DIST_M * ZONE_SPAWN_MIN_PLAYER_DIST_M
                });
                if too_close || self.creature_ai.obstacles().contains_point(px, pz, 1.0) {
                    continue;
                }
                let py = self
                    .terrain
                    .as_ref()
                    .and_then(|tf| tf.height_at(px, pz).ok())
                    .unwrap_or(zone.center[1]);
                let mut spawn_pos = [px, py, pz];
                if let Some(nm) = self.creature_ai.navmesh() {
                    let Some((_, nav_pos, poly_area)) = nm.find_nearest_poly_with_doors(
                        [px, py, pz],
                        [4.0, 6.0, 4.0],
                        self.creature_ai.closed_doors(),
                        self.creature_ai.open_doors(),
                    ) else {
                        continue;
                    };
                    if poly_area != dayz_world::POLY_AREA_GROUND {
                        continue;
                    }
                    spawn_pos = nav_pos;
                }
                let classname = infected_classname_for_zone(&zone.name, seq);
                if let Some((zed_nid, zed_oid, cid)) =
                    self.spawn_grounded_creature(classname, spawn_pos, zone.radius, now_ms)
                {
                    self.creature_ai.set_agent_zone(cid, z_idx);
                    if !self.spawnable_types.is_empty()
                        && self.spawnable_types.get(classname).is_some()
                    {
                        let _ = attach_spawnable_children_for_object(
                            &mut self.world_runtime,
                            zed_nid,
                            classname,
                            spawn_pos,
                            &self.spawnable_types,
                            zed_oid,
                            now_ms,
                        );
                        self.initialize_ce_children(zed_nid, now_ms);
                    }
                    active_infected += 1;
                }
            }
        }
    }

    pub(super) fn step_creature_ai<
        I: DatagramIo,
        N: ControlNotifier,
        A: MissAdmissionPolicy,
        C: ProcessedServices,
    >(
        &mut self,
        server: &mut ServerInputRuntime<I, N, A, C>,
        now_ms: u64,
        dt_secs: f32,
        journal: &Journal,
    ) {
        if now_ms.saturating_sub(self.last_zone_spawn_ms) >= ZONE_SPAWN_INTERVAL_MS {
            self.last_zone_spawn_ms = now_ms;
            self.step_dynamic_territory_spawner(server, now_ms);
        }

        let mut scratch = core::mem::take(&mut self.ai_scratch);
        scratch.visibility.clear();
        scratch.attack_started.clear();
        scratch.agent_snapshots.clear();
        scratch.active_observers.clear();
        scratch.anim_updates.clear();
        scratch.animal_updates.clear();
        scratch.pkt_slab.clear();
        for v in scratch.session_rel_ranges.values_mut() {
            v.clear();
        }
        for v in scratch.session_unrel_ranges.values_mut() {
            v.clear();
        }

        self.ai_targets_buf.clear();
        let ai_now_ms = self.elapsed_ms();
        for sess in self.sessions.values() {
            if sess.client_state < 9 || ai_now_ms < sess.spawn_protected_until_ms {
                continue;
            }
            if let Some(sim) = self.enforce_mission.player_sim(&sess.uid)
                && sim.vitals.is_alive()
            {
                let stance_scale = match sim.stance {
                    PlayerStance::Erect | PlayerStance::ErectRaised => 1.0,
                    PlayerStance::Crouch | PlayerStance::CrouchRaised => 0.45,
                    PlayerStance::Prone | PlayerStance::ProneRaised => 0.20,
                };
                let noise_radius = match (sess.activity, sim.stance) {
                    (ActivityLevel::Idle, _) => 0.0,
                    (ActivityLevel::Walk, PlayerStance::Erect | PlayerStance::ErectRaised) => 8.5,
                    (ActivityLevel::Walk, PlayerStance::Crouch | PlayerStance::CrouchRaised) => 2.5,
                    (ActivityLevel::Walk, PlayerStance::Prone | PlayerStance::ProneRaised) => 1.0,
                    (ActivityLevel::Sprint, PlayerStance::Erect | PlayerStance::ErectRaised) => 22.0,
                    (ActivityLevel::Sprint, PlayerStance::Crouch | PlayerStance::CrouchRaised) => 9.0,
                    (ActivityLevel::Sprint, PlayerStance::Prone | PlayerStance::ProneRaised) => 3.5,
                };
                scratch
                    .visibility
                    .push((sess.dpnid.max(1) as u64, stance_scale));
                self.ai_targets_buf.push(AiPlayerTarget {
                    player_id: sess.dpnid.max(1) as u64,
                    position: [sim.position.x, sim.position.y, sim.position.z],
                    noise_radius,
                });
            }
        }

        self.creature_ai
            .set_player_visibility(scratch.visibility.iter().copied());
        let outcome = self.creature_ai.tick_ai_parallel(
            dt_secs,
            &self.ai_targets_buf,
            self.terrain.as_ref(),
            None,
        );
        self.ai_ticks += 1;

        for ev in &outcome.events {
            if let CreatureAiEvent::AttackStarted { creature_id } = ev {
                scratch.attack_started.insert(*creature_id);
            }
        }

        // Collect LOD-matched 20/10/5 Hz InfectedUpdateState packets (with transform tail) + one-shot commands.
        for a in self.creature_ai.agents() {
            let Some(net_id) = a.net_id else { continue };
            let Some(&(_, oid)) = self.creature_bindings.get(&a.id) else {
                continue;
            };
            scratch.agent_snapshots.push((
                a.id,
                net_id,
                oid,
                a.alive,
                a.kind,
                a.brain,
                a.attack_sequence,
                a.position,
                a.yaw_radians,
                a.velocity,
                a.anim_speed(),
                a.last_turn_delta_deg,
            ));
        }

        for s in self.sessions.values() {
            if s.client_state >= 9 {
                let pos = self
                    .enforce_mission
                    .player_sim(&s.uid)
                    .map_or(s.spawn_pos, |sim| [sim.position.x, sim.position.y, sim.position.z]);
                scratch.active_observers.push(pos);
            }
        }
        let has_observers = !scratch.active_observers.is_empty();
        for &(
            cid,
            net_id,
            object_id,
            alive,
            kind,
            brain,
            atk_seq,
            pos,
            yaw,
            vel,
            agr_speed,
            turn_delta_deg,
        ) in &scratch.agent_snapshots
        {
            let dead_anim_active = !alive
                && kind == CreatureKind::Infected
                && self
                    .creature_dead_anim_until_ms
                    .get(&cid)
                    .is_some_and(|&until| now_ms <= until);
            if (!alive && kind == CreatureKind::Infected && !dead_anim_active)
                || !pos.iter().all(|v| v.is_finite())
                || !yaw.is_finite()
            {
                if !alive && kind == CreatureKind::Infected {
                    self.creature_dead_anim_until_ms.remove(&cid);
                }
                continue;
            }
            let prev_xform = self.creature_last_transform_sync.get(&cid).copied();
            let pose_changed = prev_xform.is_none_or(|(p_pos, p_yaw, _)| {
                let dx = pos[0] - p_pos[0];
                let dy = pos[1] - p_pos[1];
                let dz = pos[2] - p_pos[2];
                dx * dx + dy * dy + dz * dz >= 0.0001 || (yaw - p_yaw).abs() >= 0.01
            });
            if !dead_anim_active && (vel[0] != 0.0 || vel[2] != 0.0 || pose_changed) {
                let _ = self.world_runtime.update_entity_transform(
                    net_id,
                    pos,
                    Some(yaw_to_mat3(yaw)),
                    now_ms,
                );
            }
            if !has_observers {
                continue;
            }
            if dead_anim_active {
                let prev_lod = self.creature_last_lod.get(&cid).copied().unwrap_or(0);
                scratch.anim_updates.push((
                    cid,
                    net_id,
                    object_id,
                    InfectedUpdateState {
                        lod_override: (prev_lod != 0).then_some(0),
                        movement_speed: 0.0,
                        movement_direction_deg: 0.0,
                        variations_stance: None,
                        idle_state: None,
                        commands: Vec::new(),
                        ..Default::default()
                    },
                    None,
                    ZOMBIE_MIND_STATE_DEAD,
                    0,
                    None,
                    0u8,
                    pos,
                    yaw,
                    false,
                ));
                continue;
            }
            let min_dist_sq = scratch.active_observers.iter().fold(f32::MAX, |best, t| {
                let dx = pos[0] - t[0];
                let dz = pos[2] - t[2];
                best.min(dx * dx + dz * dz)
            });
            // Match retail `DayZCreature::GetStepDt` (`0x140B6F030`):
            // lod 0 = 50ms (every 20 Hz AI tick), lod 1 = 100ms (every 2nd tick), lod 2 = 200ms (every 4th tick).
            let (desired_lod, cadence_ticks) = if min_dist_sq <= 100.0 * 100.0 {
                (0u8, 1u64)
            } else if min_dist_sq <= 160.0 * 160.0 {
                (1u8, 2u64)
            } else {
                (2u8, 4u64)
            };
            let prev_lod = self.creature_last_lod.get(&cid).copied().unwrap_or(0);
            let lod_override = (desired_lod != prev_lod).then_some(desired_lod);
            let any_session_needs_init = self.sessions.values().any(|sess| {
                sess.client_state >= 9
                    && self
                        .world_runtime
                        .client_bubble(sess.dpnid.max(1) as u32)
                        .is_some_and(|b| b.is_entity_created(net_id))
                    && (!self
                        .session_creature_synced
                        .get(&sess.session)
                        .is_some_and(|s| s.contains(&cid))
                        || self
                            .session_creature_lod
                            .get(&sess.session)
                            .and_then(|m| m.get(&cid))
                            .copied()
                            .unwrap_or(0)
                            != desired_lod)
            });
            let cadence_due = prev_xform.is_none()
                || lod_override.is_some()
                || any_session_needs_init
                || (self.ai_ticks.wrapping_add(cid)) % cadence_ticks == 0;
            let Some(agent) = self.creature_ai.agent(cid) else {
                continue;
            };
            if kind != CreatureKind::Infected {
                let state = agent.animal_update_state(lod_override);
                let transition = self.animal_last_state.get(&cid).is_none_or(|prev| {
                    (prev.speed == 0.) != (state.speed == 0.)
                        || (prev.turn_deg == 0.) != (state.turn_deg == 0.)
                        || prev.alert_level != state.alert_level
                        || prev.injury_level != state.injury_level
                });
                let moving = state.speed > 0.0 || state.turn_deg != 0.0;
                if transition || (cadence_due && (pose_changed || any_session_needs_init || moving))
                {
                    scratch.animal_updates.push((
                        cid, net_id, object_id, kind, state, desired_lod, pos, yaw, transition,
                    ));
                }
                continue;
            }
            let (mind_state, idle_state) = infected_mind_and_idle_state(brain);
            let mut commands = Vec::new();
            let motion = agent.infected_motion();
            if let Some(cmd) = motion {
                if self.creature_motion_cmd.insert(cid, cmd) != Some(cmd) {
                    commands.push(cmd);
                }
            } else {
                self.creature_motion_cmd.remove(&cid);
            }
            if scratch.attack_started.contains(&cid) {
                let is_heavy = atk_seq % 3 == 0;
                let int_param = if is_heavy {
                    2 + (atk_seq & 1) as i32
                } else {
                    (atk_seq & 1) as i32
                };
                // Mirror retail `DayZInfectedType.c:RegisterAttacks()` pitch subtype (`0=up, 1=center, 2=down`).
                let mut best_d2 = f32::MAX;
                let mut attack_pitch = 1.0f32;
                for s in self.sessions.values() {
                    if s.client_state < 9 {
                        continue;
                    }
                    if let Some(sim) = self.enforce_mission.player_sim(&s.uid) {
                        let dx = sim.position.x - pos[0];
                        let dy = sim.position.y - pos[1];
                        let dz = sim.position.z - pos[2];
                        let d2 = dx * dx + dz * dz;
                        if d2 < best_d2 {
                            best_d2 = d2;
                            attack_pitch = if matches!(
                                sim.stance,
                                PlayerStance::Crouch
                                    | PlayerStance::CrouchRaised
                                    | PlayerStance::Prone
                                    | PlayerStance::ProneRaised
                            ) || dy < -0.35
                            {
                                2.0
                            } else if dy > 0.45 {
                                0.0
                            } else {
                                1.0
                            };
                        }
                    }
                }
                commands.push(InfectedAnimCommand {
                    command_id: INFECTED_CMD_ATTACK,
                    int_param,
                    float_param: attack_pitch,
                });
            }
            if let Some(hit_react) = self.creature_ai.take_pending_hit_react(cid) {
                // `Combat.agf` `CMD_HIT_*`: `int_param` in `0..=2` (`0=Head, 1=Torso, 2=Legs`),
                // `float_param` = relative hit direction in degrees (`-180..=180`).
                commands.push(InfectedAnimCommand {
                    command_id: if hit_react >= 2 {
                        INFECTED_CMD_HIT_HEAVY
                    } else {
                        INFECTED_CMD_HIT_LIGHT
                    },
                    int_param: 1,
                    float_param: 0.0,
                });
            }
            if commands.is_empty()
                && ((turn_delta_deg.abs() >= 45.0 && agr_speed < 1.2)
                    || turn_delta_deg.abs() >= 70.0)
                && self.creature_ai.try_consume_turn_cmd_cooldown(cid, 0.70)
            {
                commands.push(InfectedAnimCommand {
                    command_id: INFECTED_CMD_TURN,
                    int_param: i32::from(agr_speed > 0.25),
                    float_param: turn_delta_deg.clamp(-180.0, 180.0),
                });
            }
            let turning_in_place = turn_delta_deg.abs() > 5.0;

            let mind_changed = self.creature_last_mind_state.get(&cid) != Some(&mind_state);
            let prev_speed = self.creature_last_anim_state.get(&cid).map(|&(s, _)| s);
            let first_sync = prev_speed.is_none();
            let speed_changed = prev_speed.is_none_or(|ps| (agr_speed - ps).abs() >= 0.15);
            let script_speed_changed = self
                .creature_last_script_speed
                .get(&cid)
                .is_none_or(|&ps| (agr_speed - ps).abs() >= 0.9);
            let is_active = agr_speed > 0.0
                || turning_in_place
                || matches!(
                    brain,
                    AiBrainState::Chase
                        | AiBrainState::Attack
                        | AiBrainState::Alert
                        | AiBrainState::Flee
                );
            let force_anim =
                !commands.is_empty() || speed_changed || mind_changed || any_session_needs_init;
            if is_active || force_anim {
                self.creature_settle_until_ms
                    .insert(cid, now_ms.saturating_add(350));
            }
            let settling = self
                .creature_settle_until_ms
                .get(&cid)
                .is_some_and(|&until| now_ms <= until);
            if force_anim || ((is_active || settling || pose_changed) && cadence_due) {
                let synced_speed = script_speed_changed.then_some(agr_speed);
                let script_sync = (mind_changed || script_speed_changed).then(|| {
                    encode_zombie_script_sync_with_speed(
                        mind_state,
                        Some(yaw_to_deg_0_359(yaw)),
                        None,
                        synced_speed,
                    )
                });
                scratch.anim_updates.push((
                    cid,
                    net_id,
                    object_id,
                    InfectedUpdateState {
                        lod_override,
                        movement_speed: agr_speed,
                        movement_direction_deg: if agr_speed > 0.1 {
                            (turn_delta_deg * 0.75).clamp(-90.0, 90.0)
                        } else {
                            0.0
                        },
                        variations_stance: first_sync.then_some((cid % 4) as i32),
                        idle_state: (first_sync || mind_changed).then_some(idle_state),
                        commands,
                        ..Default::default()
                    },
                    script_sync,
                    mind_state,
                    idle_state,
                    synced_speed,
                    desired_lod,
                    pos,
                    yaw,
                    true,
                ));
            }
        }

        for (
            creature_id,
            net_id,
            object_id,
            kind,
            state,
            desired_lod,
            pos,
            yaw,
            transition,
        ) in scratch.animal_updates.drain(..)
        {
            let Ok(base_update_state) = encode_animal_update_state_with_transform(
                kind.agr_kind(),
                &state,
                Some(pos),
                Some(yaw),
            ) else {
                continue;
            };
            let base_start = scratch.pkt_slab.len();
            if ReplicationMessage::UpdateDayZCreatureAIIncremental(
                UpdateDayZCreatureAIIncrementalMsg {
                    object_id,
                    script_synchronization: None,
                    update_state: Some(base_update_state),
                    update_state_ai: None,
                },
            )
            .encode_framed_into(&mut scratch.pkt_slab)
            .is_err()
            {
                scratch.pkt_slab.truncate(base_start);
                continue;
            }
            let base_range = base_start..scratch.pkt_slab.len();
            scratch.delivered_sessions.clear();
            for sess in self.sessions.values() {
                if sess.client_state >= 9 {
                    let dpnid_u32 = sess.dpnid.max(1) as u32;
                    if let Some(bubble) = self.world_runtime.client_bubble(dpnid_u32)
                        && bubble.is_entity_created(net_id)
                    {
                        let sess_prev_lod = self
                            .session_creature_lod
                            .get(&sess.session)
                            .and_then(|m| m.get(&creature_id))
                            .copied()
                            .unwrap_or(0);
                        let sess_first_sync = !self
                            .session_creature_synced
                            .get(&sess.session)
                            .is_some_and(|s| s.contains(&creature_id));
                        let sess_lod_override =
                            (desired_lod != sess_prev_lod).then_some(desired_lod);
                        let pkt_range = if sess_lod_override == state.lod_override {
                            base_range.clone()
                        } else if let Ok(us) = encode_animal_update_state_with_transform(
                            kind.agr_kind(),
                            &AnimalUpdateState {
                                lod_override: sess_lod_override,
                                ..state.clone()
                            },
                            Some(pos),
                            Some(yaw),
                        ) {
                            let c_start = scratch.pkt_slab.len();
                            if ReplicationMessage::UpdateDayZCreatureAIIncremental(
                                UpdateDayZCreatureAIIncrementalMsg {
                                    object_id,
                                    script_synchronization: None,
                                    update_state: Some(us),
                                    update_state_ai: None,
                                },
                            )
                            .encode_framed_into(&mut scratch.pkt_slab)
                            .is_ok()
                            {
                                c_start..scratch.pkt_slab.len()
                            } else {
                                scratch.pkt_slab.truncate(c_start);
                                continue;
                            }
                        } else {
                            continue;
                        };
                        let dst = if transition || sess_first_sync || sess_lod_override.is_some() {
                            scratch.session_rel_ranges.entry(sess.session).or_default()
                        } else {
                            scratch.session_unrel_ranges.entry(sess.session).or_default()
                        };
                        dst.push(pkt_range);
                        scratch.delivered_sessions.push(sess.session);
                    }
                }
            }
            if !scratch.delivered_sessions.is_empty() {
                for &sid in &scratch.delivered_sessions {
                    self.session_creature_lod
                        .entry(sid)
                        .or_default()
                        .insert(creature_id, desired_lod);
                    self.session_creature_synced
                        .entry(sid)
                        .or_default()
                        .insert(creature_id);
                }
                self.creature_last_anim_state
                    .insert(creature_id, (state.speed, now_ms));
                self.animal_last_state.insert(creature_id, state);
                self.creature_last_transform_sync
                    .insert(creature_id, (pos, yaw, now_ms));
                self.creature_last_lod.insert(creature_id, desired_lod);
            }
        }

        for (
            creature_id,
            net_id,
            object_id,
            state,
            script_synchronization,
            mind_state,
            idle_state,
            synced_speed,
            desired_lod,
            pos,
            yaw,
            _reliable,
        ) in scratch.anim_updates.drain(..)
        {
            let agr_speed = state.movement_speed;
            let had_sync = script_synchronization.is_some();
            let base_update_state =
                encode_infected_update_state_with_transform(&state, Some(pos), Some(yaw));
            let base_start = scratch.pkt_slab.len();
            if ReplicationMessage::UpdateDayZCreatureAIIncremental(
                UpdateDayZCreatureAIIncrementalMsg {
                    object_id,
                    script_synchronization: script_synchronization.clone(),
                    update_state: Some(base_update_state),
                    update_state_ai: None,
                },
            )
            .encode_framed_into(&mut scratch.pkt_slab)
            .is_err()
            {
                scratch.pkt_slab.truncate(base_start);
                continue;
            }
            let base_range = base_start..scratch.pkt_slab.len();
            let mut cached_prime_range: Option<Range<usize>> = None;
            scratch.delivered_sessions.clear();
            for sess in self.sessions.values() {
                if sess.client_state >= 9 {
                    let dpnid_u32 = sess.dpnid.max(1) as u32;
                    if let Some(bubble) = self.world_runtime.client_bubble(dpnid_u32)
                        && bubble.is_entity_created(net_id)
                    {
                        let sess_prev_lod = self
                            .session_creature_lod
                            .get(&sess.session)
                            .and_then(|m| m.get(&creature_id))
                            .copied()
                            .unwrap_or(0);
                        let sess_first_sync = !self
                            .session_creature_synced
                            .get(&sess.session)
                            .is_some_and(|s| s.contains(&creature_id));
                        let sess_lod_override =
                            (desired_lod != sess_prev_lod).then_some(desired_lod);
                        let initial_motion = self
                            .creature_motion_cmd
                            .get(&creature_id)
                            .filter(|&&cmd| sess_first_sync && !state.commands.contains(&cmd));
                        let needs_tailored = initial_motion.is_some()
                            || sess_lod_override != state.lod_override
                            || (sess_first_sync
                                && (state.variations_stance.is_none()
                                    || state.idle_state.is_none()
                                    || script_synchronization.is_none()));
                        let pkt_range = if !needs_tailored {
                            base_range.clone()
                        } else {
                            let mut sess_state = state.clone();
                            sess_state.lod_override = sess_lod_override;
                            if let Some(&cmd) = initial_motion {
                                sess_state.commands.push(cmd);
                            }
                            if sess_first_sync {
                                sess_state.variations_stance = Some((creature_id % 4) as i32);
                                sess_state.idle_state = Some(idle_state);
                            }
                            let sess_script_sync = script_synchronization.clone().or_else(|| {
                                sess_first_sync.then(|| {
                                    encode_zombie_script_sync_with_speed(
                                        mind_state,
                                        Some(yaw_to_deg_0_359(yaw)),
                                        None,
                                        Some(agr_speed),
                                    )
                                })
                            });
                            let us = encode_infected_update_state_with_transform(
                                &sess_state,
                                Some(pos),
                                Some(yaw),
                            );
                            let c_start = scratch.pkt_slab.len();
                            if ReplicationMessage::UpdateDayZCreatureAIIncremental(
                                UpdateDayZCreatureAIIncrementalMsg {
                                    object_id,
                                    script_synchronization: sess_script_sync,
                                    update_state: Some(us),
                                    update_state_ai: None,
                                },
                            )
                            .encode_framed_into(&mut scratch.pkt_slab)
                            .is_ok()
                            {
                                c_start..scratch.pkt_slab.len()
                            } else {
                                scratch.pkt_slab.truncate(c_start);
                                continue;
                            }
                        };
                        let send_reliable = sess_first_sync
                            || sess_lod_override.is_some()
                            || !state.commands.is_empty()
                            || script_synchronization.is_some();
                        let dst = if send_reliable {
                            scratch.session_rel_ranges.entry(sess.session).or_default()
                        } else {
                            scratch.session_unrel_ranges.entry(sess.session).or_default()
                        };
                        dst.push(pkt_range);
                        // Prime `AnimNetSync` FIFO on first sync so a single delayed UDP tick does
                        // not starve the interpolation queue (avoiding initial extrapolation snap).
                        if sess_first_sync && state.commands.is_empty() {
                            if cached_prime_range.is_none() {
                                let prime_state = InfectedUpdateState {
                                    movement_speed: agr_speed,
                                    movement_direction_deg: 0.0,
                                    ..Default::default()
                                };
                                let prime_us = encode_infected_update_state_with_transform(
                                    &prime_state,
                                    Some(pos),
                                    Some(yaw),
                                );
                                let p_start = scratch.pkt_slab.len();
                                if ReplicationMessage::UpdateDayZCreatureAIIncremental(
                                    UpdateDayZCreatureAIIncrementalMsg {
                                        object_id,
                                        script_synchronization: None,
                                        update_state: Some(prime_us),
                                        update_state_ai: None,
                                    },
                                )
                                .encode_framed_into(&mut scratch.pkt_slab)
                                .is_ok()
                                {
                                    cached_prime_range = Some(p_start..scratch.pkt_slab.len());
                                } else {
                                    scratch.pkt_slab.truncate(p_start);
                                }
                            }
                            if let Some(prime_range) = cached_prime_range.clone() {
                                dst.push(prime_range);
                            }
                        }
                        scratch.delivered_sessions.push(sess.session);
                    }
                }
            }
            if !scratch.delivered_sessions.is_empty() {
                for &sid in &scratch.delivered_sessions {
                    self.session_creature_lod
                        .entry(sid)
                        .or_default()
                        .insert(creature_id, desired_lod);
                    self.session_creature_synced
                        .entry(sid)
                        .or_default()
                        .insert(creature_id);
                }
                self.creature_last_anim_state
                    .insert(creature_id, (agr_speed, now_ms));
                self.creature_last_transform_sync
                    .insert(creature_id, (pos, yaw, now_ms));
                self.creature_last_lod.insert(creature_id, desired_lod);
                if had_sync {
                    self.creature_last_mind_state.insert(creature_id, mind_state);
                }
                if let Some(spd) = synced_speed {
                    self.creature_last_script_speed.insert(creature_id, spd);
                }
            }
        }

        let mut coalesce = core::mem::take(&mut self.coalesce_scratch);
        for (&sid, ranges) in &scratch.session_rel_ranges {
            if !ranges.is_empty() {
                Self::send_coalesced_slab_ranges(
                    &mut coalesce,
                    &mut self.batches_coalesced,
                    server,
                    sid,
                    &scratch.pkt_slab,
                    ranges,
                    RELIABLE_COALESCE_MTU_BYTES,
                    true,
                );
            }
        }
        for (&sid, ranges) in &scratch.session_unrel_ranges {
            if !ranges.is_empty() {
                Self::send_coalesced_slab_ranges(
                    &mut coalesce,
                    &mut self.batches_coalesced,
                    server,
                    sid,
                    &scratch.pkt_slab,
                    ranges,
                    UNRELIABLE_COALESCE_MTU_BYTES,
                    false,
                );
            }
        }
        // Evict disconnected sessions from retained per-session range maps to keep memory flat.
        scratch
            .session_rel_ranges
            .retain(|sid, _| self.sessions.contains_key(sid));
        scratch
            .session_unrel_ranges
            .retain(|sid, _| self.sessions.contains_key(sid));
        self.coalesce_scratch = coalesce;
        self.ai_scratch = scratch;

        for ev in outcome.events {
            match ev {
                CreatureAiEvent::Died { creature_id, .. } => {
                    if let Some(&(net_id, object_id)) = self.creature_bindings.get(&creature_id) {
                        let (kind_opt, pos_opt, yaw_opt) = self
                            .creature_ai
                            .agent(creature_id)
                            .map_or((None, None, None), |a| {
                                (Some(a.kind), Some(a.position), Some(a.yaw_radians))
                            });
                        self.mark_creature_dead(creature_id, net_id, now_ms);
                        if kind_opt == Some(CreatureKind::Infected) {
                            self.broadcast_infected_death_start(
                                server,
                                creature_id,
                                net_id,
                                object_id,
                                0,
                                0.0,
                                pos_opt,
                                yaw_opt,
                            );
                        }
                        self.broadcast_creature_health_update(
                            server,
                            net_id,
                            object_id,
                            true,
                            HEALTH_LEVEL_RUINED,
                        );
                    }
                }
                CreatureAiEvent::Despawned { creature_id } => {
                    if let Some(&(net_id, _)) = self.creature_bindings.get(&creature_id) {
                        self.despawn_and_broadcast_delete(server, net_id, None);
                    }
                }
                _ => {}
            }
        }

        for hit in outcome.combat_hits {
            let target_dpnid = hit.target_player_id.min(u32::MAX as u64) as u32;
            let Some(&target_sess) = self.dpnid_to_session.get(&target_dpnid) else {
                continue;
            };
            let Some((uid, target_oid, mut armor, target_god_mode)) =
                self.sessions.get(&target_sess).and_then(|s| {
                    s.world_object_id
                        .map(|oid| (s.uid.clone(), oid, s.armor, s.god_mode))
                })
            else {
                continue;
            };
            if target_god_mode {
                continue;
            }
            let Some(&(creature_net_id, _)) = self.creature_bindings.get(&hit.creature_id) else {
                continue;
            };
            if !self
                .world_runtime
                .client_bubble(target_dpnid)
                .is_some_and(|b| b.is_entity_created(creature_net_id))
            {
                continue;
            }
            if !self
                .session_creature_synced
                .get(&target_sess)
                .is_some_and(|s| s.contains(&hit.creature_id))
            {
                continue;
            }
            if self
                .sessions
                .get(&target_sess)
                .is_some_and(|s| s.collider_clamp_streak > 0)
            {
                continue;
            }
            let Some((agent, sim)) = self
                .creature_ai
                .agent(hit.creature_id)
                .filter(|a| a.alive)
                .zip(self.enforce_mission.player_sim(&uid))
            else {
                continue;
            };
            let creature_pos = agent.position;
            let player_pos = [sim.position.x, sim.position.y, sim.position.z];
            let hit_dist = (creature_pos[0] - player_pos[0]).hypot(creature_pos[2] - player_pos[2]);
            let dy_abs = (creature_pos[1] - player_pos[1]).abs();
            if !hit_dist.is_finite() || hit_dist > 2.35 || dy_abs > 1.8 {
                continue;
            }
            let (target_h, core_h) = match sim.stance {
                PlayerStance::Erect | PlayerStance::ErectRaised => (1.2, None),
                PlayerStance::Crouch | PlayerStance::CrouchRaised => (0.8, Some(0.5)),
                PlayerStance::Prone | PlayerStance::ProneRaised => (0.35, Some(0.25)),
            };
            let los_occluded = self.static_building_colliders.mesh_occludes(
                [creature_pos[0], creature_pos[1] + 1.2, creature_pos[2]],
                [player_pos[0], player_pos[1] + target_h, player_pos[2]],
            ) || core_h.is_some_and(|ch| {
                self.static_building_colliders.mesh_occludes(
                    [creature_pos[0], creature_pos[1] + 1.2, creature_pos[2]],
                    [player_pos[0], player_pos[1] + ch, player_pos[2]],
                )
            }) || (dy_abs > 0.5
                && self.static_building_colliders.mesh_occludes(
                    [creature_pos[0], creature_pos[1] + 0.5, creature_pos[2]],
                    [player_pos[0], player_pos[1] + 0.5, player_pos[2]],
                ));
            if los_occluded {
                if self.infected_los_log_count < 200 {
                    self.infected_los_log_count += 1;
                    eprintln!(
                        "[stage4] infected_hit_blocked_los creature={} target_dpnid={} stance={:?} target_h={target_h:.2} dy_abs={dy_abs:.2}",
                        hit.creature_id, target_dpnid, sim.stance
                    );
                }
                continue;
            }
            let hit_dir_deg = relative_hit_dir_deg(creature_pos, player_pos, sim.yaw);
            let target_hit_pos = [player_pos[0], player_pos[1] + 1.3, player_pos[2]];
            let (damage_outcome, hp_after, blood_after, shock_after) = {
                let Some(sim) = self.enforce_mission.player_sim_mut(&uid) else {
                    continue;
                };
                let req = HitDamageRequest::from_melee(
                    None,
                    target_dpnid,
                    HitZone::Torso,
                    DamageType::InfectedAttack,
                    MeleeProfile {
                        health_damage: hit.damage,
                        blood_damage: hit.damage * 4.0,
                        shock_damage: hit.damage * 0.75,
                        bleed_probability: 0.20,
                    },
                    self.ai_ticks ^ hit.creature_id,
                );
                let out = resolve_hit_against_player(&mut sim.vitals, &mut armor, &req);
                sim.is_unconscious = out.unconscious;
                (out, sim.vitals.health, sim.vitals.blood, sim.vitals.shock)
            };
            if let Some(sess_mut) = self.sessions.get_mut(&target_sess) {
                sess_mut.armor = armor;
            }
            eprintln!(
                "[stage4] infected_hit creature={} target_dpnid={} dist={:.2} dmg={:.1} hp={:.1} blood={:.0} shock={:.1} killed={}",
                hit.creature_id,
                target_dpnid,
                hit_dist,
                hit.damage,
                hp_after,
                blood_after,
                shock_after,
                damage_outcome.killed,
            );
            if hit.creature_kind == CreatureKind::Infected {
                self.broadcast_close_combat_effects(
                    server,
                    target_oid,
                    0,
                    "MeleeZombie",
                    "Hit_MeatBones",
                    target_hit_pos,
                    creature_pos,
                );
            }
            if !damage_outcome.killed
                && let Ok(dh) = SyncJunctureMsg::damage_hit(
                    0,
                    hit_dir_deg,
                    hit.damage,
                    hit.damage >= 11.0,
                    true,
                )
                && let Ok(pkt) = ReplicationMessage::SyncJuncture(dh).encode_framed()
            {
                let _ = server.send_reliable_game_message(target_sess, &pkt);
            }
            self.combat_events += 1;
            self.db_dirty = true;
            self.sync_session_vitals(server, target_sess);
            if damage_outcome.killed {
                self.finalize_player_death(server, target_sess, 0, 0, false, now_ms);
                record(
                    journal,
                    Event {
                        stage: "player_killed",
                        length: 0,
                        source: None,
                        sha256: None,
                        classification: Some("creature_attack"),
                        matched_header: Some(serde_json::json!({
                            "dpnid": target_dpnid,
                            "creature_id": hit.creature_id,
                        })),
                    },
                );
            }
        }
    }

    pub(super) fn step_survival<
        I: DatagramIo,
        N: ControlNotifier,
        A: MissAdmissionPolicy,
        C: ProcessedServices,
    >(
        &mut self,
        server: &mut ServerInputRuntime<I, N, A, C>,
        now_ms: u64,
        dt_secs: f32,
        journal: &Journal,
    ) {
        let rain_01 = self.environment.weather().rain.clamp(0.0, 1.0);
        let date = self.environment.date_time();
        let ambient_temp_c = self
            .mission_economy
            .ambient_temp(
                date.month as usize,
                f32::from(date.hour) + f32::from(date.minute) / 60.0,
            )
            .unwrap_or(14.0);
        let mut dirty_fp_syncs: Vec<(NetId, FireplaceState)> = Vec::new();
        let mut burning_fires = Vec::new();
        let mut changed_food = Vec::new();
        for (&fp_net_id, fp) in &mut self.fireplaces {
            // A cooking slot tracks heat exposure only while the item remains nearby.
            // Keep the stage on the item when it leaves the fire or changes hands.
            let Some(obj) = self.world_runtime.registry().get(fp_net_id) else { continue };
            fp.position = obj.position;
            if obj.parent_net_id.is_some() {
                fp.cooking_slots.clear();
                continue;
            }
            refresh_cooking_slots(&self.world_runtime, &self.field.food_stages, fp_net_id, fp);
            let out = fp.tick(dt_secs, rain_01, ambient_temp_c);
            for slot in &fp.cooking_slots {
                if self.field.food_stages.insert(slot.item_oid, slot.stage) != Some(slot.stage) {
                    changed_food.push((slot.item_oid, slot.stage));
                }
            }
            if out.state_changed || out.finished_cooking_items > 0 {
                dirty_fp_syncs.push((fp_net_id, fp.clone()));
            }
            if fp.is_burning {
                burning_fires.push(&*fp);
            }
        }

        let mut dirty_energy_syncs: Vec<(NetId, ActiveEnergyItemState)> = Vec::new();
        let mut lit_flare_positions: Vec<[f32; 3]> = Vec::new();
        let mut finished_energy_items: Vec<NetId> = Vec::new();
        for (&item_net_id, st) in &mut self.active_energy_items {
            let Some(obj) = self.world_runtime.registry().get(item_net_id) else {
                finished_energy_items.push(item_net_id);
                continue;
            };
            if !st.switched_on {
                continue;
            }
            st.energy_remaining = (st.energy_remaining - dt_secs).max(0.0);
            st.burn_elapsed_secs += dt_secs;
            let prev_burning_state = st.burning_state;
            if st.kind == ActiveEnergyItemKind::Roadflare {
                if st.energy_remaining <= 0.0 {
                    st.burning_state = 4;
                    st.switched_on = false;
                } else if st.energy_remaining <= 60.0 {
                    st.burning_state = 3;
                } else if st.burn_elapsed_secs >= 5.0 {
                    st.burning_state = 2;
                } else {
                    st.burning_state = 1;
                }
                if st.switched_on {
                    let flare_pos = st
                        .owner_session
                        .and_then(|sid| self.sessions.get(&sid))
                        .map_or(obj.position, |s| s.spawn_pos);
                    lit_flare_positions.push(flare_pos);
                }
            } else if st.energy_remaining <= 0.0 {
                st.switched_on = false;
            }
            let periodic_due = now_ms.saturating_sub(st.last_sync_ms) >= 5_000;
            if st.burning_state != prev_burning_state || !st.switched_on || periodic_due {
                st.last_sync_ms = now_ms;
                dirty_energy_syncs.push((item_net_id, st.clone()));
            }
        }
        for net_id in finished_energy_items {
            self.active_energy_items.remove(&net_id);
        }

        let mut sync_sessions = core::mem::take(&mut self.survival_sync_sessions_buf);
        sync_sessions.clear();
        let mut killed_sessions = Vec::new();
        let mut garment_updates = Vec::new();
        let mut wetness_updates = core::mem::take(&mut self.survival_wetness_updates_buf);
        wetness_updates.clear();
        let mut unconscious_driver_oids = Vec::new();
        let mut medical_junctures: Vec<(SessionId, Vec<u8>)> = Vec::new();
        let terrain_ref = self.terrain.as_ref();
        let mut low_buf = [0u8; 128];
        for sess in self.sessions.values_mut() {
            if sess.client_state < 9 {
                continue;
            }
            if now_ms.saturating_sub(sess.last_input_ms) > 600 {
                sess.activity = ActivityLevel::Idle;
                sess.measured_h_speed = 0.0;
            }
            let fp_drying_rate = burning_fires.iter().map(|fp| {
                let dist = (0..3).map(|i| (sess.spawn_pos[i] - fp.position[i]).powi(2)).sum::<f32>().sqrt();
                fp.radial_warmth_and_drying(dist).1
            }).fold(0.0f32, f32::max);
            let near_fireplace = fp_drying_rate > 0.;
            let near_lit_flare = lit_flare_positions.iter().any(|fp| {
                let dx = sess.spawn_pos[0] - fp[0];
                let dy = sess.spawn_pos[1] - fp[1];
                let dz = sess.spawn_pos[2] - fp[2];
                dx * dx + dy * dy + dz * dz <= 9.0
            });
            if near_fireplace || near_lit_flare {
                sess.near_heat_source = true;
                sess.heat_source_until_ms = now_ms.saturating_add(1_000);
            }
            let near_heat = sess.near_heat_source && now_ms <= sess.heat_source_until_ms;
            if sess.near_heat_source && !near_heat {
                sess.near_heat_source = false;
            }
            let p = sess.spawn_pos;
            let water = terrain_ref
                .filter(|_| sess.seated_vehicle_oid.is_none())
                .and_then(|tf| tf.height_at(p[0], p[2]).ok())
                .and_then(|bed| self.static_building_colliders.features.water(p, bed));
            let swimming = water.is_some_and(|w| w.swimming(p[1]));
            let in_gas_zone = self
                .dynamic_events
                .in_gas(&self.mission_economy, sess.spawn_pos);
            let mut world_mask = None;
            let mut insulation = 0.0f32;
            let mut condition = 0.0;
            let mut wetness = 0.0;
            let mut worn = 0;
            if let Some(player) = sess.world_net_id {
                for &cid in self.world_runtime.registry().children_of(player) {
                    let Some(CreateLocation::Attachment { slot_id, .. }) =
                        self.world_runtime.item_location(cid)
                    else {
                        continue;
                    };
                    let Some(item) = self.world_runtime.registry().get(cid) else {
                        continue;
                    };
                    let mut owned_low = None;
                    let low: &str = if item.shape.is_ascii() && item.shape.len() <= low_buf.len() {
                        let bytes = item.shape.as_bytes();
                        for (dst, &src) in low_buf[..bytes.len()].iter_mut().zip(bytes) {
                            *dst = src.to_ascii_lowercase();
                        }
                        std::str::from_utf8(&low_buf[..bytes.len()]).unwrap_or("")
                    } else {
                        owned_low.insert(item.shape.to_ascii_lowercase()).as_str()
                    };
                    let hp = self.item_health.entry(cid).or_insert(100.0);
                    let prev_hp = *hp;
                    let previous_level = dayz_enforce::combat::health_level_0_to_4(*hp, 100.0);
                    let gas_mask = is_gas_mask(low);
                    if gas_mask || *slot_id == hash37_lower("Mask") as i32 {
                        let protects = gas_mask && *hp > 0.0;
                        world_mask = Some(protects);
                        if protects && in_gas_zone {
                            *hp = (*hp - 0.3 * dt_secs).max(0.0);
                        }
                    }
                    if sess.measured_h_speed > 0.5
                        && (low.contains("boots") || low.contains("shoes"))
                    {
                        *hp = (*hp - 0.002 * sess.measured_h_speed * dt_secs).max(0.0);
                    }
                    if (*hp - prev_hp).abs() > f32::EPSILON {
                        sess.inventory_dirty = true;
                    }
                    let current_level = dayz_enforce::combat::health_level_0_to_4(*hp, 100.0);
                    if current_level != previous_level {
                        garment_updates.push((cid, current_level));
                    }
                    let Some(warmth) = field::warmth(low) else {
                        continue;
                    };
                    let prev_wet = self.world_runtime.item_wetness(cid);
                    let wet = dayz_enforce::survival::garment_wetness(
                        prev_wet,
                        swimming,
                        near_heat,
                        fp_drying_rate,
                        rain_01,
                        dt_secs,
                    );
                    if (wet - prev_wet).abs() > 1e-4 {
                        sess.inventory_dirty = true;
                    }
                    wetness_updates.push((cid, wet));
                    wetness += wet;
                    insulation += warmth;
                    condition += *hp / 100.0;
                    worn += 1;
                }
            }
            let god_mode = sess.god_mode;
            let Some(sim) = self.enforce_mission.player_sim_mut(&sess.uid) else {
                continue;
            };
            if !sim.vitals.is_alive() {
                continue;
            }
            sim.medical.clothing_insulation = insulation.min(1.0);
            sim.medical.clothing_durability01 = condition / worn.max(1) as f32;
            let submerged = water.is_some_and(|w| w.submerged(p[1], sim.is_unconscious));
            if worn > 0 {
                sim.medical.clothing_wetness01 = wetness / worn as f32;
            } else {
                sim.medical.clothing_wetness01 = dayz_enforce::survival::garment_wetness(
                    sim.medical.clothing_wetness01,
                    swimming,
                    near_heat,
                    fp_drying_rate,
                    rain_01,
                    dt_secs,
                );
            }
            if god_mode {
                sim.vitals.health = 100.0;
                sim.vitals.blood = 5000.0;
                sim.vitals.shock = 0.0;
                sim.vitals.bleeding_sources = 0;
                sim.is_unconscious = false;
            } else {
                let drowning = dayz_world::traversal::step_breath(
                    &mut sess.breath_remaining_secs,
                    submerged,
                    dt_secs,
                );
                if drowning > 0.0 {
                    let mut no_armor = ArmorProfile::none();
                    let drown_req = HitDamageRequest::from_melee(
                        None,
                        sess.dpnid.max(1) as u32,
                        HitZone::Torso,
                        DamageType::Drowning,
                        MeleeProfile {
                            health_damage: 10.0 * drowning,
                            blood_damage: 0.0,
                            shock_damage: 4.0 * drowning,
                            bleed_probability: 0.0,
                        },
                        self.ai_ticks,
                    );
                    let _ = resolve_hit_against_player(&mut sim.vitals, &mut no_armor, &drown_req);
                }
            }
            if !god_mode
                && in_gas_zone
                && !protected_from_gas(world_mask, &mut sim.inventory, dt_secs)
            {
                let mut no_armor = ArmorProfile::none();
                let chem_req = HitDamageRequest::from_melee(
                    None,
                    sess.dpnid.max(1) as u32,
                    HitZone::Torso,
                    DamageType::Chemical,
                    MeleeProfile {
                        health_damage: 3.5 * dt_secs,
                        blood_damage: 15.0 * dt_secs,
                        shock_damage: 2.0 * dt_secs,
                        bleed_probability: 0.0,
                    },
                    self.ai_ticks ^ 0x4741_5300,
                );
                let _ = resolve_hit_against_player(&mut sim.vitals, &mut no_armor, &chem_req);
                sim.medical
                    .trigger_disease(DiseaseKind::ChemicalPoisoning, 0.25 * dt_secs);
            }
            let stamina_handler = self.session_stamina.entry(sess.session).or_default();
            let stomach = self.session_stomach.entry(sess.session).or_default();
            let aiming = false;
            let outcome = self.survival_engine.step_player_full(
                &mut sim.vitals,
                stamina_handler,
                stomach,
                &self.environment,
                if swimming && sess.measured_h_speed > 0.35 {
                    ActivityLevel::Sprint
                } else {
                    sess.activity
                },
                aiming,
                near_heat,
                dt_secs,
            );
            let med_outcome =
                sim.medical
                    .step_with_worn_clothing(&mut sim.vitals, rain_01, near_heat, dt_secs);
            sim.is_restrained = sim.medical.restraint_classname.is_some();
            sess.stamina = outcome.base.stamina;
            sim.is_unconscious =
                !god_mode && sim.medical.unconscious(&sim.vitals, sim.is_unconscious);
            if sim.is_unconscious {
                sess.action_state = PlayerActionState::Idle;
                sess.climbing_ladder = false;
                sess.ladder_anchor_pos = None;
            }

            if sim.is_unconscious != sess.last_synced_unconscious {
                sess.last_synced_unconscious = sim.is_unconscious;
                if sim.is_unconscious
                    && let Some(p_oid) = sess.world_object_id
                {
                    unconscious_driver_oids.push(p_oid);
                }
                if let Ok(pkt) = ReplicationMessage::SyncJuncture(
                    SyncJunctureMsg::unconsciousness(sim.is_unconscious),
                )
                .encode_framed()
                {
                    medical_junctures.push((sess.session, pkt));
                }
                if let Ok(sh_j) = SyncJunctureMsg::shock((100.0 - sim.vitals.shock).clamp(0.0, 100.0))
                    && let Ok(pkt) = ReplicationMessage::SyncJuncture(sh_j).encode_framed()
                {
                    medical_junctures.push((sess.session, pkt));
                }
            }
            if sim.medical.broken_legs_state != sess.last_synced_broken_legs
                || med_outcome.broken_legs_changed
            {
                sess.last_synced_broken_legs = sim.medical.broken_legs_state;
                if let Ok(pkt) = ReplicationMessage::SyncJuncture(SyncJunctureMsg::broken_legs(
                    i32::from(sim.medical.broken_legs_state),
                ))
                .encode_framed()
                {
                    medical_junctures.push((sess.session, pkt));
                }
            }
            sess.last_synced_modifier_mask = med_outcome.modifier_sync_mask;
            if med_outcome.triggered_symptom == Some(SymptomEventKind::Vomit) {
                stomach.stomach_energy *= 0.25;
                stomach.stomach_water *= 0.25;
                stomach.stomach_volume *= 0.25;
            }
            if let Some(sym) = med_outcome.triggered_symptom
                && let Some(oid) = sess.world_object_id
            {
                self.last_active_symptom.insert(sess.session, sym as i32);
                if sym == SymptomEventKind::Laugh
                    && let Ok(kj) = SyncJunctureMsg::kuru_request(1.0)
                    && let Ok(pkt) = ReplicationMessage::SyncJuncture(kj).encode_framed()
                {
                    medical_junctures.push((sess.session, pkt));
                }
                if let Ok(pkt) = ReplicationMessage::ScriptRPC(ScriptRpcMsg::symptom_on(
                    oid,
                    sym as i32,
                    sym as i32,
                ))
                .encode_framed()
                {
                    medical_junctures.push((sess.session, pkt));
                }
            } else if !sim.medical.has_any_disease()
                && let Some(prev_sym) = self.last_active_symptom.remove(&sess.session)
                && let Some(oid) = sess.world_object_id
                && let Ok(pkt) = ReplicationMessage::ScriptRPC(ScriptRpcMsg::symptom_off(
                    oid,
                    prev_sym,
                    prev_sym,
                ))
                .encode_framed()
            {
                medical_junctures.push((sess.session, pkt));
            }

            sync_sessions.push(sess.session);
            if !outcome.base.alive || !sim.vitals.is_alive() {
                self.db_dirty = true;
                if let Some(oid) = sess.world_object_id {
                    killed_sessions.push((sess.session, sess.dpnid, oid));
                }
            }
        }
        for &(nid, wet) in &wetness_updates {
            self.world_runtime.set_item_wetness(nid, wet);
        }
        wetness_updates.clear();
        self.survival_wetness_updates_buf = wetness_updates;
        for (nid, (level, ruined)) in garment_updates {
            let _ = self
                .world_runtime
                .set_entity_health(nid, level, ruined, now_ms);
        }
        for (sess_id, pkt) in medical_junctures {
            let _ = server.send_reliable_game_message(sess_id, &pkt);
        }
        for &sess_id in &sync_sessions {
            self.sync_session_vitals(server, sess_id);
        }
        sync_sessions.clear();
        self.survival_sync_sessions_buf = sync_sessions;
        for (oid, stage) in changed_food {
            if let Some(obj) = self.world_runtime.registry().get_by_object_id(oid) {
                self.save_ground_condition(obj.net_id, Some(stage));
            }
        }
        for (fp_net_id, fp_state) in dirty_fp_syncs {
            if !fp_state.is_burning {
                self.field.deployed.remove(&fp_state.entity_oid);
            }
            self.save_fire(fp_net_id);
            self.broadcast_fireplace_sync(server, fp_net_id, &fp_state, None);
        }
        for (item_net_id, item_state) in dirty_energy_syncs {
            self.broadcast_energy_item_sync(server, item_net_id, &item_state, item_state.owner_session);
            if !item_state.switched_on
                && let Some((shape, item_oid, on_ground)) = self
                    .world_runtime
                    .registry()
                    .get(item_net_id)
                    .map(|o| (o.shape.clone(), o.object_id, o.parent_net_id.is_none()))
                && Self::is_radio_or_broadcaster_shape(&shape)
            {
                if on_ground && mp_sync::is_ground_transmitter_shape(&shape) {
                    self.persist_ground_transmitter(item_net_id, &item_state);
                    self.broadcast_transmitter_state_sync(
                        server,
                        item_net_id,
                        item_oid,
                        &item_state,
                        item_state.owner_session,
                    );
                }
                self.sync_all_sessions_radio_freq();
            }
        }
        for (sess_id, dpnid, _oid) in killed_sessions {
            self.finalize_player_death(server, sess_id, 0, 0, false, now_ms);
            record(
                journal,
                Event {
                    stage: "player_killed",
                    length: 0,
                    source: None,
                    sha256: None,
                    classification: Some("survival_exhaustion"),
                    matched_header: Some(serde_json::json!({ "dpnid": dpnid })),
                },
            );
        }
        for p_oid in unconscious_driver_oids {
            if let Some(&(veh_net_id, seat_idx)) = self.player_vehicle_seat.get(&p_oid)
                && seat_idx == 0
                && let Some(v) = self.vehicles.get_mut(&veh_net_id)
                && v.engine_on
            {
                v.stop_engine();
                self.broadcast_vehicle_netsync(server, veh_net_id, 0, None);
            }
        }
    }

    fn execute_arm_explosive(
        &mut self,
        session: SessionId,
        main_item_oid: Option<u64>,
        target_oid: Option<u64>,
        now_ms: u64,
    ) {
        let Some((actor_pos, actor_oid)) = self
            .sessions
            .get(&session)
            .map(|s| (s.spawn_pos, s.world_object_id.unwrap_or(0)))
        else {
            return;
        };
        let item_oid = main_item_oid
            .filter(|&o| o != 0)
            .or_else(|| target_oid.filter(|&o| o != 0))
            .or_else(|| self.session_hands_item.get(&session).copied());
        let Some(oid) = item_oid else {
            return;
        };
        if !self.can_act_in_combat(session) || self.armed_explosives.contains_key(&oid) {
            return;
        }
        let Some((net_id, cls)) = self.combat_item(session, oid) else {
            return;
        };
        let low = cls.to_ascii_lowercase();
        if let Some(kind) = combat_traps::CombatTrapKind::from_classname(&low) {
            self.combat_traps.traps.insert(
                oid,
                combat_traps::ArmedCombatTrap {
                    object_id: oid,
                    net_id,
                    kind,
                    owner_oid: actor_oid,
                    armed: true,
                    arm_ready_ms: now_ms.saturating_add(combat_traps::COMBAT_TRAP_ARMING_GRACE_MS),
                    attached_explosive_oid: None,
                },
            );
            return;
        }
        if combat_traps::is_deployable_combat_explosive(&low)
            && self.combat_traps.explosive_to_detonator.contains_key(&oid)
        {
            self.combat_traps.deployed_explosives.insert(oid);
            return;
        }
        // Smoke shares the item timer but is handled before any damage processing.
        let smoke = is_smoke_item(&low);
        if !smoke
            && !matches!(
                low.as_str(),
                "m67grenade"
                    | "rgd5grenade"
                    | "plastic_explosive"
                    | "claymoremine"
                    | "improvisedexplosive"
            )
        {
            return;
        }
        let fuse_ms = if low.contains("plastic") || low.contains("claymore") {
            10_000
        } else {
            4_000
        };
        let blast_radius_m = if smoke { 0.0 } else { 10.0 };
        self.armed_explosives.insert(
            oid,
            (
                net_id,
                actor_pos,
                actor_oid,
                now_ms.saturating_add(fuse_ms),
                blast_radius_m,
            ),
        );
    }

    fn execute_disarm_explosive(
        &mut self,
        session: SessionId,
        main_item_oid: Option<u64>,
        target_oid: Option<u64>,
    ) {
        if let Some(oid) = main_item_oid
            .filter(|&o| o != 0)
            .or_else(|| target_oid.filter(|&o| o != 0))
            .or_else(|| self.session_hands_item.get(&session).copied())
            && self.can_act_in_combat(session)
            && let Some((nid, _)) = self.combat_item(session, oid)
        {
            if self
                .armed_explosives
                .get(&oid)
                .is_some_and(|entry| entry.0 == nid)
            {
                self.armed_explosives.remove(&oid);
            }
            self.combat_traps.traps.remove(&oid);
            self.combat_traps.unpair_explosive(oid);
        }
    }

    pub(super) fn tick_armed_explosives<
        I: DatagramIo,
        N: ControlNotifier,
        A: MissAdmissionPolicy,
        C: ProcessedServices,
    >(
        &mut self,
        server: &mut ServerInputRuntime<I, N, A, C>,
        now_ms: u64,
        journal: &Journal,
    ) {
        let due_oids: Vec<u64> = self
            .armed_explosives
            .iter()
            .filter_map(|(&oid, &(_, _, _, det_ms, _))| (now_ms >= det_ms).then_some(oid))
            .collect();
        if due_oids.is_empty() {
            return;
        }
        for exp_oid in due_oids {
            let Some((exp_net_id, blast_pos, owner_oid, _, blast_radius_m)) =
                self.armed_explosives.remove(&exp_oid)
            else {
                continue;
            };
            self.detonate_explosive_now(
                server,
                exp_oid,
                exp_net_id,
                blast_pos,
                owner_oid,
                blast_radius_m,
                140.0,
                now_ms,
                Some(journal),
            );
        }
    }

    fn initialize_ce_magazine_or_ammo(
        &mut self,
        id: NetId,
        classname: &str,
        health01: f32,
        now_ms: u64,
    ) {
        if !dayz_world::replication_wire::is_magazine_item_class(classname)
            || self.magazine_ammo.contains_key(&id)
        {
            return;
        }
        let cap = Self::default_ammo_or_mag_capacity(classname);
        let is_ammo = classname.trim().to_ascii_lowercase().starts_with("ammo_");
        let count = if let Some(&(min, max)) = self.ce_quantity_ranges.get(classname)
            && min >= 0
            && max >= min
        {
            let mut z = id.raw().wrapping_add(0x9E37_79B9_7F4A_7C15);
            z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
            z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
            z ^= z >> 31;
            let span = (max - min) as u64 + 1;
            let pct = (min as u64 + (z % span)) as f32;
            let rolled = ((f32::from(cap) * pct) / 100.0).round() as u16;
            let clamped = rolled.min(cap);
            if is_ammo && cap > 0 {
                clamped.max(1)
            } else {
                clamped
            }
        } else if is_ammo {
            cap
        } else {
            0
        };
        self.magazine_ammo.insert(id, count);
        if let Some(bullet) =
            dayz_world::replication_wire::bullet_classname_for_magazine_or_ammo(classname)
        {
            let _ = self.world_runtime.set_magazine_ammo_sync(
                id,
                count,
                bullet,
                (1.0 - health01).clamp(0.0, 1.0),
                now_ms,
            );
        }
    }

    pub(crate) fn initialize_ce_item(&mut self, id: NetId, now_ms: u64) {
        let Some(obj) = self.world_runtime.registry().get(id) else {
            return;
        };
        let (class, pos, seed) = (obj.shape.clone(), obj.position, obj.object_id);
        let health = initialize_condition(
            &mut self.world_runtime,
            id,
            &self.mission_economy,
            &self.spawnable_types,
            now_ms,
        )
        .unwrap_or(1.0);
        self.item_health.insert(id, health * 100.0);
        self.initialize_ce_magazine_or_ammo(id, &class, health, now_ms);
        self.gameplay_rpc.register_ground_item(GroundItemEntry {
            object_net_id: id.raw(),
            classname: class,
            position: Vec3::new(pos[0], pos[1], pos[2]),
            health01: health,
        });
        self.attach_ce_children(id, seed, now_ms);
    }

    fn attach_ce_children(&mut self, id: NetId, seed: u64, now_ms: u64) {
        let Some(obj) = self.world_runtime.registry().get(id) else {
            return;
        };
        if self.spawnable_types.get(&obj.shape).is_none()
            || !self.world_runtime.registry().children_of(id).is_empty()
        {
            return;
        }
        let (class, pos) = (obj.shape.clone(), obj.position);
        attach_spawnable_children_for_object(
            &mut self.world_runtime,
            id,
            &class,
            pos,
            &self.spawnable_types,
            seed,
            now_ms,
        );
        self.initialize_ce_children(id, now_ms);
    }

    fn initialize_ce_children(&mut self, parent: NetId, now_ms: u64) {
        for child in self.world_runtime.registry().children_of(parent).to_vec() {
            if let Some(obj) = self.world_runtime.registry().get(child)
                && let Some(&(min, max)) = self.ce_quantity_ranges.get(&obj.shape)
            {
                let mut seed = child.raw();
                CeLootSpawner::apply_quant_range(
                    &mut self.world_runtime,
                    child,
                    min,
                    max,
                    &mut seed,
                    now_ms,
                );
            }
            if let Some(health) = initialize_condition(
                &mut self.world_runtime,
                child,
                &self.mission_economy,
                &self.spawnable_types,
                now_ms,
            ) {
                self.item_health.insert(child, health * 100.0);
            }
            if let Some(shape) = self
                .world_runtime
                .registry()
                .get(child)
                .map(|o| o.shape.clone())
            {
                let hp01 = self.item_health.get(&child).copied().unwrap_or(100.0) / 100.0;
                self.initialize_ce_magazine_or_ammo(child, &shape, hp01, now_ms);
            }
        }
    }

    pub(super) fn weather_ground_loot(&mut self, rain: f32, elapsed_secs: f32) {
        self.world_runtime
            .weather_ground_items_with_updates(rain, elapsed_secs, |id, wet| {
                if let Some(&saved_id) = self.ce_persisted_ids.get(&id)
                    && let Some(store) = self.world_store.as_mut()
                {
                    self.world_store_dirty |= store.update_ground_wetness(saved_id, wet);
                }
            });
    }

    fn forget_ce_item(&mut self, id: NetId) {
        self.gameplay_rpc.unregister_ground_item(id.raw());
        self.item_health.remove(&id);
        self.weapon_states.remove(&id);
        self.magazine_ammo.remove(&id);
        self.active_energy_items.remove(&id);
        if let Some(oid) = self.ce_persisted_ids.remove(&id)
            && let Some(store) = self.world_store.as_mut()
            && store.remove(oid).is_some()
        {
            self.world_store_dirty = true;
        }
    }

    pub(super) fn tick_dynamic_events_changes(
        &mut self,
        now_ms: u64,
    ) -> dayz_bootstrap::ce_events::EventChanges {
        let players: Vec<_> = self
            .sessions
            .values()
            .filter(|s| s.client_state >= 9)
            .map(|s| s.spawn_pos)
            .collect();
        let changes = self.dynamic_events.tick_in_bounds(
            &self.mission_economy,
            &mut self.world_runtime,
            self.terrain.as_ref(),
            self.bounds,
            &players,
            now_ms,
        );
        for &id in &changes.removed {
            self.forget_ce_item(id);
        }
        for &id in &changes.loot {
            self.initialize_ce_item(id, now_ms);
        }
        self.force_replication_refresh |= changes.changed;
        changes
    }

    pub(super) fn tick_dynamic_events(&mut self, now_ms: u64) -> Vec<[f32; 3]> {
        self.tick_dynamic_events_changes(now_ms).warnings
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn validate_and_apply_combat_hit<
        I: DatagramIo,
        N: ControlNotifier,
        A: MissAdmissionPolicy,
        C: ProcessedServices,
    >(
        &mut self,
        server: &mut ServerInputRuntime<I, N, A, C>,
        attacker_id: u64,
        attacker_uid: Option<&str>,
        attacker_alive: bool,
        attacker_net_id: Option<NetId>,
        attacker_oid: u64,
        attacker_pos: [f32; 3],
        target_net_id: NetId,
        target_oid: u64,
        target_pos: [f32; 3],
        shot: Option<&RecentFirearmShot>,
        hit_zone: HitZone,
        req: &HitDamageRequest,
        source: Option<SocketAddr>,
        journal: &Journal,
    ) -> Option<HitDamageOutcome> {
        let now_ms = self.elapsed_ms();
        // A connection ID and an unrelated entity's NetId can have the same value.
        let attacker_entity = attacker_net_id.map_or(attacker_id, |id| id.raw());
        let is_firearm = req.damage_type == DamageType::Ballistic;
        let decision = if is_firearm {
            let los_clear = if self.combat_validator.policy().enable_los_check {
                has_line_of_sight_with_static(
                    self.world_runtime.spatial_grid(),
                    self.world_runtime.registry(),
                    self.terrain.as_ref(),
                    Some(&self.static_building_colliders),
                    [attacker_pos[0], attacker_pos[1] + 1.4, attacker_pos[2]],
                    [target_pos[0], target_pos[1] + 1.2, target_pos[2]],
                    attacker_net_id,
                    Some(target_net_id),
                    &mut self.los_candidates_buf,
                )
            } else {
                true
            };
            if let Some(shot) = shot {
                self.combat_validator.validate_shot_hit(
                    attacker_entity,
                    attacker_alive,
                    target_net_id.raw(),
                    target_pos,
                    los_clear,
                    shot,
                )
            } else {
                self.combat_validator.validate_firearm_hit(
                    attacker_entity,
                    attacker_alive,
                    attacker_pos,
                    target_net_id.raw(),
                    target_pos,
                    los_clear,
                    now_ms,
                )
            }
        } else {
            self.combat_validator.validate_melee_hit(
                attacker_entity,
                attacker_alive,
                attacker_pos,
                target_net_id.raw(),
                target_pos,
                now_ms,
            )
        };
        if let CombatValidationDecision::Deny(violation) = decision
            && self.anti_cheat_enabled
        {
            self.combat_anticheat_denials += 1;
            record(
                journal,
                Event {
                    stage: "combat_anticheat_denied",
                    length: 0,
                    source,
                    sha256: None,
                    classification: Some("combat_violation"),
                    matched_header: Some(serde_json::json!({
                        "attacker_id": attacker_id,
                        "target_net_id": target_net_id.raw(),
                        "violation": format!("{violation:?}"),
                    })),
                },
            );
            return None;
        }

        self.combat_hits_validated += 1;
        let is_headshot = hit_zone == HitZone::Head;
        if let Some(&creature_id) = self.creature_by_net_id.get(&target_net_id) {
            let agent = self.creature_ai.agent(creature_id).filter(|a| a.alive)?.clone();
            let mut health = agent.health;
            let pve = self.gameplay_rpc.resolve_pve_hit(
                creature_id,
                &mut health,
                agent.max_health,
                &ArmorProfile::none(),
                req,
            );
            let _ = self.creature_ai.apply_localized_damage(
                creature_id,
                pve.damage.health_damage_applied,
                Some(attacker_id),
                matches!(hit_zone, HitZone::LeftLeg | HitZone::RightLeg),
            );
            let hit_dir_deg = relative_hit_dir_deg(attacker_pos, agent.position, agent.yaw_radians);
            if pve.killed {
                self.mark_creature_dead(creature_id, target_net_id, now_ms);
                if agent.kind == CreatureKind::Infected {
                    self.broadcast_infected_death_start(
                        server,
                        creature_id,
                        target_net_id,
                        target_oid,
                        0,
                        hit_dir_deg,
                        Some(agent.position),
                        Some(agent.yaw_radians),
                    );
                }
            } else if let Some(hit_react) = self.creature_ai.take_pending_hit_react(creature_id)
                && agent.kind == CreatureKind::Infected
            {
                let react_state = InfectedUpdateState {
                    movement_speed: 0.0,
                    movement_direction_deg: 0.0,
                    variations_stance: Some((creature_id % 4) as i32),
                    idle_state: Some(2),
                    commands: vec![InfectedAnimCommand {
                        command_id: if hit_react >= 2 {
                            INFECTED_CMD_HIT_HEAVY
                        } else {
                            INFECTED_CMD_HIT_LIGHT
                        },
                        int_param: infected_hit_zone_param(hit_zone),
                        float_param: hit_dir_deg,
                    }],
                    ..Default::default()
                };
                self.broadcast_creature_infected_update(
                    server,
                    target_net_id,
                    target_oid,
                    &react_state,
                    None,
                    Some(agent.position),
                    Some(agent.yaw_radians),
                    true,
                );
                self.creature_last_anim_state
                    .insert(creature_id, (0.0, now_ms));
                self.creature_last_transform_sync
                    .insert(creature_id, (agent.position, agent.yaw_radians, now_ms));
            }
            self.combat_events += 1;
            if pve.killed {
                self.kills_recorded += 1;
            } else {
                let _ = self.world_runtime.set_entity_health(
                    target_net_id,
                    pve.damage.global_health_level,
                    pve.damage.is_destroyed,
                    now_ms,
                );
            }
            self.broadcast_creature_health_update(
                server,
                target_net_id,
                target_oid,
                pve.damage.is_destroyed,
                pve.damage.global_health_level,
            );
            if pve.killed {
                self.emit_entity_kill_event(server, target_oid, attacker_oid, attacker_oid, is_headshot);
                let drop_classname = creature_drop_classname(agent.kind);
                if agent.kind == CreatureKind::Infected
                    && pve.loot_drop_eligible
                    && let Ok(drop_net_id) = self.world_runtime.spawn_world_object(
                        NetworkObjectSpec {
                            kind: EntityKind::Item,
                            shape: drop_classname.to_owned(),
                            position: target_pos,
                            orientation: [1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0],
                            scale: 1.0,
                            parent_net_id: None,
                            local: false,
                            initial_flags: 0,
                        },
                        now_ms,
                    )
                {
                    self.gameplay_rpc.register_ground_item(GroundItemEntry {
                        object_net_id: drop_net_id.raw(),
                        classname: drop_classname.to_owned(),
                        position: Vec3::new(target_pos[0], target_pos[1], target_pos[2]),
                        health01: 1.0,
                    });
                    self.world_runtime.set_item_wetness(drop_net_id, 0.0);
                    if let Some(drop_obj) = self.world_runtime.registry().get(drop_net_id)
                        && let Some(store) = self.world_store.as_mut()
                    {
                        self.ce_persisted_ids.insert(drop_net_id, drop_obj.object_id);
                        let _ = store.upsert(PersistedWorldObject {
                            object_id: drop_obj.object_id,
                            kind: WorldObjectKind::DynamicLoot,
                            classname: drop_classname.to_owned(),
                            position: target_pos,
                            yaw: 0.0,
                            health01: 1.0,
                            state_flags: 0,
                            payload: Vec::new(),
                        });
                        self.world_store_dirty = true;
                    }
                }
            }
            record(
                journal,
                Event {
                    stage: "combat_hit_resolved",
                    length: 0,
                    source,
                    sha256: None,
                    classification: Some("creature_hit"),
                    matched_header: Some(serde_json::json!({
                        "creature_id": creature_id,
                        "hit_zone": format!("{hit_zone:?}"),
                        "health_level": pve.damage.global_health_level,
                        "killed": pve.killed,
                    })),
                },
            );
            return Some(pve.damage);
        }

        if let Some(target_session) = self
            .sessions
            .values()
            .find(|s| s.world_net_id == Some(target_net_id))
            .map(|s| s.session)
        {
            let (target_uid, mut target_armor, target_god_mode) = self
                .sessions
                .get(&target_session)
                .map(|s| (s.uid.clone(), s.armor, s.god_mode))?;
            if target_god_mode {
                return None;
            }
            let pvp = self
                .gameplay_rpc
                .resolve_pvp_hit(
                    &mut self.enforce_mission,
                    attacker_uid,
                    &target_uid,
                    &mut target_armor,
                    req,
                )
                .ok()?;
            if let Some(target_mut) = self.sessions.get_mut(&target_session) {
                target_mut.armor = target_armor;
            }
            self.combat_events += 1;
            self.db_dirty = true;
            let _ = self.world_runtime.set_entity_health(
                target_net_id,
                pvp.damage.global_health_level,
                pvp.damage.is_destroyed,
                now_ms,
            );
            self.sync_session_vitals(server, target_session);
            if pvp.killed {
                self.finalize_player_death(
                    server,
                    target_session,
                    attacker_oid,
                    attacker_oid,
                    is_headshot,
                    now_ms,
                );
            }
            record(
                journal,
                Event {
                    stage: "combat_hit_resolved",
                    length: 0,
                    source,
                    sha256: None,
                    classification: Some("player_hit"),
                    matched_header: Some(serde_json::json!({
                        "target_oid": target_oid,
                        "hit_zone": format!("{hit_zone:?}"),
                        "health_level": pvp.damage.global_health_level,
                        "killed": pvp.killed,
                    })),
                },
            );
            return Some(pvp.damage);
        }

        if let Some(synth_uid) = self
            .synthetic_peers
            .iter()
            .find(|p| p.object_id == target_oid)
            .map(|p| p.uid.clone())
        {
            let mut armor = ArmorProfile::none();
            let pvp = self
                .gameplay_rpc
                .resolve_pvp_hit(
                    &mut self.enforce_mission,
                    attacker_uid,
                    &synth_uid,
                    &mut armor,
                    req,
                )
                .ok()?;
            self.combat_events += 1;
            let _ = self.world_runtime.set_entity_health(
                target_net_id,
                pvp.damage.global_health_level,
                pvp.damage.is_destroyed,
                now_ms,
            );
            if pvp.killed {
                self.kills_recorded += 1;
                self.emit_entity_kill_event(
                    server,
                    target_oid,
                    attacker_oid,
                    attacker_oid,
                    is_headshot,
                );
            }
            return Some(pvp.damage);
        }

        None
    }

    #[allow(clippy::too_many_arguments)]
    #[cfg_attr(not(test), allow(dead_code))]
    pub(super) fn resolve_player_raycast_or_melee<
        I: DatagramIo,
        N: ControlNotifier,
        A: MissAdmissionPolicy,
        C: ProcessedServices,
    >(
        &mut self,
        server: &mut ServerInputRuntime<I, N, A, C>,
        attacker_session: SessionId,
        origin: [f32; 3],
        forward: [f32; 3],
        ballistic: Option<BallisticProfile>,
        melee: Option<MeleeProfile>,
        max_range: f32,
        journal: &Journal,
    ) -> Option<HitDamageOutcome> {
        let attacker = self.sessions.get(&attacker_session)?.clone();
        let attacker_net_id = attacker.world_net_id;
        let attacker_oid = attacker.world_object_id.unwrap_or(0);
        let attacker_dpnid = attacker.dpnid.max(1) as u32;
        let attacker_alive = self
            .enforce_mission
            .player_sim(&attacker.uid)
            .is_some_and(|s| s.is_alive());

        let (hit_net_id, hit_oid, hit_zone, distance, hit_pos) = if ballistic.is_some() {
            let hit = closest_ray_entity_hit(
                self.world_runtime.spatial_grid(),
                self.world_runtime.registry(),
                origin,
                forward,
                max_range,
                attacker_net_id,
                &mut self.ray_hits_buf,
            )?;
            (
                hit.net_id,
                hit.object_id,
                hit_zone_from_combat(hit.hit_zone),
                hit.distance,
                hit.point,
            )
        } else if melee.is_some() {
            query_melee_cone_into(
                self.world_runtime.spatial_grid(),
                self.world_runtime.registry(),
                origin,
                forward,
                max_range,
                0.5,
                attacker_net_id,
                &mut self.melee_candidates_buf,
                &mut self.melee_hits_buf,
            );
            let hit = self.melee_hits_buf.first()?.clone();
            (
                hit.net_id,
                hit.object_id,
                hit_zone_from_combat(hit.hit_zone),
                hit.distance,
                hit.point,
            )
        } else {
            return None;
        };

        if self.static_building_colliders.segment_intersects_static(origin, hit_pos) {
            return None;
        }
        let seed = self.combat_events ^ attacker_oid ^ hit_oid;
        let target_id = hit_net_id.raw().min(u32::MAX as u64) as u32;
        let req = if let Some(profile) = ballistic {
            HitDamageRequest::from_ballistic(
                Some(attacker_dpnid),
                target_id,
                hit_zone,
                profile,
                distance,
                seed,
            )
        } else {
            HitDamageRequest::from_melee(
                Some(attacker_dpnid),
                target_id,
                hit_zone,
                DamageType::Melee,
                melee?,
                seed,
            )
        };

        self.validate_and_apply_combat_hit(
            server,
            u64::from(attacker_dpnid),
            Some(&attacker.uid),
            attacker_alive,
            attacker_net_id,
            attacker_oid,
            attacker.spawn_pos,
            hit_net_id,
            hit_oid,
            hit_pos,
            None,
            hit_zone,
            &req,
            attacker.source_addr,
            journal,
        )
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub(super) fn apply_player_consumable<
        I: DatagramIo,
        N: ControlNotifier,
        A: MissAdmissionPolicy,
        C: ProcessedServices,
    >(
        &mut self,
        server: &mut ServerInputRuntime<I, N, A, C>,
        session: SessionId,
        effect: ConsumableEffect,
    ) -> Option<ConsumableActionOutcome> {
        let (uid, spawn_pos) = self
            .sessions
            .get(&session)
            .map(|s| (s.uid.clone(), s.spawn_pos))?;
        let mut stomach = self.session_stomach.remove(&session).unwrap_or_default();
        let mut stamina_handler = self.session_stamina.remove(&session).unwrap_or_default();
        let outcome = {
            let Some(sim) = self.enforce_mission.player_sim_mut(&uid) else {
                self.session_stomach.insert(session, stomach);
                self.session_stamina.insert(session, stamina_handler);
                return None;
            };
            self.survival_engine.apply_consumable_with_stomach(
                &mut sim.vitals,
                &mut stomach,
                &mut stamina_handler,
                effect,
            )
        };
        let next_stamina = stamina_handler.stamina;
        self.session_stomach.insert(session, stomach);
        self.session_stamina.insert(session, stamina_handler);
        let now_ms = self.elapsed_ms();
        if let Some(sess_mut) = self.sessions.get_mut(&session) {
            sess_mut.stamina = next_stamina;
            if outcome.heat_source_ignited {
                sess_mut.near_heat_source = true;
                sess_mut.heat_source_until_ms =
                    now_ms.saturating_add((outcome.heat_duration_secs.max(1.0) * 1000.0) as u64);
            }
        }
        if outcome.heat_source_ignited {
            let nearby_fp = self.fireplaces.iter().find_map(|(&nid, _)| {
                let obj = self.world_runtime.registry().get(nid)?;
                let dx = obj.position[0] - spawn_pos[0];
                let dz = obj.position[2] - spawn_pos[2];
                (dx * dx + dz * dz <= 16.0).then_some(nid)
            });
            let fp_nid = nearby_fp.or_else(|| {
                let nid = self
                    .world_runtime
                    .spawn_world_object(
                        NetworkObjectSpec {
                            kind: EntityKind::Item,
                            shape: "Fireplace".to_owned(),
                            position: spawn_pos,
                            orientation: yaw_to_mat3(0.0),
                            scale: 1.0,
                            parent_net_id: None,
                            local: false,
                            initial_flags: 0,
                        },
                        now_ms,
                    )
                    .ok()?;
                let oid = self.world_runtime.registry().get(nid)?.object_id;
                let fp = FireplaceState::new(oid, spawn_pos);
                self.fireplaces.insert(nid, fp);
                Some(nid)
            });
            if let Some(nid) = fp_nid {
                if let Some(fp) = self.fireplaces.get_mut(&nid) {
                    fp.is_burning = true;
                    fp.fire_state = dayz_enforce::fireplace::FireplaceFireState::StartFire;
                    if fp.fuel_energy <= 0.0 {
                        fp.fuel_energy = outcome.heat_duration_secs.max(60.0);
                    }
                }
                self.save_fire(nid);
            }
        }
        self.db_dirty = true;
        self.mark_inventory_dirty(session);
        self.sync_session_vitals(server, session);
        Some(outcome)
    }

    fn flush_coalesce_chunk(
        scratch: &mut CoalesceScratch,
        cur_count: usize,
        batches_created: &mut u64,
    ) {
        if cur_count == 0 {
            return;
        }
        let start = scratch.slab.len();
        if cur_count == 1 {
            scratch.slab.extend_from_slice(&scratch.chunk);
            scratch.chunk.clear();
            scratch.ranges.push(start..scratch.slab.len());
            return;
        }
        // `MSG_MESSAGES_BATCH = 3` (1-byte ULEB128) + ULEB128(cur_count) + concatenated framed items.
        scratch.slab.push(MSG_MESSAGES_BATCH as u8);
        let mut n = cur_count as u64;
        loop {
            let mut byte = (n & 0x7f) as u8;
            n >>= 7;
            if n != 0 {
                byte |= 0x80;
            }
            scratch.slab.push(byte);
            if n == 0 {
                break;
            }
        }
        scratch.slab.extend_from_slice(&scratch.chunk);
        scratch.chunk.clear();
        scratch.ranges.push(start..scratch.slab.len());
        *batches_created += 1;
    }

    fn coalesce_items_into_scratch<'a>(
        items: impl Iterator<Item = &'a [u8]>,
        mtu: usize,
        scratch: &mut CoalesceScratch,
    ) -> Result<u64, ()> {
        const MAX_BATCH_ITEMS: usize = 256;
        if mtu == 0 {
            return Err(());
        }
        scratch.slab.clear();
        scratch.ranges.clear();
        scratch.chunk.clear();
        let mut cur_count = 0usize;
        let mut batches_created = 0u64;

        let uleb_len = |mut v: u64| -> usize {
            let mut len = 1usize;
            while v >= 0x80 {
                v >>= 7;
                len += 1;
            }
            len
        };

        for item in items {
            if item.is_empty() {
                return Err(());
            }
            if item.first() == Some(&(MSG_MESSAGES_BATCH as u8)) {
                Self::flush_coalesce_chunk(scratch, cur_count, &mut batches_created);
                cur_count = 0;
                let start = scratch.slab.len();
                scratch.slab.extend_from_slice(item);
                scratch.ranges.push(start..scratch.slab.len());
                batches_created += 1;
                continue;
            }
            if cur_count == 0 {
                scratch.chunk.extend_from_slice(item);
                cur_count = 1;
                continue;
            }
            let next_count = cur_count + 1;
            let batch_len = 1 + uleb_len(next_count as u64) + scratch.chunk.len() + item.len();
            if next_count <= MAX_BATCH_ITEMS && batch_len <= mtu {
                scratch.chunk.extend_from_slice(item);
                cur_count = next_count;
            } else {
                Self::flush_coalesce_chunk(scratch, cur_count, &mut batches_created);
                scratch.chunk.extend_from_slice(item);
                cur_count = 1;
            }
        }
        Self::flush_coalesce_chunk(scratch, cur_count, &mut batches_created);
        Ok(batches_created)
    }

    fn dispatch_coalesced_scratch<
        I: DatagramIo,
        N: ControlNotifier,
        A: MissAdmissionPolicy,
        C: ProcessedServices,
    >(
        scratch: &CoalesceScratch,
        server: &mut ServerInputRuntime<I, N, A, C>,
        session: SessionId,
        reliable: bool,
    ) -> (u64, u64) {
        let count = scratch.ranges.len();
        if count == 0 {
            return (0, 0);
        }
        const STACK_MAX: usize = 32;
        if count <= STACK_MAX {
            let mut slices: [&[u8]; STACK_MAX] = [&[]; STACK_MAX];
            for (i, r) in scratch.ranges.iter().enumerate() {
                slices[i] = &scratch.slab[r.clone()];
            }
            let batch = &slices[..count];
            let res = if reliable {
                server.send_reliable_game_messages_batch(session, batch)
            } else {
                server.send_unreliable_game_messages_batch(session, batch)
            };
            match res {
                Ok(wire_bytes) => (count as u64, wire_bytes as u64),
                Err(_) => (0, 0),
            }
        } else {
            let batch: Vec<&[u8]> = scratch
                .ranges
                .iter()
                .map(|r| &scratch.slab[r.clone()])
                .collect();
            let res = if reliable {
                server.send_reliable_game_messages_batch(session, &batch)
            } else {
                server.send_unreliable_game_messages_batch(session, &batch)
            };
            match res {
                Ok(wire_bytes) => (count as u64, wire_bytes as u64),
                Err(_) => (0, 0),
            }
        }
    }

    fn send_coalesced_stream_into<
        I: DatagramIo,
        N: ControlNotifier,
        A: MissAdmissionPolicy,
        C: ProcessedServices,
    >(
        scratch: &mut CoalesceScratch,
        batches_coalesced: &mut u64,
        server: &mut ServerInputRuntime<I, N, A, C>,
        session: SessionId,
        framed: &[Vec<u8>],
        mtu: usize,
        reliable: bool,
    ) -> (u64, u64) {
        if framed.is_empty() {
            return (0, 0);
        }
        if framed.len() == 1 {
            let res = if reliable {
                server.send_reliable_game_message(session, &framed[0])
            } else {
                server.send_unreliable_game_message(session, &framed[0])
            };
            return match res {
                Ok(wire_bytes) => (1, wire_bytes as u64),
                Err(_) => (0, 0),
            };
        }
        if let Ok(batches_created) =
            Self::coalesce_items_into_scratch(framed.iter().map(Vec::as_slice), mtu, scratch)
        {
            *batches_coalesced += batches_created;
            Self::dispatch_coalesced_scratch(scratch, server, session, reliable)
        } else {
            let res = if reliable {
                server.send_reliable_game_messages_batch(session, framed)
            } else {
                server.send_unreliable_game_messages_batch(session, framed)
            };
            match res {
                Ok(wire_bytes) => (framed.len() as u64, wire_bytes as u64),
                Err(_) => (0, 0),
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn send_coalesced_slab_ranges<
        I: DatagramIo,
        N: ControlNotifier,
        A: MissAdmissionPolicy,
        C: ProcessedServices,
    >(
        scratch: &mut CoalesceScratch,
        batches_coalesced: &mut u64,
        server: &mut ServerInputRuntime<I, N, A, C>,
        session: SessionId,
        pkt_slab: &[u8],
        ranges: &[Range<usize>],
        mtu: usize,
        reliable: bool,
    ) -> (u64, u64) {
        if ranges.is_empty() {
            return (0, 0);
        }
        if ranges.len() == 1 {
            let pkt = &pkt_slab[ranges[0].clone()];
            let res = if reliable {
                server.send_reliable_game_message(session, pkt)
            } else {
                server.send_unreliable_game_message(session, pkt)
            };
            return match res {
                Ok(wire_bytes) => (1, wire_bytes as u64),
                Err(_) => (0, 0),
            };
        }
        if let Ok(batches_created) = Self::coalesce_items_into_scratch(
            ranges.iter().map(|r| &pkt_slab[r.clone()]),
            mtu,
            scratch,
        ) {
            *batches_coalesced += batches_created;
            Self::dispatch_coalesced_scratch(scratch, server, session, reliable)
        } else {
            let mut total_wire = 0u64;
            let mut total_pkts = 0u64;
            for r in ranges {
                let pkt = &pkt_slab[r.clone()];
                let res = if reliable {
                    server.send_reliable_game_message(session, pkt)
                } else {
                    server.send_unreliable_game_message(session, pkt)
                };
                if let Ok(w) = res {
                    total_pkts += 1;
                    total_wire += w as u64;
                }
            }
            (total_pkts, total_wire)
        }
    }

    fn send_weather_init_if_needed<
        I: DatagramIo,
        N: ControlNotifier,
        A: MissAdmissionPolicy,
        C: ProcessedServices,
    >(
        &mut self,
        server: &mut ServerInputRuntime<I, N, A, C>,
        session: SessionId,
        journal: &Journal,
    ) {
        if !self.environment_sync_enabled {
            return;
        }
        let Some(dpnid) = self
            .sessions
            .get(&session)
            .filter(|s| !s.weather_init_sent)
            .map(|s| s.dpnid)
        else {
            return;
        };
        let msg = build_weather_init_msg(dpnid, &self.weather_config, &self.environment);
        if let Ok(pkt) = ReplicationMessage::WeatherInit(Box::new(msg)).encode_framed()
            && server.send_reliable_game_message(session, &pkt).is_ok()
        {
            if let Some(sess) = self.sessions.get_mut(&session) {
                sess.weather_init_sent = true;
            }
            record(
                journal,
                Event {
                    stage: "weather_init_sent",
                    length: pkt.len(),
                    source: None,
                    sha256: None,
                    classification: Some("weather_init_123"),
                    matched_header: None,
                },
            );
        }
    }

    pub(super) fn tick_world<
        I: DatagramIo,
        N: ControlNotifier,
        A: MissAdmissionPolicy + RetireCommittedAdmission,
        C: ProcessedServices,
    >(
        &mut self,
        server: &mut ServerInputRuntime<I, N, A, C>,
        dt_ms: u64,
        journal: &Journal,
    ) {
        self.tick_world_at(server, dt_ms, journal, self.elapsed_ms());
    }

    pub(super) fn tick_world_at<
        I: DatagramIo,
        N: ControlNotifier,
        A: MissAdmissionPolicy + RetireCommittedAdmission,
        C: ProcessedServices,
    >(
        &mut self,
        server: &mut ServerInputRuntime<I, N, A, C>,
        dt_ms: u64,
        journal: &Journal,
        now_ms: u64,
    ) {
        self.tick_throws(now_ms);
        if now_ms >= self.next_door_sync_ms && !self.static_door_states.is_empty() {
            self.next_door_sync_ms = now_ms + 500;
            let ready: Vec<_> = self.sessions.values().filter(|s| s.client_state >= 9)
                .map(|s| s.session).collect();
            for sid in ready {
                self.sync_static_doors_for_session(server, sid);
            }
        }
        let now_secs = (now_ms as f64) / 1000.0;

        // 1. Fail-closed PBO verification timeouts (zero allocation in common idle case).
        if !self.pbo_verifiers.is_empty() {
            self.timed_out_buf.clear();
            let mut last_reject: Option<(u32, String)> = None;
            for (&session, verifier) in &mut self.pbo_verifiers {
                if let Some(step) = verifier.poll_timeout(now_ms) {
                    for frame in &step.outbound_frames {
                        let _ = server.send_reliable_game_message(session, frame);
                    }
                    if let Some(PboSessionVerdict::Rejected { code, reason, .. }) = step.verdict {
                        self.pbo_verifications_rejected += 1;
                        last_reject = Some((code, reason));
                        self.timed_out_buf.push((session, code));
                    }
                }
            }
            if let Some((code, reason)) = last_reject {
                self.record_pbo_rejection(code, reason);
            }
            for i in 0..self.timed_out_buf.len() {
                let (session, code) = self.timed_out_buf[i];
                if !server.is_session_admitted(session)
                    && let Some(req) = server.active_auth_request_details(session)
                {
                    let _ = server.apply_content_verdict(ContentVerdictEvent {
                        session: req.session,
                        local_key: req.local_key,
                        expected_steam_id: req.expected_steam_id,
                        request_id: req.request_id,
                        verdict: ContentVerdict::Rejected { code },
                    });
                }
                eprintln!(
                    "[stage4] pbo_verification_timeout session={session:?} code={code}"
                );
                record(
                    journal,
                    Event {
                        stage: "pbo_verification_timeout",
                        length: 0,
                        source: None,
                        sha256: None,
                        classification: Some("pbo_timeout_rejected"),
                        matched_header: Some(serde_json::json!({ "code": code })),
                    },
                );
                let _ = server.disconnect(session);
                self.on_session_disconnected(session);
            }
        }

        // 2. Periodic ServerTime(85) (initial = false) every 15000ms for active peers + ping tracking / maxPing kick.
        self.timed_out_buf.clear();
        for sess in self.sessions.values_mut() {
            if let Some(rtt_ms) = server.session_rtt_ms(sess.session) {
                sess.ping_ms = rtt_ms;
            }
            if self.max_ping_ms > 0
                && sess.client_state >= 9
                && now_ms >= sess.joined_at_ms.saturating_add(30_000)
            {
                if sess.ping_ms > self.max_ping_ms {
                    let started = *sess.high_ping_since_ms.get_or_insert(now_ms);
                    if now_ms.saturating_sub(started) >= 15_000 {
                        self.timed_out_buf.push((sess.session, sess.ping_ms));
                    }
                } else {
                    sess.high_ping_since_ms = None;
                }
            } else {
                sess.high_ping_since_ms = None;
            }
            if sess.client_state >= 9
                && now_ms.saturating_sub(sess.last_server_time_ms) >= SERVER_TIME_CADENCE_MS
            {
                sess.last_server_time_ms = now_ms;
                let st = build_server_time_msg(now_ms, false);
                if let Ok(bytes) = st.encode() {
                    let _ = server.send_reliable_game_message(sess.session, &bytes);
                }
            }
        }
        for i in 0..self.timed_out_buf.len() {
            let (session, ping_ms) = self.timed_out_buf[i];
            record(
                journal,
                Event {
                    stage: "max_ping_kick",
                    length: 0,
                    source: None,
                    sha256: None,
                    classification: Some("sustained_high_ping"),
                    matched_header: Some(serde_json::json!({
                        "ping_ms": ping_ms,
                        "max_ping_ms": self.max_ping_ms,
                    })),
                },
            );
            let _ = server.disconnect(session);
            self.on_session_disconnected(session);
        }

        // Sweep expired dead player corpses.
        if !self.dead_player_corpses.is_empty() {
            let mut idx = 0usize;
            while idx < self.dead_player_corpses.len() {
                let (corpse_nid, expires_at) = self.dead_player_corpses[idx];
                if now_ms >= expires_at {
                    self.dead_player_corpses.swap_remove(idx);
                    self.despawn_and_broadcast_delete(server, corpse_nid, None);
                    self.force_replication_refresh = true;
                } else {
                    idx += 1;
                }
            }
        }

        // 2b. Advance WorldEnvironment clock/weather and emit coalesced deltas if dirty.
        self.environment.step((dt_ms as f64) / 1000.0);

        // 2b-enforce. Advance scheduled Enforce VM CallLater timers and optional OnUpdate hook.
        let vm_tick_hits = mod_loader::tick_mod_vm(
            &self.enforce_program,
            &mut self.enforce_vm,
            &mut self.enforce_ctx,
            dt_ms,
            self.has_enforce_on_update,
        );
        if vm_tick_hits > 0 {
            self.enforce_hooks_executed += vm_tick_hits;
            mod_loader::sync_vm_registered_rpcs(
                &self.enforce_vm,
                &self.enforce_ctx,
                &mut self.mod_rpc_router,
            );
        }
        if self.environment_sync_enabled
            && !self.sessions.is_empty()
            && let Some(snap) = self.environment.take_dirty_snapshot()
        {
            let packets = build_environment_delta_packets(
                &self.weather_config,
                &snap,
                &mut self.weather_pkt_scratch,
            );
            if !packets.is_empty() {
                self.batches_coalesced += count_coalesced_batch_packets(&packets);
                for sess in self.sessions.values() {
                    if sess.client_state >= 7 {
                        let _ = server.send_reliable_game_messages_batch(sess.session, &packets);
                    }
                }
            }
        }

        // 2b-bis. Step synthetic companion peers before CreatureAiWorld so any creature killed
        // in this tick does not emit a stale Chase UpdateDayZCreatureAIIncremental(58) first.
        self.step_synthetic_companions(server, now_ms, dt_ms, journal);

        // 2c. Step CreatureAiWorld (`tick_ai_parallel`) at fixed 20.0 Hz (`50ms`) without cumulative drift
        // so retail client `AnimNetSync` (`lod=0 -> 0.05s`) never starves its interpolation FIFO.
        if self.ai_ticks == 0 {
            let ai_dt_secs = ((dt_ms.max(AI_TICK_INTERVAL_MS) as f32) / 1000.0).clamp(0.01, 0.25);
            self.last_ai_tick_ms = now_ms;
            self.step_creature_ai(server, now_ms, ai_dt_secs, journal);
            self.step_vehicles(server, now_ms);
        } else if now_ms.saturating_sub(self.last_ai_tick_ms) >= AI_TICK_INTERVAL_MS {
            let behind_ms = now_ms.saturating_sub(self.last_ai_tick_ms);
            let ai_dt_secs = if behind_ms > AI_TICK_INTERVAL_MS * 4 {
                self.last_ai_tick_ms = now_ms;
                ((behind_ms as f32) / 1000.0).clamp(0.01, 0.25)
            } else {
                self.last_ai_tick_ms = self.last_ai_tick_ms.saturating_add(AI_TICK_INTERVAL_MS);
                (AI_TICK_INTERVAL_MS as f32) / 1000.0
            };
            self.step_creature_ai(server, now_ms, ai_dt_secs, journal);
            self.step_vehicles(server, now_ms);
        }

        // 2d. Step SurvivalEngine metabolism, bleeding, stamina, and thermal stress at 5 Hz.
        if now_ms.saturating_sub(self.last_survival_tick_ms) >= SURVIVAL_TICK_INTERVAL_MS
            || self.last_survival_tick_ms == 0
        {
            let surv_dt_ms = if self.last_survival_tick_ms == 0 {
                dt_ms.max(SURVIVAL_TICK_INTERVAL_MS)
            } else {
                now_ms.saturating_sub(self.last_survival_tick_ms)
            };
            let surv_dt_secs = ((surv_dt_ms as f32) / 1000.0).clamp(0.05, 1.0);
            self.last_survival_tick_ms = now_ms;
            self.step_survival(server, now_ms, surv_dt_secs, journal);
            self.tick_field(now_ms);
            self.tick_continuous_actions(server, now_ms);
            self.tick_combat_traps(server, now_ms, journal);
            self.tick_armed_explosives(server, now_ms, journal);
        }

        // Periodic 60s Central Economy ground loot lifetime expiry + restock below `min`.
        if now_ms.saturating_sub(self.last_ce_restock_ms) >= CE_RESTOCK_INTERVAL_MS {
            if self.mission_economy.global("WorldWetTempUpdate", 1.0) > 0.0 {
                self.weather_ground_loot(
                    self.environment.weather().rain,
                    (now_ms - self.last_ce_restock_ms) as f32 / 1000.0,
                );
            }
            self.last_ce_restock_ms = now_ms;
            let player_positions: Vec<[f32; 3]> = self
                .sessions
                .values()
                .filter(|s| s.client_state >= 9)
                .map(|s| s.spawn_pos)
                .collect();
            if let Some(spawner) = self.ce_loot_spawner.as_mut() {
                let (expired, restocked) = spawner.restock_with_avoidance(
                    &mut self.world_runtime,
                    &player_positions,
                    self.mission_economy.global("LootSpawnAvoidance", 35.0),
                    self.mission_economy.global("CleanupAvoidance", 35.0),
                    now_ms,
                );
                self.ce_expired_total += expired as u64;
                self.ce_restocked_total += restocked as u64;
                let removed = spawner.removed_ids().to_vec();
                let fresh: Vec<_> = spawner.active_ids().rev().take(restocked).collect();
                for id in removed {
                    self.forget_ce_item(id);
                }
                for id in fresh {
                    self.initialize_ce_item(id, now_ms);
                }
                if restocked > 0 || expired > 0 {
                    self.force_replication_refresh = true;
                }
            }
        }
        if now_ms.saturating_sub(self.last_dynamic_event_tick_ms) >= 5_000 {
            self.last_dynamic_event_tick_ms = now_ms;
            let event_changes = self.tick_dynamic_events_changes(now_ms);
            let active_sids: Vec<SessionId> = self
                .sessions
                .values()
                .filter(|s| s.client_state >= 9)
                .map(|s| s.session)
                .collect();
            for pos @ [x, _, z] in event_changes.warnings {
                self.broadcast_system_chat(
                    server,
                    "Server",
                    &format!(
                        "Artillery warning near {x:.0}, {z:.0}. Leave the area within {} seconds.",
                        dayz_bootstrap::ce_events::STRIKE_WARNING_SECS
                    ),
                );
                if let Ok(pkt) =
                    ReplicationMessage::ScriptRPC(ScriptRpcMsg::sound_artillery(pos))
                        .encode_framed()
                {
                    for &sid in &active_sids {
                        let _ = server.send_reliable_game_message(sid, &pkt);
                    }
                }
            }
            for pos in event_changes.heli_crashes {
                if let Ok(pkt) =
                    ReplicationMessage::ScriptRPC(ScriptRpcMsg::sound_helicrash(pos, 0))
                        .encode_framed()
                {
                    for &sid in &active_sids {
                        let _ = server.send_reliable_game_message(sid, &pkt);
                    }
                }
            }
            for pos in event_changes.contaminations {
                if let Ok(pkt) =
                    ReplicationMessage::ScriptRPC(ScriptRpcMsg::sound_contamination(pos))
                        .encode_framed()
                {
                    for &sid in &active_sids {
                        let _ = server.send_reliable_game_message(sid, &pkt);
                    }
                }
            }
        }

        // 2e. Mtime-gated 2s hot-reload of ban.txt / whitelist.txt + active session ban enforcement.
        if now_ms.saturating_sub(self.last_acl_check_ms) >= ACL_POLL_INTERVAL_MS {
            self.last_acl_check_ms = now_ms;
            if let Ok(true) = self.access_control.reload_if_changed() {
                self.enforce_bans_on_connected_peers(server, journal);
            }
        }

        // 2f. Evaluate scheduled db/messages.xml broadcasts and shutdown deadlines.
        self.scheduled_buf.clear();
        self.message_scheduler
            .tick(now_ms, &self.server_name, &mut self.scheduled_buf);
        if !self.scheduled_buf.is_empty() {
            for idx in 0..self.scheduled_buf.len() {
                let text = self.scheduled_buf[idx].text.clone();
                let shutdown_due = self.scheduled_buf[idx].shutdown_due;
                if !text.is_empty() && !self.sessions.is_empty() {
                    self.broadcast_system_chat(server, "Server", &text);
                    self.scheduled_messages_sent += 1;
                    record(
                        journal,
                        Event {
                            stage: "scheduled_message_sent",
                            length: text.len(),
                            source: None,
                            sha256: None,
                            classification: Some("messages_xml_broadcast"),
                            matched_header: None,
                        },
                    );
                }
                if shutdown_due && self.shutdown_requested_reason.is_none() {
                    self.shutdown_requested_reason = Some("messages_xml_deadline".to_owned());
                    let mission_target = self.mission_name.clone();
                    self.admin_audit.record(
                        now_ms,
                        AdminActionKind::Shutdown,
                        "scheduler",
                        Some(mission_target.as_str()),
                        None,
                        "scheduled deadline reached",
                    );
                }
            }
        }

        // 3. Advance mission logout countdowns and flush expired logouts & world objects non-blockingly.
        let any_logout_pending = self.sessions.values().any(|s| s.logout_pending);
        if any_logout_pending {
            let mut logout_sids = core::mem::take(&mut self.auth_sessions_buf);
            logout_sids.clear();
            for (&sid, sess) in &self.sessions {
                if sess.logout_pending && sess.inventory_dirty {
                    logout_sids.push(sid);
                }
            }
            for &sid in &logout_sids {
                self.sync_player_inventory_to_sim(sid);
            }
            logout_sids.clear();
            self.auth_sessions_buf = logout_sids;
        }
        let db_flush_due = self.players_db.as_ref().is_some_and(|db| {
            (self.db_dirty || db.is_dirty())
                && now_ms.saturating_sub(self.last_db_flush_ms) >= DB_FLUSH_CADENCE_MS
        });
        let world_store_flush_due = self.world_store.is_some()
            && now_ms.saturating_sub(self.last_world_store_flush_ms) >= DB_FLUSH_CADENCE_MS;
        let persist_start = (any_logout_pending || db_flush_due || world_store_flush_due)
            .then(Instant::now);
        let mut did_persist_work = false;
        if db_flush_due {
            self.sync_dirty_player_inventories_to_sim();
        }
        if let Some(db) = self.players_db.as_mut() {
            if let Ok(flushed) = self.gameplay_rpc.tick_logouts(
                &mut self.enforce_mission,
                (dt_ms as f32) / 1000.0,
                db,
                DEFAULT_SCRIPT_VERSION,
            ) && !flushed.is_empty()
            {
                did_persist_work = true;
                for done in flushed {
                    if let Some(session) = self.uid_to_session.remove(&done.uid) {
                        let _ = server.disconnect_after_output(session, 0);
                        self.session_stomach.remove(&session);
                        self.session_stamina.remove(&session);
                        self.session_stamina_sync_state.remove(&session);
                        self.session_hands_item.remove(&session);
                        self.recent_firearm_shots.remove(&session);
                        self.session_creature_lod.remove(&session);
                        self.session_creature_synced.remove(&session);
                        self.field.roasting.remove(&session);
                        if let Some(old) = self.sessions.remove(&session) {
                            if let Some(p_oid) = old.world_object_id {
                                self.object_id_to_dpnid.remove(&p_oid);
                                if let Some((veh_net_id, seat_idx)) =
                                    self.player_vehicle_seat.remove(&p_oid)
                                    && let Some(v) = self.vehicles.get_mut(&veh_net_id)
                                {
                                    v.remove_occupant(p_oid);
                                    if seat_idx == 0 {
                                        self.vehicle_driver_inputs.remove(&veh_net_id);
                                        v.stop_engine();
                                    }
                                }
                            }
                            let dpnid_u32 = old.dpnid.max(1) as u32;
                            self.dpnid_to_session.remove(&dpnid_u32);
                            if let Some(addr) = old.source_addr {
                                self.addr_to_dpnid.remove(&addr);
                            }
                            self.dpnid_to_addr.remove(&dpnid_u32);
                            self.movement_validator.remove_player(u64::from(dpnid_u32));
                            self.combat_validator.remove_attacker(
                                old.world_net_id.map_or(u64::from(dpnid_u32), |id| id.raw()),
                            );
                            self.von_relay.unregister_peer(dpnid_u32);
                            let _ = self.world_runtime.unregister_client(dpnid_u32);
                            self.force_replication_refresh = true;
                        }
                        if let Some(be) = self.battleye.as_mut() {
                            be.remove(session);
                        }
                        self.pending_pbo_spawn.remove(&session);
                        self.pbo_verifiers.remove(&session);
                        self.db_dirty = true;
                    }
                }
            }
            if (self.db_dirty || db.is_dirty())
                && now_ms.saturating_sub(self.last_db_flush_ms) >= DB_FLUSH_CADENCE_MS
            {
                did_persist_work = true;
                for sess in self.sessions.values() {
                    if sess.client_state >= 9 {
                        let _ = self.enforce_mission.save_player_to_db(
                            &sess.uid,
                            db,
                            DEFAULT_SCRIPT_VERSION,
                        );
                    }
                }
                db.submit_if_dirty();
                self.db_dirty = false;
                self.last_db_flush_ms = now_ms;
            }
        } else {
            let _ = self.enforce_mission.on_update((dt_ms as f32) / 1000.0);
        }

        if world_store_flush_due {
            self.checkpoint_camp();
        }
        if let Some(store) = self.world_store.as_mut()
            && (self.world_store_dirty || store.is_dirty())
            && now_ms.saturating_sub(self.last_world_store_flush_ms) >= DB_FLUSH_CADENCE_MS
        {
            did_persist_work = true;
            let _ = store.submit_if_dirty();
            self.world_objects_persisted = store.len() as u64;
            self.world_store_dirty = false;
            self.last_world_store_flush_ms = now_ms;
        }
        if did_persist_work && let Some(started) = persist_start {
            let us = started.elapsed().as_micros().min(u64::MAX as u128) as u64;
            self.persistence_timing.record_us(us);
        }

        // 4. Multi-client NetworkBubble replication tick (parallel >= 16 clients) + MTU coalescing.
        let force_refresh = core::mem::take(&mut self.force_replication_refresh);
        if !self.sessions.is_empty() {
            let mut batches = core::mem::take(&mut self.replication_batches_buf);
            let rep_start = Instant::now();
            let rep_ok = self
                .world_runtime
                .tick_replication_parallel_into(now_secs, force_refresh, &mut batches)
                .is_ok();
            let rep_us = rep_start.elapsed().as_micros().min(u64::MAX as u128) as u64;
            self.replication_tick_timing.record_us(rep_us);
            if rep_ok {
                self.dispatch_replication_batches(server, &mut batches, 9, true);
            }
            self.replication_batches_buf = batches;
        }
    }

    #[inline]
    fn radio_freq_khz_for_channel(ch: u8) -> u32 {
        87_800 + u32::from(ch) * 1_000
    }

    #[inline]
    fn is_radio_or_broadcaster_shape(shape: &str) -> bool {
        shape.eq_ignore_ascii_case("PersonalRadio")
            || shape.eq_ignore_ascii_case("BaseRadio")
            || shape.eq_ignore_ascii_case("PASBroadcaster")
            || dayz_world::replication_wire::is_radio_item_class(shape)
    }

    fn session_voice_device(&self, sid: SessionId) -> VoiceDevice {
        let Some(sess) = self.sessions.get(&sid) else {
            return VoiceDevice::None;
        };
        if let Some(item) = self
            .session_hands_item
            .get(&sid)
            .and_then(|oid| self.world_runtime.registry().get_by_object_id(*oid))
            .filter(|o| o.is_active() && !o.is_destroyed)
            && let Some(power) = self
                .active_energy_items
                .get(&item.net_id)
                .filter(|p| p.switched_on && p.energy_remaining > 0.0)
        {
            if item.shape.eq_ignore_ascii_case("Megaphone")
                && sess.raised_megaphone == Some(item.object_id)
            {
                return VoiceDevice::Megaphone;
            }
            if Self::is_radio_or_broadcaster_shape(&item.shape) {
                return VoiceDevice::Radio(power.radio_channel);
            }
        }
        let player_nid = sess.world_net_id;
        let player_pos = sess.spawn_pos;
        for (&item_nid, power) in &self.active_energy_items {
            if !power.switched_on || power.energy_remaining <= 0.0 {
                continue;
            }
            let Some(item) = self
                .world_runtime
                .registry()
                .get(item_nid)
                .filter(|o| o.is_active() && !o.is_destroyed)
            else {
                continue;
            };
            if !Self::is_radio_or_broadcaster_shape(&item.shape) {
                continue;
            }
            let carried_by_player = player_nid.is_some_and(|pnid| {
                self.root_entity_of(item_nid)
                    .is_some_and(|(root, _, _)| root == pnid)
            });
            let near_station = (item.shape.eq_ignore_ascii_case("BaseRadio")
                || item.shape.eq_ignore_ascii_case("PASBroadcaster"))
                && {
                    let dx = item.position[0] - player_pos[0];
                    let dy = item.position[1] - player_pos[1];
                    let dz = item.position[2] - player_pos[2];
                    (dx * dx + dy * dy + dz * dz) <= 25.0
                };
            if carried_by_player || near_station {
                return VoiceDevice::Radio(power.radio_channel);
            }
        }
        VoiceDevice::None
    }

    #[cfg(test)]
    pub(super) fn code_lock(&self, oid: u64) -> Option<&CombinationLockState> {
        self.field.codes.get(&oid)
    }

    #[cfg(test)]
    pub(super) fn insert_code_lock(&mut self, oid: u64, lock: CombinationLockState) {
        self.field.codes.insert(oid, lock);
    }

    pub(super) fn sync_session_radio_freq(&mut self, session: SessionId) {
        let Some(dpnid) = self
            .sessions
            .get(&session)
            .map(|s| s.dpnid.max(1) as u32)
        else {
            return;
        };
        let freq_khz = match self.session_voice_device(session) {
            VoiceDevice::Radio(ch) => Some(Self::radio_freq_khz_for_channel(ch)),
            _ => None,
        };
        let _ = self.von_relay.set_peer_radio_freq(dpnid, freq_khz);
    }

    fn route_player_speech(
        &mut self,
        session: SessionId,
        frame: &VonVoiceFrame<'_>,
        now_us: u64,
    ) -> VonRouteOutcome {
        self.von_recipients_buf.clear();
        let Some(sender) = self.sessions.get(&session) else {
            return VonRouteOutcome::UnknownSender;
        };
        let sender_uid = sender.uid.clone();
        let sender_voice_level = sender.voice_level;
        let sender_device = self.session_voice_device(session);
        let mut steam_buf = [0u8; 20];
        let steam_str: &str = {
            let mut v = sender.steam_id;
            let mut pos = steam_buf.len();
            if v == 0 {
                pos -= 1;
                steam_buf[pos] = b'0';
            } else {
                while v > 0 {
                    pos -= 1;
                    steam_buf[pos] = b'0' + (v % 10) as u8;
                    v /= 10;
                }
            }
            std::str::from_utf8(&steam_buf[pos..]).unwrap_or("")
        };
        let mut eligible_peers: Vec<(u32, VoiceDevice)> = Vec::new();
        for (&dpnid, &sid) in &self.dpnid_to_session {
            let Some(peer) = self.sessions.get(&sid) else {
                continue;
            };
            if peer.von_muted
                || peer.blocked_ids.contains(sender_uid.as_str())
                || peer.muted_ids.contains(sender_uid.as_str())
                || peer.blocked_ids.contains(steam_str)
                || peer.muted_ids.contains(steam_str)
            {
                continue;
            }
            eligible_peers.push((dpnid, self.session_voice_device(sid)));
        }
        self.von_relay.route_speech(
            frame,
            now_us,
            sender_voice_level,
            sender_device,
            |dpnid| {
                eligible_peers
                    .iter()
                    .find(|(d, _)| *d == dpnid)
                    .map(|(_, dev)| *dev)
            },
            &mut self.von_recipients_buf,
        )
    }

    fn handle_inbound_von_payload<
        I: DatagramIo,
        N: ControlNotifier,
        A: MissAdmissionPolicy + RetireCommittedAdmission,
        C: ProcessedServices,
    >(
        &mut self,
        server: &mut ServerInputRuntime<I, N, A, C>,
        session_hint: Option<SessionId>,
        source: SocketAddr,
        body: &[u8],
        bridge: Option<&Rc<RefCell<VonBridge>>>,
        journal: &Journal,
    ) {
        if body.get(0..4).is_some_and(|b| {
            u32::from_le_bytes([b[0], b[1], b[2], b[3]]) == VON_CHANNEL_ACK_MAGIC
        }) {
            return;
        }
        let Some((sender_dpnid, sender_sess)) = (match session_hint {
            Some(sid) => self
                .sessions
                .get(&sid)
                .map(|s| (s.dpnid.max(1) as u32, sid)),
            None => {
                let Some(&dpnid) = self.addr_to_dpnid.get(&source) else {
                    return;
                };
                let Some(&sid) = self.dpnid_to_session.get(&dpnid) else {
                    return;
                };
                Some((dpnid, sid))
            }
        }) else {
            return;
        };
        if !self.protection_ready(sender_sess) {
            return;
        }
        let now_us = self.elapsed_us();
        if let Ok(mut vc) = VonClientVoiceData::decode(body) {
            if vc.dpnid != 0 && vc.dpnid != sender_dpnid {
                return;
            }
            vc.dpnid = sender_dpnid;
            let quality = self.von_relay.config().normalized_codec_quality() as u8;
            let sender_device = self.session_voice_device(sender_sess);
            let channel = match sender_device {
                VoiceDevice::Radio(ch) => VonChannel::Radio {
                    freq_khz: Self::radio_freq_khz_for_channel(ch),
                },
                _ => VonChannel::Direct,
            };
            let is_radio = matches!(sender_device, VoiceDevice::Radio(_));
            let speaker_flags = i8::from(is_radio);
            let listener_channel_flags = u8::from(is_radio);
            let frame = VonVoiceFrame::new(
                sender_dpnid,
                channel,
                self.von_tx_seq,
                quality,
                vc.opus_payload,
            );
            let outcome = self.route_player_speech(sender_sess, &frame, now_us);
            if matches!(outcome, VonRouteOutcome::Relayed { .. })
                && vc
                    .encode_server_retransmit_into(
                        speaker_flags,
                        listener_channel_flags,
                        None,
                        &mut self.von_inner_buf,
                    )
                    .is_ok()
            {
                let seq = self.von_tx_seq;
                self.von_tx_seq = self.von_tx_seq.wrapping_add(1).max(1);
                if let Some(bridge) = bridge {
                    let mut prepared_ok = false;
                    if let Some(pkt) = self.von_packet_buf.as_mut() {
                        pkt.reset_header();
                        pkt.apply_outbound_flags(0, FLAG_VON_VOICE);
                        pkt.set_outbound_channel_state(
                            seq,
                            0,
                            u64::from(now_us as u32) << 32,
                        );
                        if pkt.set_outbound_payload(&self.von_inner_buf).is_ok()
                            && let Ok(prepared) = PlainPeerDatagram::prepare(pkt)
                        {
                            self.von_udp_scratch.clear();
                            self.von_udp_scratch.extend_from_slice(prepared.bytes());
                            prepared_ok = true;
                        }
                    }
                    if prepared_ok {
                        let mut guard = bridge.borrow_mut();
                        if let Some(sock) = guard.tx_socket.as_ref() {
                            for &target_dpnid in &self.von_recipients_buf {
                                let path = dayz_session::von::select_von_delivery_path(
                                    self.dpnid_to_addr.get(&target_dpnid).copied(),
                                    |dest_addr| sock.send_to(&self.von_udp_scratch, dest_addr),
                                );
                                if path == dayz_session::von::VonDeliveryPath::GameChannelFallback
                                    && let Some(&target_sess) =
                                        self.dpnid_to_session.get(&target_dpnid)
                                {
                                    let _ = server.send_unreliable_game_message(
                                        target_sess,
                                        &self.von_inner_buf,
                                    );
                                }
                            }
                        } else {
                            for &target_dpnid in &self.von_recipients_buf {
                                if let Some(&dest_addr) = self.dpnid_to_addr.get(&target_dpnid)
                                    && guard.tx.len() < 256
                                {
                                    guard
                                        .tx
                                        .push_back((dest_addr, self.von_udp_scratch.clone()));
                                }
                            }
                        }
                    } else {
                        for &target_dpnid in &self.von_recipients_buf {
                            if let Some(&target_sess) = self.dpnid_to_session.get(&target_dpnid) {
                                let _ = server
                                    .send_unreliable_game_message(target_sess, &self.von_inner_buf);
                            }
                        }
                    }
                } else {
                    for &target_dpnid in &self.von_recipients_buf {
                        if let Some(&target_sess) = self.dpnid_to_session.get(&target_dpnid) {
                            let _ = server
                                .send_unreliable_game_message(target_sess, &self.von_inner_buf);
                        }
                    }
                }
                record(
                    journal,
                    Event {
                        stage: "von_voice_relayed",
                        length: vc.opus_payload.len(),
                        source: Some(source),
                        sha256: None,
                        classification: Some(if bridge.is_some() {
                            "von_udp_speech"
                        } else {
                            "von_session_speech"
                        }),
                        matched_header: Some(serde_json::json!({
                            "sender_dpnid": sender_dpnid,
                            "recipients": self.von_recipients_buf.len(),
                        })),
                    },
                );
            }
        } else if let Ok(wpkt) = VonWirePacket::decode(body)
            && matches!(
                wpkt.opcode,
                VonOpcode::StartOrSubscribe
                    | VonOpcode::AllowOrUnmute
                    | VonOpcode::DisallowOrMute
                    | VonOpcode::StopSpeaking
            )
            && !self.von_relay.config().disable_von
        {
            let voice_on = match wpkt.opcode {
                VonOpcode::StartOrSubscribe | VonOpcode::AllowOrUnmute => {
                    if let Some(sess) = self.sessions.get_mut(&sender_sess) {
                        sess.von_muted = false;
                    }
                    true
                }
                VonOpcode::DisallowOrMute => {
                    if let Some(sess) = self.sessions.get_mut(&sender_sess) {
                        sess.von_muted = true;
                    }
                    false
                }
                VonOpcode::StopSpeaking => false,
                VonOpcode::VoiceData => return,
            };
            let quality = self.von_relay.config().normalized_codec_quality() as u8;
            let frame = VonVoiceFrame::new(
                sender_dpnid,
                VonChannel::Direct,
                self.von_tx_seq,
                quality,
                &SILENT_OPUS_DTX_FRAME,
            );
            self.von_tx_seq = self.von_tx_seq.wrapping_add(1).max(1);
            if matches!(
                self.route_player_speech(sender_sess, &frame, now_us),
                VonRouteOutcome::Relayed { .. }
            ) && let Ok(pkt) = ReplicationMessage::VoiceOn(
                dayz_world::replication_wire::VoiceOnMsg {
                    dpnid: sender_dpnid,
                    voice_on,
                },
            )
            .encode_framed()
            {
                for &target_dpnid in &self.von_recipients_buf {
                    if let Some(&target_sess) = self.dpnid_to_session.get(&target_dpnid) {
                        let _ = server.send_reliable_game_message(target_sess, &pkt);
                    }
                }
            }
        }
    }

    pub(super) fn process_von_udp_queue<
        I: DatagramIo,
        N: ControlNotifier,
        A: MissAdmissionPolicy + RetireCommittedAdmission,
        C: ProcessedServices,
    >(
        &mut self,
        server: &mut ServerInputRuntime<I, N, A, C>,
        bridge: &Rc<RefCell<VonBridge>>,
        journal: &Journal,
    ) {
        self.von_rx_drain_buf.clear();
        {
            let mut guard = bridge.borrow_mut();
            while let Some(pkt) = guard.rx.pop_front() {
                self.von_rx_drain_buf.push(pkt);
            }
        }
        if self.von_rx_drain_buf.is_empty() {
            return;
        }
        let packets = core::mem::take(&mut self.von_rx_drain_buf);
        for (source, raw_pkt) in &packets {
            if raw_pkt.len() < 24 {
                continue;
            }
            let flags = u16::from_le_bytes([raw_pkt[2], raw_pkt[3]]);
            let body = &raw_pkt[24..];
            if usize::from(u16::from_le_bytes([raw_pkt[0], raw_pkt[1]])) != raw_pkt.len()
                || !dayz_session::von::is_von_transport_flags(flags)
                || (flags & 0x0040) != 0
            {
                continue;
            }
            self.handle_inbound_von_payload(server, None, *source, body, Some(bridge), journal);
        }
        self.von_rx_drain_buf = packets;
    }

    fn step_synthetic_companions<
        I: DatagramIo,
        N: ControlNotifier,
        A: MissAdmissionPolicy + RetireCommittedAdmission,
        C: ProcessedServices,
    >(
        &mut self,
        server: &mut ServerInputRuntime<I, N, A, C>,
        now_ms: u64,
        dt_ms: u64,
        journal: &Journal,
    ) {
        if self.synthetic_peers.is_empty() {
            return;
        }
        let dt_secs = ((dt_ms as f32) / 1000.0).clamp(0.01, 0.25);
        let peer_count = self.synthetic_peers.len();
        let mut uid_buf = core::mem::take(&mut self.synth_uid_buf);
        for idx in 0..peer_count {
            let (dpnid, next_pos, yaw, radius_angle) = {
                let peer = &self.synthetic_peers[idx];
                let next_angle = (peer.angle_rad + 0.65 * dt_secs) % std::f32::consts::TAU;
                let nx = peer.anchor_pos[0] + 5.0 + 3.0 * next_angle.cos();
                let nz = peer.anchor_pos[2] + 5.0 + 3.0 * next_angle.sin();
                let pos = self.snap_pos_to_terrain(nx, peer.pos[1], nz);
                let yaw = (next_angle + std::f32::consts::FRAC_PI_2) % std::f32::consts::TAU;
                uid_buf.clear();
                uid_buf.push_str(&peer.uid);
                (peer.dpnid, pos, yaw, next_angle)
            };
            let peer = &mut self.synthetic_peers[idx];
            peer.angle_rad = radius_angle;
            peer.pos = next_pos;
            let _ = self
                .world_runtime
                .update_player_state(dpnid, next_pos, yaw, 0, now_ms);
            self.von_relay.update_peer_position(dpnid, next_pos);
            if self.anti_cheat_enabled {
                let _ = self.movement_validator.validate_player_step(
                    u64::from(dpnid),
                    next_pos,
                    MovementStance::ErectWalk,
                    dt_secs,
                );
            }
            self.sync_mission_player_pose(&uid_buf, next_pos, Some(yaw));
        }
        self.synth_uid_buf = uid_buf;

        if self.synthetic_last_action_ms == 0
            || now_ms.saturating_sub(self.synthetic_last_action_ms) >= SYNTHETIC_ACTION_INTERVAL_MS
        {
            self.synthetic_last_action_ms = now_ms.max(1);
            let uid = self.synthetic_peers[0].uid.clone();
            let pos = self.synthetic_peers[0].pos;
            if let Some((bldg_net_id, _, b_pos)) = self.sample_building {
                let dx = b_pos[0] - pos[0];
                let dz = b_pos[2] - pos[2];
                if dx * dx + dz * dz <= 2500.0 {
                    let _ = self.apply_and_broadcast_door_toggle(
                        server,
                        &uid,
                        bldg_net_id.raw(),
                        0,
                        pos,
                        None,
                        journal,
                    );
                }
            }
            if let Some((item_net_id, _, item_pos)) = self.sample_loot {
                let holding = self.synthetic_peers[0].holding_loot;
                if holding {
                    let drop_pos = self.snap_pos_to_terrain(pos[0] + 1.0, pos[1], pos[2] + 1.0);
                    if self.apply_inventory_command_and_sync(
                        server,
                        None,
                        &uid,
                        pos,
                        item_net_id.raw(),
                        InventoryCommandAction::DropToGround {
                            from_slot: ItemSlot::Bandage,
                            classname: "BandageDressing".to_owned(),
                            new_ground_net_id: item_net_id.raw(),
                            drop_position: Vec3::new(drop_pos[0], drop_pos[1], drop_pos[2]),
                        },
                        Some((
                            item_net_id,
                            CreateLocation::Ground {
                                position: drop_pos,
                                quat: [0.0, 0.0, 0.0, 1.0],
                            },
                        )),
                        Vec::new(),
                        journal,
                    ) {
                        self.synthetic_peers[0].holding_loot = false;
                        self.sample_loot = Some((item_net_id, item_net_id.raw(), drop_pos));
                    }
                } else {
                    let dx = item_pos[0] - pos[0];
                    let dz = item_pos[2] - pos[2];
                    if dx * dx + dz * dz <= 16.0 {
                        let parent_oid = self.synthetic_peers[0].object_id;
                        if self.apply_inventory_command_and_sync(
                            server,
                            None,
                            &uid,
                            pos,
                            item_net_id.raw(),
                            InventoryCommandAction::PickupFromGround {
                                ground_net_id: item_net_id.raw(),
                                to_slot: ItemSlot::Bandage,
                                quickbar_slot: None,
                                max_pickup_radius_m: self
                                    .movement_validator
                                    .policy()
                                    .max_reach_meters,
                            },
                            Some((
                                item_net_id,
                                CreateLocation::Hands {
                                    parent_net_id: parent_oid,
                                },
                            )),
                            Vec::new(),
                            journal,
                        ) {
                            self.synthetic_peers[0].holding_loot = true;
                        }
                    }
                }
            }
        }

        if self.synthetic_last_von_ms == 0
            || now_ms.saturating_sub(self.synthetic_last_von_ms) >= SYNTHETIC_VON_INTERVAL_MS
        {
            self.synthetic_last_von_ms = now_ms.max(1);
            let synth_dpnid = self.synthetic_peers[0].dpnid;
            let quality = self.von_relay.config().normalized_codec_quality() as u8;
            let frame = VonVoiceFrame::new(
                synth_dpnid,
                VonChannel::Direct,
                self.von_tx_seq,
                quality,
                &SILENT_OPUS_DTX_FRAME,
            );
            self.von_tx_seq = self.von_tx_seq.wrapping_add(1).max(1);
            let now_us = self.elapsed_us();
            let _ = self
                .von_relay
                .route_frame(&frame, now_us, &mut self.von_recipients_buf);
        }

        if !self.synthetic_mod_rpc_sent && !self.mods_loaded.is_empty() {
            self.synthetic_mod_rpc_sent = true;
            let synth_steam = u64::from(self.synthetic_peers[0].dpnid).to_string();
            if matches!(
                self.mod_rpc_router.dispatch(
                    &synth_steam,
                    "CF",
                    "Ping",
                    &[ModParamValue::Int(1)],
                ),
                ModRpcDecision::AllowedCfScript { .. }
            ) {
                self.mod_rpcs_handled += 1;
                record(
                    journal,
                    Event {
                        stage: "mod_rpc_dispatched",
                        length: 0,
                        source: None,
                        sha256: None,
                        classification: Some("synthetic_cf_ping"),
                        matched_header: None,
                    },
                );
            }
        }

        if self.synthetic_creature_respawn_at_ms > 0
            && now_ms >= self.synthetic_creature_respawn_at_ms
        {
            self.synthetic_creature_respawn_at_ms = 0;
            let anchor = self.synthetic_peers[0].anchor_pos;
            self.ensure_nearby_creatures_near(anchor, now_ms);
        }

        let combat_interval = SYNTHETIC_COMBAT_INTERVAL_MS
            .max(self.combat_validator.policy().min_shot_interval_ms.saturating_add(50));
        if self.synthetic_last_combat_ms == 0
            || now_ms.saturating_sub(self.synthetic_last_combat_ms) >= combat_interval
        {
            let peer = &self.synthetic_peers[0];
            let attacker_dpnid = peer.dpnid;
            let attacker_uid = peer.uid.clone();
            let attacker_oid = peer.object_id;
            let attacker_pos = peer.pos;
            let attacker_anchor = peer.anchor_pos;
            let attacker_net_id = self
                .world_runtime
                .client_bubble(attacker_dpnid)
                .and_then(|b| b.controlled_object());
            let attacker_alive = self
                .enforce_mission
                .player_sim(&attacker_uid)
                .is_some_and(|s| s.is_alive());
            if attacker_alive {
                let melee_max = (self.combat_validator.policy().max_melee_range_m - 0.25).max(1.0);
                let firearm_max =
                    (self.combat_validator.policy().max_firearm_range_m - 1.0).min(120.0);
                let target = self
                    .creature_ai
                    .agents()
                    .iter()
                    .filter(|a| a.alive && a.net_id.is_some())
                    .filter_map(|a| {
                        let net_id = a.net_id?;
                        let oid = self.world_runtime.registry().get(net_id)?.object_id;
                        let dx = a.position[0] - attacker_pos[0];
                        let dy = a.position[1] - attacker_pos[1];
                        let dz = a.position[2] - attacker_pos[2];
                        let dist_sq = dx * dx + dy * dy + dz * dz;
                        if dist_sq <= firearm_max * firearm_max {
                            Some((dist_sq, net_id, oid, a.position))
                        } else {
                            None
                        }
                    })
                    .min_by(|a, b| a.0.total_cmp(&b.0));
                if let Some((dist_sq, target_net_id, target_oid, target_pos)) = target {
                    let dist = dist_sq.sqrt();
                    let is_melee = dist <= melee_max;
                    let los_clear = if is_melee || !self.combat_validator.policy().enable_los_check {
                        true
                    } else {
                        has_line_of_sight_with_static(
                            self.world_runtime.spatial_grid(),
                            self.world_runtime.registry(),
                            self.terrain.as_ref(),
                            Some(&self.static_building_colliders),
                            [attacker_pos[0], attacker_pos[1] + 1.4, attacker_pos[2]],
                            [target_pos[0], target_pos[1] + 1.2, target_pos[2]],
                            attacker_net_id,
                            Some(target_net_id),
                            &mut self.los_candidates_buf,
                        )
                    };
                    if los_clear {
                        self.synthetic_last_combat_ms = now_ms.max(1);
                        let seed = self.combat_events ^ attacker_oid ^ target_oid;
                        let req = if is_melee {
                            HitDamageRequest::from_melee(
                                Some(attacker_dpnid),
                                target_net_id.raw().min(u32::MAX as u64) as u32,
                                HitZone::Head,
                                DamageType::Melee,
                                MeleeProfile {
                                    health_damage: 60.0,
                                    blood_damage: 120.0,
                                    shock_damage: 40.0,
                                    bleed_probability: 0.25,
                                },
                                seed,
                            )
                        } else {
                            HitDamageRequest::from_ballistic(
                                Some(attacker_dpnid),
                                target_net_id.raw().min(u32::MAX as u64) as u32,
                                HitZone::Torso,
                                BallisticProfile::rifle_556(),
                                dist,
                                seed,
                            )
                        };
                        if let Some(out) = self.validate_and_apply_combat_hit(
                            server,
                            u64::from(attacker_dpnid),
                            Some(&attacker_uid),
                            true,
                            attacker_net_id,
                            attacker_oid,
                            attacker_pos,
                            target_net_id,
                            target_oid,
                            target_pos,
                            None,
                            if is_melee { HitZone::Head } else { HitZone::Torso },
                            &req,
                            None,
                            journal,
                        ) && out.killed
                        {
                            self.synthetic_creature_respawn_at_ms = now_ms.saturating_add(1_500);
                        }
                    }
                } else {
                    self.ensure_nearby_creatures_near(attacker_anchor, now_ms);
                }
            }
        }

        if self.synthetic_last_respawn_ms == 0
            && self.kills_recorded >= 1
            && self.door_events_broadcast >= 1
            && self.inventory_ops_applied >= 1
            && self.von_relay.stats().frames_relayed >= 1
        {
            self.synthetic_last_respawn_ms = now_ms.max(1);
            let dpnid = self.synthetic_peers[0].dpnid;
            let uid = self.synthetic_peers[0].uid.clone();
            let old_oid = self.synthetic_peers[0].object_id;
            let old_net_id = self
                .world_runtime
                .client_bubble(dpnid)
                .and_then(|b| b.controlled_object());
            let mut dummy_armor = ArmorProfile::none();
            let death_req = HitDamageRequest::from_melee(
                None,
                dpnid,
                HitZone::Head,
                DamageType::InfectedAttack,
                MeleeProfile {
                    health_damage: 250.0,
                    blood_damage: 500.0,
                    shock_damage: 100.0,
                    bleed_probability: 0.0,
                },
                now_ms ^ u64::from(dpnid),
            );
            if let Ok(pvp) = self.gameplay_rpc.resolve_pvp_hit(
                &mut self.enforce_mission,
                None,
                &uid,
                &mut dummy_armor,
                &death_req,
            ) && pvp.killed
            {
                self.combat_events += 1;
                self.kills_recorded += 1;
                if let Some(net_id) = old_net_id {
                    let _ = self.world_runtime.mark_entity_destroyed(net_id, now_ms);
                }
                self.emit_entity_kill_event(server, old_oid, 0, 0, true);
                let (coastal_pos, coastal_yaw) =
                    self.select_spawn_coords(u64::from(dpnid) ^ now_ms.max(1) ^ 0x5A7E);
                let identity = PlayerIdentity::new(&uid, u64::from(dpnid), "SurvivorSynth0");
                let respawn_req = RespawnRequest {
                    identity,
                    spawn_position: Vec3::new(coastal_pos[0], coastal_pos[1], coastal_pos[2]),
                    spawn_yaw: coastal_yaw,
                    cooldown_secs: 0.0,
                };
                let respawn_ok = if let Some(db) = self.players_db.as_mut() {
                    self.gameplay_rpc
                        .respawn_and_persist(
                            &mut self.enforce_mission,
                            respawn_req,
                            db,
                            DEFAULT_SCRIPT_VERSION,
                        )
                        .is_ok()
                } else {
                    self.gameplay_rpc
                        .handle_request_respawn(&mut self.enforce_mission, respawn_req, None)
                        .is_ok()
                };
                if respawn_ok {
                    let _ = self.world_runtime.despawn_player(dpnid);
                    let _ = self.world_runtime.register_client(dpnid);
                    if let Ok(spawned) = self.world_runtime.spawn_player(
                        dpnid,
                        PlayerSpawnRequest {
                            full_name: "SurvivorSynth0".to_owned(),
                            face: "SurvivorM_Mirek".to_owned(),
                            position: coastal_pos,
                            yaw_radians: coastal_yaw,
                            stance: 0,
                            snap_to_terrain: true,
                        },
                        now_ms,
                    ) {
                        self.von_relay.register_peer(dpnid, spawned.position);
                        self.movement_validator
                            .register_player(u64::from(dpnid), spawned.position);
                        self.sync_mission_player_pose(&uid, spawned.position, Some(coastal_yaw));
                        let peer = &mut self.synthetic_peers[0];
                        peer.object_id = spawned.object_id;
                        peer.pos = spawned.position;
                        peer.angle_rad = 0.0;
                        peer.anchor_pos = [
                            spawned.position[0] - 8.0,
                            spawned.position[1],
                            spawned.position[2] - 5.0,
                        ];
                        peer.holding_loot = false;
                        self.respawns_completed += 1;
                        self.db_dirty = true;
                        self.force_replication_refresh = true;
                        record(
                            journal,
                            Event {
                                stage: "synthetic_respawn_completed",
                                length: 0,
                                source: None,
                                sha256: None,
                                classification: Some("synthetic_death_respawn"),
                                matched_header: Some(serde_json::json!({
                                    "dpnid": dpnid,
                                    "object_id": spawned.object_id,
                                })),
                            },
                        );
                    }
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn apply_and_broadcast_door_toggle<
        I: DatagramIo,
        N: ControlNotifier,
        A: MissAdmissionPolicy,
        C: ProcessedServices,
    >(
        &mut self,
        server: &mut ServerInputRuntime<I, N, A, C>,
        sender_uid: &str,
        requested_building: u64,
        door_idx: u32,
        player_pos: [f32; 3],
        source: Option<SocketAddr>,
        journal: &Journal,
    ) -> bool {
        let resolved_net = if self.gameplay_rpc.building(requested_building).is_some() {
            NetId::new(requested_building)
        } else {
            self.building_object_to_net
                .get(&requested_building)
                .copied()
                .unwrap_or(NetId::new(requested_building))
        };
        let req = InteractBuildingRequest::new(sender_uid, resolved_net.raw(), door_idx);
        let bcast = match self
            .gameplay_rpc
            .handle_interact_building_broadcast(&self.enforce_mission, req)
        {
            Ok(bcast) => bcast,
            Err(err) => {
                if self.door_fail_log_count < 500 {
                    self.door_fail_log_count += 1;
                    eprintln!(
                        "[stage4] dynamic_door_toggle_failed uid={sender_uid} building={requested_building:#x} resolved_net={} door={door_idx} err={err:?}",
                        resolved_net.raw()
                    );
                }
                return false;
            }
        };
        let door_open = matches!(bcast.new_state, DoorState::Open);
        if let Some(store) = self.world_store.as_mut() {
            let door_oid =
                (bcast.building_net_id << 16) | (u64::from(bcast.door_index) & 0xFFFF);
            let _ = store.upsert(PersistedWorldObject {
                object_id: door_oid.max(1),
                kind: WorldObjectKind::DoorState,
                classname: "BuildingDoor".to_owned(),
                position: player_pos,
                yaw: 0.0,
                health01: 1.0,
                state_flags: u32::from(door_open),
                payload: Vec::new(),
            });
            self.world_store_dirty = true;
        }
        let now_ms = self.elapsed_ms();
        let pkt = if let Ok(update_bldg) = self.world_runtime.set_building_door_state(
            resolved_net,
            door_idx as usize,
            door_open,
            now_ms,
        ) {
            update_bldg
        } else {
            let Ok(relay_bytes) = ReplicationMessage::InteractBuilding(InteractBuildingMsg {
                building: requested_building,
                door: door_idx as i32,
            })
            .encode_framed() else {
                if self.door_fail_log_count < 500 {
                    self.door_fail_log_count += 1;
                    eprintln!(
                        "[stage4] dynamic_door_toggle_failed uid={sender_uid} building={requested_building:#x} door={door_idx} err=encode_framed_failed"
                    );
                }
                return false;
            };
            relay_bytes
        };
        for target_net_id in &bcast.target_network_ids {
            let target_dpnid = (*target_net_id).min(u32::MAX as u64) as u32;
            if let Some(&target_sess) = self.dpnid_to_session.get(&target_dpnid) {
                let _ = server.send_reliable_game_message(target_sess, &pkt);
            }
        }
        self.door_events_broadcast += 1;
        record(
            journal,
            Event {
                stage: "interact_building_broadcast",
                length: pkt.len(),
                source,
                sha256: None,
                classification: Some("door_toggled"),
                matched_header: Some(serde_json::json!({
                    "building": bcast.building_net_id,
                    "door": bcast.door_index,
                    "open": door_open,
                })),
            },
        );
        true
    }

    pub(super) fn tick_continuous_actions<
        I: DatagramIo,
        N: ControlNotifier,
        A: MissAdmissionPolicy,
        C: ProcessedServices,
    >(
        &mut self,
        server: &mut ServerInputRuntime<I, N, A, C>,
        now_ms: u64,
    ) {
        let ready: Vec<_> = self
            .sessions
            .iter_mut()
            .filter_map(|(&sid, sess)| sess.action_state.advance(now_ms).map(|step| (sid, step)))
            .collect();
        for (sid, (active, dt_secs, finished_by_time)) in ready {
            let action_id = active.action_id;
            let kind = active.kind;
            let main_item_oid = active.main_item_oid.filter(|&o| o != 0);
            let target_oid = active.target_oid.filter(|&o| o != 0);
            let recipe_id = active.recipe_id;
            let part_type = active.part_type;
            if !self.validate_use(
                sid,
                action_id,
                kind,
                main_item_oid,
                target_oid,
                active.cursor_hit_pos,
            ) || !self.validate_m2_action(
                sid,
                action_id,
                kind,
                main_item_oid,
                target_oid,
                active.cursor_hit_pos,
            ) {
                if let Some(s) = self.sessions.get_mut(&sid) {
                    s.action_state = PlayerActionState::Idle;
                }
                if kind == ResolvedActionKind::CookOnStick { self.stop_cooking(sid); }
                if kind == ResolvedActionKind::EnterLadder {
                    self.set_climbing_ladder(sid, false, None);
                }
                continue;
            }
            match kind {
                ResolvedActionKind::Field if finished_by_time => {
                    let skinned_corpse_drops =
                        self.capture_skinning_corpse_drops(action_id, target_oid);
                    if self
                        .finish_field(
                            server,
                            sid,
                            action_id,
                            main_item_oid,
                            target_oid,
                            active.cursor_hit_pos,
                            active.component_idx,
                            now_ms,
                        )
                        .is_some()
                        && !skinned_corpse_drops.is_empty()
                    {
                        self.register_skinned_corpse_drops(&skinned_corpse_drops);
                    }
                }
                ResolvedActionKind::Consumable(eff) => {
                    self.step_consumable_action(
                        server,
                        sid,
                        sid,
                        eff,
                        main_item_oid,
                        dt_secs,
                        finished_by_time,
                        now_ms,
                    );
                }
                ResolvedActionKind::ForceFeedTarget(eff) => {
                    let Some(target_sid) = self.patient(sid, action_id, target_oid) else {
                        continue;
                    };
                    self.step_consumable_action(
                        server,
                        sid,
                        target_sid,
                        eff,
                        main_item_oid,
                        dt_secs,
                        finished_by_time,
                        now_ms,
                    );
                }
                ResolvedActionKind::BandageTarget => {
                    let Some(target_sid) = self.patient(sid, action_id, target_oid) else {
                        continue;
                    };
                    self.step_consumable_action(
                        server,
                        sid,
                        target_sid,
                        ConsumableEffect::medical_bandage(),
                        main_item_oid,
                        dt_secs,
                        finished_by_time,
                        now_ms,
                    );
                }
                ResolvedActionKind::DrinkWaterSource => {
                    let _ = self.apply_player_consumable(
                        server,
                        sid,
                        ConsumableEffect::Drink {
                            water: 120.0 * dt_secs,
                        },
                    );
                    if action_id == 159
                        && let Some(uid) = self.sessions.get(&sid).map(|s| s.uid.clone())
                        && let Some(sim) = self.enforce_mission.player_sim_mut(&uid)
                    {
                        sim.medical
                            .trigger_disease(DiseaseKind::Cholera, 0.10 * dt_secs);
                    }
                }
                ResolvedActionKind::WashHands => {
                    self.execute_wash_hands(server, sid);
                }
                ResolvedActionKind::EatSnow => {
                    self.execute_eat_snow(server, sid, 40.0 * dt_secs, 0.15 * dt_secs);
                }
                ResolvedActionKind::EnterLadder if finished_by_time => {
                    self.set_climbing_ladder(sid, false, None);
                }
                ResolvedActionKind::PlaceFireplace if finished_by_time => {
                    self.execute_place_fireplace(
                        server,
                        sid,
                        action_id,
                        main_item_oid,
                        target_oid,
                        active.cursor_hit_pos,
                        now_ms,
                    );
                }
                ResolvedActionKind::RepairItem if finished_by_time => {
                    self.execute_repair_item(server, sid, main_item_oid, target_oid, now_ms);
                }
                ResolvedActionKind::IgniteFireplace if finished_by_time => {
                    self.execute_fireplace_ignite(server, sid, main_item_oid, target_oid, now_ms);
                }
                ResolvedActionKind::ExtinguishFireplace if finished_by_time => {
                    self.execute_fireplace_extinguish(server, sid, main_item_oid, target_oid, now_ms);
                }
                ResolvedActionKind::CookOnStick => {
                    if finished_by_time {
                        self.stop_cooking(sid);
                    } else {
                        self.execute_cook_on_stick(sid, main_item_oid, target_oid);
                    }
                }
                ResolvedActionKind::Craft {
                    recipe_id: kind_recipe_id,
                } if finished_by_time => {
                    self.execute_craft_completion(
                        server,
                        sid,
                        action_id,
                        recipe_id.or(kind_recipe_id),
                        main_item_oid,
                        target_oid,
                        now_ms,
                    );
                }
                ResolvedActionKind::BuildOrDismantle { is_dismantle } if finished_by_time => {
                    self.execute_build_or_dismantle(
                        server,
                        sid,
                        action_id,
                        is_dismantle,
                        main_item_oid,
                        target_oid,
                        part_type.as_deref(),
                        now_ms,
                    );
                }
                ResolvedActionKind::ComboLock { is_next_dial, .. } if finished_by_time => {
                    self.handle_combo_lock_action(server, sid, action_id, main_item_oid, target_oid, is_next_dial);
                }
                ResolvedActionKind::ArmExplosive if finished_by_time => {
                    self.execute_arm_explosive(sid, main_item_oid, target_oid, now_ms);
                }
                ResolvedActionKind::LoadMagazine => {
                    const MAG_LOAD_REPEAT_MS: u64 = 450;
                    if finished_by_time {
                        let _ = self.execute_load_magazine_rounds(
                            server,
                            sid,
                            main_item_oid,
                            target_oid,
                            None,
                            now_ms,
                        );
                    } else {
                        let elapsed_ms = now_ms.saturating_sub(active.started_ms);
                        let dt_ms = (dt_secs * 1000.0).round() as u64;
                        let prev_elapsed_ms = elapsed_ms.saturating_sub(dt_ms);
                        let steps =
                            (elapsed_ms / MAG_LOAD_REPEAT_MS).saturating_sub(prev_elapsed_ms / MAG_LOAD_REPEAT_MS);
                        if steps > 0 {
                            let res = self.execute_load_magazine_rounds(
                                server,
                                sid,
                                main_item_oid,
                                target_oid,
                                Some(steps.min(u16::MAX as u64) as u16),
                                now_ms,
                            );
                            if (res == "load_magazine_rejected"
                                || self
                                    .resolve_load_magazine_pair(sid, main_item_oid, target_oid)
                                    .is_none())
                                && let Some(s) = self.sessions.get_mut(&sid)
                            {
                                s.action_state = PlayerActionState::Idle;
                            }
                        }
                    }
                }
                ResolvedActionKind::EmptyMagazine if finished_by_time => {
                    let _ = self.execute_empty_magazine(server, sid, main_item_oid, now_ms);
                }
                ResolvedActionKind::UnpackBox if finished_by_time => {
                    let _ = self.execute_unpack_box(server, sid, main_item_oid, now_ms);
                }
                ResolvedActionKind::CombatTrapAction if finished_by_time => {
                    let _ = self.execute_combat_trap_action(
                        server,
                        sid,
                        action_id,
                        main_item_oid,
                        target_oid,
                        active.cursor_hit_pos,
                        active.component_idx,
                        now_ms,
                        None,
                    );
                }
                ResolvedActionKind::Treatment
                | ResolvedActionKind::Splint
                | ResolvedActionKind::Restrain
                | ResolvedActionKind::Unrestrain
                | ResolvedActionKind::GiveBloodOrSaline
                    if finished_by_time =>
                {
                    self.execute_medical_action(
                        server,
                        sid,
                        action_id,
                        kind,
                        main_item_oid,
                        target_oid,
                        now_ms,
                        None,
                    );
                }
                ResolvedActionKind::VehicleStartEngine
                | ResolvedActionKind::VehicleFillFluid { .. }
                | ResolvedActionKind::VehicleRepair { .. }
                    if finished_by_time =>
                {
                    let _ = self.execute_vehicle_action(
                        server,
                        sid,
                        kind,
                        main_item_oid,
                        target_oid,
                        active.component_idx,
                        part_type.as_deref(),
                        now_ms,
                    );
                }
                _ => {}
            }
        }
    }

    pub(super) fn ground_drop_orientation(
        &self,
        shape: &str,
        yaw_rad: f32,
        seed: u64,
    ) -> ([f32; 9], [f32; 4]) {
        let flags = self
            .item_rotation_flags
            .get(&shape.to_ascii_lowercase())
            .copied()
            .unwrap_or(0);
        let mat = dayz_world::loot_orientation_matrix(yaw_rad, flags, seed);
        (mat, dayz_world::wire_codec::quat_from_matrix3(&mat))
    }

    pub(super) fn resolve_drop_surface_pos(
        &self,
        player_pos: [f32; 3],
        player_yaw: f32,
        forward_offset_m: f32,
    ) -> [f32; 3] {
        let mut x = player_pos[0] + forward_offset_m * player_yaw.sin();
        let mut z = player_pos[2] + forward_offset_m * player_yaw.cos();
        if forward_offset_m > 0.0
            && self.static_building_colliders.segment_intersects_static(
                [player_pos[0], player_pos[1] + 0.5, player_pos[2]],
                [x, player_pos[1] + 0.5, z],
            )
        {
            x = player_pos[0];
            z = player_pos[2];
        }
        let mesh_y = self
            .static_building_colliders
            .raycast_mesh(
                [x, player_pos[1] + 0.65, z],
                [x, player_pos[1] - 1.5, z],
            )
            .map(|(_, t)| (player_pos[1] + 0.65) - t * 2.15);
        let nav_y = self
            .creature_ai
            .navmesh()
            .and_then(|nm| nm.sample_walkable_height([x, player_pos[1], z]));
        let terrain_y = self
            .terrain
            .as_ref()
            .and_then(|t| t.height_at(x, z).ok());
        let y = if let Some(my) = mesh_y.filter(|&my| (my - player_pos[1]).abs() <= 0.65) {
            my
        } else if let Some(ny) = nav_y.filter(|&ny| {
            (ny - player_pos[1]).abs() <= 0.65 && terrain_y.is_none_or(|ty| ny > ty + 0.08)
        }) {
            ny
        } else if let Some(ty) = terrain_y.filter(|&ty| (player_pos[1] - ty).abs() <= 0.12) {
            ty
        } else {
            player_pos[1]
        };
        [x, y + 0.03, z]
    }

    pub(super) fn sanitize_ground_drop_pos(
        &self,
        player_pos: [f32; 3],
        mut pos: [f32; 3],
    ) -> [f32; 3] {
        let mesh_y = self
            .static_building_colliders
            .raycast_mesh(
                [pos[0], player_pos[1] + 0.65, pos[2]],
                [pos[0], player_pos[1] - 1.5, pos[2]],
            )
            .map(|(_, t)| (player_pos[1] + 0.65) - t * 2.15);
        let nav_y = self
            .creature_ai
            .navmesh()
            .and_then(|nm| nm.sample_walkable_height([pos[0], player_pos[1], pos[2]]));
        let terrain_y = self
            .terrain
            .as_ref()
            .and_then(|t| t.height_at(pos[0], pos[2]).ok());
        let floor_y = mesh_y
            .filter(|&my| (my - player_pos[1]).abs() <= 0.65)
            .or_else(|| {
                nav_y.filter(|&ny| {
                    (ny - player_pos[1]).abs() <= 0.65
                        && terrain_y.is_none_or(|ty| ny > ty + 0.08)
                })
            });
        if let Some(fy) = floor_y {
            if pos[1] < fy + 0.02 {
                pos[1] = fy + 0.03;
            }
        } else if pos[1] < player_pos[1] - 0.12
            && terrain_y.is_some_and(|ty| player_pos[1] > ty + 0.15)
        {
            pos[1] = player_pos[1] + 0.03;
        }
        pos
    }

    pub(super) fn wire_location_to_create_location(
        loc: &WireInventoryLocation,
        fallback_pos: [f32; 3],
        fallback_quat: [f32; 4],
    ) -> Option<CreateLocation> {
        match loc {
            WireInventoryLocation::Unknown => None,
            WireInventoryLocation::Ground { position, dir, .. } => {
                let use_fallback = position[0] == 0.0 && position[1] == 0.0 && position[2] == 0.0;
                let pos = if use_fallback {
                    fallback_pos
                } else {
                    *position
                };
                let quat = if use_fallback {
                    fallback_quat
                } else {
                    *dir
                };
                Some(CreateLocation::Ground {
                    position: pos,
                    quat,
                })
            }
            WireInventoryLocation::Attachment {
                parent_oid, slot, ..
            } => Some(CreateLocation::Attachment {
                parent_net_id: *parent_oid,
                slot_id: *slot,
            }),
            WireInventoryLocation::Cargo {
                parent_oid,
                idx,
                row,
                col,
                flip,
                ..
            } => Some(CreateLocation::Cargo {
                parent_net_id: *parent_oid,
                cargo_idx: (*idx).clamp(0, u8::MAX as i32) as u8,
                row: (*row).clamp(0, u8::MAX as i32) as u8,
                col: (*col).clamp(0, u8::MAX as i32) as u8,
                flip: *flip,
            }),
            WireInventoryLocation::Hands { parent_oid, .. } => Some(CreateLocation::Hands {
                parent_net_id: *parent_oid,
            }),
            WireInventoryLocation::ProxyCargo {
                parent_oid,
                idx,
                row,
                col,
                flip,
                ..
            } => Some(CreateLocation::ProxyCargo {
                parent_net_id: *parent_oid,
                cargo_idx: (*idx).clamp(0, u8::MAX as i32) as u8,
                row: (*row).clamp(0, u8::MAX as i32) as u8,
                col: (*col).clamp(0, u8::MAX as i32) as u8,
                flip: *flip,
            }),
            WireInventoryLocation::Vehicle { parent_oid, idx, .. } if *parent_oid != 0 => {
                Some(CreateLocation::Cargo {
                    parent_net_id: *parent_oid,
                    cargo_idx: (*idx).clamp(0, u8::MAX as i32) as u8,
                    row: 0,
                    col: 0,
                    flip: false,
                })
            }
            WireInventoryLocation::Vehicle { .. } => None,
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn handle_melee_target_udt<
        I: DatagramIo,
        N: ControlNotifier,
        A: MissAdmissionPolicy,
        C: ProcessedServices,
    >(
        &mut self,
        server: &mut ServerInputRuntime<I, N, A, C>,
        session: SessionId,
        target_oid: u64,
        hit_pos: Option<[f32; 3]>,
        hit_zone_idx: i32,
        finisher_type: i32,
        source: SocketAddr,
        journal: &Journal,
    ) {
        let Some(sess) = self.sessions.get(&session).cloned() else {
            return;
        };
        let attacker_oid = sess.world_object_id.unwrap_or(0);
        let dpnid = sess.dpnid.max(1) as u32;

        let (attacker_alive, attacker_unconscious) = {
            let Some(sim) = self.enforce_mission.player_sim_mut(&sess.uid) else {
                return;
            };
            if !sim.is_alive() || sim.is_unconscious || sim.is_restrained || sim.is_surrendered {
                return;
            }
            (sim.is_alive(), sim.is_unconscious)
        };

        let weapon_classname = self
            .session_hands_item
            .get(&session)
            .and_then(|&oid| self.world_runtime.registry().get_by_object_id(oid))
            .map(|o| o.shape.clone());
        let attack_kind = MeleeAttackKind::from_finisher_type(finisher_type);
        let spec = MeleeWeaponSpec::from_weapon_classname(weapon_classname.as_deref());
        let now_ms = self.elapsed_ms();

        if target_oid != 0 {
            let Some(obj) = self
                .world_runtime
                .registry()
                .get_by_object_id(target_oid)
                .filter(|obj| obj.is_active() && !obj.is_destroyed)
            else {
                self.combat_anticheat_denials += 1;
                return;
            };
            let target_net_id = obj.net_id;
            let agent = self
                .creature_by_net_id
                .get(&target_net_id)
                .and_then(|&id| self.creature_ai.agent(id).map(|a| (id, a)));
            let target_pos = agent.map_or(obj.position, |(_, a)| a.position);
            if (sess.has_authoritative_yaw
                && !melee_target_in_front(sess.spawn_pos, sess.spawn_yaw, target_pos))
                || hit_pos.is_some_and(|p| p.iter().any(|v| !v.is_finite()))
            {
                self.combat_anticheat_denials += 1;
                if self.combat_anticheat_denials <= 20 {
                    eprintln!(
                        "[stage4] melee_rejected target=0x{target_oid:x} auth_yaw={} yaw={:.2} pos={:?} target_pos={:?}",
                        sess.has_authoritative_yaw, sess.spawn_yaw, sess.spawn_pos, target_pos
                    );
                }
                return;
            }
            // The short melee payload has no impact vector and decodes as zero.
            let hit_pos = hit_pos.filter(|p| *p != [0.0; 3]);
            let hit_zone = hit_zone_from_index(hit_zone_idx, hit_pos, target_pos);
            let input = MeleeHitValidationInput {
                attacker_id: attacker_oid,
                attacker_alive,
                attacker_unconscious,
                attacker_pos: sess.spawn_pos,
                target_id: target_oid,
                target_pos,
                hit_pos: hit_pos.unwrap_or([target_pos[0], target_pos[1] + 1.0, target_pos[2]]),
                hit_zone,
                attack_kind,
                max_reach_m: spec.reach_m,
                deterministic_seed: self.combat_events ^ attacker_oid ^ target_oid,
            };
            if let Some((creature_id, agent)) = agent {
                if !agent.alive {
                    return;
                }
                let agent = agent.clone();
                let mut stamina_handler = self.session_stamina.remove(&session).unwrap_or_default();
                let mut health = agent.health;
                let res = resolve_melee_attack_against_creature(
                    &mut stamina_handler,
                    weapon_classname.as_deref(),
                    &input,
                    &mut health,
                    agent.max_health,
                    &ArmorProfile::none(),
                );
                let next_stamina = stamina_handler.stamina;
                self.session_stamina.insert(session, stamina_handler);
                if let Some(sess_mut) = self.sessions.get_mut(&session) {
                    sess_mut.stamina = next_stamina;
                }
                if res.accepted
                    && let Some(dmg) = res.damage
                {
                    self.combat_hits_validated += 1;
                    self.combat_events += 1;
                    let apply_out = self.creature_ai.apply_localized_damage(
                        creature_id,
                        dmg.health_damage_applied,
                        Some(u64::from(dpnid)),
                        matches!(hit_zone, HitZone::LeftLeg | HitZone::RightLeg),
                    );
                    let hp_after = apply_out.map_or(dmg.remaining_health, |(_, rem)| rem);
                    eprintln!(
                        "[stage4] melee_vs_creature oid=0x{target_oid:x} cid={creature_id} accepted=true reason=None dist={:.2} dmg={:.1} hp={hp_after:.1} killed={}",
                        res.distance_m, dmg.health_damage_applied, dmg.killed
                    );
                    let ammo_name = melee_ammo_type(weapon_classname.as_deref(), attack_kind);
                    self.broadcast_close_combat_effects(
                        server,
                        target_oid,
                        hit_zone_idx,
                        ammo_name,
                        "Hit_MeatBones",
                        input.hit_pos,
                        sess.spawn_pos,
                    );
                    if spec.is_sharp && dmg.bleeding_added > 0 {
                        self.creature_ai.apply_bleed(creature_id, 6.0, 4.5);
                        let dx = input.hit_pos[0] - sess.spawn_pos[0];
                        let dy = input.hit_pos[1] - (sess.spawn_pos[1] + 1.3);
                        let dz = input.hit_pos[2] - sess.spawn_pos[2];
                        let len = (dx * dx + dy * dy + dz * dz).sqrt().max(1e-4);
                        let blood_splat = ImpactEffectsMsg {
                            msg_type: MSG_IMPACT_EFFECTS_SOURCES,
                            sources: Vec::new(),
                            direct_hit_oid: target_oid,
                            component_index: hit_zone_idx,
                            ammo_type: ammo_name.to_owned(),
                            surface: "Hit_MeatBones".to_owned(),
                            is_water: false,
                            pos: Some(input.hit_pos),
                            surf_normal: Some([-dx / len, -dy / len, -dz / len]),
                            in_speed: Some([dx / len * 300.0, dy / len * 300.0, dz / len * 300.0]),
                            energy_factor: 1.0,
                            explosion_factor: 0.0,
                            surface_noise_multiplier: 1.0,
                            ..Default::default()
                        };
                        self.broadcast_impact_effects(server, &blood_splat, input.hit_pos);
                    }
                    let hit_dir_deg =
                        relative_hit_dir_deg(sess.spawn_pos, agent.position, agent.yaw_radians);
                    if dmg.killed {
                        self.mark_creature_dead(creature_id, target_net_id, now_ms);
                        if agent.kind == CreatureKind::Infected {
                            let death_anim_type = match (attack_kind, finisher_type) {
                                (MeleeAttackKind::Finisher, 3) => 3,
                                (MeleeAttackKind::Finisher, _) => 2,
                                _ => 0,
                            };
                            self.broadcast_infected_death_start(
                                server,
                                creature_id,
                                target_net_id,
                                target_oid,
                                death_anim_type,
                                hit_dir_deg,
                                Some(agent.position),
                                Some(agent.yaw_radians),
                            );
                        }
                        self.kills_recorded += 1;
                        self.emit_entity_kill_event(
                            server,
                            target_oid,
                            attacker_oid,
                            attacker_oid,
                            hit_zone == HitZone::Head,
                        );
                    } else {
                        if let Some(hit_react) =
                            self.creature_ai.take_pending_hit_react(creature_id)
                            && agent.kind == CreatureKind::Infected
                        {
                            let react_state = InfectedUpdateState {
                                movement_speed: 0.0,
                                movement_direction_deg: 0.0,
                                variations_stance: Some((creature_id % 4) as i32),
                                idle_state: Some(2),
                                commands: vec![InfectedAnimCommand {
                                    command_id: if hit_react >= 2 {
                                        INFECTED_CMD_HIT_HEAVY
                                    } else {
                                        INFECTED_CMD_HIT_LIGHT
                                    },
                                    int_param: infected_hit_zone_param(hit_zone),
                                    float_param: hit_dir_deg,
                                }],
                                ..Default::default()
                            };
                            self.broadcast_creature_infected_update(
                                server,
                                target_net_id,
                                target_oid,
                                &react_state,
                                None,
                                Some(agent.position),
                                Some(agent.yaw_radians),
                                true,
                            );
                            self.creature_last_anim_state
                                .insert(creature_id, (0.0, now_ms));
                            self.creature_last_transform_sync.insert(
                                creature_id,
                                (agent.position, agent.yaw_radians, now_ms),
                            );
                        }
                        let _ = self.world_runtime.set_entity_health(
                            target_net_id,
                            dmg.global_health_level,
                            dmg.is_destroyed,
                            now_ms,
                        );
                    }
                    self.broadcast_creature_health_update(
                        server,
                        target_net_id,
                        target_oid,
                        dmg.is_destroyed,
                        dmg.global_health_level,
                    );
                    record(
                        journal,
                        Event {
                            stage: "combat_hit_resolved",
                            length: 0,
                            source: Some(source),
                            sha256: None,
                            classification: Some("melee_creature_hit"),
                            matched_header: Some(serde_json::json!({
                                "creature_id": creature_id,
                                "hit_zone": format!("{hit_zone:?}"),
                                "killed": dmg.killed,
                            })),
                        },
                    );
                } else if !res.accepted {
                    eprintln!(
                        "[stage4] melee_vs_creature oid=0x{target_oid:x} cid={creature_id} accepted=false reason={:?} dist={:.2} dmg=0.0 hp={:.1} killed=false",
                        res.reject_reason,
                        (sess.spawn_pos[0] - target_pos[0]).hypot(sess.spawn_pos[2] - target_pos[2]),
                        agent.health
                    );
                    self.combat_anticheat_denials += 1;
                    record(
                        journal,
                        Event {
                            stage: "combat_anticheat_denied",
                            length: 0,
                            source: Some(source),
                            sha256: None,
                            classification: Some("melee_violation"),
                            matched_header: Some(serde_json::json!({
                                "target_oid": target_oid,
                                "reason": format!("{:?}", res.reject_reason),
                            })),
                        },
                    );
                }
            } else if let Some(target_session) = self
                .sessions
                .values()
                .find(|s| s.world_net_id == Some(target_net_id))
                .map(|s| s.session)
            {
                let (target_uid, mut target_armor, target_god_mode) = self
                    .sessions
                    .get(&target_session)
                    .map(|s| (s.uid.clone(), s.armor, s.god_mode))
                    .unwrap();
                let mut stamina_handler = self.session_stamina.remove(&session).unwrap_or_default();
                let res = if !target_god_mode
                    && let Some(target_sim) = self.enforce_mission.player_sim_mut(&target_uid)
                {
                    let r = resolve_melee_attack_against_player(
                        &mut stamina_handler,
                        weapon_classname.as_deref(),
                        &input,
                        &mut target_sim.vitals,
                        &mut target_armor,
                    );
                    if let Some(dmg) = r.damage {
                        target_sim.is_unconscious = dmg.unconscious;
                    }
                    Some(r)
                } else {
                    None
                };
                let next_stamina = stamina_handler.stamina;
                self.session_stamina.insert(session, stamina_handler);
                if let Some(sess_mut) = self.sessions.get_mut(&session) {
                    sess_mut.stamina = next_stamina;
                }
                if let Some(r) = res {
                    if r.accepted
                        && let Some(dmg) = r.damage
                    {
                        if let Some(target_mut) = self.sessions.get_mut(&target_session) {
                            target_mut.armor = target_armor;
                        }
                        self.combat_hits_validated += 1;
                        self.combat_events += 1;
                        self.db_dirty = true;
                        let ammo_name = melee_ammo_type(weapon_classname.as_deref(), attack_kind);
                        self.broadcast_close_combat_effects(
                            server,
                            target_oid,
                            hit_zone_idx,
                            ammo_name,
                            "Hit_MeatBones",
                            input.hit_pos,
                            sess.spawn_pos,
                        );
                        if spec.is_sharp && dmg.bleeding_added > 0 {
                            let dx = input.hit_pos[0] - sess.spawn_pos[0];
                            let dy = input.hit_pos[1] - (sess.spawn_pos[1] + 1.3);
                            let dz = input.hit_pos[2] - sess.spawn_pos[2];
                            let len = (dx * dx + dy * dy + dz * dz).sqrt().max(1e-4);
                            let blood_splat = ImpactEffectsMsg {
                                msg_type: MSG_IMPACT_EFFECTS_SOURCES,
                                sources: Vec::new(),
                                direct_hit_oid: target_oid,
                                component_index: hit_zone_idx,
                                ammo_type: ammo_name.to_owned(),
                                surface: "Hit_MeatBones".to_owned(),
                                is_water: false,
                                pos: Some(input.hit_pos),
                                surf_normal: Some([-dx / len, -dy / len, -dz / len]),
                                in_speed: Some([dx / len * 300.0, dy / len * 300.0, dz / len * 300.0]),
                                energy_factor: 1.0,
                                explosion_factor: 0.0,
                                surface_noise_multiplier: 1.0,
                                ..Default::default()
                            };
                            self.broadcast_impact_effects(server, &blood_splat, input.hit_pos);
                        }
                        if let Ok(dh) = SyncJunctureMsg::damage_hit(
                            1,
                            0.0,
                            dmg.health_damage_applied,
                            false,
                            dmg.unconscious,
                        ) && let Ok(pkt) = ReplicationMessage::SyncJuncture(dh).encode_framed()
                        {
                            let _ = server.send_reliable_game_message(target_session, &pkt);
                        }
                        let _ = self.world_runtime.set_entity_health(
                            target_net_id,
                            dmg.global_health_level,
                            dmg.is_destroyed,
                            now_ms,
                        );
                        self.sync_session_vitals(server, target_session);
                        if dmg.killed {
                            self.finalize_player_death(
                                server,
                                target_session,
                                attacker_oid,
                                attacker_oid,
                                hit_zone == HitZone::Head,
                                now_ms,
                            );
                        }
                    } else if !r.accepted {
                        self.combat_anticheat_denials += 1;
                    }
                }
            } else if let Some(synth_uid) = self
                .synthetic_peers
                .iter()
                .find(|p| p.object_id == target_oid)
                .map(|p| p.uid.clone())
            {
                let mut armor = ArmorProfile::none();
                let mut stamina_handler = self.session_stamina.remove(&session).unwrap_or_default();
                let res = self.enforce_mission.player_sim_mut(&synth_uid).map(|sim| {
                    resolve_melee_attack_against_player(
                        &mut stamina_handler,
                        weapon_classname.as_deref(),
                        &input,
                        &mut sim.vitals,
                        &mut armor,
                    )
                });
                let next_stamina = stamina_handler.stamina;
                self.session_stamina.insert(session, stamina_handler);
                if let Some(sess_mut) = self.sessions.get_mut(&session) {
                    sess_mut.stamina = next_stamina;
                }
                if let Some(r) = res
                    && r.accepted
                    && let Some(dmg) = r.damage
                {
                    self.combat_hits_validated += 1;
                    self.combat_events += 1;
                    let _ = self.world_runtime.set_entity_health(
                        target_net_id,
                        dmg.global_health_level,
                        dmg.is_destroyed,
                        now_ms,
                    );
                    if dmg.killed {
                        self.kills_recorded += 1;
                        self.emit_entity_kill_event(
                            server,
                            target_oid,
                            attacker_oid,
                            attacker_oid,
                            hit_zone == HitZone::Head,
                        );
                    }
                }
            }
        } else {
            let stamina_handler = self.session_stamina.entry(session).or_default();
            let attack_kind = if stamina_handler.stamina <= 0.0 {
                MeleeAttackKind::Light
            } else {
                attack_kind
            };
            stamina_handler.consume_melee(attack_kind.is_heavy());
            let next_stamina = stamina_handler.stamina;
            if let Some(sess_mut) = self.sessions.get_mut(&session) {
                sess_mut.stamina = next_stamina;
            }
            let origin = [sess.spawn_pos[0], sess.spawn_pos[1] + 1.3, sess.spawn_pos[2]];
            let (sin_y, cos_y) = sess.spawn_yaw.sin_cos();
            let forward = [sin_y, 0.0, cos_y];
            let _ = self.resolve_player_raycast_or_melee(
                server,
                session,
                origin,
                forward,
                None,
                Some(spec.profile_for(attack_kind)),
                spec.reach_m,
                journal,
            );
        }

        self.sync_session_vitals(server, session);
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn dispatch_client_udt_entry<
        I: DatagramIo,
        N: ControlNotifier,
        A: MissAdmissionPolicy,
        C: ProcessedServices,
    >(
        &mut self,
        server: &mut ServerInputRuntime<I, N, A, C>,
        session: SessionId,
        entry: &[u8],
        source: SocketAddr,
        journal: &Journal,
    ) {
        let now_ms = self.elapsed_ms();
        let decoded = decode_udt(entry);
        let trace_enabled = if let Some(sess) = self.sessions.get_mut(&session) {
            if sess.udt_trace_count < 50 {
                sess.udt_trace_count += 1;
                true
            } else {
                false
            }
        } else {
            false
        };

        let resolved_desc;
        match &decoded {
            DecodedUdt::StandardActionStart(payload) => {
                let effective_main_oid = payload
                    .main_item_oid
                    .filter(|&oid| oid != 0)
                    .or_else(|| self.session_hands_item.get(&session).copied())
                    .or_else(|| {
                        let p_oid = self.sessions.get(&session)?.world_object_id?;
                        self.world_runtime.registry().iter_active().find_map(|obj| {
                            matches!(
                                self.world_runtime.item_location(obj.net_id),
                                Some(CreateLocation::Hands { parent_net_id }) if *parent_net_id == p_oid
                            )
                            .then_some(obj.object_id)
                        })
                    });
                let main_item_classname = effective_main_oid
                    .and_then(|oid| self.world_runtime.registry().get_by_object_id(oid))
                    .map(|obj| obj.shape.clone());
                let target_classname = payload
                    .target_oid
                    .filter(|&oid| oid != 0)
                    .and_then(|oid| self.world_runtime.registry().get_by_object_id(oid))
                    .map(|obj| obj.shape.clone());

                let tracked_qty = effective_main_oid
                    .and_then(|oid| self.world_runtime.registry().get_by_object_id(oid))
                    .and_then(|obj| self.world_runtime.item_quantity(obj.net_id));
                let mut next = PlayerActionState::Idle;
                let k = next.resolve_start(
                    payload,
                    main_item_classname.as_deref(),
                    target_classname.as_deref(),
                    now_ms,
                );
                let allowed = self.validate_use(
                    session,
                    payload.action_id,
                    k,
                    effective_main_oid,
                    payload.target_oid,
                    payload.cursor_hit_pos,
                ) && self.validate_m2_action(
                    session,
                    payload.action_id,
                    k,
                    effective_main_oid,
                    payload.target_oid,
                    payload.cursor_hit_pos,
                );
                if let Some(ack_id) = payload.ack_id
                    && let Ok(ack_pkt) = ReplicationMessage::SyncJuncture(SyncJunctureMsg {
                        juncture_id: if allowed {
                            SJ_ACTION_ACK_ACCEPT
                        } else {
                            dayz_world::replication_wire::SJ_ACTION_ACK_REJECT
                        },
                        params: encode_ack_accept(ack_id),
                    })
                    .encode_framed()
                {
                    let _ = server.send_reliable_game_message(session, &ack_pkt);
                }
                if !allowed {
                    return;
                }
                self.stop_cooking(session);
                let (kind, is_active_continuous) = {
                    let Some(sess) = self.sessions.get_mut(&session) else {
                        return;
                    };
                    sess.raised_megaphone = None;
                    sess.action_state = next;
                    if let PlayerActionState::Active(ref mut active) = sess.action_state {
                        if matches!(
                            active.kind,
                            ResolvedActionKind::Treatment
                                | ResolvedActionKind::Field
                                | ResolvedActionKind::Craft { .. }
                                | ResolvedActionKind::BuildOrDismantle { .. }
                                | ResolvedActionKind::ComboLock { .. }
                                | ResolvedActionKind::IgniteFireplace
                                | ResolvedActionKind::ExtinguishFireplace
                                | ResolvedActionKind::CookOnStick
                                | ResolvedActionKind::GiveBloodOrSaline
                                | ResolvedActionKind::Splint
                                | ResolvedActionKind::RepairItem
                                | ResolvedActionKind::LoadMagazine
                                | ResolvedActionKind::EmptyMagazine
                                | ResolvedActionKind::UnpackBox
                                | ResolvedActionKind::CombatTrapAction
                                | ResolvedActionKind::Restrain
                                | ResolvedActionKind::VehicleRepair { .. }
                        ) {
                            active.main_item_oid = if payload.action_id == 155 { None } else { effective_main_oid };
                        }
                        let consumable_eff = match active.kind {
                            ResolvedActionKind::Consumable(eff)
                            | ResolvedActionKind::ForceFeedTarget(eff)
                                if eff != ConsumableEffect::campfire() =>
                            {
                                Some(eff)
                            }
                            ResolvedActionKind::BandageTarget => {
                                Some(ConsumableEffect::medical_bandage())
                            }
                            _ => None,
                        };
                        if let Some(eff) = consumable_eff {
                            if active.main_item_oid.is_none() || active.main_item_oid == Some(0) {
                                active.main_item_oid = effective_main_oid;
                            }
                            if let Some(q) = tracked_qty
                                && !matches!(eff, ConsumableEffect::Medical(_))
                            {
                                let rate = consumption_rate(eff, q.quantity_max);
                                active.duration_ms = ((q.quantity.max(1.0) / rate) * 1000.0)
                                    .ceil()
                                    .clamp(1_000.0, 30_000.0)
                                    as u64;
                            }
                        } else if matches!(
                            active.kind,
                            ResolvedActionKind::CookOnStick
                                | ResolvedActionKind::DrinkWaterSource
                                | ResolvedActionKind::WashHands
                                | ResolvedActionKind::EatSnow
                        ) {
                            active.duration_ms = 60_000;
                        }
                    }
                    sess.climbing_ladder = matches!(k, ResolvedActionKind::EnterLadder);
                    sess.ladder_anchor_pos = sess.climbing_ladder.then_some(sess.spawn_pos);
                    let active = matches!(sess.action_state, PlayerActionState::Active(_));
                    (k, active)
                };

                match kind {
                    ResolvedActionKind::StaticOrDynamicDoor { want_open } => {
                        let target_oid = payload.target_oid.unwrap_or(0);
                        let component_idx = payload.component_idx.unwrap_or(0);
                        let gate_toggle = if target_oid != 0
                            && let Some(nid) = self
                                .world_runtime
                                .registry()
                                .get_by_object_id(target_oid)
                                .map(|o| o.net_id)
                            && self.accessible(session,target_oid).is_some()
                            && let Some(st) = self.base_structures.get_mut(&nid)
                        {
                            let snap = st.toggle_gate(want_open).ok().map(|_| st.clone());
                            Some((nid, snap))
                        } else {
                            None
                        };
                        let handled_gate = if let Some((nid, snap)) = gate_toggle {
                            if let Some(st_snap) = snap {
                                self.save_structure(nid);
                                self.broadcast_base_structure_sync(
                                    server,
                                    nid,
                                    &st_snap,
                                    Some(session),
                                );
                            }
                            true
                        } else {
                            false
                        };
                        if handled_gate {
                            resolved_desc = "fence_gate_toggled_or_locked";
                        } else if self.handle_static_door_action(
                            server,
                            session,
                            target_oid,
                            payload.target_parent_oid,
                            component_idx,
                            None,
                            payload.cursor_hit_pos,
                            want_open,
                            entry,
                            source,
                            journal,
                        ) {
                            resolved_desc = "static_door_toggled";
                        } else if target_oid != 0
                            && let Some((uid, ppos)) = self
                                .sessions
                                .get(&session)
                                .map(|s| (s.uid.clone(), s.spawn_pos))
                            && self.apply_and_broadcast_door_toggle(
                                server,
                                &uid,
                                target_oid,
                                component_idx.max(0) as u32,
                                ppos,
                                Some(source),
                                journal,
                            )
                        {
                            resolved_desc = "dynamic_door_toggled";
                        } else {
                            if self.door_fail_log_count < 500 {
                                self.door_fail_log_count += 1;
                                eprintln!(
                                    "[stage4] t={now_ms}ms door_unresolved action_id={} target={target_oid:#x} parent={:?} comp={component_idx} hit={:?}",
                                    payload.action_id, payload.target_parent_oid, payload.cursor_hit_pos
                                );
                            }
                            resolved_desc = "door_unresolved";
                        }
                    }
                    ResolvedActionKind::EnterLadder => {
                        let climbing = self
                            .sessions
                            .get(&session)
                            .is_some_and(|s| s.climbing_ladder);
                        resolved_desc = if climbing {
                            "ladder_enter"
                        } else {
                            "ladder_enter_rejected"
                        };
                    }
                    ResolvedActionKind::ExitLadder => {
                        resolved_desc = "ladder_exit";
                    }
                    ResolvedActionKind::Field => {
                        if is_active_continuous {
                            resolved_desc = "field_started";
                        } else {
                            let skinned_corpse_drops = self
                                .capture_skinning_corpse_drops(payload.action_id, payload.target_oid);
                            if self
                                .finish_field(
                                    server,
                                    session,
                                    payload.action_id,
                                    effective_main_oid,
                                    payload.target_oid,
                                    payload.cursor_hit_pos,
                                    payload.component_idx,
                                    now_ms,
                                )
                                .is_some()
                            {
                                if !skinned_corpse_drops.is_empty() {
                                    self.register_skinned_corpse_drops(&skinned_corpse_drops);
                                }
                                resolved_desc = "field_completed";
                            } else {
                                resolved_desc = "field_rejected";
                            }
                        }
                    }
                    ResolvedActionKind::Consumable(eff)
                    | ResolvedActionKind::ForceFeedTarget(eff) => {
                        if !is_active_continuous {
                            let Some(patient) =
                                self.patient(session, payload.action_id, payload.target_oid)
                            else {
                                return;
                            };
                            self.step_consumable_action(
                                server,
                                session,
                                patient,
                                eff,
                                effective_main_oid,
                                1.0,
                                true,
                                now_ms,
                            );
                        }
                        resolved_desc = "consumable_started";
                    }
                    ResolvedActionKind::BandageTarget => {
                        resolved_desc = "bandage_target";
                    }
                    ResolvedActionKind::DrinkWaterSource => {
                        let _ = self.apply_player_consumable(
                            server,
                            session,
                            ConsumableEffect::Drink { water: 30.0 },
                        );
                        if payload.action_id == 159
                            && let Some(uid) = self.sessions.get(&session).map(|s| s.uid.clone())
                            && let Some(sim) = self.enforce_mission.player_sim_mut(&uid)
                        {
                            sim.medical.trigger_disease(DiseaseKind::Cholera, 0.20);
                        }
                        resolved_desc = "water_source_drink";
                    }
                    ResolvedActionKind::WashHands => {
                        self.execute_wash_hands(server, session);
                        resolved_desc = "wash_hands";
                    }
                    ResolvedActionKind::EatSnow => {
                        self.execute_eat_snow(server, session, 20.0, 0.15);
                        resolved_desc = "eat_snow";
                    }
                    ResolvedActionKind::PlaceFireplace => {
                        if !is_active_continuous {
                            self.execute_place_fireplace(
                                server,
                                session,
                                payload.action_id,
                                effective_main_oid,
                                payload.target_oid,
                                payload.cursor_hit_pos,
                                now_ms,
                            );
                        }
                        resolved_desc = "place_fireplace";
                    }
                    ResolvedActionKind::RepairItem => {
                        if !is_active_continuous {
                            self.execute_repair_item(
                                server,
                                session,
                                payload.main_item_oid,
                                payload.target_oid,
                                now_ms,
                            );
                        }
                        resolved_desc = "repair_item";
                    }
                    ResolvedActionKind::TakeOrMoveItem { .. } => {
                        // Retail `ActionTakeItemToHands` / `ActionTakeItem` do `ClearActionJuncture` on
                        // dedicated server and rely on the client's `PredictiveTakeEntityToHands` ->
                        // `INPUT_UDT_INVENTORY(8)` -> `SJ_INVENTORY(5)` flow once the action ACK arrives.
                        resolved_desc = "take_item";
                    }
                    ResolvedActionKind::DropOrSwapItem { is_swap } => {
                        if payload.action_id == 49
                            && !is_swap
                            && let Some((p_oid, ppos, pyaw)) = self
                                .sessions
                                .get(&session)
                                .and_then(|s| s.world_object_id.map(|oid| (oid, s.spawn_pos, s.spawn_yaw)))
                            && let Some(item_oid) = effective_main_oid
                            && let Some((item_net_id, item_shape)) = self
                                .world_runtime
                                .registry()
                                .get_by_object_id(item_oid)
                                .map(|o| (o.net_id, o.shape.clone()))
                        {
                            let drop_pos = self.resolve_drop_surface_pos(ppos, pyaw, 0.35);
                            let (_, drop_quat) = self.ground_drop_orientation(
                                &item_shape,
                                pyaw,
                                item_oid ^ now_ms,
                            );
                                let loc = CreateLocation::Ground {
                                    position: drop_pos,
                                    quat: drop_quat,
                                };
                                if let Ok(hier_pkt) =
                                    self.world_runtime
                                        .move_inventory_item(item_net_id, loc, now_ms)
                                {
                                    if self.session_hands_item.get(&session) == Some(&item_oid) {
                                        self.session_hands_item.remove(&session);
                                    }
                                    if let Ok(udt) = super::action_manager::encode_hand_event_drop_udt(
                                        p_oid,
                                        None,
                                        item_oid,
                                        -1,
                                        drop_pos,
                                        drop_quat,
                                    ) && let Ok(sj_pkt) = ReplicationMessage::SyncJuncture(SyncJunctureMsg {
                                        juncture_id: SJ_INVENTORY,
                                        params: udt,
                                    })
                                    .encode_framed()
                                    {
                                        let _ = server.send_reliable_game_message(session, &sj_pkt);
                                    }
                                    self.broadcast_bubble_excluding_session(
                                        server,
                                        drop_pos,
                                        session,
                                        &hier_pkt,
                                    );
                                    self.inventory_ops_applied += 1;
                                self.mark_inventory_dirty(session);
                                self.db_dirty = true;
                            }
                        }
                        resolved_desc = "drop_or_swap_item";
                    }
                    ResolvedActionKind::IgniteFireplace => {
                        if !is_active_continuous {
                            self.execute_fireplace_ignite(
                                server,
                                session,
                                payload.main_item_oid,
                                payload.target_oid,
                                now_ms,
                            );
                        }
                        resolved_desc = "ignite_fireplace";
                    }
                    ResolvedActionKind::ExtinguishFireplace => {
                        if !is_active_continuous {
                            self.execute_fireplace_extinguish(server, session, effective_main_oid, payload.target_oid, now_ms);
                        }
                        resolved_desc = "extinguish_fireplace";
                    }
                    ResolvedActionKind::CookOnStick => {
                        self.execute_cook_on_stick(
                            session,
                            effective_main_oid,
                            payload.target_oid,
                        );
                        resolved_desc = "cook_on_stick";
                    }
                    ResolvedActionKind::Craft { recipe_id } => {
                        if !is_active_continuous {
                            self.execute_craft_completion(
                                server,
                                session,
                                payload.action_id,
                                recipe_id.or(payload.recipe_id),
                                payload.main_item_oid,
                                payload.target_oid,
                                now_ms,
                            );
                        }
                        resolved_desc = "craft_started";
                    }
                    ResolvedActionKind::BuildOrDismantle { is_dismantle } => {
                        if !is_active_continuous {
                            self.execute_build_or_dismantle(
                                server,
                                session,
                                payload.action_id,
                                is_dismantle,
                                effective_main_oid,
                                payload.target_oid,
                                payload.part_type.as_deref(),
                                now_ms,
                            );
                        }
                        resolved_desc = "build_or_dismantle";
                    }
                    ResolvedActionKind::ComboLock { is_next_dial, .. } => {
                        if !is_active_continuous || is_next_dial {
                            self.handle_combo_lock_action(
                                server,
                                session,
                                payload.action_id,
                                effective_main_oid,
                                payload.target_oid,
                                is_next_dial,
                            );
                        }
                        resolved_desc = if is_next_dial {
                            "combo_lock_next_dial"
                        } else {
                            "combo_lock_dial"
                        };
                    }
                    ResolvedActionKind::FirearmAction => {
                        resolved_desc = self.execute_firearm_standard_action(
                            server,
                            session,
                            payload.action_id,
                            payload.target_oid,
                            now_ms,
                        );
                    }
                    ResolvedActionKind::LoadMagazine => {
                        resolved_desc = if is_active_continuous {
                            "load_magazine_started"
                        } else {
                            self.execute_load_magazine(
                                server,
                                session,
                                effective_main_oid,
                                payload.target_oid,
                                now_ms,
                            )
                        };
                    }
                    ResolvedActionKind::EmptyMagazine => {
                        resolved_desc = if is_active_continuous {
                            "empty_magazine_started"
                        } else {
                            self.execute_empty_magazine(
                                server,
                                session,
                                effective_main_oid,
                                now_ms,
                            )
                        };
                    }
                    ResolvedActionKind::UnpackBox => {
                        resolved_desc = if is_active_continuous {
                            "unpack_box_started"
                        } else {
                            self.execute_unpack_box(
                                server,
                                session,
                                effective_main_oid,
                                now_ms,
                            )
                        };
                    }
                    ResolvedActionKind::CombatTrapAction => {
                        resolved_desc = if is_active_continuous {
                            "combat_trap_started"
                        } else {
                            self.execute_combat_trap_action(
                                server,
                                session,
                                payload.action_id,
                                effective_main_oid,
                                payload.target_oid,
                                payload.cursor_hit_pos,
                                payload.component_idx,
                                now_ms,
                                Some(journal),
                            )
                        };
                    }
                    ResolvedActionKind::Treatment
                    | ResolvedActionKind::Splint
                    | ResolvedActionKind::Restrain
                    | ResolvedActionKind::Unrestrain
                    | ResolvedActionKind::GiveBloodOrSaline
                    | ResolvedActionKind::CheckPulse => {
                        if !is_active_continuous || matches!(kind, ResolvedActionKind::CheckPulse) {
                            self.execute_medical_action(
                                server,
                                session,
                                payload.action_id,
                                kind,
                                effective_main_oid,
                                payload.target_oid,
                                now_ms,
                                Some(journal),
                            );
                        }
                        resolved_desc = "medical_action";
                    }
                    ResolvedActionKind::VehicleGetIn
                    | ResolvedActionKind::VehicleGetOut
                    | ResolvedActionKind::VehicleSwitchSeat
                    | ResolvedActionKind::VehicleStartEngine
                    | ResolvedActionKind::VehicleStopEngine
                    | ResolvedActionKind::VehicleFillFluid { .. }
                    | ResolvedActionKind::VehicleDoor { .. }
                    | ResolvedActionKind::VehicleLights
                    | ResolvedActionKind::VehicleHorn { .. }
                    | ResolvedActionKind::VehiclePush { .. }
                    | ResolvedActionKind::VehicleRepair { .. } => {
                        if !is_active_continuous {
                            resolved_desc = self.execute_vehicle_action(
                                server,
                                session,
                                kind,
                                if matches!(kind, ResolvedActionKind::VehicleRepair { .. }) {
                                    effective_main_oid
                                } else {
                                    payload.main_item_oid
                                },
                                payload.target_oid,
                                payload.component_idx,
                                payload.part_type.as_deref(),
                                now_ms,
                            );
                        } else {
                            resolved_desc = "vehicle_action_started";
                        }
                    }
                    ResolvedActionKind::OpenItem => {
                        resolved_desc = self.execute_open_item(
                            server,
                            session,
                            payload.main_item_oid,
                            now_ms,
                        );
                    }
                    ResolvedActionKind::ToggleBarrel {
                        want_open,
                        is_holes,
                    } => {
                        resolved_desc = self.execute_toggle_barrel(
                            server,
                            session,
                            payload.target_oid,
                            want_open,
                            is_holes,
                        );
                    }
                    ResolvedActionKind::ToggleEnergyItem { turn_on } => {
                        resolved_desc = self.execute_toggle_energy_item(
                            server,
                            session,
                            payload.main_item_oid,
                            payload.target_oid,
                            turn_on,
                            now_ms,
                        );
                    }
                    ResolvedActionKind::GroundTransmitter { action_id } => {
                        resolved_desc = self.execute_ground_transmitter_action(
                            server,
                            session,
                            action_id,
                            payload.target_oid,
                            now_ms,
                        );
                    }
                    ResolvedActionKind::ArmExplosive => {
                        if !is_active_continuous {
                            self.execute_arm_explosive(
                                session,
                                payload.main_item_oid,
                                payload.target_oid,
                                now_ms,
                            );
                        }
                        resolved_desc = "arm_explosive";
                    }
                    ResolvedActionKind::DisarmExplosive => {
                        self.execute_disarm_explosive(
                            session,
                            payload.main_item_oid,
                            payload.target_oid,
                        );
                        resolved_desc = "disarm_explosive";
                    }
                    ResolvedActionKind::NoOpAccepted if payload.action_id == 130 => {
                        let tuned = if let Some(item) = self.session_hands_item.get(&session)
                            .filter(|&&oid| Some(oid) == effective_main_oid)
                            .and_then(|oid| self.world_runtime.registry().get_by_object_id(*oid))
                            && Self::is_radio_or_broadcaster_shape(&item.shape)
                            && let Some(power) = self.active_energy_items.get_mut(&item.net_id)
                            && power.switched_on && power.energy_remaining > 0.0
                        {
                            // Eight local presets until a map supplies a frequency plan.
                            power.radio_channel = (power.radio_channel + 1) % 8;
                            true
                        } else {
                            false
                        };
                        if tuned {
                            self.sync_session_radio_freq(session);
                            resolved_desc = "radio_tuned";
                        } else {
                            resolved_desc = "radio_unavailable";
                        }
                    }
                    ResolvedActionKind::NoOpAccepted if payload.action_id == 192 => {
                        if let Some(s) = self.sessions.get_mut(&session) {
                            s.raised_megaphone = effective_main_oid.filter(|oid| {
                                self.session_hands_item.get(&session) == Some(oid)
                                    && main_item_classname.as_deref()
                                        .is_some_and(|name| name.eq_ignore_ascii_case("Megaphone"))
                            });
                        }
                        resolved_desc = "megaphone_raise";
                    }
                    ResolvedActionKind::NoOpAccepted => {
                        resolved_desc = "action_accepted";
                    }
                }
            }
            DecodedUdt::StandardActionInputEnd => {
                self.stop_cooking(session);
                if let Some(sess) = self.sessions.get_mut(&session) {
                    sess.raised_megaphone = None;
                    let ended = sess.action_state.end_or_interrupt();
                    if matches!(ended, Some(ResolvedActionKind::EnterLadder)) {
                        sess.climbing_ladder = false;
                        sess.ladder_anchor_pos = None;
                        sess.fall_peak_y = None;
                        sess.fall_descending_ticks = 0;
                    }
                }
                resolved_desc = "action_input_ended";
            }
            DecodedUdt::StandardActionEndRequest => {
                self.stop_cooking(session);
                let cmd_id = parse_action_end_request_command_id(entry).unwrap_or(0);
                let ended = if let Some(sess) = self.sessions.get_mut(&session) {
                    sess.raised_megaphone = None;
                    let e = sess.action_state.end_or_interrupt();
                    if matches!(e, Some(ResolvedActionKind::EnterLadder)) {
                        sess.climbing_ladder = false;
                        sess.ladder_anchor_pos = None;
                        sess.fall_peak_y = None;
                        sess.fall_descending_ticks = 0;
                    }
                    e
                } else {
                    None
                };
                if cmd_id == CMD_ACTIONINT_INTERRUPT
                    && ended.is_some()
                    && let Ok(pkt) = ReplicationMessage::SyncJuncture(SyncJunctureMsg {
                        juncture_id: SJ_ACTION_INTERRUPT,
                        params: encode_action_interrupt(),
                    })
                    .encode_framed()
                {
                    let _ = server.send_reliable_game_message(session, &pkt);
                }
                resolved_desc = if cmd_id == CMD_ACTIONINT_INTERRUPT {
                    "action_interrupted"
                } else {
                    "action_ended"
                };
            }
            DecodedUdt::WeaponAction {
                action_id,
                ack_id,
                target_mag_oid,
                inv_loc,
            } => {
                resolved_desc = self.handle_weapon_action_udt(
                    server,
                    session,
                    *action_id,
                    *ack_id,
                    *target_mag_oid,
                    inv_loc.as_ref(),
                    now_ms,
                );
            }
            DecodedUdt::WeaponRemoteEvent {
                event_id,
                player_oid,
                ..
            } => {
                // Animation notifications must not independently commit an inventory
                // change, clear a jam, or toggle a mode a second time.
                if matches!(
                    WeaponRemoteEventKind::from_packed_or_id(*event_id),
                    WeaponRemoteEventKind::Mechanism
                ) && (*player_oid == 0
                    || self.sessions.get(&session).and_then(|s| s.world_object_id)
                        == Some(*player_oid))
                    && let Some((_, nid, _)) = self.held_firearm(session)
                {
                    let mag_info = self.attached_magazine(nid);
                    let mut mag_cnt = mag_info
                        .as_ref()
                        .map(|(mag_nid, _, mag_cls)| self.magazine_count(*mag_nid, mag_cls));
                    if let Some(weapon) = self.weapon_states.get_mut(&nid) {
                        weapon.attached_mag_oid = mag_info.as_ref().map(|(_, oid, _)| *oid);
                        let was_live = weapon.has_live_round();
                        weapon.apply_remote_event_with_mag(
                            *event_id,
                            mag_info.as_ref().map(|(_, oid, _)| *oid),
                            mag_cnt.as_mut(),
                        );
                        if !was_live
                            && weapon.has_live_round()
                            && let (Some((mag_nid, _, _)), Some(new_cnt)) = (mag_info, mag_cnt)
                        {
                            self.magazine_ammo.insert(mag_nid, new_cnt);
                            self.sync_magazine_quantity_if_tracked(
                                server, session, mag_nid, new_cnt, now_ms,
                            );
                            self.persist_weapon_or_mag_state(mag_nid);
                        }
                        self.persist_weapon_or_mag_state(nid);
                        self.mark_inventory_dirty(session);
                        self.db_dirty = true;
                    }
                }
                resolved_desc = "weapon_remote_event";
            }
            DecodedUdt::WeaponLift { lifted, .. } => {
                let mut pw = ParamsWriter::with_capacity(2);
                pw.write_bool(*lifted);
                if let Ok(pkt) = ReplicationMessage::SyncJuncture(SyncJunctureMsg {
                    juncture_id: SJ_WEAPON_LIFT,
                    params: pw.into_bytes(),
                })
                .encode_framed()
                {
                    let _ = server.send_reliable_game_message(session, &pkt);
                }
                resolved_desc = "weapon_lift";
            }
            DecodedUdt::ResetAds => {
                if let Ok(pkt) = ReplicationMessage::SyncJuncture(SyncJunctureMsg {
                    juncture_id: SJ_ADS_RESET,
                    params: Vec::new(),
                })
                .encode_framed()
                {
                    let _ = server.send_reliable_game_message(session, &pkt);
                }
                resolved_desc = "reset_ads";
            }
            DecodedUdt::Inventory { raw } => {
                if !self.can_act_in_combat(session) {
                    if let Ok(fail_pkt) = ReplicationMessage::SyncJuncture(SyncJunctureMsg {
                        juncture_id: SJ_INVENTORY_FAILURE,
                        params: Vec::new(),
                    })
                    .encode_framed()
                    {
                        let _ = server.send_reliable_game_message(session, &fail_pkt);
                    }
                    self.combat_anticheat_denials += 1;
                    resolved_desc = "inventory_blocked_incapacitated";
                } else {
                let mut completed_drop_echo: Option<Vec<u8>> = None;
                let parsed_inv = parse_inventory_udt(raw);
                let Some(inv_payload) = parsed_inv else {
                    if self.udt_log_count < 40 {
                        self.udt_log_count += 1;
                        eprintln!(
                            "[stage4] t={now_ms}ms inventory_udt_unparsed_rejected len={} hex={}",
                            raw.len(),
                            hex_prefix(raw, 48),
                        );
                    }
                    if let Ok(fail_pkt) = ReplicationMessage::SyncJuncture(SyncJunctureMsg {
                        juncture_id: SJ_INVENTORY_FAILURE,
                        params: Vec::new(),
                    })
                    .encode_framed()
                    {
                        let _ = server.send_reliable_game_message(session, &fail_pkt);
                    }
                    self.combat_anticheat_denials += 1;
                    record(
                        journal,
                        Event {
                            stage: "inventory_udt_unparsed_rejected",
                            length: raw.len(),
                            source: Some(source),
                            sha256: None,
                            classification: Some("inventory_unparsed_denied"),
                            matched_header: None,
                        },
                    );
                    return;
                };
                {
                    let (player_uid, player_net_id, player_oid, player_pos, player_yaw) = self
                        .sessions
                        .get(&session)
                        .map(|s| {
                            (
                                s.uid.clone(),
                                s.world_net_id,
                                s.world_object_id.unwrap_or(0),
                                s.spawn_pos,
                                s.spawn_yaw,
                            )
                        })
                        .unwrap_or_else(|| (String::new(), None, 0, [0.0; 3], 0.0));
                    let mut all_valid = true;
                    let mut reject_reason: Option<&'static str> = None;
                    let mut reject_item = 0u64;
                    let mut custody_snapshots: Vec<(u64, Option<String>)> = Vec::with_capacity(2);
                    for mv in [inv_payload.primary.as_ref(), inv_payload.secondary.as_ref()]
                        .into_iter()
                        .flatten()
                    {
                        if mv.item_oid == 0 {
                            continue;
                        }
                        if self.anti_cheat_enabled {
                            let prev_owner = self
                                .gameplay_rpc
                                .inventory_validator()
                                .custody_owner(mv.item_oid)
                                .map(str::to_owned);
                            custody_snapshots.push((mv.item_oid, prev_owner));
                        }
                        if !self.anti_cheat_enabled && !self.validate_vehicle_move(player_oid, player_pos, mv) {
                            reject_reason = Some("invalid_vehicle_move");
                        } else if self.field_item_blocked(mv.item_oid, player_pos)
                            || self.combat_traps.is_item_locked(mv.item_oid)
                        {
                            reject_reason = Some("field_item_blocked");
                        } else if inv_payload.hand_event_id == Some(4) {
                            let held_in_hands = self.session_hands_item.get(&session) == Some(&mv.item_oid)
                                || player_net_id.is_some_and(|pnid| {
                                    self.world_runtime
                                        .registry()
                                        .get_by_object_id(mv.item_oid)
                                        .is_some_and(|o| {
                                            o.parent_net_id == Some(pnid)
                                                || (matches!(
                                                    mv.src,
                                                    Some(WireInventoryLocation::Hands { parent_oid, .. })
                                                        if parent_oid == 0 || parent_oid == player_oid
                                                ) && self
                                                    .root_entity_of(o.net_id)
                                                    .is_some_and(|(root, _, _)| root == pnid))
                                        })
                                });
                            if !held_in_hands {
                                reject_reason = Some("throw_not_held_in_hands");
                            } else if !matches!(mv.dst, WireInventoryLocation::Ground { .. }) {
                                reject_reason = Some("throw_dst_not_ground");
                            }
                        }
                        if reject_reason.is_none()
                            && self.anti_cheat_enabled
                            && let Err(reason) = self.validate_inventory_udt_move(
                                &player_uid,
                                player_net_id,
                                player_oid,
                                player_pos,
                                mv,
                            )
                        {
                            reject_reason = Some(reason);
                        }
                        if reject_reason.is_some() {
                            reject_item = mv.item_oid;
                            self.combat_anticheat_denials += 1;
                            all_valid = false;
                            break;
                        }
                    }
                    if !all_valid {
                        for (oid, prev_owner) in custody_snapshots.into_iter().rev() {
                            let validator = self.gameplay_rpc.inventory_validator_mut();
                            validator.release_in_flight(oid);
                            validator.commit_custody(oid, prev_owner.as_deref());
                        }
                        if self.udt_log_count < 40 {
                            eprintln!(
                                "[stage4] t={now_ms}ms inventory_udt_rejected reason={reject_reason:?} cmd={} hand_ev={:?} item={reject_item:#x} ppos={player_pos:?}",
                                inv_payload.command_type,
                                inv_payload.hand_event_id,
                            );
                        }
                        if let Ok(fail_pkt) = ReplicationMessage::SyncJuncture(SyncJunctureMsg {
                            juncture_id: SJ_INVENTORY_FAILURE,
                            params: Vec::new(),
                        })
                        .encode_framed()
                        {
                            let _ = server.send_reliable_game_message(session, &fail_pkt);
                        }
                        record(
                            journal,
                            Event {
                                stage: "inventory_udt_rejected",
                                length: raw.len(),
                                source: Some(source),
                                sha256: None,
                                classification: Some("inventory_anticheat_denied"),
                                matched_header: None,
                            },
                        );
                        return;
                    }
                    for mv in [inv_payload.primary.as_ref(), inv_payload.secondary.as_ref()]
                        .into_iter()
                        .flatten()
                    {
                        if mv.item_oid == 0 {
                            continue;
                        }
                        if mv.item_oid == player_oid {
                            let action = if let WireInventoryLocation::Vehicle { parent_oid, idx, .. } = mv.dst {
                                let kind = if self.player_vehicle_seat.contains_key(&player_oid) {
                                    ResolvedActionKind::VehicleSwitchSeat
                                } else {
                                    ResolvedActionKind::VehicleGetIn
                                };
                                Some((kind, Some(parent_oid), Some(idx)))
                            } else if matches!(mv.src, Some(WireInventoryLocation::Vehicle { .. })) {
                                Some((ResolvedActionKind::VehicleGetOut, None, None))
                            } else { None };
                            if let Some((kind, target, idx)) = action {
                                self.execute_vehicle_action(server, session, kind, None, target, idx, None, now_ms);
                            }
                            continue;
                        }
                        let previous_vehicle = self.vehicle_root(mv.item_oid);
                        if let Some(root) = previous_vehicle {
                            self.ensure_vehicle_state(root);
                        }
                        if let WireInventoryLocation::Attachment { parent_oid, .. } = mv.dst
                            && let Some(root) = self.vehicle_root(parent_oid)
                        {
                            self.ensure_vehicle_state(root);
                        }
                        let item_shape_opt = self
                            .world_runtime
                            .registry()
                            .get_by_object_id(mv.item_oid)
                            .map(|o| o.shape.clone());
                        if let Some(WireInventoryLocation::Attachment { parent_oid, .. }) =
                            mv.src.as_ref()
                            && *parent_oid != 0
                            && let Some((parent_net_id, parent_shape)) = self
                                .world_runtime
                                .registry()
                                .get_by_object_id(*parent_oid)
                                .map(|o| (o.net_id, o.shape.clone()))
                        {
                            let item_cls = item_shape_opt.clone().unwrap_or_default();
                            if self.weapon_states.contains_key(&parent_net_id)
                                || dayz_world::is_firearm_weapon_class(&parent_shape)
                            {
                                let w = self.ensure_weapon_state_mut(parent_net_id, &parent_shape);
                                w.on_attachment_changed(mv.item_oid, &item_cls, false);
                                if w.attached_mag_oid == Some(mv.item_oid) {
                                    w.attached_mag_oid = None;
                                }
                            }
                        }
                        if let WireInventoryLocation::Attachment { parent_oid, .. } = &mv.dst
                            && *parent_oid != 0
                            && let Some((parent_net_id, parent_shape)) = self
                                .world_runtime
                                .registry()
                                .get_by_object_id(*parent_oid)
                                .map(|o| (o.net_id, o.shape.clone()))
                        {
                            let item_cls = item_shape_opt.clone().unwrap_or_default();
                            if self.weapon_states.contains_key(&parent_net_id)
                                || dayz_world::is_firearm_weapon_class(&parent_shape)
                            {
                                let w = self.ensure_weapon_state_mut(parent_net_id, &parent_shape);
                                w.on_attachment_changed(mv.item_oid, &item_cls, true);
                                if item_cls.to_ascii_lowercase().starts_with("mag_")
                                    && w.attached_mag_oid.is_none()
                                {
                                    w.attached_mag_oid = Some(mv.item_oid);
                                }
                            }
                        }
                        let drop_pos = self.resolve_drop_surface_pos(player_pos, player_yaw, 0.35);
                        let (_, drop_quat) = self.ground_drop_orientation(
                            item_shape_opt.as_deref().unwrap_or(""),
                            player_yaw,
                            mv.item_oid ^ now_ms,
                        );
                        let fallback_pos = if inv_payload.hand_event_id == Some(3) {
                            drop_pos
                        } else {
                            self.resolve_drop_surface_pos(player_pos, player_yaw, 0.0)
                        };
                        let mut resolved_drop_ground: Option<([f32; 3], [f32; 4])> = None;
                        let mut lifted_sync_move_dst: Option<([f32; 3], [f32; 4])> = None;
                        if let Some(item_net_id) = self
                            .world_runtime
                            .registry()
                            .get_by_object_id(mv.item_oid)
                            .map(|o| o.net_id)
                            && let Some(mut loc) = Self::wire_location_to_create_location(
                                &mv.dst,
                                fallback_pos,
                                drop_quat,
                            )
                        {
                            if inv_payload.hand_event_id != Some(4)
                                && let CreateLocation::Ground {
                                    ref mut position,
                                    quat,
                                } = loc
                            {
                                let orig_pos = *position;
                                *position = self.sanitize_ground_drop_pos(player_pos, orig_pos);
                                if inv_payload.hand_event_id == Some(3) {
                                    resolved_drop_ground = Some((*position, quat));
                                } else if (inv_payload.command_type == 0
                                    || inv_payload.command_type == 1)
                                    && *position != orig_pos
                                {
                                    lifted_sync_move_dst = Some((*position, quat));
                                }
                            }
                            if inv_payload.hand_event_id == Some(4) {
                                let flight = if let Some(force) = inv_payload.throw_force {
                                    let start_pos = match loc {
                                        CreateLocation::Ground { position, .. }
                                            if position != [0.0; 3] =>
                                        {
                                            position
                                        }
                                        _ => [player_pos[0], player_pos[1] + 1.35, player_pos[2]],
                                    };
                                    Toss::from_throw(start_pos, force, now_ms)
                                } else {
                                    Toss::new(player_pos, player_yaw, now_ms)
                                };
                                loc = CreateLocation::Ground {
                                    position: flight.position,
                                    quat: drop_quat,
                                };
                                eprintln!(
                                    "[stage4] t={now_ms}ms hand_event_throw item={:#x} force={:?} start_pos={:?}",
                                    mv.item_oid,
                                    inv_payload.throw_force,
                                    flight.position,
                                );
                                let v0 = flight.initial_speed();
                                let max_radius_m = ((v0 * v0 / 9.81) + 20.0).clamp(15.0, 60.0);
                                if self.recently_thrown_items.len() >= 512 {
                                    self.recently_thrown_items.retain(|_, v| {
                                        now_ms.saturating_sub(v.thrown_at_ms) < 600_000
                                    });
                                }
                                self.recently_thrown_items.insert(
                                    item_net_id,
                                    ThrownItemEnvelope {
                                        start_pos: flight.position,
                                        max_radius_m,
                                        thrown_at_ms: now_ms,
                                    },
                                );
                                self.throws.insert(item_net_id, (flight, player_pos[1]));
                            }
                            // Use the server's old location, including for hand events
                            // that omit a source. Change parts only after the move succeeds.
                            let mounted = |location: Option<&CreateLocation>| match location {
                                Some(CreateLocation::Attachment { parent_net_id, .. }) =>
                                    self.vehicle_by_object_id.get(parent_net_id).copied(),
                                _ => None,
                            };
                            let old_mount = mounted(self.world_runtime.item_location(item_net_id));
                            let old_root = self.root_entity_of(item_net_id).map(|(r, _, _)| r);
                            let new_mount = mounted(Some(&loc));
                            let is_ground_dst = matches!(loc, CreateLocation::Ground { .. });
                            let ground_pos_opt = match &loc {
                                CreateLocation::Ground { position, .. } => Some(*position),
                                _ => None,
                            };
                            if let Ok(packet) = self.world_runtime.move_inventory_item(item_net_id, loc, now_ms) {
                                if inv_payload.hand_event_id != Some(4) {
                                    self.throws.remove(&item_net_id);
                                    self.recently_thrown_items.remove(&item_net_id);
                                }
                                if is_ground_dst {
                                    if let Some(pos) = ground_pos_opt
                                        && !self.base_structures.contains_key(&item_net_id)
                                        && !self.fireplaces.contains_key(&item_net_id)
                                    {
                                        let hp01 = self
                                            .item_health
                                            .get(&item_net_id)
                                            .copied()
                                            .unwrap_or(100.0)
                                            / 100.0;
                                        let cls = item_shape_opt.clone().unwrap_or_default();
                                        self.gameplay_rpc.register_ground_item(GroundItemEntry {
                                            object_net_id: item_net_id.raw(),
                                            classname: cls.clone(),
                                            position: Vec3::new(pos[0], pos[1], pos[2]),
                                            health01: hp01,
                                        });
                                        if self.weapon_states.contains_key(&item_net_id)
                                            || self.magazine_ammo.contains_key(&item_net_id)
                                        {
                                            self.persist_weapon_or_mag_state(item_net_id);
                                        } else if mp_sync::is_ground_transmitter_shape(&cls)
                                            && let Some(tx_state) =
                                                self.active_energy_items.get(&item_net_id).cloned()
                                        {
                                            self.persist_ground_transmitter(item_net_id, &tx_state);
                                        } else if !self.is_persistable_world_container(item_net_id)
                                            && let Some(store) = self.world_store.as_mut()
                                        {
                                            let saved_id = *self
                                                .ce_persisted_ids
                                                .entry(item_net_id)
                                                .or_insert(mv.item_oid);
                                            let _ = store.upsert(PersistedWorldObject {
                                                object_id: saved_id,
                                                kind: WorldObjectKind::DynamicLoot,
                                                classname: cls.clone(),
                                                position: pos,
                                                yaw: 0.0,
                                                health01: hp01,
                                                state_flags: self
                                                    .field
                                                    .food_stages
                                                    .get(&mv.item_oid)
                                                    .map_or(0, |s| s.ground_flags()),
                                                payload: encode_world_container_payload(
                                                    self.world_runtime.item_wetness(item_net_id),
                                                    self.world_runtime
                                                        .item_quantity(item_net_id)
                                                        .map(|q| q.quantity),
                                                    &[],
                                                ),
                                            });
                                            self.world_store_dirty = true;
                                        }
                                        if Self::is_radio_or_broadcaster_shape(&cls) {
                                            self.sync_all_sessions_radio_freq();
                                        }
                                    }
                                } else {
                                    self.gameplay_rpc.unregister_ground_item(item_net_id.raw());
                                    if item_shape_opt
                                        .as_deref()
                                        .is_some_and(Self::is_radio_or_broadcaster_shape)
                                    {
                                        self.sync_all_sessions_radio_freq();
                                    }
                                    if !self.is_persistable_world_container(item_net_id)
                                        && !self.base_structures.contains_key(&item_net_id)
                                        && !self.fireplaces.contains_key(&item_net_id)
                                        && let Some(store) = self.world_store.as_mut()
                                    {
                                        if let Some(oid) = self.ce_persisted_ids.remove(&item_net_id) {
                                            self.world_store_dirty |= store.remove(oid).is_some();
                                        }
                                        self.world_store_dirty |= store.remove(mv.item_oid).is_some();
                                    }
                                }
                                if let Some(root) = old_mount && let Some(v) = self.vehicles.get_mut(&root) {
                                    v.parts.detach_part(&v.spec, mv.item_oid);
                                    if v.engine_on && v.parts.can_start_engine(
                                        &v.spec, v.engine_health01, v.fluids.fuel_l,
                                    ).is_err() {
                                        v.stop_engine();
                                        self.broadcast_vehicle_netsync(server, root, 0, Some(session));
                                    }
                                }
                                if let Some(root) = new_mount && let Some(v) = self.vehicles.get_mut(&root)
                                    && let Some(name) = item_shape_opt.as_deref()
                                {
                                    let hp = self.item_health.get(&item_net_id).copied().unwrap_or(100.) / 100.;
                                    v.parts.attach_part(&v.spec, mv.item_oid, name, hp);
                                }
                                let next_vehicle = self.vehicle_root(mv.item_oid);
                                if previous_vehicle.is_some() || next_vehicle.is_some() {
                                    self.broadcast_bubble_reliable_for_net_id(server, item_net_id, Some(session), &packet);
                                    for root in [previous_vehicle, next_vehicle].into_iter().flatten() {
                                        self.persist_vehicle_state(root);
                                    }
                                } else {
                                    let sync_pos = resolved_drop_ground
                                        .map_or_else(
                                            || {
                                                self.root_entity_of(item_net_id)
                                                    .map_or(player_pos, |(_, _, p)| p)
                                            },
                                            |(p, _)| p,
                                        );
                                    self.broadcast_bubble_excluding_session(
                                        server,
                                        sync_pos,
                                        session,
                                        &packet,
                                    );
                                }
                                if let Some(prev_root) = old_root {
                                    self.persist_root_container_if_needed(prev_root);
                                }
                                self.persist_root_container_if_needed(item_net_id);
                            }
                            self.db_dirty = true;
                        }
                        match &mv.dst {
                            WireInventoryLocation::Hands { parent_oid, .. }
                                if *parent_oid == 0 || *parent_oid == player_oid =>
                            {
                                self.session_hands_item.insert(session, mv.item_oid);
                            }
                            _ => {
                                if self.session_hands_item.get(&session) == Some(&mv.item_oid)
                                    || matches!(mv.src, Some(WireInventoryLocation::Hands { .. }))
                                {
                                    self.session_hands_item.remove(&session);
                                }
                            }
                        }
                        if let Some((drop_g_pos, drop_g_quat)) = resolved_drop_ground
                            && completed_drop_echo.is_none()
                        {
                            completed_drop_echo = Some(
                                super::action_manager::encode_hand_event_drop_udt(
                                    player_oid,
                                    mv.src.as_ref(),
                                    mv.item_oid,
                                    inv_payload.anim_id,
                                    drop_g_pos,
                                    drop_g_quat,
                                )
                                .unwrap_or_else(|_| raw.clone()),
                            );
                        } else if let Some((lifted_pos, lifted_quat)) = lifted_sync_move_dst
                            && completed_drop_echo.is_none()
                            && let Some(src_loc) = mv.src.as_ref()
                        {
                            let lifted_dst = WireInventoryLocation::Ground {
                                item_oid: mv.item_oid,
                                position: lifted_pos,
                                dir: lifted_quat,
                            };
                            completed_drop_echo = Some(
                                super::action_manager::encode_sync_move_udt(
                                    inv_payload.command_type,
                                    src_loc,
                                    &lifted_dst,
                                )
                                .unwrap_or_else(|_| raw.clone()),
                            );
                        }
                    }
                    self.recompute_session_armor(session);
                }
                // Retail DayZ 1.30 `PlayerBase.c:5363` unconditionally returns `true` from
                // `NeedInventoryJunctureFromServer` in multiplayer (`Inventory.c:20`:
                // "PREDICTIVE is not to be used at all in multiplayer"). Every accepted
                // `INPUT_UDT_INVENTORY(8)` command except `USER_RESERVATION_CANCEL (7)`
                // (`DayZPlayerInventory.c:3470, 3633`) requires `SJ_INVENTORY(5)` back.
                let emit_juncture = inv_payload.command_type != 7 || completed_drop_echo.is_some();
                if emit_juncture {
                    let echo_params = completed_drop_echo.unwrap_or_else(|| raw.clone());
                    if let Ok(pkt) = ReplicationMessage::SyncJuncture(SyncJunctureMsg {
                        juncture_id: SJ_INVENTORY,
                        params: echo_params,
                    })
                    .encode_framed()
                    {
                        let _ = server.send_reliable_game_message(session, &pkt);
                    }
                }
                self.inventory_ops_applied += 1;
                self.mark_inventory_dirty(session);
                resolved_desc = match inv_payload.hand_event_id {
                    Some(4) => "inventory_udt_throw",
                    Some(3) => "inventory_udt_drop",
                    _ => "inventory_udt_synced",
                };
                if self.udt_log_count < 200 || inv_payload.hand_event_id == Some(4) {
                    let loc_tag = |loc: &WireInventoryLocation| -> &'static str {
                        match loc {
                            WireInventoryLocation::Ground { .. } => "Ground",
                            WireInventoryLocation::Hands { .. } => "Hands",
                            WireInventoryLocation::Cargo { .. } => "Cargo",
                            WireInventoryLocation::Attachment { .. } => "Attachment",
                            WireInventoryLocation::ProxyCargo { .. } => "ProxyCargo",
                            WireInventoryLocation::Vehicle { .. } => "Vehicle",
                            WireInventoryLocation::Unknown => "Unknown",
                        }
                    };
                    let logged_item = inv_payload.primary.as_ref().map_or(0, |m| m.item_oid);
                    let src_kind = inv_payload
                        .primary
                        .as_ref()
                        .and_then(|m| m.src.as_ref())
                        .map_or("None", loc_tag);
                    let dst_kind = inv_payload
                        .primary
                        .as_ref()
                        .map_or("None", |m| loc_tag(&m.dst));
                    eprintln!(
                        "[stage4] t={now_ms}ms inventory_udt cmd={} hand_ev={:?} anim_id={} item={logged_item:#x} src={src_kind} dst={dst_kind} juncture={emit_juncture} desc={resolved_desc}",
                        inv_payload.command_type,
                        inv_payload.hand_event_id,
                        inv_payload.anim_id,
                    );
                }
                }
            }
            DecodedUdt::RetailItemManipulation {
                kind,
                item_oid,
                dst_oid,
                use_stack_max,
                dst_loc,
                raw,
                ..
            } => {
                let ok = match *kind {
                    -1 => self.execute_item_combine(server, session, *item_oid, *dst_oid, now_ms),
                    1 | 2 | 4 => self.execute_item_split(
                        server,
                        session,
                        *item_oid,
                        dst_loc.as_ref(),
                        *use_stack_max,
                        now_ms,
                    ),
                    _ => false,
                };
                if ok {
                    if let Ok(pkt) = ReplicationMessage::SyncJuncture(SyncJunctureMsg {
                        juncture_id: SJ_INVENTORY,
                        params: raw.clone(),
                    })
                    .encode_framed()
                    {
                        let _ = server.send_reliable_game_message(session, &pkt);
                    }
                    self.inventory_ops_applied += 1;
                    self.mark_inventory_dirty(session);
                    resolved_desc = if *kind == -1 {
                        "retail_item_combined"
                    } else {
                        "retail_item_split"
                    };
                } else {
                    if let Ok(fail_pkt) = ReplicationMessage::SyncJuncture(SyncJunctureMsg {
                        juncture_id: SJ_INVENTORY_FAILURE,
                        params: Vec::new(),
                    })
                    .encode_framed()
                    {
                        let _ = server.send_reliable_game_message(session, &fail_pkt);
                    }
                    self.combat_anticheat_denials += 1;
                    resolved_desc = "retail_item_manipulation_rejected";
                }
            }
            DecodedUdt::ItemManipulation { .. } => {
                // The operation-specific tail has no verified layout.
                resolved_desc = "item_manipulation_unsupported";
            }
            DecodedUdt::LegacyStack { src_oid, dst_oid, raw } => {
                let _ = self.execute_item_combine(server, session, *src_oid, *dst_oid, now_ms);
                // Echo SJ_INVENTORY(5) intact so client completes StoreJunctureData(ctx).
                let echo_params = raw.clone();
                if let Ok(pkt) = ReplicationMessage::SyncJuncture(SyncJunctureMsg {
                    juncture_id: SJ_INVENTORY,
                    params: echo_params,
                })
                .encode_framed()
                {
                    let _ = server.send_reliable_game_message(session, &pkt);
                }
                self.inventory_ops_applied += 1;
                self.mark_inventory_dirty(session);
                resolved_desc = "item_manipulation_synced";
            }
            DecodedUdt::HandRemoteEvent { raw } => {
                // Echo SJ_INVENTORY(5) intact: retail `DayZPlayerInventory::OnInventoryJunctureFromServer`
                // reads and discards the leading `INPUT_UDT_INVENTORY(8)` before `StoreJunctureData(ctx)`.
                let echo_params = raw.clone();
                if let Ok(pkt) = ReplicationMessage::SyncJuncture(SyncJunctureMsg {
                    juncture_id: SJ_INVENTORY,
                    params: echo_params,
                })
                .encode_framed()
                {
                    let _ = server.send_reliable_game_message(session, &pkt);
                }
                self.inventory_ops_applied += 1;
                self.mark_inventory_dirty(session);
                resolved_desc = "hand_remote_event_synced";
            }
            DecodedUdt::InventoryCheck { .. } => {
                if let Ok(pkt) = ReplicationMessage::SyncJuncture(SyncJunctureMsg {
                    juncture_id: SJ_INVENTORY_REPAIR,
                    params: Vec::new(),
                })
                .encode_framed()
                {
                    let _ = server.send_reliable_game_message(session, &pkt);
                }
                self.sync_player_inventory_to_sim(session);
                resolved_desc = "inventory_check_repair";
            }
            DecodedUdt::MeleeTarget { hit_pos, .. } => {
                let Some(parsed) = parse_melee_target_params(entry) else {
                    self.combat_anticheat_denials += 1;
                    return;
                };
                self.handle_melee_target_udt(
                    server,
                    session,
                    parsed.target_oid,
                    *hit_pos,
                    parsed.hit_zone_idx,
                    parsed.finisher_type,
                    source,
                    journal,
                );
                resolved_desc = "melee_target_handled";
            }
            DecodedUdt::QuickbarShortcut { slot, item_oid, force } => {
                let valid = (0..10).contains(slot)
                    && (*item_oid == 0 || self.accessible(session, *item_oid).is_some());
                if !valid {
                    self.combat_anticheat_denials += 1;
                    resolved_desc = "quickbar_shortcut_rejected";
                } else {
                    self.session_quickbar.entry(session).or_insert([0; 10])[*slot as usize] =
                        *item_oid;
                    self.mark_inventory_dirty(session);
                    self.db_dirty = true;
                    let mut pw = ParamsWriter::with_capacity(16);
                    pw.write_network_id(*item_oid);
                    pw.write_int(*slot);
                    pw.write_bool(*force);
                    if let Ok(pkt) = ReplicationMessage::SyncJuncture(SyncJunctureMsg {
                        juncture_id: SJ_QUICKBAR_SET_SHORTCUT,
                        params: pw.into_bytes(),
                    })
                    .encode_framed()
                    {
                        let _ = server.send_reliable_game_message(session, &pkt);
                    }
                    resolved_desc = "quickbar_shortcut";
                }
            }
            DecodedUdt::Gesture { gesture_id } => {
                let parsed = parse_gesture_params(entry);
                let (gid, cancel_id, forced, guaranteed) = match parsed {
                    Some(g) => (g.gesture_id, g.cancel_id, g.forced, g.guaranteed),
                    None => (
                        *gesture_id,
                        if *gesture_id < 0 { -1 } else { 0 },
                        0,
                        false,
                    ),
                };
                if let Some(uid) = self.sessions.get(&session).map(|s| s.uid.clone())
                    && let Some(sim) = self.enforce_mission.player_sim_mut(&uid)
                {
                    let surrendered = sim.apply_gesture(gid, cancel_id);
                    if surrendered && let Some(sess_mut) = self.sessions.get_mut(&session) {
                        let _ = sess_mut.action_state.end_or_interrupt();
                    }
                }
                if let Ok(pkt) = ReplicationMessage::SyncJuncture(SyncJunctureMsg {
                    juncture_id: SJ_GESTURE_REQUEST,
                    params: encode_gesture_request(gid, cancel_id, forced, guaranteed),
                })
                .encode_framed()
                {
                    let _ = server.send_reliable_game_message(session, &pkt);
                }
                resolved_desc = if gid == ID_EMOTE_SURRENDER {
                    "gesture_surrender"
                } else {
                    "gesture_accepted"
                };
            }
            DecodedUdt::AdvancedPlacement => {
                resolved_desc = "advanced_placement_cancel";
            }
            DecodedUdt::UserMuteXbox { uid, mute } => {
                if let Some(listener) = self.sessions.get_mut(&session) {
                    if *mute {
                        listener.muted_ids.insert(uid.clone());
                    } else {
                        listener.muted_ids.remove(uid);
                    }
                }
                resolved_desc = "user_mute_xbox";
            }
            DecodedUdt::UndergroundSync { .. } => {
                resolved_desc = "underground_sync";
            }
            DecodedUdt::Unknown { .. } => {
                resolved_desc = "unknown_udt";
            }
        }

        let (udt_type, action_id, target_oid, component_idx, raw_hex) = match &decoded {
            DecodedUdt::StandardActionStart(p) => (
                1,
                p.action_id,
                p.target_oid.unwrap_or(0),
                p.component_idx.unwrap_or(-1),
                if p.target_oid.unwrap_or(0) == 0 {
                    hex_prefix(entry, 48)
                } else {
                    String::new()
                },
            ),
            DecodedUdt::StandardActionEndRequest => (2, -1, 0, -1, String::new()),
            DecodedUdt::StandardActionInputEnd => (3, -1, 0, -1, String::new()),
            DecodedUdt::QuickbarShortcut { slot, item_oid, .. } => {
                (4, *slot, *item_oid, -1, String::new())
            }
            DecodedUdt::MeleeTarget {
                target_oid,
                component_idx,
                ..
            } => (5, -1, *target_oid, *component_idx, String::new()),
            DecodedUdt::WeaponAction {
                action_id,
                target_mag_oid,
                ..
            } => (6, *action_id, target_mag_oid.unwrap_or(0), -1, String::new()),
            DecodedUdt::RetailItemManipulation { kind, item_oid, .. } => {
                (7, *kind, *item_oid, -1, String::new())
            }
            DecodedUdt::ItemManipulation { kind, item_oid } => (7, *kind, *item_oid, -1, String::new()),
            DecodedUdt::LegacyStack { src_oid, .. } => (7, -1, *src_oid, -1, String::new()),
            DecodedUdt::Inventory { .. } => (8, -1, 0, -1, String::new()),
            DecodedUdt::AdvancedPlacement => (9, -1, 0, -1, String::new()),
            DecodedUdt::WeaponRemoteEvent {
                event_id, mag_oid, ..
            } => (10, *event_id, *mag_oid, -1, String::new()),
            DecodedUdt::UserMuteXbox { mute, .. } => (11, i32::from(*mute), 0, -1, String::new()),
            DecodedUdt::HandRemoteEvent { .. } => (12, -1, 0, -1, String::new()),
            DecodedUdt::WeaponLift { lifted, .. } => (13, i32::from(*lifted), 0, -1, String::new()),
            DecodedUdt::ResetAds => (14, -1, 0, -1, String::new()),
            DecodedUdt::Gesture { gesture_id } => (15, *gesture_id, 0, -1, String::new()),
            DecodedUdt::InventoryCheck { .. } => (16, -1, 0, -1, String::new()),
            DecodedUdt::UndergroundSync { .. } => (17, -1, 0, -1, String::new()),
            DecodedUdt::Unknown {
                udt_type,
                raw_hex_prefix,
            } => (*udt_type, -1, 0, -1, raw_hex_prefix.clone()),
        };

        if self.udt_log_count < 40 {
            self.udt_log_count += 1;
            if raw_hex.is_empty() {
                eprintln!(
                    "[stage4] t={now_ms}ms UDT type={udt_type} action_id={action_id} target={target_oid:#x} comp={component_idx} -> {resolved_desc}"
                );
            } else {
                eprintln!(
                    "[stage4] t={now_ms}ms UDT type={udt_type} action_id={action_id} target={target_oid:#x} comp={component_idx} hex={raw_hex} -> {resolved_desc}"
                );
            }
        }

        if trace_enabled {
            record(
                journal,
                Event {
                    stage: "player_udt_received",
                    length: entry.len(),
                    source: Some(source),
                    sha256: None,
                    classification: Some(resolved_desc),
                    matched_header: Some(serde_json::json!({
                        "udt_type": udt_type,
                        "action_id": action_id,
                        "target_oid": target_oid,
                        "component_idx": component_idx,
                        "raw_hex": raw_hex,
                    })),
                },
            );
        }
    }

    fn refresh_door_navigation(&mut self) {
        super::door_storage::refresh_navigation(
            &self.static_building_doors,
            &mut self.creature_ai,
            &self.open_door_positions,
            &self.closed_door_positions,
        );
    }

    fn encode_model_door_update_packet(
        index: &StaticBuildingDoorIndex,
        object_id: u64,
        model_idx: usize,
        model: &dayz_world::StaticBuildingModel,
        doors: &[bool],
    ) -> Option<Vec<u8>> {
        let anim_phases = index.animation_phases_for_model(model_idx, doors)?;
        let locked = vec![false; model.door_count.max(doors.len())];
        ReplicationMessage::UpdateBuilding(UpdateBuildingMsg::static_door_animation_update(
            object_id,
            anim_phases,
            &locked,
        ))
        .encode_framed()
        .ok()
    }

    fn resolve_dynamic_building_door<'a>(
        &'a self,
        target_oid: u64,
        target_parent_oid: Option<u64>,
        component_idx: i32,
        direct_index: Option<usize>,
        valid_hit: Option<[f32; 3]>,
        want_open: Option<bool>,
    ) -> Option<(u64, [f32; 3], usize, &'a dayz_world::StaticBuildingModel, usize, &'static str)> {
        let reg = self.world_runtime.registry();
        let candidates = [
            (target_oid, "dynamic_target"),
            (target_parent_oid.unwrap_or(0), "dynamic_parent"),
        ];
        for (oid, source_tag) in candidates {
            if oid == 0 {
                continue;
            }
            let Some(obj) = reg.get_by_object_id(oid) else {
                continue;
            };
            if obj.kind != EntityKind::Building {
                continue;
            }
            let Some((model_idx, model)) = self.static_building_doors.get_model_by_class(&obj.shape)
            else {
                continue;
            };
            let door_idx = if let Some(idx) = direct_index {
                if idx < model.door_count {
                    idx
                } else {
                    continue;
                }
            } else {
                let Some(idx) = self.static_building_doors.resolve_model_door(
                    model_idx,
                    component_idx,
                    obj.position,
                    obj.orientation,
                    valid_hit,
                    want_open,
                    self.static_door_states.get(&oid).map(Vec::as_slice),
                ) else {
                    continue;
                };
                idx
            };
            return Some((oid, obj.position, model_idx, model, door_idx, source_tag));
        }
        None
    }

    pub(super) fn sync_static_doors_for_session<
        I: DatagramIo,
        N: ControlNotifier,
        A: MissAdmissionPolicy,
        C: ProcessedServices,
    >(
        &mut self,
        server: &mut ServerInputRuntime<I, N, A, C>,
        session: SessionId,
    ) {
        if self.static_door_states.is_empty() || self.static_building_doors.model_count() == 0 {
            return;
        }
        let Some(player_pos) = self.sessions.get(&session).map(|s| {
            self.enforce_mission
                .player_sim(&s.uid)
                .map_or(s.spawn_pos, |sim| [sim.position.x, sim.position.y, sim.position.z])
        }) else {
            return;
        };
        let radius = if self.synthetic_props_enabled {
            DEFAULT_BUBBLE_RADIUS
        } else {
            LIVE_BUBBLE_RADIUS
        };
        let max_dist_sq = radius * radius;
        let reg = self.world_runtime.registry();
        let synced = self.synced_doors.entry(session).or_default();
        for (&object_id, doors) in &self.static_door_states {
            let (bldg_pos, model_idx, model) =
                if let Some((inst, model)) = self.static_building_doors.get_building(object_id) {
                    (inst.position, inst.model_idx, model)
                } else if let Some(obj) = reg
                    .get_by_object_id(object_id)
                    .filter(|o| o.kind == EntityKind::Building)
                    && let Some((model_idx, model)) =
                        self.static_building_doors.get_model_by_class(&obj.shape)
                {
                    (obj.position, model_idx, model)
                } else {
                    continue;
                };
            let dx = bldg_pos[0] - player_pos[0];
            let dz = bldg_pos[2] - player_pos[2];
            if dx * dx + dz * dz > max_dist_sq {
                synced.remove(&object_id);
            } else if !synced.contains(&object_id)
                && let Some(pkt) = Self::encode_model_door_update_packet(
                    &self.static_building_doors,
                    object_id,
                    model_idx,
                    model,
                    doors,
                )
                && server.send_reliable_game_message(session, &pkt).is_ok()
            {
                synced.insert(object_id);
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn handle_static_door_action<
        I: DatagramIo,
        N: ControlNotifier,
        A: MissAdmissionPolicy,
        C: ProcessedServices,
    >(
        &mut self,
        server: &mut ServerInputRuntime<I, N, A, C>,
        requesting_session: SessionId,
        target_oid: u64,
        target_parent_oid: Option<u64>,
        component_idx: i32,
        direct_index: Option<usize>,
        cursor_hit_pos: Option<[f32; 3]>,
        want_open: Option<bool>,
        raw_entry: &[u8],
        source: SocketAddr,
        journal: &Journal,
    ) -> bool {
        let now_ms = self.elapsed_ms();
        let player_pos = self.sessions.get(&requesting_session).map(|s| {
            self.enforce_mission
                .player_sim(&s.uid)
                .map_or(s.spawn_pos, |sim| [sim.position.x, sim.position.y, sim.position.z])
        });
        let valid_hit = cursor_hit_pos.filter(|hit| {
            hit.iter().all(|c| c.is_finite()) && (hit[0].abs() > 1.0 || hit[2].abs() > 1.0)
        });

        let static_resolved = if let Some(idx) = direct_index {
            self.static_building_doors.get_building(target_oid)
                .filter(|(_, m)| idx < m.door_count)
                .map(|(inst, model)| ((inst, model, idx), "direct_index"))
        } else if target_oid != 0
            && let Some(hit) = self
                .static_building_doors
                .resolve_door(target_oid, component_idx)
        {
            Some((hit, "exact_target"))
        } else if let Some(parent) =
            target_parent_oid.filter(|&p| p != 0 && p != target_oid)
            && let Some(hit) = self.static_building_doors.resolve_door(parent, component_idx)
        {
            Some((hit, "exact_parent"))
        } else if self.static_building_doors.get_building(target_oid).is_some()
            || target_parent_oid.is_some_and(|id| self.static_building_doors.get_building(id).is_some())
        {
            valid_hit
                .and_then(|p| {
                    self.static_building_doors
                        .resolve_at_hit_with_state(
                            target_oid,
                            p,
                            want_open,
                            self.static_door_states.get(&target_oid).map(Vec::as_slice),
                        )
                        .or_else(|| {
                            let parent = target_parent_oid?;
                            self.static_building_doors.resolve_at_hit_with_state(
                                parent,
                                p,
                                want_open,
                                self.static_door_states.get(&parent).map(Vec::as_slice),
                            )
                        })
                        .map(|res| (res, "geometry_hit"))
                })
                .or_else(|| {
                    let ppos = player_pos?;
                    self.static_building_doors
                        .resolve_at_hit_with_state(
                            target_oid,
                            ppos,
                            want_open,
                            self.static_door_states.get(&target_oid).map(Vec::as_slice),
                        )
                        .or_else(|| {
                            let parent = target_parent_oid?;
                            self.static_building_doors.resolve_at_hit_with_state(
                                parent,
                                ppos,
                                want_open,
                                self.static_door_states.get(&parent).map(Vec::as_slice),
                            )
                        })
                        .map(|res| (res, "geometry_player"))
                })
                .or_else(|| {
                    self.static_building_doors
                        .get_building(target_oid)
                        .or_else(|| {
                            target_parent_oid
                                .and_then(|p| self.static_building_doors.get_building(p))
                        })
                        .filter(|(_, model)| model.door_count == 1)
                        .map(|(inst, model)| ((inst, model, 0), "single_door_fallback"))
                })
                .or_else(|| {
                    self.static_building_doors
                        .resolve_multi_door_fallback(
                            target_oid,
                            component_idx,
                            want_open,
                            self.static_door_states.get(&target_oid).map(Vec::as_slice),
                        )
                        .or_else(|| {
                            let parent = target_parent_oid?;
                            self.static_building_doors.resolve_multi_door_fallback(
                                parent,
                                component_idx,
                                want_open,
                                self.static_door_states.get(&parent).map(Vec::as_slice),
                            )
                        })
                        .map(|res| (res, "static_multi_fallback"))
                })
        } else if let Some(hit) = valid_hit
            && let Some(res) = self
                .static_building_doors
                .resolve_door_near(hit, component_idx, 36.0)
        {
            Some((res, "spatial_hit"))
        } else if let Some(hit) = valid_hit
            && let Some(res) = self.static_building_doors.resolve_door_near_hit(
                hit,
                2.5,
                want_open,
                |oid, d| {
                    self.static_door_states
                        .get(&oid)
                        .and_then(|v| v.get(d).copied())
                        .unwrap_or(false)
                },
            )
        {
            Some((res, "spatial_hit_anchor"))
        } else if let Some(ppos) = player_pos
            && let Some(res) = self
                .static_building_doors
                .resolve_door_near(ppos, component_idx, 36.0)
        {
            Some((res, "spatial_player"))
        } else {
            None
        };

        let (resolved_oid, bldg_pos, model_idx, model, door_idx, resolve_source, is_static_wrp) =
            if let Some(((inst, model, door_idx), resolve_source)) = static_resolved {
                (
                    inst.object_id,
                    inst.position,
                    inst.model_idx,
                    model.clone(),
                    door_idx,
                    resolve_source,
                    true,
                )
            } else if let Some((oid, bpos, model_idx, model, door_idx, resolve_source)) = self
                .resolve_dynamic_building_door(
                    target_oid,
                    target_parent_oid,
                    component_idx,
                    direct_index,
                    valid_hit,
                    want_open,
                )
            {
                (oid, bpos, model_idx, model.clone(), door_idx, resolve_source, false)
            } else {
                if self.door_fail_log_count < 500 {
                    self.door_fail_log_count += 1;
                    eprintln!(
                        "[stage4] t={now_ms}ms static_door resolve_door=None target={target_oid:#x} parent={:#x} comp={component_idx} hit={cursor_hit_pos:?} ppos={player_pos:?} hex={}",
                        target_parent_oid.unwrap_or(0),
                        hex_prefix(raw_entry, 48),
                    );
                }
                return false;
            };
        let anchor = if is_static_wrp {
            self.static_building_doors.anchor(resolved_oid, door_idx)
        } else {
            None
        };
        if anchor.is_some() {
            let points = self.static_building_doors.door_points(resolved_oid, door_idx);
            let near_player = player_pos.is_some_and(|player| {
                points.iter().any(|p| {
                    (0..3).map(|i| (p[i] - player[i]).powi(2)).sum::<f32>() <= 49.0
                })
            });
            let near_hit = valid_hit.is_some_and(|hit| {
                points.iter().any(|p| {
                    (0..3).map(|i| (p[i] - hit[i]).powi(2)).sum::<f32>() <= 25.0
                })
            });
            if !near_player && !near_hit {
                if self.door_fail_log_count < 500 {
                    self.door_fail_log_count += 1;
                    eprintln!(
                        "[stage4] t={now_ms}ms static_door anchor_out_of_reach src={resolve_source} target={target_oid:#x} resolved={resolved_oid:#x} door={door_idx} comp={component_idx} ppos={player_pos:?} hit={cursor_hit_pos:?} anchor={anchor:?} model={}",
                        model.class_name,
                    );
                }
                return false;
            }
        }

        let player_dist_sq = player_pos.map(|ppos| {
            let dx = bldg_pos[0] - ppos[0];
            let dy = bldg_pos[1] - ppos[1];
            let dz = bldg_pos[2] - ppos[2];
            dx * dx + dy * dy + dz * dz
        });
        let hit_dist_sq = valid_hit.map(|hit| {
            let hx = bldg_pos[0] - hit[0];
            let hy = bldg_pos[1] - hit[1];
            let hz = bldg_pos[2] - hit[2];
            hx * hx + hy * hy + hz * hz
        });
        let player_in_reach =
            player_dist_sq.is_some_and(|d| d <= STATIC_DOOR_MAX_REACH_M * STATIC_DOOR_MAX_REACH_M);
        let hit_in_reach = hit_dist_sq.is_some_and(|d| d <= 48.0 * 48.0);
        if (player_dist_sq.is_some() || hit_dist_sq.is_some()) && !player_in_reach && !hit_in_reach
        {
            if self.door_fail_log_count < 500 {
                self.door_fail_log_count += 1;
                eprintln!(
                    "[stage4] t={now_ms}ms static_door out_of_reach src={resolve_source} target={target_oid:#x} resolved={resolved_oid:#x} comp={component_idx} player_dist_m={:?} hit_dist_m={:?} model={}",
                    player_dist_sq.map(f32::sqrt),
                    hit_dist_sq.map(f32::sqrt),
                    model.class_name
                );
            }
            return false;
        }

        let effective_open = want_open.unwrap_or_else(|| {
            let currently_open = self
                .static_door_states
                .get(&resolved_oid)
                .and_then(|v| v.get(door_idx).copied())
                .unwrap_or(false);
            !currently_open
        });
        if self.door_toggle_log_count < 80 {
            self.door_toggle_log_count += 1;
            let tag = if is_static_wrp {
                "static_door_toggled"
            } else {
                "dynamic_door_toggled"
            };
            eprintln!(
                "[stage4] t={now_ms}ms {tag} src={resolve_source} target={target_oid:#x} resolved={resolved_oid:#x} comp={component_idx} door_idx={door_idx} want_open={effective_open} model={} hit={cursor_hit_pos:?} hex={}",
                model.class_name,
                hex_prefix(raw_entry, 48),
            );
        }
        let mut doors = self.static_door_states.get(&resolved_oid).cloned().unwrap_or_default();
        doors.resize(model.door_count, false);
        doors[door_idx] = effective_open;
        let Some(pkt) = Self::encode_model_door_update_packet(
            &self.static_building_doors,
            resolved_oid,
            model_idx,
            &model,
            &doors,
        ) else {
            if self.door_fail_log_count < 500 {
                self.door_fail_log_count += 1;
                eprintln!(
                    "[stage4] t={now_ms}ms static_door_encode_failed src={resolve_source} target={target_oid:#x} resolved={resolved_oid:#x} door_idx={door_idx} door_count={} anim_count={} model={}",
                    model.door_count, model.anim_count, model.class_name
                );
            }
            return false;
        };
        let key = (resolved_oid, door_idx);
        // Preserve the doorway location even if the user clicks a swung-out leaf.
        let door_pos = anchor
            .or_else(|| self.open_door_positions.get(&key).copied())
            .or_else(|| self.closed_door_positions.get(&key).copied())
            .or(valid_hit.filter(|_| hit_in_reach));
        let old_open = self.open_door_positions.remove(&key);
        let old_closed = self.closed_door_positions.remove(&key);
        if let Some(pos) = door_pos {
            if effective_open {
                self.open_door_positions.insert(key, pos);
            } else {
                self.closed_door_positions.insert(key, pos);
            }
        }
        if let Some(store) = self.world_store.as_mut() {
            let door_oid = (0xD002_0000_0000_0000u64 ^ resolved_oid).max(1);
            if let Err(err) = store.upsert(PersistedWorldObject {
                object_id: door_oid,
                kind: WorldObjectKind::DoorState,
                classname: model.class_name.clone(),
                position: bldg_pos,
                yaw: 0.0,
                health01: 1.0,
                state_flags: u32::from(doors.iter().any(|v| *v)),
                payload: encode_static_door_dr03_payload(
                    resolved_oid,
                    &doors,
                    &self.open_door_positions,
                    &self.closed_door_positions,
                ),
            }) {
                self.open_door_positions.remove(&key);
                self.closed_door_positions.remove(&key);
                if let Some(p) = old_open { self.open_door_positions.insert(key, p); }
                if let Some(p) = old_closed { self.closed_door_positions.insert(key, p); }
                eprintln!("[world] door update failed for {resolved_oid:#x}: {err:?}");
                return false;
            }
            self.world_store_dirty = true;
        }
        self.static_door_states.insert(resolved_oid, doors);
        if is_static_wrp {
            self.static_building_colliders.set_door_open(resolved_oid, door_idx, effective_open);
            self.refresh_door_navigation();
        }
        let radius = if self.synthetic_props_enabled {
            DEFAULT_BUBBLE_RADIUS
        } else {
            LIVE_BUBBLE_RADIUS
        };
        let max_dist_sq = radius * radius;
        for sess in self.sessions.values() {
            let synced = self.synced_doors.entry(sess.session).or_default();
            synced.remove(&resolved_oid);
            let pos = self.enforce_mission.player_sim(&sess.uid)
                .map_or(sess.spawn_pos, |sim| [sim.position.x, sim.position.y, sim.position.z]);
            let d2 = (bldg_pos[0] - pos[0]).powi(2) + (bldg_pos[2] - pos[2]).powi(2);
            if (sess.session == requesting_session || (sess.client_state >= 9 && d2 <= max_dist_sq))
                && server.send_reliable_game_message(sess.session, &pkt).is_ok()
            {
                synced.insert(resolved_oid);
            }
        }
        self.door_events_broadcast += 1;
        record(
            journal,
            Event {
                stage: "interact_building_broadcast",
                length: pkt.len(),
                source: Some(source),
                sha256: None,
                classification: Some("door_toggled"),
                matched_header: Some(serde_json::json!({
                    "static_wrp": is_static_wrp,
                    "building": resolved_oid,
                    "door": door_idx,
                    "component": component_idx,
                    "open": effective_open,
                })),
            },
        );
        true
    }

    fn resolve_item_classname_for_oid(&self, object_net_id: u64) -> String {
        self.world_runtime
            .registry()
            .get_by_object_id(object_net_id)
            .or_else(|| self.world_runtime.registry().get(NetId(object_net_id)))
            .filter(|o| matches!(o.kind, EntityKind::Item))
            .map(|o| o.shape.clone())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "BandageDressing".to_owned())
    }

    #[allow(clippy::too_many_arguments)]
    fn apply_inventory_command_and_sync<
        I: DatagramIo,
        N: ControlNotifier,
        A: MissAdmissionPolicy,
        C: ProcessedServices,
    >(
        &mut self,
        server: &mut ServerInputRuntime<I, N, A, C>,
        session_opt: Option<SessionId>,
        sender_uid: &str,
        player_pos: [f32; 3],
        object_net_id: u64,
        action: InventoryCommandAction,
        world_move: Option<(NetId, CreateLocation)>,
        raw_buff: Vec<u8>,
        journal: &Journal,
    ) -> bool {
        let is_drop_action = matches!(
            action,
            InventoryCommandAction::Drop { .. } | InventoryCommandAction::DropToGround { .. }
        );
        let fallback_cls = self.resolve_item_classname_for_oid(object_net_id);
        let req = InventoryCommandRequest {
            sender_uid: sender_uid.to_owned(),
            object_net_id,
            xuid: 0,
            xuid_flags: 0,
            signed_to_live: true,
            bubble_radius_m: 40.0,
            action,
            raw_buff: raw_buff.clone(),
        };
        match self
            .gameplay_rpc
            .handle_inventory_command(&mut self.enforce_mission, req)
        {
            Ok(outcome) => {
                self.db_dirty = true;
                self.inventory_ops_applied += 1;
                if let Some(session) = session_opt {
                    self.mark_inventory_dirty(session);
                }
                let world_move_copy = world_move.as_ref().map(|(nid, loc)| (*nid, *loc));
                let item_cls = world_move_copy
                    .and_then(|(nid, _)| self.world_runtime.registry().get(nid))
                    .map(|o| o.shape.clone())
                    .filter(|s| !s.is_empty())
                    .unwrap_or(fallback_cls);
                let live_oid = world_move_copy
                    .and_then(|(nid, _)| self.world_runtime.registry().get(nid))
                    .map(|o| o.object_id)
                    .unwrap_or_else(|| object_net_id.max(1));
                if let Some(store) = self.world_store.as_mut() {
                    match world_move_copy {
                        Some((nid, CreateLocation::Ground { position, .. })) => {
                            self.ce_persisted_ids.insert(nid, live_oid);
                            let _ = store.upsert(PersistedWorldObject {
                                object_id: live_oid.max(1),
                                kind: WorldObjectKind::DynamicLoot,
                                classname: item_cls,
                                position,
                                yaw: 0.0,
                                health01: self.item_health.get(&nid).copied().unwrap_or(100.0)
                                    / 100.0,
                                state_flags: self.field.food_stages.get(&live_oid).map_or(0, |s| s.ground_flags()),
                                payload: encode_world_container_payload(
                                    self.world_runtime.item_wetness(nid),
                                    self.world_runtime.item_quantity(nid).map(|q| q.quantity),
                                    &[],
                                ),
                            });
                            self.world_store_dirty = true;
                        }
                        Some((nid, _)) => {
                            if let Some(oid) = self.ce_persisted_ids.remove(&nid) {
                                self.world_store_dirty |= store.remove(oid).is_some();
                            }
                            if store.remove(live_oid).is_some()
                                || store.remove(nid.raw()).is_some()
                                || store.remove(object_net_id).is_some()
                            {
                                self.world_store_dirty = true;
                            }
                        }
                        None if is_drop_action => {
                            let _ = store.upsert(PersistedWorldObject {
                                object_id: live_oid.max(1),
                                kind: WorldObjectKind::DynamicLoot,
                                classname: item_cls,
                                position: player_pos,
                                yaw: 0.0,
                                health01: 1.0,
                                state_flags: 0,
                                payload: Vec::new(),
                            });
                            self.world_store_dirty = true;
                        }
                        None => {}
                    }
                }
                let now_ms = self.elapsed_ms();
                if let Some((item_net_id, loc)) = world_move {
                    let old_root = self.root_entity_of(item_net_id).map(|(r, _, _)| r);
                    if let Ok(hier_pkt) =
                        self.world_runtime.move_inventory_item(item_net_id, loc, now_ms)
                    {
                        for target_net_id in &outcome.relay_target_network_ids {
                            let target_dpnid = (*target_net_id).min(u32::MAX as u64) as u32;
                            if let Some(&target_sess) = self.dpnid_to_session.get(&target_dpnid) {
                                let _ = server.send_reliable_game_message(target_sess, &hier_pkt);
                            }
                        }
                        if let Some(sess) = session_opt {
                            let _ = server.send_reliable_game_message(sess, &hier_pkt);
                            self.recompute_session_armor(sess);
                        }
                        if let Some(prev_root) = old_root {
                            self.persist_root_container_if_needed(prev_root);
                        }
                        self.persist_root_container_if_needed(item_net_id);
                    }
                }
                if !raw_buff.is_empty()
                    && let Ok(relay_bytes) =
                        ReplicationMessage::InventoryCommand(InventoryCommandMsg {
                            object: object_net_id,
                            buff: raw_buff,
                        })
                        .encode_framed()
                {
                    for target_net_id in &outcome.relay_target_network_ids {
                        let target_dpnid = (*target_net_id).min(u32::MAX as u64) as u32;
                        if let Some(&target_sess) = self.dpnid_to_session.get(&target_dpnid) {
                            let _ = server.send_reliable_game_message(target_sess, &relay_bytes);
                        }
                    }
                }
                true
            }
            Err(_) => {
                if let Some(sess) = session_opt
                    && let Ok(fail_pkt) = ReplicationMessage::SyncJuncture(SyncJunctureMsg {
                        juncture_id: SJ_INVENTORY_FAILURE,
                        params: Vec::new(),
                    })
                    .encode_framed()
                {
                    let _ = server.send_reliable_game_message(sess, &fail_pkt);
                }
                record(
                    journal,
                    Event {
                        stage: "inventory_command_rejected",
                        length: 0,
                        source: None,
                        sha256: None,
                        classification: Some("anticheat_inventory_denied"),
                        matched_header: Some(serde_json::json!({
                            "object": object_net_id,
                        })),
                    },
                );
                false
            }
        }
    }

    fn armor_from_classname(classname: &str) -> ArmorProfile {
        let low = classname.to_ascii_lowercase();
        if low.contains("platecarrier") {
            let base = ArmorProfile::plate_carrier_and_helmet();
            ArmorProfile {
                head_mitigation: 0.0,
                torso_mitigation: base.torso_mitigation,
                limb_mitigation: base.limb_mitigation,
                shock_mitigation: base.shock_mitigation,
                armor_durability01: 1.0,
            }
        } else if low.contains("pressvest")
            || low.contains("policevest")
            || low.contains("highcapacityvest")
            || low.contains("ukassvest")
            || low.contains("smershvest")
            || low.contains("stabvest")
        {
            ArmorProfile::stab_vest()
        } else if low.contains("ballistichelmet")
            || low.contains("mich2001")
            || low.contains("gorkahelmet")
            || low.contains("ssh68")
            || low.contains("zsh3")
            || low.contains("motohelmet")
            || low.contains("darkmotohelmet")
            || low.contains("constructionhelmet")
            || low.contains("firefighterhelmet")
        {
            let base = ArmorProfile::plate_carrier_and_helmet();
            ArmorProfile {
                head_mitigation: base.head_mitigation,
                torso_mitigation: 0.0,
                limb_mitigation: 0.0,
                shock_mitigation: base.shock_mitigation * 0.6,
                armor_durability01: 1.0,
            }
        } else {
            ArmorProfile::none()
        }
    }

    fn is_entity_under_root(&self, entity: NetId, expected_root: NetId) -> bool {
        let mut cur = Some(entity);
        for _ in 0..16 {
            let Some(nid) = cur else {
                return false;
            };
            if nid == expected_root {
                return true;
            }
            cur = self.world_runtime.registry().get(nid).and_then(|o| o.parent_net_id);
        }
        false
    }

    fn root_entity_of(&self, net_id: NetId) -> Option<(NetId, EntityKind, [f32; 3])> {
        root_entity_in(&self.world_runtime, net_id)
    }

    fn is_living_conscious_player_net(&self, net_id: NetId) -> bool {
        if let Some(sess) = self.sessions.values().find(|s| s.world_net_id == Some(net_id)) {
            return self
                .enforce_mission
                .player_sim(&sess.uid)
                .is_none_or(|sim| sim.is_alive() && !sim.is_unconscious && !sim.is_restrained);
        }
        if let Some(obj_id) = self.world_runtime.registry().get(net_id).map(|o| o.object_id)
            && let Some(synth) = self.synthetic_peers.iter().find(|p| p.object_id == obj_id)
        {
            return self
                .enforce_mission
                .player_sim(&synth.uid)
                .is_none_or(|sim| sim.is_alive() && !sim.is_unconscious && !sim.is_restrained);
        }
        false
    }

    pub(super) fn compute_armor_profile_for_player(&self, player_net_id: NetId) -> ArmorProfile {
        let mut head = 0.0f32;
        let mut torso = 0.0f32;
        let mut limb = 0.0f32;
        let mut shock = 0.0f32;
        let mut dur = 0.0f32;
        for &child_nid in self.world_runtime.registry().children_of(player_net_id) {
            let Some(obj) = self.world_runtime.registry().get(child_nid) else {
                continue;
            };
            if !obj.is_active() || obj.kind != EntityKind::Item {
                continue;
            }
            if obj.is_destroyed
                || !matches!(
                    self.world_runtime.item_location(child_nid),
                    None | Some(CreateLocation::Attachment { .. })
                )
            {
                continue;
            }
            let piece = Self::armor_from_classname(&obj.shape);
            if piece == ArmorProfile::none() {
                continue;
            }
            let hp = (self.item_health.get(&child_nid).copied().unwrap_or(100.0) / 100.0)
                .clamp(0.0, 1.0);
            if hp <= 0.0 {
                continue;
            }
            head = head.max(piece.head_mitigation * hp);
            torso = torso.max(piece.torso_mitigation * hp);
            limb = limb.max(piece.limb_mitigation * hp);
            shock = shock.max(piece.shock_mitigation * hp);
            dur = dur.max(hp);
        }
        if dur <= 0.0 {
            ArmorProfile::none()
        } else {
            ArmorProfile {
                head_mitigation: head,
                torso_mitigation: torso,
                limb_mitigation: limb,
                shock_mitigation: shock,
                armor_durability01: dur,
            }
        }
    }

    pub(super) fn recompute_session_armor(&mut self, session: SessionId) {
        let armor = self
            .sessions
            .get(&session)
            .and_then(|s| s.world_net_id)
            .map_or(ArmorProfile::none(), |nid| self.compute_armor_profile_for_player(nid));
        if let Some(sess) = self.sessions.get_mut(&session) {
            sess.armor = armor;
            sess.inventory_dirty = true;
        }
    }

    fn vehicle_root(&self, oid: u64) -> Option<NetId> {
        let obj = self.world_runtime.registry().get_by_object_id(oid)?;
        let (root, kind, _) = self.root_entity_of(obj.net_id)?;
        (kind == EntityKind::Vehicle).then_some(root)
    }

    fn validate_vehicle_move(
        &self,
        player: u64,
        pos: [f32; 3],
        mv: &super::action_manager::InventoryUdtMove,
    ) -> bool {
        use WireInventoryLocation::*;
        let reg = self.world_runtime.registry();
        let Some(item) = reg.get_by_object_id(mv.item_oid) else {
            return !matches!(mv.dst, Vehicle { .. }) && !matches!(mv.src, Some(Vehicle { .. }));
        };
        for (src, loc) in [(true, mv.src.as_ref()), (false, Some(&mv.dst))] {
            let Some(loc) = loc else { continue };
            let (parent, parent_obj) = match loc {
                Vehicle {
                    parent_oid, idx, ..
                } => {
                    let Some(p) = reg.get_by_object_id(*parent_oid) else {
                        return false;
                    };
                    if !(0..=255).contains(idx) || p.kind != EntityKind::Vehicle {
                        return false;
                    }
                    (*parent_oid, Some(p))
                }
                Attachment { parent_oid, .. }
                | Cargo { parent_oid, .. }
                | ProxyCargo { parent_oid, .. } => (*parent_oid, reg.get_by_object_id(*parent_oid)),
                _ => continue,
            };
            let Some(parent_obj) = parent_obj else {
                continue;
            };
            let Some((root, kind, _)) = self.root_entity_of(parent_obj.net_id) else {
                continue;
            };
            if kind != EntityKind::Vehicle {
                continue;
            }
            let Some(v) = reg.get(root) else { return false };
            let dx = pos[0] - v.position[0];
            let dy = pos[1] - v.position[1];
            let dz = pos[2] - v.position[2];
            if !v.is_active()
                || loc.item_oid().is_some_and(|oid| oid != mv.item_oid)
                || !(dx * dx + dy * dy + dz * dz <= 20.25)
            {
                return false;
            }
            if mv.item_oid == player {
                let Vehicle { idx, .. } = loc else {
                    return false;
                };
                if src && self.player_vehicle_seat.get(&player) != Some(&(root, *idx as usize)) {
                    return false;
                }
                let tracked = self.vehicles.get(&root);
                if !src
                    && !self.player_vehicle_seat.contains_key(&player)
                    && tracked.is_some_and(|v| v.speed_ms.abs() > 3.)
                {
                    return false;
                }
                if !src {
                    let seat_count = tracked
                        .map(|veh| veh.spec.seat_count)
                        .unwrap_or_else(|| {
                            dayz_enforce::VehicleSpec::for_classname(&v.shape).seat_count
                        });
                    if *idx as usize >= seat_count
                        || self
                            .player_vehicle_seat
                            .get(&player)
                            .is_some_and(|(id, _)| *id != root)
                        || tracked.is_some_and(|v| v.seats[*idx as usize].is_some())
                    {
                        return false;
                    }
                }
                continue;
            }
            if item.kind != EntityKind::Item {
                return false;
            }
            if src && item.parent_net_id != Some(parent_obj.net_id) {
                return false;
            }
            if parent == v.object_id
                && let Attachment { slot, .. } = loc
            {
                if src {
                    if !matches!(self.world_runtime.item_location(item.net_id), Some(CreateLocation::Attachment { slot_id, .. }) if slot_id == slot)
                    {
                        return false;
                    }
                } else {
                    let fallback_spec;
                    let spec = if let Some(veh) = self.vehicles.get(&root) {
                        &veh.spec
                    } else {
                        fallback_spec = dayz_enforce::VehicleSpec::for_classname(&v.shape);
                        &fallback_spec
                    };
                    if !dayz_enforce::VehiclePartsState::accepts(spec, &item.shape) {
                        return false;
                    }
                    let mut same_part = 0;
                    for &id in reg.children_of(root) {
                        if id == item.net_id {
                            continue;
                        }
                        if let Some(CreateLocation::Attachment { slot_id, .. }) =
                            self.world_runtime.item_location(id)
                        {
                            if slot_id == slot {
                                return false;
                            }
                            if reg
                                .get(id)
                                .is_some_and(|o| o.shape.eq_ignore_ascii_case(&item.shape))
                            {
                                same_part += 1;
                            }
                        }
                    }
                    let limit = spec
                        .default_attachments
                        .iter()
                        .filter(|c| c.eq_ignore_ascii_case(&item.shape))
                        .count()
                        .max(1);
                    if same_part >= limit && !item.shape.eq_ignore_ascii_case("NivaWheel") {
                        return false;
                    }
                }
            }
        }
        true
    }

    fn execute_item_combine<
        I: DatagramIo,
        N: ControlNotifier,
        A: MissAdmissionPolicy,
        C: ProcessedServices,
    >(
        &mut self,
        server: &mut ServerInputRuntime<I, N, A, C>,
        session: SessionId,
        src_oid: u64,
        dst_oid: u64,
        now_ms: u64,
    ) -> bool {
        if src_oid == 0
            || dst_oid == 0
            || src_oid == dst_oid
            || self.accessible(session, src_oid).is_none()
            || self.accessible(session, dst_oid).is_none()
        {
            return false;
        }
        let src_info = self
            .world_runtime
            .registry()
            .get_by_object_id(src_oid)
            .and_then(|o| {
                self.world_runtime
                    .item_quantity(o.net_id)
                    .map(|q| (o.net_id, o.shape.clone(), q))
            });
        let dst_info = self
            .world_runtime
            .registry()
            .get_by_object_id(dst_oid)
            .and_then(|o| {
                self.world_runtime
                    .item_quantity(o.net_id)
                    .map(|q| (o.net_id, o.shape.clone(), q))
            });
        let (
            Some((src_net_id, src_shape, src_qty)),
            Some((dst_net_id, dst_shape, dst_qty)),
        ) = (src_info, dst_info)
        else {
            return false;
        };
        if !src_shape.eq_ignore_ascii_case(&dst_shape)
            || field::vessel(&src_shape)
            || src_shape.eq_ignore_ascii_case("BloodBagFull")
        {
            return false;
        }
        let avail = (dst_qty.quantity_max - dst_qty.quantity).max(0.0);
        let delta = src_qty.quantity.min(avail);
        if delta <= 0.0 {
            return false;
        }
        let src_root = self.root_entity_of(src_net_id).map(|(r, _, _)| r);
        let dst_root = self.root_entity_of(dst_net_id).map(|(r, _, _)| r);
        if let Ok(Some(dst_pkt)) =
            self.world_runtime
                .set_item_quantity(dst_net_id, dst_qty.quantity + delta, now_ms)
        {
            self.broadcast_bubble_reliable_for_net_id(server, dst_net_id, Some(session), &dst_pkt);
        }
        let src_rem = (src_qty.quantity - delta).max(0.0);
        if src_rem <= 0.01 {
            let _ = self.world_runtime.set_item_quantity(src_net_id, 0.0, now_ms);
            if self.session_hands_item.get(&session) == Some(&src_oid) {
                self.session_hands_item.remove(&session);
            }
            if let Ok(sj_del) =
                ReplicationMessage::SyncJuncture(SyncJunctureMsg::delete_item(src_oid))
                    .encode_framed()
            {
                let _ = server.send_reliable_game_message(session, &sj_del);
            }
            self.despawn_and_broadcast_delete(server, src_net_id, Some(session));
            if let Some(store) = self.world_store.as_mut()
                && store.remove(src_oid).is_some()
            {
                self.world_store_dirty = true;
            }
        } else if let Ok(Some(src_pkt)) =
            self.world_runtime
                .set_item_quantity(src_net_id, src_rem, now_ms)
        {
            self.broadcast_bubble_reliable_for_net_id(server, src_net_id, Some(session), &src_pkt);
        }
        if let Some(r) = src_root {
            self.persist_root_container_if_needed(r);
        }
        if let Some(r) = dst_root {
            self.persist_root_container_if_needed(r);
        }
        self.db_dirty = true;
        true
    }

    fn execute_item_split<
        I: DatagramIo,
        N: ControlNotifier,
        A: MissAdmissionPolicy,
        C: ProcessedServices,
    >(
        &mut self,
        server: &mut ServerInputRuntime<I, N, A, C>,
        session: SessionId,
        item_oid: u64,
        dst_loc: Option<&WireInventoryLocation>,
        use_stack_max: bool,
        now_ms: u64,
    ) -> bool {
        let Some((src_net_id, _)) = self.accessible(session, item_oid) else {
            return false;
        };
        let Some(sess) = self.sessions.get(&session).cloned() else {
            return false;
        };
        let Some(player_nid) = sess.world_net_id else {
            return false;
        };
        let player_oid = sess.world_object_id.unwrap_or(0);
        let player_pos = sess.spawn_pos;
        let player_yaw = sess.spawn_yaw;
        let Some(src_obj) = self.world_runtime.registry().get(src_net_id).cloned() else {
            return false;
        };
        if field::vessel(&src_obj.shape) || src_obj.shape.eq_ignore_ascii_case("BloodBagFull") {
            return false;
        }
        let Some(mut src_qty) = self.world_runtime.item_quantity(src_net_id) else {
            return false;
        };
        if src_qty.quantity < 2.0 {
            return false;
        }
        let split_amt = if use_stack_max {
            (src_qty.quantity * 0.5).floor().clamp(1.0, src_qty.quantity - 1.0)
        } else {
            (src_qty.quantity * 0.5).floor().clamp(1.0, src_qty.quantity - 1.0)
        };
        let src_rem = (src_qty.quantity - split_amt).max(1.0);
        let (_, drop_quat) =
            self.ground_drop_orientation(&src_obj.shape, player_yaw, src_obj.object_id ^ now_ms);
        let fallback_split_pos = self.resolve_drop_surface_pos(player_pos, player_yaw, 0.35);
        let mut dest_loc = match dst_loc {
            Some(wloc) => {
                let Some(mut loc) =
                    Self::wire_location_to_create_location(wloc, fallback_split_pos, drop_quat)
                else {
                    return false;
                };
                if let CreateLocation::Ground { ref mut position, .. } = loc {
                    *position = self.sanitize_ground_drop_pos(player_pos, *position);
                }
                loc
            }
            None => CreateLocation::Ground {
                position: fallback_split_pos,
                quat: drop_quat,
            },
        };
        if let CreateLocation::Hands { parent_net_id } = &mut dest_loc
            && *parent_net_id == 0
        {
            *parent_net_id = player_oid;
        }
        let spawn_pos = match &dest_loc {
            CreateLocation::Ground { position, .. } => {
                if self
                    .gameplay_rpc
                    .inventory_validator_mut()
                    .check_reach(player_pos, *position, None)
                    .is_err()
                {
                    return false;
                }
                *position
            }
            CreateLocation::Hands { parent_net_id }
            | CreateLocation::Attachment { parent_net_id, .. }
            | CreateLocation::Cargo { parent_net_id, .. }
            | CreateLocation::ProxyCargo { parent_net_id, .. } => {
                let Some(parent_obj) = self
                    .world_runtime
                    .registry()
                    .get_by_object_id(*parent_net_id)
                    .filter(|o| o.is_active())
                else {
                    return false;
                };
                let Some((dst_root_nid, dst_kind, dst_root_pos)) =
                    self.root_entity_of(parent_obj.net_id)
                else {
                    return false;
                };
                if dst_root_nid != player_nid
                    && (dst_kind == EntityKind::DayZCreature
                        || self.is_living_conscious_player_net(dst_root_nid)
                        || self
                            .gameplay_rpc
                            .inventory_validator_mut()
                            .check_reach(player_pos, dst_root_pos, None)
                            .is_err())
                {
                    return false;
                }
                dst_root_pos
            }
        };
        let Ok(child_nid) = self.world_runtime.spawn_world_object(
            NetworkObjectSpec {
                kind: EntityKind::Item,
                shape: src_obj.shape.clone(),
                position: spawn_pos,
                orientation: src_obj.orientation,
                scale: 1.0,
                parent_net_id: None,
                local: false,
                initial_flags: 0,
            },
            now_ms,
        ) else {
            return false;
        };
        if let Some(hp) = self.item_health.get(&src_net_id).copied() {
            self.item_health.insert(child_nid, hp);
        }
        src_qty.quantity = split_amt;
        self.world_runtime.register_item_quantity(child_nid, src_qty);
        let _ = self
            .world_runtime
            .set_item_quantity(child_nid, split_amt, now_ms);
        if let Ok(Some(src_pkt)) =
            self.world_runtime
                .set_item_quantity(src_net_id, src_rem, now_ms)
        {
            self.broadcast_bubble_reliable_for_net_id(server, src_net_id, Some(session), &src_pkt);
        }
        if let Ok(move_pkt) =
            self.world_runtime
                .move_inventory_item(child_nid, dest_loc, now_ms)
        {
            self.broadcast_bubble_reliable_for_net_id(server, child_nid, Some(session), &move_pkt);
        }
        if let CreateLocation::Hands { parent_net_id } = dest_loc
            && parent_net_id == player_oid
            && let Some(child_oid) = self.world_runtime.registry().get(child_nid).map(|o| o.object_id)
        {
            self.session_hands_item.insert(session, child_oid);
        }
        if let Some((src_root, _, _)) = self.root_entity_of(src_net_id) {
            self.persist_root_container_if_needed(src_root);
        }
        self.persist_root_container_if_needed(child_nid);
        self.force_replication_refresh = true;
        self.db_dirty = true;
        true
    }

    pub(super) fn validate_inventory_udt_move(
        &mut self,
        requester_uid: &str,
        player_net_id: Option<NetId>,
        player_oid: u64,
        player_pos: [f32; 3],
        mv: &super::action_manager::InventoryUdtMove,
    ) -> Result<Option<u64>, &'static str> {
        if !self.validate_vehicle_move(player_oid, player_pos, mv) {
            return Err("invalid vehicle location");
        }
        let Some(player_nid) = player_net_id else {
            return Err("missing player entity");
        };
        if mv.item_oid == player_oid
            && (matches!(mv.dst, WireInventoryLocation::Vehicle { .. })
                || matches!(mv.src, Some(WireInventoryLocation::Vehicle { .. })))
        {
            return Ok(None);
        }
        let item_obj = self
            .world_runtime
            .registry()
            .get_by_object_id(mv.item_oid)
            .filter(|o| o.is_active())
            .cloned()
            .ok_or("unknown item entity")?;
        if item_obj.kind != EntityKind::Item {
            return Err("non-item entity in inventory move");
        }
        let Some((src_root_nid, src_kind, src_root_pos)) = self.root_entity_of(item_obj.net_id) else {
            return Err("item missing root");
        };
        if src_kind == EntityKind::DayZCreature && !self.can_loot_creature(src_root_nid, player_pos) {
            return Err("creature must be dead and within reach");
        }
        let mut acquired_take = None;
        if src_root_nid != player_nid {
            if self.is_living_conscious_player_net(src_root_nid) {
                return Err("item owned by another living player");
            }
            let mut effective_src_pos = src_root_pos;
            if src_root_nid == item_obj.net_id
                && let Some(&env) = self.recently_thrown_items.get(&item_obj.net_id)
            {
                let candidate_pos = match mv.src {
                    Some(WireInventoryLocation::Ground { position, .. })
                        if position.iter().all(|v| v.is_finite()) && position != [0.0; 3] =>
                    {
                        position
                    }
                    _ => player_pos,
                };
                let max_reach_m = self
                    .gameplay_rpc
                    .inventory_validator()
                    .policy()
                    .max_reach_meters;
                let horiz_from_start =
                    (candidate_pos[0] - env.start_pos[0]).hypot(candidate_pos[2] - env.start_pos[2]);
                let vert_from_start = (candidate_pos[1] - env.start_pos[1]).abs();
                let dx = player_pos[0] - candidate_pos[0];
                let dy = player_pos[1] - candidate_pos[1];
                let dz = player_pos[2] - candidate_pos[2];
                if horiz_from_start <= env.max_radius_m
                    && vert_from_start <= 40.0
                    && (dx * dx + dy * dy + dz * dz) <= max_reach_m * max_reach_m
                {
                    effective_src_pos = candidate_pos;
                    let now_ms = self.elapsed_ms();
                    let _ = self.world_runtime.update_entity_transform(
                        item_obj.net_id,
                        candidate_pos,
                        None,
                        now_ms,
                    );
                    self.throws.remove(&item_obj.net_id);
                }
            }
            let expected_owner = self
                .gameplay_rpc
                .inventory_validator()
                .custody_owner(mv.item_oid)
                .map(str::to_owned);
            self.gameplay_rpc
                .inventory_validator_mut()
                .try_acquire_take(
                    mv.item_oid,
                    requester_uid,
                    player_pos,
                    effective_src_pos,
                    expected_owner.as_deref(),
                    None,
                )
                .map_err(|_| "inventory reach or custody violation")?;
            acquired_take = Some(mv.item_oid);
        }
        let dst_parent_oid = match mv.dst {
            WireInventoryLocation::Hands { parent_oid, .. } if parent_oid == 0 => player_oid,
            WireInventoryLocation::Attachment { parent_oid, .. }
            | WireInventoryLocation::Cargo { parent_oid, .. }
            | WireInventoryLocation::ProxyCargo { parent_oid, .. }
            | WireInventoryLocation::Hands { parent_oid, .. } => parent_oid,
            WireInventoryLocation::Ground { position, .. } => {
                if position.iter().all(|v| v.is_finite())
                    && position != [0.0; 3]
                    && self
                        .gameplay_rpc
                        .inventory_validator_mut()
                        .check_reach(player_pos, position, None)
                        .is_err()
                {
                    if let Some(tid) = acquired_take {
                        self.gameplay_rpc.inventory_validator_mut().release_in_flight(tid);
                    }
                    return Err("drop position out of reach");
                }
                if let Some(tid) = acquired_take {
                    self.gameplay_rpc.inventory_validator_mut().commit_custody(tid, None);
                } else {
                    self.gameplay_rpc
                        .inventory_validator_mut()
                        .commit_custody(mv.item_oid, None);
                }
                return Ok(acquired_take);
            }
            WireInventoryLocation::Vehicle { parent_oid, .. } => parent_oid,
            WireInventoryLocation::Unknown => {
                if let Some(tid) = acquired_take {
                    self.gameplay_rpc.inventory_validator_mut().release_in_flight(tid);
                }
                return Err("unknown inventory destination");
            }
        };
        if dst_parent_oid != 0 {
            let Some(dst_parent_obj) = self
                .world_runtime
                .registry()
                .get_by_object_id(dst_parent_oid)
                .filter(|o| o.is_active())
                .cloned()
            else {
                if let Some(tid) = acquired_take {
                    self.gameplay_rpc.inventory_validator_mut().release_in_flight(tid);
                }
                return Err("unknown destination parent");
            };
            if mv.item_oid == dst_parent_oid || dst_parent_obj.net_id == item_obj.net_id {
                if let Some(tid) = acquired_take {
                    self.gameplay_rpc.inventory_validator_mut().release_in_flight(tid);
                }
                return Err("self-parenting inventory nesting rejected");
            }
            if self.is_entity_under_root(dst_parent_obj.net_id, item_obj.net_id) {
                if let Some(tid) = acquired_take {
                    self.gameplay_rpc.inventory_validator_mut().release_in_flight(tid);
                }
                return Err("cyclic inventory nesting rejected");
            }
            let Some((dst_root_nid, dst_kind, dst_root_pos)) = self.root_entity_of(dst_parent_obj.net_id)
            else {
                if let Some(tid) = acquired_take {
                    self.gameplay_rpc.inventory_validator_mut().release_in_flight(tid);
                }
                return Err("destination missing root");
            };
            if dst_root_nid != player_nid
                && (dst_kind == EntityKind::DayZCreature
                    || self.is_living_conscious_player_net(dst_root_nid)
                    || self
                        .gameplay_rpc
                        .inventory_validator_mut()
                        .check_reach(player_pos, dst_root_pos, None)
                        .is_err())
            {
                if let Some(tid) = acquired_take {
                    self.gameplay_rpc.inventory_validator_mut().release_in_flight(tid);
                }
                return Err("destination owner or reach violation");
            }
            let new_owner = (dst_root_nid == player_nid).then_some(requester_uid);
            self.gameplay_rpc
                .inventory_validator_mut()
                .commit_custody(mv.item_oid, new_owner);
        } else if let Some(tid) = acquired_take {
            self.gameplay_rpc.inventory_validator_mut().release_in_flight(tid);
        }
        Ok(acquired_take)
    }

    pub(super) fn handle_game_message<
        I: DatagramIo,
        N: ControlNotifier,
        A: MissAdmissionPolicy + RetireCommittedAdmission,
        C: ProcessedServices,
    >(
        &mut self,
        server: &mut ServerInputRuntime<I, N, A, C>,
        session: SessionId,
        source: SocketAddr,
        payload: &[u8],
        journal: &Journal,
    ) {
        let replication_length = |eid, bytes: &[u8]| {
            if eid == 39 && bytes.starts_with(&VON_MESSAGE_MAGIC.to_le_bytes()) {
                if bytes.len() < VON_HEADER_LEN {
                    return Err(GameMessageDecodeError::Truncated);
                }
                let inner_len = u16::from_le_bytes([bytes[9], bytes[10]]) as usize;
                let total = VON_HEADER_LEN + inner_len;
                if total > bytes.len() {
                    return Err(GameMessageDecodeError::Truncated);
                }
                return Ok(Some(total));
            }
            if bytes.starts_with(&VON_CHANNEL_ACK_MAGIC.to_le_bytes()) {
                return Ok(Some(bytes.len()));
            }
            if dayz_world::replication_wire::MessageRegistry::Client.lookup(eid).is_none() {
                return Ok(None);
            }
            let mut reader = dayz_world::wire_codec::WireReader::new(bytes);
            reader.read_uleb128_u32().map_err(|_| GameMessageDecodeError::InvalidFieldValue)?;
            match ReplicationMessage::decode_fields(eid, &mut reader) {
                Ok(_) => Ok(Some(reader.position())),
                Err(dayz_world::wire_codec::WireError::InvalidMessageType(id)) if id == eid => Ok(None),
                Err(_) => Err(GameMessageDecodeError::InvalidFieldValue),
            }
        };
        if let Err(err) = visit_client_messages(payload, replication_length, |msg| match msg {
            Stage4ClientMessageRef::CreateIdentity(ci) => {
                let dpid = ci.dpnid;
                let ticket_len = ci.steam_session_ticket.len();
                let steam_id_nonzero = ci.steam_id != 0;
                let client_build = ci.build;
                let client_version = ci.version.to_owned();
                let res = server.record_create_identity(session, ci.to_owned());
                let mut details = serde_json::json!({
                    "dpnid": dpid,
                    "accepted": res.is_ok(),
                    "steam_id_nonzero": steam_id_nonzero,
                    "client_build": client_build,
                    "client_version": client_version,
                });
                if let Err(reason) = res {
                    details["reject_reason"] = serde_json::json!(format!("{reason:?}"));
                }
                record(
                    journal,
                    Event {
                        stage: "create_identity_received",
                        length: ticket_len,
                        source: Some(source),
                        sha256: None,
                        classification: Some(if res.is_ok() {
                            "identity_recorded"
                        } else {
                            "identity_rejected"
                        }),
                        matched_header: Some(details),
                    },
                );
                if res.is_ok() {
                    self.try_advance_post_auth_admission(server, session, Some(source), journal);
                }
            }
            Stage4ClientMessageRef::ClientState(cs) => {
                self.handle_client_state(server, session, source, cs.client_state, journal);
            }
            Stage4ClientMessageRef::LoginData(ld) => {
                let ld_now_ms = self.elapsed_ms();
                eprintln!(
                    "[stage4] t={ld_now_ms}ms join_milestone session={session:?} stage=login_data"
                );
                record(
                    journal,
                    Event {
                        stage: "login_data_received",
                        length: ld.params.len(),
                        source: Some(source),
                        sha256: None,
                        classification: Some("login_data"),
                        matched_header: None,
                    },
                );
                if !server.is_session_admitted(session) {
                    return;
                }
                match self.approved_for_spawn(session) {
                    Ok(true) => {
                        self.complete_world_spawn(server, session, source, journal);
                    }
                    Ok(false) => {
                        self.pending_pbo_spawn.insert(session, source);
                        record(
                            journal,
                            Event {
                                stage: "pbo_spawn_deferred",
                                length: 0,
                                source: Some(source),
                                sha256: None,
                                classification: Some("awaiting_pbo_manifest"),
                                matched_header: None,
                            },
                        );
                    }
                    Err((code, reason)) => {
                        self.reject_pbo_and_disconnect(
                            server,
                            session,
                            Some(source),
                            code,
                            reason,
                            journal,
                        );
                    }
                }
            }
            Stage4ClientMessageRef::RequestRespawn(_) | Stage4ClientMessageRef::Chat(_)
                if !self.protection_ready(session) => {}
            Stage4ClientMessageRef::RequestRespawn(_) => {
                self.handle_request_respawn(server, session, source, journal);
            }
            Stage4ClientMessageRef::LogoutRequest(lr) => {
                self.handle_logout_request(server, session, source, lr.logout_type, journal);
            }
            Stage4ClientMessageRef::Chat(chat_ref) => {
                let Some(sender_uid) = self.sessions.get(&session).map(|s| s.uid.clone()) else {
                    record(
                        journal,
                        Event {
                            stage: "game_message_ignored",
                            length: chat_ref.text.len(),
                            source: Some(source),
                            sha256: None,
                            classification: Some("chat_message_eid_12"),
                            matched_header: None,
                        },
                    );
                    return;
                };
                let channel = match chat_ref.channel {
                    0 => ChatChannel::Direct,
                    5 => ChatChannel::Vehicle,
                    _ => ChatChannel::Global,
                };
                let quality = if chat_ref.quality.is_finite() {
                    chat_ref.quality.clamp(0.0, 1.0)
                } else {
                    1.0
                };
                let req = ChatBroadcastRequest {
                    sender_uid,
                    channel,
                    quality,
                    text: chat_ref.text.to_owned(),
                    direct_radius_m: 40.0,
                };
                let now_us = self.elapsed_us();
                if let Some(RateLimitDecision::Dropped) =
                    server.check_session_rpc_rate_at(session, 12, now_us)
                {
                    self.rate_limited_packets += 1;
                    return;
                }
                if let Ok(outcome) = self
                    .gameplay_rpc
                    .handle_chat_message(&self.enforce_mission, req)
                {
                    let wire_chat = ChatMessage {
                        channel: outcome.channel as i32,
                        quality: outcome.quality,
                        sender: outcome.sender_name,
                        text: outcome.text,
                    };
                    self.chat_encode_buf.clear();
                    if wire_chat.encode_into(&mut self.chat_encode_buf).is_ok() {
                        for target_net_id in outcome.target_network_ids {
                            let target_dpnid = target_net_id.min(u32::MAX as u64) as u32;
                            if let Some(&target_sess) = self.dpnid_to_session.get(&target_dpnid) {
                                let _ = server.send_reliable_game_message(
                                    target_sess,
                                    &self.chat_encode_buf,
                                );
                            }
                        }
                        record(
                            journal,
                            Event {
                                stage: "chat_broadcast",
                                length: self.chat_encode_buf.len(),
                                source: Some(source),
                                sha256: None,
                                classification: Some("chat_message_eid_12"),
                                matched_header: None,
                            },
                        );
                    }
                }
            }
            Stage4ClientMessageRef::RawGame { eid, payload } => {
                self.handle_raw_game_message(server, session, source, eid, payload, journal);
            }
        }) {
            let first_eid = decode_uleb128(payload, &mut 0).ok();
            if self.malformed_log_count < 20 {
                self.malformed_log_count += 1;
                eprintln!(
                    "[stage4] malformed game msg first_eid={first_eid:?} len={} err={err:?} hex={}",
                    payload.len(),
                    format_hex_prefix(payload, 24),
                );
            }
            record(
                journal,
                Event {
                    stage: "stage4_game_message_malformed",
                    length: payload.len(),
                    source: Some(source),
                    sha256: None,
                    classification: Some("decode_failed"),
                    matched_header: Some(serde_json::json!({
                        "first_eid": first_eid,
                        "error": format!("{err:?}"),
                    })),
                },
            );
        }
    }

    fn handle_client_state<
        I: DatagramIo,
        N: ControlNotifier,
        A: MissAdmissionPolicy + RetireCommittedAdmission,
        C: ProcessedServices,
    >(
        &mut self,
        server: &mut ServerInputRuntime<I, N, A, C>,
        session: SessionId,
        source: SocketAddr,
        requested_state: u32,
        journal: &Journal,
    ) {
        match server.record_client_state_transition(session, requested_state) {
            Ok((old_state, new_state)) => {
                self.max_client_state_reached = self.max_client_state_reached.max(new_state);
                if let Some(sess) = self.sessions.get_mut(&session) {
                    sess.client_state = new_state;
                }
                record(
                    journal,
                    Event {
                        stage: "client_state_changed",
                        length: 0,
                        source: Some(source),
                        sha256: None,
                        classification: Some(match new_state {
                            4 => "mission_requested",
                            5 => "mission_loading",
                            6 => "mission_loaded",
                            7 => "client_ready",
                            8 => "host_or_pre_world",
                            9 => "world_sync",
                            10 => "in_game",
                            _ => "other_state",
                        }),
                        matched_header: Some(serde_json::json!({
                            "from": old_state,
                            "to": new_state,
                        })),
                    },
                );
                if matches!(new_state, 3 | 4 | 6) {
                    eprintln!(
                        "[stage4] t={}ms join_milestone session={session:?} stage=client_state_{new_state}",
                        self.elapsed_ms()
                    );
                }
                match new_state {
                    3 => {
                        let dpid = server
                            .pending_stage4_identity_summary(session)
                            .map_or(3, |(dpid, _, _, _)| dpid);
                        self.ensure_pbo_challenge_started(
                            server,
                            session,
                            dpid,
                            Some(source),
                            journal,
                        );
                    }
                    4 if self.server_state >= 2 => {
                        let mut header = MissionHeaderMessage::minimal_chernarus_plus();
                        if !self.world_name.eq_ignore_ascii_case("chernarusplus") {
                            header.island = self.world_name.clone();
                            header.file_name = self.mission_name.clone();
                        }
                        header.add_ons =
                            merge_mission_addons(&header.add_ons, &self.mod_cfg_patches_addons);
                        let params = MissionParamsMessage::default();
                        if let Ok(Some(bytes)) = server
                            .send_stage4_mission_header_and_params(session, &header, &params)
                        {
                            record(
                                journal,
                                Event {
                                    stage: "mission_header_sent",
                                    length: bytes,
                                    source: Some(source),
                                    sha256: None,
                                    classification: Some("mission_header_and_params"),
                                    matched_header: None,
                                },
                            );
                        }
                    }
                    6 => {
                        if self.server_state < 3 {
                            self.server_state = 3;
                        }
                        let _ = server.send_stage4_server_state(session, 3);
                        let c7 = ClientStateMessage { client_state: 7 }.encode();
                        let _ = server.send_reliable_game_message(session, &c7);

                        let st = build_server_time_msg(self.elapsed_ms(), true);
                        if let Ok(Some(bytes)) = server.send_stage4_server_time(session, &st) {
                            record(
                                journal,
                                Event {
                                    stage: "server_time_sent",
                                    length: bytes,
                                    source: Some(source),
                                    sha256: None,
                                    classification: Some("initial_server_time"),
                                    matched_header: None,
                                },
                            );
                        }
                        self.send_preload_sequence(server, session, source, journal);
                    }
                    7 => {
                        self.send_weather_init_if_needed(server, session, journal);
                    }
                    8 => {
                        if self.server_state < 4 {
                            self.server_state = 4;
                        }
                        let _ = server.send_stage4_server_state(session, 4);
                    }
                    9 => {
                        if let Some((dpnid, _, _, _)) =
                            server.pending_stage4_identity_summary(session)
                        {
                            self.broadcast_player_client_state(server, dpnid, 9);
                        }
                        self.send_weather_init_if_needed(server, session, journal);
                        let now_ms = self.elapsed_ms();
                        let st = build_server_time_msg(now_ms, true);
                        if let Ok(bytes) = st.encode()
                            && let Ok(sent) = server.send_reliable_game_message(session, &bytes)
                        {
                            if let Some(sess) = self.sessions.get_mut(&session) {
                                sess.last_server_time_ms = now_ms;
                            }
                            record(
                                journal,
                                Event {
                                    stage: "server_time_sent",
                                    length: sent,
                                    source: Some(source),
                                    sha256: None,
                                    classification: Some("world_sync_server_time"),
                                    matched_header: None,
                                },
                            );
                        }
                        if self.server_state < 4 {
                            self.server_state = 4;
                        }
                        let _ = server.send_stage4_server_state(session, self.server_state);
                        match self.approved_for_spawn(session) {
                            Ok(true) => {
                                self.complete_world_entry_in_game(server, session, source, journal);
                            }
                            Ok(false) => {
                                self.pending_pbo_spawn.entry(session).or_insert(source);
                            }
                            Err((code, reason)) => {
                                self.reject_pbo_and_disconnect(
                                    server,
                                    session,
                                    Some(source),
                                    code,
                                    reason,
                                    journal,
                                );
                            }
                        }
                    }
                    10 => {
                        if let Some((dpnid, _, _, _)) =
                            server.pending_stage4_identity_summary(session)
                        {
                            self.broadcast_player_client_state(server, dpnid, 10);
                        }
                        match self.approved_for_spawn(session) {
                            Ok(true) => {
                                self.complete_world_entry_in_game(server, session, source, journal);
                            }
                            Ok(false) => {
                                self.pending_pbo_spawn.entry(session).or_insert(source);
                            }
                            Err((code, reason)) => {
                                self.reject_pbo_and_disconnect(
                                    server,
                                    session,
                                    Some(source),
                                    code,
                                    reason,
                                    journal,
                                );
                            }
                        }
                    }
                    _ => {}
                }
            }
            Err(_) => {
                record(
                    journal,
                    Event {
                        stage: "client_state_changed",
                        length: 0,
                        source: Some(source),
                        sha256: None,
                        classification: Some("transition_rejected"),
                        matched_header: Some(serde_json::json!({
                            "requested": requested_state,
                        })),
                    },
                );
            }
        }
    }

    fn handle_request_respawn<
        I: DatagramIo,
        N: ControlNotifier,
        A: MissAdmissionPolicy,
        C: ProcessedServices,
    >(
        &mut self,
        server: &mut ServerInputRuntime<I, N, A, C>,
        session: SessionId,
        source: SocketAddr,
        journal: &Journal,
    ) {
        let Some(sess) = self.sessions.get(&session).cloned() else {
            return;
        };
        let was_dead = self
            .enforce_mission
            .player_sim(&sess.uid)
            .is_some_and(|sim| !sim.is_alive());
        let (pos, yaw) = self.select_spawn_coords(sess.steam_id ^ self.elapsed_ms());
        let identity = PlayerIdentity::new(&sess.uid, sess.dpnid.max(3) as u64, &sess.name);
        let req = RespawnRequest {
            identity,
            spawn_position: Vec3::new(pos[0], pos[1], pos[2]),
            spawn_yaw: yaw,
            cooldown_secs: 0.0,
        };
        let res = if let Some(db) = self.players_db.as_mut() {
            self.gameplay_rpc.respawn_and_persist(
                &mut self.enforce_mission,
                req,
                db,
                DEFAULT_SCRIPT_VERSION,
            )
        } else {
            self.gameplay_rpc
                .handle_request_respawn(&mut self.enforce_mission, req, None)
        };
        if res.is_ok() {
            let dpnid_u32 = sess.dpnid.max(1) as u32;
            if let Some(nid) = sess.world_net_id {
                self.combat_validator.remove_attacker(nid.raw());
            }
            if was_dead {
                if let Ok(Some(corpse_nid)) = self.world_runtime.detach_dead_player_as_corpse(dpnid_u32) {
                    let lifetime_ms =
                        (self.mission_economy.global("CleanupLifetimeDeadPlayer", 3600.0).max(1.0)
                            * 1000.0) as u64;
                    self.dead_player_corpses
                        .push((corpse_nid, self.elapsed_ms().saturating_add(lifetime_ms)));
                }
            } else if let Ok(Some((_, delete_pkt))) = self.world_runtime.despawn_player(dpnid_u32) {
                let _ = server.send_reliable_game_message(session, &delete_pkt);
            }
            if let Some(s) = self.sessions.get_mut(&session) {
                if let Some(old_oid) = s.world_object_id.take() {
                    self.object_id_to_dpnid.remove(&old_oid);
                }
                s.world_net_id = None;
                s.spawn_pos = pos;
                s.spawn_yaw = yaw;
                s.has_authoritative_yaw = true;
                s.new_character = true;
                s.inventory_dirty = true;
                s.armor = ArmorProfile::none();
                s.stamina = MAX_STAMINA;
                s.last_synced_health = 0.0;
                s.last_synced_blood = 0.0;
                s.last_synced_shock = 0.0;
                s.last_synced_stamina = -1.0;
                s.last_synced_hud_masks = [-1, -1];
                s.client_sim_ready = false;
                s.inputs_received = 0;
                s.last_processed_input_ts = None;
                s.raised_megaphone = None;
                s.first_playing_input_ms = None;
                s.first_playing_input_base_ts = None;
                s.fall_peak_y = None;
                s.fall_descending_ticks = 0;
                s.speed_sample_pos = pos;
                s.speed_sample_ms = 0;
                s.measured_h_speed = 0.0;
                s.last_hud_resync_ms = 0;
                s.last_client_pos = None;
                s.collider_clamp_streak = 0;
            }
            self.session_stomach.insert(session, StomachDigestion::new());
            self.session_stamina.insert(session, StaminaHandler::new());
            self.session_stamina_sync_state
                .insert(session, (MAX_STAMINA, false, None));
            self.session_hands_item.remove(&session);
            self.session_quickbar.remove(&session);
            self.last_active_symptom.remove(&session);
            self.recent_firearm_shots.remove(&session);
            self.spawn_player_in_world(server, session, source, journal);
            self.sync_session_vitals(server, session);
            self.db_dirty = true;
            self.respawns_completed += 1;
            eprintln!(
                "[stage4] handle_request_respawn session={session:?} uid={} oid={:?}",
                sess.uid,
                self.sessions.get(&session).and_then(|s| s.world_object_id)
            );
        }
        record(
            journal,
            Event {
                stage: "request_respawn",
                length: 0,
                source: Some(source),
                sha256: None,
                classification: Some(if res.is_ok() {
                    "respawned"
                } else {
                    "respawn_rejected"
                }),
                matched_header: None,
            },
        );
    }

    fn handle_logout_request<
        I: DatagramIo,
        N: ControlNotifier,
        A: MissAdmissionPolicy,
        C: ProcessedServices,
    >(
        &mut self,
        server: &mut ServerInputRuntime<I, N, A, C>,
        session: SessionId,
        source: SocketAddr,
        logout_type: i32,
        journal: &Journal,
    ) {
        self.sync_player_inventory_to_sim(session);
        let Some(sess) = self.sessions.get(&session).cloned() else {
            return;
        };
        let identity = PlayerIdentity::new(&sess.uid, sess.dpnid.max(3) as u64, &sess.name);
        let res = self.gameplay_rpc.handle_logout_request(
            &mut self.enforce_mission,
            identity,
            logout_type,
            false,
            KickReason::None,
            self.players_db.as_mut().map(|db| db as &mut dyn PlayersDbBackend),
            DEFAULT_SCRIPT_VERSION,
        );
        let Ok(outcome) = res else {
            return;
        };
        let (reply_secs, pending) = match outcome {
            LogoutRpcOutcome::CountdownStarted { remaining_secs, .. } => {
                (remaining_secs as i32, true)
            }
            LogoutRpcOutcome::Completed { .. } => (0, false),
            LogoutRpcOutcome::Cancelled { .. } => (-1, false),
            LogoutRpcOutcome::CancelIgnoredDisconnected { .. } => return,
        };
        if let Some(s) = self.sessions.get_mut(&session) {
            s.logout_pending = pending;
        }
        let resp = LogoutResponseMessage { time: reply_secs }.encode();
        let _ = server.send_reliable_game_message(session, &resp);
        record(
            journal,
            Event {
                stage: "logout_request_handled",
                length: resp.len(),
                source: Some(source),
                sha256: None,
                classification: Some(if pending {
                    "logout_countdown_started"
                } else if reply_secs < 0 {
                    "logout_cancelled"
                } else {
                    "logout_completed"
                }),
                matched_header: Some(serde_json::json!({ "time": reply_secs })),
            },
        );
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn apply_pbo_verifier_step<
        I: DatagramIo,
        N: ControlNotifier,
        A: MissAdmissionPolicy + RetireCommittedAdmission,
        C: ProcessedServices,
    >(
        &mut self,
        server: &mut ServerInputRuntime<I, N, A, C>,
        session: SessionId,
        source: SocketAddr,
        eid: u32,
        was_terminal: bool,
        step: PboVerifierStep,
        journal: &Journal,
    ) {
        for frame in &step.outbound_frames {
            let _ = server.send_reliable_game_message(session, frame);
        }
        let already_in_phase_c = self
            .sessions
            .get(&session)
            .is_some_and(|s| s.phase_c_ask_sent);
        if matches!(step.verdict, Some(PboSessionVerdict::Approved { .. })) {
            if !was_terminal && !already_in_phase_c && self.sig_ver_required >= 2 {
                let phase_c_target = self.pbo_engine.as_ref().and_then(|eng| {
                    if eng.policy().allowed_bikeys.is_empty() {
                        return None;
                    }
                    let format_config_path = |prefix: &str| {
                        let trimmed = prefix.trim_end_matches(['/', '\\']);
                        if trimmed.is_empty() {
                            None
                        } else {
                            Some(format!("{trimmed}\\config.cpp"))
                        }
                    };
                    let entries = eng.catalog().entries();
                    if let Some(script_entry) = entries.iter().find(|e| {
                        !e.bisigns.is_empty()
                            && e.name.to_ascii_lowercase().ends_with("scripts.pbo")
                    }) && let Some(vpath) = format_config_path(&script_entry.bank_prefix)
                    {
                        return Some(vpath);
                    }
                    entries
                        .iter()
                        .filter(|e| !e.bisigns.is_empty())
                        .find_map(|e| format_config_path(&e.bank_prefix))
                });
                let ask_sent = phase_c_target
                    .as_deref()
                    .is_some_and(|vpath| self.trigger_session_file_ask(server, session, vpath, 0));
                if ask_sent {
                    return;
                }
            }
            if !was_terminal {
                self.pbo_verifications_passed += 1;
                eprintln!(
                    "[stage4] t={}ms join_milestone session={session:?} stage=pbo_approved",
                    self.elapsed_ms()
                );
                record(
                    journal,
                    Event {
                        stage: "pbo_session_approved",
                        length: 0,
                        source: Some(source),
                        sha256: None,
                        classification: Some("pbo_verdict_approved"),
                        matched_header: Some(serde_json::json!({ "eid": eid })),
                    },
                );
            }
            self.try_advance_post_auth_admission(server, session, Some(source), journal);
            self.resume_pending_spawn(server, session, journal);
        } else if let Some(PboSessionVerdict::Rejected { code, reason, .. }) = step.verdict {
            if !was_terminal {
                self.pbo_verifications_rejected += 1;
            }
            self.record_pbo_rejection(code, reason.clone());
            if !server.is_session_admitted(session)
                && let Some(req) = server.active_auth_request_details(session)
            {
                let _ = server.apply_content_verdict(ContentVerdictEvent {
                    session: req.session,
                    local_key: req.local_key,
                    expected_steam_id: req.expected_steam_id,
                    request_id: req.request_id,
                    verdict: ContentVerdict::Rejected { code },
                });
            }
            eprintln!(
                "[stage4] pbo_session_rejected session={session:?} eid={eid} code={code} reason={reason}"
            );
            record(
                journal,
                Event {
                    stage: "pbo_session_rejected",
                    length: 0,
                    source: Some(source),
                    sha256: None,
                    classification: Some("pbo_verdict_rejected"),
                    matched_header: Some(serde_json::json!({
                        "code": code,
                        "eid": eid,
                        "reason": reason,
                    })),
                },
            );
            let _ = server.disconnect(session);
            self.on_session_disconnected(session);
        }
    }

    pub(super) fn handle_raw_segmented_frame<
        I: DatagramIo,
        N: ControlNotifier,
        A: MissAdmissionPolicy + RetireCommittedAdmission,
        C: ProcessedServices,
    >(
        &mut self,
        server: &mut ServerInputRuntime<I, N, A, C>,
        session: SessionId,
        source: SocketAddr,
        raw_payload: &[u8],
        journal: &Journal,
    ) {
        let now_ms = self.elapsed_ms();
        let Some((was_terminal, step)) = self.pbo_verifiers.get_mut(&session).map(|verifier| {
            let wt = verifier.is_terminal();
            let s = verifier.on_raw_segmented_frame(raw_payload, now_ms);
            (wt, s)
        }) else {
            return;
        };
        self.apply_pbo_verifier_step(server, session, source, 0, was_terminal, step, journal);
    }

    pub(super) fn handle_raw_game_message<
        I: DatagramIo,
        N: ControlNotifier,
        A: MissAdmissionPolicy + RetireCommittedAdmission,
        C: ProcessedServices,
    >(
        &mut self,
        server: &mut ServerInputRuntime<I, N, A, C>,
        session: SessionId,
        source: SocketAddr,
        eid: u32,
        payload: &[u8],
        journal: &Journal,
    ) {
        if matches!(eid, 74..=79 | 87 | 88) {
            let now_ms = self.elapsed_ms();
            if let Some((was_terminal, step)) = self.pbo_verifiers.get_mut(&session).map(|verifier| {
                let wt = verifier.is_terminal();
                let s = verifier.on_inbound_frame(payload, now_ms);
                (wt, s)
            }) {
                self.apply_pbo_verifier_step(server, session, source, eid, was_terminal, step, journal);
            }
            return;
        }

        let now_us = self.elapsed_us();
        if let Some(RateLimitDecision::Dropped) =
            server.check_session_stage5_payload_at(session, payload, now_us)
        {
            self.rate_limited_packets += 1;
            if self.rate_limited_packets <= 8 || self.rate_limited_packets.is_power_of_two() {
                record(
                    journal,
                    Event {
                        stage: "stage5_rate_limited",
                        length: payload.len(),
                        source: Some(source),
                        sha256: None,
                        classification: Some("rpc_rate_limit_dropped"),
                        matched_header: Some(serde_json::json!({
                            "eid": eid,
                            "dropped_total": self.rate_limited_packets,
                        })),
                    },
                );
            }
            return;
        }

        if let Some(be) = self.battleye.as_mut()
            && eid == be.client_eid()
        {
            if server.is_session_admitted(session) && !be.receive(session, payload) {
                self.reject_protection(server, session, "invalid_frame", journal);
            }
            return;
        }
        if !self.protection_ready(session) {
            return;
        }
        if (eid == 39 && payload.starts_with(&VON_MESSAGE_MAGIC.to_le_bytes()))
            || payload.starts_with(&VON_CHANNEL_ACK_MAGIC.to_le_bytes())
        {
            self.handle_inbound_von_payload(server, Some(session), source, payload, None, journal);
            return;
        }

        let rep_msgs = match decode_message_packet(payload) {
            Ok(msgs) => msgs,
            Err(err) => {
                if matches!(
                    eid,
                    MSG_IMPACT_EFFECTS_SOURCES
                        | MSG_IMPACT_EFFECTS_27
                        | MSG_IMPACT_EFFECTS_28
                        | MSG_FIRE_WEAPON
                        | MSG_SHOT_EVENT
                        | MSG_SHOT_EVENT_BATCH
                ) {
                    self.combat_anticheat_denials += 1;
                }
                if self.ignored_log_count < 20 {
                    self.ignored_log_count += 1;
                    eprintln!(
                        "[stage4] decode_message_packet failed eid={eid} len={} err={err:?} hex={}",
                        payload.len(),
                        format_hex_prefix(payload, 24),
                    );
                }
                record(
                    journal,
                    Event {
                        stage: "game_message_ignored",
                        length: payload.len(),
                        source: Some(source),
                        sha256: None,
                        classification: Some("malformed_or_unhandled_eid"),
                        matched_header: Some(serde_json::json!({
                            "eid": eid,
                            "name": dayz_world::replication_wire::MessageRegistry::Client
                                .lookup(eid).map(|entry| entry.name),
                        })),
                    },
                );
                return;
            }
        };

        if matches!(
            eid,
            MSG_IMPACT_EFFECTS_SOURCES
                | MSG_IMPACT_EFFECTS_27
                | MSG_IMPACT_EFFECTS_28
                | MSG_FIRE_WEAPON
                | MSG_SHOT_EVENT
                | MSG_SHOT_EVENT_BATCH
        ) {
            record(
                journal,
                Event {
                    stage: "combat_wire_received",
                    length: payload.len(),
                    source: Some(source),
                    sha256: None,
                    classification: Some("combat_eid"),
                    matched_header: Some(serde_json::json!({ "eid": eid })),
                },
            );
        }

        for rmsg in rep_msgs {
            match rmsg {
                ReplicationMessage::FireWeapon(ref fw) => {
                    self.handle_fire_weapon_msg(server, session, source, fw, journal);
                }
                ReplicationMessage::CreateShot(ref shot) => {
                    if !self.can_act_in_combat(session) {
                        continue;
                    }
                    if let Ok(pkt) = ReplicationMessage::CreateShot(shot.clone()).encode_framed()
                        && let Some(pos) = shot.create_pos
                    {
                        self.broadcast_bubble_excluding_session(server, pos, session, &pkt);
                    }
                }
                ReplicationMessage::UpdateShot(_)
                | ReplicationMessage::CreatePawn(_)
                | ReplicationMessage::UpdatePositionPawnIncremental(_) => {}
                ReplicationMessage::ShotEvent(ref ev) => {
                    let single_batch = ShotEventBatchMsg {
                        response: false,
                        events: vec![Some(ev.clone())],
                    };
                    self.handle_shot_event_batch_msg(
                        server,
                        session,
                        source,
                        &single_batch,
                        journal,
                    );
                }
                ReplicationMessage::ShotEventBatch(ref batch) => {
                    self.handle_shot_event_batch_msg(server, session, source, batch, journal);
                }
                ReplicationMessage::ImpactEffects(ref imp) => {
                    self.handle_impact_effects_msg(server, session, imp);
                }
                ReplicationMessage::AskForHiveUpdate(_) => {
                    if let Ok(bytes) =
                        (AskForHiveUpdateResponseMessage { bin_data: Vec::new() }).encode()
                    {
                        let _ = server.send_reliable_game_message(session, &bytes);
                    }
                }
                ReplicationMessage::UpdateNetworkInputActions(input_msg) => {
                    let Some(sess) = self.sessions.get(&session) else {
                        continue;
                    };
                    self.inputs_received += 1;
                    let now_ms = self.elapsed_ms();
                    if matches!(self.inputs_received, 1 | 10 | 50 | 100 | 500 | 1000) {
                        eprintln!(
                            "[stage4] t={}ms UpdateNetworkInputActions(9) decoded count={} base_ts={} chunks={}",
                            now_ms,
                            self.inputs_received,
                            input_msg.input_data.frame_or_timestamp,
                            input_msg.input_data.chunks.len(),
                        );
                    }
                    let uid = sess.uid.clone();
                    let dpnid_u32 = sess.dpnid.max(1) as u32;
                    let sess_client_state = sess.client_state;
                    let sess_on_connect_sent = sess.on_connect_sent;
                    let sess_inputs_received = sess.inputs_received.saturating_add(1);
                    let sess_client_sim_ready = sess.client_sim_ready;
                    let world_oid = sess.world_object_id;
                    let last_reconcile_ms = sess.last_reconcile_ms;
                    let last_input_ack_ms = sess.last_input_ack_ms;
                    let prev_input_ms = sess.last_input_ms;
                    let prev_pos = sess.spawn_pos;
                    let mut climbing_ladder = sess.climbing_ladder;
                    let ladder_anchor = sess.ladder_anchor_pos;
                    let prev_input_ts = sess.last_processed_input_ts;
                    let echo_log_count = sess.sync_juncture_echo_log_count;
                    let base_ts = input_msg.input_data.frame_or_timestamp;
                    let player_alive = self
                        .enforce_mission
                        .player_sim(&uid)
                        .is_none_or(|s| s.vitals.is_alive());
                    let (first_playing_ms, first_playing_base_ts) =
                        if player_alive && sess_client_state >= 9 && sess_on_connect_sent {
                            (
                                Some(sess.first_playing_input_ms.unwrap_or(now_ms)),
                                Some(sess.first_playing_input_base_ts.unwrap_or(base_ts)),
                            )
                        } else {
                            (sess.first_playing_input_ms, sess.first_playing_input_base_ts)
                        };
                    if let Some(sess_mut) = self.sessions.get_mut(&session) {
                        sess_mut.inputs_received = sess_inputs_received;
                        if player_alive && sess_client_state >= 9 && sess_on_connect_sent {
                            sess_mut.first_playing_input_ms.get_or_insert(now_ms);
                            sess_mut.first_playing_input_base_ts.get_or_insert(base_ts);
                        }
                    }

                    let window = super::input_window::InputWindow::new(
                        &input_msg, prev_input_ts, world_oid,
                    );
                    let steps = input_window_steps(&window, prev_input_ts, self.bounds);
                    let newest_ts = steps.last().map(|(ts, _, _)| *ts);

                    if !steps.is_empty() {
                        let mut chunk_steps: Vec<(f32, PlayerInputFrame)> =
                            steps.iter().map(|(_, dt, f)| (*dt, f.clone())).collect();
                        if !sess_client_sim_ready {
                            for (_, frame) in &mut chunk_steps {
                                if let Some(p) = frame.latest_move_pos
                                    && ((p.x.abs() < 1.0 && p.y.abs() < 1.0 && p.z.abs() < 1.0)
                                        || (p.x - prev_pos[0]).hypot(p.z - prev_pos[2]) > 50.0)
                                {
                                    frame.latest_move_pos = None;
                                }
                            }
                        }
                        let last_frame = &steps.last().expect("non-empty steps").2;
                        let activity = activity_from_frame(last_frame);
                        let decoded_latest_pose =
                            newest_ts.and_then(|ts| window.pose(ts)).filter(|(pos, _)| {
                                super::stage5::is_valid_world_pos(*pos, self.bounds)
                            });
                        let mut latest_move_pos = last_frame.latest_move_pos;
                        if !sess_client_sim_ready
                            && let Some(p) = latest_move_pos
                            && ((p.x.abs() < 1.0 && p.y.abs() < 1.0 && p.z.abs() < 1.0)
                                || (p.x - prev_pos[0]).hypot(p.z - prev_pos[2]) > 50.0)
                        {
                            latest_move_pos = None;
                        }
                        let latest_move_yaw = if latest_move_pos.is_some() {
                            decoded_latest_pose
                                .and_then(|(_, y)| y)
                                .filter(|y| y.is_finite())
                        } else {
                            None
                        };
                        let seated_info = self.sessions.get(&session).and_then(|s| {
                            Some((
                                s.seated_vehicle_oid?,
                                s.seated_seat_index?,
                                s.spawn_pos,
                                s.spawn_yaw,
                                s.activity,
                            ))
                        });
                        let mut handled_vehicle_input = false;
                        if let Some((veh_oid, seat_idx, prev_seat_pos, prev_seat_yaw, prev_activity)) =
                            seated_info
                            && let Some(veh_net_id) =
                                self.vehicle_by_object_id.get(&veh_oid).copied()
                            && let Some((seat_pos, veh_yaw, driver_oid)) =
                                self.vehicles.get(&veh_net_id).map(|v| {
                                    (v.seat_world_position(seat_idx), v.yaw, v.driver_oid())
                                })
                        {
                            if seat_idx == 0
                                && driver_oid == world_oid
                                && self.can_act(session, 0)
                                && let Some(&(_, chunk)) = window.chunks.last()
                            {
                                self.vehicle_driver_inputs.insert(
                                    veh_net_id,
                                    vehicle_world::controls(last_frame, chunk),
                                );
                            }
                            let pose_changed = prev_seat_pos != seat_pos
                                || prev_seat_yaw != veh_yaw
                                || prev_activity != ActivityLevel::Idle;
                            if pose_changed {
                                self.sync_mission_player_pose(&uid, seat_pos, Some(veh_yaw));
                                self.movement_validator
                                    .register_player(u64::from(dpnid_u32), seat_pos);
                                let _ = self.world_runtime.update_player_state(
                                    dpnid_u32,
                                    seat_pos,
                                    veh_yaw,
                                    0,
                                    now_ms,
                                );
                                self.von_relay.update_peer_position(dpnid_u32, seat_pos);
                            }
                            if let Some(sess_mut) = self.sessions.get_mut(&session) {
                                if pose_changed {
                                    sess_mut.spawn_pos = seat_pos;
                                    sess_mut.spawn_yaw = veh_yaw;
                                    sess_mut.activity = ActivityLevel::Idle;
                                    sess_mut.last_client_pos = None;
                                    sess_mut.collider_clamp_streak = 0;
                                }
                                sess_mut.last_input_ms = now_ms;
                            }
                            handled_vehicle_input = true;
                        }
                        if let Some(p) = latest_move_pos
                            && climbing_ladder
                            && let Some(anchor) = ladder_anchor
                            && (p.x - anchor[0]).hypot(p.z - anchor[2]) > 2.5
                        {
                            climbing_ladder = false;
                            self.set_climbing_ladder(session, false, None);
                        }
                        let (pre_streak, pre_last_client_pos) = self
                            .sessions
                            .get(&session)
                            .map(|s| (s.collider_clamp_streak, s.last_client_pos))
                            .unwrap_or((0, None));
                        let validator_opt = if self.anti_cheat_enabled && !climbing_ladder {
                            Some(&mut self.movement_validator)
                        } else {
                            None
                        };
                        let terrain_ref = self.terrain.as_ref();
                        if !handled_vehicle_input
                            && (latest_move_pos.is_some_and(|p| !p.is_finite())
                                || chunk_steps
                                    .iter()
                                    .any(|(_, f)| f.latest_move_pos.is_some_and(|p| !p.is_finite())))
                        {
                            record(
                                journal,
                                Event {
                                    stage: "anticheat_movement_kicked",
                                    length: 0,
                                    source: Some(source),
                                    sha256: None,
                                    classification: Some("non-finite position or dt"),
                                    matched_header: None,
                                },
                            );
                            let _ = server.disconnect(session);
                            self.on_session_disconnected(session);
                            return;
                        }
                        if !handled_vehicle_input
                            && let Ok(move_out) =
                            self.enforce_mission.apply_player_input_chunks_with_terrain(
                                &uid,
                                &chunk_steps,
                                latest_move_pos,
                                validator_opt,
                                u64::from(dpnid_u32),
                                |x, z| {
                                    terrain_ref.and_then(|tf| {
                                        tf.sample_surface(x, z).ok().map(|s| TerrainSample {
                                            height: s.height,
                                            slope_degrees: s.slope_degrees,
                                        })
                                    })
                                },
                            )
                        {
                            let proposed = [
                                move_out.final_outcome.position.x,
                                move_out.final_outcome.position.y,
                                move_out.final_outcome.position.z,
                            ];
                            if !proposed.iter().all(|v| v.is_finite()) {
                                record(
                                    journal,
                                    Event {
                                        stage: "anticheat_movement_kicked",
                                        length: 0,
                                        source: Some(source),
                                        sha256: None,
                                        classification: Some("non-finite position or dt"),
                                        matched_header: None,
                                    },
                                );
                                let _ = server.disconnect(session);
                                self.on_session_disconnected(session);
                                return;
                            }
                            let mut pos =
                                self.constrain_step(session, proposed, move_out.total_dt_secs);
                            let mut clamped = move_out.clamped_or_rejected || proposed != pos;
                            if clamped
                                && !climbing_ladder
                                && let Some(raw_p) = latest_move_pos
                            {
                                let raw_arr = [raw_p.x, raw_p.y, raw_p.z];
                                if let Some(recovered) = self.try_smooth_clamp_recovery(
                                    session,
                                    &uid,
                                    dpnid_u32,
                                    pre_streak,
                                    pre_last_client_pos,
                                    raw_arr,
                                    move_out.total_dt_secs,
                                ) {
                                    pos = recovered;
                                    clamped = false;
                                    self.sync_mission_player_pose(&uid, pos, latest_move_yaw);
                                    eprintln!(
                                        "[stage4] movement_clamp_recovered uid={uid} from={prev_pos:?} to={pos:?} streak={}",
                                        pre_streak + 1
                                    );
                                }
                            } else if !clamped {
                                if pre_streak >= 3 {
                                    eprintln!(
                                        "[stage4] movement_clamp_recovered uid={uid} from={prev_pos:?} to={pos:?} streak={}",
                                        pre_streak + 1
                                    );
                                }
                                if let Some(sess_mut) = self.sessions.get_mut(&session) {
                                    sess_mut.collider_clamp_streak = 0;
                                    sess_mut.last_client_pos = None;
                                }
                            }
                            if clamped && proposed != pos {
                                self.movement_validator
                                    .register_player(u64::from(dpnid_u32), pos);
                            }
                            let effective_yaw = latest_move_yaw.unwrap_or(move_out.final_outcome.yaw);
                            if climbing_ladder && (pos[1] - prev_pos[1]).abs() <= 6.0 {
                                self.movement_validator
                                    .register_player(u64::from(dpnid_u32), pos);
                            }
                            if clamped {
                                self.sync_mission_player_pose(&uid, pos, latest_move_yaw);
                                record(
                                    journal,
                                    Event {
                                        stage: "anticheat_movement_clamped",
                                        length: 0,
                                        source: Some(source),
                                        sha256: None,
                                        classification: Some(
                                            move_out.clamp_reason.unwrap_or("movement_clamped"),
                                        ),
                                        matched_header: None,
                                    },
                                );
                            } else if let Some(y) = latest_move_yaw {
                                self.sync_mission_player_pose(&uid, pos, Some(y));
                            }
                            let _ = self.world_runtime.update_player_state(
                                dpnid_u32,
                                pos,
                                effective_yaw,
                                move_out.final_outcome.stance.as_i32(),
                                now_ms,
                            );
                            self.von_relay.update_peer_position(dpnid_u32, pos);
                            let dt_window = move_out.total_dt_secs.max(0.016);
                            let inst_h_speed =
                                (pos[0] - prev_pos[0]).hypot(pos[2] - prev_pos[2]) / dt_window;
                            let _ = prev_input_ms;
                            let allow_immediate_zero =
                                decoded_latest_pose.is_none() && activity == ActivityLevel::Idle;
                            let measured_h_speed = if let Some(sess_mut) =
                                self.sessions.get_mut(&session)
                            {
                                update_session_rolling_speed(
                                    sess_mut,
                                    pos,
                                    inst_h_speed,
                                    allow_immediate_zero,
                                    now_ms,
                                )
                            } else {
                                0.0
                            };
                            let eff_speed = inst_h_speed.max(measured_h_speed);
                            let any_sprint = steps.iter().any(|(_, _, f)| f.sprint);
                            let effective_activity = if any_sprint || eff_speed >= 4.45 {
                                ActivityLevel::Sprint
                            } else if activity == ActivityLevel::Walk || eff_speed >= 0.35 {
                                ActivityLevel::Walk
                            } else {
                                ActivityLevel::Idle
                            };
                            self.db_dirty = true;
                            let is_retail_player_move = input_msg.latest_move.len() >= 25
                                && input_msg.latest_move.get(8).is_some_and(|&c| {
                                    (1..=64).contains(&c)
                                        && input_msg.latest_move.len() == 9 + 16 * usize::from(c)
                                });
                            if let Some(sess_mut) = self.sessions.get_mut(&session) {
                                sess_mut.activity = effective_activity;
                                sess_mut.spawn_pos = pos;
                                if is_retail_player_move {
                                    sess_mut.retail_reconciliation_client = true;
                                }
                                if latest_move_yaw.is_some() {
                                    sess_mut.has_authoritative_yaw = true;
                                    sess_mut.spawn_yaw = effective_yaw;
                                } else if decoded_latest_pose.is_some() {
                                    sess_mut.has_authoritative_yaw = false;
                                    let dx = pos[0] - prev_pos[0];
                                    let dz = pos[2] - prev_pos[2];
                                    if dx.hypot(dz) >= 0.05 {
                                        sess_mut.spawn_yaw = dx.atan2(dz);
                                    } else {
                                        sess_mut.spawn_yaw = effective_yaw;
                                    }
                                } else {
                                    sess_mut.spawn_yaw = effective_yaw;
                                }
                                sess_mut.last_input_ms = now_ms;
                            }
                            if (sess_inputs_received == 1
                                || sess_inputs_received == 10
                                || sess_inputs_received % 200 == 0)
                                && !input_msg.latest_move.is_empty()
                            {
                                eprintln!(
                                    "[stage4] latest_move diag uid={} oid={:?} inputs={} len={} count_b8={} decoded={:?} applied_pos={:?} clamped={} hex={}",
                                    uid,
                                    world_oid,
                                    sess_inputs_received,
                                    input_msg.latest_move.len(),
                                    input_msg.latest_move.get(8).copied().unwrap_or(0),
                                    decoded_latest_pose,
                                    pos,
                                    clamped,
                                    hex_prefix(&input_msg.latest_move, 25),
                                );
                            }
                            self.apply_player_fall_check(
                                server,
                                session,
                                prev_pos,
                                pos,
                                now_ms,
                                journal,
                            );
                            let player_can_backtrack = self
                                .enforce_mission
                                .player_sim(&uid)
                                .is_none_or(|s| {
                                    s.vitals.is_alive() && !s.is_unconscious && !s.is_restrained
                                })
                                && self.sessions.get(&session).is_none_or(|s| {
                                    s.seated_vehicle_oid.is_none() && !s.retail_reconciliation_client
                                });
                            let sess_retail_reconciliation_client = self
                                .sessions
                                .get(&session)
                                .is_some_and(|s| s.retail_reconciliation_client);
                            if let Some(oid) = world_oid {
                                if clamped
                                    && player_can_backtrack
                                    && session_backtracking_ready(
                                        sess_client_state,
                                        sess_on_connect_sent,
                                        sess_inputs_received,
                                        sess_client_sim_ready,
                                        first_playing_ms,
                                        first_playing_base_ts,
                                        now_ms,
                                    )
                                    && now_ms.saturating_sub(last_reconcile_ms)
                                        >= RECONCILE_THROTTLE_MS
                                    && let Ok(bt_pkt) =
                                        ReplicationMessage::BacktrackingStateDayZPlayer(
                                            BacktrackingStateDayZPlayerMsg {
                                                object_id: oid,
                                                input_timestamp: input_msg
                                                    .input_data
                                                    .frame_or_timestamp,
                                                position: pos,
                                                orientation: yaw_to_mat3(effective_yaw),
                                                heading: effective_yaw,
                                                stance: move_out.final_outcome.stance.as_i32(),
                                            },
                                        )
                                        .encode_framed()
                                {
                                    if let Some(sess_mut) = self.sessions.get_mut(&session) {
                                        sess_mut.last_reconcile_ms = now_ms;
                                    }
                                    let _ = server.send_unreliable_game_message(session, &bt_pkt);
                                }
                                if (!clamped || sess_retail_reconciliation_client)
                                    && player_alive
                                    && sess_client_state >= 9
                                    && !input_msg.input_data.chunks.is_empty()
                                    && (last_input_ack_ms == 0
                                        || now_ms.saturating_sub(last_input_ack_ms) >= 50
                                        || input_msg.input_data.chunks.len() >= 4)
                                {
                                    let ack_ts = input_msg
                                        .input_data
                                        .frame_or_timestamp
                                        .wrapping_add(1);
                                    if let Ok(nm_pkt) = ReplicationMessage::NetworkMovement(
                                        NetworkMovementMsg::approval(oid, ack_ts, ack_ts),
                                    )
                                    .encode_framed()
                                    {
                                        if let Some(sess_mut) = self.sessions.get_mut(&session) {
                                            sess_mut.last_input_ack_ms = now_ms;
                                        }
                                        let _ =
                                            server.send_unreliable_game_message(session, &nm_pkt);
                                    }
                                }
                            }
                        }
                    }

                    // A retransmitted window has no fresh steps. It cannot
                    // move the player again or repeat a user-data action.
                    let mut logged_echoes = echo_log_count;
                    let mut saw_bit_020 = false;
                    for &(_, chunk) in &window.chunks {
                        if let Some(udt_items) = &chunk.bit_010 {
                            for entry in udt_items {
                                self.dispatch_client_udt_entry(
                                    server,
                                    session,
                                    entry,
                                    source,
                                    journal,
                                );
                            }
                        }
                        if let Some(junctures) = &chunk.bit_020 {
                            if !junctures.is_empty() {
                                saw_bit_020 = true;
                            }
                            for (idx, entry) in junctures {
                                if logged_echoes < 10 {
                                    logged_echoes += 1;
                                    eprintln!(
                                        "[stage4] t={}ms SyncJuncture echo bit_020 id={idx} len={}",
                                        now_ms,
                                        entry.len()
                                    );
                                }
                            }
                        }
                    }
                    if let Some(sess_mut) = self.sessions.get_mut(&session) {
                        if let Some(ts) = newest_ts {
                            sess_mut.last_processed_input_ts = Some(ts);
                        }
                        if saw_bit_020 && player_alive && sess_client_state >= 9 && sess_on_connect_sent {
                            if !sess_mut.client_sim_ready {
                                sess_mut.last_synced_hud_masks = [-1, -1];
                                sess_mut.last_synced_stamina = -1.0;
                                sess_mut.last_hud_resync_ms = 0;
                            }
                            sess_mut.client_sim_ready = true;
                        }
                        sess_mut.sync_juncture_echo_log_count = logged_echoes;
                    }
                }
                ReplicationMessage::UpdateDayZPlayer(upd) => {
                    let Some(sess) = self.sessions.get(&session) else {
                        continue;
                    };
                    let uid = sess.uid.clone();
                    let dpnid_u32 = sess.dpnid.max(1) as u32;
                    let sess_client_state = sess.client_state;
                    let sess_on_connect_sent = sess.on_connect_sent;
                    let sess_inputs_received = sess.inputs_received;
                    let player_alive = self
                        .enforce_mission
                        .player_sim(&uid)
                        .is_none_or(|s| s.vitals.is_alive());
                    let sess_client_sim_ready = sess.client_sim_ready
                        || (player_alive && sess_client_state >= 9 && sess_on_connect_sent);
                    let first_playing_ms = sess.first_playing_input_ms;
                    let first_playing_base_ts = sess.first_playing_input_base_ts;
                    let world_oid = sess.world_object_id;
                    let last_ms = sess.last_input_ms;
                    let prev_pos = sess.spawn_pos;
                    let mut climbing_ladder = sess.climbing_ladder;
                    let ladder_anchor = sess.ladder_anchor_pos;
                    let current_yaw = sess.spawn_yaw;
                    let Some(ref state_bytes) = upd.update_state else {
                        continue;
                    };
                    let Ok((mut pos, _quat)) = decode_dayz_player_update_state(state_bytes) else {
                        continue;
                    };
                    let now_ms = self.elapsed_ms();
                    let dt_secs = if last_ms == 0 {
                        0.05
                    } else {
                        ((now_ms.saturating_sub(last_ms) as f32) / 1000.0).clamp(0.02, 0.5)
                    };
                    let (pre_streak, pre_last_client_pos) = self
                        .sessions
                        .get(&session)
                        .map(|s| (s.collider_clamp_streak, s.last_client_pos))
                        .unwrap_or((0, None));
                    let proposed = pos;
                    if !proposed.iter().all(|v| v.is_finite()) {
                        record(
                            journal,
                            Event {
                                stage: "anticheat_movement_kicked",
                                length: 0,
                                source: Some(source),
                                sha256: None,
                                classification: Some("non-finite position or dt"),
                                matched_header: None,
                            },
                        );
                        let _ = server.disconnect(session);
                        self.on_session_disconnected(session);
                        return;
                    }
                    pos = self.constrain_step(session, proposed, dt_secs);
                    let mut clamped = proposed != pos;
                    if pre_streak >= 3 && !clamped {
                        self.movement_validator
                            .register_player(u64::from(dpnid_u32), pos);
                        eprintln!(
                            "[stage4] update_person_clamp_recovered uid={uid} from={prev_pos:?} to={pos:?} streak={}",
                            pre_streak + 1
                        );
                    }
                    if climbing_ladder
                        && let Some(anchor) = ladder_anchor
                        && (pos[0] - anchor[0]).hypot(pos[2] - anchor[2]) > 2.5
                    {
                        climbing_ladder = false;
                        self.set_climbing_ladder(session, false, None);
                    }
                    if climbing_ladder && (pos[1] - prev_pos[1]).abs() <= 6.0 {
                        self.movement_validator
                            .register_player(u64::from(dpnid_u32), pos);
                    } else if self.anti_cheat_enabled {
                        match self.movement_validator.validate_player_step(
                            u64::from(dpnid_u32),
                            pos,
                            MovementStance::ErectSprint,
                            dt_secs,
                        ) {
                            MovementCheckOutcome::Accepted => {
                                if clamped
                                    && proposed.iter().all(|v| v.is_finite())
                                    && let Some(sess_mut) = self.sessions.get_mut(&session)
                                {
                                    let max_smooth_h =
                                        (dayz_enforce::player_sim::MAX_SPRINT_SPEED_MPS
                                            * 1.35
                                            * dt_secs.max(0.05)
                                            + 1.25)
                                            .max(2.0);
                                    let smooth = pre_last_client_pos.is_some_and(|lp| {
                                        (proposed[0] - lp[0]).hypot(proposed[2] - lp[2])
                                            <= max_smooth_h
                                            && (proposed[1] - lp[1]).abs() <= 2.0
                                    });
                                    sess_mut.collider_clamp_streak = if smooth {
                                        pre_streak.saturating_add(1)
                                    } else {
                                        1
                                    };
                                    sess_mut.last_client_pos = Some(proposed);
                                }
                            }
                            MovementCheckOutcome::Clamped {
                                clamped_pos,
                                reason,
                            } => {
                                if let Some(recovered) = self.try_smooth_clamp_recovery(
                                    session,
                                    &uid,
                                    dpnid_u32,
                                    pre_streak,
                                    pre_last_client_pos,
                                    proposed,
                                    dt_secs,
                                ) {
                                    clamped = false;
                                    pos = recovered;
                                    eprintln!(
                                        "[stage4] update_person_clamp_recovered uid={uid} from={prev_pos:?} to={pos:?} streak={}",
                                        pre_streak + 1
                                    );
                                } else {
                                    clamped = true;
                                    pos = clamped_pos;
                                    record(
                                        journal,
                                        Event {
                                            stage: "anticheat_movement_clamped",
                                            length: 0,
                                            source: Some(source),
                                            sha256: None,
                                            classification: Some(reason),
                                            matched_header: None,
                                        },
                                    );
                                }
                            }
                            MovementCheckOutcome::RejectedDisconnect { reason } => {
                                let dx = proposed[0] - prev_pos[0];
                                let dy = proposed[1] - prev_pos[1];
                                let dz = proposed[2] - prev_pos[2];
                                let horiz_dist = dx.hypot(dz);
                                let within_world = proposed.iter().all(|v| v.is_finite())
                                    && self
                                        .movement_validator
                                        .policy()
                                        .world_bounds
                                        .contains(proposed)
                                    && horiz_dist <= 500.0
                                    && dy.abs() <= 100.0;
                                let terrain_sample = if within_world {
                                    self.terrain.as_ref().and_then(|tf| {
                                        tf.sample_surface(proposed[0], proposed[2]).ok()
                                    })
                                } else {
                                    None
                                };
                                let floor_y_valid = terrain_sample.is_none_or(|s| {
                                    !s.height.is_finite()
                                        || (proposed[1] >= s.height - 0.5
                                            && proposed[1]
                                                <= s.height
                                                    + dayz_enforce::player_sim::MAX_BUILDING_FLOOR_ABOVE_TERRAIN_M)
                                });
                                let slope_blocked = terrain_sample.is_some_and(|s| {
                                    s.slope_degrees.is_finite()
                                        && s.slope_degrees
                                            > dayz_enforce::player_sim::MAX_WALKABLE_SLOPE_DEGREES
                                        && s.height.is_finite()
                                        && s.height > prev_pos[1] + 0.05
                                        && (proposed[1] - s.height).abs() < 0.75
                                });
                                if within_world && floor_y_valid {
                                    if !slope_blocked {
                                        if let Some(recovered) = self.try_smooth_clamp_recovery(
                                            session,
                                            &uid,
                                            dpnid_u32,
                                            pre_streak,
                                            pre_last_client_pos,
                                            proposed,
                                            dt_secs,
                                        ) {
                                            clamped = false;
                                            pos = recovered;
                                            eprintln!(
                                                "[stage4] update_person_clamp_recovered uid={uid} from={prev_pos:?} to={pos:?} streak={}",
                                                pre_streak + 1
                                            );
                                        } else {
                                            let max_horiz_step =
                                                dayz_enforce::player_sim::MAX_SPRINT_SPEED_MPS
                                                    * 1.25
                                                    * dt_secs.max(0.05)
                                                    + dayz_enforce::player_sim::MAX_STEP_TOLERANCE_M;
                                            let upward_limit =
                                                3.5 + (dt_secs.max(0.05) * 6.0).min(4.0);
                                            let (step_x, step_z) = if horiz_dist > max_horiz_step
                                                && horiz_dist > 1e-6
                                            {
                                                let scale = max_horiz_step / horiz_dist;
                                                (
                                                    prev_pos[0] + dx * scale,
                                                    prev_pos[2] + dz * scale,
                                                )
                                            } else {
                                                (proposed[0], proposed[2])
                                            };
                                            let raw_y =
                                                prev_pos[1] + dy.clamp(-18.0, upward_limit);
                                            let safe_y = match self.terrain.as_ref().and_then(|tf| {
                                                tf.sample_surface(step_x, step_z).ok()
                                            }) {
                                                Some(s)
                                                    if s.height.is_finite()
                                                        && (raw_y < s.height - 0.5
                                                            || raw_y
                                                                > s.height
                                                                    + dayz_enforce::player_sim::MAX_BUILDING_FLOOR_ABOVE_TERRAIN_M) =>
                                                {
                                                    s.height
                                                }
                                                _ => raw_y,
                                            };
                                            let stepped = [step_x, safe_y, step_z];
                                            self.movement_validator
                                                .register_player(u64::from(dpnid_u32), stepped);
                                            clamped = true;
                                            pos = stepped;
                                            record(
                                                journal,
                                                Event {
                                                    stage: "anticheat_movement_clamped",
                                                    length: 0,
                                                    source: Some(source),
                                                    sha256: None,
                                                    classification: Some(reason),
                                                    matched_header: None,
                                                },
                                            );
                                        }
                                    } else {
                                        self.movement_validator
                                            .register_player(u64::from(dpnid_u32), prev_pos);
                                        clamped = true;
                                        pos = prev_pos;
                                        record(
                                            journal,
                                            Event {
                                                stage: "anticheat_movement_clamped",
                                                length: 0,
                                                source: Some(source),
                                                sha256: None,
                                                classification: Some("steep slope climb blocked"),
                                                matched_header: None,
                                            },
                                        );
                                    }
                                } else {
                                    record(
                                        journal,
                                        Event {
                                            stage: "anticheat_movement_kicked",
                                            length: 0,
                                            source: Some(source),
                                            sha256: None,
                                            classification: Some(reason),
                                            matched_header: None,
                                        },
                                    );
                                    let _ = server.disconnect(session);
                                    self.on_session_disconnected(session);
                                    return;
                                }
                            }
                        }
                    }
                    let _ = self
                        .world_runtime
                        .update_player_state(dpnid_u32, pos, current_yaw, 0, now_ms);
                    self.von_relay.update_peer_position(dpnid_u32, pos);
                    self.sync_mission_player_pose(&uid, pos, Some(current_yaw));
                    let inst_h_speed =
                        (pos[0] - prev_pos[0]).hypot(pos[2] - prev_pos[2]) / dt_secs.max(0.016);
                    let measured_h_speed = if let Some(sess_mut) = self.sessions.get_mut(&session) {
                        update_session_rolling_speed(sess_mut, pos, inst_h_speed, true, now_ms)
                    } else {
                        0.0
                    };
                    let eff_speed = inst_h_speed.max(measured_h_speed);
                    let activity = if eff_speed >= 4.6 {
                        ActivityLevel::Sprint
                    } else if eff_speed >= 0.35 {
                        ActivityLevel::Walk
                    } else {
                        ActivityLevel::Idle
                    };
                    if let Some(sess_mut) = self.sessions.get_mut(&session) {
                        sess_mut.activity = activity;
                        sess_mut.spawn_pos = pos;
                        sess_mut.last_input_ms = now_ms;
                        if player_alive && sess_client_state >= 9 && sess_on_connect_sent {
                            if !sess_mut.client_sim_ready {
                                sess_mut.last_synced_hud_masks = [-1, -1];
                                sess_mut.last_synced_stamina = -1.0;
                                sess_mut.last_hud_resync_ms = 0;
                            }
                            sess_mut.client_sim_ready = true;
                        }
                    }
                    self.apply_player_fall_check(server, session, prev_pos, pos, now_ms, journal);
                    self.db_dirty = true;
                    let can_backtrack = self
                        .enforce_mission
                        .player_sim(&uid)
                        .is_none_or(|s| {
                            s.vitals.is_alive() && !s.is_unconscious && !s.is_restrained
                        })
                        && self.sessions.get(&session).is_none_or(|s| {
                            s.seated_vehicle_oid.is_none() && !s.retail_reconciliation_client
                        });
                    if clamped
                        && can_backtrack
                        && session_backtracking_ready(
                            sess_client_state,
                            sess_on_connect_sent,
                            sess_inputs_received,
                            sess_client_sim_ready,
                            first_playing_ms,
                            first_playing_base_ts,
                            now_ms,
                        )
                        && let Some(oid) = world_oid
                        && let Ok(bt_pkt) = ReplicationMessage::BacktrackingStateDayZPlayer(
                            BacktrackingStateDayZPlayerMsg {
                                object_id: oid,
                                input_timestamp: 0,
                                position: pos,
                                orientation: yaw_to_mat3(current_yaw),
                                heading: current_yaw,
                                stance: 0,
                            },
                        )
                        .encode_framed()
                    {
                        let _ = server.send_unreliable_game_message(session, &bt_pkt);
                    }
                }
                ReplicationMessage::InteractBuilding(ib) => {
                    let now_ms = self.elapsed_ms();
                    if ib.door < 0 {
                        if self.door_fail_log_count < 500 {
                            self.door_fail_log_count += 1;
                            eprintln!(
                                "[stage4] t={now_ms}ms interact_building_invalid_door building={:#x} door={}",
                                ib.building, ib.door
                            );
                        }
                        continue;
                    }
                    let has_model_backed_building = self
                        .static_building_doors
                        .get_building(ib.building)
                        .is_some()
                        || self
                            .world_runtime
                            .registry()
                            .get_by_object_id(ib.building)
                            .is_some_and(|o| {
                                o.kind == EntityKind::Building
                                    && self
                                        .static_building_doors
                                        .get_model_by_class(&o.shape)
                                        .is_some()
                            });
                    if self.handle_static_door_action(
                        server,
                        session,
                        ib.building,
                        None,
                        -1,
                        Some(ib.door as usize),
                        None,
                        None,
                        &[],
                        source,
                        journal,
                    ) {
                        continue;
                    }
                    if has_model_backed_building {
                        continue;
                    }
                    let Some(sess) = self.sessions.get(&session) else {
                        continue;
                    };
                    let sender_uid = sess.uid.clone();
                    let player_pos = sess.spawn_pos;
                    if !self.apply_and_broadcast_door_toggle(
                        server,
                        &sender_uid,
                        ib.building,
                        ib.door as u32,
                        player_pos,
                        Some(source),
                        journal,
                    ) && self.door_fail_log_count < 500
                    {
                        self.door_fail_log_count += 1;
                        eprintln!(
                            "[stage4] t={now_ms}ms interact_building_door_unresolved building={:#x} door={} uid={sender_uid}",
                            ib.building, ib.door
                        );
                    }
                }
                ReplicationMessage::UpdateItemRadio(ref radio) => {
                    let oid = radio.vehicle.object_id;
                    if let Some((nid, _)) = self.accessible(session, oid)
                        && let Some(is_on) = radio.is_on
                    {
                        let radio_now_ms = self.elapsed_ms();
                        let entry = self.active_energy_items.entry(nid).or_insert_with(|| {
                            let (default_e, qty_max) = ActiveEnergyItemKind::Generic.defaults();
                            ActiveEnergyItemState {
                                object_id: oid,
                                kind: ActiveEnergyItemKind::Generic,
                                owner_session: Some(session),
                                switched_on: false,
                                energy_remaining: default_e,
                                energy_max: default_e,
                                qty_max,
                                burn_elapsed_secs: 0.0,
                                radio_channel: 0,
                                burning_state: 0,
                                last_sync_ms: radio_now_ms,
                            }
                        });
                        entry.owner_session = Some(session);
                        entry.switched_on = is_on;
                        entry.last_sync_ms = radio_now_ms;
                        self.sync_session_radio_freq(session);
                    }
                }
                ReplicationMessage::TransmitterState(ref tx) => {
                    let oid = tx.vehicle.object_id;
                    if let Some((nid, _)) = self.accessible(session, oid)
                        && (tx.is_on.is_some() || tx.chan_ix.is_some())
                    {
                        let radio_now_ms = self.elapsed_ms();
                        let entry = self.active_energy_items.entry(nid).or_insert_with(|| {
                            let (default_e, qty_max) = ActiveEnergyItemKind::Generic.defaults();
                            ActiveEnergyItemState {
                                object_id: oid,
                                kind: ActiveEnergyItemKind::Generic,
                                owner_session: Some(session),
                                switched_on: false,
                                energy_remaining: default_e,
                                energy_max: default_e,
                                qty_max,
                                burn_elapsed_secs: 0.0,
                                radio_channel: 0,
                                burning_state: 0,
                                last_sync_ms: radio_now_ms,
                            }
                        });
                        entry.owner_session = Some(session);
                        if let Some(is_on) = tx.is_on {
                            entry.switched_on = is_on;
                        }
                        if let Some(ch) = tx.chan_ix {
                            entry.radio_channel = ch.min(u32::from(u8::MAX)) as u8;
                        }
                        entry.last_sync_ms = radio_now_ms;
                        self.sync_session_radio_freq(session);
                    }
                }
                ReplicationMessage::InventoryCommand(ic) => {
                    let Some(sess) = self.sessions.get(&session) else {
                        continue;
                    };
                    let sender_uid = sess.uid.clone();
                    let player_pos = sess.spawn_pos;
                    let player_yaw = sess.spawn_yaw;
                    let world_oid = sess.world_object_id.unwrap_or(0);
                    let live_item = self
                        .world_runtime
                        .registry()
                        .get_by_object_id(ic.object)
                        .or_else(|| self.world_runtime.registry().get(NetId(ic.object)))
                        .filter(|o| matches!(o.kind, EntityKind::Item))
                        .map(|o| (o.net_id, o.object_id, o.parent_net_id))
                        .or_else(|| {
                            self.sample_loot
                                .filter(|(n, oid, _)| n.raw() == ic.object || *oid == ic.object)
                                .map(|(n, oid, _)| (n, oid, None))
                        });
                    let parsed_dst = (!ic.buff.is_empty())
                        .then(|| parse_inventory_udt(&ic.buff))
                        .flatten()
                        .and_then(|p| p.primary)
                        .and_then(|mv| {
                            let cls = self.resolve_item_classname_for_oid(ic.object);
                            let (_, drop_quat) =
                                self.ground_drop_orientation(&cls, player_yaw, mv.item_oid);
                            Self::wire_location_to_create_location(&mv.dst, player_pos, drop_quat)
                        });
                    let (action, world_move) = if let Some(dest_loc) = parsed_dst {
                        if let Some((item_net_id, item_oid, _)) = live_item {
                            let act = match dest_loc {
                                CreateLocation::Ground { .. } => InventoryCommandAction::Drop {
                                    slot: ItemSlot::Bandage,
                                    classname: self.resolve_item_classname_for_oid(ic.object),
                                },
                                _ => InventoryCommandAction::PickupFromGround {
                                    ground_net_id: item_oid.max(item_net_id.raw()),
                                    to_slot: ItemSlot::Bandage,
                                    quickbar_slot: None,
                                    max_pickup_radius_m: self
                                        .movement_validator
                                        .policy()
                                        .max_reach_meters,
                                },
                            };
                            (act, Some((item_net_id, dest_loc)))
                        } else {
                            let resolved_cls = self.resolve_item_classname_for_oid(ic.object);
                            (
                                InventoryCommandAction::Drop {
                                    slot: ItemSlot::Bandage,
                                    classname: resolved_cls,
                                },
                                None,
                            )
                        }
                    } else if let Some((item_net_id, item_oid, parent_nid)) =
                        live_item
                        && (self.gameplay_rpc.ground_item(ic.object).is_some()
                            || parent_nid.is_none())
                    {
                        (
                            InventoryCommandAction::PickupFromGround {
                                ground_net_id: item_oid.max(item_net_id.raw()),
                                to_slot: ItemSlot::Bandage,
                                quickbar_slot: None,
                                max_pickup_radius_m: self
                                    .movement_validator
                                    .policy()
                                    .max_reach_meters,
                            },
                            Some((
                                item_net_id,
                                CreateLocation::Hands {
                                    parent_net_id: world_oid,
                                },
                            )),
                        )
                    } else {
                        let resolved_cls = self.resolve_item_classname_for_oid(ic.object);
                        (
                            InventoryCommandAction::Drop {
                                slot: ItemSlot::Bandage,
                                classname: resolved_cls,
                            },
                            live_item.map(|(item_net_id, _, _)| {
                                (
                                    item_net_id,
                                    CreateLocation::Ground {
                                        position: player_pos,
                                        quat: [0.0, 0.0, 0.0, 1.0],
                                    },
                                )
                            }),
                        )
                    };
                    let _ = self.apply_inventory_command_and_sync(
                        server,
                        Some(session),
                        &sender_uid,
                        player_pos,
                        ic.object,
                        action,
                        world_move,
                        ic.buff,
                        journal,
                    );
                }
                ReplicationMessage::SyncJuncture(sj) => {
                    if sj.validate_params().is_err() {
                        continue;
                    }
                    let player_alive = self
                        .sessions
                        .get(&session)
                        .and_then(|s| self.enforce_mission.player_sim(&s.uid))
                        .is_none_or(|sim| sim.vitals.is_alive());
                    if player_alive
                        && let Some(sess_mut) = self.sessions.get_mut(&session)
                        && sess_mut.client_state >= 9
                        && sess_mut.on_connect_sent
                    {
                        sess_mut.client_sim_ready = true;
                    }
                    // An inventory echo acknowledges a command. Actual moves
                    // must pass through the validated inventory handler.
                }
                ReplicationMessage::VoiceOn(vo) => {
                    if !self.von_relay.config().disable_von
                        && let Some(sess) = self.sessions.get(&session)
                    {
                        let sender_dpnid = sess.dpnid.max(1) as u32;
                        let quality = self.von_relay.config().normalized_codec_quality() as u8;
                        let frame = VonVoiceFrame::new(
                            sender_dpnid,
                            VonChannel::Direct,
                            self.von_tx_seq,
                            quality,
                            &SILENT_OPUS_DTX_FRAME,
                        );
                        self.von_tx_seq = self.von_tx_seq.wrapping_add(1).max(1);
                        let now_us = self.elapsed_us();
                        if matches!(
                            self.route_player_speech(session, &frame, now_us),
                            VonRouteOutcome::Relayed { .. }
                        ) && let Ok(pkt) = ReplicationMessage::VoiceOn(
                            dayz_world::replication_wire::VoiceOnMsg {
                                dpnid: sender_dpnid,
                                voice_on: vo.voice_on,
                            },
                        )
                        .encode_framed()
                        {
                            for &target_dpnid in &self.von_recipients_buf {
                                if let Some(&target_sess) =
                                    self.dpnid_to_session.get(&target_dpnid)
                                {
                                    let _ = server.send_reliable_game_message(target_sess, &pkt);
                                }
                            }
                        }
                    }
                }
                ReplicationMessage::VoiceLevel(vl) => {
                    if let Some(sess) = self.sessions.get_mut(&session) {
                        sess.voice_level = vl.level.clamp(0, 2) as i32;
                    }
                }
                ReplicationMessage::VonMute(vm) => {
                    if let Some(sess) = self.sessions.get_mut(&session) {
                        sess.von_muted = vm.mute;
                    }
                }
                // 145 is reserved for a server diagnostic. The authenticated
                // transport is the only source of peer identity.
                ReplicationMessage::VonDpid(_) => {}
                ReplicationMessage::BlockPlayersRequest(req) => {
                    if let Some(sess) = self.sessions.get_mut(&session) {
                        sess.blocked_ids.extend(req.player_ids);
                    }
                }
                ReplicationMessage::ResetBlockListRequest(req) => {
                    if let Some(sess) = self.sessions.get_mut(&session) {
                        sess.blocked_ids.clear();
                        sess.blocked_ids.extend(req.player_ids);
                    }
                }
                ReplicationMessage::MutePlayersPlatformRequest(req) => {
                    if let Some(sess) = self.sessions.get_mut(&session) {
                        sess.muted_ids.extend(req.player_ids);
                    }
                }
                ReplicationMessage::ResetMuteListPlatformRequest(req) => {
                    if let Some(sess) = self.sessions.get_mut(&session) {
                        sess.muted_ids.clear();
                        sess.muted_ids.extend(req.player_ids);
                    }
                }
                ReplicationMessage::ScriptRPC(rpc) => {
                    if matches!(
                        rpc.rpc_type,
                        CF_FRAMEWORK_RPC_ID | CF_NETWORKED_VARS_RPC_ID | VPP_FRAMEWORK_RPC_ID
                    ) {
                        self.handle_mod_script_rpc(
                            server,
                            session,
                            source,
                            rpc.rpc_type,
                            &rpc.rpc_params,
                            journal,
                        );
                        continue;
                    }
                    let Some((sender_uid, player_pos)) = self
                        .sessions
                        .get(&session)
                        .map(|s| (s.uid.clone(), s.spawn_pos))
                    else {
                        continue;
                    };
                    let rpc_target = rpc.rpc_target;
                    let raw_rpc_params = rpc.rpc_params.clone();
                    let req = ScriptRpcRequest {
                        sender_uid,
                        rpc_type: rpc.rpc_type,
                        rpc_target,
                        rpc_params: rpc.rpc_params,
                    };
                    match self
                        .gameplay_rpc
                        .handle_script_rpc(&self.enforce_mission, req)
                    {
                        Ok(ScriptRpcOutcome::Dispatched {
                            rpc_type,
                            handler_name,
                            payload_len,
                            ..
                        }) => {
                            self.mod_rpcs_handled += 1;
                            self.dispatch_vanilla_script_rpc(
                                server,
                                session,
                                rpc_type,
                                rpc_target,
                                player_pos,
                                &raw_rpc_params,
                            );
                            record(
                                journal,
                                Event {
                                    stage: "script_rpc_dispatched",
                                    length: payload_len,
                                    source: Some(source),
                                    sha256: None,
                                    classification: Some("vanilla_script_rpc"),
                                    matched_header: Some(serde_json::json!({
                                        "rpc_type": rpc_type,
                                        "handler": handler_name,
                                    })),
                                },
                            );
                        }
                        Ok(ScriptRpcOutcome::DroppedUnknown { rpc_type, reason }) => {
                            self.mod_rpcs_denied += 1;
                            record(
                                journal,
                                Event {
                                    stage: "script_rpc_denied",
                                    length: 0,
                                    source: Some(source),
                                    sha256: None,
                                    classification: Some(reason),
                                    matched_header: Some(serde_json::json!({
                                        "rpc_type": rpc_type,
                                        "name": dayz_world::replication_wire::erpc_name(rpc_type),
                                    })),
                                },
                            );
                        }
                        Err(_) => {
                            self.mod_rpcs_denied += 1;
                        }
                    }
                }
                ReplicationMessage::RequestRespawn => {
                    self.handle_request_respawn(server, session, source, journal);
                }
                ReplicationMessage::LogoutRequest(lr) => {
                    self.handle_logout_request(server, session, source, lr.logout_type, journal);
                }
                _ => {}
            }
        }
    }

    fn dispatch_vanilla_script_rpc<
        I: DatagramIo,
        N: ControlNotifier,
        A: MissAdmissionPolicy,
        C: ProcessedServices,
    >(
        &mut self,
        server: &mut ServerInputRuntime<I, N, A, C>,
        session: SessionId,
        rpc_type: i32,
        rpc_target: u64,
        player_pos: [f32; 3],
        raw_params: &[u8],
    ) {
        let mut reader = QStreamReader::new(raw_params);
        match rpc_type {
            0 => {
                // ERPC_SYNC_ITEM_VAR
                if rpc_target != 0 && self.accessible(session, rpc_target).is_some() {
                    self.mark_inventory_dirty(session);
                    self.db_dirty = true;
                }
            }
            3 => {
                // ERPC_WRITE_NOTE_CLIENT -> Param1<string>
                if rpc_target != 0
                    && self.accessible(session, rpc_target).is_some()
                    && let Ok(mut text) = reader.read_string()
                {
                    if text.len() > 1024 {
                        let mut end = 1024;
                        while !text.is_char_boundary(end) {
                            end -= 1;
                        }
                        text.truncate(end);
                    }
                    self.paper_notes.insert(rpc_target, text.clone());
                    self.db_dirty = true;
                    if let Ok(pkt) =
                        ReplicationMessage::ScriptRPC(ScriptRpcMsg::write_note(rpc_target, &text))
                            .encode_framed()
                    {
                        let _ = server.send_reliable_game_message(session, &pkt);
                    }
                }
            }
            108 => {
                // ERPC_CODE_LOCK_REQUEST -> Param1<string>
                let dialed = reader
                    .read_string()
                    .ok()
                    .and_then(|s| s.trim().parse::<u32>().ok());
                let within_reach = self.accessible(session, rpc_target).is_some()
                    || self
                        .world_runtime
                        .registry()
                        .get_by_object_id(rpc_target)
                        .filter(|o| o.is_active())
                        .is_some_and(|o| {
                            let dx = o.position[0] - player_pos[0];
                            let dy = o.position[1] - player_pos[1];
                            let dz = o.position[2] - player_pos[2];
                            (dx * dx + dy * dy + dz * dz) <= 16.0
                        });
                if within_reach {
                    let mut accepted = false;
                    if let Some(d) = dialed {
                        if let Some(lock) = self.field.codes.get_mut(&rpc_target) {
                            if lock.unlocked_combination == d {
                                lock.current_combination = d;
                                lock.is_locked = false;
                                accepted = true;
                            }
                        } else if let Some(nid) = self
                            .world_runtime
                            .registry()
                            .get_by_object_id(rpc_target)
                            .map(|o| o.net_id)
                            && let Some(st) = self.base_structures.get_mut(&nid)
                            && let Some(lock) = st.combo_lock.as_mut()
                            && lock.unlocked_combination == d
                        {
                            lock.current_combination = d;
                            lock.is_locked = false;
                            accepted = true;
                            let snapshot = st.clone();
                            self.broadcast_base_structure_sync(server, nid, &snapshot, Some(session));
                            self.save_structure(nid);
                        }
                    }
                    if let Ok(pkt) = ReplicationMessage::ScriptRPC(
                        ScriptRpcMsg::code_lock_response(rpc_target, accepted),
                    )
                    .encode_framed()
                    {
                        let _ = server.send_reliable_game_message(session, &pkt);
                    }
                }
            }
            110 => {
                // ERPC_CODE_LOCK_UI_ACTION -> Param1<int>
                let _ = reader.read_i32();
                let _ = (rpc_target, player_pos);
            }
            _ => {}
        }
    }

    fn handle_mod_script_rpc<
        I: DatagramIo,
        N: ControlNotifier,
        A: MissAdmissionPolicy + RetireCommittedAdmission,
        C: ProcessedServices,
    >(
        &mut self,
        server: &mut ServerInputRuntime<I, N, A, C>,
        session: SessionId,
        source: SocketAddr,
        rpc_type: i32,
        rpc_params: &[u8],
        journal: &Journal,
    ) {
        let Some(sess) = self.sessions.get(&session).cloned() else {
            return;
        };
        if rpc_type == CF_NETWORKED_VARS_RPC_ID {
            record(
                journal,
                Event {
                    stage: "mod_rpc_dispatched",
                    length: rpc_params.len(),
                    source: Some(source),
                    sha256: None,
                    classification: Some("cf_netvars_ignored_on_server"),
                    matched_header: None,
                },
            );
            return;
        }
        let caller_steam64 = sess.steam_id.to_string();
        let Some((mod_name, func_name, params)) = decode_mod_script_rpc(rpc_type, rpc_params)
        else {
            if rpc_type == VPP_FRAMEWORK_RPC_ID && !self.mod_rpc_router.is_super_admin(&caller_steam64)
            {
                self.mod_rpcs_denied += 1;
                record(
                    journal,
                    Event {
                        stage: "mod_rpc_denied_unauthorized",
                        length: rpc_params.len(),
                        source: Some(source),
                        sha256: None,
                        classification: Some("vpp_unparseable_non_admin"),
                        matched_header: None,
                    },
                );
            }
            return;
        };

        let decision = self
            .mod_rpc_router
            .dispatch(&caller_steam64, &mod_name, &func_name, &params);
        match decision {
            ModRpcDecision::AllowedCfScript {
                mod_name,
                func_name,
            } => {
                self.mod_rpcs_handled += 1;
                let vm_layers = mod_loader::dispatch_allowed_cf_rpc_to_vm(
                    &self.enforce_program,
                    &mut self.enforce_vm,
                    &mut self.enforce_ctx,
                    &mod_name,
                    &func_name,
                    &caller_steam64,
                    &params,
                );
                if vm_layers > 0 {
                    self.enforce_hooks_executed += vm_layers;
                }
                record(
                    journal,
                    Event {
                        stage: "mod_rpc_dispatched",
                        length: rpc_params.len(),
                        source: Some(source),
                        sha256: None,
                        classification: Some("cf_script_rpc"),
                        matched_header: Some(serde_json::json!({
                            "mod": mod_name,
                            "func": func_name,
                            "vm_layers": vm_layers,
                        })),
                    },
                );
            }
            ModRpcDecision::ExecutedVppAdmin(action) => {
                self.mod_rpcs_handled += 1;
                self.apply_vpp_admin_action(server, action.clone(), journal);
                record(
                    journal,
                    Event {
                        stage: "mod_rpc_dispatched",
                        length: rpc_params.len(),
                        source: Some(source),
                        sha256: None,
                        classification: Some("vpp_admin_rpc_executed"),
                        matched_header: Some(serde_json::json!({
                            "mod": mod_name,
                            "func": func_name,
                        })),
                    },
                );
            }
            ModRpcDecision::DeniedUnauthorized {
                mod_name,
                func_name,
                ..
            } => {
                self.mod_rpcs_denied += 1;
                record(
                    journal,
                    Event {
                        stage: "mod_rpc_denied_unauthorized",
                        length: rpc_params.len(),
                        source: Some(source),
                        sha256: None,
                        classification: Some("vpp_unauthorized"),
                        matched_header: Some(serde_json::json!({
                            "mod": mod_name,
                            "func": func_name,
                        })),
                    },
                );
            }
            ModRpcDecision::DeniedInvalidArgs { .. }
            | ModRpcDecision::DeniedUnknownRpc { .. } => {
                record(
                    journal,
                    Event {
                        stage: "mod_rpc_dispatched",
                        length: rpc_params.len(),
                        source: Some(source),
                        sha256: None,
                        classification: Some("mod_rpc_unregistered_ack"),
                        matched_header: Some(serde_json::json!({
                            "mod": mod_name,
                            "func": func_name,
                        })),
                    },
                );
            }
        }
    }

    pub(super) fn apply_vpp_admin_action<
        I: DatagramIo,
        N: ControlNotifier,
        A: MissAdmissionPolicy + RetireCommittedAdmission,
        C: ProcessedServices,
    >(
        &mut self,
        server: &mut ServerInputRuntime<I, N, A, C>,
        action: VppAction,
        _journal: &Journal,
    ) {
        let now_ms = self.elapsed_ms();
        match action {
            VppAction::HealPlayer { target_uid } => {
                if let Some(sim) = self.enforce_mission.player_sim_mut(&target_uid) {
                    sim.vitals.health = 100.0;
                    sim.vitals.blood = 5000.0;
                    sim.vitals.shock = 0.0;
                    sim.vitals.bleeding_sources = 0;
                    sim.is_unconscious = false;
                }
                if let Some(&target_sess) = self.uid_to_session.get(&target_uid) {
                    self.sync_session_vitals(server, target_sess);
                }
                self.db_dirty = true;
            }
            VppAction::TeleportTo {
                target_uid,
                position,
            } => {
                if !position.iter().all(|v| v.is_finite()) {
                    return;
                }
                self.sync_mission_player_pose(&target_uid, position, None);
                if let Some(&target_sess) = self.uid_to_session.get(&target_uid)
                    && let Some(sess) = self.sessions.get_mut(&target_sess)
                {
                    let dpnid_u32 = sess.dpnid.max(1) as u32;
                    let yaw = sess.spawn_yaw;
                    sess.spawn_pos = position;
                    sess.last_client_pos = None;
                    sess.collider_clamp_streak = 0;
                    let _ = self
                        .world_runtime
                        .update_player_state(dpnid_u32, position, yaw, 0, now_ms);
                    self.movement_validator
                        .register_player(u64::from(dpnid_u32), position);
                    self.von_relay.update_peer_position(dpnid_u32, position);
                    self.force_replication_refresh = true;
                }
                self.db_dirty = true;
            }
            VppAction::SpawnItem {
                target_uid,
                classname,
                quantity,
            } => {
                let pos = self
                    .enforce_mission
                    .player_sim(&target_uid)
                    .map(|s| [s.position.x, s.position.y, s.position.z])
                    .unwrap_or([0.0, 0.0, 0.0]);
                for _ in 0..quantity.min(16) {
                    let _ = self.world_runtime.spawn_world_object(
                        NetworkObjectSpec {
                            kind: EntityKind::Item,
                            shape: classname.clone(),
                            position: pos,
                            orientation: [1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0],
                            scale: 1.0,
                            parent_net_id: None,
                            local: false,
                            initial_flags: 0,
                        },
                        now_ms,
                    );
                }
                self.force_replication_refresh = true;
            }
            VppAction::SetTime {
                year,
                month,
                day,
                hour,
                minute,
            } => {
                let wd = WorldDate::new(year, month, day, hour, minute);
                if wd.is_valid() {
                    self.environment.set_date_time(GameDateTime::from(wd));
                    if let Some(snap) = self.environment.take_dirty_snapshot() {
                        let mut packets = build_environment_delta_packets(
                            &self.weather_config,
                            &snap,
                            &mut self.weather_pkt_scratch,
                        );
                        if let Ok(st_pkt) = build_server_time_msg(now_ms, false).encode() {
                            packets.push(st_pkt);
                        }
                        if !packets.is_empty() {
                            for sess in self.sessions.values() {
                                if sess.client_state >= 7 {
                                    let _ = server
                                        .send_reliable_game_messages_batch(sess.session, &packets);
                                }
                            }
                        }
                    }
                }
            }
            VppAction::GodMode {
                target_uid,
                enabled,
            } => {
                if enabled
                    && let Some(sim) = self.enforce_mission.player_sim_mut(&target_uid)
                {
                    sim.vitals.health = 100.0;
                    sim.vitals.blood = 5000.0;
                    sim.vitals.shock = 0.0;
                    sim.vitals.bleeding_sources = 0;
                    sim.is_unconscious = false;
                }
                if let Some(&target_sess) = self.uid_to_session.get(&target_uid) {
                    if let Some(sess) = self.sessions.get_mut(&target_sess) {
                        sess.god_mode = enabled;
                    }
                    self.sync_session_vitals(server, target_sess);
                }
            }
            VppAction::KickPlayer { target_uid, .. } => {
                if let Some(&target_sess) = self.uid_to_session.get(&target_uid) {
                    let _ = server.disconnect(target_sess);
                    self.on_session_disconnected(target_sess);
                }
            }
        }
    }

    pub(super) fn broadcast_system_chat<
        I: DatagramIo,
        N: ControlNotifier,
        A: MissAdmissionPolicy,
        C: ProcessedServices,
    >(
        &mut self,
        server: &mut ServerInputRuntime<I, N, A, C>,
        sender: &str,
        text: &str,
    ) {
        let msg = ChatMessage {
            channel: ChatChannel::Global as i32,
            quality: 1.0,
            sender: sender.to_owned(),
            text: text.to_owned(),
        };
        self.chat_encode_buf.clear();
        if msg.encode_into(&mut self.chat_encode_buf).is_ok() {
            for sess in self.sessions.values() {
                if sess.client_state >= 9 {
                    let _ = server.send_reliable_game_message(sess.session, &self.chat_encode_buf);
                }
            }
        }
    }

    fn send_on_connect_messages<
        I: DatagramIo,
        N: ControlNotifier,
        A: MissAdmissionPolicy,
        C: ProcessedServices,
    >(
        &mut self,
        server: &mut ServerInputRuntime<I, N, A, C>,
        session: SessionId,
        journal: &Journal,
    ) {
        if self
            .sessions
            .get(&session)
            .is_none_or(|s| s.on_connect_sent)
        {
            return;
        }
        if let Some(sess) = self.sessions.get_mut(&session) {
            sess.on_connect_sent = true;
        }
        self.scheduled_buf.clear();
        self.message_scheduler
            .on_player_connect(&self.server_name, &mut self.scheduled_buf);
        for idx in 0..self.scheduled_buf.len() {
            let text = self.scheduled_buf[idx].text.clone();
            if text.is_empty() {
                continue;
            }
            let msg = ChatMessage {
                channel: ChatChannel::Global as i32,
                quality: 1.0,
                sender: "Server".to_owned(),
                text: text.clone(),
            };
            self.chat_encode_buf.clear();
            if msg.encode_into(&mut self.chat_encode_buf).is_ok()
                && server
                    .send_reliable_game_message(session, &self.chat_encode_buf)
                    .is_ok()
            {
                self.scheduled_messages_sent += 1;
                record(
                    journal,
                    Event {
                        stage: "scheduled_on_connect_sent",
                        length: text.len(),
                        source: None,
                        sha256: None,
                        classification: Some("messages_xml_onconnect"),
                        matched_header: None,
                    },
                );
            }
        }
    }

    pub(super) fn enforce_bans_on_connected_peers<
        I: DatagramIo,
        N: ControlNotifier,
        A: MissAdmissionPolicy + RetireCommittedAdmission,
        C: ProcessedServices,
    >(
        &mut self,
        server: &mut ServerInputRuntime<I, N, A, C>,
        journal: &Journal,
    ) {
        self.kick_sessions_buf.clear();
        for (&session, sess) in &self.sessions {
            if self.is_identity_banned(sess.steam_id, &sess.uid) {
                self.kick_sessions_buf
                    .push((session, sess.uid.clone(), sess.name.clone()));
            }
        }
        let now_ms = self.elapsed_ms();
        for idx in 0..self.kick_sessions_buf.len() {
            let (session, uid, name) = self.kick_sessions_buf[idx].clone();
            self.bans_enforced += 1;
            self.admin_audit.record(
                now_ms,
                AdminActionKind::BanReject,
                "acl_reload",
                Some(uid.as_str()),
                None,
                format!("banned connected player '{name}' disconnected"),
            );
            record(
                journal,
                Event {
                    stage: "acl_connected_ban_enforced",
                    length: 0,
                    source: None,
                    sha256: None,
                    classification: Some("ban_txt_enforced"),
                    matched_header: None,
                },
            );
            let _ = server.disconnect(session);
            self.on_session_disconnected(session);
        }
    }

    #[allow(dead_code)]
    pub(super) fn trigger_session_data_ask<
        I: DatagramIo,
        N: ControlNotifier,
        A: MissAdmissionPolicy,
        C: ProcessedServices,
    >(
        &mut self,
        server: &mut ServerInputRuntime<I, N, A, C>,
        session: SessionId,
        index: i32,
        level: u32,
    ) -> bool {
        let now_ms = self.elapsed_ms();
        let Some(verifier) = self.pbo_verifiers.get_mut(&session) else {
            return false;
        };
        let Ok(step) = verifier.issue_data_signature_ask(index, level, now_ms) else {
            return false;
        };
        if let Some(s) = self.sessions.get_mut(&session) {
            s.phase_c_ask_sent = true;
        }
        for frame in &step.outbound_frames {
            let _ = server.send_reliable_game_message(session, frame);
        }
        true
    }

    pub(super) fn trigger_session_file_ask<
        I: DatagramIo,
        N: ControlNotifier,
        A: MissAdmissionPolicy,
        C: ProcessedServices,
    >(
        &mut self,
        server: &mut ServerInputRuntime<I, N, A, C>,
        session: SessionId,
        file: &str,
        level: u32,
    ) -> bool {
        let now_ms = self.elapsed_ms();
        let Some(verifier) = self.pbo_verifiers.get_mut(&session) else {
            return false;
        };
        let Ok(step) = verifier.issue_file_signature_ask(file, level, now_ms) else {
            return false;
        };
        if let Some(s) = self.sessions.get_mut(&session) {
            s.phase_c_ask_sent = true;
        }
        for frame in &step.outbound_frames {
            let _ = server.send_reliable_game_message(session, frame);
        }
        true
    }

    pub(super) fn handle_rcon_command<
        I: DatagramIo,
        N: ControlNotifier,
        A: MissAdmissionPolicy + RetireCommittedAdmission,
        C: ProcessedServices,
    >(
        &mut self,
        server: &mut ServerInputRuntime<I, N, A, C>,
        admin: SocketAddr,
        cmd: BeRconCommand,
        journal: &Journal,
    ) -> Option<String> {
        self.rcon_commands_handled += 1;
        let actor = admin.to_string();
        let now_ms = self.elapsed_ms();
        match cmd {
            BeRconCommand::Commands => Some(
                "Commands: players admins version say kick ban addBan banIP bans removeBan reloadbans loadBans missions maxping #lock #unlock #restart #shutdown"
                    .to_owned(),
            ),
            BeRconCommand::Admins => Some(format!(
                "Connected RCon admins:\n[#] [IP Address]:[Port]\n-----------------------------\n0 {actor}"
            )),
            BeRconCommand::Version => Some(format!("DayZ Server {}", self.target_build)),
            BeRconCommand::Players => {
                let mut sorted: Vec<&ActivePlayerSession> = self.sessions.values().collect();
                sorted.sort_by_key(|s| s.dpnid);
                let rows: Vec<BeRconPlayerRow<'_>> = sorted
                    .iter()
                    .map(|s| BeRconPlayerRow {
                        id: s.dpnid.max(0) as u32,
                        addr: s.source_addr.unwrap_or_else(|| SocketAddr::new(Ipv4Addr::LOCALHOST.into(), 2302)),
                        ping_ms: s.ping_ms.min(i32::MAX as u32) as i32,
                        guid: &s.uid,
                        guid_verified: true,
                        name: &s.name,
                        in_lobby: s.client_state < 9,
                    })
                    .collect();
                Some(format_players_response(&rows))
            }
            BeRconCommand::Say { target, message } => {
                if target < 0 {
                    self.broadcast_system_chat(server, "RCon", &message);
                } else if let Some(&sess) = self.dpnid_to_session.get(&(target as u32)) {
                    let msg = ChatMessage {
                        channel: ChatChannel::Global as i32,
                        quality: 1.0,
                        sender: "RCon".to_owned(),
                        text: message.clone(),
                    };
                    self.chat_encode_buf.clear();
                    if msg.encode_into(&mut self.chat_encode_buf).is_ok() {
                        let _ = server.send_reliable_game_message(sess, &self.chat_encode_buf);
                    }
                }
                let target_str = target.to_string();
                self.admin_audit.record(
                    now_ms,
                    AdminActionKind::Broadcast,
                    &actor,
                    Some(target_str.as_str()),
                    None,
                    message,
                );
                Some(String::new())
            }
            BeRconCommand::Kick { player_id, reason } => {
                let msg = format_kick_reason(&reason);
                if let Some(&sess) = self.dpnid_to_session.get(&player_id) {
                    let pid_str = player_id.to_string();
                    self.admin_audit.record(
                        now_ms,
                        AdminActionKind::Kick,
                        &actor,
                        Some(pid_str.as_str()),
                        None,
                        &msg,
                    );
                    record(
                        journal,
                        Event {
                            stage: "rcon_kick",
                            length: 0,
                            source: None,
                            sha256: None,
                            classification: Some("admin_kick"),
                            matched_header: Some(serde_json::json!({ "dpnid": player_id })),
                        },
                    );
                    let _ = server.disconnect(sess);
                    self.on_session_disconnected(sess);
                    Some(msg)
                } else {
                    Some(format!("Player #{player_id} not found"))
                }
            }
            BeRconCommand::Ban {
                player_id,
                minutes,
                reason,
            }
            | BeRconCommand::BanIp {
                player_id,
                minutes,
                reason,
            } => {
                let msg = format_ban_reason(&reason);
                if let Some(&sess) = self.dpnid_to_session.get(&player_id)
                    && let Some(active) = self.sessions.get(&sess).cloned()
                {
                    let steam_str = active.steam_id.to_string();
                    if normalize_player_id(&steam_str).is_some() {
                        let _ = self.access_control.add_ban_and_persist(&steam_str);
                    } else if normalize_player_id(&active.uid).is_some() {
                        let _ = self.access_control.add_ban_and_persist(&active.uid);
                    }
                    self.bans_enforced += 1;
                    self.admin_audit.record(
                        now_ms,
                        AdminActionKind::Ban,
                        &actor,
                        Some(active.uid.as_str()),
                        Some(minutes),
                        &msg,
                    );
                    let _ = server.disconnect(sess);
                    self.on_session_disconnected(sess);
                    Some(msg)
                } else {
                    Some(format!("Player #{player_id} not found"))
                }
            }
            BeRconCommand::AddBan {
                uid,
                minutes,
                reason,
            } => {
                let msg = format_ban_reason(&reason);
                match self.access_control.add_ban_and_persist(&uid) {
                    Ok(_) => {
                        self.admin_audit.record(
                            now_ms,
                            AdminActionKind::AddBan,
                            &actor,
                            Some(uid.as_str()),
                            Some(minutes),
                            &msg,
                        );
                        self.enforce_bans_on_connected_peers(server, journal);
                        Some(msg)
                    }
                    Err(e) => Some(format!("Failed to add ban: {e}")),
                }
            }
            BeRconCommand::Bans => {
                let rows: Vec<BeRconBanRow<'_>> = self
                    .access_control
                    .banned_entries()
                    .iter()
                    .map(|id| BeRconBanRow {
                        target: id.as_str(),
                        minutes_left: None,
                        reason: "",
                    })
                    .collect();
                Some(format_bans_response(&rows, &[]))
            }
            BeRconCommand::RemoveBan { index } => {
                match self.access_control.remove_ban_by_index_and_persist(index) {
                    Ok(Some(removed)) => {
                        self.admin_audit.record(
                            now_ms,
                            AdminActionKind::RemoveBan,
                            &actor,
                            Some(removed.as_str()),
                            None,
                            "ban removed",
                        );
                        Some(format!("Removed ban #{index} ({removed})"))
                    }
                    Ok(None) => Some(format!("Ban #{index} not found")),
                    Err(e) => Some(format!("Failed to remove ban: {e}")),
                }
            }
            BeRconCommand::ReloadBans => {
                let _ = self.access_control.reload_if_changed();
                self.enforce_bans_on_connected_peers(server, journal);
                let detail = format!("{} bans loaded", self.access_control.ban_count());
                self.admin_audit.record(
                    now_ms,
                    AdminActionKind::ReloadBans,
                    &actor,
                    Some("ban.txt"),
                    None,
                    detail,
                );
                Some(format!(
                    "Reloaded {} ban entries",
                    self.access_control.ban_count()
                ))
            }
            BeRconCommand::Missions => Some(format_missions_response(&[self.mission_name.as_str()])),
            BeRconCommand::Lock => {
                self.server_locked = true;
                Some("Server locked".to_owned())
            }
            BeRconCommand::Unlock => {
                self.server_locked = false;
                Some("Server unlocked".to_owned())
            }
            BeRconCommand::Shutdown => {
                self.shutdown_requested_reason = Some("rcon_shutdown".to_owned());
                let mission_target = self.mission_name.clone();
                self.admin_audit.record(
                    now_ms,
                    AdminActionKind::Shutdown,
                    &actor,
                    Some(mission_target.as_str()),
                    None,
                    "RCON shutdown requested",
                );
                Some("Shutting down server...".to_owned())
            }
            BeRconCommand::Restart => {
                self.shutdown_requested_reason = Some("rcon_restart".to_owned());
                let mission_target = self.mission_name.clone();
                self.admin_audit.record(
                    now_ms,
                    AdminActionKind::Shutdown,
                    &actor,
                    Some(mission_target.as_str()),
                    None,
                    "RCON restart requested",
                );
                Some("Restarting server...".to_owned())
            }
            BeRconCommand::MaxPing(limit) => {
                self.max_ping_ms = limit;
                Some(format!("MaxPing set to {limit}"))
            }
            BeRconCommand::Unknown(raw) => Some(format!("Unknown command: {raw}")),
        }
    }
}

fn is_smoke_item(lower: &str) -> bool {
    lower.starts_with("m18smokegrenade") || lower.starts_with("rdg2smokegrenade")
}

fn creature_drop_classname(kind: CreatureKind) -> &'static str {
    match kind {
        CreatureKind::Infected => "TacticalBaconCan",
        CreatureKind::Hen => "ChickenBreastMeat",
        CreatureKind::Hare => "HareLegMeat",
        CreatureKind::Fox => "FoxSteakMeat",
        CreatureKind::Wolf => "WolfSteakMeat",
        CreatureKind::Bear => "BearSteakMeat",
        CreatureKind::Deer | CreatureKind::RoeDeer => "DeerSteakMeat",
        CreatureKind::Reindeer => "ReindeerSteakMeat",
        CreatureKind::Boar => "BoarSteakMeat",
        CreatureKind::Pig => "PigSteakMeat",
        CreatureKind::Cow => "CowSteakMeat",
        CreatureKind::Goat => "GoatSteakMeat",
        CreatureKind::Sheep => "SheepSteakMeat",
    }
}

fn count_coalesced_batch_packets(packets: &[Vec<u8>]) -> u64 {
    packets
        .iter()
        .filter(|pkt| decode_uleb128(pkt, &mut 0) == Ok(3))
        .count() as u64
}

fn record_verdict_event(
    journal: &Journal,
    source: Option<SocketAddr>,
    classification: &'static str,
    count: usize,
    verdict: &ContentVerdict,
    sig_ver_required: u32,
) {
    record(
        journal,
        Event {
            stage: "content_verdict_evaluated",
            length: count,
            source,
            sha256: None,
            classification: Some(classification),
            matched_header: Some(serde_json::json!({
                "approved": matches!(verdict, ContentVerdict::Approved),
                "sig_ver_required": sig_ver_required,
            })),
        },
    );
}

enum DeferredOutcomeAction {
    None,
    Game { session: SessionId },
    SegmentedData { session: SessionId },
    Disconnect { session: SessionId },
    AuthBeginFailed { session: SessionId, steam_id: u64, code: i32 },
}

#[allow(clippy::too_many_arguments)]
fn apply_deferred_poll_action<N: ControlNotifier, C: ProcessedServices<Error = &'static str>>(
    server: &mut ServerRuntime<Io, N, LocalTransportAdmission, C>,
    stage4: &mut Stage4Coordinator,
    journal: &Journal,
    source: SocketAddr,
    refresh_session: Option<SessionId>,
    poll_now: Instant,
    action: DeferredOutcomeAction,
    msg_buf: &[u8],
    disconnects: &mut usize,
) {
    if let Some(session) = refresh_session {
        let _ = server
            .admission_policy_mut()
            .refresh_lease(session, poll_now);
    }
    match action {
        DeferredOutcomeAction::None => {}
        DeferredOutcomeAction::Game { session } => {
            stage4.handle_game_message(server.input_mut(), session, source, msg_buf, journal);
        }
        DeferredOutcomeAction::SegmentedData { session } => {
            let frames = server.input_mut().drain_raw_segmented_frames(session);
            for raw in frames {
                stage4.handle_raw_segmented_frame(server.input_mut(), session, source, &raw, journal);
            }
        }
        DeferredOutcomeAction::Disconnect { session } => {
            stage4.on_session_disconnected(session);
            let _ = server.disconnect(session);
            *disconnects += 1;
        }
        DeferredOutcomeAction::AuthBeginFailed { session, steam_id, code } => {
            apply_steam_validation_and_advance_with_owner(
                steam_id,
                steam_id,
                code.max(1),
                server.input_mut(),
                stage4,
                journal,
            );
            if server.input_mut().session_peer(session).is_some() {
                stage4.on_session_disconnected(session);
                let _ = server.disconnect(session);
            }
            *disconnects += 1;
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn drain_game_datagrams<N: ControlNotifier, C: ProcessedServices<Error = &'static str>>(
    server: &mut ServerRuntime<Io, N, LocalTransportAdmission, C>,
    stage4: &mut Stage4Coordinator,
    steam_auth: &mut Option<SteamGameServerAuth>,
    crypto: &mut WindowsHandshakeCrypto<'_>,
    journal: &Journal,
    first_input: DriverResult<N, Io, C>,
    max_extra_datagrams: usize,
    record_transport_events: bool,
) -> Result<(usize, usize), Box<dyn std::error::Error>> {
    let mut packets_drained = 0usize;
    let mut disconnects = 0usize;
    let mut msg_buf = core::mem::take(&mut stage4.datagram_msg_buf);
    msg_buf.clear();
    let mut poll_now: Option<Instant> = None;

    let res = (|| -> Result<(usize, usize), Box<dyn std::error::Error>> {
        // Process step's first datagram, then zero-copy borrow-drain remaining ready UDP packets.
        let first_received = match first_input {
            Ok(poll) => {
                let (receipt, result) = poll.into_parts();
                let is_received = matches!(receipt, DatagramPoll::Received { .. });
                if let Some(res) = result {
                    match res {
                        Ok(outcome) => {
                            let verified_session = if outcome.input.receive.local.path
                                == dayz_transport::local_receive::LocalReceivePath::KnownTransformed
                                && outcome.input.receive.transform_status == Some(0)
                            {
                                outcome.input.receive.selected.map(|(_, s)| s)
                            } else {
                                None
                            };
                            let refresh = !matches!(
                                outcome.disposition,
                                OutputDisposition::MatchedControl {
                                    disposition: MatchedControlDisposition::DuplicateOrBelowFloorDropped
                                        | MatchedControlDisposition::BypassControlDropped,
                                    ..
                                } | OutputDisposition::ClientDisconnect { .. }
                                    | OutputDisposition::NoData
                            );
                            let refresh_session = if refresh { verified_session } else { None };
                            if let DatagramPoll::Received { source, .. } = receipt {
                                let now = *poll_now.get_or_insert_with(Instant::now);
                                packets_drained += 1;
                                let action = match outcome.disposition {
                                    OutputDisposition::MatchedControl {
                                        header,
                                        disposition,
                                        reply,
                                    } => {
                                        if record_transport_events {
                                            record(
                                                journal,
                                                matched_control_event(
                                                    source,
                                                    header,
                                                    disposition,
                                                    reply,
                                                ),
                                            );
                                        }
                                        DeferredOutcomeAction::None
                                    }
                                    OutputDisposition::ClientDisconnect {
                                        session,
                                        close_flag,
                                        ..
                                    } => {
                                        if record_transport_events {
                                            record(journal, client_disconnect_event(source, close_flag));
                                        }
                                        DeferredOutcomeAction::Disconnect { session }
                                    }
                                    OutputDisposition::SegmentedData { session, summary } => {
                                        if record_transport_events {
                                            record(journal, segmented_data_event(source, summary));
                                        }
                                        DeferredOutcomeAction::SegmentedData { session }
                                    }
                                    OutputDisposition::GameMessage {
                                        session, payload, ..
                                    } => {
                                        msg_buf.clear();
                                        msg_buf.extend_from_slice(&payload);
                                        DeferredOutcomeAction::Game { session }
                                    }
                                    OutputDisposition::AuthTicketFragment {
                                        len,
                                        mask,
                                        complete,
                                        ..
                                    } => {
                                        if record_transport_events {
                                            record(
                                                journal,
                                                Event {
                                                    stage: "auth_ticket_fragment",
                                                    length: len as usize,
                                                    source: Some(source),
                                                    sha256: None,
                                                    classification: Some(if complete {
                                                        "already_complete"
                                                    } else {
                                                        "fragment_buffered"
                                                    }),
                                                    matched_header: Some(serde_json::json!({
                                                        "mask": format!("{mask:#010x}"),
                                                        "complete": complete,
                                                    })),
                                                },
                                            );
                                        }
                                        DeferredOutcomeAction::None
                                    }
                                    OutputDisposition::AuthTicketComplete {
                                        session,
                                        request,
                                        aux_len,
                                        ticket,
                                    } => {
                                        let ticket_len = ticket.len();
                                        let begin_result = steam_auth.as_mut().map(|gs| {
                                            gs.begin_auth_session(
                                                ticket.as_slice(),
                                                request.expected_steam_id,
                                            )
                                        });
                                        drop(ticket);
                                        if record_transport_events {
                                            let (classification, begin_code) = match begin_result {
                                                Some(Ok(())) => ("begin_auth_session_ok", Some(0)),
                                                Some(Err(code)) => {
                                                    ("begin_auth_session_err", Some(code))
                                                }
                                                None => ("steam_auth_unavailable", None),
                                            };
                                            record(
                                                journal,
                                                Event {
                                                    stage: "auth_ticket_complete",
                                                    length: ticket_len,
                                                    source: Some(source),
                                                    sha256: None,
                                                    classification: Some(classification),
                                                    matched_header: Some(serde_json::json!({
                                                        "aux_len": aux_len,
                                                        "ticket_len": ticket_len,
                                                        "request_id": request.request_id.get(),
                                                        "begin_code": begin_code,
                                                    })),
                                                },
                                            );
                                        }
                                        if let Some(Err(code)) = begin_result {
                                            DeferredOutcomeAction::AuthBeginFailed {
                                                session,
                                                steam_id: request.expected_steam_id,
                                                code,
                                            }
                                        } else {
                                            DeferredOutcomeAction::None
                                        }
                                    }
                                    _ => DeferredOutcomeAction::None,
                                };
                                apply_deferred_poll_action(
                                    server,
                                    stage4,
                                    journal,
                                    source,
                                    refresh_session,
                                    now,
                                    action,
                                    &msg_buf,
                                    &mut disconnects,
                                );
                            } else if let Some(session) = refresh_session {
                                let now = *poll_now.get_or_insert_with(Instant::now);
                                let _ = server
                                    .admission_policy_mut()
                                    .refresh_lease(session, now);
                            }
                        }
                        Err(error) => record(journal, manager_failure_event(&error)),
                    }
                }
                is_received
            }
            Err(DriverReceiveError::Receive(error)) => return Err(error.into()),
            Err(_) => return Err("input extent or custody refusal".into()),
        };

        if !first_received {
            return Ok((packets_drained, disconnects));
        }

        let drain_now = *poll_now.get_or_insert_with(Instant::now);
        for _ in 0..max_extra_datagrams {
            if record_transport_events && journal.borrow().len() >= EVENT_LIMIT {
                break;
            }
            let mut received_source = None;
            let mut refresh_session = None;
            let mut action = DeferredOutcomeAction::None;
            let received = {
                let current: DriverResultRef<'_, N, Io, C> = server
                    .input_mut()
                    .poll_borrowed(crypto)
                    .map_err(|_| "input stopped")?;
                match current {
                    Ok(poll) => {
                        let (receipt, result) = poll.into_parts();
                        let is_received = matches!(receipt, DatagramPoll::Received { .. });
                        if let Some(res) = result {
                            match res {
                                Ok(outcome) => {
                                    let verified_session = if outcome.input.receive.local.path
                                        == dayz_transport::local_receive::LocalReceivePath::KnownTransformed
                                        && outcome.input.receive.transform_status == Some(0)
                                    {
                                        outcome.input.receive.selected.map(|(_, s)| s)
                                    } else {
                                        None
                                    };
                                    let refresh = !matches!(
                                        outcome.disposition,
                                        OutputDispositionRef::MatchedControl {
                                            disposition: MatchedControlDisposition::DuplicateOrBelowFloorDropped
                                                | MatchedControlDisposition::BypassControlDropped,
                                            ..
                                        } | OutputDispositionRef::ClientDisconnect { .. }
                                            | OutputDispositionRef::NoData
                                    );
                                    if refresh {
                                        refresh_session = verified_session;
                                    }
                                    if let DatagramPoll::Received { source, .. } = receipt {
                                        received_source = Some(source);
                                        packets_drained += 1;
                                        action = match outcome.disposition {
                                            OutputDispositionRef::MatchedControl {
                                                header,
                                                disposition,
                                                reply,
                                            } => {
                                                if record_transport_events {
                                                    record(
                                                        journal,
                                                        matched_control_event(
                                                            source,
                                                            header,
                                                            disposition,
                                                            reply,
                                                        ),
                                                    );
                                                }
                                                DeferredOutcomeAction::None
                                            }
                                            OutputDispositionRef::ClientDisconnect {
                                                session,
                                                close_flag,
                                                ..
                                            } => {
                                                if record_transport_events {
                                                    record(
                                                        journal,
                                                        client_disconnect_event(source, close_flag),
                                                    );
                                                }
                                                DeferredOutcomeAction::Disconnect { session }
                                            }
                                            OutputDispositionRef::SegmentedData { session, summary } => {
                                                if record_transport_events {
                                                    record(
                                                        journal,
                                                        segmented_data_event(source, summary),
                                                    );
                                                }
                                                DeferredOutcomeAction::SegmentedData { session }
                                            }
                                            OutputDispositionRef::GameMessage {
                                                session, payload, ..
                                            } => {
                                                msg_buf.clear();
                                                msg_buf.extend_from_slice(&payload);
                                                DeferredOutcomeAction::Game { session }
                                            }
                                            OutputDispositionRef::AuthTicketFragment {
                                                len,
                                                mask,
                                                complete,
                                                ..
                                            } => {
                                                if record_transport_events {
                                                    record(
                                                        journal,
                                                        Event {
                                                            stage: "auth_ticket_fragment",
                                                            length: len as usize,
                                                            source: Some(source),
                                                            sha256: None,
                                                            classification: Some(if complete {
                                                                "already_complete"
                                                            } else {
                                                                "fragment_buffered"
                                                            }),
                                                            matched_header: Some(serde_json::json!({
                                                                "mask": format!("{mask:#010x}"),
                                                                "complete": complete,
                                                            })),
                                                        },
                                                    );
                                                }
                                                DeferredOutcomeAction::None
                                            }
                                            OutputDispositionRef::AuthTicketComplete {
                                                session,
                                                request,
                                                aux_len,
                                                ticket,
                                            } => {
                                                let ticket_len = ticket.len();
                                                let begin_result = steam_auth.as_mut().map(|gs| {
                                                    gs.begin_auth_session(
                                                        ticket.as_slice(),
                                                        request.expected_steam_id,
                                                    )
                                                });
                                                drop(ticket);
                                                if record_transport_events {
                                                    let (classification, begin_code) =
                                                        match begin_result {
                                                            Some(Ok(())) => {
                                                                ("begin_auth_session_ok", Some(0))
                                                            }
                                                            Some(Err(code)) => {
                                                                ("begin_auth_session_err", Some(code))
                                                            }
                                                            None => ("steam_auth_unavailable", None),
                                                        };
                                                    record(
                                                        journal,
                                                        Event {
                                                            stage: "auth_ticket_complete",
                                                            length: ticket_len,
                                                            source: Some(source),
                                                            sha256: None,
                                                            classification: Some(classification),
                                                            matched_header: Some(serde_json::json!({
                                                                "aux_len": aux_len,
                                                                "ticket_len": ticket_len,
                                                                "request_id": request.request_id.get(),
                                                                "begin_code": begin_code,
                                                            })),
                                                        },
                                                    );
                                                }
                                                if let Some(Err(code)) = begin_result {
                                                    DeferredOutcomeAction::AuthBeginFailed {
                                                        session,
                                                        steam_id: request.expected_steam_id,
                                                        code,
                                                    }
                                                } else {
                                                    DeferredOutcomeAction::None
                                                }
                                            }
                                            _ => DeferredOutcomeAction::None,
                                        };
                                    }
                                }
                                Err(error) => record(journal, manager_failure_event(&error)),
                            }
                        }
                        is_received
                    }
                    Err(DriverReceiveError::Receive(error)) => return Err(error.into()),
                    Err(_) => return Err("input extent or custody refusal".into()),
                }
            };
            if let Some(source) = received_source {
                apply_deferred_poll_action(
                    server,
                    stage4,
                    journal,
                    source,
                    refresh_session,
                    drain_now,
                    action,
                    &msg_buf,
                    &mut disconnects,
                );
            } else if let Some(session) = refresh_session {
                let _ = server
                    .admission_policy_mut()
                    .refresh_lease(session, drain_now);
            }
            if !received {
                break;
            }
        }
        Ok((packets_drained, disconnects))
    })();

    msg_buf.clear();
    stage4.datagram_msg_buf = msg_buf;
    res
}

fn read_qstream_tagged_params(rd: &mut QStreamReader<'_>) -> Vec<ModParamValue> {
    let mut out = Vec::new();
    let Ok(count) = rd.read_u32() else {
        return out;
    };
    for _ in 0..count.min(32) {
        let Ok(tag) = rd.read_i32() else {
            break;
        };
        match tag {
            0 => {
                let Ok(v) = rd.read_bool() else { break };
                out.push(ModParamValue::Bool(v));
            }
            1 => {
                let Ok(lo) = rd.read_i32() else { break };
                let Ok(hi) = rd.read_i32() else { break };
                let val = ((i64::from(hi)) << 32) | i64::from(lo as u32);
                out.push(ModParamValue::Int(val));
            }
            2 => {
                let Ok(v) = rd.read_f32() else { break };
                out.push(ModParamValue::Float(f64::from(v)));
            }
            3 => {
                let Ok(s) = rd.read_string() else { break };
                out.push(ModParamValue::Str(s));
            }
            4 => {
                let Ok(v) = rd.read_vec3() else { break };
                out.push(ModParamValue::Vec3(v));
            }
            _ => break,
        }
    }
    out
}

fn write_qstream_tagged_params(w: &mut QStreamWriter, params: &[ModParamValue]) {
    w.write_u32(params.len() as u32);
    for p in params {
        match p {
            ModParamValue::Bool(b) => {
                w.write_i32(0);
                w.write_bool(*b);
            }
            ModParamValue::Int(i) => {
                w.write_i32(1);
                w.write_i32(*i as i32);
                w.write_i32((*i >> 32) as i32);
            }
            ModParamValue::Float(f) => {
                w.write_i32(2);
                w.write_f32(*f as f32);
            }
            ModParamValue::Str(s) => {
                w.write_i32(3);
                w.write_string(s);
            }
            ModParamValue::Vec3(v) => {
                w.write_i32(4);
                w.write_vec3(*v);
            }
        }
    }
}

#[cfg_attr(not(test), allow(dead_code))]
pub(super) fn encode_cf_script_rpc(
    mod_name: &str,
    func_name: &str,
    params: &[ModParamValue],
) -> Vec<u8> {
    let mut w = QStreamWriter::with_capacity(64);
    w.write_string(mod_name);
    w.write_string(func_name);
    write_qstream_tagged_params(&mut w, params);
    w.into_bytes()
}

#[cfg_attr(not(test), allow(dead_code))]
pub(super) fn encode_vpp_script_rpc(
    pw: &str,
    mod_name: &str,
    func_name: &str,
    params: &[ModParamValue],
) -> Vec<u8> {
    let mut w = QStreamWriter::with_capacity(64);
    w.write_string(pw);
    w.write_string(mod_name);
    w.write_string(func_name);
    write_qstream_tagged_params(&mut w, params);
    w.into_bytes()
}

fn decode_mod_script_rpc(
    rpc_type: i32,
    rpc_params: &[u8],
) -> Option<(String, String, Vec<ModParamValue>)> {
    let mut rd = QStreamReader::new(rpc_params);
    match rpc_type {
        CF_FRAMEWORK_RPC_ID => {
            if let (Ok(m), Ok(f)) = (rd.read_string(), rd.read_string())
                && !m.trim().is_empty()
                && !f.trim().is_empty()
            {
                let params = if !rd.is_empty() {
                    read_qstream_tagged_params(&mut rd)
                } else {
                    Vec::new()
                };
                return Some((m, f, params));
            }
            // Fallback for retail C++ NUL-terminated QOStrStream Param2<string, string>.
            let mut parts = rpc_params
                .split(|&b| b == 0)
                .filter_map(|s| std::str::from_utf8(s).ok().map(str::trim).filter(|t| !t.is_empty()));
            let m = parts.next()?.to_owned();
            let f = parts.next()?.to_owned();
            Some((m, f, Vec::new()))
        }
        VPP_FRAMEWORK_RPC_ID => {
            if let (Ok(_pw), Ok(m), Ok(f)) = (rd.read_string(), rd.read_string(), rd.read_string())
                && !m.trim().is_empty()
                && !f.trim().is_empty()
            {
                let params = if !rd.is_empty() {
                    read_qstream_tagged_params(&mut rd)
                } else {
                    Vec::new()
                };
                return Some((m, f, params));
            }
            // Fallback for retail C++ NUL-terminated QOStrStream Param3<string, string, string>.
            let mut parts = rpc_params
                .split(|&b| b == 0)
                .filter_map(|s| std::str::from_utf8(s).ok().map(str::trim).filter(|t| !t.is_empty()));
            let first = parts.next()?.to_owned();
            let second = parts.next()?.to_owned();
            if let Some(third) = parts.next() {
                Some((second, third.to_owned(), Vec::new()))
            } else {
                Some((first, second, Vec::new()))
            }
        }
        _ => None,
    }
}

fn format_hex_prefix(bytes: &[u8], limit: usize) -> String {
    use std::fmt::Write;
    let mut out = String::new();
    for b in bytes.iter().take(limit) {
        let _ = write!(out, "{b:02x}");
    }
    out
}

/// Maps `AiBrainState` to retail `(ZombieBase::m_MindState, infected.agr::IdleState)`.
#[inline]
const fn infected_mind_and_idle_state(brain: AiBrainState) -> (i32, i32) {
    match brain {
        AiBrainState::Idle | AiBrainState::Wander => (ZOMBIE_MIND_STATE_CALM, 0),
        AiBrainState::Alert => (ZOMBIE_MIND_STATE_DISTURBED, 1),
        AiBrainState::Chase | AiBrainState::Flee => (ZOMBIE_MIND_STATE_CHASE, 2),
        AiBrainState::Attack => (ZOMBIE_MIND_STATE_FIGHT, 2),
        AiBrainState::Dead => (ZOMBIE_MIND_STATE_DEAD, 0),
    }
}

/// Converts a world-space yaw in radians to DayZ `m_OrientationSynced` integer degrees (`0..=359`).
#[inline]
fn yaw_to_deg_0_359(yaw: f32) -> i32 {
    if !yaw.is_finite() {
        return 0;
    }
    yaw.to_degrees().round().rem_euclid(360.0).min(359.0) as i32
}

/// Computes signed relative hit angle (`-180..=180` deg, `0` = facing attacker) in target's horizontal frame.
#[inline]
fn relative_hit_dir_deg(attacker_pos: [f32; 3], target_pos: [f32; 3], target_yaw: f32) -> f32 {
    let dx = attacker_pos[0] - target_pos[0];
    let dz = attacker_pos[2] - target_pos[2];
    if !dx.is_finite() || !dz.is_finite() || (dx * dx + dz * dz) < 1e-6 {
        return 0.0;
    }
    let world_angle = dx.atan2(dz);
    let mut rel = (world_angle - target_yaw).to_degrees() % 360.0;
    if rel > 180.0 {
        rel -= 360.0;
    } else if rel < -180.0 {
        rel += 360.0;
    }
    rel
}

/// Maps `HitZone` into retail `Combat.agf` `CMD_HIT_LIGHT` / `CMD_HIT_HEAVY` `int_param`
/// (`0` = Head, `1` = Torso/Arms, `2` = Legs).
#[inline]
fn infected_hit_zone_param(hit_zone: HitZone) -> i32 {
    match hit_zone {
        HitZone::Head => 0,
        HitZone::LeftLeg | HitZone::RightLeg => 2,
        _ => 1,
    }
}

#[inline]
fn contains_ascii_ignore_case(haystack: &str, needle: &[u8]) -> bool {
    if needle.is_empty() || haystack.len() < needle.len() {
        return false;
    }
    haystack
        .as_bytes()
        .windows(needle.len())
        .any(|w| w.eq_ignore_ascii_case(needle))
}

#[inline]
fn melee_ammo_type(weapon_classname: Option<&str>, attack_kind: MeleeAttackKind) -> &'static str {
    let heavy = matches!(
        attack_kind,
        MeleeAttackKind::Heavy | MeleeAttackKind::Finisher
    );
    let Some(name) = weapon_classname.filter(|s| !s.is_empty()) else {
        return if heavy { "MeleeFist_Heavy" } else { "MeleeFist" };
    };
    if contains_ascii_ignore_case(name, b"sword")
        || contains_ascii_ignore_case(name, b"akinaka")
        || contains_ascii_ignore_case(name, b"scimitar")
    {
        if heavy { "MeleeSword_Heavy" } else { "MeleeSword" }
    } else if contains_ascii_ignore_case(name, b"machete") {
        if heavy { "MeleeMachete_Heavy" } else { "MeleeMachete" }
    } else if contains_ascii_ignore_case(name, b"hatchet") {
        if heavy { "MeleeHatchet_Heavy" } else { "MeleeHatchet" }
    } else if contains_ascii_ignore_case(name, b"pickaxe") {
        if heavy { "MeleePickaxe_Heavy" } else { "MeleePickaxe" }
    } else if contains_ascii_ignore_case(name, b"farminghoe") {
        "MeleeFarmingHoe"
    } else if contains_ascii_ignore_case(name, b"barbedbaseballbat")
        || contains_ascii_ignore_case(name, b"nailedbaseballbat")
    {
        if heavy { "MeleeBatNails_Heavy" } else { "MeleeBatNails" }
    } else if contains_ascii_ignore_case(name, b"knife")
        || contains_ascii_ignore_case(name, b"bayonet")
        || contains_ascii_ignore_case(name, b"kukri")
        || contains_ascii_ignore_case(name, b"sickle")
        || contains_ascii_ignore_case(name, b"cleaver")
        || contains_ascii_ignore_case(name, b"jambiya")
        || contains_ascii_ignore_case(name, b"fange")
        || contains_ascii_ignore_case(name, b"doner")
        || contains_ascii_ignore_case(name, b"screwdriver")
        || contains_ascii_ignore_case(name, b"hayhook")
        || contains_ascii_ignore_case(name, b"pitchfork")
        || contains_ascii_ignore_case(name, b"spear")
        || contains_ascii_ignore_case(name, b"handsaw")
        || contains_ascii_ignore_case(name, b"hacksaw")
        || contains_ascii_ignore_case(name, b"canopener")
    {
        if heavy { "MeleeKnife_Heavy" } else { "MeleeKnife" }
    } else if contains_ascii_ignore_case(name, b"axe") {
        if heavy { "MeleeAxe_Heavy" } else { "MeleeAxe" }
    } else if contains_ascii_ignore_case(name, b"shovel")
        || contains_ascii_ignore_case(name, b"sledge")
        || contains_ascii_ignore_case(name, b"crowbar")
        || contains_ascii_ignore_case(name, b"pipe")
        || contains_ascii_ignore_case(name, b"bat")
        || contains_ascii_ignore_case(name, b"club")
        || contains_ascii_ignore_case(name, b"hammer")
    {
        if heavy { "MeleeBlunt_Heavy" } else { "MeleeBlunt" }
    } else if heavy {
        "MeleeFist_Heavy"
    } else {
        "MeleeFist"
    }
}

