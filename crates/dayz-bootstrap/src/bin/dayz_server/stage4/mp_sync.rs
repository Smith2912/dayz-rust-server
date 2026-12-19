//! M4 Multiplayer, Vehicle Repair NetSync, Crash Unconsciousness,
//! Ground Radio/PA Broadcaster (`254..=256`), and Corpse Skinning helpers.

use super::*;
use dayz_enforce::survival::UNCONSCIOUS_SHOCK_THRESHOLD;
use dayz_world::replication_wire::{SJ_SHOCK, SJ_UNCONSCIOUSNESS, TransmitterStateMsg};

const GROUND_RADIO_TAG: &[u8; 4] = b"RD01";
const GROUND_RADIO_MAX_DIST_SQ: f32 = 25.0; // 5.0 m matching `session_voice_device`

#[inline]
pub(super) fn is_ground_transmitter_shape(shape: &str) -> bool {
    shape.eq_ignore_ascii_case("BaseRadio") || shape.eq_ignore_ascii_case("PASBroadcaster")
}

#[inline]
fn skip_child_item_fields(payload: &[u8], pos: &mut usize) -> Option<()> {
    let cls_len = usize::from(u16::from_le_bytes(
        payload.get(*pos..*pos + 2)?.try_into().ok()?,
    ));
    *pos += 2;
    if cls_len == 0 || cls_len > 256 || payload.get(*pos..*pos + cls_len).is_none() {
        return None;
    }
    *pos += cls_len;
    // health(4) + wet(4) + is_attachment(1) + has_qty(1) + qty(4) = 14 bytes
    payload.get(*pos..*pos + 14)?;
    *pos += 14;
    Some(())
}

#[inline]
fn ct01_prefix_end(payload: &[u8]) -> Option<usize> {
    if payload.len() < 15 || !payload.starts_with(b"CT01") {
        return None;
    }
    let count = usize::from(u16::from_le_bytes(payload[13..15].try_into().ok()?)).min(512);
    let mut pos = 15usize;
    for _ in 0..count {
        skip_child_item_fields(payload, &mut pos)?;
    }
    Some(pos)
}

fn skip_nc01_nested_children(
    payload: &[u8],
    pos: &mut usize,
    depth: usize,
    budget: &mut usize,
) -> Option<()> {
    if depth > 16 {
        return None;
    }
    let count = usize::from(u16::from_le_bytes(
        payload.get(*pos..*pos + 2)?.try_into().ok()?,
    ));
    *pos += 2;
    if count > *budget {
        return None;
    }
    *budget -= count;
    for _ in 0..count {
        skip_child_item_fields(payload, pos)?;
        // food_stage(1) + has_ammo(1) + ammo(2) + slot_id(4) = 8 bytes
        payload.get(*pos..*pos + 8)?;
        *pos += 8;
        skip_nc01_nested_children(payload, pos, depth + 1, budget)?;
    }
    Some(())
}

#[inline]
fn ct01_nc01_prefix_end(payload: &[u8]) -> Option<usize> {
    let ct_count = usize::from(u16::from_le_bytes(payload.get(13..15)?.try_into().ok()?)).min(512);
    let ct_end = ct01_prefix_end(payload)?;
    let rest = payload.get(ct_end..)?;
    if !rest.starts_with(b"NC01") {
        return Some(ct_end);
    }
    let mut pos = ct_end + 4;
    let nc_count = usize::from(u16::from_le_bytes(
        payload.get(pos..pos + 2)?.try_into().ok()?,
    ));
    pos += 2;
    if nc_count != ct_count {
        return None;
    }
    let mut budget = 512usize.saturating_sub(nc_count);
    for _ in 0..nc_count {
        // food_stage(1) + has_ammo(1) + ammo(2) + slot_id(4) = 8 bytes
        payload.get(pos..pos + 8)?;
        pos += 8;
        skip_nc01_nested_children(payload, &mut pos, 1, &mut budget)?;
    }
    Some(pos)
}

#[inline]
pub(super) fn append_ground_radio_tag(
    out: &mut Vec<u8>,
    switched_on: bool,
    radio_channel: u8,
    energy_remaining: f32,
) {
    out.extend_from_slice(GROUND_RADIO_TAG);
    out.push(u8::from(switched_on));
    out.push(radio_channel);
    out.extend_from_slice(&energy_remaining.max(0.0).to_le_bytes());
}

pub(super) fn decode_ground_radio_payload(payload: &[u8]) -> Option<(bool, u8, f32)> {
    let tail = if payload.starts_with(GROUND_RADIO_TAG) {
        payload
    } else if let Some(prefix_end) = ct01_nc01_prefix_end(payload) {
        payload.get(prefix_end..)?
    } else {
        return None;
    };
    let body = tail.strip_prefix(GROUND_RADIO_TAG)?;
    if body.len() < 6 {
        return None;
    }
    let switched_on = body[0] != 0;
    let radio_channel = body[1] % 8;
    let energy_remaining = f32::from_le_bytes(body[2..6].try_into().ok()?);
    if !energy_remaining.is_finite() {
        return None;
    }
    Some((switched_on, radio_channel, energy_remaining.max(0.0)))
}

impl Stage4Coordinator {
    pub(super) fn prune_dead_player_corpse(&mut self, net_id: NetId) {
        self.dead_player_corpses
            .retain(|(corpse_nid, _)| *corpse_nid != net_id);
    }

    pub(super) fn capture_skinning_corpse_drops(
        &self,
        action_id: i32,
        target_oid: Option<u64>,
    ) -> Vec<NetId> {
        if action_id != 78 {
            return Vec::new();
        }
        let Some(toid) = target_oid.filter(|&o| o != 0) else {
            return Vec::new();
        };
        let Some(obj) = self.world_runtime.registry().get_by_object_id(toid) else {
            return Vec::new();
        };
        if obj.kind != EntityKind::DayZPlayer {
            return Vec::new();
        }
        self.world_runtime
            .registry()
            .children_of(obj.net_id)
            .to_vec()
    }

    pub(super) fn register_skinned_corpse_drops(&mut self, dropped_children: &[NetId]) {
        for &child_nid in dropped_children {
            let Some(obj) = self.world_runtime.registry().get(child_nid) else {
                continue;
            };
            if !obj.is_active()
                || obj.is_destroyed
                || obj.kind != EntityKind::Item
                || obj.parent_net_id.is_some()
            {
                continue;
            }
            let hp01 = (self.item_health.get(&child_nid).copied().unwrap_or(100.0) / 100.0)
                .clamp(0.0, 1.0);
            self.gameplay_rpc.register_ground_item(GroundItemEntry {
                object_net_id: child_nid.raw(),
                classname: obj.shape.clone(),
                position: Vec3::new(obj.position[0], obj.position[1], obj.position[2]),
                health01: hp01,
            });
        }
    }

    pub(super) fn sync_all_sessions_radio_freq(&mut self) {
        let sids: Vec<SessionId> = self.sessions.keys().copied().collect();
        for sid in sids {
            self.sync_session_radio_freq(sid);
        }
    }

    pub(super) fn persist_ground_transmitter(
        &mut self,
        net_id: NetId,
        state: &ActiveEnergyItemState,
    ) {
        let Some(obj) = self.world_runtime.registry().get(net_id).cloned() else {
            return;
        };
        if obj.kind != EntityKind::Item || obj.parent_net_id.is_some() || !obj.is_active() {
            return;
        }
        let mut budget = 512usize;
        let children = self.collect_persisted_container_children(net_id, 0, &mut budget);
        let wetness01 = self.world_runtime.item_wetness(net_id);
        let quantity = self.world_runtime.item_quantity(net_id).map(|q| q.quantity);
        let health01 = (self.item_health.get(&net_id).copied().unwrap_or(100.0) / 100.0)
            .clamp(0.0, 1.0);
        let yaw = obj.orientation[6].atan2(obj.orientation[8]);
        let kind = if children.is_empty() {
            WorldObjectKind::DynamicLoot
        } else {
            WorldObjectKind::StashContainer
        };
        let mut payload = encode_world_container_tree_payload(wetness01, quantity, &children);
        append_ground_radio_tag(
            &mut payload,
            state.switched_on,
            state.radio_channel,
            state.energy_remaining,
        );
        let Some(store) = self.world_store.as_mut() else {
            return;
        };
        let persisted_id = *self.ce_persisted_ids.entry(net_id).or_insert(obj.object_id);
        self.world_store_dirty |= store
            .upsert(PersistedWorldObject {
                object_id: persisted_id,
                kind,
                classname: obj.shape,
                position: obj.position,
                yaw,
                health01,
                state_flags: 0,
                payload,
            })
            .is_ok();
    }

    pub(super) fn broadcast_transmitter_state_sync<
        I: DatagramIo,
        N: ControlNotifier,
        A: MissAdmissionPolicy,
        C: ProcessedServices,
    >(
        &self,
        server: &mut ServerInputRuntime<I, N, A, C>,
        net_id: NetId,
        item_oid: u64,
        state: &ActiveEnergyItemState,
        extra_session: Option<SessionId>,
    ) {
        if let Ok(tx_pkt) = ReplicationMessage::TransmitterState(TransmitterStateMsg {
            vehicle: UpdateVehicleMsg {
                object_id: item_oid,
                ..Default::default()
            },
            is_on: Some(state.switched_on),
            chan_ix: Some(u32::from(state.radio_channel)),
            broadcast_enabled: Some(state.switched_on),
            receive_enabled: Some(state.switched_on),
            ..Default::default()
        })
        .encode_framed()
        {
            self.broadcast_bubble_reliable_for_net_id(server, net_id, extra_session, &tx_pkt);
        }
    }

