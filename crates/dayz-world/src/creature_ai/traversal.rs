use super::*;
use crate::traversal::BarrierSpan;

#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct Vault {
    start: [f32; 3],
    landing: [f32; 3],
    span: BarrierSpan,
    elapsed: f32,
}

impl Vault {
    /// Retail `ZombieBase.c:GetVaultType(height)`.
    pub(super) fn vault_type(&self) -> i32 {
        let h = self.span.height;
        if h <= 0.6 {
            0
        } else if h <= 1.1 {
            1
        } else if h <= 1.6 {
            2
        } else {
            3
        }
    }

    pub(super) fn duration(&self) -> f32 {
        if self.vault_type() <= 1 { 0.65 } else { 0.90 }
    }

    fn position_at(&self, t: f32) -> [f32; 3] {
        if t >= 1. {
            return self.landing;
        }
        let mut p = std::array::from_fn(|i| self.start[i] + (self.landing[i] - self.start[i]) * t);
        // Join the two parabolic legs at zero vertical speed over the full fence width.
        let top = (self.start[1] + self.span.height).max(self.landing[1]) + 0.12;
        p[1] = if t < self.span.enter {
            let u = 1. - t / self.span.enter;
            top - (top - self.start[1]) * u * u
        } else if t > self.span.exit {
            let u = (t - self.span.exit) / (1. - self.span.exit);
            top - (top - self.landing[1]) * u * u
        } else {
            top
        };
        p
    }

    fn path_clear(&self, sc: &StaticBuildingColliderIndex) -> bool {
        // Sweep each leg separately so even a thin barrier has both faces checked.
        let mut prev = self.start;
        let rise = (1..=4).map(|i| self.span.enter * (i as f32 / 4.));
        let fall = (0..=4).map(|i| self.span.exit + (1. - self.span.exit) * (i as f32 / 4.));
        for t in rise.chain(fall) {
            let next = self.position_at(t);
            if sc.segment_intersects_static(prev, next) {
                return false;
            }
            prev = next;
        }
        true
    }
}

impl CreatureAgent {
    pub fn is_vaulting(&self) -> bool {
        self.vault.is_some()
    }

    // Only cross a classified barrier, never an arbitrary gap in the navmesh.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn try_vault(
        &mut self,
        goal: [f32; 3],
        terrain: Option<&TerrainHeightfield>,
        sc: &StaticBuildingColliderIndex,
        nav: Option<&DetourNavMesh>,
        closed: &[[f32; 3]],
        open: &[[f32; 3]],
    ) -> Option<Box<Vault>> {
        if self.kind != CreatureKind::Infected || self.crawling || self.vault_cooldown > 0. {
            return None;
        }
        let [x, y, z] = self.position;
        let dx = goal[0] - x;
        let dz = goal[2] - z;
        let dist_sq = dx * dx + dz * dz;
        if dist_sq < 0.8 * 0.8 {
            return None;
        }
        let dist = dist_sq.sqrt();
        let travel = dist.min(2.0);
        let scale = travel / dist;
        let mut landing = [x + dx * scale, y, z + dz * scale];
        let span = sc.features.barrier_span(self.position, landing)?;
        if span.height > 1.60
            || span.enter * travel < 0.22
            || (1. - span.exit) * travel < 0.22
            || closed.iter().any(|p| {
                let cdx = p[0] - x;
                let cdz = p[2] - z;
                (p[1] - y).abs() < 2.5 && cdx * cdx + cdz * cdz < 2.5 * 2.5
            })
        {
            return None;
        }
        if let Some(nm) = nav {
            let (ny, area) =
                nm.sample_walkable_height_and_area_with_doors(landing, closed, open)?;
            landing[1] = resolve_nav_surface_y(landing[0], landing[2], ny, area, terrain);
        } else if let Some(tf) = terrain {
            landing[1] = tf.height_at(landing[0], landing[2]).ok()?;
        }
        let vault = Vault {
            start: self.position,
            landing,
            span,
            elapsed: 0.,
        };
        if (landing[1] - y).abs() > 0.65
            || landing[1] < -0.75
            || sc.has_collider_near([landing[0], landing[1] + 0.4, landing[2]], 0.22)
            || !vault.path_clear(sc)
        {
            return None;
        }
        self.yaw_radians = dx.atan2(dz).rem_euclid(TAU);
        self.path_waypoints.clear();
        self.vault_cooldown = 1.4;
        Some(Box::new(vault))
    }

    pub(super) fn advance_vault(&mut self, mut v: Box<Vault>, dt: f32, rev: u64) {
        v.elapsed += dt;
        let t = (v.elapsed / v.duration()).min(1.);
        self.velocity = [0.; 3];
        self.last_turn_delta_deg = 0.;
        self.position = v.position_at(t);
        self.vault = (t < 1.).then_some(v);
        self.revision = rev;
    }

    pub(super) fn cancel_vault(&mut self) {
        if let Some(v) = self.vault.take() {
            let crossing = (v.span.enter + v.span.exit) * 0.5;
            self.position = if v.elapsed < crossing * v.duration() {
                v.start
            } else {
                v.landing
            };
        }
    }
}
