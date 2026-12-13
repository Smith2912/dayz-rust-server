//! Pure-Rust `MissionLifecycle` trait and `VanillaChernarusMission` implementation
//! matching vanilla 1.30 `MissionServer` and `dayzOffline.chernarusplus/init.c`.

use super::{
    config::{ConfigValidationError, WorldDate, WorldInitConfig},
    loadout::{
        DeterministicRng, ItemSlot, ItemValidationError, ItemValidator, LoadoutItem, LoadoutTable,
        RequestedClothing, SeedPolicy, SpawnLoadout,
    },
};
use crate::fast_hash::{FxBuildHasher, FxHashMap};
use crate::player_sim::PlayerEntityState;
use serde::{Deserialize, Serialize};
use std::fmt;

const MAX_UID_LEN: usize = 128;

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Vec3 {
    pub x: f32,
    pub y: f32,
    pub z: f32,
}

impl Vec3 {
    pub const fn new(x: f32, y: f32, z: f32) -> Self {
        Self { x, y, z }
    }

    pub fn is_finite(self) -> bool {
        self.x.is_finite() && self.y.is_finite() && self.z.is_finite()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct PlayerIdentity {
    pub uid: String,
    pub network_id: u64,
    pub name: String,
}

impl PlayerIdentity {
    pub fn new(uid: impl Into<String>, network_id: u64, name: impl Into<String>) -> Self {
        Self {
            uid: uid.into(),
            network_id,
            name: name.into(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum KickReason {
    None,
    ServerExit,
    KickAllAdmin,
    KickAllServer,
    ServerShutdown,
    Other,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub enum PlayerLifecycleState {
    Created,
    Ready,
    Disconnecting {
        remaining_secs: f32,
        kick_reason: KickReason,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CharacterCreateRequest {
    pub identity: PlayerIdentity,
    pub position: Vec3,
    pub yaw: f32,
    pub requested_character_type: Option<String>,
    pub requested_clothing: RequestedClothing,
    pub seed: Option<u64>,
}

impl CharacterCreateRequest {
    pub fn new(identity: PlayerIdentity, position: Vec3, yaw: f32) -> Self {
        Self {
            identity,
            position,
            yaw,
            requested_character_type: None,
            requested_clothing: RequestedClothing::default(),
            seed: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CharacterRecord {
    pub entity_id: u64,
    pub uid: String,
    pub network_id: u64,
    pub name: String,
    pub character_type: String,
    pub position: Vec3,
    pub yaw: f32,
    pub state: PlayerLifecycleState,
    pub is_alive: bool,
    pub is_unconscious: bool,
    pub is_restrained: bool,
    pub personal_light_enabled: bool,
    pub lighting_config: u32,
    pub selected_shirt: String,
    pub selected_pants: String,
    pub selected_shoes: String,
    pub loadout: Option<SpawnLoadout>,
    pub ticks_processed: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MissionInitReport {
    pub world_name: String,
    pub mission_template: String,
    pub ce_initialized_offline: bool,
    pub observed_date: WorldDate,
    pub effective_date: WorldDate,
    pub date_reset_applied: bool,
    pub overcast: f32,
    pub fog: f32,
    pub rain: f32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClientReadyInfo {
    pub uid: String,
    pub personal_light_enabled: bool,
    pub lighting_config: u32,
    pub respawn_mode: u32,
    pub player_list_count: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DisconnectRequest {
    pub identity: PlayerIdentity,
    pub logout_time_secs: Option<u32>,
    pub auth_failed: bool,
    pub kick_reason: KickReason,
}

impl DisconnectRequest {
    pub fn new(identity: PlayerIdentity) -> Self {
        Self {
            identity,
            logout_time_secs: None,
            auth_failed: false,
            kick_reason: KickReason::None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum DisconnectOutcome {
    QueuedLogout {
        uid: String,
        logout_time_secs: u32,
    },
    ImmediateDisconnect {
        uid: String,
        killed_on_disconnect: bool,
        saved_to_hive: bool,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct UpdateSummary {
    pub delta_secs: f32,
    pub total_elapsed_secs: f64,
    pub tick_count: u64,
    pub scheduler_players_ticked: usize,
    pub completed_logouts: Vec<String>,
    pub world_date: WorldDate,
    pub overcast: f32,
    pub fog: f32,
    pub rain: f32,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MissionTelemetry {
    pub initialized: bool,
    pub init_count: u64,
    pub ce_initialized_offline: bool,
    pub date_reset_applied: bool,
    pub initial_date_observed: Option<WorldDate>,
    pub current_date: WorldDate,
    pub weather_overcast: f32,
    pub weather_fog: f32,
    pub weather_rain: f32,
    pub active_players: usize,
    pub ready_players: usize,
    pub disconnecting_players: usize,
    pub total_characters_created: u64,
    pub total_loadouts_equipped: u64,
    pub total_clients_ready: u64,
    pub total_disconnect_requests: u64,
    pub total_clean_disconnects: u64,
    pub total_killed_on_disconnect: u64,
    pub total_invalid_client_selections_rejected: u64,
    pub total_updates: u64,
    pub total_elapsed_secs: f64,
    pub total_scheduler_player_ticks: u64,
    pub last_spawned_uid: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MissionError {
    InvalidConfig(ConfigValidationError),
    InvalidLoadout(ItemValidationError),
    NotInitialized,
    AlreadyInitialized,
    InvalidObservedDate(WorldDate),
    InvalidUid,
    InvalidPosition,
    InvalidTimeslice,
    ServerFull { max_players: usize },
    PlayerAlreadyActive { uid: String },
    PlayerNotFound { uid: String },
    PlayerDisconnecting { uid: String },
    IdentityMismatch { uid: String },
}

impl fmt::Display for MissionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidConfig(e) => write!(f, "{e}"),
            Self::InvalidLoadout(e) => write!(f, "{e}"),
            Self::NotInitialized => write!(f, "mission has not been initialized via on_init"),
            Self::AlreadyInitialized => write!(f, "mission is already initialized"),
            Self::InvalidObservedDate(d) => write!(f, "invalid observed world date: {d:?}"),
            Self::InvalidUid => write!(f, "player UID must be non-empty and <= {MAX_UID_LEN} bytes"),
            Self::InvalidPosition => write!(f, "character position and yaw must be finite"),
            Self::InvalidTimeslice => write!(f, "update timeslice must be finite and >= 0"),
            Self::ServerFull { max_players } => {
                write!(f, "mission player capacity reached ({max_players})")
            }
            Self::PlayerAlreadyActive { uid } => {
                write!(f, "player `{uid}` already has an active character")
            }
            Self::PlayerNotFound { uid } => write!(f, "player `{uid}` not found"),
            Self::PlayerDisconnecting { uid } => {
                write!(f, "player `{uid}` is currently disconnecting")
            }
            Self::IdentityMismatch { uid } => {
                write!(f, "network identity mismatch for player `{uid}`")
            }
        }
    }
}

impl std::error::Error for MissionError {}

impl From<ConfigValidationError> for MissionError {
    fn from(e: ConfigValidationError) -> Self {
        Self::InvalidConfig(e)
    }
}

impl From<ItemValidationError> for MissionError {
    fn from(e: ItemValidationError) -> Self {
        Self::InvalidLoadout(e)
    }
}

/// Pure-Rust vanilla `MissionServer` / `init.c` lifecycle interface.
pub trait MissionLifecycle {
    type Error: std::error::Error;

    fn on_init(&mut self, observed_date: WorldDate) -> Result<MissionInitReport, Self::Error>;

    fn create_character(
        &mut self,
        request: CharacterCreateRequest,
    ) -> Result<CharacterRecord, Self::Error>;

    fn starting_equip_setup(
        &mut self,
        uid: &str,
        clothes_chosen: bool,
    ) -> Result<SpawnLoadout, Self::Error>;

    fn on_client_ready(
        &mut self,
        identity: &PlayerIdentity,
    ) -> Result<ClientReadyInfo, Self::Error>;

    fn on_client_disconnected(
        &mut self,
        request: DisconnectRequest,
    ) -> Result<DisconnectOutcome, Self::Error>;

    fn on_update(&mut self, timeslice_secs: f32) -> Result<UpdateSummary, Self::Error>;
}

#[derive(Debug, Clone)]
pub(crate) struct PlayerEntry {
    pub(crate) record: CharacterRecord,
    pub(crate) rng: DeterministicRng,
    pub(crate) sim: PlayerEntityState,
    pub(crate) sched_pos: usize,
}

/// Pure-Rust vanilla ChernarusPlus 1.30 `MissionServer` implementation.
#[derive(Debug, Clone)]
pub struct VanillaChernarusMission {
    pub(crate) config: WorldInitConfig,
    loadout_table: LoadoutTable,
    pub(crate) validator: ItemValidator,
    seed_policy: SeedPolicy,
    pub(crate) initialized: bool,
    init_count: u64,
    ce_initialized_offline: bool,
    date_reset_applied: bool,
    initial_date_observed: Option<WorldDate>,
    current_date: WorldDate,
    world_secs_accum: f64,
    pub(crate) next_entity_id: u64,
    rng_call_nonce: u64,
    pub(crate) player_slots: Vec<PlayerEntry>,
    pub(crate) uid_to_slot: FxHashMap<Box<str>, u32>,
    last_slot: u32,
    pub(crate) scheduler_order: Vec<u32>,
    scheduler_cursor: usize,
    disconnecting_slots: Vec<u32>,
    respawn_slots: Vec<u32>,
    total_characters_created: u64,
    total_loadouts_equipped: u64,
    total_clients_ready: u64,
    total_disconnect_requests: u64,
    total_clean_disconnects: u64,
    total_killed_on_disconnect: u64,
    total_invalid_client_selections_rejected: u64,
    total_updates: u64,
    total_elapsed_secs: f64,
    total_scheduler_player_ticks: u64,
    pub(crate) last_spawned_uid: Option<String>,
}

#[inline(always)]
fn eq_uid_fast(a: &str, b: &str) -> bool {
    let ab = a.as_bytes();
    let bb = b.as_bytes();
    ab.len() == bb.len()
        && (ab.is_empty() || ab[ab.len() - 1] == bb[bb.len() - 1])
        && ab == bb
}

impl Default for VanillaChernarusMission {
    fn default() -> Self {
        Self::new(WorldInitConfig::chernarus_plus()).expect("vanilla default config is valid")
    }
}

impl VanillaChernarusMission {
    /// Creates a vanilla ChernarusPlus mission with default loadout table, validator,
    /// and deterministic seed policy.
    pub fn new(config: WorldInitConfig) -> Result<Self, MissionError> {
        Self::with_policy(
            config,
            LoadoutTable::vanilla_chernarus(),
            ItemValidator::vanilla_chernarus(),
            SeedPolicy::default(),
        )
    }

    /// Creates a mission with explicit loadout table, item validator, and seed policy.
    pub fn with_policy(
        config: WorldInitConfig,
        loadout_table: LoadoutTable,
        validator: ItemValidator,
        seed_policy: SeedPolicy,
    ) -> Result<Self, MissionError> {
        config.validate()?;
        loadout_table.validate(&validator)?;
        let initial_date = config.time.default_date;
        let prealloc = config.max_players.min(256);
        Ok(Self {
            config,
            loadout_table,
            validator,
            seed_policy,
            initialized: false,
            init_count: 0,
            ce_initialized_offline: false,
            date_reset_applied: false,
            initial_date_observed: None,
            current_date: initial_date,
            world_secs_accum: 0.0,
            next_entity_id: 1,
            rng_call_nonce: 0,
            player_slots: Vec::with_capacity(prealloc),
            uid_to_slot: FxHashMap::with_capacity_and_hasher(prealloc, FxBuildHasher::default()),
            last_slot: 0,
            scheduler_order: Vec::with_capacity(prealloc),
            scheduler_cursor: 0,
            disconnecting_slots: Vec::new(),
            respawn_slots: Vec::new(),
            total_characters_created: 0,
            total_loadouts_equipped: 0,
            total_clients_ready: 0,
            total_disconnect_requests: 0,
            total_clean_disconnects: 0,
            total_killed_on_disconnect: 0,
            total_invalid_client_selections_rejected: 0,
            total_updates: 0,
            total_elapsed_secs: 0.0,
            total_scheduler_player_ticks: 0,
            last_spawned_uid: None,
        })
    }

    #[inline]
    pub(crate) fn player_entry(&self, uid: &str) -> Option<&PlayerEntry> {
        let len = self.player_slots.len();
        let last = self.last_slot as usize;
        if last < len && eq_uid_fast(&self.player_slots[last].record.uid, uid) {
            return Some(&self.player_slots[last]);
        }
        let next = last + 1;
        if next < len && eq_uid_fast(&self.player_slots[next].record.uid, uid) {
            return Some(&self.player_slots[next]);
        }
        let &slot = self.uid_to_slot.get(uid)?;
        self.player_slots.get(slot as usize)
    }

    #[inline]
    pub(crate) fn player_entry_mut(&mut self, uid: &str) -> Option<&mut PlayerEntry> {
        let len = self.player_slots.len();
        let last = self.last_slot as usize;
        if last < len && eq_uid_fast(&self.player_slots[last].record.uid, uid) {
            return Some(&mut self.player_slots[last]);
        }
        let next = last + 1;
        if next < len && eq_uid_fast(&self.player_slots[next].record.uid, uid) {
            self.last_slot = next as u32;
            return Some(&mut self.player_slots[next]);
        }
        let &slot = self.uid_to_slot.get(uid)?;
        self.last_slot = slot;
        self.player_slots.get_mut(slot as usize)
    }

    #[inline]
    pub(crate) fn insert_player_entry(
        &mut self,
        record: CharacterRecord,
        rng: DeterministicRng,
        sim: PlayerEntityState,
    ) {
        let slot = self.player_slots.len() as u32;
        let sched_pos = self.scheduler_order.len();
        self.uid_to_slot
            .insert(record.uid.as_str().into(), slot);
        self.scheduler_order.push(slot);
        self.player_slots.push(PlayerEntry {
            record,
            rng,
            sim,
            sched_pos,
        });
    }

    #[inline]
    pub(crate) fn track_respawn_timer(&mut self, uid: &str) {
        if let Some(&slot) = self.uid_to_slot.get(uid)
            && !self.respawn_slots.contains(&slot)
        {
            self.respawn_slots.push(slot);
        }
    }

    pub fn config(&self) -> &WorldInitConfig {
        &self.config
    }

    pub fn loadout_table(&self) -> &LoadoutTable {
        &self.loadout_table
    }

    pub fn validator(&self) -> &ItemValidator {
        &self.validator
    }

    #[inline]
    pub fn player(&self, uid: &str) -> Option<&CharacterRecord> {
        self.player_entry(uid).map(|p| &p.record)
    }

    #[inline]
    pub fn player_mut(&mut self, uid: &str) -> Option<&mut CharacterRecord> {
        self.player_entry_mut(uid).map(|p| &mut p.record)
    }

    pub fn active_player_uids(&self) -> Vec<String> {
        let mut uids = Vec::with_capacity(self.player_slots.len());
        self.active_player_uids_into(&mut uids);
        uids.sort();
        uids
    }

    /// Fills `out` with active player UIDs, reusing `out`'s existing capacity.
    pub fn active_player_uids_into(&self, out: &mut Vec<String>) {
        out.clear();
        out.extend(self.player_slots.iter().map(|e| e.record.uid.clone()));
    }

    /// Zero-allocation iterator over all active `(uid, CharacterRecord)` pairs.
    #[inline]
    pub fn iter_players(&self) -> impl Iterator<Item = (&str, &CharacterRecord)> {
        self.player_slots
            .iter()
            .map(|entry| (entry.record.uid.as_str(), &entry.record))
    }

    /// Zero-allocation iterator over all active `(uid, CharacterRecord, PlayerEntityState)` tuples.
    #[inline]
    pub fn iter_player_sims(
        &self,
    ) -> impl Iterator<Item = (&str, &CharacterRecord, &PlayerEntityState)> {
        self.player_slots
            .iter()
            .map(|entry| (entry.record.uid.as_str(), &entry.record, &entry.sim))
    }

    /// Number of players currently in `PlayerLifecycleState::Disconnecting`.
    #[inline]
    pub fn disconnecting_count(&self) -> usize {
        self.disconnecting_slots.len()
    }

    /// Cancels a queued logout timer (`LogoutCancelEventTypeID` in `missionServer.c`).
    pub fn cancel_logout(&mut self, uid: &str) -> Result<bool, MissionError> {
        if !self.initialized {
            return Err(MissionError::NotInitialized);
        }
        let Some(&slot) = self.uid_to_slot.get(uid) else {
            return Err(MissionError::PlayerNotFound {
                uid: uid.to_string(),
            });
        };
        let entry = &mut self.player_slots[slot as usize];
        if matches!(entry.record.state, PlayerLifecycleState::Disconnecting { .. }) {
            entry.record.state = PlayerLifecycleState::Ready;
            entry.sim.logout_remaining_secs = None;
            if let Some(pos) = self.disconnecting_slots.iter().position(|&s| s == slot) {
                self.disconnecting_slots.swap_remove(pos);
            }
            Ok(true)
        } else {
            Ok(false)
        }
    }

    /// Returns a snapshot of mission runtime and player telemetry.
    pub fn telemetry(&self) -> MissionTelemetry {
        let mut ready_players = 0usize;
        let mut disconnecting_players = 0usize;
        for entry in &self.player_slots {
            match entry.record.state {
                PlayerLifecycleState::Created => {}
                PlayerLifecycleState::Ready => ready_players += 1,
                PlayerLifecycleState::Disconnecting { .. } => disconnecting_players += 1,
            }
        }
        MissionTelemetry {
            initialized: self.initialized,
            init_count: self.init_count,
            ce_initialized_offline: self.ce_initialized_offline,
            date_reset_applied: self.date_reset_applied,
            initial_date_observed: self.initial_date_observed,
            current_date: self.current_date,
            weather_overcast: self.config.weather.overcast,
            weather_fog: self.config.weather.fog,
            weather_rain: self.config.weather.rain,
            active_players: self.player_slots.len(),
            ready_players,
            disconnecting_players,
            total_characters_created: self.total_characters_created,
            total_loadouts_equipped: self.total_loadouts_equipped,
            total_clients_ready: self.total_clients_ready,
            total_disconnect_requests: self.total_disconnect_requests,
            total_clean_disconnects: self.total_clean_disconnects,
            total_killed_on_disconnect: self.total_killed_on_disconnect,
            total_invalid_client_selections_rejected: self.total_invalid_client_selections_rejected,
            total_updates: self.total_updates,
            total_elapsed_secs: self.total_elapsed_secs,
            total_scheduler_player_ticks: self.total_scheduler_player_ticks,
            last_spawned_uid: self.last_spawned_uid.clone(),
        }
    }

    pub(crate) fn make_player_rng(&mut self, uid: &str, explicit_seed: Option<u64>) -> DeterministicRng {
        self.rng_call_nonce = self.rng_call_nonce.wrapping_add(1);
        if let Some(seed) = explicit_seed {
            return DeterministicRng::from_seed(seed);
        }
        match self.seed_policy {
            SeedPolicy::Fixed(base) => DeterministicRng::from_seed(
                base.wrapping_add(self.rng_call_nonce.wrapping_mul(0x9E37_79B9_7F4A_7C15)),
            ),
            SeedPolicy::PerPlayer { base_seed } => DeterministicRng::from_player_uid(base_seed, uid),
            SeedPolicy::RuntimeRandom => DeterministicRng::from_runtime(self.rng_call_nonce),
        }
    }

    fn remove_player(&mut self, uid: &str) {
        let Some(slot_u32) = self.uid_to_slot.remove(uid) else {
            return;
        };
        let slot = slot_u32 as usize;
        let old_last = (self.player_slots.len() - 1) as u32;
        let removed = self.player_slots.swap_remove(slot);

        // Remove `slot_u32` from active timer lists first (before remapping `old_last -> slot_u32`).
        if let Some(pos) = self.disconnecting_slots.iter().position(|&s| s == slot_u32) {
            self.disconnecting_slots.swap_remove(pos);
        }
        if let Some(pos) = self.respawn_slots.iter().position(|&s| s == slot_u32) {
            self.respawn_slots.swap_remove(pos);
        }

        // If `swap_remove` moved `old_last` into `slot`, update all slot references to `old_last`.
        if slot < self.player_slots.len() {
            let moved_uid = self.player_slots[slot].record.uid.as_str();
            if let Some(slot_ref) = self.uid_to_slot.get_mut(moved_uid) {
                *slot_ref = slot_u32;
            }
            let moved_sched_pos = self.player_slots[slot].sched_pos;
            self.scheduler_order[moved_sched_pos] = slot_u32;
            for s in &mut self.disconnecting_slots {
                if *s == old_last {
                    *s = slot_u32;
                }
            }
            for s in &mut self.respawn_slots {
                if *s == old_last {
                    *s = slot_u32;
                }
            }
        }

        // Remove `removed.sched_pos` from `scheduler_order` (memmove of 4B u32s) preserving round-robin order.
        let pos = removed.sched_pos;
        self.scheduler_order.remove(pos);
        for &s in &self.scheduler_order[pos..] {
            self.player_slots[s as usize].sched_pos -= 1;
        }
        if self.scheduler_order.is_empty() {
            self.scheduler_cursor = 0;
        } else if pos < self.scheduler_cursor {
            self.scheduler_cursor -= 1;
        } else if self.scheduler_cursor >= self.scheduler_order.len() {
            self.scheduler_cursor = 0;
        }
    }
}

fn validate_uid(uid: &str) -> Result<(), MissionError> {
    if uid.is_empty()
        || uid.len() > MAX_UID_LEN
        || uid.bytes().any(|b| b.is_ascii_control())
    {
        return Err(MissionError::InvalidUid);
    }
    Ok(())
}

/// Mirrors `MissionServer::ShouldPlayerBeKilled` in vanilla `missionServer.c`.
fn should_player_be_killed(player: &CharacterRecord, kick_reason: KickReason) -> bool {
    if player.is_unconscious || player.is_restrained {
        !matches!(
            kick_reason,
            KickReason::ServerExit
                | KickReason::KickAllAdmin
                | KickReason::KickAllServer
                | KickReason::ServerShutdown
        )
    } else {
        false
    }
}

impl MissionLifecycle for VanillaChernarusMission {
    type Error = MissionError;

    fn on_init(&mut self, observed_date: WorldDate) -> Result<MissionInitReport, Self::Error> {
        if self.initialized {
            return Err(MissionError::AlreadyInitialized);
        }
        if !observed_date.is_valid() {
            return Err(MissionError::InvalidObservedDate(observed_date));
        }

        let ce_initialized_offline = self.config.ce.hive_enabled && self.config.ce.init_offline;
        let (effective_date, date_reset_applied) = self.config.apply_date_reset(observed_date);

        self.initialized = true;
        self.init_count += 1;
        self.ce_initialized_offline = ce_initialized_offline;
        self.date_reset_applied = date_reset_applied;
        self.initial_date_observed = Some(observed_date);
        self.current_date = effective_date;

        Ok(MissionInitReport {
            world_name: self.config.world_name.clone(),
            mission_template: self.config.mission_template.clone(),
            ce_initialized_offline,
            observed_date,
            effective_date,
            date_reset_applied,
            overcast: self.config.weather.overcast,
            fog: self.config.weather.fog,
            rain: self.config.weather.rain,
        })
    }

    fn create_character(
        &mut self,
        request: CharacterCreateRequest,
    ) -> Result<CharacterRecord, Self::Error> {
        if !self.initialized {
            return Err(MissionError::NotInitialized);
        }
        validate_uid(&request.identity.uid)?;
        if !request.position.is_finite() || !request.yaw.is_finite() {
            return Err(MissionError::InvalidPosition);
        }
        if self.uid_to_slot.contains_key(request.identity.uid.as_str()) {
            return Err(MissionError::PlayerAlreadyActive {
                uid: request.identity.uid,
            });
        }
        if self.player_slots.len() >= self.config.max_players {
            return Err(MissionError::ServerFull {
                max_players: self.config.max_players,
            });
        }

        let mut rng = self.make_player_rng(&request.identity.uid, request.seed);
        let allow_custom = !self.config.disable_respawn_dialog;

        let (character_type, char_rejected) = self.loadout_table.select_character_type(
            request.requested_character_type.as_deref(),
            allow_custom,
            &self.validator,
            &mut rng,
        );
        let (selected_shirt, shirt_rejected) = self.loadout_table.select_clothing_slot(
            ItemSlot::Body,
            &self.loadout_table.shirts,
            request.requested_clothing.body.as_deref(),
            allow_custom,
            &self.validator,
            &mut rng,
        );
        let (selected_pants, pants_rejected) = self.loadout_table.select_clothing_slot(
            ItemSlot::Legs,
            &self.loadout_table.pants,
            request.requested_clothing.legs.as_deref(),
            allow_custom,
            &self.validator,
            &mut rng,
        );
        let (selected_shoes, shoes_rejected) = self.loadout_table.select_clothing_slot(
            ItemSlot::Feet,
            &self.loadout_table.shoes,
            request.requested_clothing.feet.as_deref(),
            allow_custom,
            &self.validator,
            &mut rng,
        );

        let rejected_count = u64::from(char_rejected)
            + u64::from(shirt_rejected)
            + u64::from(pants_rejected)
            + u64::from(shoes_rejected);
        self.total_invalid_client_selections_rejected += rejected_count;

        let entity_id = self.next_entity_id;
        self.next_entity_id += 1;

        let record = CharacterRecord {
            entity_id,
            uid: request.identity.uid,
            network_id: request.identity.network_id,
            name: request.identity.name,
            character_type,
            position: request.position,
            yaw: request.yaw,
            state: PlayerLifecycleState::Created,
            is_alive: true,
            is_unconscious: false,
            is_restrained: false,
            personal_light_enabled: !self.config.disable_personal_light,
            lighting_config: self.config.lighting_config,
            selected_shirt,
            selected_pants,
            selected_shoes,
            loadout: None,
            ticks_processed: 0,
        };

        let sim = PlayerEntityState::from_character_record(&record);
        self.last_spawned_uid = Some(record.uid.clone());
        let stored_record = record.clone();
        self.insert_player_entry(stored_record, rng, sim);
        self.total_characters_created += 1;

        Ok(record)
    }

    fn starting_equip_setup(
        &mut self,
        uid: &str,
        clothes_chosen: bool,
    ) -> Result<SpawnLoadout, Self::Error> {
        if !self.initialized {
            return Err(MissionError::NotInitialized);
        }
        let Some(&slot) = self.uid_to_slot.get(uid) else {
            return Err(MissionError::PlayerNotFound {
                uid: uid.to_string(),
            });
        };
        let entry = &mut self.player_slots[slot as usize];

        let hmin = self.loadout_table.health_min;
        let hmax = self.loadout_table.health_max;
        let rng = &mut entry.rng;

        // Vanilla `init.c`: Body and Legs receive SetRandomHealth(0.45, 0.65); Feet stays full (1.0).
        self.validator
            .validate(ItemSlot::Body, &entry.record.selected_shirt)?;
        let shirt = LoadoutItem {
            slot: ItemSlot::Body,
            classname: entry.record.selected_shirt.clone(),
            health01: rng.next_range_f32(hmin, hmax),
            quickbar_slot: None,
        };

        self.validator
            .validate(ItemSlot::Legs, &entry.record.selected_pants)?;
        let pants = LoadoutItem {
            slot: ItemSlot::Legs,
            classname: entry.record.selected_pants.clone(),
            health01: rng.next_range_f32(hmin, hmax),
            quickbar_slot: None,
        };

        self.validator
            .validate(ItemSlot::Feet, &entry.record.selected_shoes)?;
        let shoes = LoadoutItem {
            slot: ItemSlot::Feet,
            classname: entry.record.selected_shoes.clone(),
            health01: 1.0,
            quickbar_slot: None,
        };

        // Vanilla `init.c`: BandageDressing (quickbar slot 2, full health).
        let bandage_idx = rng.choose_index(self.loadout_table.bandages.len());
        let bandage_str = self.loadout_table.bandages[bandage_idx].as_str();
        self.validator.validate(ItemSlot::Bandage, bandage_str)?;
        let bandage = LoadoutItem {
            slot: ItemSlot::Bandage,
            classname: bandage_str.to_owned(),
            health01: 1.0,
            quickbar_slot: Some(2),
        };

        // Vanilla `init.c`: Chemlight (quickbar slot 1, random health).
        let light_idx = rng.choose_index(self.loadout_table.lights.len());
        let light_str = self.loadout_table.lights[light_idx].as_str();
        self.validator.validate(ItemSlot::Light, light_str)?;
        let light = LoadoutItem {
            slot: ItemSlot::Light,
            classname: light_str.to_owned(),
            health01: rng.next_range_f32(hmin, hmax),
            quickbar_slot: Some(1),
        };

        // Vanilla `init.c`: Apple / Pear / Plum (quickbar slot 3, random health).
        let food_name = self.loadout_table.select_food(rng);
        self.validator.validate(ItemSlot::Food, &food_name)?;
        let food = LoadoutItem {
            slot: ItemSlot::Food,
            classname: food_name,
            health01: rng.next_range_f32(hmin, hmax),
            quickbar_slot: Some(3),
        };

        // Optional drink slot (None by default in vanilla 1.30 ChernarusPlus `init.c`).
        let drink = if !self.loadout_table.drinks.is_empty() {
            let drink_idx = rng.choose_index(self.loadout_table.drinks.len());
            let drink_str = self.loadout_table.drinks[drink_idx].as_str();
            self.validator.validate(ItemSlot::Drink, drink_str)?;
            Some(LoadoutItem {
                slot: ItemSlot::Drink,
                classname: drink_str.to_owned(),
                health01: rng.next_range_f32(hmin, hmax),
                quickbar_slot: None,
            })
        } else {
            None
        };

        let loadout = SpawnLoadout {
            clothes_chosen,
            shirt,
            pants,
            shoes,
            food,
            drink,
            light,
            bandage,
        };
        entry.sim.sync_from_loadout(&loadout);
        entry.record.loadout = Some(loadout.clone());
        self.total_loadouts_equipped += 1;

        Ok(loadout)
    }

    fn on_client_ready(
        &mut self,
        identity: &PlayerIdentity,
    ) -> Result<ClientReadyInfo, Self::Error> {
        if !self.initialized {
            return Err(MissionError::NotInitialized);
        }
        validate_uid(&identity.uid)?;
        let Some(&slot) = self.uid_to_slot.get(identity.uid.as_str()) else {
            return Err(MissionError::PlayerNotFound {
                uid: identity.uid.clone(),
            });
        };
        let entry = &mut self.player_slots[slot as usize];
        if entry.record.network_id != identity.network_id {
            return Err(MissionError::IdentityMismatch {
                uid: identity.uid.clone(),
            });
        }
        if matches!(entry.record.state, PlayerLifecycleState::Disconnecting { .. }) {
            return Err(MissionError::PlayerDisconnecting {
                uid: identity.uid.clone(),
            });
        }

        entry.record.state = PlayerLifecycleState::Ready;
        entry.record.personal_light_enabled = !self.config.disable_personal_light;
        entry.record.lighting_config = self.config.lighting_config;
        let personal_light_enabled = entry.record.personal_light_enabled;
        let lighting_config = entry.record.lighting_config;
        let uid = entry.record.uid.clone();

        self.total_clients_ready += 1;

        Ok(ClientReadyInfo {
            uid,
            personal_light_enabled,
            lighting_config,
            respawn_mode: u32::from(self.config.disable_respawn_dialog),
            player_list_count: self.player_slots.len(),
        })
    }

    fn on_client_disconnected(
        &mut self,
        request: DisconnectRequest,
    ) -> Result<DisconnectOutcome, Self::Error> {
        if !self.initialized {
            return Err(MissionError::NotInitialized);
        }
        validate_uid(&request.identity.uid)?;
        let Some(&slot) = self.uid_to_slot.get(request.identity.uid.as_str()) else {
            return Err(MissionError::PlayerNotFound {
                uid: request.identity.uid.clone(),
            });
        };
        let entry = &mut self.player_slots[slot as usize];
        if entry.record.network_id != request.identity.network_id {
            return Err(MissionError::IdentityMismatch {
                uid: request.identity.uid.clone(),
            });
        }

        self.total_disconnect_requests += 1;
        let logout_secs = request
            .logout_time_secs
            .unwrap_or(self.config.logout_time_secs);

        if self.config.ce.hive_enabled
            && !request.auth_failed
            && entry.record.is_alive
            && logout_secs > 0
        {
            if let PlayerLifecycleState::Disconnecting { remaining_secs, .. } = entry.record.state {
                return Ok(DisconnectOutcome::QueuedLogout {
                    uid: request.identity.uid,
                    logout_time_secs: remaining_secs.ceil().max(0.0) as u32,
                });
            }
            entry.record.state = PlayerLifecycleState::Disconnecting {
                remaining_secs: logout_secs as f32,
                kick_reason: request.kick_reason,
            };
            entry.sim.logout_remaining_secs = Some(logout_secs as f32);
            self.disconnecting_slots.push(slot);
            return Ok(DisconnectOutcome::QueuedLogout {
                uid: request.identity.uid,
                logout_time_secs: logout_secs,
            });
        }

        let killed_on_disconnect = should_player_be_killed(&entry.record, request.kick_reason);
        let saved_to_hive = self.config.ce.hive_enabled && !request.auth_failed;

        if killed_on_disconnect {
            self.total_killed_on_disconnect += 1;
        } else {
            self.total_clean_disconnects += 1;
        }
        self.remove_player(&request.identity.uid);

        Ok(DisconnectOutcome::ImmediateDisconnect {
            uid: request.identity.uid,
            killed_on_disconnect,
            saved_to_hive,
        })
    }

    fn on_update(&mut self, timeslice_secs: f32) -> Result<UpdateSummary, Self::Error> {
        if !self.initialized {
            return Err(MissionError::NotInitialized);
        }
        if !timeslice_secs.is_finite() || timeslice_secs < 0.0 {
            return Err(MissionError::InvalidTimeslice);
        }

        self.total_updates += 1;
        self.total_elapsed_secs += f64::from(timeslice_secs);

        // Vanilla `TickScheduler`: round-robin up to `SCHEDULER_PLAYERS_PER_TICK` players
        // via direct O(1) dense slot indexing (zero hashing or string lookups).
        let active_len = self.scheduler_order.len();
        let to_tick = active_len.min(self.config.scheduler_players_per_tick);
        let mut cursor = self.scheduler_cursor;
        for _ in 0..to_tick {
            if cursor >= active_len {
                cursor = 0;
            }
            let slot = self.scheduler_order[cursor] as usize;
            self.player_slots[slot].record.ticks_processed += 1;
            cursor += 1;
        }
        self.scheduler_cursor = cursor;
        self.total_scheduler_player_ticks += to_tick as u64;

        // Tick active respawn cooldowns in O(active_respawns).
        if !self.respawn_slots.is_empty() {
            let mut i = self.respawn_slots.len();
            while i > 0 {
                i -= 1;
                let slot = self.respawn_slots[i] as usize;
                let sim = &mut self.player_slots[slot].sim;
                if sim.respawn_cooldown_secs > 0.0 {
                    sim.respawn_cooldown_secs = (sim.respawn_cooldown_secs - timeslice_secs).max(0.0);
                }
                if sim.respawn_cooldown_secs <= 0.0 {
                    self.respawn_slots.swap_remove(i);
                }
            }
        }

        // Vanilla `UpdateLogoutPlayers`: decrement active logout timers in O(active_logouts).
        let mut completed_logouts = Vec::new();
        if !self.disconnecting_slots.is_empty() {
            let mut finished: Vec<(String, KickReason)> = Vec::new();
            for &slot in &self.disconnecting_slots {
                let entry = &mut self.player_slots[slot as usize];
                if let Some(rem) = &mut entry.sim.logout_remaining_secs {
                    *rem = (*rem - timeslice_secs).max(0.0);
                }
                if let PlayerLifecycleState::Disconnecting {
                    remaining_secs,
                    kick_reason,
                } = &mut entry.record.state
                {
                    *remaining_secs -= timeslice_secs;
                    if *remaining_secs <= 0.0 {
                        finished.push((entry.record.uid.clone(), *kick_reason));
                    }
                }
            }
            for (uid, kick_reason) in finished {
                if let Some(entry) = self.player_entry(&uid) {
                    if should_player_be_killed(&entry.record, kick_reason) {
                        self.total_killed_on_disconnect += 1;
                    } else {
                        self.total_clean_disconnects += 1;
                    }
                }
                self.remove_player(&uid);
                completed_logouts.push(uid);
            }
        }

        // Advance world time according to day/night acceleration multipliers.
        let accel = if self.current_date.is_daytime() {
            f64::from(self.config.time.day_time_acceleration)
        } else {
            f64::from(self.config.time.day_time_acceleration)
                * f64::from(self.config.time.night_time_acceleration)
        };
        self.world_secs_accum += f64::from(timeslice_secs) * accel;
        if self.world_secs_accum >= 60.0 {
            let whole_minutes = (self.world_secs_accum / 60.0).floor();
            self.world_secs_accum -= whole_minutes * 60.0;
            let mins_u32 = whole_minutes.min(f64::from(u32::MAX)) as u32;
            self.current_date.advance_minutes(mins_u32);
        }

        Ok(UpdateSummary {
            delta_secs: timeslice_secs,
            total_elapsed_secs: self.total_elapsed_secs,
            tick_count: self.total_updates,
            scheduler_players_ticked: to_tick,
            completed_logouts,
            world_date: self.current_date,
            overcast: self.config.weather.overcast,
            fog: self.config.weather.fog,
            rain: self.config.weather.rain,
        })
    }
}
