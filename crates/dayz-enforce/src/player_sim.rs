//! Pure-Rust `.423` authoritative player simulation state (`PlayerEntityState`)
//! integrated with `VanillaChernarusMission` and `players_db::PlayersDbBackend`.

use crate::{
    anti_cheat::{MovementCheckOutcome, MovementStance, MovementValidator},
    fireplace::FoodStageType,
    mission_server::{
        CharacterRecord, DisconnectOutcome, DisconnectRequest, ItemSlot, ItemValidationError,
        ItemValidator, MissionError, MissionLifecycle, PlayerIdentity, PlayerLifecycleState,
        SpawnLoadout, VanillaChernarusMission, Vec3,
    },
    players_db::{
        CharacterBlobV2, DbBatchCommand, LoadBlobOutcome, LookupOutcome, PlayersDbBackend,
        PlayersDbError, normalize_uid,
    },
    survival::{BloodType, MedicalStatusState},
};
use serde::{Deserialize, Serialize};
use std::{f32::consts::PI, fmt};

pub const MAX_INVENTORY_ITEMS: usize = 128;
pub const MAX_SPRINT_SPEED_MPS: f32 = 6.5;
pub const MAX_STEP_TOLERANCE_M: f32 = 1.5;
pub const MAX_WALKABLE_SLOPE_DEGREES: f32 = 45.0;
pub const MAX_BUILDING_FLOOR_ABOVE_TERRAIN_M: f32 = 35.0;
pub const ID_EMOTE_CANCEL: i32 = 0;
pub const ID_EMOTE_SURRENDER: i32 = 61;
const BLOB_PAYLOAD_MAGIC: [u8; 4] = *b"DZP2";
const BLOB_MED2_MAGIC: [u8; 4] = *b"MED2";
const BLOB_MED2_VERSION: u8 = 1;
const BLOB_INV3_MAGIC: [u8; 4] = *b"INV3";
const BLOB_INV3_VERSION: u8 = 1;
const BLOB_INV3_WETNESS_VERSION: u8 = 2;
const BLOB_INV3_MEDICAL_VERSION: u8 = 3;

