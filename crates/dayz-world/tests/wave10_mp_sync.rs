use dayz_world::entity::{EntityError, EntityKind, NetworkObjectSpec};
use dayz_world::replication_wire::{
    BuildingDoorState, CreateBuildingMsg, CreateEntityAiMsg, CreateVehicleMsg, CreateWeaponMsg,
    DOOR_STATE_CLOSED, DOOR_STATE_OPEN, DEFAULT_DAYZ_PLAYER_INITIAL_STATE_BYTES,
    INPUT_UDT_INVENTORY, INPUT_UDT_STANDARD_ACTION_START,
    MSG_BLOCK_PLAYERS_REQUEST, MSG_CREATE_BUILDING, MSG_CREATE_ENTITY_AI, MSG_CREATE_WEAPON,
    MSG_MUTE_PLAYERS_PLATFORM_REQUEST, MSG_PAS_BROADCASTER_STATE, MSG_PAS_RECEIVER_STATE,
    MSG_RESET_BLOCK_LIST_REQUEST, MSG_RESET_MUTE_LIST_PLATFORM_REQUEST, MSG_TRANSMITTER_STATE,
    MSG_UPDATE_BUILDING, MSG_UPDATE_ENTITY_AI, MSG_UPDATE_INVENTORY_ITEM, MSG_UPDATE_PERSON,
    MSG_VOICE_LEVEL, MSG_VOICE_ON, MSG_VON_DPID, MSG_VON_MUTE, PasBroadcasterStateMsg,
    PasReceiverStateMsg, PlayerIdsListMsg, ReplicationMessage, StreamRoute, TransmitterStateMsg,
    UpdateBuildingMsg, UpdateEntityAiMsg, UpdateInventoryItemMsg, UpdatePersonMsg,
    UpdateVehicleMsg, VOICE_LEVEL_YELL, VON_INPUT_RANGE_DEFAULTS, VoiceLevelMsg, VoiceOnMsg,
    VonDpidMsg, VonMuteMsg, decode_door_states, encode_door_states, is_firearm_weapon_class,
    stream_route_for_enum,
};
use dayz_world::wire_codec::{
    CreateLocation, ParamsReader, ParamsWriter, WireError, decode_create_location,
    decode_dayz_player_update_state,
};
use dayz_world::world_runtime::{PlayerSpawnRequest, WorldReplicationRuntime, WorldRuntimeError};

