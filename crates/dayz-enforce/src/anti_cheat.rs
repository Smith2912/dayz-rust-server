//! Server-authoritative anti-cheat validators (`MovementValidator`,
//! `InventoryValidator`, `AntiCheatPolicy`, `AntiCheatTelemetry`).
//!
//! `MovementValidator::validate_step` executes in `O(1)` time with zero heap
//! allocations on every client input frame.

use crate::player_sim::PlayerStance;
use serde::{Deserialize, Serialize};
use std::{collections::HashMap, fmt};

pub const DEFAULT_MAX_REACH_METERS: f32 = 4.5;
pub const DEFAULT_MAX_SPEED_SLACK: f32 = 1.25;
pub const DEFAULT_KICK_THRESHOLD: u32 = 25;
pub const DEFAULT_MAX_CONTAINER_DEPTH: usize = 16;

/// Stance & locomotion speed tier evaluated by [`MovementValidator`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum MovementStance {
    Prone,
    Crouched,
    ErectWalk,
    ErectJog,
    ErectSprint,
}

impl MovementStance {
    /// Returns the baseline authoritative horizontal speed limit in `m/s` (before jitter slack).
    pub const fn max_speed_mps(self) -> f32 {
        match self {
            Self::Prone => 1.8,
            Self::Crouched => 3.5,
            Self::ErectWalk => 2.5,
            Self::ErectJog => 4.8,
            Self::ErectSprint => 6.8,
        }
    }

    /// Derives the authoritative locomotion tier from `PlayerStance` and movement modifiers.
    ///
    /// Note: clients cannot sprint while `Prone` or `Crouch`.
    pub const fn from_player_input(stance: PlayerStance, sprint: bool, walk: bool) -> Self {
        match stance {
            PlayerStance::Prone | PlayerStance::ProneRaised => Self::Prone,
            PlayerStance::Crouch | PlayerStance::CrouchRaised => Self::Crouched,
            PlayerStance::Erect | PlayerStance::ErectRaised => {
                if sprint && !walk {
                    Self::ErectSprint
                } else if walk {
                    Self::ErectWalk
                } else {
                    Self::ErectJog
                }
            }
        }
    }
}

/// World coordinate envelope for finite & map-bounds validation.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct WorldBounds {
    pub min_x: f32,
    pub max_x: f32,
    pub min_y: f32,
    pub max_y: f32,
    pub min_z: f32,
    pub max_z: f32,
}

impl Default for WorldBounds {
    fn default() -> Self {
        // ChernarusPlus 15.36 km x 15.36 km terrain with generous coastal/altitude margin.
        Self {
            min_x: -250.0,
            max_x: 15_610.0,
            min_y: -100.0,
            max_y: 2_000.0,
            min_z: -250.0,
            max_z: 15_610.0,
        }
    }
}

impl WorldBounds {
    pub fn contains(self, pos: [f32; 3]) -> bool {
        pos[0].is_finite()
            && pos[1].is_finite()
            && pos[2].is_finite()
            && pos[0] >= self.min_x
            && pos[0] <= self.max_x
            && pos[1] >= self.min_y
            && pos[1] <= self.max_y
            && pos[2] >= self.min_z
            && pos[2] <= self.max_z
    }

    pub fn clamp(self, pos: [f32; 3]) -> [f32; 3] {
        [
            pos[0].clamp(self.min_x, self.max_x),
            pos[1].clamp(self.min_y, self.max_y),
            pos[2].clamp(self.min_z, self.max_z),
        ]
    }
}

/// Tunable thresholds for [`MovementValidator`] and [`InventoryValidator`].
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct AntiCheatPolicy {
    pub world_bounds: WorldBounds,
    pub max_reach_meters: f32,
    pub max_speed_slack: f32,
    pub position_tolerance_m: f32,
    pub max_vertical_step_meters: f32,
    pub max_vertical_teleport_meters: f32,
    pub teleport_distance_meters: f32,
    pub speed_violation_weight: u32,
    pub oob_violation_weight: u32,
    pub score_decay_per_accepted: u32,
    pub kick_threshold: u32,
    pub max_stack_size: u32,
    pub max_inventory_items: usize,
    pub max_container_depth: usize,
}

impl Default for AntiCheatPolicy {
    fn default() -> Self {
        Self {
            world_bounds: WorldBounds::default(),
            max_reach_meters: DEFAULT_MAX_REACH_METERS,
            max_speed_slack: DEFAULT_MAX_SPEED_SLACK,
            position_tolerance_m: 0.25,
            max_vertical_step_meters: 3.5,
            max_vertical_teleport_meters: 18.0,
            teleport_distance_meters: 25.0,
            speed_violation_weight: 5,
            oob_violation_weight: 15,
            score_decay_per_accepted: 1,
            kick_threshold: DEFAULT_KICK_THRESHOLD,
            max_stack_size: 100,
            max_inventory_items: 128,
            max_container_depth: DEFAULT_MAX_CONTAINER_DEPTH,
        }
    }
}

/// Aggregate anti-cheat counters emitted in server telemetry.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct AntiCheatTelemetry {
    pub violations_total: u64,
    pub clamped_moves: u64,
    pub inventory_denials: u64,
    pub kicks: u64,
}

