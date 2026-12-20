#[cfg(test)]
use dayz_world::replication_wire::UpdateNetworkInputActionsMsg;
use dayz_config::{
    beta_config::DedicatedServerConfig,
    spawnable_types::SpawnableTypesConfig,
    territories_xml::TerritoriesConfig,
    types_xml::TypesDatabase,
    weather_xml::{WeatherConfig, WeatherPhenomenonConfig},
};
use dayz_enforce::{
    combat::{ArmorProfile, HitZone, health_level_0_to_4},
    environment::{EnvironmentSyncSnapshot, GameDateTime, WeatherState, WorldEnvironment},
    mission_server::{Vec3, WorldDate},
    player_sim::{PlayerInputFrame, PlayerStance, PlayerVitals},
    scheduler::{ScheduledMessageRule, ServerMessageScheduler},
    survival::{
        ActivityLevel, MAX_STAMINA, MedicalStatusState, StaminaHandler, StomachDigestion,
        VirtualHudStatus,
    },
    vehicles::{VehicleKind, VehicleRuntimeState, encode_vehicle_payload},
    world_storage::{AsyncWorldObjectStore, PersistedWorldObject, WorldObjectKind},
};
use dayz_session::{
    SessionId,
    handshake::post_ccca_wire::ServerTimeMessage,
};
use dayz_world::{
    CeLootSpawner, CentralEconomySpawner, CombatHitZone, CreatureAiWorld, CreatureKind,
    CreatureSpawnZone, LootFlags, LootSpawnPolicy, LootTypeSpec, NetId, TerrainHeightfield,
    WorldBounds, WorldReplicationRuntime, default_loot_bubbles_for_bounds,
    entity::{EntityKind, NetworkObjectSpec},
    parse_mapgrouppos_xml, parse_mapgroupproto_xml,
    replication_wire::{
        CreateDayZCreatureMsg, DAMAGE_VALUE_TYPE_BLOOD, DAMAGE_VALUE_TYPE_HEALTH,
        MSG_CREATE_VEHICLE, NetworkInputChunk, RELIABLE_COALESCE_MTU_BYTES, ReplicationMessage,
        SJ_STAMINA, SJ_STAMINA_MISC, ScriptRpcMsg, SyncJunctureMsg,
        UpdatePersonMsg, UpdateVehicleMsg, WeatherInitMsg, WeatherPropertyInitMsg, WeatherStormMsg,
        WeatherUpdateMsg, coalesce_framed_packets_into_mtu_batches,
        decode_message_packet,
    },
    wire_codec::{
        CreateLocation, ParamsWriter, UA_AIM_LEFT, UA_AIM_RIGHT, UA_CROUCH, UA_MOVE_BACK,
        UA_MOVE_FORWARD, UA_MOVE_LEFT, UA_MOVE_RIGHT, UA_PRONE, UA_STANCE, UA_STAND,
        UA_TOGGLE_TURBO, UA_TURBO, UA_WALK_RUN_FORCED, UA_WALK_RUN_TEMP, UA_WALK_RUN_TOGGLE,
        hash37_lower,
    },
    world_runtime::default_item_quantity_for_classname,
};
use std::{
    collections::{HashMap, HashSet},
    net::SocketAddr,
    path::Path,
};

const UA_WALK_FORWARD: u32 = hash37_lower("UAWalkForward");
const UA_WALK_BACK: u32 = hash37_lower("UAWalkBack");
const UA_WALK_LEFT: u32 = hash37_lower("UAWalkLeft");
const UA_WALK_RIGHT: u32 = hash37_lower("UAWalkRight");

#[derive(Debug, Clone)]
pub(super) struct ActivePlayerSession {
    pub session: SessionId,
    pub dpnid: i32,
    pub uid: String,
    pub name: String,
    pub steam_id: u64,
    pub world_net_id: Option<NetId>,
    pub world_object_id: Option<u64>,
    pub spawn_pos: [f32; 3],
    pub spawn_yaw: f32,
    pub has_authoritative_yaw: bool,
    pub retail_reconciliation_client: bool,
    pub new_character: bool,
    pub client_state: u32,
    pub last_server_time_ms: u64,
    pub last_reconcile_ms: u64,
    pub weather_init_sent: bool,
    pub logout_pending: bool,
    pub stamina: f32,
    pub armor: ArmorProfile,
    pub activity: ActivityLevel,
    pub near_heat_source: bool,
    pub heat_source_until_ms: u64,
    pub last_synced_health: f32,
    pub last_synced_blood: f32,
    pub last_synced_shock: f32,
    pub last_synced_temp_c: f32,
    pub last_synced_stamina: f32,
    pub last_synced_hud_masks: [i32; 2],
    pub last_synced_unconscious: bool,
    pub last_synced_broken_legs: u8,
    pub last_synced_bleeding_bits: i32,
    pub last_synced_modifier_mask: i32,
    pub source_addr: Option<SocketAddr>,
    pub on_connect_sent: bool,
    pub voice_level: i32,
    pub von_muted: bool,
    pub raised_megaphone: Option<u64>,
    pub last_input_ms: u64,
    pub spawn_protected_until_ms: u64,
    pub blocked_ids: HashSet<String>,
    pub muted_ids: HashSet<String>,
    pub action_state: super::action_manager::PlayerActionState,
    pub climbing_ladder: bool,
    pub ladder_anchor_pos: Option<[f32; 3]>,
    pub breath_remaining_secs: f32,
    pub udt_trace_count: u32,
    pub last_processed_input_ts: Option<u32>,
    pub last_input_ack_ms: u64,
    pub sync_juncture_echo_log_count: u32,
    pub inputs_received: u64,
    pub client_sim_ready: bool,
    pub first_playing_input_ms: Option<u64>,
    pub first_playing_input_base_ts: Option<u32>,
    pub seated_vehicle_oid: Option<u64>,
    pub seated_seat_index: Option<usize>,
    pub fall_peak_y: Option<f32>,
    pub fall_descending_ticks: u8,
    pub speed_sample_pos: [f32; 3],
    pub speed_sample_ms: u64,
    pub measured_h_speed: f32,
    pub last_hud_resync_ms: u64,
    pub phase_c_ask_sent: bool,
    pub god_mode: bool,
    pub joined_at_ms: u64,
    pub inventory_dirty: bool,
    pub last_client_pos: Option<[f32; 3]>,
    pub collider_clamp_streak: u8,
    pub ping_ms: u32,
    pub high_ping_since_ms: Option<u64>,
}

/// Converts a heading angle (yaw radians) into a normalized 3x3 world rotation matrix.
#[inline]
pub(super) fn yaw_to_mat3(yaw_radians: f32) -> [f32; 9] {
    let (sin_y, cos_y) = yaw_radians.sin_cos();
    [cos_y, 0.0, -sin_y, 0.0, 1.0, 0.0, sin_y, 0.0, cos_y]
}

/// Parses Bohemia `serverTime` (`YYYY/MM/DD/HH/MM` or `SystemTime`) into a valid `GameDateTime`.
pub(super) fn parse_server_time_date(raw: &str) -> GameDateTime {
    let fallback = GameDateTime::new(2026, 10, 25, 9, 0, 0.0);
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("SystemTime") {
        return fallback;
    }
    let parts: Vec<i32> = trimmed
        .split(['/', '-', ' ', ':'])
        .filter(|s| !s.is_empty())
        .filter_map(|s| s.parse::<i32>().ok())
        .collect();
    if parts.len() >= 5 {
        let wd = WorldDate::new(parts[0], parts[1], parts[2], parts[3], parts[4]);
        if wd.is_valid() {
            return GameDateTime::from(wd);
        }
    }
    fallback
}

/// Initializes authoritative [`WorldEnvironment`] from [`DedicatedServerConfig`].
pub(super) fn environment_from_dedicated_config(cfg: &DedicatedServerConfig) -> WorldEnvironment {
    let wc = cfg.weather_config();
    let storm = if wc.overcast.current.actual >= wc.storm.threshold {
        wc.storm.density
    } else {
        0.0
    };
    let weather = WeatherState {
        overcast: wc.overcast.current.actual,
        fog: wc.fog.current.actual,
        rain: wc.rain.current.actual,
        wind_speed: wc.wind_magnitude.current.actual,
        wind_dir: wc.wind_direction.current.actual,
        storm,
        snowfall: wc.snowfall.current.actual,
    };
    WorldEnvironment::new(
        parse_server_time_date(cfg.server_time()),
        cfg.server_time_acceleration() as f32,
        cfg.server_night_time_acceleration() as f32,
        weather,
    )
}

fn phenomenon_to_init_msg(
    cfg: &WeatherPhenomenonConfig,
    live_actual: f32,
) -> WeatherPropertyInitMsg {
    let (threshold_min, threshold_max, threshold_time) = match cfg.thresholds {
        Some(t) => (t.min, t.max, t.end),
        None => (0.0, 1.0, 0.0),
    };
    WeatherPropertyInitMsg {
        actual: live_actual,
        min: cfg.limits.min,
        max: cfg.limits.max,
        forecast: live_actual,
        forecast_min_delta: cfg.changelimits.min,
        forecast_max_delta: cfg.changelimits.max,
        time_min_delta: cfg.timelimits.min,
        time_max_delta: cfg.timelimits.max,
        time_next_change: cfg.current.time,
        time_duration: cfg.current.duration,
        threshold_min,
        threshold_max,
        threshold_time,
    }
}

/// Builds exact `.423` `WeatherInit(123)` wire payload for a joining peer.
pub(super) fn build_weather_init_msg(
    dpnid: i32,
    cfg: &WeatherConfig,
    env: &WorldEnvironment,
) -> WeatherInitMsg {
    let w = env.weather();
    WeatherInitMsg {
        player: dpnid,
        overcast: phenomenon_to_init_msg(&cfg.overcast, w.overcast),
        fog: phenomenon_to_init_msg(&cfg.fog, w.fog),
        rain: phenomenon_to_init_msg(&cfg.rain, w.rain),
        snowfall: phenomenon_to_init_msg(&cfg.snowfall, w.snowfall),
        wind_direction: phenomenon_to_init_msg(&cfg.wind_direction, w.wind_dir),
        wind_magnitude: phenomenon_to_init_msg(&cfg.wind_magnitude, w.wind_speed),
        vol_fog_height_density: WeatherPropertyInitMsg::default(),
        vol_fog_distance_density: WeatherPropertyInitMsg::default(),
        vol_fog_height_bias: WeatherPropertyInitMsg::default(),
        sandstorm_magnitude: WeatherPropertyInitMsg::default(),
        sandstorm_position: WeatherPropertyInitMsg::default(),
        weather_time: env.server_time_secs() as f32,
        storm_density: cfg.storm.density,
        storm_threshold: cfg.storm.threshold,
        lightning_timeout: cfg.storm.timeout,
        wind_fn_speed: 1.0,
        wind_fn_min: cfg.wind_magnitude.limits.min,
        wind_fn_max: cfg.wind_magnitude.limits.max,
    }
}

/// Builds coalesced `WeatherUpdate(124)` + `WeatherStorm(126)` wire packets from an environment snapshot.
pub(super) fn build_environment_delta_packets(
    cfg: &WeatherConfig,
    snap: &EnvironmentSyncSnapshot,
    raw_scratch: &mut Vec<Vec<u8>>,
) -> Vec<Vec<u8>> {
    raw_scratch.clear();
    let updates = [
        (0u32, snap.weather.overcast, cfg.overcast.current.duration),
        (1u32, snap.weather.fog, cfg.fog.current.duration),
        (2u32, snap.weather.rain, cfg.rain.current.duration),
        (3u32, snap.weather.snowfall, cfg.snowfall.current.duration),
        (
            4u32,
            snap.weather.wind_dir,
            cfg.wind_direction.current.duration,
        ),
        (
            5u32,
            snap.weather.wind_speed,
            cfg.wind_magnitude.current.duration,
        ),
    ];
    for (phenomenon_type, forecast, duration) in updates {
        if let Ok(pkt) = ReplicationMessage::WeatherUpdate(WeatherUpdateMsg {
            phenomenon_type,
            forecast,
            next_change: 0.0,
            duration,
        })
        .encode_framed()
        {
            raw_scratch.push(pkt);
        }
    }
    if let Ok(pkt) = ReplicationMessage::WeatherStorm(WeatherStormMsg {
        storm_density: cfg.storm.density,
        storm_threshold: cfg.storm.threshold,
        lightning_timeout: cfg.storm.timeout,
    })
    .encode_framed()
    {
        raw_scratch.push(pkt);
    }
    coalesce_framed_packets_into_mtu_batches(raw_scratch, RELIABLE_COALESCE_MTU_BYTES)
        .unwrap_or_else(|_| raw_scratch.clone())
}

