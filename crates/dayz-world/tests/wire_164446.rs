//! Clean-room fixtures for the 1.30.164446 registry and field layouts.
use dayz_world::{
    replication_wire::{
        MessageRegistry::{Client, Server},
        ReplicationMessage as Message, *,
    },
    wire_codec::{WireError, decode_latest_move_pose, encode_latest_move_pose, moves::*},
};

#[test]
fn client_and_server_registrations_are_bijective_except_for_attachments() {
    let mut names = std::collections::HashSet::new();
    for id in 0..155 {
        let entry = Client.lookup(id).unwrap();
        assert!(names.insert(entry.name));
        assert_eq!(entry.id(Client), Some(id));
        assert_eq!(stream_route_for_enum(id), Some(entry.route));
        assert_eq!(entry.op, entry.route as i8);
        assert!(entry.mask_bits <= entry.fields);
        match id {
            150 | 151 => assert_eq!(entry.id(Server), None),
            _ => {
                let server_id = if id < 150 { id } else { id - 2 };
                assert_eq!(entry.id(Server), Some(server_id));
                assert_eq!(Server.lookup(server_id), Some(entry));
            }
        }
    }
    assert_eq!(Server.lookup(153), None);
    assert_eq!(Client.lookup(155), None);
    assert_eq!(Client.lookup(u32::MAX), None);
    assert_eq!(Client.lookup(33).unwrap().name, "CreateObject");
    assert_eq!(Client.lookup(145).unwrap().name, "AskForCrashServer");
    assert_eq!(Client.lookup(153).unwrap().max_mask_bytes(), 5);
    assert_eq!(Client.lookup(35).unwrap().max_mask_bytes(), 3);
    assert_eq!(Client.lookup(150).unwrap().max_mask_bytes(), 0);
    assert_eq!(
        Message::decode_framed(&[33, 0]),
        Err(WireError::InvalidMessageType(33))
    );
    assert!(Message::decode_framed(&[3, 2, 33, 0, 131, 1]).is_err());
}

#[test]
fn all_script_identifiers_are_named_and_framed_without_granting_dispatch() {
    for id in -4..=112 {
        assert!(erpc_name(id).is_some());
        let msg = Message::ScriptRPC(ScriptRpcMsg {
            rpc_type: id,
            rpc_target: 300,
            rpc_params: vec![7, 0, 42],
        });
        assert_eq!(
            Message::decode_framed(&msg.encode_framed().unwrap()),
            Ok(msg)
        );
    }
    assert!(erpc_name(-5).is_none() && erpc_name(113).is_none());
    assert_eq!(erpc_name(101), Some("ERPC_DEV_STOP_SANDSTORM"));
    for id in 0..=26 {
        assert!(sync_juncture_name(id).is_some());
    }
    assert!(sync_juncture_name(27).is_none());
    for id in 1..=17 {
        assert!(input_udt_name(id).is_some());
    }
    assert!(input_udt_name(0).is_none() && input_udt_name(18).is_none());
    assert_eq!(input_udt_name(11), Some("INPUT_UDT_USER_MUTE_XBOX"));
}

#[test]
fn client_only_attachment_fields_have_no_mask_or_server_encoding() {
    let attach = Message::AttachObject(AttachObjectMsg {
        obj: 42,
        attach_to: 300,
        mem_index: -1,
        pos: [1.0, 0.0, -2.0],
        flags: 3,
    });
    let bytes = [
        150, 1, 42, 172, 2, 255, 255, 255, 255, 0, 0, 128, 63, 0, 0, 0, 0, 0, 0, 0, 192, 3, 0, 0, 0,
    ];
    assert_eq!(Client.encode(&attach).unwrap(), bytes);
    assert_eq!(Client.decode(&bytes), Ok(attach.clone()));
    let detach = Message::DetachObject(DetachObjectMsg { obj: 42 });
    assert_eq!(detach.encode_framed().unwrap(), [151, 1, 42]);
    let batch = Message::MessagesBatch(vec![
        attach,
        detach,
        Message::BunkerCodeStart,
        Message::UpdatePositionMuzzle,
        Message::AskForStaticInventoryDebugDump,
    ]);
    assert_eq!(
        Client.decode(&batch.encode_framed().unwrap()),
        Ok(batch.clone())
    );
    assert!(Server.encode(&batch).is_err());
    assert!(Server.decode(&[151, 1, 42]).is_err());
}