#[test]
fn two_plus_peers_mutual_player_replication_updates_and_clean_despawn() {
    let mut rt = WorldReplicationRuntime::default();
    rt.register_client(10).unwrap();
    rt.register_client(20).unwrap();
    rt.register_client(30).unwrap();

    let p1 = rt
        .spawn_player(
            10,
            PlayerSpawnRequest {
                full_name: "Alice".to_owned(),
                face: "SurvivorF_Eva".to_owned(),
                position: [5000.0, 10.0, 5000.0],
                yaw_radians: 0.2,
                stance: 0,
                snap_to_terrain: false,
            },
            10,
        )
        .unwrap();
    let p2 = rt
        .spawn_player(
            20,
            PlayerSpawnRequest {
                full_name: "Bob".to_owned(),
                face: "SurvivorM_Mirek".to_owned(),
                position: [5006.0, 10.0, 5000.0],
                yaw_radians: 0.7,
                stance: 1,
                snap_to_terrain: false,
            },
            10,
        )
        .unwrap();
    let p3 = rt
        .spawn_player(
            30,
            PlayerSpawnRequest {
                full_name: "Carol".to_owned(),
                face: "SurvivorF_Naomi".to_owned(),
                position: [5003.0, 10.0, 5004.0],
                yaw_radians: -0.3,
                stance: 2,
                snap_to_terrain: false,
            },
            10,
        )
        .unwrap();

    // UpdatePerson(51) remotePlayer flag for remote vs local ownership.
    let remote_flag_pkt = rt.encode_remote_player_flag(p2.net_id, true).unwrap();
    assert_eq!(
        ReplicationMessage::decode_framed(&remote_flag_pkt).unwrap(),
        ReplicationMessage::UpdatePerson(UpdatePersonMsg::remote_player(p2.object_id, true))
    );

    // Tick enough times to flush deferred bubble enters across all 3 peers.
    let mut seen_by_10 = Vec::new();
    let mut seen_by_20 = Vec::new();
    for step in 0..4 {
        let batches = rt.tick_replication_parallel((step as f64) * 0.05, false).unwrap();
        for batch in batches {
            for pkt in &batch.reliable_packets {
                let msg = ReplicationMessage::decode_framed(pkt).unwrap();
                assert!(
                    !matches!(msg, ReplicationMessage::SelectPlayer(_)),
                    "SelectPlayer(21) must never leak into bubble fanout"
                );
                if let ReplicationMessage::CreateDayZPlayer(cp) = msg {
                    assert_eq!(
                        cp.initial_state.as_ref().map(Vec::len),
                        Some(DEFAULT_DAYZ_PLAYER_INITIAL_STATE_BYTES)
                    );
                    if batch.dpnid == 10 {
                        assert_ne!(cp.vehicle.object_id, p1.object_id, "self-echo on client 10");
                        seen_by_10.push(cp.vehicle.object_id);
                    } else if batch.dpnid == 20 {
                        assert_ne!(cp.vehicle.object_id, p2.object_id, "self-echo on client 20");
                        seen_by_20.push(cp.vehicle.object_id);
                    } else if batch.dpnid == 30 {
                        assert_ne!(cp.vehicle.object_id, p3.object_id, "self-echo on client 30");
                    }
                }
            }
        }
    }
    assert!(seen_by_10.contains(&p2.object_id));
    assert!(seen_by_10.contains(&p3.object_id));
    assert!(seen_by_20.contains(&p1.object_id));
    assert!(seen_by_20.contains(&p3.object_id));

    // Move Bob (peer 20) -> Alice (10) & Carol (30) receive UpdateDayZPlayer(53) with 49B state + empty inputForRemotes;
    // Bob (20) does NOT self-echo.
    let moved_pos = [5008.5, 10.5, 5002.0];
    rt.update_player_state(20, moved_pos, 1.1, 2, 200).unwrap();
    let batches = rt.tick_replication_parallel(0.25, false).unwrap();
    let b10 = batches.iter().find(|b| b.dpnid == 10).unwrap();
    let b20 = batches.iter().find(|b| b.dpnid == 20).unwrap();
    let b30 = batches.iter().find(|b| b.dpnid == 30).unwrap();
    assert!(b20.unreliable_packets.is_empty(), "moving owner must not receive own UpdateDayZPlayer");
    for observer in [b10, b30] {
        assert_eq!(observer.unreliable_packets.len(), 1);
        match ReplicationMessage::decode_framed(&observer.unreliable_packets[0]).unwrap() {
            ReplicationMessage::UpdateDayZPlayer(upd) => {
                assert_eq!(upd.object_id, p2.object_id);
                let state = upd.update_state.expect("20B chunked updateState");
                assert_eq!(state.len(), 20);
                assert_eq!(&state[..2], &18u16.to_le_bytes());
                assert_eq!(decode_dayz_player_update_state(&state).unwrap().0, moved_pos);
                // `DayZ_x64.exe!0x140AFC076..0x140AFC16A` parses `inputForRemotes` as `[u8 len, ScriptInputUserData...]`
                // and skips `DayZPlayer::OnInputForRemote` when empty.
                let rem = upd.input_for_remotes.expect("empty inputForRemotes");
                assert!(
                    rem.is_empty(),
                    "expected empty inputForRemotes, got {} bytes",
                    rem.len()
                );
            }
            other => panic!("unexpected packet: {other:?}"),
        }
    }

    // Unregister Carol (30) -> Alice & Bob receive DeleteObject(32) on refresh and purge tombstone cleanly.
    assert_eq!(rt.unregister_client(30).unwrap(), Some(p3.net_id));
    let refresh_batches = rt.tick_replication_parallel(4.0, false).unwrap();
    for dpnid in [10, 20] {
        let b = refresh_batches.iter().find(|x| x.dpnid == dpnid).unwrap();
        assert!(b.left.contains(&p3.net_id));
        assert!(b.reliable_packets.iter().any(|pkt| {
            ReplicationMessage::decode_framed(pkt)
                == Ok(ReplicationMessage::DeleteObject(
                    dayz_world::replication_wire::DeleteObjectMsg { id: p3.object_id },
                ))
        }));
    }
    assert_eq!(rt.pending_purge_count(), 0);
    assert_eq!(rt.registry().total_count(), 2);

    rt.unregister_client(10).unwrap();
    rt.unregister_client(20).unwrap();
    assert_eq!(rt.client_count(), 0);
    assert_eq!(rt.registry().active_count(), 0);
    assert_eq!(rt.registry().total_count(), 0);
    assert_eq!(rt.registry().slot_capacity_len(), 0);
    assert!(rt.spatial_grid().is_empty());
}

