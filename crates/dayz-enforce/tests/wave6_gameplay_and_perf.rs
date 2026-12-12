use dayz_enforce::gameplay_rpc::{
    BuildingState, ChatBroadcastRequest, ChatChannel, DoorState, GameplayRpcError,
    GameplayRpcHandler, GroundItemEntry, InteractBuildingRequest, InventoryCommandAction,
    InventoryCommandRequest, LogoutRequestType, LogoutRpcOutcome,
};
use dayz_enforce::mission_server::{
    CharacterCreateRequest, ItemDimensions, ItemSlot, ItemValidator, KickReason, LoadoutTable,
    MissionLifecycle, PlayerIdentity, SeedPolicy, VanillaChernarusMission, Vec3, WorldDate,
    WorldInitConfig, attachment_slots, default_alpha_starting_descriptors,
};
use dayz_enforce::player_sim::{DbLoadPlayerResult, PlayerInputFrame, PlayerStance, TerrainSample};
use dayz_enforce::players_db::{PlayersDbBackend, normalize_uid};
use dayz_enforce::storage_file::{FilePlayersDb, crc32_ieee};
use std::{
    fs,
    path::PathBuf,
    sync::atomic::{AtomicU64, Ordering},
};

static SEQ: AtomicU64 = AtomicU64::new(1);

struct TempDir(PathBuf);
impl TempDir {
    fn new(tag: &str) -> Self {
        let s = SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "dayz_enforce_w6_{tag}_{}_{}",
            std::process::id(),
            s
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("mkdir");
        Self(dir)
    }
}
impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn id(uid: &str, net: u64) -> PlayerIdentity {
    PlayerIdentity::new(uid, net, format!("Surv-{uid}"))
}

#[test]
fn crc32_lut_and_file_players_db_dirty_batch_flush() {
    assert_eq!(crc32_ieee(b""), 0x0000_0000);
    assert_eq!(crc32_ieee(b"123456789"), 0xCBF4_3926);

    let dir = TempDir::new("dirty_flush");
    let mut db = FilePlayersDb::open(&dir.0).unwrap();
    db.set_auto_flush(false);
    assert!(!db.is_dirty());
    assert!(!db.flush_if_dirty().unwrap());

    let row_id = db.lookup_or_create_by_uid("uid+dirty/1=").unwrap().id();
    assert!(db.is_dirty());
    assert!(!dir.0.join("players.bin").exists());

    assert!(db.flush_if_dirty().unwrap());
    assert!(!db.is_dirty());
    assert!(!db.flush_if_dirty().unwrap());
    assert!(dir.0.join("players.bin").exists());

    db.save_player(row_id, b"hello").unwrap();
    assert!(db.is_dirty());
    let mut scratch = Vec::new();
    db.encode_snapshot_into(&mut scratch).unwrap();
    assert!(scratch.len() > 36);
    assert!(db.flush_if_dirty().unwrap());
    assert!(!db.is_dirty());
}

#[test]
fn terrain_clamped_movement_across_stances_and_steep_slope_guard() {
    let mut mission = VanillaChernarusMission::default();
    mission.on_init(WorldDate::new(2026, 9, 20, 12, 0)).unwrap();

    let p = id("hiker", 1);
    mission
        .create_character(CharacterCreateRequest::new(
            p.clone(),
            Vec3::new(1000.0, 10.0, 1000.0),
            0.0,
        ))
        .unwrap();
    mission.on_client_ready(&p).unwrap();

    // Gentle slope (12 deg): sprint snaps Y to terrain height and advances Z
    let step1 = mission
        .apply_player_input_with_terrain(
            &p.uid,
            &PlayerInputFrame {
                timestamp: 1,
                forward: 1.0,
                strafe: 0.0,
                turn_yaw_delta: 0.0,
                sprint: true,
                walk: false,
                requested_stance: Some(PlayerStance::Erect),
                latest_move_pos: None,
            },
            1.0,
            |_x, z| {
                Some(TerrainSample {
                    height: 10.0 + (z - 1000.0) * 0.2,
                    slope_degrees: 12.0,
                })
            },
        )
        .unwrap();
    assert!(!step1.slope_clamped);
    assert!((step1.base.position.z - 1006.5).abs() < 1e-4);
    assert!((step1.base.position.y - 11.3).abs() < 1e-4);

    // Steep cliff ahead (52 deg uphill): clamps horizontal advance back to prev_pos
    let prev = step1.base.position;
    let step2 = mission
        .apply_player_input_with_terrain(
            &p.uid,
            &PlayerInputFrame {
                timestamp: 2,
                forward: 1.0,
                strafe: 0.0,
                turn_yaw_delta: 0.0,
                sprint: false,
                walk: true,
                requested_stance: Some(PlayerStance::Crouch),
                latest_move_pos: None,
            },
            1.0,
            |_x, z| {
                if z > prev.z + 0.1 {
                    Some(TerrainSample {
                        height: prev.y + 5.0,
                        slope_degrees: 52.0,
                    })
                } else {
                    Some(TerrainSample {
                        height: prev.y,
                        slope_degrees: 12.0,
                    })
                }
            },
        )
        .unwrap();
    assert!(step2.slope_clamped);
    assert_eq!(step2.base.position, prev);
    assert_eq!(step2.base.stance, PlayerStance::Crouch);
}

