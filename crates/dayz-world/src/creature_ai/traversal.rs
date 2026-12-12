use super::*;

#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct Vault {
    start: [f32; 3],
    landing: [f32; 3],
    height: f32,
    elapsed: f32,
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
    ) -> Option<Vault> {
        if self.kind != CreatureKind::Infected || self.crawling || self.vault_cooldown > 0. {
            return None;
        }
        let [x, y, z] = self.position;
        let dx = goal[0] - x;
        let dz = goal[2] - z;
        let dist = dx.hypot(dz);
        if dist < 0.8 {
            return None;
        }
        let scale = dist.min(2.0) / dist;
        let mut landing = [x + dx * scale, y, z + dz * scale];
        let height = sc.features.barrier_crossed(self.position, landing)?;
        if height > 1.60
            || closed
                .iter()
                .any(|p| (p[1] - y).abs() < 2.5 && (p[0] - x).hypot(p[2] - z) < 2.5)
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
        let top = y + height + 0.15;
        if (landing[1] - y).abs() > 0.65
            || landing[1] < -0.75
            || sc.has_collider_near([landing[0], landing[1] + 0.4, landing[2]], 0.22)
            || sc.segment_intersects_static([x, top, z], [landing[0], top, landing[2]])
        {
            return None;
        }
        self.yaw_radians = dx.atan2(dz).rem_euclid(TAU);
        self.path_waypoints.clear();
        self.vault_cooldown = 1.4;
        Some(Vault {
            start: self.position,
            landing,
            height,
            elapsed: 0.,
        })
    }

    pub(super) fn advance_vault(&mut self, mut v: Vault, dt: f32, rev: u64) {
        v.elapsed += dt;
        let t = (v.elapsed / 0.65).min(1.);
        self.velocity = [0.; 3];
        self.last_turn_delta_deg = 0.;
        self.position = std::array::from_fn(|i| v.start[i] + (v.landing[i] - v.start[i]) * t);
        self.position[1] += 4. * t * (1. - t) * (v.height + 0.12);
        self.vault = (t < 1.).then_some(v);
        self.revision = rev;
    }

    pub(super) fn cancel_vault(&mut self) {
        if let Some(v) = self.vault.take() {
            self.position = if v.elapsed < 0.325 {
                v.start
            } else {
                v.landing
            };
        }
    }
}