/// Builds a `.423`-aligned `ServerTime(85)` message (`timeOnServer` as IEEE `f32` bits).
pub(super) fn build_server_time_msg(elapsed_ms: u64, initial: bool) -> ServerTimeMessage {
    let clamped_ms = elapsed_ms.min(i32::MAX as u64) as i32;
    let secs = (elapsed_ms as f32) / 1000.0;
    ServerTimeMessage {
        time: clamped_ms,
        end_time: 0,
        time_content: Vec::new(),
        time_on_server: ServerTimeMessage::encode_time_on_server(secs),
        simulation_timestamp: elapsed_ms.min(u32::MAX as u64) as u32,
        water_time: 0.0,
        physics_timestamp: 0,
        initial,
    }
}

pub(super) const MAX_LIVE_MAPGROUP_LOOT: usize = 26_000;

#[inline]
pub(super) fn is_valid_world_pos(pos: [f32; 3], bounds: WorldBounds) -> bool {
    pos.iter().all(|c| c.is_finite())
        && bounds.contains(pos[0], pos[2])
        && (-50.0..=1_200.0).contains(&pos[1])
        && !(pos[0].abs() < 1.0 && pos[1].abs() < 1.0 && pos[2].abs() < 1.0)
}

#[cfg(test)]
fn test_bounds() -> WorldBounds {
    dayz_world::WorldMapSpec::chernarus_plus()
        .expected_bounds()
        .unwrap()
}

