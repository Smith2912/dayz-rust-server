//! Authoritative item interactions. Object ids are bound at action start and
//! checked again at completion, including after hand changes and disconnects.
use super::super::action_manager::{consumable_from_classname, lookup_action_meta};
use super::*;
use dayz_world::traversal::Feature;

#[derive(Default, Debug)]
pub(super) struct FieldState {
    pub(super) roasting: HashMap<SessionId, u64>,
    pub(super) food_stages: HashMap<u64, FoodStageType>,
    pub(super) blood: HashMap<u64, BloodType>,
    pub(super) contaminated: HashSet<u64>,
    pub(super) buried: HashMap<u64, u64>,
    traps: HashMap<u64, u64>,
    pub(super) deployed: HashSet<u64>,
    pub(super) plots: HashMap<u64, Plot>,
    pub(super) codes: HashMap<u64, CombinationLockState>,
    harvested: HashMap<u64, u64>,
}

use super::super::field_rules::{Crop, Plot, decode_plot, encode_plot, transfer};

impl FieldState {
    pub(super) fn restore_plot(&mut self, oid: u64, data: &[u8], now: u64) {
        if let Some(plot) = decode_plot(data, now) {
            self.plots.insert(oid, plot);
        }
    }

    pub(super) fn locked(&self, oid: u64) -> bool {
        self.buried.contains_key(&oid)
            || self.deployed.contains(&oid)
            || self.plots.contains_key(&oid)
    }
    pub(super) fn remove(&mut self, oid: u64) {
        self.roasting.retain(|_, o| *o != oid);
        self.codes.remove(&oid);
        self.food_stages.remove(&oid);
        self.blood.remove(&oid);
        self.contaminated.remove(&oid);
        self.buried.remove(&oid);
        self.deployed.remove(&oid);
        self.traps.remove(&oid);
        self.plots.remove(&oid);
    }
}

pub(super) fn warmth(low: &str) -> Option<f32> {
    if low.contains("jacket") || low.contains("coat") {
        Some(0.42)
    } else if low.contains("shirt") || low.contains("hoodie") || low.contains("sweater") {
        Some(0.25)
    } else if low.contains("pants") || low.contains("jeans") || low.contains("trousers") {
        Some(0.22)
    } else if ["gloves", "boots", "shoes", "hat", "cap", "balaclava"]
        .iter()
        .any(|s| low.contains(s))
    {
        Some(0.09)
    } else {
        None
    }
}

fn close(a: [f32; 3], b: [f32; 3]) -> bool {
    (a[0] - b[0]).hypot(a[2] - b[2]).hypot(a[1] - b[1]) <= 3.0
}

pub(super) fn vessel(name: &str) -> bool {
    matches!(
        name.to_ascii_lowercase().as_str(),
        "canteen" | "waterbottle" | "pot"
    )
}

pub(super) fn is_animal_snare_trap(classname: &str) -> bool {
    let low = classname.trim().to_ascii_lowercase();
    matches!(
        low.as_str(),
        "trap_rabbitsnare"
            | "rabbitsnaretrap"
            | "trap_fishnet"
            | "fishnettrap"
            | "trap_smallfish"
            | "smallfishtrap"
            | "snaretrap"
    )
}

impl Stage4Coordinator {
    pub(super) fn patient(
        &self,
        actor: SessionId,
        id: i32,
        target: Option<u64>,
    ) -> Option<SessionId> {
        if !lookup_action_meta(id)?.has_target {
            return Some(actor);
        }
        let p = self.sessions.get(&actor)?.spawn_pos;
        let oid = target.filter(|&o| o != 0)?;
        let other = self
            .sessions
            .values()
            .find(|s| s.world_object_id == Some(oid) && s.session != actor)?;
        (close(p, other.spawn_pos) && self.enforce_mission.player_sim(&other.uid)?.is_alive())
            .then_some(other.session)
    }

    pub(super) fn field_item_blocked(&self, oid: u64, player_pos: [f32; 3]) -> bool {
        if self.field.locked(oid) {
            return true;
        }
        let registry = self.world_runtime.registry();
        registry
            .get_by_object_id(oid)
            .and_then(|obj| self.root_entity_of(obj.net_id))
            .and_then(|(nid, _, _)| registry.get(nid))
            .is_some_and(|root| {
                self.field.buried.contains_key(&root.object_id)
                    || self.throws.contains_key(&root.net_id)
                    || (root.kind == EntityKind::DayZCreature
                        && !self.can_loot_creature(root.net_id, player_pos))
            })
    }

    pub(super) fn can_loot_creature(&self, nid: NetId, p: [f32; 3]) -> bool {
        let Some(body) = self.world_runtime.registry().get(nid) else {
            return false;
        };
        let q = body.position;
        body.kind == EntityKind::DayZCreature
            && body.is_destroyed
            && close(p, q)
            && !self
                .static_building_colliders
                .segment_intersects_static([p[0], p[1] + 0.9, p[2]], [q[0], q[1] + 0.5, q[2]])
    }

    pub(super) fn accessible(&self, sid: SessionId, oid: u64) -> Option<(NetId, String)> {
        let s = self.sessions.get(&sid)?;
        let obj = self.world_runtime.registry().get_by_object_id(oid)?;
        let (root, kind, pos) = self.root_entity_of(obj.net_id)?;
        let root_oid = self.world_runtime.registry().get(root)?.object_id;
        if kind == EntityKind::DayZPlayer {
            if Some(root) != s.world_net_id {
                return None;
            }
        } else if (kind == EntityKind::DayZCreature && !self.can_loot_creature(root, s.spawn_pos))
            || !close(s.spawn_pos, pos)
            || self.field.buried.contains_key(&root_oid)
            || self.throws.contains_key(&root)
        {
            return None;
        }
        if obj.kind != EntityKind::Item || obj.is_destroyed {
            return None;
        }
        Some((obj.net_id, obj.shape.to_ascii_lowercase()))
    }

    pub(super) fn can_act(&self, sid: SessionId, id: i32) -> bool {
        self.sessions
            .get(&sid)
            .and_then(|s| self.enforce_mission.player_sim(&s.uid))
            .is_some_and(|s| s.is_alive() && !s.is_unconscious && (!s.is_restrained || id == 123))
    }