    pub(super) fn restore_ground_transmitter_state(
        &mut self,
        net_id: NetId,
        live_oid: u64,
        classname: &str,
        payload: &[u8],
        now_ms: u64,
    ) {
        if !is_ground_transmitter_shape(classname) {
            return;
        }
        let Some((switched_on, radio_channel, energy_remaining)) =
            decode_ground_radio_payload(payload)
        else {
            return;
        };
        let (default_energy, qty_max) = ActiveEnergyItemKind::Generic.defaults();
        self.active_energy_items.insert(
            net_id,
            ActiveEnergyItemState {
                object_id: live_oid,
                kind: ActiveEnergyItemKind::Generic,
                owner_session: None,
                switched_on,
                energy_remaining: energy_remaining.clamp(0.0, default_energy),
                energy_max: default_energy,
                qty_max,
                burn_elapsed_secs: 0.0,
                radio_channel,
                burning_state: 0,
                last_sync_ms: now_ms,
            },
        );
    }

    pub(super) fn execute_ground_transmitter_action<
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
        if !self.can_act(session, action_id) {
            return "ground_transmitter_cannot_act";
        }
        let Some(player_pos) = self.sessions.get(&session).map(|s| s.spawn_pos) else {
            return "ground_transmitter_no_session";
        };
        let Some(item_oid) = target_oid.filter(|&o| o != 0) else {
            return "ground_transmitter_missing";
        };
        let Some((net_id, shape, item_pos, on_ground, is_item, is_destroyed)) = self
            .world_runtime
            .registry()
            .get_by_object_id(item_oid)
            .map(|o| {
                (
                    o.net_id,
                    o.shape.clone(),
                    o.position,
                    o.parent_net_id.is_none() && o.is_active(),
                    o.kind == EntityKind::Item,
                    o.is_destroyed,
                )
            })
        else {
            return "ground_transmitter_unknown";
        };
        if !is_item || is_destroyed || !on_ground || !is_ground_transmitter_shape(&shape) {
            return "ground_transmitter_invalid_target";
        }
        let dx = player_pos[0] - item_pos[0];
        let dy = player_pos[1] - item_pos[1];
        let dz = player_pos[2] - item_pos[2];
        if (dx * dx + dy * dy + dz * dz) > GROUND_RADIO_MAX_DIST_SQ {
            return "ground_transmitter_out_of_range";
        }

        let (default_energy, qty_max) = ActiveEnergyItemKind::Generic.defaults();
        let entry = self
            .active_energy_items
            .entry(net_id)
            .or_insert_with(|| ActiveEnergyItemState {
                object_id: item_oid,
                kind: ActiveEnergyItemKind::Generic,
                owner_session: Some(session),
                switched_on: false,
                energy_remaining: default_energy,
                energy_max: default_energy,
                qty_max,
                burn_elapsed_secs: 0.0,
                radio_channel: 0,
                burning_state: 0,
                last_sync_ms: now_ms,
            });
        entry.owner_session = Some(session);

        let desc = match action_id {
            254 => {
                if entry.energy_remaining <= 0.0 {
                    return "ground_transmitter_empty";
                }
                entry.switched_on = true;
                "ground_transmitter_on"
            }
            255 => {
                entry.switched_on = false;
                "ground_transmitter_off"
            }
            256 => {
                if !entry.switched_on || entry.energy_remaining <= 0.0 {
                    return "ground_transmitter_unavailable";
                }
                entry.radio_channel = (entry.radio_channel + 1) % 8;
                "ground_transmitter_tuned"
            }
            _ => return "ground_transmitter_unknown_action",
        };
        entry.last_sync_ms = now_ms;
        let snapshot = entry.clone();