fn populate_frame_from_chunk(
    chunk: &NetworkInputChunk,
    frame: &mut PlayerInputFrame,
    bounds: WorldBounds,
) {
    for samples in [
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
    {
        for sample in samples {
            let v = sample.to_unit_f32();
            match sample.id as u32 {
                id if (id == UA_MOVE_FORWARD || id == 0) && v > 0.0 => {
                    frame.forward = v.clamp(-1.0, 1.0);
                }
                id if (id == UA_MOVE_BACK || id == 1) && v > 0.0 => {
                    frame.forward = (-v).clamp(-1.0, 1.0);
                }
                id if (id == UA_MOVE_LEFT || id == 2) && v > 0.0 => {
                    frame.strafe = (-v).clamp(-1.0, 1.0);
                }
                id if (id == UA_MOVE_RIGHT || id == 3) && v > 0.0 => {
                    frame.strafe = v.clamp(-1.0, 1.0);
                }
                id if id == UA_WALK_FORWARD && v > 0.0 => {
                    frame.forward = v.clamp(-1.0, 1.0);
                    if v > 0.1 {
                        frame.walk = true;
                    }
                }
                id if id == UA_WALK_BACK && v > 0.0 => {
                    frame.forward = (-v).clamp(-1.0, 1.0);
                    if v > 0.1 {
                        frame.walk = true;
                    }
                }
                id if id == UA_WALK_LEFT && v > 0.0 => {
                    frame.strafe = (-v).clamp(-1.0, 1.0);
                    if v > 0.1 {
                        frame.walk = true;
                    }
                }
                id if id == UA_WALK_RIGHT && v > 0.0 => {
                    frame.strafe = v.clamp(-1.0, 1.0);
                    if v > 0.1 {
                        frame.walk = true;
                    }
                }
                id if id == UA_TURBO || id == UA_TOGGLE_TURBO || id == 4 => {
                    if v > 0.5 {
                        frame.sprint = true;
                    }
                }
                id if id == UA_WALK_RUN_TOGGLE
                    || id == UA_WALK_RUN_TEMP
                    || id == UA_WALK_RUN_FORCED
                    || id == 5 =>
                {
                    if v > 0.5 {
                        frame.walk = true;
                    }
                }
                id if id == UA_STAND && v > 0.5 => {
                    frame.requested_stance = Some(PlayerStance::Erect);
                }
                id if id == UA_CROUCH && v > 0.5 => {
                    frame.requested_stance = Some(PlayerStance::Crouch);
                }
                id if id == UA_PRONE && v > 0.5 => {
                    frame.requested_stance = Some(PlayerStance::Prone);
                }
                id if id == UA_AIM_LEFT && v > 0.0 => {
                    frame.turn_yaw_delta = (-v).clamp(-1.0, 1.0);
                }
                id if id == UA_AIM_RIGHT && v > 0.0 => {
                    frame.turn_yaw_delta = v.clamp(-1.0, 1.0);
                }
                _ => {}
            }
        }
    }
    if let Some(samples) = &chunk.bit_008 {
        for sample in samples {
            let id_u32 = sample.id as u32;
            if id_u32 == 0 || id_u32 == UA_AIM_LEFT || id_u32 == UA_AIM_RIGHT {
                let delta = sample.to_f32();
                if delta.is_finite() {
                    let signed = if id_u32 == UA_AIM_LEFT && delta > 0.0 {
                        -delta
                    } else {
                        delta
                    };
                    frame.turn_yaw_delta = signed.clamp(-1.0, 1.0);
                }
            } else if id_u32 == 1 || id_u32 == UA_STANCE {
                let stance_val = sample.value_q as i32;
                if let Some(stance) = PlayerStance::from_i32(stance_val) {
                    frame.requested_stance = Some(stance);
                }
            }
        }
    }
    if let Some(pos) = chunk.bit_400
        && is_valid_world_pos(pos, bounds)
    {
        frame.latest_move_pos = Some(Vec3::new(pos[0], pos[1], pos[2]));
    }
}

/// Maps `.423` `UpdateNetworkInputActions(9)` wire chunks (`UA*` `hash37_lower`
/// action IDs plus legacy synthetic test IDs) into a `PlayerInputFrame` for
/// authoritative `PlayerEntityState` simulation.
#[cfg(test)]
pub(super) fn input_actions_to_frame(msg: &UpdateNetworkInputActionsMsg) -> PlayerInputFrame {
    let mut frame = PlayerInputFrame::idle(msg.input_data.frame_or_timestamp);
    for chunk in &msg.input_data.chunks {
        populate_frame_from_chunk(chunk, &mut frame, test_bounds());
    }
    frame
}

#[cfg(test)]
fn input_actions_to_steps(
    msg: &UpdateNetworkInputActionsMsg,
    prev_processed_ts: Option<u32>,
) -> Vec<(u32, f32, PlayerInputFrame)> {
    let window = super::input_window::InputWindow::new(msg, prev_processed_ts, None);
    input_window_steps(&window, prev_processed_ts, test_bounds())
}

pub(super) fn input_window_steps(
    window: &super::input_window::InputWindow<'_>,
    prev_processed_ts: Option<u32>,
    bounds: WorldBounds,
) -> Vec<(u32, f32, PlayerInputFrame)> {
    let mut prev_ts = prev_processed_ts;
    let mut steps: Vec<(u32, f32, PlayerInputFrame)> = Vec::with_capacity(window.chunks.len());
    for &(chunk_ts, chunk) in &window.chunks {
        let mut frame = PlayerInputFrame::idle(chunk_ts);
        populate_frame_from_chunk(chunk, &mut frame, bounds);
        if frame.latest_move_pos.is_none()
            && let Some((pos, _)) = window.pose(chunk_ts)
            && is_valid_world_pos(pos, bounds)
        {
            frame.latest_move_pos = Some(Vec3::new(pos[0], pos[1], pos[2]));
        }
        let dt_secs = prev_ts.map_or(1.0 / 30.0, |p| {
            let delta = (chunk_ts.wrapping_sub(p) as i32).max(1) as f32;
            if delta <= 10.0 {
                (delta / 30.0).clamp(1.0 / 60.0, 0.25)
            } else {
                (delta / 1000.0).clamp(0.005, 0.25)
            }
        });
        prev_ts = Some(chunk_ts);
        steps.push((chunk_ts, dt_secs, frame));
    }

    steps
}

#[cfg_attr(not(test), allow(dead_code))]
pub(super) const VANILLA_MAPGROUP_LOOT: [&str; 35] = [
    "Apple",
    "Pear",
    "Plum",
    "SodaCan_Cola",
    "SodaCan_Pipsi",
    "SodaCan_Spite",
    "WaterBottle",
    "TunaCan",
    "BakedBeansCan",
    "PeachesCan",
    "BandageDressing",
    "Rag",
    "Battery9V",
    "Matchbox",
    "Flashlight",
    "KitchenKnife",
    "HuntingKnife",
    "Hatchet",
    "Crowbar",
    "PipeWrench",
    "TShirt_Black",
    "TShirt_Blue",
    "Hoodie_Green",
    "QuiltedJacket_Blue",
    "Jeans_Blue",
    "CargoPants_Green",
    "HikingBootsLow_Black",
    "TaloonBag_Blue",
    "Canteen",
    "Mag_IJ70_8Rnd",
    "Ammo_380",
    "TacticalBaconCan",
    "Ammo_762x39",
    "Chemlight_Green",
    "Roadflare",
];

fn is_valid_persisted_loot_pos(
    pos: [f32; 3],
    terrain: Option<&TerrainHeightfield>,
    bounds: WorldBounds,
) -> bool {
    if !is_valid_world_pos(pos, bounds) || (pos[0].abs() < 1.0 && pos[2].abs() < 1.0) {
        return false;
    }
    if let Some(tf) = terrain {
        if !tf.contains(pos[0], pos[2]) {
            return false;
        }
        if let Ok(ty) = tf.height_at(pos[0], pos[2])
            && (pos[1] < ty - 4.0 || pos[1] > ty + 80.0)
        {
            return false;
        }
    }
    true
}

pub(super) use super::door_storage::*;

#[derive(Debug)]
pub(super) struct WorldRestoreResult {
    #[allow(dead_code)]
    pub spawned_count: usize,
    pub ce_spawner: Option<CeLootSpawner>,
    pub persisted_to_live: HashMap<u64, (NetId, u64)>,
    pub restored_static_doors: HashMap<u64, Vec<bool>>,
    pub restored_door_positions: HashMap<(u64, usize), [f32; 3]>,
}

#[cfg(test)]
#[allow(clippy::too_many_arguments)]
pub(super) fn spawn_ce_world_objects(
    types_db: &TypesDatabase,
    terrain: Option<&TerrainHeightfield>,
    world: &mut WorldReplicationRuntime,
    world_store: Option<&mut AsyncWorldObjectStore>,
    mapgrouppos_path: Option<&Path>,
    live_mode: bool,
    has_static_wrp_doors: bool,
    now_ms: u64,
) -> (usize, Option<CeLootSpawner>) {
    let res = spawn_ce_world_objects_with_restore(
        types_db,
        None,
        terrain,
        world,
        world_store,
        mapgrouppos_path,
        live_mode,
        has_static_wrp_doors,
        "ChernarusPlus",
        terrain
            .map(TerrainHeightfield::world_bounds)
            .unwrap_or_else(test_bounds),
        None,
        now_ms,
    );
    (res.spawned_count, res.ce_spawner)
}

/// Returns `true` when `classname` represents a creature or player entity that must never be
/// persisted or restored as a static container or loot item.
pub(super) fn is_creature_classname(classname: &str) -> bool {
    let low = classname.trim().to_ascii_lowercase();
    low.starts_with("zmb")
        || low.starts_with("animal_")
        || low.starts_with("dayzinfected")
        || low.starts_with("survivor")
}

/// Restores persisted `world_objects.bin` entities, static `DR01` door states, and runs initial
/// Central Economy loot spawning without double-spawning occupied points or exceeding `nominal`.
#[allow(clippy::too_many_arguments)]
pub(super) fn spawn_ce_world_objects_with_restore(
    types_db: &TypesDatabase,
    cfg: Option<&DedicatedServerConfig>,
    terrain: Option<&TerrainHeightfield>,
    world: &mut WorldReplicationRuntime,
    mut world_store: Option<&mut AsyncWorldObjectStore>,
    mapgrouppos_path: Option<&Path>,
    live_mode: bool,
    has_static_wrp_doors: bool,
    world_name: &str,
    bounds: WorldBounds,
    item_rotation_flags: Option<&HashMap<String, u32>>,
    now_ms: u64,
) -> WorldRestoreResult {
    let mut count = 0usize;
    let mut restored_dynamic_loot_count = 0usize;
    let mut restored_vehicle_count = 0usize;
    let mut has_door_state = false;
    let mut quarantined_loot_ids: Vec<u64> = Vec::new();
    let mut persisted_to_live: HashMap<u64, (NetId, u64)> = HashMap::new();
    let mut restored_static_doors: HashMap<u64, Vec<bool>> = HashMap::new();
    let mut restored_door_positions: HashMap<(u64, usize), [f32; 3]> = HashMap::new();
    let mut restored_loot_items: Vec<(String, [f32; 3], NetId)> = Vec::new();

    if let Some(store) = world_store.as_deref()
        && !store.is_empty()
    {
        for obj in store.snapshot_sorted() {
            if obj.kind != WorldObjectKind::DynamicLoot
                && !bounds.contains(obj.position[0], obj.position[2])
            {
                continue;
            }
            match obj.kind {
                WorldObjectKind::DynamicLoot => {
                    if is_creature_classname(&obj.classname)
                        || !is_valid_persisted_loot_pos(obj.position, terrain, bounds)
                    {
                        quarantined_loot_ids.push(obj.object_id);
                        continue;
                    }
                }
                WorldObjectKind::DoorState => {
                    has_door_state = true;
                    if let Some((building_oid, doors, positions)) =
                        decode_static_door_payload(&obj.payload)
                    {
                        restored_static_doors.insert(building_oid, doors);
                        for (door_idx, pos) in positions {
                            restored_door_positions.insert((building_oid, door_idx), pos);
                        }
                        continue;
                    }
                    if has_static_wrp_doors || obj.payload.starts_with(b"DR0") {
                        // Pre-baked static WRP map buildings already exist in the client map;
                        // never spawn duplicate network entities (especially not as StaticObject,
                        // which sends UpdateEntityAI(45) to a Building and crashes DayZ_x64.exe!0x1406F330F).
                        continue;
                    }
                }
                WorldObjectKind::StashContainer => {
                    if is_creature_classname(&obj.classname) {
                        quarantined_loot_ids.push(obj.object_id);
                        continue;
                    }
                }
                WorldObjectKind::Vehicle
                | WorldObjectKind::Fireplace
                | WorldObjectKind::BaseStructure => {}
            }
            let kind = match obj.kind {
                WorldObjectKind::DynamicLoot
                | WorldObjectKind::Fireplace
                | WorldObjectKind::BaseStructure => EntityKind::Item,
                WorldObjectKind::Vehicle => EntityKind::Vehicle,
                WorldObjectKind::DoorState => EntityKind::Building,
                WorldObjectKind::StashContainer => EntityKind::StaticObject,
            };
            let spec = NetworkObjectSpec {
                kind,
                shape: obj.classname.clone(),
                position: obj.position,
                orientation: yaw_to_mat3(obj.yaw),
                scale: 1.0,
                parent_net_id: None,
                local: false,
                initial_flags: 0,
            };
            if let Ok(net_id) = world.spawn_world_object(spec, now_ms) {
                let live_oid = world
                    .registry()
                    .get(net_id)
                    .map(|o| o.object_id)
                    .unwrap_or_else(|| net_id.raw());
                persisted_to_live.insert(obj.object_id, (net_id, live_oid));
                count += 1;
                if obj.kind == WorldObjectKind::DynamicLoot {
                    restored_dynamic_loot_count += 1;
                    restored_loot_items.push((obj.classname, obj.position, net_id));
                } else if obj.kind == WorldObjectKind::Vehicle {
                    restored_vehicle_count += 1;
                }
            }
        }
    }

    let mut store_dirty = false;
    if !quarantined_loot_ids.is_empty()
        && let Some(store) = world_store.as_deref_mut()
    {
        for oid in quarantined_loot_ids {
            if store.remove(oid).is_some() {
                store_dirty = true;
            }
        }
        if store_dirty {
            let _ = store.flush_blocking();
        }
    }

    let specs: Vec<LootTypeSpec> = types_db
        .entries()
        .iter()
        .map(|entry| LootTypeSpec {
            name: entry.name.clone(),
            nominal: entry.nominal,
            min: entry.min,
            lifetime: entry.lifetime,
            restock: entry.restock,
            quantmin: entry.quantmin,
            quantmax: entry.quantmax,
            cost: entry.cost,
            flags: LootFlags {
                count_in_cargo: entry.flags.count_in_cargo,
                count_in_hoarder: entry.flags.count_in_hoarder,
                count_in_map: entry.flags.count_in_map,
                count_in_player: entry.flags.count_in_player,
                crafted: entry.flags.crafted,
                deloot: entry.flags.deloot,
            },
            category: entry.category.clone(),
            usages: entry.usages.clone(),
            values: entry.values.clone(),
        })
        .collect();

    let mut ce_spawner: Option<CeLootSpawner> = None;
    if live_mode
        && !specs.is_empty()
        && let Some(pos_path) = mapgrouppos_path
        && let Some(proto_path) = pos_path.parent().map(|d| d.join("mapgroupproto.xml"))
        && let (Ok(pos_xml), Ok(proto_xml)) = (
            std::fs::read_to_string(pos_path),
            std::fs::read_to_string(&proto_path),
        )
    {
        let protos = parse_mapgroupproto_xml(&proto_xml);
        let mut instances = parse_mapgrouppos_xml(&pos_xml);
        instances.retain(|inst| bounds.contains(inst.pos[0], inst.pos[2]));
        let missing_quota = MAX_LIVE_MAPGROUP_LOOT.saturating_sub(restored_dynamic_loot_count);
        let mut spawner = CeLootSpawner::build(
            &protos,
            &instances,
            &specs,
            terrain,
            MAX_LIVE_MAPGROUP_LOOT,
            0x4345_3133_305F_0001,
        );
        spawner.register_restored_items(&restored_loot_items);
        if let Some(rot_flags) = item_rotation_flags {
            spawner.set_rotation_flags(rot_flags);
        }
        if spawner.point_count() > 0 && spawner.type_count() > 0 {
            if missing_quota > 0 {
                count += spawner.spawn_initial(world, now_ms);
            }
            ce_spawner = Some(spawner);
        }
    }

    if ce_spawner.is_none() && restored_dynamic_loot_count == 0 && !specs.is_empty() {
        let bubbles = default_loot_bubbles_for_bounds(world_name, bounds);
        let policy = LootSpawnPolicy {
            max_total_items: 256,
            ..Default::default()
        };
        if let Ok(plan) = CentralEconomySpawner::spawn_initial_loot(&specs, &bubbles, terrain, &policy)
        {
            for (idx, item) in plan.items.iter().enumerate() {
                if let Ok(net_id) = world.spawn_world_object(item.to_object_spec(), now_ms) {
                    count += 1;
                    if let Some(pct) = item.quantity_pct
                        && let Some(q) = world.item_quantity(net_id)
                    {
                        let qty = q.quantity_min
                            + (q.quantity_max - q.quantity_min) * (f32::from(pct) / 100.0);
                        let _ = world.set_item_quantity(net_id, qty, now_ms);
                    }
                    if idx < 48
                        && let Some(store) = world_store.as_deref_mut()
                        && let Some(obj) = world.registry().get(net_id)
                        && store
                            .upsert(PersistedWorldObject {
                                object_id: obj.object_id,
                                kind: WorldObjectKind::DynamicLoot,
                                classname: item.type_name.clone(),
                                position: obj.position,
                                yaw: item.yaw_radians,
                                health01: 1.0,
                                state_flags: 0,
                                payload: Vec::new(),
                            })
                            .is_ok()
                    {
                        store_dirty = true;
                    }
                }
            }
        }
    }

    if live_mode
        && restored_vehicle_count == 0
        && let Some(cfg) = cfg
    {
        let veh_count = spawn_vanilla_vehicles_from_events(
            cfg,
            bounds,
            terrain,
            world,
            world_store.as_deref_mut(),
            now_ms,
        );
        if veh_count > 0 {
            count += veh_count;
            store_dirty = true;
        }
    }

    if let Some(store) = world_store {
        if world_name.eq_ignore_ascii_case("ChernarusPlus")
            && !has_door_state
            && !has_static_wrp_doors
            && store.is_empty()
        {
            const FALLBACK_DOORS: [(&str, [f32; 3]); 4] = [
                ("Land_House_1W01", [12030.0, 6.0, 3530.0]),
                ("Land_House_1W02", [6690.0, 6.0, 2600.0]),
                ("Land_House_2W01", [10450.0, 6.0, 2250.0]),
                ("Land_House_1W03", [12850.0, 6.0, 9760.0]),
            ];
            for (idx, (classname, pos)) in FALLBACK_DOORS.iter().enumerate() {
                let mut snapped = *pos;
                if let Some(tf) = terrain {
                    if !tf.contains(snapped[0], snapped[2]) {
                        continue;
                    }
                    if let Ok(y) = tf.height_at(snapped[0], snapped[2]) {
                        snapped[1] = y;
                    }
                }
                if store
                    .upsert(PersistedWorldObject {
                        object_id: 0x00D0_0001u64 + idx as u64,
                        kind: WorldObjectKind::DoorState,
                        classname: (*classname).to_owned(),
                        position: snapped,
                        yaw: 0.0,
                        health01: 1.0,
                        state_flags: 0,
                        payload: Vec::new(),
                    })
                    .is_ok()
                {
                    store_dirty = true;
                }
            }
        }
        if store_dirty {
            let _ = store.flush_blocking();
        }
    }
    WorldRestoreResult {
        spawned_count: count,
        ce_spawner,
        persisted_to_live,
        restored_static_doors,
        restored_door_positions,
    }
}

pub(super) fn spawn_vanilla_vehicles_from_events(
    cfg: &DedicatedServerConfig,
    bounds: WorldBounds,
    terrain: Option<&TerrainHeightfield>,
    world: &mut WorldReplicationRuntime,
    mut world_store: Option<&mut AsyncWorldObjectStore>,
    now_ms: u64,
) -> usize {
    let mut candidates: Vec<(String, [f32; 3], f32)> = Vec::new();
    for ev in cfg.events_config().active_events() {
        if !(ev.name.starts_with("Vehicle") || ev.name.contains("Boat")) || ev.children.is_empty() {
            continue;
        }
        let Some(sites) = cfg.mission_economy().sites.get(&ev.name) else {
            continue;
        };
        let mut taken = 0;
        for site in sites {
            if !bounds.contains(site.x, site.z) {
                continue;
            }
            if taken >= 2 || candidates.len() >= 16 {
                break;
            }
            if candidates.iter().any(|(_, p, _)| {
                let dx = p[0] - site.x;
                let dz = p[2] - site.z;
                dx * dx + dz * dz < 625.0
            }) {
                continue;
            }
            let cls = ev.children[taken % ev.children.len()].type_name.clone();
            candidates.push((
                cls,
                [site.x, site.y.unwrap_or_default(), site.z],
                site.angle_deg.to_radians(),
            ));
            taken += 1;
        }
    }

    if candidates.is_empty() {
        return 0;
    }

    let mut spawned = 0usize;
    for (cls, mut pos, yaw) in candidates {
        let is_boat = dayz_enforce::VehicleSpec::for_classname(&cls).kind == VehicleKind::Boat;
        if let Some(tf) = terrain {
            if !tf.contains(pos[0], pos[2]) {
                continue;
            }
            if let Ok(h) = tf.height_at(pos[0], pos[2]) {
                pos[1] = if is_boat { h.max(0.0) } else { h };
            }
        }
        let spec = NetworkObjectSpec {
            kind: EntityKind::Vehicle,
            shape: cls.clone(),
            position: pos,
            orientation: yaw_to_mat3(yaw),
            scale: 1.0,
            parent_net_id: None,
            local: false,
            initial_flags: 0,
        };
        if let Ok(net_id) = world.spawn_world_object(spec, now_ms) {
            spawned += 1;
            if let Some(store) = world_store.as_deref_mut()
                && let Some(obj) = world.registry().get(net_id)
            {
                let v = VehicleRuntimeState::new_with_defaults(obj.object_id, cls, pos, yaw);
                let _ = store.upsert(PersistedWorldObject {
                    object_id: obj.object_id,
                    kind: WorldObjectKind::Vehicle,
                    classname: v.classname.clone(),
                    position: pos,
                    yaw,
                    health01: v.chassis_health01,
                    state_flags: 0,
                    payload: encode_vehicle_payload(&v),
                });
            }
        }
    }
    spawned
}

#[inline]
pub(super) const fn activity_from_frame(frame: &PlayerInputFrame) -> ActivityLevel {
    if frame.sprint {
        ActivityLevel::Sprint
    } else if frame.forward != 0.0 || frame.strafe != 0.0 || frame.latest_move_pos.is_some() {
        ActivityLevel::Walk
    } else {
        ActivityLevel::Idle
    }
}

#[inline]
pub(super) const fn hit_zone_from_combat(zone: CombatHitZone) -> HitZone {
    match zone {
        CombatHitZone::Head => HitZone::Head,
        CombatHitZone::Torso => HitZone::Torso,
        CombatHitZone::Legs => HitZone::LeftLeg,
    }
}

pub(super) const fn default_creature_classname(kind: CreatureKind) -> &'static str {
    match kind {
        CreatureKind::Infected => "ZmbM_PatrolNormal_Autumn",
        CreatureKind::Wolf => "Animal_CanisLupus_Grey",
        CreatureKind::Bear => "Animal_UrsusArctos",
        CreatureKind::Deer => "Animal_CervusElaphus",
        CreatureKind::RoeDeer => "Animal_CapreolusCapreolus",
        CreatureKind::Reindeer => "Animal_RangiferTarandus",
        CreatureKind::Boar => "Animal_SusScrofa",
        CreatureKind::Pig => "Animal_SusDomesticus",
        CreatureKind::Cow => "Animal_BosTaurus",
        CreatureKind::Goat => "Animal_CapraHircus",
        CreatureKind::Sheep => "Animal_OvisAries",
        CreatureKind::Fox => "Animal_VulpesVulpes",
        CreatureKind::Hare => "Animal_LepusEuropaeus",
        CreatureKind::Hen => "Animal_GallusGallusDomesticus",
    }
}