#[test]
fn building_doors_and_live_inventory_sync_wire_and_runtime_roundtrips() {
    // 1. ParamsWriter/Reader 0xD3 u64 NetworkId codec inside ScriptInputUserData.
    let mut pw = ParamsWriter::new();
    pw.write_int(INPUT_UDT_INVENTORY);
    pw.write_network_id(0x0001_0000_0000_BEEFu64);
    pw.write_int(INPUT_UDT_STANDARD_ACTION_START);
    pw.write_i64(-9_000_000_000_000i64);
    let pbytes = pw.into_bytes();
    assert!(pbytes.contains(&0xD3));

    let mut pr = ParamsReader::new(&pbytes);
    assert_eq!(pr.read_int().unwrap(), INPUT_UDT_INVENTORY);
    assert_eq!(pr.read_network_id().unwrap(), 0x0001_0000_0000_BEEFu64);
    assert_eq!(pr.read_int().unwrap(), INPUT_UDT_STANDARD_ACTION_START);
    assert_eq!(pr.read_i64().unwrap(), -9_000_000_000_000i64);
    assert!(pr.is_empty());

    // 2. Building doors + CreateBuilding(98) / UpdateBuilding(99) replication.
    let mut rt = WorldReplicationRuntime::default();
    let b_pos = [6502.0, 12.0, 2402.0];
    let identity = [1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0];
    let (bldg_id, create_bldg_pkt) = rt
        .spawn_building(
            b_pos,
            identity,
            "Land_House_1W01",
            vec![
                BuildingDoorState::closed(false),
                BuildingDoorState::closed(true),
            ],
            10,
        )
        .unwrap();
    match ReplicationMessage::decode_framed(&create_bldg_pkt).unwrap() {
        ReplicationMessage::CreateBuilding(cb) => {
            assert_eq!(
                decode_door_states(cb.door_states.as_deref().unwrap()).unwrap(),
                vec![
                    BuildingDoorState::closed(false),
                    BuildingDoorState::closed(true),
                ]
            );
        }
        other => panic!("expected CreateBuilding(98), got {other:?}"),
    }

    // Open unlocked door 0 -> UpdateBuilding(99) carrying updated doorStates.
    let upd_pkt = rt.set_building_door_state(bldg_id, 0, true, 20).unwrap();
    assert_eq!(
        rt.building_doors(bldg_id).unwrap(),
        &[
            BuildingDoorState::open(false),
            BuildingDoorState::closed(true),
        ]
    );
    match ReplicationMessage::decode_framed(&upd_pkt).unwrap() {
        ReplicationMessage::UpdateBuilding(ub) => {
            let decoded = decode_door_states(ub.door_states.as_deref().unwrap()).unwrap();
            assert_eq!(decoded[0].state, DOOR_STATE_OPEN);
            assert_eq!(decoded[1].state, DOOR_STATE_CLOSED);
            assert!(decoded[1].locked);
        }
        other => panic!("expected UpdateBuilding(99), got {other:?}"),
    }

    // Locked door 1 and OOB door 9 fail closed cleanly.
    assert!(matches!(
        rt.set_building_door_state(bldg_id, 1, true, 30),
        Err(WorldRuntimeError::Wire(WireError::UnsupportedFormat(1)))
    ));
    assert!(matches!(
        rt.set_building_door_state(bldg_id, 9, true, 30),
        Err(WorldRuntimeError::Wire(WireError::InvalidCount(9)))
    ));

    // Close door 0 and verify bubble CreateBuilding(98) sees latest closed state.
    let _ = rt.set_building_door_state(bldg_id, 0, false, 40).unwrap();
    assert_eq!(rt.building_doors(bldg_id).unwrap()[0].state, DOOR_STATE_CLOSED);

    // 3. Live inventory moves across Ground -> Hands -> Cargo -> Attachment -> ProxyCargo -> Ground.
    rt.register_client(10).unwrap();
    let p1 = rt
        .spawn_player(
            10,
            PlayerSpawnRequest {
                position: [6500.0, 12.0, 2400.0],
                snap_to_terrain: false,
                ..Default::default()
            },
            45,
        )
        .unwrap();
    let item_id = rt
        .spawn_world_object(
            NetworkObjectSpec {
                kind: EntityKind::Item,
                shape: "AKM".to_owned(),
                position: [6501.0, 12.0, 2401.0],
                ..Default::default()
            },
            45,
        )
        .unwrap();

    for step in 0..3 {
        let batches = rt.tick_replication((step as f64) * 0.05, false).unwrap();
        let b10 = &batches[0];
        if b10.reliable_packets.iter().any(|pkt| {
            matches!(
                ReplicationMessage::decode_framed(pkt),
                Ok(ReplicationMessage::CreateBuilding(_))
            )
        }) {
            break;
        }
    }

    let moves = [
        CreateLocation::Hands {
            parent_net_id: p1.object_id,
        },
        CreateLocation::Cargo {
            parent_net_id: p1.object_id,
            cargo_idx: 1,
            row: 2,
            col: 3,
            flip: true,
        },
        CreateLocation::Attachment {
            parent_net_id: p1.object_id,
            slot_id: 42,
        },
        CreateLocation::ProxyCargo {
            parent_net_id: p1.object_id,
            cargo_idx: 5,
            row: 1,
            col: 2,
            flip: false,
        },
    ];
    for loc in moves {
        let hier_pkt = rt.move_inventory_item(item_id, loc, 60).unwrap();
        match ReplicationMessage::decode_framed(&hier_pkt).unwrap() {
            ReplicationMessage::UpdateWeapon(uw) => {
                assert_eq!(uw.item.vehicle.entity_hier_parent, Some(p1.object_id));
                assert_eq!(uw.item.vehicle.entity_hier_position_only, Some(false));
            }
            other => panic!("expected UpdateWeapon hierarchy update for AKM, got {other:?}"),
        }
        assert!(rt.registry().children_of(p1.net_id).contains(&item_id));
    }

    // Observer peer 20 joining sees CreateBuilding(98) AND ProxyCargo createLocation for the item.
    rt.register_client(20).unwrap();
    let _p2 = rt
        .spawn_player(
            20,
            PlayerSpawnRequest {
                position: [6500.5, 12.0, 2400.5],
                snap_to_terrain: false,
                ..Default::default()
            },
            65,
        )
        .unwrap();
    let mut saw_bldg = false;
    let mut saw_proxy_cargo = false;
    for step in 0..6 {
        let batches = rt.tick_replication(0.5 + (step as f64) * 0.05, false).unwrap();
        let b20 = batches.iter().find(|b| b.dpnid == 20).unwrap();
        for pkt in &b20.reliable_packets {
            match ReplicationMessage::decode_framed(pkt).unwrap() {
                ReplicationMessage::CreateBuilding(cb) => {
                    assert_eq!(
                        decode_door_states(cb.door_states.as_deref().unwrap()).unwrap()[0].state,
                        DOOR_STATE_CLOSED
                    );
                    saw_bldg = true;
                }
                ReplicationMessage::CreateWeapon(cw) => {
                    if let Some(loc_bytes) = cw.vehicle.create_location.as_deref()
                        && decode_create_location(loc_bytes)
                            == Ok(CreateLocation::ProxyCargo {
                                parent_net_id: p1.object_id,
                                cargo_idx: 5,
                                row: 1,
                                col: 2,
                                flip: false,
                            })
                    {
                        saw_proxy_cargo = true;
                    }
                }
                _ => {}
            }
        }
    }
    assert!(saw_bldg);
    assert!(saw_proxy_cargo);

    // Drop item back to Ground, verify detached from player, then despawn everything cleanly.
    let drop_loc = CreateLocation::Ground {
        position: [6503.0, 12.0, 2403.0],
        quat: [0.0, 0.0, 0.0, 1.0],
    };
    let drop_pkt = rt.move_inventory_item(item_id, drop_loc, 80).unwrap();
    match ReplicationMessage::decode_framed(&drop_pkt).unwrap() {
        ReplicationMessage::UpdateWeapon(uw) => {
            assert_eq!(uw.item.vehicle.entity_hier_parent, Some(0));
            assert_eq!(uw.item.vehicle.entity_hier_pivot, Some(-1));
        }
        other => panic!("unexpected drop pkt: {other:?}"),
    }
    assert!(rt.registry().children_of(p1.net_id).is_empty());

    assert!(rt.despawn_world_object(item_id).unwrap().is_some());
    assert!(rt.despawn_world_object(bldg_id).unwrap().is_some());
    rt.unregister_client(10).unwrap();
    rt.unregister_client(20).unwrap();
    assert_eq!(rt.registry().total_count(), 0);
    assert!(rt.spatial_grid().is_empty());

    // Self-parent guard rejects cycle.
    let mut reg = rt.registry().clone();
    let crate_obj = reg
        .create_object(
            7,
            NetworkObjectSpec {
                kind: EntityKind::Item,
                shape: "Crate".to_owned(),
                ..Default::default()
            },
            90,
        )
        .unwrap()
        .net_id;
    assert_eq!(
        reg.set_parent(crate_obj, Some(crate_obj), 91),
        Err(EntityError::ParentNotFound(crate_obj))
    );
    let _ = encode_door_states(&[BuildingDoorState::open(false)]);
    let _ = CreateBuildingMsg::default();
    let _ = UpdateBuildingMsg::default();
}

