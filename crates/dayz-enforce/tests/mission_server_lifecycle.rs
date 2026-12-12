use dayz_enforce::mission_entry::MissionDate;
use dayz_enforce::mission_server::{
    CharacterCreateRequest, DisconnectOutcome, DisconnectRequest, ItemSlot, ItemValidationError,
    ItemValidator, KickReason, LoadoutTable, MissionError, MissionLifecycle,
    PlayerIdentity, PlayerLifecycleState, RequestedClothing, SeedPolicy, VANILLA_BANDAGE,
    VANILLA_CHEMLIGHTS, VANILLA_PANTS, VANILLA_SHIRTS, VANILLA_SHOES, VanillaChernarusMission,
    Vec3, WorldDate, WorldInitConfig, validate_classname,
};
use std::collections::BTreeSet;

fn id(uid: &str, net: u64) -> PlayerIdentity {
    PlayerIdentity::new(uid, net, format!("Survivor-{uid}"))
}

#[test]
fn vanilla_world_init_config_matches_chernarus_defaults_and_date_reset_rules() {
    let cfg = WorldInitConfig::chernarus_plus();
    assert!(cfg.validate().is_ok());
    assert_eq!(cfg.world_name, "ChernarusPlus");
    assert_eq!(cfg.mission_template, "dayzOffline.chernarusplus");
    assert!(cfg.ce.hive_enabled);
    assert!(cfg.ce.init_offline);
    assert_eq!(cfg.time.reset_month, 9);
    assert_eq!(cfg.time.reset_day, 20);
    assert_eq!(cfg.weather.overcast, 0.45);
    assert_eq!(cfg.weather.fog, 0.05);
    assert_eq!(cfg.weather.rain, 0.0);
    assert_eq!(cfg.weather.snowfall, 0.0);
    assert_eq!(cfg.logout_time_secs, 15);
    assert_eq!(cfg.scheduler_players_per_tick, 5);
    assert_eq!(cfg.default_spawn_pos, [1189.3, 0.0, 5392.48]);

    // Inside [Sep 20 .. Oct 20]: preserved
    for (m, d) in [(9, 20), (9, 30), (10, 1), (10, 20)] {
        let obs = WorldDate::new(2026, m, d, 14, 35);
        let (eff, reset) = cfg.apply_date_reset(obs);
        assert!(!reset, "expected {m}/{d} to be preserved");
        assert_eq!(eff, obs);
    }

    // Outside [Sep 20 .. Oct 20]: reset to (year, 9, 20, hour, minute)
    for (m, d) in [(1, 15), (8, 31), (9, 19), (10, 21), (12, 25)] {
        let obs = WorldDate::new(2026, m, d, 7, 42);
        let (eff, reset) = cfg.apply_date_reset(obs);
        assert!(reset, "expected {m}/{d} to trigger reset");
        assert_eq!(eff, WorldDate::new(2026, 9, 20, 7, 42));
    }

    // Interop with MissionDate
    let md = MissionDate {
        year: 2026,
        month: 9,
        day: 25,
        hour: 16,
        minute: 10,
    };
    let wd: WorldDate = md.into();
    let back: MissionDate = wd.into();
    assert_eq!(back, md);
}

#[test]
fn world_date_rollover_and_config_validation_boundaries() {
    let mut leap = WorldDate::new(2024, 2, 28, 23, 50);
    leap.advance_minutes(20);
    assert_eq!(leap, WorldDate::new(2024, 2, 29, 0, 10));

    let mut non_leap = WorldDate::new(2025, 2, 28, 23, 50);
    non_leap.advance_minutes(20);
    assert_eq!(non_leap, WorldDate::new(2025, 3, 1, 0, 10));

    let mut new_year = WorldDate::new(2026, 12, 31, 23, 59);
    new_year.advance_minutes(1);
    assert_eq!(new_year, WorldDate::new(2027, 1, 1, 0, 0));

    // Invalid configs fail validation
    let mut bad_weather = WorldInitConfig::chernarus_plus();
    bad_weather.weather.snowfall = 0.2; // outside ChernarusPlus (0.0, 0.0) limits
    assert!(bad_weather.validate().is_err());

    let mut bad_accel = WorldInitConfig::chernarus_plus();
    bad_accel.time.day_time_acceleration = f32::NAN;
    assert!(bad_accel.validate().is_err());

    let mut bad_sched = WorldInitConfig::chernarus_plus();
    bad_sched.scheduler_players_per_tick = 0;
    assert!(bad_sched.validate().is_err());
}