    // Both instantaneous and timed actions use this check. Never infer a
    // patient from an invalid network id or substitute a new item mid-action.
    pub(super) fn validate_use(
        &self,
        sid: SessionId,
        id: i32,
        kind: ResolvedActionKind,
        item: Option<u64>,
        target: Option<u64>,
        hit: Option<[f32; 3]>,
    ) -> bool {
        use ResolvedActionKind::*;
        if !self.can_act(sid, id) {
            return false;
        }
        let p = self.sessions[&sid].spawn_pos;
        if matches!(id, 17 | 18 | 130 | 192) {
            let Some(oid) = item.filter(|oid| self.session_hands_item.get(&sid) == Some(oid)) else {
                return false;
            };
            let Some((nid, name)) = self.accessible(sid, oid) else {
                return false;
            };
            let correct_device = if id == 192 {
                name == "megaphone"
            } else {
                matches!(name.as_str(), "personalradio" | "baseradio")
            };
            return correct_device && (!matches!(id, 130 | 192)
                || self.active_energy_items.get(&nid)
                    .is_some_and(|power| power.switched_on && power.energy_remaining > 0.0));
        }
        if kind == DrinkWaterSource && id == 159 {
            return hit.is_some_and(|h| {
                close(p, h)
                    && self
                        .water_at(h)
                        .is_some_and(|w| w.fresh && (w.level - h[1]).abs() < 0.65)
            });
        }
        if kind == DrinkWaterSource {
            return hit.is_some_and(|h| {
                close(p, h)
                    && (self
                        .static_building_colliders
                        .features
                        .at(Feature::Pump, h, target, 2.0)
                        .or_else(|| {
                            target.and_then(|_| {
                                self.static_building_colliders
                                    .features
                                    .at(Feature::Pump, h, None, 2.0)
                            })
                        })
                        .is_some()
                        || target
                            .and_then(|o| self.world_runtime.registry().get_by_object_id(o))
                            .is_some_and(|obj| {
                                let name = obj.shape.to_ascii_lowercase();
                                close(p, obj.position)
                                    && (name.contains("well")
                                        || name.contains("waterpump")
                                        || name.contains("trough"))
                            }))
            });
        }
        if matches!(
            kind,
            Craft { .. }
                | BuildOrDismantle { .. }
                | CookOnStick
                | IgniteFireplace
                | ExtinguishFireplace
        ) {
            let needs_target = lookup_action_meta(id).is_some_and(|m| m.has_target);
            if needs_target && target.and_then(|o| self.accessible(sid, o)).is_none() {
                return false;
            }
            if id != 155
                && !(id == 132 && item.is_none())
                && !(matches!(id, 199 | 288 | 289 | 290) && item.is_none())
                && item.and_then(|o| self.accessible(sid, o)).is_none()
            {
                return false;
            }
            if item.is_some() && item == target {
                return false;
            }
        }
        if matches!(id, 215 | 216) {
            return item
                .and_then(|o| self.accessible(sid, o))
                .is_some_and(|(_, tool)| tool.contains("sewingkit") || tool.contains("ducttape"))
                && target
                    .and_then(|o| self.accessible(sid, o))
                    .is_some_and(|(_, name)| name.contains("tent"));
        }
        if matches!(kind, DropOrSwapItem { .. } | OpenItem) {
            return item.is_some_and(|oid| {
                !self.field_item_blocked(oid, p) && self.accessible(sid, oid).is_some()
            });
        }
        if kind == NoOpAccepted {
            return !matches!(id, 2 | 3 | 110..=117 | 145..=147 | 163 | 164 | 176 | 239);
        }
        if kind == Field {
            if matches!(id, 78 | 144) {
                let Some(oid) = item.filter(|oid| self.session_hands_item.get(&sid) == Some(oid))
                else {
                    return false;
                };
                let Some((_, tool)) = self.accessible(sid, oid) else {
                    return false;
                };
                let Some(body) =
                    target.and_then(|o| self.world_runtime.registry().get_by_object_id(o))
                else {
                    return false;
                };
                if id == 78
                    && !(tool.contains("knife") || tool.contains("machete") || tool == "hatchet")
                {
                    return false;
                }
                if id == 144
                    && !matches!(
                        tool.as_str(),
                        "shovel" | "fieldshovel" | "pickaxe" | "farminghoe"
                    )
                {
                    return false;
                }
                if body.kind == EntityKind::DayZPlayer {
                    return body.is_destroyed && close(p, body.position);
                }
                return self.can_loot_creature(body.net_id, p)
                    && self
                        .creature_by_net_id
                        .get(&body.net_id)
                        .and_then(|cid| self.creature_ai.agent(*cid))
                        .is_some_and(|a| {
                            !a.alive && (id == 144 || a.kind != CreatureKind::Infected)
                        });
            }
            if !matches!(id, 22 | 56 | 193 | 197 | 212 | 249..=251 | 257 | 258)
                && item.and_then(|oid| self.accessible(sid, oid)).is_none()
            {
                return false;
            }
            if matches!(id,13..=15|26|57|87..=90|139|142|148|181|187|188|193|210|249..=251|257|258)
                && target.and_then(|oid| self.accessible(sid, oid)).is_none()
            {
                return false;
            }
        }
        if kind == EnterLadder {
            let session = &self.sessions[&sid];
            return session.seated_vehicle_oid.is_none()
                && self
                    .enforce_mission
                    .player_sim(&session.uid)
                    .is_some_and(|sim| sim.medical.movement_limit().is_none())
                && self.is_near_ladder_structure(p, target);
        }
        if matches!(
            kind,
            BandageTarget
                | ForceFeedTarget(_)
                | Treatment
                | GiveBloodOrSaline
                | Splint
                | Restrain
                | Unrestrain
                | CheckPulse
        ) && self.patient(sid, id, target).is_none()
        {
            return false;
        }
        if matches!(kind, CheckPulse | Unrestrain) || id == 158 {
            return true;
        }
        if !matches!(
            kind,
            Consumable(_)
                | BandageTarget
                | ForceFeedTarget(_)
                | Treatment
                | GiveBloodOrSaline
                | Splint
                | Restrain
        ) {
            return true;
        }
        let Some((nid, low)) = item.and_then(|o| self.accessible(sid, o)) else {
            return false;
        };
        if self
            .world_runtime
            .item_quantity(nid)
            .is_some_and(|q| q.quantity <= 0.)
        {
            return false;
        }
        match kind {
            BandageTarget | Consumable(ConsumableEffect::Medical(_)) => {
                consumable_from_classname(&low) == Some(ConsumableEffect::medical_bandage())
            }
            ForceFeedTarget(e) | Consumable(e) => consumable_from_classname(&low) == Some(e),
            Splint => low == "splint",
            Restrain => {
                ["handcuffs", "rope", "ducttape", "metalwire", "barbedwire"].contains(&low.as_str())
            }
            GiveBloodOrSaline if matches!(id, 96 | 97) => {
                low == "bloodbagiv" && item.is_some_and(|o| self.field.blood.contains_key(&o))
            }
            GiveBloodOrSaline => low == "salinebagiv",
            Treatment => match id {
                4 | 5 => low.contains("thermometer"),
                6 | 7 => {
                    low.contains("disinfect") || low.contains("iodine") || low.contains("alcohol")
                }
                29 | 30 => ["epinephrine", "morphine", "anticheminjector", "poxantidote"]
                    .contains(&low.as_str()),
                31 | 32 => low == "epinephrine",
                33 | 34 => low == "morphine",
                62 | 63 => {
                    low.contains("tablet")
                        || low.contains("vitamin")
                        || low.contains("tetracycline")
                }
                92 | 93 => low.contains("defibrillator"),
                94 | 95 => low.contains("bloodtest"),
                100 | 101 => low == "bloodbagempty",
                102 | 103 => low.contains("syringe") || low.contains("collectionkit"),
                _ => false,
            },
            _ => true,
        }
    }