#[test]
fn starter_equipment_descriptors_expose_slots_and_dimensions() {
    let descs = default_alpha_starting_descriptors();
    assert_eq!(descs.len(), 6);
    assert_eq!(descs[0].classname, "TShirt_Beige");
    assert_eq!(descs[0].attachment_slot_id, Some(attachment_slots::BODY));
    assert_eq!(
        descs[0].dimensions,
        ItemDimensions {
            width: 2,
            height: 2
        }
    );
    assert_eq!(descs[1].classname, "Jeans_Blue");
    assert_eq!(descs[1].attachment_slot_id, Some(attachment_slots::LEGS));
    assert_eq!(descs[2].classname, "AthleticShoes_Blue");
    assert_eq!(descs[2].attachment_slot_id, Some(attachment_slots::FEET));
    assert_eq!(descs[3].classname, "Rag");
    assert_eq!(descs[3].in_cargo_of, Some(ItemSlot::Body));
    assert_eq!(descs[4].classname, "Roadflare");
    assert_eq!(
        descs[4].dimensions,
        ItemDimensions {
            width: 1,
            height: 2
        }
    );
    assert_eq!(descs[5].classname, "Apple");

    let mut mission = VanillaChernarusMission::with_policy(
        WorldInitConfig::chernarus_plus(),
        LoadoutTable::starter_gear_preset(),
        ItemValidator::vanilla_chernarus(),
        SeedPolicy::default(),
    )
    .unwrap();
    mission.on_init(WorldDate::new(2026, 9, 20, 12, 0)).unwrap();
    let p = id("starter", 11);
    mission
        .create_character(CharacterCreateRequest::new(
            p.clone(),
            Vec3::new(6000.0, 10.0, 2000.0),
            0.0,
        ))
        .unwrap();
    let loadout = mission.starting_equip_setup(&p.uid, true).unwrap();
    let from_loadout = loadout.to_equipment_descriptors();
    assert_eq!(from_loadout.len(), 6);
    assert_eq!(from_loadout[0].classname, "TShirt_Beige");
    assert_eq!(from_loadout[1].classname, "Jeans_Blue");
    assert_eq!(from_loadout[2].classname, "AthleticShoes_Blue");
    assert_eq!(from_loadout[3].classname, "Rag");
    assert_eq!(from_loadout[4].classname, "Roadflare");
    assert_eq!(from_loadout[5].classname, "Apple");
}

