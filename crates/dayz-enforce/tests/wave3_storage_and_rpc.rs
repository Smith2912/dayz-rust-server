use dayz_enforce::gameplay_rpc::{
    BuildingState, DoorState, GameplayRpcError, GameplayRpcHandler, InteractBuildingRequest,
    InventoryCommandAction, InventoryCommandRequest, LogoutRequestType, LogoutResponsePayload,
    LogoutRpcOutcome, RespawnRequest, ScriptRpcOutcome, ScriptRpcRequest,
};
use dayz_enforce::mission_server::{
    CharacterCreateRequest, ItemSlot, KickReason, MissionLifecycle, PlayerIdentity,
    VanillaChernarusMission, Vec3, WorldDate,
};
use dayz_enforce::player_sim::{DbLoadPlayerResult, PlayerSimError};
use dayz_enforce::players_db::{
    CharacterBlobV2, DbBatchCommand, LoadBlobOutcome, LookupOutcome, PlayersDbBackend,
    encode_batch_stream,
};
use dayz_enforce::storage_file::{FilePlayersDb, PLAYERS_BIN_FILENAME, StorageFileError, crc32_ieee};
use std::{
    fs,
    path::PathBuf,
    sync::atomic::{AtomicU64, Ordering},
};

static TEST_DIR_SEQ: AtomicU64 = AtomicU64::new(1);

struct TempStorageDir(PathBuf);

impl TempStorageDir {
    fn new(prefix: &str) -> Self {
        let seq = TEST_DIR_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "dayz_enforce_{prefix}_{}_{}",
            std::process::id(),
            seq
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("create temp storage dir");
        Self(dir)
    }
}

impl Drop for TempStorageDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn id(uid: &str, net: u64) -> PlayerIdentity {
    PlayerIdentity::new(uid, net, format!("Player-{uid}"))
}

#[test]
fn file_players_db_persists_crc_checks_atomic_batch_and_exports_sql() {
    let dir = TempStorageDir::new("storage");
    let blob1 = CharacterBlobV2::new(0x69, b"player-one-state".to_vec())
        .unwrap()
        .to_bytes()
        .unwrap();
    let blob2 = CharacterBlobV2::new(0x6A, b"player-two-state".to_vec())
        .unwrap()
        .to_bytes()
        .unwrap();

    {
        let mut db = FilePlayersDb::open(&dir.0).unwrap();
        assert!(db.is_fresh_db());
        let o1 = db.lookup_or_create_by_uid("uid+alpha/1=").unwrap();
        assert_eq!(o1, LookupOutcome::CreatedNew { id: 1 });
        let o2 = db.lookup_or_create_by_uid("uid+beta/2=").unwrap();
        assert_eq!(o2, LookupOutcome::CreatedNew { id: 2 });

        let stream = encode_batch_stream(&[
            DbBatchCommand::Save {
                player_id: 1,
                data: blob1.clone(),
            },
            DbBatchCommand::Save {
                player_id: 2,
                data: blob2.clone(),
            },
            DbBatchCommand::Kill { player_id: 2 },
        ])
        .unwrap();
        let report = db.execute_batch_stream(&stream).unwrap();
        assert_eq!(report.commands_applied, 3);
        assert_eq!(report.saved_count, 2);
        assert_eq!(report.killed_count, 1);

        let ddl = db.export_sqlite_ddl();
        assert!(ddl.contains("CREATE TABLE IF NOT EXISTS DB_Versions"));
        assert!(ddl.contains("CREATE TABLE IF NOT EXISTS Players"));
        let script = db.export_sqlite_script();
        assert!(script.starts_with("BEGIN TRANSACTION;"));
        assert!(script.contains("uid-alpha_1="));
        assert!(script.contains("X'"));
        assert!(script.ends_with("COMMIT;\n"));
    }

    // Reopen from disk and confirm durability + zero temp files left behind
    let bin_path = dir.0.join(PLAYERS_BIN_FILENAME);
    assert!(bin_path.exists());
    let tmp_count = fs::read_dir(&dir.0)
        .unwrap()
        .filter_map(|e| e.ok())
        .filter(|e| e.file_name().to_string_lossy().contains(".tmp"))
        .count();
    assert_eq!(tmp_count, 0);

    {
        let mut reopened = FilePlayersDb::open(&dir.0).unwrap();
        assert!(!reopened.is_fresh_db());
        assert_eq!(reopened.row_count(), 2);
        assert_eq!(
            reopened.lookup_or_create_by_uid("uid-alpha_1=").unwrap(),
            LookupOutcome::AliveExisting { id: 1 }
        );
        assert_eq!(
            reopened.load_blob(1).unwrap(),
            LoadBlobOutcome::Loaded { data: blob1 }
        );
        assert_eq!(
            reopened.lookup_or_create_by_uid("uid-beta_2=").unwrap(),
            LookupOutcome::DeadExisting { id: 2 }
        );
        assert_eq!(reopened.load_blob(2).unwrap(), LoadBlobOutcome::NotAlive);
    }

    // Corrupting primary with no valid backups fails closed with ChecksumMismatch
    for idx in 1..=dayz_enforce::MAX_PERSISTENCE_BACKUPS {
        let _ = fs::remove_file(dir.0.join(format!("{PLAYERS_BIN_FILENAME}.bak.{idx}")));
    }
    let mut raw = fs::read(&bin_path).unwrap();
    let expected = crc32_ieee(&raw[..raw.len() - 4]);
    assert_eq!(
        u32::from_le_bytes(raw[raw.len() - 4..].try_into().unwrap()),
        expected
    );
    raw[10] ^= 0xFF;
    fs::write(&bin_path, &raw).unwrap();
    assert!(matches!(
        FilePlayersDb::open(&dir.0),
        Err(StorageFileError::ChecksumMismatch { .. })
    ));
}