/// Zero-allocation result of [`MovementValidator::validate_step`].
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub enum MovementCheckOutcome {
    Accepted,
    Clamped {
        clamped_pos: [f32; 3],
        reason: &'static str,
    },
    RejectedDisconnect {
        reason: &'static str,
    },
}

/// `O(1)` per-player movement tracking state (`Copy`, zero heap allocations).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct MovementState {
    pub last_accepted_pos: [f32; 3],
    pub violation_score: u32,
    pub clamped_count: u64,
    pub total_inputs: u64,
}

impl MovementState {
    pub const fn new(initial_pos: [f32; 3]) -> Self {
        Self {
            last_accepted_pos: initial_pos,
            violation_score: 0,
            clamped_count: 0,
            total_inputs: 0,
        }
    }
}

/// `O(1)`, zero-allocation server movement validator enforcing finite coordinates,
/// map bounds, stance-aware horizontal speeds, and vertical/teleport limits.
#[derive(Debug, Clone, Default)]
pub struct MovementValidator {
    policy: AntiCheatPolicy,
    players: HashMap<u64, MovementState>,
    telemetry: AntiCheatTelemetry,
}

impl MovementValidator {
    pub fn new(policy: AntiCheatPolicy) -> Self {
        Self {
            policy,
            players: HashMap::new(),
            telemetry: AntiCheatTelemetry::default(),
        }
    }

    pub fn policy(&self) -> AntiCheatPolicy {
        self.policy
    }

    pub fn telemetry(&self) -> AntiCheatTelemetry {
        self.telemetry
    }

    pub fn register_player(&mut self, player_id: u64, initial_pos: [f32; 3]) {
        self.players
            .insert(player_id, MovementState::new(initial_pos));
    }

    pub fn remove_player(&mut self, player_id: u64) -> Option<MovementState> {
        self.players.remove(&player_id)
    }

    pub fn player_state(&self, player_id: u64) -> Option<MovementState> {
        self.players.get(&player_id).copied()
    }

    /// Validates a movement step for a registered `player_id` in `O(1)` time.
    pub fn validate_player_step(
        &mut self,
        player_id: u64,
        proposed_pos: [f32; 3],
        stance: MovementStance,
        dt_secs: f32,
    ) -> MovementCheckOutcome {
        let mut state = match self.players.get(&player_id) {
            Some(&s) => s,
            None => {
                if proposed_pos.iter().any(|v| !v.is_finite())
                    || !self.policy.world_bounds.contains(proposed_pos)
                {
                    self.telemetry.violations_total += 1;
                    self.telemetry.kicks += 1;
                    return MovementCheckOutcome::RejectedDisconnect {
                        reason: "initial position invalid or out of world bounds",
                    };
                }
                let s = MovementState::new(proposed_pos);
                self.players.insert(player_id, s);
                s
            }
        };
        let outcome = self.validate_step(&mut state, proposed_pos, stance, dt_secs);
        self.players.insert(player_id, state);
        outcome
    }

    /// Zero-allocation `O(1)` movement validation against an inline `MovementState`.
    pub fn validate_step(
        &mut self,
        state: &mut MovementState,
        proposed_pos: [f32; 3],
        stance: MovementStance,
        dt_secs: f32,
    ) -> MovementCheckOutcome {
        state.total_inputs = state.total_inputs.saturating_add(1);

        if proposed_pos.iter().any(|v| !v.is_finite()) || !dt_secs.is_finite() || dt_secs < 0.0 {
            state.violation_score = state.violation_score.max(self.policy.kick_threshold);
            self.telemetry.violations_total += 1;
            self.telemetry.kicks += 1;
            return MovementCheckOutcome::RejectedDisconnect {
                reason: "non-finite position or dt",
            };
        }

        let prev = state.last_accepted_pos;
        if !self.policy.world_bounds.contains(proposed_pos) {
            return self.record_violation_or_clamp(
                state,
                self.policy.world_bounds.clamp(prev),
                self.policy.oob_violation_weight,
                "position out of map bounds",
            );
        }

        let dx = proposed_pos[0] - prev[0];
        let dy = proposed_pos[1] - prev[1];
        let dz = proposed_pos[2] - prev[2];
        let horiz_sq = dx * dx + dz * dz;
        let abs_dy = dy.abs();
        let teleport_m = self.policy.teleport_distance_meters;

        if horiz_sq >= teleport_m * teleport_m || abs_dy >= self.policy.max_vertical_teleport_meters {
            state.violation_score = state
                .violation_score
                .saturating_add(self.policy.kick_threshold);
            self.telemetry.violations_total += 1;
            self.telemetry.kicks += 1;
            return MovementCheckOutcome::RejectedDisconnect {
                reason: "teleport delta exceeded",
            };
        }

        let max_horiz_step = if dt_secs == 0.0 {
            0.05
        } else {
            stance.max_speed_mps() * self.policy.max_speed_slack * dt_secs
                + self.policy.position_tolerance_m
        };

        let upward_limit =
            self.policy.max_vertical_step_meters + (dt_secs * 6.0).min(4.0);
        let speed_exceeded = horiz_sq > max_horiz_step * max_horiz_step;
        let climb_exceeded = dy > upward_limit;

        if speed_exceeded || climb_exceeded {
            let clamped_horiz = if speed_exceeded && horiz_sq > 1e-12 {
                let scale = max_horiz_step / horiz_sq.sqrt();
                [prev[0] + dx * scale, prev[2] + dz * scale]
            } else {
                [proposed_pos[0], proposed_pos[2]]
            };
            let clamped_y = if climb_exceeded {
                prev[1] + upward_limit
            } else {
                proposed_pos[1]
            };
            let clamped = self
                .policy
                .world_bounds
                .clamp([clamped_horiz[0], clamped_y, clamped_horiz[1]]);
            let reason = if climb_exceeded && !speed_exceeded {
                "vertical step exceeded"
            } else {
                "horizontal speed exceeds stance limit"
            };
            return self.record_violation_or_clamp(
                state,
                clamped,
                self.policy.speed_violation_weight,
                reason,
            );
        }

        state.last_accepted_pos = proposed_pos;
        state.violation_score = state
            .violation_score
            .saturating_sub(self.policy.score_decay_per_accepted);
        MovementCheckOutcome::Accepted
    }

