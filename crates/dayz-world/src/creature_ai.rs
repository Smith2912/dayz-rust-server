//! Deterministic, multi-core-capable Infected & Wildlife AI simulation (`CreatureAiWorld`).

mod animation;
#[cfg(test)]
mod encounters;
mod perception;
mod traversal;
use perception::{Goal, Perception, PlayerSpatialIndex, fast_all3_finite, fast_is_finite, fast_sin_cos};
use traversal::Vault;

use crate::fast_hash::FxHashMap;
use crate::navmesh::{DetourNavMesh, POLY_AREA_GROUND, resolve_nav_surface_y};
use crate::net_id::NetId;
use crate::terrain::TerrainHeightfield;
use crate::wire_codec::CreatureAgrKind;
use crate::wrp_doors::StaticBuildingColliderIndex;
use std::f32::consts::TAU;
use std::sync::{Arc, OnceLock};

const DEFAULT_CORPSE_LIFETIME_SECS: f32 = 120.0;
/// Default agent threshold before [`CreatureAiWorld::tick_ai_parallel`] spawns `std::thread::scope`
/// worker threads (calibrated against `BENCHMARK_WAVE8.json` Windows thread-spawn overhead).
pub const DEFAULT_AI_PARALLEL_THRESHOLD: usize = 4096;

static CACHED_PARALLELISM: OnceLock<usize> = OnceLock::new();

#[inline]
fn cached_available_parallelism() -> usize {
    *CACHED_PARALLELISM.get_or_init(|| {
        std::thread::available_parallelism()
            .map(usize::from)
            .unwrap_or(1)
            .max(1)
    })
}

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

#[repr(C)]
#[derive(Debug, Clone, PartialEq)]
pub struct CreatureAgent {
    // --- Cache line 0 (64 bytes): hottest per-tick sense/step/sep/EMA fields ---
    pub position: [f32; 3],
    pub yaw_radians: f32,
    pub velocity: [f32; 3],
    pub aggro_memory_secs: f32,
    pub id: u64,
    pub revision: u64,
    pub target_player_id: Option<u64>,
    // --- Cache line 1 (64 bytes): hot brain state, timers, EMA, last_known, pending swing ---
    /// Actual achieved horizontal speed (m/s) after navmesh clamping and separation on the last tick.
    /// `None` before the agent's first simulated step so synthetic tests inspecting `velocity` work.
    pub actual_speed_mps: Option<f32>,
    pub attack_cooldown_remaining_secs: f32,
    pub state_timer_secs: f32,
    pub stagger_timer_secs: f32,
    pub last_turn_delta_deg: f32,
    pub stuck_timer_secs: f32,
    pub alive: bool,
    pub kind: CreatureKind,
    pub brain: AiBrainState,
    pub crawling: bool,
    last_known: Option<[f32; 3]>,
    pub pending_attack_target_id: Option<u64>,
    // --- Cache line 2 (64 bytes): warm caches & conditional timers ---
    pub detour_timer_secs: f32,
    pub path_replan_timer_secs: f32,
    /// Cooldown preventing `INFECTED_CMD_TURN` spam on consecutive 20 Hz ticks.
    pub turn_cmd_cooldown_secs: f32,
    vault_cooldown: f32,
    vault: Option<Box<Vault>>,
    target_hint_idx: u32,
    cached_yaw_bits: u32,
    cached_sin: f32,
    cached_cos: f32,
    /// Remaining windup time before an in-flight infected melee swing connects (`ZombieBase.c` `WasHit`).
    pub pending_attack_windup_secs: f32,
    pub pending_attack_damage: f32,
    /// Vanilla `CfgAIBehaviours.Infected.AlertSystem` alertness meter (`0..=100`).
    /// `< 20`: Calm, `20..80`: Alert/Disturbed, `>= 80`: Chase/Attracted.
    pub alert_level: f32,
    /// Remaining delay before `alert_level` begins decaying (`DropDelay = 1.0`).
    pub alert_decay_delay_secs: f32,
    /// Remaining bleed wound timer from sharp melee cuts.
    pub bleed_timer_secs: f32,
    /// Health loss per second while bleeding from sharp melee cuts.
    pub bleed_dps: f32,
    pub attack_sequence: u32,
    pub corpse_timer_secs: f32,
    rng_state: u64,
    // --- Cache lines 3..5 (cold in open-world ticks) ---
    pub home_position: [f32; 3],
    pub patrol_radius: f32,
    pub class_name: String,
    pub path_waypoints: Vec<[f32; 3]>,
    pub path_cursor: usize,
    pub path_goal: [f32; 3],
    pub health: f32,
    pub max_health: f32,
    leg_damage: f32,
    pub net_id: Option<NetId>,
    pub zone_index: Option<usize>,
    pub pending_hit_react: Option<u8>,
    pub detour_sign: i8,
    pub path_reached_goal: bool,
}