    pub(super) fn finish_field<
        I: DatagramIo,
        N: ControlNotifier,
        A: MissAdmissionPolicy,
        C: ProcessedServices,
    >(
        &mut self,
        server: &mut ServerInputRuntime<I, N, A, C>,
        sid: SessionId,
        id: i32,
        main: Option<u64>,
        target: Option<u64>,
        hit: Option<[f32; 3]>,
        component: Option<i32>,
        now: u64,
    ) -> Option<()> {
        let s = self.sessions.get(&sid)?;
        let (p, yaw) = (s.spawn_pos, s.spawn_yaw);
        let oid = main.unwrap_or_default();
        let toid = target.unwrap_or_default();
        let held = self.accessible(sid, oid);
        let item = held.as_ref().map_or("", |(_, c)| c.as_str());
        let other = self.accessible(sid, toid);
        let target_name = other.as_ref().map_or("", |(_, c)| c.as_str());
        let point = hit.filter(|&h| close(p, h));
        let ahead = [p[0] + yaw.sin(), p[1], p[2] + yaw.cos()];
        if hit.is_some() && point.is_none() && hit != Some([0.; 3]) {
            return None;
        }
        let dig = matches!(item, "shovel" | "fieldshovel" | "pickaxe" | "farminghoe");
        let cut = item.contains("knife") || item.contains("machete") || item == "hatchet";
        let mut wear = 0.;
        let mut consume = 0.;
        let mut output = None;
        let mut count = 1;
        match id {
            56 | 197 => {
                let (nid, device) = self
                    .world_runtime
                    .collect_children_bfs(s.world_net_id?, MAX_INVENTORY_ITEMS)
                    .into_iter()
                    .filter_map(|nid| self.world_runtime.registry().get(nid))
                    .find(|obj| {
                        obj.shape.to_ascii_lowercase().contains("nvg")
                            && matches!(
                                self.world_runtime.item_location(obj.net_id),
                                Some(
                                    CreateLocation::Attachment { .. }
                                        | CreateLocation::Hands { .. }
                                )
                            )
                    })
                    .map(|obj| (obj.net_id, obj.object_id))?;
                let on = !self
                    .active_energy_items
                    .get(&nid)
                    .is_some_and(|v| v.switched_on);
                self.execute_toggle_energy_item(server, sid, Some(device), None, on, now);
            }
            79 | 80
                if matches!(
                    item,
                    "fencekit" | "watchtowerkit" | "shelterkit" | "territoryflagkit"
                ) =>
            {
                let class = match item {
                    "fencekit" => "Fence",
                    "watchtowerkit" => "Watchtower",
                    "shelterkit" => "ShelterSite",
                    _ => "TerritoryFlag",
                };
                self.usable_supply(sid, oid)?;
                let h = point.unwrap_or(ahead);
                let pos = self.snap_pos_to_terrain(h[0], p[1], h[2]);
                if !close(p, pos) || self.water_at(pos).is_some() {
                    return None;
                }
                let nid = self
                    .world_runtime
                    .spawn_world_object(
                        NetworkObjectSpec {
                            kind: EntityKind::Item,
                            shape: class.into(),
                            position: pos,
                            orientation: yaw_to_mat3(yaw),
                            ..Default::default()
                        },
                        now,
                    )
                    .ok()?;
                let new_oid = self.world_runtime.registry().get(nid)?.object_id;
                let st = BaseStructureState::new(new_oid, class, pos, yaw);
                self.field.deployed.insert(new_oid);
                self.broadcast_base_structure_sync(server, nid, &st, Some(sid));
                self.base_structures.insert(nid, st);
                self.save_structure(nid);
                self.force_replication_refresh = true;
                consume = 1.;
            }
            79..=81 if (id != 81 && item.contains("tent")) || is_animal_snare_trap(item) => {
                let (nid, _) = held.as_ref()?;
                let pos = point.unwrap_or(ahead);
                let pos = self.snap_pos_to_terrain(pos[0], p[1], pos[2]);
                if !close(p, pos)
                    || self.field.locked(oid)
                    || self.water_at(pos).is_some() && item.contains("tent")
                {
                    return None;
                }
                self.relocate(
                    server,
                    sid,
                    *nid,
                    CreateLocation::Ground {
                        position: pos,
                        quat: quat_from_yaw(yaw),
                    },
                    now,
                )?;
                self.field.deployed.insert(oid);
                if item.contains("tent") {
                    let shape = &self.world_runtime.registry().get(*nid)?.shape;
                    let mut st = BaseStructureState::new(oid, shape, pos, yaw);
                    st.has_base = true;
                    self.broadcast_base_structure_sync(server, *nid, &st, Some(sid));
                    self.base_structures.insert(*nid, st);
                    self.save_structure(*nid);
                } else {
                    self.field.traps.insert(oid, now + 300_000);
                }
            }
            26 | 57 if self.field.deployed.contains(&toid) && oid != toid => {
                let nid = held.as_ref()?.0;
                if (id == 26 && !is_animal_snare_trap(target_name))
                    || (id == 57 && !target_name.contains("tent"))
                {
                    return None;
                }
                let slot_id = component.filter(|&c| c >= 0)?;
                self.relocate(
                    server,
                    sid,
                    nid,
                    CreateLocation::Attachment {
                        parent_net_id: toid,
                        slot_id,
                    },
                    now,
                )?;
                self.persist_root_container_if_needed(nid);
            }
            193 if is_animal_snare_trap(target_name) => {
                if self
                    .world_runtime
                    .registry()
                    .get(other.as_ref()?.0)?
                    .parent_net_id
                    .is_some()
                {
                    return None;
                }
                self.field.deployed.insert(toid);
                self.field.traps.entry(toid).or_insert(now + 300_000);
            }
            257 | 258 if target_name.contains("tent") => {
                let nid = other.as_ref()?.0;
                let st = self.base_structures.get_mut(&nid)?;
                if id == 257 {
                    st.is_opened = !st.is_opened;
                    st.sync_parts_01 = i32::from(st.is_opened);
                    let snap = st.clone();
                    self.save_structure(nid);
                    self.broadcast_base_structure_sync(server, nid, &snap, Some(sid));
                } else {
                    if !self.world_runtime.registry().children_of(nid).is_empty() {
                        return None;
                    }
                    let mut packed = self.base_structures.remove(&nid)?;
                    packed.sync_parts_01 = 0;
                    packed.is_opened = false;
                    packed.has_base = false;
                    self.broadcast_base_structure_sync(server, nid, &packed, Some(sid));
                    if let Some(store) = self.world_store.as_mut() {
                        let saved = *self.ce_persisted_ids.entry(nid).or_insert(toid);
                        let _ = store.upsert(PersistedWorldObject {
                            object_id: saved,
                            kind: WorldObjectKind::DynamicLoot,
                            classname: packed.classname,
                            position: packed.position,
                            yaw: packed.yaw,
                            health01: self.item_health.get(&nid).copied().unwrap_or(100.) / 100.,
                            state_flags: 0,
                            payload: encode_world_container_payload(
                                self.world_runtime.item_wetness(nid),
                                None,
                                &[],
                            ),
                        });
                        self.world_store_dirty = true;
                    }
                    self.field.deployed.remove(&toid);
                }
            }
            82..=85 | 165 | 212 => {
                let (feature, product) = match id {
                    82 if item.contains("axe") || item == "hatchet" => (Feature::Tree, "WoodenLog"),
                    83 if cut || item.contains("axe") => (Feature::Bush, "LongWoodenStick"),
                    84 | 85 if item == "pickaxe" || item == "sledgehammer" => {
                        (Feature::Rock, "Stone")
                    }
                    165 if cut => (Feature::Tree, "Bark_Oak"),
                    212 => (Feature::Bush, "WoodenStick"),
                    _ => return None,
                };
                let pt = point?;
                let source = self
                    .static_building_colliders
                    .features
                    .at(feature, pt, target, 2.0)
                    .or_else(|| {
                        target.and_then(|_| {
                            self.static_building_colliders
                                .features
                                .at(feature, pt, None, 2.0)
                        })
                    })?
                    .building_oid;
                if self
                    .field
                    .harvested
                    .get(&source)
                    .is_some_and(|&until| until > now)
                {
                    return None;
                }
                self.field.harvested.insert(source, now + 60_000);
                output = Some(product);
                if id != 212 {
                    wear = 4.
                }
            }
            166 if dig || cut => {
                output = Some("Worm");
                wear = 1.
            }
            213 if item == "longwoodenstick" => {
                consume = 1.;
                output = Some("WoodenStick");
                count = 2;
            }
            142 if item.contains("saw") && target_name == "woodenlog" => {
                self.apply_item_wear_or_consume(server, sid, toid, 1., true, 0., now);
                output = Some("WoodenPlank");
                count = 4;
                wear = 3.;
            }
            214 if item.contains("fishingrod") => {
                let h = point?;
                let water = self.water_at(h)?;
                if (water.level - h[1]).abs() > 0.75 {
                    return None;
                }
                output = Some(if water.fresh { "Carp" } else { "Mackerel" });
                wear = 3.;
            }
            91 | 124 | 127 | 187 | 188 | 194 | 195 => {
                if !vessel(item) {
                    return None;
                }
                let nid = held.as_ref()?.0;
                let q = self.world_runtime.item_quantity(nid)?;
                match id {
                    194 | 195 => self.set_volume(server, sid, nid, 0., now)?,
                    187 | 188 => {
                        if !vessel(target_name) || oid == toid {
                            return None;
                        }
                        let second = other.as_ref()?.0;
                        let (src, dst) = if id == 187 {
                            (second, nid)
                        } else {
                            (nid, second)
                        };
                        let a = self.world_runtime.item_quantity(src)?;
                        let b = self.world_runtime.item_quantity(dst)?;
                        let (remaining, filled) = transfer(a.quantity, b.quantity, b.quantity_max)?;
                        let dirty = self
                            .field
                            .contaminated
                            .contains(&self.world_runtime.registry().get(src)?.object_id);
                        self.set_volume(server, sid, src, remaining, now)?;
                        self.set_volume(server, sid, dst, filled, now)?;
                        if dirty {
                            self.field
                                .contaminated
                                .insert(self.world_runtime.registry().get(dst)?.object_id);
                        }
                    }
                    _ => {
                        let h = point?;
                        let dirty = if id == 127 {
                            if self.environment.weather().snowfall <= 0.0 {
                                return None;
                            }
                            false
                        } else if self
                            .static_building_colliders
                            .features
                            .at(Feature::Pump, h, target, 1.0)
                            .is_some()
                        {
                            false
                        } else {
                            let w = self.water_at(h)?;
                            if !w.fresh || (w.level - h[1]).abs() > 0.6 {
                                return None;
                            }
                            true
                        };
                        if q.quantity >= q.quantity_max {
                            return None;
                        }
                        self.set_volume(server, sid, nid, q.quantity_max, now)?;
                        if dirty {
                            self.field.contaminated.insert(oid);
                        }
                    }
                }
            }
            22 | 86 if dig || id == 22 => {
                let h = if id == 86 {
                    point.unwrap_or(ahead)
                } else {
                    let h = point?;
                    let (_, model) = self.static_building_doors.get_building(toid)?;
                    if !model.class_name.to_ascii_lowercase().contains("greenhouse") {
                        return None;
                    }
                    h
                };
                if self
                    .field
                    .plots
                    .keys()
                    .filter_map(|&id| self.world_runtime.registry().get_by_object_id(id))
                    .any(|o| close(o.position, h))
                {
                    return None;
                }
                let pos = self.snap_pos_to_terrain(h[0], p[1], h[2]);
                if !close(p, pos) || self.water_at(pos).is_some() {
                    return None;
                }
                let plot = self.spawn_product("GardenPlot", pos, now)?;
                self.field.plots.insert(plot, [None; 9]);
                self.save_plot(plot, now);
                if id == 86 {
                    wear = 3.;
                }
            }
            28 if item.ends_with("seedspack") => {
                output = Some(Crop::plant(item.strip_suffix("pack")?)?.seed);
                consume = 1.;
                count = 3;
            }
            87 if dig && other.is_some() && self.field.plots.contains_key(&toid) => {
                self.apply_item_wear_or_consume(server, sid, toid, 1., true, 0., now);
                wear = 2.;
            }
            13..=15 | 88..=90 | 148 | 249..=251 if other.is_some() => {
                if matches!(id,13..=15|88..=90|148) {
                    self.usable_supply(sid, oid)?;
                }
                let slot = self
                    .field
                    .plots
                    .get_mut(&toid)?
                    .get_mut(usize::try_from(component?).ok()?)?;
                match id {
                    13 | 14 if slot.is_none() => {
                        *slot = Some(Crop::plant(item)?);
                        consume = 1.;
                    }
                    88 | 148 if vessel(item) => {
                        let nid = held.as_ref()?.0;
                        let q = self.world_runtime.item_quantity(nid)?;
                        if q.quantity < 100. || slot.as_ref()?.watered.is_some() {
                            return None;
                        }
                        self.set_volume(server, sid, nid, q.quantity - 100., now)?;
                        self.field.plots.get_mut(&toid)?[component? as usize]
                            .as_mut()?
                            .watered = Some(now);
                    }
                    89 if item.contains("fertilizer") || item == "lime" => {
                        if slot.as_ref()?.fertilized {
                            return None;
                        }
                        slot.as_mut()?.fertilized = true;
                        consume = 1.;
                    }
                    15 | 90 if item.contains("disinfect") || item.contains("spray") => {
                        if slot.as_ref()?.treated {
                            return None;
                        }
                        slot.as_mut()?.treated = true;
                        consume = 1.;
                    }
                    249 if slot.as_ref()?.watered.is_none() => {
                        output = Some(slot.take()?.seed);
                    }
                    250 => {
                        slot.take()?;
                    }
                    251 => {
                        count = slot.as_ref()?.yield_at(now);
                        if count == 0 {
                            return None;
                        }
                        output = Some(slot.take()?.produce);
                    }
                    _ => return None,
                }
            }
            149 | 179..=181 if warmth(item).is_some() => {
                if id == 179 {
                    self.water_at(point?)?;
                }
                if id == 180 {
                    self.static_building_colliders.features.at(
                        Feature::Pump,
                        point?,
                        target,
                        1.,
                    )?;
                }
                if id == 181 {
                    if !vessel(target_name) {
                        return None;
                    }
                    let n = other.as_ref()?.0;
                    let q = self.world_runtime.item_quantity(n)?;
                    if q.quantity < 100. {
                        return None;
                    }
                    self.set_volume(server, sid, n, q.quantity - 100., now)?;
                }
                let nid = held.as_ref()?.0;
                let wet = if id == 149 {
                    self.world_runtime.item_wetness(nid).min(0.25)
                } else {
                    1.0
                };
                self.world_runtime.set_item_wetness(nid, wet);
            }
            139 if dig => {
                let nid = other.as_ref()?.0;
                let fp = self.fireplaces.get_mut(&nid)?;
                if fp.is_burning || !fp.has_ashes {
                    return None;
                }
                fp.has_ashes = false;
                let snap = fp.clone();
                self.broadcast_fireplace_sync(server, nid, &snap, Some(sid));
                self.save_fire(nid);
                wear = 1.;
            }
            78 | 144 if (id == 78 && cut) || (id == 144 && dig) => {
                if !self.validate_use(sid, id, ResolvedActionKind::Field, main, target, hit) {
                    return None;
                }
                let obj = self.world_runtime.registry().get_by_object_id(toid)?;
                let nid = obj.net_id;
                let pos = obj.position;
                let mut cuts = Vec::new();
                if id == 78 {
                    if obj.kind == EntityKind::DayZPlayer {
                        cuts.extend(["HumanSteakMeat"; 2]);
                    } else {
                        let kind = self
                            .creature_ai
                            .agent(*self.creature_by_net_id.get(&nid)?)?
                            .kind;
                        let portions = match kind {
                            CreatureKind::Hare | CreatureKind::Hen | CreatureKind::Fox => 1,
                            CreatureKind::Bear | CreatureKind::Cow => 4,
                            _ => 2,
                        };
                        cuts.extend(std::iter::repeat_n(creature_drop_classname(kind), portions));
                        match kind {
                            CreatureKind::Bear => cuts.push("BearPelt"),
                            CreatureKind::Wolf => cuts.push("WolfPelt"),
                            CreatureKind::Deer => cuts.push("DeerPelt"),
                            CreatureKind::Boar => cuts.push("WildboarPelt"),
                            _ => {}
                        }
                        cuts.push("Bone");
                        match kind {
                            CreatureKind::Hen => cuts.push("ChickenFeather"),
                            CreatureKind::Hare | CreatureKind::Fox => cuts.push("SmallGuts"),
                            _ => cuts.extend(["Guts", "Lard"]),
                        }
                    }
                }
                for child in self.world_runtime.registry().children_of(nid).to_vec() {
                    self.relocate(
                        server,
                        sid,
                        child,
                        CreateLocation::Ground {
                            position: pos,
                            quat: quat_from_yaw(yaw),
                        },
                        now,
                    )?;
                }
                let mut products = Vec::new();
                for (i, name) in cuts.into_iter().enumerate() {
                    let angle = i as f32 * 2.4;
                    let point = [
                        pos[0] + 0.3 * angle.sin(),
                        pos[1],
                        pos[2] + 0.3 * angle.cos(),
                    ];
                    let Some(oid) = self.spawn_product(name, point, now) else {
                        for product in products {
                            self.despawn_and_broadcast_delete(server, product, None);
                        }
                        return None;
                    };
                    products.push(self.world_runtime.registry().get_by_object_id(oid)?.net_id);
                }
                self.despawn_and_broadcast_delete(server, nid, Some(sid));
                wear = 3.;
            }
            210 if dig
                && ["crate", "chest", "case", "drybag", "drypack"]
                    .iter()
                    .any(|c| target_name.contains(c)) =>
            {
                let nid = other.as_ref()?.0;
                if self
                    .world_runtime
                    .registry()
                    .get(nid)?
                    .parent_net_id
                    .is_some()
                {
                    return None;
                }
                let pos = self.world_runtime.registry().get(nid)?.position;
                let marker = self.spawn_product("UndergroundStash", pos, now)?;
                let marker_nid = self
                    .world_runtime
                    .registry()
                    .get_by_object_id(marker)
                    .map(|o| o.net_id);
                self.relocate(
                    server,
                    sid,
                    nid,
                    CreateLocation::Cargo {
                        parent_net_id: marker,
                        cargo_idx: 0,
                        row: 0,
                        col: 0,
                        flip: false,
                    },
                    now,
                )?;
                self.field.buried.insert(marker, toid);
                if let Some(m_nid) = marker_nid {
                    self.gameplay_rpc.unregister_ground_item(m_nid.raw());
                }
                self.gameplay_rpc.unregister_ground_item(nid.raw());
                for child_nid in self
                    .world_runtime
                    .collect_children_bfs(nid, MAX_INVENTORY_ITEMS)
                {
                    self.gameplay_rpc.unregister_ground_item(child_nid.raw());
                }
                if let Some(store) = self.world_store.as_mut() {
                    if let Some(old_saved) = self.ce_persisted_ids.remove(&nid) {
                        self.world_store_dirty |= store.remove(old_saved).is_some();
                    }
                    self.world_store_dirty |= store.remove(toid).is_some();
                }
                if let Some(marker_nid) = marker_nid {
                    self.persist_container_object(marker_nid);
                }
                wear = 3.;
            }
            211 if dig => {
                let stash = *self.field.buried.get(&toid)?;
                let marker = self.world_runtime.registry().get_by_object_id(toid)?;
                if !close(p, marker.position) {
                    return None;
                }
                let (mn, pos) = (marker.net_id, marker.position);
                let nid = self
                    .world_runtime
                    .registry()
                    .get_by_object_id(stash)?
                    .net_id;
                self.relocate(
                    server,
                    sid,
                    nid,
                    CreateLocation::Ground {
                        position: pos,
                        quat: quat_from_yaw(yaw),
                    },
                    now,
                )?;
                if let Some(obj) = self.world_runtime.registry().get(nid) {
                    let hp01 = self.item_health.get(&nid).copied().unwrap_or(100.0) / 100.0;
                    self.gameplay_rpc.register_ground_item(GroundItemEntry {
                        object_net_id: nid.raw(),
                        classname: obj.shape.clone(),
                        position: Vec3::new(pos[0], pos[1], pos[2]),
                        health01: hp01,
                    });
                }
                self.persist_container_object(nid);
                if let Some(store) = self.world_store.as_mut() {
                    if let Some(saved) = self.ce_persisted_ids.remove(&mn) {
                        self.world_store_dirty |= store.remove(saved).is_some();
                    }
                    self.world_store_dirty |= store.remove(toid).is_some();
                }
                self.field.buried.remove(&toid);
                self.despawn_and_broadcast_delete(server, mn, Some(sid));
                wear = 3.;
            }
            _ => return None,
        }
        if self.field.plots.contains_key(&toid) {
            self.save_plot(toid, now);
        }
        if consume > 0. || wear > 0. {
            let nid = held.as_ref()?.0;
            let all = consume > 0. && self.world_runtime.item_quantity(nid).is_none();
            self.apply_item_wear_or_consume(server, sid, oid, consume, all, wear, now);
        }
        if let Some(product) = output {
            for i in 0..count {
                self.spawn_product(product, [p[0] + 0.15 * f32::from(i), p[1], p[2]], now)?;
            }
        }
        self.db_dirty = true;
        Some(())
    }

