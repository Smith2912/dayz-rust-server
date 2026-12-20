//! Authoritative M2 combat subsystems: manual-action cycling helpers, magazine
//! load/empty, ammo-box unpacking, FirearmAction(311..=321) dispatch, and
//! proximity combat traps (`BearTrap`, `LandMineTrap`, `TripwireTrap`, `RemoteDetonator`).

use super::*;
use dayz_enforce::combat::{
    AT_WPN_EJECT_BULLET, AT_WPN_UNJAM, FirearmSpec, ammo_compatible_with_magazine,
    ammo_stack_max, loose_ammo_for_magazine, unpack_ammo_box, weapon_compatible_with_ammo,
    weapon_compatible_with_magazine,
};
use dayz_world::wire_codec::ItemNetSyncLayout;
use dayz_world::world_runtime::ItemQuantityState;

/// Arming grace period after placing/activating a combat trap so the placer
/// has time to step clear before proximity triggers become active.
pub(super) const COMBAT_TRAP_ARMING_GRACE_MS: u64 = 2_500;
const BEAR_TRAP_RADIUS_M: f32 = 0.95;
const LAND_MINE_RADIUS_M: f32 = 1.25;
const TRIPWIRE_RADIUS_M: f32 = 1.35;
const REMOTE_DETONATOR_MAX_RANGE_M: f32 = 150.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum CombatTrapKind {
    BearTrap,
    LandMine,
    Tripwire,
}

impl CombatTrapKind {
    pub(super) fn from_classname(classname: &str) -> Option<Self> {
        let low = classname.trim().to_ascii_lowercase();
        if low.contains("snare") || low.contains("fish") {
            return None;
        }
        if low.contains("beartrap") {
            Some(Self::BearTrap)
        } else if low.contains("landmine") {
            Some(Self::LandMine)
        } else if low.contains("tripwire") {
            Some(Self::Tripwire)
        } else {
            None
        }
    }

    pub(super) const fn trigger_radius_m(self) -> f32 {
        match self {
            Self::BearTrap => BEAR_TRAP_RADIUS_M,
            Self::LandMine => LAND_MINE_RADIUS_M,
            Self::Tripwire => TRIPWIRE_RADIUS_M,
        }
    }
}

#[derive(Debug, Clone)]
pub(super) struct ArmedCombatTrap {
    pub object_id: u64,
    pub net_id: NetId,
    pub kind: CombatTrapKind,
    pub owner_oid: u64,
    pub armed: bool,
    pub arm_ready_ms: u64,
    pub attached_explosive_oid: Option<u64>,
}

#[derive(Default, Debug)]
pub(super) struct CombatTrapsState {
    pub traps: HashMap<u64, ArmedCombatTrap>,
    pub deployed_explosives: HashSet<u64>,
    pub detonator_to_explosive: HashMap<u64, u64>,
    pub explosive_to_detonator: HashMap<u64, u64>,
}

impl CombatTrapsState {
    pub(super) fn is_armed(&self, oid: u64) -> bool {
        self.traps.get(&oid).is_some_and(|t| t.armed)
    }

    pub(super) fn is_item_locked(&self, oid: u64) -> bool {
        self.is_armed(oid)
            || self.explosive_to_detonator.contains_key(&oid)
            || self.deployed_explosives.contains(&oid)
    }

    pub(super) fn remove_entity(&mut self, oid: u64) {
        self.traps.remove(&oid);
        self.deployed_explosives.remove(&oid);
        for trap in self.traps.values_mut() {
            if trap.attached_explosive_oid == Some(oid) {
                trap.attached_explosive_oid = None;
            }
        }
        if let Some(exp_oid) = self.detonator_to_explosive.remove(&oid) {
            self.explosive_to_detonator.remove(&exp_oid);
        }
        if let Some(det_oid) = self.explosive_to_detonator.remove(&oid) {
            self.detonator_to_explosive.remove(&det_oid);
        }
    }

    pub(super) fn unpair_explosive(&mut self, exp_oid: u64) {
        self.deployed_explosives.remove(&exp_oid);
        if let Some(det_oid) = self.explosive_to_detonator.remove(&exp_oid) {
            self.detonator_to_explosive.remove(&det_oid);
        }
    }
}

pub(super) fn is_deployable_combat_explosive(classname: &str) -> bool {
    let low = classname.trim().to_ascii_lowercase();
    low.contains("claymore") || low == "plastic_explosive" || low == "improvisedexplosive"
}

pub(super) fn is_tripwire_attachable_explosive(classname: &str) -> bool {
    let low = classname.trim().to_ascii_lowercase();
    is_smoke_item(&low)
        || matches!(
            low.as_str(),
            "m67grenade"
                | "rgd5grenade"
                | "flashgrenade"
                | "claymoremine"
                | "plastic_explosive"
                | "improvisedexplosive"
        )
}

pub(super) fn is_remote_detonator_class(classname: &str) -> bool {
    let low = classname.trim().to_ascii_lowercase();
    low == "remotedetonator" || low == "remotedetonatortrigger"
}

pub(super) fn is_disarm_tool(classname: &str) -> bool {
    let low = classname.trim().to_ascii_lowercase();
    [
        "knife",
        "screwdriver",
        "lockpick",
        "pliers",
        "crowbar",
        "bayonet",
        "machete",
        "hatchet",
        "sickle",
        "wrench",
        "multitool",
    ]
    .iter()
    .any(|kw| low.contains(kw))
}

fn close_3m(a: [f32; 3], b: [f32; 3]) -> bool {
    (a[0] - b[0]).hypot(a[2] - b[2]).hypot(a[1] - b[1]) <= 3.0
}

fn horiz_dist_and_dy(a: [f32; 3], b: [f32; 3]) -> (f32, f32) {
    ((a[0] - b[0]).hypot(a[2] - b[2]), (a[1] - b[1]).abs())
}

impl Stage4Coordinator {
    pub(crate) fn default_ammo_or_mag_capacity(classname: &str) -> u16 {
        let low = classname.trim().to_ascii_lowercase();
        if low.starts_with("ammo_") {
            ammo_stack_max(classname)
        } else {
            Self::default_magazine_capacity_for_classname(classname)
        }
    }

    fn is_firearm_parent(&self, nid: NetId) -> bool {
        self.world_runtime
            .registry()
            .get(nid)
            .and_then(|o| o.parent_net_id)
            .and_then(|p| self.world_runtime.registry().get(p))
            .is_some_and(|p| dayz_world::is_firearm_weapon_class(&p.shape))
    }

    fn cargo_container_capacity(classname: &str) -> usize {
        let low = classname.trim().to_ascii_lowercase();
        if low.contains("holster") || low.contains("sheath") || low.contains("headstrap") {
            return 0;
        }
        if low.contains("backpack")
            || low.contains("alicebag")
            || low.contains("tortillabag")
            || low.contains("taloonbag")
            || low.contains("mountainbag")
            || low.contains("huntingbag")
            || low.contains("assaultbag")
            || low.contains("coyotebag")
            || low.contains("drybag")
            || low.contains("drypack")
            || low.contains("improvisedbag")
            || low.contains("courierbag")
            || low.contains("smershbag")
            || low.contains("briefcase")
            || low.contains("bag")
            || low.contains("seachest")
            || low.contains("woodencrate")
        {
            return 16;
        }
        if low.contains("vest") || low.contains("platecarrier") || low.contains("pouches") {
            return 8;
        }
        if low.contains("jacket")
            || low.contains("shirt")
            || low.contains("coat")
            || low.contains("hoodie")
            || low.contains("sweater")
            || low.contains("raincoat")
            || low.contains("blouse")
            || low.contains("dress")
        {
            return 6;
        }
        if low.contains("pants")
            || low.contains("jeans")
            || low.contains("trousers")
            || low.contains("shorts")
            || low.contains("skirt")
            || low.contains("breeches")
            || low.contains("slacks")
            || low.contains("protectorcase")
            || low.contains("firstaidkit")
            || low.contains("ammobox")
            || low.contains("ammocan")
            || low == "pot"
            || low == "cookingpot"
        {
            return 4;
        }
        0
    }

    fn find_player_cargo_container_oid(&self, session: SessionId) -> Option<u64> {
        let player_nid = self.sessions.get(&session)?.world_net_id?;
        let registry = self.world_runtime.registry();
        for &child_nid in registry.children_of(player_nid) {
            let Some(obj) = registry.get(child_nid) else {
                continue;
            };
            if !obj.is_active()
                || obj.is_destroyed
                || obj.kind != EntityKind::Item
                || self.session_hands_item.get(&session) == Some(&obj.object_id)
                || matches!(
                    self.world_runtime.item_location(child_nid),
                    Some(CreateLocation::Hands { .. })
                )
            {
                continue;
            }
            let cap = Self::cargo_container_capacity(&obj.shape);
            if cap == 0 {
                continue;
            }
            let used = registry
                .children_of(child_nid)
                .iter()
                .filter(|&&gc| {
                    registry.get(gc).is_some_and(|g| g.is_active() && !g.is_destroyed)
                        && matches!(
                            self.world_runtime.item_location(gc),
                            Some(
                                CreateLocation::Cargo { .. } | CreateLocation::ProxyCargo { .. }
                            )
                        )
                })
                .count();
            if used < cap {
                return Some(obj.object_id);
            }
        }
        None
    }

    fn choose_player_drop_or_cargo_wire_loc(
        &self,
        session: SessionId,
        item_oid: u64,
    ) -> Option<WireInventoryLocation> {
        let sess = self.sessions.get(&session)?;
        if let Some(container_oid) = self.find_player_cargo_container_oid(session) {
            Some(WireInventoryLocation::Cargo {
                parent_oid: container_oid,
                item_oid,
                idx: 0,
                row: 0,
                col: 0,
                flip: false,
            })
        } else {
            Some(WireInventoryLocation::Ground {
                item_oid,
                position: sess.spawn_pos,
                dir: quat_from_yaw(sess.spawn_yaw),
            })
        }
    }

    fn spawn_loose_ammo_stack<
        I: DatagramIo,
        N: ControlNotifier,
        A: MissAdmissionPolicy,
        C: ProcessedServices,
    >(
        &mut self,
        server: &mut ServerInputRuntime<I, N, A, C>,
        session: SessionId,
        ammo_cls: &str,
        count: u16,
        loc: CreateLocation,
        health_hp: f32,
        now_ms: u64,
    ) -> Option<(NetId, u64)> {
        let max_stack = ammo_stack_max(ammo_cls).max(count);
        let (pos, orient) = match &loc {
            CreateLocation::Ground { position, quat } => {
                (*position, dayz_world::wire_codec::matrix3_from_quat(*quat))
            }
            _ => {
                let s = self.sessions.get(&session)?;
                (s.spawn_pos, yaw_to_mat3(s.spawn_yaw))
            }
        };
        let nid = self
            .world_runtime
            .spawn_world_object(
                NetworkObjectSpec {
                    kind: EntityKind::Item,
                    shape: ammo_cls.to_owned(),
                    position: pos,
                    orientation: orient,
                    scale: 1.0,
                    parent_net_id: None,
                    local: false,
                    initial_flags: 0,
                },
                now_ms,
            )
            .ok()?;
        let oid = self.world_runtime.registry().get(nid)?.object_id;
        self.item_health.insert(nid, health_hp);
        if health_hp < 99.9 {
            let (lvl, ruined) = dayz_enforce::combat::health_level_0_to_4(health_hp, 100.0);
            let _ = self.world_runtime.set_entity_health(nid, lvl, ruined, now_ms);
        }
        self.world_runtime.set_item_wetness(nid, 0.0);
        self.world_runtime.register_item_quantity(
            nid,
            ItemQuantityState::with_layout(
                f32::from(count),
                0.0,
                f32::from(max_stack),
                ItemNetSyncLayout::InventoryBase,
            ),
        );
        self.magazine_ammo.insert(nid, count);
        if let Some(bullet) =
            dayz_world::replication_wire::bullet_classname_for_magazine_or_ammo(ammo_cls)
        {
            let _ = self.world_runtime.set_magazine_ammo_sync(
                nid,
                count,
                bullet,
                ((100.0 - health_hp) / 100.0).clamp(0.0, 1.0),
                now_ms,
            );
        }
        match &loc {
            CreateLocation::Ground { position, .. } => {
                self.gameplay_rpc.register_ground_item(GroundItemEntry {
                    object_net_id: nid.raw(),
                    classname: ammo_cls.to_owned(),
                    position: Vec3::new(position[0], position[1], position[2]),
                    health01: (health_hp / 100.0).clamp(0.0, 1.0),
                });
                self.persist_weapon_or_mag_state(nid);
            }
            _ => {
                if let Ok(pkt) = self.world_runtime.move_inventory_item(nid, loc, now_ms) {
                    self.broadcast_bubble_reliable_for_net_id(server, nid, Some(session), &pkt);
                }
            }
        }
        Some((nid, oid))
    }

    fn despawn_inventory_or_world_item<
        I: DatagramIo,
        N: ControlNotifier,
        A: MissAdmissionPolicy,
        C: ProcessedServices,
    >(
        &mut self,
        server: &mut ServerInputRuntime<I, N, A, C>,
        session: SessionId,
        nid: NetId,
        oid: u64,
    ) {
        if self.session_hands_item.get(&session) == Some(&oid) {
            self.session_hands_item.remove(&session);
        }
        if let Ok(sj_del) =
            ReplicationMessage::SyncJuncture(SyncJunctureMsg::delete_item(oid)).encode_framed()
        {
            let _ = server.send_reliable_game_message(session, &sj_del);
        }
        self.despawn_and_broadcast_delete(server, nid, Some(session));
        self.forget_ce_item(nid);
    }

    pub(super) fn validate_m2_action(
        &mut self,
        session: SessionId,
        action_id: i32,
        kind: ResolvedActionKind,
        main_item_oid: Option<u64>,
        target_oid: Option<u64>,
        hit: Option<[f32; 3]>,
    ) -> bool {
        if !self.can_act_in_combat(session) {
            return false;
        }
        match kind {
            ResolvedActionKind::UnpackBox => {
                let Some(oid) = main_item_oid.filter(|&o| o != 0) else {
                    return false;
                };
                let Some((_, cls)) = self.accessible(session, oid) else {
                    return false;
                };
                !self.field_item_blocked(oid, self.sessions[&session].spawn_pos)
                    && unpack_ammo_box(&cls).is_some()
            }
            ResolvedActionKind::LoadMagazine => {
                self.resolve_load_magazine_pair(session, main_item_oid, target_oid)
                    .is_some()
            }
            ResolvedActionKind::EmptyMagazine => {
                let Some(oid) = main_item_oid.filter(|&o| o != 0) else {
                    return false;
                };
                let Some((nid, cls)) = self.accessible(session, oid) else {
                    return false;
                };
                let low = cls.to_ascii_lowercase();
                (low.starts_with("mag_") || low.starts_with("clip_"))
                    && !self.is_firearm_parent(nid)
                    && self.magazine_count(nid, &cls) > 0
                    && loose_ammo_for_magazine(&cls).is_some()
            }
            ResolvedActionKind::FirearmAction => self.held_firearm(session).is_some()
                || (action_id == 314
                    && self
                        .session_hands_item
                        .get(&session)
                        .and_then(|&oid| self.world_runtime.registry().get_by_object_id(oid))
                        .is_some_and(|o| {
                            let l = o.shape.to_ascii_lowercase();
                            l.starts_with("mag_") || l.starts_with("clip_")
                        })),
            ResolvedActionKind::CombatTrapAction => {
                self.validate_combat_trap_action(session, action_id, main_item_oid, target_oid, hit)
            }
            _ => true,
        }
    }

