//! Revalidate the selected objects at completion. No nearest-object substitution.
use super::*;

impl Stage4Coordinator {
    pub(super) fn stop_cooking(&mut self, sid: SessionId) {
        let Some(oid) = self.field.roasting.remove(&sid) else {
            return;
        };
        for fp in self.fireplaces.values_mut() {
            fp.cooking_slots
                .retain(|slot| slot.item_oid != oid || slot.in_cookware);
        }
    }

    pub(super) fn execute_craft_completion<
        I: DatagramIo,
        N: ControlNotifier,
        A: MissAdmissionPolicy,
        C: ProcessedServices,
    >(
        &mut self,
        server: &mut ServerInputRuntime<I, N, A, C>,
        sid: SessionId,
        action_id: i32,
        recipe_id: Option<i32>,
        main_item_oid: Option<u64>,
        target_oid: Option<u64>,
        now_ms: u64,
    ) {
        let Some((pos, yaw)) = self.sessions.get(&sid).map(|s| (s.spawn_pos, s.spawn_yaw)) else {
            return;
        };
        let to_input = |oid_opt: Option<u64>| -> Option<(u64, CraftIngredientInput)> {
            let oid = oid_opt.filter(|&o| o != 0)?;
            let obj = self.world_runtime.registry().get_by_object_id(oid)?;
            let qty = self
                .world_runtime
                .item_quantity(obj.net_id)
                .map(|q| q.quantity);
            let hp = self.item_health.get(&obj.net_id).copied().unwrap_or(100.0);
            Some((
                oid,
                CraftIngredientInput {
                    classname: obj.shape.clone(),
                    quantity: qty,
                    health_hp: hp,
                },
            ))
        };
        let Some((a_oid, first)) = to_input(main_item_oid) else {
            return;
        };
        let Some((nid, _)) = self.accessible(sid, a_oid) else {
            return;
        };
        if self.field_item_blocked(a_oid, pos)
            || !self.world_runtime.registry().children_of(nid).is_empty()
        {
            return;
        }
        let b_entry = to_input(target_oid);

        let mut donor = None;
        let outcome = if action_id == 64 {
            let Some((b_oid, second)) = &b_entry else {
                return;
            };
            let Some((nid, _)) = self.accessible(sid, *b_oid) else {
                return;
            };
            if a_oid == *b_oid
                || self.field_item_blocked(*b_oid, pos)
                || !self.world_runtime.registry().children_of(nid).is_empty()
            {
                return;
            }
            for (oid, input, other_oid, other) in [
                (a_oid, &first, *b_oid, second),
                (*b_oid, second, a_oid, &first),
            ] {
                if input.classname.eq_ignore_ascii_case("PurificationTablets")
                    && field::vessel(&other.classname)
                {
                    if self.recipes.purification(recipe_id)
                        && input.health_hp > 0.
                        && input.quantity.unwrap_or(0.) >= 1.
                        && other.quantity.unwrap_or(0.) > 0.
                        && self.field.contaminated.remove(&other_oid)
                    {
                        self.apply_item_wear_or_consume(server, sid, oid, 1., false, 0., now_ms);
                    }
                    return;
                }
                if input.classname.eq_ignore_ascii_case("BloodBagFull")
                    && input.quantity == Some(500.)
                {
                    donor = self.field.blood.get(&oid).copied();
                }
            }
            let Some(id) = recipe_id else { return };
            self.recipes.execute(Some(id), &first, second)
        } else if recipe_id.is_none() && b_entry.is_none() {
            dayz_enforce::crafting::craft_from_action(action_id, &first)
        } else {
            None
        };
        let Some(outcome) = outcome else { return };
        let out_cls = &outcome.output_classname;
        if out_cls.eq_ignore_ascii_case("BloodBagIV") && donor.is_none() {
            return;
        }
        if let Some(qty) = outcome.output_quantity {
            // A class with unknown quantity bounds cannot represent an explicit stack.
            if !default_item_quantity_for_classname(out_cls)
                .is_some_and(|q| qty > q.quantity_min && qty <= q.quantity_max)
            {
                return;
            }
        }
        let out_cnt = outcome.output_count;
        let out_qty_override = outcome.output_quantity;
        // Allocate all products before changing either ingredient.
        let mut products = Vec::new();
        for idx in 0..out_cnt {
            let offset = f32::from(idx) * 0.25;
            let spawn_pos = [pos[0] + offset, pos[1], pos[2]];
            let spec = NetworkObjectSpec {
                kind: EntityKind::Item,
                shape: out_cls.clone(),
                position: spawn_pos,
                orientation: yaw_to_mat3(yaw),
                scale: 1.0,
                parent_net_id: None,
                local: false,
                initial_flags: 0,
            };
            let Ok(nid) = self.world_runtime.spawn_world_object(spec, now_ms) else {
                for (id, _) in products {
                    let _ = self.world_runtime.despawn_world_object(id);
                }
                return;
            };
            products.push((nid, spawn_pos));
        }
        self.apply_item_wear_or_consume(
            server,
            sid,
            a_oid,
            outcome.consume_a_qty,
            outcome.consume_all_a,
            outcome.damage_a_hp,
            now_ms,
        );
        if let Some((oid, _)) = &b_entry {
            self.apply_item_wear_or_consume(
                server,
                sid,
                *oid,
                outcome.consume_b_qty,
                outcome.consume_all_b,
                outcome.damage_b_hp,
                now_ms,
            );
        }
        for (new_net_id, spawn_pos) in products {
            if let Some(mut q_state) = default_item_quantity_for_classname(out_cls) {
                if let Some(q_val) = out_qty_override {
                    q_state.quantity = q_val.clamp(q_state.quantity_min, q_state.quantity_max);
                }
                self.world_runtime
                    .register_item_quantity(new_net_id, q_state);
            }
            self.world_runtime.set_item_wetness(new_net_id, 0.0);
            if let Some(obj) = self.world_runtime.registry().get(new_net_id) {
                if out_cls.eq_ignore_ascii_case("BloodBagIV")
                    && let Some(bt) = donor
                {
                    self.field.blood.insert(obj.object_id, bt);
                }
                if let Some(store) = self.world_store.as_mut() {
                    self.ce_persisted_ids.insert(new_net_id, obj.object_id);
                    let _ = store.upsert(PersistedWorldObject {
                        object_id: obj.object_id,
                        kind: WorldObjectKind::DynamicLoot,
                        classname: out_cls.clone(),
                        position: spawn_pos,
                        yaw,
                        health01: 1.0,
                        state_flags: 0,
                        payload: self.field.blood.get(&obj.object_id).map_or_else(
                            || {
                                encode_world_container_payload(
                                    0.,
                                    self.world_runtime
                                        .item_quantity(new_net_id)
                                        .map(|q| q.quantity),
                                    &[],
                                )
                            },
                            |bt| vec![b'I', b'V', 1, bt.as_u8()],
                        ),
                    });
                    self.world_store_dirty = true;
                }
                if out_cls.eq_ignore_ascii_case("Fireplace") {
                    let mut fp = FireplaceState::new(obj.object_id, spawn_pos);
                    fp.fuel_energy = 0.;
                    fp.kindling_energy = 0.;
                    fp.add_consumable(&first.classname, 1);
                    if let Some((_, other)) = &b_entry {
                        fp.add_consumable(&other.classname, 1);
                    }
                    self.fireplaces.insert(new_net_id, fp);
                    self.save_fire(new_net_id);
                }
            }
        }
        self.force_replication_refresh = true;
        self.db_dirty = true;
    }