#[test]
fn interact_building_inventory_command_and_script_rpc_enforce_auth_and_bubble_relay() {
    let mut mission = VanillaChernarusMission::default();
    mission.on_init(WorldDate::new(2026, 9, 20, 12, 0)).unwrap();

    let near_p = id("near", 10);
    let witness_p = id("witness", 20);
    let far_p = id("far", 30);

    let bldg_pos = Vec3::new(6000.0, 10.0, 2000.0);
    mission
        .create_character(CharacterCreateRequest::new(
            near_p.clone(),
            Vec3::new(6002.0, 10.0, 2000.0),
            0.0,
        ))
        .unwrap();
    let near_loadout = mission.starting_equip_setup(&near_p.uid, true).unwrap();
    mission.on_client_ready(&near_p).unwrap();

    mission
        .create_character(CharacterCreateRequest::new(
            witness_p.clone(),
            Vec3::new(6010.0, 10.0, 2000.0),
            0.0,
        ))
        .unwrap();
    mission.on_client_ready(&witness_p).unwrap();

    mission
        .create_character(CharacterCreateRequest::new(
            far_p.clone(),
            Vec3::new(6500.0, 10.0, 2500.0),
            0.0,
        ))
        .unwrap();
    mission.on_client_ready(&far_p).unwrap();

    let mut rpc = GameplayRpcHandler::new();
    let mut bldg = BuildingState::new(500, bldg_pos, 3);
    bldg.locked_doors.insert(2);
    rpc.register_building(bldg);

    // Door 0 toggles Closed -> Open and relays to near + witness (excluding far)
    let door_out = rpc
        .handle_interact_building(&mission, InteractBuildingRequest::new("near", 500, 0))
        .unwrap();
    assert_eq!(door_out.new_state, DoorState::Open);
    assert_eq!(door_out.relay_target_uids, vec!["near", "witness"]);
    assert_eq!(door_out.relay_target_network_ids, vec![10, 20]);

    // Locked door, out-of-range door, and far player rejected
    assert!(matches!(
        rpc.handle_interact_building(&mission, InteractBuildingRequest::new("near", 500, 2)),
        Err(GameplayRpcError::DoorLocked { .. })
    ));
    assert!(matches!(
        rpc.handle_interact_building(&mission, InteractBuildingRequest::new("near", 500, 9)),
        Err(GameplayRpcError::DoorOutOfRange { .. })
    ));
    assert!(matches!(
        rpc.handle_interact_building(&mission, InteractBuildingRequest::new("far", 500, 0)),
        Err(GameplayRpcError::OutOfRange { .. })
    ));

    // InventoryCommand(122): pickup valid drink, consume apple, relay to other Ready in bubble (witness only)
    let inv_out = rpc
        .handle_inventory_command(
            &mut mission,
            InventoryCommandRequest::new(
                "near",
                900,
                InventoryCommandAction::Pickup {
                    slot: ItemSlot::Drink,
                    classname: "SodaCan_Cola".to_string(),
                    health01: 0.95,
                    quickbar_slot: Some(4),
                },
            ),
        )
        .unwrap();
    assert_eq!(inv_out.relay_target_uids, vec!["witness"]);
    assert_eq!(inv_out.relay_target_network_ids, vec![20]);

    rpc.handle_inventory_command(
        &mut mission,
        InventoryCommandRequest::new(
            "near",
            901,
            InventoryCommandAction::Consume {
                slot: ItemSlot::Food,
                classname: near_loadout.food.classname,
            },
        ),
    )
    .unwrap();
    assert!(mission.player_sim("near").unwrap().vitals.energy > 600.0);

    // Disallowed weapon pickup rejected
    assert!(matches!(
        rpc.handle_inventory_command(
            &mut mission,
            InventoryCommandRequest::new(
                "near",
                902,
                InventoryCommandAction::Pickup {
                    slot: ItemSlot::Body,
                    classname: "M4A1".to_string(),
                    health01: 1.0,
                    quickbar_slot: None,
                },
            ),
        ),
        Err(GameplayRpcError::Sim(PlayerSimError::Item(_)))
    ));

    // ScriptRPC(101): allowlisted dispatches, oversized errors, unknown drops safely
    let ok_rpc = rpc
        .handle_script_rpc(
            &mission,
            ScriptRpcRequest {
                sender_uid: "near".to_string(),
                rpc_type: 0,
                rpc_target: 1,
                rpc_params: vec![1, 2, 3],
            },
        )
        .unwrap();
    assert!(matches!(ok_rpc, ScriptRpcOutcome::Dispatched { .. }));

    assert!(matches!(
        rpc.handle_script_rpc(
            &mission,
            ScriptRpcRequest {
                sender_uid: "near".to_string(),
                rpc_type: 0,
                rpc_target: 1,
                rpc_params: vec![0u8; 600],
            },
        ),
        Err(GameplayRpcError::RpcPayloadTooLarge { .. })
    ));

    let dropped = rpc
        .handle_script_rpc(
            &mission,
            ScriptRpcRequest {
                sender_uid: "near".to_string(),
                rpc_type: 9999,
                rpc_target: 1,
                rpc_params: vec![1, 2],
            },
        )
        .unwrap();
    assert!(matches!(
        dropped,
        ScriptRpcOutcome::DroppedUnknown { rpc_type: 9999, .. }
    ));

    let tel = rpc.telemetry();
    assert_eq!(tel.interact_building_count, 1);
    assert_eq!(tel.interact_building_rejected, 3);
    assert_eq!(tel.inventory_command_count, 2);
    assert_eq!(tel.inventory_command_rejected, 1);
    assert_eq!(tel.script_rpc_dispatched, 1);
    assert_eq!(tel.script_rpc_dropped_unknown, 1);
}