#[test]
fn von_and_person_wire_messages_roundtrips() {
    assert_eq!(VON_INPUT_RANGE_DEFAULTS, [3.0, 5.0, 8.0]);
    assert_eq!(stream_route_for_enum(MSG_UPDATE_PERSON), Some(StreamRoute::Update0));
    assert_eq!(stream_route_for_enum(MSG_CREATE_BUILDING), Some(StreamRoute::ObjectGuaranteed));
    assert_eq!(stream_route_for_enum(MSG_UPDATE_BUILDING), Some(StreamRoute::Update0));
    assert_eq!(stream_route_for_enum(MSG_VOICE_ON), Some(StreamRoute::ControlGuaranteed));
    assert_eq!(stream_route_for_enum(MSG_VOICE_LEVEL), Some(StreamRoute::ControlGuaranteed));
    assert_eq!(stream_route_for_enum(MSG_VON_MUTE), Some(StreamRoute::ControlGuaranteed));
    assert_eq!(stream_route_for_enum(MSG_VON_DPID), Some(StreamRoute::ControlGuaranteed));
    assert_eq!(stream_route_for_enum(MSG_BLOCK_PLAYERS_REQUEST), Some(StreamRoute::ControlGuaranteed));
    assert_eq!(stream_route_for_enum(MSG_RESET_BLOCK_LIST_REQUEST), Some(StreamRoute::ControlGuaranteed));
    assert_eq!(stream_route_for_enum(MSG_MUTE_PLAYERS_PLATFORM_REQUEST), Some(StreamRoute::ControlGuaranteed));
    assert_eq!(stream_route_for_enum(MSG_RESET_MUTE_LIST_PLATFORM_REQUEST), Some(StreamRoute::ControlGuaranteed));
    assert_eq!(stream_route_for_enum(MSG_PAS_BROADCASTER_STATE), Some(StreamRoute::Update0));
    assert_eq!(stream_route_for_enum(MSG_PAS_RECEIVER_STATE), Some(StreamRoute::Update0));
    assert_eq!(stream_route_for_enum(MSG_TRANSMITTER_STATE), Some(StreamRoute::Update0));

    // Verify exact Person(51) bit 17 presence mask bytes [0x80, 0x80, 0x08] when only remote_player is set.
    let person_msg = ReplicationMessage::UpdatePerson(UpdatePersonMsg::remote_player(42, true));
    let person_wire = person_msg.encode_framed().unwrap();
    assert_eq!(person_wire[0], MSG_UPDATE_PERSON as u8);
    assert_eq!(&person_wire[1..4], &[0x80, 0x80, 0x08]);
    assert_eq!(ReplicationMessage::decode_framed(&person_wire).unwrap(), person_msg);

    let msgs = vec![
        ReplicationMessage::VoiceOn(VoiceOnMsg {
            dpnid: 1001,
            voice_on: true,
        }),
        ReplicationMessage::VoiceLevel(VoiceLevelMsg {
            level: VOICE_LEVEL_YELL,
        }),
        ReplicationMessage::VonMute(VonMuteMsg { mute: true }),
        ReplicationMessage::VonDpid(VonDpidMsg { dpid: 77 }),
        ReplicationMessage::BlockPlayersRequest(PlayerIdsListMsg {
            player_ids: vec!["76561198000000001".to_owned(), "76561198000000002".to_owned()],
        }),
        ReplicationMessage::ResetBlockListRequest(PlayerIdsListMsg::default()),
        ReplicationMessage::MutePlayersPlatformRequest(PlayerIdsListMsg {
            player_ids: vec!["uid-abc".to_owned()],
        }),
        ReplicationMessage::ResetMuteListPlatformRequest(PlayerIdsListMsg::default()),
        ReplicationMessage::PasBroadcasterState(PasBroadcasterStateMsg {
            vehicle: dayz_world::replication_wire::UpdateVehicleMsg {
                object_id: 500,
                ..Default::default()
            },
            broadcaster_id: Some(9),
            is_on: Some(true),
            ..Default::default()
        }),
        ReplicationMessage::PasReceiverState(PasReceiverStateMsg {
            vehicle: dayz_world::replication_wire::UpdateVehicleMsg {
                object_id: 501,
                ..Default::default()
            },
            broadcaster_id: Some(9),
            ..Default::default()
        }),
        ReplicationMessage::TransmitterState(TransmitterStateMsg {
            vehicle: dayz_world::replication_wire::UpdateVehicleMsg {
                object_id: 502,
                ..Default::default()
            },
            is_on: Some(true),
            chan_ix: Some(4),
            broadcast_enabled: Some(true),
            receive_enabled: Some(false),
            ..Default::default()
        }),
    ];

    for msg in msgs {
        let framed = msg.encode_framed().unwrap();
        assert_eq!(ReplicationMessage::decode_framed(&framed).unwrap(), msg);
    }
}