    pub(super) fn save_ground_condition(&mut self, id: NetId, stage: Option<FoodStageType>) {
        let Some(&saved) = self.ce_persisted_ids.get(&id) else {
            return;
        };
        let Some(store) = self.world_store.as_mut() else {
            return;
        };
        let Some(mut obj) = store.get(saved).cloned() else {
            return;
        };
        if obj.kind != WorldObjectKind::DynamicLoot {
            return;
        }
        if let Some(stage) = stage {
            obj.state_flags = stage.ground_flags();
        }
        obj.health01 = self
            .item_health
            .get(&id)
            .map_or(obj.health01, |hp| hp / 100.);
        if obj.payload.is_empty() || obj.payload.starts_with(b"CT01") {
            let children = decode_world_container_payload(&obj.payload)
                .unwrap_or_default()
                .2;
            obj.payload = encode_world_container_payload(
                self.world_runtime.item_wetness(id),
                self.world_runtime.item_quantity(id).map(|q| q.quantity),
                &children,
            );
        }
        self.world_store_dirty |= store.upsert(obj).is_ok();
    }

    pub(super) fn checkpoint_camp(&mut self) {
        for id in self.fireplaces.keys().copied().collect::<Vec<_>>() {
            self.save_fire(id);
        }
        for oid in self.field.plots.keys().copied().collect::<Vec<_>>() {
            self.save_plot(oid, self.elapsed_ms());
        }
    }

