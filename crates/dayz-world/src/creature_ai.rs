//! Deterministic, multi-core-capable Infected & Wildlife AI simulation (`CreatureAiWorld`).

mod animation;
#[cfg(test)]
mod encounters;
mod perception;
mod traversal;
use perception::{Goal, Perception};
use traversal::Vault;

use crate::navmesh::{DetourNavMesh, POLY_AREA_GROUND, resolve_nav_surface_y};
use crate::net_id::NetId;
use crate::terrain::TerrainHeightfield;
use crate::wire_codec::CreatureAgrKind;
use crate::wrp_doors::StaticBuildingColliderIndex;
use std::collections::HashMap;
use std::f32::consts::TAU;
use std::sync::Arc;

const DEFAULT_CORPSE_LIFETIME_SECS: f32 = 120.0;
/// Default agent threshold before [`CreatureAiWorld::tick_ai_parallel`] spawns `std::thread::scope`
/// worker threads (calibrated against `BENCHMARK_WAVE8.json` Windows thread-spawn overhead).
pub const DEFAULT_AI_PARALLEL_THRESHOLD: usize = 4096;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CreatureKind {
    Infected,
    Wolf,
    Bear,
    Deer,
    RoeDeer,
    Reindeer,
    Boar,
    Pig,
    Cow,
    Goat,
    Sheep,
    Fox,
    Hare,
    Hen,
}

impl CreatureKind {
    pub const fn is_hostile(self) -> bool {
        matches!(self, Self::Infected | Self::Wolf | Self::Bear)
    }

    pub const fn is_prey(self) -> bool {
        matches!(
            self,
            Self::Deer
                | Self::RoeDeer
                | Self::Reindeer
                | Self::Boar
                | Self::Pig
                | Self::Cow
                | Self::Goat
                | Self::Sheep
                | Self::Fox
                | Self::Hare
                | Self::Hen
        )
    }

    pub const fn base_health(self) -> f32 {
        match self {
            Self::Infected => 100.0,
            Self::Wolf => 160.0,
            Self::Bear => 500.0,
            Self::Deer | Self::Reindeer => 180.0,
            Self::RoeDeer => 120.0,
            Self::Boar | Self::Pig => 150.0,
            Self::Cow => 300.0,
            Self::Goat | Self::Sheep => 110.0,
            Self::Fox => 60.0,
            Self::Hare => 25.0,
            Self::Hen => 20.0,
        }
    }

    pub const fn walk_speed(self) -> f32 {
        match self {
            Self::Infected => 1.5,
            Self::Wolf => 2.8,
            Self::Bear => 2.2,
            Self::Deer | Self::RoeDeer | Self::Reindeer => 2.5,
            Self::Boar | Self::Pig => 2.2,
            Self::Cow => 1.8,
            Self::Goat | Self::Sheep => 2.0,
            Self::Fox | Self::Hare => 2.4,
            Self::Hen => 1.1,
        }
    }

    pub const fn jog_speed(self) -> f32 {
        match self {
            Self::Infected => 3.15,
            Self::Wolf => 5.4,
            Self::Bear => 4.6,
            Self::Deer | Self::RoeDeer | Self::Reindeer => 5.8,
            Self::Boar | Self::Pig => 4.6,
            Self::Cow => 3.8,
            Self::Goat | Self::Sheep => 4.2,
            Self::Fox => 4.8,
            Self::Hare => 4.2,
            Self::Hen => 2.2,
        }
    }

    pub const fn chase_speed(self) -> f32 {
        match self {
            Self::Infected => 4.4,
            Self::Wolf => 8.5,
            Self::Bear => 7.6,
            Self::Deer | Self::RoeDeer | Self::Reindeer => 10.2,
            Self::Boar | Self::Pig => 7.4,
            Self::Cow => 6.0,
            Self::Goat | Self::Sheep => 6.5,
            Self::Fox => 7.5,
            Self::Hare => 6.8,
            Self::Hen => 3.5,
        }
    }

    pub const fn awareness_radius(self) -> f32 {
        match self {
            Self::Infected => 18.0,
            Self::Wolf => 45.0,
            Self::Bear => 38.0,
            Self::Deer | Self::RoeDeer | Self::Reindeer => 42.0,
            Self::Boar | Self::Pig | Self::Cow | Self::Goat | Self::Sheep => 30.0,
            Self::Fox => 26.0,
            Self::Hare => 22.0,
            Self::Hen => 14.0,
        }
    }

    pub const fn attack_range(self) -> f32 {
        match self {
            Self::Infected => 1.45,
            Self::Wolf => 2.1,
            Self::Bear => 2.6,
            Self::Deer
            | Self::RoeDeer
            | Self::Reindeer
            | Self::Boar
            | Self::Pig
            | Self::Cow
            | Self::Goat
            | Self::Sheep
            | Self::Fox
            | Self::Hare
            | Self::Hen => 0.0,
        }
    }

    pub const fn attack_damage(self) -> f32 {
        match self {
            Self::Infected => 8.0,
            Self::Wolf => 24.0,
            Self::Bear => 55.0,
            Self::Deer
            | Self::RoeDeer
            | Self::Reindeer
            | Self::Boar
            | Self::Pig
            | Self::Cow
            | Self::Goat
            | Self::Sheep
            | Self::Fox
            | Self::Hare
            | Self::Hen => 0.0,
        }
    }

    pub const fn attack_cooldown_secs(self) -> f32 {
        match self {
            Self::Infected => 1.55,
            Self::Wolf => 1.1,
            Self::Bear => 1.6,
            Self::Deer
            | Self::RoeDeer
            | Self::Reindeer
            | Self::Boar
            | Self::Pig
            | Self::Cow
            | Self::Goat
            | Self::Sheep
            | Self::Fox
            | Self::Hare
            | Self::Hen => 0.0,
        }
    }

    /// Map this simulation species to its exact `.423` AnimGraph (`.agr`) bitstream family.
    pub const fn agr_kind(self) -> CreatureAgrKind {
        match self {
            Self::Infected => CreatureAgrKind::Infected,
            Self::Wolf => CreatureAgrKind::Wolf,
            Self::Bear => CreatureAgrKind::Bear,
            Self::Deer
            | Self::RoeDeer
            | Self::Reindeer
            | Self::Boar
            | Self::Pig
            | Self::Cow
            | Self::Goat
            | Self::Sheep => CreatureAgrKind::Herbivore,
            Self::Fox | Self::Hare | Self::Hen => CreatureAgrKind::AmbientLife,
        }
    }
}

