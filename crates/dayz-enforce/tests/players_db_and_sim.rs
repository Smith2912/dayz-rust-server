use dayz_enforce::mission_server::{
    CharacterCreateRequest, DisconnectOutcome, DisconnectRequest, ItemSlot, KickReason,
    MissionLifecycle, PlayerIdentity, VanillaChernarusMission, Vec3, WorldDate,
};
use dayz_enforce::player_sim::{
    DbLoadPlayerResult, InventoryCommandOp, PlayerInputFrame, PlayerSimError, PlayerStance,
};
use dayz_enforce::players_db::{
    BLOB_HEADER_V2_LEN, BLOB_VERSION_V2, CharacterBlobV2, DbBatchCommand, InMemoryPlayersDb,
    LoadBlobOutcome, LookupOutcome, PlayersDbBackend, PlayersDbError, SCRIPT_VERSION_MAX,
    SCRIPT_VERSION_MIN, decode_batch_stream, encode_batch_stream, normalize_uid, sql,
};

fn id(uid: &str, net: u64) -> PlayerIdentity {
    PlayerIdentity::new(uid, net, format!("Player-{uid}"))
}

#[test]
fn players_db_sql_constants_and_uid_normalizer_match_423_spec() {
    assert_eq!(
        sql::CHECK_DB_VERSIONS_TABLE,
        "SELECT name FROM sqlite_master WHERE type='table' AND name='DB_Versions';"
    );
    assert_eq!(
        sql::CREATE_DB_VERSIONS_TABLE,
        "CREATE TABLE IF NOT EXISTS DB_Versions ( Id INTEGER PRIMARY KEY NOT NULL, Structure INTEGER NOT NULL DEFAULT 0 );"
    );
    assert_eq!(
        sql::INSERT_DB_VERSION,
        "INSERT OR REPLACE INTO DB_Versions (Id, Structure) VALUES (?, ?)"
    );
    assert_eq!(
        sql::CREATE_PLAYERS_TABLE,
        "CREATE TABLE IF NOT EXISTS Players ( Id INTEGER PRIMARY KEY NOT NULL, Alive INTEGER NOT NULL, UID CHAR(64) UNIQUE NOT NULL, Data BLOB NULL );"
    );
    assert_eq!(sql::LOOKUP_BY_UID, "SELECT Id, Alive FROM Players WHERE UID=?");
    assert_eq!(
        sql::INSERT_NEW,
        "INSERT INTO Players (Alive, UID, Data) VALUES (0,?,NULL)"
    );
    assert_eq!(sql::LOAD_BLOB, "SELECT Alive, Data FROM Players WHERE Id=?");
    assert_eq!(
        sql::SAVE_PLAYER,
        "UPDATE Players SET Alive=1, Data=? WHERE Id=?"
    );
    assert_eq!(sql::KILL_PLAYER, "UPDATE Players SET Alive=0 WHERE Id=?");
    assert_eq!(
        sql::MIGRATE_UID_NORMALIZE_EXPR,
        "REPLACE(REPLACE(UID,'+','-'),'/','_')"
    );

    assert_eq!(normalize_uid("ab+cd/ef==").unwrap(), "ab-cd_ef==");
    assert!(matches!(
        normalize_uid(""),
        Err(PlayersDbError::InvalidUid { .. })
    ));
    assert!(matches!(
        normalize_uid(&"x".repeat(65)),
        Err(PlayersDbError::InvalidUid { .. })
    ));
    assert!(matches!(
        normalize_uid("bad\0uid"),
        Err(PlayersDbError::InvalidUid { .. })
    ));
}