#[test]
fn helicopter_masks_share_base_fields_and_translate_in_batches() {
    let create = Message::CreateHelicopter(CreateHelicopterMsg {
        transport: CreateTransportMsg {
            vehicle: CreateVehicleMsg {
                object_id: 42,
                ..Default::default()
            },
            script_synchronization: Some(vec![1]),
            initial_state: Some(vec![2, 3]),
        },
        rotor_speed: Some(0.5),
    });
    assert_eq!(
        Server.encode(&create).unwrap(),
        [150, 1, 128, 128, 28, 42, 1, 1, 2, 2, 3, 127]
    );
    let update = Message::UpdateHelicopter(UpdateHelicopterMsg {
        transport: UpdateTransportMsg::crew_update(42, vec![123, 0]),
        rotor_speed_wanted: Some(1.0),
        state: Some(300),
        pilot_height: Some(72.5),
        pilot_speed: Some([2.0, 3.0, 4.0]),
        stop_mode: Some(0),
        stop_position: Some([1.0, 0.0, 2.0]),
        pilot_speed_helper: Some(true),
        pilot_height_helper: Some(false),
        pilot_dir_helper: Some(true),
        pilot_gear: Some(false),
        hovering_autopilot: Some(true),
    });
    assert_eq!(
        &update.encode_framed().unwrap()[..8],
        &[153, 1, 128, 128, 248, 255, 1, 42]
    );
    let position = Message::UpdatePositionHelicopter(UpdatePositionHelicopterMsg {
        vehicle: UpdatePositionVehicleMsg {
            object_id: 42,
            delta_t: Some(0.5),
            pos_flags: Some(4),
            ..Default::default()
        },
        back_rotor_wanted: Some(-1.0),
        main_rotor_wanted: Some(1.0),
        cyclic_forward_wanted: Some(0.0),
        cyclic_aside_wanted: Some(-1.0),
        rotor_dive_wanted: Some(1.0),
        bank_wanted: Some(0.0),
        dive_wanted: Some(1.0),
        pilot_heading: Some(0.0),
        pilot_dive: Some(-1.0),
    });
    assert_eq!(
        Server.encode(&position).unwrap(),
        [
            152, 1, 249, 63, 42, 127, 4, 0, 254, 127, 0, 254, 127, 254, 0, 0
        ]
    );
    let batch = Message::MessagesBatch(vec![create, update, position, Message::RequestRespawn]);
    for registry in [Client, Server] {
        let bytes = registry.encode(&batch).unwrap();
        assert_eq!(registry.decode(&bytes), Ok(batch.clone()));
        for end in 0..bytes.len() {
            assert!(registry.decode(&bytes[..end]).is_err());
        }
    }
    assert_eq!(
        Client.decode(&[153, 1, 128, 128, 128, 128, 2, 42]),
        Err(WireError::InvalidPresenceMask)
    );
}

#[test]
fn player_move_fixtures_use_tick_order_and_full_count() {
    let mut bytes = vec![
        42, 0, 0, 0, 0, 0, 0, 0, 1, 100, 0, 0, 0, 0, 0x20, 0xcb, 0x45, 0, 0, 0x40, 0x41, 0, 0,
        0x16, 0x45,
    ];
    let first = PlayerMove {
        timestamp: 100,
        position: [6500.0, 12.0, 2400.0],
    };
    let second = PlayerMove {
        timestamp: 101,
        position: [6500.25, 12.0, 2400.0],
    };
    assert_eq!(
        MoveBatch::decode(&bytes).unwrap().records,
        MoveRecords::Player(vec![first])
    );
    bytes[8] = 2;
    bytes.extend([
        101, 0, 0, 0, 0, 0x22, 0xcb, 0x45, 0, 0, 0x40, 0x41, 0, 0, 0x16, 0x45,
    ]);
    let batch = MoveBatch {
        network_id: 42,
        records: MoveRecords::Player(vec![first, second]),
    };
    assert_eq!(MoveBatch::decode(&bytes), Ok(batch.clone()));
    assert_eq!(batch.encode().unwrap(), bytes);
    assert_eq!(
        decode_latest_move_pose(&bytes),
        Ok(Some((second.position, None)))
    );
    assert!(MoveBatch::decode_player(&bytes[..40]).is_err());
    bytes[29..33].copy_from_slice(&f32::NAN.to_le_bytes());
    assert_eq!(MoveBatch::decode(&bytes), Err(WireError::NonFiniteFloat));
    for count in [0, 65] {
        bytes[8] = count;
        assert_eq!(
            MoveBatch::decode(&bytes),
            Err(WireError::InvalidCount(count.into()))
        );
    }
    let full = MoveBatch {
        network_id: 42,
        records: MoveRecords::Player(vec![first; 64]),
    };
    assert_eq!(MoveBatch::decode(&full.encode().unwrap()), Ok(full));
}

