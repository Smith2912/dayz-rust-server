use dayz_world::bubble::{
    ClientBubble, DEFAULT_BUBBLE_RADIUS, REFRESH_DIST_SQ_THRESHOLD, REFRESH_INTERVAL_SECS,
    SpatialGrid, deferred_flush_cap,
};
use dayz_world::creature_ai::CreatureKind;
use dayz_world::entity::{
    EntityError, EntityKind, EntityLifecycle, EntityRegistry, FLAG_DELETED, FLAG_PENDING_DELETE,
    NetworkObjectSpec,
};
use dayz_world::net_id::{NetId, NetIdAllocator, NetIdError, ObjectIdAllocator};
use dayz_world::replication_wire::{
    AskForHiveUpdateMsg, AskForHiveUpdateResponseMsg, BacktrackingStateDayZPlayerMsg,
    BacktrackingStateVehicleMsg, CreateDayZCreatureMsg, CreateDayZPlayerMsg,
    CreateObjectDestructedMsg, CreateVehicleMsg, DAMAGE_VALUE_TYPE_BLOOD,
    DAMAGE_VALUE_TYPE_HEALTH, DEFAULT_ANIMAL_INITIAL_STATE_BYTES,
    DEFAULT_DAYZ_PLAYER_INITIAL_STATE_BYTES, DEFAULT_INFECTED_INITIAL_STATE_BYTES,
    DeleteObjectMsg, ERPC_DAMAGE_VALUE_SYNC, ERPC_PLAYER_STAT, ERPC_PLAYER_SYMPTOM_OFF,
    ERPC_PLAYER_SYMPTOM_ON, ERPC_SHOCK, ERPC_SYNC_DISPLAY_STATUS, ERPC_SYNC_EVENT,
    ERPC_SYNC_THERMOMETER, ERPC_USER_ACTION_MESSAGE, InputBit4000, InputBit4000Payload,
    InputI16Sample, InputU8Sample, InteractBuildingMsg, InventoryCommandMsg, LogoutRequestMsg,
    LogoutResponseMsg,
    MSG_ASK_FOR_HIVE_UPDATE, MSG_ASK_FOR_HIVE_UPDATE_RESPONSE, MSG_BACKTRACKING_STATE_DAYZ_PLAYER,
    MSG_BACKTRACKING_STATE_VEHICLE, MSG_CREATE_DAYZ_CREATURE, MSG_CREATE_DAYZ_PLAYER,
    MSG_CREATE_OBJECT_DESTRUCTED, MSG_CREATE_VEHICLE, MSG_DELETE_OBJECT, MSG_INTERACT_BUILDING,
    MSG_INVENTORY_COMMAND, MSG_LOGOUT_REQUEST, MSG_LOGOUT_RESPONSE, MSG_MISSION_HEADER,
    MSG_MISSION_PARAMS, MSG_REQUEST_RESPAWN, MSG_SCRIPT_RPC, MSG_SELECT_PLAYER, MSG_SERVER_TIME,
    MSG_SYNC_JUNCTURE, MSG_UPDATE_DAYZ_CREATURE, MSG_UPDATE_DAYZ_CREATURE_AI_INCREMENTAL,
    MSG_UPDATE_DAYZ_CREATURE_INCREMENTAL, MSG_UPDATE_DAYZ_PLAYER,
    MSG_UPDATE_NETWORK_INPUT_ACTIONS, MSG_UPDATE_POSITION_VEHICLE, MSG_UPDATE_VEHICLE,
    MSG_WEATHER_INIT, MSG_WEATHER_PROPERTY, MSG_WEATHER_PROPERTY_INIT, MSG_WEATHER_STORM,
    MSG_WEATHER_UPDATE, MSG_WEATHER_WIND, MissionHeaderMsg, MissionParamsMsg, NetworkInputChunk,
    NetworkInputData, OVERSIZE_RELIABLE_PROMOTE_BYTES, RELIABLE_COALESCE_MTU_BYTES,
    ReplicationMessage, SYNC_EVENT_ENTITY_KILL, ScriptRpcMsg, SelectPlayerMsg, ServerTimeMsg,
    StreamRoute, SyncJunctureMsg, UNRELIABLE_COALESCE_MTU_BYTES,
    UpdateDayZCreatureAIIncrementalMsg, UpdateDayZCreatureIncrementalMsg, UpdateDayZCreatureMsg,
    UpdateDayZPlayerMsg, UpdateNetworkInputActionsMsg, UpdatePositionVehicleMsg, UpdateVehicleMsg,
    WeatherInitMsg, WeatherPropertyInitMsg, WeatherPropertyMsg, WeatherStormMsg, WeatherUpdateMsg,
    WeatherWindMsg, coalesce_framed_packets_into_mtu_batches, coalesce_messages_into_mtu_batches,
    decode_message_packet, encode_message_packet, encode_message_packet_into,
    stream_route_for_enum,
};
use dayz_world::wire_codec::{
    ANIMAL_INITIAL_STATE_BYTES, CreateLocation, CreatureAgrKind, INFECTED_INITIAL_STATE_BYTES,
    ParamsReader, ParamsWriter, QStreamReader, QStreamWriter, UA_AIM_DOWN, UA_AIM_LEFT,
    UA_AIM_RIGHT, UA_AIM_UP, UA_CROUCH, UA_MOVE_BACK, UA_MOVE_FORWARD, UA_MOVE_LEFT,
    UA_MOVE_RIGHT, UA_PRONE, UA_STANCE, UA_STAND, UA_TURBO, WireError, WireReader,
    decode_create_location, decode_creature_initial_state, decode_dayz_player_initial_state,
    decode_dayz_player_update_state, encode_creature_initial_state,
    decode_ground_create_location, encode_attachment_create_location,
    encode_cargo_create_location, encode_create_location, encode_dayz_player_initial_state,
    encode_dayz_player_update_state, encode_ground_create_location,
    encode_ground_create_location_array, encode_ground_create_location_into,
    encode_hands_create_location, encode_proxy_cargo_create_location, encode_zigzag_i32,
    hash37_lower, quat_from_matrix3, quat_from_yaw, read_float, read_matrix3, read_presence_mask,
    read_presence_mask_u64, read_quat, read_rstring, read_sized_rstring, read_vec3, write_float,
    write_matrix3, write_presence_mask, write_presence_mask_u64, write_quat, write_rstring,
    write_sized_rstring, write_uleb128_u64, write_vec3, write_zigzag_i32,
};

#[test]
fn uleb128_and_dayz_zigzag_exact_encodings() {
    let mut buf = Vec::new();
    for val in [0u64, 1, 127, 128, 16383, 16384, u32::MAX as u64, u64::MAX] {
        buf.clear();
        write_uleb128_u64(&mut buf, val);
        let mut rd = WireReader::new(&buf);
        assert_eq!(rd.read_uleb128_u64().unwrap(), val);
        assert!(rd.is_empty());
    }

    // Overflow varint rejected
    let bad_varint = [0x80u8; 11];
    assert_eq!(
        WireReader::new(&bad_varint).read_uleb128_u64(),
        Err(WireError::VarintOverflow)
    );

    // DayZ zigzag: v >= 0 ? v<<1 : ((-v)<<1)|1
    assert_eq!(encode_zigzag_i32(0), 0);
    assert_eq!(encode_zigzag_i32(1), 2);
    assert_eq!(encode_zigzag_i32(-1), 3);
    assert_eq!(encode_zigzag_i32(2), 4);
    assert_eq!(encode_zigzag_i32(-2), 5);

    for v in [0, 1, -1, 2, -2, 12345, -98765, i32::MAX, i32::MIN] {
        buf.clear();
        write_zigzag_i32(&mut buf, v);
        let mut rd = WireReader::new(&buf);
        assert_eq!(rd.read_zigzag_i32().unwrap(), v);
        assert!(rd.is_empty());
    }
}

#[test]
fn presence_bitmask_trims_trailing_zeros_and_packs_7bit_lsb_first() {
    let mut buf = Vec::new();
    // All zeros -> single 0x00 byte
    write_presence_mask(&mut buf, &[false; 12]);
    assert_eq!(buf, vec![0x00]);
    assert_eq!(read_presence_mask_u64(&mut WireReader::new(&buf), 12).unwrap(), 0);

    // Bit 0 and bit 6 set, trailing zeros trimmed -> single byte 0x41
    buf.clear();
    write_presence_mask_u64(&mut buf, (1 << 0) | (1 << 6), 16);
    assert_eq!(buf, vec![0x41]);
    assert_eq!(
        read_presence_mask_u64(&mut WireReader::new(&buf), 16).unwrap(),
        (1 << 0) | (1 << 6)
    );

    // Bit 0 and bit 7 set -> byte 0 = 0x81 (bit 0 + continuation), byte 1 = 0x01 (bit 7)
    buf.clear();
    write_presence_mask_u64(&mut buf, (1 << 0) | (1 << 7), 16);
    assert_eq!(buf, vec![0x81, 0x01]);
    let bits = read_presence_mask(&mut WireReader::new(&buf), 16).unwrap();
    assert!(bits[0] && !bits[1] && bits[7] && !bits[8]);

    // Invalid bit past max_bits rejected
    assert_eq!(
        read_presence_mask(&mut WireReader::new(&[0x40]), 4),
        Err(WireError::InvalidPresenceMask)
    );
}