#[test]
fn mission_requires_init_before_lifecycle_calls_and_rejects_double_init() {
    let mut mission = VanillaChernarusMission::default();
    assert!(!mission.telemetry().initialized);

    assert_eq!(
        mission.on_update(0.1),
        Err(MissionError::NotInitialized)
    );
    assert_eq!(
        mission.create_character(CharacterCreateRequest::new(
            id("u1", 1),
            Vec3::new(6500.0, 10.0, 2500.0),
            0.0,
        )),
        Err(MissionError::NotInitialized)
    );

    assert!(matches!(
        mission.on_init(WorldDate::new(2026, 2, 30, 12, 0)),
        Err(MissionError::InvalidObservedDate(_))
    ));

    let init = mission
        .on_init(WorldDate::new(2026, 5, 1, 9, 15))
        .expect("valid init");
    assert!(init.ce_initialized_offline);
    assert!(init.date_reset_applied);
    assert_eq!(init.effective_date, WorldDate::new(2026, 9, 20, 9, 15));

    assert_eq!(
        mission.on_init(WorldDate::new(2026, 9, 20, 9, 15)),
        Err(MissionError::AlreadyInitialized)
    );
}

#[test]
fn vanilla_fresh_spawn_loadout_is_deterministic_and_matches_init_c_slots() {
    let mut m1 = VanillaChernarusMission::default();
    let mut m2 = VanillaChernarusMission::default();
    m1.on_init(WorldDate::new(2026, 9, 20, 12, 0)).unwrap();
    m2.on_init(WorldDate::new(2026, 9, 20, 12, 0)).unwrap();

    let req = CharacterCreateRequest::new(
        id("steam-76561198000000001", 101),
        Vec3::new(6063.0, 6.5, 1931.9),
        1.25,
    );
    let c1 = m1.create_character(req.clone()).unwrap();
    let c2 = m2.create_character(req).unwrap();
    assert_eq!(c1, c2);

    let l1 = m1.starting_equip_setup(&c1.uid, false).unwrap();
    let l2 = m2.starting_equip_setup(&c2.uid, false).unwrap();
    assert_eq!(l1, l2);

    // Verify exact vanilla slot rules from init.c
    assert!(VANILLA_SHIRTS.contains(&l1.shirt.classname.as_str()));
    assert!((0.45..=0.65).contains(&l1.shirt.health01));
    assert!(VANILLA_PANTS.contains(&l1.pants.classname.as_str()));
    assert!((0.45..=0.65).contains(&l1.pants.health01));
    assert!(VANILLA_SHOES.contains(&l1.shoes.classname.as_str()));
    assert_eq!(l1.shoes.health01, 1.0);

    assert_eq!(l1.bandage.classname, VANILLA_BANDAGE);
    assert_eq!(l1.bandage.health01, 1.0);
    assert_eq!(l1.bandage.quickbar_slot, Some(2));

    assert!(VANILLA_CHEMLIGHTS.contains(&l1.light.classname.as_str()));
    assert!((0.45..=0.65).contains(&l1.light.health01));
    assert_eq!(l1.light.quickbar_slot, Some(1));

    assert!(matches!(
        l1.food.classname.as_str(),
        "Apple" | "Pear" | "Plum"
    ));
    assert!((0.45..=0.65).contains(&l1.food.health01));
    assert_eq!(l1.food.quickbar_slot, Some(3));

    assert!(l1.drink.is_none());
    assert_eq!(l1.items().count(), 6);
}

#[test]
fn per_player_seed_policy_is_join_order_independent_and_optional_drink_works() {
    let mut table = LoadoutTable::vanilla_chernarus();
    table.drinks.push("SodaCan_Cola".to_string());
    let validator = ItemValidator::vanilla_chernarus();

    let mut m_ab = VanillaChernarusMission::with_policy(
        WorldInitConfig::chernarus_plus(),
        table.clone(),
        validator.clone(),
        SeedPolicy::PerPlayer { base_seed: 99 },
    )
    .unwrap();
    let mut m_ba = VanillaChernarusMission::with_policy(
        WorldInitConfig::chernarus_plus(),
        table,
        validator,
        SeedPolicy::PerPlayer { base_seed: 99 },
    )
    .unwrap();

    m_ab.on_init(WorldDate::new(2026, 9, 20, 12, 0)).unwrap();
    m_ba.on_init(WorldDate::new(2026, 9, 20, 12, 0)).unwrap();

    let pos = Vec3::new(8040.0, 8.0, 3332.0);
    m_ab.create_character(CharacterCreateRequest::new(id("alice", 1), pos, 0.0))
        .unwrap();
    m_ab.create_character(CharacterCreateRequest::new(id("bob", 2), pos, 0.0))
        .unwrap();

    m_ba.create_character(CharacterCreateRequest::new(id("bob", 2), pos, 0.0))
        .unwrap();
    m_ba.create_character(CharacterCreateRequest::new(id("alice", 1), pos, 0.0))
        .unwrap();

    let bob_ab = m_ab.starting_equip_setup("bob", true).unwrap();
    let bob_ba = m_ba.starting_equip_setup("bob", true).unwrap();
    assert_eq!(bob_ab, bob_ba);
    let drink = bob_ab.drink.as_ref().expect("configured drink");
    assert_eq!(drink.classname, "SodaCan_Cola");
    assert!((0.45..=0.65).contains(&drink.health01));
    assert_eq!(bob_ab.items().count(), 7);
}