#[test]
fn transport_flags_timestamps_yaw_and_empty_pose_are_lossless() {
    let base = [6500., 12., 2400.];
    let pos = [6500.25, 11., 2398.0];
    for yaw in [None, Some(1.3)] {
        let mut m = TransportMove::from_pose(0, base, pos, yaw).unwrap();
        assert_eq!(m.encode().unwrap(), encode_latest_move_pose(base, pos, yaw));
        m.flag = true;
        m.timestamp = 0x12345678;
        let raw = m.encode().unwrap();
        assert_eq!(&raw[..4], &[0xbc, 0x2b, 0x1a, 0x09]);
        assert_eq!(TransportMove::decode(&raw), Ok(m));
        assert!((m.position().unwrap()[0] - pos[0]).abs() < 0.002);
        let batch = MoveBatch {
            network_id: 42,
            records: MoveRecords::Transport {
                count: 1,
                latest: m,
            },
        };
        assert_eq!(MoveBatch::decode(&batch.encode().unwrap()), Ok(batch));
        assert!(TransportMove::decode(&raw[..raw.len() - 1]).is_err());
    }
    let empty = TransportMove::decode(&[0; 5]).unwrap();
    assert_eq!(empty.position(), None);
    assert_eq!(empty.encode().unwrap(), [0; 5]);
    assert!(TransportMove::decode(&[0; 22]).is_err());
}

#[test]
fn juncture_validation_rejects_unknown_and_malformed_echoes() {
    for mut message in [
        SyncJunctureMsg::injury(true, 2),
        SyncJunctureMsg::unconsciousness(false),
        SyncJunctureMsg::shock(0.5).unwrap(),
        SyncJunctureMsg::delete_item(900),
        SyncJunctureMsg::damage_hit(1, 0.6, 2.0, true, false).unwrap(),
    ] {
        message.validate_params().unwrap();
        message.params.push(0);
        assert!(message.validate_params().is_err());
        message.params.pop();
        message.params.pop();
        assert!(message.validate_params().is_err());
    }
    for juncture_id in [SJ_INVENTORY, SJ_INVENTORY_FAILURE, 27, u32::MAX] {
        assert!(
            SyncJunctureMsg {
                juncture_id,
                params: vec![]
            }
            .validate_params()
            .is_err()
        );
    }
}

#[test]
fn input_masks_and_counts_fail_before_a_following_action_can_be_consumed() {
    assert_eq!(
        Message::decode_framed(&[9, 1, 1, 0, 128, 128, 2, 0]),
        Err(WireError::InvalidPresenceMask)
    );
    assert_eq!(
        Message::decode_framed(&[9, 1, 129, 2]),
        Err(WireError::InvalidCount(257))
    );
    let mut msg = UpdateNetworkInputActionsMsg::default();
    msg.input_data
        .chunks
        .resize(257, NetworkInputChunk::default());
    assert_eq!(
        Message::UpdateNetworkInputActions(msg).encode_framed(),
        Err(WireError::InvalidCount(257))
    );
}

#[test]
fn coalescing_respects_receiver_count_and_preserves_existing_batches() {
    let one = Message::BunkerCodeStart;
    let batch = Message::MessagesBatch(vec![one.clone(), one.clone()]);
    let packets =
        coalesce_messages_into_mtu_batches(&[one.clone(), batch.clone(), one.clone()], 1200)
            .unwrap();
    assert_eq!(packets.len(), 3);
    assert_eq!(Client.decode(&packets[1]).unwrap(), batch);

    let items = vec![one; 257];
    assert!(encode_message_packet(&items).is_err());
    let packets = coalesce_messages_into_mtu_batches(&items, 1200).unwrap();
    assert_eq!(packets.len(), 2);
    assert_eq!(decode_message_packet(&packets[0]).unwrap(), items[..256]);
    assert_eq!(decode_message_packet(&packets[1]).unwrap(), items[256..]);
    let mut oversized = vec![3, 0x81, 2];
    oversized.extend([13; 257]);
    assert_eq!(Server.decode(&oversized), Err(WireError::InvalidCount(257)));
}