#[test]
fn write_float_vec3_matrix3_quat_and_rstring_quantization() {
    let mut buf = Vec::new();

    // WriteFloat unsupported formats 1 & 3
    assert_eq!(
        write_float(&mut buf, 1.0, 1),
        Err(WireError::UnsupportedFormat(1))
    );
    assert_eq!(
        write_float(&mut buf, 1.0, 3),
        Err(WireError::UnsupportedFormat(3))
    );

    // WriteFloat fmt=0, 4..=10
    for (fmt, val, tol) in [
        (0u8, 12.345f32, 1e-6f32),
        (2, -9.25, 1e-6),
        (4, 0.5, 1e-3),
        (5, 1.5, 1e-2),
        (6, -0.25, 1e-2),
        (7, 1.0, 0.03),
        (8, 0.75, 1e-2),
        (9, -1.5, 0.03),
        (10, 12.25, 1e-2),
    ] {
        buf.clear();
        write_float(&mut buf, val, fmt).unwrap();
        let mut rd = WireReader::new(&buf);
        let dec = read_float(&mut rd, fmt).unwrap();
        assert!(rd.is_empty());
        assert!((dec - val).abs() <= tol, "fmt={fmt}: {dec} vs {val}");
    }

    // WriteVec3 fmt=4 (normalized direction)
    buf.clear();
    let dir = [0.25, -0.5, 0.8];
    write_vec3(&mut buf, dir, 4).unwrap();
    assert_eq!(buf.len(), 4);
    let dec_dir = read_vec3(&mut WireReader::new(&buf), 4).unwrap();
    for i in 0..3 {
        assert!((dec_dir[i] - dir[i]).abs() < 0.01);
    }

    // WriteVec3 fmt=11 (world position around Chernarus)
    buf.clear();
    let pos = [6512.0, 125.0, 2410.0];
    write_vec3(&mut buf, pos, 11).unwrap();
    assert_eq!(buf.len(), 4);
    let dec_pos = read_vec3(&mut WireReader::new(&buf), 11).unwrap();
    assert!((dec_pos[0] - pos[0]).abs() < 10.0);
    assert!((dec_pos[1] - pos[1]).abs() < 5.0);
    assert!((dec_pos[2] - pos[2]).abs() < 10.0);

    // NaN sentinel on fmt=11
    buf.clear();
    write_vec3(&mut buf, [f32::NAN, 0.0, 0.0], 11).unwrap();
    assert_eq!(buf, [0xFF, 0xFF, 0xFF, 0xFF]);
    assert!(read_vec3(&mut WireReader::new(&buf), 11).unwrap()[0].is_nan());

    // WriteMatrix3 fmt=12 (10 bytes): identity and 90-degree yaw rotation
    let yaw90 = [0.0, 0.0, -1.0, 0.0, 1.0, 0.0, 1.0, 0.0, 0.0];
    buf.clear();
    write_matrix3(&mut buf, yaw90, 12).unwrap();
    assert_eq!(buf.len(), 10);
    let dec_m = read_matrix3(&mut WireReader::new(&buf), 12).unwrap();
    for i in 0..9 {
        assert!((dec_m[i] - yaw90[i]).abs() < 1e-3, "m[{i}]={}", dec_m[i]);
    }
    // Degenerate up_len_sq < 0.25 -> 10 zero bytes
    buf.clear();
    write_matrix3(&mut buf, [0.0; 9], 12).unwrap();
    assert_eq!(buf, vec![0u8; 10]);

    // WriteQuat fmt=13 (4 bytes): identity exact + general rotation
    buf.clear();
    write_quat(&mut buf, [0.0, 0.0, 0.0, 1.0], 13).unwrap();
    assert_eq!(buf.len(), 4);
    assert_eq!(
        read_quat(&mut WireReader::new(&buf), 13).unwrap(),
        [0.0, 0.0, 0.0, 1.0]
    );
    let q = [0.1, -0.2, 0.3, 0.92736185];
    buf.clear();
    write_quat(&mut buf, q, 13).unwrap();
    let dq = read_quat(&mut WireReader::new(&buf), 13).unwrap();
    for i in 0..4 {
        assert!((dq[i] - q[i]).abs() < 0.01);
    }

    // RString & SizedRString
    buf.clear();
    write_rstring(&mut buf, "SurvivorM_Mirek", 0).unwrap();
    assert_eq!(
        read_rstring(&mut WireReader::new(&buf), 0).unwrap(),
        "SurvivorM_Mirek"
    );
    buf.clear();
    write_sized_rstring(&mut buf, "DZ/data/player", 2).unwrap();
    assert_eq!(
        read_sized_rstring(&mut WireReader::new(&buf), 2).unwrap(),
        "DZ/data/player"
    );
    assert_eq!(
        write_rstring(&mut buf, "bad\0str", 0),
        Err(WireError::TrailingNulInString)
    );
}

#[test]
fn net_id_allocator_and_entity_lifecycle_guards() {
    let mut alloc = NetIdAllocator::new();
    assert_eq!(alloc.allocate().unwrap(), NetId(1));
    assert_eq!(alloc.allocate().unwrap(), NetId(2));
    assert_eq!(alloc.ensure_assigned(NetId(42)).unwrap(), NetId(42));
    assert_eq!(alloc.ensure_assigned(NetId::NULL).unwrap(), NetId(3));

    alloc.set_enabled(false);
    assert_eq!(alloc.try_allocate().unwrap(), None);

    let mut max_alloc = NetIdAllocator::with_start(u64::MAX).unwrap();
    assert_eq!(max_alloc.allocate().unwrap(), NetId(u64::MAX));
    assert_eq!(max_alloc.allocate(), Err(NetIdError::Exhausted));
    assert_eq!(NetIdAllocator::with_start(0), Err(NetIdError::InvalidSeed));
    assert_eq!(ObjectIdAllocator::with_start(0), Err(NetIdError::InvalidSeed));

    let mut reg = EntityRegistry::new();
    // serverState < 7 rejected on create (0x140871210)
    assert_eq!(
        reg.create_object(6, NetworkObjectSpec::default(), 100),
        Err(EntityError::ServerStateTooLow {
            required: 7,
            actual: 6
        })
    );
    // Deleted / pending-delete mask 0x8200_0000 rejected on create
    assert_eq!(
        reg.create_object(
            7,
            NetworkObjectSpec {
                initial_flags: FLAG_PENDING_DELETE,
                ..Default::default()
            },
            100,
        ),
        Err(EntityError::ObjectDeletedOrPending)
    );
    assert_eq!(
        reg.create_object(
            7,
            NetworkObjectSpec {
                initial_flags: FLAG_DELETED,
                ..Default::default()
            },
            100,
        ),
        Err(EntityError::ObjectDeletedOrPending)
    );

    // Valid vehicle + attached child
    let veh = reg
        .create_object(
            7,
            NetworkObjectSpec {
                kind: EntityKind::Vehicle,
                shape: "OffroadHatchback".to_owned(),
                position: [100.0, 10.0, 200.0],
                ..Default::default()
            },
            100,
        )
        .unwrap()
        .clone();
    assert_eq!(veh.net_id, NetId(1));
    assert_eq!(veh.object_id, 2);

    let door = reg
        .create_object(
            7,
            NetworkObjectSpec {
                kind: EntityKind::Item,
                parent_net_id: Some(veh.net_id),
                position: [100.0, 10.0, 200.0],
                ..Default::default()
            },
            101,
        )
        .unwrap()
        .net_id;
    assert_eq!(reg.active_count(), 2);

    // DeleteObject requires serverState >= 3
    assert_eq!(
        reg.delete_by_object_id(2, veh.object_id),
        Err(EntityError::ServerStateTooLow {
            required: 3,
            actual: 2
        })
    );
    reg.mark_pending_delete(door).unwrap();
    assert_eq!(reg.get(door).unwrap().lifecycle, EntityLifecycle::PendingDelete);
    assert_eq!(reg.delete_by_object_id(3, veh.object_id).unwrap(), veh.net_id);
    assert!(!reg.get(veh.net_id).unwrap().is_active());
    assert_eq!(reg.active_count(), 0);
    assert!(reg.purge_deleted(veh.net_id).is_some());
    assert!(reg.get_by_object_id(veh.object_id).is_none());
}

#[test]
fn spatial_grid_bubble_refresh_attachments_and_one_fifth_deferred_flush() {
    assert_eq!(DEFAULT_BUBBLE_RADIUS, 20.0);
    assert_eq!(REFRESH_DIST_SQ_THRESHOLD, 100.0);
    assert_eq!(REFRESH_INTERVAL_SECS, 3.0);
    assert_eq!(deferred_flush_cap(0), 0);
    assert_eq!(deferred_flush_cap(25), 5);
    assert_eq!(deferred_flush_cap(10), 2);
    assert_eq!(deferred_flush_cap(3), 1);

    let mut reg = EntityRegistry::new();
    let mut grid = SpatialGrid::new(DEFAULT_BUBBLE_RADIUS).unwrap();

    // Spawn 25 items inside bubble at (1000, 0, 1000) to verify 1/5 deferred flush cap
    for i in 0..25 {
        let id = reg
            .create_object(
                7,
                NetworkObjectSpec {
                    kind: EntityKind::Item,
                    position: [1000.0 + (i as f32) * 0.5, 0.0, 1000.0],
                    ..Default::default()
                },
                0,
            )
            .unwrap()
            .net_id;
        grid.upsert(id, [1000.0 + (i as f32) * 0.5, 0.0, 1000.0])
            .unwrap();
    }

    // Far vehicle at (1500, 0, 1500) + controlled player outside radius (still included!)
    let far_id = reg
        .create_object(
            7,
            NetworkObjectSpec {
                kind: EntityKind::Vehicle,
                position: [1500.0, 0.0, 1500.0],
                ..Default::default()
            },
            0,
        )
        .unwrap()
        .net_id;
    grid.upsert(far_id, [1500.0, 0.0, 1500.0]).unwrap();

    // Parent at edge (1019, 0, 1000) inside 20m radius, attached child outside at (1025, 0, 1000)
    let parent_id = reg
        .create_object(
            7,
            NetworkObjectSpec {
                kind: EntityKind::Vehicle,
                position: [1019.0, 0.0, 1000.0],
                ..Default::default()
            },
            0,
        )
        .unwrap()
        .net_id;
    grid.upsert(parent_id, [1019.0, 0.0, 1000.0]).unwrap();
    let child_id = reg
        .create_object(
            7,
            NetworkObjectSpec {
                kind: EntityKind::Item,
                parent_net_id: Some(parent_id),
                position: [1025.0, 0.0, 1000.0],
                ..Default::default()
            },
            0,
        )
        .unwrap()
        .net_id;
    grid.upsert(child_id, [1025.0, 0.0, 1000.0]).unwrap();

    let mut bubble = ClientBubble::with_default_radius(10);
    // First tick at t=0: refreshes, enters 25 + parent + child = 27 items; flushes 27/5 = 5 items.
    let tick1 = bubble
        .tick_sync([1000.0, 0.0, 1000.0], 0.0, &reg, Some(&grid), false)
        .unwrap();
    assert!(tick1.refreshed);
    assert_eq!(tick1.entered.len(), 27);
    assert!(tick1.entered.contains(&child_id));
    assert!(!tick1.entered.contains(&far_id));
    assert_eq!(tick1.deferred_flushed.len(), 5);
    assert_eq!(bubble.deferred_pending(), 22);

    // Small move (<100 dist_sq) at t=1.0 (<3.0s) does NOT refresh, flushes 22/5 = 4 items.
    let tick2 = bubble
        .tick_sync([1005.0, 0.0, 1000.0], 1.0, &reg, Some(&grid), false)
        .unwrap();
    assert!(!tick2.refreshed);
    assert_eq!(tick2.deferred_flushed.len(), 4);
    assert_eq!(bubble.deferred_pending(), 18);

    // Move >= 10m (100.0 dist_sq) OR time >= 3.0s triggers refresh!
    // Moving to (1500, 0, 1500) leaves the 27 objects and enters far_id.
    let tick3 = bubble
        .tick_sync([1500.0, 0.0, 1500.0], 1.5, &reg, Some(&grid), false)
        .unwrap();
    assert!(tick3.refreshed);
    assert_eq!(tick3.left.len(), 27);
    assert_eq!(tick3.entered, vec![far_id]);
    assert_eq!(tick3.deferred_flushed.len(), 1);
    assert_eq!(bubble.deferred_pending(), 0);
}