    fn record_violation_or_clamp(
        &mut self,
        state: &mut MovementState,
        clamped_pos: [f32; 3],
        weight: u32,
        reason: &'static str,
    ) -> MovementCheckOutcome {
        state.violation_score = state.violation_score.saturating_add(weight);
        self.telemetry.violations_total += 1;
        if state.violation_score >= self.policy.kick_threshold {
            self.telemetry.kicks += 1;
            return MovementCheckOutcome::RejectedDisconnect { reason };
        }
        state.clamped_count = state.clamped_count.saturating_add(1);
        state.last_accepted_pos = clamped_pos;
        self.telemetry.clamped_moves += 1;
        MovementCheckOutcome::Clamped {
            clamped_pos,
            reason,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InventoryValidationError {
    NonFinitePosition,
    OutOfReach {
        distance_mm: u32,
        max_reach_mm: u32,
    },
    NotOwner {
        object_id: u64,
    },
    DoubleTakeConflict {
        object_id: u64,
    },
    ContainerCycle {
        item_id: u64,
        dest_container_id: u64,
    },
    StackLimitExceeded {
        stack_count: u32,
        max_stack_size: u32,
    },
    InventoryFull {
        current_items: usize,
        max_items: usize,
    },
    InvalidObjectId,
}

impl fmt::Display for InventoryValidationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NonFinitePosition => write!(f, "non-finite inventory interaction coordinates"),
            Self::OutOfReach {
                distance_mm,
                max_reach_mm,
            } => write!(
                f,
                "inventory target out of reach ({distance_mm}mm > {max_reach_mm}mm)"
            ),
            Self::NotOwner { object_id } => {
                write!(f, "requester does not own inventory object {object_id}")
            }
            Self::DoubleTakeConflict { object_id } => {
                write!(f, "object {object_id} already claimed in another inventory custody")
            }
            Self::ContainerCycle {
                item_id,
                dest_container_id,
            } => write!(
                f,
                "container nesting cycle detected placing {item_id} inside {dest_container_id}"
            ),
            Self::StackLimitExceeded {
                stack_count,
                max_stack_size,
            } => write!(
                f,
                "item stack count {stack_count} outside 1..={max_stack_size}"
            ),
            Self::InventoryFull {
                current_items,
                max_items,
            } => write!(
                f,
                "inventory full ({current_items} >= {max_items} items)"
            ),
            Self::InvalidObjectId => write!(f, "inventory object_id must be non-zero"),
        }
    }
}

impl std::error::Error for InventoryValidationError {}

/// Server-authoritative inventory anti-cheat validator enforcing reach (`<= 4.5m`),
/// custody locks (blocking simultaneous double-take dupes), ownership checks,
/// container cycle detection, and stack/item capacity bounds.
#[derive(Debug, Clone, Default)]
pub struct InventoryValidator {
    policy: AntiCheatPolicy,
    custody_owners: HashMap<u64, String>,
    in_flight_takes: HashMap<u64, String>,
    telemetry: AntiCheatTelemetry,
}

impl InventoryValidator {
    pub fn new(policy: AntiCheatPolicy) -> Self {
        Self {
            policy,
            custody_owners: HashMap::new(),
            in_flight_takes: HashMap::new(),
            telemetry: AntiCheatTelemetry::default(),
        }
    }

    pub fn policy(&self) -> AntiCheatPolicy {
        self.policy
    }

    pub fn telemetry(&self) -> AntiCheatTelemetry {
        self.telemetry
    }

    pub fn custody_owner(&self, object_id: u64) -> Option<&str> {
        self.custody_owners.get(&object_id).map(String::as_str)
    }