#[derive(Debug, Clone)]
pub(super) struct ZombieTerritoryZone {
    pub name: String,
    pub center: [f32; 3],
    pub radius: f32,
    pub target_count: usize,
}

pub(super) fn infected_classname_for_zone(zone_name: &str, seq: usize) -> &'static str {
    let low = zone_name.to_ascii_lowercase();
    if low.contains("army") || low.contains("military") {
        const ARMY: [&str; 5] = [
            "ZmbM_SoldierNormal",
            "ZmbM_PatrolNormal_Autumn",
            "ZmbM_PatrolNormal_Flat",
            "ZmbM_usSoldier_normal_Woodland",
            "ZmbM_PatrolNormal_Summer",
        ];
        ARMY[seq % ARMY.len()]
    } else if low.contains("police") {
        const POLICE: [&str; 3] = [
            "ZmbM_PolicemanFat",
            "ZmbM_PolicemanSpecForce",
            "ZmbF_PoliceWomanNormal",
        ];
        POLICE[seq % POLICE.len()]
    } else if low.contains("medic") {
        const MEDIC: [&str; 4] = [
            "ZmbM_ParamedicNormal_Blue",
            "ZmbM_ParamedicNormal_Red",
            "ZmbF_ParamedicNormal_Blue",
            "ZmbM_DoctorFat",
        ];
        MEDIC[seq % MEDIC.len()]
    } else if low.contains("firefighter") {
        "ZmbM_FirefighterNormal"
    } else if low.contains("industrial") {
        const IND: [&str; 4] = [
            "ZmbM_MechanicSkinny_Blue",
            "ZmbM_MechanicSkinny_Grey",
            "ZmbM_ConstrWorkerNormal_Grey",
            "ZmbM_HeavyIndustryWorker",
        ];
        IND[seq % IND.len()]
    } else if low.contains("city") {
        const CITY: [&str; 5] = [
            "ZmbM_CitizenASkinny_Brown",
            "ZmbM_CitizenBFat_Blue",
            "ZmbM_Jacket_black",
            "ZmbF_CitizenANormal_Brown",
            "ZmbM_ClerkFat_Grey",
        ];
        CITY[seq % CITY.len()]
    } else {
        const VILLAGE: [&str; 6] = [
            "ZmbM_HermitSkinny_Beige",
            "ZmbM_FarmerFat_Brown",
            "ZmbM_FishermanOld_Blue",
            "ZmbF_MilkMaidOld_Beige",
            "ZmbF_VillagerOld_Blue",
            "ZmbM_MotobikerFat_Black",
        ];
        VILLAGE[seq % VILLAGE.len()]
    }
}

pub(super) fn collect_zombie_territory_zones(
    territories: &TerritoriesConfig,
    terrain: Option<&TerrainHeightfield>,
) -> Vec<ZombieTerritoryZone> {
    let mut zones = Vec::new();
    for (idx, (_, tz)) in territories.iter_zones().enumerate() {
        if !tz.x.is_finite() || !tz.z.is_finite() {
            continue;
        }
        if let Some(tf) = terrain
            && !tf.contains(tz.x, tz.z)
        {
            continue;
        }
        let dmin = tz.dmin.max(1) as usize;
        let dmax = tz.dmax.max(tz.smax).max(2) as usize;
        let target_count = dmax.clamp(dmin.min(6), 6);
        zones.push(ZombieTerritoryZone {
            name: if tz.name.is_empty() {
                format!("InfectedZone_{idx}")
            } else {
                tz.name.clone()
            },
            center: [tz.x, 0.0, tz.z],
            radius: if tz.r.is_finite() && tz.r >= 5.0 {
                tz.r.min(120.0)
            } else {
                45.0
            },
            target_count,
        });
    }
    zones
}

pub(super) fn infer_wildlife_kind(name: &str) -> CreatureKind {
    let lower = name.to_ascii_lowercase();
    if lower.contains("wolf") || lower.contains("canislupus") {
        CreatureKind::Wolf
    } else if lower.contains("bear") || lower.contains("ursus") {
        CreatureKind::Bear
    } else if lower.contains("pig") || lower.contains("susdomesticus") {
        CreatureKind::Pig
    } else if lower.contains("boar") || lower.contains("susscrofa") {
        CreatureKind::Boar
    } else if lower.contains("cow") || lower.contains("bull") || lower.contains("bostaurus") {
        CreatureKind::Cow
    } else if lower.contains("goat") || lower.contains("caprahircus") {
        CreatureKind::Goat
    } else if lower.contains("sheep") || lower.contains("ovisaries") || lower.contains("ram") {
        CreatureKind::Sheep
    } else if lower.contains("roedeer") || lower.contains("capreolus") {
        CreatureKind::RoeDeer
    } else if lower.contains("reindeer") || lower.contains("rangifer") {
        CreatureKind::Reindeer
    } else if lower.contains("fox") || lower.contains("vulpes") {
        CreatureKind::Fox
    } else if lower.contains("hare") || lower.contains("lepus") || lower.contains("rabbit") {
        CreatureKind::Hare
    } else if lower.contains("hen") || lower.contains("gallus")
        || lower.contains("chicken") || lower.contains("rooster")
    {
        CreatureKind::Hen
    } else {
        CreatureKind::Deer
    }
}

fn push_sampled_zones(
    out: &mut Vec<CreatureSpawnZone>,
    territories: &TerritoriesConfig,
    kind: CreatureKind,
    terrain: Option<&TerrainHeightfield>,
    max_zones: usize,
    per_zone_cap: usize,
    budget: &mut usize,
) {
    if *budget == 0 || max_zones == 0 {
        return;
    }
    let total = territories.total_zones();
    if total == 0 {
        return;
    }
    let step = (total / max_zones).max(1);
    let mut added = 0usize;
    for (seen, (_, tz)) in territories.iter_zones().enumerate() {
        if *budget == 0 || added >= max_zones {
            break;
        }
        let include = seen.is_multiple_of(step);
        if !include || !tz.x.is_finite() || !tz.z.is_finite() {
            continue;
        }
        if let Some(tf) = terrain
            && !tf.contains(tz.x, tz.z)
        {
            continue;
        }
        let raw_count = tz.smax.max(tz.dmax).max(1) as usize;
        let count = raw_count.min(per_zone_cap).min(*budget);
        if count == 0 {
            continue;
        }
        *budget -= count;
        added += 1;
        out.push(CreatureSpawnZone {
            name: if tz.name.is_empty() {
                format!("{kind:?}_{added}")
            } else {
                tz.name.clone()
            },
            kind,
            class_name: default_creature_classname(kind).to_owned(),
            center: [tz.x, 0.0, tz.z],
            radius: if tz.r.is_finite() && tz.r >= 5.0 {
                tz.r.min(80.0)
            } else {
                25.0
            },
            count,
        });
    }
}

pub(super) fn build_creature_spawn_zones(
    cfg: &DedicatedServerConfig,
    bounds: WorldBounds,
    terrain: Option<&TerrainHeightfield>,
    max_creatures: usize,
) -> Vec<CreatureSpawnZone> {
    let mut zones = Vec::new();
    let mut budget = max_creatures;

    // Reserve up to ~75% of initial creatures for infected and ~25% for wildlife.
    let infected_budget_cap = (max_creatures * 3) / 4;
    let mut infected_budget = infected_budget_cap.min(budget);
    let infected_max_zones = (max_creatures / 4).clamp(24, 96);
    push_sampled_zones(
        &mut zones,
        cfg.zombie_territories(),
        CreatureKind::Infected,
        terrain,
        infected_max_zones,
        5,
        &mut infected_budget,
    );
    budget -= infected_budget_cap.min(budget) - infected_budget;

    let per_species = (budget / cfg.wildlife_territories().len().max(1)).clamp(2, 12);
    for (name, territories) in cfg.wildlife_territories() {
        if budget == 0 {
            break;
        }
        let mut species_budget = per_species.min(budget);
        let kind = infer_wildlife_kind(name);
        push_sampled_zones(&mut zones, territories, kind, terrain, 3, 4, &mut species_budget);
        budget -= per_species.min(budget) - species_budget;
    }

    zones.retain(|zone| bounds.contains(zone.center[0], zone.center[2]));
    if zones.is_empty()
        && budget > 0
        && super::dedicated::world_name_from_mission_template(cfg.mission_template())
            == "chernarusplus"
    {
        const FALLBACK_ZONES: [(&str, CreatureKind, [f32; 3], f32, usize); 6] = [
            ("KamyshovoInfected", CreatureKind::Infected, [12030.0, 6.0, 3530.0], 35.0, 8),
            ("ElektroInfected", CreatureKind::Infected, [10450.0, 6.0, 2250.0], 40.0, 8),
            ("ChernoInfected", CreatureKind::Infected, [6690.0, 6.0, 2600.0], 40.0, 8),
            ("BerezinoInfected", CreatureKind::Infected, [12850.0, 6.0, 9760.0], 40.0, 8),
            ("NizhneyeDeer", CreatureKind::Deer, [12950.0, 20.0, 8150.0], 45.0, 6),
            ("StaroyeWolves", CreatureKind::Wolf, [10150.0, 180.0, 5450.0], 45.0, 4),
        ];
        for (name, kind, center, radius, desired) in FALLBACK_ZONES {
            if budget == 0 {
                break;
            }
            if !bounds.contains(center[0], center[2]) {
                continue;
            }
            let count = desired.min(budget);
            budget -= count;
            zones.push(CreatureSpawnZone {
                name: name.to_owned(),
                kind,
                class_name: default_creature_classname(kind).to_owned(),
                center,
                radius,
                count,
            });
        }
    }

    if zones.is_empty() && budget > 0 {
        let center = [bounds.width() * 0.5, 0.0, bounds.depth() * 0.5];
        zones.push(CreatureSpawnZone {
            name: "SyntheticFallbackInfected".to_owned(),
            kind: CreatureKind::Infected,
            class_name: default_creature_classname(CreatureKind::Infected).to_owned(),
            center,
            radius: 25.0,
            count: budget.min(16),
        });
    }

    zones
}

#[allow(clippy::too_many_arguments)]
fn spawn_creature_zones_into_world(
    zones: &[CreatureSpawnZone],
    terrain: Option<&TerrainHeightfield>,
    creature_ai: &mut CreatureAiWorld,
    world: &mut WorldReplicationRuntime,
    creature_by_object_id: &mut HashMap<u64, u64>,
    creature_by_net_id: &mut HashMap<NetId, u64>,
    now_ms: u64,
) -> usize {
    if zones.is_empty() {
        return 0;
    }
    let spawned = creature_ai.spawn_from_zones(zones, terrain);
    let pending: Vec<(u64, String, [f32; 3], f32)> = creature_ai
        .agents()
        .iter()
        .filter(|a| a.net_id.is_none())
        .map(|a| (a.id, a.class_name.clone(), a.position, a.yaw_radians))
        .collect();
    for (agent_id, class_name, position, yaw) in pending {
        let spec = NetworkObjectSpec {
            kind: EntityKind::DayZCreature,
            shape: class_name,
            position,
            orientation: yaw_to_mat3(yaw),
            scale: 1.0,
            parent_net_id: None,
            local: false,
            initial_flags: 0,
        };
        if let Ok(net_id) = world.spawn_world_object(spec, now_ms)
            && let Some(obj) = world.registry().get(net_id)
        {
            let object_id = obj.object_id;
            creature_ai.bind_net_id(agent_id, net_id);
            creature_by_net_id.insert(net_id, agent_id);
            creature_by_object_id.insert(object_id, agent_id);
        }
    }
    spawned
}

