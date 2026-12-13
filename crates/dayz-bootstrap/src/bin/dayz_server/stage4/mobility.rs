use super::*;
use dayz_enforce::survival::StaminaAction;
use dayz_world::traversal::{Feature, Water};

impl Stage4Coordinator {
    pub(super) fn water_at(&self, p: [f32; 3]) -> Option<Water> {
        let bed = self.terrain.as_ref()?.height_at(p[0], p[2]).ok()?;
        self.static_building_colliders.features.water(p, bed)
    }

    pub(super) fn is_near_ladder_structure(&self, p: [f32; 3], oid: Option<u64>) -> bool {
        self.static_building_colliders
            .features
            .at(Feature::Ladder, p, oid, 1.25)
            .is_some()
    }

    // All three position sources must respect the same movement restrictions.
    pub(super) fn constrain_step(&mut self, sid: SessionId, mut p: [f32; 3], dt: f32) -> [f32; 3] {
        let Some(s) = self.sessions.get(&sid) else {
            return p;
        };
        let prev = s.spawn_pos;
        if !p.iter().all(|v| v.is_finite()) {
            return prev;
        }
        let Some(sim) = self.enforce_mission.player_sim(&s.uid) else {
            return p;
        };
        if s.seated_vehicle_oid.is_some() {
            return prev;
        }
        if !sim.is_alive() || sim.is_unconscious || sim.is_restrained {
            return prev;
        }
        let dt = dt.clamp(0., 0.5);
        let mut limit = sim.medical.movement_limit();
        let water = self.water_at(prev).filter(|w| w.swimming(prev[1]));
        if s.climbing_ladder {
            if limit.is_some()
                || !self.is_near_ladder_structure(p, None)
                || s.ladder_anchor_pos
                    .is_none_or(|a| (p[0] - a[0]).hypot(p[2] - a[2]) > 1.25)
            {
                self.set_climbing_ladder(sid, false, None);
                return prev;
            }
            limit = Some(1.25);
            p[1] = p[1].clamp(prev[1] - 3.0 * dt, prev[1] + 3.0 * dt);
        } else if let Some(w) = water {
            let exhausted = self
                .session_stamina
                .get(&sid)
                .is_some_and(|st| st.exhausted);
            limit = Some(if exhausted { 0.6 } else { 2.0 });
            p[1] = w.swim_height(prev[1], p[1], exhausted, dt);
        }
        if let Some(max) = limit {
            let dx = p[0] - prev[0];
            let dz = p[2] - prev[2];
            let dist = dx.hypot(dz);
            if dist > max * dt {
                p[0] = prev[0] + dx * max * dt / dist;
                p[2] = prev[2] + dz * max * dt / dist;
            }
        }
        let torso = match sim.stance {
            PlayerStance::Prone | PlayerStance::ProneRaised => 0.55,
            PlayerStance::Crouch | PlayerStance::CrouchRaised => 1.15,
            _ => 1.75,
        };
        if let Some(height) = self
            .static_building_colliders
            .features
            .barrier_crossed(prev, p)
        {
            let st = self.session_stamina.entry(sid).or_default();
            if limit.is_some()
                || height > 1.6
                || st.stamina < StaminaAction::Vault.base_cost()
                || st.exhausted
            {
                return prev;
            }
            // Check overhead clearance on the raised section of the vault.
            let raised = |mut q: [f32; 3]| {
                q[1] += height;
                q
            };
            if self.static_building_colliders.blocks_movement(raised(prev), raised(p), torso) {
                return prev;
            }
            st.consume_action(StaminaAction::Vault);
        } else if !s.climbing_ladder && self.static_building_colliders.blocks_movement(prev, p, torso) {
            return prev;
        }
        p
    }

    pub(super) fn tick_throws(&mut self, now: u64) {
        let terrain = &self.terrain;
        let colliders = &self.static_building_colliders;
        self.throws.retain(|&id, (flight, floor)| {
            if now.saturating_sub(flight.last_ms) < 20 {
                return true;
            }
            let Some(obj) = self.world_runtime.registry().get(id) else {
                return false;
            };
            if obj.parent_net_id.is_some() || !obj.is_active() {
                return false;
            }
            let oid = obj.object_id;
            let landed = flight.advance(
                now,
                |x, z| match terrain {
                    Some(t) => t.height_at(x, z).ok(),
                    None => Some(*floor),
                },
                |a, b| colliders.segment_intersects_static(a, b),
            );
            let pos = flight.position;
            if self
                .world_runtime
                .update_entity_transform(id, pos, None, now)
                .is_err()
            {
                return false;
            }
            self.world_runtime.set_item_location(
                id,
                CreateLocation::Ground {
                    position: pos,
                    quat: quat_from_yaw(0.),
                },
            );
            if let Some(entry) = self.armed_explosives.get_mut(&oid) {
                entry.1 = pos;
            }
            if landed {
                self.creature_ai.alert_noise(pos, 18.0, None);
            }
            !landed
        });
    }
}
