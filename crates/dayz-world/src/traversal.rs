//! Queries shared by movement, gathering and water actions. Bounds come from
//! operator-supplied WRP placements, never from the client's cursor alone.
use crate::fast_hash::FxHashMap;
use crate::wrp_doors::StaticBuildingCollider;
use std::sync::Arc;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Feature {
    Pond,
    Pump,
    Ladder,
    Barrier,
    Tree,
    Bush,
    Rock,
}

impl Feature {
    pub(crate) fn classify(name: &str) -> Option<Self> {
        let has = |tags: &[&str]| tags.iter().any(|s| name.contains(s));
        Some(if has(&["pond", "lake_", "freshwater", "river_"]) {
            Self::Pond
        } else if has(&[
            "waterpump",
            "water_pump",
            "waterwell",
            "water_well",
            "waterthrough",
            "water_trough",
            "well_pump",
            "wellpump",
            "watertrough",
        ]) {
            Self::Pump
        } else if has(&[
            "ladder",
            "watertower",
            "water_tower",
            "watchtower",
            "radiotower",
            "huntingstand",
            "deerstand",
            "guardtower",
        ]) {
            Self::Ladder
        } else if has(&["fence", "wall_", "barrier", "railings"]) {
            Self::Barrier
        } else if has(&["bush", "shrubs", "\\b_", "/b_"]) {
            Self::Bush
        } else if has(&["tree_", "trees\\", "trees/", "tree\\", "tree/"])
            || ((name.contains("plants") || name.contains("vegetation"))
                && has(&["\\t_", "/t_"]))
        {
            Self::Tree
        } else if has(&["rock_", "rocks\\", "boulder"]) {
            Self::Rock
        } else {
            return None;
        })
    }
}

type FeatureCells = FxHashMap<(i32, i32), Vec<(Feature, StaticBuildingCollider)>>;

#[derive(Debug, Clone, Default)]
pub struct Features {
    cells: Arc<FeatureCells>,
}

/// Fractions along a movement segment covering the full thickness of crossed barriers.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct BarrierSpan {
    pub enter: f32,
    pub exit: f32,
    pub height: f32,
}

impl Features {
    pub fn insert(&mut self, kind: Feature, bounds: StaticBuildingCollider) {
        if !(0..3).all(|i| {
            bounds.min[i].is_finite()
                && bounds.max[i].is_finite()
                && (0.0..=512.0).contains(&(bounds.max[i] - bounds.min[i]))
        }) {
            return;
        }
        let cells = Arc::make_mut(&mut self.cells);
        for x in cell(bounds.min[0] - 4.0)..=cell(bounds.max[0] + 4.0) {
            for z in cell(bounds.min[2] - 4.0)..=cell(bounds.max[2] + 4.0) {
                cells
                    .entry((x, z))
                    .or_default()
                    .push((kind, bounds.clone()));
            }
        }
    }

    #[inline]
    pub fn at(
        &self,
        kind: Feature,
        p: [f32; 3],
        oid: Option<u64>,
        radius: f32,
    ) -> Option<&StaticBuildingCollider> {
        if self.cells.is_empty()
            || !(p[0].is_finite() && p[1].is_finite() && p[2].is_finite())
            || !(0.0..=4.0).contains(&radius)
        {
            return None;
        }
        let list = self.cells.get(&(cell(p[0]), cell(p[2])))?;
        for (k, b) in list {
            if *k == kind
                && oid.is_none_or(|id| id == 0 || id == b.building_oid)
                && p[0] >= b.min[0] - radius
                && p[0] <= b.max[0] + radius
                && p[1] >= b.min[1] - radius
                && p[1] <= b.max[1] + radius
                && p[2] >= b.min[2] - radius
                && p[2] <= b.max[2] + radius
            {
                return Some(b);
            }
        }
        None
    }