#[test]
fn in_memory_players_db_lookup_load_save_kill_and_batch_stream() {
    let mut db = InMemoryPlayersDb::new();
    assert_eq!(db.schema_version(), (1, 0));
    assert!(db.is_fresh_db());

    // First lookup inserts Alive=0 row -> status 2
    let first = db.lookup_or_create_by_uid("abc+123/xyz=").unwrap();
    assert_eq!(first, LookupOutcome::CreatedNew { id: 1 });
    assert_eq!(first.status_code(), 2);

    // Load while Alive==0 -> NotAlive (status 2)
    let load_dead = db.load_blob(1).unwrap();
    assert_eq!(load_dead, LoadBlobOutcome::NotAlive);
    assert_eq!(load_dead.status_code(), 2);

    // Second lookup while Alive==0 -> DeadExisting (status 0)
    let second = db.lookup_or_create_by_uid("abc-123_xyz=").unwrap();
    assert_eq!(second, LookupOutcome::DeadExisting { id: 1 });
    assert_eq!(second.status_code(), 0);

    // Second player
    let p2 = db.lookup_or_create_by_uid("player2").unwrap();
    assert_eq!(p2, LookupOutcome::CreatedNew { id: 2 });

    // Batch stream: cmd=0 Save(1, blob) + cmd=1 Kill(2)
    let blob = CharacterBlobV2::new(0x68, b"test-payload".to_vec())
        .unwrap()
        .to_bytes()
        .unwrap();
    let cmds = vec![
        DbBatchCommand::Save {
            player_id: 1,
            data: blob.clone(),
        },
        DbBatchCommand::Kill { player_id: 2 },
    ];
    let stream = encode_batch_stream(&cmds).unwrap();
    assert_eq!(stream[0], 0);
    assert_eq!(&stream[1..5], &1i32.to_le_bytes());
    assert_eq!(&stream[5..9], &(blob.len() as i32).to_le_bytes());
    assert_eq!(decode_batch_stream(&stream).unwrap(), cmds);

    let report = db.execute_batch_stream(&stream).unwrap();
    assert_eq!(report.commands_applied, 2);
    assert_eq!(report.saved_count, 1);
    assert_eq!(report.killed_count, 1);

    let alive = db.lookup_or_create_by_uid("abc+123/xyz=").unwrap();
    assert_eq!(alive, LookupOutcome::AliveExisting { id: 1 });
    assert_eq!(alive.status_code(), 1);

    let loaded = db.load_blob(1).unwrap();
    assert_eq!(loaded, LoadBlobOutcome::Loaded { data: blob });
    assert_eq!(loaded.status_code(), 1);

    // Malformed batch stream checks
    assert!(matches!(
        decode_batch_stream(&[2, 1, 0, 0, 0]),
        Err(PlayersDbError::InvalidBatchStream { .. })
    ));
    assert!(matches!(
        decode_batch_stream(&[0, 1, 0, 0, 0, 0xff, 0xff, 0xff, 0xff]),
        Err(PlayersDbError::InvalidBatchStream { .. })
    ));
}