pub(super) fn slot_name_for_spawnable_attachment(
    parent_classname: &str,
    child_classname: &str,
    ordinal: usize,
) -> &'static str {
    let parent = parent_classname.to_ascii_lowercase();
    let child = child_classname.to_ascii_lowercase();
    let is_pistol = matches!(
        parent.as_str(),
        "makarovij70" | "fnx45" | "cz75" | "glock19" | "deagle" | "deagle_gold" | "colt1911" | "engraved1911" | "mkii" | "p1" | "magnum" | "derringer_black" | "derringer_grey" | "derringer_pink"
    );
    if child.starts_with("mag_") {
        return "magazine";
    }
    if child.contains("optic") || matches!(child.as_str(), "puscope" | "kobra" | "kashtan" | "kazuar" | "acog" | "psoscope" | "pso11" | "m68" | "t3n" | "reflexoptic") {
        if child.contains("hunting") || parent == "winchester70" || parent == "cr527" || parent == "cr550" || parent == "ssg82" {
            return "weaponOpticsHunting";
        }
        if parent.starts_with("ak") || child.contains("ak") || child.contains("pso") || child.contains("kobra") || child.contains("kashtan") || parent == "svd" || parent == "vss" || parent == "asval" {
            return "weaponOpticsAK";
        }
        if is_pistol {
            return "pistolOptics";
        }
        return "weaponOptics";
    }
    if child.contains("suppressor") || child.contains("muzzle") || child.contains("compensator") {
        if is_pistol {
            return "pistolMuzzle";
        }
        if parent.starts_with("ak") || child.contains("ak") || parent == "svd" {
            return "weaponMuzzleAK";
        }
        return "weaponMuzzleM4";
    }
    if child.contains("bttstck") || child.contains("buttstock") {
        if parent.starts_with("ak") || child.contains("ak") {
            return "weaponButtstockAK";
        }
        return "weaponButtstockM4";
    }
    if child.contains("hndgrd") || child.contains("handguard") {
        if parent.starts_with("ak") || child.contains("ak") {
            return "weaponHandguardAK";
        }
        return "weaponHandguardM4";
    }
    if child.contains("bayonet") {
        return "weaponBayonet";
    }
    if child.contains("flashlight") || child.contains("tlrlight") {
        return if is_pistol { "pistolFlashlight" } else { "weaponFlashlight" };
    }
    if child == "battery9v" {
        return "BatteryD";
    }
    if child == "carbattery" {
        return "CarBattery";
    }
    if child == "truckbattery" {
        return "TruckBattery";
    }
    if child == "sparkplug" {
        return "SparkPlug";
    }
    if child == "glowplug" {
        return "GlowPlug";
    }
    if child == "carradiator" {
        return "CarRadiator";
    }
    if child.starts_with("headlighth7") {
        return if ordinal % 2 == 0 { "Reflector_1_1" } else { "Reflector_2_1" };
    }
    if child.contains("wheel") {
        if parent.starts_with("motorbike_") {
            return if child.ends_with("_2") { "Motorbike_01_Wheel_2" } else { "Motorbike_01_Wheel_1" };
        }
        if child.starts_with("nivawheel") || parent.contains("offroadhatchback") {
            return ["NivaWheel_1_1", "NivaWheel_1_2", "NivaWheel_2_1", "NivaWheel_2_2"][ordinal % 4];
        }
        if child.starts_with("hatchback_02_wheel") || parent.contains("hatchback_02") {
            return ["Hatchback_02_Wheel_1_1", "Hatchback_02_Wheel_1_2", "Hatchback_02_Wheel_2_1", "Hatchback_02_Wheel_2_2"][ordinal % 4];
        }
        if child.starts_with("civsedanwheel") || parent.contains("civiliansedan") {
            return ["CivSedanWheel_1_1", "CivSedanWheel_1_2", "CivSedanWheel_2_1", "CivSedanWheel_2_2"][ordinal % 4];
        }
        if child.starts_with("sedan_02_wheel") || parent.contains("sedan_02") {
            return ["Sedan_02_Wheel_1_1", "Sedan_02_Wheel_1_2", "Sedan_02_Wheel_2_1", "Sedan_02_Wheel_2_2"][ordinal % 4];
        }
        if child.starts_with("offroad_02_wheel") || parent.contains("offroad_02") {
            return ["Offroad_02_Wheel_1_1", "Offroad_02_Wheel_1_2", "Offroad_02_Wheel_2_1", "Offroad_02_Wheel_2_2"][ordinal % 4];
        }
        if child.starts_with("truck_01_wheel") || parent.contains("truck_01") {
            return ["Truck_01_Wheel_1_1", "Truck_01_Wheel_1_2", "Truck_01_Wheel_2_1", "Truck_01_Wheel_2_2"][ordinal % 4];
        }
    }
    if child.contains("_doors_") {
        if child.contains("_driver") {
            if parent.contains("offroadhatchback") { return "NivaDriverDoors"; }
            if parent.contains("hatchback_02") { return "Hatchback_02_Door_1_1"; }
            if parent.contains("civiliansedan") { return "CivSedanDriverDoors"; }
            if parent.contains("sedan_02") { return "Sedan_02_Door_1_1"; }
            if parent.contains("offroad_02") { return "Offroad_02_Door_1_1"; }
        } else if child.contains("_codriver") {
            if parent.contains("offroadhatchback") { return "NivaCoDriverDoors"; }
            if parent.contains("hatchback_02") { return "Hatchback_02_Door_2_1"; }
            if parent.contains("civiliansedan") { return "CivSedanCoDriverDoors"; }
            if parent.contains("sedan_02") { return "Sedan_02_Door_2_1"; }
            if parent.contains("offroad_02") { return "Offroad_02_Door_2_1"; }
        } else if child.contains("_hood") {
            if parent.contains("offroadhatchback") { return "NivaHood"; }
            if parent.contains("hatchback_02") { return "Hatchback_02_Hood"; }
            if parent.contains("civiliansedan") { return "CivSedanHood"; }
            if parent.contains("sedan_02") { return "Sedan_02_Hood"; }
            if parent.contains("offroad_02") { return "Offroad_02_Hood"; }
        } else if child.contains("_trunk") {
            if parent.contains("offroadhatchback") { return "NivaTrunk"; }
            if parent.contains("hatchback_02") { return "Hatchback_02_Trunk"; }
            if parent.contains("civiliansedan") { return "CivSedanTrunk"; }
            if parent.contains("sedan_02") { return "Sedan_02_Trunk"; }
            if parent.contains("offroad_02") { return "Offroad_02_Trunk"; }
        }
    }
    if parent.starts_with("zmb") {
        if child.contains("helmet")
            || child.contains("hat")
            || child.contains("cap")
            || child.contains("beanie")
            || child.contains("ushanka")
            || child.contains("beret")
            || child.contains("boonie")
            || child.contains("hood")
        {
            return "Headgear";
        }
        if child.contains("glasses") || child.contains("goggles") {
            return "Eyewear";
        }
        if child.contains("mask") || child.contains("balaclava") || child.contains("bandana") {
            return "Mask";
        }
        if child.contains("vest") || child.contains("platecarrier") {
            return "Vest";
        }
        if child.contains("bag")
            || child.contains("backpack")
            || child.contains("alice")
            || child.contains("drybag")
            || child.contains("taloon")
            || child.contains("mountain")
            || child.contains("tortilla")
            || child.contains("assaultbag")
            || child.contains("smersh")
        {
            return "Back";
        }
        if child.contains("gloves") {
            return "Gloves";
        }
    }
    "Cargo"
}

#[allow(clippy::too_many_arguments)]
/// Attaches default `cfgspawnabletypes.xml` attachments and cargo child entities onto a freshly spawned world item/container.
pub(super) fn attach_spawnable_children_for_object(
    world: &mut WorldReplicationRuntime,
    parent_net_id: NetId,
    classname: &str,
    pos: [f32; 3],
    spawnable_types: &SpawnableTypesConfig,
    seed: u64,
    now_ms: u64,
) -> usize {
    let Some(parent_oid) = world.registry().get(parent_net_id).map(|o| o.object_id) else {
        return 0;
    };
    let attachments = spawnable_types.default_attachments_for(classname, seed);
    let cargo = spawnable_types.default_cargo_for(classname, seed.wrapping_add(17));
    if attachments.is_empty() && cargo.is_empty() {
        return 0;
    }
    let mut attached = 0usize;
    let mut wheel_ordinal = 0usize;
    let mut light_ordinal = 0usize;
    for child_cls in attachments.into_iter().take(12) {
        let low = child_cls.to_ascii_lowercase();
        let ordinal = if low.contains("wheel") {
            let cur = wheel_ordinal;
            wheel_ordinal += 1;
            cur
        } else if low.starts_with("headlighth7") {
            let cur = light_ordinal;
            light_ordinal += 1;
            cur
        } else {
            attached
        };
        let slot_name = slot_name_for_spawnable_attachment(classname, &child_cls, ordinal);
        let spec = NetworkObjectSpec {
            kind: EntityKind::Item,
            shape: child_cls.clone(),
            position: pos,
            orientation: yaw_to_mat3(0.0),
            scale: 1.0,
            parent_net_id: Some(parent_net_id),
            local: false,
            initial_flags: 0,
        };
        if let Ok(child_net_id) = world.spawn_world_object(spec, now_ms) {
            world.set_item_location(
                child_net_id,
                CreateLocation::Attachment {
                    parent_net_id: parent_oid,
                    slot_id: hash37_lower(slot_name) as i32,
                },
            );
            if let Some(q_state) = default_item_quantity_for_classname(&child_cls) {
                world.register_item_quantity(child_net_id, q_state);
            }
            attached += 1;
        }
    }
    for (cargo_idx, child_cls) in cargo.into_iter().take(6).enumerate() {
        let spec = NetworkObjectSpec {
            kind: EntityKind::Item,
            shape: child_cls.clone(),
            position: pos,
            orientation: yaw_to_mat3(0.0),
            scale: 1.0,
            parent_net_id: Some(parent_net_id),
            local: false,
            initial_flags: 0,
        };
        if let Ok(child_net_id) = world.spawn_world_object(spec, now_ms) {
            world.set_item_location(
                child_net_id,
                CreateLocation::Cargo {
                    parent_net_id: parent_oid,
                    cargo_idx: 0,
                    row: (cargo_idx / 4) as u8,
                    col: (cargo_idx % 4) as u8,
                    flip: false,
                },
            );
            if let Some(q_state) = default_item_quantity_for_classname(&child_cls) {
                world.register_item_quantity(child_net_id, q_state);
            }
            attached += 1;
        }
    }
    attached
}

/// Equip a freshly spawned `EntityKind::Vehicle` with physical child part items from `cfgspawnabletypes.xml`
/// and synchronize a [`VehicleRuntimeState`] (and persisted VH01 payload) from those real parts.
pub(super) fn equip_vehicle_from_spawnable_types(
    world: &mut WorldReplicationRuntime,
    world_store: Option<&mut AsyncWorldObjectStore>,
    veh_net_id: NetId,
    spawnable_types: &SpawnableTypesConfig,
    now_ms: u64,
) -> Option<VehicleRuntimeState> {
    if spawnable_types.is_empty() {
        return None;
    }
    let (oid, shape, pos, yaw) = {
        let reg = world.registry();
        let obj = reg.get(veh_net_id)?;
        if obj.kind != EntityKind::Vehicle
            || spawnable_types.get(&obj.shape).is_none()
            || !reg.children_of(veh_net_id).is_empty()
        {
            return None;
        }
        (
            obj.object_id,
            obj.shape.clone(),
            obj.position,
            obj.orientation[6].atan2(obj.orientation[8]),
        )
    };
    attach_spawnable_children_for_object(
        world,
        veh_net_id,
        &shape,
        pos,
        spawnable_types,
        oid,
        now_ms,
    );
    let mut v = VehicleRuntimeState::new_with_defaults(oid, shape, pos, yaw);
    v.parts = dayz_enforce::vehicles::VehiclePartsState::empty(&v.spec);

    let reg = world.registry();
    for &cid in reg.children_of(veh_net_id) {
        if !matches!(world.item_location(cid), Some(CreateLocation::Attachment { .. })) {
            continue;
        }
        if let Some(c) = reg.get(cid) {
            v.parts.attach_part(&v.spec, c.object_id, &c.shape, 1.0);
        }
    }
    if let Some(store) = world_store {
        let _ = store.upsert(PersistedWorldObject {
            object_id: oid,
            kind: WorldObjectKind::Vehicle,
            classname: v.classname.clone(),
            position: pos,
            yaw,
            health01: v.chassis_health01,
            state_flags: 0,
            payload: encode_vehicle_payload(&v),
        });
    }
    Some(v)
}