    /// Return the local water plane only where the bed is below it.
    #[inline]
    pub fn water(&self, p: [f32; 3], bed: f32) -> Option<Water> {
        if !(p[0].is_finite() && p[1].is_finite() && p[2].is_finite()) {
            return None;
        }
        let mut pond: Option<&StaticBuildingCollider> = None;
        if !self.cells.is_empty()
            && let Some(list) = self.cells.get(&(cell(p[0]), cell(p[2])))
        {
            for (kind, b) in list {
                if *kind == Feature::Pond
                    && p[0] >= b.min[0]
                    && p[0] <= b.max[0]
                    && p[2] >= b.min[2]
                    && p[2] <= b.max[2]
                    && pond.is_none_or(|cur| b.max[1].total_cmp(&cur.max[1]).is_gt())
                {
                    pond = Some(b);
                }
            }
        }
        let level = pond.map_or(0.0, |b| b.max[1]);
        (bed.is_finite() && bed < level).then_some(Water {
            level,
            depth: level - bed,
            fresh: pond.is_some(),
        })
    }

    #[inline]
    pub fn barrier_crossed(&self, a: [f32; 3], b: [f32; 3]) -> Option<f32> {
        self.barrier_span(a, b).map(|span| span.height)
    }

    #[inline]
    pub(crate) fn barrier_span(&self, a: [f32; 3], b: [f32; 3]) -> Option<BarrierSpan> {
        if self.cells.is_empty() {
            return None;
        }
        let list = self.cells.get(&(cell(a[0]), cell(a[2])))?;
        let mut acc: Option<BarrierSpan> = None;
        for (k, wall) in list {
            if *k != Feature::Barrier || wall.min[1] > a[1] + 1.6 || wall.max[1] <= a[1] + 0.25 {
                continue;
            }
            let i = if wall.max[0] - wall.min[0] < wall.max[2] - wall.min[2] {
                0
            } else {
                2
            };
            let mid = (wall.min[i] + wall.max[i]) * 0.5;
            if (a[i] < mid) == (b[i] < mid) {
                continue;
            }
            let j = 2 - i;
            let delta = b[i] - a[i];
            let center = (mid - a[i]) / delta;
            let along = a[j] + (b[j] - a[j]) * center;
            if along < wall.min[j] || along > wall.max[j] {
                continue;
            }
            let half = (wall.max[i] - wall.min[i]) * 0.5 / delta.abs();
            let span = BarrierSpan {
                enter: center - half,
                exit: center + half,
                height: wall.max[1] - a[1],
            };
            acc = Some(match acc {
                Some(prev) => BarrierSpan {
                    enter: prev.enter.min(span.enter),
                    exit: prev.exit.max(span.exit),
                    height: prev.height.max(span.height),
                },
                None => span,
            });
        }
        acc
    }
}

const INV_FEATURE_CELL_M: f32 = 1.0 / 32.0;

#[inline]
fn cell(x: f32) -> i32 {
    (x * INV_FEATURE_CELL_M).floor() as i32
}

#[derive(Debug, Clone, Copy)]
pub struct Water {
    pub level: f32,
    pub depth: f32,
    pub fresh: bool,
}
impl Water {
    pub fn swimming(self, y: f32) -> bool {
        self.depth >= 1.25 && y < self.level + 0.25
    }
    pub fn swim_height(self, y: f32, requested: f32, exhausted: bool, dt: f32) -> f32 {
        let target = if exhausted {
            self.level - 1.65
        } else if requested < y - 0.05 {
            requested
        } else {
            self.level - 0.95
        };
        let step = 1.5 * dt.clamp(0., 0.5);
        target
            .clamp(y - step, y + step)
            .max(self.level - self.depth)
    }

    pub fn submerged(self, y: f32, unconscious: bool) -> bool {
        self.level - y > if unconscious { 0.25 } else { 1.45 }
    }
}

/// Return only the fraction of this tick spent out of breath.
pub fn step_breath(seconds: &mut f32, submerged: bool, dt: f32) -> f32 {
    if !dt.is_finite() || dt <= 0.0 {
        return 0.0;
    }
    if submerged {
        let damage_time = (dt - *seconds).max(0.0);
        *seconds = (*seconds - dt).max(0.0);
        damage_time
    } else {
        *seconds = (*seconds + 5.0 * dt).min(25.0);
        0.0
    }
}