#[test]
fn replication_stream_routing_and_all_13_stage5_message_roundtrips() {
    // Verify stream routing table (0x1417ACDF0)
    assert_eq!(
        stream_route_for_enum(MSG_UPDATE_NETWORK_INPUT_ACTIONS),
        Some(StreamRoute::Update0)
    );
    assert_eq!(
        stream_route_for_enum(MSG_SELECT_PLAYER),
        Some(StreamRoute::ObjectGuaranteed)
    );
    assert_eq!(
        stream_route_for_enum(MSG_DELETE_OBJECT),
        Some(StreamRoute::ObjectGuaranteed)
    );
    assert_eq!(
        stream_route_for_enum(MSG_CREATE_VEHICLE),
        Some(StreamRoute::ObjectGuaranteed)
    );
    assert_eq!(
        stream_route_for_enum(MSG_UPDATE_VEHICLE),
        Some(StreamRoute::Update0)
    );
    assert_eq!(
        stream_route_for_enum(MSG_UPDATE_POSITION_VEHICLE),
        Some(StreamRoute::UpdatePosition1)
    );
    assert_eq!(
        stream_route_for_enum(MSG_BACKTRACKING_STATE_VEHICLE),
        Some(StreamRoute::Backtracking5)
    );
    assert_eq!(
        stream_route_for_enum(MSG_CREATE_DAYZ_PLAYER),
        Some(StreamRoute::ObjectGuaranteed)
    );
    assert_eq!(
        stream_route_for_enum(MSG_UPDATE_DAYZ_PLAYER),
        Some(StreamRoute::Volatile3)
    );
    assert_eq!(
        stream_route_for_enum(MSG_BACKTRACKING_STATE_DAYZ_PLAYER),
        Some(StreamRoute::Backtracking5)
    );
    assert_eq!(
        stream_route_for_enum(MSG_INTERACT_BUILDING),
        Some(StreamRoute::Update0)
    );
    assert_eq!(
        stream_route_for_enum(MSG_SCRIPT_RPC),
        Some(StreamRoute::ControlGuaranteed)
    );
    assert_eq!(
        stream_route_for_enum(MSG_INVENTORY_COMMAND),
        Some(StreamRoute::ControlGuaranteed)
    );
    assert_eq!(
        stream_route_for_enum(MSG_ASK_FOR_HIVE_UPDATE),
        Some(StreamRoute::ControlGuaranteed)
    );
    assert_eq!(
        stream_route_for_enum(MSG_ASK_FOR_HIVE_UPDATE_RESPONSE),
        Some(StreamRoute::ControlGuaranteed)
    );
    assert_eq!(
        stream_route_for_enum(MSG_REQUEST_RESPAWN),
        Some(StreamRoute::ObjectGuaranteed)
    );
    assert_eq!(
        stream_route_for_enum(MSG_LOGOUT_REQUEST),
        Some(StreamRoute::ObjectGuaranteed)
    );
    assert_eq!(
        stream_route_for_enum(MSG_LOGOUT_RESPONSE),
        Some(StreamRoute::ObjectGuaranteed)
    );

    let identity_mat = [1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0];

    // Exact byte-for-byte check of ENTITY_SPAWN_EXACT_SPEC.md §5.2 + AABB_OVERFLOW_ROOT_CAUSE.md v2:
    // bitmask [0xB0, 0xF1, 0x08], objectId=2, pos=[6500, 300, 2500], identity matrix (00 00 00 40 00 00 00 00 01 01),
    // list=0, type="\x00SurvivorM_Mirek\x00", shape="\x00", createLocation (16B GROUND bitstream), initialState (169B / 1352-bit player_main.agr MSB bitstream).
    let minimal_player = CreateDayZPlayerMsg::minimal_spawn(
        2,
        [6500.0, 300.0, 2500.0],
        identity_mat,
        "SurvivorM_Mirek",
    );
    assert_eq!(minimal_player.presence_mask_bytes(), vec![0xB0, 0xF1, 0x08]);
    let minimal_framed = ReplicationMessage::CreateDayZPlayer(minimal_player.clone())
        .encode_framed()
        .unwrap();
    assert!(
        minimal_framed.len() < 1512,
        "minimal CreateDayZPlayer frame ({}) must fit under 1512B MTU cap",
        minimal_framed.len()
    );
    let expected_loc = encode_ground_create_location([6500.0, 300.0, 2500.0], [0.0, 0.0, 0.0, 1.0]);
    assert_eq!(expected_loc.len(), 16);
    let expected_init = encode_dayz_player_initial_state([6500.0, 300.0, 2500.0], [0.0, 0.0, 0.0, 1.0]);
    assert_eq!(expected_init.len(), DEFAULT_DAYZ_PLAYER_INITIAL_STATE_BYTES);
    let mut expected_bytes = vec![52u8, 0xB0, 0xF1, 0x08, 0x02];
    expected_bytes.extend_from_slice(&6500.0f32.to_le_bytes());
    expected_bytes.extend_from_slice(&300.0f32.to_le_bytes());
    expected_bytes.extend_from_slice(&2500.0f32.to_le_bytes());
    expected_bytes.extend_from_slice(&[0x00, 0x00, 0x00, 0x40, 0x00, 0x00, 0x00, 0x00, 0x01, 0x01]);
    expected_bytes.push(0x00); // list = 0
    expected_bytes.push(0x00); // unpooled type string
    expected_bytes.extend_from_slice(b"SurvivorM_Mirek\0");
    expected_bytes.push(0x00); // empty shape ""
    expected_bytes.push(16); // createLocation byte len (ULEB128)
    expected_bytes.extend_from_slice(&expected_loc);
    write_uleb128_u64(
        &mut expected_bytes,
        DEFAULT_DAYZ_PLAYER_INITIAL_STATE_BYTES as u64,
    ); // ULEB128(169) = [0xA9, 0x01]
    expected_bytes.extend_from_slice(&expected_init);
    assert_eq!(minimal_framed, expected_bytes);
    assert_eq!(
        ReplicationMessage::decode_framed(&minimal_framed).unwrap(),
        ReplicationMessage::CreateDayZPlayer(minimal_player)
    );

    let all_msgs = vec![
        ReplicationMessage::AskForHiveUpdate(AskForHiveUpdateMsg { update_type: 1 }),
        ReplicationMessage::AskForHiveUpdateResponse(AskForHiveUpdateResponseMsg {
            bin_data: vec![0x01, 0x02, 0x03],
        }),
        ReplicationMessage::UpdateNetworkInputActions(UpdateNetworkInputActionsMsg {
            input_data: NetworkInputData {
                frame_or_timestamp: 4200,
                chunks: vec![NetworkInputChunk {
                    chunk_id: 1,
                    bit_001: Some(vec![InputU8Sample::from_unit_f32(10, 0.5)]),
                    bit_002: Some(vec![InputU8Sample { id: 11, value_q: 254 }]),
                    bit_004: Some(vec![InputU8Sample { id: 12, value_q: 0 }]),
                    bit_040: Some(vec![InputU8Sample { id: 13, value_q: 64 }]),
                    bit_080: Some(vec![InputU8Sample { id: 14, value_q: 128 }]),
                    bit_200: Some(vec![InputU8Sample { id: 15, value_q: 200 }]),
                    bit_100: Some(vec![InputU8Sample { id: 16, value_q: 33 }]),
                    bit_008: Some(vec![InputI16Sample::from_f32(20, -1.5)]),
                    bit_010: Some(vec![vec![1, 2, 3]]),
                    bit_020: Some(vec![(99, vec![4, 5])]),
                    bit_400: Some([1.0, 2.0, 3.0]),
                    bit_800: Some([0.0, 1.0, 0.0]),
                    bit_1000: Some([-1.0, 0.0, 1.0]),
                    bit_2000: Some(Some(0x1234_5678)),
                    bit_4000: Some(InputBit4000 {
                        flags: 0x05,
                        payload: Some(InputBit4000Payload {
                            scalar: 0.75,
                            vec0: [1.0, 2.0, 3.0],
                            vec1: [4.0, 5.0, 6.0],
                            vec2: [7.0, 8.0, 9.0],
                            vec3: [0.0, 1.0, 0.0],
                            obj_mask: 0x15,
                            obj0: Some(101),
                            obj1: Some(202),
                            obj2: Some(303),
                        }),
                    }),
                }],
            },
            latest_move: vec![0x10, 0x20, 0x30],
        }),
        ReplicationMessage::SelectPlayer(SelectPlayerMsg { id: 2 }),
        ReplicationMessage::DeleteObject(DeleteObjectMsg { id: 88 }),
        ReplicationMessage::CreateVehicle(CreateVehicleMsg {
            object_id: 10,
            is_static_creation: Some(false),
            is_destroyed: Some(false),
            is_custom_primary: Some(true),
            creation_shape: Some("dz/vehicles/wheeled/offroadhatchback.p3d".to_owned()),
            creation_position: Some([6500.0, 12.5, 2400.0]),
            creation_orientation: Some(identity_mat),
            creation_scale: Some(1.0),
            list: Some(0),
            last_list: Some(0),
            simulation_is_disabled: Some(false),
            move_out_state: Some(0),
            entity_type: Some("OffroadHatchback".to_owned()),
            shape: Some(String::new()),
            create_location: Some(vec![1, 2]),
            animations: Some(vec![0.0, 1.0, 0.25]),
            scale: Some(1.0),
        }),
        ReplicationMessage::UpdateVehicle(UpdateVehicleMsg {
            object_id: 10,
            is_destroyed: Some(false),
            global_health_level: Some(1),
            zone_health_levels: Some(vec![(0, 100), (1, 80)]),
            entity_hier_parent: Some(0),
            entity_hier_pivot: Some(-1),
            entity_hier_position_only: Some(false),
            simulation_is_disabled: Some(false),
            simulation_can_be_disabled: Some(true),
            animations: Some(vec![0.5]),
        }),
        ReplicationMessage::UpdatePositionVehicle(UpdatePositionVehicleMsg {
            object_id: 10,
            delta_t: Some(0.5),
            position: Some([6501.0, 12.5, 2401.0]),
            orientation: Some(identity_mat),
            pos_flags: Some(1),
        }),
        ReplicationMessage::BacktrackingStateVehicle(BacktrackingStateVehicleMsg {
            object_id: 10,
            input_timestamp: 512,
            position: [6502.0, 12.5, 2402.0],
            orientation: identity_mat,
            linear_velocity: [5.0, 0.0, 0.0],
            angular_velocity: [0.0, 0.1, 0.0],
        }),
        ReplicationMessage::CreateDayZPlayer(CreateDayZPlayerMsg {
            vehicle: CreateVehicleMsg {
                object_id: 77,
                creation_position: Some([6063.0, 6.0, 1931.0]),
                creation_orientation: Some(identity_mat),
                list: Some(0),
                entity_type: Some("SurvivorM_Mirek".to_owned()),
                shape: Some(String::new()),
                ..Default::default()
            },
            script_synchronization: Some(vec![0xAA]),
            initial_state: Some(vec![0xBB]),
            full_name: Some("Survivor".to_owned()),
            face: Some("SurvivorM_Mirek".to_owned()),
            fsm_state_id: Some(-3),
        }),
        ReplicationMessage::UpdateDayZPlayer(UpdateDayZPlayerMsg {
            object_id: 77,
            update_state: Some(vec![1, 2, 3]),
            input_for_remotes: Some(vec![4, 5]),
        }),
        ReplicationMessage::BacktrackingStateDayZPlayer(BacktrackingStateDayZPlayerMsg {
            object_id: 77,
            input_timestamp: 1020,
            position: [6062.0, 6.0, 1930.0],
            orientation: identity_mat,
            heading: 0.7,
            stance: -1,
        }),
        ReplicationMessage::InteractBuilding(InteractBuildingMsg {
            building: 5001,
            door: -2,
        }),
        ReplicationMessage::ScriptRPC(ScriptRpcMsg {
            rpc_type: -42,
            rpc_target: 9001,
            rpc_params: vec![0xDE, 0xAD, 0xBE, 0xEF],
        }),
        ReplicationMessage::InventoryCommand(InventoryCommandMsg {
            object: 77,
            buff: vec![1, 0, 2, 3],
        }),
        ReplicationMessage::RequestRespawn,
        ReplicationMessage::LogoutRequest(LogoutRequestMsg { logout_type: 1 }),
        ReplicationMessage::LogoutResponse(LogoutResponseMsg { time: 15 }),
    ];

    for msg in &all_msgs {
        let single = encode_message_packet(std::slice::from_ref(msg)).unwrap();
        let dec = ReplicationMessage::decode_framed(&single).unwrap();
        assert_eq!(&dec, msg);
        let via_packet = decode_message_packet(&single).unwrap();
        assert_eq!(via_packet, vec![msg.clone()]);
    }

    // Batch mode (`enum=3 Messages`) roundtrip
    let batch = encode_message_packet(&all_msgs).unwrap();
    assert_eq!(batch[0], 3);
    let dec_batch = decode_message_packet(&batch).unwrap();
    assert_eq!(dec_batch, all_msgs);
}