#[test]
fn character_blob_v2_header_script_version_and_legacy_migration() {
    let mut header = [0u8; 12];
    header[0] = 0x11;
    header[11] = 0x22;

    for sv in [SCRIPT_VERSION_MIN, 0x67, SCRIPT_VERSION_MAX] {
        let blob = CharacterBlobV2::with_engine_header(header, sv, vec![1, 2, 3, 4]).unwrap();
        let bytes = blob.to_bytes().unwrap();
        assert_eq!(u16::from_le_bytes([bytes[0], bytes[1]]), BLOB_VERSION_V2);
        assert_eq!(&bytes[2..BLOB_HEADER_V2_LEN], &header);
        assert_eq!(
            u32::from_le_bytes(bytes[14..18].try_into().unwrap()),
            sv
        );
        let parsed = CharacterBlobV2::parse(&bytes).unwrap();
        assert_eq!(parsed, blob);
    }

    // scriptVersion out of 0x64..=0x6A fails
    assert!(matches!(
        CharacterBlobV2::new(0x63, vec![]),
        Err(PlayersDbError::ScriptVersionOutOfRange {
            script_version: 0x63
        })
    ));
    assert!(matches!(
        CharacterBlobV2::new(0x6B, vec![]),
        Err(PlayersDbError::ScriptVersionOutOfRange {
            script_version: 0x6B
        })
    ));

    // Legacy v1 blob + '+'/'/' UID migration
    let mut legacy_v1 = Vec::new();
    legacy_v1.extend_from_slice(&1u16.to_le_bytes()); // v1
    legacy_v1.extend_from_slice(&[7u8; 12]);
    legacy_v1.extend_from_slice(&0x66u32.to_le_bytes());
    legacy_v1.extend_from_slice(b"legacy-body");

    let mut db = InMemoryPlayersDb::new();
    let id1 = db
        .seed_legacy_row("old+uid/row1=", true, Some(legacy_v1))
        .unwrap();
    let id2 = db
        .seed_legacy_row("corrupt_row", true, Some(vec![0, 1, 2]))
        .unwrap();
    let report = db.migrate_legacy().unwrap();
    assert_eq!(report.uids_normalized, 1);
    assert_eq!(report.blobs_upgraded, 1);
    assert_eq!(report.invalid_rows_killed, 1);

    let row1 = db.row(id1).unwrap();
    assert_eq!(row1.uid, "old-uid_row1=");
    assert!(row1.alive);
    let migrated_blob = CharacterBlobV2::parse(row1.data.as_ref().unwrap()).unwrap();
    assert_eq!(migrated_blob.version, 2);
    assert_eq!(migrated_blob.payload, b"legacy-body");

    assert!(!db.row(id2).unwrap().alive);
}