/// Minimum dynamic rigid-body mass enforced by retail `InventoryItem::ThrowPhysically`
/// (`DayZ_x64.exe!0x14065E490` / `0x141156CCC = 5.0f`) when converting `HandEventThrow`
/// impulse (`N*s`) into initial linear velocity (`m/s`).
pub const THROW_MIN_MASS_KG: f32 = 5.0;

/// Ballistic integration in short, swept steps. Stop at last clear position on
/// a wall hit, then drop vertically so items cannot pass through a building.
#[derive(Debug, Clone, Copy)]
pub struct Toss {
    pub position: [f32; 3],
    velocity: [f32; 3],
    pub last_ms: u64,
}
impl Toss {
    pub fn new(mut p: [f32; 3], yaw: f32, now: u64) -> Self {
        p[1] += 1.35;
        let (s, c) = yaw.sin_cos();
        Self {
            position: p,
            velocity: [10.0 * s, 5.0, 10.0 * c],
            last_ms: now,
        }
    }

    pub fn from_throw(position: [f32; 3], force: [f32; 3], now: u64) -> Self {
        let pos = if position.iter().all(|v| v.is_finite()) {
            position
        } else {
            [0.0; 3]
        };
        let vel = [
            force[0] / THROW_MIN_MASS_KG,
            force[1] / THROW_MIN_MASS_KG,
            force[2] / THROW_MIN_MASS_KG,
        ];
        let speed_sq = vel[0] * vel[0] + vel[1] * vel[1] + vel[2] * vel[2];
        let velocity = if vel.iter().all(|v| v.is_finite()) && speed_sq > 1e-4 {
            let speed = speed_sq.sqrt();
            if speed > 25.0 {
                let s = 25.0 / speed;
                [vel[0] * s, vel[1] * s, vel[2] * s]
            } else {
                vel
            }
        } else {
            [0.0, 2.0, 0.0]
        };
        Self {
            position: pos,
            velocity,
            last_ms: now,
        }
    }