    pub fn check_reach(
        &mut self,
        requester_pos: [f32; 3],
        target_pos: [f32; 3],
        requested_max_m: Option<f32>,
    ) -> Result<(), InventoryValidationError> {
        if requester_pos.iter().any(|v| !v.is_finite())
            || target_pos.iter().any(|v| !v.is_finite())
        {
            self.record_denial();
            return Err(InventoryValidationError::NonFinitePosition);
        }
        let max_m = match requested_max_m {
            Some(r) if r.is_finite() && r > 0.0 => r.min(self.policy.max_reach_meters),
            _ => self.policy.max_reach_meters,
        };
        let dx = requester_pos[0] - target_pos[0];
        let dy = requester_pos[1] - target_pos[1];
        let dz = requester_pos[2] - target_pos[2];
        let dist_sq = dx * dx + dy * dy + dz * dz;
        if dist_sq > max_m * max_m {
            let dist = dist_sq.sqrt();
            self.record_denial();
            return Err(InventoryValidationError::OutOfReach {
                distance_mm: (dist * 1000.0).round() as u32,
                max_reach_mm: (max_m * 1000.0).round() as u32,
            });
        }
        Ok(())
    }

    /// Acquires an exclusive in-flight take lock after checking reach, ownership, and anti-dupe custody.
    pub fn try_acquire_take(
        &mut self,
        object_id: u64,
        requester_uid: &str,
        requester_pos: [f32; 3],
        target_pos: [f32; 3],
        expected_owner_uid: Option<&str>,
        requested_max_m: Option<f32>,
    ) -> Result<(), InventoryValidationError> {
        if object_id == 0 {
            self.record_denial();
            return Err(InventoryValidationError::InvalidObjectId);
        }
        self.check_reach(requester_pos, target_pos, requested_max_m)?;

        if let Some(expected) = expected_owner_uid
            && expected != requester_uid
        {
            self.record_denial();
            return Err(InventoryValidationError::NotOwner { object_id });
        }

        if let Some(current_owner) = self.custody_owners.get(&object_id)
            && current_owner != requester_uid
        {
            self.record_denial();
            return Err(InventoryValidationError::DoubleTakeConflict { object_id });
        }

        if self.in_flight_takes.contains_key(&object_id) {
            self.record_denial();
            return Err(InventoryValidationError::DoubleTakeConflict { object_id });
        }

        self.in_flight_takes
            .insert(object_id, requester_uid.to_string());
        Ok(())
    }

    /// Verifies that an owned/claimed inventory object is either unclaimed or owned by `requester_uid`.
    pub fn check_ownership_or_unclaimed(
        &mut self,
        object_id: u64,
        requester_uid: &str,
    ) -> Result<(), InventoryValidationError> {
        if object_id == 0 {
            return Ok(());
        }
        if let Some(owner) = self.custody_owners.get(&object_id)
            && owner != requester_uid
        {
            self.record_denial();
            return Err(InventoryValidationError::NotOwner { object_id });
        }
        Ok(())
    }

    /// Commits custody transfer to `new_owner_uid` (or releases to ground if `None`).
    pub fn commit_custody(&mut self, object_id: u64, new_owner_uid: Option<&str>) {
        self.in_flight_takes.remove(&object_id);
        match new_owner_uid {
            Some(uid) => {
                self.custody_owners.insert(object_id, uid.to_string());
            }
            None => {
                self.custody_owners.remove(&object_id);
            }
        }
    }

    /// Rolls back an in-flight take lock without granting ownership.
    pub fn release_in_flight(&mut self, object_id: u64) {
        self.in_flight_takes.remove(&object_id);
    }

    /// Detects direct self-nesting or ancestor cycles (`A -> B -> A`).
    pub fn validate_container_nesting<F>(
        &mut self,
        item_id: u64,
        dest_container_id: Option<u64>,
        parent_of: F,
    ) -> Result<(), InventoryValidationError>
    where
        F: Fn(u64) -> Option<u64>,
    {
        let Some(dest_id) = dest_container_id else {
            return Ok(());
        };
        if item_id == 0 || dest_id == 0 {
            self.record_denial();
            return Err(InventoryValidationError::InvalidObjectId);
        }
        let mut cursor = Some(dest_id);
        for _ in 0..=self.policy.max_container_depth {
            let Some(cur) = cursor else {
                return Ok(());
            };
            if cur == item_id {
                self.record_denial();
                return Err(InventoryValidationError::ContainerCycle {
                    item_id,
                    dest_container_id: dest_id,
                });
            }
            cursor = parent_of(cur);
        }
        self.record_denial();
        Err(InventoryValidationError::ContainerCycle {
            item_id,
            dest_container_id: dest_id,
        })
    }

    /// Convenience helper validating container parent chain from a `HashMap<child_id, parent_id>`.
    pub fn validate_container_parent_map(
        &mut self,
        item_id: u64,
        dest_container_id: u64,
        parents: &HashMap<u64, u64>,
    ) -> Result<(), InventoryValidationError> {
        self.validate_container_nesting(item_id, Some(dest_container_id), |id| {
            parents.get(&id).copied()
        })
    }

    /// Checks stack bounds (`1..=max_stack_size`) and player slot capacity (`< max_inventory_items`).
    pub fn validate_stack_and_capacity(
        &mut self,
        current_items: usize,
        stack_count: u32,
        adding_new_item: bool,
    ) -> Result<(), InventoryValidationError> {
        if stack_count == 0 || stack_count > self.policy.max_stack_size {
            self.record_denial();
            return Err(InventoryValidationError::StackLimitExceeded {
                stack_count,
                max_stack_size: self.policy.max_stack_size,
            });
        }
        if adding_new_item && current_items >= self.policy.max_inventory_items {
            self.record_denial();
            return Err(InventoryValidationError::InventoryFull {
                current_items,
                max_items: self.policy.max_inventory_items,
            });
        }
        Ok(())
    }