    pub(super) fn save_fire(&mut self, id: NetId) {
        let Some(fp) = self.fireplaces.get(&id) else {
            return;
        };
        let Some(obj) = self.world_runtime.registry().get(id) else {
            return;
        };
        if obj.parent_net_id.is_some() {
            return;
        }
        let Some(store) = self.world_store.as_mut() else {
            return;
        };
        let saved = *self.ce_persisted_ids.entry(id).or_insert(fp.entity_oid);
        self.world_store_dirty |= store
            .upsert(PersistedWorldObject {
                object_id: saved,
                kind: WorldObjectKind::Fireplace,
                classname: obj.shape.clone(),
                position: obj.position,
                yaw: obj.orientation[6].atan2(obj.orientation[8]),
                health01: 1.,
                state_flags: fp.fire_state as u32,
                payload: encode_world_fireplace_payload(
                    fp.is_burning,
                    fp.has_ashes,
                    fp.is_oven,
                    fp.has_stone_circle,
                    fp.roof_above,
                    fp.fire_state as i32,
                    fp.fuel_energy,
                    fp.kindling_energy,
                    fp.wetness01,
                ),
            })
            .is_ok();
    }

    pub(super) fn save_structure(&mut self, id: NetId) {
        let Some(st) = self.base_structures.get(&id) else {
            return;
        };
        let Some(store) = self.world_store.as_mut() else {
            return;
        };
        let saved = *self.ce_persisted_ids.entry(id).or_insert(st.entity_oid);
        self.world_store_dirty |= store
            .upsert(PersistedWorldObject {
                object_id: saved,
                kind: WorldObjectKind::BaseStructure,
                classname: st.classname.clone(),
                position: st.position,
                yaw: st.yaw,
                health01: 1.,
                state_flags: st.sync_parts_01 as u32,
                payload: st.save_payload(),
            })
            .is_ok();
    }

    pub(super) fn usable_supply(&self, sid: SessionId, oid: u64) -> Option<(NetId, String, f32)> {
        let (nid, class) = self.accessible(sid, oid)?;
        let qty = self
            .world_runtime
            .item_quantity(nid)
            .map_or(1., |q| q.quantity);
        if !qty.is_finite()
            || qty < 1.
            || self.field_item_blocked(oid, self.sessions.get(&sid)?.spawn_pos)
            || self
                .item_health
                .get(&nid)
                .is_some_and(|hp| !hp.is_finite() || *hp <= 0.)
            || !self.world_runtime.registry().children_of(nid).is_empty()
        {
            return None;
        }
        Some((nid, class, qty))
    }
    fn fire_snapshot(&self, id: NetId) -> Option<FireplaceState> {
        let obj = self.world_runtime.registry().get(id)?;
        let mut fire = self.fireplaces.get(&id).cloned().unwrap_or_else(|| {
            let mut fp = FireplaceState::new(obj.object_id, obj.position);
            if !obj.shape.eq_ignore_ascii_case("Fireplace") {
                fp.fuel_energy = 0.;
                fp.kindling_energy = 0.;
            }
            fp
        });
        fire.position = obj.position;
        Some(fire)
    }

    fn fire_target(&self, sid: SessionId, oid: Option<u64>) -> Option<NetId> {
        let (nid, class) = self.accessible(sid, oid?)?;
        let obj = self.world_runtime.registry().get(nid)?;
        (obj.parent_net_id.is_none()
            && (self.fireplaces.contains_key(&nid)
                || class == "fireplace"
                || class.starts_with("barrelholes_")))
        .then_some(nid)
    }