#[test]
fn client_replication_ready_gate_preserves_bubble_until_state_10() {
    let mut rt = WorldReplicationRuntime::default();
    rt.register_client(10).unwrap();
    rt.register_client(20).unwrap();

    let p1 = rt
        .spawn_player(
            10,
            PlayerSpawnRequest {
                full_name: "Companion".to_owned(),
                face: "SurvivorM_Mirek".to_owned(),
                position: [6500.0, 10.0, 2400.0],
                snap_to_terrain: false,
                ..Default::default()
            },
            10,
        )
        .unwrap();

    // Hold client 20 unready (e.g., ClientState 8 prior to State 10).
    rt.set_client_replication_ready(20, false);
    let _p2 = rt
        .spawn_player(
            20,
            PlayerSpawnRequest {
                full_name: "RetailClient".to_owned(),
                face: "SurvivorM_Mirek".to_owned(),
                position: [6504.0, 10.0, 2400.0],
                snap_to_terrain: false,
                ..Default::default()
            },
            10,
        )
        .unwrap();

    let mut batches = Vec::new();
    for step in 0..5 {
        rt.tick_replication_parallel_into((step as f64) * 0.05, false, &mut batches)
            .unwrap();
        let b20 = batches.iter().find(|b| b.dpnid == 20).unwrap();
        assert!(!b20.refreshed);
        assert!(b20.entered.is_empty());
        assert!(b20.left.is_empty());
        assert!(b20.reliable_packets.is_empty());
        assert!(b20.unreliable_packets.is_empty());
        assert!(rt.client_bubble(20).unwrap().known_objects().is_empty());
        assert_eq!(rt.client_bubble(20).unwrap().deferred_pending(), 0);
    }

    // Client reaches State 10: ungate and force_refresh -> receives p1's CreateDayZPlayer(52).
    rt.set_client_replication_ready(20, true);
    rt.tick_replication_parallel_into(0.30, true, &mut batches)
        .unwrap();
    let b20 = batches.iter().find(|b| b.dpnid == 20).unwrap();
    assert!(b20.refreshed);
    assert!(b20.entered.contains(&p1.net_id));
    assert!(b20.reliable_packets.iter().any(|pkt| {
        matches!(
            ReplicationMessage::decode_framed(pkt),
            Ok(ReplicationMessage::CreateDayZPlayer(cp)) if cp.vehicle.object_id == p1.object_id
        )
    }));
}

