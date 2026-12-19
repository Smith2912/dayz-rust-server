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
    pub(in super::super) fn constrain_step(&mut self, sid: SessionId, mut p: [f32; 3], dt: f32) -> [f32; 3] {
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
        let (streak, last_client) = (s.collider_clamp_streak, s.last_client_pos);
        let mut collider_blocked = false;
        let barrier_hit = self
            .static_building_colliders
            .features
            .barrier_crossed(prev, p)
            .filter(|_| {
                self.static_building_colliders.mesh_count() == 0
                    || self.static_building_colliders.blocks_movement(prev, p, torso)
            });
        if let Some(height) = barrier_hit {
            let st = self.session_stamina.entry(sid).or_default();
            if limit.is_some()
                || height > 1.6
                || st.stamina < StaminaAction::Vault.base_cost()
                || st.exhausted
            {
                collider_blocked = true;
            } else {
                // Check overhead clearance on the raised section of the vault.
                let raised = |mut q: [f32; 3]| {
                    q[1] += height;
                    q
                };
                if self.static_building_colliders.blocks_movement(raised(prev), raised(p), torso) {
                    collider_blocked = true;
                } else {
                    st.consume_action(StaminaAction::Vault);
                }
            }
        } else if !s.climbing_ladder {
            let dy = p[1] - prev[1];
            let step_from = if dy > 0.25 && dy <= 1.8 && (p[0] - prev[0]).hypot(p[2] - prev[2]) <= 1.5 {
                [prev[0], p[1], prev[2]]
            } else {
                prev
            };
            if self.static_building_colliders.blocks_movement(step_from, p, torso) {
                collider_blocked = true;
            }
        }
        if collider_blocked {
            let smooth_from_last = last_client.is_some_and(|lp| {
                (p[0] - lp[0]).hypot(p[2] - lp[2]) <= 2.0 && (p[1] - lp[1]).abs() <= 1.5
            });
            let next_streak = if smooth_from_last {
                streak.saturating_add(1)
            } else {
                1
            };
            if smooth_from_last && next_streak >= 4 {
                // Static building collider diverged from client PhysX across 4 consecutive smooth ticks;
                // accept client trajectory rather than trapping the player behind an invisible wall.
                if let Some(sm) = self.sessions.get_mut(&sid) {
                    sm.collider_clamp_streak = 0;
                    sm.last_client_pos = None;
                }
                return p;
            }
            if let Some(sm) = self.sessions.get_mut(&sid) {
                sm.collider_clamp_streak = next_streak;
                sm.last_client_pos = Some(p);
            }
            return prev;
        }
        if let Some(sm) = self.sessions.get_mut(&sid) {
            sm.collider_clamp_streak = 0;
            sm.last_client_pos = None;
        }
        p
    }

    /// Resolves server/client movement clamp divergence: after 4 consecutive smooth steps within the
    /// valid terrain/building envelope while not climbing or seated, accepts `raw_arr` and clears the
    /// clamp streak so a single collider/validator disagreement cannot permanently freeze a player.
    pub(in super::super) fn try_smooth_clamp_recovery(
        &mut self,
        sid: SessionId,
        uid: &str,
        dpnid_u32: u32,
        pre_streak: u8,
        pre_last_client_pos: Option<[f32; 3]>,
        raw_arr: [f32; 3],
        dt_secs: f32,
    ) -> Option<[f32; 3]> {
        let can_recover_state = self.enforce_mission.player_sim(uid).is_some_and(|sim| {
            sim.is_alive() && !sim.is_unconscious && !sim.is_restrained
        }) && self
            .sessions
            .get(&sid)
            .is_none_or(|s| s.seated_vehicle_oid.is_none());
        let raw_floor_ok = raw_arr.iter().all(|v| v.is_finite())
            && self
                .terrain
                .as_ref()
                .and_then(|tf| tf.sample_surface(raw_arr[0], raw_arr[2]).ok())
                .is_none_or(|s| {
                    !s.height.is_finite()
                        || (raw_arr[1] >= s.height - 0.5
                            && raw_arr[1]
                                <= s.height
                                    + dayz_enforce::player_sim::MAX_BUILDING_FLOOR_ABOVE_TERRAIN_M)
                });
        if !can_recover_state || !raw_floor_ok {
            if let Some(sess_mut) = self.sessions.get_mut(&sid) {
                sess_mut.collider_clamp_streak = 0;
                sess_mut.last_client_pos = None;
            }
            return None;
        }
        let max_smooth_h = (dayz_enforce::player_sim::MAX_SPRINT_SPEED_MPS
            * 1.35
            * dt_secs.max(0.05)
            + 1.25)
            .max(2.0);
        let smooth_from_last = pre_last_client_pos.is_some_and(|lp| {
            (raw_arr[0] - lp[0]).hypot(raw_arr[2] - lp[2]) <= max_smooth_h
                && (raw_arr[1] - lp[1]).abs() <= 2.0
        });
        if smooth_from_last && pre_streak >= 3 {
            self.movement_validator
                .register_player(u64::from(dpnid_u32), raw_arr);
            if let Some(sess_mut) = self.sessions.get_mut(&sid) {
                sess_mut.collider_clamp_streak = 0;
                sess_mut.last_client_pos = None;
            }
            Some(raw_arr)
        } else {
            if let Some(sess_mut) = self.sessions.get_mut(&sid) {
                sess_mut.collider_clamp_streak = if smooth_from_last {
                    pre_streak.saturating_add(1)
                } else {
                    1
                };
                sess_mut.last_client_pos = Some(raw_arr);
            }
            None
        }
    }

    pub(super) fn tick_throws(&mut self, now: u64) {
        let terrain = &self.terrain;
        let colliders = &self.static_building_colliders;
        let rot_flags = &self.item_rotation_flags;
        self.throws.retain(|&id, (flight, floor)| {
            if now.saturating_sub(flight.last_ms) < 20 {
                return true;
            }
            let Some((oid, shape)) = self
                .world_runtime
                .registry()
                .get(id)
                .filter(|obj| obj.parent_net_id.is_none() && obj.is_active())
                .map(|obj| (obj.object_id, obj.shape.clone()))
            else {
                return false;
            };
            let landed = flight.advance(
                now,
                |x, z| match terrain {
                    Some(t) => t.height_at(x, z).ok(),
                    None => Some(*floor),
                },
                |a, b| colliders.segment_intersects_static(a, b),
            );
            let pos = flight.position;
            let (mat_opt, quat) = if landed {
                let flags = rot_flags
                    .get(&shape.to_ascii_lowercase())
                    .copied()
                    .unwrap_or(0);
                let mat = dayz_world::loot_orientation_matrix(0.0, flags, oid);
                let q = dayz_world::wire_codec::quat_from_matrix3(&mat);
                (Some(mat), q)
            } else {
                (None, quat_from_yaw(0.))
            };
            if self
                .world_runtime
                .update_entity_transform(id, pos, mat_opt, now)
                .is_err()
            {
                return false;
            }
            self.world_runtime.set_item_location(
                id,
                CreateLocation::Ground {
                    position: pos,
                    quat,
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