#[test]
fn respawn_and_logout_countdown_cancel_and_disk_flush_roundtrip() {
    let dir = TempStorageDir::new("logout_respawn");
    let mut db = FilePlayersDb::open(&dir.0).unwrap();

    let mut mission = VanillaChernarusMission::default();
    mission.on_init(WorldDate::new(2026, 9, 20, 12, 0)).unwrap();

    let p = id("survivor+1/z=", 77);
    let pos1 = Vec3::new(6063.0, 6.5, 1931.9);
    let pos2 = Vec3::new(11830.7, 5.0, 3400.4);

    let rec1 = mission
        .create_character(CharacterCreateRequest::new(p.clone(), pos1, 0.25))
        .unwrap();
    mission.starting_equip_setup(&p.uid, false).unwrap();
    mission.on_client_ready(&p).unwrap();

    // Conscious player cannot respawn
    assert!(matches!(
        GameplayRpcHandler::new().handle_request_respawn(
            &mut mission,
            RespawnRequest {
                identity: p.clone(),
                spawn_position: pos2,
                spawn_yaw: 1.0,
                cooldown_secs: 5.0,
            },
            Some(&mut db),
        ),
        Err(GameplayRpcError::Sim(PlayerSimError::ActionBlocked(_)))
    ));

    // Unconscious player respawns cleanly, gets new entity + loadout, old DB row killed
    mission
        .player_sim_mut(&p.uid)
        .unwrap()
        .apply_damage(0.0, 0.0, 90.0);
    let mut rpc = GameplayRpcHandler::new();
    let respawn = rpc
        .handle_request_respawn(
            &mut mission,
            RespawnRequest {
                identity: p.clone(),
                spawn_position: pos2,
                spawn_yaw: 1.0,
                cooldown_secs: 5.0,
            },
            Some(&mut db),
        )
        .unwrap();
    assert_eq!(respawn.old_entity_id, rec1.entity_id);
    assert_ne!(respawn.new_record.entity_id, rec1.entity_id);
    assert_eq!(respawn.new_record.position, pos2);
    assert_eq!(respawn.killed_db_id, Some(1));
    assert_eq!(db.load_blob(1).unwrap(), LoadBlobOutcome::NotAlive);

    // LogoutRequest(132) type=1 -> 15s countdown; type=0 -> cancel; re-initiate + tick_logouts flushes to disk
    let start = rpc
        .handle_logout_request(
            &mut mission,
            p.clone(),
            LogoutRequestType::Initiate as i32,
            false,
            KickReason::None,
            Some(&mut db),
            0x6A,
        )
        .unwrap();
    assert_eq!(
        start,
        LogoutRpcOutcome::CountdownStarted {
            uid: p.uid.clone(),
            remaining_secs: 15,
            response: LogoutResponsePayload {
                status: 1,
                remaining_secs: 15,
            },
        }
    );

    let cancel = rpc
        .handle_logout_request(
            &mut mission,
            p.clone(),
            LogoutRequestType::Cancel as i32,
            false,
            KickReason::None,
            Some(&mut db),
            0x6A,
        )
        .unwrap();
    assert_eq!(
        cancel,
        LogoutRpcOutcome::Cancelled {
            uid: p.uid.clone(),
            was_pending: true,
            response: LogoutResponsePayload {
                status: -1,
                remaining_secs: 0,
            },
        }
    );

    rpc.handle_logout_request(
        &mut mission,
        p.clone(),
        LogoutRequestType::Initiate as i32,
        false,
        KickReason::None,
        Some(&mut db),
        0x6A,
    )
    .unwrap();

    assert!(
        rpc.tick_logouts(&mut mission, 10.0, &mut db, 0x6A)
            .unwrap()
            .is_empty()
    );
    let flushed = rpc.tick_logouts(&mut mission, 5.0, &mut db, 0x6A).unwrap();
    assert_eq!(flushed.len(), 1);
    assert_eq!(flushed[0].uid, p.uid);
    assert_eq!(flushed[0].db_id, 1);
    assert!(!flushed[0].killed_on_disconnect);

    // Late cancel after disconnect is safely ignored
    let late_cancel = rpc
        .handle_logout_request(
            &mut mission,
            p.clone(),
            LogoutRequestType::Cancel as i32,
            false,
            KickReason::None,
            Some(&mut db),
            0x6A,
        )
        .unwrap();
    assert_eq!(
        late_cancel,
        LogoutRpcOutcome::CancelIgnoredDisconnected { uid: p.uid.clone() }
    );

    // Reopen FilePlayersDb from disk and verify fresh mission loads persisted survivor at pos2!
    let mut reopened = FilePlayersDb::open(&dir.0).unwrap();
    let mut mission2 = VanillaChernarusMission::default();
    mission2.on_init(WorldDate::new(2026, 9, 20, 12, 0)).unwrap();
    let loaded = mission2.load_player_from_db(p, &mut reopened).unwrap();
    let DbLoadPlayerResult::LoadedExisting {
        db_id,
        lookup_status,
        record,
        ..
    } = loaded
    else {
        panic!("expected persisted alive character from disk");
    };
    assert_eq!(db_id, 1);
    assert_eq!(lookup_status, 1);
    assert_eq!(record.position, pos2);
}

#[test]
fn vanilla_rpc_allowlist_does_not_confuse_message_and_rpc_numbers() {
    let list = dayz_enforce::gameplay_rpc::ScriptRpcAllowlist::vanilla_defaults();
    assert_eq!(list.get(0).unwrap().name, "ERPC_SYNC_ITEM_VAR");
    assert_eq!(list.get(1).unwrap().name, "ERPC_SYNC_STAT");
    for id in (28..=56).chain(79..=87).chain(93..=103).chain([64, 112, -1]) {
        assert!(list.get(id).is_none(), "unexpected default ERPC {id}");
    }
}