#[test]
fn ground_create_location_msb_bitstream_and_quat_roundtrip() {
    // Helper to extract N MSB-first bits from a byte slice
    fn read_msb(bytes: &[u8], start_bit: usize, count: usize) -> u32 {
        let mut val = 0u32;
        for b in start_bit..start_bit + count {
            let bit = (bytes[b / 8] >> (7 - (b % 8))) & 1;
            val = (val << 1) | u32::from(bit);
        }
        val
    }

    // 1. yaw = 0.0 -> quat = [0, 0, 0, 1], largest_idx = 3
    let pos0 = [6512.75f32, 123.5f32, 2401.25f32];
    let q0 = quat_from_yaw(0.0);
    assert_eq!(q0, [0.0, 0.0, 0.0, 1.0]);
    assert_eq!(
        quat_from_matrix3(&[1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0]),
        [0.0, 0.0, 0.0, 1.0]
    );
    let loc0 = encode_ground_create_location(pos0, q0);
    assert_eq!(loc0.len(), 16);
    assert_ne!(loc0[0] & 0x80, 0);
    assert_eq!(loc0[15] & 0x03, 0);

    // Verify 1-bit MSB shift across byte 0 boundary:
    // pos0[0].to_le_bytes()[0] top 7 bits sit in loc0[0] bits 6..0, LSB sits in loc0[1] bit 7.
    let x_b0 = pos0[0].to_le_bytes()[0];
    assert_eq!(loc0[0], 0x80 | (x_b0 >> 1));
    assert_eq!(loc0[1] >> 7, x_b0 & 1);
    assert_eq!(read_msb(&loc0, 97, 2), 3); // largest_idx == 3

    let (dec_pos0, dec_q0) = decode_ground_create_location(&loc0).unwrap();
    assert_eq!(dec_pos0, pos0);
    for i in 0..4 {
        assert!((dec_q0[i] - q0[i]).abs() < 0.002, "q0[{i}]={}", dec_q0[i]);
    }

    // 2. yaw = 1.25 -> non-trivial rotation, verify quat_from_matrix3 parity + bitstream
    let yaw = 1.25f32;
    let q1 = quat_from_yaw(yaw);
    let (sy, cy) = yaw.sin_cos();
    let mat1 = [cy, 0.0, -sy, 0.0, 1.0, 0.0, sy, 0.0, cy];
    let qm1 = quat_from_matrix3(&mat1);
    for i in 0..4 {
        assert!((qm1[i] - q1[i]).abs() < 1e-5, "qm1[{i}]={} vs {}", qm1[i], q1[i]);
    }
    let pos1 = [1345.125f32, 42.0f32, 11890.5f32];
    let loc1 = encode_ground_create_location(pos1, q1);
    assert_eq!(loc1.len(), 16);
    assert_ne!(loc1[0] & 0x80, 0);
    assert_eq!(read_msb(&loc1, 97, 2), 3); // cos(0.625)=0.811 > sin(0.625)=0.585 -> idx 3
    let (dec_pos1, dec_q1) = decode_ground_create_location(&loc1).unwrap();
    assert_eq!(dec_pos1, pos1);
    for i in 0..4 {
        assert!((dec_q1[i] - q1[i]).abs() < 0.003, "q1[{i}]={} vs {}", dec_q1[i], q1[i]);
    }
    assert_eq!(encode_ground_create_location_array(pos1, q1), loc1.as_slice());
    let mut scratch = Vec::new();
    encode_ground_create_location_into(pos1, q1, &mut scratch);
    assert_eq!(scratch, loc1);

    // 3. Verify rotated quaternion [0.5, 0.5, 0.5, 0.5] matches [-1.0, +1.0]/511.0 without NaN
    let q_rot = [0.5f32, 0.5, 0.5, 0.5];
    let loc_rot = encode_ground_create_location(pos1, q_rot);
    // 0.5 * 0.5 + 0.5 = 0.75 -> (0.75 * 511).round() = 383 -> 383 * (2/511) - 1 = 0.4990215 -> non-NaN!
    assert_eq!(read_msb(&loc_rot, 99, 9), 383);
    let (_, dec_q_rot) = decode_ground_create_location(&loc_rot).unwrap();
    for (i, &c) in dec_q_rot.iter().enumerate() {
        assert!(c.is_finite() && (c - 0.5).abs() < 0.005, "dec_q_rot[{i}]={c}");
    }

    // 4. Verify Human::initialState 169B MSB bitstream layout (144 zero header + 958-bit player_main.agr + 6 zeros + pos@1108 + unit quat + 19 zeros + bit 1351=1)
    let init = encode_dayz_player_initial_state(pos1, q1);
    assert_eq!(init.len(), 169);
    assert_eq!(&init[..58], &[0u8; 58]);
    assert_eq!(&init[58..=66], &[0x03, 0x37, 0x33, 0x30, 0xFB, 0x37, 0x33, 0x30, 0xF8]);
    assert_eq!(init[82], 0x01);
    assert_eq!(init[104], 0x40);
    assert_eq!(&init[119..=121], &[0x40, 0x1F, 0x80]);
    assert_eq!(init[138] & 0xF0, 0);
    assert_eq!(init[166] & 0x0F, 0);
    assert_eq!(&init[167..], &[0x00, 0x01]);
    let (dec_init_pos, dec_init_q) = decode_dayz_player_initial_state(&init).unwrap();
    assert_eq!(dec_init_pos, pos1);
    for (i, (&got, &want)) in dec_init_q.iter().zip(q1.iter()).enumerate() {
        assert!((got - want).abs() < 1e-6, "init_q[{i}]={got} vs {want}");
    }
    // Zero/invalid fallback must emit identity [0, 0, 0, 1] rather than [0, 0, 0, 0]
    let (_, fallback_q) = decode_dayz_player_initial_state(
        &encode_dayz_player_initial_state([10.0, 20.0, 30.0], [0.0, 0.0, 0.0, 0.0]),
    )
    .unwrap();
    assert_eq!(fallback_q, [0.0, 0.0, 0.0, 1.0]);

    // 5. Cross-check encode_dayz_player_initial_state against explicit bit-by-bit MSB packing
    //    of 144 header zero bits + all 44 player_main.agr variables (958 bits) + 6 zeros + pos + quat + 20 zeros.
    struct BitRef(Vec<u8>, usize);
    impl BitRef {
        fn push_bits(&mut self, val: u32, n: usize) {
            for shift in (0..n).rev() {
                let idx = self.1 / 8;
                let bit = 7 - (self.1 % 8);
                if idx == self.0.len() {
                    self.0.push(0);
                }
                if ((val >> shift) & 1) != 0 {
                    self.0[idx] |= 1u8 << bit;
                }
                self.1 += 1;
            }
        }
        fn push_f32_le_msb(&mut self, v: f32) {
            for b in v.to_le_bytes() {
                self.push_bits(u32::from(b), 8);
            }
        }
    }
    let mut r = BitRef(Vec::new(), 0);
    for _ in 0..144 {
        r.push_bits(0, 1);
    }
    r.push_f32_le_msb(0.0); // 0: MovementSpeed
    r.push_f32_le_msb(0.0); // 1: MovementDirection
    r.push_bits(0, 2); // 2: Stance
    r.push_f32_le_msb(0.0); // 3: TurnAmount
    r.push_bits(0, 1); // 4: Look
    r.push_f32_le_msb(0.0); // 5: LookDirY
    r.push_f32_le_msb(0.0); // 6: LookDirX
    r.push_f32_le_msb(0.0); // 7: Injured
    r.push_f32_le_msb(0.0); // 8: Exhaustion
    r.push_bits(0, 1); // 9: Raised
    r.push_bits(0, 1); // 10: ADS
    r.push_bits(0, 1); // 11: MeleeBlock
    r.push_f32_le_msb(0.0); // 12: AimY
    r.push_f32_le_msb(0.0); // 13: AimX
    r.push_f32_le_msb(0.0); // 14: AimIKX
    r.push_f32_le_msb(0.4); // 15: RaiseTime
    r.push_f32_le_msb(0.4); // 16: LowerTime
    r.push_f32_le_msb(0.0); // 17: LeanForward
    r.push_f32_le_msb(0.0); // 18: Lean
    r.push_f32_le_msb(0.0); // 19: WaterLevel
    r.push_f32_le_msb(0.0); // 20: DamageDirection
    r.push_bits(2, 3); // 21: LadderMovement (0 - (-2) = 2)
    r.push_bits(0, 4); // 22: VehicleType (-1 - (-1) = 0)
    r.push_f32_le_msb(0.0); // 23: VehicleSteering
    r.push_f32_le_msb(0.0); // 24: VehicleThrottle
    r.push_f32_le_msb(0.0); // 25: VehicleClutch
    r.push_bits(0, 1); // 26: VehicleBrake
    r.push_f32_le_msb(0.0); // 27: VehicleAccelerationFB
    r.push_f32_le_msb(0.0); // 28: VehicleAccelerationLR
    r.push_bits(1, 4); // 29: WeaponType (default 1)
    r.push_f32_le_msb(0.0); // 30: MovementAngleX
    r.push_bits(0, 3); // 31: WeaponChamberType
    r.push_bits(0, 3); // 32: ArmIK
    r.push_bits(0, 1); // 33: Talking
    r.push_f32_le_msb(0.0); // 34: TestFloat
    r.push_f32_le_msb(0.0); // 35: ActionProgress
    r.push_f32_le_msb(1.0); // 36: ActionProgressEnd (default 1.0f)
    r.push_bits(0, 3); // 37: ActionState
    r.push_bits(0, 1); // 38: ThrowingOnBack
    r.push_f32_le_msb(0.0); // 39: ObstructionFloat
    r.push_f32_le_msb(0.0); // 40: VehicleSpeed
    r.push_f32_le_msb(0.0); // 41: VehicleLean
    r.push_bits(0, 1); // 42: VehicleWalking
    r.push_f32_le_msb(0.0); // 43: VehicleSuspension
    assert_eq!(r.1, 1102);
    r.push_bits(0, 6); // 0x140B0D020 6 tail flag bits
    assert_eq!(r.1, 1108);
    let chk_pos = [13053.76f32, 6.19, 8321.83];
    let chk_q = [0.0f32, 0.0, 0.0, 1.0];
    for coord in chk_pos {
        r.push_f32_le_msb(coord);
    }
    for comp in chk_q {
        r.push_f32_le_msb(comp);
    }
    r.push_bits(0, 19);
    r.push_bits(1, 1); // bit 1351: EnableAutoAnimInstUpdateOnHandsChange = true
    assert_eq!(r.1, 1352);
    assert_eq!(r.0.len(), 169);
    assert_eq!(encode_dayz_player_initial_state(chk_pos, chk_q), r.0);
}