    pub(super) fn save_plot(&mut self, oid: u64, now: u64) {
        let Some(plot) = self.field.plots.get(&oid) else {
            return;
        };
        let Some(obj) = self.world_runtime.registry().get_by_object_id(oid) else {
            return;
        };
        let Some(store) = self.world_store.as_mut() else {
            return;
        };
        let saved = *self.ce_persisted_ids.entry(obj.net_id).or_insert(oid);
        self.world_store_dirty |= store
            .upsert(PersistedWorldObject {
                object_id: saved,
                kind: WorldObjectKind::DynamicLoot,
                classname: obj.shape.clone(),
                position: obj.position,
                yaw: 0.,
                health01: 1.,
                state_flags: 0,
                payload: encode_plot(plot, now),
            })
            .is_ok();
    }

    pub(super) fn tick_field(&mut self, now: u64) {
        let rain = self.environment.weather().rain > 0.35;
        for plot in self.field.plots.values_mut() {
            for crop in plot.iter_mut().flatten() {
                crop.tick(now, rain);
            }
        }
        self.field.harvested.retain(|_, until| *until > now);
        let mut catches = Vec::new();
        self.field.traps.retain(|&oid, until| {
            let Some(trap) = self.world_runtime.registry().get_by_object_id(oid) else {
                return false;
            };
            if *until > now {
                return true;
            }
            catches.push((
                oid,
                trap.position,
                trap.shape.to_ascii_lowercase().contains("fish"),
            ));
            false
        });
        for (oid, p, fish) in catches {
            self.field.deployed.remove(&oid);
            let product = if fish {
                let Some(w) = self.water_at(p) else { continue };
                if w.fresh { "Carp" } else { "Mackerel" }
            } else {
                "HareLegMeat"
            };
            self.spawn_product(product, p, now);
        }
    }