#[test]
fn player_sim_input_inventory_respawn_and_db_persistence_roundtrip() {
    let mut mission = VanillaChernarusMission::default();
    mission.on_init(WorldDate::new(2026, 9, 20, 12, 0)).unwrap();

    let mut db = InMemoryPlayersDb::new();
    let identity = id("steam+user/01=", 42);
    let spawn_pos = Vec3::new(6063.0, 6.5, 1931.9);

    // Fresh DB lookup requires fresh spawn
    assert!(matches!(
        mission.load_player_from_db(identity.clone(), &mut db).unwrap(),
        DbLoadPlayerResult::FreshSpawnRequired {
            db_id: 1,
            lookup_status: 2
        }
    ));

    mission
        .create_character(CharacterCreateRequest::new(identity.clone(), spawn_pos, 0.0))
        .unwrap();
    let loadout = mission.starting_equip_setup(&identity.uid, true).unwrap();
    mission.on_client_ready(&identity).unwrap();

    // Simulation state initialized in sync with CharacterRecord + SpawnLoadout
    {
        let sim = mission.player_sim(&identity.uid).unwrap();
        assert_eq!(sim.stance, PlayerStance::Erect);
        assert_eq!(sim.inventory.len(), 6);
        assert!(sim.is_alive());
    }

    // Apply movement + crouch stance input
    let outcome = mission
        .apply_player_input(
            &identity.uid,
            &PlayerInputFrame {
                timestamp: 100,
                forward: 1.0,
                strafe: 0.0,
                turn_yaw_delta: 0.5,
                sprint: false,
                walk: false,
                requested_stance: Some(PlayerStance::Crouch),
                latest_move_pos: None,
            },
            0.5,
        )
        .unwrap();
    assert_eq!(outcome.stance, PlayerStance::Crouch);
    assert!(outcome.position.z > spawn_pos.z);
    assert_eq!(
        mission.player(&identity.uid).unwrap().position,
        outcome.position
    );

    // Stale timestamp and teleport rejected
    assert!(matches!(
        mission.apply_player_input(&identity.uid, &PlayerInputFrame::idle(100), 0.1),
        Err(PlayerSimError::StaleTimestamp {
            received: 100,
            last: 100
        })
    ));
    assert!(matches!(
        mission.apply_player_input(
            &identity.uid,
            &PlayerInputFrame {
                timestamp: 101,
                latest_move_pos: Some(Vec3::new(9000.0, 10.0, 9000.0)),
                ..PlayerInputFrame::idle(101)
            },
            0.1,
        ),
        Err(PlayerSimError::TeleportRejected)
    ));

    // Inventory commands: reject weapon, add drink, consume food & bandage
    assert!(matches!(
        mission.apply_inventory_command(
            &identity.uid,
            InventoryCommandOp::AddItem {
                slot: ItemSlot::Body,
                classname: "M4A1".to_string(),
                health01: 1.0,
                quickbar_slot: None,
            },
        ),
        Err(PlayerSimError::Item(_))
    ));

    mission
        .apply_inventory_command(
            &identity.uid,
            InventoryCommandOp::AddItem {
                slot: ItemSlot::Drink,
                classname: "SodaCan_Cola".to_string(),
                health01: 0.9,
                quickbar_slot: Some(4),
            },
        )
        .unwrap();

    mission.player_sim_mut(&identity.uid).unwrap().vitals.bleeding_sources = 1;
    mission
        .apply_inventory_command(
            &identity.uid,
            InventoryCommandOp::UseConsumable {
                slot: ItemSlot::Food,
                classname: loadout.food.classname.clone(),
            },
        )
        .unwrap();
    mission
        .apply_inventory_command(
            &identity.uid,
            InventoryCommandOp::UseConsumable {
                slot: ItemSlot::Bandage,
                classname: loadout.bandage.classname,
            },
        )
        .unwrap();

    let saved_sim = mission.player_sim(&identity.uid).unwrap().clone();
    assert_eq!(saved_sim.vitals.bleeding_sources, 0);
    assert!(saved_sim.vitals.energy > 600.0);

    // Save to DB and reload in a fresh mission instance
    let db_id = mission
        .save_player_to_db(&identity.uid, &mut db, 0x6A)
        .unwrap();
    assert_eq!(db_id, 1);

    let batch_cmd = mission
        .build_db_batch_for_player(&identity.uid, 0x6A)
        .unwrap();
    assert!(matches!(batch_cmd, DbBatchCommand::Save { player_id: 1, .. }));

    let mut mission2 = VanillaChernarusMission::default();
    mission2.on_init(WorldDate::new(2026, 9, 20, 12, 0)).unwrap();
    let loaded = mission2.load_player_from_db(identity.clone(), &mut db).unwrap();
    let DbLoadPlayerResult::LoadedExisting {
        db_id: loaded_id,
        lookup_status,
        record,
        sim: reloaded_sim,
    } = loaded
    else {
        panic!("expected LoadedExisting");
    };
    assert_eq!(loaded_id, 1);
    assert_eq!(lookup_status, 1);
    assert_eq!(record.position, saved_sim.position);
    assert_eq!(reloaded_sim.stance, PlayerStance::Crouch);
    assert_eq!(reloaded_sim.inventory, saved_sim.inventory);
    assert_eq!(reloaded_sim.vitals, saved_sim.vitals);

    // Respawn while conscious blocked; unconscious player can respawn and dies -> disconnect kills DB row
    assert!(matches!(
        mission2.request_player_respawn(&identity.uid, 5.0),
        Err(PlayerSimError::ActionBlocked(_))
    ));
    mission2
        .player_sim_mut(&identity.uid)
        .unwrap()
        .apply_damage(0.0, 0.0, 85.0);
    assert!(mission2.player_sim(&identity.uid).unwrap().is_unconscious);
    mission2
        .request_player_respawn(&identity.uid, 5.0)
        .unwrap();
    assert!(!mission2.player(&identity.uid).unwrap().is_alive);

    let disc = mission2
        .disconnect_and_persist(
            DisconnectRequest {
                identity: identity.clone(),
                logout_time_secs: Some(0),
                auth_failed: false,
                kick_reason: KickReason::None,
            },
            &mut db,
            0x6A,
        )
        .unwrap();
    assert_eq!(
        disc,
        DisconnectOutcome::ImmediateDisconnect {
            uid: identity.uid.clone(),
            killed_on_disconnect: false,
            saved_to_hive: true,
        }
    );
    assert_eq!(db.load_blob(1).unwrap(), LoadBlobOutcome::NotAlive);
}