#[test]
fn zero_alloc_codec_helpers_and_children_hierarchy_bfs() {
    // 1. write_presence_mask_u64 / read_presence_mask_u64 parity for 0, bit 63, and trailing overflow checks
    let mut buf = Vec::new();
    write_presence_mask_u64(&mut buf, 0, 0);
    assert!(buf.is_empty());
    let mut rd = WireReader::new(&[0x01]);
    assert_eq!(read_presence_mask_u64(&mut rd, 0).unwrap(), 0);
    assert_eq!(rd.read_u8().unwrap(), 1, "no mask precedes the mandatory field");

    buf.clear();
    let high_mask = (1u64 << 63) | 0x05;
    write_presence_mask_u64(&mut buf, high_mask, 64);
    assert_eq!(buf.len(), 10);
    assert_eq!(read_presence_mask_u64(&mut WireReader::new(&buf), 64).unwrap(), high_mask);

    // 2. encode_framed_into and encode_message_packet_into append cleanly into reused buffers
    let msg1 = ReplicationMessage::SelectPlayer(SelectPlayerMsg { id: 77 });
    let msg2 = ReplicationMessage::DeleteObject(DeleteObjectMsg { id: 88 });
    let mut reused = Vec::new();
    msg1.encode_framed_into(&mut reused).unwrap();
    assert_eq!(reused, msg1.encode_framed().unwrap());
    reused.clear();
    encode_message_packet_into(&[msg1.clone(), msg2.clone()], &mut reused).unwrap();
    assert_eq!(reused, encode_message_packet(&[msg1, msg2]).unwrap());

    // 3. EntityRegistry children_of + deep attachment hierarchy BFS + purge cleanup
    let mut reg = EntityRegistry::new();
    let mut grid = SpatialGrid::default();
    let root = reg
        .create_object(
            7,
            NetworkObjectSpec {
                kind: EntityKind::DayZPlayer,
                position: [500.0, 0.0, 500.0],
                ..Default::default()
            },
            0,
        )
        .unwrap()
        .net_id;
    grid.upsert(root, [500.0, 0.0, 500.0]).unwrap();

    // Build chain of length 15 edges (16 nodes total: depth 0..=15) plus a 16th-edge child (depth 16)
    let mut parent = root;
    let mut chain = vec![root];
    for depth in 1..=16 {
        let child = reg
            .create_object(
                7,
                NetworkObjectSpec {
                    kind: EntityKind::Item,
                    parent_net_id: Some(parent),
                    position: [5000.0 + depth as f32, 0.0, 5000.0],
                    ..Default::default()
                },
                0,
            )
            .unwrap()
            .net_id;
        assert_eq!(reg.children_of(parent), &[child]);
        grid.upsert(child, [5000.0 + depth as f32, 0.0, 5000.0]).unwrap();
        chain.push(child);
        parent = child;
    }

    let mut bubble = ClientBubble::with_default_radius(1);
    let outcome = bubble
        .tick_sync([500.0, 0.0, 500.0], 0.0, &reg, Some(&grid), true)
        .unwrap();
    // Depth 0..=15 (16 nodes) enter; depth 16 exceeds MAX_HIERARCHY_DEPTH (= 16)
    assert_eq!(outcome.entered.len(), 16);
    assert!(outcome.entered.contains(&chain[15]));
    assert!(!outcome.entered.contains(&chain[16]));

    let deep_leaf = chain[16];
    let deep_parent = chain[15];
    reg.delete_by_net_id(3, deep_leaf).unwrap();
    assert!(reg.purge_deleted(deep_leaf).is_some());
    assert!(reg.children_of(deep_parent).is_empty());
}

#[test]
fn non_ground_create_locations_update_state_action_hashes_and_serializer_roundtrip() {
    // 1. All 4 non-ground EntityAI::createLocation bitstreams (exact .423 §4 lengths + bit layouts)
    let att_bytes = encode_attachment_create_location(0x0102_0304_0506_0708, -7);
    assert_eq!(att_bytes.len(), 13);
    assert_eq!(att_bytes[0] >> 4, 0b0000); // bit 0=0, loc_code-2 = 0
    assert_eq!(att_bytes[12] & 0x0F, 0); // 100 bits -> 4 zero LSBs
    assert_eq!(
        decode_create_location(&att_bytes).unwrap(),
        CreateLocation::Attachment {
            parent_net_id: 0x0102_0304_0506_0708,
            slot_id: -7,
        }
    );

    let cargo_bytes = encode_cargo_create_location(42, 1, 12, 99, true);
    assert_eq!(cargo_bytes.len(), 11);
    assert_eq!(cargo_bytes[0] >> 4, 0b0001); // bit 0=0, loc_code-2 = 1
    assert_eq!(cargo_bytes[10] & 0x03, 0); // 86 bits -> 2 zero LSBs
    assert_eq!(
        decode_create_location(&cargo_bytes).unwrap(),
        CreateLocation::Cargo {
            parent_net_id: 42,
            cargo_idx: 1,
            row: 12,
            col: 99,
            flip: true,
        }
    );

    let hands_bytes = encode_hands_create_location(77);
    assert_eq!(hands_bytes.len(), 9);
    assert_eq!(hands_bytes[0] >> 4, 0b0010); // bit 0=0, loc_code-2 = 2
    assert_eq!(hands_bytes[8] & 0x0F, 0); // 68 bits -> 4 zero LSBs
    assert_eq!(
        decode_create_location(&hands_bytes).unwrap(),
        CreateLocation::Hands { parent_net_id: 77 }
    );

    let proxy_bytes = encode_proxy_cargo_create_location(999, 63, 7, 128, false);
    assert_eq!(proxy_bytes.len(), 12);
    assert_eq!(proxy_bytes[0] >> 4, 0b0011); // bit 0=0, loc_code-2 = 3
    assert_eq!(proxy_bytes[11] & 0x0F, 0); // 92 bits -> 4 zero LSBs
    assert_eq!(
        decode_create_location(&proxy_bytes).unwrap(),
        CreateLocation::ProxyCargo {
            parent_net_id: 999,
            cargo_idx: 63,
            row: 7,
            col: 128,
            flip: false,
        }
    );
    let g_loc = CreateLocation::Ground {
        position: [1.0, 2.0, 3.0],
        quat: [0.0, 0.0, 0.0, 1.0],
    };
    assert_eq!(encode_create_location(&g_loc).len(), 16);

    // 2. Human::updateState (138 bits = 18 bytes, skip i8=-1 at bit 124..132)
    let u_pos = [6501.5, 102.25, 2499.75];
    let u_quat = quat_from_yaw(0.75);
    let u_state = encode_dayz_player_update_state(u_pos, u_quat);
    assert_eq!(u_state.len(), 18);
    let (dec_u_pos, dec_u_q) = decode_dayz_player_update_state(&u_state).unwrap();
    assert_eq!(dec_u_pos, u_pos);
    for (i, (&got, &want)) in dec_u_q.iter().zip(u_quat.iter()).enumerate() {
        assert!((got - want).abs() < 0.02, "u_q[{i}]={got} vs {want}");
    }

    // 3. Action hashes (DayZ_x64.exe!0x140AC4690)
    assert_eq!(UA_MOVE_FORWARD, 0x0219_7A7E);
    assert_eq!(UA_MOVE_BACK, 0x2CE1_A50A);
    assert_eq!(UA_MOVE_LEFT, 0x2CE9_7588);
    assert_eq!(UA_MOVE_RIGHT, 0x7E6C_ADD3);
    assert_eq!(UA_TURBO, 0x82F6_1202);
    assert_eq!(UA_STANCE, 0xE945_01AC);
    assert_eq!(UA_STAND, 0x82D8_59FC);
    assert_eq!(UA_CROUCH, 0xA6F5_1A02);
    assert_eq!(UA_PRONE, 0x8281_4E4E);
    assert_eq!(UA_AIM_UP, 0x80CD_59C6);
    assert_eq!(UA_AIM_DOWN, 0xCA17_FC71);
    assert_eq!(UA_AIM_LEFT, 0xCA1D_F370);
    assert_eq!(UA_AIM_RIGHT, 0x3702_E05B);
    assert_eq!(hash37_lower("uamoveforward"), UA_MOVE_FORWARD);

    // 4. ParamsWriter / ParamsReader (Serializer tags §5.2)
    let mut pw = ParamsWriter::new();
    pw.write_uint(7);
    pw.write_uint(200);
    pw.write_uint(40_000);
    pw.write_uint(100_000);
    pw.write_bool(true);
    pw.write_bool(false);
    pw.write_float(0.0).unwrap();
    pw.write_float(0.5).unwrap();
    pw.write_float(-0.5).unwrap();
    pw.write_float(42.5).unwrap();
    pw.write_u16(0xBEEF);
    pw.write_int(-5);
    pw.write_int(-100);
    pw.write_int(-20_000);
    pw.write_int(1_000_000);
    pw.write_count(3);
    pw.write_count(200);
    pw.write_count(5000);
    pw.write_count(70_000);
    pw.write_string("InventoryMove");
    pw.write_bytes(&[0xDE; 40]);
    pw.write_vec3([0.0, -1.0, 0.0]).unwrap();
    pw.write_vec3([12.5, -3.25, 8.0]).unwrap();

    let mut pr = ParamsReader::new(pw.as_bytes());
    assert_eq!(pr.read_uint().unwrap(), 7);
    assert_eq!(pr.read_uint().unwrap(), 200);
    assert_eq!(pr.read_uint().unwrap(), 40_000);
    assert_eq!(pr.read_uint().unwrap(), 100_000);
    assert!(pr.read_bool().unwrap());
    assert!(!pr.read_bool().unwrap());
    assert_eq!(pr.read_float().unwrap(), 0.0);
    assert!((pr.read_float().unwrap() - 0.5).abs() < 1e-4);
    assert!((pr.read_float().unwrap() - (-0.5)).abs() < 1e-4);
    assert_eq!(pr.read_float().unwrap(), 42.5);
    assert_eq!(pr.read_u16().unwrap(), 0xBEEF);
    assert_eq!(pr.read_int().unwrap(), -5);
    assert_eq!(pr.read_int().unwrap(), -100);
    assert_eq!(pr.read_int().unwrap(), -20_000);
    assert_eq!(pr.read_int().unwrap(), 1_000_000);
    assert_eq!(pr.read_count().unwrap(), 3);
    assert_eq!(pr.read_count().unwrap(), 200);
    assert_eq!(pr.read_count().unwrap(), 5000);
    assert_eq!(pr.read_count().unwrap(), 70_000);
    assert_eq!(pr.read_string().unwrap(), "InventoryMove");
    assert_eq!(pr.read_bytes().unwrap(), &[0xDE; 40]);
    let u_vec = pr.read_vec3().unwrap();
    assert!((u_vec[1] + 1.0).abs() < 1e-4);
    assert_eq!(pr.read_vec3().unwrap(), [12.5, -3.25, 8.0]);
    assert!(pr.is_empty());
}