impl From<CreatureKind> for CreatureAgrKind {
    #[inline]
    fn from(kind: CreatureKind) -> Self {
        kind.agr_kind()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AiBrainState {
    Idle,
    Wander,
    Alert,
    Chase,
    Attack,
    Flee,
    Dead,
}

#[derive(Debug, Clone, PartialEq)]
pub struct CreatureAgent {
    pub id: u64,
    pub net_id: Option<NetId>,
    pub kind: CreatureKind,
    pub class_name: String,
    pub brain: AiBrainState,
    pub position: [f32; 3],
    pub yaw_radians: f32,
    pub velocity: [f32; 3],
    pub home_position: [f32; 3],
    pub patrol_radius: f32,
    pub health: f32,
    pub max_health: f32,
    pub target_player_id: Option<u64>,
    pub state_timer_secs: f32,
    pub attack_cooldown_remaining_secs: f32,
    pub corpse_timer_secs: f32,
    pub alive: bool,
    pub revision: u64,
    pub last_turn_delta_deg: f32,
    pub aggro_memory_secs: f32,
    pub pending_hit_react: Option<u8>,
    pub zone_index: Option<usize>,
    pub detour_sign: i8,
    pub detour_timer_secs: f32,
    pub path_waypoints: Vec<[f32; 3]>,
    pub path_cursor: usize,
    pub path_replan_timer_secs: f32,
    pub path_goal: [f32; 3],
    pub path_reached_goal: bool,
    pub stuck_timer_secs: f32,
    pub stagger_timer_secs: f32,
    pub attack_sequence: u32,
    /// Remaining windup time before an in-flight infected melee swing connects (`ZombieBase.c` `WasHit`).
    pub pending_attack_windup_secs: f32,
    pub pending_attack_target_id: Option<u64>,
    pub pending_attack_damage: f32,
    /// Cooldown preventing `INFECTED_CMD_TURN` spam on consecutive 20 Hz ticks.
    pub turn_cmd_cooldown_secs: f32,
    /// Actual achieved horizontal speed (m/s) after navmesh clamping and separation on the last tick.
    /// `None` before the agent's first simulated step so synthetic tests inspecting `velocity` work.
    pub actual_speed_mps: Option<f32>,
    pub crawling: bool,
    leg_damage: f32,
    vault: Option<Vault>,
    vault_cooldown: f32,
    last_known: Option<[f32; 3]>,
    rng_state: u64,
}

impl CreatureAgent {
    #[inline]
    fn next_unit_f32(&mut self) -> f32 {
        let mut x = self.rng_state.max(1);
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.rng_state = x;
        ((x >> 40) as f32) * (1.0 / 16_777_216.0)
    }

    /// Replicated `infected.agr` `MovementSpeed` (`0.0..=3.0`, `ZombieBase.c:56`):
    /// `0.0 = idle`, `1.0 = walk`, `2.0 = jog`, `3.0 = sprint/chase`.
    #[inline]
    pub fn anim_speed(&self) -> f32 {
        if !self.alive || matches!(self.brain, AiBrainState::Idle | AiBrainState::Dead) {
            return 0.0;
        }
        let desired_h = (self.velocity[0] * self.velocity[0] + self.velocity[2] * self.velocity[2]).sqrt();
        let h_speed = match self.actual_speed_mps {
            Some(actual) => desired_h.min(actual),
            None => desired_h,
        };
        if h_speed <= 0.1 {
            return 0.0;
        }
        match self.brain {
            AiBrainState::Idle | AiBrainState::Dead => 0.0,
            AiBrainState::Wander | AiBrainState::Alert => {
                if h_speed >= self.kind.jog_speed() {
                    2.0
                } else {
                    1.0
                }
            }
            AiBrainState::Chase | AiBrainState::Attack | AiBrainState::Flee => {
                if h_speed >= (self.kind.jog_speed() + self.kind.chase_speed()) * 0.5 {
                    3.0
                } else if h_speed >= (self.kind.walk_speed() + self.kind.jog_speed()) * 0.5 {
                    2.0
                } else {
                    1.0
                }
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct CreatureSpawnZone {
    pub name: String,
    pub kind: CreatureKind,
    pub class_name: String,
    pub center: [f32; 3],
    pub radius: f32,
    pub count: usize,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AiPlayerTarget {
    pub player_id: u64,
    pub position: [f32; 3],
    pub noise_radius: f32,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AiCombatHit {
    pub creature_id: u64,
    pub creature_kind: CreatureKind,
    pub target_player_id: u64,
    pub damage: f32,
}

#[derive(Debug, Clone, PartialEq)]
pub enum CreatureAiEvent {
    Spawned {
        creature_id: u64,
        kind: CreatureKind,
        position: [f32; 3],
    },
    BrainChanged {
        creature_id: u64,
        from: AiBrainState,
        to: AiBrainState,
    },
    AttackHit(AiCombatHit),
    AttackStarted {
        creature_id: u64,
    },
    Died {
        creature_id: u64,
        kind: CreatureKind,
    },
    Despawned {
        creature_id: u64,
    },
}

const OBSTACLE_CELL_SIZE_M: f32 = 32.0;

#[derive(Debug, Clone, Default)]
pub struct ObstacleGrid {
    cells: HashMap<(i32, i32), Vec<([f32; 2], f32)>>,
}

impl ObstacleGrid {
    pub fn from_circles(circles: impl IntoIterator<Item = ([f32; 2], f32)>) -> Self {
        let mut cells: HashMap<(i32, i32), Vec<([f32; 2], f32)>> = HashMap::new();
        for (center, radius) in circles {
            if !center[0].is_finite() || !center[1].is_finite() || !radius.is_finite() || radius <= 0.0
            {
                continue;
            }
            let min_cx = ((center[0] - radius) / OBSTACLE_CELL_SIZE_M).floor() as i32;
            let max_cx = ((center[0] + radius) / OBSTACLE_CELL_SIZE_M).floor() as i32;
            let min_cz = ((center[1] - radius) / OBSTACLE_CELL_SIZE_M).floor() as i32;
            let max_cz = ((center[1] + radius) / OBSTACLE_CELL_SIZE_M).floor() as i32;
            for cx in min_cx..=max_cx {
                for cz in min_cz..=max_cz {
                    cells.entry((cx, cz)).or_default().push((center, radius));
                }
            }
        }
        Self { cells }
    }

    pub fn is_empty(&self) -> bool {
        self.cells.is_empty()
    }

    pub fn resolve_slide(&self, prev_x: f32, prev_z: f32, mut next_x: f32, mut next_z: f32) -> (f32, f32) {
        if self.cells.is_empty() {
            return (next_x, next_z);
        }
        let cx = (next_x / OBSTACLE_CELL_SIZE_M).floor() as i32;
        let cz = (next_z / OBSTACLE_CELL_SIZE_M).floor() as i32;
        if let Some(list) = self.cells.get(&(cx, cz)) {
            for &(center, radius) in list {
                let eff_r = radius + 0.55;
                let dx = next_x - center[0];
                let dz = next_z - center[1];
                let d2 = dx * dx + dz * dz;
                if d2 < eff_r * eff_r {
                    let dist = d2.sqrt();
                    if dist > 1e-4 {
                        next_x = center[0] + (dx / dist) * eff_r;
                        next_z = center[1] + (dz / dist) * eff_r;
                    } else {
                        let pdx = prev_x - center[0];
                        let pdz = prev_z - center[1];
                        let pdist = (pdx * pdx + pdz * pdz).sqrt().max(1e-4);
                        next_x = center[0] + (pdx / pdist) * eff_r;
                        next_z = center[1] + (pdz / pdist) * eff_r;
                    }
                }
            }
        }
        (next_x, next_z)
    }

    pub fn contains_point(&self, x: f32, z: f32, pad: f32) -> bool {
        if self.cells.is_empty() {
            return false;
        }
        let cx = (x / OBSTACLE_CELL_SIZE_M).floor() as i32;
        let cz = (z / OBSTACLE_CELL_SIZE_M).floor() as i32;
        if let Some(list) = self.cells.get(&(cx, cz)) {
            for &(center, radius) in list {
                let eff_r = radius + pad;
                let dx = x - center[0];
                let dz = z - center[1];
                if dx * dx + dz * dz <= eff_r * eff_r {
                    return true;
                }
            }
        }
        false
    }
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct AiTickOutcome {
    pub agents_stepped: usize,
    pub combat_hits: Vec<AiCombatHit>,
    pub events: Vec<CreatureAiEvent>,
    pub active_count: usize,
    pub corpse_despawned: usize,
}

/// Dense SoA-friendly Infected & Wildlife AI simulation supporting sequential and
/// multi-core (`std::thread::scope`) updates with identical deterministic behavior.
#[derive(Debug, Clone)]
pub struct CreatureAiWorld {
    agents: Vec<CreatureAgent>,
    id_to_index: HashMap<u64, usize>,
    next_id: u64,
    max_total_creatures: usize,
    corpse_lifetime_secs: f32,
    obstacles: ObstacleGrid,
    static_colliders: Option<StaticBuildingColliderIndex>,
    navmesh: Option<Arc<DetourNavMesh>>,
    closed_doors: Vec<[f32; 3]>,
    open_doors: Vec<[f32; 3]>,
    perception: Perception,
    world_rng_state: u64,
    revision: u64,
}

impl Default for CreatureAiWorld {
    fn default() -> Self {
        Self::new(2048)
    }
}

impl CreatureAiWorld {
    pub fn new(max_total_creatures: usize) -> Self {
        Self::with_seed(max_total_creatures, 0xD472_A19E_55C0_7731)
    }

    pub fn with_seed(max_total_creatures: usize, seed: u64) -> Self {
        Self {
            agents: Vec::new(),
            id_to_index: HashMap::new(),
            next_id: 1,
            max_total_creatures,
            corpse_lifetime_secs: DEFAULT_CORPSE_LIFETIME_SECS,
            obstacles: ObstacleGrid::default(),
            static_colliders: None,
            navmesh: None,
            closed_doors: Vec::new(),
            open_doors: Vec::new(),
            perception: Perception::default(),
            world_rng_state: seed.max(1),
            revision: 0,
        }
    }

    pub fn set_obstacles(&mut self, circles: impl IntoIterator<Item = ([f32; 2], f32)>) {
        self.obstacles = ObstacleGrid::from_circles(circles);
    }

    pub fn set_static_colliders(&mut self, index: StaticBuildingColliderIndex) {
        self.static_colliders = (!index.is_empty()).then_some(index);
    }

    pub fn set_navmesh(&mut self, navmesh: Arc<DetourNavMesh>) {
        self.navmesh = Some(navmesh);
    }

    /// Clear any loaded navmesh (useful for synthetic terrain-only test harnesses).
    pub fn clear_navmesh(&mut self) {
        self.navmesh = None;
    }

    pub fn navmesh(&self) -> Option<&Arc<DetourNavMesh>> {
        self.navmesh.as_ref()
    }

    /// Publish both sets together so each cached path is invalidated once.
    pub fn set_door_positions(&mut self, open: Vec<[f32; 3]>, closed: Vec<[f32; 3]>) {
        self.open_doors = open;
        self.closed_doors = closed;
        self.invalidate_door_paths();
    }

    pub fn set_closed_doors(&mut self, doors: Vec<[f32; 3]>) {
        self.closed_doors = doors;
        self.invalidate_door_paths();
    }

    pub fn closed_doors(&self) -> &[[f32; 3]] {
        &self.closed_doors
    }

    pub fn set_open_doors(&mut self, doors: Vec<[f32; 3]>) {
        self.open_doors = doors;
        self.invalidate_door_paths();
    }

    fn invalidate_door_paths(&mut self) {
        for agent in &mut self.agents {
            agent.path_replan_timer_secs = 0.;
            agent.path_waypoints.clear();
            agent.path_cursor = 0;
        }
    }

    pub fn open_doors(&self) -> &[[f32; 3]] {
        &self.open_doors
    }

    /// Returns `true` and arms `turn_cmd_cooldown_secs` iff this creature is ready to emit
    /// a new one-shot `INFECTED_CMD_TURN` graph command.
    pub fn try_consume_turn_cmd_cooldown(&mut self, creature_id: u64, cooldown_secs: f32) -> bool {
        let Some(&idx) = self.id_to_index.get(&creature_id) else {
            return false;
        };
        let Some(agent) = self.agents.get_mut(idx) else {
            return false;
        };
        if agent.turn_cmd_cooldown_secs > 0.0 {
            return false;
        }
        agent.turn_cmd_cooldown_secs = cooldown_secs.max(0.0);
        true
    }

    pub fn obstacles(&self) -> &ObstacleGrid {
        &self.obstacles
    }

    pub fn set_corpse_lifetime_secs(&mut self, secs: f32) {
        if secs.is_finite() && secs >= 0.0 {
            self.corpse_lifetime_secs = secs;
        }
    }

    pub fn len(&self) -> usize {
        self.agents.len()
    }

    pub fn is_empty(&self) -> bool {
        self.agents.is_empty()
    }

    pub fn active_count(&self) -> usize {
        self.agents.iter().filter(|a| a.alive).count()
    }

    pub fn agents(&self) -> &[CreatureAgent] {
        &self.agents
    }

    pub fn agent(&self, id: u64) -> Option<&CreatureAgent> {
        self.id_to_index
            .get(&id)
            .and_then(|&idx| self.agents.get(idx))
    }

    pub fn bind_net_id(&mut self, creature_id: u64, net_id: NetId) -> bool {
        if let Some(&idx) = self.id_to_index.get(&creature_id)
            && let Some(agent) = self.agents.get_mut(idx)
        {
            agent.net_id = Some(net_id);
            return true;
        }
        false
    }

    fn next_world_unit_f32(&mut self) -> f32 {
        let mut x = self.world_rng_state.max(1);
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.world_rng_state = x;
        ((x >> 40) as f32) * (1.0 / 16_777_216.0)
    }

    /// Deterministically spawn one creature clamped to valid terrain if `terrain` is provided.
    pub fn spawn_agent(
        &mut self,
        kind: CreatureKind,
        class_name: impl Into<String>,
        mut position: [f32; 3],
        patrol_radius: f32,
        terrain: Option<&TerrainHeightfield>,
    ) -> Option<u64> {
        if self.agents.len() >= self.max_total_creatures || !position.iter().all(|v| v.is_finite())
        {
            return None;
        }
        if let Some(tf) = terrain {
            if !tf.contains(position[0], position[2]) {
                return None;
            }
            let terrain_y = tf.height_at(position[0], position[2]).ok()?;
            if let Some(nm) = self.navmesh.as_deref()
                && let Some((_, nav_pos, poly_area)) = nm.find_nearest_poly_with_doors(
                    [position[0], position[1].max(terrain_y), position[2]],
                    [2.0, 6.0, 2.0],
                    &self.closed_doors,
                    &self.open_doors,
                )
            {
                position[1] = resolve_nav_surface_y(
                    position[0],
                    position[2],
                    nav_pos[1],
                    poly_area,
                    Some(tf),
                );
            } else {
                position[1] = terrain_y;
            }
        }
        let id = self.next_id;
        self.next_id += 1;
        self.revision += 1;
        let max_health = kind.base_health();
        let yaw = self.next_world_unit_f32() * TAU;
        let state_timer_secs = 0.5 + self.next_world_unit_f32() * 1.5;
        let seed = self
            .world_rng_state
            .wrapping_mul(0x9E37_79B9_7F4A_7C15)
            ^ id.wrapping_mul(0xBF58_476D_1CE4_E5B9);
        let idx = self.agents.len();
        self.agents.push(CreatureAgent {
            id,
            net_id: None,
            kind,
            class_name: class_name.into(),
            brain: AiBrainState::Idle,
            position,
            yaw_radians: yaw,
            velocity: [0.0, 0.0, 0.0],
            home_position: position,
            patrol_radius: patrol_radius.max(1.0),
            health: max_health,
            max_health,
            target_player_id: None,
            state_timer_secs,
            attack_cooldown_remaining_secs: 0.0,
            corpse_timer_secs: 0.0,
            alive: true,
            revision: self.revision,
            last_turn_delta_deg: 0.0,
            aggro_memory_secs: 0.0,
            pending_hit_react: None,
            zone_index: None,
            detour_sign: 0,
            detour_timer_secs: 0.0,
            path_waypoints: Vec::new(),
            path_cursor: 0,
            path_replan_timer_secs: 0.0,
            path_goal: position,
            path_reached_goal: false,
            stuck_timer_secs: 0.0,
            stagger_timer_secs: 0.0,
            attack_sequence: 0,
            pending_attack_windup_secs: 0.0,
            pending_attack_target_id: None,
            pending_attack_damage: 0.0,
            turn_cmd_cooldown_secs: 0.0,
            actual_speed_mps: None,
            crawling: false,
            leg_damage: 0.,
            vault: None,
            vault_cooldown: 0.,
            last_known: None,
            rng_state: seed.max(1),
        });
        self.id_to_index.insert(id, idx);
        Some(id)
    }

    pub fn set_agent_zone(&mut self, creature_id: u64, zone_idx: usize) {
        if let Some(&idx) = self.id_to_index.get(&creature_id)
            && let Some(agent) = self.agents.get_mut(idx)
        {
            agent.zone_index = Some(zone_idx);
        }
    }

    /// Immediately despawn a creature by ID (used by proximity zone unloading).
    pub fn despawn_agent(&mut self, creature_id: u64) -> bool {
        let Some(idx) = self.id_to_index.remove(&creature_id) else {
            return false;
        };
        self.agents.swap_remove(idx);
        if let Some(moved) = self.agents.get(idx) {
            self.id_to_index.insert(moved.id, idx);
        }
        true
    }

    /// Pop and clear any queued hit-react (`1` = light hit, `2` = heavy hit).
    pub fn take_pending_hit_react(&mut self, creature_id: u64) -> Option<u8> {
        let &idx = self.id_to_index.get(&creature_id)?;
        self.agents.get_mut(idx)?.pending_hit_react.take()
    }

    /// Deterministically populate creatures across `zones` respecting `max_total_creatures` and terrain bounds.
    pub fn spawn_from_zones(
        &mut self,
        zones: &[CreatureSpawnZone],
        terrain: Option<&TerrainHeightfield>,
    ) -> usize {
        let mut spawned = 0usize;
        for zone in zones {
            let safe_radius = if zone.radius.is_finite() && zone.radius > 0.0 {
                zone.radius
            } else {
                5.0
            };
            for _ in 0..zone.count {
                if self.agents.len() >= self.max_total_creatures {
                    return spawned;
                }
                let angle = self.next_world_unit_f32() * TAU;
                let dist = self.next_world_unit_f32().sqrt() * safe_radius;
                let pos = [
                    zone.center[0] + angle.cos() * dist,
                    zone.center[1],
                    zone.center[2] + angle.sin() * dist,
                ];
                if self
                    .spawn_agent(
                        zone.kind,
                        zone.class_name.clone(),
                        pos,
                        safe_radius.max(12.0),
                        terrain,
                    )
                    .is_some()
                {
                    spawned += 1;
                }
            }
        }
        spawned
    }

    /// Apply damage to a live creature; transitions to `Dead` at `<= 0.0`.
    pub fn apply_damage(&mut self, creature_id: u64, damage: f32) -> Option<(bool, f32)> {
        self.apply_damage_with_attacker(creature_id, damage, None)
    }

    /// Apply damage and immediately aggro living infected/hostiles onto `attacker_player_id`.
    pub fn apply_damage_with_attacker(
        &mut self,
        creature_id: u64,
        damage: f32,
        attacker_player_id: Option<u64>,
    ) -> Option<(bool, f32)> {
        self.apply_localized_damage(creature_id, damage, attacker_player_id, false)
    }

    pub fn apply_localized_damage(
        &mut self,
        creature_id: u64,
        damage: f32,
        attacker_player_id: Option<u64>,
        leg_hit: bool,
    ) -> Option<(bool, f32)> {
        if !damage.is_finite() || damage < 0.0 {
            return None;
        }
        let &idx = self.id_to_index.get(&creature_id)?;
        let agent = self.agents.get_mut(idx)?;
        if !agent.alive || damage == 0.0 {
            return Some((false, agent.health));
        }
        self.revision += 1;
        agent.revision = self.revision;
        agent.health = (agent.health - damage).max(0.0);
        agent.cancel_vault();
        if agent.health == 0.0 {
            agent.alive = false;
            agent.brain = AiBrainState::Dead;
            agent.velocity = [0.0, 0.0, 0.0];
            agent.actual_speed_mps = Some(0.0);
            agent.corpse_timer_secs = self.corpse_lifetime_secs;
            agent.pending_attack_windup_secs = 0.0;
            agent.pending_attack_target_id = None;
            agent.pending_attack_damage = 0.0;
            Some((true, 0.0))
        } else {
            agent.pending_hit_react = Some(if damage >= 35.0 { 2 } else { 1 });
            if agent.kind == CreatureKind::Infected {
                if leg_hit {
                    agent.leg_damage += damage;
                    agent.crawling = agent.leg_damage / agent.max_health >= 0.30;
                }
                agent.stagger_timer_secs = if damage >= 15.0 { 0.70 } else { 0.45 };
                agent.attack_cooldown_remaining_secs =
                    agent.attack_cooldown_remaining_secs.max(0.65);
                agent.pending_attack_windup_secs = 0.0;
                agent.pending_attack_target_id = None;
                agent.pending_attack_damage = 0.0;
                agent.velocity = [0.0, 0.0, 0.0];
                agent.actual_speed_mps = Some(0.0);
            }
            if let Some(pid) = attacker_player_id {
                agent.last_known = None;
                agent.target_player_id = Some(pid);
                agent.aggro_memory_secs = 12.0;
                agent.brain = if agent.kind.is_prey() {
                    AiBrainState::Flee
                } else {
                    AiBrainState::Chase
                };
            }
            Some((false, agent.health))
        }
    }

    /// Sequentially advance AI state for up to `max_agents` (or all) agents.
    pub fn step_ai(
        &mut self,
        dt_secs: f32,
        players: &[AiPlayerTarget],
        terrain: Option<&TerrainHeightfield>,
        max_agents: Option<usize>,
    ) -> AiTickOutcome {
        if !dt_secs.is_finite() || dt_secs <= 0.0 || self.agents.is_empty() {
            return AiTickOutcome {
                active_count: self.active_count(),
                ..Default::default()
            };
        }
        let step_count = max_agents.unwrap_or(self.agents.len()).min(self.agents.len());
        self.revision += 1;
        let tick_rev = self.revision;
        self.perception.advance(dt_secs);
        let perception = &self.perception;

        let mut outcome = AiTickOutcome {
            agents_stepped: step_count,
            ..Default::default()
        };
        let pre_step_xz: Vec<[f32; 2]> = self.agents[..step_count]
            .iter()
            .map(|a| [a.position[0], a.position[2]])
            .collect();
        let obstacles = &self.obstacles;
        let static_colliders = self.static_colliders.as_ref();
        let navmesh = self.navmesh.as_deref();
        let closed_doors = &self.closed_doors;
        let open_doors = &self.open_doors;
        for agent in &mut self.agents[..step_count] {
            step_single_agent(
                agent,
                dt_secs,
                players,
                perception,
                terrain,
                obstacles,
                static_colliders,
                navmesh,
                closed_doors,
                open_doors,
                tick_rev,
                &mut outcome.combat_hits,
                &mut outcome.events,
            );
        }
        self.apply_infected_separation(step_count, terrain);
        update_actual_speeds_ema(&mut self.agents[..step_count], &pre_step_xz, dt_secs);
        self.cleanup_expired_corpses(&mut outcome);
        outcome.active_count = self.active_count();
        outcome
    }

    /// Parallel counterpart to [`Self::step_ai`] partitioning across `std::thread::scope` when
    /// `step_count >= DEFAULT_AI_PARALLEL_THRESHOLD` (`4096`), producing identical state, hits,
    /// and events in deterministic agent order.
    pub fn tick_ai_parallel(
        &mut self,
        dt_secs: f32,
        players: &[AiPlayerTarget],
        terrain: Option<&TerrainHeightfield>,
        max_agents: Option<usize>,
    ) -> AiTickOutcome {
        self.tick_ai_parallel_with_threshold(
            dt_secs,
            players,
            terrain,
            max_agents,
            DEFAULT_AI_PARALLEL_THRESHOLD,
        )
    }

    /// Parameterized counterpart to [`Self::tick_ai_parallel`] engaging `std::thread::scope`
    /// worker partitioning when `step_count >= parallel_threshold`.
    pub fn tick_ai_parallel_with_threshold(
        &mut self,
        dt_secs: f32,
        players: &[AiPlayerTarget],
        terrain: Option<&TerrainHeightfield>,
        max_agents: Option<usize>,
        parallel_threshold: usize,
    ) -> AiTickOutcome {
        let step_count = max_agents.unwrap_or(self.agents.len()).min(self.agents.len());
        let workers = std::thread::available_parallelism()
            .map(usize::from)
            .unwrap_or(1)
            .min(step_count);
        if !dt_secs.is_finite()
            || dt_secs <= 0.0
            || step_count < parallel_threshold.max(1)
            || workers <= 1
        {
            return self.step_ai(dt_secs, players, terrain, max_agents);
        }

        self.revision += 1;
        let tick_rev = self.revision;
        self.perception.advance(dt_secs);
        let perception = &self.perception;
        let chunk_size = step_count.div_ceil(workers);

        let pre_step_xz: Vec<[f32; 2]> = self.agents[..step_count]
            .iter()
            .map(|a| [a.position[0], a.position[2]])
            .collect();
        let obstacles = &self.obstacles;
        let static_colliders = self.static_colliders.as_ref();
        let navmesh = self.navmesh.as_deref();
        let closed_doors = &self.closed_doors;
        let open_doors = &self.open_doors;
        let chunk_outputs: Vec<(Vec<AiCombatHit>, Vec<CreatureAiEvent>)> =
            std::thread::scope(|s| {
                let mut handles = Vec::with_capacity(workers);
                for chunk in self.agents[..step_count].chunks_mut(chunk_size) {
                    handles.push(s.spawn(move || {
                        let mut hits = Vec::new();
                        let mut events = Vec::new();
                        for agent in chunk {
                            step_single_agent(
                                agent,
                                dt_secs,
                                players,
                                perception,
                                terrain,
                                obstacles,
                                static_colliders,
                                navmesh,
                                closed_doors,
                                open_doors,
                                tick_rev,
                                &mut hits,
                                &mut events,
                            );
                        }
                        (hits, events)
                    }));
                }
                handles
                    .into_iter()
                    .map(|h| h.join().expect("creature AI worker panicked"))
                    .collect()
            });

        let mut outcome = AiTickOutcome {
            agents_stepped: step_count,
            ..Default::default()
        };
        for (hits, events) in chunk_outputs {
            outcome.combat_hits.extend(hits);
            outcome.events.extend(events);
        }
        self.apply_infected_separation(step_count, terrain);
        update_actual_speeds_ema(&mut self.agents[..step_count], &pre_step_xz, dt_secs);
        self.cleanup_expired_corpses(&mut outcome);
        outcome.active_count = self.active_count();
        outcome
    }

    /// Gently separate overlapping chasing/attacking infected so packs spread around the player.
    fn apply_infected_separation(&mut self, step_count: usize, terrain: Option<&TerrainHeightfield>) {
        const MIN_SEP_M: f32 = 0.70;
        const MIN_SEP_SQ: f32 = MIN_SEP_M * MIN_SEP_M;
        const MAX_PUSH_M: f32 = 0.15;

        let active_infected: Vec<(u64, [f32; 3])> = self.agents[..step_count]
            .iter()
            .filter(|a| {
                a.alive
                    && a.kind == CreatureKind::Infected
                    && matches!(a.brain, AiBrainState::Chase | AiBrainState::Attack)
            })
            .map(|a| (a.id, a.position))
            .collect();
        if active_infected.len() < 2 {
            return;
        }

        let static_colliders = self.static_colliders.as_ref();
        let navmesh = self.navmesh.as_deref();
        let closed_doors = &self.closed_doors;
        let open_doors = &self.open_doors;

        for agent in &mut self.agents[..step_count] {
            if !agent.alive
                || agent.kind != CreatureKind::Infected
                || agent.is_vaulting()
                || agent.stagger_timer_secs > 0.0
                || !matches!(agent.brain, AiBrainState::Chase | AiBrainState::Attack)
            {
                continue;
            }
            let mut push_x = 0.0f32;
            let mut push_z = 0.0f32;
            for &(other_id, other_pos) in &active_infected {
                if other_id == agent.id {
                    continue;
                }
                let dx = agent.position[0] - other_pos[0];
                let dz = agent.position[2] - other_pos[2];
                let dy = (agent.position[1] - other_pos[1]).abs();
                if dy > 1.8 {
                    continue;
                }
                let d2 = dx * dx + dz * dz;
                if d2 < MIN_SEP_SQ {
                    let (nx, nz, weight) = if d2 > 1e-6 {
                        let d = d2.sqrt();
                        (dx / d, dz / d, (MIN_SEP_M - d) / MIN_SEP_M)
                    } else {
                        let sign = if agent.id > other_id { 1.0 } else { -1.0 };
                        (sign, 0.0, 1.0)
                    };
                    push_x += nx * weight * 0.10;
                    push_z += nz * weight * 0.10;
                }
            }
            let mag = push_x.hypot(push_z);
            if mag <= 1e-4 {
                continue;
            }
            if mag > MAX_PUSH_M {
                let s = MAX_PUSH_M / mag;
                push_x *= s;
                push_z *= s;
            }
            let cand_x = agent.position[0] + push_x;
            let cand_z = agent.position[2] + push_z;
            if let Some((next_pos, _)) = resolve_ai_step(
                agent.position,
                cand_x,
                cand_z,
                terrain,
                static_colliders,
                navmesh,
                closed_doors,
                open_doors,
            ) {
                agent.position = next_pos;
                agent.revision = self.revision;
            }
        }
    }

    fn cleanup_expired_corpses(&mut self, outcome: &mut AiTickOutcome) {
        let mut idx = 0usize;
        while idx < self.agents.len() {
            if !self.agents[idx].alive && self.agents[idx].corpse_timer_secs <= 0.0 {
                let removed = self.agents.swap_remove(idx);
                self.id_to_index.remove(&removed.id);
                if let Some(moved) = self.agents.get(idx) {
                    self.id_to_index.insert(moved.id, idx);
                }
                outcome.corpse_despawned += 1;
                outcome.events.push(CreatureAiEvent::Despawned {
                    creature_id: removed.id,
                });
            } else {
                idx += 1;
            }
        }
    }
}

#[inline]
fn update_actual_speeds_ema(agents: &mut [CreatureAgent], pre_step_xz: &[[f32; 2]], dt_secs: f32) {
    let inv_dt = 1.0 / dt_secs.max(1e-4);
    for (agent, &[px, pz]) in agents.iter_mut().zip(pre_step_xz.iter()) {
        let disp = (agent.position[0] - px).hypot(agent.position[2] - pz);
        let instant = disp * inv_dt;
        let desired_h = agent.velocity[0].hypot(agent.velocity[2]);
        let smoothed = if desired_h <= 0.1 {
            0.0
        } else {
            match agent.actual_speed_mps {
                Some(prev) if instant <= 0.05 && prev < 0.4 => 0.0,
                Some(prev) => prev * 0.65 + instant * 0.35,
                None => instant,
            }
        };
        agent.actual_speed_mps = Some(smoothed);
    }
}

#[inline]
fn wrap_angle_diff(from: f32, to: f32) -> f32 {
    let mut d = (to - from) % TAU;
    if d > std::f32::consts::PI {
        d -= TAU;
    } else if d < -std::f32::consts::PI {
        d += TAU;
    }
    d
}

#[inline]
fn steer_yaw(agent: &mut CreatureAgent, target_yaw: f32, max_rate_rad_s: f32, dt_secs: f32) {
    let diff = wrap_angle_diff(agent.yaw_radians, target_yaw);
    let max_step = max_rate_rad_s * dt_secs;
    let applied = diff.clamp(-max_step, max_step);
    agent.yaw_radians = (agent.yaw_radians + applied).rem_euclid(TAU);
    agent.last_turn_delta_deg = diff.to_degrees().clamp(-180.0, 180.0);
}

#[inline]
#[allow(clippy::too_many_arguments)]
fn resolve_ai_step(
    old_pos: [f32; 3],
    next_x: f32,
    next_z: f32,
    terrain: Option<&TerrainHeightfield>,
    static_colliders: Option<&StaticBuildingColliderIndex>,
    navmesh: Option<&DetourNavMesh>,
    closed_doors: &[[f32; 3]],
    open_doors: &[[f32; 3]],
) -> Option<([f32; 3], bool)> {
    let checked = |p, hit| {
        (!static_colliders.is_some_and(|sc| {
            sc.features.barrier_crossed(old_pos, p).is_some()
                || sc.blocks_movement(old_pos, p, 1.65)
        }))
        .then_some((p, hit))
    };
    if let Some(nm) = navmesh {
        if let Some(mv) = nm.move_along_surface_with_doors(
            old_pos,
            [next_x, old_pos[1], next_z],
            closed_doors,
            open_doors,
        ) {
            let y = resolve_nav_surface_y(
                mv.position[0],
                mv.position[2],
                mv.position[1],
                mv.poly_area,
                terrain,
            );
            if mv.poly_area == POLY_AREA_GROUND
                && let Some(tf) = terrain
                && (!tf.contains(mv.position[0], mv.position[2]) || y < -0.75)
            {
                return None;
            }
            return checked([mv.position[0], y, mv.position[2]], mv.hit_wall);
        }
        // If spawned/pushed slightly off navmesh, steer gently back onto nearest walkable polygon
        // rather than falling through onto raw terrain inside buildings/obstacles.
        if let Some((_, near_pos, poly_area)) =
            nm.find_nearest_poly_with_doors(old_pos, [4.0, 6.0, 4.0], closed_doors, open_doors)
        {
            let dx = near_pos[0] - old_pos[0];
            let dz = near_pos[2] - old_pos[2];
            let dist = dx.hypot(dz);
            let step_cap = (next_x - old_pos[0]).hypot(next_z - old_pos[2]).max(0.05);
            let (rx, rz) = if dist <= step_cap || dist <= 1e-4 {
                (near_pos[0], near_pos[2])
            } else {
                let s = step_cap / dist;
                (old_pos[0] + dx * s, old_pos[2] + dz * s)
            };
            let ry = resolve_nav_surface_y(rx, rz, near_pos[1], poly_area, terrain);
            return checked([rx, ry, rz], true);
        }
        return None;
    }

    let mut next_y = old_pos[1];
    if let Some(tf) = terrain {
        if !tf.contains(next_x, next_z) {
            return None;
        }
        if let Ok(h) = tf.height_at(next_x, next_z) {
            if h < -0.75 {
                return None;
            }
            next_y = h;
        }
    }
    if static_colliders.is_some_and(|sc| {
        sc.segment_intersects_static(
            [old_pos[0], old_pos[1] + 0.9, old_pos[2]],
            [next_x, next_y + 0.9, next_z],
        )
    }) {
        return None;
    }
    checked([next_x, next_y, next_z], false)
}

#[allow(clippy::too_many_arguments)]
fn step_single_agent(
    agent: &mut CreatureAgent,
    dt_secs: f32,
    players: &[AiPlayerTarget],
    perception: &Perception,
    terrain: Option<&TerrainHeightfield>,
    obstacles: &ObstacleGrid,
    static_colliders: Option<&StaticBuildingColliderIndex>,
    navmesh: Option<&DetourNavMesh>,
    closed_doors: &[[f32; 3]],
    open_doors: &[[f32; 3]],
    tick_rev: u64,
    hits_out: &mut Vec<AiCombatHit>,
    events_out: &mut Vec<CreatureAiEvent>,
) {
    if !agent.alive || agent.brain == AiBrainState::Dead {
        agent.corpse_timer_secs = (agent.corpse_timer_secs - dt_secs).max(0.0);
        return;
    }

    let prev_attack_cooldown = agent.attack_cooldown_remaining_secs;
    agent.attack_cooldown_remaining_secs =
        (agent.attack_cooldown_remaining_secs - dt_secs).max(0.0);
    let post_cooldown_dt = (dt_secs - prev_attack_cooldown).max(0.0);
    agent.stagger_timer_secs = (agent.stagger_timer_secs - dt_secs).max(0.0);
    agent.detour_timer_secs = (agent.detour_timer_secs - dt_secs).max(0.0);
    let mesh_visible = |a: [f32; 3], b: [f32; 3]| {
        !static_colliders.is_some_and(|sc| sc.mesh_occludes(
            [a[0], a[1] + 1.2, a[2]],
            [b[0], b[1] + 1.2, b[2]],
        ))
    };
    agent.path_replan_timer_secs = (agent.path_replan_timer_secs - dt_secs).max(0.0);
    agent.turn_cmd_cooldown_secs = (agent.turn_cmd_cooldown_secs - dt_secs).max(0.0);
    let prev_brain = agent.brain;
    agent.vault_cooldown = (agent.vault_cooldown - dt_secs).max(0.);
    if let Some(vault) = agent.vault {
        agent.advance_vault(vault, dt_secs, tick_rev);
        return;
    }

    if agent.stagger_timer_secs > 0.0 {
        agent.pending_attack_windup_secs = 0.0;
        agent.pending_attack_target_id = None;
        agent.pending_attack_damage = 0.0;
        agent.velocity = [0.0, 0.0, 0.0];
        agent.last_turn_delta_deg = 0.0;
        return;
    }

    // Complete any in-flight infected melee swing windup (`ZombieBase.c` `WasHit()` timing).
    let mut completed_swing_this_tick = false;
    if let Some(pending_pid) = agent.pending_attack_target_id {
        agent.pending_attack_windup_secs = (agent.pending_attack_windup_secs - dt_secs).max(0.0);
        if agent.pending_attack_windup_secs <= 0.0 {
            completed_swing_this_tick = true;
            let dmg = agent.pending_attack_damage;
            agent.pending_attack_target_id = None;
            agent.pending_attack_damage = 0.0;
            // Recovery time before starting the next 0.35s swing windup so hit-to-hit cadence stays 1.55s.
            const INFECTED_SWING_WINDUP_SECS: f32 = 0.35;
            agent.attack_cooldown_remaining_secs =
                (agent.kind.attack_cooldown_secs() - INFECTED_SWING_WINDUP_SECS).max(0.0);
            if let Some(target_p) = players.iter().find(|p| p.player_id == pending_pid) {
                let reach = agent.kind.attack_range() + 0.20;
                let dx = target_p.position[0] - agent.position[0];
                let dz = target_p.position[2] - agent.position[2];
                let dist = (dx * dx + dz * dz).sqrt();
                let dy_abs = (target_p.position[1] - agent.position[1]).abs();
                let fx = agent.yaw_radians.sin();
                let fz = agent.yaw_radians.cos();
                let in_front = (dx * fx + dz * fz) >= dist * 65.0_f32.to_radians().cos();
                let in_reach = in_front && dist <= reach && dy_abs <= 1.8;
                let melee_los_clear = in_reach
                    && !static_colliders.is_some_and(|sc| {
                        sc.features.barrier_crossed(agent.position, target_p.position).is_some()
                    })
                    && mesh_visible(agent.position, target_p.position)
                    && match navmesh {
                        Some(nm) => nm.is_walkable_segment_clear(
                            agent.position,
                            target_p.position,
                            closed_doors,
                            open_doors,
                        ),
                        None => !static_colliders.is_some_and(|sc| {
                            sc.segment_intersects_static(
                                [agent.position[0], agent.position[1] + 1.2, agent.position[2]],
                                [
                                    target_p.position[0],
                                    target_p.position[1] + 1.2,
                                    target_p.position[2],
                                ],
                            )
                        }),
                    };
                if melee_los_clear {
                    let hit = AiCombatHit {
                        creature_id: agent.id,
                        creature_kind: agent.kind,
                        target_player_id: pending_pid,
                        damage: dmg,
                    };
                    hits_out.push(hit);
                    events_out.push(CreatureAiEvent::AttackHit(hit));
                }
            }
        }
    }

    let mut following_nav_path = false;
    if let Some(Goal { player, position: target_pos, distance_sq: dist_sq }) =
        agent.sense(players, perception, dt_secs, static_colliders, navmesh, closed_doors, open_doors)
    {
        if agent.kind.is_prey() {
            agent.brain = AiBrainState::Flee;
            let dx = agent.position[0] - target_pos[0];
            let dz = agent.position[2] - target_pos[2];
            let len = (dx * dx + dz * dz).sqrt().max(1e-4);
            let speed = agent.kind.chase_speed();
            agent.velocity = [(dx / len) * speed, 0.0, (dz / len) * speed];
            steer_yaw(agent, dx.atan2(dz), 6.0, dt_secs);
        } else {
            let atk_range = agent.kind.attack_range();
            let dx = target_pos[0] - agent.position[0];
            let dz = target_pos[2] - agent.position[2];
            let dy_abs = (target_pos[1] - agent.position[1]).abs();
            let target_yaw = dx.atan2(dz);
            let barrier = dist_sq <= atk_range * atk_range && static_colliders.is_some_and(|sc| {
                sc.features.barrier_crossed(agent.position, target_pos).is_some()
            });
            let in_melee_range = player.is_some() && !barrier && dist_sq <= atk_range * atk_range && dy_abs <= 1.8;
            let melee_los_clear = in_melee_range
                && mesh_visible(agent.position, target_pos)
                && match navmesh {
                    Some(nm) => nm.is_walkable_segment_clear(
                        agent.position,
                        target_pos,
                        closed_doors,
                        open_doors,
                    ),
                    None => !static_colliders.is_some_and(|sc| {
                        sc.segment_intersects_static(
                            [agent.position[0], agent.position[1] + 1.2, agent.position[2]],
                            [target_pos[0], target_pos[1] + 1.2, target_pos[2]],
                        )
                    }),
                };
            let finishing_swing = agent.pending_attack_target_id.is_some();
            let recovering_swing = agent.kind == CreatureKind::Infected
                && prev_brain == AiBrainState::Attack
                && agent.attack_cooldown_remaining_secs > 0.65
                && dy_abs <= 1.8
                && dist_sq <= (atk_range + 0.75) * (atk_range + 0.75);
            if finishing_swing || recovering_swing || (in_melee_range && melee_los_clear) {
                agent.brain = AiBrainState::Attack;
                if prev_brain != AiBrainState::Attack && agent.kind != CreatureKind::Infected {
                    // Brief approach windup prevents instant frame-0 hit upon arrival for non-infected hostiles.
                    agent.attack_cooldown_remaining_secs =
                        agent.attack_cooldown_remaining_secs.max(0.45);
                }
                agent.velocity = [0.0, 0.0, 0.0];
                steer_yaw(agent, target_yaw, 8.0, dt_secs);
                let dist = dist_sq.sqrt();
                let fx = agent.yaw_radians.sin();
                let fz = agent.yaw_radians.cos();
                let facing_target = (dx * fx + dz * fz) >= dist * 55.0_f32.to_radians().cos();
                if !completed_swing_this_tick
                    && agent.attack_cooldown_remaining_secs <= 0.0
                    && agent.pending_attack_target_id.is_none()
                    && melee_los_clear
                    && facing_target
                    && let Some(pid) = player
                {
                    agent.attack_sequence = agent.attack_sequence.wrapping_add(1);
                    let dmg = if agent.kind == CreatureKind::Infected
                        && agent.attack_sequence % 3 == 0
                    {
                        12.0
                    } else {
                        agent.kind.attack_damage()
                    };
                    events_out.push(CreatureAiEvent::AttackStarted {
                        creature_id: agent.id,
                    });
                    if agent.kind == CreatureKind::Infected {
                        // Retail `ZombieBase.c`: swing animation starts immediately; damage connects
                        // mid-swing (0.45s on initial approach, 0.35s on follow-up swings) if still
                        // in range and unobstructed.
                        let windup = if prev_brain != AiBrainState::Attack {
                            0.45
                        } else {
                            (0.35 - post_cooldown_dt).max(0.05)
                        };
                        agent.pending_attack_windup_secs = windup;
                        agent.pending_attack_target_id = Some(pid);
                        agent.pending_attack_damage = dmg;
                    } else {
                        agent.attack_cooldown_remaining_secs = agent.kind.attack_cooldown_secs();
                        let hit = AiCombatHit {
                            creature_id: agent.id,
                            creature_kind: agent.kind,
                            target_player_id: pid,
                            damage: dmg,
                        };
                        hits_out.push(hit);
                        events_out.push(CreatureAiEvent::AttackHit(hit));
                    }
                }
            } else {
                agent.brain = if player.is_some() { AiBrainState::Chase } else { AiBrainState::Alert };
                if let Some(sc) = static_colliders
                    && let Some(vault) = agent.try_vault(target_pos, terrain, sc, navmesh, closed_doors, open_doors)
                {
                    agent.advance_vault(vault, dt_secs, tick_rev);
                    return;
                }
                let direct_dist = dist_sq.sqrt().max(1e-4);
                let mut steer_target = target_pos;
                if let Some(nm) = navmesh {
                    let goal_shifted = (target_pos[0] - agent.path_goal[0])
                        .hypot(target_pos[2] - agent.path_goal[2])
                        > 2.0
                        || (target_pos[1] - agent.path_goal[1]).abs() > 1.5;
                    if agent.path_waypoints.is_empty()
                        || agent.path_cursor >= agent.path_waypoints.len()
                        || agent.path_replan_timer_secs <= 0.0
                        || goal_shifted
                        || agent.stuck_timer_secs > 0.8
                    {
                        if let Some(res) = nm.find_path_with_doors(
                            agent.position,
                            target_pos,
                            closed_doors,
                            open_doors,
                            256,
                        ) && !res.waypoints.is_empty()
                        {
                            agent.path_waypoints = res.waypoints;
                            agent.path_cursor = 0;
                            agent.path_goal = target_pos;
                            agent.path_reached_goal = res.reached_goal;
                            agent.path_replan_timer_secs = 0.45;
                            agent.stuck_timer_secs = 0.0;
                        }
                    }
                    while agent.path_cursor + 1 < agent.path_waypoints.len() {
                        let wp = agent.path_waypoints[agent.path_cursor];
                        if (wp[0] - agent.position[0]).hypot(wp[2] - agent.position[2]) < 0.75 {
                            agent.path_cursor += 1;
                        } else {
                            break;
                        }
                    }
                    if let Some(&wp) = agent.path_waypoints.get(agent.path_cursor) {
                        steer_target = wp;
                        following_nav_path = true;
                    }
                }

                let sdx = steer_target[0] - agent.position[0];
                let sdz = steer_target[2] - agent.position[2];
                let sdist = sdx.hypot(sdz).max(1e-4);
                let halted_at_closed_door = following_nav_path
                    && !agent.path_reached_goal
                    && agent.path_cursor + 1 >= agent.path_waypoints.len()
                    && sdist < 0.85;
                if halted_at_closed_door {
                    steer_yaw(agent, target_yaw, 5.5, dt_secs);
                    agent.velocity = [0.0, 0.0, 0.0];
                } else {
                    let target_speed = if player.is_none() {
                        agent.kind.jog_speed().min(direct_dist / dt_secs)
                    } else if direct_dist <= 10.0 {
                        agent.kind.chase_speed()
                    } else {
                        agent.kind.jog_speed()
                    };
                    let cur_speed = agent.velocity[0].hypot(agent.velocity[2]);
                    let max_delta = 12.0 * dt_secs;
                    let speed = if target_speed > cur_speed {
                        (cur_speed + max_delta).min(target_speed)
                    } else {
                        (cur_speed - max_delta).max(target_speed)
                    };
                    let move_yaw = sdx.atan2(sdz);
                    steer_yaw(agent, move_yaw, 5.5, dt_secs);
                    agent.velocity = [(sdx / sdist) * speed, 0.0, (sdz / sdist) * speed];
                }
            }
        }
    } else {
        if agent.brain == AiBrainState::Alert {
            agent.velocity = [0.; 3];
            agent.last_turn_delta_deg = 0.;
        }
        agent.target_player_id = None;
        agent.pending_attack_windup_secs = 0.0;
        agent.pending_attack_target_id = None;
        agent.pending_attack_damage = 0.0;
        agent.path_waypoints.clear();
        agent.path_cursor = 0;
        agent.state_timer_secs -= dt_secs;
        if matches!(
            agent.brain,
            AiBrainState::Chase | AiBrainState::Attack | AiBrainState::Flee
        ) {
            agent.brain = AiBrainState::Alert;
            agent.state_timer_secs = 2.0;
            agent.velocity = [0.0, 0.0, 0.0];
            agent.last_turn_delta_deg = 0.0;
        } else if agent.state_timer_secs <= 0.0 {
            if matches!(agent.brain, AiBrainState::Idle | AiBrainState::Alert) {
                agent.brain = AiBrainState::Wander;
                agent.state_timer_secs = 2.5 + agent.next_unit_f32() * 3.5;
                let hx = agent.home_position[0] - agent.position[0];
                let hz = agent.home_position[2] - agent.position[2];
                let yaw = if hx * hx + hz * hz > agent.patrol_radius * agent.patrol_radius {
                    hx.atan2(hz)
                } else {
                    agent.next_unit_f32() * TAU
                };
                agent.yaw_radians = yaw;
                agent.last_turn_delta_deg = 0.0;
                let speed = agent.kind.walk_speed();
                agent.velocity = [yaw.sin() * speed, 0.0, yaw.cos() * speed];
            } else {
                agent.brain = AiBrainState::Idle;
                agent.state_timer_secs = 1.5 + agent.next_unit_f32() * 2.5;
                agent.velocity = [0.0, 0.0, 0.0];
                agent.last_turn_delta_deg = 0.0;
            }
        }
    }

    if agent.crawling {
        let speed = agent.velocity[0].hypot(agent.velocity[2]);
        if speed > 0.8 {
            agent.velocity[0] *= 0.8 / speed;
            agent.velocity[2] *= 0.8 / speed;
        }
    }
    if agent.velocity[0] != 0.0 || agent.velocity[2] != 0.0 {
        let old_x = agent.position[0];
        let old_z = agent.position[2];
        let raw_next_x = old_x + agent.velocity[0] * dt_secs;
        let raw_next_z = old_z + agent.velocity[2] * dt_secs;
        let (cand_x, cand_z) = if navmesh.is_some() || following_nav_path {
            (raw_next_x, raw_next_z)
        } else {
            obstacles.resolve_slide(old_x, old_z, raw_next_x, raw_next_z)
        };
        let (mut next_x, mut next_z, mut resolved_y, mut hit_wall) = match resolve_ai_step(
            agent.position,
            cand_x,
            cand_z,
            terrain,
            static_colliders,
            navmesh,
            closed_doors,
            open_doors,
        ) {
            Some((p, hw)) => (p[0], p[2], Some(p[1]), hw),
            None => (old_x, old_z, None, true),
        };
        if hit_wall && agent.brain == AiBrainState::Chase {
            agent.path_replan_timer_secs = 0.0;
        }
        let moved_sq = (next_x - old_x) * (next_x - old_x) + (next_z - old_z) * (next_z - old_z);
        let min_step = 0.12 * dt_secs.max(0.001);
        if moved_sq < min_step * min_step || (hit_wall && agent.brain == AiBrainState::Wander) {
            let speed = agent.velocity[0].hypot(agent.velocity[2]);
            let base_yaw = agent.velocity[0].atan2(agent.velocity[2]);
            let mut best_sq = moved_sq;
            let mut best_pos = (next_x, next_z);
            let mut best_y = resolved_y;
            let mut best_yaw = agent.yaw_radians;
            let mut best_clear = !hit_wall && moved_sq >= min_step * min_step;
            let mut win_sign = 0i8;
            let mut steered = false;
            let allow_reverse = agent.brain == AiBrainState::Wander;
            let candidates: [(i8, f32); 7] = if agent.detour_timer_secs > 0.0 && agent.detour_sign != 0
            {
                let s = f32::from(agent.detour_sign);
                let ang35 = s * 0.610_865_24;
                let ang60 = s * std::f32::consts::FRAC_PI_3;
                let ang90 = s * std::f32::consts::FRAC_PI_2;
                let ang135 = if allow_reverse { s * 2.356_194_5 } else { ang90 };
                let ang180 = if allow_reverse { std::f32::consts::PI } else { -ang90 };
                [
                    (agent.detour_sign, ang35),
                    (agent.detour_sign, ang60),
                    (agent.detour_sign, ang90),
                    (-agent.detour_sign, -ang60),
                    (-agent.detour_sign, -ang90),
                    (agent.detour_sign, ang135),
                    (agent.detour_sign, ang180),
                ]
            } else if allow_reverse {
                [
                    (1, std::f32::consts::FRAC_PI_3),
                    (-1, -std::f32::consts::FRAC_PI_3),
                    (1, std::f32::consts::FRAC_PI_2),
                    (-1, -std::f32::consts::FRAC_PI_2),
                    (1, 2.356_194_5),
                    (-1, -2.356_194_5),
                    (1, std::f32::consts::PI),
                ]
            } else {
                [
                    (1, 0.610_865_24),
                    (-1, -0.610_865_24),
                    (1, std::f32::consts::FRAC_PI_3),
                    (-1, -std::f32::consts::FRAC_PI_3),
                    (1, std::f32::consts::FRAC_PI_2),
                    (-1, -std::f32::consts::FRAC_PI_2),
                    (1, std::f32::consts::FRAC_PI_2),
                ]
            };
            for (cand_sign, delta_yaw) in candidates {
                let cand_yaw = (base_yaw + delta_yaw).rem_euclid(TAU);
                let cand_raw_x = old_x + cand_yaw.sin() * speed * dt_secs;
                let cand_raw_z = old_z + cand_yaw.cos() * speed * dt_secs;
                let (cx_in, cz_in) = if navmesh.is_some() || following_nav_path {
                    (cand_raw_x, cand_raw_z)
                } else {
                    obstacles.resolve_slide(old_x, old_z, cand_raw_x, cand_raw_z)
                };
                let Some((step_pos, cand_hit_wall)) = resolve_ai_step(
                    agent.position,
                    cx_in,
                    cz_in,
                    terrain,
                    static_colliders,
                    navmesh,
                    closed_doors,
                    open_doors,
                ) else {
                    continue;
                };
                let cx = step_pos[0];
                let cy = step_pos[1];
                let cz = step_pos[2];
                let c_sq = (cx - old_x) * (cx - old_x) + (cz - old_z) * (cz - old_z);
                let cand_clear = !cand_hit_wall;
                let improves = (cand_clear && !best_clear && c_sq >= min_step * min_step)
                    || (cand_clear == best_clear && c_sq >= min_step * min_step && c_sq > best_sq);
                if improves {
                    best_sq = c_sq;
                    best_pos = (cx, cz);
                    best_y = Some(cy);
                    best_yaw = cand_yaw;
                    best_clear = cand_clear;
                    win_sign = cand_sign;
                    steered = true;
                    if cand_clear && agent.detour_timer_secs > 0.0 && cand_sign == agent.detour_sign {
                        break;
                    }
                }
            }
            if steered {
                next_x = best_pos.0;
                next_z = best_pos.1;
                resolved_y = best_y;
                hit_wall = !best_clear;
                agent.yaw_radians = best_yaw;
                agent.velocity = [best_yaw.sin() * speed, 0.0, best_yaw.cos() * speed];
                agent.detour_sign = win_sign;
                agent.detour_timer_secs = 1.5;
            } else if moved_sq < min_step * min_step {
                agent.stuck_timer_secs += dt_secs;
                agent.velocity = [0.0, 0.0, 0.0];
                if agent.brain == AiBrainState::Wander {
                    agent.brain = AiBrainState::Idle;
                    agent.state_timer_secs = 0.8;
                }
            }
        }
        let _ = hit_wall;
        if agent.velocity[0] != 0.0 || agent.velocity[2] != 0.0 {
            let actual_dx = next_x - old_x;
            let actual_dz = next_z - old_z;
            let actual_dist = actual_dx.hypot(actual_dz);
            if actual_dist < 0.05 * dt_secs {
                agent.stuck_timer_secs += dt_secs;
                agent.velocity = [0.0, 0.0, 0.0];
            } else {
                agent.stuck_timer_secs = 0.0;
                if let Some(y) = resolved_y {
                    agent.position[0] = next_x;
                    agent.position[1] = y;
                    agent.position[2] = next_z;
                } else if let Some(tf) = terrain {
                    if tf.contains(next_x, next_z) {
                        agent.position[0] = next_x;
                        agent.position[2] = next_z;
                        if let Ok(h) = tf.height_at(next_x, next_z) {
                            agent.position[1] = h;
                        }
                    } else {
                        agent.velocity = [0.0, 0.0, 0.0];
                    }
                } else {
                    agent.position[0] = next_x;
                    agent.position[2] = next_z;
                }
                agent.revision = tick_rev;
            }
        }
    }

    if agent.brain != prev_brain {
        agent.revision = tick_rev;
        events_out.push(CreatureAiEvent::BrainChanged {
            creature_id: agent.id,
            from: prev_brain,
            to: agent.brain,
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chase_yaw_matches_yaw_to_mat3_forward_axis() {
        let mut world = CreatureAiWorld::new(8);
        let id = world
            .spawn_agent(CreatureKind::Infected, "ZmbM_PatrolNormal_Autumn", [100.0, 0.0, 100.0], 10.0, None)
            .unwrap();
        let target = [AiPlayerTarget {
            player_id: 1,
            position: [115.0, 0.0, 100.0], // due East (+X)
            noise_radius: 10.0,
        }];
        for _ in 0..20 {
            world.step_ai(0.05, &target, None, None);
        }
        let agent = world.agent(id).unwrap();
        assert_eq!(agent.brain, AiBrainState::Chase);
        // `yaw_to_mat3` row 2 (object +Z forward) is `(yaw.sin(), 0, yaw.cos())`.
        let fx = agent.yaw_radians.sin();
        let fz = agent.yaw_radians.cos();
        assert!(fx > 0.99, "expected forward +X (East), got ({fx}, {fz})");
        assert!(fz.abs() < 0.05, "expected near-zero Z, got {fz}");
    }

    #[test]
    fn obstacle_grid_slides_moving_infected_around_building() {
        let mut world = CreatureAiWorld::new(8);
        world.set_obstacles([([110.0, 100.0], 4.0)]);
        let id = world
            .spawn_agent(CreatureKind::Infected, "ZmbM_PatrolNormal_Autumn", [100.0, 0.0, 100.2], 10.0, None)
            .unwrap();
        let target = [AiPlayerTarget {
            player_id: 1,
            position: [120.0, 0.0, 100.2],
            noise_radius: 15.0,
        }];
        for _ in 0..80 {
            world.step_ai(0.05, &target, None, None);
            let a = world.agent(id).unwrap();
            let d = (a.position[0] - 110.0).hypot(a.position[2] - 100.0);
            assert!(d >= 4.54, "agent penetrated building obstacle at d={d}");
        }
    }

    #[test]
    fn despawn_and_attacker_aggro_work() {
        let mut world = CreatureAiWorld::new(8);
        let id1 = world
            .spawn_agent(CreatureKind::Infected, "ZmbM_HermitSkinny_Beige", [100.0, 0.0, 100.0], 10.0, None)
            .unwrap();
        let id2 = world
            .spawn_agent(CreatureKind::Infected, "ZmbM_HermitSkinny_Beige", [200.0, 0.0, 200.0], 10.0, None)
            .unwrap();
        assert_eq!(
            world.apply_damage_with_attacker(id1, 25.0, Some(42)),
            Some((false, 75.0))
        );
        let a1 = world.agent(id1).unwrap();
        assert_eq!(a1.target_player_id, Some(42));
        assert_eq!(a1.brain, AiBrainState::Chase);
        assert!(world.take_pending_hit_react(id1) == Some(1));
        assert!(world.despawn_agent(id1));
        assert!(world.agent(id1).is_none());
        assert!(world.agent(id2).is_some());
    }

    #[test]
    fn infected_world_velocity_aligns_with_agr_speed_bounds() {
        let mut world = CreatureAiWorld::new(8);
        let id = world
            .spawn_agent(
                CreatureKind::Infected,
                "ZmbM_PatrolNormal_Autumn",
                [100.0, 0.0, 100.0],
                10.0,
                None,
            )
            .unwrap();
        let idle = world.agent(id).unwrap();
        assert_eq!(idle.anim_speed(), 0.0);

        // Advance until Wander triggers walk (~1.5 m/s -> anim Speed 1.0)
        for _ in 0..50 {
            world.step_ai(0.1, &[], None, None);
            if world.agent(id).unwrap().brain == AiBrainState::Wander {
                break;
            }
        }
        let wander = world.agent(id).unwrap();
        if wander.brain == AiBrainState::Wander {
            let v = wander.velocity[0].hypot(wander.velocity[2]);
            assert!((v - 1.5).abs() < 1e-4);
            assert_eq!(wander.anim_speed(), 1.0);
        }

        // Distant player (20m away) -> jog (~3.15 m/s -> anim Speed 2.0) after smooth accel ramp
        let wpos = wander.position;
        // This test isolates acceleration. Put the target in the visual cone.
        world.agents[0].yaw_radians = std::f32::consts::FRAC_PI_2;
        for _ in 0..8 {
            world.step_ai(
                0.05,
                &[AiPlayerTarget {
                    player_id: 1,
                    position: [wpos[0] + 20.0, 0.0, wpos[2]],
                    noise_radius: 10.0,
                }],
                None,
                None,
            );
        }
        let jog = world.agent(id).unwrap();
        assert_eq!(jog.brain, AiBrainState::Chase);
        let v_jog = jog.velocity[0].hypot(jog.velocity[2]);
        assert!((v_jog - 3.15).abs() < 1e-3);
        assert_eq!(jog.anim_speed(), 2.0);

        // Close player -> sprint (4.4 m/s -> anim Speed 3.0) after accel ramp
        for _ in 0..6 {
            let cur_pos = world.agent(id).unwrap().position;
            world.step_ai(
                0.05,
                &[AiPlayerTarget {
                    player_id: 1,
                    position: [cur_pos[0] + 6.0, 0.0, cur_pos[2]],
                    noise_radius: 10.0,
                }],
                None,
                None,
            );
        }
        let sprint = world.agent(id).unwrap();
        let v_sprint = sprint.velocity[0].hypot(sprint.velocity[2]);
        assert!((v_sprint - 4.4).abs() < 1e-3);
        assert_eq!(sprint.anim_speed(), 3.0);
    }

    #[test]
    fn obstacle_blocked_infected_steers_or_zeroes_anim_speed_never_runs_in_place() {
        // Case 1: Single obstacle directly ahead -> tangential steering moves laterally.
        let mut world = CreatureAiWorld::new(8);
        world.set_obstacles([([105.0, 100.0], 4.5)]);
        let id = world
            .spawn_agent(CreatureKind::Infected, "ZmbM_PatrolNormal_Autumn", [99.9, 0.0, 100.0], 10.0, None)
            .unwrap();
        let target = [AiPlayerTarget {
            player_id: 1,
            position: [115.0, 0.0, 100.0],
            noise_radius: 20.0,
        }];
        let before = world.agent(id).unwrap().position;
        world.step_ai(0.05, &target, None, None);
        let after = world.agent(id).unwrap();
        let disp = (after.position[0] - before[0]).hypot(after.position[2] - before[2]);
        if disp < 0.12 * 0.05 {
            assert_eq!(after.anim_speed(), 0.0);
        } else {
            assert!(disp >= 0.006);
        }

        // Case 2: Completely boxed in by large wall-like obstacles (East, North, South) -> zeroes anim_speed() instead of running in place.
        let mut boxed = CreatureAiWorld::new(8);
        let wall_r = 100.0_f32;
        let wall_d = wall_r + 0.5505_f32;
        boxed.set_obstacles([
            ([100.0 + wall_d, 100.0], wall_r),
            ([100.0, 100.0 + wall_d], wall_r),
            ([100.0, 100.0 - wall_d], wall_r),
        ]);
        let boxed_id = boxed
            .spawn_agent(CreatureKind::Infected, "ZmbM_PatrolNormal_Autumn", [100.0, 0.0, 100.0], 10.0, None)
            .unwrap();
        boxed.step_ai(0.05, &target, None, None);
        let boxed_agent = boxed.agent(boxed_id).unwrap();
        assert_eq!(boxed_agent.anim_speed(), 0.0, "boxed agent must not run in place");
        assert_eq!(boxed_agent.velocity, [0.0, 0.0, 0.0]);
    }

    #[test]
    fn head_on_obstacle_detours_around_building_without_stalling() {
        let mut world = CreatureAiWorld::new(8);
        world.set_obstacles([([110.0, 100.0], 3.0)]);
        let id = world
            .spawn_agent(
                CreatureKind::Infected,
                "ZmbM_PatrolNormal_Autumn",
                [100.0, 0.0, 100.0],
                10.0,
                None,
            )
            .unwrap();
        let target = [AiPlayerTarget {
            player_id: 1,
            position: [120.0, 0.0, 100.0],
            noise_radius: 15.0,
        }];
        for _ in 0..160 {
            world.step_ai(0.05, &target, None, None);
        }
        let a = world.agent(id).unwrap();
        assert!(
            a.position[0] > 113.0,
            "expected infected to detour past obstacle to x>113, got {:?}",
            a.position
        );
    }

    #[test]
    fn p2_static_colliders_block_ai_aggro_melee_and_wall_clipping() {
        use crate::wrp_doors::StaticBuildingCollider;
        let mut world = CreatureAiWorld::new(8);
        world.set_static_colliders(StaticBuildingColliderIndex::from_colliders(vec![
            StaticBuildingCollider {
                building_oid: 500,
                min: [104.0, -5.0, 95.0],
                max: [106.0, 10.0, 105.0],
            },
        ]));
        let id = world
            .spawn_agent(
                CreatureKind::Infected,
                "ZmbM_PatrolNormal_Autumn",
                [102.5, 0.0, 100.0],
                10.0,
                None,
            )
            .unwrap();
        // Player on the opposite side of the wall beyond quiet idle noise radius (noise=1.0).
        let blocked_target = [AiPlayerTarget {
            player_id: 1,
            position: [107.0, 0.0, 100.0],
            noise_radius: 1.0,
        }];
        let out = world.step_ai(0.1, &blocked_target, None, None);
        assert!(out.combat_hits.is_empty(), "melee must not pierce solid building wall");
        assert_eq!(world.agent(id).unwrap().target_player_id, None, "wall must block LOS aggro");

        // Even with high noise within 1.5m across the wall, melee still blocked by wall and AI cannot cross x in [104, 106].
        let loud_target = [AiPlayerTarget {
            player_id: 1,
            position: [106.5, 0.0, 100.0],
            noise_radius: 12.0,
        }];
        for _ in 0..20 {
            let tick = world.step_ai(0.05, &loud_target, None, None);
            assert!(tick.combat_hits.is_empty(), "melee must remain blocked across solid wall");
        }
        let final_pos = world.agent(id).unwrap().position;
        assert!(final_pos[0] < 104.0 || final_pos[0] > 106.0, "agent clipped inside wall: {final_pos:?}");
    }

    #[test]
    fn creature_ai_uses_navmesh_l_corridor_and_stops_for_closed_doors() {
        use crate::navmesh::{POLY_FLAG_WALK, tests::{SyntheticTileSpec, build_synthetic_nm}};

        let verts = [
            [0.0, 5.0, 0.0],   // 0
            [6.0, 5.0, 0.0],   // 1
            [6.0, 5.0, 14.0],  // 2
            [6.0, 5.0, 20.0],  // 3
            [0.0, 5.0, 20.0],  // 4
            [20.0, 5.0, 14.0], // 5
            [20.0, 5.0, 20.0], // 6
        ];
        // P0: Northbound wing (x in [0..6], z in [0..20]) connecting to P1 along (3->2) at x=6, z in [14..20].
        let p0 = ([0, 4, 3, 2, 1, 0], [0, 0, 2, 0, 0, 0], POLY_FLAG_WALK, 5, 12);
        // P1: Eastbound corridor (x in [6..20], z in [14..20]).
        let p1 = ([2, 3, 6, 5, 0, 0], [1, 0, 0, 0, 0, 0], POLY_FLAG_WALK, 4, 12);
        let nm_bytes = build_synthetic_nm(
            2,
            2,
            50.0,
            &[SyntheticTileSpec {
                tx: 0,
                ty: 0,
                layer: 0,
                verts: &verts,
                polys: &[p0, p1],
            }],
        );
        let nav = Arc::new(DetourNavMesh::from_bytes(nm_bytes).unwrap());

        let mut world = CreatureAiWorld::new(8);
        world.set_navmesh(nav);
        // Doorway at x=6.0, z=17.0 initially CLOSED.
        world.set_closed_doors(vec![[6.0, 5.0, 17.0]]);

        let id = world
            .spawn_agent(CreatureKind::Infected, "ZmbM_HermitSkinny_Base", [3.0, 5.0, 3.0], 10.0, None)
            .unwrap();
        let target = [AiPlayerTarget {
            player_id: 1,
            position: [18.0, 5.0, 17.0],
            noise_radius: 20.0,
        }];

        // With door closed, infected chases up toward the doorway around x <= 6.2 and stops.
        for _ in 0..80 {
            world.step_ai(0.05, &target, None, None);
        }
        let stopped_pos = world.agent(id).unwrap().position;
        assert!(stopped_pos[0] < 6.5, "infected must stop at closed doorway, got {stopped_pos:?}");
        assert!(stopped_pos[2] > 10.0, "infected must have walked north toward doorway, got {stopped_pos:?}");

        // Open the door: infected navigates East through doorway to reach player near x=18!
        world.set_closed_doors(Vec::new());
        for _ in 0..100 {
            world.step_ai(0.05, &target, None, None);
        }
        let end_pos = world.agent(id).unwrap().position;
        assert!(end_pos[0] > 15.0, "infected should cross open doorway toward target, got {end_pos:?}");
    }

    #[test]
    fn wandering_agent_never_phases_through_navmesh_wall() {
        use crate::navmesh::{POLY_FLAG_WALK, tests::{SyntheticTileSpec, build_synthetic_nm}};

        // Two adjacent walkable polys P0 (x in [0..10]) and P1 (x in [10.05..20]) with NO shared neighbor (wall at x=10).
        let verts = [
            [0.0, 5.0, 0.0],    // 0
            [10.0, 5.0, 0.0],   // 1
            [10.0, 5.0, 10.0],  // 2
            [0.0, 5.0, 10.0],   // 3
            [10.05, 5.0, 0.0],  // 4
            [20.0, 5.0, 0.0],   // 5
            [20.0, 5.0, 10.0],  // 6
            [10.05, 5.0, 10.0], // 7
        ];
        let p0 = ([0, 3, 2, 1, 0, 0], [0; 6], POLY_FLAG_WALK, 4, POLY_AREA_GROUND);
        let p1 = ([4, 7, 6, 5, 0, 0], [0; 6], POLY_FLAG_WALK, 4, 8);
        let nm_bytes = build_synthetic_nm(
            2,
            2,
            50.0,
            &[SyntheticTileSpec {
                tx: 0,
                ty: 0,
                layer: 0,
                verts: &verts,
                polys: &[p0, p1],
            }],
        );
        let nav = Arc::new(DetourNavMesh::from_bytes(nm_bytes).unwrap());

        let mut world = CreatureAiWorld::new(8);
        world.set_navmesh(nav);
        let id = world
            .spawn_agent(CreatureKind::Infected, "ZmbM_HermitSkinny_Base", [9.6, 5.0, 5.0], 10.0, None)
            .unwrap();
        {
            let a = world.agents.get_mut(0).unwrap();
            a.brain = AiBrainState::Wander;
            a.state_timer_secs = 5.0;
            a.yaw_radians = std::f32::consts::FRAC_PI_2; // +X directly toward the wall
            a.velocity = [a.kind.walk_speed(), 0.0, 0.0];
        }
        for _ in 0..20 {
            world.step_ai(0.05, &[], None, None);
            let pos = world.agent(id).unwrap().position;
            assert!(
                pos[0] <= 10.005,
                "wandering agent phased across wall into P1: {pos:?}"
            );
        }
    }

    #[test]
    fn infected_grounding_uses_terrain_height_on_sloped_area_1_navmesh() {
        use crate::navmesh::{POLY_FLAG_WALK, tests::{SyntheticTileSpec, build_synthetic_nm}};

        // Giant coarse area=1 polygon whose corners sit at Y=20.0 while terrain is at Y=12.5.
        let verts = [
            [0.0, 20.0, 0.0],
            [40.0, 20.0, 0.0],
            [40.0, 20.0, 40.0],
            [0.0, 20.0, 40.0],
        ];
        let p0 = ([0, 3, 2, 1, 0, 0], [0; 6], POLY_FLAG_WALK, 4, POLY_AREA_GROUND);
        let nm_bytes = build_synthetic_nm(
            2,
            2,
            50.0,
            &[SyntheticTileSpec {
                tx: 0,
                ty: 0,
                layer: 0,
                verts: &verts,
                polys: &[p0],
            }],
        );
        let nav = Arc::new(DetourNavMesh::from_bytes(nm_bytes).unwrap());
        let terrain = TerrainHeightfield::from_heights(5, 5, 10.0, vec![12.5; 25]).unwrap();

        let mut world = CreatureAiWorld::new(8);
        world.set_navmesh(nav);
        let id = world
            .spawn_agent(
                CreatureKind::Infected,
                "ZmbM_HermitSkinny_Base",
                [15.0, 12.5, 15.0],
                10.0,
                Some(&terrain),
            )
            .unwrap();
        {
            let a = world.agents.get_mut(0).unwrap();
            a.brain = AiBrainState::Wander;
            a.state_timer_secs = 2.0;
            a.yaw_radians = 0.0;
            a.velocity = [0.0, 0.0, a.kind.walk_speed()];
        }
        world.step_ai(0.05, &[], Some(&terrain), None);
        let pos = world.agent(id).unwrap().position;
        assert!(
            (pos[1] - 12.5).abs() < 0.05,
            "infected floated to coarse navmesh Y instead of terrain 12.5: {pos:?}"
        );
    }

    #[test]
    fn hit_stagger_pauses_movement_and_delays_infected_attack() {
        let mut world = CreatureAiWorld::new(4);
        let id = world
            .spawn_agent(CreatureKind::Infected, "ZmbM_HermitSkinny_Base", [100.0, 0.0, 100.0], 10.0, None)
            .unwrap();
        let target = [AiPlayerTarget {
            player_id: 1,
            position: [101.2, 0.0, 100.0],
            noise_radius: 5.0,
        }];
        world.apply_damage_with_attacker(id, 10.0, Some(1));
        assert!(world.agent(id).unwrap().stagger_timer_secs > 0.3);
        let before_pos = world.agent(id).unwrap().position;
        let out = world.step_ai(0.1, &target, None, None);
        assert!(out.combat_hits.is_empty(), "staggered zombie must not hit immediately");
        assert_eq!(world.agent(id).unwrap().position, before_pos);
        assert_eq!(world.agent(id).unwrap().anim_speed(), 0.0);
    }

    #[test]
    fn attack_windup_prevents_instant_frame_zero_hit_and_alternates_heavy() {
        let mut world = CreatureAiWorld::new(4);
        let id = world
            .spawn_agent(CreatureKind::Infected, "ZmbM_HermitSkinny_Base", [100.0, 0.0, 100.0], 10.0, None)
            .unwrap();
        let target = [AiPlayerTarget {
            player_id: 1,
            position: [101.0, 0.0, 100.0],
            noise_radius: 5.0,
        }];
        // Transition from Idle -> Attack must apply initial 0.45s windup before first hit.
        let first = world.step_ai(0.05, &target, None, None);
        assert!(first.combat_hits.is_empty());
        assert_eq!(world.agent(id).unwrap().brain, AiBrainState::Attack);

        let mut hits = Vec::new();
        for _ in 0..80 {
            hits.extend(world.step_ai(0.1, &target, None, None).combat_hits);
        }
        assert!(hits.len() >= 3, "expected at least 3 hits, got {}", hits.len());
        assert!((hits[0].damage - 8.0).abs() < 1e-4);
        assert!((hits[1].damage - 8.0).abs() < 1e-4);
        assert!((hits[2].damage - 12.0).abs() < 1e-4);
    }

    #[test]
    fn chasing_infected_soft_separation_spreads_overlapping_agents() {
        let mut world = CreatureAiWorld::new(4);
        let a = world
            .spawn_agent(CreatureKind::Infected, "ZmbM_HermitSkinny_Base", [100.0, 0.0, 100.0], 10.0, None)
            .unwrap();
        let b = world
            .spawn_agent(CreatureKind::Infected, "ZmbM_HermitSkinny_Base", [100.05, 0.0, 100.0], 10.0, None)
            .unwrap();
        let target = [AiPlayerTarget {
            player_id: 1,
            position: [100.0, 0.0, 101.0],
            noise_radius: 5.0,
        }];
        for _ in 0..5 {
            world.step_ai(0.05, &target, None, None);
        }
        let pa = world.agent(a).unwrap().position;
        let pb = world.agent(b).unwrap().position;
        let sep = (pa[0] - pb[0]).hypot(pa[2] - pb[2]);
        assert!(sep > 0.25, "expected chasing infected to separate, got sep={sep}");
    }

    #[test]
    fn default_closed_retail_door_blocks_both_movement_and_melee_until_opened() {
        use crate::navmesh::{
            POLY_AREA_BUILDING, POLY_AREA_DOOR_CLOSED, POLY_FLAG_DISABLED, POLY_FLAG_DOOR,
            POLY_FLAG_INSIDE, POLY_FLAG_WALK,
            tests::{SyntheticTileSpec, build_synthetic_nm},
        };

        let verts = [
            [0.0, 6.0, 0.0],   // 0
            [10.0, 6.0, 0.0],  // 1
            [10.0, 6.0, 10.0], // 2
            [0.0, 6.0, 10.0],  // 3
            [10.6, 6.0, 0.0],  // 4
            [10.6, 6.0, 10.0], // 5
            [20.0, 6.0, 0.0],  // 6
            [20.0, 6.0, 10.0], // 7
        ];
        let p0 = ([0, 3, 2, 1, 0, 0], [0, 0, 2, 0, 0, 0], POLY_FLAG_WALK, 4, POLY_AREA_GROUND);
        let p1 = (
            [1, 2, 5, 4, 0, 0],
            [1, 0, 3, 0, 0, 0],
            POLY_FLAG_WALK | POLY_FLAG_DISABLED | POLY_FLAG_DOOR,
            4,
            POLY_AREA_DOOR_CLOSED,
        );
        let p2 = (
            [4, 5, 7, 6, 0, 0],
            [2, 0, 0, 0, 0, 0],
            POLY_FLAG_WALK | POLY_FLAG_INSIDE,
            4,
            POLY_AREA_BUILDING,
        );
        let nm_bytes = build_synthetic_nm(
            2,
            2,
            50.0,
            &[SyntheticTileSpec {
                tx: 0,
                ty: 0,
                layer: 0,
                verts: &verts,
                polys: &[p0, p1, p2],
            }],
        );
        let nav = Arc::new(DetourNavMesh::from_bytes(nm_bytes).unwrap());

        let mut world = CreatureAiWorld::new(8);
        world.set_navmesh(nav);
        // Zombie outside closed door at x=9.5; player inside room at x=11.0 (only 1.5m apart — within attack_range 1.9m!).
        let id = world
            .spawn_agent(CreatureKind::Infected, "ZmbM_HermitSkinny_Base", [9.5, 6.0, 5.0], 10.0, None)
            .unwrap();
        let target = [AiPlayerTarget {
            player_id: 1,
            position: [11.0, 6.0, 5.0],
            noise_radius: 15.0,
        }];
        for _ in 0..40 {
            let out = world.step_ai(0.05, &target, None, None);
            assert!(
                out.combat_hits.is_empty(),
                "infected must NOT melee-hit player through closed area=13 door!"
            );
            let pos = world.agent(id).unwrap().position;
            assert!(
                pos[0] <= 10.02,
                "infected must NOT phase through default-closed area=13 door: {pos:?}"
            );
        }

        // Open the door -> zombie enters room and lands a melee hit after windup!
        world.set_open_doors(vec![[10.3, 7.2, 5.0]]);
        let mut total_hits = 0usize;
        for _ in 0..40 {
            let out = world.step_ai(0.05, &target, None, None);
            total_hits += out.combat_hits.len();
        }
        assert!(total_hits >= 1, "expected infected to hit once door was opened");
    }

    #[test]
    fn infected_attack_windup_telegraphs_before_hit_and_whiffs_on_dodge() {
        let mut world = CreatureAiWorld::new(4);
        let id = world
            .spawn_agent(CreatureKind::Infected, "ZmbM_HermitSkinny_Base", [100.0, 0.0, 100.0], 10.0, None)
            .unwrap();
        let close_target = [AiPlayerTarget {
            player_id: 1,
            position: [101.0, 0.0, 100.0],
            noise_radius: 5.0,
        }];
        // Step until AttackStarted fires; AttackHit must NOT fire on that exact same tick!
        let mut saw_started = false;
        for _ in 0..20 {
            let out = world.step_ai(0.05, &close_target, None, None);
            let started = out
                .events
                .iter()
                .any(|e| matches!(e, CreatureAiEvent::AttackStarted { creature_id } if *creature_id == id));
            if started {
                assert!(
                    out.combat_hits.is_empty(),
                    "AttackHit must not fire on the exact same tick as AttackStarted"
                );
                saw_started = true;
                break;
            }
        }
        assert!(saw_started, "expected AttackStarted to fire after initial approach delay");

        // Player dodges 5m away during the 0.35s swing windup -> swing must whiff (zero damage)!
        let dodged_target = [AiPlayerTarget {
            player_id: 1,
            position: [106.0, 0.0, 100.0],
            noise_radius: 5.0,
        }];
        for _ in 0..10 {
            let out = world.step_ai(0.05, &dodged_target, None, None);
            assert!(out.combat_hits.is_empty(), "dodged infected swing must whiff");
        }
    }

    #[test]
    fn turn_cmd_cooldown_prevents_20hz_turn_command_spam() {
        let mut world = CreatureAiWorld::new(4);
        let id = world
            .spawn_agent(CreatureKind::Infected, "ZmbM_HermitSkinny_Base", [100.0, 0.0, 100.0], 10.0, None)
            .unwrap();
        assert!(world.try_consume_turn_cmd_cooldown(id, 0.75));
        assert!(!world.try_consume_turn_cmd_cooldown(id, 0.75));
        for _ in 0..14 {
            world.step_ai(0.05, &[], None, None); // 0.70s elapsed
        }
        assert!(!world.try_consume_turn_cmd_cooldown(id, 0.75));
        world.step_ai(0.10, &[], None, None); // >0.75s elapsed
        assert!(world.try_consume_turn_cmd_cooldown(id, 0.75));
    }

    #[test]
    fn open_doorway_melee_and_sight_work_even_with_overlapping_static_building_aabb() {
        use crate::navmesh::{
            POLY_AREA_BUILDING, POLY_AREA_DOOR_CLOSED, POLY_FLAG_DISABLED, POLY_FLAG_DOOR,
            POLY_FLAG_INSIDE, POLY_FLAG_WALK,
            tests::{SyntheticTileSpec, build_synthetic_nm},
        };
        use crate::wrp_doors::{StaticBuildingCollider, StaticBuildingColliderIndex};

        let verts = [
            [0.0, 6.0, 0.0],
            [10.0, 6.0, 0.0],
            [10.0, 6.0, 10.0],
            [0.0, 6.0, 10.0],
            [10.6, 6.0, 0.0],
            [10.6, 6.0, 10.0],
            [20.0, 6.0, 0.0],
            [20.0, 6.0, 10.0],
        ];
        let p0 = ([0, 3, 2, 1, 0, 0], [0, 0, 2, 0, 0, 0], POLY_FLAG_WALK, 4, POLY_AREA_GROUND);
        let p1 = (
            [1, 2, 5, 4, 0, 0],
            [1, 0, 3, 0, 0, 0],
            POLY_FLAG_WALK | POLY_FLAG_DISABLED | POLY_FLAG_DOOR,
            4,
            POLY_AREA_DOOR_CLOSED,
        );
        let p2 = (
            [4, 5, 7, 6, 0, 0],
            [2, 0, 0, 0, 0, 0],
            POLY_FLAG_WALK | POLY_FLAG_INSIDE,
            4,
            POLY_AREA_BUILDING,
        );
        let nm_bytes = build_synthetic_nm(
            2,
            2,
            50.0,
            &[SyntheticTileSpec {
                tx: 0,
                ty: 0,
                layer: 0,
                verts: &verts,
                polys: &[p0, p1, p2],
            }],
        );
        let nav = Arc::new(DetourNavMesh::from_bytes(nm_bytes).unwrap());

        let mut world = CreatureAiWorld::new(8);
        world.set_navmesh(nav);
        // Solid building AABB covers x=[10.0..20.0]: zombie is OUTSIDE at x=9.5, player is INSIDE at x=10.9.
        world.set_static_colliders(StaticBuildingColliderIndex::from_colliders(vec![
            StaticBuildingCollider {
                building_oid: 1,
                min: [10.0, 5.0, 0.0],
                max: [20.0, 12.0, 10.0],
            },
        ]));
        world.set_open_doors(vec![[10.3, 7.2, 5.0]]);
        let id = world
            .spawn_agent(CreatureKind::Infected, "ZmbM_HermitSkinny_Base", [9.5, 6.0, 5.0], 10.0, None)
            .unwrap();
        // Quiet player (noise_radius=0.0) standing right inside open doorway: zombie must SEE and HIT them!
        let quiet_target = [AiPlayerTarget {
            player_id: 1,
            position: [10.9, 6.0, 5.0],
            noise_radius: 0.0,
        }];
        let mut hits = 0usize;
        for _ in 0..30 {
            let out = world.step_ai(0.05, &quiet_target, None, None);
            hits += out.combat_hits.len();
        }
        assert!(
            hits >= 1,
            "infected must see and melee-hit player through an OPEN doorway despite building AABB (brain={:?})",
            world.agent(id).unwrap().brain
        );
    }

    #[test]
    fn queued_zombie_behind_closed_door_does_not_sprint_in_place() {
        use crate::navmesh::{
            POLY_AREA_BUILDING, POLY_AREA_DOOR_CLOSED, POLY_FLAG_DISABLED, POLY_FLAG_DOOR,
            POLY_FLAG_INSIDE, POLY_FLAG_WALK,
            tests::{SyntheticTileSpec, build_synthetic_nm},
        };

        let verts = [
            [0.0, 6.0, 0.0],
            [10.0, 6.0, 0.0],
            [10.0, 6.0, 10.0],
            [0.0, 6.0, 10.0],
            [10.6, 6.0, 0.0],
            [10.6, 6.0, 10.0],
            [20.0, 6.0, 0.0],
            [20.0, 6.0, 10.0],
        ];
        let p0 = ([0, 3, 2, 1, 0, 0], [0, 0, 2, 0, 0, 0], POLY_FLAG_WALK, 4, POLY_AREA_GROUND);
        let p1 = (
            [1, 2, 5, 4, 0, 0],
            [1, 0, 3, 0, 0, 0],
            POLY_FLAG_WALK | POLY_FLAG_DISABLED | POLY_FLAG_DOOR,
            4,
            POLY_AREA_DOOR_CLOSED,
        );
        let p2 = (
            [4, 5, 7, 6, 0, 0],
            [2, 0, 0, 0, 0, 0],
            POLY_FLAG_WALK | POLY_FLAG_INSIDE,
            4,
            POLY_AREA_BUILDING,
        );
        let nm_bytes = build_synthetic_nm(
            2,
            2,
            50.0,
            &[SyntheticTileSpec {
                tx: 0,
                ty: 0,
                layer: 0,
                verts: &verts,
                polys: &[p0, p1, p2],
            }],
        );
        let nav = Arc::new(DetourNavMesh::from_bytes(nm_bytes).unwrap());
        let mut world = CreatureAiWorld::new(8);
        world.set_navmesh(nav);
        // Single zombie trapped against the closed door edge at x=9.99 trying to reach x=11.0
        let id = world
            .spawn_agent(CreatureKind::Infected, "ZmbM_HermitSkinny_Base", [9.95, 6.0, 5.0], 10.0, None)
            .unwrap();
        let target = [AiPlayerTarget {
            player_id: 1,
            position: [11.5, 6.0, 5.0],
            noise_radius: 15.0,
        }];
        for _ in 0..30 {
            world.step_ai(0.05, &target, None, None);
        }
        let a = world.agent(id).unwrap();
        assert_eq!(
            a.anim_speed(),
            0.0,
            "blocked zombie at closed door must have anim_speed 0.0, got {} (vel={:?}, actual={:?})",
            a.anim_speed(),
            a.velocity,
            a.actual_speed_mps
        );
    }

    #[test]
    fn mid_swing_infected_stays_in_attack_until_windup_finishes() {
        let mut world = CreatureAiWorld::new(4);
        let id = world
            .spawn_agent(CreatureKind::Infected, "ZmbM_HermitSkinny_Base", [100.0, 0.0, 100.0], 10.0, None)
            .unwrap();
        world.agents.iter_mut().find(|a| a.id == id).unwrap().yaw_radians = 0.0;
        let close_target = [AiPlayerTarget {
            player_id: 1,
            position: [100.0, 0.0, 101.35],
            noise_radius: 5.0,
        }];
        let out = world.step_ai(0.05, &close_target, None, None);
        assert!(out
            .events
            .iter()
            .any(|e| matches!(e, CreatureAiEvent::AttackStarted { creature_id } if *creature_id == id)));
        assert!(world.agent(id).unwrap().pending_attack_target_id == Some(1));

        // Player steps slightly out of attack_range (1.85m > 1.45m) mid-swing: zombie must finish swing in Attack, not sprint mid-swing!
        let step_back = [AiPlayerTarget {
            player_id: 1,
            position: [100.0, 0.0, 101.85],
            noise_radius: 5.0,
        }];
        world.step_ai(0.05, &step_back, None, None);
        let a = world.agent(id).unwrap();
        assert_eq!(a.brain, AiBrainState::Attack);
        assert_eq!(a.anim_speed(), 0.0);
    }

    #[test]
    fn single_tick_separation_nudge_does_not_twitch_anim_speed_down() {
        let mut world = CreatureAiWorld::new(11);
        let id = world
            .spawn_agent(CreatureKind::Infected, "ZmbM_HermitSkinny_Base", [100.0, 0.0, 100.0], 10.0, None)
            .unwrap();
        let target = [AiPlayerTarget {
            player_id: 1,
            position: [108.0, 0.0, 100.0],
            noise_radius: 10.0,
        }];
        for _ in 0..10 {
            world.step_ai(0.05, &target, None, None);
        }
        assert_eq!(world.agent(id).unwrap().anim_speed(), 3.0);
        // Spawn a second infected right in front at +0.15m so apply_infected_separation nudges backward for 1 tick.
        let id2 = world
            .spawn_agent(
                CreatureKind::Infected,
                "ZmbM_HermitSkinny_Base",
                [world.agent(id).unwrap().position[0] + 0.15, 0.0, 100.0],
                10.0,
                None,
            )
            .unwrap();
        world.step_ai(0.05, &target, None, None);
        let _ = id2;
        assert!(
            world.agent(id).unwrap().anim_speed() >= 2.0,
            "EMA speed smoothing must prevent single-tick nudge from twitching anim_speed down to 1.0 or 0.0: actual={:?}",
            world.agent(id).unwrap().actual_speed_mps
        );
    }

    #[test]
    fn infected_swing_whiffs_beyond_165m_and_behind_zombie() {
        // 1. Beyond 1.65m max impact reach -> must whiff.
        let mut world = CreatureAiWorld::new(4);
        let id = world
            .spawn_agent(
                CreatureKind::Infected,
                "ZmbM_HermitSkinny_Base",
                [100.0, 0.0, 100.0],
                10.0,
                None,
            )
            .unwrap();
        world.agents.iter_mut().find(|a| a.id == id).unwrap().yaw_radians = 0.0;
        let front_close = [AiPlayerTarget {
            player_id: 1,
            position: [100.0, 0.0, 101.20],
            noise_radius: 5.0,
        }];
        let out = world.step_ai(0.05, &front_close, None, None);
        assert!(out
            .events
            .iter()
            .any(|e| matches!(e, CreatureAiEvent::AttackStarted { creature_id } if *creature_id == id)));
        let too_far = [AiPlayerTarget {
            player_id: 1,
            position: [100.0, 0.0, 101.85],
            noise_radius: 5.0,
        }];
        for _ in 0..10 {
            let step = world.step_ai(0.05, &too_far, None, None);
            assert!(
                step.combat_hits.is_empty(),
                "infected swing must whiff when player steps out beyond 1.65m"
            );
        }

        // 2. Directly behind the zombie while facing +Z -> must whiff at WasHit().
        let mut world2 = CreatureAiWorld::new(4);
        let id2 = world2
            .spawn_agent(
                CreatureKind::Infected,
                "ZmbM_HermitSkinny_Base",
                [100.0, 0.0, 100.0],
                10.0,
                None,
            )
            .unwrap();
        world2.agents.iter_mut().find(|a| a.id == id2).unwrap().yaw_radians = 0.0;
        let out2 = world2.step_ai(0.05, &front_close, None, None);
        assert!(out2
            .events
            .iter()
            .any(|e| matches!(e, CreatureAiEvent::AttackStarted { creature_id } if *creature_id == id2)));
        let behind = [AiPlayerTarget {
            player_id: 1,
            position: [100.0, 0.0, 99.0],
            noise_radius: 5.0,
        }];
        // Step just long enough for the already-started 0.45s swing to resolve before zombie turns 180°.
        let mut hits = Vec::new();
        for tick in 0..9 {
            // Keep yaw locked +Z during swing to isolate the impact cone check from turn steering.
            if let Some(a) = world2.agents.iter_mut().find(|a| a.id == id2) {
                a.yaw_radians = 0.0;
            }
            let step = world2.step_ai(0.05, &behind, None, None);
            hits.extend(step.combat_hits);
            let _ = tick;
        }
        assert!(
            hits.is_empty(),
            "infected swing must NOT hit a player standing behind the zombie"
        );
    }

    #[test]
    fn infected_turns_to_face_player_before_swinging() {
        let mut world = CreatureAiWorld::new(4);
        let id = world
            .spawn_agent(
                CreatureKind::Infected,
                "ZmbM_HermitSkinny_Base",
                [100.0, 0.0, 100.0],
                10.0,
                None,
            )
            .unwrap();
        world.agents.iter_mut().find(|a| a.id == id).unwrap().yaw_radians = std::f32::consts::PI; // facing -Z, directly away from player
        let target_in_pos_z = [AiPlayerTarget {
            player_id: 1,
            position: [100.0, 0.0, 101.0],
            noise_radius: 5.0,
        }];

        // Tick 1: facing away -> AttackStarted must NOT fire yet.
        let first = world.step_ai(0.05, &target_in_pos_z, None, None);
        assert!(
            !first
                .events
                .iter()
                .any(|e| matches!(e, CreatureAiEvent::AttackStarted { creature_id } if *creature_id == id)),
            "infected facing away must turn before swinging"
        );

        // Over the next ticks (~1s), infected turns around to +Z, swings, and lands a hit.
        let mut saw_started = false;
        let mut saw_hit = false;
        for _ in 0..25 {
            let step = world.step_ai(0.05, &target_in_pos_z, None, None);
            if step
                .events
                .iter()
                .any(|e| matches!(e, CreatureAiEvent::AttackStarted { creature_id } if *creature_id == id))
            {
                saw_started = true;
            }
            if !step.combat_hits.is_empty() {
                saw_hit = true;
            }
        }
        assert!(saw_started && saw_hit, "infected must turn toward player, swing, and land hit");
    }
}