#[test]
fn safe_item_validation_rejects_malformed_and_disallowed_items() {
    assert_eq!(validate_classname(""), Err(ItemValidationError::EmptyClassname));
    assert!(matches!(
        validate_classname(&"A".repeat(65)),
        Err(ItemValidationError::TooLong { .. })
    ));
    assert!(matches!(
        validate_classname("1BadName"),
        Err(ItemValidationError::InvalidCharacters { .. })
    ));
    assert!(matches!(
        validate_classname("../M4A1"),
        Err(ItemValidationError::InvalidCharacters { .. })
    ));
    assert!(matches!(
        validate_classname("Apple;Drop"),
        Err(ItemValidationError::InvalidCharacters { .. })
    ));

    let mut validator = ItemValidator::vanilla_chernarus();
    assert!(validator.validate(ItemSlot::Body, "TShirt_Black").is_ok());
    assert!(matches!(
        validator.validate(ItemSlot::Body, "M4A1"),
        Err(ItemValidationError::DisallowedForSlot {
            slot: ItemSlot::Body,
            ..
        })
    ));
    // Cross-slot rejection
    assert!(matches!(
        validator.validate(ItemSlot::Body, "Apple"),
        Err(ItemValidationError::DisallowedForSlot {
            slot: ItemSlot::Body,
            ..
        })
    ));

    // Extending validator + table safely
    validator.allow_item(ItemSlot::Drink, "Canteen").unwrap();
    let mut table = LoadoutTable::vanilla_chernarus();
    table.drinks.push("M4A1".to_string());
    assert!(matches!(
        table.validate(&validator),
        Err(ItemValidationError::DisallowedForSlot {
            slot: ItemSlot::Drink,
            ..
        })
    ));

    // Client requesting disallowed custom character / clothing falls back safely and increments telemetry
    let mut mission = VanillaChernarusMission::default();
    mission.on_init(WorldDate::new(2026, 9, 20, 12, 0)).unwrap();

    let mut req = CharacterCreateRequest::new(id("malicious", 7), Vec3::new(1000.0, 5.0, 1000.0), 0.0);
    req.requested_character_type = Some("Infected_Zombie".to_string());
    req.requested_clothing = RequestedClothing {
        body: Some("PlateCarrierVest".to_string()),
        legs: Some("CanvasPantsMidi_Blue".to_string()), // valid
        feet: Some("../bad".to_string()),
    };
    let rec = mission.create_character(req).unwrap();
    assert_ne!(rec.character_type, "Infected_Zombie");
    assert_ne!(rec.selected_shirt, "PlateCarrierVest");
    assert_eq!(rec.selected_pants, "CanvasPantsMidi_Blue");
    assert!(VANILLA_SHOES.contains(&rec.selected_shoes.as_str()));
    assert_eq!(
        mission.telemetry().total_invalid_client_selections_rejected,
        3
    );
}