#[test]
fn create_entity_ai_weapon_and_update_inventory_roundtrip_and_classify() {
    assert_eq!(
        stream_route_for_enum(MSG_CREATE_WEAPON),
        Some(StreamRoute::ObjectGuaranteed)
    );
    assert_eq!(
        stream_route_for_enum(MSG_CREATE_ENTITY_AI),
        Some(StreamRoute::ObjectGuaranteed)
    );
    assert_eq!(
        stream_route_for_enum(MSG_UPDATE_ENTITY_AI),
        Some(StreamRoute::Update0)
    );
    assert_eq!(
        stream_route_for_enum(MSG_UPDATE_INVENTORY_ITEM),
        Some(StreamRoute::Update0)
    );

    for firearm in [
        "AK101",
        "AKS74U_Black",
        "M4A1",
        "Crossbow_Autumn",
        "Flaregun",
        "SawedoffMosin9130_Green",
    ] {
        assert!(is_firearm_weapon_class(firearm), "expected firearm: {firearm}");
    }
    for non_firearm in [
        "TShirt_Beige",
        "BandageDressing",
        "AK74_Hndgrd",
        "ACOGOptic_6x",
        "Mag_AK101_30Rnd",
        "Ammo_556x45",
        "Iceaxe",
    ] {
        assert!(
            !is_firearm_weapon_class(non_firearm),
            "expected non-firearm: {non_firearm}"
        );
    }

    let msgs = vec![
        ReplicationMessage::CreateEntityAi(CreateEntityAiMsg {
            vehicle: CreateVehicleMsg {
                object_id: 7001,
                is_static_creation: Some(false),
                is_destroyed: Some(false),
                creation_position: Some([6500.0, 10.0, 2400.0]),
                entity_type: Some("TShirt_Beige".to_owned()),
                ..Default::default()
            },
            script_synchronization: Some(vec![0xAA, 0xBB]),
        }),
        ReplicationMessage::CreateWeapon(CreateWeaponMsg {
            vehicle: CreateVehicleMsg {
                object_id: 7002,
                is_static_creation: Some(false),
                creation_position: Some([6502.0, 10.0, 2402.0]),
                entity_type: Some("AK101".to_owned()),
                ..Default::default()
            },
            script_synchronization: Some(vec![0x01]),
            current_muzzle: Some(0),
            muzzles: Some(vec![]),
            fsm_state: Some(vec![0x02, 0x03]),
        }),
        ReplicationMessage::UpdateEntityAi(UpdateEntityAiMsg {
            vehicle: UpdateVehicleMsg::health_update(7001, false, 1, None),
            pilot_light: Some(false),
            inventory_lock_data: Some(2),
            ..Default::default()
        }),
        ReplicationMessage::UpdateInventoryItem(UpdateInventoryItemMsg {
            vehicle: UpdateVehicleMsg {
                object_id: 7001,
                entity_hier_parent: Some(9001),
                entity_hier_pivot: Some(8),
                entity_hier_position_only: Some(false),
                ..Default::default()
            },
            is_on: Some(true),
            ..Default::default()
        }),
    ];

    for msg in msgs {
        let framed = msg.encode_framed().unwrap();
        assert_eq!(ReplicationMessage::decode_framed(&framed).unwrap(), msg);
    }
}