    pub(super) fn execute_place_fireplace<
        I: DatagramIo,
        N: ControlNotifier,
        A: MissAdmissionPolicy,
        C: ProcessedServices,
    >(
        &mut self,
        server: &mut ServerInputRuntime<I, N, A, C>,
        sid: SessionId,
        item: Option<u64>,
        target: Option<u64>,
        now: u64,
    ) {
        let Some(oid) = item else { return };
        let Some((nid, cls, _)) = self.usable_supply(sid, oid) else {
            return;
        };
        if item == target {
            return;
        }
        let Some(id) = self.fire_target(sid, target) else {
            return;
        };
        let Some(mut fire) = self.fire_snapshot(id) else {
            return;
        };
        if cls == "fireplace" {
            if self.fireplaces.contains_key(&id) {
                return;
            }
            if let Some(source) = self.fire_snapshot(nid) {
                if source.is_burning || !source.cooking_slots.is_empty() {
                    return;
                }
                fire.fuel_energy = source.fuel_energy;
                fire.kindling_energy = source.kindling_energy;
                fire.wetness01 = source.wetness01;
            }
        } else if !fire.add_consumable(&cls, 1) {
            return;
        }
        let whole = self.world_runtime.item_quantity(nid).is_none();
        self.apply_item_wear_or_consume(server, sid, oid, 1., whole, 0., now);
        self.broadcast_fireplace_sync(server, id, &fire, Some(sid));
        self.fireplaces.insert(id, fire);
        self.save_fire(id);
    }

    pub(super) fn execute_fireplace_ignite<
        I: DatagramIo,
        N: ControlNotifier,
        A: MissAdmissionPolicy,
        C: ProcessedServices,
    >(
        &mut self,
        server: &mut ServerInputRuntime<I, N, A, C>,
        sid: SessionId,
        item: Option<u64>,
        target: Option<u64>,
        now: u64,
    ) {
        let Some(id) = self.fire_target(sid, target) else {
            return;
        };
        let Some(mut fp) = self.fire_snapshot(id) else {
            return;
        };
        let source = match item {
            Some(oid) => {
                let Some((nid, cls, _)) = self.usable_supply(sid, oid) else {
                    return;
                };
                if !matches!(
                    cls.as_str(),
                    "matchbox" | "petrollighter" | "handdrillkit" | "roadflare" | "blowtorch"
                ) || (cls == "roadflare"
                    && !self
                        .active_energy_items
                        .get(&nid)
                        .is_some_and(|f| f.switched_on))
                    || self.world_runtime.item_wetness(nid) > 0.7
                {
                    return;
                }
                Some((oid, cls))
            }
            None if fp.has_ashes && fp.temperature_c >= 100. => None,
            None => return,
        };
        let weather = self.environment.weather();
        if fp.is_burning
            || fp
                .try_ignite(true, (weather.wind_speed / 25.).clamp(0., 1.), weather.rain)
                .is_err()
        {
            return;
        }
        if let Some((oid, cls)) = source {
            let wear = if cls == "matchbox" { 0. } else { 10. };
            self.apply_item_wear_or_consume(server, sid, oid, 1., cls == "handdrillkit", wear, now);
        }
        self.field.deployed.insert(fp.entity_oid);
        self.broadcast_fireplace_sync(server, id, &fp, Some(sid));
        self.fireplaces.insert(id, fp);
        self.save_fire(id);
    }

    pub(super) fn execute_fireplace_extinguish<
        I: DatagramIo,
        N: ControlNotifier,
        A: MissAdmissionPolicy,
        C: ProcessedServices,
    >(
        &mut self,
        server: &mut ServerInputRuntime<I, N, A, C>,
        sid: SessionId,
        item: Option<u64>,
        target: Option<u64>,
        now: u64,
    ) {
        let Some(id) = self.fire_target(sid, target) else {
            return;
        };
        let Some(oid) = item else { return };
        let Some((nid, cls, qty)) = self.usable_supply(sid, oid) else {
            return;
        };
        if !self.fireplaces.get(&id).is_some_and(|f| f.is_burning) {
            return;
        }
        if field::vessel(&cls) && qty >= 100. {
            if self.set_volume(server, sid, nid, qty - 100., now).is_none() {
                return;
            }
        } else if cls == "fireextinguisher" {
            self.apply_item_wear_or_consume(server, sid, oid, 1., false, 5., now);
        } else {
            return;
        }
        let fp = self.fireplaces.get_mut(&id).unwrap();
        fp.extinguish(field::vessel(&cls));
        self.field.deployed.remove(&fp.entity_oid);
        self.broadcast_fireplace_sync(server, id, &self.fireplaces[&id], Some(sid));
        self.save_fire(id);
    }

