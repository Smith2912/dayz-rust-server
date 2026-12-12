use super::*;

#[derive(Clone, Debug, Default)]
pub(super) struct Perception {
    visibility: HashMap<u64, f32>,
    smoke: Vec<([f32; 3], f32)>,
}

impl Perception {
    pub(super) fn advance(&mut self, dt: f32) {
        self.smoke.retain_mut(|(_, ttl)| {
            *ttl -= dt;
            *ttl > 0.
        });
    }

    fn obscured(&self, a: [f32; 3], b: [f32; 3]) -> bool {
        self.smoke.iter().any(|(center, _)| {
            let d = [b[0] - a[0], b[1] - a[1], b[2] - a[2]];
            let dot = (0..3).map(|i| (center[i] - a[i]) * d[i]).sum::<f32>();
            let t = (dot / d.iter().map(|v| v * v).sum::<f32>().max(0.001)).clamp(0., 1.);
            (0..3)
                .map(|i| (a[i] + d[i] * t - center[i]).powi(2))
                .sum::<f32>()
                <= 4.0 * 4.0
        })
    }
}

impl CreatureAiWorld {
    /// Replace stance multipliers with the current player snapshot. Defaults to standing.
    pub fn set_player_visibility(&mut self, values: impl IntoIterator<Item = (u64, f32)>) {
        self.perception.visibility.clear();
        self.perception
            .visibility
            .extend(values.into_iter().filter(|(_, v)| (0.0..=1.0).contains(v)));
    }

    pub fn add_smoke(&mut self, origin: [f32; 3]) {
        if !origin.iter().all(|v| v.is_finite()) {
            return;
        }
        if self.perception.smoke.len() >= 32 {
            self.perception.smoke.remove(0);
        }
        self.perception.smoke.push((origin, 25.));
        self.alert_noise(origin, 28., None);
    }

    /// Unattributed noises lure infected to a location. Never synthesize a player
    /// id or authorize a melee swing against a sound.
    pub fn alert_noise(
        &mut self,
        origin: [f32; 3],
        radius_m: f32,
        source_player_id: Option<u64>,
    ) -> usize {
        if !radius_m.is_finite() || radius_m <= 0. || !origin.iter().all(|v| v.is_finite()) {
            return 0;
        }
        let mut count = 0;
        for a in &mut self.agents {
            if !a.alive
                || (0..3)
                    .map(|i| (a.position[i] - origin[i]).powi(2))
                    .sum::<f32>()
                    > radius_m * radius_m
            {
                continue;
            }
            if source_player_id.is_none()
                && (a.kind != CreatureKind::Infected || a.brain == AiBrainState::Attack)
            {
                continue;
            }
            a.target_player_id = source_player_id;
            a.last_known = Some(origin);
            a.aggro_memory_secs = if source_player_id.is_some() { 10. } else { 6. };
            a.brain = if a.kind.is_prey() {
                AiBrainState::Flee
            } else if source_player_id.is_some() {
                AiBrainState::Chase
            } else {
                AiBrainState::Alert
            };
            a.path_waypoints.clear();
            a.revision = self.revision + 1;
            count += 1;
        }
        if count > 0 {
            self.revision += 1;
        }
        count
    }
}

pub(super) struct Goal {
    pub player: Option<u64>,
    pub position: [f32; 3],
    pub distance_sq: f32,
}

impl CreatureAgent {
    #[allow(clippy::too_many_arguments)]
    pub(super) fn sense(
        &mut self,
        players: &[AiPlayerTarget],
        perception: &Perception,
        dt: f32,
        colliders: Option<&StaticBuildingColliderIndex>,
        nav: Option<&DetourNavMesh>,
        closed: &[[f32; 3]],
        open: &[[f32; 3]],
    ) -> Option<Goal> {
        let infected = self.kind == CreatureKind::Infected;
        let base = self.kind.awareness_radius();
        let mut best: Option<Goal> = None;
        let (fx, fz) = self.yaw_radians.sin_cos();
        for p in players {
            let [x, y, z] = self.position;
            let [px, py, pz] = p.position;
            let (dx, dz) = (px - x, pz - z);
            let d2 = dx * dx + dz * dz;
            let noise = p.noise_radius.max(0.);
            let remembered =
                self.target_player_id == Some(p.player_id) && self.aggro_memory_secs > 0.;
            let fresh_hit = remembered && self.last_known.is_none();
            if !d2.is_finite()
                || !py.is_finite()
                || best.as_ref().is_some_and(|b| d2 >= b.distance_sq)
                || (!fresh_hit && d2 > (base + noise).powi(2))
            {
                continue;
            }
            let distance = d2.sqrt();
            let forward = (dx * fx + dz * fz) / distance.max(0.001);
            let hearing = if infected && forward < -0.5 {
                noise * 0.65
            } else {
                noise
            };
            let audible = d2 + (py - y).powi(2) <= hearing * hearing;
            let visibility = perception
                .visibility
                .get(&p.player_id)
                .copied()
                .unwrap_or(1.);
            let contact = distance <= 2.;
            let in_cone = !infected || contact || forward >= if remembered { -0.5 } else { 0.342 };
            let visible = in_cone
                && (contact || distance <= (base + noise) * visibility)
                && (py - y).abs() <= 3. + distance * 0.6
                && (!infected || contact || !perception.obscured(self.position, p.position))
                && !colliders.is_some_and(|sc| {
                    let eye = [x, y + 1.4, z];
                    let target = [px, py + 1.4 * visibility, pz];
                    // A walkable doorway overrides an approximate building box,
                    // but a solid mesh between the eyes and target still blocks sight.
                    if distance <= 12.
                        && nav.is_some_and(|nm| {
                            nm.is_walkable_segment_clear(self.position, p.position, closed, open)
                        })
                    {
                        sc.mesh_occludes(eye, target)
                    } else {
                        sc.segment_intersects_static(eye, target)
                    }
                });
            if fresh_hit || audible || visible {
                best = Some(Goal {
                    player: Some(p.player_id),
                    position: p.position,
                    distance_sq: d2,
                });
            }
        }
        if let Some(goal) = best {
            self.target_player_id = goal.player;
            self.last_known = Some(goal.position);
            self.aggro_memory_secs = 12.;
            return Some(goal);
        }
        self.aggro_memory_secs = (self.aggro_memory_secs - dt).max(0.);
        let position = self.last_known?;
        let distance_sq =
            (position[0] - self.position[0]).powi(2) + (position[2] - self.position[2]).powi(2);
        if self.aggro_memory_secs <= 0. || (!self.kind.is_prey() && distance_sq < 0.6 * 0.6) {
            self.last_known = None;
            return None;
        }
        Some(Goal {
            player: None,
            position,
            distance_sq,
        })
    }
}