    pub(super) fn resolve_load_magazine_pair(
        &self,
        session: SessionId,
        main_item_oid: Option<u64>,
        target_oid: Option<u64>,
    ) -> Option<(NetId, u64, String, NetId, u64, String)> {
        let a_oid = main_item_oid
            .filter(|&o| o != 0)
            .or_else(|| self.session_hands_item.get(&session).copied())?;
        let (a_nid, a_cls) = self.accessible(session, a_oid)?;
        let a_low = a_cls.to_ascii_lowercase();
        let is_mag = |l: &str| l.starts_with("mag_") || l.starts_with("clip_");
        let is_ammo = |l: &str| l.starts_with("ammo_");

        let ((mag_nid, mag_oid, mag_cls), (ammo_nid, ammo_oid, ammo_cls)) =
            if let Some(b_oid) = target_oid.filter(|&o| o != 0) {
                if a_oid == b_oid {
                    return None;
                }
                let (b_nid, b_cls) = self.accessible(session, b_oid)?;
                let b_low = b_cls.to_ascii_lowercase();
                if is_mag(&a_low) && is_ammo(&b_low) {
                    ((a_nid, a_oid, a_cls), (b_nid, b_oid, b_cls))
                } else if is_mag(&b_low) && is_ammo(&a_low) {
                    ((b_nid, b_oid, b_cls), (a_nid, a_oid, a_cls))
                } else {
                    return None;
                }
            } else {
                // Retail `ActionLoadMagazineQuick(314)` has `HasTarget() == false` and pulls
                // compatible loose ammunition from the player's inventory (`GetPreparedMagazine()`).
                if !is_mag(&a_low) || self.is_firearm_parent(a_nid) {
                    return None;
                }
                let player_oid = self.sessions.get(&session)?.world_object_id?;
                let player_nid = self
                    .world_runtime
                    .registry()
                    .get_by_object_id(player_oid)?
                    .net_id;
                let mut stack = vec![player_nid];
                let mut found_ammo: Option<(NetId, u64, String)> = None;
                while let Some(cur) = stack.pop() {
                    for &child_nid in self.world_runtime.registry().children_of(cur) {
                        let Some(obj) = self.world_runtime.registry().get(child_nid) else {
                            continue;
                        };
                        if !obj.is_active() || obj.is_destroyed {
                            continue;
                        }
                        if obj.kind == EntityKind::Item {
                            let low = obj.shape.to_ascii_lowercase();
                            if is_ammo(&low)
                                && ammo_compatible_with_magazine(&obj.shape, &a_cls)
                                && self.magazine_count(child_nid, &obj.shape) > 0
                            {
                                found_ammo = Some((child_nid, obj.object_id, obj.shape.clone()));
                                break;
                            }
                        }
                        stack.push(child_nid);
                    }
                    if found_ammo.is_some() {
                        break;
                    }
                }
                ((a_nid, a_oid, a_cls), found_ammo?)
            };
        if self.is_firearm_parent(mag_nid) {
            return None;
        }
        if !ammo_compatible_with_magazine(&ammo_cls, &mag_cls) {
            return None;
        }
        let cap = Self::default_magazine_capacity_for_classname(&mag_cls);
        let cur = self.magazine_count(mag_nid, &mag_cls);
        let avail = self.magazine_count(ammo_nid, &ammo_cls);
        if cur >= cap || avail == 0 {
            return None;
        }
        Some((mag_nid, mag_oid, mag_cls, ammo_nid, ammo_oid, ammo_cls))
    }

    pub(super) fn execute_unpack_box<
        I: DatagramIo,
        N: ControlNotifier,
        A: MissAdmissionPolicy,
        C: ProcessedServices,
    >(
        &mut self,
        server: &mut ServerInputRuntime<I, N, A, C>,
        session: SessionId,
        main_item_oid: Option<u64>,
        now_ms: u64,
    ) -> &'static str {
        let Some(box_oid) = main_item_oid
            .filter(|&o| o != 0)
            .or_else(|| self.session_hands_item.get(&session).copied())
        else {
            return "unpack_box_missing";
        };
        let Some((box_nid, box_cls)) = self.accessible(session, box_oid) else {
            return "unpack_box_inaccessible";
        };
        let Some(contents) = unpack_ammo_box(&box_cls) else {
            return "unpack_box_invalid";
        };
        let Some((player_oid, player_pos, player_yaw)) = self
            .sessions
            .get(&session)
            .and_then(|s| Some((s.world_object_id?, s.spawn_pos, s.spawn_yaw)))
        else {
            return "unpack_box_no_player";
        };
        let box_obj = match self.world_runtime.registry().get(box_nid).cloned() {
            Some(o) => o,
            None => return "unpack_box_missing",
        };
        let box_hp = self.item_health.get(&box_nid).copied().unwrap_or(100.0);
        let was_in_hands = self.session_hands_item.get(&session) == Some(&box_oid)
            || matches!(
                self.world_runtime.item_location(box_nid),
                Some(CreateLocation::Hands { .. })
            );
        let old_loc = self.world_runtime.item_location(box_nid).cloned();
        let in_player_inv = self
            .root_entity_of(box_nid)
            .is_some_and(|(_, kind, _)| kind == EntityKind::DayZPlayer);

        self.despawn_inventory_or_world_item(server, session, box_nid, box_oid);

        let dest_loc = if was_in_hands {
            CreateLocation::Hands {
                parent_net_id: player_oid,
            }
        } else if let Some(loc) = old_loc.filter(|l| {
            matches!(
                l,
                CreateLocation::Cargo { .. }
                    | CreateLocation::ProxyCargo { .. }
                    | CreateLocation::Attachment { .. }
            )
        }) {
            loc
        } else {
            let ground_pos = if box_obj.parent_net_id.is_none() {
                box_obj.position
            } else {
                player_pos
            };
            let (_, quat) = self.ground_drop_orientation(
                contents.ammo_classname,
                player_yaw,
                box_oid ^ now_ms,
            );
            CreateLocation::Ground {
                position: ground_pos,
                quat,
            }
        };

        let is_ammo = contents
            .ammo_classname
            .to_ascii_lowercase()
            .starts_with("ammo_");
        let spawn_res = if is_ammo {
            self.spawn_loose_ammo_stack(
                server,
                session,
                contents.ammo_classname,
                contents.count,
                dest_loc.clone(),
                box_hp,
                now_ms,
            )
        } else {
            let (pos, orient) = match &dest_loc {
                CreateLocation::Ground { position, quat } => {
                    (*position, dayz_world::wire_codec::matrix3_from_quat(*quat))
                }
                _ => (player_pos, yaw_to_mat3(player_yaw)),
            };
            let Ok(nid) = self.world_runtime.spawn_world_object(
                NetworkObjectSpec {
                    kind: EntityKind::Item,
                    shape: contents.ammo_classname.to_owned(),
                    position: pos,
                    orientation: orient,
                    scale: 1.0,
                    parent_net_id: None,
                    local: false,
                    initial_flags: 0,
                },
                now_ms,
            ) else {
                return "unpack_box_spawn_failed";
            };
            let oid = self
                .world_runtime
                .registry()
                .get(nid)
                .map(|o| o.object_id)
                .unwrap_or(0);
            if let Some(mut q_state) = default_item_quantity_for_classname(contents.ammo_classname) {
                q_state.quantity = f32::from(contents.count).clamp(q_state.quantity_min, q_state.quantity_max);
                self.world_runtime.register_item_quantity(nid, q_state);
            }
            if matches!(dest_loc, CreateLocation::Ground { .. }) {
                self.gameplay_rpc.register_ground_item(GroundItemEntry {
                    object_net_id: nid.raw(),
                    classname: contents.ammo_classname.to_owned(),
                    position: Vec3::new(pos[0], pos[1], pos[2]),
                    health01: (box_hp / 100.0).clamp(0.0, 1.0),
                });
            } else if let Ok(pkt) = self.world_runtime.move_inventory_item(nid, dest_loc.clone(), now_ms) {
                self.broadcast_bubble_reliable_for_net_id(server, nid, Some(session), &pkt);
            }
            Some((nid, oid))
        };