    pub(super) fn execute_cook_on_stick(
        &mut self,
        sid: SessionId,
        item: Option<u64>,
        target: Option<u64>,
    ) {
        let Some(id) = self.fire_target(sid, target) else {
            return;
        };
        if !self.fireplaces.get(&id).is_some_and(|f| f.is_burning) {
            return;
        }
        let Some((mut nid, cls)) = item.and_then(|oid| self.accessible(sid, oid)) else {
            return;
        };
        if cls == "sharpwoodenstick" {
            let Some(food) = self
                .world_runtime
                .registry()
                .children_of(nid)
                .iter()
                .copied()
                .find(|n| {
                    self.world_runtime
                        .item_quantity(*n)
                        .is_some_and(|q| q.has_food_stage)
                })
            else {
                return;
            };
            nid = food;
        }
        let Some(obj) = self.world_runtime.registry().get(nid) else {
            return;
        };
        if !self
            .world_runtime
            .item_quantity(nid)
            .is_some_and(|q| q.has_food_stage && q.quantity > 0.)
        {
            return;
        }
        let oid = obj.object_id;
        if self
            .field
            .roasting
            .iter()
            .any(|(&other, &food)| other != sid && food == oid)
        {
            return;
        }
        self.field.roasting.insert(sid, oid);
        let stage = self
            .field
            .food_stages
            .get(&oid)
            .copied()
            .unwrap_or(FoodStageType::Raw);
        if matches!(stage, FoodStageType::Burned | FoodStageType::Rotten) {
            return;
        }
        for (&other, fp) in &mut self.fireplaces {
            if other != id {
                fp.cooking_slots.retain(|s| s.item_oid != oid);
            }
        }
        let fp = self.fireplaces.get_mut(&id).unwrap();
        fp.attach_food_on_stick(oid, &obj.shape);
        if let Some(slot) = fp.cooking_slots.iter_mut().find(|s| s.item_oid == oid) {
            slot.stage = stage;
            slot.in_cookware = false;
            slot.method = dayz_enforce::CookingMethodType::Baking;
        }
    }

    pub(super) fn execute_build_or_dismantle<
        I: DatagramIo,
        N: ControlNotifier,
        A: MissAdmissionPolicy,
        C: ProcessedServices,
    >(
        &mut self,
        server: &mut ServerInputRuntime<I, N, A, C>,
        sid: SessionId,
        action: i32,
        dismantle: bool,
        item: Option<u64>,
        target: Option<u64>,
        part: Option<&str>,
        now: u64,
    ) {
        let Some(oid) = target else { return };
        let Some((nid, class)) = self.accessible(sid, oid) else {
            return;
        };
        if !matches!(
            class.as_str(),
            "fence" | "watchtower" | "sheltersite" | "territoryflag"
        ) || item == target
        {
            return;
        }
        let Some(obj) = self.world_runtime.registry().get(nid) else {
            return;
        };
        if obj.parent_net_id.is_some() {
            return;
        }
        let mut st = self.base_structures.get(&nid).cloned().unwrap_or_else(|| {
            BaseStructureState::new(
                oid,
                &obj.shape,
                obj.position,
                obj.orientation[6].atan2(obj.orientation[8]),
            )
        });
        let (_, tool, qty) = match item {
            Some(id) => {
                let Some(s) = self.usable_supply(sid, id) else {
                    return;
                };
                s
            }
            None if action == 155 => (nid, String::new(), 0.),
            _ => return,
        };
        let mut spend = false;
        let mut wear = 0.;
        if !dismantle && matches!(tool.as_str(), "combinationlock" | "combinationlock4") {
            if !st.can_toggle_gate() || st.is_opened || st.combo_lock.is_some() {
                return;
            }
            let digits = if tool.ends_with('4') { 4 } else { 3 };
            let lock_oid = item.unwrap();
            let code = self
                .field
                .codes
                .remove(&lock_oid)
                .map_or(0, |l| l.current_combination);
            st.attach_combo_lock(lock_oid, digits, code);
            spend = true;
        } else if action == 40 {
            if qty.fract() != 0. || qty > 65535. || !st.deposit(&tool, qty as u16) {
                return;
            }
            spend = true;
        } else if action == 157 {
            if !matches!(part, Some("combinationlock" | "wall_gate"))
                || tool != "hacksaw"
                || !st.is_locked()
            {
                return;
            }
            if st.combo_lock.as_mut().unwrap().apply_raid_damage(25.) {
                st.combo_lock = None;
            }
            wear = 10.;
        } else {
            let Some(name) = part else { return };
            let Ok(change) = st.construct(name, &tool, dismantle) else {
                return;
            };
            wear = change.tool_wear;
        }
        if let Some(id) = item {
            self.apply_item_wear_or_consume(server, sid, id, 0., spend, wear, now);
        }
        self.field.deployed.insert(oid);
        self.broadcast_base_structure_sync(server, nid, &st, Some(sid));
        self.base_structures.insert(nid, st);
        self.save_structure(nid);
    }