pub(super) fn seed_creatures_into_world(
    cfg: &DedicatedServerConfig,
    bounds: WorldBounds,
    terrain: Option<&TerrainHeightfield>,
    creature_ai: &mut CreatureAiWorld,
    world: &mut WorldReplicationRuntime,
    creature_by_object_id: &mut HashMap<u64, u64>,
    creature_by_net_id: &mut HashMap<NetId, u64>,
    max_creatures: usize,
    now_ms: u64,
) -> usize {
    let zones = build_creature_spawn_zones(cfg, bounds, terrain, max_creatures);
    spawn_creature_zones_into_world(
        &zones,
        terrain,
        creature_ai,
        world,
        creature_by_object_id,
        creature_by_net_id,
        now_ms,
    )
}

#[allow(clippy::too_many_arguments)]
pub(super) fn seed_wildlife_into_world(
    cfg: &DedicatedServerConfig,
    bounds: WorldBounds,
    terrain: Option<&TerrainHeightfield>,
    creature_ai: &mut CreatureAiWorld,
    world: &mut WorldReplicationRuntime,
    creature_by_object_id: &mut HashMap<u64, u64>,
    creature_by_net_id: &mut HashMap<NetId, u64>,
    max_wildlife: usize,
    now_ms: u64,
) -> usize {
    if max_wildlife == 0 {
        return 0;
    }
    let mut zones = Vec::new();
    let mut budget = max_wildlife;
    let territories_list = cfg.wildlife_territories();
    if !territories_list.is_empty() {
        let per_species = (budget / territories_list.len().max(1)).clamp(2, 12);
        for (name, territories) in territories_list {
            if budget == 0 {
                break;
            }
            let mut species_budget = per_species.min(budget);
            let kind = infer_wildlife_kind(name);
            push_sampled_zones(&mut zones, territories, kind, terrain, 3, 4, &mut species_budget);
            budget -= per_species.min(budget) - species_budget;
        }
    }
    zones.retain(|zone| bounds.contains(zone.center[0], zone.center[2]));
    spawn_creature_zones_into_world(
        &zones,
        terrain,
        creature_ai,
        world,
        creature_by_object_id,
        creature_by_net_id,
        now_ms,
    )
}