#[test]
fn mtu_message_coalescer_splits_batches_and_roundtrips_cleanly() {
    assert_eq!(
        coalesce_messages_into_mtu_batches(&[], 1200).unwrap(),
        Vec::<Vec<u8>>::new()
    );
    assert_eq!(
        coalesce_messages_into_mtu_batches(&[ReplicationMessage::RequestRespawn], 0),
        Err(WireError::InvalidCount(0))
    );

    // 10 UpdatePositionVehicle messages (~28B each) coalesced under a 90B cap -> <= 90B each, lossless order.
    let msgs: Vec<ReplicationMessage> = (10..20)
        .map(|oid| {
            ReplicationMessage::UpdatePositionVehicle(UpdatePositionVehicleMsg {
                object_id: oid,
                delta_t: Some(0.5),
                position: Some([100.0 + oid as f32, 10.0, 200.0]),
                orientation: Some([1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0]),
                pos_flags: Some(1),
            })
        })
        .collect();
    let packets = coalesce_messages_into_mtu_batches(&msgs, 90).unwrap();
    assert!(packets.len() >= 3 && packets.len() < msgs.len());
    assert!(packets.iter().all(|p| p.len() <= 90));

    let mut decoded = Vec::new();
    for pkt in &packets {
        decoded.extend(decode_message_packet(pkt).unwrap());
    }
    assert_eq!(decoded, msgs);

    // Coalescing pre-framed packets matches message coalescing byte-for-byte.
    let framed: Vec<Vec<u8>> = msgs.iter().map(|m| m.encode_framed().unwrap()).collect();
    assert_eq!(
        coalesce_framed_packets_into_mtu_batches(&framed, 90).unwrap(),
        packets
    );

    // Single oversized message exceeds cap -> passed through intact without failing.
    let big = ReplicationMessage::CreateDayZPlayer(CreateDayZPlayerMsg::minimal_spawn(
        99,
        [1.0, 2.0, 3.0],
        [1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0],
        "SurvivorM_Mirek",
    ));
    let big_pkts = coalesce_messages_into_mtu_batches(std::slice::from_ref(&big), 40).unwrap();
    assert_eq!(big_pkts.len(), 1);
    assert_eq!(decode_message_packet(&big_pkts[0]).unwrap(), vec![big]);
}

#[test]
fn mission_server_time_weather_and_messages_batch_roundtrips_and_routing() {
    assert_eq!(RELIABLE_COALESCE_MTU_BYTES, 1300);
    assert_eq!(UNRELIABLE_COALESCE_MTU_BYTES, 256);
    assert_eq!(OVERSIZE_RELIABLE_PROMOTE_BYTES, 1348);

    assert_eq!(
        stream_route_for_enum(MSG_MISSION_HEADER),
        Some(StreamRoute::ObjectGuaranteed)
    );
    for id in [
        MSG_MISSION_PARAMS,
        MSG_SERVER_TIME,
        MSG_WEATHER_INIT,
        MSG_WEATHER_UPDATE,
        MSG_WEATHER_WIND,
        MSG_WEATHER_STORM,
        MSG_WEATHER_PROPERTY,
        MSG_WEATHER_PROPERTY_INIT,
    ] {
        assert_eq!(
            stream_route_for_enum(id),
            Some(StreamRoute::ControlGuaranteed),
            "route mismatch for msg {id}"
        );
    }

    let prop_overcast = WeatherPropertyInitMsg {
        actual: 0.25,
        min: 0.0,
        max: 1.0,
        forecast: 0.5,
        forecast_min_delta: 0.05,
        forecast_max_delta: 0.4,
        time_min_delta: 60.0,
        time_max_delta: 600.0,
        time_next_change: 180.0,
        time_duration: 120.0,
        threshold_min: 0.5,
        threshold_max: 1.0,
        threshold_time: 30.0,
    };

    let msgs = vec![
        ReplicationMessage::MissionHeader(MissionHeaderMsg {
            game_type: "Coop".to_owned(),
            island: "chernarusplus".to_owned(),
            name: "DayZ ChernarusPlus".to_owned(),
            description: "Beta Dedicated".to_owned(),
            file_name: "dayzOffline.chernarusplus".to_owned(),
            file_dir: "mpmissions\\dayzOffline.chernarusplus".to_owned(),
            file_size_l: 4096,
            file_size_h: 0,
            file_crc: 0xDEAD_BEEF,
            create_players: true,
            disabled_ai: false,
            update_only: false,
            add_ons: vec!["DZ_Data".to_owned(), "DZ_Worlds_Chernarusplus".to_owned()],
            estimated_end_time: 900,
            force_camera_type: 0,
            disable_crosshair: 0,
            enabled_mouse_and_keyboard: 1,
            environment_time_mul: 4.0,
            environment_night_time_mul: 8.0,
            random_seed: 12345,
            default_visibility: 3000.0,
            default_object_view_distance: 2000.0,
            ping_warning: 200,
            ping_critical: 400,
            server_fps_warning: 15.0,
            maximum_client_inputs: 10,
            enable_new_car_networking: true,
            enable_ragdolls: 1,
            logout_after_cancel_timeout: 15,
        }),
        ReplicationMessage::MissionParams(MissionParamsMsg {
            param1: 1.0,
            param2: 2.0,
            params_array: vec![0.5, 10.0],
            update_only: false,
        }),
        ReplicationMessage::ServerTime(ServerTimeMsg {
            time: 12_500,
            end_time: 0,
            time_content: vec![0xAA; 24],
            time_on_server: 500_000,
            simulation_timestamp: -1,
            water_time: 12.25,
            physics_timestamp: 42,
            initial: true,
        }),
        ReplicationMessage::WeatherInit(Box::new(WeatherInitMsg {
            player: 0,
            overcast: prop_overcast,
            weather_time: 42.5,
            storm_density: 0.7,
            storm_threshold: 0.8,
            lightning_timeout: 15.0,
            wind_fn_speed: 1.2,
            wind_fn_min: 0.1,
            wind_fn_max: 0.9,
            ..Default::default()
        })),
        ReplicationMessage::WeatherUpdate(WeatherUpdateMsg {
            phenomenon_type: 2,
            forecast: 0.65,
            next_change: 300.0,
            duration: 120.0,
        }),
        ReplicationMessage::WeatherWind(WeatherWindMsg {
            wind_fn_speed: 1.5,
            wind_fn_min: 0.2,
            wind_fn_max: 0.95,
        }),
        ReplicationMessage::WeatherStorm(WeatherStormMsg {
            storm_density: 0.8,
            storm_threshold: 0.6,
            lightning_timeout: 10.0,
        }),
        ReplicationMessage::WeatherProperty(WeatherPropertyMsg {
            phenomenon_type: 1,
            min: 0.0,
            max: 0.85,
            forecast_min_delta: 0.05,
            forecast_max_delta: 0.3,
            time_min_delta: 60.0,
            time_max_delta: 300.0,
            threshold_min: 0.2,
            threshold_max: 0.9,
            threshold_time: 45.0,
        }),
        ReplicationMessage::WeatherPropertyInit(prop_overcast),
    ];

    for msg in &msgs {
        let framed = msg.encode_framed().unwrap();
        let decoded = ReplicationMessage::decode_framed(&framed).unwrap();
        assert_eq!(decoded, *msg, "roundtrip mismatch for {}", msg.msg_type());
        assert_eq!(decode_message_packet(&framed).unwrap(), vec![msg.clone()]);
    }

    // Batch roundtrip via ReplicationMessage::MessagesBatch(3) + reject nested batching.
    let batch = ReplicationMessage::MessagesBatch(msgs.clone());
    let batch_framed = batch.encode_framed().unwrap();
    assert_eq!(ReplicationMessage::decode_framed(&batch_framed).unwrap(), batch);
    assert_eq!(decode_message_packet(&batch_framed).unwrap(), msgs);

    let nested = ReplicationMessage::MessagesBatch(vec![ReplicationMessage::MessagesBatch(vec![
        ReplicationMessage::RequestRespawn,
    ])]);
    assert_eq!(
        nested.encode_framed(),
        Err(WireError::UnsupportedFormat(3))
    );
    // Raw craft of enum=3 containing nested enum=3 must fail closed on decode too.
    assert_eq!(
        decode_message_packet(&[3, 1, 3, 0]),
        Err(WireError::UnsupportedFormat(3))
    );
    assert_eq!(
        ReplicationMessage::decode_framed(&[3, 1, 3, 0]),
        Err(WireError::UnsupportedFormat(3))
    );
}