#[test]
fn multiclient_doors_ground_inventory_chat_and_dirty_logout_rejoin() {
    let dir = TempDir::new("multiclient_rejoin");
    let mut db = FilePlayersDb::open(&dir.0).unwrap();
    db.set_auto_flush(false);

    let mut mission = VanillaChernarusMission::default();
    mission.on_init(WorldDate::new(2026, 9, 20, 12, 0)).unwrap();

    let p1 = id("alpha+1/a=", 101);
    let p2 = id("beta+2/b=", 102);
    let p3 = id("gamma+3/c=", 103);

    mission
        .create_character(CharacterCreateRequest::new(
            p1.clone(),
            Vec3::new(6001.0, 10.0, 2000.0),
            0.0,
        ))
        .unwrap();
    mission.starting_equip_setup(&p1.uid, false).unwrap();
    mission.on_client_ready(&p1).unwrap();

    mission
        .create_character(CharacterCreateRequest::new(
            p2.clone(),
            Vec3::new(6005.0, 10.0, 2000.0),
            0.0,
        ))
        .unwrap();
    mission.starting_equip_setup(&p2.uid, false).unwrap();
    mission.on_client_ready(&p2).unwrap();

    mission
        .create_character(CharacterCreateRequest::new(
            p3.clone(),
            Vec3::new(6200.0, 10.0, 2000.0),
            0.0,
        ))
        .unwrap();
    mission.starting_equip_setup(&p3.uid, false).unwrap();
    mission.on_client_ready(&p3).unwrap();

    let mut rpc = GameplayRpcHandler::new();
    rpc.register_building(BuildingState::new(700, Vec3::new(6000.0, 10.0, 2000.0), 2));
    rpc.register_ground_item(GroundItemEntry {
        object_net_id: 8001,
        classname: "WaterBottle".to_string(),
        position: Vec3::new(6001.5, 10.0, 2000.0),
        health01: 0.85,
    });

    // Door toggle + broadcast descriptor
    let door_out = rpc
        .handle_interact_building(&mission, InteractBuildingRequest::new(&p1.uid, 700, 1))
        .unwrap();
    let desc = door_out.to_broadcast_descriptor();
    assert_eq!(desc.new_state, DoorState::Open);
    assert_eq!(desc.target_uids, vec![p1.uid.clone(), p2.uid.clone()]);

    // Ground pickup by p1 succeeds and removes ground item; duplicate pickup by p2 fails closed
    let pickup = rpc
        .handle_inventory_command(
            &mut mission,
            InventoryCommandRequest::new(
                &p1.uid,
                8001,
                InventoryCommandAction::PickupFromGround {
                    ground_net_id: 8001,
                    to_slot: ItemSlot::Drink,
                    quickbar_slot: Some(5),
                    max_pickup_radius_m: 5.0,
                },
            ),
        )
        .unwrap();
    assert_eq!(pickup.relay_target_uids, vec![p2.uid.clone()]);
    assert_eq!(rpc.ground_items_len(), 0);
    assert!(matches!(
        rpc.handle_inventory_command(
            &mut mission,
            InventoryCommandRequest::new(
                &p2.uid,
                8001,
                InventoryCommandAction::PickupFromGround {
                    ground_net_id: 8001,
                    to_slot: ItemSlot::Drink,
                    quickbar_slot: None,
                    max_pickup_radius_m: 10.0,
                },
            ),
        ),
        Err(GameplayRpcError::GroundItemNotFound {
            object_net_id: 8001
        })
    ));

    // DropToGround spawns item back onto world ground
    rpc.handle_inventory_command(
        &mut mission,
        InventoryCommandRequest::new(
            &p1.uid,
            8002,
            InventoryCommandAction::DropToGround {
                from_slot: ItemSlot::Drink,
                classname: "WaterBottle".to_string(),
                new_ground_net_id: 8002,
                drop_position: Vec3::new(6002.0, 10.0, 2000.0),
            },
        ),
    )
    .unwrap();
    assert_eq!(rpc.ground_item(8002).unwrap().classname, "WaterBottle");

    // ChatMessage(12) Direct vs Global
    let direct_chat = rpc
        .handle_chat_message(&mission, ChatBroadcastRequest::direct(&p1.uid, "hello nearby"))
        .unwrap();
    assert_eq!(direct_chat.channel, ChatChannel::Direct);
    assert_eq!(direct_chat.target_uids, vec![p1.uid.clone(), p2.uid.clone()]);

    let global_chat = rpc
        .handle_chat_message(&mission, ChatBroadcastRequest::global(&p1.uid, "hello chernarus"))
        .unwrap();
    assert_eq!(
        global_chat.target_uids,
        vec![p1.uid.clone(), p2.uid.clone(), p3.uid.clone()]
    );

    // LogoutRequest(132) -> 15s countdown -> tick_logouts marks dirty -> flush_if_dirty -> reopen & rejoin!
    let start = rpc
        .handle_logout_request(
            &mut mission,
            p1.clone(),
            LogoutRequestType::Initiate as i32,
            false,
            KickReason::None,
            Some(&mut db),
            0x6A,
        )
        .unwrap();
    assert!(matches!(start, LogoutRpcOutcome::CountdownStarted { .. }));
    assert_eq!(mission.disconnecting_count(), 1);

    let flushed = rpc.tick_logouts(&mut mission, 15.0, &mut db, 0x6A).unwrap();
    assert_eq!(flushed.len(), 1);
    assert_eq!(mission.disconnecting_count(), 0);
    assert!(db.is_dirty());
    assert!(db.flush_if_dirty().unwrap());

    // Reopen from disk and rejoin p1 cleanly
    let mut reopened = FilePlayersDb::open(&dir.0).unwrap();
    let mut mission2 = VanillaChernarusMission::default();
    mission2.on_init(WorldDate::new(2026, 9, 20, 12, 0)).unwrap();
    let loaded = mission2.load_player_from_db(p1.clone(), &mut reopened).unwrap();
    let DbLoadPlayerResult::LoadedExisting {
        lookup_status,
        record,
        sim,
        ..
    } = loaded
    else {
        panic!("expected restored survivor from players.bin");
    };
    assert_eq!(lookup_status, 1);
    assert_eq!(record.position, Vec3::new(6001.0, 10.0, 2000.0));
    assert_eq!(sim.uid, normalize_uid(&p1.uid).unwrap());
}