    pub fn initial_speed(&self) -> f32 {
        (self.velocity[0] * self.velocity[0]
            + self.velocity[1] * self.velocity[1]
            + self.velocity[2] * self.velocity[2])
            .sqrt()
    }
    pub fn advance(
        &mut self,
        now: u64,
        ground: impl Fn(f32, f32) -> Option<f32>,
        blocked: impl Fn([f32; 3], [f32; 3]) -> bool,
    ) -> bool {
        let mut ms = now.saturating_sub(self.last_ms).min(10000);
        self.last_ms = now;
        while ms > 0 {
            let step = ms.min(20);
            ms -= step;
            let dt = step as f32 / 1000.0;
            let mut next = std::array::from_fn(|i| self.position[i] + self.velocity[i] * dt);
            next[1] -= 4.905 * dt * dt;
            self.velocity[1] -= 9.81 * dt;
            if (self.velocity[0] != 0.0 || self.velocity[2] != 0.0) && blocked(self.position, next)
            {
                self.velocity = [0.0, self.velocity[1].min(0.0), 0.0];
                continue;
            }
            let Some(y) = ground(next[0], next[2]).filter(|v| v.is_finite()) else {
                return true;
            };
            if next[1] <= y {
                let impact_vy = self.velocity[1].abs();
                if impact_vy >= 1.8 {
                    self.position = [next[0], y, next[2]];
                    self.velocity = [
                        self.velocity[0] * 0.55,
                        impact_vy * 0.35,
                        self.velocity[2] * 0.55,
                    ];
                    continue;
                }
                self.position = [next[0], y, next[2]];
                self.velocity = [0.0; 3];
                return true;
            }
            self.position = next;
        }
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn swimmer_floats_sinks_and_recovers_breath() {
        let w = Water {
            level: 20.0,
            depth: 4.0,
            fresh: true,
        };
        let y = w.swim_height(19., 19., false, 0.5);
        assert!((y - 19.05).abs() < 0.001);
        assert!(w.submerged(w.swim_height(y, y, true, 0.5), false));
        let mut breath = 25.0;
        assert_eq!(step_breath(&mut breath, true, 24.75), 0.0);
        assert_eq!(step_breath(&mut breath, true, 0.5), 0.25);
        assert_eq!(step_breath(&mut breath, false, 1.), 0.0);
        assert_eq!(breath, 5.0);
        step_breath(&mut breath, false, 10.);
        assert_eq!(breath, 25.0);
    }
    #[test]
    fn water_and_traversal_require_matching_placements() {
        let mut map = Features::default();
        let b = StaticBuildingCollider {
            building_oid: 42,
            min: [30., 9., 0.],
            max: [40., 10., 1.],
        };
        map.insert(Feature::Pond, b.clone());
        let p = [35., 9., 0.5];
        let water = map.water(p, 7.).unwrap();
        assert!(water.fresh && water.swimming(p[1]) && !water.submerged(p[1], false));
        assert!(water.submerged(p[1], true) && water.submerged(8., false));
        assert!(map.water(p, 11.).is_none() && map.water([35., 9., 2.], 7.).is_none());
        assert!(!map.water([5., 0., 5.], -3.).unwrap().fresh);
        assert!(map.at(Feature::Ladder, p, None, 1.).is_none());
        map.insert(Feature::Ladder, b.clone());
        assert!(map.at(Feature::Ladder, p, Some(99), 1.).is_none());
        assert!(map.at(Feature::Ladder, p, Some(42), 1.).is_some());
        map.insert(Feature::Barrier, b);
        assert_eq!(map.barrier_crossed([35., 9., -1.], [35., 9., 2.]), Some(1.));
        assert_eq!(map.barrier_crossed([45., 9., -1.], [45., 9., 2.]), None);
    }
    #[test]
    fn toss_rises_lands_and_stops_at_obstacles() {
        let mut item = Toss::new([0.; 3], 0., 0);
        assert!(!item.advance(400, |_, _| Some(0.), |_, _| false));
        assert!(item.position[1] > 2.);
        let mut wall = item;
        assert!(item.advance(3000, |_, _| Some(0.), |_, _| false));
        assert!(item.position[2] > 12. && item.position[1] == 0.);
        assert!(wall.advance(3000, |_, _| Some(0.), |_, p| p[2] >= 5.));
        assert!(wall.position[2] < 5. && wall.position[1] == 0.);
    }

    #[test]
    fn toss_from_throw_scales_dayz_impulse_by_min_mass_and_bounces() {
        let mut apple = Toss::from_throw(
            [11499.767, 3.2026, 3307.864],
            [-79.085, 42.960, 0.1135],
            0,
        );
        let mut t = 0u64;
        let mut landed = false;
        while t < 5000 {
            t += 20;
            if apple.advance(t, |_, _| Some(2.24), |_, _| false) {
                landed = true;
                break;
            }
        }
        assert!(landed, "apple throw must settle within 5000 ms");
        assert!((apple.position[1] - 2.24).abs() < 1e-4);
        assert!(
            (11457.0..=11466.0).contains(&apple.position[0]),
            "apple settled at x={}, expected within 4.5 m of 11461.5",
            apple.position[0]
        );
    }

    #[test]
    fn classify_matches_retail_plants_tree_p3ds() {
        assert_eq!(
            Feature::classify("dz\\plants\\tree\\t_piceaabies_2s.p3d"),
            Some(Feature::Tree)
        );
        assert_eq!(
            Feature::classify("dz/plants_bliss/tree/t_betulapendula_2f.p3d"),
            Some(Feature::Tree)
        );
        assert_eq!(
            Feature::classify("dz\\structures\\residential\\houses\\housev_1i4.p3d"),
            None
        );
    }
}