#[test]
fn combat_damage_qstream_script_rpc_sync_juncture_and_destructed_roundtrips() {
    // 1. Raw QStreamWriter / QStreamReader primitives (no tagged type markers, no NUL on strings).
    let mut qw = QStreamWriter::new();
    qw.write_i32(-42);
    qw.write_u32(0x1234_5678);
    qw.write_bool(true);
    qw.write_f32(36.6);
    qw.write_vec3([1.0, 2.5, -3.25]);
    qw.write_string("You are bleeding");
    qw.write_object(0x0000_DEAD_BEEF_CAFE);
    qw.write_player_identity(77);
    qw.write_i32_array(&[10, -20, 30]);

    let qbytes = qw.into_bytes();
    let mut qr = QStreamReader::new(&qbytes);
    assert_eq!(qr.read_i32().unwrap(), -42);
    assert_eq!(qr.read_u32().unwrap(), 0x1234_5678);
    assert!(qr.read_bool().unwrap());
    assert!((qr.read_f32().unwrap() - 36.6).abs() < 1e-6);
    assert_eq!(qr.read_vec3().unwrap(), [1.0, 2.5, -3.25]);
    assert_eq!(qr.read_string().unwrap(), "You are bleeding");
    assert_eq!(qr.read_object().unwrap(), 0x0000_DEAD_BEEF_CAFE);
    assert_eq!(qr.read_player_identity().unwrap(), 77);
    assert_eq!(qr.read_i32_array().unwrap(), vec![10, -20, 30]);
    assert!(qr.is_empty());
    assert_eq!(qr.read_i32(), Err(WireError::Truncated));

    let mut short_str = QStreamWriter::new();
    short_str.write_string("hi");
    // Exact QStream string layout: 4-byte LE length + raw UTF-8 bytes without NUL.
    assert_eq!(short_str.as_bytes(), &[2, 0, 0, 0, b'h', b'i']);

    // 2. UpdateVehicle(36) health_update (isDestroyed, globalHealthLevel, zoneHealthLevels).
    let health_msg = UpdateVehicleMsg::health_update(9001, false, 1, Some(vec![(3, 2), (7, 4)]));
    let framed_health = ReplicationMessage::UpdateVehicle(health_msg.clone())
        .encode_framed()
        .unwrap();
    assert_eq!(
        ReplicationMessage::decode_framed(&framed_health).unwrap(),
        ReplicationMessage::UpdateVehicle(health_msg)
    );

    // 3. Survival & combat ScriptRPC(101) ERPC builders + QStream payload decoding.
    let player_id = 0x1122_3344_5566_7788u64;
    let rpcs = vec![
        ScriptRpcMsg::damage_value_sync(player_id, DAMAGE_VALUE_TYPE_HEALTH, 0.75),
        ScriptRpcMsg::damage_value_sync(player_id, DAMAGE_VALUE_TYPE_BLOOD, 0.90),
        ScriptRpcMsg::shock(player_id, 28.5),
        ScriptRpcMsg::player_stat(player_id, 4, 1500.0),
        ScriptRpcMsg::sync_display_status(player_id, &[0x05, 0x10]),
        ScriptRpcMsg::symptom_on(player_id, 2, 11),
        ScriptRpcMsg::symptom_off(player_id, 2, 11),
        ScriptRpcMsg::sync_thermometer(player_id, 37.2),
        ScriptRpcMsg::user_action_message(player_id, "Warmth restored"),
        ScriptRpcMsg::sync_entity_kill(player_id, 99, 100, true),
    ];

    for rpc in &rpcs {
        let msg = ReplicationMessage::ScriptRPC(rpc.clone());
        let framed = msg.encode_framed().unwrap();
        assert_eq!(ReplicationMessage::decode_framed(&framed).unwrap(), msg);
    }

    // Spot-check exact QStream contents & ERPC IDs.
    assert_eq!(rpcs[0].rpc_type, ERPC_DAMAGE_VALUE_SYNC);
    let mut rd0 = QStreamReader::new(&rpcs[0].rpc_params);
    assert_eq!(rd0.read_i32().unwrap(), DAMAGE_VALUE_TYPE_HEALTH);
    assert!((rd0.read_f32().unwrap() - 0.75).abs() < 1e-6);
    assert!(rd0.is_empty());

    assert_eq!(rpcs[2].rpc_type, ERPC_SHOCK);
    assert_eq!(rpcs[3].rpc_type, ERPC_PLAYER_STAT);
    assert_eq!(rpcs[4].rpc_type, ERPC_SYNC_DISPLAY_STATUS);
    assert_eq!(
        QStreamReader::new(&rpcs[4].rpc_params).read_i32_array().unwrap(),
        vec![0x05, 0x10]
    );
    assert_eq!(rpcs[5].rpc_type, ERPC_PLAYER_SYMPTOM_ON);
    assert_eq!(rpcs[6].rpc_type, ERPC_PLAYER_SYMPTOM_OFF);
    assert_eq!(rpcs[7].rpc_type, ERPC_SYNC_THERMOMETER);
    assert_eq!(rpcs[8].rpc_type, ERPC_USER_ACTION_MESSAGE);
    assert_eq!(
        QStreamReader::new(&rpcs[8].rpc_params).read_string().unwrap(),
        "Warmth restored"
    );

    assert_eq!(rpcs[9].rpc_type, ERPC_SYNC_EVENT);
    assert_eq!(rpcs[9].rpc_target, 0);
    let mut rd_kill = QStreamReader::new(&rpcs[9].rpc_params);
    assert_eq!(rd_kill.read_i32().unwrap(), SYNC_EVENT_ENTITY_KILL);
    assert_eq!(rd_kill.read_i32().unwrap(), 0);
    assert_eq!(rd_kill.read_i32().unwrap(), 0);
    assert_eq!(rd_kill.read_object().unwrap(), player_id);
    assert_eq!(rd_kill.read_object().unwrap(), 99);
    assert_eq!(rd_kill.read_object().unwrap(), 100);
    assert!(rd_kill.read_bool().unwrap());
    assert!(rd_kill.is_empty());

    // 4. SyncJuncture(30) & CreateObjectDestructed(42) + stream routes.
    assert_eq!(
        stream_route_for_enum(MSG_SYNC_JUNCTURE),
        Some(StreamRoute::ObjectGuaranteed)
    );
    assert_eq!(
        stream_route_for_enum(MSG_CREATE_OBJECT_DESTRUCTED),
        Some(StreamRoute::ObjectGuaranteed)
    );

    let sj = ReplicationMessage::SyncJuncture(SyncJunctureMsg {
        juncture_id: 5,
        params: vec![1, 2, 3, 4],
    });
    let sj_framed = sj.encode_framed().unwrap();
    assert_eq!(ReplicationMessage::decode_framed(&sj_framed).unwrap(), sj);

    for destruct in [
        CreateObjectDestructedMsg {
            vehicle: CreateVehicleMsg {
                object_id: 5001,
                entity_type: Some("HouseNoDestruct".to_owned()),
                creation_position: Some([6500.0, 10.0, 2500.0]),
                ..Default::default()
            },
            destroy: Some(1001),
            time_to_live: Some(15.0),
        },
        CreateObjectDestructedMsg {
            vehicle: CreateVehicleMsg {
                object_id: 5002,
                ..Default::default()
            },
            destroy: Some(2002),
            time_to_live: None,
        },
        CreateObjectDestructedMsg::default(),
    ] {
        let msg = ReplicationMessage::CreateObjectDestructed(destruct);
        let framed = msg.encode_framed().unwrap();
        assert_eq!(ReplicationMessage::decode_framed(&framed).unwrap(), msg);
    }
}