    fn relocate<I: DatagramIo, N: ControlNotifier, A: MissAdmissionPolicy, C: ProcessedServices>(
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

    pub(super) fn set_volume<
        I: DatagramIo,
        N: ControlNotifier,
        A: MissAdmissionPolicy,
        C: ProcessedServices,
    >(
        &mut self,
        server: &mut ServerInputRuntime<I, N, A, C>,
        sid: SessionId,
        nid: NetId,
        qty: f32,
        now: u64,
    ) -> Option<()> {
        let pkt = self.world_runtime.set_item_quantity(nid, qty, now).ok()??;
        if qty <= 0. {
            self.field
                .contaminated
                .remove(&self.world_runtime.registry().get(nid)?.object_id);
        }
        self.broadcast_bubble_reliable_for_net_id(server, nid, Some(sid), &pkt);
        self.save_ground_condition(nid, None);
        Some(())
    }

    pub(super) fn spawn_product(&mut self, name: &str, pos: [f32; 3], now: u64) -> Option<u64> {
        let nid = self
            .world_runtime
            .spawn_world_object(
                NetworkObjectSpec {
                    shape: name.to_owned(),
                    kind: EntityKind::Item,
                    position: pos,
                    ..Default::default()
                },
                now,
            )
            .ok()?;
        let mut has_food_stage = false;
        if let Some(q_state) = default_item_quantity_for_classname(name) {
            has_food_stage = q_state.has_food_stage;
            self.world_runtime.register_item_quantity(nid, q_state);
        }
        self.world_runtime.set_item_wetness(nid, 0.0);
        self.item_health.insert(nid, 100.0);
        let oid = self.world_runtime.registry().get(nid)?.object_id;
        if has_food_stage {
            self.field.food_stages.insert(oid, FoodStageType::Raw);
        }
        self.gameplay_rpc.register_ground_item(GroundItemEntry {
            object_net_id: nid.raw(),
            classname: name.to_owned(),
            position: Vec3::new(pos[0], pos[1], pos[2]),
            health01: 1.0,
        });
        self.force_replication_refresh = true;
        Some(oid)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn snare_helper_matches_only_animal_snares() {
        for snare in [
            "Trap_RabbitSnare",
            "RabbitSnareTrap",
            "Trap_FishNet",
            "FishNetTrap",
            "Trap_SmallFish",
            "SmallFishTrap",
            "SnareTrap",
        ] {
            assert!(is_animal_snare_trap(snare), "{snare}");
        }
        for combat in ["BearTrap", "LandMineTrap", "TripwireTrap", "MediumTent"] {
            assert!(!is_animal_snare_trap(combat), "{combat}");
        }
    }

    #[test]
    fn spawn_product_registers_quantity_ground_item_wetness_and_raw_food_stage() {
        let mut coord = Stage4Coordinator::from_server_root(Path::new("."));
        let pos = [5000.0, 10.0, 5000.0];
        let carp_oid = coord.spawn_product("Carp", pos, 100).unwrap();
        let carp_nid = coord.world_runtime.registry().get_by_object_id(carp_oid).unwrap().net_id;
        let carp_qty = coord.world_runtime.item_quantity(carp_nid).expect("carp qty");
        assert!(carp_qty.has_food_stage);
        assert_eq!(carp_qty.quantity, 200.0);
        assert_eq!(coord.world_runtime.item_wetness(carp_nid), 0.0);
        assert_eq!(coord.field.food_stages.get(&carp_oid), Some(&FoodStageType::Raw));
        assert!(coord.gameplay_rpc.ground_item(carp_nid.raw()).is_some());

        let plank_oid = coord.spawn_product("WoodenPlank", pos, 200).unwrap();
        let plank_nid = coord.world_runtime.registry().get_by_object_id(plank_oid).unwrap().net_id;
        let plank_qty = coord.world_runtime.item_quantity(plank_nid).expect("plank qty");
        assert!(!plank_qty.has_food_stage);
        assert_eq!(plank_qty.quantity, 1.0);
        assert_eq!(coord.world_runtime.item_wetness(plank_nid), 0.0);
        assert!(coord.field.food_stages.get(&plank_oid).is_none());
        assert!(coord.gameplay_rpc.ground_item(plank_nid.raw()).is_some());
    }

    #[test]
    fn underground_stash_nested_cargo_survives_two_restarts_and_dig_out() {
        use crate::dayz_server::transport::{DiagnosticServices, LocalTransportAdmission};
        use dayz_config::{
            admin_lists::{AccessControlLists, BeServerConfig},
            beta_config::DedicatedServerConfig,
            cli_compat::DedicatedCliArgs,
            messages_xml::MessagesConfig,
        };
        use dayz_enforce::{
            storage_file::AsyncFilePlayersDb,
            world_storage::AsyncWorldObjectStore,
        };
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

        let make_input = |journal: &Journal| {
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
            ServerInputRuntime::new(
                DummyIo,
                manager,
                LocalTransportAdmission::default(),
                DiagnosticServices::new(journal.clone()).unwrap(),
            )
        };

        let attach_player = |coord: &mut Stage4Coordinator, pos: [f32; 3]| -> (SessionId, u64, SocketAddr) {
            let src: SocketAddr = "127.0.0.1:41201".parse().unwrap();
            let sess = dayz_session::SessionRegistry::new(1).unwrap().admit(src, ()).unwrap();
            let uid = "stash-tester-1".to_owned();
            coord.prepare_character_for_session(sess, 10, 2001, &uid, "StashTester");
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
            (sess, p_oid, src)
        };

        let send_action = |coord: &mut Stage4Coordinator,
                           input: &mut ServerInputRuntime<DummyIo, OwnedControlEvent, LocalTransportAdmission, DiagnosticServices>,
                           sess: SessionId,
                           src: SocketAddr,
                           action_id: i32,
                           main_oid: u64,
                           target_oid: u64,
                           pos: [f32; 3],
                           journal: &Journal| {
            let mut pw = ParamsWriter::new();
            pw.write_int(1);
            pw.write_int(action_id);
            pw.write_network_id(main_oid);
            pw.write_network_id(target_oid);
            pw.write_network_id(0);
            pw.write_int(0);
            pw.write_vec3(pos).unwrap();
            pw.write_int(1);
            coord.dispatch_client_udt_entry(input, sess, &pw.into_bytes(), src, journal);
        };

        let seq = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!("dayz_stash_two_restarts_{}_{seq}", std::process::id()));
        let persistence_dir = root.join("storage_1");
        let mpmissions = root.join("mpmissions");
        std::fs::create_dir_all(&persistence_dir).unwrap();
        std::fs::create_dir_all(mpmissions.join("dayzOffline.chernarusplus")).unwrap();

        let cfg = DedicatedServerConfig::from_raw_texts(
            "hostname=\"StashTest\"; maxPlayers=4; verifySignatures=0; class Missions { class DayZ { template=\"dayzOffline.chernarusplus\"; }; };",
            DedicatedCliArgs {
                persistence_dir: Some(persistence_dir.clone()),
                ..Default::default()
            },
            &mpmissions,
            "<types/>",
            FALLBACK_CHERNARUS_SPAWN_XML,
        )
        .unwrap()
        .with_ops_configs(
            MessagesConfig::default(),
            None,
            BeServerConfig::default(),
            None,
            AccessControlLists::default(),
            None,
            None,
        )
        .unwrap();

        let stash_pos = [6500.0, 10.0, 2500.0];
        let journal: Journal = Rc::new(RefCell::new(Vec::new()));

        // Session 0: Create WoodenCrate -> SmallProtectorCase -> BandageDressing + Raw ChickenBreastMeat, then bury it.
        {
            let players_db = AsyncFilePlayersDb::open(&persistence_dir).unwrap();
            let world_store = AsyncWorldObjectStore::open(&persistence_dir).unwrap();
            let mut coord = Stage4Coordinator::from_dedicated_config_live(
                &cfg,
                Some(&root),
                players_db,
                world_store,
                false,
            );
            let mut input = make_input(&journal);
            let (sess, p_oid, src) = attach_player(&mut coord, stash_pos);

            let crate_oid = coord.spawn_product("WoodenCrate", stash_pos, 10).unwrap();
            let crate_nid = coord.world_runtime.registry().get_by_object_id(crate_oid).unwrap().net_id;
            let case_oid = coord.spawn_product("SmallProtectorCase", stash_pos, 20).unwrap();
            let case_nid = coord.world_runtime.registry().get_by_object_id(case_oid).unwrap().net_id;
            let band_oid = coord.spawn_product("BandageDressing", stash_pos, 30).unwrap();
            let band_nid = coord.world_runtime.registry().get_by_object_id(band_oid).unwrap().net_id;
            let meat_oid = coord.spawn_product("ChickenBreastMeat", stash_pos, 40).unwrap();
            let meat_nid = coord.world_runtime.registry().get_by_object_id(meat_oid).unwrap().net_id;

            coord
                .world_runtime
                .move_inventory_item(
                    case_nid,
                    CreateLocation::Cargo {
                        parent_net_id: crate_oid,
                        cargo_idx: 0,
                        row: 0,
                        col: 0,
                        flip: false,
                    },
                    50,
                )
                .unwrap();
            coord
                .world_runtime
                .move_inventory_item(
                    band_nid,
                    CreateLocation::Cargo {
                        parent_net_id: case_oid,
                        cargo_idx: 0,
                        row: 0,
                        col: 0,
                        flip: false,
                    },
                    60,
                )
                .unwrap();
            coord
                .world_runtime
                .move_inventory_item(
                    meat_nid,
                    CreateLocation::Cargo {
                        parent_net_id: crate_oid,
                        cargo_idx: 0,
                        row: 1,
                        col: 0,
                        flip: false,
                    },
                    70,
                )
                .unwrap();

            let shovel_oid = coord.spawn_product("Shovel", stash_pos, 80).unwrap();
            let shovel_nid = coord.world_runtime.registry().get_by_object_id(shovel_oid).unwrap().net_id;
            coord
                .world_runtime
                .move_inventory_item(
                    shovel_nid,
                    CreateLocation::Hands {
                        parent_net_id: p_oid,
                    },
                    90,
                )
                .unwrap();
            coord.session_hands_item.insert(sess, shovel_oid);

            send_action(&mut coord, &mut input, sess, src, 210, shovel_oid, crate_oid, stash_pos, &journal);
            coord.started_at -= std::time::Duration::from_millis(3_000);
            coord.tick_world(&mut input, 50, &journal);

            assert_eq!(coord.field.buried.len(), 1);
            assert!(coord.gameplay_rpc.ground_item(crate_nid.raw()).is_none());
            assert!(coord.gameplay_rpc.ground_item(case_nid.raw()).is_none());
            assert!(coord.gameplay_rpc.ground_item(band_nid.raw()).is_none());
            assert!(coord.gameplay_rpc.ground_item(meat_nid.raw()).is_none());
            coord.shutdown_persistence();
        }

        // Restart 1: Verify buried stash & nested cargo restored with ground_item unregistered and CreateLocation::Cargo, then shut down again WITHOUT digging up.
        {
            let players_db = AsyncFilePlayersDb::open(&persistence_dir).unwrap();
            let world_store = AsyncWorldObjectStore::open(&persistence_dir).unwrap();
            let mut coord = Stage4Coordinator::from_dedicated_config_live(
                &cfg,
                Some(&root),
                players_db,
                world_store,
                false,
            );
            assert_eq!(coord.field.buried.len(), 1, "buried map must repopulate after restart 1");
            let (&marker_oid, &buried_crate_oid) = coord.field.buried.iter().next().unwrap();
            let marker_nid = coord.world_runtime.registry().get_by_object_id(marker_oid).unwrap().net_id;
            let crate_nid = coord.world_runtime.registry().get_by_object_id(buried_crate_oid).unwrap().net_id;
            assert!(matches!(
                coord.world_runtime.item_location(crate_nid),
                Some(CreateLocation::Cargo { parent_net_id, .. }) if *parent_net_id == marker_oid
            ));
            assert!(coord.gameplay_rpc.ground_item(marker_nid.raw()).is_none());
            assert!(coord.gameplay_rpc.ground_item(crate_nid.raw()).is_none());

            let nested = coord.world_runtime.collect_children_bfs(crate_nid, 32);
            assert_eq!(nested.len(), 3, "WoodenCrate must hold SmallProtectorCase, BandageDressing, ChickenBreastMeat after restart 1");
            for nid in &nested {
                assert!(coord.gameplay_rpc.ground_item(nid.raw()).is_none());
            }
            coord.shutdown_persistence();
        }

        // Restart 2: Verify buried stash & nested cargo STILL intact, then dig out via ActionDigOutStash (211)!
        {
            let players_db = AsyncFilePlayersDb::open(&persistence_dir).unwrap();
            let world_store = AsyncWorldObjectStore::open(&persistence_dir).unwrap();
            let mut coord = Stage4Coordinator::from_dedicated_config_live(
                &cfg,
                Some(&root),
                players_db,
                world_store,
                false,
            );
            let mut input = make_input(&journal);
            let (sess, p_oid, src) = attach_player(&mut coord, stash_pos);

            let (&marker_oid, &buried_crate_oid) = coord.field.buried.iter().next().unwrap();
            let marker_nid = coord.world_runtime.registry().get_by_object_id(marker_oid).unwrap().net_id;
            let crate_nid = coord.world_runtime.registry().get_by_object_id(buried_crate_oid).unwrap().net_id;

            let shovel_oid = coord.spawn_product("Shovel", stash_pos, 10).unwrap();
            let shovel_nid = coord.world_runtime.registry().get_by_object_id(shovel_oid).unwrap().net_id;
            coord
                .world_runtime
                .move_inventory_item(
                    shovel_nid,
                    CreateLocation::Hands {
                        parent_net_id: p_oid,
                    },
                    20,
                )
                .unwrap();
            coord.session_hands_item.insert(sess, shovel_oid);

            send_action(&mut coord, &mut input, sess, src, 211, shovel_oid, marker_oid, stash_pos, &journal);
            coord.started_at -= std::time::Duration::from_millis(3_000);
            coord.tick_world(&mut input, 50, &journal);

            assert!(coord.field.buried.is_empty(), "dig out must clear buried entry");
            assert!(coord.world_runtime.registry().get(marker_nid).is_none(), "UndergroundStash marker must despawn");
            assert!(matches!(
                coord.world_runtime.item_location(crate_nid),
                Some(CreateLocation::Ground { .. })
            ));
            assert!(coord.gameplay_rpc.ground_item(crate_nid.raw()).is_some());

            let nested = coord.world_runtime.collect_children_bfs(crate_nid, 32);
            assert_eq!(nested.len(), 3, "dug-out crate must retain all 3 nested items");
            let meat_oid = nested
                .iter()
                .filter_map(|&nid| coord.world_runtime.registry().get(nid))
                .find(|o| o.shape == "ChickenBreastMeat")
                .expect("ChickenBreastMeat inside crate")
                .object_id;
            assert_eq!(coord.field.food_stages.get(&meat_oid), Some(&FoodStageType::Raw));
            coord.shutdown_persistence();
        }

        let _ = std::fs::remove_dir_all(&root);
    }
}