#[test]
fn client_ready_logout_timer_cancel_and_disconnect_kill_policy() {
    let mut mission = VanillaChernarusMission::default();
    mission.on_init(WorldDate::new(2026, 9, 20, 12, 0)).unwrap();

    let p1 = id("p1", 10);
    let p2 = id("p2", 20);
    let pos = Vec3::new(1189.3, 0.0, 5392.48);

    mission
        .create_character(CharacterCreateRequest::new(p1.clone(), pos, 0.0))
        .unwrap();
    mission
        .create_character(CharacterCreateRequest::new(p2.clone(), pos, 0.0))
        .unwrap();

    // Identity mismatch rejected
    assert_eq!(
        mission.on_client_ready(&id("p1", 999)),
        Err(MissionError::IdentityMismatch {
            uid: "p1".to_string()
        })
    );

    let ready = mission.on_client_ready(&p1).unwrap();
    assert!(!ready.personal_light_enabled); // disable_personal_light = true in serverDZ.cfg
    assert_eq!(ready.lighting_config, 0);
    assert_eq!(ready.respawn_mode, 0);
    assert_eq!(ready.player_list_count, 2);

    mission.on_client_ready(&p2).unwrap();

    // Queued logout for alive p1 with Hive enabled
    let out1 = mission
        .on_client_disconnected(DisconnectRequest::new(p1.clone()))
        .unwrap();
    assert_eq!(
        out1,
        DisconnectOutcome::QueuedLogout {
            uid: "p1".to_string(),
            logout_time_secs: 15
        }
    );
    assert!(matches!(
        mission.player("p1").unwrap().state,
        PlayerLifecycleState::Disconnecting { .. }
    ));

    // Cancel logout restores Ready state
    assert!(mission.cancel_logout("p1").unwrap());
    assert_eq!(mission.player("p1").unwrap().state, PlayerLifecycleState::Ready);

    // Re-queue logout and advance via on_update
    mission
        .on_client_disconnected(DisconnectRequest::new(p1.clone()))
        .unwrap();
    let u1 = mission.on_update(10.0).unwrap();
    assert!(u1.completed_logouts.is_empty());
    let u2 = mission.on_update(5.0).unwrap();
    assert_eq!(u2.completed_logouts, vec!["p1".to_string()]);
    assert!(mission.player("p1").is_none());

    // Unconscious p2 disconnected with auth_failed=false and logout_time=0 is killed on disconnect
    mission.player_mut("p2").unwrap().is_unconscious = true;
    let out2 = mission
        .on_client_disconnected(DisconnectRequest {
            identity: p2,
            logout_time_secs: Some(0),
            auth_failed: false,
            kick_reason: KickReason::None,
        })
        .unwrap();
    assert_eq!(
        out2,
        DisconnectOutcome::ImmediateDisconnect {
            uid: "p2".to_string(),
            killed_on_disconnect: true,
            saved_to_hive: true,
        }
    );

    // Restrained player kicked for ServerShutdown is NOT killed
    let p3 = id("p3", 30);
    mission
        .create_character(CharacterCreateRequest::new(p3.clone(), pos, 0.0))
        .unwrap();
    mission.player_mut("p3").unwrap().is_restrained = true;
    let out3 = mission
        .on_client_disconnected(DisconnectRequest {
            identity: p3,
            logout_time_secs: Some(0),
            auth_failed: true,
            kick_reason: KickReason::ServerShutdown,
        })
        .unwrap();
    assert_eq!(
        out3,
        DisconnectOutcome::ImmediateDisconnect {
            uid: "p3".to_string(),
            killed_on_disconnect: false,
            saved_to_hive: false,
        }
    );
}

#[test]
fn scheduler_round_robin_clock_advance_and_telemetry_snapshot() {
    let mut mission = VanillaChernarusMission::default();
    mission.on_init(WorldDate::new(2026, 9, 20, 12, 0)).unwrap();

    let pos = Vec3::new(1189.3, 0.0, 5392.48);
    let uids: Vec<String> = (1..=7).map(|i| format!("u{i}")).collect();
    for (idx, uid) in uids.iter().enumerate() {
        mission
            .create_character(CharacterCreateRequest::new(id(uid, idx as u64 + 1), pos, 0.0))
            .unwrap();
        mission.starting_equip_setup(uid, true).unwrap();
    }

    // 7 players with SCHEDULER_PLAYERS_PER_TICK=5:
    // After 7 updates (35 player-ticks), every player has been ticked exactly 5 times.
    for _ in 0..7 {
        let summary = mission.on_update(1.0).unwrap();
        assert_eq!(summary.scheduler_players_ticked, 5);
    }
    let counts: BTreeSet<u64> = uids
        .iter()
        .map(|u| mission.player(u).unwrap().ticks_processed)
        .collect();
    assert_eq!(counts, BTreeSet::from([5]));

    // 7s * 12.0 day acceleration = 84s -> +1 world minute (12:01)
    let tel = mission.telemetry();
    assert!(tel.initialized);
    assert_eq!(tel.init_count, 1);
    assert_eq!(tel.active_players, 7);
    assert_eq!(tel.total_characters_created, 7);
    assert_eq!(tel.total_loadouts_equipped, 7);
    assert_eq!(tel.total_updates, 7);
    assert_eq!(tel.total_scheduler_player_ticks, 35);
    assert_eq!(tel.current_date, WorldDate::new(2026, 9, 20, 12, 1));
    assert_eq!(tel.last_spawned_uid.as_deref(), Some("u7"));

    // Telemetry serializes cleanly to JSON
    let json = serde_json::to_string(&tel).unwrap();
    assert!(json.contains("\"total_characters_created\":7"));
}