    fn record_denial(&mut self) {
        self.telemetry.violations_total += 1;
        self.telemetry.inventory_denials += 1;
    }
}

pub const DEFAULT_MAX_MELEE_RANGE_M: f32 = 3.5;
pub const DEFAULT_MAX_FIREARM_RANGE_M: f32 = 1200.0;
pub const DEFAULT_MIN_SHOT_INTERVAL_MS: u64 = 45;

/// Tunable bounds for [`CombatValidator`].
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct CombatValidationPolicy {
    pub max_melee_range_m: f32,
    pub max_firearm_range_m: f32,
    pub min_shot_interval_ms: u64,
    pub min_melee_interval_ms: u64,
    pub enable_los_check: bool,
}

impl Default for CombatValidationPolicy {
    fn default() -> Self {
        Self {
            max_melee_range_m: DEFAULT_MAX_MELEE_RANGE_M,
            max_firearm_range_m: DEFAULT_MAX_FIREARM_RANGE_M,
            min_shot_interval_ms: DEFAULT_MIN_SHOT_INTERVAL_MS,
            min_melee_interval_ms: 0,
            enable_los_check: true,
        }
    }
}

/// Specific reason a melee or firearm hit claim was denied by [`CombatValidator`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum CombatViolationKind {
    InvalidCoords,
    DeadAttacker,
    SelfHit,
    MeleeOutOfRange,
    FirearmOutOfRange,
    FireRateExceeded,
    LineOfSightBlocked,
    InvalidTarget,
}

/// Zero-allocation decision returned by [`CombatValidator`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum CombatValidationDecision {
    Allow,
    Deny(CombatViolationKind),
}

/// Counters tracking authoritative melee/firearm validation outcomes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct CombatAntiCheatTelemetry {
    pub total_checks: u64,
    pub allowed_hits: u64,
    pub denied_hits: u64,
    pub invalid_coords: u64,
    pub dead_attacker: u64,
    pub self_hit: u64,
    pub melee_out_of_range: u64,
    pub firearm_out_of_range: u64,
    pub fire_rate_exceeded: u64,
    pub los_blocked: u64,
    pub invalid_target: u64,
}

/// Zero-allocation steady-state combat hit validator enforcing coordinates, liveness,
/// self/target validity, `sqrt`-free melee/firearm range, fire-rate cooldown, and LOS.
#[derive(Debug, Clone, Default)]
pub struct CombatValidator {
    policy: CombatValidationPolicy,
    last_shot_by_attacker: HashMap<u64, (u64, Option<u64>)>,
    last_melee_ms_by_attacker: HashMap<u64, u64>,
    telemetry: CombatAntiCheatTelemetry,
}

impl CombatValidator {
    pub fn new(policy: CombatValidationPolicy) -> Self {
        Self {
            policy,
            last_shot_by_attacker: HashMap::new(),
            last_melee_ms_by_attacker: HashMap::new(),
            telemetry: CombatAntiCheatTelemetry::default(),
        }
    }

    pub fn policy(&self) -> CombatValidationPolicy {
        self.policy
    }

    pub fn set_policy(&mut self, policy: CombatValidationPolicy) {
        self.policy = policy;
    }

    pub fn telemetry(&self) -> CombatAntiCheatTelemetry {
        self.telemetry
    }

    pub fn tracked_attackers_len(&self) -> usize {
        self.last_shot_by_attacker
            .len()
            .max(self.last_melee_ms_by_attacker.len())
    }

    /// Removes per-attacker cooldown entries on client disconnect so memory stays bounded.
    pub fn remove_attacker(&mut self, attacker_id: u64) {
        self.last_shot_by_attacker.remove(&attacker_id);
        self.last_melee_ms_by_attacker.remove(&attacker_id);
    }

    /// Validates an authoritative melee strike (`<= max_melee_range_m`, finite, live attacker).
    pub fn validate_melee_hit(
        &mut self,
        attacker_id: u64,
        attacker_alive: bool,
        attacker_pos: [f32; 3],
        target_id: u64,
        target_pos: [f32; 3],
        now_ms: u64,
    ) -> CombatValidationDecision {
        self.validate_hit_common(
            attacker_id,
            attacker_alive,
            attacker_pos,
            target_id,
            target_pos,
            true,
            now_ms,
            false,
            None,
        )
    }

    /// Validates an authoritative firearm hit (`<= max_firearm_range_m`, fire-rate, LOS, finite).
    #[allow(clippy::too_many_arguments)]
    pub fn validate_firearm_hit(
        &mut self,
        attacker_id: u64,
        attacker_alive: bool,
        attacker_pos: [f32; 3],
        target_id: u64,
        target_pos: [f32; 3],
        los_clear: bool,
        now_ms: u64,
    ) -> CombatValidationDecision {
        self.validate_hit_common(
            attacker_id,
            attacker_alive,
            attacker_pos,
            target_id,
            target_pos,
            los_clear,
            now_ms,
            true,
            None,
        )
    }