        let Some((_, new_oid)) = spawn_res else {
            return "unpack_box_spawn_failed";
        };
        if was_in_hands && new_oid != 0 {
            self.session_hands_item.insert(session, new_oid);
        }
        if in_player_inv || was_in_hands {
            self.mark_inventory_dirty(session);
        }
        self.force_replication_refresh = true;
        self.db_dirty = true;
        "box_unpacked"
    }

    pub(super) fn execute_load_magazine<
        I: DatagramIo,
        N: ControlNotifier,
        A: MissAdmissionPolicy,
        C: ProcessedServices,
    >(
        &mut self,
        server: &mut ServerInputRuntime<I, N, A, C>,
        session: SessionId,
        main_item_oid: Option<u64>,
        target_oid: Option<u64>,
        now_ms: u64,
    ) -> &'static str {
        self.execute_load_magazine_rounds(server, session, main_item_oid, target_oid, None, now_ms)
    }

    pub(super) fn execute_load_magazine_rounds<
        I: DatagramIo,
        N: ControlNotifier,
        A: MissAdmissionPolicy,
        C: ProcessedServices,
    >(
        &mut self,
        server: &mut ServerInputRuntime<I, N, A, C>,
        session: SessionId,
        main_item_oid: Option<u64>,
        target_oid: Option<u64>,
        max_rounds: Option<u16>,
        now_ms: u64,
    ) -> &'static str {
        let Some((mag_nid, _, mag_cls, ammo_nid, ammo_oid, ammo_cls)) =
            self.resolve_load_magazine_pair(session, main_item_oid, target_oid)
        else {
            return "load_magazine_rejected";
        };
        let cap = Self::default_magazine_capacity_for_classname(&mag_cls);
        let cur = self.magazine_count(mag_nid, &mag_cls).min(cap);
        let avail = self.magazine_count(ammo_nid, &ammo_cls);
        let mut transfer = cap.saturating_sub(cur).min(avail);
        if let Some(limit) = max_rounds {
            transfer = transfer.min(limit);
        }
        if transfer == 0 {
            return "load_magazine_rejected";
        }
        let new_mag = cur + transfer;
        let new_ammo = avail - transfer;

        self.magazine_ammo.insert(mag_nid, new_mag);
        self.sync_magazine_quantity_if_tracked(server, session, mag_nid, new_mag, now_ms);
        self.persist_weapon_or_mag_state(mag_nid);

        if new_ammo == 0 {
            self.despawn_inventory_or_world_item(server, session, ammo_nid, ammo_oid);
        } else {
            self.magazine_ammo.insert(ammo_nid, new_ammo);
            self.sync_magazine_quantity_if_tracked(server, session, ammo_nid, new_ammo, now_ms);
            self.persist_weapon_or_mag_state(ammo_nid);
        }

        self.mark_inventory_dirty(session);
        self.force_replication_refresh = true;
        self.db_dirty = true;
        "magazine_loaded"
    }

    pub(super) fn execute_empty_magazine<
        I: DatagramIo,
        N: ControlNotifier,
        A: MissAdmissionPolicy,
        C: ProcessedServices,
    >(
        &mut self,
        server: &mut ServerInputRuntime<I, N, A, C>,
        session: SessionId,
        main_item_oid: Option<u64>,
        now_ms: u64,
    ) -> &'static str {
        let Some(mag_oid) = main_item_oid
            .filter(|&o| o != 0)
            .or_else(|| self.session_hands_item.get(&session).copied())
        else {
            return "empty_magazine_missing";
        };
        let Some((mag_nid, mag_cls)) = self.accessible(session, mag_oid) else {
            return "empty_magazine_inaccessible";
        };
        let mag_low = mag_cls.to_ascii_lowercase();
        if !(mag_low.starts_with("mag_") || mag_low.starts_with("clip_"))
            || self.is_firearm_parent(mag_nid)
        {
            return "empty_magazine_invalid";
        }
        let cur = self.magazine_count(mag_nid, &mag_cls);
        if cur == 0 {
            return "empty_magazine_empty";
        }
        let Some(ammo_cls) = loose_ammo_for_magazine(&mag_cls) else {
            return "empty_magazine_invalid";
        };
        let max_stack = ammo_stack_max(ammo_cls);
        let mag_hp = self.item_health.get(&mag_nid).copied().unwrap_or(100.0);

        self.magazine_ammo.insert(mag_nid, 0);
        self.sync_magazine_quantity_if_tracked(server, session, mag_nid, 0, now_ms);
        self.persist_weapon_or_mag_state(mag_nid);

        let mut remaining = cur;
        if let Some(player_nid) = self.sessions.get(&session).and_then(|s| s.world_net_id) {
            let inv_children = self
                .world_runtime
                .collect_children_bfs(player_nid, MAX_INVENTORY_ITEMS);
            for stack_nid in inv_children {
                if remaining == 0 {
                    break;
                }
                let Some(obj) = self.world_runtime.registry().get(stack_nid).cloned() else {
                    continue;
                };
                if !obj.is_active()
                    || obj.is_destroyed
                    || !obj.shape.eq_ignore_ascii_case(ammo_cls)
                {
                    continue;
                }
                let stack_cur = self.magazine_count(stack_nid, &obj.shape);
                let space = max_stack.saturating_sub(stack_cur);
                if space == 0 {
                    continue;
                }
                let add = remaining.min(space);
                let next = stack_cur + add;
                remaining -= add;
                self.magazine_ammo.insert(stack_nid, next);
                self.sync_magazine_quantity_if_tracked(server, session, stack_nid, next, now_ms);
            }
        }

        let (player_pos, player_yaw) = self
            .sessions
            .get(&session)
            .map(|s| (s.spawn_pos, s.spawn_yaw))
            .unwrap_or(([0.0; 3], 0.0));
        let mut stack_idx = 0u16;
        while remaining > 0 {
            let chunk = remaining.min(max_stack);
            remaining -= chunk;
            let container_oid = self.find_player_cargo_container_oid(session);
            let loc = if let Some(c_oid) = container_oid {
                CreateLocation::Cargo {
                    parent_net_id: c_oid,
                    cargo_idx: 0,
                    row: 0,
                    col: 0,
                    flip: false,
                }
            } else {
                let offset = f32::from(stack_idx) * 0.15;
                let pos = [player_pos[0] + offset, player_pos[1], player_pos[2]];
                let (_, quat) = self.ground_drop_orientation(ammo_cls, player_yaw, mag_oid ^ now_ms ^ u64::from(stack_idx));
                CreateLocation::Ground {
                    position: pos,
                    quat,
                }
            };
            let _ = self.spawn_loose_ammo_stack(
                server,
                session,
                ammo_cls,
                chunk,
                loc,
                mag_hp,
                now_ms,
            );
            stack_idx = stack_idx.saturating_add(1);
        }

        self.mark_inventory_dirty(session);
        self.force_replication_refresh = true;
        self.db_dirty = true;
        "magazine_emptied"
    }

    fn find_compatible_inventory_mag(&self, session: SessionId, weapon_cls: &str) -> Option<u64> {
        let player_nid = self.sessions.get(&session)?.world_net_id?;
        let children = self
            .world_runtime
            .collect_children_bfs(player_nid, MAX_INVENTORY_ITEMS);
        let mut best: Option<(u64, u16)> = None;
        for nid in children {
            let Some(obj) = self.world_runtime.registry().get(nid) else {
                continue;
            };
            if !obj.is_active()
                || obj.is_destroyed
                || self.is_firearm_parent(nid)
                || !weapon_compatible_with_magazine(weapon_cls, &obj.shape)
            {
                continue;
            }
            let cnt = self.magazine_count(nid, &obj.shape);
            if best.is_none_or(|(_, best_cnt)| cnt > best_cnt) {
                best = Some((obj.object_id, cnt));
            }
        }
        best.map(|(oid, _)| oid)
    }

    fn find_compatible_inventory_ammo_for_weapon(
        &self,
        session: SessionId,
        weapon_cls: &str,
    ) -> Option<u64> {
        let player_nid = self.sessions.get(&session)?.world_net_id?;
        let children = self
            .world_runtime
            .collect_children_bfs(player_nid, MAX_INVENTORY_ITEMS);
        for nid in children {
            let Some(obj) = self.world_runtime.registry().get(nid) else {
                continue;
            };
            if !obj.is_active()
                || obj.is_destroyed
                || !obj.shape.to_ascii_lowercase().starts_with("ammo_")
                || !weapon_compatible_with_ammo(weapon_cls, &obj.shape)
            {
                continue;
            }
            if self.magazine_count(nid, &obj.shape) > 0 {
                return Some(obj.object_id);
            }
        }
        None
    }

    fn find_compatible_inventory_ammo_for_mag(
        &self,
        session: SessionId,
        mag_cls: &str,
    ) -> Option<u64> {
        let player_nid = self.sessions.get(&session)?.world_net_id?;
        let children = self
            .world_runtime
            .collect_children_bfs(player_nid, MAX_INVENTORY_ITEMS);
        for nid in children {
            let Some(obj) = self.world_runtime.registry().get(nid) else {
                continue;
            };
            if !obj.is_active()
                || obj.is_destroyed
                || !obj.shape.to_ascii_lowercase().starts_with("ammo_")
                || !ammo_compatible_with_magazine(&obj.shape, mag_cls)
            {
                continue;
            }
            if self.magazine_count(nid, &obj.shape) > 0 {
                return Some(obj.object_id);
            }
        }
        None
    }

    pub(super) fn execute_firearm_standard_action<
        I: DatagramIo,
        N: ControlNotifier,
        A: MissAdmissionPolicy,
        C: ProcessedServices,
    >(
        &mut self,
        server: &mut ServerInputRuntime<I, N, A, C>,
        session: SessionId,
        action_id: i32,
        target_oid: Option<u64>,
        now_ms: u64,
    ) -> &'static str {
        if action_id == 314 && self.held_firearm(session).is_none() {
            if let Some(mag_oid) = self.session_hands_item.get(&session).copied()
                && let Some(mag_cls) = self
                    .world_runtime
                    .registry()
                    .get_by_object_id(mag_oid)
                    .map(|o| o.shape.clone())
                && let Some(ammo_oid) = self.find_compatible_inventory_ammo_for_mag(session, &mag_cls)
            {
                return self.execute_load_magazine(
                    server,
                    session,
                    Some(mag_oid),
                    Some(ammo_oid),
                    now_ms,
                );
            }
            return "firearm_action_rejected";
        }

        let Some((_, weapon_nid, weapon_cls)) = self.held_firearm(session) else {
            return "firearm_action_rejected";
        };
        let previous_mag = self.attached_magazine(weapon_nid).map(|(_, oid, _)| oid);
        let outcome = match action_id {
            // 311: FirearmActionAttachMagazine, 315: FirearmActionAttachMagazineQuick
            311 | 315 => {
                let mag_oid = target_oid
                    .filter(|&o| o != 0)
                    .or_else(|| self.find_compatible_inventory_mag(session, &weapon_cls));
                let Some(mag_oid) = mag_oid else {
                    return "firearm_action_rejected";
                };
                if let Some(prev_oid) = previous_mag {
                    let swap_loc = self.choose_player_drop_or_cargo_wire_loc(session, prev_oid);
                    self.try_weapon_action(
                        server,
                        session,
                        AT_WPN_SWAP_MAGAZINE,
                        Some(mag_oid),
                        swap_loc.as_ref(),
                        now_ms,
                    )
                } else {
                    self.try_weapon_action(
                        server,
                        session,
                        AT_WPN_ATTACH_MAGAZINE,
                        Some(mag_oid),
                        None,
                        now_ms,
                    )
                }
            }
            // 314: ActionLoadMagazineQuick (on firearm in hands)
            314 => {
                if FirearmSpec::from_classname(&weapon_cls).internal_mag_capacity > 0 {
                    let Some(ammo_oid) =
                        self.find_compatible_inventory_ammo_for_weapon(session, &weapon_cls)
                    else {
                        return "firearm_action_rejected";
                    };
                    self.try_weapon_action(
                        server,
                        session,
                        AT_WPN_LOAD_MULTI_BULLETS_START,
                        Some(ammo_oid),
                        None,
                        now_ms,
                    )
                } else {
                    let Some(mag_oid) = self.find_compatible_inventory_mag(session, &weapon_cls)
                    else {
                        return "firearm_action_rejected";
                    };
                    if let Some(prev_oid) = previous_mag {
                        let swap_loc =
                            self.choose_player_drop_or_cargo_wire_loc(session, prev_oid);
                        self.try_weapon_action(
                            server,
                            session,
                            AT_WPN_SWAP_MAGAZINE,
                            Some(mag_oid),
                            swap_loc.as_ref(),
                            now_ms,
                        )
                    } else {
                        self.try_weapon_action(
                            server,
                            session,
                            AT_WPN_ATTACH_MAGAZINE,
                            Some(mag_oid),
                            None,
                            now_ms,
                        )
                    }
                }
            }
            // 312/320/321: FirearmActionLoadMultiBullet*
            312 | 320 | 321 => {
                let ammo_oid = target_oid
                    .filter(|&o| o != 0)
                    .or_else(|| self.find_compatible_inventory_ammo_for_weapon(session, &weapon_cls));
                let Some(ammo_oid) = ammo_oid else {
                    return "firearm_action_rejected";
                };
                self.try_weapon_action(
                    server,
                    session,
                    AT_WPN_LOAD_MULTI_BULLETS_START,
                    Some(ammo_oid),
                    None,
                    now_ms,
                )
            }
            // 313/319: FirearmActionLoadBullet*
            313 | 319 => {
                let ammo_oid = target_oid
                    .filter(|&o| o != 0)
                    .or_else(|| self.find_compatible_inventory_ammo_for_weapon(session, &weapon_cls));
                let Some(ammo_oid) = ammo_oid else {
                    return "firearm_action_rejected";
                };
                self.try_weapon_action(
                    server,
                    session,
                    AT_WPN_LOAD_BULLET,
                    Some(ammo_oid),
                    None,
                    now_ms,
                )
            }
            // 316: FirearmActionMechanicManipulate
            316 => self.try_weapon_action(server, session, AT_WPN_EJECT_BULLET, None, None, now_ms),
            // 317: FirearmActionUnjam
            317 => self.try_weapon_action(server, session, AT_WPN_UNJAM, None, None, now_ms),
            // 318: FirearmActionDetachMagazine
            318 => {
                let Some(prev_oid) = previous_mag else {
                    return "firearm_action_rejected";
                };
                let dest_loc = self.choose_player_drop_or_cargo_wire_loc(session, prev_oid);
                self.try_weapon_action(
                    server,
                    session,
                    AT_WPN_DETACH_MAGAZINE,
                    None,
                    dest_loc.as_ref(),
                    now_ms,
                )
            }
            _ => None,
        };
        if let Some(jam_chance) = outcome {
            if let Ok(jam_junc) = SyncJunctureMsg::weapon_jam_chance(jam_chance)
                && let Ok(jam_pkt) = ReplicationMessage::SyncJuncture(jam_junc).encode_framed()
            {
                let _ = server.send_reliable_game_message(session, &jam_pkt);
            }
            self.mark_inventory_dirty(session);
            self.db_dirty = true;
            "firearm_action_applied"
        } else {
            "firearm_action_rejected"
        }
    }

    pub(super) fn validate_combat_trap_action(
        &self,
        session: SessionId,
        action_id: i32,
        main_item_oid: Option<u64>,
        target_oid: Option<u64>,
        hit: Option<[f32; 3]>,
    ) -> bool {
        let Some(p) = self.sessions.get(&session).map(|s| s.spawn_pos) else {
            return false;
        };
        if let Some(h) = hit.filter(|&v| v != [0.0; 3])
            && !close_3m(p, h)
        {
            return false;
        }
        let oid = main_item_oid.unwrap_or(0);
        let toid = target_oid.unwrap_or(0);
        match action_id {
            79 | 80 | 81 => {
                let Some((_, cls)) = self.accessible(session, oid) else {
                    return false;
                };
                (CombatTrapKind::from_classname(&cls).is_some()
                    || is_deployable_combat_explosive(&cls))
                    && !self.combat_traps.is_item_locked(oid)
                    && !self.field.locked(oid)
            }
            193 => {
                let Some((nid, cls)) = self.accessible(session, toid) else {
                    return false;
                };
                CombatTrapKind::from_classname(&cls).is_some()
                    && self
                        .world_runtime
                        .registry()
                        .get(nid)
                        .is_some_and(|o| o.parent_net_id.is_none())
                    && !self.combat_traps.is_armed(toid)
            }
            24 | 25 | 26 | 326 => {
                if oid == toid {
                    return false;
                }
                let Some((_, item_cls)) = self.accessible(session, oid) else {
                    return false;
                };
                let Some((trap_nid, trap_cls)) = self.accessible(session, toid) else {
                    return false;
                };
                is_tripwire_attachable_explosive(&item_cls)
                    && CombatTrapKind::from_classname(&trap_cls) == Some(CombatTrapKind::Tripwire)
                    && self
                        .world_runtime
                        .registry()
                        .get(trap_nid)
                        .is_some_and(|o| o.parent_net_id.is_none())
                    && self
                        .combat_traps
                        .traps
                        .get(&toid)
                        .is_none_or(|t| t.attached_explosive_oid.is_none())
            }
            41 => {
                oid != toid
                    && self.accessible(session, oid).is_some()
                    && self.accessible(session, toid).is_some_and(|(_, cls)| {
                        CombatTrapKind::from_classname(&cls) == Some(CombatTrapKind::BearTrap)
                            && self.combat_traps.is_armed(toid)
                    })
            }
            42 => {
                oid != toid
                    && self
                        .accessible(session, oid)
                        .is_some_and(|(_, tool)| is_disarm_tool(&tool))
                    && self.accessible(session, toid).is_some_and(|(_, cls)| {
                        CombatTrapKind::from_classname(&cls).is_some()
                            && self.combat_traps.is_armed(toid)
                    })
            }
            235 => {
                oid != toid
                    && self
                        .accessible(session, oid)
                        .is_some_and(|(_, cls)| is_remote_detonator_class(&cls))
                    && self.accessible(session, toid).is_some_and(|(nid, cls)| {
                        is_deployable_combat_explosive(&cls)
                            && self
                                .world_runtime
                                .registry()
                                .get(nid)
                                .is_some_and(|o| o.parent_net_id.is_none())
                            && self
                                .combat_traps
                                .explosive_to_detonator
                                .get(&toid)
                                .is_none_or(|&d| d == oid)
                    })
            }
            58 => {
                let Some((_, cls)) = self.accessible(session, oid) else {
                    return false;
                };
                if !is_remote_detonator_class(&cls) {
                    return false;
                }
                let Some(&exp_oid) = self.combat_traps.detonator_to_explosive.get(&oid) else {
                    return false;
                };
                let Some(exp_obj) = self.world_runtime.registry().get_by_object_id(exp_oid) else {
                    return false;
                };
                exp_obj.is_active()
                    && !exp_obj.is_destroyed
                    && (exp_obj.position[0] - p[0])
                        .hypot(exp_obj.position[2] - p[2])
                        .hypot(exp_obj.position[1] - p[1])
                        <= REMOTE_DETONATOR_MAX_RANGE_M
            }
            60 => {
                oid != toid
                    && self
                        .accessible(session, oid)
                        .is_some_and(|(_, cls)| is_remote_detonator_class(&cls))
                    && self.accessible(session, toid).is_some()
                    && self.combat_traps.detonator_to_explosive.get(&oid) == Some(&toid)
            }
            61 => {
                oid != toid
                    && self
                        .accessible(session, oid)
                        .is_some_and(|(_, cls)| is_remote_detonator_class(&cls))
                    && self.accessible(session, toid).is_some_and(|(_, cls)| {
                        is_deployable_combat_explosive(&cls)
                            || CombatTrapKind::from_classname(&cls) == Some(CombatTrapKind::LandMine)
                            || self.armed_explosives.contains_key(&toid)
                            || self.combat_traps.explosive_to_detonator.contains_key(&toid)
                    })
            }
            _ => false,
        }
    }

    fn relocate_combat_item<
        I: DatagramIo,
        N: ControlNotifier,
        A: MissAdmissionPolicy,
        C: ProcessedServices,
    >(
        &mut self,
        server: &mut ServerInputRuntime<I, N, A, C>,
        sid: SessionId,
        nid: NetId,
        loc: CreateLocation,
        now: u64,
    ) -> Option<()> {
        let oid = self.world_runtime.registry().get(nid)?.object_id;
        let pkt = self.world_runtime.move_inventory_item(nid, loc, now).ok()?;
        if self.session_hands_item.get(&sid) == Some(&oid) {
            self.session_hands_item.remove(&sid);
        }
        self.broadcast_bubble_reliable_for_net_id(server, nid, Some(sid), &pkt);
        self.force_replication_refresh = true;
        Some(())
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn execute_combat_trap_action<
        I: DatagramIo,
        N: ControlNotifier,
        A: MissAdmissionPolicy,
        C: ProcessedServices,
    >(
        &mut self,
        server: &mut ServerInputRuntime<I, N, A, C>,
        session: SessionId,
        action_id: i32,
        main_item_oid: Option<u64>,
        target_oid: Option<u64>,
        hit: Option<[f32; 3]>,
        component_idx: Option<i32>,
        now_ms: u64,
        journal: Option<&Journal>,
    ) -> &'static str {
        let Some((actor_oid, p, yaw)) = self
            .sessions
            .get(&session)
            .and_then(|s| Some((s.world_object_id?, s.spawn_pos, s.spawn_yaw)))
        else {
            return "combat_trap_rejected";
        };
        let oid = main_item_oid.unwrap_or(0);
        let toid = target_oid.unwrap_or(0);
        let ahead = [p[0] + yaw.sin(), p[1], p[2] + yaw.cos()];
        match action_id {
            79 | 80 | 81 => {
                let Some((nid, cls)) = self.accessible(session, oid) else {
                    return "combat_trap_rejected";
                };
                let raw_pos = hit.filter(|&h| h != [0.0; 3] && close_3m(p, h)).unwrap_or(ahead);
                let pos = self.snap_pos_to_terrain(raw_pos[0], p[1], raw_pos[2]);
                if !close_3m(p, pos) {
                    return "combat_trap_rejected";
                }
                if self
                    .relocate_combat_item(
                        server,
                        session,
                        nid,
                        CreateLocation::Ground {
                            position: pos,
                            quat: quat_from_yaw(yaw),
                        },
                        now_ms,
                    )
                    .is_none()
                {
                    return "combat_trap_rejected";
                }
                let orig_cls = self
                    .world_runtime
                    .registry()
                    .get(nid)
                    .map(|o| o.shape.clone())
                    .unwrap_or_else(|| cls.clone());
                let hp = self.item_health.get(&nid).copied().unwrap_or(100.0);
                self.gameplay_rpc.register_ground_item(GroundItemEntry {
                    object_net_id: nid.raw(),
                    classname: orig_cls.clone(),
                    position: Vec3::new(pos[0], pos[1], pos[2]),
                    health01: hp / 100.0,
                });
                if let Some(store) = self.world_store.as_mut() {
                    let saved_id = *self.ce_persisted_ids.entry(nid).or_insert(oid);
                    let _ = store.upsert(PersistedWorldObject {
                        object_id: saved_id,
                        kind: WorldObjectKind::DynamicLoot,
                        classname: orig_cls,
                        position: pos,
                        yaw,
                        health01: (hp / 100.0).clamp(0.0, 1.0),
                        state_flags: 0,
                        payload: encode_world_container_payload(
                            self.world_runtime.item_wetness(nid),
                            self.world_runtime.item_quantity(nid).map(|q| q.quantity),
                            &[],
                        ),
                    });
                    self.world_store_dirty = true;
                }
                self.mark_inventory_dirty(session);
                self.db_dirty = true;
                if let Some(kind) = CombatTrapKind::from_classname(&cls) {
                    let attached_exp = self
                        .world_runtime
                        .registry()
                        .children_of(nid)
                        .iter()
                        .find_map(|&cnid| {
                            let cobj = self.world_runtime.registry().get(cnid)?;
                            is_tripwire_attachable_explosive(&cobj.shape)
                                .then_some(cobj.object_id)
                        });
                    self.combat_traps.traps.insert(
                        oid,
                        ArmedCombatTrap {
                            object_id: oid,
                            net_id: nid,
                            kind,
                            owner_oid: actor_oid,
                            armed: true,
                            arm_ready_ms: now_ms.saturating_add(COMBAT_TRAP_ARMING_GRACE_MS),
                            attached_explosive_oid: attached_exp,
                        },
                    );
                    "combat_trap_armed"
                } else if is_deployable_combat_explosive(&cls) {
                    self.combat_traps.deployed_explosives.insert(oid);
                    "combat_explosive_placed"
                } else {
                    "combat_trap_rejected"
                }
            }
            193 => {
                let Some((nid, cls)) = self.accessible(session, toid) else {
                    return "combat_trap_rejected";
                };
                let Some(kind) = CombatTrapKind::from_classname(&cls) else {
                    return "combat_trap_rejected";
                };
                let _pos = self
                    .world_runtime
                    .registry()
                    .get(nid)
                    .map(|o| o.position)
                    .unwrap_or(p);
                let attached_exp = self
                    .world_runtime
                    .registry()
                    .children_of(nid)
                    .iter()
                    .find_map(|&cnid| {
                        let cobj = self.world_runtime.registry().get(cnid)?;
                        is_tripwire_attachable_explosive(&cobj.shape).then_some(cobj.object_id)
                    });
                self.combat_traps.traps.insert(
                    toid,
                    ArmedCombatTrap {
                        object_id: toid,
                        net_id: nid,
                        kind,
                        owner_oid: actor_oid,
                        armed: true,
                        arm_ready_ms: now_ms.saturating_add(COMBAT_TRAP_ARMING_GRACE_MS),
                        attached_explosive_oid: attached_exp,
                    },
                );
                self.db_dirty = true;
                "combat_trap_armed"
            }
            24 | 25 | 26 | 326 => {
                let Some((item_nid, item_cls)) = self.accessible(session, oid) else {
                    return "combat_trap_rejected";
                };
                let Some((trap_nid, trap_cls)) = self.accessible(session, toid) else {
                    return "combat_trap_rejected";
                };
                if !is_tripwire_attachable_explosive(&item_cls)
                    || CombatTrapKind::from_classname(&trap_cls) != Some(CombatTrapKind::Tripwire)
                {
                    return "combat_trap_rejected";
                }
                let slot_id = component_idx.unwrap_or(0).max(0);
                if self
                    .relocate_combat_item(
                        server,
                        session,
                        item_nid,
                        CreateLocation::Attachment {
                            parent_net_id: toid,
                            slot_id,
                        },
                        now_ms,
                    )
                    .is_none()
                {
                    return "combat_trap_rejected";
                }
                self.gameplay_rpc.unregister_ground_item(item_nid.raw());
                if let Some(store) = self.world_store.as_mut() {
                    if let Some(saved) = self.ce_persisted_ids.remove(&item_nid) {
                        self.world_store_dirty |= store.remove(saved).is_some();
                    }
                    self.world_store_dirty |= store.remove(oid).is_some();
                }
                let _trap_pos = self
                    .world_runtime
                    .registry()
                    .get(trap_nid)
                    .map(|o| o.position)
                    .unwrap_or(p);
                let entry = self
                    .combat_traps
                    .traps
                    .entry(toid)
                    .or_insert(ArmedCombatTrap {
                        object_id: toid,
                        net_id: trap_nid,
                        kind: CombatTrapKind::Tripwire,
                        owner_oid: actor_oid,
                        armed: true,
                        arm_ready_ms: now_ms.saturating_add(COMBAT_TRAP_ARMING_GRACE_MS),
                        attached_explosive_oid: None,
                    });
                entry.armed = true;
                entry.arm_ready_ms = now_ms.saturating_add(COMBAT_TRAP_ARMING_GRACE_MS);
                entry.attached_explosive_oid = Some(oid);
                self.mark_inventory_dirty(session);
                self.db_dirty = true;
                "tripwire_explosive_attached"
            }
            41 => {
                if self
                    .combat_traps
                    .traps
                    .get_mut(&toid)
                    .is_some_and(|t| t.kind == CombatTrapKind::BearTrap && t.armed)
                {
                    self.combat_traps.traps.remove(&toid);
                    self.db_dirty = true;
                    "bear_trap_clapped"
                } else {
                    "combat_trap_rejected"
                }
            }
            42 => {
                if self
                    .combat_traps
                    .traps
                    .get(&toid)
                    .is_some_and(|t| t.armed)
                {
                    self.combat_traps.traps.remove(&toid);
                    self.armed_explosives.remove(&toid);
                    self.db_dirty = true;
                    "mine_disarmed"
                } else {
                    "combat_trap_rejected"
                }
            }
            235 => {
                let Some((_, det_cls)) = self.accessible(session, oid) else {
                    return "combat_trap_rejected";
                };
                let Some((_, exp_cls)) = self.accessible(session, toid) else {
                    return "combat_trap_rejected";
                };
                if !is_remote_detonator_class(&det_cls) || !is_deployable_combat_explosive(&exp_cls) {
                    return "combat_trap_rejected";
                }
                if let Some(old_exp) = self.combat_traps.detonator_to_explosive.insert(oid, toid)
                    && old_exp != toid
                {
                    self.combat_traps.explosive_to_detonator.remove(&old_exp);
                }
                self.combat_traps.explosive_to_detonator.insert(toid, oid);
                self.combat_traps.deployed_explosives.insert(toid);
                self.armed_explosives.remove(&toid);
                self.db_dirty = true;
                "explosive_trigger_paired"
            }
            58 => {
                let Some(&exp_oid) = self.combat_traps.detonator_to_explosive.get(&oid) else {
                    return "combat_trap_rejected";
                };
                let Some(exp_obj) = self.world_runtime.registry().get_by_object_id(exp_oid).cloned()
                else {
                    self.combat_traps.unpair_explosive(exp_oid);
                    return "combat_trap_rejected";
                };
                if !exp_obj.is_active() || exp_obj.is_destroyed {
                    self.combat_traps.unpair_explosive(exp_oid);
                    return "combat_trap_rejected";
                }
                let dist = (exp_obj.position[0] - p[0])
                    .hypot(exp_obj.position[2] - p[2])
                    .hypot(exp_obj.position[1] - p[1]);
                if dist > REMOTE_DETONATOR_MAX_RANGE_M {
                    return "combat_trap_rejected";
                }
                self.combat_traps.unpair_explosive(exp_oid);
                self.armed_explosives.remove(&exp_oid);
                self.detonate_explosive_now(
                    server,
                    exp_oid,
                    exp_obj.net_id,
                    exp_obj.position,
                    actor_oid,
                    10.0,
                    160.0,
                    now_ms,
                    journal,
                );
                "remote_explosive_detonated"
            }
            60 => {
                if self.combat_traps.detonator_to_explosive.get(&oid) == Some(&toid) {
                    self.combat_traps.unpair_explosive(toid);
                    self.armed_explosives.remove(&toid);
                    self.db_dirty = true;
                    "explosive_disarmed_paired"
                } else {
                    "combat_trap_rejected"
                }
            }
            61 => {
                let removed = self.combat_traps.traps.remove(&toid).is_some()
                    || self.armed_explosives.remove(&toid).is_some()
                    || self.combat_traps.explosive_to_detonator.contains_key(&toid)
                    || self.combat_traps.deployed_explosives.contains(&toid);
                self.combat_traps.unpair_explosive(toid);
                if removed {
                    self.db_dirty = true;
                    "explosive_disarmed_unpaired"
                } else {
                    "combat_trap_rejected"
                }
            }
            _ => "combat_trap_rejected",
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn detonate_explosive_now<
        I: DatagramIo,
        N: ControlNotifier,
        A: MissAdmissionPolicy,
        C: ProcessedServices,
    >(
        &mut self,
        server: &mut ServerInputRuntime<I, N, A, C>,
        exp_oid: u64,
        exp_net_id: NetId,
        blast_pos: [f32; 3],
        owner_oid: u64,
        blast_radius_m: f32,
        max_damage: f32,
        now_ms: u64,
        journal: Option<&Journal>,
    ) {
        let Some(item) = self.world_runtime.registry().get(exp_net_id).cloned() else {
            return;
        };
        if item.object_id != exp_oid || item.is_destroyed {
            return;
        }
        let Some((root, _, root_pos)) = self.root_entity_of(exp_net_id) else {
            return;
        };
        let live_pos = self
            .sessions
            .values()
            .find(|s| s.world_net_id == Some(root))
            .map(|s| s.spawn_pos)
            .unwrap_or(if root_pos == [0.0; 3] {
                blast_pos
            } else {
                root_pos
            });
        if !live_pos.iter().all(|v| v.is_finite()) {
            return;
        }
        if is_smoke_item(&item.shape.to_ascii_lowercase()) {
            self.creature_ai.add_smoke(live_pos);
            self.despawn_and_broadcast_delete(server, exp_net_id, None);
            self.forget_ce_item(exp_net_id);
            self.db_dirty = true;
            return;
        }
        let blast_eye = [live_pos[0], live_pos[1] + 0.35, live_pos[2]];

        // 1. Damage exposed live players within blast radius.
        let player_targets: Vec<(SessionId, String, u32, [f32; 3], ArmorProfile)> = self
            .sessions
            .values()
            .filter(|s| s.client_state >= 9 && !s.god_mode)
            .map(|s| {
                (
                    s.session,
                    s.uid.clone(),
                    s.dpnid.max(1) as u32,
                    s.spawn_pos,
                    s.armor,
                )
            })
            .collect();
        for (sid, uid, dpnid_u32, ppos, mut armor) in player_targets {
            let dx = ppos[0] - live_pos[0];
            let dy = ppos[1] - live_pos[1];
            let dz = ppos[2] - live_pos[2];
            let dist = (dx * dx + dy * dy + dz * dz).sqrt();
            if !dist.is_finite() || dist > blast_radius_m {
                continue;
            }
            let p_eye = [ppos[0], ppos[1] + 1.1, ppos[2]];
            if self
                .static_building_colliders
                .segment_intersects_static(blast_eye, p_eye)
            {
                continue;
            }
            let req = HitDamageRequest::from_explosion(
                Some(owner_oid.min(u32::MAX as u64) as u32),
                dpnid_u32,
                dist,
                blast_radius_m,
                max_damage,
                now_ms ^ exp_oid ^ u64::from(dpnid_u32),
            );
            let out_opt = self
                .enforce_mission
                .player_sim_mut(&uid)
                .filter(|s| s.vitals.is_alive())
                .map(|sim| {
                    let out = resolve_hit_against_player(&mut sim.vitals, &mut armor, &req);
                    sim.is_unconscious = out.unconscious;
                    out
                });
            if let Some(out) = out_opt {
                if let Some(s) = self.sessions.get_mut(&sid) {
                    s.armor = armor;
                    if let Some(nid) = s.world_net_id {
                        let _ = self.world_runtime.set_entity_health(
                            nid,
                            out.global_health_level,
                            out.is_destroyed,
                            now_ms,
                        );
                    }
                }
                self.combat_events += 1;
                self.db_dirty = true;
                self.sync_session_vitals(server, sid);
                if out.killed {
                    self.finalize_player_death(server, sid, owner_oid, exp_oid, false, now_ms);
                }
            }
        }

        // 2. Damage exposed creatures within blast radius.
        let attacker = self
            .sessions
            .values()
            .find(|s| s.world_object_id == Some(owner_oid))
            .map(|s| s.dpnid.max(1) as u64);
        let creature_targets: Vec<(u64, NetId, u64, [f32; 3])> = self
            .creature_bindings
            .iter()
            .filter_map(|(&cid, &(nid, coid))| {
                let a = self.creature_ai.agent(cid)?;
                if !a.alive {
                    return None;
                }
                let dist = ((a.position[0] - live_pos[0]).powi(2)
                    + (a.position[1] - live_pos[1]).powi(2)
                    + (a.position[2] - live_pos[2]).powi(2))
                .sqrt();
                (dist <= blast_radius_m).then_some((cid, nid, coid, a.position))
            })
            .collect();
        for (cid, cnid, coid, cpos) in creature_targets {
            let c_eye = [cpos[0], cpos[1] + 1.0, cpos[2]];
            if self
                .static_building_colliders
                .segment_intersects_static(blast_eye, c_eye)
            {
                continue;
            }
            let dist = ((cpos[0] - live_pos[0]).powi(2)
                + (cpos[1] - live_pos[1]).powi(2)
                + (cpos[2] - live_pos[2]).powi(2))
            .sqrt();
            let req = HitDamageRequest::from_explosion(
                Some(owner_oid.min(u32::MAX as u64) as u32),
                coid.min(u32::MAX as u64) as u32,
                dist,
                blast_radius_m,
                max_damage,
                now_ms ^ exp_oid ^ coid,
            );
            let Some(agent) = self.creature_ai.agent(cid) else {
                continue;
            };
            let mut health = agent.health;
            let pve = self.gameplay_rpc.resolve_pve_hit(
                cid,
                &mut health,
                agent.max_health,
                &ArmorProfile::none(),
                &req,
            );
            let _ = self.creature_ai.apply_damage_with_attacker(
                cid,
                pve.damage.health_damage_applied,
                attacker,
            );
            self.combat_events += 1;
            if pve.killed {
                self.mark_creature_dead(cid, cnid, now_ms);
                self.kills_recorded += 1;
                self.emit_entity_kill_event(server, coid, owner_oid, exp_oid, false);
            } else {
                let _ = self.world_runtime.set_entity_health(
                    cnid,
                    pve.damage.global_health_level,
                    pve.damage.is_destroyed,
                    now_ms,
                );
            }
            self.broadcast_creature_health_update(
                server,
                cnid,
                coid,
                pve.damage.is_destroyed,
                pve.damage.global_health_level,
            );
        }

        self.combat_traps.remove_entity(exp_oid);
        self.despawn_and_broadcast_delete(server, exp_net_id, None);
        self.forget_ce_item(exp_net_id);
        self.db_dirty = true;
        if let Some(j) = journal {
            record(
                j,
                Event {
                    stage: "explosive_detonated",
                    length: 0,
                    source: None,
                    sha256: None,
                    classification: Some("explosion"),
                    matched_header: Some(serde_json::json!({
                        "explosive_oid": exp_oid,
                        "radius_m": blast_radius_m,
                    })),
                },
            );
        }
    }

    pub(super) fn tick_combat_traps<
        I: DatagramIo,
        N: ControlNotifier,
        A: MissAdmissionPolicy,
        C: ProcessedServices,
    >(
        &mut self,
        server: &mut ServerInputRuntime<I, N, A, C>,
        now_ms: u64,
        journal: &Journal,
    ) {
        if self.combat_traps.traps.is_empty() {
            return;
        }
        #[derive(Clone, Copy)]
        enum TrapVictim {
            Player(SessionId),
            Creature(u64, NetId, u64),
        }

        let mut ready_oids: Vec<u64> = self
            .combat_traps
            .traps
            .iter()
            .filter_map(|(&oid, t)| (t.armed && now_ms >= t.arm_ready_ms).then_some(oid))
            .collect();
        if ready_oids.is_empty() {
            return;
        }
        ready_oids.sort_unstable();

        let mut live_players: Vec<(SessionId, u32, [f32; 3])> = self
            .sessions
            .values()
            .filter(|s| {
                s.client_state >= 9
                    && !s.god_mode
                    && self
                        .enforce_mission
                        .player_sim(&s.uid)
                        .is_some_and(|sim| sim.vitals.is_alive())
            })
            .map(|s| (s.session, s.dpnid.max(1) as u32, s.spawn_pos))
            .collect();
        live_players.sort_unstable_by_key(|p| p.1);

        let mut live_creatures: Vec<(u64, NetId, u64, [f32; 3])> = self
            .creature_bindings
            .iter()
            .filter_map(|(&cid, &(nid, coid))| {
                let a = self.creature_ai.agent(cid)?;
                a.alive.then_some((cid, nid, coid, a.position))
            })
            .collect();
        live_creatures.sort_unstable_by_key(|c| c.0);

        let mut triggered = Vec::new();
        for oid in ready_oids {
            let Some(trap) = self.combat_traps.traps.get(&oid).cloned() else {
                continue;
            };
            let Some(obj) = self.world_runtime.registry().get(trap.net_id) else {
                self.combat_traps.traps.remove(&oid);
                continue;
            };
            if !obj.is_active() || obj.is_destroyed || obj.parent_net_id.is_some() {
                self.combat_traps.traps.remove(&oid);
                continue;
            }
            let pos = obj.position;
            let radius = trap.kind.trigger_radius_m();
            let mut victim = None;
            for &(sid, _, ppos) in &live_players {
                let (hdist, dy) = horiz_dist_and_dy(pos, ppos);
                if hdist <= radius && dy <= 1.35 {
                    victim = Some(TrapVictim::Player(sid));
                    break;
                }
            }
            if victim.is_none() {
                for &(cid, nid, coid, cpos) in &live_creatures {
                    let (hdist, dy) = horiz_dist_and_dy(pos, cpos);
                    if hdist <= radius && dy <= 1.35 {
                        victim = Some(TrapVictim::Creature(cid, nid, coid));
                        break;
                    }
                }
            }
            if let Some(v) = victim {
                triggered.push((trap, pos, v));
            }
        }

        for (trap, pos, victim) in triggered {
            match trap.kind {
                CombatTrapKind::BearTrap => {
                    self.combat_traps.traps.remove(&trap.object_id);
                    match victim {
                        TrapVictim::Player(sid) => {
                            let Some(uid) = self.sessions.get(&sid).map(|s| s.uid.clone()) else {
                                continue;
                            };
                            let (alive_after, legs_state_opt) = {
                                let Some(sim) = self.enforce_mission.player_sim_mut(&uid) else {
                                    continue;
                                };
                                if !sim.vitals.is_alive() {
                                    continue;
                                }
                                sim.vitals.health = (sim.vitals.health - 20.0).max(0.0);
                                sim.vitals.shock = (sim.vitals.shock + 45.0).min(100.0);
                                sim.vitals.bleeding_sources =
                                    (sim.vitals.bleeding_sources + 1).min(8);
                                let broke = sim.medical.inflict_leg_fracture();
                                (
                                    sim.vitals.is_alive(),
                                    broke.then_some(sim.medical.broken_legs_state),
                                )
                            };
                            if let Ok(dh) =
                                SyncJunctureMsg::damage_hit(1, 0.0, 20.0, true, false)
                                && let Ok(pkt) =
                                    ReplicationMessage::SyncJuncture(dh).encode_framed()
                            {
                                let _ = server.send_reliable_game_message(sid, &pkt);
                            }
                            if let Some(legs_state) = legs_state_opt {
                                if let Some(s) = self.sessions.get_mut(&sid) {
                                    s.last_synced_broken_legs = legs_state;
                                }
                                if let Ok(pkt) = ReplicationMessage::SyncJuncture(
                                    SyncJunctureMsg::broken_legs(i32::from(legs_state)),
                                )
                                .encode_framed()
                                {
                                    let _ = server.send_reliable_game_message(sid, &pkt);
                                }
                            }
                            self.sync_session_vitals(server, sid);
                            if !alive_after {
                                self.finalize_player_death(
                                    server,
                                    sid,
                                    trap.owner_oid,
                                    trap.object_id,
                                    false,
                                    now_ms,
                                );
                            }
                        }
                        TrapVictim::Creature(cid, cnid, coid) => {
                            let attacker = self
                                .sessions
                                .values()
                                .find(|s| s.world_object_id == Some(trap.owner_oid))
                                .map(|s| u64::from(s.dpnid.max(1) as u32));
                            if let Some(agent) = self.creature_ai.agent(cid)
                                && agent.alive
                            {
                                let mut health = agent.health;
                                let req = HitDamageRequest::from_melee(
                                    Some(trap.owner_oid.min(u32::MAX as u64) as u32),
                                    coid.min(u32::MAX as u64) as u32,
                                    HitZone::LeftLeg,
                                    DamageType::Melee,
                                    MeleeProfile {
                                        health_damage: 45.0,
                                        blood_damage: 60.0,
                                        shock_damage: 45.0,
                                        bleed_probability: 1.0,
                                    },
                                    now_ms ^ trap.object_id ^ coid,
                                );
                                let pve = self.gameplay_rpc.resolve_pve_hit(
                                    cid,
                                    &mut health,
                                    agent.max_health,
                                    &ArmorProfile::none(),
                                    &req,
                                );
                                let _ = self.creature_ai.apply_damage_with_attacker(
                                    cid,
                                    pve.damage.health_damage_applied,
                                    attacker,
                                );
                                if pve.killed {
                                    self.mark_creature_dead(cid, cnid, now_ms);
                                    self.kills_recorded += 1;
                                    self.emit_entity_kill_event(
                                        server,
                                        coid,
                                        trap.owner_oid,
                                        trap.object_id,
                                        false,
                                    );
                                } else {
                                    let _ = self.world_runtime.set_entity_health(
                                        cnid,
                                        pve.damage.global_health_level,
                                        pve.damage.is_destroyed,
                                        now_ms,
                                    );
                                }
                                self.broadcast_creature_health_update(
                                    server,
                                    cnid,
                                    coid,
                                    pve.damage.is_destroyed,
                                    pve.damage.global_health_level,
                                );
                            }
                        }
                    }
                    self.combat_events += 1;
                    self.db_dirty = true;
                    record(
                        journal,
                        Event {
                            stage: "bear_trap_triggered",
                            length: 0,
                            source: None,
                            sha256: None,
                            classification: Some("combat_trap"),
                            matched_header: Some(serde_json::json!({
                                "trap_oid": trap.object_id,
                            })),
                        },
                    );
                }
                CombatTrapKind::LandMine => {
                    self.combat_traps.traps.remove(&trap.object_id);
                    self.detonate_explosive_now(
                        server,
                        trap.object_id,
                        trap.net_id,
                        pos,
                        trap.owner_oid,
                        6.5,
                        135.0,
                        now_ms,
                        Some(journal),
                    );
                }
                CombatTrapKind::Tripwire => {
                    self.combat_traps.traps.remove(&trap.object_id);
                    if let Some(exp_oid) = trap.attached_explosive_oid
                        && let Some(exp_obj) =
                            self.world_runtime.registry().get_by_object_id(exp_oid).cloned()
                        && exp_obj.is_active()
                        && !exp_obj.is_destroyed
                        && exp_obj.parent_net_id == Some(trap.net_id)
                    {
                        self.detonate_explosive_now(
                            server,
                            exp_oid,
                            exp_obj.net_id,
                            pos,
                            trap.owner_oid,
                            10.0,
                            140.0,
                            now_ms,
                            Some(journal),
                        );
                    }
                    self.db_dirty = true;
                    record(
                        journal,
                        Event {
                            stage: "tripwire_triggered",
                            length: 0,
                            source: None,
                            sha256: None,
                            classification: Some("combat_trap"),
                            matched_header: Some(serde_json::json!({
                                "trap_oid": trap.object_id,
                                "had_explosive": trap.attached_explosive_oid.is_some(),
                            })),
                        },
                    );
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dayz_server::stage4::FALLBACK_CHERNARUS_SPAWN_XML;
    use crate::dayz_server::transport::{DiagnosticServices, LocalTransportAdmission};
    use dayz_config::spawn_points::PlayerSpawnPointsConfig;
    use dayz_enforce::combat::WeaponRemoteEventKind;
    use dayz_session::handshake::HandshakeOwner;
    use dayz_session::handshake::input_driver_windows::{DatagramIo, DatagramPoll};
    use dayz_session::handshake::manager_windows::{
        ControlValues, ManagerControl, ReplySink, WindowsInputManager,
    };
    use dayz_session::handshake::server_input_windows::ServerInputRuntime;
    use dayz_session::outer_association::OuterAssociations;
    use dayz_transport::RawSendOutcome;
    use dayz_transport::control_event_windows::OwnedControlEvent;
    use dayz_world::wire_codec::ParamsWriter;
    use std::cell::RefCell;
    use std::net::SocketAddr;
    use std::rc::Rc;

    struct DummyIo;
    impl ReplySink for DummyIo {
        type Error = &'static str;
        fn submit(
            &mut self,
            _peer: SocketAddr,
            bytes: &[u8],
        ) -> Result<RawSendOutcome, Self::Error> {
            Ok(RawSendOutcome::Positive { bytes: bytes.len() })
        }
    }
    impl DatagramIo for DummyIo {
        type ReceiveError = &'static str;
        fn receive(&mut self, _buf: &mut [u8; 2047]) -> Result<DatagramPoll, Self::ReceiveError> {
            Ok(DatagramPoll::WouldBlock)
        }
    }

    type TestRuntime = ServerInputRuntime<
        DummyIo,
        OwnedControlEvent,
        LocalTransportAdmission,
        DiagnosticServices,
    >;

    fn make_coord_and_player(
        pos: [f32; 3],
    ) -> (
        Stage4Coordinator,
        TestRuntime,
        SessionId,
        u64,
        SocketAddr,
        Journal,
    ) {
        let mut coord = Stage4Coordinator::new(
            None,
            PlayerSpawnPointsConfig::parse(FALLBACK_CHERNARUS_SPAWN_XML).unwrap(),
            None,
        );
        let journal = Rc::new(RefCell::new(Vec::new()));
        let manager = WindowsInputManager::new(
            HandshakeOwner::new(2, 2).unwrap(),
            OuterAssociations::new(256, 2).unwrap(),
            ManagerControl {
                state: 0,
                flag: false,
                timer_bits: 0,
            },
            ControlValues {
                client: 0,
                server: 0,
            },
            OwnedControlEvent::new(false, false).unwrap(),
        );
        let input = ServerInputRuntime::new(
            DummyIo,
            manager,
            LocalTransportAdmission::default(),
            DiagnosticServices::new(journal.clone()).unwrap(),
        );
        let src: SocketAddr = "127.0.0.1:41001".parse().unwrap();
        let sess = dayz_session::SessionRegistry::new(1)
            .unwrap()
            .admit(src, ())
            .unwrap();
        let uid = "trap-tester-1".to_owned();
        coord.prepare_character_for_session(sess, 10, 1001, &uid, "Tester");
        let p_nid = coord
            .world_runtime
            .spawn_world_object(
                NetworkObjectSpec {
                    kind: EntityKind::DayZPlayer,
                    shape: "SurvivorM_Boris".to_owned(),
                    position: pos,
                    ..Default::default()
                },
                0,
            )
            .unwrap();
        let p_oid = coord.world_runtime.registry().get(p_nid).unwrap().object_id;
        coord.sync_mission_player_pose(&uid, pos, Some(0.0));
        if let Some(s) = coord.sessions.get_mut(&sess) {
            s.client_state = 9;
            s.client_sim_ready = true;
            s.world_net_id = Some(p_nid);
            s.world_object_id = Some(p_oid);
            s.spawn_pos = pos;
        }
        (coord, input, sess, p_oid, src, journal)
    }

    fn spawn_item_for(
        coord: &mut Stage4Coordinator,
        shape: &str,
        pos: [f32; 3],
        parent_oid: Option<u64>,
        now_ms: u64,
    ) -> (NetId, u64) {
        let nid = coord
            .world_runtime
            .spawn_world_object(
                NetworkObjectSpec {
                    kind: EntityKind::Item,
                    shape: shape.to_owned(),
                    position: pos,
                    ..Default::default()
                },
                now_ms,
            )
            .unwrap();
        let oid = coord.world_runtime.registry().get(nid).unwrap().object_id;
        if let Some(poid) = parent_oid {
            let _ = coord.world_runtime.move_inventory_item(
                nid,
                CreateLocation::Hands {
                    parent_net_id: poid,
                },
                now_ms,
            );
        }
        (nid, oid)
    }

    fn send_standard_action(
        coord: &mut Stage4Coordinator,
        input: &mut TestRuntime,
        sess: SessionId,
        src: SocketAddr,
        action_id: i32,
        main_oid: Option<u64>,
        target_oid: Option<u64>,
        pos: [f32; 3],
        journal: &Journal,
    ) {
        let mut pw = ParamsWriter::new();
        pw.write_int(1);
        pw.write_int(action_id);
        let meta = crate::dayz_server::action_manager::lookup_action_meta(action_id).unwrap();
        if meta.use_main_item {
            pw.write_network_id(main_oid.unwrap_or(0));
        }
        if meta.has_target {
            pw.write_network_id(target_oid.unwrap_or(0));
            pw.write_network_id(0);
            pw.write_int(0);
            pw.write_vec3(pos).unwrap();
        }
        pw.write_int(1);
        coord.dispatch_client_udt_entry(input, sess, &pw.into_bytes(), src, journal);
    }

    #[test]
    fn manual_action_bolt_rifle_cycles_attached_mag_on_mechanism_and_firearm_action() {
        let pos = [6500.0, 10.0, 2500.0];
        let (mut coord, mut input, sess, p_oid, src, journal) = make_coord_and_player(pos);
        let (gun_nid, gun_oid) = spawn_item_for(&mut coord, "CZ550", pos, Some(p_oid), 0);
        let (mag_nid, mag_oid) = spawn_item_for(&mut coord, "Mag_CZ550_10Rnd", pos, None, 0);
        coord.session_hands_item.insert(sess, gun_oid);

        // Attach magazine via FirearmActionAttachMagazine (311).
        send_standard_action(&mut coord, &mut input, sess, src, 311, Some(gun_oid), Some(mag_oid), pos, &journal);
        assert_eq!(coord.magazine_ammo.get(&mag_nid).copied(), Some(9));
        assert!(coord.weapon_states[&gun_nid].has_live_round());

        // Fire once -> chamber becomes fired-out, mag remains at 9 until bolt cycles.
        let fw = ReplicationMessage::FireWeapon(FireWeaponMsg {
            weapon_oid: gun_oid,
            weapon_type: "CZ550".to_owned(),
            pos,
            ..Default::default()
        })
        .encode_framed()
        .unwrap();
        coord.handle_raw_game_message(&mut input, sess, src, MSG_FIRE_WEAPON, &fw, &journal);
        assert!(!coord.weapon_states[&gun_nid].has_live_round());
        assert_eq!(coord.magazine_ammo.get(&mag_nid).copied(), Some(9));

        // WeaponRemoteEventKind::Mechanism (1) cycles next round from Mag_CZ550_10Rnd (9 -> 8).
        let mut wre = ParamsWriter::new();
        wre.write_int(10);
        wre.write_int((WeaponRemoteEventKind::Mechanism as i32) << 16);
        wre.write_network_id(p_oid);
        wre.write_network_id(mag_oid);
        coord.dispatch_client_udt_entry(&mut input, sess, &wre.into_bytes(), src, &journal);
        assert!(coord.weapon_states[&gun_nid].has_live_round());
        assert_eq!(coord.magazine_ammo.get(&mag_nid).copied(), Some(8));

        // FirearmActionMechanicManipulate (316) on a full live chamber must NOT burn mag ammo (stays 8).
        send_standard_action(&mut coord, &mut input, sess, src, 316, Some(gun_oid), None, pos, &journal);
        assert_eq!(coord.magazine_ammo.get(&mag_nid).copied(), Some(8));
        assert!(coord.weapon_states[&gun_nid].has_live_round());

        // Fire second shot after cyclic interval -> chamber spent, then 316 cycles next round (8 -> 7) and Unjam (317) clears jam.
        coord.started_at -= std::time::Duration::from_millis(1_500);
        coord.handle_raw_game_message(&mut input, sess, src, MSG_FIRE_WEAPON, &fw, &journal);
        assert!(!coord.weapon_states[&gun_nid].has_live_round());
        send_standard_action(&mut coord, &mut input, sess, src, 316, Some(gun_oid), None, pos, &journal);
        assert!(coord.weapon_states[&gun_nid].has_live_round());
        assert_eq!(coord.magazine_ammo.get(&mag_nid).copied(), Some(7));
        coord.weapon_states.get_mut(&gun_nid).unwrap().is_jammed = true;
        send_standard_action(&mut coord, &mut input, sess, src, 317, Some(gun_oid), None, pos, &journal);
        assert!(!coord.weapon_states[&gun_nid].is_jammed);
    }

    #[test]
    fn ammo_box_unpack_load_empty_and_edge_cases() {
        let pos = [6500.0, 10.0, 2500.0];
        let (mut coord, mut input, sess, p_oid, src, journal) = make_coord_and_player(pos);
        let (box_nid, box_oid) = spawn_item_for(&mut coord, "AmmoBox_556x45_20Rnd", pos, Some(p_oid), 0);
        coord.session_hands_item.insert(sess, box_oid);

        // 1. Unpack AmmoBox_556x45_20Rnd via ActionUnpackBox (172).
        send_standard_action(&mut coord, &mut input, sess, src, 172, Some(box_oid), None, pos, &journal);
        coord.tick_continuous_actions(&mut input, 3_000);
        assert!(coord.world_runtime.registry().get(box_nid).is_none(), "box must despawn");
        let ammo_oid = coord.session_hands_item[&sess];
        let ammo_nid = coord.world_runtime.registry().get_by_object_id(ammo_oid).unwrap().net_id;
        assert_eq!(coord.world_runtime.registry().get(ammo_nid).unwrap().shape, "Ammo_556x45");
        assert_eq!(coord.magazine_ammo.get(&ammo_nid).copied(), Some(20));

        // 2. Incompatible mag must reject loading.
        let (akm_mag_nid, akm_mag_oid) = spawn_item_for(&mut coord, "Mag_AKM_30Rnd", pos, None, 3_000);
        coord.magazine_ammo.insert(akm_mag_nid, 0);
        send_standard_action(&mut coord, &mut input, sess, src, 152, Some(akm_mag_oid), Some(ammo_oid), pos, &journal);
        assert!(matches!(coord.sessions[&sess].action_state, PlayerActionState::Idle));
        assert_eq!(coord.magazine_ammo[&akm_mag_nid], 0);

        // 3. Load compatible Mag_STANAG_30Rnd (starting at 25/30 -> loads 5, leaving 15 loose).
        let (stanag_nid, stanag_oid) = spawn_item_for(&mut coord, "Mag_STANAG_30Rnd", pos, None, 3_000);
        coord.magazine_ammo.insert(stanag_nid, 25);
        send_standard_action(&mut coord, &mut input, sess, src, 152, Some(stanag_oid), Some(ammo_oid), pos, &journal);
        coord.tick_continuous_actions(&mut input, 6_000);
        assert_eq!(coord.magazine_ammo[&stanag_nid], 30);
        assert_eq!(coord.magazine_ammo[&ammo_nid], 15);

        // 4. Full mag rejects further loading.
        send_standard_action(&mut coord, &mut input, sess, src, 152, Some(stanag_oid), Some(ammo_oid), pos, &journal);
        assert!(matches!(coord.sessions[&sess].action_state, PlayerActionState::Idle));
        assert_eq!(coord.magazine_ammo[&ammo_nid], 15);

        // 5. Empty magazine (153) empties all 30 rounds into loose ammo stacks.
        send_standard_action(&mut coord, &mut input, sess, src, 153, Some(stanag_oid), None, pos, &journal);
        coord.tick_continuous_actions(&mut input, 9_000);
        assert_eq!(coord.magazine_ammo[&stanag_nid], 0);
        let total_556: u16 = coord
            .world_runtime
            .registry()
            .iter_active()
            .filter(|o| o.shape == "Ammo_556x45")
            .map(|o| coord.magazine_ammo.get(&o.net_id).copied().unwrap_or(0))
            .sum();
        assert_eq!(total_556, 45);
    }

    #[test]
    fn bear_trap_grace_period_player_creature_triggers_and_clap_disarm() {
        let pos = [6500.0, 10.0, 2500.0];
        let (mut coord, mut input, sess, p_oid, src, journal) = make_coord_and_player(pos);
        let (bt_nid, bt_oid) = spawn_item_for(&mut coord, "BearTrap", pos, Some(p_oid), 0);
        coord.session_hands_item.insert(sess, bt_oid);

        // Place BearTrap via ActionDeployObject (80).
        send_standard_action(&mut coord, &mut input, sess, src, 80, Some(bt_oid), None, pos, &journal);
        coord.tick_continuous_actions(&mut input, 3_000);
        assert!(coord.combat_traps.is_armed(bt_oid));
        assert!(coord.field.locked(bt_oid) == false, "must NOT register in field.traps");

        let bt_pos = coord.world_runtime.registry().get(bt_nid).unwrap().position;

        // During 2.5s arming grace period (t=4000 < 3000+2500), player standing on trap does NOT trigger.
        coord.sessions.get_mut(&sess).unwrap().spawn_pos = bt_pos;
        coord.tick_combat_traps(&mut input, 4_000, &journal);
        assert!(coord.combat_traps.is_armed(bt_oid));
        assert_eq!(coord.enforce_mission.player_sim("trap-tester-1").unwrap().medical.broken_legs_state, 0);

        // After grace period (t=6000), player standing on BearTrap snaps it -> leg fracture + bleeding + shock.
        coord.tick_combat_traps(&mut input, 6_000, &journal);
        assert!(!coord.combat_traps.is_armed(bt_oid));
        let sim = coord.enforce_mission.player_sim("trap-tester-1").unwrap();
        assert_eq!(sim.medical.broken_legs_state, 1);
        assert!(sim.vitals.bleeding_sources >= 1);
        assert!(sim.vitals.shock > 0.0);

        // Move player clear, re-arm BearTrap (193), and verify creature triggers it.
        coord.sessions.get_mut(&sess).unwrap().spawn_pos = bt_pos;
        send_standard_action(&mut coord, &mut input, sess, src, 193, Some(0), Some(bt_oid), bt_pos, &journal);
        coord.tick_continuous_actions(&mut input, 9_000);
        assert!(coord.combat_traps.is_armed(bt_oid));
        coord.sessions.get_mut(&sess).unwrap().spawn_pos = [bt_pos[0] + 20.0, bt_pos[1], bt_pos[2]];

        let cid = coord
            .creature_ai
            .spawn_agent(CreatureKind::Infected, "infected", bt_pos, 5.0, None)
            .unwrap();
        let cnid = coord
            .world_runtime
            .spawn_world_object(
                NetworkObjectSpec {
                    kind: EntityKind::DayZCreature,
                    shape: "infected".to_owned(),
                    position: bt_pos,
                    ..Default::default()
                },
                9_000,
            )
            .unwrap();
        let coid = coord.world_runtime.registry().get(cnid).unwrap().object_id;
        coord.creature_ai.bind_net_id(cid, cnid);
        coord.creature_bindings.insert(cid, (cnid, coid));
        let hp_before = coord.creature_ai.agent(cid).unwrap().health;
        coord.tick_combat_traps(&mut input, 12_000, &journal);
        assert!(!coord.combat_traps.is_armed(bt_oid));
        assert!(coord.creature_ai.agent(cid).unwrap().health < hp_before);

        // Re-arm again and safely clap with a stick (ActionClapBearTrapWithThisItem = 41).
        coord.sessions.get_mut(&sess).unwrap().spawn_pos = bt_pos;
        send_standard_action(&mut coord, &mut input, sess, src, 193, Some(0), Some(bt_oid), bt_pos, &journal);
        coord.tick_continuous_actions(&mut input, 15_000);
        assert!(coord.combat_traps.is_armed(bt_oid));
        let (_, stick_oid) = spawn_item_for(&mut coord, "WoodenStick", bt_pos, Some(p_oid), 15_000);
        send_standard_action(&mut coord, &mut input, sess, src, 41, Some(stick_oid), Some(bt_oid), bt_pos, &journal);
        assert!(!coord.combat_traps.is_armed(bt_oid));
        assert!(coord.world_runtime.registry().get(bt_nid).is_some());
    }

    #[test]
    fn landmine_tripwire_and_remote_detonator_mechanics() {
        let pos = [6500.0, 10.0, 2500.0];
        let (mut coord, mut input, sess, p_oid, src, journal) = make_coord_and_player(pos);

        // 1. LandMineTrap: disarm with knife (42), then re-arm and detonate on creature.
        let (mine_nid, mine_oid) = spawn_item_for(&mut coord, "LandMineTrap", pos, Some(p_oid), 0);
        send_standard_action(&mut coord, &mut input, sess, src, 80, Some(mine_oid), None, pos, &journal);
        coord.tick_continuous_actions(&mut input, 3_000);
        assert!(coord.combat_traps.is_armed(mine_oid));
        let (_, knife_oid) = spawn_item_for(&mut coord, "KitchenKnife", pos, Some(p_oid), 3_000);
        send_standard_action(&mut coord, &mut input, sess, src, 42, Some(knife_oid), Some(mine_oid), pos, &journal);
        assert!(!coord.combat_traps.is_armed(mine_oid));

        // Re-arm mine via 193, step clear, and detonate on creature.
        send_standard_action(&mut coord, &mut input, sess, src, 193, Some(0), Some(mine_oid), pos, &journal);
        coord.tick_continuous_actions(&mut input, 6_000);
        coord.sessions.get_mut(&sess).unwrap().spawn_pos = [pos[0] + 30.0, pos[1], pos[2]];
        let cid = coord.creature_ai.spawn_agent(CreatureKind::Infected, "infected", pos, 5.0, None).unwrap();
        let cnid = coord.world_runtime.spawn_world_object(NetworkObjectSpec { kind: EntityKind::DayZCreature, shape: "infected".to_owned(), position: pos, ..Default::default() }, 6_000).unwrap();
        let coid = coord.world_runtime.registry().get(cnid).unwrap().object_id;
        coord.creature_ai.bind_net_id(cid, cnid);
        coord.creature_bindings.insert(cid, (cnid, coid));
        coord.tick_combat_traps(&mut input, 9_000, &journal);
        assert!(!coord.creature_ai.agent(cid).unwrap().alive);
        assert!(coord.world_runtime.registry().get(mine_nid).is_none());

        // 2. TripwireTrap + attached M67Grenade detonates on creature entry.
        coord.sessions.get_mut(&sess).unwrap().spawn_pos = pos;
        let (tw_nid, tw_oid) = spawn_item_for(&mut coord, "TripwireTrap", pos, Some(p_oid), 10_000);
        send_standard_action(&mut coord, &mut input, sess, src, 80, Some(tw_oid), None, pos, &journal);
        coord.tick_continuous_actions(&mut input, 13_000);
        let (nade_nid, nade_oid) = spawn_item_for(&mut coord, "M67Grenade", pos, Some(p_oid), 13_000);
        send_standard_action(&mut coord, &mut input, sess, src, 26, Some(nade_oid), Some(tw_oid), pos, &journal);
        assert_eq!(coord.world_runtime.registry().get(nade_nid).unwrap().parent_net_id, Some(tw_nid));
        coord.sessions.get_mut(&sess).unwrap().spawn_pos = [pos[0] + 30.0, pos[1], pos[2]];
        let cid2 = coord.creature_ai.spawn_agent(CreatureKind::Infected, "infected", pos, 5.0, None).unwrap();
        let cnid2 = coord.world_runtime.spawn_world_object(NetworkObjectSpec { kind: EntityKind::DayZCreature, shape: "infected".to_owned(), position: pos, ..Default::default() }, 13_000).unwrap();
        let coid2 = coord.world_runtime.registry().get(cnid2).unwrap().object_id;
        coord.creature_ai.bind_net_id(cid2, cnid2);
        coord.creature_bindings.insert(cid2, (cnid2, coid2));
        coord.tick_combat_traps(&mut input, 16_000, &journal);
        assert!(!coord.creature_ai.agent(cid2).unwrap().alive);
        assert!(coord.world_runtime.registry().get(nade_nid).is_none());

        // 3. RemoteDetonator + ClaymoreMine: pair (235), disarm paired (60), re-pair and trigger remotely (58).
        coord.sessions.get_mut(&sess).unwrap().spawn_pos = pos;
        let (clay_nid, clay_oid) = spawn_item_for(&mut coord, "ClaymoreMine", pos, Some(p_oid), 17_000);
        send_standard_action(&mut coord, &mut input, sess, src, 80, Some(clay_oid), None, pos, &journal);
        coord.tick_continuous_actions(&mut input, 20_000);
        let (_, det_oid) = spawn_item_for(&mut coord, "RemoteDetonator", pos, Some(p_oid), 20_000);
        send_standard_action(&mut coord, &mut input, sess, src, 235, Some(det_oid), Some(clay_oid), pos, &journal);
        coord.tick_continuous_actions(&mut input, 23_000);
        assert_eq!(coord.combat_traps.detonator_to_explosive.get(&det_oid).copied(), Some(clay_oid));

        // Disarm with paired detonator (60).
        send_standard_action(&mut coord, &mut input, sess, src, 60, Some(det_oid), Some(clay_oid), pos, &journal);
        assert!(!coord.combat_traps.detonator_to_explosive.contains_key(&det_oid));

        // Re-pair and trigger remotely (58) from 20m away.
        send_standard_action(&mut coord, &mut input, sess, src, 235, Some(det_oid), Some(clay_oid), pos, &journal);
        coord.tick_continuous_actions(&mut input, 26_000);
        coord.sessions.get_mut(&sess).unwrap().spawn_pos = [pos[0] + 20.0, pos[1], pos[2]];
        let cid3 = coord.creature_ai.spawn_agent(CreatureKind::Infected, "infected", pos, 5.0, None).unwrap();
        let cnid3 = coord.world_runtime.spawn_world_object(NetworkObjectSpec { kind: EntityKind::DayZCreature, shape: "infected".to_owned(), position: pos, ..Default::default() }, 26_000).unwrap();
        let coid3 = coord.world_runtime.registry().get(cnid3).unwrap().object_id;
        coord.creature_ai.bind_net_id(cid3, cnid3);
        coord.creature_bindings.insert(cid3, (cnid3, coid3));
        send_standard_action(&mut coord, &mut input, sess, src, 58, Some(det_oid), None, pos, &journal);
        assert!(!coord.creature_ai.agent(cid3).unwrap().alive);
        assert!(coord.world_runtime.registry().get(clay_nid).is_none());

        // 4. Animal snare (RabbitSnareTrap) must still route to Field, NOT combat_traps.
        coord.sessions.get_mut(&sess).unwrap().spawn_pos = pos;
        let (_, snare_oid) = spawn_item_for(&mut coord, "RabbitSnareTrap", pos, Some(p_oid), 27_000);
        send_standard_action(&mut coord, &mut input, sess, src, 81, Some(snare_oid), None, pos, &journal);
        coord.tick_continuous_actions(&mut input, 30_000);
        assert!(!coord.combat_traps.is_armed(snare_oid));
        assert!(coord.field.deployed.contains(&snare_oid));
    }

    #[test]
    fn firearm_detach_internal_load_unpaired_disarm_and_locked_trap_pickup() {
        let pos = [6500.0, 10.0, 2500.0];
        let (mut coord, mut input, sess, p_oid, src, journal) = make_coord_and_player(pos);

        // 1. Mosin9130 internal mag load via FirearmActionLoadBullet (313) & ActionLoadMagazineQuick (314).
        let (mosin_nid, mosin_oid) = spawn_item_for(&mut coord, "Mosin9130", pos, Some(p_oid), 0);
        coord.session_hands_item.insert(sess, mosin_oid);
        let (ammo_nid, ammo_oid) = spawn_item_for(&mut coord, "Ammo_762x54", pos, None, 0);
        coord.magazine_ammo.insert(ammo_nid, 5);
        send_standard_action(&mut coord, &mut input, sess, src, 313, Some(mosin_oid), Some(ammo_oid), pos, &journal);
        assert!(coord.weapon_states[&mosin_nid].has_live_round());
        assert_eq!(coord.magazine_ammo.get(&ammo_nid).copied(), Some(4));

        // Move remaining ammo into player hands/cargo and use ActionLoadMagazineQuick (314).
        let _ = coord.world_runtime.move_inventory_item(
            ammo_nid,
            CreateLocation::Cargo {
                parent_net_id: coord.sessions[&sess].world_object_id.unwrap(),
                cargo_idx: 0,
                row: 0,
                col: 0,
                flip: false,
            },
            0,
        );
        send_standard_action(&mut coord, &mut input, sess, src, 314, Some(mosin_oid), None, pos, &journal);
        assert_eq!(coord.weapon_states[&mosin_nid].internal_ammo_count, 4);
        assert!(coord.world_runtime.registry().get(ammo_nid).is_none(), "empty loose stack must despawn");

        // 2. SSG82 attach + FirearmActionDetachMagazine (318).
        let (ssg_nid, ssg_oid) = spawn_item_for(&mut coord, "SSG82", pos, Some(p_oid), 1_000);
        coord.session_hands_item.insert(sess, ssg_oid);
        let (ssg_mag_nid, ssg_mag_oid) = spawn_item_for(&mut coord, "Mag_SSG82_5rnd", pos, None, 1_000);
        send_standard_action(&mut coord, &mut input, sess, src, 311, Some(ssg_oid), Some(ssg_mag_oid), pos, &journal);
        assert_eq!(coord.weapon_states[&ssg_nid].attached_mag_oid, Some(ssg_mag_oid));
        send_standard_action(&mut coord, &mut input, sess, src, 318, Some(ssg_oid), None, pos, &journal);
        assert_eq!(coord.weapon_states[&ssg_nid].attached_mag_oid, None);
        assert_ne!(coord.world_runtime.registry().get(ssg_mag_nid).unwrap().parent_net_id, Some(ssg_nid));

        // 3. ActionDisarmMine (42) rejects non-tool ("Apple") & unpaired detonator (61) disarms Plastic_Explosive.
        let (_, mine_oid) = spawn_item_for(&mut coord, "LandMineTrap", pos, Some(p_oid), 2_000);
        send_standard_action(&mut coord, &mut input, sess, src, 80, Some(mine_oid), None, pos, &journal);
        coord.tick_continuous_actions(&mut input, 5_000);
        assert!(coord.combat_traps.is_item_locked(mine_oid));
        let (_, apple_oid) = spawn_item_for(&mut coord, "Apple", pos, Some(p_oid), 5_000);
        send_standard_action(&mut coord, &mut input, sess, src, 42, Some(apple_oid), Some(mine_oid), pos, &journal);
        assert!(coord.combat_traps.is_armed(mine_oid), "Apple cannot disarm a mine");

        let (_, pe_oid) = spawn_item_for(&mut coord, "Plastic_Explosive", pos, Some(p_oid), 5_000);
        send_standard_action(&mut coord, &mut input, sess, src, 80, Some(pe_oid), None, pos, &journal);
        coord.tick_continuous_actions(&mut input, 8_000);
        let (_, det_a_oid) = spawn_item_for(&mut coord, "RemoteDetonator", pos, Some(p_oid), 8_000);
        let (_, det_b_oid) = spawn_item_for(&mut coord, "RemoteDetonator", pos, Some(p_oid), 8_000);
        send_standard_action(&mut coord, &mut input, sess, src, 235, Some(det_a_oid), Some(pe_oid), pos, &journal);
        coord.tick_continuous_actions(&mut input, 11_000);
        assert_eq!(coord.combat_traps.explosive_to_detonator.get(&pe_oid).copied(), Some(det_a_oid));
        send_standard_action(&mut coord, &mut input, sess, src, 61, Some(det_b_oid), Some(pe_oid), pos, &journal);
        assert!(!coord.combat_traps.explosive_to_detonator.contains_key(&pe_oid));
        assert!(!coord.combat_traps.is_item_locked(pe_oid));
    }

    #[test]
    fn m2_boundary_grace_2499_2500_walk_off_back_in_detonator_60_61_and_bolt_edges() {
        let pos = [6500.0, 10.0, 2500.0];

        // 1. Proximity trap exact 2499ms vs 2500ms arming grace boundary + placer walk-off / walk-back-in.
        {
            let (mut coord, mut input, sess, p_oid, src, journal) = make_coord_and_player(pos);
            let (bt_nid, bt_oid) = spawn_item_for(&mut coord, "BearTrap", pos, Some(p_oid), 0);
            coord.session_hands_item.insert(sess, bt_oid);
            send_standard_action(&mut coord, &mut input, sess, src, 80, Some(bt_oid), None, pos, &journal);
            coord.tick_continuous_actions(&mut input, 3_000);
            let bt_pos = coord.world_runtime.registry().get(bt_nid).unwrap().position;

            // Placer stands right on trap at 5499ms (2499ms elapsed): MUST NOT trigger.
            coord.sessions.get_mut(&sess).unwrap().spawn_pos = bt_pos;
            coord.tick_combat_traps(&mut input, 5_499, &journal);
            assert!(coord.combat_traps.is_armed(bt_oid), "must stay armed at 2499ms");

            // Placer walks off at 5500ms (10m away): MUST NOT trigger.
            coord.sessions.get_mut(&sess).unwrap().spawn_pos = [bt_pos[0] + 10.0, bt_pos[1], bt_pos[2]];
            coord.tick_combat_traps(&mut input, 5_500, &journal);
            assert!(coord.combat_traps.is_armed(bt_oid), "walked off cleanly at 2500ms");

            // Placer walks back in at 5600ms: MUST trigger on placer.
            coord.sessions.get_mut(&sess).unwrap().spawn_pos = bt_pos;
            coord.tick_combat_traps(&mut input, 5_600, &journal);
            assert!(!coord.combat_traps.is_armed(bt_oid), "walking back in must trigger BearTrap");
            assert_eq!(coord.enforce_mission.player_sim("trap-tester-1").unwrap().medical.broken_legs_state, 1);

            // Re-arm at t=8500 and verify exact 10999ms vs 11000ms boundary.
            coord.enforce_mission.player_sim_mut("trap-tester-1").unwrap().medical.broken_legs_state = 0;
            send_standard_action(&mut coord, &mut input, sess, src, 193, Some(0), Some(bt_oid), bt_pos, &journal);
            coord.tick_continuous_actions(&mut input, 8_500);
            coord.tick_combat_traps(&mut input, 10_999, &journal);
            assert!(coord.combat_traps.is_armed(bt_oid), "re-armed trap must stay armed at +2499ms");
            coord.tick_combat_traps(&mut input, 11_000, &journal);
            assert!(!coord.combat_traps.is_armed(bt_oid), "re-armed trap must trigger at exact +2500ms");
        }

        // 2. Paired vs unpaired remote detonator disarm (60 rejects unpaired, 60 accepts paired, 61 accepts unpaired)
        //    + animal snares (Trap_RabbitSnare, Trap_FishNet, Trap_SmallFish) untouched.
        {
            let (mut coord, mut input, sess, p_oid, src, journal) = make_coord_and_player(pos);
            let (_, clay_oid) = spawn_item_for(&mut coord, "ClaymoreMine", pos, Some(p_oid), 0);
            send_standard_action(&mut coord, &mut input, sess, src, 80, Some(clay_oid), None, pos, &journal);
            coord.tick_continuous_actions(&mut input, 3_000);
            let (_, det_a) = spawn_item_for(&mut coord, "RemoteDetonator", pos, Some(p_oid), 3_000);
            let (_, det_b) = spawn_item_for(&mut coord, "RemoteDetonator", pos, Some(p_oid), 3_000);
            send_standard_action(&mut coord, &mut input, sess, src, 235, Some(det_a), Some(clay_oid), pos, &journal);
            coord.tick_continuous_actions(&mut input, 6_000);

            // Unpaired det_b using action 60 must be rejected.
            send_standard_action(&mut coord, &mut input, sess, src, 60, Some(det_b), Some(clay_oid), pos, &journal);
            assert_eq!(coord.combat_traps.detonator_to_explosive.get(&det_a).copied(), Some(clay_oid));

            // Paired det_a using action 60 succeeds.
            send_standard_action(&mut coord, &mut input, sess, src, 60, Some(det_a), Some(clay_oid), pos, &journal);
            assert!(!coord.combat_traps.detonator_to_explosive.contains_key(&det_a));

            // All animal snare variants route to field, not combat_traps.
            for snare in ["Trap_RabbitSnare", "Trap_FishNet", "Trap_SmallFish"] {
                let (_, s_oid) = spawn_item_for(&mut coord, snare, pos, Some(p_oid), 7_000);
                send_standard_action(&mut coord, &mut input, sess, src, 81, Some(s_oid), None, pos, &journal);
                coord.tick_continuous_actions(&mut input, 10_000);
                assert!(!coord.combat_traps.is_armed(s_oid), "{snare} must not route to combat_traps");
                assert!(coord.field.deployed.contains(&s_oid), "{snare} must register in field.deployed");
            }
        }

        // 3. External-mag bolt cycling edge cases (empty mag, jammed weapon, full chamber on Mechanism).
        {
            let (mut coord, mut input, sess, p_oid, src, journal) = make_coord_and_player(pos);
            let (gun_nid, gun_oid) = spawn_item_for(&mut coord, "CZ527", pos, Some(p_oid), 0);
            let (mag_nid, mag_oid) = spawn_item_for(&mut coord, "Mag_CZ527_5rnd", pos, None, 0);
            coord.magazine_ammo.insert(mag_nid, 2);
            coord.session_hands_item.insert(sess, gun_oid);
            send_standard_action(&mut coord, &mut input, sess, src, 311, Some(gun_oid), Some(mag_oid), pos, &journal);
            assert!(coord.weapon_states[&gun_nid].has_live_round());
            assert_eq!(coord.magazine_ammo[&mag_nid], 1);

            // Mechanism on full chamber does NOT waste the remaining round in mag.
            let mut wre = ParamsWriter::new();
            wre.write_int(10);
            wre.write_int((WeaponRemoteEventKind::Mechanism as i32) << 16);
            wre.write_network_id(p_oid);
            wre.write_network_id(mag_oid);
            coord.dispatch_client_udt_entry(&mut input, sess, &wre.clone().into_bytes(), src, &journal);
            assert_eq!(coord.magazine_ammo[&mag_nid], 1, "Mechanism on full chamber must keep mag=1");

            // Jammed weapon ignores Mechanism and rejects 316, then 317 unjams and chambers when fired out.
            coord.weapon_states.get_mut(&gun_nid).unwrap().chamber_fired_out = true;
            coord.weapon_states.get_mut(&gun_nid).unwrap().is_jammed = true;
            coord.dispatch_client_udt_entry(&mut input, sess, &wre.clone().into_bytes(), src, &journal);
            assert!(!coord.weapon_states[&gun_nid].has_live_round());
            assert_eq!(coord.magazine_ammo[&mag_nid], 1);
            send_standard_action(&mut coord, &mut input, sess, src, 316, Some(gun_oid), None, pos, &journal);
            assert_eq!(coord.magazine_ammo[&mag_nid], 1, "316 while jammed must reject");
            send_standard_action(&mut coord, &mut input, sess, src, 317, Some(gun_oid), None, pos, &journal);
            assert!(!coord.weapon_states[&gun_nid].is_jammed);
            assert!(coord.weapon_states[&gun_nid].has_live_round());
            assert_eq!(coord.magazine_ammo[&mag_nid], 0);

            // Fire last round -> empty mag -> Mechanism leaves chamber empty.
            let fw = ReplicationMessage::FireWeapon(FireWeaponMsg {
                weapon_oid: gun_oid,
                weapon_type: "CZ527".to_owned(),
                pos,
                ..Default::default()
            })
            .encode_framed()
            .unwrap();
            coord.handle_raw_game_message(&mut input, sess, src, MSG_FIRE_WEAPON, &fw, &journal);
            coord.dispatch_client_udt_entry(&mut input, sess, &wre.into_bytes(), src, &journal);
            assert!(!coord.weapon_states[&gun_nid].has_live_round());
        }
    }

    #[test]
    fn cp1_boundary_floor_envelope_and_open_flat_ground_los() {
        use dayz_enforce::player_sim::PlayerStance;
        use dayz_world::{
            StaticBuildingColliderIndex,
            creature_ai::CreatureKind,
            replication_wire::{InteractBuildingMsg, UpdateDayZPlayerMsg},
            wire_codec::encode_dayz_player_update_state_array,
        };

        // 1. UpdateDayZPlayer terrain/building floor boundary (34.5m recovers, >35.0m disconnects)
        //    + rapid consecutive invalid steps (+5m x 12) smooth-step without softlock.
        {
            let tf = dayz_world::TerrainHeightfield::from_heights(16, 16, 1.0, vec![10.0; 16 * 16])
                .unwrap();
            let p_local = [8.0, 10.0, 8.0];
            let (mut coord, mut input, sess, p_oid, src, journal) = make_coord_and_player(p_local);
            coord.terrain = Some(tf);
            coord.anti_cheat_enabled = true;
            coord.sessions.get_mut(&sess).unwrap().client_sim_ready = true;
            coord.movement_validator.register_player(10, p_local);

            for i in 1..=12 {
                let p = [p_local[0] + (i as f32) * 0.4, p_local[1], p_local[2]];
                let st = encode_dayz_player_update_state_array(p, [0.0, 0.0, 0.0, 1.0]);
                let pkt = ReplicationMessage::UpdateDayZPlayer(UpdateDayZPlayerMsg {
                    object_id: p_oid,
                    update_state: Some(st.to_vec()),
                    input_for_remotes: None,
                })
                .encode_framed()
                .unwrap();
                coord.handle_game_message(&mut input, sess, src, &pkt, &journal);
            }
            assert!(coord.sessions.contains_key(&sess));

            let cur = coord.sessions[&sess].spawn_pos;
            let ok_high = [cur[0], 44.5, cur[2]];
            let st_ok = encode_dayz_player_update_state_array(ok_high, [0.0, 0.0, 0.0, 1.0]);
            let pkt_ok = ReplicationMessage::UpdateDayZPlayer(UpdateDayZPlayerMsg {
                object_id: p_oid,
                update_state: Some(st_ok.to_vec()),
                input_for_remotes: None,
            })
            .encode_framed()
            .unwrap();
            coord.handle_game_message(&mut input, sess, src, &pkt_ok, &journal);
            assert!(coord.sessions.contains_key(&sess), "y = terrain + 34.5 must not kick");

            let bad_high = [cur[0], 45.1, cur[2]];
            let st_bad = encode_dayz_player_update_state_array(bad_high, [0.0, 0.0, 0.0, 1.0]);
            let pkt_bad = ReplicationMessage::UpdateDayZPlayer(UpdateDayZPlayerMsg {
                object_id: p_oid,
                update_state: Some(st_bad.to_vec()),
                input_for_remotes: None,
            })
            .encode_framed()
            .unwrap();
            coord.handle_game_message(&mut input, sess, src, &pkt_bad, &journal);
            assert!(!coord.sessions.contains_key(&sess), "y > terrain + 35.0 on RejectedDisconnect must kick");
        }

        // 2. Open flat ground infected hits land across Prone, Crouch, and Erect stances.
        let pos = [6500.0, 10.0, 2500.0];
        {
            let (mut coord, mut input, sess, _, _, journal) = make_coord_and_player(pos);
            let uid = coord.sessions[&sess].uid.clone();
            let dpnid = coord.sessions[&sess].dpnid.max(1) as u32;
            coord
                .world_runtime
                .set_server_state(dayz_world::entity::MIN_SERVER_STATE_FOR_CREATE);
            coord.world_runtime.register_client(dpnid).unwrap();
            let sp_res = coord
                .world_runtime
                .spawn_player(
                    dpnid,
                    dayz_world::world_runtime::PlayerSpawnRequest {
                        full_name: "Tester".to_owned(),
                        face: "SurvivorM_Boris".to_owned(),
                        position: pos,
                        yaw_radians: 0.0,
                        stance: 0,
                        snap_to_terrain: false,
                    },
                    0,
                )
                .unwrap();
            coord.world_runtime.set_client_replication_ready(dpnid, true);
            coord.dpnid_to_session.insert(dpnid, sess);
            if let Some(s) = coord.sessions.get_mut(&sess) {
                s.world_net_id = Some(sp_res.net_id);
                s.world_object_id = Some(sp_res.object_id);
                s.spawn_protected_until_ms = 0;
            }
            let z_pos = [pos[0], pos[1], pos[2] + 1.3];
            let cid = coord
                .creature_ai
                .spawn_agent(CreatureKind::Infected, "ZmbM_PatrolNormal_Autumn", z_pos, 10.0, None)
                .unwrap();
            let cnid = coord
                .world_runtime
                .spawn_world_object(
                    NetworkObjectSpec {
                        kind: EntityKind::DayZCreature,
                        shape: "ZmbM_PatrolNormal_Autumn".to_owned(),
                        position: z_pos,
                        orientation: crate::dayz_server::stage5::yaw_to_mat3(std::f32::consts::PI),
                        ..Default::default()
                    },
                    0,
                )
                .unwrap();
            let coid = coord.world_runtime.registry().get(cnid).unwrap().object_id;
            coord.creature_ai.bind_net_id(cid, cnid);
            coord.creature_by_object_id.insert(coid, cid);
            coord.creature_by_net_id.insert(cnid, cid);
            coord.creature_bindings.insert(cid, (cnid, coid));
            coord.force_replication_refresh = true;
            coord.tick_world(&mut input, 1_000, &journal);
            coord.tick_world(&mut input, 2_000, &journal);
            coord.session_creature_synced.entry(sess).or_default().insert(cid);
            let _ = coord.creature_ai.apply_damage_with_attacker(cid, 1.0, Some(u64::from(dpnid)));

            coord.static_building_colliders = StaticBuildingColliderIndex::empty();
            for stance in [PlayerStance::Prone, PlayerStance::Crouch, PlayerStance::Erect] {
                coord.enforce_mission.player_sim_mut(&uid).unwrap().stance = stance;
                coord.enforce_mission.player_sim_mut(&uid).unwrap().vitals.health = 100.0;
                for i in 0..40 {
                    let t = coord.elapsed_ms() + (i + 1) * 50;
                    coord.step_creature_ai(&mut input, t, 0.05, &journal);
                    if coord.enforce_mission.player_sim(&uid).unwrap().vitals.health < 100.0 {
                        break;
                    }
                }
                assert!(
                    coord.enforce_mission.player_sim(&uid).unwrap().vitals.health < 100.0,
                    "open flat ground {stance:?} should get hit"
                );
            }
        }

        // 3. InteractBuilding -1 negative door index logs failure cleanly.
        {
            let (mut coord, mut input, sess, _, src, journal) = make_coord_and_player(pos);
            let pkt = ReplicationMessage::InteractBuilding(InteractBuildingMsg {
                building: 0x8004_0000_AAAA_0001,
                door: -1,
            })
            .encode_framed()
            .unwrap();
            coord.handle_game_message(&mut input, sess, src, &pkt, &journal);
            assert_eq!(coord.door_fail_log_count, 1);
        }
    }

    #[test]
    fn empty_bizon_mag_skips_apple_overflows_to_ground_and_tripwire_refreshes_grace_and_traps_persist() {
        let pos = [6500.0, 10.0, 2500.0];
        let (mut coord, mut input, sess, p_oid, src, journal) = make_coord_and_player(pos);

        // 1. Put an Apple and a Jeans_Blue (capacity=4, pre-filled with 3 items -> 1 free slot) on the player.
        let (apple_nid, apple_oid) = spawn_item_for(&mut coord, "Apple", pos, None, 0);
        let _ = coord.world_runtime.move_inventory_item(
            apple_nid,
            CreateLocation::Attachment {
                parent_net_id: p_oid,
                slot_id: 1,
            },
            0,
        );
        let (pants_nid, pants_oid) = spawn_item_for(&mut coord, "Jeans_Blue", pos, None, 0);
        let _ = coord.world_runtime.move_inventory_item(
            pants_nid,
            CreateLocation::Attachment {
                parent_net_id: p_oid,
                slot_id: 2,
            },
            0,
        );
        for idx in 0..3 {
            let (filler_nid, _) = spawn_item_for(&mut coord, "Rag", pos, None, 0);
            let _ = coord.world_runtime.move_inventory_item(
                filler_nid,
                CreateLocation::Cargo {
                    parent_net_id: pants_oid,
                    cargo_idx: 0,
                    row: idx,
                    col: 0,
                    flip: false,
                },
                0,
            );
        }

        // Empty Mag_Bizon_64Rnd (64 rounds -> 25 + 25 + 14 across 3 Ammo_9x19 stacks).
        // Apple must NOT be chosen; Pants takes 1 stack (25) to hit capacity 4; remaining 2 stacks overflow to Ground!
        let (bizon_nid, bizon_oid) = spawn_item_for(&mut coord, "Mag_Bizon_64Rnd", pos, Some(p_oid), 0);
        coord.session_hands_item.insert(sess, bizon_oid);
        send_standard_action(&mut coord, &mut input, sess, src, 153, Some(bizon_oid), None, pos, &journal);
        coord.tick_continuous_actions(&mut input, 3_000);
        assert_eq!(coord.magazine_ammo[&bizon_nid], 0);
        assert!(coord.world_runtime.registry().children_of(apple_nid).is_empty(), "Apple must never be a cargo parent");
        let ammo_stacks: Vec<_> = coord
            .world_runtime
            .registry()
            .iter_active()
            .filter(|o| o.shape == "Ammo_9x19")
            .collect();
        assert_eq!(ammo_stacks.len(), 3);
        let in_pants = ammo_stacks.iter().filter(|o| o.parent_net_id == Some(pants_nid)).count();
        let on_ground = ammo_stacks.iter().filter(|o| o.parent_net_id.is_none()).count();
        assert_eq!(in_pants, 1);
        assert_eq!(on_ground, 2);
        let total_9x19: u16 = ammo_stacks
            .iter()
            .map(|o| coord.magazine_ammo.get(&o.net_id).copied().unwrap_or(0))
            .sum();
        assert_eq!(total_9x19, 64);
        assert_ne!(apple_oid, 0);

        // 2. TripwireTrap attach refreshes 2.5s arming grace period from attach time (not stale deploy time).
        let (tw_nid, tw_oid) = spawn_item_for(&mut coord, "TripwireTrap", pos, Some(p_oid), 3_000);
        send_standard_action(&mut coord, &mut input, sess, src, 80, Some(tw_oid), None, pos, &journal);
        coord.tick_continuous_actions(&mut input, 6_000);
        let deploy_ready_ms = coord.combat_traps.traps[&tw_oid].arm_ready_ms;
        let tw_pos = coord.world_runtime.registry().get(tw_nid).unwrap().position;
        coord.started_at -= std::time::Duration::from_millis(10_000);
        let attach_t = coord.elapsed_ms();
        coord.sessions.get_mut(&sess).unwrap().spawn_pos = tw_pos;
        let (nade_nid, nade_oid) = spawn_item_for(&mut coord, "M67Grenade", tw_pos, Some(p_oid), attach_t);
        send_standard_action(&mut coord, &mut input, sess, src, 26, Some(nade_oid), Some(tw_oid), tw_pos, &journal);
        let refreshed_ready_ms = coord.combat_traps.traps[&tw_oid].arm_ready_ms;
        assert!(refreshed_ready_ms > deploy_ready_ms);
        assert!(refreshed_ready_ms >= attach_t + COMBAT_TRAP_ARMING_GRACE_MS);

        // Next tick 1ms before refreshed arm_ready_ms must NOT self-detonate while placer is still standing on the tripwire!
        coord.tick_combat_traps(&mut input, refreshed_ready_ms - 1, &journal);
        assert!(coord.combat_traps.is_armed(tw_oid));
        assert!(coord.world_runtime.registry().get(nade_nid).is_some());
        assert!(coord.enforce_mission.player_sim("trap-tester-1").unwrap().vitals.is_alive());

        // 3. Placed traps/explosives persist to world_store and clear on detonation.
        let store_dir = std::env::temp_dir().join(format!(
            "dayz_combat_traps_persist_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&store_dir);
        std::fs::create_dir_all(&store_dir).unwrap();
        coord.world_store = Some(dayz_enforce::world_storage::AsyncWorldObjectStore::open(&store_dir).unwrap());
        let (bt_nid, bt_oid) = spawn_item_for(&mut coord, "BearTrap", pos, Some(p_oid), 11_000);
        send_standard_action(&mut coord, &mut input, sess, src, 80, Some(bt_oid), None, pos, &journal);
        coord.tick_continuous_actions(&mut input, 14_000);
        assert!(coord.world_store_dirty);
        assert!(coord.ce_persisted_ids.contains_key(&bt_nid));
        let saved_bt_id = coord.ce_persisted_ids[&bt_nid];
        assert!(
            coord
                .world_store
                .as_ref()
                .unwrap()
                .get(saved_bt_id)
                .is_some_and(|o| o.classname == "BearTrap")
        );

        let (mine_nid, mine_oid) = spawn_item_for(&mut coord, "LandMineTrap", pos, Some(p_oid), 14_000);
        send_standard_action(&mut coord, &mut input, sess, src, 80, Some(mine_oid), None, pos, &journal);
        coord.tick_continuous_actions(&mut input, 17_000);
        let saved_mine_id = coord.ce_persisted_ids[&mine_nid];
        assert!(
            coord
                .world_store
                .as_ref()
                .unwrap()
                .get(saved_mine_id)
                .is_some_and(|o| o.classname == "LandMineTrap")
        );
        let mine_pos = coord.world_runtime.registry().get(mine_nid).unwrap().position;
        coord.sessions.get_mut(&sess).unwrap().spawn_pos = mine_pos;
        coord.tick_combat_traps(&mut input, 20_000, &journal);
        assert!(!coord.ce_persisted_ids.contains_key(&mine_nid));
        assert!(coord.world_store.as_ref().unwrap().get(saved_mine_id).is_none());
        coord.world_store.take();
        let _ = std::fs::remove_dir_all(&store_dir);
    }
}