/// Rewrites `CreateVehicle(35)` packets emitted by `WorldReplicationRuntime` for `DayZCreature`
/// entities into `.423`-safe `CreateDayZCreature(55)` payloads containing the matching `68B`/`74B`
/// species `.agr` `initialState` (preventing client `0x140B715F4` NULL deref & AABB overflow).
pub(super) fn rewrite_creature_create_packets(
    reliable_packets: &mut [Vec<u8>],
    creature_by_object_id: &HashMap<u64, u64>,
    creature_ai: &CreatureAiWorld,
) {
    if creature_by_object_id.is_empty() {
        return;
    }
    let msg_create_vehicle_u8 = MSG_CREATE_VEHICLE as u8;
    for pkt in reliable_packets {
        if pkt.first().copied() != Some(msg_create_vehicle_u8) {
            continue;
        }
        let Ok(msgs) = decode_message_packet(pkt) else {
            continue;
        };
        if msgs.len() != 1 {
            continue;
        }
        let ReplicationMessage::CreateVehicle(cv) = &msgs[0] else {
            continue;
        };
        let Some(&creature_id) = creature_by_object_id.get(&cv.object_id) else {
            continue;
        };
        let Some(agent) = creature_ai.agent(creature_id) else {
            continue;
        };
        let pos = cv.creation_position.unwrap_or(agent.position);
        let orient = cv
            .creation_orientation
            .unwrap_or_else(|| yaw_to_mat3(agent.yaw_radians));
        let msg = CreateDayZCreatureMsg::minimal_spawn(
            cv.object_id,
            agent.kind.agr_kind(),
            pos,
            orient,
            agent.class_name.as_str(),
        );
        if msg.has_safe_initial_state()
            && let Ok(encoded) = ReplicationMessage::CreateDayZCreature(msg).encode_framed()
        {
            *pkt = encoded;
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn build_vitals_sync_packets(
    object_id: u64,
    owner_dpnid: i32,
    vitals: &PlayerVitals,
    last_health: &mut f32,
    last_blood: &mut f32,
    last_shock: &mut f32,
    last_temp_c: &mut f32,
    out: &mut Vec<Vec<u8>>,
) {
    out.clear();
    let _ = MAX_STAMINA;
    if (vitals.health - *last_health).abs() >= 1.0 || (vitals.health <= 0.0 && *last_health > 0.0) {
        if let Ok(pkt) = ReplicationMessage::ScriptRPC(ScriptRpcMsg::damage_value_sync(
            object_id,
            DAMAGE_VALUE_TYPE_HEALTH,
            (vitals.health / 100.0).clamp(0.0, 1.0),
        ))
        .encode_framed()
        {
            out.push(pkt);
        }
        let (level, is_destroyed) = health_level_0_to_4(vitals.health, 100.0);
        if let Ok(pkt) = ReplicationMessage::UpdatePerson(UpdatePersonMsg {
            vehicle: UpdateVehicleMsg::health_update(object_id, is_destroyed, level, None),
            remote_player: Some(owner_dpnid),
            ..Default::default()
        })
        .encode_framed()
        {
            out.push(pkt);
        }
        *last_health = vitals.health;
    }
    if (vitals.blood - *last_blood).abs() >= 25.0 || (vitals.blood <= 0.0 && *last_blood > 0.0) {
        if let Ok(pkt) = ReplicationMessage::ScriptRPC(ScriptRpcMsg::damage_value_sync(
            object_id,
            DAMAGE_VALUE_TYPE_BLOOD,
            (vitals.blood / 5000.0).clamp(0.0, 1.0),
        ))
        .encode_framed()
        {
            out.push(pkt);
        }
        *last_blood = vitals.blood;
    }
    if (vitals.shock - *last_shock).abs() >= 2.0 {
        let shock_delta = vitals.shock - *last_shock;
        if shock_delta >= 2.0
            && let Ok(pkt) =
                ReplicationMessage::ScriptRPC(ScriptRpcMsg::shock(object_id, shock_delta))
                    .encode_framed()
        {
            out.push(pkt);
        }
        *last_shock = vitals.shock;
    }
    if (vitals.temperature_c - *last_temp_c).abs() >= 0.25 {
        *last_temp_c = vitals.temperature_c;
    }
}

#[cfg(test)]
pub(super) fn encode_virtual_hud_masks(vitals: &PlayerVitals, activity: ActivityLevel) -> [i32; 2] {
    let (health_seriousness, health_tendency) = if vitals.health < 25.0 {
        (3i32, if vitals.bleeding_sources > 0 { 5 } else { 4 })
    } else if vitals.health < 50.0 {
        (2, if vitals.bleeding_sources > 0 { 5 } else { 4 })
    } else if vitals.health < 80.0 {
        (1, if vitals.bleeding_sources > 0 { 4 } else { 1 })
    } else {
        (0, if vitals.bleeding_sources > 0 { 4 } else if vitals.health < 100.0 { 1 } else { 0 })
    };
    let (blood_seriousness, blood_tendency) = if vitals.blood < 3000.0 {
        (3i32, if vitals.bleeding_sources > 0 { 5 } else { 0 })
    } else if vitals.blood < 3500.0 {
        (2, if vitals.bleeding_sources > 0 { 5 } else { 1 })
    } else if vitals.blood < 4000.0 {
        (1, if vitals.bleeding_sources > 0 { 5 } else { 1 })
    } else {
        (0, if vitals.bleeding_sources > 0 { 5 } else if vitals.blood < 5000.0 { 1 } else { 0 })
    };
    let (temp_level, temp_tendency) = if vitals.temperature_c < 34.5 {
        (2i32, 4i32)
    } else if vitals.temperature_c < 35.5 {
        (1, 4)
    } else if vitals.temperature_c > 38.5 {
        (5, 1)
    } else if vitals.temperature_c > 37.5 {
        (4, 1)
    } else {
        (0, 0)
    };
    let energy_seriousness = if vitals.energy < 50.0 {
        3i32
    } else if vitals.energy < 150.0 {
        2
    } else if vitals.energy < 300.0 {
        1
    } else {
        0
    };
    let water_seriousness = if vitals.water < 50.0 {
        3i32
    } else if vitals.water < 150.0 {
        2
    } else if vitals.water < 300.0 {
        1
    } else {
        0
    };
    let metabolic_tendency = match activity {
        ActivityLevel::Sprint => 5i32,
        ActivityLevel::Walk | ActivityLevel::Idle => 4i32,
    };
    let health_bits = ((health_seriousness & 7) << 3) | (health_tendency & 7);
    let blood_bits = ((blood_seriousness & 7) << 3) | (blood_tendency & 7);
    let temp_bits = ((temp_level & 7) << 3) | (temp_tendency & 7);
    let energy_bits = ((energy_seriousness & 7) << 3) | (metabolic_tendency & 7);
    let water_bits = ((water_seriousness & 7) << 3) | (metabolic_tendency & 7);

    let mask0 = (health_bits << 11) | (blood_bits << 17) | (temp_bits << 23);
    let mask1 = energy_bits | (water_bits << 6);
    [mask0, mask1]
}

/// Retail `VirtualHud` encoder using `dayz_enforce::survival::VirtualHudStatus`
/// (exact `<=` `PlayerConstants` thresholds and wire tendencies: `0` steady, `1..=3` up, `4..=6` down).
#[allow(dead_code)]
pub(super) fn encode_virtual_hud_masks_retail(
    vitals: &PlayerVitals,
    stomach: Option<&StomachDigestion>,
    activity: ActivityLevel,
) -> [i32; 2] {
    encode_virtual_hud_masks_with_rates(vitals, stomach, activity, 0.2, 0.3)
}

#[allow(dead_code)]
pub(super) fn encode_virtual_hud_masks_with_rates(
    vitals: &PlayerVitals,
    stomach: Option<&StomachDigestion>,
    activity: ActivityLevel,
    energy_burn_per_sec: f32,
    water_burn_per_sec: f32,
) -> [i32; 2] {
    VirtualHudStatus::from_vitals(
        vitals,
        stomach,
        activity,
        energy_burn_per_sec,
        water_burn_per_sec,
    )
    .to_masks()
}

/// Encode `SJ_STAMINA(23)` (`StaminaHandler.c`): `(f32 stamina, f32 stamina_cap, bool cooldown)`.
pub(super) fn encode_stamina_juncture(
    stamina: f32,
    stamina_cap: f32,
    cooldown: bool,
) -> Option<Vec<u8>> {
    let cap = stamina_cap.clamp(0.0, MAX_STAMINA);
    let clamped_stamina = stamina.clamp(0.0, cap);
    let mut pw = ParamsWriter::with_capacity(16);
    pw.write_float(clamped_stamina).ok()?;
    pw.write_float(cap).ok()?;
    pw.write_bool(cooldown);
    ReplicationMessage::SyncJuncture(SyncJunctureMsg {
        juncture_id: SJ_STAMINA,
        params: pw.into_bytes(),
    })
    .encode_framed()
    .ok()
}

/// Encode `SJ_STAMINA_MISC(24)` (`StaminaHandler.c`): `(f32 depletion_mult, f32 recovery_mult)`.
#[allow(dead_code)]
pub(super) fn encode_stamina_misc_juncture(
    depletion_mult: f32,
    recovery_mult: f32,
) -> Option<Vec<u8>> {
    let mut pw = ParamsWriter::with_capacity(16);
    pw.write_float(depletion_mult).ok()?;
    pw.write_float(recovery_mult).ok()?;
    ReplicationMessage::SyncJuncture(SyncJunctureMsg {
        juncture_id: SJ_STAMINA_MISC,
        params: pw.into_bytes(),
    })
    .encode_framed()
    .ok()
}

#[cfg(test)]
#[allow(clippy::too_many_arguments)]
pub(super) fn build_hud_and_stamina_sync_packets(
    object_id: u64,
    vitals: &PlayerVitals,
    stamina: f32,
    activity: ActivityLevel,
    last_stamina: &mut f32,
    last_hud_masks: &mut [i32; 2],
    out: &mut Vec<Vec<u8>>,
) {
    out.clear();
    if *last_stamina < 0.0 || (stamina - *last_stamina).abs() >= 0.5 {
        let clamped_stamina = stamina.clamp(0.0, MAX_STAMINA);
        if let Some(pkt) = encode_stamina_juncture(clamped_stamina, MAX_STAMINA, clamped_stamina < 15.0) {
            out.push(pkt);
        }
        *last_stamina = stamina;
    }
    let masks = encode_virtual_hud_masks(vitals, activity);
    if masks != *last_hud_masks
        && let Ok(pkt) =
            ReplicationMessage::ScriptRPC(ScriptRpcMsg::sync_display_status(object_id, &masks))
                .encode_framed()
    {
        out.push(pkt);
        *last_hud_masks = masks;
    }
}

/// Emits retail `SJ_STAMINA(23)`, `SJ_STAMINA_MISC(24)`, and `VirtualHud` (`ERPC_SYNC_DISPLAY_STATUS`)
/// packets driven by authoritative `StaminaHandler` and `StomachDigestion` state.
#[allow(dead_code, clippy::too_many_arguments)]
pub(super) fn build_hud_and_stamina_sync_packets_with_handler(
    object_id: u64,
    vitals: &PlayerVitals,
    stomach: Option<&StomachDigestion>,
    stamina_handler: &StaminaHandler,
    activity: ActivityLevel,
    last_stamina: &mut f32,
    last_stamina_cap: &mut f32,
    last_cooldown: &mut bool,
    last_stamina_misc: &mut Option<(f32, f32)>,
    last_hud_masks: &mut [i32; 2],
    out: &mut Vec<Vec<u8>>,
) {
    out.clear();
    let (stamina, stamina_cap, cooldown) = stamina_handler.stamina_sync_params();
    if *last_stamina < 0.0
        || (stamina - *last_stamina).abs() >= 0.5
        || (stamina_cap - *last_stamina_cap).abs() >= 0.5
        || cooldown != *last_cooldown
    {
        if let Some(pkt) = encode_stamina_juncture(stamina, stamina_cap, cooldown) {
            out.push(pkt);
        }
        *last_stamina = stamina;
        *last_stamina_cap = stamina_cap;
        *last_cooldown = cooldown;
    }

    let misc = stamina_handler.stamina_misc_params();
    let misc_changed = match *last_stamina_misc {
        None => true,
        Some((prev_dep, prev_rec)) => {
            (misc.0 - prev_dep).abs() >= 0.01 || (misc.1 - prev_rec).abs() >= 0.01
        }
    };
    if misc_changed && let Some(pkt) = encode_stamina_misc_juncture(misc.0, misc.1) {
        out.push(pkt);
        *last_stamina_misc = Some(misc);
    }

    let masks = encode_virtual_hud_masks_retail(vitals, stomach, activity);
    if masks != *last_hud_masks
        && let Ok(pkt) =
            ReplicationMessage::ScriptRPC(ScriptRpcMsg::sync_display_status(object_id, &masks))
                .encode_framed()
    {
        out.push(pkt);
        *last_hud_masks = masks;
    }
}

#[allow(dead_code, clippy::too_many_arguments)]
pub(super) fn build_hud_and_stamina_sync_packets_with_medical(
    object_id: u64,
    vitals: &PlayerVitals,
    stomach: Option<&StomachDigestion>,
    medical: &MedicalStatusState,
    stamina_handler: &StaminaHandler,
    activity: ActivityLevel,
    last_stamina: &mut f32,
    last_stamina_cap: &mut f32,
    last_cooldown: &mut bool,
    last_stamina_misc: &mut Option<(f32, f32)>,
    last_hud_masks: &mut [i32; 2],
    out: &mut Vec<Vec<u8>>,
) {
    out.clear();
    append_hud_and_stamina_sync_packets_with_medical(
        object_id,
        vitals,
        stomach,
        medical,
        stamina_handler,
        activity,
        last_stamina,
        last_stamina_cap,
        last_cooldown,
        last_stamina_misc,
        last_hud_masks,
        out,
    );
}

#[allow(clippy::too_many_arguments)]
pub(super) fn append_hud_and_stamina_sync_packets_with_medical(
    object_id: u64,
    vitals: &PlayerVitals,
    stomach: Option<&StomachDigestion>,
    medical: &MedicalStatusState,
    stamina_handler: &StaminaHandler,
    activity: ActivityLevel,
    last_stamina: &mut f32,
    last_stamina_cap: &mut f32,
    last_cooldown: &mut bool,
    last_stamina_misc: &mut Option<(f32, f32)>,
    last_hud_masks: &mut [i32; 2],
    out: &mut Vec<Vec<u8>>,
) {
    let (stamina, stamina_cap, cooldown) = stamina_handler.stamina_sync_params();
    if *last_stamina < 0.0
        || (stamina - *last_stamina).abs() >= 0.5
        || (stamina_cap - *last_stamina_cap).abs() >= 0.5
        || cooldown != *last_cooldown
    {
        if let Some(pkt) = encode_stamina_juncture(stamina, stamina_cap, cooldown) {
            out.push(pkt);
        }
        *last_stamina = stamina;
        *last_stamina_cap = stamina_cap;
        *last_cooldown = cooldown;
    }

    let misc = stamina_handler.stamina_misc_params();
    let misc_changed = match *last_stamina_misc {
        None => true,
        Some((prev_dep, prev_rec)) => {
            (misc.0 - prev_dep).abs() >= 0.01 || (misc.1 - prev_rec).abs() >= 0.01
        }
    };
    if misc_changed && let Some(pkt) = encode_stamina_misc_juncture(misc.0, misc.1) {
        out.push(pkt);
        *last_stamina_misc = Some(misc);
    }

    let stuffed = u8::from(stomach.is_some_and(|s| s.stomach_volume > 1200.0));
    let masks = VirtualHudStatus::from_vitals(vitals, stomach, activity, 0.20, 0.25)
        .with_medical_badges(medical, stuffed)
        .to_masks();
    if masks != *last_hud_masks
        && let Ok(pkt) =
            ReplicationMessage::ScriptRPC(ScriptRpcMsg::sync_display_status(object_id, &masks))
                .encode_framed()
    {
        out.push(pkt);
        *last_hud_masks = masks;
    }
}

/// Computes `(health_damage, shock_damage, broken_legs, bleed)` from a vertical fall height (meters)
/// approximating retail `DayZPlayerImplementFallDamage.c` thresholds.
pub(super) fn compute_fall_damage(fall_height: f32) -> (f32, f32, bool, bool) {
    if !fall_height.is_finite() || fall_height < 3.5 {
        return (0.0, 0.0, false, false);
    }
    if fall_height >= 14.0 {
        return (100.0, 100.0, true, true);
    }
    if fall_height < 5.0 {
        let health = ((fall_height - 3.5) / 1.5) * 14.0;
        let shock = health * 1.4;
        return (health, shock, false, false);
    }
    let t = ((fall_height - 5.0) / 9.0).clamp(0.0, 1.0);
    let health = 14.0 + t * 86.0;
    let shock = (health * 1.35).min(95.0);
    (health, shock, true, fall_height >= 7.5)
}

pub(super) fn build_scheduler_from_config(cfg: &DedicatedServerConfig) -> ServerMessageScheduler {
    let rules = cfg
        .messages_config()
        .rules()
        .iter()
        .map(|r| {
            ScheduledMessageRule::from_xml_minutes(
                u64::from(r.delay.unwrap_or(0)),
                u64::from(r.repeat.unwrap_or(0)),
                u64::from(r.deadline.unwrap_or(0)),
                r.on_connect,
                r.shutdown,
                &r.text,
            )
        })
        .collect();
    ServerMessageScheduler::new(rules).with_server_port(cfg.game_port())
}

#[cfg(test)]
mod tests {
    use super::*;
    use dayz_enforce::survival::{STAT_LEVEL_CRITICAL, STAT_LEVEL_GREAT, STAT_LEVEL_HIGH, STAT_LEVEL_LOW, STAT_LEVEL_MEDIUM};
    use dayz_world::replication_wire::{InputU8Sample, NetworkInputData};
    use dayz_world::wire_codec::{ParamsReader, encode_latest_move_pos};

    #[test]
    fn network_and_persisted_positions_respect_both_axes_of_selected_map() {
        let bounds = dayz_world::WorldMapSpec::from_world_name("Island")
            .with_expected_size_m(24000., 4096.)
            .expected_bounds()
            .unwrap();
        for (pos, accepted) in [
            ([20000., 10., 4000.], true),
            ([20000., 10., 4200.], false),
            ([24001., 10., 4000.], false),
        ] {
            assert_eq!(is_valid_persisted_loot_pos(pos, None, bounds), accepted);
            for inline in [true, false] {
                let msg = UpdateNetworkInputActionsMsg {
                    input_data: NetworkInputData {
                        frame_or_timestamp: 10,
                        chunks: vec![NetworkInputChunk {
                            bit_400: inline.then_some(pos),
                            ..Default::default()
                        }],
                    },
                    latest_move: encode_latest_move_pos((!inline).then_some(pos)),
                };
                let window = super::super::input_window::InputWindow::new(&msg, None, None);
                let steps = input_window_steps(&window, None, bounds);
                assert_eq!(steps[0].2.latest_move_pos.is_some(), accepted);
                if !inline && accepted {
                    assert!(
                        dayz_world::wire_codec::decode_latest_move_pos(&msg.latest_move)
                            .unwrap()
                            .is_some()
                    );
                }
            }
        }
    }

    #[test]
    fn input_actions_to_steps_orders_chronologically_and_uses_latest_move_fallback() {
        let msg = UpdateNetworkInputActionsMsg {
            input_data: NetworkInputData {
                frame_or_timestamp: 1050,
                chunks: vec![
                    NetworkInputChunk {
                        chunk_id: 0, // ts = 1050
                        bit_001: Some(vec![InputU8Sample::from_unit_f32(UA_MOVE_FORWARD as i32, 1.0)]),
                        ..Default::default()
                    },
                    NetworkInputChunk {
                        chunk_id: 30, // ts = 1020
                        bit_001: Some(vec![InputU8Sample::from_unit_f32(UA_MOVE_FORWARD as i32, 1.0)]),
                        bit_400: Some([6501.0, 10.0, 2501.0]),
                        ..Default::default()
                    },
                    NetworkInputChunk {
                        chunk_id: 50, // ts = 1000 (<= prev_processed_ts, filtered out)
                        bit_001: Some(vec![InputU8Sample::from_unit_f32(UA_MOVE_BACK as i32, 1.0)]),
                        ..Default::default()
                    },
                ],
            },
            latest_move: encode_latest_move_pos(Some([6502.5, 10.0, 2502.5])),
        };

        let steps = input_actions_to_steps(&msg, Some(1000));
        assert_eq!(steps.len(), 2);
        assert_eq!(steps[0].0, 1020);
        assert!((steps[0].1 - 0.02).abs() < 1e-4);
        assert_eq!(
            steps[0].2.latest_move_pos,
            Some(Vec3::new(6501.0, 10.0, 2501.0))
        );
        assert_eq!(steps[1].0, 1050);
        assert!((steps[1].1 - 0.03).abs() < 1e-4);
        assert_eq!(
            steps[1].2.latest_move_pos,
            Some(Vec3::new(6502.5, 10.0, 2502.5))
        );
    }

    #[test]
    fn input_actions_to_steps_scales_30hz_frame_counter_deltas() {
        let msg = UpdateNetworkInputActionsMsg {
            input_data: NetworkInputData {
                frame_or_timestamp: 103,
                chunks: vec![
                    NetworkInputChunk {
                        chunk_id: 2, // ts = 101 (delta 1 frame from 100)
                        bit_001: Some(vec![InputU8Sample::from_unit_f32(UA_MOVE_FORWARD as i32, 1.0)]),
                        ..Default::default()
                    },
                    NetworkInputChunk {
                        chunk_id: 0, // ts = 103 (delta 2 frames from 101)
                        bit_001: Some(vec![InputU8Sample::from_unit_f32(UA_MOVE_FORWARD as i32, 1.0)]),
                        ..Default::default()
                    },
                ],
            },
            latest_move: encode_latest_move_pos(Some([12476.5, 13.75, 9505.25])),
        };

        let steps = input_actions_to_steps(&msg, Some(100));
        assert_eq!(steps.len(), 2);
        assert_eq!(steps[0].0, 101);
        assert!((steps[0].1 - (1.0 / 30.0)).abs() < 1e-4);
        assert_eq!(steps[1].0, 103);
        assert!((steps[1].1 - (2.0 / 30.0)).abs() < 1e-4);
        assert_eq!(
            steps[1].2.latest_move_pos,
            Some(Vec3::new(12476.5, 13.75, 9505.25))
        );
    }

    #[test]
    fn retail_virtual_hud_thresholds_and_stamina_misc_sync() {
        let mut vitals = PlayerVitals {
            health: 100.0,
            blood: 5000.0,
            energy: 4000.0,
            water: 4000.0,
            ..Default::default()
        };
        let great = encode_virtual_hud_masks_retail(&vitals, None, ActivityLevel::Idle);
        assert_eq!((great[1] >> 3) & 7, STAT_LEVEL_GREAT);
        assert_eq!((great[1] >> 9) & 7, STAT_LEVEL_GREAT);
        // Idle burn => downward arrow (-1 => wire 4)
        assert_eq!(great[1] & 7, 4);

        // Digesting apple => upward tendency arrow (1..=3)
        let mut stomach = StomachDigestion::new();
        stomach.feed(150.0, 125.0, 125.0);
        vitals.energy = 600.0; // <= 800 => MEDIUM (2)
        vitals.water = 250.0; // <= 300 => LOW (3)
        let digesting = encode_virtual_hud_masks_retail(&vitals, Some(&stomach), ActivityLevel::Idle);
        assert_eq!((digesting[1] >> 3) & 7, STAT_LEVEL_MEDIUM);
        assert_eq!((digesting[1] >> 9) & 7, STAT_LEVEL_LOW);
        let energy_tend = digesting[1] & 7;
        let water_tend = (digesting[1] >> 6) & 7;
        assert!((1..=3).contains(&energy_tend), "expected upward arrow, got {energy_tend}");
        assert!((1..=3).contains(&water_tend), "expected upward arrow, got {water_tend}");

        vitals.energy = 0.0;
        vitals.water = 3400.0;
        let edge = encode_virtual_hud_masks_retail(&vitals, None, ActivityLevel::Idle);
        assert_eq!((edge[1] >> 3) & 7, STAT_LEVEL_CRITICAL);
        assert_eq!((edge[1] >> 9) & 7, STAT_LEVEL_HIGH);

        // SJ_STAMINA(23) + SJ_STAMINA_MISC(24)
        let mut handler = StaminaHandler::with_weight_kg(16.0);
        handler.depletion_mult = 1.25;
        handler.recovery_mult = 0.85;
        handler.consume_melee(true);
        let mut out = Vec::new();
        let mut last_stamina = -1.0;
        let mut last_cap = -1.0;
        let mut last_cd = false;
        let mut last_misc = None;
        let mut last_masks = [-1, -1];
        build_hud_and_stamina_sync_packets_with_handler(
            99,
            &vitals,
            Some(&stomach),
            &handler,
            ActivityLevel::Idle,
            &mut last_stamina,
            &mut last_cap,
            &mut last_cd,
            &mut last_misc,
            &mut last_masks,
            &mut out,
        );
        let mut saw_stamina = false;
        let mut saw_misc = false;
        for pkt in out {
            for msg in decode_message_packet(&pkt).unwrap() {
                if let ReplicationMessage::SyncJuncture(sj) = msg {
                    if sj.juncture_id == SJ_STAMINA {
                        let mut pr = ParamsReader::new(&sj.params);
                        let st = pr.read_float().unwrap();
                        let cap = pr.read_float().unwrap();
                        let cd = pr.read_bool().unwrap();
                        assert!((st - handler.stamina).abs() < 1e-4);
                        assert!((cap - handler.stamina_cap).abs() < 1e-4);
                        assert!(cd);
                        saw_stamina = true;
                    } else if sj.juncture_id == SJ_STAMINA_MISC {
                        let mut pr = ParamsReader::new(&sj.params);
                        assert!((pr.read_float().unwrap() - 1.25).abs() < 1e-4);
                        assert!((pr.read_float().unwrap() - 0.85).abs() < 1e-4);
                        saw_misc = true;
                    }
                }
            }
        }
        assert!(saw_stamina && saw_misc);
    }

    #[test]
    fn spawn_ce_world_objects_prevents_double_spawn_and_quarantines_invalid_loot() {
        let dir = std::env::temp_dir().join(format!("dayz_m3_ce_guard_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let mut store = AsyncWorldObjectStore::open(&dir).unwrap();
        // Persist 1 valid DoorState, 1 valid DynamicLoot, and 1 out-of-bounds legacy DynamicLoot
        store
            .upsert(PersistedWorldObject {
                object_id: 1001,
                kind: WorldObjectKind::DoorState,
                classname: "Land_House_1W01".to_owned(),
                position: [12030.0, 6.0, 3530.0],
                yaw: 0.0,
                health01: 1.0,
                state_flags: 0,
                payload: Vec::new(),
            })
            .unwrap();
        store
            .upsert(PersistedWorldObject {
                object_id: 1002,
                kind: WorldObjectKind::DynamicLoot,
                classname: "Apple".to_owned(),
                position: [12031.0, 6.0, 3531.0],
                yaw: 0.0,
                health01: 1.0,
                state_flags: 0,
                payload: Vec::new(),
            })
            .unwrap();
        store
            .upsert(PersistedWorldObject {
                object_id: 1003,
                kind: WorldObjectKind::DynamicLoot,
                classname: "BadOobApple".to_owned(),
                position: [99_999.0, -200.0, 99_999.0],
                yaw: 0.0,
                health01: 1.0,
                state_flags: 0,
                payload: Vec::new(),
            })
            .unwrap();
        store.flush_blocking().unwrap();

        let types_db = TypesDatabase::parse(
            r#"<types><type name="Apple"><nominal>10</nominal><lifetime>3600</lifetime><restock>0</restock><min>5</min><quantmin>-1</quantmin><quantmax>-1</quantmax><cost>100</cost><flags count_in_cargo="0" count_in_hoarder="0" count_in_map="1" count_in_player="0" crafted="0" deloot="0"/><category name="food"/></type></types>"#,
        )
        .unwrap();
        let mut world = WorldReplicationRuntime::new(7, 1000.0).unwrap();
        let (spawned, _) = spawn_ce_world_objects(
            &types_db,
            None,
            &mut world,
            Some(&mut store),
            None,
            false,
            false,
            100,
        );
        // Only the 2 valid persisted objects spawned (not 2 + 256 fallback double-spawn!)
        assert_eq!(spawned, 2);
        // Invalid DynamicLoot (1003) was quarantined, while DoorState (1001) and valid DynamicLoot (1002) remain
        assert_eq!(store.len(), 2);
        assert!(store.snapshot_sorted().iter().any(|o| o.object_id == 1001));
        assert!(store.snapshot_sorted().iter().any(|o| o.object_id == 1002));
        drop(store);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn spawn_ce_world_objects_skips_persisted_door_state_when_wrp_doors_loaded() {
        let dir = std::env::temp_dir().join(format!("dayz_wrp_door_skip_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let mut store = AsyncWorldObjectStore::open(&dir).unwrap();
        store
            .upsert(PersistedWorldObject {
                object_id: 2001,
                kind: WorldObjectKind::DoorState,
                classname: "land_house_1b01_pub".to_owned(),
                position: [12400.0, 10.0, 9500.0],
                yaw: 0.0,
                health01: 1.0,
                state_flags: 1,
                payload: Vec::new(),
            })
            .unwrap();
        store
            .upsert(PersistedWorldObject {
                object_id: 2002,
                kind: WorldObjectKind::DoorState,
                classname: "Land_House_1W01".to_owned(),
                position: [12410.0, 10.0, 9510.0],
                yaw: 0.0,
                health01: 1.0,
                state_flags: 0,
                payload: Vec::new(),
            })
            .unwrap();
        store
            .upsert(PersistedWorldObject {
                object_id: 2003,
                kind: WorldObjectKind::DynamicLoot,
                classname: "Apple".to_owned(),
                position: [12405.0, 10.5, 9505.0],
                yaw: 0.0,
                health01: 1.0,
                state_flags: 0,
                payload: Vec::new(),
            })
            .unwrap();
        store
            .upsert(PersistedWorldObject {
                object_id: 2004,
                kind: WorldObjectKind::Vehicle,
                classname: "OffroadHatchback".to_owned(),
                position: [12420.0, 10.0, 9520.0],
                yaw: 0.0,
                health01: 1.0,
                state_flags: 0,
                payload: Vec::new(),
            })
            .unwrap();
        store.flush_blocking().unwrap();

        let types_db = TypesDatabase::parse(
            r#"<types><type name="Apple"><nominal>10</nominal><lifetime>3600</lifetime><restock>0</restock><min>5</min><quantmin>-1</quantmin><quantmax>-1</quantmax><cost>100</cost><flags count_in_cargo="0" count_in_hoarder="0" count_in_map="1" count_in_player="0" crafted="0" deloot="0"/><category name="food"/></type></types>"#,
        )
        .unwrap();
        let mut world = WorldReplicationRuntime::new(7, 1000.0).unwrap();
        let (spawned, _) = spawn_ce_world_objects(
            &types_db,
            None,
            &mut world,
            Some(&mut store),
            None,
            false,
            true,
            100,
        );
        assert_eq!(spawned, 2, "only DynamicLoot + Vehicle should restore when WRP doors are loaded");
        assert_eq!(
            world
                .registry()
                .iter_active()
                .filter(|o| matches!(o.kind, EntityKind::StaticObject | EntityKind::Building))
                .count(),
            0,
            "persisted DoorState must not spawn duplicate StaticObject/Building entities"
        );
        assert_eq!(
            world
                .registry()
                .iter_active()
                .filter(|o| o.kind == EntityKind::Item && o.shape == "Apple")
                .count(),
            1
        );
        assert_eq!(
            world
                .registry()
                .iter_active()
                .filter(|o| o.kind == EntityKind::Vehicle && o.shape == "OffroadHatchback")
                .count(),
            1
        );
        drop(store);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn fall_damage_thresholds_match_vanilla_curve() {
        assert_eq!(compute_fall_damage(2.0), (0.0, 0.0, false, false));
        assert_eq!(compute_fall_damage(3.49), (0.0, 0.0, false, false));

        let (h_minor, s_minor, legs_minor, bleed_minor) = compute_fall_damage(4.25);
        assert!(h_minor > 0.0 && h_minor < 14.0);
        assert!(s_minor > h_minor);
        assert!(!legs_minor && !bleed_minor);

        let (h_frac, _s_frac, legs_frac, bleed_frac) = compute_fall_damage(6.0);
        assert!(h_frac > 14.0 && h_frac < 50.0);
        assert!(legs_frac && !bleed_frac);

        let (h_sev, _s_sev, legs_sev, bleed_sev) = compute_fall_damage(9.0);
        assert!(h_sev > 40.0 && h_sev < 100.0);
        assert!(legs_sev && bleed_sev);

        assert_eq!(compute_fall_damage(15.0), (100.0, 100.0, true, true));
    }

    #[test]
    fn infected_classname_for_zone_returns_only_retail_130_classes() {
        const VALID_RETAIL_CLASSES: &[&str] = &[
            "ZmbM_SoldierNormal",
            "ZmbM_PatrolNormal_Autumn",
            "ZmbM_PatrolNormal_Flat",
            "ZmbM_usSoldier_normal_Woodland",
            "ZmbM_PatrolNormal_Summer",
            "ZmbM_PolicemanFat",
            "ZmbM_PolicemanSpecForce",
            "ZmbF_PoliceWomanNormal",
            "ZmbM_ParamedicNormal_Blue",
            "ZmbM_ParamedicNormal_Red",
            "ZmbF_ParamedicNormal_Blue",
            "ZmbM_DoctorFat",
            "ZmbM_FirefighterNormal",
            "ZmbM_MechanicSkinny_Blue",
            "ZmbM_MechanicSkinny_Grey",
            "ZmbM_ConstrWorkerNormal_Grey",
            "ZmbM_HeavyIndustryWorker",
            "ZmbM_CitizenASkinny_Brown",
            "ZmbM_CitizenBFat_Blue",
            "ZmbM_Jacket_black",
            "ZmbF_CitizenANormal_Brown",
            "ZmbM_ClerkFat_Grey",
            "ZmbM_HermitSkinny_Beige",
            "ZmbM_FarmerFat_Brown",
            "ZmbM_FishermanOld_Blue",
            "ZmbF_MilkMaidOld_Beige",
            "ZmbF_VillagerOld_Blue",
            "ZmbM_MotobikerFat_Black",
        ];
        for zone in [
            "army",
            "military",
            "police",
            "medic",
            "firefighter",
            "industrial",
            "city",
            "village",
        ] {
            for seq in 0..8 {
                let cls = infected_classname_for_zone(zone, seq);
                assert_ne!(cls, "ZmbM_ConstrWorkerNormal_Blue");
                assert_ne!(cls, "ZmbM_FishermanFat_Blue");
                assert!(
                    VALID_RETAIL_CLASSES.contains(&cls),
                    "unexpected zombie classname {cls} for zone {zone}"
                );
            }
        }
    }
}