    /// Validate a hit already charged against a server-recorded shot. All hits
    /// from that shot share a cooldown, but each needs its own geometry checks.
    pub fn validate_shot_hit(
        &mut self,
        attacker_id: u64,
        attacker_alive: bool,
        target_id: u64,
        target_pos: [f32; 3],
        los_clear: bool,
        shot: &crate::combat::RecentFirearmShot,
    ) -> CombatValidationDecision {
        self.validate_hit_common(
            attacker_id,
            attacker_alive,
            shot.origin,
            target_id,
            target_pos,
            los_clear,
            shot.fired_at_ms,
            true,
            Some(shot.weapon_oid),
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn validate_hit_common(
        &mut self,
        attacker_id: u64,
        attacker_alive: bool,
        attacker_pos: [f32; 3],
        target_id: u64,
        target_pos: [f32; 3],
        los_clear: bool,
        now_ms: u64,
        is_firearm: bool,
        weapon_oid: Option<u64>,
    ) -> CombatValidationDecision {
        self.telemetry.total_checks += 1;

        if attacker_pos.iter().any(|v| !v.is_finite()) || target_pos.iter().any(|v| !v.is_finite()) {
            return self.deny(CombatViolationKind::InvalidCoords);
        }
        if target_id == 0 || attacker_id == 0 {
            return self.deny(CombatViolationKind::InvalidTarget);
        }
        if attacker_id == target_id {
            return self.deny(CombatViolationKind::SelfHit);
        }
        if !attacker_alive {
            return self.deny(CombatViolationKind::DeadAttacker);
        }

        let max_range = if is_firearm {
            self.policy.max_firearm_range_m
        } else {
            self.policy.max_melee_range_m
        };
        if !max_range.is_finite() || max_range <= 0.0 {
            return self.deny(if is_firearm {
                CombatViolationKind::FirearmOutOfRange
            } else {
                CombatViolationKind::MeleeOutOfRange
            });
        }

        let dx = attacker_pos[0] - target_pos[0];
        let dy = attacker_pos[1] - target_pos[1];
        let dz = attacker_pos[2] - target_pos[2];
        let dist_sq = dx * dx + dy * dy + dz * dz;
        if dist_sq > max_range * max_range {
            return self.deny(if is_firearm {
                CombatViolationKind::FirearmOutOfRange
            } else {
                CombatViolationKind::MeleeOutOfRange
            });
        }

        let min_interval_ms = if is_firearm {
            self.policy.min_shot_interval_ms
        } else {
            self.policy.min_melee_interval_ms
        };
        let previous = if is_firearm {
            self.last_shot_by_attacker.get(&attacker_id).copied()
        } else {
            self.last_melee_ms_by_attacker
                .get(&attacker_id)
                .map(|&ms| (ms, None))
        };
        let same_shot = weapon_oid.is_some() && previous == Some((now_ms, weapon_oid));
        if !same_shot
            && min_interval_ms > 0
            && let Some((prev_ms, _)) = previous
            && now_ms.saturating_sub(prev_ms) < min_interval_ms
        {
            return self.deny(CombatViolationKind::FireRateExceeded);
        }

        if is_firearm && self.policy.enable_los_check && !los_clear {
            return self.deny(CombatViolationKind::LineOfSightBlocked);
        }

        if is_firearm {
            self.last_shot_by_attacker
                .insert(attacker_id, (now_ms, weapon_oid));
        } else {
            self.last_melee_ms_by_attacker.insert(attacker_id, now_ms);
        }

        self.telemetry.allowed_hits += 1;
        CombatValidationDecision::Allow
    }

    fn deny(&mut self, kind: CombatViolationKind) -> CombatValidationDecision {
        self.telemetry.denied_hits += 1;
        match kind {
            CombatViolationKind::InvalidCoords => self.telemetry.invalid_coords += 1,
            CombatViolationKind::DeadAttacker => self.telemetry.dead_attacker += 1,
            CombatViolationKind::SelfHit => self.telemetry.self_hit += 1,
            CombatViolationKind::MeleeOutOfRange => self.telemetry.melee_out_of_range += 1,
            CombatViolationKind::FirearmOutOfRange => self.telemetry.firearm_out_of_range += 1,
            CombatViolationKind::FireRateExceeded => self.telemetry.fire_rate_exceeded += 1,
            CombatViolationKind::LineOfSightBlocked => self.telemetry.los_blocked += 1,
            CombatViolationKind::InvalidTarget => self.telemetry.invalid_target += 1,
        }
        CombatValidationDecision::Deny(kind)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn movement_valid_sprint_clamp_prone_mismatch_nan_and_teleport_kick() {
        let mut validator = MovementValidator::new(AntiCheatPolicy::default());
        validator.register_player(1, [6000.0, 10.0, 2000.0]);

        // Valid sprint move (~6.5m in 1s < 6.8 * 1.25 + 0.25 = 8.75m): Accepted
        let ok = validator.validate_player_step(
            1,
            [6006.5, 10.0, 2000.0],
            MovementStance::ErectSprint,
            1.0,
        );
        assert_eq!(ok, MovementCheckOutcome::Accepted);

        // Prone-sprint mismatch: Prone limit is 1.8 * 1.25 + 0.25 = 2.5m/s, moving 6.5m clamps!
        let prone_clamp = validator.validate_player_step(
            1,
            [6013.0, 10.0, 2000.0],
            MovementStance::from_player_input(PlayerStance::Prone, true, false),
            1.0,
        );
        match prone_clamp {
            MovementCheckOutcome::Clamped { clamped_pos, .. } => {
                assert!((clamped_pos[0] - 6009.0).abs() < 1e-4);
            }
            other => panic!("expected Clamped for prone-sprint mismatch, got {other:?}"),
        }
        assert_eq!(validator.player_state(1).unwrap().violation_score, 5);

        // Clean accepted steps decay violation score smoothly.
        for i in 1..=5u32 {
            assert_eq!(
                validator.validate_player_step(
                    1,
                    [6009.0 + i as f32 * 0.5, 10.0, 2000.0],
                    MovementStance::ErectWalk,
                    1.0,
                ),
                MovementCheckOutcome::Accepted
            );
        }
        assert_eq!(validator.player_state(1).unwrap().violation_score, 0);

        // Repeated speed-hack bursts eventually exceed kick_threshold (25 -> kick on 5th violation)
        for step in 1..=4u32 {
            let out = validator.validate_player_step(
                1,
                [6011.5 + step as f32 * 12.0, 10.0, 2000.0],
                MovementStance::ErectSprint,
                1.0,
            );
            assert!(matches!(out, MovementCheckOutcome::Clamped { .. }));
        }
        let kicked = validator.validate_player_step(
            1,
            [6070.0, 10.0, 2000.0],
            MovementStance::ErectSprint,
            1.0,
        );
        assert!(matches!(
            kicked,
            MovementCheckOutcome::RejectedDisconnect { .. }
        ));

        // Teleport jump >= 25m and NaN both reject immediately
        validator.register_player(2, [5000.0, 10.0, 5000.0]);
        assert!(matches!(
            validator.validate_player_step(2, [5040.0, 10.0, 5000.0], MovementStance::ErectSprint, 1.0),
            MovementCheckOutcome::RejectedDisconnect { .. }
        ));
        validator.register_player(3, [5000.0, 10.0, 5000.0]);
        assert!(matches!(
            validator.validate_player_step(3, [f32::NAN, 10.0, 5000.0], MovementStance::ErectWalk, 1.0),
            MovementCheckOutcome::RejectedDisconnect { .. }
        ));
        assert!(validator.telemetry().kicks >= 3);
    }

    #[test]
    fn inventory_reach_double_take_dupe_container_cycle_and_stack_limits() {
        let mut inv = InventoryValidator::new(AntiCheatPolicy::default());
        let p_pos = [1000.0, 10.0, 1000.0];

        // >4.5m reach denied
        assert!(matches!(
            inv.try_acquire_take(500, "alice", p_pos, [1004.6, 10.0, 1000.0], None, Some(10.0)),
            Err(InventoryValidationError::OutOfReach { .. })
        ));

        // <=4.5m succeeds for alice; simultaneous double-take by bob blocked
        inv.try_acquire_take(500, "alice", p_pos, [1003.0, 10.0, 1000.0], None, None)
            .expect("alice acquire");
        assert!(matches!(
            inv.try_acquire_take(500, "bob", p_pos, [1003.0, 10.0, 1000.0], None, None),
            Err(InventoryValidationError::DoubleTakeConflict { object_id: 500 })
        ));

        // Commit custody to alice; bob still blocked by ownership/custody
        inv.commit_custody(500, Some("alice"));
        assert!(matches!(
            inv.check_ownership_or_unclaimed(500, "bob"),
            Err(InventoryValidationError::NotOwner { object_id: 500 })
        ));

        // Container self-nesting and ancestor cycles blocked
        assert!(matches!(
            inv.validate_container_nesting(10, Some(10), |_| None),
            Err(InventoryValidationError::ContainerCycle {
                item_id: 10,
                dest_container_id: 10
            })
        ));
        let mut parents = HashMap::new();
        parents.insert(20, 10);
        parents.insert(30, 20);
        assert!(matches!(
            inv.validate_container_parent_map(10, 30, &parents),
            Err(InventoryValidationError::ContainerCycle {
                item_id: 10,
                dest_container_id: 30
            })
        ));
        // Valid placement of unrelated item 40 inside 30
        inv.validate_container_parent_map(40, 30, &parents)
            .expect("valid non-cyclic container nesting");

        // Stack & capacity checks
        assert!(matches!(
            inv.validate_stack_and_capacity(10, 101, true),
            Err(InventoryValidationError::StackLimitExceeded { .. })
        ));
        assert!(matches!(
            inv.validate_stack_and_capacity(128, 1, true),
            Err(InventoryValidationError::InventoryFull { .. })
        ));
        assert_eq!(inv.telemetry().inventory_denials, 7);
    }

    #[test]
    fn combat_cooldown_counts_shots_and_checks_every_target() {
        use crate::combat::{FirearmSpec, RecentFirearmShot};
        use CombatValidationDecision::{Allow, Deny};
        let mut validator = CombatValidator::default();
        let mut shot = RecentFirearmShot {
            weapon_oid: 123,
            spec: FirearmSpec::from_classname("Saiga"),
            origin: [0.0; 3],
            max_range_m: 100.0,
            fired_at_ms: 100,
            remaining_hits: 3,
        };
        let pos = [0.0, 0.0, 10.0];
        assert_eq!(
            validator.validate_shot_hit(1, true, 2, pos, true, &shot),
            Allow
        );
        assert_eq!(
            validator.validate_shot_hit(1, true, 3, pos, true, &shot),
            Allow
        );
        assert_eq!(
            validator.validate_shot_hit(1, true, 4, pos, false, &shot),
            Deny(CombatViolationKind::LineOfSightBlocked)
        );
        shot.weapon_oid += 1;
        assert_eq!(
            validator.validate_shot_hit(1, true, 2, pos, true, &shot),
            Deny(CombatViolationKind::FireRateExceeded)
        );
        shot.weapon_oid -= 1;
        shot.fired_at_ms += 1;
        assert_eq!(
            validator.validate_shot_hit(1, true, 2, pos, true, &shot),
            Deny(CombatViolationKind::FireRateExceeded)
        );
    }

    #[test]
    fn combat_validator_covers_all_violation_kinds_and_disconnect_cleanup() {
        let mut validator = CombatValidator::new(CombatValidationPolicy {
            min_melee_interval_ms: 25,
            ..CombatValidationPolicy::default()
        });
        let a_pos = [6000.0, 10.0, 2000.0];
        let melee_target = [6002.0, 10.0, 2000.0];
        let far_melee = [6005.0, 10.0, 2000.0];
        let rifle_target = [6400.0, 10.0, 2000.0];
        let too_far_rifle = [7500.0, 10.0, 2000.0];

        // 1. InvalidCoords (NaN/Inf)
        assert_eq!(
            validator.validate_melee_hit(1, true, [f32::NAN, 0.0, 0.0], 2, melee_target, 100),
            CombatValidationDecision::Deny(CombatViolationKind::InvalidCoords)
        );
        assert_eq!(
            validator.validate_firearm_hit(1, true, a_pos, 2, [0.0, f32::INFINITY, 0.0], true, 100),
            CombatValidationDecision::Deny(CombatViolationKind::InvalidCoords)
        );

        // 2. InvalidTarget (target_id == 0)
        assert_eq!(
            validator.validate_melee_hit(1, true, a_pos, 0, melee_target, 100),
            CombatValidationDecision::Deny(CombatViolationKind::InvalidTarget)
        );

        // 3. SelfHit (attacker_id == target_id)
        assert_eq!(
            validator.validate_firearm_hit(1, true, a_pos, 1, a_pos, true, 100),
            CombatValidationDecision::Deny(CombatViolationKind::SelfHit)
        );

        // 4. DeadAttacker
        assert_eq!(
            validator.validate_melee_hit(1, false, a_pos, 2, melee_target, 100),
            CombatValidationDecision::Deny(CombatViolationKind::DeadAttacker)
        );

        // 5. MeleeOutOfRange & valid melee Allow
        assert_eq!(
            validator.validate_melee_hit(1, true, a_pos, 2, far_melee, 100),
            CombatValidationDecision::Deny(CombatViolationKind::MeleeOutOfRange)
        );
        assert_eq!(
            validator.validate_melee_hit(1, true, a_pos, 2, melee_target, 100),
            CombatValidationDecision::Allow
        );

        // 6. FirearmOutOfRange & LineOfSightBlocked & FireRateExceeded
        assert_eq!(
            validator.validate_firearm_hit(1, true, a_pos, 2, too_far_rifle, true, 100),
            CombatValidationDecision::Deny(CombatViolationKind::FirearmOutOfRange)
        );
        assert_eq!(
            validator.validate_firearm_hit(1, true, a_pos, 2, rifle_target, false, 100),
            CombatValidationDecision::Deny(CombatViolationKind::LineOfSightBlocked)
        );
        assert_eq!(
            validator.validate_firearm_hit(1, true, a_pos, 2, rifle_target, true, 100),
            CombatValidationDecision::Allow
        );
        // Too soon after t=100 (< 45ms min_shot_interval_ms)
        assert_eq!(
            validator.validate_firearm_hit(1, true, a_pos, 2, rifle_target, true, 120),
            CombatValidationDecision::Deny(CombatViolationKind::FireRateExceeded)
        );
        // After cooldown elapses -> Allow
        assert_eq!(
            validator.validate_firearm_hit(1, true, a_pos, 2, rifle_target, true, 150),
            CombatValidationDecision::Allow
        );
        assert_eq!(validator.tracked_attackers_len(), 1);

        // Disconnect cleanup clears cooldown entries
        validator.remove_attacker(1);
        assert_eq!(validator.tracked_attackers_len(), 0);

        let t = validator.telemetry();
        assert_eq!(t.allowed_hits, 3);
        assert_eq!(t.denied_hits, 9);
        assert_eq!(t.invalid_coords, 2);
        assert_eq!(t.invalid_target, 1);
        assert_eq!(t.self_hit, 1);
        assert_eq!(t.dead_attacker, 1);
        assert_eq!(t.melee_out_of_range, 1);
        assert_eq!(t.firearm_out_of_range, 1);
        assert_eq!(t.los_blocked, 1);
        assert_eq!(t.fire_rate_exceeded, 1);
    }
}