impl CreatureAgent {
    #[inline(always)]
    pub(super) fn facing_xz(&mut self) -> (f32, f32) {
        let bits = self.yaw_radians.to_bits();
        if bits == self.cached_yaw_bits {
            (self.cached_sin, self.cached_cos)
        } else {
            let (s, c) = fast_sin_cos(self.yaw_radians);
            self.cached_yaw_bits = bits;
            self.cached_sin = s;
            self.cached_cos = c;
            (s, c)
        }
    }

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
    /// `0.0 = idle`, `1.0 = walk (1.5 m/s)`, `2.0 = jog (2.9 m/s)`, `3.0 = sprint (8.9 m/s)`.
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
        if self.kind == CreatureKind::Infected {
            return if h_speed <= 1.5 {
                h_speed / 1.5
            } else if h_speed <= 2.9 {
                1.0 + (h_speed - 1.5) / (2.9 - 1.5)
            } else {
                (2.0 + (h_speed - 2.9) / (8.9 - 2.9)).min(3.0)
            };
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
const INV_OBSTACLE_CELL_SIZE_M: f32 = 1.0 / OBSTACLE_CELL_SIZE_M;

#[derive(Debug, Clone, Default)]
pub struct ObstacleGrid {
    cells: FxHashMap<(i32, i32), Vec<([f32; 2], f32)>>,
}

impl ObstacleGrid {
    pub fn from_circles(circles: impl IntoIterator<Item = ([f32; 2], f32)>) -> Self {
        let mut cells: FxHashMap<(i32, i32), Vec<([f32; 2], f32)>> = FxHashMap::default();
        for (center, radius) in circles {
            if !center[0].is_finite() || !center[1].is_finite() || !radius.is_finite() || radius <= 0.0
            {
                continue;
            }
            let min_cx = ((center[0] - radius) * INV_OBSTACLE_CELL_SIZE_M).floor() as i32;
            let max_cx = ((center[0] + radius) * INV_OBSTACLE_CELL_SIZE_M).floor() as i32;
            let min_cz = ((center[1] - radius) * INV_OBSTACLE_CELL_SIZE_M).floor() as i32;
            let max_cz = ((center[1] + radius) * INV_OBSTACLE_CELL_SIZE_M).floor() as i32;
            for cx in min_cx..=max_cx {
                for cz in min_cz..=max_cz {
                    cells.entry((cx, cz)).or_default().push((center, radius));
                }
            }
        }
        Self { cells }
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.cells.is_empty()
    }

    #[inline]
    pub fn resolve_slide(&self, prev_x: f32, prev_z: f32, mut next_x: f32, mut next_z: f32) -> (f32, f32) {
        if self.cells.is_empty() {
            return (next_x, next_z);
        }
        let cx = (next_x * INV_OBSTACLE_CELL_SIZE_M).floor() as i32;
        let cz = (next_z * INV_OBSTACLE_CELL_SIZE_M).floor() as i32;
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

    #[inline]
    pub fn contains_point(&self, x: f32, z: f32, pad: f32) -> bool {
        if self.cells.is_empty() {
            return false;
        }
        let cx = (x * INV_OBSTACLE_CELL_SIZE_M).floor() as i32;
        let cz = (z * INV_OBSTACLE_CELL_SIZE_M).floor() as i32;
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

const SEP_UNSEEN: u32 = u32::MAX;
const SEP_UNORDERED_FLAG: u32 = 0x8000_0000;
const SEP_TWO_OR_MORE_FLAG: u32 = 0x4000_0000;
const SEP_IDX_MASK: u32 = 0x3FFF_FFFF;
const SEP_BUCKETS: usize = 128;

#[derive(Debug, Clone, Copy)]
struct ActiveInfectedEntry {
    position: [f32; 3],
    pre_x: f32,
    pre_z: f32,
    /// Bits `0..31` = index in `CreatureAiWorld::agents`; bit `31` = `!can_push`.
    agent_idx_flags: u32,
}

impl ActiveInfectedEntry {
    #[inline(always)]
    fn agent_idx(self) -> usize {
        (self.agent_idx_flags & 0x7FFF_FFFF) as usize
    }

    #[inline(always)]
    fn can_push(self) -> bool {
        (self.agent_idx_flags & 0x8000_0000) == 0
    }
}

/// Compact 16-byte L1-resident sweep entry sorted ascending along the wider horizontal axis (`key`).
#[derive(Debug, Clone, Copy, Default)]
struct SepSweepItem {
    key: f32,
    other: f32,
    y: f32,
    entry_idx: u32,
}

/// Undirected colliding pair `(ea, eb)` storing force `(ax, az)` acting ON `ea` (`eb` gets `(-ax, -az)`).
#[derive(Debug, Clone, Copy, Default)]
struct SepPair {
    ea: u32,
    eb: u32,
    ax: f32,
    az: f32,
}

#[derive(Debug, Clone, Copy, Default)]
struct SepDirectedHit {
    other_idx: u32,
    fx: f32,
    fz: f32,
}

/// Zero-alloc (in steady state) L1-resident 1D axis-sweep-and-prune scratch for O(K) infected separation:
/// - Sorts compact 16B `SepSweepItem`s along the wider horizontal axis via a 128-bucket counting pass
///   (256B stack histogram) + tiny per-bucket insertion sort (fallback to `sort_unstable_by` on outliers).
/// - Sweeps forward while `b.key - a.key < 0.70m`, computing each colliding pair's `sqrt`/`div` ONCE
///   and exploiting IEEE 754 2-operand addition commutativity so only agents with >=3 out-of-order
///   hits ever need exact sorted re-summation.
/// - Applies pushes + EMA in strictly ascending `agent_idx` order for sequential hardware prefetching.
#[derive(Debug, Clone, Default)]
struct SeparationScratch {
    entries: Vec<ActiveInfectedEntry>,
    sweep: Vec<SepSweepItem>,
    entry_buckets: Vec<u8>,
    pairs: Vec<SepPair>,
    push_acc: Vec<[f32; 2]>,
    last_other: Vec<u32>,
    unordered_agents: Vec<u32>,
    unordered_counts: Vec<u16>,
    unordered_offsets: Vec<u32>,
    unordered_write: Vec<u32>,
    unordered_hits: Vec<SepDirectedHit>,
    min_x: f32,
    max_x: f32,
    min_z: f32,
    max_z: f32,
    sweep_x: bool,
    all_finite: bool,
}

impl SeparationScratch {
    #[inline(always)]
    fn begin_tick(&mut self) {
        self.entries.clear();
        self.min_x = f32::INFINITY;
        self.max_x = f32::NEG_INFINITY;
        self.min_z = f32::INFINITY;
        self.max_z = f32::NEG_INFINITY;
        self.all_finite = true;
    }

    #[inline(always)]
    fn push_entry(
        &mut self,
        agent_idx: usize,
        _id: u64,
        position: [f32; 3],
        pre_x: f32,
        pre_z: f32,
        can_push: bool,
    ) {
        let px = position[0];
        let pz = position[2];
        if self.all_finite && fast_all3_finite(px, position[1], pz) {
            if px < self.min_x {
                self.min_x = px;
            }
            if px > self.max_x {
                self.max_x = px;
            }
            if pz < self.min_z {
                self.min_z = pz;
            }
            if pz > self.max_z {
                self.max_z = pz;
            }
        } else {
            self.all_finite = false;
        }
        let flags = (agent_idx as u32) | if can_push { 0 } else { 0x8000_0000 };
        self.entries.push(ActiveInfectedEntry {
            position,
            pre_x,
            pre_z,
            agent_idx_flags: flags,
        });
    }

    fn sort_sweep(&mut self) {
        let n = self.entries.len();
        if self.sweep.len() < n {
            self.sweep.resize(n, SepSweepItem::default());
        } else {
            self.sweep.truncate(n);
        }
        let span_x = self.max_x - self.min_x;
        let span_z = self.max_z - self.min_z;
        self.sweep_x = span_x >= span_z;
        let (min_k, span) = if self.sweep_x {
            (self.min_x, span_x)
        } else {
            (self.min_z, span_z)
        };

        if !fast_is_finite(span) || span <= 1e-4 || n > u16::MAX as usize {
            for (i, e) in self.entries.iter().enumerate() {
                let (key, other) = if self.sweep_x {
                    (e.position[0], e.position[2])
                } else {
                    (e.position[2], e.position[0])
                };
                self.sweep[i] = SepSweepItem {
                    key,
                    other,
                    y: e.position[1],
                    entry_idx: i as u32,
                };
            }
            self.sweep.sort_unstable_by(|a, b| a.key.total_cmp(&b.key));
            return;
        }

        let scale = (SEP_BUCKETS as f32 - 1.0) / span;
        let mut counts = [0u16; SEP_BUCKETS];
        self.entry_buckets.clear();
        if self.entry_buckets.capacity() < n {
            self.entry_buckets
                .reserve(n - self.entry_buckets.capacity());
        }

        if self.sweep_x {
            for e in &self.entries {
                let b = (((e.position[0] - min_k) * scale) as usize).min(SEP_BUCKETS - 1);
                counts[b] += 1;
                self.entry_buckets.push(b as u8);
            }
        } else {
            for e in &self.entries {
                let b = (((e.position[2] - min_k) * scale) as usize).min(SEP_BUCKETS - 1);
                counts[b] += 1;
                self.entry_buckets.push(b as u8);
            }
        }

        let mut offsets = [0u16; SEP_BUCKETS];
        let mut acc = 0u16;
        for b in 0..SEP_BUCKETS {
            offsets[b] = acc;
            acc += counts[b];
        }
        let mut write = offsets;

        if self.sweep_x {
            for (i, (e, &b)) in self
                .entries
                .iter()
                .zip(self.entry_buckets.iter())
                .enumerate()
            {
                let bi = b as usize;
                let dst = write[bi] as usize;
                write[bi] = (dst + 1) as u16;
                self.sweep[dst] = SepSweepItem {
                    key: e.position[0],
                    other: e.position[2],
                    y: e.position[1],
                    entry_idx: i as u32,
                };
            }
        } else {
            for (i, (e, &b)) in self
                .entries
                .iter()
                .zip(self.entry_buckets.iter())
                .enumerate()
            {
                let bi = b as usize;
                let dst = write[bi] as usize;
                write[bi] = (dst + 1) as u16;
                self.sweep[dst] = SepSweepItem {
                    key: e.position[2],
                    other: e.position[0],
                    y: e.position[1],
                    entry_idx: i as u32,
                };
            }
        }

        for b in 0..SEP_BUCKETS {
            let cnt = counts[b] as usize;
            if cnt > 1 {
                let start = offsets[b] as usize;
                let slice = &mut self.sweep[start..start + cnt];
                if cnt <= 24 {
                    for i in 1..cnt {
                        let item = slice[i];
                        let mut j = i;
                        while j > 0 && slice[j - 1].key > item.key {
                            slice[j] = slice[j - 1];
                            j -= 1;
                        }
                        slice[j] = item;
                    }
                } else {
                    slice.sort_unstable_by(|a, b| a.key.total_cmp(&b.key));
                }
            }
        }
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
    id_to_index: FxHashMap<u64, usize>,
    next_id: u64,
    max_total_creatures: usize,
    corpse_lifetime_secs: f32,
    obstacles: ObstacleGrid,
    static_colliders: Option<StaticBuildingColliderIndex>,
    navmesh: Option<Arc<DetourNavMesh>>,
    closed_doors: Vec<[f32; 3]>,
    open_doors: Vec<[f32; 3]>,
    perception: Perception,
    player_index: PlayerSpatialIndex,
    sep_scratch: SeparationScratch,
    pre_step_xz_scratch: Vec<[f32; 2]>,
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
            id_to_index: FxHashMap::default(),
            next_id: 1,
            max_total_creatures,
            corpse_lifetime_secs: DEFAULT_CORPSE_LIFETIME_SECS,
            obstacles: ObstacleGrid::default(),
            static_colliders: None,
            navmesh: None,
            closed_doors: Vec::new(),
            open_doors: Vec::new(),
            perception: Perception::default(),
            player_index: PlayerSpatialIndex::default(),
            sep_scratch: SeparationScratch::default(),
            pre_step_xz_scratch: Vec::new(),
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
        self.invalidate_door_paths();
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
            alert_level: 0.0,
            alert_decay_delay_secs: 0.0,
            bleed_timer_secs: 0.0,
            bleed_dps: 0.0,
            turn_cmd_cooldown_secs: 0.0,
            actual_speed_mps: None,
            crawling: false,
            leg_damage: 0.,
            vault: None,
            vault_cooldown: 0.,
            target_hint_idx: u32::MAX,
            cached_yaw_bits: u32::MAX,
            cached_sin: 0.0,
            cached_cos: 1.0,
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
    pub fn apply_bleed(&mut self, creature_id: u64, duration_secs: f32, dps: f32) -> bool {
        if !duration_secs.is_finite() || !dps.is_finite() || duration_secs <= 0.0 || dps <= 0.0 {
            return false;
        }
        let Some(&idx) = self.id_to_index.get(&creature_id) else {
            return false;
        };
        let Some(agent) = self.agents.get_mut(idx) else {
            return false;
        };
        if !agent.alive || agent.brain == AiBrainState::Dead {
            return false;
        }
        agent.bleed_timer_secs = agent.bleed_timer_secs.max(duration_secs);
        agent.bleed_dps = agent.bleed_dps.max(dps);
        true
    }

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
                agent.aggro_memory_secs = 10.0;
                if agent.kind == CreatureKind::Infected {
                    agent.alert_level = 100.0;
                    agent.alert_decay_delay_secs = 1.0;
                }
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
        let mut outcome = AiTickOutcome::default();
        self.step_ai_into(dt_secs, players, terrain, max_agents, &mut outcome);
        outcome
    }

    /// Zero-alloc-steady-state sequential AI tick writing results into a caller-owned `AiTickOutcome`.
    pub fn step_ai_into(
        &mut self,
        dt_secs: f32,
        players: &[AiPlayerTarget],
        terrain: Option<&TerrainHeightfield>,
        max_agents: Option<usize>,
        outcome: &mut AiTickOutcome,
    ) {
        outcome.agents_stepped = 0;
        outcome.combat_hits.clear();
        outcome.events.clear();
        outcome.corpse_despawned = 0;
        if !dt_secs.is_finite() || dt_secs <= 0.0 || self.agents.is_empty() {
            outcome.active_count = self.active_count();
            return;
        }
        let step_count = max_agents.unwrap_or(self.agents.len()).min(self.agents.len());
        self.revision += 1;
        self.perception.advance(dt_secs);
        self.player_index.build(players, &self.perception);
        self.sep_scratch.begin_tick();

        let has_world_geo = terrain.is_some()
            || !self.obstacles.is_empty()
            || self.static_colliders.is_some()
            || self.navmesh.is_some()
            || !self.closed_doors.is_empty()
            || !self.open_doors.is_empty()
            || self.perception.has_smoke();

        if has_world_geo {
            self.step_ai_into_inner::<true>(dt_secs, players, terrain, step_count, outcome);
        } else {
            self.step_ai_into_inner::<false>(dt_secs, players, terrain, step_count, outcome);
        }
    }

    fn step_ai_into_inner<const HAS_WORLD_GEO: bool>(
        &mut self,
        dt_secs: f32,
        players: &[AiPlayerTarget],
        terrain: Option<&TerrainHeightfield>,
        step_count: usize,
        outcome: &mut AiTickOutcome,
    ) {
        let tick_rev = self.revision;
        outcome.agents_stepped = step_count;
        let inv_dt = 1.0 / dt_secs.max(1e-4);
        let mut active_count = 0usize;
        let mut any_expired_corpse = false;

        let perception = &self.perception;
        let player_index = &self.player_index;
        let obstacles = &self.obstacles;
        let static_colliders = self.static_colliders.as_ref();
        let navmesh = self.navmesh.as_deref();
        let closed_doors = &self.closed_doors;
        let open_doors = &self.open_doors;
        let sep_scratch = &mut self.sep_scratch;

        for (idx, agent) in self.agents[..step_count].iter_mut().enumerate() {
            let pre_x = agent.position[0];
            let pre_z = agent.position[2];
            step_single_agent::<HAS_WORLD_GEO>(
                agent,
                dt_secs,
                players,
                player_index,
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
            if agent.alive {
                active_count += 1;
                if agent.kind == CreatureKind::Infected
                    && matches!(agent.brain, AiBrainState::Chase | AiBrainState::Attack)
                {
                    let can_push = !agent.is_vaulting() && agent.stagger_timer_secs <= 0.0;
                    sep_scratch.push_entry(idx, agent.id, agent.position, pre_x, pre_z, can_push);
                    if !can_push {
                        update_single_actual_speed_ema(agent, pre_x, pre_z, inv_dt);
                    }
                } else {
                    update_single_actual_speed_ema(agent, pre_x, pre_z, inv_dt);
                }
            } else {
                if agent.corpse_timer_secs <= 0.0 {
                    any_expired_corpse = true;
                }
                update_single_actual_speed_ema(agent, pre_x, pre_z, inv_dt);
            }
        }

        if step_count < self.agents.len() {
            for agent in &self.agents[step_count..] {
                if agent.alive {
                    active_count += 1;
                } else if agent.corpse_timer_secs <= 0.0 {
                    any_expired_corpse = true;
                }
            }
        }

        self.finish_infected_separation_and_ema::<HAS_WORLD_GEO>(terrain, inv_dt);
        if any_expired_corpse {
            self.cleanup_expired_corpses(outcome);
        }
        outcome.active_count = active_count;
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
        let mut outcome = AiTickOutcome::default();
        self.tick_ai_parallel_with_threshold_into(
            dt_secs,
            players,
            terrain,
            max_agents,
            DEFAULT_AI_PARALLEL_THRESHOLD,
            &mut outcome,
        );
        outcome
    }

    /// Reusable-outcome counterpart to [`Self::tick_ai_parallel`].
    pub fn tick_ai_parallel_into(
        &mut self,
        dt_secs: f32,
        players: &[AiPlayerTarget],
        terrain: Option<&TerrainHeightfield>,
        max_agents: Option<usize>,
        outcome: &mut AiTickOutcome,
    ) {
        self.tick_ai_parallel_with_threshold_into(
            dt_secs,
            players,
            terrain,
            max_agents,
            DEFAULT_AI_PARALLEL_THRESHOLD,
            outcome,
        );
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
        let mut outcome = AiTickOutcome::default();
        self.tick_ai_parallel_with_threshold_into(
            dt_secs,
            players,
            terrain,
            max_agents,
            parallel_threshold,
            &mut outcome,
        );
        outcome
    }

    /// Reusable-outcome counterpart to [`Self::tick_ai_parallel_with_threshold`].
    pub fn tick_ai_parallel_with_threshold_into(
        &mut self,
        dt_secs: f32,
        players: &[AiPlayerTarget],
        terrain: Option<&TerrainHeightfield>,
        max_agents: Option<usize>,
        parallel_threshold: usize,
        outcome: &mut AiTickOutcome,
    ) {
        let step_count = max_agents.unwrap_or(self.agents.len()).min(self.agents.len());
        // Check threshold BEFORE reading cached parallelism so small worlds never touch synchronization.
        if !dt_secs.is_finite()
            || dt_secs <= 0.0
            || step_count < parallel_threshold.max(1)
        {
            self.step_ai_into(dt_secs, players, terrain, max_agents, outcome);
            return;
        }
        let workers = cached_available_parallelism().min(step_count);
        if workers <= 1 {
            self.step_ai_into(dt_secs, players, terrain, max_agents, outcome);
            return;
        }

        outcome.agents_stepped = step_count;
        outcome.combat_hits.clear();
        outcome.events.clear();
        outcome.corpse_despawned = 0;

        self.revision += 1;
        self.perception.advance(dt_secs);
        self.player_index.build(players, &self.perception);
        self.sep_scratch.begin_tick();

        let has_world_geo = terrain.is_some()
            || !self.obstacles.is_empty()
            || self.static_colliders.is_some()
            || self.navmesh.is_some()
            || !self.closed_doors.is_empty()
            || !self.open_doors.is_empty()
            || self.perception.has_smoke();

        if has_world_geo {
            self.tick_ai_parallel_inner::<true>(
                dt_secs, players, terrain, step_count, workers, outcome,
            );
        } else {
            self.tick_ai_parallel_inner::<false>(
                dt_secs, players, terrain, step_count, workers, outcome,
            );
        }
    }

    fn tick_ai_parallel_inner<const HAS_WORLD_GEO: bool>(
        &mut self,
        dt_secs: f32,
        players: &[AiPlayerTarget],
        terrain: Option<&TerrainHeightfield>,
        step_count: usize,
        workers: usize,
        outcome: &mut AiTickOutcome,
    ) {
        let tick_rev = self.revision;
        self.pre_step_xz_scratch.clear();
        if self.pre_step_xz_scratch.capacity() < step_count {
            self.pre_step_xz_scratch
                .reserve(step_count - self.pre_step_xz_scratch.capacity());
        }
        for a in &self.agents[..step_count] {
            self.pre_step_xz_scratch.push([a.position[0], a.position[2]]);
        }

        let chunk_size = step_count.div_ceil(workers);
        let perception = &self.perception;
        let player_index = &self.player_index;
        let obstacles = &self.obstacles;
        let static_colliders = self.static_colliders.as_ref();
        let navmesh = self.navmesh.as_deref();
        let closed_doors = &self.closed_doors;
        let open_doors = &self.open_doors;

        // Run chunk 0 inline on the calling thread and spawn workers - 1 helpers to avoid
        // oversubscribing physical cores while preserving exact deterministic chunk order.
        let mut chunks_iter = self.agents[..step_count].chunks_mut(chunk_size);
        let first_chunk = chunks_iter.next();
        let (first_out, tail_outputs): (
            (Vec<AiCombatHit>, Vec<CreatureAiEvent>),
            Vec<(Vec<AiCombatHit>, Vec<CreatureAiEvent>)>,
        ) = std::thread::scope(|s| {
            let mut handles = Vec::with_capacity(workers.saturating_sub(1));
            for chunk in chunks_iter {
                handles.push(s.spawn(move || {
                    let mut hits = Vec::new();
                    let mut events = Vec::new();
                    for agent in chunk {
                        step_single_agent::<HAS_WORLD_GEO>(
                            agent,
                            dt_secs,
                            players,
                            player_index,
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
            let mut first_hits = Vec::new();
            let mut first_events = Vec::new();
            if let Some(chunk0) = first_chunk {
                for agent in chunk0 {
                    step_single_agent::<HAS_WORLD_GEO>(
                        agent,
                        dt_secs,
                        players,
                        player_index,
                        perception,
                        terrain,
                        obstacles,
                        static_colliders,
                        navmesh,
                        closed_doors,
                        open_doors,
                        tick_rev,
                        &mut first_hits,
                        &mut first_events,
                    );
                }
            }
            let tail = handles
                .into_iter()
                .map(|h| h.join().expect("creature AI worker panicked"))
                .collect();
            ((first_hits, first_events), tail)
        });

        outcome.combat_hits.extend(first_out.0);
        outcome.events.extend(first_out.1);
        for (hits, events) in tail_outputs {
            outcome.combat_hits.extend(hits);
            outcome.events.extend(events);
        }

        let inv_dt = 1.0 / dt_secs.max(1e-4);
        let mut active_count = 0usize;
        let mut any_expired_corpse = false;
        let sep_scratch = &mut self.sep_scratch;
        for (idx, (agent, &[pre_x, pre_z])) in self.agents[..step_count]
            .iter_mut()
            .zip(self.pre_step_xz_scratch.iter())
            .enumerate()
        {
            if agent.alive {
                active_count += 1;
                if agent.kind == CreatureKind::Infected
                    && matches!(agent.brain, AiBrainState::Chase | AiBrainState::Attack)
                {
                    let can_push = !agent.is_vaulting() && agent.stagger_timer_secs <= 0.0;
                    sep_scratch.push_entry(idx, agent.id, agent.position, pre_x, pre_z, can_push);
                    if !can_push {
                        update_single_actual_speed_ema(agent, pre_x, pre_z, inv_dt);
                    }
                } else {
                    update_single_actual_speed_ema(agent, pre_x, pre_z, inv_dt);
                }
            } else {
                if agent.corpse_timer_secs <= 0.0 {
                    any_expired_corpse = true;
                }
                update_single_actual_speed_ema(agent, pre_x, pre_z, inv_dt);
            }
        }
        if step_count < self.agents.len() {
            for agent in &self.agents[step_count..] {
                if agent.alive {
                    active_count += 1;
                } else if agent.corpse_timer_secs <= 0.0 {
                    any_expired_corpse = true;
                }
            }
        }

        self.finish_infected_separation_and_ema::<HAS_WORLD_GEO>(terrain, inv_dt);
        if any_expired_corpse {
            self.cleanup_expired_corpses(outcome);
        }
        outcome.active_count = active_count;
    }

    /// Gently separate overlapping chasing/attacking infected in O(K) using an L1-resident
    /// 1D axis-sweep-and-prune along the wider horizontal axis with pair-symmetric force computation,
    /// bit-exact ascending-index summation parity with the O(K^2) oracle, and sequential writeback.
    fn finish_infected_separation_and_ema<const HAS_WORLD_GEO: bool>(
        &mut self,
        terrain: Option<&TerrainHeightfield>,
        inv_dt: f32,
    ) {
        const MIN_SEP_M: f32 = 0.70;
        const INV_MIN_SEP_M: f32 = 1.0 / MIN_SEP_M;
        const MIN_SEP_SQ: f32 = MIN_SEP_M * MIN_SEP_M;
        const MAX_PUSH_M: f32 = 0.15;
        const MAX_PUSH_SQ: f32 = MAX_PUSH_M * MAX_PUSH_M;

        let n = self.sep_scratch.entries.len();
        if n == 0 {
            return;
        }
        if n == 1 {
            let entry = self.sep_scratch.entries[0];
            if entry.can_push() {
                update_single_actual_speed_ema(
                    &mut self.agents[entry.agent_idx()],
                    entry.pre_x,
                    entry.pre_z,
                    inv_dt,
                );
            }
            return;
        }

        let static_colliders = self.static_colliders.as_ref();
        let navmesh = self.navmesh.as_deref();
        let closed_doors = &self.closed_doors;
        let open_doors = &self.open_doors;
        let revision = self.revision;
        let agents = &mut self.agents;
        let sep = &mut self.sep_scratch;

        if !sep.all_finite || n <= 16 {
            finish_infected_separation_naive::<HAS_WORLD_GEO>(
                sep,
                agents,
                revision,
                terrain,
                static_colliders,
                navmesh,
                closed_doors,
                open_doors,
                inv_dt,
            );
            return;
        }

        sep.sort_sweep();
        if sep.push_acc.len() < n {
            sep.push_acc.resize(n, [0.0, 0.0]);
        } else {
            sep.push_acc.truncate(n);
        }
        if sep.last_other.len() < n {
            sep.last_other.resize(n, SEP_UNSEEN);
        } else {
            sep.last_other.truncate(n);
        }
        sep.last_other.fill(SEP_UNSEEN);
        sep.pairs.clear();
        sep.unordered_agents.clear();

        let sweep_x = sep.sweep_x;
        let sweep = &sep.sweep[..n];
        let entries = &sep.entries[..n];
        let push_acc = &mut sep.push_acc[..n];
        let last_other = &mut sep.last_other[..n];
        let pairs = &mut sep.pairs;
        let unordered_agents = &mut sep.unordered_agents;
        let max_idx = n - 1;

        for i in 0..n {
            let a = sweep[i];
            let ea = a.entry_idx;
            for b in &sweep[(i + 1)..] {
                let dk = b.key - a.key;
                if dk >= MIN_SEP_M {
                    break;
                }
                let do_ = b.other - a.other;
                if do_.abs() >= MIN_SEP_M {
                    continue;
                }
                if (a.y - b.y).abs() > 1.8 {
                    continue;
                }
                // Compute (ddx, ddz) in canonical (x, z) order for exact d2 parity with oracle.
                let (ddx, ddz) = if sweep_x {
                    (a.key - b.key, a.other - b.other)
                } else {
                    (a.other - b.other, a.key - b.key)
                };
                let d2 = ddx * ddx + ddz * ddz;
                if d2 >= MIN_SEP_SQ {
                    continue;
                }
                let eb = b.entry_idx;
                let ea_u = (ea as usize).min(max_idx);
                let eb_u = (eb as usize).min(max_idx);
                let (ax, az) = if d2 > 1e-6 {
                    let d = d2.sqrt();
                    let w = (MIN_SEP_M - d) * INV_MIN_SEP_M;
                    ((ddx / d) * w * 0.10, (ddz / d) * w * 0.10)
                } else {
                    let id_a = agents[entries[ea_u].agent_idx()].id;
                    let id_b = agents[entries[eb_u].agent_idx()].id;
                    let sign = if id_a > id_b { 1.0 } else { -1.0 };
                    (sign * 0.10, 0.0)
                };
                // Normalize -0.0 to +0.0 so `(-ax) + 0.0` matches oracle's `(+0.0)/d*w*0.10` bit-for-bit.
                let bx = -ax + 0.0;
                let bz = -az + 0.0;

                pairs.push(SepPair { ea, eb, ax, az });

                // IEEE 754 addition of 2 finite floats is strictly commutative (`v1 + v2 == v2 + v1`),
                // so only agents receiving >=3 hits out of ascending `other_idx` order need re-summation.
                let prev_a = last_other[ea_u];
                if prev_a == SEP_UNSEEN {
                    push_acc[ea_u] = [ax, az];
                    last_other[ea_u] = eb;
                } else if (prev_a & SEP_UNORDERED_FLAG) == 0 {
                    if (prev_a & SEP_TWO_OR_MORE_FLAG) == 0 {
                        push_acc[ea_u][0] += ax;
                        push_acc[ea_u][1] += az;
                        last_other[ea_u] = SEP_TWO_OR_MORE_FLAG | prev_a.max(eb);
                    } else if eb > (prev_a & SEP_IDX_MASK) {
                        push_acc[ea_u][0] += ax;
                        push_acc[ea_u][1] += az;
                        last_other[ea_u] = SEP_TWO_OR_MORE_FLAG | eb;
                    } else {
                        let u_idx = unordered_agents.len() as u32;
                        unordered_agents.push(ea);
                        last_other[ea_u] = SEP_UNORDERED_FLAG | u_idx;
                    }
                }

                let prev_b = last_other[eb_u];
                if prev_b == SEP_UNSEEN {
                    push_acc[eb_u] = [bx, bz];
                    last_other[eb_u] = ea;
                } else if (prev_b & SEP_UNORDERED_FLAG) == 0 {
                    if (prev_b & SEP_TWO_OR_MORE_FLAG) == 0 {
                        push_acc[eb_u][0] += bx;
                        push_acc[eb_u][1] += bz;
                        last_other[eb_u] = SEP_TWO_OR_MORE_FLAG | prev_b.max(ea);
                    } else if ea > (prev_b & SEP_IDX_MASK) {
                        push_acc[eb_u][0] += bx;
                        push_acc[eb_u][1] += bz;
                        last_other[eb_u] = SEP_TWO_OR_MORE_FLAG | ea;
                    } else {
                        let u_idx = unordered_agents.len() as u32;
                        unordered_agents.push(eb);
                        last_other[eb_u] = SEP_UNORDERED_FLAG | u_idx;
                    }
                }
            }
        }

        if !sep.unordered_agents.is_empty() {
            resum_unordered_sep_agents(sep);
        }

        // Sequential ascending writeback over `self.agents` (strictly ascending `agent_idx`).
        for (e_idx, entry) in sep.entries.iter().enumerate() {
            if !entry.can_push() {
                continue;
            }
            let agent = &mut agents[entry.agent_idx()];
            if sep.last_other[e_idx] != SEP_UNSEEN {
                let [mut push_x, mut push_z] = sep.push_acc[e_idx];
                let mag_sq = push_x * push_x + push_z * push_z;
                if mag_sq > 1e-8 {
                    if mag_sq > MAX_PUSH_SQ {
                        let s = MAX_PUSH_M / mag_sq.sqrt();
                        push_x *= s;
                        push_z *= s;
                    }
                    let cand_x = entry.position[0] + push_x;
                    let cand_z = entry.position[2] + push_z;
                    if !HAS_WORLD_GEO {
                        agent.position[0] = cand_x;
                        agent.position[2] = cand_z;
                        agent.revision = revision;
                    } else if let Some((next_pos, _)) = resolve_ai_step(
                        entry.position,
                        cand_x,
                        cand_z,
                        terrain,
                        static_colliders,
                        navmesh,
                        closed_doors,
                        open_doors,
                    ) {
                        agent.position = next_pos;
                        agent.revision = revision;
                    }
                }
            }
            update_single_actual_speed_ema(agent, entry.pre_x, entry.pre_z, inv_dt);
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

/// Re-sum colliding neighbor pushes in strictly ascending `other_idx` order for the rare subset
/// of agents whose >=3 hits arrived out of `entry_idx` order during the 1D axis sweep.
#[cold]
#[inline(never)]
fn resum_unordered_sep_agents(sep: &mut SeparationScratch) {
    let u_count = sep.unordered_agents.len();
    sep.unordered_counts.clear();
    sep.unordered_counts.resize(u_count, 0);

    for p in &sep.pairs {
        let la = sep.last_other[p.ea as usize];
        if la != SEP_UNSEEN && (la & SEP_UNORDERED_FLAG) != 0 {
            sep.unordered_counts[(la & !SEP_UNORDERED_FLAG) as usize] += 1;
        }
        let lb = sep.last_other[p.eb as usize];
        if lb != SEP_UNSEEN && (lb & SEP_UNORDERED_FLAG) != 0 {
            sep.unordered_counts[(lb & !SEP_UNORDERED_FLAG) as usize] += 1;
        }
    }

    sep.unordered_offsets.clear();
    sep.unordered_write.clear();
    let mut total = 0u32;
    for &c in &sep.unordered_counts {
        sep.unordered_offsets.push(total);
        sep.unordered_write.push(total);
        total += u32::from(c);
    }
    sep.unordered_offsets.push(total);

    let total_usize = total as usize;
    if sep.unordered_hits.len() < total_usize {
        sep.unordered_hits
            .resize(total_usize, SepDirectedHit::default());
    } else {
        sep.unordered_hits.truncate(total_usize);
    }

    for p in &sep.pairs {
        let la = sep.last_other[p.ea as usize];
        if la != SEP_UNSEEN && (la & SEP_UNORDERED_FLAG) != 0 {
            let ui = (la & !SEP_UNORDERED_FLAG) as usize;
            let dst = sep.unordered_write[ui] as usize;
            sep.unordered_write[ui] = (dst + 1) as u32;
            sep.unordered_hits[dst] = SepDirectedHit {
                other_idx: p.eb,
                fx: p.ax,
                fz: p.az,
            };
        }
        let lb = sep.last_other[p.eb as usize];
        if lb != SEP_UNSEEN && (lb & SEP_UNORDERED_FLAG) != 0 {
            let ui = (lb & !SEP_UNORDERED_FLAG) as usize;
            let dst = sep.unordered_write[ui] as usize;
            sep.unordered_write[ui] = (dst + 1) as u32;
            sep.unordered_hits[dst] = SepDirectedHit {
                other_idx: p.ea,
                fx: -p.ax + 0.0,
                fz: -p.az + 0.0,
            };
        }
    }

    for u in 0..u_count {
        let start = sep.unordered_offsets[u] as usize;
        let end = sep.unordered_offsets[u + 1] as usize;
        let slice = &mut sep.unordered_hits[start..end];
        if slice.len() <= 24 {
            for i in 1..slice.len() {
                let item = slice[i];
                let mut j = i;
                while j > 0 && slice[j - 1].other_idx > item.other_idx {
                    slice[j] = slice[j - 1];
                    j -= 1;
                }
                slice[j] = item;
            }
        } else {
            slice.sort_unstable_by_key(|h| h.other_idx);
        }
        let mut px = 0.0f32;
        let mut pz = 0.0f32;
        for h in slice.iter() {
            px += h.fx;
            pz += h.fz;
        }
        sep.push_acc[sep.unordered_agents[u] as usize] = [px, pz];
    }
}

#[cold]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn finish_infected_separation_naive<const HAS_WORLD_GEO: bool>(
    sep: &SeparationScratch,
    agents: &mut [CreatureAgent],
    revision: u64,
    terrain: Option<&TerrainHeightfield>,
    static_colliders: Option<&StaticBuildingColliderIndex>,
    navmesh: Option<&DetourNavMesh>,
    closed_doors: &[[f32; 3]],
    open_doors: &[[f32; 3]],
    inv_dt: f32,
) {
    const MIN_SEP_M: f32 = 0.70;
    const INV_MIN_SEP_M: f32 = 1.0 / MIN_SEP_M;
    const MIN_SEP_SQ: f32 = MIN_SEP_M * MIN_SEP_M;
    const MAX_PUSH_M: f32 = 0.15;
    const MAX_PUSH_SQ: f32 = MAX_PUSH_M * MAX_PUSH_M;

    for (e_idx, entry) in sep.entries.iter().enumerate() {
        if !entry.can_push() {
            continue;
        }
        let pos = entry.position;
        let my_agent_idx = entry.agent_idx();
        let my_id = agents[my_agent_idx].id;
        let mut push_x = 0.0f32;
        let mut push_z = 0.0f32;
        for (o_idx, other) in sep.entries.iter().enumerate() {
            if o_idx == e_idx {
                continue;
            }
            if (pos[1] - other.position[1]).abs() > 1.8 {
                continue;
            }
            let ddx = pos[0] - other.position[0];
            let ddz = pos[2] - other.position[2];
            let d2 = ddx * ddx + ddz * ddz;
            if d2 < MIN_SEP_SQ {
                let (nx, nz, weight) = if d2 > 1e-6 {
                    let d = d2.sqrt();
                    (ddx / d, ddz / d, (MIN_SEP_M - d) * INV_MIN_SEP_M)
                } else {
                    let other_id = agents[other.agent_idx()].id;
                    let sign = if my_id > other_id { 1.0 } else { -1.0 };
                    (sign, 0.0, 1.0)
                };
                push_x += nx * weight * 0.10;
                push_z += nz * weight * 0.10;
            }
        }
        let agent = &mut agents[my_agent_idx];
        let mag_sq = push_x * push_x + push_z * push_z;
        if mag_sq > 1e-8 {
            if mag_sq > MAX_PUSH_SQ {
                let s = MAX_PUSH_M / mag_sq.sqrt();
                push_x *= s;
                push_z *= s;
            }
            let cand_x = pos[0] + push_x;
            let cand_z = pos[2] + push_z;
            if !HAS_WORLD_GEO {
                agent.position[0] = cand_x;
                agent.position[2] = cand_z;
                agent.revision = revision;
            } else if let Some((next_pos, _)) = resolve_ai_step(
                pos,
                cand_x,
                cand_z,
                terrain,
                static_colliders,
                navmesh,
                closed_doors,
                open_doors,
            ) {
                agent.position = next_pos;
                agent.revision = revision;
            }
        }
        update_single_actual_speed_ema(agent, entry.pre_x, entry.pre_z, inv_dt);
    }
}

#[inline(always)]
fn update_single_actual_speed_ema(agent: &mut CreatureAgent, px: f32, pz: f32, inv_dt: f32) {
    let vx = agent.velocity[0];
    let vz = agent.velocity[2];
    let desired_h_sq = vx * vx + vz * vz;
    let smoothed = if desired_h_sq <= 0.01 {
        0.0
    } else {
        let dx = agent.position[0] - px;
        let dz = agent.position[2] - pz;
        let disp = (dx * dx + dz * dz).sqrt();
        let instant = disp * inv_dt;
        match agent.actual_speed_mps {
            Some(prev) if instant <= 0.05 && prev < 0.4 => 0.0,
            Some(prev) if instant >= prev => prev * 0.20 + instant * 0.80,
            Some(prev) => prev * 0.65 + instant * 0.35,
            None => instant,
        }
    };
    agent.actual_speed_mps = Some(smoothed);
}

#[cold]
#[inline(never)]
fn atan2_zero_fallback(y: f32, x: f32) -> f32 {
    y.atan2(x)
}

/// Inline cross-platform-deterministic degree-15 Estrin minimax `atan2(y, x)` (max error
/// `1.27e-7 rad` / `0.000007 deg`, ≈ 1 ULP of `f32`), avoiding libm `atan2f@PLT` calls and
/// caller-saved register spills inside the per-agent steering loop.
#[inline(always)]
fn fast_atan2(y: f32, x: f32) -> f32 {
    let ax = x.abs();
    let ay = y.abs();
    let max_v = ax.max(ay);
    if max_v == 0.0 {
        return atan2_zero_fallback(y, x);
    }
    let min_v = ax.min(ay);
    let z = min_v / max_v;
    let u = z * z;
    let u2 = u * u;
    let u4 = u2 * u2;
    let p01 = 0.999_999_4_f32 + u * -0.333_301_28_f32;
    let p23 = 0.199_499_1_f32 + u * -0.139_266_74_f32;
    let p45 = 0.096_912_9_f32 + u * -0.056_617_77_f32;
    let p67 = 0.022_373_626_f32 + u * -0.004_201_147_7_f32;
    let r = z * ((p01 + u2 * p23) + u4 * (p45 + u2 * p67));
    let r = if ay > ax {
        std::f32::consts::FRAC_PI_2 - r
    } else {
        r
    };
    let r = if x < 0.0 {
        std::f32::consts::PI - r
    } else {
        r
    };
    r.copysign(y)
}

#[cold]
#[inline(never)]
fn wrap_angle_diff_slow(mut d: f32) -> f32 {
    d %= TAU;
    if d > std::f32::consts::PI {
        d -= TAU;
    } else if d < -std::f32::consts::PI {
        d += TAU;
    }
    d
}

#[cold]
#[inline(never)]
fn wrap_angle_0_tau_slow(a: f32) -> f32 {
    a.rem_euclid(TAU)
}

#[inline(always)]
fn wrap_angle_diff(from: f32, to: f32) -> f32 {
    let mut d = to - from;
    if d >= -TAU * 2.0 && d <= TAU * 2.0 {
        if d > std::f32::consts::PI {
            d -= TAU;
            if d > std::f32::consts::PI {
                d -= TAU;
            }
        } else if d < -std::f32::consts::PI {
            d += TAU;
            if d < -std::f32::consts::PI {
                d += TAU;
            }
        }
        return d;
    }
    wrap_angle_diff_slow(d)
}

#[inline(always)]
fn wrap_angle_0_tau(a: f32) -> f32 {
    if a >= 0.0 && a < TAU {
        a
    } else if a >= TAU && a < TAU * 2.0 {
        a - TAU
    } else if a < 0.0 && a >= -TAU {
        let r = a + TAU;
        if r >= TAU { 0.0 } else { r }
    } else {
        wrap_angle_0_tau_slow(a)
    }
}

#[inline(always)]
fn steer_yaw(agent: &mut CreatureAgent, target_yaw: f32, max_rate_rad_s: f32, dt_secs: f32) {
    let diff = wrap_angle_diff(agent.yaw_radians, target_yaw);
    let max_step = max_rate_rad_s * dt_secs;
    let applied = diff.max(-max_step).min(max_step);
    agent.yaw_radians = wrap_angle_0_tau(agent.yaw_radians + applied);
    agent.last_turn_delta_deg = diff.to_degrees().max(-180.0).min(180.0);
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
            let dist = (dx * dx + dz * dz).sqrt();
            let sdx = next_x - old_pos[0];
            let sdz = next_z - old_pos[2];
            let step_cap = (sdx * sdx + sdz * sdz).sqrt().max(0.05);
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

#[cold]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn resolve_detour_step(
    agent: &mut CreatureAgent,
    dt_secs: f32,
    old_x: f32,
    old_z: f32,
    next_x: &mut f32,
    next_z: &mut f32,
    resolved_y: &mut Option<f32>,
    hit_wall: &mut bool,
    moved_sq: f32,
    min_step: f32,
    following_nav_path: bool,
    terrain: Option<&TerrainHeightfield>,
    obstacles: &ObstacleGrid,
    static_colliders: Option<&StaticBuildingColliderIndex>,
    navmesh: Option<&DetourNavMesh>,
    closed_doors: &[[f32; 3]],
    open_doors: &[[f32; 3]],
    base_yaw_override: Option<f32>,
) {
    let speed =
        (agent.velocity[0] * agent.velocity[0] + agent.velocity[2] * agent.velocity[2]).sqrt();
    let base_yaw = base_yaw_override.unwrap_or_else(|| agent.velocity[0].atan2(agent.velocity[2]));
    let mut best_sq = moved_sq;
    let mut best_pos = (*next_x, *next_z);
    let mut best_y = *resolved_y;
    let mut best_yaw = agent.yaw_radians;
    let mut best_clear = !*hit_wall && moved_sq >= min_step * min_step;
    let mut win_sign = 0i8;
    let mut steered = false;
    let allow_reverse = agent.brain == AiBrainState::Wander;
    let candidates: [(i8, f32); 7] = if agent.detour_timer_secs > 0.0 && agent.detour_sign != 0 {
        let s = f32::from(agent.detour_sign);
        let ang35 = s * 0.610_865_24;
        let ang60 = s * std::f32::consts::FRAC_PI_3;
        let ang90 = s * std::f32::consts::FRAC_PI_2;
        let ang135 = if allow_reverse { s * 2.356_194_5 } else { ang90 };
        let ang180 = if allow_reverse {
            std::f32::consts::PI
        } else {
            -ang90
        };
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
        let cand_yaw = wrap_angle_0_tau(base_yaw + delta_yaw);
        let (cs, cc) = cand_yaw.sin_cos();
        let cand_raw_x = old_x + cs * speed * dt_secs;
        let cand_raw_z = old_z + cc * speed * dt_secs;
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
        *next_x = best_pos.0;
        *next_z = best_pos.1;
        *resolved_y = best_y;
        *hit_wall = !best_clear;
        steer_yaw(agent, best_yaw, 5.5, dt_secs);
        let (bs, bc) = agent.facing_xz();
        let out_speed = if agent.kind == CreatureKind::Infected {
            let err = wrap_angle_diff(agent.yaw_radians, best_yaw).abs();
            if err > 0.785 {
                let s = (1.0 - (err - 0.785) / (1.832_595_7 - 0.785)).clamp(0.0, 1.0);
                speed * s
            } else {
                speed
            }
        } else {
            speed
        };
        agent.velocity = [bs * out_speed, 0.0, bc * out_speed];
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

#[allow(clippy::too_many_arguments)]
fn step_single_agent<const HAS_WORLD_GEO: bool>(
    agent: &mut CreatureAgent,
    dt_secs: f32,
    players: &[AiPlayerTarget],
    player_index: &PlayerSpatialIndex,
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

    if agent.bleed_timer_secs > 0.0 && agent.bleed_dps > 0.0 {
        let bleed_dt = dt_secs.min(agent.bleed_timer_secs);
        agent.bleed_timer_secs = (agent.bleed_timer_secs - dt_secs).max(0.0);
        agent.health = (agent.health - agent.bleed_dps * bleed_dt).max(0.0);
        if agent.bleed_timer_secs == 0.0 {
            agent.bleed_dps = 0.0;
        }
        if agent.health == 0.0 {
            agent.alive = false;
            agent.brain = AiBrainState::Dead;
            agent.velocity = [0.0, 0.0, 0.0];
            agent.actual_speed_mps = Some(0.0);
            agent.pending_attack_windup_secs = 0.0;
            agent.pending_attack_target_id = None;
            agent.pending_attack_damage = 0.0;
            agent.bleed_timer_secs = 0.0;
            agent.bleed_dps = 0.0;
            agent.revision = tick_rev;
            events_out.push(CreatureAiEvent::Died {
                creature_id: agent.id,
                kind: agent.kind,
            });
            return;
        }
    }

    let prev_attack_cooldown = agent.attack_cooldown_remaining_secs;
    if prev_attack_cooldown > 0.0 {
        agent.attack_cooldown_remaining_secs = (prev_attack_cooldown - dt_secs).max(0.0);
    }
    let post_cooldown_dt = (dt_secs - prev_attack_cooldown).max(0.0);
    if agent.stagger_timer_secs > 0.0 {
        agent.stagger_timer_secs = (agent.stagger_timer_secs - dt_secs).max(0.0);
    }
    if agent.detour_timer_secs > 0.0 {
        agent.detour_timer_secs = (agent.detour_timer_secs - dt_secs).max(0.0);
    }
    if agent.path_replan_timer_secs > 0.0 {
        agent.path_replan_timer_secs = (agent.path_replan_timer_secs - dt_secs).max(0.0);
    }
    if agent.turn_cmd_cooldown_secs > 0.0 {
        agent.turn_cmd_cooldown_secs = (agent.turn_cmd_cooldown_secs - dt_secs).max(0.0);
    }
    if agent.vault_cooldown > 0.0 {
        agent.vault_cooldown = (agent.vault_cooldown - dt_secs).max(0.);
    }
    let prev_brain = agent.brain;
    if let Some(vault) = agent.vault.take() {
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

    let target_core_height = |target_h: f32| -> Option<f32> {
        if target_h <= 0.4 {
            Some(0.25)
        } else if target_h <= 0.85 {
            Some(0.5)
        } else {
            None
        }
    };
    let mesh_visible = |a: [f32; 3], b: [f32; 3], target_h: f32, dy_abs: f32| {
        if !HAS_WORLD_GEO {
            return true;
        }
        let core_h = target_core_height(target_h);
        !static_colliders.is_some_and(|sc| {
            sc.mesh_occludes([a[0], a[1] + 1.2, a[2]], [b[0], b[1] + target_h, b[2]])
                || core_h.is_some_and(|ch| {
                    sc.mesh_occludes([a[0], a[1] + 1.2, a[2]], [b[0], b[1] + ch, b[2]])
                })
                || (dy_abs > 0.5
                    && sc.mesh_occludes([a[0], a[1] + 0.5, a[2]], [b[0], b[1] + 0.5, b[2]]))
        })
    };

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
            if let Some(target_pos) = player_index.find_player_position(pending_pid, players) {
                let reach = agent.kind.attack_range() + 0.20;
                let dx = target_pos[0] - agent.position[0];
                let dz = target_pos[2] - agent.position[2];
                let dist_sq = dx * dx + dz * dz;
                let dy_abs = (target_pos[1] - agent.position[1]).abs();
                if dist_sq <= reach * reach && dy_abs <= 1.8 {
                    let dist = dist_sq.sqrt();
                    let (fx, fz) = agent.facing_xz();
                    let in_front = (dx * fx + dz * fz) >= dist * 65.0_f32.to_radians().cos();
                    let target_h = perception.target_los_height(pending_pid);
                    let melee_los_clear = in_front
                        && (!HAS_WORLD_GEO
                            || (!static_colliders.is_some_and(|sc| {
                                sc.features
                                    .barrier_crossed(agent.position, target_pos)
                                    .is_some()
                            }) && mesh_visible(agent.position, target_pos, target_h, dy_abs)
                                && match navmesh {
                                    Some(nm) => nm.is_walkable_segment_clear(
                                        agent.position,
                                        target_pos,
                                        closed_doors,
                                        open_doors,
                                    ),
                                    None => !static_colliders.is_some_and(|sc| {
                                        sc.segment_intersects_static(
                                            [
                                                agent.position[0],
                                                agent.position[1] + 1.2,
                                                agent.position[2],
                                            ],
                                            [
                                                target_pos[0],
                                                target_pos[1] + target_h,
                                                target_pos[2],
                                            ],
                                        ) || target_core_height(target_h).is_some_and(|ch| {
                                            sc.segment_intersects_static(
                                                [
                                                    agent.position[0],
                                                    agent.position[1] + 1.2,
                                                    agent.position[2],
                                                ],
                                                [
                                                    target_pos[0],
                                                    target_pos[1] + ch,
                                                    target_pos[2],
                                                ],
                                            )
                                        })
                                    }),
                                }));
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
    }

    let mut following_nav_path = false;
    let mut detour_base_yaw: Option<f32> = None;
    if let Some(Goal {
        player,
        position: target_pos,
        distance_sq: dist_sq,
    }) = agent.sense_indexed_ex::<HAS_WORLD_GEO>(
        player_index,
        perception,
        dt_secs,
        static_colliders,
        navmesh,
        closed_doors,
        open_doors,
    ) {
        if agent.kind.is_prey() {
            agent.brain = AiBrainState::Flee;
            let dx = agent.position[0] - target_pos[0];
            let dz = agent.position[2] - target_pos[2];
            let len = (dx * dx + dz * dz).sqrt().max(1e-4);
            let speed = agent.kind.chase_speed();
            agent.velocity = [(dx / len) * speed, 0.0, (dz / len) * speed];
            steer_yaw(agent, fast_atan2(dx, dz), 6.0, dt_secs);
        } else {
            let atk_range = agent.kind.attack_range();
            let atk_range_sq = atk_range * atk_range;
            let dx = target_pos[0] - agent.position[0];
            let dz = target_pos[2] - agent.position[2];
            let dy_abs = (target_pos[1] - agent.position[1]).abs();
            let barrier = HAS_WORLD_GEO
                && dist_sq <= atk_range_sq
                && static_colliders.is_some_and(|sc| {
                    sc.features
                        .barrier_crossed(agent.position, target_pos)
                        .is_some()
                });
            let in_melee_range =
                player.is_some() && !barrier && dist_sq <= atk_range_sq && dy_abs <= 1.8;
            let target_h = player.map_or(1.2, |pid| perception.target_los_height(pid));
            let melee_los_clear = in_melee_range
                && (!HAS_WORLD_GEO
                    || (mesh_visible(agent.position, target_pos, target_h, dy_abs)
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
                                    [target_pos[0], target_pos[1] + target_h, target_pos[2]],
                                ) || target_core_height(target_h).is_some_and(|ch| {
                                    sc.segment_intersects_static(
                                        [
                                            agent.position[0],
                                            agent.position[1] + 1.2,
                                            agent.position[2],
                                        ],
                                        [target_pos[0], target_pos[1] + ch, target_pos[2]],
                                    )
                                })
                            }),
                        }));
            let finishing_swing = agent.pending_attack_target_id.is_some();
            let recovering_swing = agent.kind == CreatureKind::Infected
                && prev_brain == AiBrainState::Attack
                && agent.attack_cooldown_remaining_secs > 0.65
                && dy_abs <= 1.8
                && dist_sq <= (atk_range + 0.75) * (atk_range + 0.75);
            if finishing_swing || recovering_swing || (in_melee_range && melee_los_clear) {
                let target_yaw = fast_atan2(dx, dz);
                agent.brain = AiBrainState::Attack;
                if prev_brain != AiBrainState::Attack && agent.kind != CreatureKind::Infected {
                    // Brief approach windup prevents instant frame-0 hit upon arrival for non-infected hostiles.
                    agent.attack_cooldown_remaining_secs =
                        agent.attack_cooldown_remaining_secs.max(0.45);
                }
                agent.velocity = [0.0, 0.0, 0.0];
                steer_yaw(agent, target_yaw, 8.0, dt_secs);
                if !completed_swing_this_tick
                    && agent.attack_cooldown_remaining_secs <= 0.0
                    && agent.pending_attack_target_id.is_none()
                    && melee_los_clear
                    && let Some(pid) = player
                {
                    let dist = dist_sq.sqrt();
                    let (fx, fz) = agent.facing_xz();
                    let facing_target = (dx * fx + dz * fz) >= dist * 55.0_f32.to_radians().cos();
                    if facing_target {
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
                            agent.attack_cooldown_remaining_secs =
                                agent.kind.attack_cooldown_secs();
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
                }
            } else {
                agent.brain = if player.is_some() {
                    AiBrainState::Chase
                } else {
                    AiBrainState::Alert
                };
                if HAS_WORLD_GEO
                    && let Some(sc) = static_colliders
                    && let Some(vault) =
                        agent.try_vault(target_pos, terrain, sc, navmesh, closed_doors, open_doors)
                {
                    agent.advance_vault(vault, dt_secs, tick_rev);
                    return;
                }
                let direct_dist = dist_sq.sqrt().max(1e-4);
                let mut steer_target = target_pos;
                if HAS_WORLD_GEO
                    && let Some(nm) = navmesh
                {
                    let gdx = target_pos[0] - agent.path_goal[0];
                    let gdz = target_pos[2] - agent.path_goal[2];
                    let goal_shifted = gdx * gdx + gdz * gdz > 4.0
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
                        let wdx = wp[0] - agent.position[0];
                        let wdz = wp[2] - agent.position[2];
                        if wdx * wdx + wdz * wdz < 0.75 * 0.75 {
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

                let (sdx, sdz, sdist) = if HAS_WORLD_GEO && following_nav_path {
                    let sdx = steer_target[0] - agent.position[0];
                    let sdz = steer_target[2] - agent.position[2];
                    (sdx, sdz, (sdx * sdx + sdz * sdz).sqrt().max(1e-4))
                } else {
                    (dx, dz, direct_dist)
                };
                let final_nav_wp = HAS_WORLD_GEO
                    && following_nav_path
                    && agent.path_cursor + 1 >= agent.path_waypoints.len();
                let goal_off_nav_sq = (target_pos[0] - steer_target[0]).powi(2)
                    + (target_pos[2] - steer_target[2]).powi(2);
                let target_elevated_or_off_nav = !agent.path_reached_goal
                    || (target_pos[1] - agent.position[1]).abs() > 1.35
                    || goal_off_nav_sq > 0.75 * 0.75;
                let halted_at_unreachable_edge =
                    final_nav_wp && target_elevated_or_off_nav && sdist < 0.85;
                if halted_at_unreachable_edge {
                    steer_yaw(agent, fast_atan2(dx, dz), 3.6, dt_secs);
                    agent.velocity = [0.0, 0.0, 0.0];
                } else {
                    let mut target_speed = if player.is_none() {
                        agent.kind.jog_speed().min(direct_dist / dt_secs)
                    } else if direct_dist <= 10.0 {
                        agent.kind.chase_speed()
                    } else {
                        agent.kind.jog_speed()
                    };
                    if agent.kind == CreatureKind::Infected && player.is_some() {
                        if direct_dist < 3.2 {
                            let t = ((direct_dist - atk_range) / (3.2 - atk_range)).clamp(0.0, 1.0);
                            target_speed = 2.2 + t * (target_speed - 2.2);
                        }
                        if final_nav_wp && target_elevated_or_off_nav {
                            target_speed = target_speed.min(sdist / dt_secs.max(0.01));
                        }
                    }
                    let cur_speed_sq = agent.velocity[0] * agent.velocity[0]
                        + agent.velocity[2] * agent.velocity[2];
                    let max_delta = 12.0 * dt_secs;
                    let lo = (target_speed - max_delta).max(0.0);
                    let hi = target_speed + max_delta;
                    let speed = if cur_speed_sq >= lo * lo && cur_speed_sq <= hi * hi {
                        target_speed
                    } else {
                        let cur_speed = if cur_speed_sq == 0.0 {
                            0.0
                        } else {
                            cur_speed_sq.sqrt()
                        };
                        if target_speed > cur_speed {
                            (cur_speed + max_delta).min(target_speed)
                        } else {
                            (cur_speed - max_delta).max(target_speed)
                        }
                    };
                    let move_yaw = fast_atan2(sdx, sdz);
                    detour_base_yaw = Some(move_yaw);
                    if agent.kind == CreatureKind::Infected {
                        steer_yaw(agent, move_yaw, 5.0, dt_secs);
                        let angle_err = wrap_angle_diff(agent.yaw_radians, move_yaw).abs();
                        let min_align = if agent.brain == AiBrainState::Chase {
                            0.30
                        } else {
                            0.0
                        };
                        let align = if angle_err <= 0.436_332_3 {
                            1.0
                        } else if angle_err >= 1.308_996_9 {
                            min_align
                        } else {
                            1.0 - (1.0 - min_align) * (angle_err - 0.436_332_3)
                                / (1.308_996_9 - 0.436_332_3)
                        };
                        let fwd_speed = speed * align;
                        let (fx, fz) = agent.facing_xz();
                        agent.velocity = [fx * fwd_speed, 0.0, fz * fwd_speed];
                    } else {
                        steer_yaw(agent, move_yaw, 5.5, dt_secs);
                        let inv_sdist = speed / sdist;
                        agent.velocity = [sdx * inv_sdist, 0.0, sdz * inv_sdist];
                    }
                }
            }
        }
    } else {
        if agent.brain == AiBrainState::Alert {
            agent.velocity = [0.; 3];
            agent.last_turn_delta_deg = 0.;
        }
        agent.target_player_id = None;
        if agent.pending_attack_target_id.is_some() {
            agent.pending_attack_windup_secs = 0.0;
            agent.pending_attack_target_id = None;
            agent.pending_attack_damage = 0.0;
        }
        if HAS_WORLD_GEO && !agent.path_waypoints.is_empty() {
            agent.path_waypoints.clear();
            agent.path_cursor = 0;
        }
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
                    fast_atan2(hx, hz)
                } else {
                    agent.next_unit_f32() * TAU
                };
                agent.yaw_radians = yaw;
                agent.last_turn_delta_deg = 0.0;
                let speed = agent.kind.walk_speed();
                let (s, c) = agent.facing_xz();
                agent.velocity = [s * speed, 0.0, c * speed];
            } else {
                agent.brain = AiBrainState::Idle;
                agent.state_timer_secs = 1.5 + agent.next_unit_f32() * 2.5;
                agent.velocity = [0.0, 0.0, 0.0];
                agent.last_turn_delta_deg = 0.0;
            }
        }
    }

    if agent.crawling {
        let speed_sq =
            agent.velocity[0] * agent.velocity[0] + agent.velocity[2] * agent.velocity[2];
        if speed_sq > 0.64 {
            let scale = 0.8 / speed_sq.sqrt();
            agent.velocity[0] *= scale;
            agent.velocity[2] *= scale;
        }
    }
    if agent.velocity[0] != 0.0 || agent.velocity[2] != 0.0 {
        let old_x = agent.position[0];
        let old_z = agent.position[2];
        let raw_next_x = old_x + agent.velocity[0] * dt_secs;
        let raw_next_z = old_z + agent.velocity[2] * dt_secs;
        if !HAS_WORLD_GEO {
            let moved_sq = (raw_next_x - old_x) * (raw_next_x - old_x)
                + (raw_next_z - old_z) * (raw_next_z - old_z);
            let min_step = 0.12 * dt_secs.max(0.001);
            if moved_sq >= min_step * min_step {
                agent.stuck_timer_secs = 0.0;
                agent.position[0] = raw_next_x;
                agent.position[2] = raw_next_z;
                agent.revision = tick_rev;
            } else {
                let mut next_x = raw_next_x;
                let mut next_z = raw_next_z;
                let mut resolved_y = Some(agent.position[1]);
                let mut hit_wall = false;
                resolve_detour_step(
                    agent,
                    dt_secs,
                    old_x,
                    old_z,
                    &mut next_x,
                    &mut next_z,
                    &mut resolved_y,
                    &mut hit_wall,
                    moved_sq,
                    min_step,
                    false,
                    None,
                    obstacles,
                    None,
                    None,
                    &[],
                    &[],
                    detour_base_yaw,
                );
                if agent.velocity[0] != 0.0 || agent.velocity[2] != 0.0 {
                    let actual_dx = next_x - old_x;
                    let actual_dz = next_z - old_z;
                    let min_actual = 0.05 * dt_secs;
                    if actual_dx * actual_dx + actual_dz * actual_dz < min_actual * min_actual {
                        agent.stuck_timer_secs += dt_secs;
                        agent.velocity = [0.0, 0.0, 0.0];
                    } else {
                        agent.stuck_timer_secs = 0.0;
                        agent.position[0] = next_x;
                        agent.position[2] = next_z;
                        agent.revision = tick_rev;
                    }
                }
            }
        } else {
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
            let moved_sq =
                (next_x - old_x) * (next_x - old_x) + (next_z - old_z) * (next_z - old_z);
            let min_step = 0.12 * dt_secs.max(0.001);
            if moved_sq < min_step * min_step || (hit_wall && agent.brain == AiBrainState::Wander) {
                resolve_detour_step(
                    agent,
                    dt_secs,
                    old_x,
                    old_z,
                    &mut next_x,
                    &mut next_z,
                    &mut resolved_y,
                    &mut hit_wall,
                    moved_sq,
                    min_step,
                    following_nav_path,
                    terrain,
                    obstacles,
                    static_colliders,
                    navmesh,
                    closed_doors,
                    open_doors,
                    detour_base_yaw,
                );
            }
            let _ = hit_wall;
            if agent.velocity[0] != 0.0 || agent.velocity[2] != 0.0 {
                let actual_dx = next_x - old_x;
                let actual_dz = next_z - old_z;
                let min_actual = 0.05 * dt_secs;
                if actual_dx * actual_dx + actual_dz * actual_dz < min_actual * min_actual {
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
        world.agents[0].alert_level = 100.0;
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
            assert!((0.3..=1.0).contains(&wander.anim_speed()));
        }

        // Distant player (20m away) -> jog (~3.15 m/s -> anim Speed ~2.04 matching movementSpeedMapping) after smooth accel ramp
        let wpos = wander.position;
        world.agents[0].alert_level = 100.0;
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
        assert!((1.9..=2.1).contains(&jog.anim_speed()));

        // Close player -> sprint (4.4 m/s -> anim Speed 2.25 matching movementSpeedMapping) after accel ramp
        for _ in 0..14 {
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
        assert!((sprint.anim_speed() - 2.25).abs() < 0.05);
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
        world.agents[0].alert_level = 100.0;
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
        world.agents[0].alert_level = 100.0;
        let target = [AiPlayerTarget {
            player_id: 1,
            position: [18.0, 5.0, 17.0],
            noise_radius: 25.0,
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
        world.agents[0].alert_level = 100.0;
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
        for agent in &mut world.agents {
            agent.alert_level = 100.0;
        }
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
        world.agents[0].alert_level = 100.0;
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
        for _ in 0..80 {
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
        let a0 = world.agents.iter_mut().find(|a| a.id == id).unwrap();
        a0.yaw_radians = 0.0;
        a0.alert_level = 100.0;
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
        world.agents[0].alert_level = 100.0;
        let target = [AiPlayerTarget {
            player_id: 1,
            position: [108.0, 0.0, 100.0],
            noise_radius: 10.0,
        }];
        for _ in 0..10 {
            world.step_ai(0.05, &target, None, None);
        }
        let pre_speed = world.agent(id).unwrap().anim_speed();
        assert!(
            (2.0..=2.3).contains(&pre_speed),
            "unexpected pre-nudge anim_speed={pre_speed}"
        );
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
            world.agent(id).unwrap().anim_speed() >= 1.8,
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
        let a0 = world.agents.iter_mut().find(|a| a.id == id).unwrap();
        a0.yaw_radians = 0.0;
        a0.alert_level = 100.0;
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
        let a2 = world2.agents.iter_mut().find(|a| a.id == id2).unwrap();
        a2.yaw_radians = 0.0;
        a2.alert_level = 100.0;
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
        let a0 = world.agents.iter_mut().find(|a| a.id == id).unwrap();
        a0.yaw_radians = std::f32::consts::PI; // facing -Z, directly away from player
        a0.alert_level = 100.0;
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

    #[test]
    fn converged_200_infected_separation_matches_ok2_oracle_bit_exact() {
        const MIN_SEP_M: f32 = 0.70;
        const INV_MIN_SEP_M: f32 = 1.0 / MIN_SEP_M;
        const MIN_SEP_SQ: f32 = MIN_SEP_M * MIN_SEP_M;
        const MAX_PUSH_M: f32 = 0.15;
        const MAX_PUSH_SQ: f32 = MAX_PUSH_M * MAX_PUSH_M;

        let mut world = CreatureAiWorld::with_seed(256, 0xFACE_B00C_1337_0001);
        for i in 0..200usize {
            // Pack 200 infected tightly (first 25 inside a 0.3m blob to exercise stack + overflow sort,
            // remaining spread across a 4m × 4m horde around [500, 0, 500]).
            let pos = if i < 25 {
                let ang = (i as f32) * 0.25;
                let r = if i % 5 == 0 { 0.0 } else { 0.12 + (i as f32) * 0.005 };
                [500.0 + ang.cos() * r, 0.0, 500.0 + ang.sin() * r]
            } else {
                let gx = ((i % 15) as f32) * 0.28;
                let gz = ((i / 15) as f32) * 0.28;
                [498.0 + gx, if i % 19 == 0 { 3.0 } else { 0.0 }, 498.0 + gz]
            };
            world
                .spawn_agent(CreatureKind::Infected, "ZmbM_CitizenASkinny", pos, 10.0, None)
                .unwrap();
        }
        // Put all 200 into Chase/Attack (with a few staggered and one wolf to test filtering).
        world
            .spawn_agent(CreatureKind::Wolf, "Animal_CanisLupus", [500.0, 0.0, 500.0], 10.0, None)
            .unwrap();
        for (i, a) in world.agents.iter_mut().enumerate() {
            if a.kind == CreatureKind::Infected {
                a.brain = if i % 3 == 0 {
                    AiBrainState::Attack
                } else {
                    AiBrainState::Chase
                };
                if i % 23 == 0 {
                    a.stagger_timer_secs = 0.5;
                }
                a.velocity = [2.0, 0.0, 0.0];
            }
        }

        // Run 5 separation ticks comparing the 1.0m spatial hash grid directly against the O(K^2) oracle.
        for tick in 0..5 {
            world.revision += 1;
            let rev = world.revision;
            let inv_dt = 20.0;

            // Snapshot exact pre-separation state for the O(K^2) oracle.
            let mut oracle_agents = world.agents.clone();
            let active_infected: Vec<(u64, [f32; 3])> = oracle_agents
                .iter()
                .filter(|a| {
                    a.alive
                        && a.kind == CreatureKind::Infected
                        && matches!(a.brain, AiBrainState::Chase | AiBrainState::Attack)
                })
                .map(|a| (a.id, a.position))
                .collect();
            for agent in &mut oracle_agents {
                let pre_x = agent.position[0];
                let pre_z = agent.position[2];
                if agent.alive
                    && agent.kind == CreatureKind::Infected
                    && !agent.is_vaulting()
                    && agent.stagger_timer_secs <= 0.0
                    && matches!(agent.brain, AiBrainState::Chase | AiBrainState::Attack)
                {
                    let mut push_x = 0.0f32;
                    let mut push_z = 0.0f32;
                    for &(other_id, other_pos) in &active_infected {
                        if other_id == agent.id {
                            continue;
                        }
                        let dy = (agent.position[1] - other_pos[1]).abs();
                        if dy > 1.8 {
                            continue;
                        }
                        let dx = agent.position[0] - other_pos[0];
                        let dz = agent.position[2] - other_pos[2];
                        let d2 = dx * dx + dz * dz;
                        if d2 < MIN_SEP_SQ {
                            let (nx, nz, weight) = if d2 > 1e-6 {
                                let d = d2.sqrt();
                                (dx / d, dz / d, (MIN_SEP_M - d) * INV_MIN_SEP_M)
                            } else {
                                let sign = if agent.id > other_id { 1.0 } else { -1.0 };
                                (sign, 0.0, 1.0)
                            };
                            push_x += nx * weight * 0.10;
                            push_z += nz * weight * 0.10;
                        }
                    }
                    let mag_sq = push_x * push_x + push_z * push_z;
                    if mag_sq > 1e-8 {
                        if mag_sq > MAX_PUSH_SQ {
                            let s = MAX_PUSH_M / mag_sq.sqrt();
                            push_x *= s;
                            push_z *= s;
                        }
                        agent.position[0] += push_x;
                        agent.position[2] += push_z;
                        agent.revision = rev;
                    }
                }
                update_single_actual_speed_ema(agent, pre_x, pre_z, inv_dt);
            }

            // Populate sep_scratch identically to step_ai_into and execute O(K) grid separation.
            world.sep_scratch.begin_tick();
            for (idx, agent) in world.agents.iter_mut().enumerate() {
                let pre_x = agent.position[0];
                let pre_z = agent.position[2];
                if agent.alive
                    && agent.kind == CreatureKind::Infected
                    && matches!(agent.brain, AiBrainState::Chase | AiBrainState::Attack)
                {
                    let can_push = !agent.is_vaulting() && agent.stagger_timer_secs <= 0.0;
                    world.sep_scratch.push_entry(
                        idx,
                        agent.id,
                        agent.position,
                        pre_x,
                        pre_z,
                        can_push,
                    );
                    if !can_push {
                        update_single_actual_speed_ema(agent, pre_x, pre_z, inv_dt);
                    }
                } else {
                    update_single_actual_speed_ema(agent, pre_x, pre_z, inv_dt);
                }
            }
            world.finish_infected_separation_and_ema::<false>(None, inv_dt);

            for (idx, (got, want)) in world.agents.iter().zip(oracle_agents.iter()).enumerate() {
                assert_eq!(
                    [got.position[0].to_bits(), got.position[1].to_bits(), got.position[2].to_bits()],
                    [want.position[0].to_bits(), want.position[1].to_bits(), want.position[2].to_bits()],
                    "bit-exact separation mismatch on tick {tick} agent #{idx}"
                );
                assert_eq!(
                    got.actual_speed_mps.map(f32::to_bits),
                    want.actual_speed_mps.map(f32::to_bits),
                    "EMA mismatch on tick {tick} agent #{idx}"
                );
                assert_eq!(got.revision, want.revision);
            }
        }
    }

    #[test]
    fn perception_120_player_spatial_grid_matches_exhaustive_oracle_including_ties_and_fresh_hit() {
        let mut world = CreatureAiWorld::with_seed(128, 0x9988_7766_5544_3322);
        let kinds = [CreatureKind::Infected, CreatureKind::Wolf, CreatureKind::Deer];
        for i in 0..90usize {
            let ang = (i as f32) * 0.31;
            let r = ((i % 15) as f32) * 14.0;
            let pos = [6500.0 + ang.cos() * r, 10.0, 2400.0 + ang.sin() * r];
            world
                .spawn_agent(kinds[i % kinds.len()], "TestCreature", pos, 20.0, None)
                .unwrap();
        }
        // Explicitly place agent 0 at origin [6500, 10, 2400] facing +Z for exact distance tie testing.
        world.agents[0].position = [6500.0, 10.0, 2400.0];
        world.agents[0].yaw_radians = 0.0;
        // Agent 1 has a fresh_hit on distant player_id=120 (450m away, far outside normal grid radius!).
        world.agents[1].position = [6500.0, 10.0, 2400.0];
        world.agents[1].target_player_id = Some(120);
        world.agents[1].last_known = None;
        world.agents[1].aggro_memory_secs = 12.0;

        // Build 120 players including exact equidistant ties at [6500, 10, 2405] & [6500, 10, 2395],
        // varied noise levels, crouched visibility, and a 450m distant fresh_hit target.
        let mut players = Vec::with_capacity(120);
        players.push(AiPlayerTarget {
            player_id: 1,
            position: [6500.0, 10.0, 2405.0],
            noise_radius: 10.0,
        });
        players.push(AiPlayerTarget {
            player_id: 2,
            position: [6500.0, 10.0, 2395.0], // exact same d2 = 25.0 as player_id=1!
            noise_radius: 10.0,
        });
        for i in 2..119usize {
            let ang = (i as f32) * 0.25;
            let r = 10.0 + ((i % 12) as f32) * 18.0;
            players.push(AiPlayerTarget {
                player_id: (i as u64) + 1,
                position: [
                    6500.0 + ang.cos() * r,
                    10.0 + ((i % 5) as f32) * 0.5,
                    2400.0 + ang.sin() * r,
                ],
                noise_radius: match i % 4 {
                    0 => 0.0,
                    1 => 6.0,
                    2 => 15.0,
                    _ => 32.0,
                },
            });
        }
        players.push(AiPlayerTarget {
            player_id: 120,
            position: [6950.0, 10.0, 2400.0], // 450m away
            noise_radius: 0.0,
        });

        world.set_player_visibility(
            (1..=120u64).map(|pid| (pid, match pid % 3 { 0 => 0.3, 1 => 0.65, _ => 1.0 })),
        );
        world.add_smoke([6500.0, 10.0, 2402.5]);

        for a in &mut world.agents {
            if a.kind == CreatureKind::Infected {
                a.alert_level = 85.0;
            }
        }
        // Reference exhaustive linear sense oracle matching vanilla Infected alertness & wildlife perception.
        let oracle_sense = |agent: &mut CreatureAgent,
                            players: &[AiPlayerTarget],
                            vis: &[(u64, f32)],
                            smoke: &[([f32; 3], f32)],
                            dt: f32|
         -> Option<(Option<u64>, [f32; 3], f32)> {
            let infected = agent.kind == CreatureKind::Infected;
            let (fx, fz) = agent.yaw_radians.sin_cos();
            let obscured = |a: [f32; 3], b: [f32; 3]| -> bool {
                smoke.iter().any(|(center, _)| {
                    let d = [b[0] - a[0], b[1] - a[1], b[2] - a[2]];
                    let dot = (0..3).map(|i| (center[i] - a[i]) * d[i]).sum::<f32>();
                    let t = (dot / d.iter().map(|v| v * v).sum::<f32>().max(0.001)).clamp(0., 1.);
                    (0..3)
                        .map(|i| (a[i] + d[i] * t - center[i]).powi(2))
                        .sum::<f32>()
                        <= 16.0
                })
            };
            if infected {
                let is_fresh_hit = agent.aggro_memory_secs > 0. && agent.last_known.is_none();
                let mut best: Option<(u64, [f32; 3], f32, f32, bool, usize)> = None;
                for (orig_idx, p) in players.iter().enumerate() {
                    let [x, y, z] = agent.position;
                    let [px, py, pz] = p.position;
                    let (dx, dz) = (px - x, pz - z);
                    let d2 = dx * dx + dz * dz;
                    let noise = p.noise_radius.max(0.);
                    if is_fresh_hit {
                        if agent.target_player_id == Some(p.player_id) {
                            best = Some((p.player_id, p.position, d2, 1000.0, true, orig_idx));
                            break;
                        }
                        continue;
                    }
                    let visibility = vis.iter().find(|(id, _)| *id == p.player_id).map(|(_, v)| *v).unwrap_or(1.);
                    let vis_max_r = (40.0 * visibility).max(2.5);
                    let max_r = vis_max_r.max(noise);
                    if !d2.is_finite() || !py.is_finite() || d2 > max_r * max_r {
                        continue;
                    }
                    let dy = py - y;
                    let d3_sq = d2 + dy * dy;
                    let mut noise_gain = 0.0f32;
                    let mut instant = false;
                    if noise > 0.0 && d3_sq <= noise * noise {
                        if noise >= 30.0 {
                            instant = true;
                            noise_gain = 1000.0;
                        } else {
                            noise_gain = (1.0 - d3_sq.sqrt() / noise).clamp(0.0, 1.0) * noise * 4.5;
                        }
                    }
                    let mut vis_gain = 0.0f32;
                    if d2 <= vis_max_r * vis_max_r {
                        let dist = d2.sqrt();
                        if dy.abs() <= 3.0 + dist * 0.6 {
                            let contact = dist <= 2.5;
                            let mut raw_vis = 0.0f32;
                            if contact {
                                raw_vis = 2.0 * (1.0 - dist / 5.0).max(0.5);
                            } else {
                                let forward = (dx * fx + dz * fz) / dist.max(0.001);
                                if forward >= 0.85 {
                                    let close_r = (10.0 * visibility).max(2.5);
                                    let vs = visibility.max(0.35);
                                    raw_vis = if dist <= close_r {
                                        1.5 * vs
                                    } else {
                                        (0.15 + 0.85 * ((vis_max_r - dist) / (vis_max_r - close_r).max(1.0)).clamp(0.0, 1.0)) * vs
                                    };
                                } else if forward >= 0.40 {
                                    let periph_r = (20.0 * visibility).max(2.5);
                                    if dist <= periph_r {
                                        raw_vis = 0.55 * (0.15 + 0.85 * ((periph_r - dist) / periph_r).clamp(0.0, 1.0)) * visibility.max(0.35);
                                    }
                                }
                            }
                            if raw_vis > 0.0 && (contact || !obscured(agent.position, p.position)) {
                                let mm = if noise >= 12.0 { 1.4 } else { 1.0 };
                                vis_gain = raw_vis * 20.0 * mm;
                            }
                        }
                    }
                    let gain = noise_gain + vis_gain;
                    if gain <= 0.0 && !instant {
                        continue;
                    }
                    let better = match best {
                        None => true,
                        Some((_, _, bd2, bgain, binst, bidx)) => {
                            (instant && !binst)
                                || (instant == binst
                                    && (gain > bgain + 1e-4
                                        || ((gain - bgain).abs() <= 1e-4
                                            && (d2 < bd2 - 1e-4
                                                || ((d2 - bd2).abs() <= 1e-4 && orig_idx < bidx)))))
                        }
                    };
                    if better {
                        best = Some((p.player_id, p.position, d2, gain, instant, orig_idx));
                    }
                }
                if let Some((pid, pos, d2, gain, instant, _)) = best {
                    agent.alert_level = if instant { 100.0 } else { (agent.alert_level + gain * dt).min(100.0) };
                    agent.alert_decay_delay_secs = 1.0;
                    agent.target_player_id = Some(pid);
                    agent.last_known = Some(pos);
                    if agent.alert_level >= 80.0 {
                        agent.aggro_memory_secs = 10.0;
                        return Some((Some(pid), pos, d2));
                    }
                    if agent.alert_level >= 20.0 {
                        agent.aggro_memory_secs = agent.aggro_memory_secs.max(4.0);
                        return Some((None, pos, d2));
                    }
                    return None;
                }
                if agent.alert_decay_delay_secs > 0.0 {
                    agent.alert_decay_delay_secs = (agent.alert_decay_delay_secs - dt).max(0.0);
                } else {
                    agent.alert_level = (agent.alert_level - if agent.alert_level > 20.0 { 2.5 } else { 1.0 } * dt).max(0.0);
                }
                agent.aggro_memory_secs = (agent.aggro_memory_secs - dt).max(0.);
                let position = agent.last_known?;
                let distance_sq = (position[0] - agent.position[0]).powi(2) + (position[2] - agent.position[2]).powi(2);
                if agent.aggro_memory_secs <= 0. || distance_sq < 0.36 {
                    agent.last_known = None;
                    return None;
                }
                return Some((None, position, distance_sq));
            }
            let base = agent.kind.awareness_radius();
            let mut best: Option<(Option<u64>, [f32; 3], f32)> = None;
            for p in players {
                let [x, y, z] = agent.position;
                let [px, py, pz] = p.position;
                let (dx, dz) = (px - x, pz - z);
                let d2 = dx * dx + dz * dz;
                let noise = p.noise_radius.max(0.);
                let remembered =
                    agent.target_player_id == Some(p.player_id) && agent.aggro_memory_secs > 0.;
                let fresh_hit = remembered && agent.last_known.is_none();
                if !d2.is_finite()
                    || !py.is_finite()
                    || best.as_ref().is_some_and(|b| d2 >= b.2)
                    || (!fresh_hit && d2 > (base + noise).powi(2))
                {
                    continue;
                }
                let distance = d2.sqrt();
                let audible = d2 + (py - y).powi(2) <= noise * noise;
                let visibility = vis
                    .iter()
                    .find(|(id, _)| *id == p.player_id)
                    .map(|(_, v)| *v)
                    .unwrap_or(1.);
                let contact = distance <= 2.;
                let visible = (contact || distance <= (base + noise) * visibility)
                    && (py - y).abs() <= 3. + distance * 0.6;
                if fresh_hit || audible || visible {
                    best = Some((Some(p.player_id), p.position, d2));
                }
            }
            if let Some(goal) = best {
                agent.target_player_id = goal.0;
                agent.last_known = Some(goal.1);
                agent.aggro_memory_secs = 12.;
                return Some(goal);
            }
            agent.aggro_memory_secs = (agent.aggro_memory_secs - dt).max(0.);
            let position = agent.last_known?;
            let distance_sq =
                (position[0] - agent.position[0]).powi(2) + (position[2] - agent.position[2]).powi(2);
            if agent.aggro_memory_secs <= 0. || (!agent.kind.is_prey() && distance_sq < 0.36) {
                agent.last_known = None;
                return None;
            }
            Some((None, position, distance_sq))
        };

        let vis_slice: Vec<(u64, f32)> = (1..=120u64)
            .map(|pid| (pid, match pid % 3 { 0 => 0.3, 1 => 0.65, _ => 1.0 }))
            .collect();
        let smoke_slice = [([6500.0, 10.0, 2402.5], 25.0f32)];
        world.player_index.build(&players, &world.perception);

        for idx in 0..world.agents.len() {
            let mut got_agent = world.agents[idx].clone();
            let mut want_agent = world.agents[idx].clone();
            let got = got_agent
                .sense_indexed(&world.player_index, &world.perception, 0.05, None, None, &[], &[])
                .map(|g| (g.player, g.position, g.distance_sq.to_bits()));
            let want = oracle_sense(&mut want_agent, &players, &vis_slice, &smoke_slice, 0.05)
                .map(|(p, pos, d2)| (p, pos, d2.to_bits()));
            assert_eq!(got, want, "perception mismatch for agent #{idx}");
            assert_eq!(got_agent.target_player_id, want_agent.target_player_id);
            assert_eq!(got_agent.last_known, want_agent.last_known);
            assert_eq!(got_agent.aggro_memory_secs, want_agent.aggro_memory_secs);
        }
        // Confirm tie-break favored orig_idx 0 (player_id=1) over orig_idx 1 (player_id=2) at identical d2=25.
        let mut tie_agent = world.agents[0].clone();
        let tie_goal = tie_agent
            .sense_indexed(&world.player_index, &world.perception, 0.05, None, None, &[], &[])
            .expect("agent 0 should detect equidistant targets");
        assert_eq!(tie_goal.player, Some(1));
    }

    #[test]
    fn step_ai_into_and_parallel_into_are_bit_exact_and_zero_alloc_steady_state() {
        let mut seq = CreatureAiWorld::with_seed(320, 0xABCD_1234_5678_9EF0);
        let mut par = CreatureAiWorld::with_seed(320, 0xABCD_1234_5678_9EF0);
        let zone = [CreatureSpawnZone {
            name: "ParityZone".to_owned(),
            kind: CreatureKind::Infected,
            class_name: "ZmbM_CitizenASkinny".to_owned(),
            center: [6500.0, 10.0, 2400.0],
            radius: 40.0,
            count: 300,
        }];
        seq.spawn_from_zones(&zone, None);
        par.spawn_from_zones(&zone, None);

        let players: Vec<AiPlayerTarget> = (0..120usize)
            .map(|i| {
                let a = (i as f32) * 0.25;
                AiPlayerTarget {
                    player_id: (i as u64) + 1,
                    position: [6500.0 + a.cos() * 25.0, 10.0, 2400.0 + a.sin() * 25.0],
                    noise_radius: 15.0,
                }
            })
            .collect();

        for a in &mut seq.agents {
            a.alert_level = 100.0;
        }
        for a in &mut par.agents {
            a.alert_level = 100.0;
        }
        let mut seq_out = AiTickOutcome::default();
        let mut par_out = AiTickOutcome::default();
        for _ in 0..3 {
            seq.step_ai_into(1.0 / 30.0, &players, None, None, &mut seq_out);
            par.tick_ai_parallel_with_threshold_into(1.0 / 30.0, &players, None, None, 64, &mut par_out);
            assert_eq!(seq_out, par_out);
            assert_eq!(seq.agents(), par.agents());
        }

        let seq_sep_cap = seq.sep_scratch.entries.capacity();
        let seq_pi_cap = seq.player_index.targets.capacity();
        for _ in 0..20 {
            seq.step_ai_into(1.0 / 30.0, &players, None, None, &mut seq_out);
            par.tick_ai_parallel_with_threshold_into(1.0 / 30.0, &players, None, None, 64, &mut par_out);
            assert_eq!(seq_out, par_out);
            assert_eq!(seq.agents(), par.agents());
        }
        assert_eq!(seq.sep_scratch.entries.capacity(), seq_sep_cap);
        assert_eq!(seq.player_index.targets.capacity(), seq_pi_cap);
    }

    #[test]
    fn fast_trig_and_floor_match_ieee_within_1_ulp() {
        for deg_x10 in 0..3600 {
            let rad = (deg_x10 as f32) * 0.1_f32.to_radians();
            let (s_ref, c_ref) = rad.sin_cos();
            let (s_fast, c_fast) = fast_sin_cos(rad);
            assert!(
                (s_fast - s_ref).abs() < 2e-7 && (c_fast - c_ref).abs() < 2e-7,
                "fast_sin_cos drift at {rad}: ({s_fast}, {c_fast}) vs ({s_ref}, {c_ref})"
            );
            let a_ref = s_ref.atan2(c_ref);
            let a_fast = fast_atan2(s_ref, c_ref);
            assert!(
                (a_fast - a_ref).abs() < 3e-7,
                "fast_atan2 drift at ({s_ref}, {c_ref}): {a_fast} vs {a_ref}"
            );
        }
        // Negative angles, large fallback (> 1024 rad), axis cases, and zero.
        for &rad in &[-50.123_f32, -TAU, -0.0, 0.0, 2000.5, -3500.25] {
            let (sr, cr) = rad.sin_cos();
            let (sf, cf) = fast_sin_cos(rad);
            assert!((sf - sr).abs() < 2e-7 && (cf - cr).abs() < 2e-7);
        }
        for &(y, x) in &[
            (0.0_f32, 0.0_f32),
            (0.0, 1.0),
            (0.0, -1.0),
            (1.0, 0.0),
            (-1.0, 0.0),
            (-1.0, -1.0),
        ] {
            assert!((fast_atan2(y, x) - y.atan2(x)).abs() < 3e-7);
        }
        for &v in &[
            -1.0e7_f32, -123.7, -3.0, -0.0001, -0.0, 0.0, 0.0001, 3.0, 123.7, 1.0e7,
        ] {
            assert_eq!(perception::fast_floor_i32(v), v.floor() as i32);
        }
    }

    #[test]
    fn wide_spread_5km_perception_and_vertical_sweep_separation_match_oracles() {
        // 1) >4096m spread forces PlayerSpatialIndex hash-grid fallback; verify parity with linear scan.
        let mut world = CreatureAiWorld::with_seed(64, 0x55AA_33CC_11EE_7788);
        let mut players = Vec::with_capacity(40);
        for i in 0..40usize {
            let px = if i < 20 { 1000.0 + (i as f32) * 3.0 } else { 7000.0 + ((i - 20) as f32) * 3.0 };
            players.push(AiPlayerTarget {
                player_id: (i as u64) + 1,
                position: [px, 10.0, 2000.0 + ((i % 5) as f32) * 2.0],
                noise_radius: 12.0,
            });
        }
        for i in 0..20usize {
            let pos = if i < 10 {
                [1015.0 + (i as f32) * 2.0, 10.0, 2004.0]
            } else {
                [7015.0 + ((i - 10) as f32) * 2.0, 10.0, 2004.0]
            };
            world
                .spawn_agent(CreatureKind::Infected, "ZmbM_CitizenASkinny", pos, 10.0, None)
                .unwrap();
        }
        world.player_index.build(&players, &world.perception);
        for a in &mut world.agents {
            a.alert_level = 85.0;
        }
        for idx in 0..world.agents.len() {
            let mut got_a = world.agents[idx].clone();
            let got = got_a
                .sense_indexed(&world.player_index, &world.perception, 0.05, None, None, &[], &[])
                .map(|g| (g.player, g.position, g.distance_sq.to_bits()));
            let (fx, fz) = world.agents[idx].yaw_radians.sin_cos();
            let mut best_linear: Option<(u64, [f32; 3], f32, f32, usize)> = None;
            for (orig_idx, p) in players.iter().enumerate() {
                let dx = p.position[0] - world.agents[idx].position[0];
                let dz = p.position[2] - world.agents[idx].position[2];
                let d2 = dx * dx + dz * dz;
                let max_r = 40.0_f32;
                if d2 > max_r * max_r {
                    continue;
                }
                let dist = d2.sqrt();
                let mut gain = 0.0f32;
                if p.noise_radius > 0.0 && d2 <= p.noise_radius * p.noise_radius {
                    gain += (1.0 - dist / p.noise_radius).clamp(0.0, 1.0) * p.noise_radius * 4.5;
                }
                let mut raw_vis = 0.0f32;
                if dist <= 2.5 {
                    raw_vis = 2.0 * (1.0 - dist / 5.0).max(0.5);
                } else {
                    let forward = (dx * fx + dz * fz) / dist.max(0.001);
                    if forward >= 0.85 {
                        raw_vis = if dist <= 10.0 {
                            1.5
                        } else {
                            0.15 + 0.85 * ((40.0 - dist) / 30.0).clamp(0.0, 1.0)
                        };
                    } else if forward >= 0.40 && dist <= 20.0 {
                        raw_vis = 0.55 * (0.15 + 0.85 * ((20.0 - dist) / 20.0).clamp(0.0, 1.0));
                    }
                }
                if raw_vis > 0.0 {
                    gain += raw_vis * 20.0 * if p.noise_radius >= 12.0 { 1.4 } else { 1.0 };
                }
                if gain <= 0.0 {
                    continue;
                }
                let better = match best_linear {
                    None => true,
                    Some((_, _, bd2, bgain, bidx)) => {
                        gain > bgain + 1e-4
                            || ((gain - bgain).abs() <= 1e-4
                                && (d2 < bd2 - 1e-4
                                    || ((d2 - bd2).abs() <= 1e-4 && orig_idx < bidx)))
                    }
                };
                if better {
                    best_linear = Some((p.player_id, p.position, d2, gain, orig_idx));
                }
            }
            let want = best_linear.map(|(pid, pos, d2, _, _)| (Some(pid), pos, d2.to_bits()));
            assert_eq!(got, want, "5km hash fallback mismatch on agent #{idx}");
        }

        // 2) Vertical Z-dominant line with exact zero-distance overlaps and >=5 colliding neighbors per
        //    agent exercises Z-axis sweep, d2 <= 1e-6 id tie-break, and `resum_unordered_sep_agents`.
        let mut sep_world = CreatureAiWorld::with_seed(64, 0xCAFE_BABE_DEAD_BEEF);
        for i in 0..40usize {
            let z = if i < 8 {
                2400.0 // 8 exact zero-distance stacked agents!
            } else if i < 24 {
                2400.0 + ((i - 8) as f32) * 0.08 // dense cluster triggering >=5 out-of-order hits
            } else {
                2400.0 + ((i - 24) as f32) * 12.0 // tall Z spread (192m >> 1m X spread) -> sweep_x = false!
            };
            let pos = [6500.0 + ((i % 3) as f32) * 0.05, 10.0, z];
            let _ = sep_world
                .spawn_agent(CreatureKind::Infected, "ZmbM_CitizenASkinny", pos, 10.0, None)
                .unwrap();
            let a = sep_world.agents.last_mut().unwrap();
            a.brain = AiBrainState::Chase;
            a.velocity = [0.0, 0.0, 3.0];
        }
        let inv_dt = 30.0f32;
        sep_world.revision = 7;
        let mut oracle = sep_world.agents.clone();
        let snap: Vec<(u64, [f32; 3], bool)> = oracle
            .iter()
            .map(|a| (a.id, a.position, true))
            .collect();
        for (i, a) in oracle.iter_mut().enumerate() {
            let pre_x = a.position[0];
            let pre_z = a.position[2];
            let mut px = 0.0f32;
            let mut pz = 0.0f32;
            for (j, &(oid, opos, _)) in snap.iter().enumerate() {
                if i == j {
                    continue;
                }
                let dx = a.position[0] - opos[0];
                let dz = a.position[2] - opos[2];
                let d2 = dx * dx + dz * dz;
                if d2 < 0.70 * 0.70 {
                    let (nx, nz, w) = if d2 > 1e-6 {
                        let d = d2.sqrt();
                        (dx / d, dz / d, (0.70 - d) / 0.70)
                    } else {
                        (if a.id > oid { 1.0 } else { -1.0 }, 0.0, 1.0)
                    };
                    px += nx * w * 0.10;
                    pz += nz * w * 0.10;
                }
            }
            let m2 = px * px + pz * pz;
            if m2 > 1e-8 {
                if m2 > 0.15 * 0.15 {
                    let s = 0.15 / m2.sqrt();
                    px *= s;
                    pz *= s;
                }
                a.position[0] += px;
                a.position[2] += pz;
                a.revision = 7;
            }
            update_single_actual_speed_ema(a, pre_x, pre_z, inv_dt);
        }
        sep_world.sep_scratch.begin_tick();
        for (idx, a) in sep_world.agents.iter().enumerate() {
            sep_world.sep_scratch.push_entry(idx, a.id, a.position, a.position[0], a.position[2], true);
        }
        sep_world.finish_infected_separation_and_ema::<false>(None, inv_dt);
        assert!(!sep_world.sep_scratch.sweep_x, "expected Z-axis sweep on tall corridor");
        for (idx, (got, want)) in sep_world.agents.iter().zip(oracle.iter()).enumerate() {
            assert_eq!(
                [got.position[0].to_bits(), got.position[1].to_bits(), got.position[2].to_bits()],
                [want.position[0].to_bits(), want.position[1].to_bits(), want.position[2].to_bits()],
                "Z-sweep bit-exact mismatch on agent #{idx}"
            );
            assert_eq!(
                got.actual_speed_mps.map(f32::to_bits),
                want.actual_speed_mps.map(f32::to_bits),
                "Z-sweep EMA mismatch on agent #{idx}"
            );
        }
    }

    #[test]
    fn elevated_off_navmesh_target_halts_smoothly_without_yaw_spazzing() {
        use crate::navmesh::{POLY_FLAG_WALK, tests::{SyntheticTileSpec, build_synthetic_nm}};

        // Navmesh covers x=[0..10], z=[0..10] at y=5.0. Player stands off-navmesh / elevated (e.g. car roof at x=12.2, y=6.8).
        let verts = [
            [0.0, 5.0, 0.0],
            [10.0, 5.0, 0.0],
            [10.0, 5.0, 10.0],
            [0.0, 5.0, 10.0],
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

        let mut world = CreatureAiWorld::new(8);
        world.set_navmesh(nav);
        let id = world
            .spawn_agent(CreatureKind::Infected, "ZmbM_PatrolNormal_Autumn", [6.0, 5.0, 5.0], 10.0, None)
            .unwrap();
        let target = [AiPlayerTarget {
            player_id: 1,
            position: [12.2, 6.8, 5.0],
            noise_radius: 20.0,
        }];

        let mut prev_yaw = world.agent(id).unwrap().yaw_radians;
        for _ in 0..45 {
            world.step_ai(0.05, &target, None, None);
            let a = world.agent(id).unwrap();
            let dyaw_deg = wrap_angle_diff(prev_yaw, a.yaw_radians).abs().to_degrees();
            assert!(
                dyaw_deg <= 15.0,
                "yaw must rotate smoothly without snapping ({dyaw_deg} deg)"
            );
            prev_yaw = a.yaw_radians;
        }

        // Settled at the navmesh edge facing player: anim_speed stays 0.0 with no idle/sprint oscillation.
        for _ in 0..10 {
            world.step_ai(0.05, &target, None, None);
            let a = world.agent(id).unwrap();
            assert_eq!(a.anim_speed(), 0.0, "halted edge infected must not flicker anim_speed");
            assert_eq!(a.velocity, [0.0, 0.0, 0.0]);
            let dyaw_deg = wrap_angle_diff(prev_yaw, a.yaw_radians).abs().to_degrees();
            assert!(dyaw_deg <= 15.0, "settled yaw must not snap ({dyaw_deg} deg)");
            prev_yaw = a.yaw_radians;
        }
    }

    #[test]
    fn infected_chase_velocity_aligns_with_facing_yaw_and_decelerates_in_slow_radius() {
        let mut world = CreatureAiWorld::new(8);
        let id = world
            .spawn_agent(CreatureKind::Infected, "ZmbM_PatrolNormal_Autumn", [100.0, 0.0, 100.0], 10.0, None)
            .unwrap();
        // Force initial facing West (-X) while target is directly East (+X) — 180 deg turn required.
        world.agents[0].yaw_radians = 3.0 * std::f32::consts::FRAC_PI_2;
        let _ = world.apply_damage_with_attacker(id, 1.0, Some(1));
        world.agents[0].stagger_timer_secs = 0.0;

        let target = [AiPlayerTarget {
            player_id: 1,
            position: [110.0, 0.0, 100.0],
            noise_radius: 20.0,
        }];
        for _ in 0..30 {
            world.step_ai(0.05, &target, None, None);
            let a = world.agent(id).unwrap();
            let h_speed = a.velocity[0].hypot(a.velocity[2]);
            if h_speed > 0.01 {
                let (fx, fz) = a.yaw_radians.sin_cos();
                let dot = (a.velocity[0] * fx + a.velocity[2] * fz) / h_speed;
                assert!(dot >= 0.99, "infected velocity must align with facing_xz (dot={dot})");
            }
        }

        // Inside vanilla slowRadius = 3.2 m (at 2.0 m from target): speed tapers well below 4.4 m/s.
        let near_world_idx = 0usize;
        world.agents[near_world_idx].position = [108.0, 0.0, 100.0];
        world.agents[near_world_idx].yaw_radians = std::f32::consts::FRAC_PI_2;
        world.agents[near_world_idx].velocity = [4.4, 0.0, 0.0];
        for _ in 0..6 {
            let cur_x = world.agents[near_world_idx].position[0];
            world.step_ai(
                0.05,
                &[AiPlayerTarget {
                    player_id: 1,
                    position: [cur_x + 2.0, 0.0, 100.0],
                    noise_radius: 20.0,
                }],
                None,
                None,
            );
        }
        let slow_agent = world.agent(id).unwrap();
        let slow_speed = slow_agent.velocity[0].hypot(slow_agent.velocity[2]);
        assert!(
            slow_speed < 3.4,
            "expected slowRadius=3.2m taper below 3.4 m/s at 2.0m distance, got {slow_speed}"
        );
    }

    #[test]
    fn infected_melee_los_respects_stance_visibility_behind_low_cover() {
        let mut world = CreatureAiWorld::new(4);
        let z_pos = [100.0, 0.0, 101.3];
        let p_pos = [100.0, 0.0, 100.0];
        let id = world
            .spawn_agent(
                CreatureKind::Infected,
                "ZmbM_PatrolNormal_Autumn",
                z_pos,
                10.0,
                None,
            )
            .unwrap();
        // Low wall of height 1.05m between infected (z=101.3) and player (z=100.0).
        // Erect ray (1.2m -> 1.2m) passes above 1.05m; crouch (1.2m -> 0.8m) and prone (1.2m -> 0.35m)
        // intersect the cover near the player.
        world.set_static_colliders(StaticBuildingColliderIndex::from_solid_boxes(vec![
            crate::StaticBuildingCollider {
                building_oid: 0x8009_0000_1111_2222,
                min: [90.0, 0.0, 100.2],
                max: [110.0, 1.05, 100.6],
            },
        ]));
        let _ = world.apply_damage_with_attacker(id, 1.0, Some(1));
        world.agents[0].stagger_timer_secs = 0.0;
        world.agents[0].yaw_radians = std::f32::consts::PI; // facing -Z toward player
        let target = [AiPlayerTarget {
            player_id: 1,
            position: p_pos,
            noise_radius: 10.0,
        }];

        // Prone (visibility=0.15 -> 0.35m target height): blocked by 1.05m cover.
        world.set_player_visibility([(1, 0.15)]);
        for _ in 0..12 {
            world.agents[0].position = z_pos;
            let out = world.step_ai(0.05, &target, None, None);
            assert!(
                out.combat_hits.is_empty(),
                "prone player behind 1.05m cover must not receive melee hit"
            );
        }

        // Crouch (visibility=0.35 -> 0.8m target height): blocked by 1.05m cover.
        world.set_player_visibility([(1, 0.35)]);
        for _ in 0..12 {
            world.agents[0].position = z_pos;
            let out = world.step_ai(0.05, &target, None, None);
            assert!(
                out.combat_hits.is_empty(),
                "crouched player behind 1.05m cover must not receive melee hit"
            );
        }

        // Erect (visibility=0.65 -> 1.2m target height): clears 1.05m cover and lands hit.
        world.set_player_visibility([(1, 0.65)]);
        let mut landed = false;
        for _ in 0..20 {
            world.agents[0].position = z_pos;
            let out = world.step_ai(0.05, &target, None, None);
            if !out.combat_hits.is_empty() {
                landed = true;
                break;
            }
        }
        assert!(
            landed,
            "erect player standing above 1.05m cover should be hittable"
        );
    }
}