/// Ground elevation and slope sampled from terrain heightfield at `(x, z)`.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct TerrainSample {
    pub height: f32,
    pub slope_degrees: f32,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TerrainStepOutcome {
    pub base: InputApplyOutcome,
    pub slope_clamped: bool,
    pub ground_height: Option<f32>,
    pub slope_degrees: Option<f32>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[repr(i32)]
pub enum PlayerStance {
    Erect = 0,
    Crouch = 1,
    Prone = 2,
    ErectRaised = 3,
    CrouchRaised = 4,
    ProneRaised = 5,
}

impl PlayerStance {
    pub fn as_i32(self) -> i32 {
        self as i32
    }

    pub fn from_i32(value: i32) -> Option<Self> {
        match value {
            0 => Some(Self::Erect),
            1 => Some(Self::Crouch),
            2 => Some(Self::Prone),
            3 => Some(Self::ErectRaised),
            4 => Some(Self::CrouchRaised),
            5 => Some(Self::ProneRaised),
            _ => None,
        }
    }

    #[inline]
    pub fn speed_multiplier(self) -> f32 {
        match self {
            Self::Erect => 1.0,
            Self::ErectRaised => 0.75,
            Self::Crouch => 0.65,
            Self::CrouchRaised => 0.50,
            Self::Prone | Self::ProneRaised => 0.25,
        }
    }

    #[inline]
    pub const fn is_raised(self) -> bool {
        matches!(
            self,
            Self::ErectRaised | Self::CrouchRaised | Self::ProneRaised
        )
    }

    pub const fn to_raised(self) -> Self {
        match self {
            Self::Erect => Self::ErectRaised,
            Self::Crouch => Self::CrouchRaised,
            Self::Prone => Self::ProneRaised,
            raised => raised,
        }
    }

    pub const fn to_lowered(self) -> Self {
        match self {
            Self::ErectRaised => Self::Erect,
            Self::CrouchRaised => Self::Crouch,
            Self::ProneRaised => Self::Prone,
            lowered => lowered,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct PlayerVitals {
    pub health: f32,
    pub blood: f32,
    pub shock: f32,
    pub energy: f32,
    pub water: f32,
    pub temperature_c: f32,
    pub bleeding_sources: u32,
}

impl Default for PlayerVitals {
    fn default() -> Self {
        Self {
            health: 100.0,
            blood: 5000.0,
            shock: 0.0,
            energy: 600.0,
            water: 600.0,
            temperature_c: 36.5,
            bleeding_sources: 0,
        }
    }
}

impl PlayerVitals {
    #[inline]
    pub fn is_alive(self) -> bool {
        self.health > 0.0 && self.blood > 0.0
    }

    /// Applies health/blood/shock deltas (negative = damage, positive shock = stun)
    /// and returns whether the player is now unconscious.
    pub fn apply_damage(
        &mut self,
        delta_health: f32,
        delta_blood: f32,
        delta_shock: f32,
    ) -> bool {
        if delta_health.is_finite() {
            self.health = (self.health + delta_health).clamp(0.0, 100.0);
        }
        if delta_blood.is_finite() {
            self.blood = (self.blood + delta_blood).clamp(0.0, 5000.0);
        }
        if delta_shock.is_finite() {
            self.shock = (self.shock + delta_shock).clamp(0.0, 100.0);
        }
        self.shock >= 75.0 && self.is_alive()
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct InventoryItemState {
    pub slot: ItemSlot,
    pub classname: String,
    pub health01: f32,
    pub quickbar_slot: Option<u8>,
    #[serde(default)]
    pub wetness01: f32,
    #[serde(default)]
    pub quantity: Option<f32>,
    #[serde(default)]
    pub ammo_count: Option<u16>,
    #[serde(default)]
    pub chambered: bool,
    #[serde(default)]
    pub is_jammed: bool,
    #[serde(default)]
    pub parent_slot_idx: Option<u16>,
}

impl InventoryItemState {
    pub fn basic(
        slot: ItemSlot,
        classname: String,
        health01: f32,
        quickbar_slot: Option<u8>,
    ) -> Self {
        Self {
            slot,
            classname,
            health01,
            quickbar_slot,
            wetness01: 0.0,
            quantity: None,
            ammo_count: None,
            chambered: false,
            is_jammed: false,
            parent_slot_idx: None,
        }
    }
}

/// Authoritative input snapshot mapped from `UpdateNetworkInputActions(9)`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PlayerInputFrame {
    pub timestamp: u32,
    pub forward: f32,
    pub strafe: f32,
    pub turn_yaw_delta: f32,
    pub sprint: bool,
    pub walk: bool,
    pub requested_stance: Option<PlayerStance>,
    pub latest_move_pos: Option<Vec3>,
}

impl PlayerInputFrame {
    pub fn idle(timestamp: u32) -> Self {
        Self {
            timestamp,
            forward: 0.0,
            strafe: 0.0,
            turn_yaw_delta: 0.0,
            sprint: false,
            walk: false,
            requested_stance: None,
            latest_move_pos: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct InputApplyOutcome {
    pub position: Vec3,
    pub velocity: Vec3,
    pub yaw: f32,
    pub stance: PlayerStance,
    pub accepted_latest_move: bool,
    pub ignored_while_incapacitated: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum InventoryCommandOp {
    AddItem {
        slot: ItemSlot,
        classname: String,
        health01: f32,
        quickbar_slot: Option<u8>,
    },
    MoveToSlot {
        classname: String,
        from_slot: ItemSlot,
        to_slot: ItemSlot,
        quickbar_slot: Option<u8>,
    },
    DropItem {
        slot: ItemSlot,
        classname: String,
    },
    SetItemHealth {
        slot: ItemSlot,
        classname: String,
        health01: f32,
    },
    UseConsumable {
        slot: ItemSlot,
        classname: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PlayerSimError {
    Mission(MissionError),
    Db(PlayersDbError),
    Item(ItemValidationError),
    InvalidInput(&'static str),
    StaleTimestamp { received: u32, last: u32 },
    ActionBlocked(&'static str),
    TeleportRejected,
    ItemNotFound,
    InventoryFull { max: usize },
    InvalidBlobPayload(&'static str),
}

impl fmt::Display for PlayerSimError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Mission(e) => write!(f, "{e}"),
            Self::Db(e) => write!(f, "{e}"),
            Self::Item(e) => write!(f, "{e}"),
            Self::InvalidInput(msg) => write!(f, "invalid simulation input: {msg}"),
            Self::StaleTimestamp { received, last } => {
                write!(f, "stale input timestamp {received} <= {last}")
            }
            Self::ActionBlocked(reason) => write!(f, "player action blocked: {reason}"),
            Self::TeleportRejected => write!(f, "latestMove position exceeded max step distance"),
            Self::ItemNotFound => write!(f, "target inventory item not found"),
            Self::InventoryFull { max } => write!(f, "inventory limit reached ({max})"),
            Self::InvalidBlobPayload(msg) => write!(f, "invalid character blob payload: {msg}"),
        }
    }
}

impl std::error::Error for PlayerSimError {}

impl From<MissionError> for PlayerSimError {
    fn from(e: MissionError) -> Self {
        Self::Mission(e)
    }
}

impl From<PlayersDbError> for PlayerSimError {
    fn from(e: PlayersDbError) -> Self {
        Self::Db(e)
    }
}

impl From<ItemValidationError> for PlayerSimError {
    fn from(e: ItemValidationError) -> Self {
        Self::Item(e)
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MultiChunkMoveOutcome {
    pub steps_applied: usize,
    pub total_dt_secs: f32,
    pub final_outcome: InputApplyOutcome,
    pub reconciled_latest_move: bool,
    pub clamped_or_rejected: bool,
    pub clamp_reason: Option<&'static str>,
    pub slope_clamped: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum PersistedItemLocation {
    Attachment {
        slot_id: i32,
    },
    Cargo {
        cargo_idx: u8,
        row: u8,
        col: u8,
        flip: bool,
    },
    ProxyCargo {
        cargo_idx: u8,
        row: u8,
        col: u8,
        flip: bool,
    },
    Hands,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PersistedInventoryItem {
    pub local_id: u32,
    pub parent_local_id: Option<u32>,
    pub classname: String,
    pub location: PersistedItemLocation,
    pub health01: f32,
    #[serde(default)]
    pub wetness01: f32,
    pub quantity: Option<f32>,
    pub ammo_count: Option<u16>,
    pub chambered: bool,
    pub is_jammed: bool,
    pub switched_on: bool,
    pub energy_remaining: Option<f32>,
    #[serde(default)]
    pub donor: Option<BloodType>,
    #[serde(default)]
    pub contaminated: bool,
    #[serde(default)]
    pub food_stage: Option<FoodStageType>,
}

/// Authoritative server-side simulation state for a connected/loaded survivor.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PlayerEntityState {
    pub entity_id: u64,
    pub db_player_id: Option<i64>,
    pub uid: String,
    pub network_id: u64,
    pub character_type: String,
    pub position: Vec3,
    pub velocity: Vec3,
    pub yaw: f32,
    pub stance: PlayerStance,
    pub vitals: PlayerVitals,
    pub is_unconscious: bool,
    pub is_restrained: bool,
    pub is_surrendered: bool,
    pub active_emote_id: Option<i32>,
    pub combat_ready: bool,
    pub respawn_requested: bool,
    pub respawn_cooldown_secs: f32,
    pub logout_remaining_secs: Option<f32>,
    pub last_input_timestamp: u32,
    pub has_input_timestamp: bool,
    pub inventory: Vec<InventoryItemState>,
    pub applied_input_count: u64,
    pub applied_inventory_command_count: u64,
    #[serde(default)]
    pub medical: MedicalStatusState,
    #[serde(default)]
    pub persisted_inventory: Vec<PersistedInventoryItem>,
}

impl PlayerEntityState {
    pub fn from_character_record(record: &CharacterRecord) -> Self {
        let logout_remaining_secs = match record.state {
            PlayerLifecycleState::Disconnecting { remaining_secs, .. } => Some(remaining_secs),
            _ => None,
        };
        let mut state = Self {
            entity_id: record.entity_id,
            db_player_id: None,
            uid: normalize_uid(&record.uid).unwrap_or_else(|_| record.uid.clone()),
            network_id: record.network_id,
            character_type: record.character_type.clone(),
            position: record.position,
            velocity: Vec3::new(0.0, 0.0, 0.0),
            yaw: normalize_yaw(record.yaw),
            stance: PlayerStance::Erect,
            vitals: PlayerVitals {
                health: if record.is_alive { 100.0 } else { 0.0 },
                ..PlayerVitals::default()
            },
            is_unconscious: record.is_unconscious,
            is_restrained: record.is_restrained,
            is_surrendered: false,
            active_emote_id: None,
            combat_ready: false,
            respawn_requested: false,
            respawn_cooldown_secs: 0.0,
            logout_remaining_secs,
            last_input_timestamp: 0,
            has_input_timestamp: false,
            inventory: Vec::new(),
            applied_input_count: 0,
            applied_inventory_command_count: 0,
            medical: MedicalStatusState {
                blood_type: BloodType::from_uid_deterministic(&record.uid),
                ..Default::default()
            },
            persisted_inventory: Vec::new(),
        };
        if let Some(loadout) = &record.loadout {
            state.sync_from_loadout(loadout);
        }
        state
    }

    pub fn sync_from_loadout(&mut self, loadout: &SpawnLoadout) {
        self.inventory = loadout
            .items()
            .map(|item| {
                InventoryItemState::basic(
                    item.slot,
                    item.classname.clone(),
                    item.health01,
                    item.quickbar_slot,
                )
            })
            .collect();
    }

    #[inline]
    pub fn is_alive(&self) -> bool {
        self.vitals.is_alive()
    }

    pub fn apply_damage(
        &mut self,
        delta_health: f32,
        delta_blood: f32,
        delta_shock: f32,
    ) {
        let unconscious = self.vitals.apply_damage(delta_health, delta_blood, delta_shock);
        self.is_unconscious = unconscious;
        if !self.is_alive() || self.is_unconscious {
            self.velocity = Vec3::new(0.0, 0.0, 0.0);
            self.is_surrendered = false;
            self.active_emote_id = None;
            self.combat_ready = false;
        }
    }

    /// Applies an emote/gesture request (`INPUT_UDT_GESTURE(15)` / `SJ_GESTURE_REQUEST(16)`).
    /// Returns `true` if surrender (`ID_EMOTE_SURRENDER`) is active after this transition.
    pub fn apply_gesture(&mut self, gesture_id: i32, cancel_id: i32) -> bool {
        if !self.is_alive() || self.is_unconscious || self.is_restrained {
            self.is_surrendered = false;
            self.active_emote_id = None;
            self.combat_ready = false;
            return false;
        }
        if cancel_id != ID_EMOTE_CANCEL || gesture_id <= ID_EMOTE_CANCEL {
            self.active_emote_id = None;
            self.is_surrendered = false;
            return false;
        }
        self.active_emote_id = Some(gesture_id);
        if gesture_id == ID_EMOTE_SURRENDER {
            self.is_surrendered = true;
            self.combat_ready = false;
            self.stance = self.stance.to_lowered();
        } else {
            self.is_surrendered = false;
        }
        self.is_surrendered
    }

    pub fn set_surrendered(&mut self, surrendered: bool) {
        if surrendered && self.is_alive() && !self.is_unconscious && !self.is_restrained {
            self.is_surrendered = true;
            self.active_emote_id = Some(ID_EMOTE_SURRENDER);
            self.combat_ready = false;
            self.stance = self.stance.to_lowered();
        } else {
            self.clear_surrender();
        }
    }

    pub fn clear_surrender(&mut self) {
        self.is_surrendered = false;
        if self.active_emote_id == Some(ID_EMOTE_SURRENDER) {
            self.active_emote_id = None;
        }
    }

    pub fn set_combat_ready(&mut self, ready: bool) {
        if ready && self.is_alive() && !self.is_unconscious && !self.is_restrained {
            self.clear_surrender();
            self.combat_ready = true;
            self.stance = self.stance.to_raised();
        } else {
            self.combat_ready = false;
            self.stance = self.stance.to_lowered();
        }
    }

    pub fn is_combat_ready(&self) -> bool {
        self.is_alive()
            && !self.is_unconscious
            && !self.is_restrained
            && !self.is_surrendered
            && (self.combat_ready || self.stance.is_raised())
    }

    /// Returns true if the player can execute an unarmed punch or melee attack (raised stance or sprinting).
    pub fn can_melee_attack(&self, sprinting: bool) -> bool {
        self.is_alive()
            && !self.is_unconscious
            && !self.is_restrained
            && !self.is_surrendered
            && (self.combat_ready || self.stance.is_raised() || sprinting)
    }

    /// Applies an input frame (`UpdateNetworkInputActions(9)`), clamping speeds and validating movement.
    #[inline]
    pub fn apply_input(
        &mut self,
        input: &PlayerInputFrame,
        dt_secs: f32,
    ) -> Result<InputApplyOutcome, PlayerSimError> {
        let dt_bits = dt_secs.to_bits();
        let valid_axes = ((dt_bits < 0x7f80_0000) | (dt_bits == 0x8000_0000))
            & ((input.forward.to_bits() & 0x7fff_ffff) < 0x7f80_0000)
            & ((input.strafe.to_bits() & 0x7fff_ffff) < 0x7f80_0000)
            & ((input.turn_yaw_delta.to_bits() & 0x7fff_ffff) < 0x7f80_0000);
        if !valid_axes {
            return Err(apply_input_invalid_err(dt_secs));
        }
        if let Some(pos) = input.latest_move_pos
            && !pos.is_finite()
        {
            return Err(PlayerSimError::InvalidInput("non-finite latest_move_pos"));
        }
        if (self.has_input_timestamp || self.last_input_timestamp > 0)
            && (input.timestamp.wrapping_sub(self.last_input_timestamp) as i32) <= 0
        {
            return Err(PlayerSimError::StaleTimestamp {
                received: input.timestamp,
                last: self.last_input_timestamp,
            });
        }
        self.has_input_timestamp = true;
        self.last_input_timestamp = input.timestamp;

        if !self.is_alive() || self.is_unconscious || self.is_restrained {
            self.velocity = Vec3::new(0.0, 0.0, 0.0);
            self.applied_input_count += 1;
            return Ok(InputApplyOutcome {
                position: self.position,
                velocity: self.velocity,
                yaw: self.yaw,
                stance: self.stance,
                accepted_latest_move: false,
                ignored_while_incapacitated: true,
            });
        }

        if let Some(stance) = input.requested_stance {
            self.stance = stance;
            if stance.is_raised() {
                self.clear_surrender();
                self.combat_ready = true;
            } else {
                self.combat_ready = false;
            }
        }
        if input.sprint && self.is_surrendered {
            self.clear_surrender();
        }
        self.yaw = normalize_yaw(self.yaw + input.turn_yaw_delta.clamp(-PI, PI));

        let fwd = input.forward.clamp(-1.0, 1.0);
        let strf = input.strafe.clamp(-1.0, 1.0);
        let mag_sq = fwd * fwd + strf * strf;
        let (world_vx, world_vz) = if mag_sq > 0.0 {
            let (nx, nz) = if mag_sq > 1.0 {
                let inv_mag = mag_sq.sqrt().recip();
                (strf * inv_mag, fwd * inv_mag)
            } else {
                (strf, fwd)
            };

            let base_speed = if input.sprint {
                MAX_SPRINT_SPEED_MPS
            } else if input.walk {
                2.0
            } else {
                4.2
            };
            let speed = (base_speed * self.stance.speed_multiplier()).min(
                self.medical
                    .movement_limit()
                    .unwrap_or(MAX_SPRINT_SPEED_MPS),
            );
            let (sin_y, cos_y) = self.yaw.sin_cos();
            ((nx * cos_y + nz * sin_y) * speed, (-nx * sin_y + nz * cos_y) * speed)
        } else {
            (0.0, 0.0)
        };
        self.velocity = Vec3::new(world_vx, 0.0, world_vz);

        let mut accepted_latest_move = false;
        if let Some(target_pos) = input.latest_move_pos {
            let dx = target_pos.x - self.position.x;
            let dz = target_pos.z - self.position.z;
            let max_step = self.medical.movement_limit().map_or(
                MAX_SPRINT_SPEED_MPS * dt_secs + MAX_STEP_TOLERANCE_M,
                |limit| limit * dt_secs,
            );
            if dx * dx + dz * dz > max_step * max_step {
                return Err(PlayerSimError::TeleportRejected);
            }
            self.position = target_pos;
            accepted_latest_move = true;
        } else {
            self.position.x += world_vx * dt_secs;
            self.position.z += world_vz * dt_secs;
        }

        self.applied_input_count += 1;
        Ok(InputApplyOutcome {
            position: self.position,
            velocity: self.velocity,
            yaw: self.yaw,
            stance: self.stance,
            accepted_latest_move,
            ignored_while_incapacitated: false,
        })
    }

    /// Terrain-clamped movement step across walk/jog/sprint/crouch/prone speeds.
    ///
    /// Prevents climbing uphill onto slopes steeper than `MAX_WALKABLE_SLOPE_DEGREES`
    /// and clamps `position.y` to the sampled ground elevation.
    pub fn step_movement_with_terrain(
        &mut self,
        input: &PlayerInputFrame,
        dt_secs: f32,
        mut sample_terrain: impl FnMut(f32, f32) -> Option<TerrainSample>,
    ) -> Result<TerrainStepOutcome, PlayerSimError> {
        let prev_pos = self.position;
        let mut base = self.apply_input(input, dt_secs)?;
        if base.ignored_while_incapacitated {
            let ground = sample_terrain(prev_pos.x, prev_pos.z);
            if let Some(s) = ground
                && s.height.is_finite()
            {
                self.position.y = s.height;
                base.position = self.position;
            }
            return Ok(TerrainStepOutcome {
                base,
                slope_clamped: false,
                ground_height: ground.map(|g| g.height),
                slope_degrees: ground.map(|g| g.slope_degrees),
            });
        }

        let Some(candidate) = sample_terrain(self.position.x, self.position.z) else {
            return Ok(TerrainStepOutcome {
                base,
                slope_clamped: false,
                ground_height: None,
                slope_degrees: None,
            });
        };

        let mut slope_clamped = false;
        let mut effective_sample = candidate;
        if candidate.slope_degrees.is_finite()
            && candidate.slope_degrees > MAX_WALKABLE_SLOPE_DEGREES
            && candidate.height.is_finite()
            && candidate.height > prev_pos.y + 0.05
        {
            self.position.x = prev_pos.x;
            self.position.z = prev_pos.z;
            self.velocity = Vec3::new(0.0, 0.0, 0.0);
            base.velocity = self.velocity;
            base.accepted_latest_move = false;
            slope_clamped = true;
            if let Some(prev_sample) = sample_terrain(prev_pos.x, prev_pos.z) {
                effective_sample = prev_sample;
            }
        }

        if effective_sample.height.is_finite() {
            let on_building_floor = if !slope_clamped
                && self.position.y >= effective_sample.height - 0.5
                && self.position.y <= effective_sample.height + MAX_BUILDING_FLOOR_ABOVE_TERRAIN_M
            {
                if base.accepted_latest_move {
                    (self.position.y - prev_pos.y).abs() <= 4.5 + dt_secs * 6.0
                } else {
                    let dx = self.position.x - prev_pos.x;
                    let dz = self.position.z - prev_pos.z;
                    if dx * dx + dz * dz < 0.0001 {
                        true
                    } else {
                        sample_terrain(prev_pos.x, prev_pos.z).is_some_and(|prev_s| {
                            prev_s.height.is_finite() && prev_pos.y >= prev_s.height + 0.5
                        })
                    }
                }
            } else {
                false
            };
            if !on_building_floor {
                self.position.y = effective_sample.height;
            }
        }
        base.position = self.position;

        Ok(TerrainStepOutcome {
            base,
            slope_clamped,
            ground_height: Some(effective_sample.height),
            slope_degrees: Some(effective_sample.slope_degrees),
        })
    }

    /// Integrates a chronological multi-chunk window of `(dt_secs, PlayerInputFrame)` steps
    /// and smoothly reconciles against `latest_move_pos` within `MovementValidator` /
    /// terrain-or-building-floor tolerances (`<= max_step_speed * window_dt + margin`).
    pub fn apply_input_chunks_with_terrain(
        &mut self,
        steps: &[(f32, PlayerInputFrame)],
        latest_move_pos: Option<Vec3>,
        mut validator: Option<&mut MovementValidator>,
        player_id: u64,
        mut sample_terrain: impl FnMut(f32, f32) -> Option<TerrainSample>,
    ) -> Result<MultiChunkMoveOutcome, PlayerSimError> {
        if let Some(pos) = latest_move_pos
            && !pos.is_finite()
        {
            return Err(PlayerSimError::InvalidInput("non-finite latest_move_pos"));
        }

        let pre_window_pos = self.position;
        let mut steps_applied = 0usize;
        let mut total_dt_secs = 0.0f32;
        let mut slope_clamped = false;
        let mut last_sprint = false;
        let mut last_walk = false;
        let mut chunk_latest_move: Option<Vec3> = None;
        let mut final_outcome = InputApplyOutcome {
            position: self.position,
            velocity: self.velocity,
            yaw: self.yaw,
            stance: self.stance,
            accepted_latest_move: false,
            ignored_while_incapacitated: !self.is_alive() || self.is_unconscious || self.is_restrained,
        };

        for (dt_secs, frame) in steps {
            if !dt_secs.is_finite() || *dt_secs < 0.0 {
                return Err(PlayerSimError::InvalidInput("dt_secs must be finite >= 0"));
            }
            if (self.has_input_timestamp || self.last_input_timestamp > 0)
                && (frame.timestamp.wrapping_sub(self.last_input_timestamp) as i32) <= 0
            {
                continue;
            }

            let step_dt = dt_secs.clamp(0.0, 0.25);
            let mut step_frame = frame.clone();
            if let Some(pos) = step_frame.latest_move_pos {
                chunk_latest_move = Some(pos);
            }
            // Clear per-chunk latest_move_pos so all reconciliation flows through the
            // MovementValidator / clamping block below (both single-chunk and multi-chunk).
            step_frame.latest_move_pos = None;
            let step_out = self.step_movement_with_terrain(&step_frame, step_dt, &mut sample_terrain)?;
            steps_applied += 1;
            total_dt_secs += step_dt;
            slope_clamped |= step_out.slope_clamped;
            last_sprint = frame.sprint;
            last_walk = frame.walk;
            final_outcome = step_out.base;
        }

        let target_latest = latest_move_pos.or(chunk_latest_move);
        let mut reconciled_latest_move = false;
        let mut clamped_or_rejected = false;
        let mut clamp_reason: Option<&'static str> = None;

        if let Some(target_pos) = target_latest
            && self.is_alive()
            && !self.is_unconscious
            && !self.is_restrained
        {
            let window_dt = total_dt_secs.max(0.05);
            let ac_stance = MovementStance::from_player_input(self.stance, last_sprint, last_walk);
            let max_speed = ac_stance.max_speed_mps().max(MAX_SPRINT_SPEED_MPS);
            let max_horiz_step = max_speed * 1.25 * window_dt + MAX_STEP_TOLERANCE_M;

            let dx = target_pos.x - pre_window_pos.x;
            let dy = target_pos.y - pre_window_pos.y;
            let dz = target_pos.z - pre_window_pos.z;
            let horiz_dist = dx.hypot(dz);

            let terrain_sample = sample_terrain(target_pos.x, target_pos.z);
            let slope_blocked = terrain_sample.is_some_and(|s| {
                s.slope_degrees.is_finite()
                    && s.slope_degrees > MAX_WALKABLE_SLOPE_DEGREES
                    && s.height.is_finite()
                    && s.height > pre_window_pos.y + 0.05
                    && (target_pos.y - s.height).abs() < 0.75
            });
            let floor_y_valid = terrain_sample.is_none_or(|s| {
                !s.height.is_finite()
                    || (target_pos.y >= s.height - 0.5
                        && target_pos.y <= s.height + MAX_BUILDING_FLOOR_ABOVE_TERRAIN_M)
            });
            let upward_limit = 3.5 + (window_dt * 6.0).min(4.0);
            let vertical_ok = dy <= upward_limit && dy.abs() < 18.0 && floor_y_valid;

            if let Some(mv) = validator.as_deref_mut() {
                if mv.player_state(player_id).is_none() {
                    mv.register_player(
                        player_id,
                        [pre_window_pos.x, pre_window_pos.y, pre_window_pos.z],
                    );
                }
                if horiz_dist <= max_horiz_step && (slope_blocked || !floor_y_valid) {
                    let local_y = sample_terrain(self.position.x, self.position.z)
                        .and_then(|s| s.height.is_finite().then_some(s.height))
                        .unwrap_or(self.position.y);
                    self.position.y = local_y;
                    clamped_or_rejected = true;
                    clamp_reason = Some(if slope_blocked {
                        "steep slope climb blocked"
                    } else {
                        "target position outside terrain/building floor envelope"
                    });
                    mv.register_player(
                        player_id,
                        [self.position.x, self.position.y, self.position.z],
                    );
                } else {
                    match mv.validate_player_step(
                        player_id,
                        [target_pos.x, target_pos.y, target_pos.z],
                        MovementStance::ErectSprint,
                        window_dt,
                    ) {
                        MovementCheckOutcome::Accepted => {
                            if slope_blocked || !floor_y_valid {
                                let local_y = sample_terrain(self.position.x, self.position.z)
                                    .and_then(|s| s.height.is_finite().then_some(s.height))
                                    .unwrap_or(self.position.y);
                                self.position.y = local_y;
                                clamped_or_rejected = true;
                                clamp_reason = Some(if slope_blocked {
                                    "steep slope climb blocked"
                                } else {
                                    "target position outside terrain/building floor envelope"
                                });
                                mv.register_player(
                                    player_id,
                                    [self.position.x, self.position.y, self.position.z],
                                );
                            } else {
                                self.position = target_pos;
                                reconciled_latest_move = true;
                            }
                        }
                        MovementCheckOutcome::Clamped {
                            clamped_pos,
                            reason,
                        } => {
                            // Allow slightly wider slack if multi-chunk integration already reached nearby
                            // within `max_horiz_step`, otherwise enforce clamped position.
                            if horiz_dist <= max_horiz_step
                                && vertical_ok
                                && !slope_blocked
                                && floor_y_valid
                            {
                                self.position = target_pos;
                                reconciled_latest_move = true;
                                mv.register_player(
                                    player_id,
                                    [target_pos.x, target_pos.y, target_pos.z],
                                );
                            } else {
                                let clamped_terrain = sample_terrain(clamped_pos[0], clamped_pos[2]);
                                let safe_y = match clamped_terrain {
                                    Some(s)
                                        if s.height.is_finite()
                                            && (clamped_pos[1] < s.height - 0.5
                                                || clamped_pos[1]
                                                    > s.height
                                                        + MAX_BUILDING_FLOOR_ABOVE_TERRAIN_M) =>
                                    {
                                        s.height
                                    }
                                    _ => clamped_pos[1],
                                };
                                self.position = Vec3::new(clamped_pos[0], safe_y, clamped_pos[2]);
                                clamped_or_rejected = true;
                                clamp_reason = Some(reason);
                            }
                        }
                        MovementCheckOutcome::RejectedDisconnect { reason } => {
                            if target_pos.x.is_finite()
                                && target_pos.y.is_finite()
                                && target_pos.z.is_finite()
                                && floor_y_valid
                                && !slope_blocked
                            {
                                let (step_x, step_z) = if horiz_dist > max_horiz_step && horiz_dist > 1e-6 {
                                    let scale = max_horiz_step / horiz_dist;
                                    (pre_window_pos.x + dx * scale, pre_window_pos.z + dz * scale)
                                } else {
                                    (target_pos.x, target_pos.z)
                                };
                                let raw_y = pre_window_pos.y + dy.clamp(-18.0, upward_limit);
                                let safe_y = match sample_terrain(step_x, step_z) {
                                    Some(s)
                                        if s.height.is_finite()
                                            && (raw_y < s.height - 0.5
                                                || raw_y
                                                    > s.height
                                                        + MAX_BUILDING_FLOOR_ABOVE_TERRAIN_M) =>
                                    {
                                        s.height
                                    }
                                    _ => raw_y,
                                };
                                let stepped = [step_x, safe_y, step_z];
                                self.position = Vec3::new(stepped[0], stepped[1], stepped[2]);
                                mv.register_player(player_id, stepped);
                            } else {
                                mv.register_player(
                                    player_id,
                                    [self.position.x, self.position.y, self.position.z],
                                );
                            }
                            clamped_or_rejected = true;
                            clamp_reason = Some(reason);
                        }
                    }
                }
            } else if horiz_dist <= max_horiz_step && vertical_ok && !slope_blocked {
                self.position = target_pos;
                reconciled_latest_move = true;
            } else {
                clamped_or_rejected = true;
                clamp_reason = Some(if slope_blocked {
                    "steep slope climb blocked"
                } else if !vertical_ok {
                    "vertical step exceeded"
                } else {
                    "horizontal speed exceeds stance limit"
                });
                if horiz_dist > max_horiz_step && horiz_dist > 1e-6 {
                    let scale = max_horiz_step / horiz_dist;
                    self.position.x = pre_window_pos.x + dx * scale;
                    self.position.z = pre_window_pos.z + dz * scale;
                }
                if let Some(s) = sample_terrain(self.position.x, self.position.z)
                    && s.height.is_finite()
                {
                    self.position.y = s.height;
                }
            }

            if let Some(limit) = self.medical.movement_limit() {
                let dx = self.position.x - pre_window_pos.x;
                let dz = self.position.z - pre_window_pos.z;
                let distance = dx.hypot(dz);
                let allowed = limit * total_dt_secs;
                if distance > allowed {
                    self.position.x = pre_window_pos.x + dx * allowed / distance;
                    self.position.z = pre_window_pos.z + dz * allowed / distance;
                    self.position.y = pre_window_pos.y;
                    if let Some(mv) = validator {
                        mv.register_player(
                            player_id,
                            [self.position.x, self.position.y, self.position.z],
                        );
                    }
                    reconciled_latest_move = false;
                    clamped_or_rejected = true;
                    clamp_reason = Some("fracture movement limit");
                }
            }
            final_outcome.position = self.position;
            final_outcome.accepted_latest_move = reconciled_latest_move;
        }

        Ok(MultiChunkMoveOutcome {
            steps_applied,
            total_dt_secs,
            final_outcome,
            reconciled_latest_move,
            clamped_or_rejected,
            clamp_reason,
            slope_clamped,
        })
    }

    pub fn apply_input_chunks(
        &mut self,
        steps: &[(f32, PlayerInputFrame)],
        latest_move_pos: Option<Vec3>,
        validator: Option<&mut MovementValidator>,
        player_id: u64,
    ) -> Result<MultiChunkMoveOutcome, PlayerSimError> {
        self.apply_input_chunks_with_terrain(steps, latest_move_pos, validator, player_id, |_, _| None)
    }

    /// Executes an authoritative inventory mutation (`InventoryCommand(122)`).
    pub fn apply_inventory_command(
        &mut self,
        cmd: InventoryCommandOp,
        validator: &ItemValidator,
    ) -> Result<(), PlayerSimError> {
        if !self.is_alive() || self.is_unconscious || self.is_restrained {
            return Err(PlayerSimError::ActionBlocked(
                "cannot modify inventory while dead, unconscious, or restrained",
            ));
        }

        match cmd {
            InventoryCommandOp::AddItem {
                slot,
                classname,
                health01,
                quickbar_slot,
            } => {
                if self.inventory.len() >= MAX_INVENTORY_ITEMS {
                    return Err(PlayerSimError::InventoryFull {
                        max: MAX_INVENTORY_ITEMS,
                    });
                }
                if !health01.is_finite() || !(0.0..=1.0).contains(&health01) {
                    return Err(PlayerSimError::InvalidInput("health01 out of [0, 1]"));
                }
                validator.validate(slot, &classname)?;
                self.inventory.push(InventoryItemState::basic(
                    slot,
                    classname,
                    health01,
                    quickbar_slot,
                ));
            }
            InventoryCommandOp::MoveToSlot {
                classname,
                from_slot,
                to_slot,
                quickbar_slot,
            } => {
                validator.validate(to_slot, &classname)?;
                let item = self
                    .inventory
                    .iter_mut()
                    .find(|i| i.slot == from_slot && i.classname == classname)
                    .ok_or(PlayerSimError::ItemNotFound)?;
                item.slot = to_slot;
                item.quickbar_slot = quickbar_slot;
            }
            InventoryCommandOp::DropItem { slot, classname } => {
                let idx = self
                    .inventory
                    .iter()
                    .position(|i| i.slot == slot && i.classname == classname)
                    .ok_or(PlayerSimError::ItemNotFound)?;
                self.inventory.remove(idx);
            }
            InventoryCommandOp::SetItemHealth {
                slot,
                classname,
                health01,
            } => {
                if !health01.is_finite() || !(0.0..=1.0).contains(&health01) {
                    return Err(PlayerSimError::InvalidInput("health01 out of [0, 1]"));
                }
                let item = self
                    .inventory
                    .iter_mut()
                    .find(|i| i.slot == slot && i.classname == classname)
                    .ok_or(PlayerSimError::ItemNotFound)?;
                item.health01 = health01;
            }
            InventoryCommandOp::UseConsumable { slot, classname } => {
                let idx = self
                    .inventory
                    .iter()
                    .position(|i| i.slot == slot && i.classname == classname)
                    .ok_or(PlayerSimError::ItemNotFound)?;
                if self.inventory[idx].health01 <= 0.0 {
                    return Err(PlayerSimError::ActionBlocked("cannot consume ruined item"));
                }
                match slot {
                    ItemSlot::Food => {
                        self.vitals.energy = (self.vitals.energy + 120.0).min(5000.0);
                        self.vitals.water = (self.vitals.water + 40.0).min(5000.0);
                    }
                    ItemSlot::Drink => {
                        self.vitals.water = (self.vitals.water + 250.0).min(5000.0);
                    }
                    ItemSlot::Bandage => {
                        self.vitals.bleeding_sources =
                            self.vitals.bleeding_sources.saturating_sub(1);
                    }
                    _ => {
                        return Err(PlayerSimError::ActionBlocked(
                            "item slot is not consumable",
                        ));
                    }
                }
                self.inventory.remove(idx);
            }
        }

        self.applied_inventory_command_count += 1;
        Ok(())
    }

    /// Mirrors `RequestRespawn(131)` / `MissionServer::OnClientRespawnEvent`.
    pub fn request_respawn(&mut self, cooldown_secs: f32) -> Result<(), PlayerSimError> {
        if !cooldown_secs.is_finite() || cooldown_secs < 0.0 {
            return Err(PlayerSimError::InvalidInput(
                "respawn cooldown must be finite >= 0",
            ));
        }
        if self.is_alive() && (self.is_unconscious || self.is_restrained) {
            self.vitals.health = 0.0;
            self.is_unconscious = false;
        }
        if self.is_alive() {
            return Err(PlayerSimError::ActionBlocked(
                "conscious unrestrained player cannot respawn",
            ));
        }
        self.respawn_requested = true;
        self.respawn_cooldown_secs = cooldown_secs;
        self.velocity = Vec3::new(0.0, 0.0, 0.0);
        Ok(())
    }

    /// Advances respawn cooldown and logout timers during server ticks.
    #[inline]
    pub fn tick(&mut self, dt_secs: f32) {
        if (self.respawn_cooldown_secs <= 0.0 && self.logout_remaining_secs.is_none())
            || !dt_secs.is_finite()
            || dt_secs < 0.0
        {
            return;
        }
        if self.respawn_cooldown_secs > 0.0 {
            self.respawn_cooldown_secs = (self.respawn_cooldown_secs - dt_secs).max(0.0);
        }
        if let Some(rem) = &mut self.logout_remaining_secs {
            *rem = (*rem - dt_secs).max(0.0);
        }
    }

    /// Serializes `PlayerEntityState` into a `.423` `CharacterBlobV2` (`version=2`, 14B header, `scriptVersion` in `0x64..=0x6A`).
    pub fn to_blob_v2(&self, script_version: u32) -> Result<CharacterBlobV2, PlayerSimError> {
        let mut payload = Vec::with_capacity(self.estimated_blob_v2_payload_len());
        self.encode_blob_v2_payload_into(&mut payload)?;
        Ok(CharacterBlobV2::new(script_version, payload)?)
    }

    /// Serializes `PlayerEntityState` directly into a complete `.423` `CharacterBlobV2` wire
    /// buffer (`version=2` + 12B `engine_header` + 4B `scriptVersion` + payload) in a single pass
    /// with zero intermediate `Vec` allocation.
    pub fn encode_blob_v2_into(
        &self,
        script_version: u32,
        out: &mut Vec<u8>,
    ) -> Result<(), PlayerSimError> {
        use crate::players_db::{
            BLOB_VERSION_V2, MAX_CHARACTER_BLOB_BYTES, SCRIPT_VERSION_MAX, SCRIPT_VERSION_MIN,
        };
        if !(SCRIPT_VERSION_MIN..=SCRIPT_VERSION_MAX).contains(&script_version) {
            return Err(PlayersDbError::ScriptVersionOutOfRange { script_version }.into());
        }
        out.clear();
        let est = CharacterBlobV2::MIN_ENCODED_LEN + self.estimated_blob_v2_payload_len();
        if out.capacity() < est {
            out.reserve(est - out.capacity());
        }
        out.extend_from_slice(&BLOB_VERSION_V2.to_le_bytes());
        out.extend_from_slice(&[0u8; 12]);
        out.extend_from_slice(&script_version.to_le_bytes());
        self.encode_blob_v2_payload_into(out)?;
        if out.len() > MAX_CHARACTER_BLOB_BYTES {
            return Err(PlayersDbError::BlobTooLarge {
                len: out.len(),
                max: MAX_CHARACTER_BLOB_BYTES,
            }
            .into());
        }
        Ok(())
    }

    #[inline]
    fn estimated_blob_v2_payload_len(&self) -> usize {
        160 + self.character_type.len()
            + self.inventory.len() * 44
            + self.persisted_inventory.len() * 48
    }

    fn encode_blob_v2_payload_into(&self, payload: &mut Vec<u8>) -> Result<(), PlayerSimError> {
        if self.inventory.len() > MAX_INVENTORY_ITEMS {
            return Err(PlayerSimError::InventoryFull {
                max: MAX_INVENTORY_ITEMS,
            });
        }
        payload.extend_from_slice(&BLOB_PAYLOAD_MAGIC);
        write_str(payload, &self.character_type)?;
        payload.extend_from_slice(&self.position.x.to_le_bytes());
        payload.extend_from_slice(&self.position.y.to_le_bytes());
        payload.extend_from_slice(&self.position.z.to_le_bytes());
        payload.extend_from_slice(&self.yaw.to_le_bytes());
        payload.push(self.stance.as_i32() as u8);
        payload.push(u8::from(self.is_unconscious));
        payload.push(u8::from(self.is_restrained));
        payload.extend_from_slice(&self.vitals.health.to_le_bytes());
        payload.extend_from_slice(&self.vitals.blood.to_le_bytes());
        payload.extend_from_slice(&self.vitals.shock.to_le_bytes());
        payload.extend_from_slice(&self.vitals.energy.to_le_bytes());
        payload.extend_from_slice(&self.vitals.water.to_le_bytes());
        payload.extend_from_slice(&self.vitals.temperature_c.to_le_bytes());
        payload.extend_from_slice(&self.vitals.bleeding_sources.to_le_bytes());
        payload.extend_from_slice(&(self.inventory.len() as u16).to_le_bytes());
        for item in &self.inventory {
            payload.push(slot_to_u8(item.slot));
            write_str(payload, &item.classname)?;
            payload.extend_from_slice(&item.health01.to_le_bytes());
            payload.push(item.quickbar_slot.unwrap_or(u8::MAX));
        }

        // Backward-compatible `MED2` trailing section (v2 medical, disease, blood type,
        // broken legs, restraints, clothing wetness, and extended inventory metadata).
        payload.extend_from_slice(&BLOB_MED2_MAGIC);
        payload.push(BLOB_MED2_VERSION);
        payload.push(self.medical.blood_type.as_u8());
        payload.extend_from_slice(&self.medical.cholera_level.to_le_bytes());
        payload.extend_from_slice(&self.medical.salmonella_level.to_le_bytes());
        payload.extend_from_slice(&self.medical.influenza_level.to_le_bytes());
        payload.push(self.medical.wound_infection_stage);
        payload.extend_from_slice(&self.medical.wound_infection_timer_s.to_le_bytes());
        payload.push(u8::from(self.medical.kuru_active));
        payload.extend_from_slice(&self.medical.chemical_poisoning_level.to_le_bytes());
        payload.extend_from_slice(&self.medical.antibiotic_secs_remaining.to_le_bytes());
        payload.extend_from_slice(&self.medical.charcoal_secs_remaining.to_le_bytes());
        payload.extend_from_slice(&self.medical.vitamin_secs_remaining.to_le_bytes());
        payload.extend_from_slice(&self.medical.painkiller_secs_remaining.to_le_bytes());
        payload.push(self.medical.broken_legs_state);
        payload.extend_from_slice(&self.medical.splint_recovery_secs.to_le_bytes());
        write_str(
            payload,
            self.medical.restraint_classname.as_deref().unwrap_or(""),
        )?;
        payload.extend_from_slice(&self.medical.clothing_wetness01.to_le_bytes());
        payload.extend_from_slice(&self.medical.clothing_insulation.to_le_bytes());
        payload.extend_from_slice(&self.medical.clothing_durability01.to_le_bytes());
        payload.extend_from_slice(&(self.inventory.len() as u16).to_le_bytes());
        for item in &self.inventory {
            payload.extend_from_slice(&item.wetness01.to_le_bytes());
            let qty_enc = item.quantity.unwrap_or(-1.0);
            payload.extend_from_slice(&qty_enc.to_le_bytes());
            payload.extend_from_slice(&item.ammo_count.unwrap_or(u16::MAX).to_le_bytes());
            payload.push(u8::from(item.chambered));
            payload.push(u8::from(item.is_jammed));
            payload.extend_from_slice(&item.parent_slot_idx.unwrap_or(u16::MAX).to_le_bytes());
        }
        if !self.persisted_inventory.is_empty() {
            if self.persisted_inventory.len() > MAX_INVENTORY_ITEMS {
                return Err(PlayerSimError::InventoryFull {
                    max: MAX_INVENTORY_ITEMS,
                });
            }
            payload.extend_from_slice(&BLOB_INV3_MAGIC);
            // Use the oldest layout that can represent all item state.
            let medical = self.persisted_inventory.iter().any(|i| {
                i.donor.is_some() || i.contaminated || i.food_stage.is_some()
            });
            let wet = medical || self.persisted_inventory.iter().any(|i| i.wetness01 != 0.0);
            payload.push(if medical {
                BLOB_INV3_MEDICAL_VERSION
            } else if wet {
                BLOB_INV3_WETNESS_VERSION
            } else {
                BLOB_INV3_VERSION
            });
            payload.extend_from_slice(&(self.persisted_inventory.len() as u16).to_le_bytes());
            for item in &self.persisted_inventory {
                payload.extend_from_slice(&item.local_id.to_le_bytes());
                payload.extend_from_slice(&item.parent_local_id.unwrap_or(0).to_le_bytes());
                write_str(payload, &item.classname)?;
                match item.location {
                    PersistedItemLocation::Attachment { slot_id } => {
                        payload.push(0);
                        payload.extend_from_slice(&slot_id.to_le_bytes());
                    }
                    PersistedItemLocation::Cargo {
                        cargo_idx,
                        row,
                        col,
                        flip,
                    } => {
                        payload.push(1);
                        payload.push(cargo_idx);
                        payload.push(row);
                        payload.push(col);
                        payload.push(u8::from(flip));
                    }
                    PersistedItemLocation::ProxyCargo {
                        cargo_idx,
                        row,
                        col,
                        flip,
                    } => {
                        payload.push(2);
                        payload.push(cargo_idx);
                        payload.push(row);
                        payload.push(col);
                        payload.push(u8::from(flip));
                    }
                    PersistedItemLocation::Hands => {
                        payload.push(3);
                    }
                }
                payload.extend_from_slice(&item.health01.to_le_bytes());
                payload.extend_from_slice(&item.quantity.unwrap_or(-1.0).to_le_bytes());
                payload.extend_from_slice(&item.ammo_count.unwrap_or(u16::MAX).to_le_bytes());
                payload.push(u8::from(item.chambered));
                payload.push(u8::from(item.is_jammed));
                payload.push(u8::from(item.switched_on));
                payload.extend_from_slice(&item.energy_remaining.unwrap_or(-1.0).to_le_bytes());
                if medical {
                    payload.push(item.donor.map_or(u8::MAX, BloodType::as_u8));
                    // Bit 0 is contamination. Bits 1..3 encode the food stage.
                    let stage = item.food_stage.unwrap_or(FoodStageType::None) as u8;
                    payload.push((stage << 1) | u8::from(item.contaminated));
                }
                if wet {
                    if !(0.0..=1.0).contains(&item.wetness01) {
                        return Err(PlayerSimError::InvalidBlobPayload(
                            "invalid inventory wetness",
                        ));
                    }
                    payload.extend_from_slice(&item.wetness01.to_le_bytes());
                }
            }
        }
        Ok(())
    }

    /// Reconstructs `PlayerEntityState` from a persisted `.423` `CharacterBlobV2`.
    pub fn from_blob_v2(
        entity_id: u64,
        db_player_id: i64,
        uid: &str,
        network_id: u64,
        blob: &CharacterBlobV2,
    ) -> Result<Self, PlayerSimError> {
        let norm_uid = normalize_uid(uid)?;
        let buf = &blob.payload;
        if buf.get(0..4) != Some(&BLOB_PAYLOAD_MAGIC) {
            return Err(PlayerSimError::InvalidBlobPayload("missing DZP2 magic"));
        }
        let mut pos = 4usize;
        let character_type = read_str(buf, &mut pos)?;
        let px = read_f32(buf, &mut pos)?;
        let py = read_f32(buf, &mut pos)?;
        let pz = read_f32(buf, &mut pos)?;
        let yaw = read_f32(buf, &mut pos)?;
        let stance_u8 = read_u8(buf, &mut pos)?;
        let stance = PlayerStance::from_i32(i32::from(stance_u8))
            .ok_or(PlayerSimError::InvalidBlobPayload("invalid stance"))?;
        let is_unconscious = read_u8(buf, &mut pos)? != 0;
        let is_restrained = read_u8(buf, &mut pos)? != 0;
        let health = read_f32(buf, &mut pos)?;
        let blood = read_f32(buf, &mut pos)?;
        let shock = read_f32(buf, &mut pos)?;
        let energy = read_f32(buf, &mut pos)?;
        let water = read_f32(buf, &mut pos)?;
        let temperature_c = read_f32(buf, &mut pos)?;
        let bleeding_sources = read_u32(buf, &mut pos)?;
        let inv_count = usize::from(read_u16(buf, &mut pos)?);
        if inv_count > MAX_INVENTORY_ITEMS {
            return Err(PlayerSimError::InvalidBlobPayload("inventory count overflow"));
        }
        let mut inventory = Vec::with_capacity(inv_count);
        for _ in 0..inv_count {
            let slot = u8_to_slot(read_u8(buf, &mut pos)?)?;
            let classname = read_str(buf, &mut pos)?;
            let health01 = read_f32(buf, &mut pos)?;
            let qb = read_u8(buf, &mut pos)?;
            inventory.push(InventoryItemState::basic(
                slot,
                classname,
                health01,
                if qb == u8::MAX { None } else { Some(qb) },
            ));
        }
        let mut medical = MedicalStatusState {
            blood_type: BloodType::from_uid_deterministic(&norm_uid),
            ..Default::default()
        };
        let mut persisted_inventory = Vec::new();
        if pos < buf.len() {
            if buf.get(pos..pos + 4) != Some(&BLOB_MED2_MAGIC) {
                return Err(PlayerSimError::InvalidBlobPayload("trailing payload bytes"));
            }
            pos += 4;
            let ext_ver = read_u8(buf, &mut pos)?;
            if ext_ver != BLOB_MED2_VERSION {
                return Err(PlayerSimError::InvalidBlobPayload("unsupported MED2 version"));
            }
            medical.blood_type =
                BloodType::from_u8(read_u8(buf, &mut pos)?).unwrap_or(medical.blood_type);
            medical.cholera_level = read_f32(buf, &mut pos)?;
            medical.salmonella_level = read_f32(buf, &mut pos)?;
            medical.influenza_level = read_f32(buf, &mut pos)?;
            medical.wound_infection_stage = read_u8(buf, &mut pos)?;
            medical.wound_infection_timer_s = read_f32(buf, &mut pos)?;
            medical.kuru_active = read_u8(buf, &mut pos)? != 0;
            medical.chemical_poisoning_level = read_f32(buf, &mut pos)?;
            medical.antibiotic_secs_remaining = read_f32(buf, &mut pos)?;
            medical.charcoal_secs_remaining = read_f32(buf, &mut pos)?;
            medical.vitamin_secs_remaining = read_f32(buf, &mut pos)?;
            medical.painkiller_secs_remaining = read_f32(buf, &mut pos)?;
            medical.broken_legs_state = read_u8(buf, &mut pos)?;
            medical.splint_recovery_secs = read_f32(buf, &mut pos)?;
            let restraint = read_str(buf, &mut pos)?;
            medical.restraint_classname = if restraint.is_empty() {
                None
            } else {
                Some(restraint)
            };
            medical.clothing_wetness01 = read_f32(buf, &mut pos)?;
            medical.clothing_insulation = read_f32(buf, &mut pos)?;
            medical.clothing_durability01 = read_f32(buf, &mut pos)?;
            let ext_inv_count = usize::from(read_u16(buf, &mut pos)?);
            if ext_inv_count != inventory.len() {
                return Err(PlayerSimError::InvalidBlobPayload(
                    "MED2 inventory count mismatch",
                ));
            }
            for item in &mut inventory {
                item.wetness01 = read_f32(buf, &mut pos)?;
                let qty_raw = read_f32(buf, &mut pos)?;
                item.quantity = if qty_raw >= 0.0 { Some(qty_raw) } else { None };
                let ammo_raw = read_u16(buf, &mut pos)?;
                item.ammo_count = if ammo_raw == u16::MAX {
                    None
                } else {
                    Some(ammo_raw)
                };
                item.chambered = read_u8(buf, &mut pos)? != 0;
                item.is_jammed = read_u8(buf, &mut pos)? != 0;
                let parent_raw = read_u16(buf, &mut pos)?;
                item.parent_slot_idx = if parent_raw == u16::MAX {
                    None
                } else {
                    Some(parent_raw)
                };
            }
            if pos < buf.len() {
                if buf.get(pos..pos + 4) != Some(&BLOB_INV3_MAGIC) {
                    return Err(PlayerSimError::InvalidBlobPayload("trailing MED2 bytes"));
                }
                pos += 4;
                let inv3_ver = read_u8(buf, &mut pos)?;
                if !(BLOB_INV3_VERSION..=BLOB_INV3_MEDICAL_VERSION).contains(&inv3_ver) {
                    return Err(PlayerSimError::InvalidBlobPayload("unsupported INV3 version"));
                }
                let inv3_count = usize::from(read_u16(buf, &mut pos)?);
                if inv3_count > MAX_INVENTORY_ITEMS {
                    return Err(PlayerSimError::InvalidBlobPayload("INV3 inventory count overflow"));
                }
                // Early player-system builds also used v2 for the longer medical
                // layout. Prefer main's wetness layout and require a complete read.
                persisted_inventory = match read_inv3_items(buf, pos, inv3_count, inv3_ver) {
                    Err(err) if inv3_ver == BLOB_INV3_WETNESS_VERSION => {
                        read_inv3_items(buf, pos, inv3_count, BLOB_INV3_MEDICAL_VERSION)
                            .map_err(|_| err)?
                    }
                    result => result?,
                };
            }
        }

        Ok(Self {
            entity_id,
            db_player_id: Some(db_player_id),
            uid: norm_uid,
            network_id,
            character_type,
            position: Vec3::new(px, py, pz),
            velocity: Vec3::new(0.0, 0.0, 0.0),
            yaw: normalize_yaw(yaw),
            stance,
            vitals: PlayerVitals {
                health,
                blood,
                shock,
                energy,
                water,
                temperature_c,
                bleeding_sources,
            },
            is_unconscious,
            is_restrained,
            is_surrendered: false,
            active_emote_id: None,
            combat_ready: stance.is_raised(),
            respawn_requested: false,
            respawn_cooldown_secs: 0.0,
            logout_remaining_secs: None,
            last_input_timestamp: 0,
            has_input_timestamp: false,
            inventory,
            applied_input_count: 0,
            applied_inventory_command_count: 0,
            medical,
            persisted_inventory,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum DbLoadPlayerResult {
    LoadedExisting {
        db_id: i64,
        lookup_status: u8,
        record: Box<CharacterRecord>,
        sim: Box<PlayerEntityState>,
    },
    FreshSpawnRequired {
        db_id: i64,
        lookup_status: u8,
    },
}

impl VanillaChernarusMission {
    /// Returns the authoritative simulation state for an active player, if present.
    #[inline]
    pub fn player_sim(&self, uid: &str) -> Option<&PlayerEntityState> {
        self.player_entry(uid).map(|p| &p.sim)
    }

    /// Mutable access to an active player's simulation state.
    #[inline]
    pub fn player_sim_mut(&mut self, uid: &str) -> Option<&mut PlayerEntityState> {
        self.player_entry_mut(uid).map(|p| &mut p.sim)
    }

    /// Applies an authoritative client input frame and syncs `CharacterRecord` pose.
    #[inline]
    pub fn apply_player_input(
        &mut self,
        uid: &str,
        input: &PlayerInputFrame,
        dt_secs: f32,
    ) -> Result<InputApplyOutcome, PlayerSimError> {
        if !self.initialized {
            return Err(PlayerSimError::Mission(MissionError::NotInitialized));
        }
        let entry = self
            .player_entry_mut(uid)
            .ok_or_else(|| MissionError::PlayerNotFound {
                uid: uid.to_string(),
            })?;
        let outcome = entry.sim.apply_input(input, dt_secs)?;
        entry.record.position = entry.sim.position;
        entry.record.yaw = entry.sim.yaw;
        Ok(outcome)
    }

    /// Applies a terrain-clamped input frame and syncs `CharacterRecord` pose.
    pub fn apply_player_input_with_terrain(
        &mut self,
        uid: &str,
        input: &PlayerInputFrame,
        dt_secs: f32,
        sample_terrain: impl FnMut(f32, f32) -> Option<TerrainSample>,
    ) -> Result<TerrainStepOutcome, PlayerSimError> {
        if !self.initialized {
            return Err(PlayerSimError::Mission(MissionError::NotInitialized));
        }
        let entry = self
            .player_entry_mut(uid)
            .ok_or_else(|| MissionError::PlayerNotFound {
                uid: uid.to_string(),
            })?;
        let outcome = entry
            .sim
            .step_movement_with_terrain(input, dt_secs, sample_terrain)?;
        entry.record.position = entry.sim.position;
        entry.record.yaw = entry.sim.yaw;
        Ok(outcome)
    }

    /// Integrates a multi-chunk `UpdateNetworkInputActions(9)` window with `latest_move_pos`
    /// reconciliation and syncs `CharacterRecord` pose.
    pub fn apply_player_input_chunks_with_terrain(
        &mut self,
        uid: &str,
        steps: &[(f32, PlayerInputFrame)],
        latest_move_pos: Option<Vec3>,
        validator: Option<&mut MovementValidator>,
        player_id: u64,
        sample_terrain: impl FnMut(f32, f32) -> Option<TerrainSample>,
    ) -> Result<MultiChunkMoveOutcome, PlayerSimError> {
        if !self.initialized {
            return Err(PlayerSimError::Mission(MissionError::NotInitialized));
        }
        let entry = self
            .player_entry_mut(uid)
            .ok_or_else(|| MissionError::PlayerNotFound {
                uid: uid.to_string(),
            })?;
        let outcome = entry.sim.apply_input_chunks_with_terrain(
            steps,
            latest_move_pos,
            validator,
            player_id,
            sample_terrain,
        )?;
        entry.record.position = entry.sim.position;
        entry.record.yaw = entry.sim.yaw;
        Ok(outcome)
    }

    /// Applies a validated inventory command (`InventoryCommand(122)`) on an active player.
    pub fn apply_inventory_command(
        &mut self,
        uid: &str,
        cmd: InventoryCommandOp,
    ) -> Result<(), PlayerSimError> {
        if !self.initialized {
            return Err(PlayerSimError::Mission(MissionError::NotInitialized));
        }
        let Some(&slot) = self.uid_to_slot.get(uid) else {
            return Err(MissionError::PlayerNotFound {
                uid: uid.to_string(),
            }
            .into());
        };
        let validator = &self.validator;
        let entry = &mut self.player_slots[slot as usize];
        entry.sim.apply_inventory_command(cmd, validator)
    }

    /// Processes a client respawn request (`RequestRespawn(131)`), synchronizing record alive/unconscious flags.
    pub fn request_player_respawn(
        &mut self,
        uid: &str,
        cooldown_secs: f32,
    ) -> Result<(), PlayerSimError> {
        if !self.initialized {
            return Err(PlayerSimError::Mission(MissionError::NotInitialized));
        }
        let entry = self
            .player_entry_mut(uid)
            .ok_or_else(|| MissionError::PlayerNotFound {
                uid: uid.to_string(),
            })?;
        entry.sim.request_respawn(cooldown_secs)?;
        entry.record.is_alive = entry.sim.is_alive();
        entry.record.is_unconscious = entry.sim.is_unconscious;
        if cooldown_secs > 0.0 {
            self.track_respawn_timer(uid);
        }
        Ok(())
    }

    /// Saves or kills the player's row in `players.db` according to `is_alive()`.
    pub fn save_player_to_db(
        &mut self,
        uid: &str,
        db: &mut dyn PlayersDbBackend,
        script_version: u32,
    ) -> Result<i64, PlayerSimError> {
        if !self.initialized {
            return Err(PlayerSimError::Mission(MissionError::NotInitialized));
        }
        let entry = self
            .player_entry_mut(uid)
            .ok_or_else(|| MissionError::PlayerNotFound {
                uid: uid.to_string(),
            })?;
        let db_id = match entry.sim.db_player_id {
            Some(id) => id,
            None => {
                let id = db.lookup_or_create_by_uid(&entry.sim.uid)?.id();
                entry.sim.db_player_id = Some(id);
                id
            }
        };
        if entry.sim.is_alive() {
            let mut bytes = Vec::new();
            entry.sim.encode_blob_v2_into(script_version, &mut bytes)?;
            db.save_player(db_id, &bytes)?;
        } else {
            db.kill_player(db_id)?;
        }
        Ok(db_id)
    }

    /// Looks up `identity.uid` in `players.db`, loading and activating any existing alive character.
    pub fn load_player_from_db(
        &mut self,
        identity: PlayerIdentity,
        db: &mut dyn PlayersDbBackend,
    ) -> Result<DbLoadPlayerResult, PlayerSimError> {
        if !self.initialized {
            return Err(PlayerSimError::Mission(MissionError::NotInitialized));
        }
        if self.uid_to_slot.contains_key(identity.uid.as_str()) {
            return Err(PlayerSimError::Mission(MissionError::PlayerAlreadyActive {
                uid: identity.uid,
            }));
        }
        let lookup = db.lookup_or_create_by_uid(&identity.uid)?;
        let db_id = lookup.id();
        let lookup_status = lookup.status_code();

        if !matches!(lookup, LookupOutcome::AliveExisting { .. }) {
            return Ok(DbLoadPlayerResult::FreshSpawnRequired {
                db_id,
                lookup_status,
            });
        }

        let LoadBlobOutcome::Loaded { data } = db.load_blob(db_id)? else {
            return Ok(DbLoadPlayerResult::FreshSpawnRequired {
                db_id,
                lookup_status,
            });
        };

        let blob = CharacterBlobV2::parse(&data)?;
        let entity_id = self.next_entity_id;
        self.next_entity_id += 1;

        let sim = PlayerEntityState::from_blob_v2(
            entity_id,
            db_id,
            &identity.uid,
            identity.network_id,
            &blob,
        )?;

        let find_slot = |slot: ItemSlot, fallback: &str| -> String {
            sim.inventory
                .iter()
                .find(|i| i.slot == slot)
                .map_or_else(|| fallback.to_string(), |i| i.classname.clone())
        };

        let record = CharacterRecord {
            entity_id,
            uid: identity.uid,
            network_id: identity.network_id,
            name: identity.name,
            character_type: sim.character_type.clone(),
            position: sim.position,
            yaw: sim.yaw,
            state: PlayerLifecycleState::Created,
            is_alive: sim.is_alive(),
            is_unconscious: sim.is_unconscious,
            is_restrained: sim.is_restrained,
            personal_light_enabled: !self.config.disable_personal_light,
            lighting_config: self.config.lighting_config,
            selected_shirt: find_slot(ItemSlot::Body, ""),
            selected_pants: find_slot(ItemSlot::Legs, ""),
            selected_shoes: find_slot(ItemSlot::Feet, ""),
            loadout: None,
            ticks_processed: 0,
        };

        let rng = self.make_player_rng(&record.uid, None);
        self.last_spawned_uid = Some(record.uid.clone());
        self.insert_player_entry(record.clone(), rng, sim.clone());

        Ok(DbLoadPlayerResult::LoadedExisting {
            db_id,
            lookup_status,
            record: Box::new(record),
            sim: Box::new(sim),
        })
    }

    /// Executes `on_client_disconnected` and persists/kills immediately if disconnect completed synchronously.
    pub fn disconnect_and_persist(
        &mut self,
        request: DisconnectRequest,
        db: &mut dyn PlayersDbBackend,
        script_version: u32,
    ) -> Result<DisconnectOutcome, PlayerSimError> {
        let pre_snapshot = self
            .player_entry(&request.identity.uid)
            .map(|p| p.sim.clone());
        let outcome = self.on_client_disconnected(request)?;

        if let DisconnectOutcome::ImmediateDisconnect {
            killed_on_disconnect,
            saved_to_hive,
            ..
        } = &outcome
            && *saved_to_hive
            && let Some(mut sim) = pre_snapshot
        {
            let db_id = match sim.db_player_id {
                Some(id) => id,
                None => db.lookup_or_create_by_uid(&sim.uid)?.id(),
            };
            if *killed_on_disconnect || !sim.is_alive() {
                db.kill_player(db_id)?;
            } else {
                sim.db_player_id = Some(db_id);
                let mut blob = Vec::new();
                sim.encode_blob_v2_into(script_version, &mut blob)?;
                db.save_player(db_id, &blob)?;
            }
        }
        Ok(outcome)
    }

    /// Builds a `DbBatchCommand` (`Save` or `Kill`) for an active player (`0x1408FB9F0`).
    pub fn build_db_batch_for_player(
        &self,
        uid: &str,
        script_version: u32,
    ) -> Result<DbBatchCommand, PlayerSimError> {
        let entry = self
            .player_entry(uid)
            .ok_or_else(|| MissionError::PlayerNotFound {
                uid: uid.to_string(),
            })?;
        let db_id = entry
            .sim
            .db_player_id
            .ok_or(PlayerSimError::InvalidInput("player has no db_player_id"))?;
        let player_id = i32::try_from(db_id)
            .map_err(|_| PlayersDbError::InvalidPlayerId { id: db_id })?;
        if entry.sim.is_alive() && !entry.record.is_unconscious && !entry.record.is_restrained {
            let mut data = Vec::new();
            entry.sim.encode_blob_v2_into(script_version, &mut data)?;
            Ok(DbBatchCommand::Save { player_id, data })
        } else {
            Ok(DbBatchCommand::Kill { player_id })
        }
    }

    /// Builds a periodic autosave `DbBatchCommand` preserving alive unconscious/restrained players.
    pub fn build_db_autosave_for_player(
        &self,
        uid: &str,
        script_version: u32,
    ) -> Result<DbBatchCommand, PlayerSimError> {
        let entry = self
            .player_entry(uid)
            .ok_or_else(|| MissionError::PlayerNotFound {
                uid: uid.to_string(),
            })?;
        let db_id = entry
            .sim
            .db_player_id
            .ok_or(PlayerSimError::InvalidInput("player has no db_player_id"))?;
        let player_id = i32::try_from(db_id)
            .map_err(|_| PlayersDbError::InvalidPlayerId { id: db_id })?;
        if entry.sim.is_alive() {
            let mut data = Vec::new();
            entry.sim.encode_blob_v2_into(script_version, &mut data)?;
            Ok(DbBatchCommand::Save { player_id, data })
        } else {
            Ok(DbBatchCommand::Kill { player_id })
        }
    }
}

#[cold]
#[inline(never)]
fn apply_input_invalid_err(dt_secs: f32) -> PlayerSimError {
    if !dt_secs.is_finite() || dt_secs < 0.0 {
        PlayerSimError::InvalidInput("dt_secs must be finite >= 0")
    } else {
        PlayerSimError::InvalidInput("non-finite movement axis")
    }
}

#[cold]
#[inline(never)]
fn normalize_yaw_slow(yaw: f32) -> f32 {
    const TAU: f32 = 2.0 * PI;
    if !yaw.is_finite() {
        return 0.0;
    }
    let mut y = (yaw + PI).rem_euclid(TAU) - PI;
    if y <= -PI {
        y += TAU;
    }
    y
}

#[inline]
fn normalize_yaw(yaw: f32) -> f32 {
    const TAU: f32 = 2.0 * PI;
    if yaw > -PI && yaw <= PI {
        return yaw;
    }
    if yaw > PI && yaw <= 3.0 * PI {
        return yaw - TAU;
    }
    if yaw > -3.0 * PI && yaw <= -PI {
        return yaw + TAU;
    }
    normalize_yaw_slow(yaw)
}

fn slot_to_u8(slot: ItemSlot) -> u8 {
    u8::try_from(slot.index()).unwrap_or(0)
}

fn u8_to_slot(v: u8) -> Result<ItemSlot, PlayerSimError> {
    match v {
        0 => Ok(ItemSlot::Character),
        1 => Ok(ItemSlot::Body),
        2 => Ok(ItemSlot::Legs),
        3 => Ok(ItemSlot::Feet),
        4 => Ok(ItemSlot::Food),
        5 => Ok(ItemSlot::Drink),
        6 => Ok(ItemSlot::Light),
        7 => Ok(ItemSlot::Bandage),
        8 => Ok(ItemSlot::Shoulder),
        9 => Ok(ItemSlot::Melee),
        10 => Ok(ItemSlot::Headgear),
        11 => Ok(ItemSlot::Mask),
        12 => Ok(ItemSlot::Eyewear),
        13 => Ok(ItemSlot::Gloves),
        14 => Ok(ItemSlot::Armband),
        15 => Ok(ItemSlot::Vest),
        16 => Ok(ItemSlot::Back),
        17 => Ok(ItemSlot::Hips),
        18 => Ok(ItemSlot::Hands),
        _ => Err(PlayerSimError::InvalidBlobPayload("invalid item slot tag")),
    }
}

fn write_str(out: &mut Vec<u8>, s: &str) -> Result<(), PlayerSimError> {
    let len = u16::try_from(s.len())
        .map_err(|_| PlayerSimError::InvalidBlobPayload("string exceeds u16"))?;
    out.extend_from_slice(&len.to_le_bytes());
    out.extend_from_slice(s.as_bytes());
    Ok(())
}

fn read_inv3_items(
    buf: &[u8],
    mut pos: usize,
    inv3_count: usize,
    inv3_ver: u8,
) -> Result<Vec<PersistedInventoryItem>, PlayerSimError> {
    let mut persisted_inventory = Vec::with_capacity(inv3_count);
    for _ in 0..inv3_count {
        let local_id = read_u32(buf, &mut pos)?;
        let parent_raw = read_u32(buf, &mut pos)?;
        let parent_local_id = (parent_raw != 0).then_some(parent_raw);
        let classname = read_str(buf, &mut pos)?;
        let loc_kind = read_u8(buf, &mut pos)?;
        let location = match loc_kind {
            0 => PersistedItemLocation::Attachment {
                slot_id: read_u32(buf, &mut pos)? as i32,
            },
            1 => PersistedItemLocation::Cargo {
                cargo_idx: read_u8(buf, &mut pos)?,
                row: read_u8(buf, &mut pos)?,
                col: read_u8(buf, &mut pos)?,
                flip: read_u8(buf, &mut pos)? != 0,
            },
            2 => PersistedItemLocation::ProxyCargo {
                cargo_idx: read_u8(buf, &mut pos)?,
                row: read_u8(buf, &mut pos)?,
                col: read_u8(buf, &mut pos)?,
                flip: read_u8(buf, &mut pos)? != 0,
            },
            3 => PersistedItemLocation::Hands,
            _ => {
                return Err(PlayerSimError::InvalidBlobPayload(
                    "invalid INV3 item location",
                ));
            }
        };
        let health01 = read_f32(buf, &mut pos)?;
        let qty_raw = read_f32(buf, &mut pos)?;
        let quantity = (qty_raw >= 0.0).then_some(qty_raw);
        let ammo_raw = read_u16(buf, &mut pos)?;
        let ammo_count = (ammo_raw != u16::MAX).then_some(ammo_raw);
        let chambered = read_u8(buf, &mut pos)? != 0;
        let is_jammed = read_u8(buf, &mut pos)? != 0;
        let switched_on = read_u8(buf, &mut pos)? != 0;
        let energy_raw = read_f32(buf, &mut pos)?;
        let energy_remaining = (energy_raw >= 0.0).then_some(energy_raw);
        let (donor, contaminated, food_stage) = if inv3_ver == BLOB_INV3_MEDICAL_VERSION {
            let donor = match read_u8(buf, &mut pos)? {
                u8::MAX => None,
                n => Some(
                    BloodType::from_u8(n)
                        .ok_or(PlayerSimError::InvalidBlobPayload("invalid donor"))?,
                ),
            };
            let flags = read_u8(buf, &mut pos)?;
            let food_stage = match flags >> 1 {
                0 => None,
                1 => Some(FoodStageType::Raw),
                2 => Some(FoodStageType::Baked),
                3 => Some(FoodStageType::Boiled),
                4 => Some(FoodStageType::Dried),
                5 => Some(FoodStageType::Burned),
                6 => Some(FoodStageType::Rotten),
                _ => return Err(PlayerSimError::InvalidBlobPayload("invalid food stage")),
            };
            (donor, flags & 1 != 0, food_stage)
        } else {
            (None, false, None)
        };
        let wetness01 = if inv3_ver >= BLOB_INV3_WETNESS_VERSION {
            let wet = read_f32(buf, &mut pos)?;
            if !(0.0..=1.0).contains(&wet) {
                return Err(PlayerSimError::InvalidBlobPayload(
                    "invalid inventory wetness",
                ));
            }
            wet
        } else {
            0.0
        };
        persisted_inventory.push(PersistedInventoryItem {
            donor,
            contaminated,
            food_stage,
            wetness01,
            local_id,
            parent_local_id,
            classname,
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
    if pos != buf.len() {
        return Err(PlayerSimError::InvalidBlobPayload("trailing INV3 bytes"));
    }
    Ok(persisted_inventory)
}

fn read_u8(buf: &[u8], pos: &mut usize) -> Result<u8, PlayerSimError> {
    let b = *buf
        .get(*pos)
        .ok_or(PlayerSimError::InvalidBlobPayload("unexpected EOF"))?;
    *pos += 1;
    Ok(b)
}

fn read_u16(buf: &[u8], pos: &mut usize) -> Result<u16, PlayerSimError> {
    let arr: [u8; 2] = buf
        .get(*pos..*pos + 2)
        .and_then(|s| s.try_into().ok())
        .ok_or(PlayerSimError::InvalidBlobPayload("unexpected EOF"))?;
    *pos += 2;
    Ok(u16::from_le_bytes(arr))
}

fn read_u32(buf: &[u8], pos: &mut usize) -> Result<u32, PlayerSimError> {
    let arr: [u8; 4] = buf
        .get(*pos..*pos + 4)
        .and_then(|s| s.try_into().ok())
        .ok_or(PlayerSimError::InvalidBlobPayload("unexpected EOF"))?;
    *pos += 4;
    Ok(u32::from_le_bytes(arr))
}

fn read_f32(buf: &[u8], pos: &mut usize) -> Result<f32, PlayerSimError> {
    let v = f32::from_le_bytes(read_u32(buf, pos)?.to_le_bytes());
    if !v.is_finite() {
        return Err(PlayerSimError::InvalidBlobPayload("non-finite float"));
    }
    Ok(v)
}

fn read_str(buf: &[u8], pos: &mut usize) -> Result<String, PlayerSimError> {
    let len = usize::from(read_u16(buf, pos)?);
    let slice = buf
        .get(*pos..*pos + len)
        .ok_or(PlayerSimError::InvalidBlobPayload("truncated string"))?;
    *pos += len;
    std::str::from_utf8(slice)
        .map(|s| s.to_string())
        .map_err(|_| PlayerSimError::InvalidBlobPayload("invalid utf-8 string"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        anti_cheat::AntiCheatPolicy,
        mission_server::{CharacterCreateRequest, VanillaChernarusMission, WorldDate},
    };

    fn make_test_player() -> PlayerEntityState {
        let mut mission = VanillaChernarusMission::default();
        mission.on_init(WorldDate::new(2026, 9, 20, 12, 0)).unwrap();
        let identity = PlayerIdentity::new("uid-sim-test", 101, "Survivor");
        mission
            .create_character(CharacterCreateRequest::new(
                identity.clone(),
                Vec3::new(6500.0, 10.0, 2500.0),
                0.0,
            ))
            .unwrap();
        mission.on_client_ready(&identity).unwrap();
        mission.player_sim(&identity.uid).unwrap().clone()
    }

    #[test]
    fn broken_legs_limit_input_and_authoritative_reconciliation() {
        let mut sim = make_test_player();
        sim.medical.inflict_leg_fracture();
        let mut frame = PlayerInputFrame::idle(1);
        frame.sprint = true;
        frame.forward = 1.0;
        let start = sim.position;
        let out = sim
            .apply_input_chunks_with_terrain(
                &[(0.2, frame)],
                Some(Vec3::new(start.x + 1.0, start.y, start.z)),
                None,
                1,
                |_, _| None,
            )
            .unwrap();
        assert!(out.clamped_or_rejected);
        assert!((sim.position.x - start.x).abs() < 0.15);
        assert!(sim.velocity.z <= 0.7);
        assert!(sim.medical.apply_splint());
        assert_eq!(sim.medical.movement_limit(), Some(2.0));
    }

    #[test]
    fn multi_chunk_integration_and_latest_move_reconciliation_prevent_drift_and_preserve_building_floors() {
        let mut sim = make_test_player();
        let mut validator = MovementValidator::new(AntiCheatPolicy::default());
        validator.register_player(1, [sim.position.x, sim.position.y, sim.position.z]);

        // 4 sequential 25ms sprint chunks (total 100ms) + building upper-floor latest_move_pos
        let steps: Vec<(f32, PlayerInputFrame)> = (1..=4)
            .map(|i| {
                (
                    0.025,
                    PlayerInputFrame {
                        timestamp: i * 25,
                        forward: 1.0,
                        strafe: 0.0,
                        turn_yaw_delta: 0.0,
                        sprint: true,
                        walk: false,
                        requested_stance: Some(PlayerStance::Erect),
                        latest_move_pos: None,
                    },
                )
            })
            .collect();

        // Client moved ~0.68m forward onto a 2nd-story building floor (+3.2m above terrain 10.0m)
        let target = Vec3::new(6500.0, 13.2, 2500.68);
        let out = sim
            .apply_input_chunks_with_terrain(
                &steps,
                Some(target),
                Some(&mut validator),
                1,
                |_x, _z| {
                    Some(TerrainSample {
                        height: 10.0,
                        slope_degrees: 2.0,
                    })
                },
            )
            .unwrap();
        assert_eq!(out.steps_applied, 4);
        assert!((out.total_dt_secs - 0.10).abs() < 1e-4);
        assert!(out.reconciled_latest_move);
        assert!(!out.clamped_or_rejected);
        assert_eq!(sim.position, target);

        // Overlapping packet repeating ts=75,100 plus new 125,150 deduplicates stale chunks.
        let overlap_steps = vec![
            (
                0.025,
                PlayerInputFrame {
                    timestamp: 75,
                    forward: 1.0,
                    sprint: true,
                    ..PlayerInputFrame::idle(75)
                },
            ),
            (
                0.025,
                PlayerInputFrame {
                    timestamp: 100,
                    forward: 1.0,
                    sprint: true,
                    ..PlayerInputFrame::idle(100)
                },
            ),
            (
                0.025,
                PlayerInputFrame {
                    timestamp: 125,
                    forward: 1.0,
                    sprint: true,
                    ..PlayerInputFrame::idle(125)
                },
            ),
            (
                0.025,
                PlayerInputFrame {
                    timestamp: 150,
                    forward: 1.0,
                    sprint: true,
                    ..PlayerInputFrame::idle(150)
                },
            ),
        ];
        let next_target = Vec3::new(6500.0, 13.2, 2501.02);
        let out2 = sim
            .apply_input_chunks_with_terrain(
                &overlap_steps,
                Some(next_target),
                Some(&mut validator),
                1,
                |_x, _z| {
                    Some(TerrainSample {
                        height: 10.0,
                        slope_degrees: 2.0,
                    })
                },
            )
            .unwrap();
        assert_eq!(out2.steps_applied, 2);
        assert!(out2.reconciled_latest_move);
        assert_eq!(sim.position, next_target);

        // Real speed/teleport exploit is clamped/rejected cleanly.
        let cheat_steps = vec![(
            0.05,
            PlayerInputFrame {
                timestamp: 200,
                forward: 1.0,
                sprint: true,
                ..PlayerInputFrame::idle(200)
            },
        )];
        let cheat_target = Vec3::new(6900.0, 10.0, 2900.0);
        let out3 = sim
            .apply_input_chunks_with_terrain(
                &cheat_steps,
                Some(cheat_target),
                Some(&mut validator),
                1,
                |_x, _z| {
                    Some(TerrainSample {
                        height: 10.0,
                        slope_degrees: 2.0,
                    })
                },
            )
            .unwrap();
        assert!(!out3.reconciled_latest_move);
        assert!(out3.clamped_or_rejected);
        assert!(sim.position.z < 2510.0);
    }

    #[test]
    fn surrender_and_raised_combat_ready_state_transitions() {
        let mut sim = make_test_player();
        assert!(!sim.is_surrendered);
        assert!(!sim.is_combat_ready());
        assert!(!sim.can_melee_attack(false));
        assert!(sim.can_melee_attack(true)); // sprint melee allowed

        // Raising hands enters combat-ready raised stance.
        sim.apply_input(
            &PlayerInputFrame {
                timestamp: 10,
                requested_stance: Some(PlayerStance::ErectRaised),
                ..PlayerInputFrame::idle(10)
            },
            0.05,
        )
        .unwrap();
        assert!(sim.stance.is_raised());
        assert!(sim.is_combat_ready());
        assert!(sim.can_melee_attack(false));

        // Surrender lowers raised stance and blocks melee until cancelled or raised.
        assert!(sim.apply_gesture(ID_EMOTE_SURRENDER, ID_EMOTE_CANCEL));
        assert!(sim.is_surrendered);
        assert!(!sim.stance.is_raised());
        assert!(!sim.is_combat_ready());
        assert!(!sim.can_melee_attack(false));

        // Raising stance clears surrender.
        sim.apply_input(
            &PlayerInputFrame {
                timestamp: 20,
                requested_stance: Some(PlayerStance::CrouchRaised),
                ..PlayerInputFrame::idle(20)
            },
            0.05,
        )
        .unwrap();
        assert!(!sim.is_surrendered);
        assert!(sim.is_combat_ready());
        assert!(sim.can_melee_attack(false));
    }

    #[test]
    fn building_floor_elevation_preserved_when_latest_move_pos_is_none() {
        let mut sim = make_test_player();
        let mut validator = MovementValidator::new(AntiCheatPolicy::default());
        // Start on 3rd-story building floor (+6.5m above terrain 10.0m)
        sim.position = Vec3::new(6500.0, 16.5, 2500.0);
        validator.register_player(1, [sim.position.x, sim.position.y, sim.position.z]);

        let flat_ground = |_x: f32, _z: f32| {
            Some(TerrainSample {
                height: 10.0,
                slope_degrees: 1.0,
            })
        };

        // Standing/turning on upper floor with latest_move_pos = None must NOT drop to terrain 10.0m
        let turn_steps = vec![(
            0.05,
            PlayerInputFrame {
                timestamp: 10,
                turn_yaw_delta: 0.25,
                ..PlayerInputFrame::idle(10)
            },
        )];
        let turn_out = sim
            .apply_input_chunks_with_terrain(&turn_steps, None, Some(&mut validator), 1, flat_ground)
            .unwrap();
        assert!(!turn_out.clamped_or_rejected);
        assert!((sim.position.y - 16.5).abs() < 1e-4);

        // Walking horizontally on upper floor with latest_move_pos = None also keeps 16.5m
        let walk_steps = vec![(
            0.05,
            PlayerInputFrame {
                timestamp: 20,
                forward: 1.0,
                walk: true,
                ..PlayerInputFrame::idle(20)
            },
        )];
        let walk_out = sim
            .apply_input_chunks_with_terrain(&walk_steps, None, Some(&mut validator), 1, flat_ground)
            .unwrap();
        assert!(!walk_out.clamped_or_rejected);
        assert!((sim.position.y - 16.5).abs() < 1e-4);

        // Next packet with latest_move_pos on 3rd floor reconciles smoothly with zero clamping
        let next_pos = Vec3::new(sim.position.x, 16.5, sim.position.z + 0.12);
        let move_steps = vec![(
            0.05,
            PlayerInputFrame {
                timestamp: 30,
                forward: 1.0,
                walk: true,
                latest_move_pos: Some(next_pos),
                ..PlayerInputFrame::idle(30)
            },
        )];
        let move_out = sim
            .apply_input_chunks_with_terrain(
                &move_steps,
                Some(next_pos),
                Some(&mut validator),
                1,
                flat_ground,
            )
            .unwrap();
        assert!(move_out.reconciled_latest_move);
        assert!(!move_out.clamped_or_rejected);
        assert_eq!(sim.position, next_pos);
    }

    #[test]
    fn single_chunk_teleport_is_clamped_via_movement_validator_without_bypass_error() {
        let mut sim = make_test_player();
        let mut validator = MovementValidator::new(AntiCheatPolicy::default());
        validator.register_player(1, [sim.position.x, sim.position.y, sim.position.z]);

        let teleport_pos = Vec3::new(6520.0, 10.0, 2520.0);
        let single_chunk = vec![(
            0.05,
            PlayerInputFrame {
                timestamp: 50,
                forward: 1.0,
                sprint: true,
                latest_move_pos: Some(teleport_pos),
                ..PlayerInputFrame::idle(50)
            },
        )];

        let out = sim
            .apply_input_chunks_with_terrain(
                &single_chunk,
                None,
                Some(&mut validator),
                1,
                |_x, _z| {
                    Some(TerrainSample {
                        height: 10.0,
                        slope_degrees: 0.0,
                    })
                },
            )
            .unwrap();
        assert!(!out.reconciled_latest_move);
        assert!(out.clamped_or_rejected);
        assert!(out.clamp_reason.is_some());
        assert!(sim.position.z < 2510.0);
    }

    #[test]
    fn u32_timestamp_wraparound_through_zero_works_cleanly() {
        let mut sim = make_test_player();
        let steps_wrap = vec![
            (
                0.05,
                PlayerInputFrame {
                    timestamp: u32::MAX,
                    forward: 1.0,
                    ..PlayerInputFrame::idle(u32::MAX)
                },
            ),
            (
                0.05,
                PlayerInputFrame {
                    timestamp: 0,
                    forward: 1.0,
                    ..PlayerInputFrame::idle(0)
                },
            ),
            (
                0.05,
                PlayerInputFrame {
                    timestamp: 1,
                    forward: 1.0,
                    ..PlayerInputFrame::idle(1)
                },
            ),
        ];

        let out = sim
            .apply_input_chunks_with_terrain(&steps_wrap, None, None, 1, |_x, _z| None)
            .unwrap();
        assert_eq!(out.steps_applied, 3);
        assert_eq!(sim.last_input_timestamp, 1);
        assert!(sim.has_input_timestamp);

        // Duplicate ts=1 and older ts=0 / u32::MAX are skipped/rejected after wraparound
        let stale_steps = vec![
            (0.05, PlayerInputFrame::idle(u32::MAX)),
            (0.05, PlayerInputFrame::idle(0)),
            (0.05, PlayerInputFrame::idle(1)),
        ];
        let stale_out = sim
            .apply_input_chunks_with_terrain(&stale_steps, None, None, 1, |_x, _z| None)
            .unwrap();
        assert_eq!(stale_out.steps_applied, 0);

        // Exact duplicate ts=0 when last_input_timestamp==0 is rejected in apply_input
        let mut sim2 = make_test_player();
        sim2.apply_input(&PlayerInputFrame::idle(u32::MAX), 0.05).unwrap();
        sim2.apply_input(&PlayerInputFrame::idle(0), 0.05).unwrap();
        assert!(matches!(
            sim2.apply_input(&PlayerInputFrame::idle(0), 0.05),
            Err(PlayerSimError::StaleTimestamp {
                received: 0,
                last: 0
            })
        ));
        sim2.apply_input(&PlayerInputFrame::idle(1), 0.05).unwrap();
        assert_eq!(sim2.last_input_timestamp, 1);
    }

    #[test]
    fn uninitialized_zero_latest_move_pos_does_not_poison_y_with_distant_terrain_height() {
        let mut sim = make_test_player();
        sim.position = Vec3::new(13053.76, 6.19, 8321.83);
        let mut validator = MovementValidator::new(AntiCheatPolicy::default());
        validator.register_player(1, [sim.position.x, sim.position.y, sim.position.z]);

        let terrain_with_deep_origin = |x: f32, z: f32| {
            if x < 100.0 && z < 100.0 {
                Some(TerrainSample {
                    height: -51.6,
                    slope_degrees: 0.0,
                })
            } else {
                Some(TerrainSample {
                    height: 6.19,
                    slope_degrees: 2.0,
                })
            }
        };

        // Uninitialized [0, 0, 0] latest_move_pos while standing at (13053.76, 6.19, 8321.83)
        let steps = vec![(0.05, PlayerInputFrame::idle(10))];
        let out = sim
            .apply_input_chunks_with_terrain(
                &steps,
                Some(Vec3::new(0.0, 0.0, 0.0)),
                Some(&mut validator),
                1,
                terrain_with_deep_origin,
            )
            .unwrap();
        assert!(!out.reconciled_latest_move);
        assert!(out.clamped_or_rejected);
        assert!((sim.position.x - 13053.76).abs() < 1e-3);
        assert!((sim.position.y - 6.19).abs() < 1e-3);
        assert!((sim.position.z - 8321.83).abs() < 1e-3);

        // Same check without MovementValidator must also keep local terrain height (6.19), never -51.6
        let mut sim_no_mv = make_test_player();
        sim_no_mv.position = Vec3::new(13053.76, 6.19, 8321.83);
        let out_no_mv = sim_no_mv
            .apply_input_chunks_with_terrain(
                &steps,
                Some(Vec3::new(0.0, 0.0, 0.0)),
                None,
                1,
                terrain_with_deep_origin,
            )
            .unwrap();
        assert!(!out_no_mv.reconciled_latest_move);
        assert!(out_no_mv.clamped_or_rejected);
        assert!((sim_no_mv.position.y - 6.19).abs() < 1e-3);
    }

    #[test]
    fn legacy_v1_blob_loads_cleanly_and_med2_roundtrips_extended_medical_and_weapon_state() {
        let mut sim = make_test_player();
        sim.medical.blood_type = BloodType::ABNeg;
        sim.medical.cholera_level = 0.45;
        sim.medical.wound_infection_stage = 2;
        sim.medical.kuru_active = true;
        sim.medical.broken_legs_state = 2;
        sim.medical.splint_recovery_secs = 42.5;
        sim.medical.restraint_classname = Some("DuctTape".to_owned());
        sim.medical.clothing_wetness01 = 0.72;
        sim.inventory.push(InventoryItemState {
            slot: ItemSlot::Body,
            classname: "M4A1".to_owned(),
            health01: 0.88,
            quickbar_slot: Some(0),
            wetness01: 0.25,
            quantity: Some(1.0),
            ammo_count: Some(27),
            chambered: true,
            is_jammed: false,
            parent_slot_idx: None,
        });

        let blob = sim.to_blob_v2(0x6A).expect("to_blob_v2");
        let med2_pos = blob
            .payload
            .windows(4)
            .position(|w| w == &BLOB_MED2_MAGIC)
            .expect("MED2 section present");

        let decoded_v2 = PlayerEntityState::from_blob_v2(1, 1, &sim.uid, 101, &blob)
            .expect("decode MED2 blob");
        assert_eq!(decoded_v2.medical, sim.medical);
        assert_eq!(decoded_v2.inventory, sim.inventory);

        let legacy_blob = CharacterBlobV2::new(0x6A, blob.payload[..med2_pos].to_vec())
            .expect("legacy DZP2 blob");
        let decoded_v1 = PlayerEntityState::from_blob_v2(1, 1, &sim.uid, 101, &legacy_blob)
            .expect("legacy v1 DZP2 compatibility");
        assert_eq!(decoded_v1.inventory.len(), sim.inventory.len());
        assert_eq!(decoded_v1.medical.broken_legs_state, 0);
        assert_eq!(decoded_v1.medical.cholera_level, 0.0);
        assert!(decoded_v1.persisted_inventory.is_empty());
        assert!(decoded_v2.persisted_inventory.is_empty());
    }

    #[test]
    fn inv3_nested_tree_roundtrips_and_legacy_med2_still_decodes() {
        let mut sim = make_test_player();
        sim.persisted_inventory = vec![
            PersistedInventoryItem {
                donor: None,
                contaminated: false,
                food_stage: None,
                wetness01: 0.0,
                local_id: 1,
                parent_local_id: None,
                classname: "TacticalShirt_Black".to_owned(),
                location: PersistedItemLocation::Attachment { slot_id: 42 },
                health01: 0.92,
                quantity: None,
                ammo_count: None,
                chambered: false,
                is_jammed: false,
                switched_on: false,
                energy_remaining: None,
            },
            PersistedInventoryItem {
                donor: None,
                contaminated: false,
                food_stage: None,
                wetness01: 0.0,
                local_id: 2,
                parent_local_id: Some(1),
                classname: "M4A1".to_owned(),
                location: PersistedItemLocation::Cargo {
                    cargo_idx: 0,
                    row: 1,
                    col: 2,
                    flip: true,
                },
                health01: 0.75,
                quantity: None,
                ammo_count: Some(1),
                chambered: true,
                is_jammed: false,
                switched_on: false,
                energy_remaining: None,
            },
            PersistedInventoryItem {
                donor: None,
                contaminated: false,
                food_stage: None,
                wetness01: 0.0,
                local_id: 3,
                parent_local_id: Some(2),
                classname: "Mag_STANAG_30Rnd".to_owned(),
                location: PersistedItemLocation::Attachment { slot_id: 99 },
                health01: 1.0,
                quantity: Some(19.0),
                ammo_count: Some(19),
                chambered: false,
                is_jammed: false,
                switched_on: false,
                energy_remaining: None,
            },
            PersistedInventoryItem {
                donor: None,
                contaminated: false,
                food_stage: None,
                wetness01: 0.0,
                local_id: 4,
                parent_local_id: None,
                classname: "Roadflare".to_owned(),
                location: PersistedItemLocation::Hands,
                health01: 0.85,
                quantity: Some(14.0),
                ammo_count: None,
                chambered: false,
                is_jammed: false,
                switched_on: true,
                energy_remaining: Some(840.0),
            },
        ];

        let blob = sim.to_blob_v2(0x6A).expect("to_blob_v2 with INV3");
        let inv3_pos = blob
            .payload
            .windows(4)
            .position(|w| w == &BLOB_INV3_MAGIC)
            .expect("INV3 section present");

        let decoded = PlayerEntityState::from_blob_v2(1, 1, &sim.uid, 101, &blob)
            .expect("decode MED2+INV3 blob");
        assert_eq!(decoded.persisted_inventory, sim.persisted_inventory);

        assert_eq!(blob.payload[inv3_pos + 4], BLOB_INV3_VERSION);
        sim.persisted_inventory[0].wetness01 = 0.625;
        let wet_blob = sim.to_blob_v2(0x6A).unwrap();
        assert_eq!(wet_blob.payload[inv3_pos + 4], BLOB_INV3_WETNESS_VERSION);
        let wet = PlayerEntityState::from_blob_v2(1, 1, &sim.uid, 101, &wet_blob).unwrap();
        assert_eq!(wet.persisted_inventory, sim.persisted_inventory);

        sim.persisted_inventory[1].classname = "BloodBagFull".into();
        sim.persisted_inventory[1].donor = Some(BloodType::BNeg);
        sim.persisted_inventory[3].classname = "Canteen".into();
        sim.persisted_inventory[3].contaminated = true;
        let extended = sim.to_blob_v2(0x6A).unwrap();
        assert_eq!(extended.payload[inv3_pos + 4], BLOB_INV3_MEDICAL_VERSION);
        let loaded = PlayerEntityState::from_blob_v2(1, 1, &sim.uid, 101, &extended).unwrap();
        assert_eq!(loaded.persisted_inventory, sim.persisted_inventory);

        let mut early_payload = extended.payload.clone();
        early_payload[inv3_pos + 4] = BLOB_INV3_WETNESS_VERSION;
        let early = CharacterBlobV2::new(0x6A, early_payload).unwrap();
        let loaded = PlayerEntityState::from_blob_v2(1, 1, &sim.uid, 101, &early).unwrap();
        assert_eq!(loaded.persisted_inventory, sim.persisted_inventory);

        // Cooking alone must select the extended layout, even when dry.
        let mut cooked = decoded;
        cooked.persisted_inventory[0].classname = "ChickenBreastMeat".into();
        for stage in [
            FoodStageType::Raw,
            FoodStageType::Baked,
            FoodStageType::Boiled,
            FoodStageType::Dried,
            FoodStageType::Burned,
            FoodStageType::Rotten,
        ] {
            cooked.persisted_inventory[0].food_stage = Some(stage);
            let saved = cooked.to_blob_v2(0x6A).unwrap();
            let restored = PlayerEntityState::from_blob_v2(1, 1, &sim.uid, 101, &saved).unwrap();
            assert_eq!(restored.persisted_inventory, cooked.persisted_inventory);
        }

        // Slicing off INV3 yields a valid legacy MED2-only blob with empty persisted_inventory.
        let med2_only = CharacterBlobV2::new(0x6A, blob.payload[..inv3_pos].to_vec())
            .expect("MED2-only slice");
        let decoded_legacy = PlayerEntityState::from_blob_v2(1, 1, &sim.uid, 101, &med2_only)
            .expect("decode legacy MED2 without INV3");
        assert!(decoded_legacy.persisted_inventory.is_empty());
    }

    #[test]
    fn sprint_without_turbo_flag_and_validator_recovery_never_lock_player() {
        let mut sim = make_test_player();
        sim.position = Vec3::new(8000.0, 10.0, 3000.0);
        let mut mv = MovementValidator::new(AntiCheatPolicy::default());
        mv.register_player(1, [8000.0, 10.0, 3000.0]);

        // Simulate 40 ticks of sprinting (~6.3 m/s) where UA_TURBO is not present in bit_004.
        for tick in 1..=40u32 {
            let target = Vec3::new(8000.0 - 0.315 * (tick as f32), 10.0, 3000.0);
            let out = sim.apply_input_chunks_with_terrain(
                &[(0.05, PlayerInputFrame::idle(tick))],
                Some(target),
                Some(&mut mv),
                1,
                |_, _| None,
            ).unwrap();
            assert!(
                !out.clamped_or_rejected,
                "tick {tick} sprinting at 6.3 m/s without UA_TURBO must not trigger clamp/lock"
            );
        }

        // Now force a large >25m lag jump so validate_player_step returns RejectedDisconnect:
        // player_sim must step toward target and re-anchor mv instead of locking forever!
        let lag_target = Vec3::new(7930.0, 10.0, 3000.0);
        let lag_out = sim.apply_input_chunks_with_terrain(
            &[(0.05, PlayerInputFrame::idle(41))],
            Some(lag_target),
            Some(&mut mv),
            1,
            |_, _| None,
        ).unwrap();
        assert!(lag_out.clamped_or_rejected);
        assert!(sim.position.x < 8000.0 - 0.315 * 40.0);

        // Next normal small step from the new re-anchored position must be Accepted!
        let next_pos = Vec3::new(sim.position.x - 0.3, 10.0, 3000.0);
        let recovered = sim.apply_input_chunks_with_terrain(
            &[(0.05, PlayerInputFrame::idle(42))],
            Some(next_pos),
            Some(&mut mv),
            1,
            |_, _| None,
        ).unwrap();
        assert!(
            !recovered.clamped_or_rejected,
            "validator must recover immediately after catch-up step"
        );
    }
}