    fn spawn_loose_lock(&mut self, name: &str, pos: [f32; 3]) -> Option<u64> {
        let oid = self.spawn_product(name, pos, self.elapsed_ms())?;
        if let Some(store) = self.world_store.as_mut() {
            let nid = self.world_runtime.registry().get_by_object_id(oid)?.net_id;
            let item = PersistedWorldObject {
                object_id: oid,
                kind: WorldObjectKind::DynamicLoot,
                classname: name.to_owned(),
                position: pos,
                yaw: 0.,
                health01: 1.,
                state_flags: 0,
                payload: encode_world_container_payload(0., None, &[]),
            };
            // Restored records can have different IDs from their live entities.
            if store.get(oid).is_some() || store.upsert(item).is_err() {
                let _ = self.world_runtime.despawn_world_object(nid);
                return None;
            }
            self.ce_persisted_ids.insert(nid, oid);
            self.world_store_dirty = true;
        }
        Some(oid)
    }

    pub(super) fn handle_combo_lock_action<
        I: DatagramIo,
        N: ControlNotifier,
        A: MissAdmissionPolicy,
        C: ProcessedServices,
    >(
        &mut self,
        server: &mut ServerInputRuntime<I, N, A, C>,
        sid: SessionId,
        action: i32,
        item: Option<u64>,
        target: Option<u64>,
        next: bool,
    ) {
        if matches!(action, 38 | 202) {
            let Some(oid) = item else { return };
            let Some((_, class, _)) = self.usable_supply(sid, oid) else {
                return;
            };
            if !matches!(class.as_str(), "combinationlock" | "combinationlock4") {
                return;
            }
            let lock = self.field.codes.entry(oid).or_insert_with(|| {
                CombinationLockState::new(oid, if class.ends_with('4') { 4 } else { 3 }, 0)
            });
            if next {
                lock.next_dial();
            } else {
                lock.dial_current_digit();
            }
            return;
        }
        let Some(oid) = target else { return };
        let Some((nid, _)) = self.accessible(sid, oid) else {
            return;
        };
        let Some(st) = self.base_structures.get_mut(&nid) else {
            return;
        };
        // Keep the gate locked if the loose item cannot be spawned or saved.
        let Some(mut lock) = st.combo_lock.clone() else {
            return;
        };
        if next {
            lock.next_dial();
        } else if action == 203 {
            lock.dial_current_digit();
        }
        if lock.is_locked {
            st.combo_lock = Some(lock);
        } else {
            let name = if lock.digits_count == 4 {
                "CombinationLock4"
            } else {
                "CombinationLock"
            };
            let pos = st.position;
            let Some(new_oid) = self.spawn_loose_lock(name, pos) else {
                return;
            };
            self.base_structures.get_mut(&nid).unwrap().combo_lock = None;
            lock.object_oid = new_oid;
            self.field.codes.insert(new_oid, lock);
        }
        self.broadcast_base_structure_sync(server, nid, &self.base_structures[&nid], Some(sid));
        self.save_structure(nid);
    }
}