        self.broadcast_energy_item_sync(server, net_id, &snapshot, Some(session));
        self.broadcast_transmitter_state_sync(server, net_id, item_oid, &snapshot, Some(session));
        self.sync_all_sessions_radio_freq();
        self.persist_ground_transmitter(net_id, &snapshot);
        desc
    }

    pub(super) fn broadcast_vehicle_health_sync<
        I: DatagramIo,
        N: ControlNotifier,
        A: MissAdmissionPolicy,
        C: ProcessedServices,
    >(
        &mut self,
        server: &mut ServerInputRuntime<I, N, A, C>,
        vehicle_net_id: NetId,
        global_health_level: i32,
        is_destroyed: bool,
        extra_session: Option<SessionId>,
    ) {
        let Some(v) = self.vehicles.get(&vehicle_net_id) else {
            return;
        };
        let mut pkt_buf = core::mem::take(&mut self.vehicle_scratch.pkt_buf);
        Self::broadcast_bubble_reliable_lazy(
            &self.sessions,
            &self.world_runtime,
            server,
            vehicle_net_id,
            extra_session,
            &mut pkt_buf,
            |buf| {
                let msg = UpdateTransportMsg {
                    vehicle: UpdateVehicleMsg::health_update(
                        v.object_id,
                        is_destroyed,
                        global_health_level,
                        None,
                    ),
                    ..Default::default()
                };
                let wrapped = if v.kind == VehicleKind::Boat {
                    ReplicationMessage::UpdateTransport(msg)
                } else {
                    ReplicationMessage::UpdateCar(msg)
                };
                wrapped.encode_framed_into(buf).is_ok()
            },
        );
        self.vehicle_scratch.pkt_buf = pkt_buf;
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn execute_vehicle_repair<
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
        component_idx: Option<i32>,
        part_type: Option<&str>,
        ppos: [f32; 3],
        current_veh_oid: Option<u64>,
        now_ms: u64,
    ) -> &'static str {
        let mut target_part_oid = None;
        let resolved_vehicle = if let Some(found) =
            self.find_vehicle_near(target_oid.or(current_veh_oid), ppos, 4.5)
        {
            Some(found)
        } else if let Some(toid) = target_oid.filter(|&o| o != 0)
            && let Some(veh_net_id) = self.vehicle_root(toid)
            && let Some(veh_pos) = self.world_runtime.registry().get(veh_net_id).map(|o| o.position)
        {
            let dx = ppos[0] - veh_pos[0];
            let dy = ppos[1] - veh_pos[1];
            let dz = ppos[2] - veh_pos[2];
            if (dx * dx + dy * dy + dz * dz) <= 4.5 * 4.5 {
                target_part_oid = Some(toid);
                self.ensure_vehicle_state(veh_net_id)
                    .map(|veh_oid| (veh_net_id, veh_oid))
            } else {
                None
            }
        } else {
            None
        };
        let Some((veh_net_id, _)) = resolved_vehicle else {
            return "vehicle_repair_missing";
        };
        let Some((tool_oid, _)) = main_item_oid
            .filter(|&o| o != 0)
            .or_else(|| self.session_hands_item.get(&session).copied())
            .and_then(|oid| self.accessible(session, oid).map(|(_, name)| (oid, name)))
            .filter(|(_, name)| {
                matches!(
                    name.as_str(),
                    "blowtorch" | "tirerepairkit" | "epoxyputty" | "toolbox" | "wrench"
                )
            })
        else {
            return "vehicle_repair_tool_missing";
        };
        let health_opt = if let Some(v) = self.vehicles.get_mut(&veh_net_id) {
            Some(vehicle_world::repair_vehicle_and_sync_parts(
                &mut self.world_runtime,
                &mut self.item_health,
                v,
                action_id,
                target_part_oid,
                component_idx,
                part_type,
                0.35,
                now_ms,
            ))
        } else {
            None
        };
        if let Some(health) = health_opt {
            let (level, ruined) = dayz_enforce::combat::health_level_0_to_4(health, 1.0);
            let _ = self
                .world_runtime
                .set_entity_health(veh_net_id, level, ruined, now_ms);
            self.broadcast_vehicle_netsync(server, veh_net_id, 0, Some(session));
            self.broadcast_vehicle_health_sync(server, veh_net_id, level, ruined, Some(session));
        }
        self.apply_item_wear_or_consume(server, session, tool_oid, 0.0, false, 4.0, now_ms);
        self.persist_vehicle_state(veh_net_id);
        "vehicle_repaired"
    }

    pub(super) fn apply_vehicle_trauma_and_sync<
        I: DatagramIo,
        N: ControlNotifier,
        A: MissAdmissionPolicy,
        C: ProcessedServices,
    >(
        &mut self,
        server: &mut ServerInputRuntime<I, N, A, C>,
        session: SessionId,
        player_oid: u64,
        dmg: f32,
        shock: f32,
        now_ms: u64,
    ) {
        let (alive_after, is_unconscious_now, shock_after) = if let Some(sess) = self.sessions.get(&session)
            && let Some(sim) = self.enforce_mission.player_sim_mut(&sess.uid)
        {
            if !sess.god_mode {
                sim.vitals.health = (sim.vitals.health - dmg.max(0.0)).max(0.0);
                sim.vitals.shock = (sim.vitals.shock + shock.max(0.0)).min(100.0);
                let alive = sim.vitals.is_alive();
                sim.is_unconscious = alive
                    && (sim.vitals.shock >= UNCONSCIOUS_SHOCK_THRESHOLD
                        || sim.medical.unconscious(&sim.vitals, sim.is_unconscious));
            } else {
                sim.is_unconscious = false;
            }
            (sim.vitals.is_alive(), sim.is_unconscious, sim.vitals.shock)
        } else {
            return;
        };

        let mut emit_uncon_juncture = false;
        if let Some(sess_mut) = self.sessions.get_mut(&session) {
            if is_unconscious_now {
                sess_mut.action_state = PlayerActionState::Idle;
                sess_mut.climbing_ladder = false;
                sess_mut.ladder_anchor_pos = None;
            }
            if is_unconscious_now != sess_mut.last_synced_unconscious {
                sess_mut.last_synced_unconscious = is_unconscious_now;
                emit_uncon_juncture = true;
            }
        }
        if emit_uncon_juncture {
            if is_unconscious_now
                && let Ok(pkt) = ReplicationMessage::SyncJuncture(SyncJunctureMsg {
                    juncture_id: SJ_UNCONSCIOUSNESS,
                    params: SyncJunctureMsg::unconsciousness(true).params,
                })
                .encode_framed()
            {
                let _ = server.send_reliable_game_message(session, &pkt);
            } else if !is_unconscious_now
                && let Ok(pkt) =
                    ReplicationMessage::SyncJuncture(SyncJunctureMsg::unconsciousness(false))
                        .encode_framed()
            {
                let _ = server.send_reliable_game_message(session, &pkt);
            }
            if let Ok(sh_j) = SyncJunctureMsg::shock((100.0 - shock_after).clamp(0.0, 100.0))
                && let Ok(pkt) = ReplicationMessage::SyncJuncture(sh_j).encode_framed()
            {
                let _ = server.send_reliable_game_message(session, &pkt);
            }
        }
        self.sync_session_vitals(server, session);
        if emit_uncon_juncture
            && is_unconscious_now
            && let Some(&(veh_net_id, seat_idx)) = self.player_vehicle_seat.get(&player_oid)
            && seat_idx == 0
            && let Some(v) = self.vehicles.get_mut(&veh_net_id)
            && v.engine_on
        {
            v.stop_engine();
            self.broadcast_vehicle_netsync(server, veh_net_id, 0, Some(session));
            self.persist_vehicle_state(veh_net_id);
        }
        if !alive_after {
            let _ = SJ_SHOCK;
            self.finalize_player_death(server, session, player_oid, player_oid, false, now_ms);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dayz_server::{
        journal::Journal,
        transport::{DiagnosticServices, JOIN_COMPATIBILITY, LocalTransportAdmission, VonBridge},
    };
    use dayz_enforce::world_storage::AsyncWorldObjectStore;
    use dayz_session::handshake::{
        HandshakeOwner,
        input_driver_windows::{DatagramIo, DatagramPoll},
        manager_windows::{
            ControlValues, ManagerControl, ReplySink, WindowsInputManager,
        },
        post_ccca_wire::{
            ClientStateMessage, CreateIdentityMessage, LoginDataMessage, ZeroizingTicket,
        },
        server_input_windows::ServerInputRuntime,
    };
    use dayz_session::outer_association::OuterAssociations;
    use dayz_transport::{
        RawSendOutcome,
        control_event_windows::OwnedControlEvent,
        local_receive::local_fallback_payload,
        peer_keys_windows::{OwnedPeerKey, PeerKeyProvider},
        processed_hash::processed_output_hash,
        receive_crypto_windows::HashMode,
        rsa_public_windows::RsaBindingProvider,
        state_one_windows::WindowsStateOneBackend,
    };
    use dayz_world::replication_wire::{
        FireWeaponMsg, FirearmDamageMsg, ShotEventMsg, decode_message_packet,
    };
    use dayz_world::wire_codec::ParamsWriter;
    use std::cell::RefCell;
    use std::collections::VecDeque;
    use std::net::{Ipv4Addr, SocketAddr, UdpSocket};
    use std::rc::Rc;
    use std::time::Duration;

    type TxLog = Rc<RefCell<Vec<(SocketAddr, Vec<u8>)>>>;
    type MultiRuntime = ServerInputRuntime<
        CaptureIo,
        OwnedControlEvent,
        LocalTransportAdmission,
        DiagnosticServices,
    >;

    struct CaptureIo {
        rx: VecDeque<(SocketAddr, Vec<u8>)>,
        tx: TxLog,
    }
    impl ReplySink for CaptureIo {
        type Error = &'static str;
        fn submit(&mut self, peer: SocketAddr, bytes: &[u8]) -> Result<RawSendOutcome, Self::Error> {
            self.tx.borrow_mut().push((peer, bytes.to_vec()));
            Ok(RawSendOutcome::Positive { bytes: bytes.len() })
        }
    }
    impl DatagramIo for CaptureIo {
        type ReceiveError = &'static str;
        fn receive(&mut self, buf: &mut [u8; 2047]) -> Result<DatagramPoll, Self::ReceiveError> {
            if let Some((peer, pkt)) = self.rx.pop_front() {
                buf[..pkt.len()].copy_from_slice(&pkt);
                Ok(DatagramPoll::Received {
                    source: peer,
                    length: pkt.len(),
                })
            } else {
                Ok(DatagramPoll::WouldBlock)
            }
        }
    }

    struct PairedPeer {
        source: SocketAddr,
        client: HandshakeOwner<OwnedPeerKey>,
        session: dayz_session::SessionId,
        dpnid: i32,
        uid: String,
    }

    fn spawn_paired_peers(
        count: usize,
        base_port: u16,
        coord: &mut Stage4Coordinator,
        journal: &Journal,
    ) -> (SocketAddr, MultiRuntime, TxLog, Vec<PairedPeer>) {
        let cap = count.max(8) * 4;
        let client_rsa_provider = RsaBindingProvider::new(1).unwrap();
        let rsa_provider = RsaBindingProvider::new(1).unwrap();
        let (mut left, mut right) = (None, None);
        assert_eq!(rsa_provider.provision(&mut left, &mut right), 0);
        let rsa = right.unwrap();

        struct AutoSink {
            calls: Vec<(SocketAddr, Vec<u8>)>,
        }
        impl ReplySink for AutoSink {
            type Error = &'static str;
            fn submit(
                &mut self,
                peer: SocketAddr,
                bytes: &[u8],
            ) -> Result<RawSendOutcome, Self::Error> {
                self.calls.push((peer, bytes.to_vec()));
                Ok(RawSendOutcome::Positive { bytes: bytes.len() })
            }
        }

        let server_addr = SocketAddr::new(Ipv4Addr::LOCALHOST.into(), 29402);
        let mut server_peers = PeerKeyProvider::new(cap, HashMode::Ephemeral).unwrap();
        let mut manager = WindowsInputManager::new(
            HandshakeOwner::new(cap, cap).unwrap(),
            OuterAssociations::new(256, cap).unwrap(),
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
        manager.set_steam_auth_enabled(true);
        let mut policy = LocalTransportAdmission::with_policy(cap, true, Duration::from_secs(120));
        let mut services = DiagnosticServices::new(Rc::new(RefCell::new(Vec::new()))).unwrap();

        let mut connected = Vec::with_capacity(count);
        for idx in 0..count {
            let built = (0..32)
                .find_map(|attempt| {
                    let peer = SocketAddr::new(
                        Ipv4Addr::LOCALHOST.into(),
                        base_port + (idx as u16) * 32 + attempt,
                    );
                    let mut client_peers = PeerKeyProvider::new(1, HashMode::Ephemeral).unwrap();
                    let mut crypto =
                        WindowsHandshakeCrypto::new(&rsa, &rsa_provider, &mut server_peers);
                    let mut client = HandshakeOwner::new(1, 1).unwrap();
                    let mut wire = [0u8; 2048];
                    let mut size = wire.len() as u64;
                    let cid = client
                        .start_state_one(
                            dayz_session::handshake::NewStateOne {
                                source: server_addr,
                                pending: dayz_transport::handshake_record::PendingSelector(0),
                                metadata: dayz_transport::handshake_record::RecordMetadata {
                                    association: 1,
                                    route: [0; 8],
                                    auxiliary: [0; 8],
                                },
                            },
                            &mut WindowsStateOneBackend::new(
                                &client_rsa_provider,
                                &mut client_peers,
                            ),
                            &[],
                            &mut wire,
                            &mut size,
                            &mut None,
                        )
                        .unwrap()
                        .session
                        .unwrap();
                    let mut sink = AutoSink { calls: Vec::new() };
                    let mut out = [0u8; 2048];
                    let mut count_bytes = out.len() as u64;
                    let _ = manager
                        .process_with_policy(
                            peer,
                            &mut policy,
                            &mut crypto,
                            &wire[..size as usize],
                            &mut out,
                            &mut count_bytes,
                            dayz_session::handshake::manager_windows::ManagerConsumers {
                                reply: &mut sink,
                                processed: &mut services,
                            },
                        )
                        .unwrap();
                    let (_, reply0) = sink.calls.pop()?;
                    size = wire.len() as u64;
                    client
                        .process_state_one(
                            cid,
                            &mut WindowsStateOneBackend::new(
                                &client_rsa_provider,
                                &mut client_peers,
                            ),
                            &reply0,
                            &mut wire,
                            &mut size,
                            &mut None,
                        )
                        .unwrap();
                    if local_fallback_payload(&wire[..size as usize]).is_some() {
                        return None;
                    }
                    count_bytes = out.len() as u64;
                    let _ = manager
                        .process_with_policy(
                            peer,
                            &mut policy,
                            &mut crypto,
                            &wire[..size as usize],
                            &mut out,
                            &mut count_bytes,
                            dayz_session::handshake::manager_windows::ManagerConsumers {
                                reply: &mut sink,
                                processed: &mut services,
                            },
                        )
                        .unwrap();
                    let (_, reply1) = sink.calls.pop()?;
                    if local_fallback_payload(&reply1).is_some() {
                        return None;
                    }
                    client
                        .process_state_three(cid, &reply1, &mut [], &mut 0, &mut None)
                        .unwrap();

                    wire[..38].fill(0);
                    wire[..2].copy_from_slice(&36_u16.to_le_bytes());
                    wire[2] = 1;
                    wire[24..28].copy_from_slice(&0xbbba_1564_u32.to_le_bytes());
                    wire[28..32].copy_from_slice(b"DayZ");
                    let h0 = processed_output_hash(&wire[..36], 0);
                    wire[4..8].copy_from_slice(&h0.to_le_bytes());
                    wire[36..38].copy_from_slice(&[0x40, 36]);
                    let mut c0 = 38u64;
                    let wcap0 = wire.len() as u64;
                    client
                        .transform_local_output(cid, &mut wire, &mut c0, wcap0)
                        .unwrap();
                    if local_fallback_payload(&wire[..c0 as usize]).is_some() {
                        return None;
                    }
                    count_bytes = out.len() as u64;
                    let _ = manager
                        .process_with_policy(
                            peer,
                            &mut policy,
                            &mut crypto,
                            &wire[..c0 as usize],
                            &mut out,
                            &mut count_bytes,
                            dayz_session::handshake::manager_windows::ManagerConsumers {
                                reply: &mut sink,
                                processed: &mut services,
                            },
                        )
                        .unwrap();
                    let (_, chal_wire) = sink.calls.pop()?;
                    let mut dec = [0u8; 256];
                    let mut used = dec.len() as u64;
                    client
                        .receive_local(server_addr, &chal_wire, &mut dec, &mut used)
                        .unwrap();
                    let challenge = u32::from_le_bytes(dec[28..32].try_into().unwrap());

                    const CCCA_FRAME: usize = 24 + 0x105;
                    wire[..CCCA_FRAME].fill(0);
                    wire[..2].copy_from_slice(&(CCCA_FRAME as u16).to_le_bytes());
                    wire[2] = 1;
                    wire[24..28].copy_from_slice(&0xccca_5e62_u32.to_le_bytes());
                    wire[28..32].copy_from_slice(b"DayZ");
                    wire[24 + 0xe5..24 + 0xe9]
                        .copy_from_slice(&JOIN_COMPATIBILITY.minimum_word_e5.to_le_bytes());
                    wire[24 + 0xe9..24 + 0xed]
                        .copy_from_slice(&JOIN_COMPATIBILITY.maximum_word_e9.to_le_bytes());
                    wire[24 + 0xf5..24 + 0xf9]
                        .copy_from_slice(&JOIN_COMPATIBILITY.required_build.to_le_bytes());
                    wire[24 + 0xfb..24 + 0xff].copy_from_slice(&20_u32.to_le_bytes());
                    wire[24 + 0x101..CCCA_FRAME].copy_from_slice(&challenge.to_le_bytes());
                    let h1 = processed_output_hash(&wire[..CCCA_FRAME], 0);
                    wire[4..8].copy_from_slice(&h1.to_le_bytes());
                    wire[CCCA_FRAME..CCCA_FRAME + 2]
                        .copy_from_slice(&[0x40 | (CCCA_FRAME >> 8) as u8, CCCA_FRAME as u8]);
                    let mut c1 = (CCCA_FRAME + 2) as u64;
                    let wcap1 = wire.len() as u64;
                    client
                        .transform_local_output(cid, &mut wire, &mut c1, wcap1)
                        .unwrap();
                    if local_fallback_payload(&wire[..c1 as usize]).is_some() {
                        return None;
                    }
                    count_bytes = out.len() as u64;
                    let _ = manager
                        .process_with_policy(
                            peer,
                            &mut policy,
                            &mut crypto,
                            &wire[..c1 as usize],
                            &mut out,
                            &mut count_bytes,
                            dayz_session::handshake::manager_windows::ManagerConsumers {
                                reply: &mut sink,
                                processed: &mut services,
                            },
                        )
                        .unwrap();
                    let _ = sink.calls.pop()?;
                    Some((peer, client, cid))
                })
                .expect("test peer handshake");
            connected.push((idx, built.0, built.1, built.2));
        }

        let tx_log = Rc::new(RefCell::new(Vec::new()));
        let io = CaptureIo {
            rx: VecDeque::new(),
            tx: tx_log.clone(),
        };
        let mut input = ServerInputRuntime::new(io, manager, policy, services);
        let mut crypto = WindowsHandshakeCrypto::new(&rsa, &rsa_provider, &mut server_peers);

        let mut paired = Vec::with_capacity(count);
        for (idx, source, mut client, cid) in connected {
            let steam_id = 76561198000009000_u64 + idx as u64;
            let dpnid = 20 + idx as i32;
            let uid = format!("uid-m4-{idx}");
            let name = format!("SurvivorM4_{idx}");
            let aux_str = format!("{steam_id}\0");
            let aux = aux_str.as_bytes();
            let secret = b"M4_TEST_SECRET";
            let mut rec = Vec::new();
            rec.extend_from_slice(&(aux.len() as u32).to_le_bytes());
            rec.extend_from_slice(aux);
            rec.extend_from_slice(&(secret.len() as u32).to_le_bytes());
            rec.extend_from_slice(secret);
            let mut ticket_frag = Vec::new();
            ticket_frag.extend_from_slice(&0x0E55_B00B_u32.to_le_bytes());
            ticket_frag.extend_from_slice(&0u32.to_le_bytes());
            ticket_frag.extend_from_slice(&(rec.len() as u32).to_le_bytes());
            ticket_frag.extend_from_slice(&0xFFFF_FFFF_u32.to_le_bytes());
            ticket_frag.extend_from_slice(&rec);

            let mut sealed_ticket = vec![0u8; 24 + ticket_frag.len() + 2 + 40];
            let plen = 24 + ticket_frag.len();
            sealed_ticket[..2].copy_from_slice(&(plen as u16).to_le_bytes());
            sealed_ticket[2..4].copy_from_slice(&0x4001u16.to_le_bytes());
            sealed_ticket[8..12].copy_from_slice(&2u32.to_le_bytes());
            sealed_ticket[12..16].copy_from_slice(&1u32.to_le_bytes());
            sealed_ticket[24..plen].copy_from_slice(&ticket_frag);
            let h = processed_output_hash(&sealed_ticket[..plen], 0);
            sealed_ticket[4..8].copy_from_slice(&h.to_le_bytes());
            sealed_ticket[plen..plen + 2]
                .copy_from_slice(&[0x40 | (plen >> 8) as u8, plen as u8]);
            let mut sc = (plen + 2) as u64;
            let scap = sealed_ticket.len() as u64;
            client
                .transform_local_output(cid, &mut sealed_ticket, &mut sc, scap)
                .unwrap();
            sealed_ticket.truncate(sc as usize);

            assert!(input.process_auth_queue().unwrap().is_some());
            let active = input.active_auth_sessions();
            let mut session = None;
            for s in active {
                if !paired.iter().any(|p: &PairedPeer| p.session == s)
                    && input
                        .send_pending_player_login_for_session(s, 0x0140_0001_0000_0042, true)
                        .ok()
                        .flatten()
                        .is_some()
                {
                    session = Some(s);
                    break;
                }
            }
            let session = session.expect("session login slot");
            let _ = crypto;
            let (mut io_owned, mgr, pol, svc, _) = input.into_parts();
            io_owned.rx.push_back((source, sealed_ticket));
            input = ServerInputRuntime::new(io_owned, mgr, pol, svc);
            crypto = WindowsHandshakeCrypto::new(&rsa, &rsa_provider, &mut server_peers);
            let _ = input.poll(&mut crypto).unwrap();

            let ci = CreateIdentityMessage {
                dpnid,
                playerid: dpnid,
                steam_id,
                steam_session_ticket: ZeroizingTicket::new(secret.to_vec()),
                id: uid.clone(),
                plain_id: uid.clone(),
                name: name.clone(),
                plain_name: name.clone(),
                face: "SurvivorM_Mirek".into(),
                speaker: "Male01".into(),
                pitch: 1.0,
                fullname: name.clone(),
                files_count: 10,
                client_state: 3,
                version: 130,
                build: 164484,
            };
            coord.handle_game_message(&mut input, session, source, &ci.encode().unwrap(), journal);
            super::super::apply_steam_validation_and_advance(
                steam_id, 0, &mut input, coord, journal,
            );
            assert!(input.is_session_admitted(session));
            for s in [4, 5, 6, 9, 10] {
                coord.handle_game_message(
                    &mut input,
                    session,
                    source,
                    &ClientStateMessage { client_state: s }.encode(),
                    journal,
                );
            }
            coord.handle_game_message(
                &mut input,
                session,
                source,
                &LoginDataMessage { params: vec![1] }.encode().unwrap(),
                journal,
            );
            paired.push(PairedPeer {
                source,
                client,
                session,
                dpnid,
                uid,
            });
        }

        (server_addr, input, tx_log, paired)
    }

    fn drain_replication_messages(
        peer: &mut PairedPeer,
        server_addr: SocketAddr,
        tx_log: &TxLog,
    ) -> Vec<ReplicationMessage> {
        let mut msgs = Vec::new();
        let packets: Vec<(SocketAddr, Vec<u8>)> = tx_log.borrow_mut().drain(..).collect();
        for (dst, wire) in packets {
            if dst != peer.source {
                continue;
            }
            let mut dec = [0u8; 4096];
            let mut used = dec.len() as u64;
            if peer
                .client
                .receive_local(server_addr, &wire, &mut dec, &mut used)
                .is_err()
            {
                continue;
            }
            let frame = &dec[..used as usize];
            if frame.len() < 24 {
                continue;
            }
            let body = &frame[24..];
            if body.len() >= 10 && body.starts_with(&[0x00, 0x00, 0x00, 0x00]) {
                continue;
            }
            if let Ok(decoded) = decode_message_packet(body) {
                msgs.extend(decoded);
            } else if body.len() > 2
                && let Ok(m) = ReplicationMessage::decode_framed(body)
            {
                msgs.push(m);
            }
        }
        msgs
    }

    fn drain_raw_inner_payloads(
        peer: &mut PairedPeer,
        server_addr: SocketAddr,
        tx_log: &TxLog,
    ) -> Vec<Vec<u8>> {
        let mut out = Vec::new();
        let packets: Vec<(SocketAddr, Vec<u8>)> = tx_log.borrow_mut().drain(..).collect();
        for (dst, wire) in packets {
            if dst != peer.source {
                continue;
            }
            let mut dec = [0u8; 4096];
            let mut used = dec.len() as u64;
            if peer
                .client
                .receive_local(server_addr, &wire, &mut dec, &mut used)
                .is_err()
            {
                continue;
            }
            let frame = &dec[..used as usize];
            if frame.len() > 24 {
                out.push(frame[24..].to_vec());
            }
        }
        out
    }

    fn send_action_with_comp(
        coord: &mut Stage4Coordinator,
        input: &mut MultiRuntime,
        sess: SessionId,
        src: SocketAddr,
        action_id: i32,
        main_oid: Option<u64>,
        target_oid: Option<u64>,
        component_idx: i32,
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
            pw.write_int(component_idx);
            pw.write_vec3(pos).unwrap();
        }
        pw.write_int(1);
        coord.dispatch_client_udt_entry(input, sess, &pw.into_bytes(), src, journal);
    }

    #[test]
    fn vehicle_repair_broadcasts_netsync_and_targets_specific_wheel() {
        let mut coord = Stage4Coordinator::from_server_root(Path::new("."));
        let journal = Rc::new(RefCell::new(Vec::new()));
        let (server_addr, mut input, tx_log, mut peers) =
            spawn_paired_peers(2, 46000, &mut coord, &journal);
        let pos = [6500.0, 10.0, 2500.0];
        for p in &peers {
            coord.sync_mission_player_pose(&p.uid, pos, Some(0.0));
            let _ = coord
                .world_runtime
                .update_player_state(p.dpnid.max(1) as u32, pos, 0.0, 0, 0);
            if let Some(s) = coord.sessions.get_mut(&p.session) {
                s.spawn_pos = pos;
            }
        }
        coord.tick_world(&mut input, 50, &journal);

        let veh_nid = coord
            .world_runtime
            .spawn_world_object(
                NetworkObjectSpec {
                    kind: EntityKind::Vehicle,
                    shape: "OffroadHatchback".to_owned(),
                    position: pos,
                    ..Default::default()
                },
                0,
            )
            .unwrap();
        let veh_oid = coord.world_runtime.registry().get(veh_nid).unwrap().object_id;
        coord.ensure_vehicle_state(veh_nid);
        {
            let v = coord.vehicles.get_mut(&veh_nid).unwrap();
            v.engine_health01 = 0.20;
            v.chassis_health01 = 0.25;
            v.parts.wheel_healths = vec![0.30, 0.40, 0.50, 0.60];
        }
        let tool_nid = coord
            .world_runtime
            .spawn_world_object(
                NetworkObjectSpec {
                    kind: EntityKind::Item,
                    shape: "TireRepairKit".to_owned(),
                    position: pos,
                    parent_net_id: Some(coord.sessions[&peers[0].session].world_net_id.unwrap()),
                    ..Default::default()
                },
                0,
            )
            .unwrap();
        let tool_oid = coord.world_runtime.registry().get(tool_nid).unwrap().object_id;
        coord.session_hands_item.insert(peers[0].session, tool_oid);

        // Tick replication with advancing timestamps until peer 1's bubble observes the vehicle.
        let mut base_ms = coord.elapsed_ms();
        for _ in 0..16 {
            base_ms += 200;
            coord.tick_world_at(&mut input, 200, &journal, base_ms);
            if coord
                .world_runtime
                .client_bubble(peers[1].dpnid.max(1) as u32)
                .is_some_and(|b| b.known_objects().contains(&veh_nid))
            {
                break;
            }
        }
        assert!(
            coord
                .world_runtime
                .client_bubble(peers[1].dpnid.max(1) as u32)
                .is_some_and(|b| b.known_objects().contains(&veh_nid)),
            "peer 1 bubble must observe vehicle before repair"
        );
        let _ = drain_replication_messages(&mut peers[1], server_addr, &tx_log);

        // ActionRepairCarPart (218) targeting wheel index 1 (component_idx = 1).
        send_action_with_comp(
            &mut coord,
            &mut input,
            peers[0].session,
            peers[0].source,
            218,
            Some(tool_oid),
            Some(veh_oid),
            1,
            pos,
            &journal,
        );
        // Continuous action duration is 2500ms: advance simulated clock past completion.
        coord.tick_world_at(&mut input, 2_600, &journal, base_ms + 3_500);

        let v = &coord.vehicles[&veh_nid];
        assert!((v.parts.wheel_healths[0] - 0.30).abs() < 1e-4);
        assert!((v.parts.wheel_healths[1] - 0.75).abs() < 1e-4);
        assert!((v.parts.wheel_healths[2] - 0.50).abs() < 1e-4);

        let msgs = drain_replication_messages(&mut peers[1], server_addr, &tx_log);
        let got_car_update = msgs.iter().any(|m| {
            matches!(
                m,
                ReplicationMessage::UpdateCar(uc) if uc.vehicle.object_id == veh_oid
                    && uc.vehicle.global_health_level.is_some()
            )
        });
        let got_netsync = msgs.iter().any(|m| {
            matches!(
                m,
                ReplicationMessage::UpdateEntityAiIncremental(u) if u.object_id == veh_oid
            )
        });
        assert!(got_car_update, "peer should receive UpdateCar health update: {msgs:?}");
        assert!(got_netsync, "peer should receive vehicle NetSync update: {msgs:?}");
    }

    #[test]
    fn high_speed_vehicle_exit_and_crash_shock_sync_unconsciousness() {
        let mut coord = Stage4Coordinator::from_server_root(Path::new("."));
        let journal = Rc::new(RefCell::new(Vec::new()));
        let (server_addr, mut input, tx_log, mut peers) =
            spawn_paired_peers(2, 46300, &mut coord, &journal);
        let pos = [6500.0, 10.0, 2500.0];
        for p in &peers {
            coord.sync_mission_player_pose(&p.uid, pos, Some(0.0));
            let _ = coord
                .world_runtime
                .update_player_state(p.dpnid.max(1) as u32, pos, 0.0, 0, 0);
            if let Some(s) = coord.sessions.get_mut(&p.session) {
                s.spawn_pos = pos;
            }
        }
        coord.tick_world(&mut input, 50, &journal);

        // 1) High-speed VehicleGetOut exceeding UNCONSCIOUS_SHOCK_THRESHOLD (50.0).
        let veh_nid = coord
            .world_runtime
            .spawn_world_object(
                NetworkObjectSpec {
                    kind: EntityKind::Vehicle,
                    shape: "OffroadHatchback".to_owned(),
                    position: pos,
                    ..Default::default()
                },
                0,
            )
            .unwrap();
        coord.ensure_vehicle_state(veh_nid);
        let p0_oid = coord.sessions[&peers[0].session].world_object_id.unwrap();
        {
            let v = coord.vehicles.get_mut(&veh_nid).unwrap();
            assert_eq!(v.enter_seat(p0_oid, Some(0)), Some(0));
            v.speed_ms = 20.0; // > 5.0 -> dmg = 55.0, shock = 75.0 (>= 50.0)
        }
        coord.player_vehicle_seat.insert(p0_oid, (veh_nid, 0));
        if let Some(s) = coord.sessions.get_mut(&peers[0].session) {
            s.seated_vehicle_oid = Some(coord.vehicles[&veh_nid].object_id);
            s.seated_seat_index = Some(0);
        }
        tx_log.borrow_mut().clear();

        send_action_with_comp(
            &mut coord,
            &mut input,
            peers[0].session,
            peers[0].source,
            277, // ActionGetOutTransport
            Some(p0_oid),
            None,
            0,
            pos,
            &journal,
        );

        let sim0 = coord.enforce_mission.player_sim(&peers[0].uid).unwrap();
        assert!(sim0.vitals.shock >= UNCONSCIOUS_SHOCK_THRESHOLD);
        assert!(sim0.is_unconscious);
        let msgs0 = drain_replication_messages(&mut peers[0], server_addr, &tx_log);
        assert!(
            msgs0.iter().any(|m| matches!(
                m,
                ReplicationMessage::SyncJuncture(sj) if sj.juncture_id == SJ_UNCONSCIOUSNESS
                    && sj.params == SyncJunctureMsg::unconsciousness(true).params
            )),
            "expected immediate SJ_UNCONSCIOUSNESS(true) on high-speed exit: {msgs0:?}"
        );

        // 2) Crash trauma helper on peer 1 directly triggers unconsciousness + SyncJuncture.
        let p1_oid = coord.sessions[&peers[1].session].world_object_id.unwrap();
        tx_log.borrow_mut().clear();
        coord.apply_vehicle_trauma_and_sync(&mut input, peers[1].session, p1_oid, 15.0, 60.0, 500);
        let sim1 = coord.enforce_mission.player_sim(&peers[1].uid).unwrap();
        assert!(sim1.is_unconscious);
        let msgs1 = drain_replication_messages(&mut peers[1], server_addr, &tx_log);
        assert!(
            msgs1.iter().any(|m| matches!(
                m,
                ReplicationMessage::SyncJuncture(sj) if sj.juncture_id == SJ_UNCONSCIOUSNESS
                    && sj.params == SyncJunctureMsg::unconsciousness(true).params
            )),
            "expected immediate SJ_UNCONSCIOUSNESS(true) on crash shock: {msgs1:?}"
        );
    }

    #[test]
    fn ground_radio_and_pa_actions_254_255_256_toggle_tune_relay_and_persist() {
        let dir = std::env::temp_dir().join(format!(
            "dayz_m4_ground_radio_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let store_path = dir.join("world_objects.bin");

        let mut coord = Stage4Coordinator::from_server_root(Path::new("."));
        coord.world_store = Some(AsyncWorldObjectStore::open(&store_path).unwrap());
        let journal = Rc::new(RefCell::new(Vec::new()));
        let (server_addr, mut input, tx_log, mut peers) =
            spawn_paired_peers(2, 46600, &mut coord, &journal);
        let pos0 = [6500.0, 10.0, 2500.0];
        let pos1 = [6502.0, 10.0, 2500.0];
        coord.sync_mission_player_pose(&peers[0].uid, pos0, Some(0.0));
        coord.sync_mission_player_pose(&peers[1].uid, pos1, Some(0.0));
        coord.sessions.get_mut(&peers[0].session).unwrap().spawn_pos = pos0;
        coord.sessions.get_mut(&peers[1].session).unwrap().spawn_pos = pos1;

        let radio_nid = coord
            .world_runtime
            .spawn_world_object(
                NetworkObjectSpec {
                    kind: EntityKind::Item,
                    shape: "BaseRadio".to_owned(),
                    position: [6501.0, 10.0, 2500.0],
                    ..Default::default()
                },
                0,
            )
            .unwrap();
        let radio_oid = coord.world_runtime.registry().get(radio_nid).unwrap().object_id;
        coord.tick_world(&mut input, 100, &journal);
        let _ = drain_replication_messages(&mut peers[0], server_addr, &tx_log);

        // 254: ActionTurnOnTransmitterOnGround
        send_action_with_comp(
            &mut coord,
            &mut input,
            peers[0].session,
            peers[0].source,
            254,
            None,
            Some(radio_oid),
            0,
            pos0,
            &journal,
        );
        assert!(coord.active_energy_items[&radio_nid].switched_on);
        assert_eq!(coord.session_voice_device(peers[0].session), VoiceDevice::Radio(0));
        assert_eq!(coord.session_voice_device(peers[1].session), VoiceDevice::Radio(0));

        // 256: ActionTuneFrequencyOnGround
        send_action_with_comp(
            &mut coord,
            &mut input,
            peers[0].session,
            peers[0].source,
            256,
            None,
            Some(radio_oid),
            0,
            pos0,
            &journal,
        );
        assert_eq!(coord.active_energy_items[&radio_nid].radio_channel, 1);
        assert_eq!(coord.session_voice_device(peers[0].session), VoiceDevice::Radio(1));
        assert_eq!(coord.session_voice_device(peers[1].session), VoiceDevice::Radio(1));

        let msgs = drain_replication_messages(&mut peers[0], server_addr, &tx_log);
        assert!(
            msgs.iter().any(|m| matches!(
                m,
                ReplicationMessage::TransmitterState(ts)
                    if ts.vehicle.object_id == radio_oid && ts.is_on == Some(true) && ts.chan_ix == Some(1)
            )),
            "expected TransmitterState NetSync for ground BaseRadio: {msgs:?}"
        );

        // Verify world_store persisted state round-trips through restore_ground_transmitter_state.
        let persisted = coord
            .world_store
            .as_ref()
            .unwrap()
            .get(radio_oid)
            .expect("ground radio persisted")
            .clone();
        assert_eq!(decode_ground_radio_payload(&persisted.payload).map(|(on, ch, _)| (on, ch)), Some((true, 1)));
        let mut coord2 = Stage4Coordinator::from_server_root(Path::new("."));
        let restored_nid = coord2
            .world_runtime
            .spawn_world_object(
                NetworkObjectSpec {
                    kind: EntityKind::Item,
                    shape: "BaseRadio".to_owned(),
                    position: [6501.0, 10.0, 2500.0],
                    ..Default::default()
                },
                0,
            )
            .unwrap();
        let restored_oid = coord2.world_runtime.registry().get(restored_nid).unwrap().object_id;
        coord2.restore_ground_transmitter_state(
            restored_nid,
            restored_oid,
            "BaseRadio",
            &persisted.payload,
            1000,
        );
        assert!(coord2.active_energy_items[&restored_nid].switched_on);
        assert_eq!(coord2.active_energy_items[&restored_nid].radio_channel, 1);

        // 255: ActionTurnOffTransmitterOnGround
        send_action_with_comp(
            &mut coord,
            &mut input,
            peers[0].session,
            peers[0].source,
            255,
            None,
            Some(radio_oid),
            0,
            pos0,
            &journal,
        );
        assert!(!coord.active_energy_items[&radio_nid].switched_on);
        assert_eq!(coord.session_voice_device(peers[0].session), VoiceDevice::None);

        // Verify PASBroadcaster on ground also powers on, tunes, and enables VoiceDevice::Radio.
        let pa_nid = coord
            .world_runtime
            .spawn_world_object(
                NetworkObjectSpec {
                    kind: EntityKind::Item,
                    shape: "PASBroadcaster".to_owned(),
                    position: [6501.0, 10.0, 2501.0],
                    ..Default::default()
                },
                0,
            )
            .unwrap();
        let pa_oid = coord.world_runtime.registry().get(pa_nid).unwrap().object_id;
        send_action_with_comp(
            &mut coord,
            &mut input,
            peers[0].session,
            peers[0].source,
            254,
            None,
            Some(pa_oid),
            0,
            pos0,
            &journal,
        );
        send_action_with_comp(
            &mut coord,
            &mut input,
            peers[0].session,
            peers[0].source,
            256,
            None,
            Some(pa_oid),
            0,
            pos0,
            &journal,
        );
        assert!(coord.active_energy_items[&pa_nid].switched_on);
        assert_eq!(coord.active_energy_items[&pa_nid].radio_channel, 1);
        assert_eq!(coord.session_voice_device(peers[0].session), VoiceDevice::Radio(1));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn von_inbound_udp_skips_duplicate_game_channel_when_sendto_succeeds_and_falls_back_when_missing() {
        let mut coord = Stage4Coordinator::from_server_root(Path::new("."));
        let journal = Rc::new(RefCell::new(Vec::new()));
        let (server_addr, mut input, tx_log, mut peers) =
            spawn_paired_peers(2, 46900, &mut coord, &journal);
        let pos = [6500.0, 10.0, 2500.0];
        for p in &peers {
            coord.sync_mission_player_pose(&p.uid, pos, Some(0.0));
            coord
                .von_relay
                .update_peer_position(p.dpnid.max(1) as u32, pos);
        }
        coord.tick_world(&mut input, 50, &journal);
        tx_log.borrow_mut().clear();

        let p0_dpnid = peers[0].dpnid.max(1) as u32;
        let p1_dpnid = peers[1].dpnid.max(1) as u32;
        let opus = [0xAAu8; 24];
        let inner_len = (24 + opus.len()) as u16;
        let mut von_inner = Vec::new();
        von_inner.extend_from_slice(&VON_MESSAGE_MAGIC.to_le_bytes());
        von_inner.extend_from_slice(&p0_dpnid.to_le_bytes());
        von_inner.push(VonOpcode::VoiceData as u8);
        von_inner.extend_from_slice(&inner_len.to_le_bytes());
        von_inner.extend_from_slice(&[0u8; 20]);
        von_inner.extend_from_slice(&5.0_f32.to_le_bytes());
        von_inner.extend_from_slice(&opus);

        // 1) tx_socket present AND dpnid_to_addr bound to real UDP receiver -> raw UDP only, zero game-channel send!
        let tx_sock = UdpSocket::bind("127.0.0.1:0").unwrap();
        let rx_sock = UdpSocket::bind("127.0.0.1:0").unwrap();
        rx_sock.set_read_timeout(Some(Duration::from_secs(1))).unwrap();
        let rx_addr = rx_sock.local_addr().unwrap();
        coord.dpnid_to_addr.insert(p1_dpnid, rx_addr);

        let bridge = Rc::new(RefCell::new(VonBridge {
            tx_socket: Some(tx_sock),
            ..VonBridge::default()
        }));
        coord.handle_inbound_von_payload(
            &mut input,
            Some(peers[0].session),
            peers[0].source,
            &von_inner,
            Some(&bridge),
            &journal,
        );
        let mut udp_buf = [0u8; 512];
        let (n, _) = rx_sock.recv_from(&mut udp_buf).expect("raw UDP VoN received");
        assert!(n > 24);
        assert!(
            drain_raw_inner_payloads(&mut peers[1], server_addr, &tx_log).is_empty(),
            "game-channel VoN send must be skipped when UDP send_to succeeds"
        );

        // 2) dpnid_to_addr missing -> falls back to send_unreliable_game_message.
        coord.dpnid_to_addr.remove(&p1_dpnid);
        coord.handle_inbound_von_payload(
            &mut input,
            Some(peers[0].session),
            peers[0].source,
            &von_inner,
            Some(&bridge),
            &journal,
        );
        let fallback_payloads = drain_raw_inner_payloads(&mut peers[1], server_addr, &tx_log);
        assert_eq!(fallback_payloads.len(), 1);
        let pkt = VonWirePacket::decode(&fallback_payloads[0]).unwrap();
        assert_eq!(pkt.dpnid, p0_dpnid);
        assert_eq!(pkt.opcode, VonOpcode::VoiceData);

        // 3) tx_socket == None preserves guard.tx loopback queue path without game-channel duplicate.
        coord.dpnid_to_addr.insert(p1_dpnid, rx_addr);
        let queue_bridge = Rc::new(RefCell::new(VonBridge::default()));
        coord.handle_inbound_von_payload(
            &mut input,
            Some(peers[0].session),
            peers[0].source,
            &von_inner,
            Some(&queue_bridge),
            &journal,
        );
        assert_eq!(queue_bridge.borrow().tx.len(), 1);
        assert!(drain_raw_inner_payloads(&mut peers[1], server_addr, &tx_log).is_empty());
    }

    #[test]
    fn pvp_shot_event_batch_computes_directional_relative_hit_dir_deg() {
        let mut coord = Stage4Coordinator::from_server_root(Path::new("."));
        let journal = Rc::new(RefCell::new(Vec::new()));
        let (server_addr, mut input, tx_log, mut peers) =
            spawn_paired_peers(2, 47200, &mut coord, &journal);

        let shooter_pos = [6500.0, 10.0, 2500.0];
        let target_pos = [6520.0, 10.0, 2500.0]; // shooter is at -X from target; target faces +Z (yaw = 0) -> hit from left (-90 deg)
        coord.sync_mission_player_pose(&peers[0].uid, shooter_pos, Some(0.0));
        coord.sync_mission_player_pose(&peers[1].uid, target_pos, Some(0.0));
        let _ = coord.world_runtime.update_player_state(
            peers[0].dpnid.max(1) as u32,
            shooter_pos,
            0.0,
            0,
            0,
        );
        let _ = coord.world_runtime.update_player_state(
            peers[1].dpnid.max(1) as u32,
            target_pos,
            0.0,
            0,
            0,
        );
        coord.sessions.get_mut(&peers[0].session).unwrap().spawn_pos = shooter_pos;
        coord.sessions.get_mut(&peers[1].session).unwrap().spawn_pos = target_pos;
        coord.sessions.get_mut(&peers[1].session).unwrap().spawn_yaw = 0.0;

        let p0_nid = coord.sessions[&peers[0].session].world_net_id.unwrap();
        let p1_oid = coord.sessions[&peers[1].session].world_object_id.unwrap();
        let gun_nid = coord
            .world_runtime
            .spawn_world_object(
                NetworkObjectSpec {
                    kind: EntityKind::Item,
                    shape: "AKM".to_owned(),
                    position: shooter_pos,
                    parent_net_id: Some(p0_nid),
                    ..Default::default()
                },
                0,
            )
            .unwrap();
        let gun_oid = coord.world_runtime.registry().get(gun_nid).unwrap().object_id;
        coord.session_hands_item.insert(peers[0].session, gun_oid);
        {
            let ws = coord.ensure_weapon_state_mut(gun_nid, "AKM");
            ws.chambered = true;
            ws.chamber_ammo = Some("Ammo_762x39".to_owned());
        }

        coord.tick_world(&mut input, 50, &journal);
        let fw = ReplicationMessage::FireWeapon(FireWeaponMsg {
            weapon_oid: gun_oid,
            weapon_type: "AKM".to_owned(),
            pos: shooter_pos,
            ..Default::default()
        })
        .encode_framed()
        .unwrap();
        coord.handle_raw_game_message(
            &mut input,
            peers[0].session,
            peers[0].source,
            dayz_world::replication_wire::MSG_FIRE_WEAPON,
            &fw,
            &journal,
        );
        tx_log.borrow_mut().clear();

        let batch = ShotEventBatchMsg {
            response: false,
            events: vec![Some(ShotEventMsg {
                source_oid: gun_oid,
                hits: vec![Some(FirearmDamageMsg {
                    target_oid: p1_oid,
                    in_pos: target_pos,
                    in_speed: [800.0, 0.0, 0.0],
                    components: vec![0],
                    ..Default::default()
                })],
                ..Default::default()
            })],
        };
        coord.handle_shot_event_batch_msg(
            &mut input,
            peers[0].session,
            peers[0].source,
            &batch,
            &journal,
        );

        let msgs = drain_replication_messages(&mut peers[1], server_addr, &tx_log);
        let hit_dir = msgs
            .iter()
            .find_map(|m| match m {
                ReplicationMessage::SyncJuncture(sj) if sj.juncture_id == 0 => {
                    let mut rd = dayz_world::wire_codec::ParamsReader::new(&sj.params);
                    let _hit_type = rd.read_int().ok()?;
                    rd.read_float().ok()
                }
                _ => None,
            })
            .expect("victim must receive SyncJuncture damage_hit");
        assert!((hit_dir - (-90.0)).abs() < 1.0, "expected -90 deg hit_dir, got {hit_dir}");

        // Direct unit check on all four cardinal directions.
        assert!((relative_hit_dir_deg([0.0, 0.0, 10.0], [0.0; 3], 0.0) - 0.0).abs() < 1e-3);
        assert!((relative_hit_dir_deg([10.0, 0.0, 0.0], [0.0; 3], 0.0) - 90.0).abs() < 1e-3);
        assert!((relative_hit_dir_deg([-10.0, 0.0, 0.0], [0.0; 3], 0.0) - (-90.0)).abs() < 1e-3);
        assert!((relative_hit_dir_deg([0.0, 0.0, -10.0], [0.0; 3], 0.0).abs() - 180.0).abs() < 1e-3);
    }

    #[test]
    fn skinning_dead_player_corpse_prunes_dead_player_corpses_and_registers_drops() {
        let mut coord = Stage4Coordinator::from_server_root(Path::new("."));
        let journal = Rc::new(RefCell::new(Vec::new()));
        let (_, mut input, _, peers) = spawn_paired_peers(2, 47500, &mut coord, &journal);
        let pos = [6500.0, 10.0, 2500.0];
        coord.sync_mission_player_pose(&peers[0].uid, pos, Some(0.0));
        let _ = coord
            .world_runtime
            .update_player_state(peers[0].dpnid.max(1) as u32, pos, 0.0, 0, 0);
        coord.sessions.get_mut(&peers[0].session).unwrap().spawn_pos = pos;

        // Kill & disconnect peer 1 so they detach as a corpse in `dead_player_corpses`.
        let p1_dpnid = peers[1].dpnid.max(1) as u32;
        coord.sync_mission_player_pose(&peers[1].uid, pos, Some(0.0));
        let _ = coord.world_runtime.update_player_state(p1_dpnid, pos, 0.0, 0, 0);
        coord.sessions.get_mut(&peers[1].session).unwrap().spawn_pos = pos;
        if let Some(sim) = coord.enforce_mission.player_sim_mut(&peers[1].uid) {
            sim.vitals.health = 0.0;
        }
        let p1_nid = coord.sessions[&peers[1].session].world_net_id.unwrap();
        let p1_oid = coord.sessions[&peers[1].session].world_object_id.unwrap();
        let gear_nid = coord
            .world_runtime
            .spawn_world_object(
                NetworkObjectSpec {
                    kind: EntityKind::Item,
                    shape: "TacticalBaconCan".to_owned(),
                    position: pos,
                    parent_net_id: Some(p1_nid),
                    ..Default::default()
                },
                0,
            )
            .unwrap();
        coord.finalize_player_death(&mut input, peers[1].session, p1_oid, p1_oid, false, 0);
        coord.on_session_disconnected(peers[1].session);
        let _ = p1_dpnid;
        assert_eq!(coord.dead_player_corpses.len(), 1);
        assert_eq!(coord.dead_player_corpses[0].0, p1_nid);

        // Give peer 0 a CombatKnife in hands and run ActionSkinning (78) on the corpse.
        let p0_nid = coord.sessions[&peers[0].session].world_net_id.unwrap();
        let knife_nid = coord
            .world_runtime
            .spawn_world_object(
                NetworkObjectSpec {
                    kind: EntityKind::Item,
                    shape: "CombatKnife".to_owned(),
                    position: pos,
                    parent_net_id: Some(p0_nid),
                    ..Default::default()
                },
                0,
            )
            .unwrap();
        let knife_oid = coord.world_runtime.registry().get(knife_nid).unwrap().object_id;
        coord.session_hands_item.insert(peers[0].session, knife_oid);

        send_action_with_comp(
            &mut coord,
            &mut input,
            peers[0].session,
            peers[0].source,
            78,
            Some(knife_oid),
            Some(p1_oid),
            0,
            pos,
            &journal,
        );
        let base_ms = coord.elapsed_ms();
        coord.tick_world_at(&mut input, 2_600, &journal, base_ms + 3_000);

        assert!(
            coord.dead_player_corpses.is_empty(),
            "dead_player_corpses must be pruned after skinning"
        );
        assert!(
            coord.gameplay_rpc.ground_item(gear_nid.raw()).is_some(),
            "dropped gear from skinned player corpse must be registered in gameplay_rpc"
        );
        let meat_registered = coord
            .world_runtime
            .registry()
            .iter_active()
            .any(|o| {
                o.shape == "HumanSteakMeat"
                    && coord.gameplay_rpc.ground_item(o.net_id.raw()).is_some()
                    && coord.field.food_stages.get(&o.object_id) == Some(&FoodStageType::Raw)
            });
        assert!(meat_registered, "HumanSteakMeat must be registered on ground as Raw");
    }

    #[test]
    fn ground_radio_with_battery_drop_and_drain_preserves_ct01_nc01_rd01_and_syncs_von() {
        let dir = std::env::temp_dir().join(format!(
            "dayz_m4_rd01_nc01_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let store_path = dir.join("world_objects.bin");

        let pos = [6500.0, 10.0, 2500.0];
        let (server_addr, mut input, tx_log, mut peers, mut coord) = {
            let mut coord = Stage4Coordinator::from_server_root(Path::new("."));
            coord.world_store = Some(AsyncWorldObjectStore::open(&store_path).unwrap());
            let journal = Rc::new(RefCell::new(Vec::new()));
            let (server_addr, input, tx_log, peers) =
                spawn_paired_peers(2, 47800, &mut coord, &journal);
            (server_addr, input, tx_log, peers, coord)
        };
        let journal = Rc::new(RefCell::new(Vec::new()));
        for p in &peers {
            coord.sync_mission_player_pose(&p.uid, pos, Some(0.0));
            let _ = coord
                .world_runtime
                .update_player_state(p.dpnid.max(1) as u32, pos, 0.0, 0, 0);
            coord.sessions.get_mut(&p.session).unwrap().spawn_pos = pos;
            coord
                .von_relay
                .update_peer_position(p.dpnid.max(1) as u32, pos);
        }

        let p0_nid = coord.sessions[&peers[0].session].world_net_id.unwrap();
        let p0_oid = coord.sessions[&peers[0].session].world_object_id.unwrap();
        let radio_nid = coord
            .world_runtime
            .spawn_world_object(
                NetworkObjectSpec {
                    kind: EntityKind::Item,
                    shape: "BaseRadio".to_owned(),
                    position: pos,
                    parent_net_id: Some(p0_nid),
                    ..Default::default()
                },
                0,
            )
            .unwrap();
        let radio_oid = coord.world_runtime.registry().get(radio_nid).unwrap().object_id;
        coord
            .world_runtime
            .move_inventory_item(
                radio_nid,
                CreateLocation::Hands {
                    parent_net_id: p0_oid,
                },
                0,
            )
            .unwrap();
        coord.session_hands_item.insert(peers[0].session, radio_oid);

        let bat_nid = coord
            .world_runtime
            .spawn_world_object(
                NetworkObjectSpec {
                    kind: EntityKind::Item,
                    shape: "Battery9V".to_owned(),
                    position: pos,
                    parent_net_id: Some(radio_nid),
                    ..Default::default()
                },
                0,
            )
            .unwrap();
        coord
            .world_runtime
            .move_inventory_item(
                bat_nid,
                CreateLocation::Attachment {
                    parent_net_id: radio_oid,
                    slot_id: 7,
                },
                0,
            )
            .unwrap();
        coord.item_health.insert(bat_nid, 80.0);

        // Turn on and tune while in hands (channel 0 -> 1).
        send_action_with_comp(
            &mut coord,
            &mut input,
            peers[0].session,
            peers[0].source,
            17,
            Some(radio_oid),
            None,
            0,
            pos,
            &journal,
        );
        coord.active_energy_items.get_mut(&radio_nid).unwrap().radio_channel = 3;
        coord.sync_session_radio_freq(peers[0].session);

        // Drop tuned BaseRadio (with attached Battery9V) onto ground via INPUT_UDT_INVENTORY SYNC_MOVE -> Ground.
        let mut pw = ParamsWriter::new();
        pw.write_int(8); // INPUT_UDT_INVENTORY
        pw.write_int(1); // SYNC_MOVE
        pw.write_int(4); // Hands
        pw.write_network_id(p0_oid);
        pw.write_network_id(radio_oid);
        pw.write_int(1); // Ground
        pw.write_network_id(radio_oid);
        pw.write_script_vec3(pos).unwrap();
        pw.write_script_float4([0.0, 0.0, 0.0, 1.0]).unwrap();
        coord.dispatch_client_udt_entry(
            &mut input,
            peers[0].session,
            &pw.into_bytes(),
            peers[0].source,
            &journal,
        );

        // Both nearby players now receive VoiceDevice::Radio(3), and store contains StashContainer with CT01+NC01+RD01.
        assert_eq!(coord.session_voice_device(peers[0].session), VoiceDevice::Radio(3));
        assert_eq!(coord.session_voice_device(peers[1].session), VoiceDevice::Radio(3));
        let persisted_id = coord.ce_persisted_ids[&radio_nid];
        let rec = coord
            .world_store
            .as_ref()
            .unwrap()
            .get(persisted_id)
            .expect("dropped ground radio persisted")
            .clone();
        assert_eq!(rec.kind, WorldObjectKind::StashContainer);
        assert_eq!(
            decode_ground_radio_payload(&rec.payload).map(|(on, ch, _)| (on, ch)),
            Some((true, 3))
        );
        let (_, _, tree) = decode_world_container_tree_payload(&rec.payload).expect("CT01+NC01");
        assert_eq!(tree.len(), 1);
        assert_eq!(tree[0].item.classname, "Battery9V");
        assert_eq!(tree[0].slot_id, 7);

        // Also verify persist_root_container_if_needed preserves RD01 on the StashContainer payload.
        coord.persist_root_container_if_needed(bat_nid);
        let rec_after_child_save = coord
            .world_store
            .as_ref()
            .unwrap()
            .get(persisted_id)
            .unwrap()
            .clone();
        assert_eq!(
            decode_ground_radio_payload(&rec_after_child_save.payload).map(|(on, ch, _)| (on, ch)),
            Some((true, 3))
        );

        // Restore into a fresh Stage4Coordinator via StashContainer path: battery & RD01 both survive.
        coord.world_store.as_mut().unwrap().flush_blocking().unwrap();
        drop(coord.world_store.take());
        let mut coord2 = Stage4Coordinator::from_server_root(Path::new("."));
        coord2.world_store = Some(AsyncWorldObjectStore::open(&store_path).unwrap());
        let restored_nid = coord2
            .world_runtime
            .spawn_world_object(
                NetworkObjectSpec {
                    kind: EntityKind::Item,
                    shape: "BaseRadio".to_owned(),
                    position: pos,
                    ..Default::default()
                },
                0,
            )
            .unwrap();
        let restored_oid = coord2.world_runtime.registry().get(restored_nid).unwrap().object_id;
        let (_, _, restored_tree) =
            decode_world_container_tree_payload(&rec_after_child_save.payload).unwrap();
        coord2.restore_persisted_container_children(
            restored_nid,
            restored_oid,
            pos,
            &restored_tree,
            false,
        );
        coord2.restore_ground_transmitter_state(
            restored_nid,
            restored_oid,
            "BaseRadio",
            &rec_after_child_save.payload,
            1000,
        );
        assert!(coord2.active_energy_items[&restored_nid].switched_on);
        assert_eq!(coord2.active_energy_items[&restored_nid].radio_channel, 3);
        assert_eq!(coord2.world_runtime.registry().children_of(restored_nid).len(), 1);
        drop(coord2);

        // Drain battery to 0 in tick_survival -> turns off, persists switched_on=false to RD01, clears von_relay.
        coord.world_store = Some(AsyncWorldObjectStore::open(&store_path).unwrap());
        coord.active_energy_items.get_mut(&radio_nid).unwrap().energy_remaining = 0.5;
        let t = coord.elapsed_ms();
        coord.tick_world_at(&mut input, 1_000, &journal, t + 1_000);
        assert!(!coord.active_energy_items[&radio_nid].switched_on);
        assert_eq!(coord.session_voice_device(peers[0].session), VoiceDevice::None);
        assert_eq!(coord.session_voice_device(peers[1].session), VoiceDevice::None);
        let rec_drained = coord
            .world_store
            .as_ref()
            .unwrap()
            .get(persisted_id)
            .unwrap()
            .clone();
        assert_eq!(
            decode_ground_radio_payload(&rec_drained.payload).map(|(on, _, e)| (on, e)),
            Some((false, 0.0))
        );
        let _ = drain_replication_messages(&mut peers[0], server_addr, &tx_log);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn driver_crash_unconsciousness_stops_engine_and_vehicle_repair_uses_hands_fallback() {
        let mut coord = Stage4Coordinator::from_server_root(Path::new("."));
        let journal = Rc::new(RefCell::new(Vec::new()));
        let (server_addr, mut input, tx_log, mut peers) =
            spawn_paired_peers(2, 48100, &mut coord, &journal);
        let pos = [6500.0, 10.0, 2500.0];
        for p in &peers {
            coord.sync_mission_player_pose(&p.uid, pos, Some(0.0));
            let _ = coord
                .world_runtime
                .update_player_state(p.dpnid.max(1) as u32, pos, 0.0, 0, 0);
            coord.sessions.get_mut(&p.session).unwrap().spawn_pos = pos;
        }

        let veh_nid = coord
            .world_runtime
            .spawn_world_object(
                NetworkObjectSpec {
                    kind: EntityKind::Vehicle,
                    shape: "OffroadHatchback".to_owned(),
                    position: pos,
                    ..Default::default()
                },
                0,
            )
            .unwrap();
        let veh_oid = coord.world_runtime.registry().get(veh_nid).unwrap().object_id;
        coord.ensure_vehicle_state(veh_nid);
        let p0_oid = coord.sessions[&peers[0].session].world_object_id.unwrap();
        {
            let v = coord.vehicles.get_mut(&veh_nid).unwrap();
            assert_eq!(v.enter_seat(p0_oid, Some(0)), Some(0));
            v.try_start_engine().unwrap();
            assert!(v.engine_on);
            v.parts.wheel_healths[0] = 0.25;
        }
        coord.player_vehicle_seat.insert(p0_oid, (veh_nid, 0));
        if let Some(s) = coord.sessions.get_mut(&peers[0].session) {
            s.seated_vehicle_oid = Some(veh_oid);
            s.seated_seat_index = Some(0);
        }

        let mut base_ms = coord.elapsed_ms();
        for _ in 0..16 {
            base_ms += 200;
            coord.tick_world_at(&mut input, 200, &journal, base_ms);
            if coord
                .world_runtime
                .client_bubble(peers[1].dpnid.max(1) as u32)
                .is_some_and(|b| b.known_objects().contains(&veh_nid))
            {
                break;
            }
        }
        let _ = drain_replication_messages(&mut peers[1], server_addr, &tx_log);

        // 1) Driver crash shock crossing UNCONSCIOUS_SHOCK_THRESHOLD must stop engine and broadcast NetSync.
        coord.apply_vehicle_trauma_and_sync(&mut input, peers[0].session, p0_oid, 10.0, 60.0, base_ms);
        assert!(coord.enforce_mission.player_sim(&peers[0].uid).unwrap().is_unconscious);
        assert!(!coord.vehicles[&veh_nid].engine_on, "engine must stop when driver is knocked unconscious");
        let msgs = drain_replication_messages(&mut peers[1], server_addr, &tx_log);
        assert!(
            msgs.iter().any(|m| matches!(
                m,
                ReplicationMessage::UpdateEntityAiIncremental(u) if u.object_id == veh_oid
            )),
            "peer must receive vehicle NetSync when engine stops on driver unconsciousness: {msgs:?}"
        );

        // 2) VehicleRepair (218) with main_item_oid = None falls back to session_hands_item.
        let p1_nid = coord.sessions[&peers[1].session].world_net_id.unwrap();
        let tool_nid = coord
            .world_runtime
            .spawn_world_object(
                NetworkObjectSpec {
                    kind: EntityKind::Item,
                    shape: "TireRepairKit".to_owned(),
                    position: pos,
                    parent_net_id: Some(p1_nid),
                    ..Default::default()
                },
                0,
            )
            .unwrap();
        let tool_oid = coord.world_runtime.registry().get(tool_nid).unwrap().object_id;
        coord.session_hands_item.insert(peers[1].session, tool_oid);

        send_action_with_comp(
            &mut coord,
            &mut input,
            peers[1].session,
            peers[1].source,
            218,
            None, // omitted main_item_oid -> must fall back to session_hands_item
            Some(veh_oid),
            0,
            pos,
            &journal,
        );
        coord.tick_world_at(&mut input, 2_600, &journal, base_ms + 3_500);
        assert!(
            (coord.vehicles[&veh_nid].parts.wheel_healths[0] - 0.60).abs() < 1e-4,
            "VehicleRepair with main_item_oid=None should repair wheel 0 using hands item"
        );
    }
}
