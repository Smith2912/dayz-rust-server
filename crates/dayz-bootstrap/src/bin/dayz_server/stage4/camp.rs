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

    pub(crate) fn execute_craft_completion<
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
        let Some((a_nid, _)) = self.accessible(sid, a_oid) else {
            return;
        };
        if self.field_item_blocked(a_oid, pos) {
            return;
        }
        let b_entry = to_input(target_oid);

        let mut donor = None;
        let mut b_nid_opt = None;
        let outcome = if action_id == 64 {
            let Some((b_oid, second)) = &b_entry else {
                return;
            };
            let Some((b_nid, _)) = self.accessible(sid, *b_oid) else {
                return;
            };
            b_nid_opt = Some(b_nid);
            if a_oid == *b_oid || self.field_item_blocked(*b_oid, pos) {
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
        let is_craft_rag = outcome.recipe_name == "CraftRag";
        if !is_craft_rag {
            if !self.world_runtime.registry().children_of(a_nid).is_empty()
                || b_nid_opt.is_some_and(|bn| !self.world_runtime.registry().children_of(bn).is_empty())
            {
                return;
            }
        }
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
        // Mirror retail `OpenItem::OpenAndSwitch` (`ReplaceItemWithNewLambda`): when a single
        // `*_Opened` product replaces a consumed ingredient in Hands/Cargo, preserve its location.
        let replace_loc = if out_cnt == 1 && out_cls.ends_with("_Opened") {
            let consumed_oid = if outcome.consume_all_a {
                Some(a_oid)
            } else if outcome.consume_all_b {
                b_entry.as_ref().map(|(oid, _)| *oid)
            } else {
                None
            };
            consumed_oid.and_then(|c_oid| {
                let c_obj = self.world_runtime.registry().get_by_object_id(c_oid)?;
                let c_nid = c_obj.net_id;
                let was_in_hands = self.session_hands_item.get(&sid) == Some(&c_oid)
                    || matches!(
                        self.world_runtime.item_location(c_nid),
                        Some(CreateLocation::Hands { .. })
                    );
                let old_loc = self.world_runtime.item_location(c_nid).cloned();
                Some((was_in_hands, old_loc))
            })
        } else {
            None
        };
        let player_oid_opt = self.sessions.get(&sid).and_then(|s| s.world_object_id);
        // Allocate all products before changing either ingredient.
        let mut products = Vec::new();
        for idx in 0..out_cnt {
            let offset = f32::from(idx) * 0.25;
            let spawn_pos =
                self.resolve_drop_surface_pos([pos[0] + offset, pos[1], pos[2]], yaw, 0.0);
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
        // Mirror retail `CraftRag.c:Do` (`MiscGameplayFunctions.DropAllItemsInInventoryInBounds`):
        // spill any items stored in the consumed clothing item onto the ground before consuming it.
        if is_craft_rag {
            let consumed_nid = if outcome.consume_all_a {
                Some(a_nid)
            } else if outcome.consume_all_b {
                b_nid_opt
            } else {
                None
            };
            if let Some(c_nid) = consumed_nid {
                let children: Vec<NetId> = self
                    .world_runtime
                    .registry()
                    .children_of(c_nid)
                    .to_vec();
                for (c_idx, ch_nid) in children.into_iter().enumerate() {
                    let drop_pos = self.resolve_drop_surface_pos(
                        [pos[0] + (c_idx as f32) * 0.15, pos[1], pos[2]],
                        yaw,
                        0.35,
                    );
                    if let Ok(pkt) = self.world_runtime.move_inventory_item(
                        ch_nid,
                        CreateLocation::Ground {
                            position: drop_pos,
                            quat: quat_from_yaw(yaw),
                        },
                        now_ms,
                    ) {
                        self.broadcast_bubble_reliable_for_net_id(
                            server,
                            ch_nid,
                            Some(sid),
                            &pkt,
                        );
                        self.register_and_persist_ground_drop(ch_nid, drop_pos, yaw);
                    }
                }
            }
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
            self.item_health.insert(new_net_id, 100.0);
            let has_food_stage = self
                .world_runtime
                .item_quantity(new_net_id)
                .is_some_and(|q| q.has_food_stage);
            if let Some(new_oid) = self
                .world_runtime
                .registry()
                .get(new_net_id)
                .map(|o| o.object_id)
            {
                if has_food_stage {
                    self.field.food_stages.insert(new_oid, FoodStageType::Raw);
                }
                if out_cls.eq_ignore_ascii_case("BloodBagIV")
                    && let Some(bt) = donor
                {
                    self.field.blood.insert(new_oid, bt);
                }
                let placed_in_inv = if let Some((was_in_hands, old_loc)) = &replace_loc {
                    let dest = if *was_in_hands
                        && let Some(p_oid) = player_oid_opt
                    {
                        Some(CreateLocation::Hands {
                            parent_net_id: p_oid,
                        })
                    } else if let Some(loc) = old_loc.as_ref().filter(|l| {
                        matches!(
                            l,
                            CreateLocation::Cargo { .. }
                                | CreateLocation::ProxyCargo { .. }
                                | CreateLocation::Attachment { .. }
                        )
                    }) {
                        Some(loc.clone())
                    } else {
                        None
                    };
                    if let Some(dest_loc) = dest
                        && let Ok(pkt) = self
                            .world_runtime
                            .move_inventory_item(new_net_id, dest_loc.clone(), now_ms)
                    {
                        if matches!(dest_loc, CreateLocation::Hands { .. }) {
                            self.session_hands_item.insert(sid, new_oid);
                        }
                        self.broadcast_bubble_reliable_for_net_id(
                            server,
                            new_net_id,
                            Some(sid),
                            &pkt,
                        );
                        self.mark_inventory_dirty(sid);
                        true
                    } else {
                        false
                    }
                } else {
                    false
                };
                if !placed_in_inv {
                    self.gameplay_rpc.register_ground_item(GroundItemEntry {
                        object_net_id: new_net_id.raw(),
                        classname: out_cls.clone(),
                        position: Vec3::new(spawn_pos[0], spawn_pos[1], spawn_pos[2]),
                        health01: 1.0,
                    });
                    if let Some(store) = self.world_store.as_mut() {
                        self.ce_persisted_ids.insert(new_net_id, new_oid);
                        let _ = store.upsert(PersistedWorldObject {
                            object_id: new_oid,
                            kind: WorldObjectKind::DynamicLoot,
                            classname: out_cls.clone(),
                            position: spawn_pos,
                            yaw,
                            health01: 1.0,
                            state_flags: if has_food_stage {
                                FoodStageType::Raw.ground_flags()
                            } else {
                                0
                            },
                            payload: self.field.blood.get(&new_oid).map_or_else(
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
                }
                if out_cls.eq_ignore_ascii_case("Fireplace") {
                    let mut fp = FireplaceState::new(new_oid, spawn_pos);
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
        if obj.payload.is_empty() {
            obj.payload = encode_world_container_payload(
                self.world_runtime.item_wetness(id),
                self.world_runtime.item_quantity(id).map(|q| q.quantity),
                &[],
            );
        } else if obj.payload.starts_with(b"CT01") {
            let wetness = self.world_runtime.item_wetness(id).clamp(0.0, 1.0);
            let qty = self.world_runtime.item_quantity(id).map(|q| q.quantity);
            if obj.payload.len() >= 15 {
                obj.payload[4..8].copy_from_slice(&wetness.to_le_bytes());
                match qty {
                    Some(q) if q.is_finite() => {
                        obj.payload[8] = 1;
                        obj.payload[9..13].copy_from_slice(&q.to_le_bytes());
                    }
                    _ => {
                        obj.payload[8] = 0;
                        obj.payload[9..13].copy_from_slice(&0.0f32.to_le_bytes());
                    }
                }
            } else {
                obj.payload = encode_world_container_payload(wetness, qty, &[]);
            }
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
        for id in self.base_structures.keys().copied().collect::<Vec<_>>() {
            self.save_structure(id);
        }
        for marker_oid in self.field.buried.keys().copied().collect::<Vec<_>>() {
            if let Some(marker_nid) = self
                .world_runtime
                .registry()
                .get_by_object_id(marker_oid)
                .map(|o| o.net_id)
            {
                self.persist_container_object(marker_nid);
            }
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
        let mut payload = st.save_payload();
        let mut budget = 512usize;
        let children = self.collect_persisted_container_children(id, 0, &mut budget);
        if !children.is_empty() {
            let cargo = dayz_enforce::world_storage::encode_world_container_tree_payload(
                self.world_runtime.item_wetness(id),
                None,
                &children,
            );
            payload.extend_from_slice(&cargo);
        }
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
                payload,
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
                || matches!(class.as_str(), "fireplace" | "fireplaceindoor" | "ovenindoor")
                || class.starts_with("barrelholes_")))
        .then_some(nid)
    }

    fn resolve_indoor_building_spawn_pos(
        &self,
        sid: SessionId,
        target: Option<u64>,
        hit: Option<[f32; 3]>,
    ) -> Option<[f32; 3]> {
        let p = self.sessions.get(&sid)?.spawn_pos;
        let oid = target.filter(|&o| o != 0)?;
        let near_3d = |a: [f32; 3], b: [f32; 3], max_m: f32| -> bool {
            (a[0] - b[0]).hypot(a[2] - b[2]).hypot(a[1] - b[1]) <= max_m
        };
        let near_building = |b_pos: [f32; 3]| -> bool {
            (p[0] - b_pos[0]).hypot(p[2] - b_pos[2]) <= 35.0 && (p[1] - b_pos[1]).abs() <= 16.0
        };
        let valid_hit = hit.filter(|&h| {
            h.iter().all(|v| v.is_finite()) && h != [0.0; 3] && near_3d(p, h, 4.5)
        });
        if let Some((inst, _model)) = self.static_building_doors.get_building(oid) {
            if near_building(inst.position) {
                return Some(valid_hit.unwrap_or(p));
            }
            return None;
        }
        if (oid & (1u64 << 63)) != 0 {
            let is_non_building_feature = valid_hit.is_some_and(|h| {
                [
                    dayz_world::traversal::Feature::Tree,
                    dayz_world::traversal::Feature::Bush,
                    dayz_world::traversal::Feature::Rock,
                ]
                .into_iter()
                .any(|f| {
                    self.static_building_colliders
                        .features
                        .at(f, h, Some(oid), 2.0)
                        .is_some()
                })
            });
            if !is_non_building_feature
                && (self.static_building_colliders.has_collider_near(p, 16.0)
                    || valid_hit.is_some_and(|h| {
                        self.static_building_colliders.has_collider_near(h, 4.0)
                    }))
            {
                return Some(valid_hit.unwrap_or(p));
            }
        }
        if let Some(obj) = self.world_runtime.registry().get_by_object_id(oid)
            && obj.kind == EntityKind::Building
            && near_building(obj.position)
        {
            return Some(valid_hit.unwrap_or(p));
        }
        None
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
        action_id: i32,
        item: Option<u64>,
        target: Option<u64>,
        hit_pos: Option<[f32; 3]>,
        now: u64,
    ) {
        let Some(oid) = item else { return };
        let Some((nid, cls, _)) = self.usable_supply(sid, oid) else {
            return;
        };
        if item == target {
            return;
        }
        if let Some(id) = self.fire_target(sid, target) {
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
            if cls == "fireplace" {
                self.fireplaces.remove(&nid);
            }
            self.broadcast_fireplace_sync(server, id, &fire, Some(sid));
            self.fireplaces.insert(id, fire);
            self.save_fire(id);
            return;
        }

        if !matches!(action_id, 19 | 20 | 21 | 23) {
            return;
        }
        let is_oven = matches!(action_id, 20 | 23);
        let is_place_existing = matches!(action_id, 19 | 20);
        let Some(spawn_pos) = self.resolve_indoor_building_spawn_pos(sid, target, hit_pos) else {
            return;
        };

        // Check if an indoor fireplace/oven already exists at this hearth.
        let existing_indoor = self
            .fireplaces
            .iter()
            .find(|(_, fp)| {
                fp.roof_above
                    && (fp.position[0] - spawn_pos[0])
                        .hypot(fp.position[2] - spawn_pos[2])
                        .hypot(fp.position[1] - spawn_pos[1])
                        <= 1.5
            })
            .map(|(&fp_nid, _)| fp_nid);
        if let Some(existing_nid) = existing_indoor {
            if cls == "fireplace" {
                return;
            }
            let Some(mut fire) = self.fireplaces.get(&existing_nid).cloned() else {
                return;
            };
            if !fire.add_consumable(&cls, 1) {
                return;
            }
            let whole = self.world_runtime.item_quantity(nid).is_none();
            self.apply_item_wear_or_consume(server, sid, oid, 1., whole, 0., now);
            self.broadcast_fireplace_sync(server, existing_nid, &fire, Some(sid));
            self.fireplaces.insert(existing_nid, fire);
            self.save_fire(existing_nid);
            return;
        }

        let yaw = self.sessions.get(&sid).map_or(0.0, |s| s.spawn_yaw);
        let mut fire_proto = FireplaceState::new_indoor(0, spawn_pos, is_oven);
        if cls == "fireplace" {
            if let Some(source) = self.fire_snapshot(nid) {
                if source.is_burning || !source.cooking_slots.is_empty() {
                    return;
                }
                fire_proto.fuel_energy = source.fuel_energy;
                fire_proto.kindling_energy = source.kindling_energy;
                fire_proto.wetness01 = source.wetness01;
            }
        } else if is_place_existing || !fire_proto.add_consumable(&cls, 1) {
            return;
        }

        let indoor_cls = if is_oven {
            "OvenIndoor"
        } else {
            "FireplaceIndoor"
        };
        let Ok(fp_nid) = self.world_runtime.spawn_world_object(
            NetworkObjectSpec {
                kind: EntityKind::Item,
                shape: indoor_cls.to_owned(),
                position: spawn_pos,
                orientation: yaw_to_mat3(yaw),
                scale: 1.0,
                parent_net_id: None,
                local: false,
                initial_flags: 0,
            },
            now,
        ) else {
            return;
        };
        let Some(fp_oid) = self.world_runtime.registry().get(fp_nid).map(|o| o.object_id) else {
            let _ = self.world_runtime.despawn_world_object(fp_nid);
            return;
        };
        fire_proto.entity_oid = fp_oid;

        let whole = self.world_runtime.item_quantity(nid).is_none();
        self.apply_item_wear_or_consume(server, sid, oid, 1., whole, 0., now);
        if cls == "fireplace" {
            self.fireplaces.remove(&nid);
        }
        self.broadcast_fireplace_sync(server, fp_nid, &fire_proto, Some(sid));
        self.fireplaces.insert(fp_nid, fire_proto);
        self.save_fire(fp_nid);
        self.force_replication_refresh = true;
        self.db_dirty = true;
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

    fn register_and_persist_ground_drop(
        &mut self,
        item_nid: NetId,
        fallback_pos: [f32; 3],
        yaw: f32,
    ) {
        let Some(obj) = self.world_runtime.registry().get(item_nid).cloned() else {
            return;
        };
        let pos = if obj.position.iter().all(|v| v.is_finite()) {
            obj.position
        } else {
            fallback_pos
        };
        let hp01 = (self.item_health.get(&item_nid).copied().unwrap_or(100.0) / 100.0).clamp(0.0, 1.0);
        self.gameplay_rpc.register_ground_item(GroundItemEntry {
            object_net_id: item_nid.raw(),
            classname: obj.shape.clone(),
            position: Vec3::new(pos[0], pos[1], pos[2]),
            health01: hp01,
        });
        if self.is_persistable_world_container(item_nid) {
            self.persist_container_object(item_nid);
        } else if let Some(store) = self.world_store.as_mut() {
            let saved = *self.ce_persisted_ids.entry(item_nid).or_insert(obj.object_id);
            let state_flags = self
                .field
                .food_stages
                .get(&obj.object_id)
                .map_or(0, |s| s.ground_flags());
            let _ = store.upsert(PersistedWorldObject {
                object_id: saved,
                kind: WorldObjectKind::DynamicLoot,
                classname: obj.shape,
                position: pos,
                yaw,
                health01: hp01,
                state_flags,
                payload: encode_world_container_payload(
                    self.world_runtime.item_wetness(item_nid),
                    self.world_runtime.item_quantity(item_nid).map(|q| q.quantity),
                    &[],
                ),
            });
            self.world_store_dirty = true;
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
        if BaseStructureKind::from_classname(&class).is_none_or(|k| k == BaseStructureKind::Tent)
            || item == target
        {
            return;
        }
        let Some(obj) = self.world_runtime.registry().get(nid).cloned() else {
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
            _ if matches!(action, 199 | 288 | 289 | 290) => (nid, String::new(), 0.),
            Some(id) => {
                let Some(s) = self.usable_supply(sid, id) else {
                    return;
                };
                s
            }
            None if action == 155 => (nid, String::new(), 0.),
            _ => return,
        };
        if action == 199 {
            if !st.can_fold() || !self.world_runtime.registry().children_of(nid).is_empty() {
                return;
            }
            let kit_cls = match st.kind {
                BaseStructureKind::Fence => "FenceKit",
                BaseStructureKind::Watchtower => "WatchtowerKit",
                BaseStructureKind::Shelter => "ShelterKit",
                BaseStructureKind::Flagpole => "TerritoryFlagKit",
                BaseStructureKind::Tent => return,
            };
            let pos = st.position;
            self.base_structures.remove(&nid);
            self.field.deployed.remove(&oid);
            self.forget_ce_item(nid);
            self.despawn_and_broadcast_delete(server, nid, Some(sid));
            if let Some(kit_oid) = self.spawn_product(kit_cls, pos, now)
                && let Some(kit_nid) = self
                    .world_runtime
                    .registry()
                    .get_by_object_id(kit_oid)
                    .map(|o| o.net_id)
                && let Some(store) = self.world_store.as_mut()
            {
                self.ce_persisted_ids.insert(kit_nid, kit_oid);
                let _ = store.upsert(PersistedWorldObject {
                    object_id: kit_oid,
                    kind: WorldObjectKind::DynamicLoot,
                    classname: kit_cls.to_owned(),
                    position: pos,
                    yaw: 0.0,
                    health01: 1.0,
                    state_flags: 0,
                    payload: encode_world_container_payload(0.0, None, &[]),
                });
                self.world_store_dirty = true;
            }
            self.db_dirty = true;
            return;
        }
        if action == 290 {
            if st.kind != BaseStructureKind::Shelter || !st.has_base {
                return;
            }
            let pos = st.position;
            let yaw = st.yaw;
            for child in self.world_runtime.registry().children_of(nid).to_vec() {
                if let Ok(pkt) = self.world_runtime.move_inventory_item(
                    child,
                    CreateLocation::Ground {
                        position: pos,
                        quat: quat_from_yaw(yaw),
                    },
                    now,
                ) {
                    self.broadcast_bubble_reliable_for_net_id(server, child, Some(sid), &pkt);
                    self.register_and_persist_ground_drop(child, pos, yaw);
                }
            }
            self.base_structures.remove(&nid);
            self.field.deployed.remove(&oid);
            self.forget_ce_item(nid);
            self.despawn_and_broadcast_delete(server, nid, Some(sid));
            if let Some(kit_oid) = self.spawn_product("ShelterKit", pos, now)
                && let Some(kit_nid) = self
                    .world_runtime
                    .registry()
                    .get_by_object_id(kit_oid)
                    .map(|o| o.net_id)
            {
                self.register_and_persist_ground_drop(kit_nid, pos, 0.0);
            }
            let stick_pos = [pos[0] + 0.2, pos[1], pos[2]];
            if let Some(stick_oid) = self.spawn_product("LongWoodenStick", stick_pos, now)
                && let Some(stick_nid) = self
                    .world_runtime
                    .registry()
                    .get_by_object_id(stick_oid)
                    .map(|o| o.net_id)
            {
                self.register_and_persist_ground_drop(stick_nid, stick_pos, 0.0);
            }
            self.db_dirty = true;
            return;
        }
        let mut spend = false;
        let mut wear = 0.;
        if action == 288 {
            if st.raise_flag().is_err() {
                return;
            }
        } else if action == 289 {
            if st.lower_flag().is_err() {
                return;
            }
        } else if matches!(action, 200 | 201) {
            let unmount = action == 201;
            let bw_part = part.unwrap_or_else(|| {
                if unmount {
                    if (st.sync_parts_01 & (1 << 12)) != 0 {
                        "barbedwire_2"
                    } else {
                        "barbedwire_1"
                    }
                } else if (st.sync_parts_01 & (1 << 11)) == 0 {
                    "barbedwire_1"
                } else {
                    "barbedwire_2"
                }
            });
            let mut consumed_bw_child: Option<(NetId, u64)> = None;
            if !unmount && st.attached_materials.get("barbedwire").copied().unwrap_or(0) == 0 {
                let bw_child = self
                    .world_runtime
                    .registry()
                    .children_of(nid)
                    .iter()
                    .copied()
                    .find(|&cid| {
                        self.world_runtime
                            .registry()
                            .get(cid)
                            .is_some_and(|o| o.shape.eq_ignore_ascii_case("BarbedWire"))
                    });
                if let Some(child_nid) = bw_child
                    && let Some(child_oid) = self
                        .world_runtime
                        .registry()
                        .get(child_nid)
                        .map(|o| o.object_id)
                        .filter(|&o| o != 0)
                    && st.deposit("barbedwire", 1)
                {
                    consumed_bw_child = Some((child_nid, child_oid));
                }
            }
            let Ok(change) = st.construct(bw_part, &tool, unmount) else {
                return;
            };
            if let Some((child_nid, child_oid)) = consumed_bw_child {
                if let Ok(sj_pkt) =
                    ReplicationMessage::SyncJuncture(SyncJunctureMsg::delete_item(child_oid))
                        .encode_framed()
                {
                    let _ = server.send_reliable_game_message(sid, &sj_pkt);
                }
                self.despawn_and_broadcast_delete(server, child_nid, Some(sid));
            }
            wear = change.tool_wear;
        } else if !dismantle && matches!(tool.as_str(), "combinationlock" | "combinationlock4") {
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
        if !matches!(action, 288 | 289)
            && let Some(id) = item
        {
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dayz_server::transport::{DiagnosticServices, LocalTransportAdmission};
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

    fn make_test_runtime(journal: &Journal) -> TestRuntime {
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
    }

    fn attach_player(
        coord: &mut Stage4Coordinator,
        pos: [f32; 3],
    ) -> (SessionId, u64, SocketAddr) {
        let src: SocketAddr = "127.0.0.1:41301".parse().unwrap();
        let sess = dayz_session::SessionRegistry::new(1)
            .unwrap()
            .admit(src, ())
            .unwrap();
        let uid = "camp-tester-1".to_owned();
        coord.prepare_character_for_session(sess, 10, 3001, &uid, "CampTester");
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
    }

    fn send_action(
        coord: &mut Stage4Coordinator,
        input: &mut TestRuntime,
        sess: SessionId,
        src: SocketAddr,
        action_id: i32,
        main_oid: Option<u64>,
        target_oid: Option<u64>,
        pos: [f32; 3],
        part_type: Option<&str>,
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
        if let Some(part) = part_type {
            pw.write_string(part);
        }
        coord.dispatch_client_udt_entry(input, sess, &pw.into_bytes(), src, journal);
    }

    #[test]
    fn deployed_tent_cargo_survives_restart_with_legacy_bb01_mat1_compat() {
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

        let seq = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!("dayz_tent_cargo_{}_{seq}", std::process::id()));
        let persistence_dir = root.join("storage_1");
        let mpmissions = root.join("mpmissions");
        std::fs::create_dir_all(&persistence_dir).unwrap();
        std::fs::create_dir_all(mpmissions.join("dayzOffline.chernarusplus")).unwrap();
        let cfg = DedicatedServerConfig::from_raw_texts(
            "hostname=\"TentCargoTest\"; maxPlayers=4; verifySignatures=0; class Missions { class DayZ { template=\"dayzOffline.chernarusplus\"; }; };",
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

        let pos = [6500.0, 10.0, 2500.0];
        let legacy_fence_pos = [6508.0, 10.0, 2508.0];
        let journal: Journal = Rc::new(RefCell::new(Vec::new()));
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
            let mut input = make_test_runtime(&journal);
            let (sess, p_oid, src) = attach_player(&mut coord, pos);

            // Deploy MediumTent via ActionDeployObject (80).
            let tent_oid = coord.spawn_product("MediumTent", pos, 10).unwrap();
            let tent_nid = coord.world_runtime.registry().get_by_object_id(tent_oid).unwrap().net_id;
            coord
                .world_runtime
                .move_inventory_item(tent_nid, CreateLocation::Hands { parent_net_id: p_oid }, 20)
                .unwrap();
            coord.session_hands_item.insert(sess, tent_oid);
            send_action(&mut coord, &mut input, sess, src, 80, Some(tent_oid), None, pos, None, &journal);
            coord.started_at -= std::time::Duration::from_millis(3_000);
            coord.tick_world(&mut input, 50, &journal);
            assert!(coord.base_structures.get(&tent_nid).is_some_and(|st| st.has_base));

            // Move Apple and DryBag_Yellow -> BandageDressing into MediumTent via INPUT_UDT_INVENTORY SYNC_MOVE.
            let apple_oid = coord.spawn_product("Apple", pos, 30).unwrap();
            let bag_oid = coord.spawn_product("DryBag_Yellow", pos, 40).unwrap();
            let bag_nid = coord.world_runtime.registry().get_by_object_id(bag_oid).unwrap().net_id;
            let band_oid = coord.spawn_product("BandageDressing", pos, 50).unwrap();
            let band_nid = coord.world_runtime.registry().get_by_object_id(band_oid).unwrap().net_id;
            coord
                .world_runtime
                .move_inventory_item(
                    band_nid,
                    CreateLocation::Cargo {
                        parent_net_id: bag_oid,
                        cargo_idx: 0,
                        row: 0,
                        col: 0,
                        flip: false,
                    },
                    60,
                )
                .unwrap();

            for item_oid in [apple_oid, bag_oid] {
                let mut pw = ParamsWriter::new();
                pw.write_int(8); // INPUT_UDT_INVENTORY
                pw.write_int(1); // SYNC_MOVE
                pw.write_int(1); // Ground
                pw.write_network_id(item_oid);
                pw.write_vec3(pos).unwrap();
                pw.write_float(0.0).unwrap();
                pw.write_float(0.0).unwrap();
                pw.write_float(0.0).unwrap();
                pw.write_float(1.0).unwrap();
                pw.write_int(3); // Cargo into MediumTent
                pw.write_network_id(tent_oid);
                pw.write_network_id(item_oid);
                pw.write_int(0);
                pw.write_int(0);
                pw.write_int(0);
                pw.write_bool(false);
                coord.dispatch_client_udt_entry(&mut input, sess, &pw.into_bytes(), src, &journal);
            }
            assert_eq!(coord.world_runtime.registry().get(bag_nid).unwrap().parent_net_id, Some(tent_nid));

            // Also persist a legacy BB01+MAT1 Fence record without any cargo tail.
            let mut legacy_fence = BaseStructureState::new(9_009_001, "Fence", legacy_fence_pos, 0.5);
            legacy_fence.deposit("nail", 17);
            legacy_fence.has_base = true;
            legacy_fence.sync_parts_01 = 1;
            let legacy_payload = legacy_fence.save_payload();
            coord
                .world_store
                .as_mut()
                .unwrap()
                .upsert(PersistedWorldObject {
                    object_id: 9_009_001,
                    kind: WorldObjectKind::BaseStructure,
                    classname: "Fence".to_owned(),
                    position: legacy_fence_pos,
                    yaw: 0.5,
                    health01: 1.0,
                    state_flags: 1,
                    payload: legacy_payload,
                })
                .unwrap();

            coord.shutdown_persistence();
        }

        // Restart and verify both deployed tent nested cargo AND legacy BB01+MAT1 fence!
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
            let (&tent_nid, tent_st) = coord
                .base_structures
                .iter()
                .find(|(_, st)| st.kind == BaseStructureKind::Tent)
                .expect("restored MediumTent");
            assert!(tent_st.has_base);
            let children = coord.world_runtime.collect_children_bfs(tent_nid, 32);
            assert_eq!(children.len(), 3, "Apple, DryBag_Yellow, and nested BandageDressing must restore");
            let apple_obj = children
                .iter()
                .filter_map(|&nid| coord.world_runtime.registry().get(nid))
                .find(|o| o.shape == "Apple")
                .expect("restored Apple in tent");
            assert_eq!(coord.field.food_stages.get(&apple_obj.object_id), Some(&FoodStageType::Raw));

            let (_, legacy_fence) = coord
                .base_structures
                .iter()
                .find(|(_, st)| st.kind == BaseStructureKind::Fence)
                .expect("restored legacy Fence");
            assert_eq!(legacy_fence.attached_materials.get("nail"), Some(&17));
            assert!(legacy_fence.has_base);

            coord.shutdown_persistence();
        }
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn indoor_fireplace_and_oven_place_on_static_wrp_building_and_cook() {
        let pos = [6500.0, 10.0, 2500.0];
        let mut coord = Stage4Coordinator::new(
            None,
            PlayerSpawnPointsConfig::parse(FALLBACK_CHERNARUS_SPAWN_XML).unwrap(),
            None,
        );
        let static_building_oid = (1u64 << 63) | 0x1234_5678;
        coord.static_building_doors = dayz_world::StaticBuildingDoorIndex::from_parts(
            vec![dayz_world::StaticBuildingModel {
                class_name: "Land_House_1W01".to_owned(),
                door_count: 1,
                anim_count: 1,
                door_to_anim: vec![0],
                component_to_door: Default::default(),
            }],
            vec![dayz_world::StaticBuildingInstance {
                object_id: static_building_oid,
                position: [6502.0, 10.0, 2502.0],
                model_idx: 0,
            }],
        );
        let journal: Journal = Rc::new(RefCell::new(Vec::new()));
        let mut input = make_test_runtime(&journal);
        let (sess, p_oid, src) = attach_player(&mut coord, pos);

        // 1. ActionPlaceFireplaceIndoor (19) with a Fireplace item targeting static WRP building.
        let fp_item_oid = coord.spawn_product("Fireplace", pos, 10).unwrap();
        let fp_item_nid = coord.world_runtime.registry().get_by_object_id(fp_item_oid).unwrap().net_id;
        coord
            .world_runtime
            .move_inventory_item(fp_item_nid, CreateLocation::Hands { parent_net_id: p_oid }, 20)
            .unwrap();
        coord.session_hands_item.insert(sess, fp_item_oid);
        send_action(
            &mut coord,
            &mut input,
            sess,
            src,
            19,
            Some(fp_item_oid),
            Some(static_building_oid),
            [6500.5, 10.0, 2500.5],
            None,
            &journal,
        );
        let (&indoor_fp_nid, indoor_fp) = coord
            .fireplaces
            .iter()
            .find(|&(&nid, _)| {
                coord.world_runtime.registry().get(nid).is_some_and(|o| o.shape == "FireplaceIndoor")
            })
            .expect("FireplaceIndoor must spawn on static WRP building");
        assert!(indoor_fp.roof_above);
        assert!(!indoor_fp.is_oven);
        let indoor_fp_oid = coord.world_runtime.registry().get(indoor_fp_nid).unwrap().object_id;

        // 2. Ignite FireplaceIndoor via ActionLightItemOnFire (133) with Matchbox.
        let match_oid = coord.spawn_product("Matchbox", pos, 30).unwrap();
        send_action(
            &mut coord,
            &mut input,
            sess,
            src,
            133,
            Some(match_oid),
            Some(indoor_fp_oid),
            [6500.5, 10.0, 2500.5],
            None,
            &journal,
        );
        coord.started_at -= std::time::Duration::from_millis(3_000);
        coord.tick_world(&mut input, 50, &journal);
        assert!(coord.fireplaces[&indoor_fp_nid].is_burning);

        // 3. ActionCreateIndoorOven (23) with Firewood at nearby spot -> spawns OvenIndoor (`is_oven = true`).
        let wood_oid = coord.spawn_product("Firewood", pos, 40).unwrap();
        send_action(
            &mut coord,
            &mut input,
            sess,
            src,
            23,
            Some(wood_oid),
            Some(static_building_oid),
            [6503.0, 10.0, 2503.0],
            None,
            &journal,
        );
        let (&oven_nid, oven_fp) = coord
            .fireplaces
            .iter()
            .find(|&(&nid, _)| {
                coord.world_runtime.registry().get(nid).is_some_and(|o| o.shape == "OvenIndoor")
            })
            .expect("OvenIndoor must spawn on static WRP building");
        assert!(oven_fp.roof_above);
        assert!(oven_fp.is_oven);
        assert!(oven_fp.fuel_energy > 0.0);

        // 4. ActionPlaceOvenIndoor (20) with another Fireplace item at a third spot -> spawns OvenIndoor (`is_oven = true`).
        let fp2_oid = coord.spawn_product("Fireplace", pos, 50).unwrap();
        send_action(
            &mut coord,
            &mut input,
            sess,
            src,
            20,
            Some(fp2_oid),
            Some(static_building_oid),
            [6497.0, 10.0, 2497.0],
            None,
            &journal,
        );
        assert!(coord.fireplaces.iter().filter(|(_, f)| f.is_oven).count() >= 2);
        assert!(coord.fireplaces.contains_key(&oven_nid));
    }

    #[test]
    fn remaining_base_building_actions_and_watchtower_upper_levels() {
        let pos = [6500.0, 10.0, 2500.0];
        let mut coord = Stage4Coordinator::new(
            None,
            PlayerSpawnPointsConfig::parse(FALLBACK_CHERNARUS_SPAWN_XML).unwrap(),
            None,
        );
        let journal: Journal = Rc::new(RefCell::new(Vec::new()));
        let mut input = make_test_runtime(&journal);
        let (sess, _p_oid, src) = attach_player(&mut coord, pos);

        let advance = |coord: &mut Stage4Coordinator, input: &mut TestRuntime, ms: u64| {
            coord.started_at -= std::time::Duration::from_millis(ms);
            coord.tick_world(input, 50, &journal);
        };

        // 1. ActionFoldBaseBuildingObject (199) folds unbuilt Fence into FenceKit.
        let fence_kit_oid = coord.spawn_product("FenceKit", pos, 10).unwrap();
        send_action(&mut coord, &mut input, sess, src, 79, Some(fence_kit_oid), None, pos, None, &journal);
        advance(&mut coord, &mut input, 3_000);
        let (&fence_nid, fence_st) = coord
            .base_structures
            .iter()
            .find(|(_, s)| s.kind == BaseStructureKind::Fence)
            .unwrap();
        let fence_oid = fence_st.entity_oid;
        send_action(&mut coord, &mut input, sess, src, 199, None, Some(fence_oid), pos, None, &journal);
        advance(&mut coord, &mut input, 3_000);
        assert!(!coord.base_structures.contains_key(&fence_nid));
        assert!(coord.world_runtime.registry().iter_active().any(|o| o.shape == "FenceKit"));

        // 2. ActionMountBarbedWire (200) & ActionUnmountBarbedWire (201) on Fence with Pliers.
        let fence2_oid = coord.spawn_product("Fence", pos, 20).unwrap();
        let fence2_nid = coord.world_runtime.registry().get_by_object_id(fence2_oid).unwrap().net_id;
        let mut f_state = BaseStructureState::new(fence2_oid, "Fence", pos, 0.0);
        f_state.deposit("woodenlog", 2);
        f_state.deposit("barbedwire", 1);
        f_state.construct("base", "shovel", false).unwrap();
        coord.base_structures.insert(fence2_nid, f_state);
        let pliers_oid = coord.spawn_product("Pliers", pos, 30).unwrap();
        send_action(&mut coord, &mut input, sess, src, 200, Some(pliers_oid), Some(fence2_oid), pos, None, &journal);
        advance(&mut coord, &mut input, 3_000);
        assert_ne!(coord.base_structures[&fence2_nid].sync_parts_01 & (1 << 11), 0);
        send_action(&mut coord, &mut input, sess, src, 201, Some(pliers_oid), Some(fence2_oid), pos, None, &journal);
        advance(&mut coord, &mut input, 3_000);
        assert_eq!(coord.base_structures[&fence2_nid].sync_parts_01 & (1 << 11), 0);

        // 3. ActionRaiseFlag (288) & ActionLowerFlag (289) on TerritoryFlag.
        let flag_oid = coord.spawn_product("TerritoryFlag", pos, 40).unwrap();
        let flag_nid = coord.world_runtime.registry().get_by_object_id(flag_oid).unwrap().net_id;
        let mut fl_state = BaseStructureState::new(flag_oid, "TerritoryFlag", pos, 0.0);
        fl_state.deposit("woodenlog", 1);
        fl_state.construct("base", "shovel", false).unwrap();
        coord.base_structures.insert(flag_nid, fl_state);
        send_action(&mut coord, &mut input, sess, src, 288, None, Some(flag_oid), pos, None, &journal);
        assert!(coord.base_structures[&flag_nid].is_flag_raised());
        send_action(&mut coord, &mut input, sess, src, 289, None, Some(flag_oid), pos, None, &journal);
        assert!(!coord.base_structures[&flag_nid].is_flag_raised());

        // 4. ActionDeconstructShelter (290) on built ShelterSite -> removes shelter & spawns ShelterKit.
        let sh_oid = coord.spawn_product("ShelterSite", pos, 50).unwrap();
        let sh_nid = coord.world_runtime.registry().get_by_object_id(sh_oid).unwrap().net_id;
        let mut sh_state = BaseStructureState::new(sh_oid, "ShelterSite", pos, 0.0);
        sh_state.deposit("longwoodenstick", 4);
        sh_state.deposit("woodenstick", 50);
        sh_state.construct("base", "", false).unwrap();
        coord.base_structures.insert(sh_nid, sh_state);
        send_action(&mut coord, &mut input, sess, src, 290, None, Some(sh_oid), pos, None, &journal);
        assert!(!coord.base_structures.contains_key(&sh_nid));
        assert!(coord.world_runtime.registry().iter_active().any(|o| o.shape == "ShelterKit"));

        // 5. Watchtower level_1_*, level_2_*, level_3_* via ActionBuildPart (154).
        let wt_oid = coord.spawn_product("Watchtower", pos, 60).unwrap();
        let wt_nid = coord.world_runtime.registry().get_by_object_id(wt_oid).unwrap().net_id;
        let mut wt_state = BaseStructureState::new(wt_oid, "Watchtower", pos, 0.0);
        wt_state.deposit("woodenlog", 12);
        wt_state.deposit("woodenplank", 20);
        wt_state.deposit("metalplate", 6);
        wt_state.deposit("nail", 60);
        coord.base_structures.insert(wt_nid, wt_state);
        let shovel_oid = coord.spawn_product("Shovel", pos, 70).unwrap();
        let hammer_oid = coord.spawn_product("Hammer", pos, 80).unwrap();
        for (part, tool) in [
            ("level_1_base", shovel_oid),
            ("level_1_roof", hammer_oid),
            ("level_2_base", hammer_oid),
            ("level_2_wall_1_base_down", hammer_oid),
            ("level_2_wall_1_wood_down", hammer_oid),
            ("level_3_base", hammer_oid),
            ("level_3_roof", hammer_oid),
        ] {
            send_action(&mut coord, &mut input, sess, src, 154, Some(tool), Some(wt_oid), pos, Some(part), &journal);
            advance(&mut coord, &mut input, 3_000);
        }
        let built = &coord.base_structures[&wt_nid];
        assert!(built.has_base);
        assert_ne!(built.sync_parts_02, 0);
        assert_ne!(built.sync_parts_03, 0);
    }

    #[test]
    fn failed_mount_barbed_wire_preserves_attached_child() {
        let pos = [120.0, 10.0, 120.0];
        let mut coord = Stage4Coordinator::new(
            None,
            PlayerSpawnPointsConfig::parse(FALLBACK_CHERNARUS_SPAWN_XML).unwrap(),
            None,
        );
        let journal: Journal = Rc::new(RefCell::new(Vec::new()));
        let mut input = make_test_runtime(&journal);
        let (sess, _p_oid, src) = attach_player(&mut coord, pos);
        let advance = |coord: &mut Stage4Coordinator, input: &mut TestRuntime, ms: u64| {
            coord.started_at -= std::time::Duration::from_millis(ms);
            coord.tick_world(input, 50, &journal);
        };

        let fence_oid = coord.spawn_product("Fence", pos, 10).unwrap();
        let fence_nid = coord.world_runtime.registry().get_by_object_id(fence_oid).unwrap().net_id;
        coord.field.deployed.insert(fence_oid);
        coord
            .base_structures
            .insert(fence_nid, BaseStructureState::new(fence_oid, "Fence", pos, 0.0));

        let bw_oid = coord.spawn_product("BarbedWire", pos, 11).unwrap();
        let bw_nid = coord.world_runtime.registry().get_by_object_id(bw_oid).unwrap().net_id;
        coord
            .world_runtime
            .move_inventory_item(
                bw_nid,
                dayz_world::CreateLocation::Attachment {
                    parent_net_id: fence_oid,
                    slot_id: 0,
                },
                12,
            )
            .unwrap();

        let pliers_oid = coord.spawn_product("Pliers", pos, 13).unwrap();
        let hammer_oid = coord.spawn_product("Hammer", pos, 14).unwrap();

        // Attempt 1: mounting BarbedWire without a built base must fail construct AND keep BarbedWire attached.
        send_action(
            &mut coord,
            &mut input,
            sess,
            src,
            200,
            Some(pliers_oid),
            Some(fence_oid),
            pos,
            Some("barbedwire"),
            &journal,
        );
        advance(&mut coord, &mut input, 3_000);
        assert!(coord.world_runtime.registry().get(bw_nid).is_some_and(|o| o.is_active()));
        assert!(coord.world_runtime.registry().children_of(fence_nid).contains(&bw_nid));

        // Build base, then attempt 2: wrong tool ("Hammer") must also fail construct AND preserve BarbedWire.
        {
            let st = coord.base_structures.get_mut(&fence_nid).unwrap();
            assert!(st.deposit("woodenlog", 2));
            st.construct("base", "shovel", false).unwrap();
        }
        send_action(
            &mut coord,
            &mut input,
            sess,
            src,
            200,
            Some(hammer_oid),
            Some(fence_oid),
            pos,
            Some("barbedwire"),
            &journal,
        );
        advance(&mut coord, &mut input, 3_000);
        assert!(coord.world_runtime.registry().get(bw_nid).is_some_and(|o| o.is_active()));
        assert!(coord.world_runtime.registry().children_of(fence_nid).contains(&bw_nid));

        // Valid mount with Pliers on fence with base succeeds and consumes BarbedWire child.
        send_action(
            &mut coord,
            &mut input,
            sess,
            src,
            200,
            Some(pliers_oid),
            Some(fence_oid),
            pos,
            Some("barbedwire_1"),
            &journal,
        );
        advance(&mut coord, &mut input, 3_000);
        assert!(!coord.world_runtime.registry().get(bw_nid).is_some_and(|o| o.is_active()));
        assert!(!coord.world_runtime.registry().children_of(fence_nid).contains(&bw_nid));
        assert_ne!(coord.base_structures[&fence_nid].sync_parts_01 & (1 << 11), 0);
    }

    #[test]
    fn structure_actions_succeed_while_holding_non_empty_container_and_deconstruct_shelter_persists() {
        let dir = std::env::temp_dir().join(format!(
            "dayz_camp_batch3_actions_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let pos = [140.0, 10.0, 140.0];
        let mut coord = Stage4Coordinator::new(
            None,
            PlayerSpawnPointsConfig::parse(FALLBACK_CHERNARUS_SPAWN_XML).unwrap(),
            None,
        );
        coord.world_store = Some(
            dayz_enforce::world_storage::AsyncWorldObjectStore::open(&dir).unwrap(),
        );
        let journal: Journal = Rc::new(RefCell::new(Vec::new()));
        let mut input = make_test_runtime(&journal);
        let (sess, _p_oid, src) = attach_player(&mut coord, pos);
        let advance = |coord: &mut Stage4Coordinator, input: &mut TestRuntime, ms: u64| {
            coord.started_at -= std::time::Duration::from_millis(ms);
            coord.tick_world(input, 50, &journal);
        };

        // Player holds a non-empty DryBag_Yellow containing an Apple (`usable_supply` returns None for it).
        let bag_oid = coord.spawn_product("DryBag_Yellow", pos, 10).unwrap();
        let bag_nid = coord.world_runtime.registry().get_by_object_id(bag_oid).unwrap().net_id;
        let apple_oid = coord.spawn_product("Apple", pos, 11).unwrap();
        let apple_nid = coord.world_runtime.registry().get_by_object_id(apple_oid).unwrap().net_id;
        coord
            .world_runtime
            .move_inventory_item(
                apple_nid,
                dayz_world::CreateLocation::Cargo {
                    parent_net_id: bag_oid,
                    cargo_idx: 0,
                    row: 0,
                    col: 0,
                    flip: false,
                },
                12,
            )
            .unwrap();
        coord.session_hands_item.insert(sess, bag_oid);

        // 1. ActionFoldBaseBuildingObject (199) succeeds while holding non-empty bag.
        let fence_oid = coord.spawn_product("Fence", pos, 20).unwrap();
        let fence_nid = coord.world_runtime.registry().get_by_object_id(fence_oid).unwrap().net_id;
        coord.field.deployed.insert(fence_oid);
        coord
            .base_structures
            .insert(fence_nid, BaseStructureState::new(fence_oid, "Fence", pos, 0.0));
        send_action(
            &mut coord,
            &mut input,
            sess,
            src,
            199,
            Some(bag_oid),
            Some(fence_oid),
            pos,
            None,
            &journal,
        );
        advance(&mut coord, &mut input, 3_000);
        assert!(coord.world_runtime.registry().iter_active().any(|o| o.shape == "FenceKit"));

        // 2. ActionRaiseFlag (288) & ActionLowerFlag (289) succeed while holding non-empty bag.
        let flag_oid = coord.spawn_product("TerritoryFlag", pos, 30).unwrap();
        let flag_nid = coord.world_runtime.registry().get_by_object_id(flag_oid).unwrap().net_id;
        coord.field.deployed.insert(flag_oid);
        let mut flag_st = BaseStructureState::new(flag_oid, "TerritoryFlag", pos, 0.0);
        assert!(flag_st.deposit("woodenlog", 1));
        flag_st.construct("base", "shovel", false).unwrap();
        coord.base_structures.insert(flag_nid, flag_st);

        send_action(
            &mut coord,
            &mut input,
            sess,
            src,
            288,
            Some(bag_oid),
            Some(flag_oid),
            pos,
            None,
            &journal,
        );
        advance(&mut coord, &mut input, 3_000);
        assert!(coord.base_structures[&flag_nid].is_flag_raised());

        send_action(
            &mut coord,
            &mut input,
            sess,
            src,
            289,
            Some(bag_oid),
            Some(flag_oid),
            pos,
            None,
            &journal,
        );
        advance(&mut coord, &mut input, 3_000);
        assert!(!coord.base_structures[&flag_nid].is_flag_raised());

        // 3. ActionDeconstructShelter (290) succeeds while holding non-empty bag, and registers +
        // persists relocated shelter cargo children and spawned ShelterKit + LongWoodenStick.
        let shelter_oid = coord.spawn_product("ShelterStick", pos, 40).unwrap();
        let shelter_nid = coord.world_runtime.registry().get_by_object_id(shelter_oid).unwrap().net_id;
        coord.field.deployed.insert(shelter_oid);
        let mut shelter_st = BaseStructureState::new(shelter_oid, "ShelterStick", pos, 0.0);
        assert!(shelter_st.deposit("longwoodenstick", 4));
        assert!(shelter_st.deposit("woodenstick", 50));
        shelter_st.construct("base", "", false).unwrap();
        coord.base_structures.insert(shelter_nid, shelter_st);
        let rag_oid = coord.spawn_product("Rag", pos, 41).unwrap();
        let rag_nid = coord.world_runtime.registry().get_by_object_id(rag_oid).unwrap().net_id;
        coord
            .world_runtime
            .move_inventory_item(
                rag_nid,
                dayz_world::CreateLocation::Cargo {
                    parent_net_id: shelter_oid,
                    cargo_idx: 0,
                    row: 0,
                    col: 0,
                    flip: false,
                },
                42,
            )
            .unwrap();
        coord.gameplay_rpc.unregister_ground_item(rag_nid.raw());

        send_action(
            &mut coord,
            &mut input,
            sess,
            src,
            290,
            Some(bag_oid),
            Some(shelter_oid),
            pos,
            None,
            &journal,
        );
        advance(&mut coord, &mut input, 3_000);

        // Relocated Rag child must be registered as a ground item and persisted in world_store.
        assert!(coord.world_runtime.registry().get(rag_nid).is_some_and(|o| o.is_active()));
        assert!(coord.gameplay_rpc.ground_item(rag_nid.raw()).is_some());
        assert!(coord.world_store.as_ref().unwrap().get(rag_oid).is_some());

        // Spawned ShelterKit and LongWoodenStick must be registered and persisted in world_store.
        let (kit_nid, kit_oid) = coord
            .world_runtime
            .registry()
            .iter_active()
            .find(|o| o.shape == "ShelterKit")
            .map(|o| (o.net_id, o.object_id))
            .expect("ShelterKit spawned");
        let (stick_nid, stick_oid) = coord
            .world_runtime
            .registry()
            .iter_active()
            .find(|o| o.shape == "LongWoodenStick")
            .map(|o| (o.net_id, o.object_id))
            .expect("LongWoodenStick spawned");
        assert!(coord.gameplay_rpc.ground_item(kit_nid.raw()).is_some());
        assert!(coord.world_store.as_ref().unwrap().get(kit_oid).is_some());
        assert!(coord.gameplay_rpc.ground_item(stick_nid.raw()).is_some());
        assert!(coord.world_store.as_ref().unwrap().get(stick_oid).is_some());

        // Non-empty container in hands remains intact.
        assert!(coord.world_runtime.registry().get(bag_nid).is_some_and(|o| o.is_active()));
        assert!(coord.world_runtime.registry().get(apple_nid).is_some_and(|o| o.is_active()));

        coord.shutdown_persistence();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn indoor_fireplace_rejects_static_wrp_non_building_and_accepts_building_collider() {
        let bldg_oid = (1u64 << 63) | 42;
        let colliders = vec![dayz_world::StaticBuildingCollider {
            building_oid: bldg_oid,
            min: [195.0, 0.0, 195.0],
            max: [205.0, 20.0, 205.0],
        }];

        // Player standing next to a non-building static WRP object (tree/rock/open terrain) at [500, 10, 500].
        let outer_pos = [500.0, 10.0, 500.0];
        let mut coord_outer = Stage4Coordinator::new(
            None,
            PlayerSpawnPointsConfig::parse(FALLBACK_CHERNARUS_SPAWN_XML).unwrap(),
            None,
        );
        coord_outer.static_building_colliders =
            dayz_world::StaticBuildingColliderIndex::from_colliders(colliders.clone());
        let journal_outer: Journal = Rc::new(RefCell::new(Vec::new()));
        let mut input_outer = make_test_runtime(&journal_outer);
        let (sess_outer, _p_oid_outer, src_outer) = attach_player(&mut coord_outer, outer_pos);

        let fp_oid = coord_outer.spawn_product("Fireplace", outer_pos, 10).unwrap();
        let fp_nid = coord_outer
            .world_runtime
            .registry()
            .get_by_object_id(fp_oid)
            .unwrap()
            .net_id;
        coord_outer.session_hands_item.insert(sess_outer, fp_oid);

        let non_building_wrp_oid = (1u64 << 63) | 999;
        send_action(
            &mut coord_outer,
            &mut input_outer,
            sess_outer,
            src_outer,
            19,
            Some(fp_oid),
            Some(non_building_wrp_oid),
            [501.0, 10.0, 501.0],
            None,
            &journal_outer,
        );
        coord_outer.started_at -= std::time::Duration::from_millis(3_000);
        coord_outer.tick_world(&mut input_outer, 50, &journal_outer);
        assert!(
            !coord_outer
                .world_runtime
                .registry()
                .iter_active()
                .any(|o| o.shape == "FireplaceIndoor")
        );
        assert!(
            coord_outer
                .world_runtime
                .registry()
                .get(fp_nid)
                .is_some_and(|o| o.is_active())
        );

        // Player inside static building collider [195..205] places FireplaceIndoor cleanly.
        let inner_pos = [200.0, 10.0, 200.0];
        let mut coord_inner = Stage4Coordinator::new(
            None,
            PlayerSpawnPointsConfig::parse(FALLBACK_CHERNARUS_SPAWN_XML).unwrap(),
            None,
        );
        coord_inner.static_building_colliders =
            dayz_world::StaticBuildingColliderIndex::from_colliders(colliders);
        let journal_inner: Journal = Rc::new(RefCell::new(Vec::new()));
        let mut input_inner = make_test_runtime(&journal_inner);
        let (sess_inner, _p_oid_inner, src_inner) = attach_player(&mut coord_inner, inner_pos);

        let fp2_oid = coord_inner.spawn_product("Fireplace", inner_pos, 10).unwrap();
        coord_inner.session_hands_item.insert(sess_inner, fp2_oid);
        send_action(
            &mut coord_inner,
            &mut input_inner,
            sess_inner,
            src_inner,
            19,
            Some(fp2_oid),
            Some(bldg_oid),
            [201.0, 10.0, 201.0],
            None,
            &journal_inner,
        );
        coord_inner.started_at -= std::time::Duration::from_millis(3_000);
        coord_inner.tick_world(&mut input_inner, 50, &journal_inner);
        assert!(
            coord_inner
                .world_runtime
                .registry()
                .iter_active()
                .any(|o| o.shape == "FireplaceIndoor")
        );
        assert!(coord_inner.fireplaces.values().any(|f| f.roof_above));
    }

    #[test]
    fn save_ground_condition_preserves_trailing_payload_blocks() {
        let dir = std::env::temp_dir().join(format!(
            "dayz_camp_batch3_cond_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let pos = [180.0, 10.0, 180.0];
        let mut coord = Stage4Coordinator::new(
            None,
            PlayerSpawnPointsConfig::parse(FALLBACK_CHERNARUS_SPAWN_XML).unwrap(),
            None,
        );
        coord.world_store = Some(
            dayz_enforce::world_storage::AsyncWorldObjectStore::open(&dir).unwrap(),
        );

        let radio_oid = coord.spawn_product("PersonalRadio", pos, 10).unwrap();
        let radio_nid = coord.world_runtime.registry().get_by_object_id(radio_oid).unwrap().net_id;
        coord.ce_persisted_ids.insert(radio_nid, radio_oid);

        let trailing_blocks = b"NC01\x01\x00\x00\x00RD01\x01\x00\x00\x00\x40\x42\x0f\x00";
        let mut seeded_payload =
            dayz_enforce::world_storage::encode_world_container_payload(0.1, Some(1.0), &[]);
        seeded_payload.extend_from_slice(trailing_blocks);
        coord
            .world_store
            .as_mut()
            .unwrap()
            .upsert(dayz_enforce::world_storage::PersistedWorldObject {
                object_id: radio_oid,
                kind: dayz_enforce::world_storage::WorldObjectKind::DynamicLoot,
                classname: "PersonalRadio".to_string(),
                position: pos,
                yaw: 0.0,
                health01: 1.0,
                state_flags: 0,
                payload: seeded_payload,
            })
            .unwrap();

        coord.world_runtime.set_item_wetness(radio_nid, 0.75);
        coord.save_ground_condition(radio_nid, None);

        let saved = coord
            .world_store
            .as_ref()
            .unwrap()
            .get(radio_oid)
            .expect("persisted radio record");
        assert!(saved.payload.starts_with(b"CT01"));
        assert_eq!(saved.payload[4..8], 0.75f32.to_le_bytes());
        assert!(
            saved.payload.ends_with(trailing_blocks),
            "expected trailing NC01/RD01 blocks preserved, got {:?}",
            saved.payload
        );

        coord.shutdown_persistence();
        let _ = std::fs::remove_dir_all(&dir);
    }
}