#[test]
fn creature_infected_animal_initial_state_and_messages_55_to_58_roundtrips() {
    // 1. Stream routes matching CLI 0x144A90450 / SRV 0x1417ACDF0.
    assert_eq!(
        stream_route_for_enum(MSG_CREATE_DAYZ_CREATURE),
        Some(StreamRoute::ObjectGuaranteed)
    );
    assert_eq!(
        stream_route_for_enum(MSG_UPDATE_DAYZ_CREATURE),
        Some(StreamRoute::Update0)
    );
    assert_eq!(
        stream_route_for_enum(MSG_UPDATE_DAYZ_CREATURE_INCREMENTAL),
        Some(StreamRoute::SecondaryUpdate2)
    );
    assert_eq!(
        stream_route_for_enum(MSG_UPDATE_DAYZ_CREATURE_AI_INCREMENTAL),
        Some(StreamRoute::SecondaryUpdate2)
    );

    // 2. All CreatureKind -> CreatureAgrKind mappings & exact initialState prefix / pos+quat layout.
    assert_eq!(CreatureKind::Infected.agr_kind(), CreatureAgrKind::Infected);
    assert_eq!(CreatureKind::Wolf.agr_kind(), CreatureAgrKind::Wolf);
    assert_eq!(CreatureKind::Bear.agr_kind(), CreatureAgrKind::Bear);
    assert_eq!(CreatureKind::Deer.agr_kind(), CreatureAgrKind::Herbivore);
    assert_eq!(CreatureKind::RoeDeer.agr_kind(), CreatureAgrKind::Herbivore);
    assert_eq!(CreatureKind::Reindeer.agr_kind(), CreatureAgrKind::Herbivore);
    assert_eq!(CreatureKind::Boar.agr_kind(), CreatureAgrKind::Herbivore);
    assert_eq!(CreatureKind::Pig.agr_kind(), CreatureAgrKind::Herbivore);
    assert_eq!(CreatureKind::Cow.agr_kind(), CreatureAgrKind::Herbivore);
    assert_eq!(CreatureKind::Goat.agr_kind(), CreatureAgrKind::Herbivore);
    assert_eq!(CreatureKind::Sheep.agr_kind(), CreatureAgrKind::Herbivore);
    assert_eq!(CreatureKind::Fox.agr_kind(), CreatureAgrKind::AmbientLife);
    assert_eq!(CreatureKind::Hare.agr_kind(), CreatureAgrKind::AmbientLife);
    assert_eq!(CreatureKind::Hen.agr_kind(), CreatureAgrKind::AmbientLife);

    let pos = [6512.25, 298.5, 2410.75];
    let q = [0.0, 0.0, 0.0, 1.0];

    let zmb_init = encode_creature_initial_state(CreatureAgrKind::Infected, pos, q);
    assert_eq!(zmb_init.len(), INFECTED_INITIAL_STATE_BYTES);
    assert_eq!(INFECTED_INITIAL_STATE_BYTES, DEFAULT_INFECTED_INITIAL_STATE_BYTES);
    // First 39 bytes all zero; byte 39 high 5 bits zero.
    assert!(zmb_init[..39].iter().all(|&b| b == 0));
    assert_eq!(zmb_init[39] & 0xF8, 0);
    assert_eq!(
        decode_creature_initial_state(CreatureAgrKind::Infected, &zmb_init).unwrap(),
        (pos, q)
    );

    let wolf_init = encode_creature_initial_state(CreatureAgrKind::Wolf, pos, q);
    assert_eq!(wolf_init.len(), ANIMAL_INITIAL_STATE_BYTES);
    assert_eq!(ANIMAL_INITIAL_STATE_BYTES, DEFAULT_ANIMAL_INITIAL_STATE_BYTES);
    assert_eq!(wolf_init[26], 0x08);
    assert_eq!(wolf_init[27], 0x80);
    assert_eq!(
        decode_creature_initial_state(CreatureAgrKind::Wolf, &wolf_init).unwrap(),
        (pos, q)
    );

    let bear_init = encode_creature_initial_state(CreatureAgrKind::Bear, pos, q);
    assert_eq!(bear_init.len(), ANIMAL_INITIAL_STATE_BYTES);
    assert_eq!(bear_init[18], 0x08);
    assert_eq!(bear_init[27], 0x80);
    assert_eq!(
        decode_creature_initial_state(CreatureAgrKind::Bear, &bear_init).unwrap(),
        (pos, q)
    );
    let herb_init = encode_creature_initial_state(CreatureAgrKind::Herbivore, pos, q);
    assert_eq!(herb_init.len(), ANIMAL_INITIAL_STATE_BYTES);
    assert_eq!(
        decode_creature_initial_state(CreatureAgrKind::Herbivore, &herb_init).unwrap(),
        (pos, q)
    );

    let hare_init = encode_creature_initial_state(CreatureAgrKind::AmbientLife, pos, q);
    assert_eq!(hare_init.len(), ANIMAL_INITIAL_STATE_BYTES);
    assert!(hare_init[..45].iter().all(|&b| b == 0));
    assert_eq!(
        decode_creature_initial_state(CreatureAgrKind::AmbientLife, &hare_init).unwrap(),
        (pos, q)
    );

    // Zero quat & NaN pos sanitize safely instead of causing Overflow in AABB.
    let sanitized = encode_creature_initial_state(
        CreatureAgrKind::Wolf,
        [f32::NAN, 12.0, f32::INFINITY],
        [0.0, 0.0, 0.0, 0.0],
    );
    assert_eq!(
        decode_creature_initial_state(CreatureAgrKind::Wolf, &sanitized).unwrap(),
        ([0.0, 12.0, 0.0], [0.0, 0.0, 0.0, 1.0])
    );
    assert_eq!(
        decode_creature_initial_state(CreatureAgrKind::Infected, &[0u8; 67]),
        Err(WireError::Truncated)
    );

    // 3. CreateDayZCreature(55) minimal spawns (Infected & Wolf) + 3-byte presence mask & roundtrip.
    let identity_mat3 = [1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0];
    let zmb_create = CreateDayZCreatureMsg::minimal_spawn(
        42_001,
        CreatureAgrKind::Infected,
        pos,
        identity_mat3,
        "ZmbM_HermitSkinny_Beige",
    );
    assert!(zmb_create.has_safe_initial_state());
    assert_eq!(zmb_create.presence_mask_bytes().len(), 3);
    let (loc_pos, loc_quat) = decode_ground_create_location(
        zmb_create
            .vehicle
            .create_location
            .as_deref()
            .expect("ground createLocation"),
    )
    .unwrap();
    assert_eq!(loc_pos, pos);
    assert!(loc_quat[0].abs() < 0.003 && loc_quat[1].abs() < 0.003 && loc_quat[2].abs() < 0.003);
    assert!((loc_quat[3] - 1.0).abs() < 0.003);
    let mut wolf_create = CreateDayZCreatureMsg::minimal_spawn(
        42_002,
        CreatureAgrKind::Wolf,
        pos,
        identity_mat3,
        "Animal_CanisLupus_Grey",
    );
    wolf_create.script_synchronization = Some(vec![0xAA, 0xBB]);

    for create_msg in [zmb_create, wolf_create] {
        let msg = ReplicationMessage::CreateDayZCreature(create_msg);
        let framed = msg.encode_framed().unwrap();
        assert_eq!(ReplicationMessage::decode_framed(&framed).unwrap(), msg);
    }

    // 4. UpdateDayZCreature(56): health+LOD constructor AND full bits 0..17 roundtrip.
    let health_upd = ReplicationMessage::UpdateDayZCreature(
        UpdateDayZCreatureMsg::health_and_lod_update(
            42_001,
            false,
            2,
            Some(vec![(0, 1), (4, 3)]),
            Some(1),
        ),
    );
    let framed_health_upd = health_upd.encode_framed().unwrap();
    assert_eq!(
        ReplicationMessage::decode_framed(&framed_health_upd).unwrap(),
        health_upd
    );

    let full_upd = ReplicationMessage::UpdateDayZCreature(UpdateDayZCreatureMsg {
        vehicle: UpdateVehicleMsg {
            object_id: 42_002,
            is_destroyed: Some(true),
            global_health_level: Some(4),
            zone_health_levels: Some(vec![(1, 4)]),
            entity_hier_parent: Some(99),
            entity_hier_pivot: Some(3),
            entity_hier_position_only: Some(false),
            simulation_is_disabled: Some(true),
            simulation_can_be_disabled: Some(false),
            animations: Some(vec![0.25, 0.75]),
        },
        pilot_light: Some(false),
        collision_light: Some(true),
        is_pending_deletion: Some(false),
        inventory_lock_data: Some(7),
        inventory_script_lock_count: Some(2),
        attachment_locks: Some(vec![11, -3]),
        textures: Some(vec!["wolf_fur.paa".to_string()]),
        materials: Some(vec!["wolf.rvmat".to_string()]),
        sim_lod: Some(-1),
    });
    let framed_full_upd = full_upd.encode_framed().unwrap();
    assert_eq!(
        ReplicationMessage::decode_framed(&framed_full_upd).unwrap(),
        full_upd
    );

    // 5. UpdateDayZCreatureIncremental(57) & UpdateDayZCreatureAIIncremental(58).
    let inc = ReplicationMessage::UpdateDayZCreatureIncremental(UpdateDayZCreatureIncrementalMsg {
        object_id: 42_001,
        script_synchronization: Some(vec![1, 2]),
        update_state: Some(vec![3, 4, 5]),
    });
    let framed_inc = inc.encode_framed().unwrap();
    assert_eq!(ReplicationMessage::decode_framed(&framed_inc).unwrap(), inc);

    let inc_ai =
        ReplicationMessage::UpdateDayZCreatureAIIncremental(UpdateDayZCreatureAIIncrementalMsg {
            object_id: 42_002,
            script_synchronization: Some(vec![9]),
            update_state: Some(vec![8, 7]),
            update_state_ai: Some(vec![6, 5, 4]),
        });
    let framed_inc_ai = inc_ai.encode_framed().unwrap();
    assert_eq!(
        ReplicationMessage::decode_framed(&framed_inc_ai).unwrap(),
        inc_ai
    );
}

#[test]
fn update_network_input_actions_bit_4000_roundtrips_all_variants() {
    let cases = vec![
        // Minimal bit_4000 (flags & 0x03 == 0 -> 1 byte on wire)
        InputBit4000 {
            flags: 0x08,
            payload: None,
        },
        // Full bit_4000 with obj_mask = 0x25 (obj0, obj1, obj2)
        InputBit4000 {
            flags: 0x01,
            payload: Some(InputBit4000Payload {
                scalar: 1.25,
                vec0: [10.0, 20.0, 30.0],
                vec1: [0.5, 0.25, 0.75],
                vec2: [-1.0, 0.0, 1.0],
                vec3: [6500.0, 6.0, 2400.0],
                obj_mask: 0x25,
                obj0: Some(0x8000_0000_0000_0010),
                obj1: Some(0x8000_0000_0000_0020),
                obj2: Some(0x8000_0000_0000_0030),
            }),
        },
        // Full bit_4000 with obj_mask = 0x01 (obj0 only) and combined bit_010 UDT
        InputBit4000 {
            flags: 0x03,
            payload: Some(InputBit4000Payload {
                scalar: 0.0,
                vec0: [0.0; 3],
                vec1: [1.0, 0.0, 0.0],
                vec2: [0.0, 1.0, 0.0],
                vec3: [0.0, 0.0, 1.0],
                obj_mask: 0x01,
                obj0: Some(0x8000_0000_0000_0099),
                obj1: None,
                obj2: None,
            }),
        },
    ];

    for b4000 in cases {
        let msg = ReplicationMessage::UpdateNetworkInputActions(UpdateNetworkInputActionsMsg {
            input_data: NetworkInputData {
                frame_or_timestamp: 9001,
                chunks: vec![NetworkInputChunk {
                    chunk_id: 2,
                    bit_010: Some(vec![vec![1, 187, 0x05]]),
                    bit_4000: Some(b4000),
                    ..Default::default()
                }],
            },
            latest_move: vec![],
        });
        let framed = msg.encode_framed().unwrap();
        let decoded = decode_message_packet(&framed).unwrap();
        assert_eq!(decoded, vec![msg]);
    }
}
