//! Offline release-mode server load benchmark for `dayz-enforce`, `dayz-config`,
//! `dayz-pbo`, and `dayz-bootstrap`:
//! - 120-player simulated server tick (`VanillaChernarusMission` + `PlayerEntityState::apply_input`
//!   + `GameplayRpcHandler` + `FilePlayersDb`)
//! - `TypesDatabase::parse_and_validate` + 100k `get(name)` lookups
//! - `dayz_pbo` `Archive::parse` SHA-1 verification + `PboCatalog` 100k lookup throughput

use dayz_config::types_xml::TypesDatabase;
use dayz_enforce::anti_cheat::{
    AntiCheatPolicy, CombatValidationDecision, CombatValidationPolicy, CombatValidator,
    InventoryValidator, MovementCheckOutcome, MovementStance, MovementState, MovementValidator,
};
use dayz_enforce::combat::{
    ArmorProfile, BallisticProfile, HitDamageRequest, HitZone, resolve_hit_against_player,
};
use dayz_enforce::environment::WorldEnvironment;
use dayz_enforce::gameplay_rpc::{
    BuildingState, GameplayRpcHandler, InteractBuildingRequest, InventoryCommandAction,
    InventoryCommandRequest, ScriptRpcRequest,
};
use dayz_enforce::mission_server::{
    CharacterCreateRequest, ItemSlot, MissionLifecycle, PlayerIdentity, VanillaChernarusMission,
    Vec3, WorldDate, WorldInitConfig,
};
use dayz_enforce::player_sim::{PlayerInputFrame, PlayerStance, PlayerVitals};
use dayz_enforce::players_db::{DbBatchCommand, PlayersDbBackend};
use dayz_enforce::script_vm::{
    CompiledScriptProgram, EnforceVmRuntime, ModParamValue, ModRpcDecision, ModRpcRouter,
    ModScriptSource, VmExecContext,
};
use dayz_enforce::storage_file::{AsyncFilePlayersDb, FilePlayersDb};
use dayz_enforce::survival::{ActivityLevel, SurvivalEngine};
use dayz_enforce::world_storage::{
    AsyncWorldObjectStore, PersistedWorldObject, WorldObjectKind, WorldObjectStore,
};
use dayz_pbo::catalog::{PboCatalog, PboCatalogEntry, PboScanConfig};
use dayz_pbo::{Archive, extract_pbo_footer_sha1_from_bytes};
#[cfg(any(windows, target_os = "linux"))]
use dayz_session::rcon::{BeRconCommand, verify_rcon_crc32, write_rcon_frame_into};
#[cfg(any(windows, target_os = "linux"))]
use dayz_session::von::{
    VonCandidate, VonChannel, VonRelayConfig, VonRelayEngine, VonRouteOutcome, VonVoiceFrame,
};
use dayz_world::bubble::SpatialGrid;
use dayz_world::combat_spatial::has_line_of_sight;
use dayz_world::creature_ai::{AiPlayerTarget, CreatureAiWorld, CreatureKind, CreatureSpawnZone};
use dayz_world::entity::EntityRegistry;
use dayz_world::replication_wire::{BuildingDoorState, ReplicationMessage};
use dayz_world::terrain::TerrainHeightfield;
use dayz_world::{
    ClientOutboundBatch, DEFAULT_BUBBLE_RADIUS, EntityKind, MIN_SERVER_STATE_FOR_CREATE, NetId,
    NetworkObjectSpec, PlayerSpawnRequest, ReplicationCapacityStats, ReplicationTickProfile,
    ReplicationWorkerProfile, WorldReplicationRuntime,
};
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::fmt::Write as _;
use std::fs;
use std::hint::black_box;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant};

#[derive(Serialize)]
struct LatencyStats {
    mean_us: f64,
    p50_us: f64,
    p95_us: f64,
    p99_us: f64,
    p99_9_us: f64,
    min_us: f64,
    max_us: f64,
}

fn summarize_us(samples: &[f64]) -> LatencyStats {
    let mut sorted = samples.to_vec();
    sorted.sort_by(|a, b| a.total_cmp(b));
    let n = sorted.len();
    let sum: f64 = sorted.iter().sum();
    let pct = |q: f64| -> f64 {
        let idx = ((n as f64 * q).ceil() as usize)
            .saturating_sub(1)
            .min(n.saturating_sub(1));
        sorted[idx]
    };
    LatencyStats {
        mean_us: sum / (n as f64),
        p50_us: pct(0.50),
        p95_us: pct(0.95),
        p99_us: pct(0.99),
        p99_9_us: pct(0.999),
        min_us: sorted[0],
        max_us: sorted[n - 1],
    }
}

#[derive(Serialize)]
struct EnforceBenchReport {
    players: usize,
    ticks: usize,
    in_memory_tick_stats: LatencyStats,
    apply_input_120p_mean_us: f64,
    rpc_batch_mean_us: f64,
    mission_update_mean_us: f64,
    db_batch_save_12p_mean_us: f64,
    full_tick_with_db_batch_stats: LatencyStats,
    file_db_reload_120p_us: f64,
}

fn temp_bench_dir() -> PathBuf {
    let mut dir = std::env::temp_dir();
    dir.push(format!("dayz_server_load_bench_{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("create temp bench dir");
    dir
}

fn bench_enforce_120_players() -> EnforceBenchReport {
    let num_players = 120usize;
    let ticks = 100usize;
    let temp_dir = temp_bench_dir();

    let mut cfg = WorldInitConfig::chernarus_plus();
    cfg.max_players = num_players;
    let mut mission = VanillaChernarusMission::new(cfg).expect("init mission");
    mission
        .on_init(WorldDate::new(2026, 6, 15, 12, 0))
        .expect("on_init");

    let mut rpc = GameplayRpcHandler::new();
    for b in 0..20u64 {
        let bx = 6400.0 + (b as f32) * 10.0;
        rpc.register_building(BuildingState::new(
            10_000 + b,
            Vec3::new(bx, 10.0, 2400.0),
            4,
        ));
    }

    let mut db = FilePlayersDb::open(&temp_dir).expect("open FilePlayersDb");
    db.set_auto_flush(false);

    let mut player_uids = Vec::with_capacity(num_players);
    let mut db_ids = Vec::with_capacity(num_players);
    for i in 0..num_players {
        let uid = format!("765611980000{:05}", i + 1);
        let identity = PlayerIdentity::new(uid.clone(), (i as u64) + 100, format!("Surv{i}"));
        let pos = Vec3::new(6400.0 + ((i % 20) as f32) * 10.0, 10.0, 2400.0);
        mission
            .create_character(CharacterCreateRequest::new(identity.clone(), pos, 0.0))
            .expect("create_character");
        mission
            .starting_equip_setup(&uid, false)
            .expect("starting_equip_setup");
        mission
            .on_client_ready(&identity)
            .expect("on_client_ready");

        let db_id = db.lookup_or_create_by_uid(&uid).expect("db lookup").id();
        if let Some(sim) = mission.player_sim_mut(&uid) {
            sim.db_player_id = Some(db_id);
        }
        let blob = mission
            .player_sim(&uid)
            .unwrap()
            .to_blob_v2(0x6A)
            .unwrap()
            .to_bytes()
            .unwrap();
        db.save_player(db_id, &blob).unwrap();

        player_uids.push(uid);
        db_ids.push(db_id);
    }
    db.flush().expect("initial db flush");
    db.set_auto_flush(true);

    let mut in_memory_tick_us = Vec::with_capacity(ticks);
    let mut full_tick_us = Vec::with_capacity(ticks);
    let mut total_input_us = 0.0f64;
    let mut total_rpc_us = 0.0f64;
    let mut total_update_us = 0.0f64;
    let mut total_db_us = 0.0f64;

    for tick in 0..ticks {
        let ts = (tick as u32) + 1;
        let t_tick_start = Instant::now();

        // 1) 120-player authoritative input simulation
        let t_in = Instant::now();
        for (idx, uid) in player_uids.iter().enumerate() {
            let input = PlayerInputFrame {
                timestamp: ts,
                forward: 1.0,
                strafe: if (idx + tick) % 2 == 0 { 0.25 } else { -0.25 },
                turn_yaw_delta: 0.02,
                sprint: idx % 3 == 0,
                walk: false,
                requested_stance: if tick % 20 == 0 {
                    Some(PlayerStance::Erect)
                } else {
                    None
                },
                latest_move_pos: None,
            };
            let out = mission.apply_player_input(uid, &input, 0.05).unwrap();
            black_box(out);
        }
        let input_us = t_in.elapsed().as_secs_f64() * 1_000_000.0;
        total_input_us += input_us;

        // 2) Gameplay RPCs (InteractBuilding + InventoryCommand + ScriptRPC)
        let t_rpc = Instant::now();
        for i in 0..10usize {
            let p_idx = (tick + i) % 20;
            let req = InteractBuildingRequest::new(
                player_uids[p_idx].clone(),
                10_000 + (p_idx as u64),
                (tick as u32) % 4,
            );
            // Player might drift >5m after many ticks; ignore OutOfRange after drift while keeping work realistic.
            let _ = black_box(rpc.handle_interact_building(&mission, req));
        }
        for i in 0..5usize {
            let p_idx = (tick * 5 + i) % num_players;
            let uid = &player_uids[p_idx];
            // Toggle BandageDressing quickbar slot 2 <-> 4 via Equip (no inventory growth)
            let req = InventoryCommandRequest::new(
                uid.clone(),
                (p_idx as u64) + 100,
                InventoryCommandAction::Equip {
                    classname: "BandageDressing".to_owned(),
                    from_slot: ItemSlot::Bandage,
                    to_slot: ItemSlot::Bandage,
                    quickbar_slot: Some(if tick % 2 == 0 { 4 } else { 2 }),
                },
            );
            let _ = black_box(rpc.handle_inventory_command(&mut mission, req));
        }
        for i in 0..20usize {
            let p_idx = (tick * 20 + i) % num_players;
            let req = ScriptRpcRequest {
                sender_uid: player_uids[p_idx].clone(),
                rpc_type: 1,
                rpc_target: (p_idx as u64) + 100,
                rpc_params: vec![0xAA; 48],
            };
            let out = rpc.handle_script_rpc(&mission, req).unwrap();
            black_box(out);
        }
        let rpc_us = t_rpc.elapsed().as_secs_f64() * 1_000_000.0;
        total_rpc_us += rpc_us;

        // 3) MissionServer on_update
        let t_upd = Instant::now();
        let summary = mission.on_update(0.05).unwrap();
        black_box(summary);
        let upd_us = t_upd.elapsed().as_secs_f64() * 1_000_000.0;
        total_update_us += upd_us;

        let mem_us = t_tick_start.elapsed().as_secs_f64() * 1_000_000.0;
        in_memory_tick_us.push(mem_us);

        // 4) Rolling FilePlayersDb batch persistence (12 players / tick -> full 120p cycle every 0.5s)
        let t_db = Instant::now();
        let start_idx = (tick * 12) % num_players;
        let mut cmds = Vec::with_capacity(12);
        for offset in 0..12 {
            let idx = (start_idx + offset) % num_players;
            let blob = mission
                .player_sim(&player_uids[idx])
                .unwrap()
                .to_blob_v2(0x6A)
                .unwrap()
                .to_bytes()
                .unwrap();
            cmds.push(DbBatchCommand::Save {
                player_id: db_ids[idx] as i32,
                data: blob,
            });
        }
        let batch_report = db.apply_batch(&cmds).unwrap();
        black_box(batch_report);
        let db_us = t_db.elapsed().as_secs_f64() * 1_000_000.0;
        total_db_us += db_us;

        let full_us = t_tick_start.elapsed().as_secs_f64() * 1_000_000.0;
        full_tick_us.push(full_us);
    }

    let t_reload = Instant::now();
    let reloaded = FilePlayersDb::open(&temp_dir).expect("reload FilePlayersDb");
    let reload_us = t_reload.elapsed().as_secs_f64() * 1_000_000.0;
    black_box(reloaded);

    let _ = fs::remove_dir_all(&temp_dir);

    EnforceBenchReport {
        players: num_players,
        ticks,
        in_memory_tick_stats: summarize_us(&in_memory_tick_us),
        apply_input_120p_mean_us: total_input_us / (ticks as f64),
        rpc_batch_mean_us: total_rpc_us / (ticks as f64),
        mission_update_mean_us: total_update_us / (ticks as f64),
        db_batch_save_12p_mean_us: total_db_us / (ticks as f64),
        full_tick_with_db_batch_stats: summarize_us(&full_tick_us),
        file_db_reload_120p_us: reload_us,
    }
}

#[derive(Serialize)]
struct BatchedDbTickReport {
    players: usize,
    ticks: usize,
    flush_every_n_ticks: usize,
    db_batch_deferred_12p_mean_us: f64,
    full_tick_deferred_flush_stats: LatencyStats,
}

fn bench_batched_db_mode() -> BatchedDbTickReport {
    let num_players = 120usize;
    let ticks = 100usize;
    let flush_every = 20usize;
    let mut temp_dir = std::env::temp_dir();
    temp_dir.push(format!("dayz_server_batched_db_bench_{}", std::process::id()));
    let _ = fs::remove_dir_all(&temp_dir);
    fs::create_dir_all(&temp_dir).expect("create temp dir");

    let mut cfg = WorldInitConfig::chernarus_plus();
    cfg.max_players = num_players;
    let mut mission = VanillaChernarusMission::new(cfg).expect("init mission");
    mission
        .on_init(WorldDate::new(2026, 6, 15, 12, 0))
        .expect("on_init");

    let mut db = FilePlayersDb::open(&temp_dir).expect("open FilePlayersDb");
    db.set_auto_flush(false);

    let mut player_uids = Vec::with_capacity(num_players);
    let mut db_ids = Vec::with_capacity(num_players);
    for i in 0..num_players {
        let uid = format!("765611980000{:05}", i + 1);
        let identity = PlayerIdentity::new(uid.clone(), (i as u64) + 100, format!("Surv{i}"));
        let pos = Vec3::new(6400.0 + ((i % 20) as f32) * 10.0, 10.0, 2400.0);
        mission
            .create_character(CharacterCreateRequest::new(identity.clone(), pos, 0.0))
            .unwrap();
        mission.starting_equip_setup(&uid, false).unwrap();
        mission.on_client_ready(&identity).unwrap();
        let db_id = db.lookup_or_create_by_uid(&uid).unwrap().id();
        if let Some(sim) = mission.player_sim_mut(&uid) {
            sim.db_player_id = Some(db_id);
        }
        let blob = mission
            .player_sim(&uid)
            .unwrap()
            .to_blob_v2(0x6A)
            .unwrap()
            .to_bytes()
            .unwrap();
        db.save_player(db_id, &blob).unwrap();
        player_uids.push(uid);
        db_ids.push(db_id);
    }
    db.flush().unwrap();

    let mut tick_us = Vec::with_capacity(ticks);
    let mut total_db_us = 0.0f64;
    for tick in 0..ticks {
        let ts = (tick as u32) + 1;
        let t_start = Instant::now();
        for (idx, uid) in player_uids.iter().enumerate() {
            let input = PlayerInputFrame {
                timestamp: ts,
                forward: 1.0,
                strafe: if (idx + tick) % 2 == 0 { 0.25 } else { -0.25 },
                turn_yaw_delta: 0.02,
                sprint: idx % 3 == 0,
                walk: false,
                requested_stance: None,
                latest_move_pos: None,
            };
            black_box(mission.apply_player_input(uid, &input, 0.05).unwrap());
        }
        black_box(mission.on_update(0.05).unwrap());

        let t_db = Instant::now();
        let start_idx = (tick * 12) % num_players;
        let mut cmds = Vec::with_capacity(12);
        for offset in 0..12 {
            let idx = (start_idx + offset) % num_players;
            let blob = mission
                .player_sim(&player_uids[idx])
                .unwrap()
                .to_blob_v2(0x6A)
                .unwrap()
                .to_bytes()
                .unwrap();
            cmds.push(DbBatchCommand::Save {
                player_id: db_ids[idx] as i32,
                data: blob,
            });
        }
        black_box(db.apply_batch(&cmds).unwrap());
        if (tick + 1) % flush_every == 0 {
            black_box(db.flush_if_dirty().unwrap());
        }
        total_db_us += t_db.elapsed().as_secs_f64() * 1_000_000.0;
        tick_us.push(t_start.elapsed().as_secs_f64() * 1_000_000.0);
    }
    let _ = db.flush_if_dirty();
    let _ = fs::remove_dir_all(&temp_dir);

    BatchedDbTickReport {
        players: num_players,
        ticks,
        flush_every_n_ticks: flush_every,
        db_batch_deferred_12p_mean_us: total_db_us / (ticks as f64),
        full_tick_deferred_flush_stats: summarize_us(&tick_us),
    }
}

#[derive(Serialize)]
struct TypesXmlBenchReport {
    entry_count: usize,
    xml_bytes: usize,
    parse_iterations: usize,
    parse_and_validate_mean_ms: f64,
    parse_and_validate_entries_per_sec: f64,
    lookup_iterations: usize,
    get_100k_total_us: f64,
    get_lookups_per_sec: f64,
}

fn bench_types_xml() -> TypesXmlBenchReport {
    let entry_count = 2_500usize;
    let mut xml = String::with_capacity(entry_count * 380);
    xml.push_str("<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\n<types>\n");
    let mut names = Vec::with_capacity(entry_count);
    for i in 0..entry_count {
        let name = format!("ItemType_Bench_{i:04}");
        let _ = writeln!(
            xml,
            "  <type name=\"{name}\">\n    <nominal>{}</nominal>\n    <lifetime>14400</lifetime>\n    <restock>1800</restock>\n    <min>{}</min>\n    <quantmin>-1</quantmin>\n    <quantmax>-1</quantmax>\n    <cost>100</cost>\n    <flags count_in_cargo=\"0\" count_in_hoarder=\"0\" count_in_map=\"1\" count_in_player=\"0\" crafted=\"0\" deloot=\"0\"/>\n    <category name=\"tools\"/>\n    <usage name=\"Town\"/>\n    <value name=\"Tier2\"/>\n  </type>",
            10 + (i % 50),
            5 + (i % 5)
        );
        names.push(name);
    }
    xml.push_str("</types>\n");

    let parse_iters = 20usize;
    let warmup = TypesDatabase::parse_and_validate(&xml).expect("warmup parse_and_validate");
    black_box(&warmup);

    let t_parse = Instant::now();
    for _ in 0..parse_iters {
        let db = TypesDatabase::parse_and_validate(black_box(&xml)).unwrap();
        black_box(db);
    }
    let parse_secs = t_parse.elapsed().as_secs_f64();

    let lookup_iters = 100_000usize;
    let mut queries: Vec<&str> = Vec::with_capacity(2048);
    for i in 0..2048 {
        if i % 8 == 0 {
            queries.push("NonExistentItem_Bench");
        } else {
            queries.push(&names[(i * 73) % entry_count]);
        }
    }

    let t_get = Instant::now();
    let mut hits = 0usize;
    for i in 0..lookup_iters {
        if warmup.get(black_box(queries[i & 2047])).is_some() {
            hits += 1;
        }
    }
    let get_secs = t_get.elapsed().as_secs_f64();
    black_box(hits);

    TypesXmlBenchReport {
        entry_count,
        xml_bytes: xml.len(),
        parse_iterations: parse_iters,
        parse_and_validate_mean_ms: (parse_secs * 1_000.0) / (parse_iters as f64),
        parse_and_validate_entries_per_sec: ((entry_count * parse_iters) as f64) / parse_secs,
        lookup_iterations: lookup_iters,
        get_100k_total_us: get_secs * 1_000_000.0,
        get_lookups_per_sec: (lookup_iters as f64) / get_secs,
    }
}

#[derive(Serialize)]
struct PboBenchReport {
    synthetic_pbo_bytes: usize,
    archive_parse_iterations: usize,
    archive_parse_sha1_mb_per_sec: f64,
    archive_parse_mean_us: f64,
    footer_extract_ops_per_sec: f64,
    catalog_entries: usize,
    catalog_lookup_iterations: usize,
    catalog_get_by_name_100k_us: f64,
    catalog_lookups_per_sec: f64,
}

fn build_synthetic_pbo(payload_bytes: usize) -> Vec<u8> {
    let mut data = Vec::with_capacity(payload_bytes + 512);
    data.push(0);
    data.extend_from_slice(&0x5665_7273u32.to_le_bytes());
    data.extend_from_slice(&[0u8; 16]);
    // Extension properties
    data.extend_from_slice(b"product\0dayz\0prefix\0dz\\bench\0\0");
    // 10 entries
    let num_entries = 10usize;
    let per_entry = payload_bytes / num_entries;
    for i in 0..num_entries {
        let name = format!("scripts\\module_{i:02}.c\0");
        data.extend_from_slice(name.as_bytes());
        data.extend_from_slice(&0u32.to_le_bytes()); // method
        data.extend_from_slice(&(per_entry as u32).to_le_bytes()); // original_size
        data.extend_from_slice(&0u32.to_le_bytes()); // reserved
        data.extend_from_slice(&1_700_000_000u32.to_le_bytes()); // timestamp
        data.extend_from_slice(&(per_entry as u32).to_le_bytes()); // stored_size
    }
    // Directory terminator
    data.push(0);
    data.extend_from_slice(&[0u8; 20]);
    for i in 0..num_entries {
        let start = data.len();
        data.resize(start + per_entry, ((i * 31 + 7) & 0xFF) as u8);
    }

    // Use Archive::parse without trailer? No, trailer requires SHA-1; compute SHA-1 using sha2?
    // Wait: PBO trailer uses SHA-1, which Archive::parse verifies internally, and `dayz-bootstrap` doesn't depend on `sha1` directly.
    // Let's check: we can derive the exact SHA-1 via a minimal RFC 3174 SHA-1 helper in this benchmark just to construct a valid signed PBO buffer!
    let digest = sha1_rfc3174(&data);
    data.push(0x00);
    data.extend_from_slice(&digest);
    data
}

fn sha1_rfc3174(input: &[u8]) -> [u8; 20] {
    let mut h: [u32; 5] = [0x67452301, 0xEFCDAB89, 0x98BADCFE, 0x10325476, 0xC3D2E1F0];
    let bit_len = (input.len() as u64) * 8;
    let mut padded = input.to_vec();
    padded.push(0x80);
    while (padded.len() % 64) != 56 {
        padded.push(0);
    }
    padded.extend_from_slice(&bit_len.to_be_bytes());

    for chunk in padded.chunks_exact(64) {
        let mut w = [0u32; 80];
        for i in 0..16 {
            w[i] = u32::from_be_bytes(chunk[i * 4..i * 4 + 4].try_into().unwrap());
        }
        for i in 16..80 {
            w[i] = (w[i - 3] ^ w[i - 8] ^ w[i - 14] ^ w[i - 16]).rotate_left(1);
        }
        let [mut a, mut b, mut c, mut d, mut e] = h;
        for (i, &wi) in w.iter().enumerate() {
            let (f, k) = match i {
                0..=19 => ((b & c) | ((!b) & d), 0x5A827999u32),
                20..=39 => (b ^ c ^ d, 0x6ED9EBA1u32),
                40..=59 => ((b & c) | (b & d) | (c & d), 0x8F1BBCDCu32),
                _ => (b ^ c ^ d, 0xCA62C1D6u32),
            };
            let temp = a
                .rotate_left(5)
                .wrapping_add(f)
                .wrapping_add(e)
                .wrapping_add(k)
                .wrapping_add(wi);
            e = d;
            d = c;
            c = b.rotate_left(30);
            b = a;
            a = temp;
        }
        h[0] = h[0].wrapping_add(a);
        h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(c);
        h[3] = h[3].wrapping_add(d);
        h[4] = h[4].wrapping_add(e);
    }
    let mut out = [0u8; 20];
    for (i, &word) in h.iter().enumerate() {
        out[i * 4..i * 4 + 4].copy_from_slice(&word.to_be_bytes());
    }
    out
}

fn bench_pbo() -> PboBenchReport {
    let pbo_bytes = build_synthetic_pbo(1_000_000);
    let archive = Archive::parse(&pbo_bytes).expect("valid synthetic PBO");
    assert!(archive.checksum_verified);
    black_box(&archive);

    let parse_iters = 50usize;
    let t_parse = Instant::now();
    for _ in 0..parse_iters {
        let a = Archive::parse(black_box(&pbo_bytes)).unwrap();
        black_box(a);
    }
    let parse_secs = t_parse.elapsed().as_secs_f64();

    let footer_iters = 100_000usize;
    let t_footer = Instant::now();
    for _ in 0..footer_iters {
        let sha1 = extract_pbo_footer_sha1_from_bytes("bench.pbo", black_box(&pbo_bytes)).unwrap();
        black_box(sha1);
    }
    let footer_secs = t_footer.elapsed().as_secs_f64();

    let mut catalog = PboCatalog::new();
    let catalog_entries = 100usize;
    let mut names = Vec::with_capacity(catalog_entries);
    for i in 0..catalog_entries {
        let name = format!("dz_mod_{i:03}.pbo");
        let rel = format!("addons\\{name}");
        let digest = Sha256::digest(name.as_bytes());
        let mut sha1 = [0u8; 20];
        sha1.copy_from_slice(&digest[..20]);
        catalog
            .insert(PboCatalogEntry::new(name.clone(), rel, 1_048_576, sha1, Vec::new()).unwrap())
            .unwrap();
        names.push(format!("AddOns\\DZ_MOD_{i:03}.PBO"));
    }

    let lookup_iters = 100_000usize;
    let t_cat = Instant::now();
    let mut found = 0usize;
    for i in 0..lookup_iters {
        let q = &names[i % catalog_entries];
        if catalog.get_by_name(black_box(q)).is_some() {
            found += 1;
        }
    }
    let cat_secs = t_cat.elapsed().as_secs_f64();
    black_box(found);

    PboBenchReport {
        synthetic_pbo_bytes: pbo_bytes.len(),
        archive_parse_iterations: parse_iters,
        archive_parse_sha1_mb_per_sec: ((pbo_bytes.len() * parse_iters) as f64)
            / (1_000_000.0 * parse_secs),
        archive_parse_mean_us: (parse_secs * 1_000_000.0) / (parse_iters as f64),
        footer_extract_ops_per_sec: (footer_iters as f64) / footer_secs,
        catalog_entries,
        catalog_lookup_iterations: lookup_iters,
        catalog_get_by_name_100k_us: cat_secs * 1_000_000.0,
        catalog_lookups_per_sec: (lookup_iters as f64) / cat_secs,
    }
}

#[derive(Serialize)]
struct AsyncDbTickReport {
    players: usize,
    ticks: usize,
    flush_every_n_ticks: usize,
    dirty_updates_per_tick: usize,
    tick_thread_stats: LatencyStats,
    submit_if_dirty_mean_us: f64,
    submit_if_dirty_max_us: f64,
    shutdown_and_flush_us: f64,
    submitted_snapshots: u64,
    disk_writes_completed: u64,
    coalesced_snapshots: u64,
    disk_write_errors: u64,
    sync_flush_tick_mean_us: f64,
    speedup_vs_sync_flush: f64,
}

fn bench_async_db_mode(sync_flush_tick_mean_us: f64) -> AsyncDbTickReport {
    let num_players = 120usize;
    let ticks = 100usize;
    let flush_every = 20usize;
    let dirty_per_tick = 12usize;
    let mut temp_dir = std::env::temp_dir();
    temp_dir.push(format!("dayz_server_async_db_bench_{}", std::process::id()));
    let _ = fs::remove_dir_all(&temp_dir);
    fs::create_dir_all(&temp_dir).expect("create async db temp dir");

    let mut cfg = WorldInitConfig::chernarus_plus();
    cfg.max_players = num_players;
    let mut mission = VanillaChernarusMission::new(cfg).expect("init mission");
    mission
        .on_init(WorldDate::new(2026, 6, 15, 12, 0))
        .expect("on_init");

    let mut db = AsyncFilePlayersDb::open(&temp_dir).expect("open AsyncFilePlayersDb");

    let mut player_uids = Vec::with_capacity(num_players);
    let mut db_ids = Vec::with_capacity(num_players);
    for i in 0..num_players {
        let uid = format!("765611980000{:05}", i + 1);
        let identity = PlayerIdentity::new(uid.clone(), (i as u64) + 100, format!("Surv{i}"));
        let pos = Vec3::new(6400.0 + ((i % 20) as f32) * 10.0, 10.0, 2400.0);
        mission
            .create_character(CharacterCreateRequest::new(identity.clone(), pos, 0.0))
            .unwrap();
        mission.starting_equip_setup(&uid, false).unwrap();
        mission.on_client_ready(&identity).unwrap();
        let db_id = db.lookup_or_create_by_uid(&uid).unwrap().id();
        if let Some(sim) = mission.player_sim_mut(&uid) {
            sim.db_player_id = Some(db_id);
        }
        let blob = mission
            .player_sim(&uid)
            .unwrap()
            .to_blob_v2(0x6A)
            .unwrap()
            .to_bytes()
            .unwrap();
        db.save_player(db_id, &blob).unwrap();
        player_uids.push(uid);
        db_ids.push(db_id);
    }
    db.submit_if_dirty().unwrap();
    db.flush_blocking().unwrap();

    let mut tick_us = Vec::with_capacity(ticks);
    let mut submit_us_samples = Vec::new();
    for tick in 0..ticks {
        let ts = (tick as u32) + 1;
        let t_start = Instant::now();
        for (idx, uid) in player_uids.iter().enumerate() {
            let input = PlayerInputFrame {
                timestamp: ts,
                forward: 1.0,
                strafe: if (idx + tick) % 2 == 0 { 0.25 } else { -0.25 },
                turn_yaw_delta: 0.02,
                sprint: idx % 3 == 0,
                walk: false,
                requested_stance: None,
                latest_move_pos: None,
            };
            black_box(mission.apply_player_input(uid, &input, 0.05).unwrap());
        }
        black_box(mission.on_update(0.05).unwrap());

        let start_idx = (tick * dirty_per_tick) % num_players;
        let mut cmds = Vec::with_capacity(dirty_per_tick);
        for offset in 0..dirty_per_tick {
            let idx = (start_idx + offset) % num_players;
            let blob = mission
                .player_sim(&player_uids[idx])
                .unwrap()
                .to_blob_v2(0x6A)
                .unwrap()
                .to_bytes()
                .unwrap();
            cmds.push(DbBatchCommand::Save {
                player_id: db_ids[idx] as i32,
                data: blob,
            });
        }
        black_box(db.apply_batch(&cmds).unwrap());
        if (tick + 1) % flush_every == 0 {
            let t_sub = Instant::now();
            black_box(db.submit_if_dirty().unwrap());
            submit_us_samples.push(t_sub.elapsed().as_secs_f64() * 1_000_000.0);
        }
        tick_us.push(t_start.elapsed().as_secs_f64() * 1_000_000.0);
    }

    let t_shut = Instant::now();
    let pre_metrics = db.metrics();
    db.shutdown_and_flush().expect("shutdown_and_flush");
    let shutdown_us = t_shut.elapsed().as_secs_f64() * 1_000_000.0;
    let reloaded = FilePlayersDb::open(&temp_dir).expect("reload async players.bin");
    assert_eq!(reloaded.row_count(), num_players);
    let _ = fs::remove_dir_all(&temp_dir);

    let tick_stats = summarize_us(&tick_us);
    let submit_mean = submit_us_samples.iter().sum::<f64>() / (submit_us_samples.len().max(1) as f64);
    let submit_max = submit_us_samples
        .iter()
        .copied()
        .fold(0.0f64, f64::max);

    AsyncDbTickReport {
        players: num_players,
        ticks,
        flush_every_n_ticks: flush_every,
        dirty_updates_per_tick: dirty_per_tick,
        speedup_vs_sync_flush: sync_flush_tick_mean_us / tick_stats.mean_us.max(0.001),
        tick_thread_stats: tick_stats,
        submit_if_dirty_mean_us: submit_mean,
        submit_if_dirty_max_us: submit_max,
        shutdown_and_flush_us: shutdown_us,
        submitted_snapshots: pre_metrics.submitted_snapshots,
        disk_writes_completed: pre_metrics.disk_writes_completed,
        coalesced_snapshots: pre_metrics.coalesced_snapshots,
        disk_write_errors: pre_metrics.disk_write_errors,
        sync_flush_tick_mean_us,
    }
}

#[derive(Serialize)]
struct PboParallelScanReport {
    pbo_count: usize,
    total_bytes: usize,
    total_mb: f64,
    worker_threads: usize,
    full_sha1_seq_ms: f64,
    full_sha1_par_ms: f64,
    full_sha1_speedup: f64,
    full_sha1_seq_mb_per_sec: f64,
    full_sha1_par_mb_per_sec: f64,
    footer_only_seq_ms: f64,
    footer_only_par_ms: f64,
    digest_parity: bool,
}

fn bench_pbo_parallel_scan() -> PboParallelScanReport {
    let pbo_count = 16usize;
    let payload_per_pbo = 2 * 1024 * 1024usize;
    let mut temp_dir = std::env::temp_dir();
    temp_dir.push(format!("dayz_pbo_par_scan_bench_{}", std::process::id()));
    let _ = fs::remove_dir_all(&temp_dir);
    fs::create_dir_all(&temp_dir).expect("create pbo parallel scan dir");

    let base_pbo = build_synthetic_pbo(payload_per_pbo);
    let total_bytes = base_pbo.len() * pbo_count;
    for i in 0..pbo_count {
        let p = temp_dir.join(format!("mod_pack_{i:02}.pbo"));
        fs::write(&p, &base_pbo).expect("write synthetic pbo");
    }

    let worker_threads = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(1);

    let full_cfg = PboScanConfig {
        verify_full_sha1: true,
        ..PboScanConfig::default()
    };
    let footer_cfg = PboScanConfig {
        verify_full_sha1: false,
        ..PboScanConfig::default()
    };

    // Warmup OS cache so we measure pure CPU + buffered read parallel hashing
    let warm = PboCatalog::scan_directory_parallel(&temp_dir, &full_cfg).expect("warmup par scan");
    black_box(&warm);

    let t_seq_full = Instant::now();
    let seq_full = PboCatalog::scan_directory_sequential(&temp_dir, &full_cfg).expect("seq full");
    let full_sha1_seq_ms = t_seq_full.elapsed().as_secs_f64() * 1_000.0;

    let t_par_full = Instant::now();
    let par_full = PboCatalog::scan_directory_parallel(&temp_dir, &full_cfg).expect("par full");
    let full_sha1_par_ms = t_par_full.elapsed().as_secs_f64() * 1_000.0;

    let t_seq_foot = Instant::now();
    let seq_foot = PboCatalog::scan_directory_sequential(&temp_dir, &footer_cfg).expect("seq foot");
    let footer_only_seq_ms = t_seq_foot.elapsed().as_secs_f64() * 1_000.0;

    let t_par_foot = Instant::now();
    let par_foot = PboCatalog::scan_directory_parallel(&temp_dir, &footer_cfg).expect("par foot");
    let footer_only_par_ms = t_par_foot.elapsed().as_secs_f64() * 1_000.0;

    let digest_parity = seq_full.deterministic_digest() == par_full.deterministic_digest()
        && seq_foot.deterministic_digest() == par_foot.deterministic_digest()
        && seq_full.len() == pbo_count;

    let _ = fs::remove_dir_all(&temp_dir);

    let total_mb = (total_bytes as f64) / 1_000_000.0;
    PboParallelScanReport {
        pbo_count,
        total_bytes,
        total_mb,
        worker_threads,
        full_sha1_seq_ms,
        full_sha1_par_ms,
        full_sha1_speedup: full_sha1_seq_ms / full_sha1_par_ms.max(0.001),
        full_sha1_seq_mb_per_sec: total_mb / (full_sha1_seq_ms / 1_000.0),
        full_sha1_par_mb_per_sec: total_mb / (full_sha1_par_ms / 1_000.0),
        footer_only_seq_ms,
        footer_only_par_ms,
        digest_parity,
    }
}

#[derive(Serialize)]
struct SurvivalAndCombatReport {
    players: usize,
    survival_ticks: usize,
    survival_120p_tick_stats: LatencyStats,
    combat_hit_iterations: usize,
    combat_hits_per_sec: f64,
    combat_ns_per_hit: f64,
}

fn bench_survival_and_combat() -> SurvivalAndCombatReport {
    let players = 120usize;
    let ticks = 100usize;
    let engine = SurvivalEngine::default();
    let mut env = WorldEnvironment::chernarus_plus();
    let mut vitals = vec![PlayerVitals::default(); players];
    let mut stamina = vec![100.0f32; players];
    for (i, v) in vitals.iter_mut().enumerate() {
        if i % 6 == 0 {
            v.bleeding_sources = 1;
        }
    }

    let mut tick_us = Vec::with_capacity(ticks);
    for tick in 0..ticks {
        env.step(0.2);
        let t = Instant::now();
        for i in 0..players {
            let act = match (i + tick) % 3 {
                0 => ActivityLevel::Idle,
                1 => ActivityLevel::Walk,
                _ => ActivityLevel::Sprint,
            };
            let out = engine.step_player(
                &mut vitals[i],
                &mut stamina[i],
                &env,
                act,
                i % 10 == 0,
                0.2,
            );
            black_box(out);
        }
        tick_us.push(t.elapsed().as_secs_f64() * 1_000_000.0);
    }

    let zones = [
        HitZone::Head,
        HitZone::Torso,
        HitZone::LeftArm,
        HitZone::RightArm,
        HitZone::LeftLeg,
        HitZone::RightLeg,
    ];
    let rifle = BallisticProfile::rifle_556();
    let combat_iters = 1_000_000usize;
    let mut target_vitals = PlayerVitals::default();
    let mut armor = ArmorProfile::plate_carrier_and_helmet();
    let t_hit = Instant::now();
    for i in 0..combat_iters {
        target_vitals.health = 100.0;
        target_vitals.blood = 5000.0;
        target_vitals.shock = 0.0;
        target_vitals.bleeding_sources = 0;
        armor.armor_durability01 = 1.0;
        let req = HitDamageRequest::from_ballistic(
            Some(1),
            2,
            zones[i % zones.len()],
            rifle,
            ((i % 300) as f32) + 10.0,
            i as u64,
        );
        let out = resolve_hit_against_player(&mut target_vitals, &mut armor, &req);
        black_box(out);
    }
    let hit_secs = t_hit.elapsed().as_secs_f64();

    SurvivalAndCombatReport {
        players,
        survival_ticks: ticks,
        survival_120p_tick_stats: summarize_us(&tick_us),
        combat_hit_iterations: combat_iters,
        combat_hits_per_sec: (combat_iters as f64) / hit_secs,
        combat_ns_per_hit: (hit_secs * 1_000_000_000.0) / (combat_iters as f64),
    }
}

#[derive(Serialize)]
struct AsyncWorldObjectStoreReport {
    object_count: usize,
    ticks: usize,
    dirty_mutations_per_tick: usize,
    flush_every_n_ticks: usize,
    tick_thread_stats: LatencyStats,
    submit_if_dirty_mean_us: f64,
    submit_if_dirty_max_us: f64,
    sync_flush_mean_us: f64,
    shutdown_and_flush_us: f64,
    speedup_vs_sync_flush: f64,
    submitted_snapshots: u64,
    disk_writes_completed: u64,
    coalesced_snapshots: u64,
    disk_write_errors: u64,
    reload_count: usize,
}

fn bench_async_world_object_store() -> AsyncWorldObjectStoreReport {
    let object_count = 2_000usize;
    let ticks = 100usize;
    let dirty_per_tick = 100usize;
    let flush_every = 20usize;

    let mut temp_dir = std::env::temp_dir();
    temp_dir.push(format!("dayz_world_store_bench_{}", std::process::id()));
    let _ = fs::remove_dir_all(&temp_dir);
    fs::create_dir_all(&temp_dir).expect("create world store bench dir");

    let mut store = AsyncWorldObjectStore::open(&temp_dir).expect("open AsyncWorldObjectStore");
    for i in 0..object_count {
        let obj = PersistedWorldObject {
            object_id: (i as u64) + 1,
            kind: match i % 4 {
                0 => WorldObjectKind::DynamicLoot,
                1 => WorldObjectKind::StashContainer,
                2 => WorldObjectKind::DoorState,
                _ => WorldObjectKind::Vehicle,
            },
            classname: match i % 4 {
                0 => "AKM".to_owned(),
                1 => "WoodenCrate".to_owned(),
                2 => "Land_House_1W01".to_owned(),
                _ => "OffroadHatchback".to_owned(),
            },
            position: [6500.0 + ((i % 200) as f32), 10.0, 2400.0 + ((i / 200) as f32)],
            yaw: 0.5,
            health01: 1.0,
            state_flags: 1,
            payload: vec![0xAB; 24],
        };
        store.upsert(obj).unwrap();
    }
    store.flush_blocking().expect("initial world store flush");

    // Measure synchronous flush baseline (5 blocking flushes of the 2,000-object DZWO01 snapshot)
    let mut sync_samples = Vec::with_capacity(5);
    for k in 0..5 {
        let mut obj = store.get((k as u64) + 1).unwrap().clone();
        obj.yaw += 0.1;
        store.upsert(obj).unwrap();
        let t_sync = Instant::now();
        store.flush_blocking().unwrap();
        sync_samples.push(t_sync.elapsed().as_secs_f64() * 1_000_000.0);
    }
    let sync_flush_mean_us = sync_samples.iter().sum::<f64>() / (sync_samples.len() as f64);

    // Measure 100 ticks: 100 dirty mutations/tick + submit_if_dirty() every 20 ticks
    let mut tick_us = Vec::with_capacity(ticks);
    let mut submit_us = Vec::new();
    for tick in 0..ticks {
        let t_tick = Instant::now();
        let start = (tick * dirty_per_tick) % object_count;
        for off in 0..dirty_per_tick {
            let oid = ((start + off) % object_count) as u64 + 1;
            let mut obj = store.get(oid).unwrap().clone();
            obj.position[0] += 0.05;
            obj.state_flags ^= 1;
            store.upsert(obj).unwrap();
        }
        if (tick + 1) % flush_every == 0 {
            let t_sub = Instant::now();
            black_box(store.submit_if_dirty().unwrap());
            submit_us.push(t_sub.elapsed().as_secs_f64() * 1_000_000.0);
        }
        tick_us.push(t_tick.elapsed().as_secs_f64() * 1_000_000.0);
    }

    let pre_stats = store.stats();
    let t_shut = Instant::now();
    store.shutdown_and_flush().expect("shutdown_and_flush world store");
    let shutdown_and_flush_us = t_shut.elapsed().as_secs_f64() * 1_000_000.0;

    let reloaded = AsyncWorldObjectStore::open(&temp_dir).expect("reload world_objects.bin");
    let reload_count = reloaded.len();
    assert_eq!(reload_count, object_count);
    reloaded.shutdown_and_flush().unwrap();
    let _ = fs::remove_dir_all(&temp_dir);

    let tick_stats = summarize_us(&tick_us);
    let submit_mean = submit_us.iter().sum::<f64>() / (submit_us.len().max(1) as f64);
    let submit_max = submit_us.iter().copied().fold(0.0f64, f64::max);

    AsyncWorldObjectStoreReport {
        object_count,
        ticks,
        dirty_mutations_per_tick: dirty_per_tick,
        flush_every_n_ticks: flush_every,
        speedup_vs_sync_flush: sync_flush_mean_us / tick_stats.mean_us.max(0.001),
        tick_thread_stats: tick_stats,
        submit_if_dirty_mean_us: submit_mean,
        submit_if_dirty_max_us: submit_max,
        sync_flush_mean_us,
        shutdown_and_flush_us,
        submitted_snapshots: pre_stats.submitted_snapshots,
        disk_writes_completed: pre_stats.disk_writes_completed,
        coalesced_snapshots: pre_stats.coalesced_snapshots,
        disk_write_errors: pre_stats.disk_write_errors,
        reload_count,
    }
}

const EXACT_30HZ_DEADLINE_US: f64 = 1_000_000.0 / 30.0;
const MAX_MISSED_TICK_SAMPLES: usize = 256;
const MAX_NORMAL_TICK_SAMPLES: usize = 64;

#[derive(Clone, Copy, PartialEq, Eq)]
enum ReplicationMode {
    Parallel,
    Sequential,
}

impl ReplicationMode {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Parallel => "parallel",
            Self::Sequential => "sequential",
        }
    }
}

#[derive(Clone, Copy)]
struct SoakOptions {
    replication_mode: ReplicationMode,
    reuse_batches: bool,
    workers_override: Option<usize>,
    parallel_cutoff: Option<usize>,
    profile_ticks: bool,
    profile_replication: bool,
}

impl Default for SoakOptions {
    fn default() -> Self {
        Self {
            replication_mode: ReplicationMode::Parallel,
            reuse_batches: false,
            workers_override: None,
            parallel_cutoff: None,
            profile_ticks: false,
            profile_replication: false,
        }
    }
}

#[derive(Default, Clone, Copy, Serialize)]
struct TickBreakdownUs {
    environment_and_churn: f64,
    players_and_survival: f64,
    ai_and_mission: f64,
    replication: f64,
}

#[derive(Serialize)]
struct SerializableReplicationWorkerProfile {
    worker_index: usize,
    launch_delay_ns: u64,
    wall_ns: u64,
    thread_cpu_ns: u64,
    sched_wait_ns: u64,
    vol_csw: u64,
    invol_csw: u64,
    client_count: usize,
    refreshes: usize,
    entered_count: usize,
    left_count: usize,
    flushed_creates: usize,
    reliable_packets: usize,
    unreliable_packets: usize,
    bytes_emitted: usize,
}

impl From<&ReplicationWorkerProfile> for SerializableReplicationWorkerProfile {
    fn from(w: &ReplicationWorkerProfile) -> Self {
        Self {
            worker_index: w.worker_index,
            launch_delay_ns: w.launch_delay_ns,
            wall_ns: w.wall_ns,
            thread_cpu_ns: w.thread_cpu_ns,
            sched_wait_ns: w.sched_wait_ns,
            vol_csw: w.vol_csw,
            invol_csw: w.invol_csw,
            client_count: w.client_count,
            refreshes: w.refreshes,
            entered_count: w.entered_count,
            left_count: w.left_count,
            flushed_creates: w.flushed_creates,
            reliable_packets: w.reliable_packets,
            unreliable_packets: w.unreliable_packets,
            bytes_emitted: w.bytes_emitted,
        }
    }
}

#[derive(Serialize)]
struct SerializableReplicationTickProfile {
    used_parallel: bool,
    worker_count: usize,
    client_count: usize,
    dirty_entity_count: usize,
    dirty_slice_count: usize,
    wire_slab_bytes: usize,
    pending_purge_before: usize,
    pending_purge_after: usize,
    prepare_dirty_slab_ns: u64,
    worker_launch_ns: u64,
    worker_join_ns: u64,
    merge_ns: u64,
    finish_tick_ns: u64,
    total_wall_ns: u64,
    main_thread_cpu_ns: u64,
    proc_vol_csw: u64,
    proc_invol_csw: u64,
    slowest_chunk_wall_ns: u64,
    slowest_chunk_cpu_ns: u64,
    workers: Vec<SerializableReplicationWorkerProfile>,
}

impl From<&ReplicationTickProfile> for SerializableReplicationTickProfile {
    fn from(p: &ReplicationTickProfile) -> Self {
        Self {
            used_parallel: p.used_parallel,
            worker_count: p.worker_count,
            client_count: p.client_count,
            dirty_entity_count: p.dirty_entity_count,
            dirty_slice_count: p.dirty_slice_count,
            wire_slab_bytes: p.wire_slab_bytes,
            pending_purge_before: p.pending_purge_before,
            pending_purge_after: p.pending_purge_after,
            prepare_dirty_slab_ns: p.prepare_dirty_slab_ns,
            worker_launch_ns: p.worker_launch_ns,
            worker_join_ns: p.worker_join_ns,
            merge_ns: p.merge_ns,
            finish_tick_ns: p.finish_tick_ns,
            total_wall_ns: p.total_wall_ns,
            main_thread_cpu_ns: p.main_thread_cpu_ns,
            proc_vol_csw: p.proc_vol_csw,
            proc_invol_csw: p.proc_invol_csw,
            slowest_chunk_wall_ns: p.slowest_chunk_wall_ns,
            slowest_chunk_cpu_ns: p.slowest_chunk_cpu_ns,
            workers: p.workers.iter().map(Into::into).collect(),
        }
    }
}

#[derive(Serialize)]
struct SerializableReplicationCapacityStats {
    dirty_wire_slab_cap: usize,
    dirty_slices_cap: usize,
    dirty_entities_cap: usize,
    client_slots_cap: usize,
    total_client_known_cap: usize,
    total_client_dirty_seen_cap: usize,
    total_client_deferred_cap: usize,
    registry_slot_cap: usize,
    spatial_grid_cells: usize,
    pending_purge_cap: usize,
}

impl From<ReplicationCapacityStats> for SerializableReplicationCapacityStats {
    fn from(c: ReplicationCapacityStats) -> Self {
        Self {
            dirty_wire_slab_cap: c.dirty_wire_slab_cap,
            dirty_slices_cap: c.dirty_slices_cap,
            dirty_entities_cap: c.dirty_entities_cap,
            client_slots_cap: c.client_slots_cap,
            total_client_known_cap: c.total_client_known_cap,
            total_client_dirty_seen_cap: c.total_client_dirty_seen_cap,
            total_client_deferred_cap: c.total_client_deferred_cap,
            registry_slot_cap: c.registry_slot_cap,
            spatial_grid_cells: c.spatial_grid_cells,
            pending_purge_cap: c.pending_purge_cap,
        }
    }
}

#[derive(Default)]
struct ReplicationProfileAccumulator {
    samples: usize,
    parallel_ticks: usize,
    sequential_ticks: usize,
    prepare_dirty_slab_ns_sum: u128,
    prepare_dirty_slab_ns_max: u64,
    worker_launch_ns_sum: u128,
    worker_launch_ns_max: u64,
    worker_join_ns_sum: u128,
    worker_join_ns_max: u64,
    merge_ns_sum: u128,
    merge_ns_max: u64,
    finish_tick_ns_sum: u128,
    finish_tick_ns_max: u64,
    total_wall_ns_sum: u128,
    total_wall_ns_max: u64,
    main_thread_cpu_ns_sum: u128,
    main_thread_cpu_ns_max: u64,
    slowest_chunk_wall_ns_sum: u128,
    slowest_chunk_wall_ns_max: u64,
    slowest_chunk_cpu_ns_sum: u128,
    slowest_chunk_cpu_ns_max: u64,
    proc_vol_csw_sum: u64,
    proc_invol_csw_sum: u64,
    slowest_tick_index: usize,
    slowest_tick_wall_ns: u64,
}

impl ReplicationProfileAccumulator {
    fn record(
        &mut self,
        tick: usize,
        p: &ReplicationTickProfile,
        slowest_profile: &mut Option<ReplicationTickProfile>,
    ) {
        self.samples += 1;
        if p.used_parallel {
            self.parallel_ticks += 1;
        } else {
            self.sequential_ticks += 1;
        }
        self.prepare_dirty_slab_ns_sum += u128::from(p.prepare_dirty_slab_ns);
        self.prepare_dirty_slab_ns_max = self.prepare_dirty_slab_ns_max.max(p.prepare_dirty_slab_ns);
        self.worker_launch_ns_sum += u128::from(p.worker_launch_ns);
        self.worker_launch_ns_max = self.worker_launch_ns_max.max(p.worker_launch_ns);
        self.worker_join_ns_sum += u128::from(p.worker_join_ns);
        self.worker_join_ns_max = self.worker_join_ns_max.max(p.worker_join_ns);
        self.merge_ns_sum += u128::from(p.merge_ns);
        self.merge_ns_max = self.merge_ns_max.max(p.merge_ns);
        self.finish_tick_ns_sum += u128::from(p.finish_tick_ns);
        self.finish_tick_ns_max = self.finish_tick_ns_max.max(p.finish_tick_ns);
        self.total_wall_ns_sum += u128::from(p.total_wall_ns);
        self.total_wall_ns_max = self.total_wall_ns_max.max(p.total_wall_ns);
        self.main_thread_cpu_ns_sum += u128::from(p.main_thread_cpu_ns);
        self.main_thread_cpu_ns_max = self.main_thread_cpu_ns_max.max(p.main_thread_cpu_ns);
        self.slowest_chunk_wall_ns_sum += u128::from(p.slowest_chunk_wall_ns);
        self.slowest_chunk_wall_ns_max = self.slowest_chunk_wall_ns_max.max(p.slowest_chunk_wall_ns);
        self.slowest_chunk_cpu_ns_sum += u128::from(p.slowest_chunk_cpu_ns);
        self.slowest_chunk_cpu_ns_max = self.slowest_chunk_cpu_ns_max.max(p.slowest_chunk_cpu_ns);
        self.proc_vol_csw_sum = self.proc_vol_csw_sum.saturating_add(p.proc_vol_csw);
        self.proc_invol_csw_sum = self.proc_invol_csw_sum.saturating_add(p.proc_invol_csw);
        if slowest_profile.is_none() || p.total_wall_ns > self.slowest_tick_wall_ns {
            self.slowest_tick_wall_ns = p.total_wall_ns;
            self.slowest_tick_index = tick;
            *slowest_profile = Some(p.clone());
        }
    }

    fn finish(
        &self,
        slowest_profile: Option<&ReplicationTickProfile>,
        pre_refresh_cap: ReplicationCapacityStats,
        post_refresh_cap: ReplicationCapacityStats,
    ) -> ReplicationProfileSummary {
        let denom = self.samples.max(1) as f64;
        let mean_us = |sum_ns: u128| (sum_ns as f64) / (1_000.0 * denom);
        let max_us = |ns: u64| (ns as f64) / 1_000.0;
        let fallback = ReplicationTickProfile::default();
        let slowest = slowest_profile.unwrap_or(&fallback);
        ReplicationProfileSummary {
            samples: self.samples,
            parallel_ticks: self.parallel_ticks,
            sequential_ticks: self.sequential_ticks,
            mean_prepare_dirty_slab_us: mean_us(self.prepare_dirty_slab_ns_sum),
            max_prepare_dirty_slab_us: max_us(self.prepare_dirty_slab_ns_max),
            mean_worker_launch_us: mean_us(self.worker_launch_ns_sum),
            max_worker_launch_us: max_us(self.worker_launch_ns_max),
            mean_worker_join_us: mean_us(self.worker_join_ns_sum),
            max_worker_join_us: max_us(self.worker_join_ns_max),
            mean_merge_us: mean_us(self.merge_ns_sum),
            max_merge_us: max_us(self.merge_ns_max),
            mean_finish_tick_us: mean_us(self.finish_tick_ns_sum),
            max_finish_tick_us: max_us(self.finish_tick_ns_max),
            mean_total_wall_us: mean_us(self.total_wall_ns_sum),
            max_total_wall_us: max_us(self.total_wall_ns_max),
            mean_main_thread_cpu_us: mean_us(self.main_thread_cpu_ns_sum),
            max_main_thread_cpu_us: max_us(self.main_thread_cpu_ns_max),
            mean_slowest_chunk_wall_us: mean_us(self.slowest_chunk_wall_ns_sum),
            max_slowest_chunk_wall_us: max_us(self.slowest_chunk_wall_ns_max),
            mean_slowest_chunk_cpu_us: mean_us(self.slowest_chunk_cpu_ns_sum),
            max_slowest_chunk_cpu_us: max_us(self.slowest_chunk_cpu_ns_max),
            total_proc_vol_csw: self.proc_vol_csw_sum,
            total_proc_invol_csw: self.proc_invol_csw_sum,
            slowest_replication_tick_index: self.slowest_tick_index,
            slowest_replication_tick: slowest.into(),
            retained_capacity_pre_refresh: pre_refresh_cap.into(),
            retained_capacity_post_refresh: post_refresh_cap.into(),
        }
    }
}

#[derive(Serialize)]
struct ReplicationProfileSummary {
    samples: usize,
    parallel_ticks: usize,
    sequential_ticks: usize,
    mean_prepare_dirty_slab_us: f64,
    max_prepare_dirty_slab_us: f64,
    mean_worker_launch_us: f64,
    max_worker_launch_us: f64,
    mean_worker_join_us: f64,
    max_worker_join_us: f64,
    mean_merge_us: f64,
    max_merge_us: f64,
    mean_finish_tick_us: f64,
    max_finish_tick_us: f64,
    mean_total_wall_us: f64,
    max_total_wall_us: f64,
    mean_main_thread_cpu_us: f64,
    max_main_thread_cpu_us: f64,
    mean_slowest_chunk_wall_us: f64,
    max_slowest_chunk_wall_us: f64,
    mean_slowest_chunk_cpu_us: f64,
    max_slowest_chunk_cpu_us: f64,
    total_proc_vol_csw: u64,
    total_proc_invol_csw: u64,
    slowest_replication_tick_index: usize,
    slowest_replication_tick: SerializableReplicationTickProfile,
    retained_capacity_pre_refresh: SerializableReplicationCapacityStats,
    retained_capacity_post_refresh: SerializableReplicationCapacityStats,
}

#[derive(Serialize)]
struct SoakTickSample {
    tick: usize,
    total_us: f64,
    stages_us: TickBreakdownUs,
    is_client_churn_tick: bool,
    client_count: usize,
    registry_total_count: usize,
    spatial_grid_len: usize,
    changed_entities: usize,
    reliable_packets: usize,
    unreliable_packets: usize,
    bytes_emitted: usize,
    entered_count: usize,
    left_count: usize,
    pending_removals_before: usize,
    pending_removals_after: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    rusage_vol_csw_delta: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    rusage_invol_csw_delta: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    cgroup_throttled_usec_delta: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    cgroup_nr_throttled_delta: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    replication_profile: Option<SerializableReplicationTickProfile>,
}

#[derive(Serialize)]
struct SoakHostMetrics {
    replication_mode: &'static str,
    reuse_batches: bool,
    available_parallelism: usize,
    workers_override: Option<usize>,
    parallel_cutoff: usize,
    profile_ticks: bool,
    profile_replication: bool,
    cpu_model: Option<String>,
    rusage_user_us: Option<u64>,
    rusage_sys_us: Option<u64>,
    rusage_vol_csw: Option<u64>,
    rusage_invol_csw: Option<u64>,
    rusage_minflt: Option<u64>,
    rusage_majflt: Option<u64>,
    cgroup_path: Option<String>,
    cgroup_cpu_max: Option<String>,
    cgroup_usage_usec_delta: Option<u64>,
    cgroup_user_usec_delta: Option<u64>,
    cgroup_system_usec_delta: Option<u64>,
    cgroup_nr_periods_delta: Option<u64>,
    cgroup_nr_throttled_delta: Option<u64>,
    cgroup_throttled_usec_delta: Option<u64>,
}

#[derive(Serialize)]
struct SustainedSoakReport {
    players: usize,
    ticks: usize,
    world_objects: usize,
    ai_agents: usize,
    churn_players_cycled: usize,
    churn_objects_cycled: usize,
    early_window_ticks: &'static str,
    early_window_stats: LatencyStats,
    late_window_ticks: String,
    simulated_seconds: f64,
    wall_seconds: f64,
    deadline_misses: usize,
    longest_consecutive_misses: usize,
    tick_stats: LatencyStats,
    mean_stage_us: TickBreakdownUs,
    slowest_tick_index: usize,
    slowest_tick_stage_us: TickBreakdownUs,
    rss_kib_start: Option<u64>,
    rss_kib_end: Option<u64>,
    peak_rss_kib: Option<u64>,
    late_window_stats: LatencyStats,
    overall_max_tick_us: f64,
    late_to_early_p99_ratio: f64,
    pre_refresh_pending_purge_count: usize,
    pre_refresh_registry_total_count: usize,
    pre_refresh_registry_slot_capacity_len: usize,
    pre_refresh_spatial_grid_len: usize,
    pre_refresh_max_client_dirty_seen: usize,
    post_refresh_flush_us: f64,
    final_registry_total_count: usize,
    final_registry_slot_capacity_len: usize,
    final_spatial_grid_len: usize,
    final_client_count: usize,
    final_pending_purge_count: usize,
    final_ai_agents: usize,
    flatness_passed: bool,
    host_metrics: SoakHostMetrics,
    missed_samples_omitted: usize,
    missed_tick_samples: Vec<SoakTickSample>,
    normal_tick_samples: Vec<SoakTickSample>,
    #[serde(skip_serializing_if = "Option::is_none")]
    replication_profile_summary: Option<ReplicationProfileSummary>,
}

#[derive(Clone, Copy, Default)]
struct RusageSnapshot {
    user_us: u64,
    sys_us: u64,
    vol_csw: u64,
    invol_csw: u64,
    minflt: u64,
    majflt: u64,
}

#[cfg(target_os = "linux")]
fn capture_rusage() -> Option<RusageSnapshot> {
    // SAFETY: `libc::rusage` is a plain C struct safe to zero-initialize before `getrusage`.
    let mut ru: libc::rusage = unsafe { std::mem::zeroed() };
    // SAFETY: `RUSAGE_SELF` writes into the valid local `ru` buffer.
    let rc = unsafe { libc::getrusage(libc::RUSAGE_SELF, &mut ru) };
    if rc != 0 {
        return None;
    }
    let tv_to_us = |tv: libc::timeval| -> u64 {
        (tv.tv_sec.max(0) as u64)
            .saturating_mul(1_000_000)
            .saturating_add(tv.tv_usec.max(0) as u64)
    };
    Some(RusageSnapshot {
        user_us: tv_to_us(ru.ru_utime),
        sys_us: tv_to_us(ru.ru_stime),
        vol_csw: ru.ru_nvcsw.max(0) as u64,
        invol_csw: ru.ru_nivcsw.max(0) as u64,
        minflt: ru.ru_minflt.max(0) as u64,
        majflt: ru.ru_majflt.max(0) as u64,
    })
}

#[cfg(not(target_os = "linux"))]
fn capture_rusage() -> Option<RusageSnapshot> {
    None
}

#[derive(Clone, Copy, Default)]
struct CgroupCpuStat {
    usage_usec: u64,
    user_usec: u64,
    system_usec: u64,
    nr_periods: u64,
    nr_throttled: u64,
    throttled_usec: u64,
}

struct LinuxCgroupReader {
    cgroup_path: Option<String>,
    cpu_max: Option<String>,
    #[cfg(target_os = "linux")]
    stat_file: Option<fs::File>,
    #[cfg(target_os = "linux")]
    buf: [u8; 2048],
}

impl LinuxCgroupReader {
    #[cfg(target_os = "linux")]
    fn open() -> Self {
        let mut cgroup_rel: Option<String> = None;
        if let Ok(raw) = fs::read_to_string("/proc/self/cgroup") {
            for line in raw.lines() {
                if let Some(rest) = line.strip_prefix("0::") {
                    cgroup_rel = Some(rest.trim().to_owned());
                    break;
                }
            }
        }
        let candidate_dir = match cgroup_rel.as_deref() {
            Some(rel) => {
                let trimmed = rel.trim_start_matches('/');
                if trimmed.is_empty() {
                    PathBuf::from("/sys/fs/cgroup")
                } else {
                    PathBuf::from("/sys/fs/cgroup").join(trimmed)
                }
            }
            None => PathBuf::from("/sys/fs/cgroup"),
        };
        let dir = if candidate_dir.join("cpu.stat").is_file() {
            candidate_dir
        } else {
            PathBuf::from("/sys/fs/cgroup")
        };
        let cpu_max = fs::read_to_string(dir.join("cpu.max"))
            .ok()
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty());
        let stat_file = fs::File::open(dir.join("cpu.stat")).ok();
        Self {
            cgroup_path: cgroup_rel,
            cpu_max,
            stat_file,
            buf: [0u8; 2048],
        }
    }

    #[cfg(not(target_os = "linux"))]
    fn open() -> Self {
        Self {
            cgroup_path: None,
            cpu_max: None,
        }
    }

    #[cfg(target_os = "linux")]
    fn read_stat(&mut self) -> Option<CgroupCpuStat> {
        use std::io::{Read as _, Seek as _, SeekFrom};
        let file = self.stat_file.as_mut()?;
        file.seek(SeekFrom::Start(0)).ok()?;
        let n = file.read(&mut self.buf).ok()?;
        let text = std::str::from_utf8(&self.buf[..n]).ok()?;
        let mut out = CgroupCpuStat::default();
        for line in text.lines() {
            let mut parts = line.split_whitespace();
            let (Some(k), Some(v)) = (parts.next(), parts.next()) else {
                continue;
            };
            let Ok(val) = v.parse::<u64>() else {
                continue;
            };
            match k {
                "usage_usec" => out.usage_usec = val,
                "user_usec" => out.user_usec = val,
                "system_usec" => out.system_usec = val,
                "nr_periods" => out.nr_periods = val,
                "nr_throttled" => out.nr_throttled = val,
                "throttled_usec" => out.throttled_usec = val,
                _ => {}
            }
        }
        Some(out)
    }

    #[cfg(not(target_os = "linux"))]
    fn read_stat(&mut self) -> Option<CgroupCpuStat> {
        None
    }
}

#[cfg(target_os = "linux")]
fn linux_cpu_model() -> Option<String> {
    fs::read_to_string("/proc/cpuinfo")
        .ok()?
        .lines()
        .find_map(|line| {
            let (k, v) = line.split_once(':')?;
            (k.trim() == "model name").then(|| v.trim().to_owned())
        })
}

#[cfg(not(target_os = "linux"))]
fn linux_cpu_model() -> Option<String> {
    None
}

#[cfg(target_os = "linux")]
fn linux_memory_kib(field: &str) -> Option<u64> {
    std::fs::read_to_string("/proc/self/status")
        .ok()?
        .lines()
        .find_map(|line| line.strip_prefix(field))?
        .split_whitespace()
        .next()?
        .parse()
        .ok()
}

#[cfg(not(target_os = "linux"))]
fn linux_memory_kib(_field: &str) -> Option<u64> {
    None
}

#[derive(Clone, Copy, Default)]
struct BatchAggregate {
    reliable_packets: usize,
    unreliable_packets: usize,
    bytes_emitted: usize,
    entered_count: usize,
    left_count: usize,
}

fn summarize_batches(batches: &[ClientOutboundBatch]) -> BatchAggregate {
    let mut agg = BatchAggregate::default();
    for b in batches {
        agg.entered_count += b.entered.len();
        agg.left_count += b.left.len();
        agg.reliable_packets += b.reliable_packets.len();
        agg.unreliable_packets += b.unreliable_packets.len();
        for p in &b.reliable_packets {
            agg.bytes_emitted += p.len();
        }
        for p in &b.unreliable_packets {
            agg.bytes_emitted += p.len();
        }
    }
    agg
}

fn bench_sustained_soak(num_players: usize, total_ticks: usize) -> SustainedSoakReport {
    bench_sustained_soak_with_options(num_players, total_ticks, SoakOptions::default())
}

fn bench_sustained_soak_with_options(
    num_players: usize,
    total_ticks: usize,
    options: SoakOptions,
) -> SustainedSoakReport {
    let initial_objects = 2_000 * num_players / 120;
    let ai_agent_count = 500 * num_players / 120;
    let ident_rot = [1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0];

    let mut cfg = WorldInitConfig::chernarus_plus();
    cfg.max_players = num_players;
    let mut mission = VanillaChernarusMission::new(cfg).expect("init soak mission");
    mission
        .on_init(WorldDate::new(2026, 6, 15, 12, 0))
        .expect("on_init");

    let mut world_rt =
        WorldReplicationRuntime::new(MIN_SERVER_STATE_FOR_CREATE, DEFAULT_BUBBLE_RADIUS)
            .expect("create soak WorldReplicationRuntime");
    if let Some(workers) = options.workers_override {
        world_rt.set_parallel_workers(Some(workers));
    }
    if let Some(cutoff) = options.parallel_cutoff {
        world_rt.set_parallel_cutoff(cutoff);
    }
    let available_parallelism = std::thread::available_parallelism()
        .map(usize::from)
        .unwrap_or(1);
    let survival = SurvivalEngine::default();
    let mut env = WorldEnvironment::chernarus_plus();

    struct SoakPeer {
        dpnid: u32,
        uid: String,
        pos: [f32; 3],
        stamina: f32,
    }

    let mut peers = Vec::with_capacity(num_players);
    let mut next_dpnid = 1u32;
    let mut next_uid_seq = 1u64;
    for i in 0..num_players {
        let dpnid = next_dpnid;
        next_dpnid += 1;
        let uid = format!("765611980100{:05}", next_uid_seq);
        next_uid_seq += 1;
        let angle = (i as f32) * 0.25;
        let pos = [
            6500.0 + angle.cos() * 160.0,
            10.0,
            2400.0 + angle.sin() * 160.0,
        ];
        let identity = PlayerIdentity::new(uid.clone(), dpnid as u64, format!("Soak{dpnid}"));
        mission
            .create_character(CharacterCreateRequest::new(
                identity.clone(),
                Vec3::new(pos[0], pos[1], pos[2]),
                0.0,
            ))
            .unwrap();
        mission.starting_equip_setup(&uid, false).unwrap();
        mission.on_client_ready(&identity).unwrap();
        world_rt.register_client(dpnid).unwrap();
        world_rt
            .spawn_player(
                dpnid,
                PlayerSpawnRequest {
                    full_name: format!("Soak{dpnid}"),
                    face: "SurvivorM_Mirek".to_owned(),
                    position: pos,
                    yaw_radians: 0.0,
                    stance: 0,
                    snap_to_terrain: false,
                },
                1,
            )
            .unwrap();
        peers.push(SoakPeer {
            dpnid,
            uid,
            pos,
            stamina: 100.0,
        });
    }

    let mut world_object_ids: Vec<NetId> = Vec::with_capacity(initial_objects);
    for i in 0..initial_objects {
        let pos = [
            6300.0 + ((i % 40) as f32) * 10.0,
            10.0,
            2200.0 + ((i / 40) as f32) * 8.0,
        ];
        let nid = world_rt
            .spawn_world_object(
                NetworkObjectSpec {
                    kind: if i % 4 == 0 {
                        EntityKind::Vehicle
                    } else {
                        EntityKind::Item
                    },
                    shape: "Apple".to_owned(),
                    position: pos,
                    orientation: ident_rot,
                    scale: 1.0,
                    parent_net_id: None,
                    local: true,
                    initial_flags: 0,
                },
                1,
            )
            .unwrap();
        world_object_ids.push(nid);
    }

    let mut ai_world = CreatureAiWorld::new(ai_agent_count);
    ai_world.spawn_from_zones(
        &[CreatureSpawnZone {
            name: "SoakInfected".to_owned(),
            kind: CreatureKind::Infected,
            class_name: "ZmbM_CitizenASkinny".to_owned(),
            center: [6500.0, 10.0, 2400.0],
            radius: 220.0,
            count: ai_agent_count,
        }],
        None,
    );

    let mut tick_us = Vec::with_capacity(total_ticks);
    let mut ai_targets = Vec::with_capacity(num_players);
    let mut reused_batches: Vec<ClientOutboundBatch> = if options.reuse_batches {
        Vec::with_capacity(num_players)
    } else {
        Vec::new()
    };
    let mut missed_tick_samples: Vec<SoakTickSample> = Vec::with_capacity(MAX_MISSED_TICK_SAMPLES);
    let mut normal_tick_samples: Vec<SoakTickSample> = Vec::with_capacity(MAX_NORMAL_TICK_SAMPLES);
    let mut missed_samples_omitted = 0usize;
    let normal_stride = (total_ticks / MAX_NORMAL_TICK_SAMPLES).max(1);
    let mut rep_profile = ReplicationTickProfile::default();
    let mut rep_acc = ReplicationProfileAccumulator::default();
    let mut slowest_rep_profile: Option<ReplicationTickProfile> = None;

    let mut churn_players_cycled = 0usize;
    let mut churn_objects_cycled = 0usize;
    let dt_secs = 1.0f32 / 30.0;

    let mut stage_totals = [Duration::ZERO; 4];
    let mut slowest_stages = stage_totals;
    let mut slowest_tick_index = 0;
    let mut slowest = Duration::ZERO;
    let mut cur_miss_run = 0usize;
    let mut longest_consecutive_misses = 0usize;

    let rss_kib_start = linux_memory_kib("VmRSS:");
    let mut cgroup_reader = LinuxCgroupReader::open();
    let start_rusage = capture_rusage();
    let start_cgroup = cgroup_reader.read_stat();
    let started = Instant::now();
    for tick in 0..total_ticks {
        let now_ms = ((tick as u64) + 1) * 1000 / 30;
        let now_secs = (tick as f64) / 30.0;
        let ts = (tick as u32) + 1;
        let is_client_churn_tick = tick > 0 && tick % 10 == 0;
        let is_normal_sample =
            tick % normal_stride == 0 && normal_tick_samples.len() < MAX_NORMAL_TICK_SAMPLES;

        let (tick_ru_start, tick_cg_start) = if options.profile_ticks {
            (capture_rusage(), cgroup_reader.read_stat())
        } else {
            (None, None)
        };

        let t_tick = Instant::now();

        env.step(f64::from(dt_secs));

        // Periodic join/leave churn: every 10 ticks cycle 2 peers
        if is_client_churn_tick {
            for slot in 0..2 {
                let idx = (tick / 10 + slot) % peers.len();
                let old_dpnid = peers[idx].dpnid;
                let old_uid = peers[idx].uid.clone();
                let old_pos = peers[idx].pos;
                mission
                    .on_client_disconnected(
                        dayz_enforce::mission_server::DisconnectRequest {
                            identity: PlayerIdentity::new(
                                old_uid,
                                old_dpnid as u64,
                                format!("Soak{old_dpnid}"),
                            ),
                            logout_time_secs: Some(0),
                            auth_failed: false,
                            kick_reason: dayz_enforce::mission_server::KickReason::None,
                        },
                    )
                    .unwrap();
                world_rt.unregister_client(old_dpnid).unwrap();

                let new_dpnid = next_dpnid;
                next_dpnid += 1;
                let new_uid = format!("765611980100{:05}", next_uid_seq);
                next_uid_seq += 1;
                let identity =
                    PlayerIdentity::new(new_uid.clone(), new_dpnid as u64, format!("Soak{new_dpnid}"));
                mission
                    .create_character(CharacterCreateRequest::new(
                        identity.clone(),
                        Vec3::new(old_pos[0], old_pos[1], old_pos[2]),
                        0.0,
                    ))
                    .unwrap();
                mission.starting_equip_setup(&new_uid, false).unwrap();
                mission.on_client_ready(&identity).unwrap();
                world_rt.register_client(new_dpnid).unwrap();
                world_rt
                    .spawn_player(
                        new_dpnid,
                        PlayerSpawnRequest {
                            full_name: format!("Soak{new_dpnid}"),
                            face: "SurvivorM_Mirek".to_owned(),
                            position: old_pos,
                            yaw_radians: 0.0,
                            stance: 0,
                            snap_to_terrain: false,
                        },
                        now_ms,
                    )
                    .unwrap();
                peers[idx] = SoakPeer {
                    dpnid: new_dpnid,
                    uid: new_uid,
                    pos: old_pos,
                    stamina: 100.0,
                };
                churn_players_cycled += 1;
            }
        }

        // Spawn/despawn 4 world objects every tick
        for k in 0..4usize {
            let slot = (tick * 4 + k) % world_object_ids.len();
            let old_nid = world_object_ids[slot];
            let _ = world_rt.despawn_world_object(old_nid).unwrap();
            let pos = [
                6300.0 + ((slot % 40) as f32) * 10.0,
                10.0,
                2200.0 + ((slot / 40) as f32) * 8.0,
            ];
            let new_nid = world_rt
                .spawn_world_object(
                    NetworkObjectSpec {
                        kind: EntityKind::Item,
                        shape: "Apple".to_owned(),
                        position: pos,
                        orientation: ident_rot,
                        scale: 1.0,
                        parent_net_id: None,
                        local: true,
                        initial_flags: 0,
                    },
                    now_ms,
                )
                .unwrap();
            world_object_ids[slot] = new_nid;
            churn_objects_cycled += 1;
        }

        // Step players (input + survival + transform) and collect AI targets
        let players_start = Instant::now();
        ai_targets.clear();
        for (idx, peer) in peers.iter_mut().enumerate() {
            let input = PlayerInputFrame {
                timestamp: ts,
                forward: 1.0,
                strafe: if (idx + tick) % 2 == 0 { 0.1 } else { -0.1 },
                turn_yaw_delta: 0.02,
                sprint: false,
                walk: false,
                requested_stance: None,
                latest_move_pos: None,
            };
            let out = mission.apply_player_input(&peer.uid, &input, dt_secs).unwrap();
            peer.pos = [out.position.x, out.position.y, out.position.z];
            if let Some(sim) = mission.player_sim_mut(&peer.uid) {
                let _ = survival.step_player(
                    &mut sim.vitals,
                    &mut peer.stamina,
                    &env,
                    ActivityLevel::Walk,
                    false,
                    dt_secs,
                );
            }
            world_rt
                .update_player_state(peer.dpnid, peer.pos, out.yaw, 0, now_ms)
                .unwrap();
            ai_targets.push(AiPlayerTarget {
                player_id: peer.dpnid as u64,
                position: peer.pos,
                noise_radius: 15.0,
            });
        }

        let ai_start = Instant::now();
        let ai_out = ai_world.tick_ai_parallel(dt_secs, &ai_targets, None, None);
        black_box(ai_out);
        black_box(mission.on_update(dt_secs).unwrap());
        let changed_entities = world_rt.pending_dirty_count();
        let pending_removals_before = world_rt.pending_purge_count();
        let replication_start = Instant::now();

        let (rep_dur, elapsed, batch_agg) = if options.reuse_batches {
            match (options.replication_mode, options.profile_replication) {
                (ReplicationMode::Parallel, false) => {
                    world_rt
                        .tick_replication_parallel_into(now_secs, false, &mut reused_batches)
                        .unwrap();
                }
                (ReplicationMode::Sequential, false) => {
                    world_rt
                        .tick_replication_into(now_secs, false, &mut reused_batches)
                        .unwrap();
                }
                (ReplicationMode::Parallel, true) => {
                    world_rt
                        .tick_replication_parallel_into_profiled(
                            now_secs,
                            false,
                            &mut reused_batches,
                            &mut rep_profile,
                        )
                        .unwrap();
                }
                (ReplicationMode::Sequential, true) => {
                    world_rt
                        .tick_replication_into_profiled(
                            now_secs,
                            false,
                            &mut reused_batches,
                            &mut rep_profile,
                        )
                        .unwrap();
                }
            }
            black_box(&reused_batches);
            let end = Instant::now();
            let rep_dur = end - replication_start;
            let elapsed = end - t_tick;
            let is_missed = elapsed.as_secs_f64() * 1_000_000.0 >= EXACT_30HZ_DEADLINE_US;
            let agg = if is_missed || is_normal_sample {
                Some(summarize_batches(&reused_batches))
            } else {
                None
            };
            (rep_dur, elapsed, agg)
        } else {
            let batches = match (options.replication_mode, options.profile_replication) {
                (ReplicationMode::Parallel, false) => {
                    world_rt.tick_replication_parallel(now_secs, false).unwrap()
                }
                (ReplicationMode::Sequential, false) => {
                    world_rt.tick_replication(now_secs, false).unwrap()
                }
                (ReplicationMode::Parallel, true) => {
                    let mut fresh = Vec::with_capacity(world_rt.client_count());
                    world_rt
                        .tick_replication_parallel_into_profiled(
                            now_secs,
                            false,
                            &mut fresh,
                            &mut rep_profile,
                        )
                        .unwrap();
                    fresh
                }
                (ReplicationMode::Sequential, true) => {
                    let mut fresh = Vec::with_capacity(world_rt.client_count());
                    world_rt
                        .tick_replication_into_profiled(
                            now_secs,
                            false,
                            &mut fresh,
                            &mut rep_profile,
                        )
                        .unwrap();
                    fresh
                }
            };
            black_box(&batches);
            let pre_drop = Instant::now();
            // On normal unsampled ticks far below the 33.3ms budget, drop directly inside the timer
            // (matching baseline allocating-wrapper semantics) with zero batch-inspection work.
            if !is_normal_sample && (pre_drop - t_tick) < Duration::from_millis(15) {
                drop(batches);
                let end = Instant::now();
                (end - replication_start, end - t_tick, None)
            } else {
                let agg = summarize_batches(&batches);
                let drop_start = Instant::now();
                drop(batches);
                let drop_dur = drop_start.elapsed();
                let rep_dur = (pre_drop - replication_start) + drop_dur;
                let elapsed = (replication_start - t_tick) + rep_dur;
                (rep_dur, elapsed, Some(agg))
            }
        };

        let stages = [
            players_start - t_tick,
            ai_start - players_start,
            replication_start - ai_start,
            rep_dur,
        ];
        for (sum, stage_elapsed) in stage_totals.iter_mut().zip(stages) {
            *sum += stage_elapsed;
        }
        if elapsed > slowest {
            slowest = elapsed;
            slowest_tick_index = tick;
            slowest_stages = stages;
        }
        let elapsed_us = elapsed.as_secs_f64() * 1_000_000.0;
        tick_us.push(elapsed_us);

        if options.profile_replication {
            rep_acc.record(tick, &rep_profile, &mut slowest_rep_profile);
        }

        let is_missed = elapsed_us >= EXACT_30HZ_DEADLINE_US;
        if is_missed {
            cur_miss_run += 1;
            if cur_miss_run > longest_consecutive_misses {
                longest_consecutive_misses = cur_miss_run;
            }
        } else {
            cur_miss_run = 0;
        }

        let want_missed = is_missed && missed_tick_samples.len() < MAX_MISSED_TICK_SAMPLES;
        if is_missed && !want_missed {
            missed_samples_omitted += 1;
        }
        let want_normal = !is_missed && is_normal_sample;
        if want_missed || want_normal {
            let (tick_ru_end, tick_cg_end) = if options.profile_ticks {
                (capture_rusage(), cgroup_reader.read_stat())
            } else {
                (None, None)
            };
            let agg = batch_agg.unwrap_or_default();
            let sample = SoakTickSample {
                tick,
                total_us: elapsed_us,
                stages_us: TickBreakdownUs {
                    environment_and_churn: stages[0].as_secs_f64() * 1_000_000.0,
                    players_and_survival: stages[1].as_secs_f64() * 1_000_000.0,
                    ai_and_mission: stages[2].as_secs_f64() * 1_000_000.0,
                    replication: stages[3].as_secs_f64() * 1_000_000.0,
                },
                is_client_churn_tick,
                client_count: world_rt.client_count(),
                registry_total_count: world_rt.registry().total_count(),
                spatial_grid_len: world_rt.spatial_grid().len(),
                changed_entities,
                reliable_packets: agg.reliable_packets,
                unreliable_packets: agg.unreliable_packets,
                bytes_emitted: agg.bytes_emitted,
                entered_count: agg.entered_count,
                left_count: agg.left_count,
                pending_removals_before,
                pending_removals_after: world_rt.pending_purge_count(),
                rusage_vol_csw_delta: tick_ru_start
                    .zip(tick_ru_end)
                    .map(|(a, b)| b.vol_csw.saturating_sub(a.vol_csw)),
                rusage_invol_csw_delta: tick_ru_start
                    .zip(tick_ru_end)
                    .map(|(a, b)| b.invol_csw.saturating_sub(a.invol_csw)),
                cgroup_throttled_usec_delta: tick_cg_start
                    .zip(tick_cg_end)
                    .map(|(a, b)| b.throttled_usec.saturating_sub(a.throttled_usec)),
                cgroup_nr_throttled_delta: tick_cg_start
                    .zip(tick_cg_end)
                    .map(|(a, b)| b.nr_throttled.saturating_sub(a.nr_throttled)),
                replication_profile: options.profile_replication.then(|| (&rep_profile).into()),
            };
            if want_missed {
                missed_tick_samples.push(sample);
            } else {
                normal_tick_samples.push(sample);
            }
        }
    }

    // Stop timed simulation measurements BEFORE the post-churn forced refresh and statistics sort.
    let wall_seconds = started.elapsed().as_secs_f64();
    let end_rusage = capture_rusage();
    let end_cgroup = cgroup_reader.read_stat();

    let pre_refresh_pending_purge_count = world_rt.pending_purge_count();
    let pre_refresh_registry_total_count = world_rt.registry().total_count();
    let pre_refresh_registry_slot_capacity_len = world_rt.registry().slot_capacity_len();
    let pre_refresh_spatial_grid_len = world_rt.spatial_grid().len();
    let pre_refresh_max_client_dirty_seen = world_rt.max_client_dirty_seen_count();
    let pre_refresh_capacity = options
        .profile_replication
        .then(|| world_rt.retained_capacity_stats());

    // One post-churn force_refresh tick flushes all pending_purge Deleted objects from bubbles.
    let flush_start = Instant::now();
    let flush_secs = (total_ticks as f64) / 30.0 + 5.0;
    match (options.replication_mode, options.reuse_batches) {
        (ReplicationMode::Parallel, true) => {
            world_rt
                .tick_replication_parallel_into(flush_secs, true, &mut reused_batches)
                .unwrap();
        }
        (ReplicationMode::Sequential, true) => {
            world_rt
                .tick_replication_into(flush_secs, true, &mut reused_batches)
                .unwrap();
        }
        (ReplicationMode::Parallel, false) => {
            let _ = world_rt.tick_replication_parallel(flush_secs, true).unwrap();
        }
        (ReplicationMode::Sequential, false) => {
            let _ = world_rt.tick_replication(flush_secs, true).unwrap();
        }
    }
    let post_refresh_flush_us = flush_start.elapsed().as_secs_f64() * 1_000_000.0;

    let replication_profile_summary = pre_refresh_capacity.map(|pre_cap| {
        let post_cap = world_rt.retained_capacity_stats();
        rep_acc.finish(slowest_rep_profile.as_ref(), pre_cap, post_cap)
    });

    let early_stats = summarize_us(&tick_us[50..250]);
    let late_stats = summarize_us(&tick_us[total_ticks - 250..]);
    let overall_max_tick_us = tick_us.iter().copied().fold(0.0f64, f64::max);
    let late_to_early_p99_ratio = late_stats.p99_us / early_stats.p99_us.max(0.001);

    let final_registry_total_count = world_rt.registry().total_count();
    let final_registry_slot_capacity_len = world_rt.registry().slot_capacity_len();
    let final_spatial_grid_len = world_rt.spatial_grid().len();
    let final_client_count = world_rt.client_count();
    let final_pending_purge_count = world_rt.pending_purge_count();
    let final_ai_agents = ai_world.len();

    let breakdown = |times: [Duration; 4], samples: usize| {
        let us = times.map(|t| t.as_secs_f64() * 1_000_000.0 / samples as f64);
        TickBreakdownUs {
            environment_and_churn: us[0],
            players_and_survival: us[1],
            ai_and_mission: us[2],
            replication: us[3],
        }
    };
    let flatness_passed = final_client_count == num_players
        && final_registry_total_count == num_players + initial_objects
        && final_pending_purge_count == 0
        && final_registry_total_count == final_registry_slot_capacity_len
        && final_spatial_grid_len == final_registry_total_count
        && final_ai_agents == ai_agent_count
        && late_stats.p99_us <= 15_000.0
        && overall_max_tick_us < 33_333.0;

    let host_metrics = SoakHostMetrics {
        replication_mode: options.replication_mode.as_str(),
        reuse_batches: options.reuse_batches,
        available_parallelism,
        workers_override: world_rt.parallel_workers_override(),
        parallel_cutoff: world_rt.parallel_cutoff(),
        profile_ticks: options.profile_ticks,
        profile_replication: options.profile_replication,
        cpu_model: linux_cpu_model(),
        rusage_user_us: start_rusage
            .zip(end_rusage)
            .map(|(a, b)| b.user_us.saturating_sub(a.user_us)),
        rusage_sys_us: start_rusage
            .zip(end_rusage)
            .map(|(a, b)| b.sys_us.saturating_sub(a.sys_us)),
        rusage_vol_csw: start_rusage
            .zip(end_rusage)
            .map(|(a, b)| b.vol_csw.saturating_sub(a.vol_csw)),
        rusage_invol_csw: start_rusage
            .zip(end_rusage)
            .map(|(a, b)| b.invol_csw.saturating_sub(a.invol_csw)),
        rusage_minflt: start_rusage
            .zip(end_rusage)
            .map(|(a, b)| b.minflt.saturating_sub(a.minflt)),
        rusage_majflt: start_rusage
            .zip(end_rusage)
            .map(|(a, b)| b.majflt.saturating_sub(a.majflt)),
        cgroup_path: cgroup_reader.cgroup_path,
        cgroup_cpu_max: cgroup_reader.cpu_max,
        cgroup_usage_usec_delta: start_cgroup
            .zip(end_cgroup)
            .map(|(a, b)| b.usage_usec.saturating_sub(a.usage_usec)),
        cgroup_user_usec_delta: start_cgroup
            .zip(end_cgroup)
            .map(|(a, b)| b.user_usec.saturating_sub(a.user_usec)),
        cgroup_system_usec_delta: start_cgroup
            .zip(end_cgroup)
            .map(|(a, b)| b.system_usec.saturating_sub(a.system_usec)),
        cgroup_nr_periods_delta: start_cgroup
            .zip(end_cgroup)
            .map(|(a, b)| b.nr_periods.saturating_sub(a.nr_periods)),
        cgroup_nr_throttled_delta: start_cgroup
            .zip(end_cgroup)
            .map(|(a, b)| b.nr_throttled.saturating_sub(a.nr_throttled)),
        cgroup_throttled_usec_delta: start_cgroup
            .zip(end_cgroup)
            .map(|(a, b)| b.throttled_usec.saturating_sub(a.throttled_usec)),
    };

    SustainedSoakReport {
        players: num_players,
        ticks: total_ticks,
        world_objects: initial_objects,
        ai_agents: ai_agent_count,
        churn_players_cycled,
        churn_objects_cycled,
        early_window_ticks: "50..250",
        early_window_stats: early_stats,
        late_window_ticks: format!("{}..{total_ticks}", total_ticks - 250),
        simulated_seconds: total_ticks as f64 / 30.0,
        wall_seconds,
        deadline_misses: tick_us
            .iter()
            .filter(|&&us| us >= EXACT_30HZ_DEADLINE_US)
            .count(),
        longest_consecutive_misses,
        rss_kib_start,
        rss_kib_end: linux_memory_kib("VmRSS:"),
        peak_rss_kib: linux_memory_kib("VmHWM:"),
        tick_stats: summarize_us(&tick_us),
        mean_stage_us: breakdown(stage_totals, total_ticks),
        slowest_tick_index,
        slowest_tick_stage_us: breakdown(slowest_stages, 1),
        late_window_stats: late_stats,
        overall_max_tick_us,
        late_to_early_p99_ratio,
        pre_refresh_pending_purge_count,
        pre_refresh_registry_total_count,
        pre_refresh_registry_slot_capacity_len,
        pre_refresh_spatial_grid_len,
        pre_refresh_max_client_dirty_seen,
        post_refresh_flush_us,
        final_registry_total_count,
        final_registry_slot_capacity_len,
        final_spatial_grid_len,
        final_client_count,
        final_pending_purge_count,
        final_ai_agents,
        flatness_passed,
        host_metrics,
        missed_samples_omitted,
        missed_tick_samples,
        normal_tick_samples,
        replication_profile_summary,
    }
}

#[derive(Serialize)]
struct BerconCaseReport {
    case_name: &'static str,
    frame_bytes: usize,
    iterations: usize,
    encode_packets_per_sec: f64,
    encode_ns_per_op: f64,
    encode_mb_per_sec: f64,
    verify_packets_per_sec: f64,
    verify_ns_per_op: f64,
    verify_mb_per_sec: f64,
}

#[derive(Serialize)]
struct BerconCodecReport {
    cases: Vec<BerconCaseReport>,
    command_parse_ops_per_sec: f64,
}

#[cfg(any(windows, target_os = "linux"))]
fn bench_bercon_case(
    case_name: &'static str,
    packet_type: u8,
    body: &[u8],
    iterations: usize,
) -> BerconCaseReport {
    let mut scratch = [0u8; 2048];
    let frame_bytes = write_rcon_frame_into(&mut scratch, packet_type, body).expect("encode rcon");
    let ref_frame = scratch[..frame_bytes].to_vec();

    // Warmup
    for _ in 0..1_000 {
        let n = write_rcon_frame_into(black_box(&mut scratch), packet_type, black_box(body)).unwrap();
        black_box(n);
        let p = verify_rcon_crc32(black_box(&ref_frame)).unwrap();
        black_box(p);
    }

    let t_enc = Instant::now();
    for _ in 0..iterations {
        let n = write_rcon_frame_into(black_box(&mut scratch), packet_type, black_box(body)).unwrap();
        black_box(n);
    }
    let enc_secs = t_enc.elapsed().as_secs_f64();

    let t_ver = Instant::now();
    for _ in 0..iterations {
        let p = verify_rcon_crc32(black_box(&ref_frame)).unwrap();
        black_box(p);
    }
    let ver_secs = t_ver.elapsed().as_secs_f64();

    let total_bytes = (frame_bytes * iterations) as f64;
    BerconCaseReport {
        case_name,
        frame_bytes,
        iterations,
        encode_packets_per_sec: (iterations as f64) / enc_secs,
        encode_ns_per_op: (enc_secs * 1_000_000_000.0) / (iterations as f64),
        encode_mb_per_sec: total_bytes / (1_000_000.0 * enc_secs),
        verify_packets_per_sec: (iterations as f64) / ver_secs,
        verify_ns_per_op: (ver_secs * 1_000_000_000.0) / (iterations as f64),
        verify_mb_per_sec: total_bytes / (1_000_000.0 * ver_secs),
    }
}

#[cfg(any(windows, target_os = "linux"))]
fn bench_bercon_codec() -> BerconCodecReport {
    let keepalive_body = [0x01u8];
    let cmd_body = b"\x02players";
    let mut multipart_body = Vec::with_capacity(1024 + 4);
    multipart_body.extend_from_slice(&[0x03, 0x00, 0x04, 0x00]);
    multipart_body.resize(multipart_body.len() + 1024, b'X');

    let cases = vec![
        bench_bercon_case("keepalive_9b", 0x01, &keepalive_body, 200_000),
        bench_bercon_case("command_players_16b", 0x01, cmd_body, 200_000),
        bench_bercon_case("multipart_chunk_1036b", 0x01, &multipart_body, 100_000),
    ];

    let cmds = [
        "players",
        "say -1 Server restart in 5 minutes",
        "kick 3 High ping",
        "ban 4 60 Rule violation",
        "reloadbans",
        "#shutdown",
    ];
    let parse_iters = 200_000usize;
    let t_parse = Instant::now();
    for i in 0..parse_iters {
        let parsed = BeRconCommand::parse(black_box(cmds[i % cmds.len()]));
        black_box(parsed);
    }
    let parse_secs = t_parse.elapsed().as_secs_f64();

    BerconCodecReport {
        cases,
        command_parse_ops_per_sec: (parse_iters as f64) / parse_secs,
    }
}

#[cfg(not(any(windows, target_os = "linux")))]
fn bench_bercon_codec() -> BerconCodecReport {
    BerconCodecReport {
        cases: Vec::new(),
        command_parse_ops_per_sec: 0.0,
    }
}

#[derive(Serialize)]
struct AntiCheatBenchReport {
    movement_iterations: usize,
    movement_ns_per_op: f64,
    movement_ops_per_sec: f64,
    movement_accepted: usize,
    movement_clamped: usize,
    movement_rejected: usize,
    inventory_iterations: usize,
    inventory_ns_per_op: f64,
    inventory_ops_per_sec: f64,
    inventory_accepted: usize,
    inventory_denied: usize,
    under_50ns_target_met: bool,
}

fn bench_movement_anticheat() -> AntiCheatBenchReport {
    let mut mv = MovementValidator::new(AntiCheatPolicy::default());
    let mut state = MovementState::new([6500.0, 10.0, 2400.0]);
    let mov_iters = 1_000_000usize;
    let mut mov_accepted = 0usize;
    let mut mov_clamped = 0usize;
    let mut mov_rejected = 0usize;

    // Warmup
    for _ in 0..1_000 {
        let mut s = state;
        black_box(mv.validate_step(&mut s, [6500.3, 10.0, 2400.0], MovementStance::ErectSprint, 0.05));
    }

    let t_mov = Instant::now();
    for i in 0..mov_iters {
        let mod100 = i % 100;
        let (dx, stance) = if mod100 < 90 {
            (0.25, MovementStance::ErectSprint)
        } else if mod100 < 99 {
            (2.4, MovementStance::Prone)
        } else {
            (100.0, MovementStance::ErectSprint)
        };
        let next = [
            state.last_accepted_pos[0] + dx,
            10.0,
            state.last_accepted_pos[2],
        ];
        match mv.validate_step(black_box(&mut state), black_box(next), stance, 0.05) {
            MovementCheckOutcome::Accepted => mov_accepted += 1,
            MovementCheckOutcome::Clamped { .. } => mov_clamped += 1,
            MovementCheckOutcome::RejectedDisconnect { .. } => {
                mov_rejected += 1;
                state = MovementState::new([6500.0, 10.0, 2400.0]);
            }
        }
        if state.last_accepted_pos[0] > 14_000.0 {
            state.last_accepted_pos[0] = 6500.0;
        }
    }
    let mov_secs = t_mov.elapsed().as_secs_f64();

    let mut inv = InventoryValidator::new(AntiCheatPolicy::default());
    let inv_iters = 1_000_000usize;
    let mut inv_accepted = 0usize;
    let mut inv_denied = 0usize;
    let parent_chain = |id: u64| -> Option<u64> {
        if id > 1 && id <= 10 {
            Some(id - 1)
        } else {
            None
        }
    };

    let t_inv = Instant::now();
    for i in 0..inv_iters {
        let mode = i % 10;
        let ok = if mode < 7 {
            inv.check_reach([6500.0, 10.0, 2400.0], [6502.5, 10.0, 2401.0], None)
                .is_ok()
                && inv
                    .validate_container_nesting(99, Some(6), parent_chain)
                    .is_ok()
                && inv.validate_stack_and_capacity(12, 1, true).is_ok()
        } else if mode < 9 {
            // Out-of-reach denial (> 4.5m)
            inv.check_reach([6500.0, 10.0, 2400.0], [6510.0, 10.0, 2400.0], None)
                .is_ok()
        } else {
            // Container self-nesting cycle denial
            inv.validate_container_nesting(3, Some(6), parent_chain)
                .is_ok()
        };
        if ok {
            inv_accepted += 1;
        } else {
            inv_denied += 1;
        }
    }
    let inv_secs = t_inv.elapsed().as_secs_f64();

    let movement_ns_per_op = (mov_secs * 1_000_000_000.0) / (mov_iters as f64);
    let inventory_ns_per_op = (inv_secs * 1_000_000_000.0) / (inv_iters as f64);

    AntiCheatBenchReport {
        movement_iterations: mov_iters,
        movement_ns_per_op,
        movement_ops_per_sec: (mov_iters as f64) / mov_secs,
        movement_accepted: mov_accepted,
        movement_clamped: mov_clamped,
        movement_rejected: mov_rejected,
        inventory_iterations: inv_iters,
        inventory_ns_per_op,
        inventory_ops_per_sec: (inv_iters as f64) / inv_secs,
        inventory_accepted: inv_accepted,
        inventory_denied: inv_denied,
        under_50ns_target_met: movement_ns_per_op < 50.0 && inventory_ns_per_op < 50.0,
    }
}

#[derive(Serialize)]
struct VonRelayBenchReport {
    peers: usize,
    iterations: usize,
    active_240p_route_ns_per_op: f64,
    active_240p_frames_per_sec: f64,
    disable_von_ns_per_op: f64,
    disable_von_ops_per_sec: f64,
    avg_recipients_per_frame: f64,
    sender_excluded: bool,
}

#[cfg(any(windows, target_os = "linux"))]
fn bench_von_proximity_relay_240p() -> VonRelayBenchReport {
    let num_peers = 240usize;
    let mut cfg = VonRelayConfig::default();
    cfg.packet_limit.burst = 10_000;
    cfg.packet_limit.rate_per_sec = 100_000;
    cfg.byte_limit.burst = 10_000_000;
    cfg.byte_limit.rate_per_sec = 100_000_000;

    let mut engine = VonRelayEngine::with_capacity(num_peers, cfg);
    let mut candidates = Vec::with_capacity(num_peers);
    for i in 0..num_peers {
        let dpnid = (i as u32) + 1;
        let angle = (i as f32) * 0.25;
        let radius = ((i % 10) as f32) * 12.0;
        let pos = [
            6500.0 + angle.cos() * radius,
            10.0,
            2400.0 + angle.sin() * radius,
        ];
        engine.register_peer(dpnid, pos);
        candidates.push(VonCandidate {
            dpnid,
            pos,
            radio_freq_khz: if i % 4 == 0 { Some(87800) } else { None },
        });
    }

    let payload = [0xAAu8; 80];
    let mut out_recipients = Vec::with_capacity(num_peers);
    let iters = 100_000usize;
    let mut total_recipients = 0usize;
    let mut sender_excluded = true;

    let t_active = Instant::now();
    for i in 0..iters {
        let sender_idx = i % num_peers;
        let sender_dpnid = (sender_idx as u32) + 1;
        let channel = if i % 10 == 0 {
            VonChannel::Radio { freq_khz: 87800 }
        } else {
            VonChannel::Direct
        };
        let frame = VonVoiceFrame::new(sender_dpnid, channel, i as u32, 20, &payload);
        let outcome = engine.route_with_candidates(
            black_box(&frame),
            candidates[sender_idx].pos,
            black_box(&candidates),
            (i as u64) * 1_000,
            &mut out_recipients,
        );
        if let VonRouteOutcome::Relayed { recipient_count } = outcome {
            total_recipients += recipient_count;
            if out_recipients.contains(&sender_dpnid) {
                sender_excluded = false;
            }
        }
        black_box(&out_recipients);
    }
    let active_secs = t_active.elapsed().as_secs_f64();

    let disabled_cfg = VonRelayConfig {
        disable_von: true,
        ..Default::default()
    };
    let mut disabled_engine = VonRelayEngine::with_capacity(1, disabled_cfg);
    let frame_dis = VonVoiceFrame::new(1, VonChannel::Direct, 1, 20, &payload);
    let t_dis = Instant::now();
    for i in 0..iters {
        let out = disabled_engine.route_with_candidates(
            black_box(&frame_dis),
            candidates[0].pos,
            black_box(&candidates),
            (i as u64) * 1_000,
            &mut out_recipients,
        );
        black_box(out);
    }
    let dis_secs = t_dis.elapsed().as_secs_f64();

    VonRelayBenchReport {
        peers: num_peers,
        iterations: iters,
        active_240p_route_ns_per_op: (active_secs * 1_000_000_000.0) / (iters as f64),
        active_240p_frames_per_sec: (iters as f64) / active_secs,
        disable_von_ns_per_op: (dis_secs * 1_000_000_000.0) / (iters as f64),
        disable_von_ops_per_sec: (iters as f64) / dis_secs,
        avg_recipients_per_frame: (total_recipients as f64) / (iters as f64),
        sender_excluded,
    }
}

#[cfg(not(any(windows, target_os = "linux")))]
fn bench_von_proximity_relay_240p() -> VonRelayBenchReport {
    VonRelayBenchReport {
        peers: 0,
        iterations: 0,
        active_240p_route_ns_per_op: 0.0,
        active_240p_frames_per_sec: 0.0,
        disable_von_ns_per_op: 0.0,
        disable_von_ops_per_sec: 0.0,
        avg_recipients_per_frame: 0.0,
        sender_excluded: true,
    }
}

#[derive(Serialize)]
struct MpSync240pReport {
    players: usize,
    ticks: usize,
    tick_stats: LatencyStats,
    self_echo_packets: usize,
    final_pending_purge_count: usize,
    final_registry_total_count: usize,
    final_registry_slot_capacity_len: usize,
    final_spatial_grid_len: usize,
    gates_passed: bool,
}

fn bench_mp_sync_240p_remote_updates() -> MpSync240pReport {
    let num_players = 240usize;
    let ticks = 250usize;
    let ident_rot = [1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0];

    let mut rt = WorldReplicationRuntime::new(MIN_SERVER_STATE_FOR_CREATE, 250.0)
        .expect("create 240p WorldReplicationRuntime");
    let (building_net_id, _) = rt
        .spawn_building(
            [6500.0, 10.0, 2400.0],
            ident_rot,
            "Land_House_1W01",
            vec![BuildingDoorState::closed(false); 4],
            1,
        )
        .expect("spawn interactive building");

    let mut peers: Vec<(u32, NetId, u64, [f32; 3])> = Vec::with_capacity(num_players);
    let mut next_dpnid = 1u32;
    for i in 0..num_players {
        let dpnid = next_dpnid;
        next_dpnid += 1;
        let angle = (i as f32) * 0.25;
        let radius = ((i % 15) as f32) * 14.0;
        let pos = [
            6500.0 + angle.cos() * radius,
            10.0,
            2400.0 + angle.sin() * radius,
        ];
        rt.register_client(dpnid).unwrap();
        let res = rt
            .spawn_player(
                dpnid,
                PlayerSpawnRequest {
                    full_name: format!("Mp240_{dpnid}"),
                    face: "SurvivorM_Mirek".to_owned(),
                    position: pos,
                    yaw_radians: angle,
                    stance: 0,
                    snap_to_terrain: false,
                },
                1,
            )
            .unwrap();
        peers.push((dpnid, res.net_id, res.object_id, pos));
    }

    let mut batches: Vec<ClientOutboundBatch> = Vec::with_capacity(num_players);
    let mut tick_us = Vec::with_capacity(ticks);
    let mut self_echo_packets = 0usize;

    for tick in 0..ticks {
        let now_ms = ((tick as u64) + 2) * 33;
        let now_secs = (tick as f64) / 30.0;
        let t_tick = Instant::now();

        if tick > 0 && tick % 10 == 0 {
            let slot = (tick / 10) % peers.len();
            let (old_dpnid, _, _, pos) = peers[slot];
            rt.unregister_client(old_dpnid).unwrap();
            let new_dpnid = next_dpnid;
            next_dpnid += 1;
            rt.register_client(new_dpnid).unwrap();
            let res = rt
                .spawn_player(
                    new_dpnid,
                    PlayerSpawnRequest {
                        full_name: format!("Mp240_{new_dpnid}"),
                        face: "SurvivorM_Mirek".to_owned(),
                        position: pos,
                        yaw_radians: 0.0,
                        stance: 0,
                        snap_to_terrain: false,
                    },
                    now_ms,
                )
                .unwrap();
            peers[slot] = (new_dpnid, res.net_id, res.object_id, pos);
        }

        for (idx, (dpnid, _, _, pos)) in peers.iter_mut().enumerate() {
            let angle = (tick as f32) * 0.05 + (idx as f32) * 0.1;
            pos[0] += angle.cos() * 0.15;
            pos[2] += angle.sin() * 0.15;
            rt.update_player_state(*dpnid, *pos, angle, 0, now_ms)
                .unwrap();
        }
        if tick % 5 == 0 {
            let _ = rt
                .set_building_door_state(building_net_id, tick % 4, tick % 2 == 0, now_ms)
                .unwrap();
        }

        rt.tick_replication_parallel_into(now_secs, false, &mut batches)
            .unwrap();
        tick_us.push(t_tick.elapsed().as_secs_f64() * 1_000_000.0);

        if tick + 1 == ticks {
            for b in &batches {
                if let Some(&(_, own_net_id, own_obj_id, _)) =
                    peers.iter().find(|&&(d, _, _, _)| d == b.dpnid)
                {
                    if b.entered.contains(&own_net_id) {
                        self_echo_packets += 1;
                    }
                    for pkt in b.reliable_packets.iter().chain(b.unreliable_packets.iter()) {
                        match ReplicationMessage::decode_framed(pkt) {
                            Ok(ReplicationMessage::CreateDayZPlayer(m))
                                if m.vehicle.object_id == own_obj_id =>
                            {
                                self_echo_packets += 1;
                            }
                            Ok(ReplicationMessage::UpdateDayZPlayer(m))
                                if m.object_id == own_obj_id =>
                            {
                                self_echo_packets += 1;
                            }
                            Ok(ReplicationMessage::SelectPlayer(_)) => {
                                self_echo_packets += 1;
                            }
                            _ => {}
                        }
                    }
                }
            }
        }
    }

    // Settle deleted objects after final churn tick
    rt.tick_replication_parallel_into((ticks as f64) / 30.0 + 5.0, true, &mut batches)
        .unwrap();

    let stats = summarize_us(&tick_us);
    let final_pending_purge_count = rt.pending_purge_count();
    let final_registry_total_count = rt.registry().total_count();
    let final_registry_slot_capacity_len = rt.registry().slot_capacity_len();
    let final_spatial_grid_len = rt.spatial_grid().len();
    let gates_passed = self_echo_packets == 0
        && stats.p99_us <= 12_000.0
        && stats.max_us < 33_333.0
        && final_pending_purge_count == 0
        && final_registry_total_count == final_registry_slot_capacity_len
        && final_spatial_grid_len == final_registry_total_count;

    MpSync240pReport {
        players: num_players,
        ticks,
        tick_stats: stats,
        self_echo_packets,
        final_pending_purge_count,
        final_registry_total_count,
        final_registry_slot_capacity_len,
        final_spatial_grid_len,
        gates_passed,
    }
}

#[derive(Serialize)]
struct CombatAnticheatAndLosReport {
    melee_iterations: usize,
    melee_ns_per_op: f64,
    melee_ops_per_sec: f64,
    melee_allowed: usize,
    melee_denied: usize,
    firearm_iterations: usize,
    firearm_ns_per_op: f64,
    firearm_ops_per_sec: f64,
    firearm_allowed: usize,
    firearm_denied: usize,
    los_entities: usize,
    los_queries: usize,
    los_us_per_op: f64,
    los_queries_per_sec: f64,
    los_clear: usize,
    los_blocked: usize,
    los_buffer_zero_alloc: bool,
    gates_passed: bool,
}

fn bench_combat_anticheat_and_los() -> CombatAnticheatAndLosReport {
    // 1. Melee CombatValidator (1,000,000 checks, < 50 ns/op target).
    let melee_iters = 1_000_000usize;
    let mut melee_validator = CombatValidator::new(CombatValidationPolicy::default());
    let mut melee_allowed = 0usize;
    let mut melee_denied = 0usize;
    let t_melee = Instant::now();
    for i in 0..melee_iters {
        let attacker_id = ((i % 240) as u64) + 1;
        let target_id = ((i % 240) as u64) + 10_001;
        let attacker_pos = [6500.0, 10.0, 2400.0];
        let target_pos = if i % 20 == 0 {
            [6508.5, 10.0, 2400.0] // out of 3.5m melee range
        } else {
            [6501.8, 10.0, 2400.5]
        };
        let now_ms = ((i as u64) / 240 + 1) * 50;
        match melee_validator.validate_melee_hit(
            black_box(attacker_id),
            black_box(true),
            black_box(attacker_pos),
            black_box(target_id),
            black_box(target_pos),
            black_box(now_ms),
        ) {
            CombatValidationDecision::Allow => melee_allowed += 1,
            CombatValidationDecision::Deny(_) => melee_denied += 1,
        }
    }
    let melee_secs = t_melee.elapsed().as_secs_f64();
    let melee_ns_per_op = (melee_secs * 1_000_000_000.0) / (melee_iters as f64);

    // 2. Firearm CombatValidator (1,000,000 checks, < 100 ns/op target).
    let firearm_iters = 1_000_000usize;
    let mut firearm_validator = CombatValidator::new(CombatValidationPolicy::default());
    let mut firearm_allowed = 0usize;
    let mut firearm_denied = 0usize;
    let t_firearm = Instant::now();
    for i in 0..firearm_iters {
        let attacker_id = ((i % 240) as u64) + 1;
        let target_id = ((i % 240) as u64) + 20_001;
        let attacker_pos = [6500.0, 10.0, 2400.0];
        let target_pos = if i % 50 == 1 {
            [8200.0, 10.0, 2400.0] // > 1200m
        } else {
            [6620.0, 10.0, 2440.0]
        };
        let los_clear = i % 31 != 0;
        let cycle_ms = ((i as u64) / 240 + 1) * 60;
        let now_ms = if i % 40 == 7 && cycle_ms >= 20 {
            cycle_ms - 20 // occasional fire-rate violation check
        } else {
            cycle_ms
        };
        match firearm_validator.validate_firearm_hit(
            black_box(attacker_id),
            black_box(true),
            black_box(attacker_pos),
            black_box(target_id),
            black_box(target_pos),
            black_box(los_clear),
            black_box(now_ms),
        ) {
            CombatValidationDecision::Allow => firearm_allowed += 1,
            CombatValidationDecision::Deny(_) => firearm_denied += 1,
        }
    }
    let firearm_secs = t_firearm.elapsed().as_secs_f64();
    let firearm_ns_per_op = (firearm_secs * 1_000_000_000.0) / (firearm_iters as f64);

    // 3. Zero-alloc has_line_of_sight over 5,000 entities (buildings + static props + creatures + items)
    //    and a 256x256 terrain heightfield (< 5 us/op target).
    let mut heights = vec![10.0f32; 256 * 256];
    for row in 0..256usize {
        for col in 0..256usize {
            let ridge = if col == 135 && (110..=145).contains(&row) {
                18.0
            } else {
                0.0
            };
            heights[row * 256 + col] =
                10.0 + ((row as f32) * 0.05).sin() * 1.2 + ridge;
        }
    }
    let terrain = TerrainHeightfield::from_heights(256, 256, 20.0, heights)
        .expect("create 256x256 LOS benchmark terrain");
    let mut grid = SpatialGrid::new(50.0).expect("create LOS benchmark spatial grid");
    let mut registry = EntityRegistry::new();

    let los_entities = 5_000usize;
    for idx in 0..los_entities {
        let kind = match idx % 10 {
            0 | 1 => EntityKind::Building,
            2 => EntityKind::StaticObject,
            3..=8 => EntityKind::DayZCreature,
            _ => EntityKind::Item,
        };
        let shape = match kind {
            EntityKind::Building => "Land_House_1W01",
            EntityKind::StaticObject => "Static_Rock_Wall",
            EntityKind::DayZCreature => "ZmbM_HermitSkinny_Beige",
            _ => "BandageDressing",
        };
        let x = 1500.0 + ((idx % 50) as f32) * 42.0;
        let z = 1500.0 + ((idx / 50) as f32) * 21.0;
        let y = terrain.height_at(x, z).unwrap_or(10.0);
        let obj = registry
            .create_object(
                MIN_SERVER_STATE_FOR_CREATE,
                NetworkObjectSpec {
                    kind,
                    shape: shape.to_owned(),
                    position: [x, y, z],
                    ..Default::default()
                },
                (idx as u64) + 1,
            )
            .expect("create LOS benchmark entity");
        grid.upsert(obj.net_id, obj.position)
            .expect("upsert LOS benchmark entity");
    }

    let mut rays: Vec<([f32; 3], [f32; 3])> = Vec::with_capacity(64);
    for r in 0..64usize {
        let ox = 2020.0 + ((r % 8) as f32) * 55.0;
        let oz = 2120.0 + ((r / 8) as f32) * 60.0;
        let oy = terrain.height_at(ox, oz).unwrap_or(10.0) + 1.65;
        let dist = 45.0 + ((r % 6) as f32) * 35.0;
        let angle = (r as f32) * 0.37;
        let tx = ox + angle.cos() * dist;
        let tz = oz + angle.sin() * dist;
        let ty = terrain.height_at(tx, tz).unwrap_or(10.0) + 1.4;
        rays.push(([ox, oy, oz], [tx, ty, tz]));
    }

    let mut candidates_buf: Vec<NetId> = Vec::with_capacity(512);
    for &(origin, target) in &rays {
        black_box(has_line_of_sight(
            &grid,
            &registry,
            Some(&terrain),
            origin,
            target,
            None,
            None,
            &mut candidates_buf,
        ));
    }
    let steady_cap = candidates_buf.capacity();

    let los_queries = 50_000usize;
    let mut los_clear = 0usize;
    let mut los_blocked = 0usize;
    let t_los = Instant::now();
    for i in 0..los_queries {
        let (origin, target) = rays[i & 63];
        if has_line_of_sight(
            black_box(&grid),
            black_box(&registry),
            Some(&terrain),
            black_box(origin),
            black_box(target),
            None,
            None,
            &mut candidates_buf,
        ) {
            los_clear += 1;
        } else {
            los_blocked += 1;
        }
    }
    let los_secs = t_los.elapsed().as_secs_f64();
    let los_us_per_op = (los_secs * 1_000_000.0) / (los_queries as f64);
    let los_buffer_zero_alloc = candidates_buf.capacity() == steady_cap;

    let gates_passed = melee_ns_per_op < 50.0
        && firearm_ns_per_op < 100.0
        && los_us_per_op < 5.0
        && los_buffer_zero_alloc;

    CombatAnticheatAndLosReport {
        melee_iterations: melee_iters,
        melee_ns_per_op,
        melee_ops_per_sec: (melee_iters as f64) / melee_secs,
        melee_allowed,
        melee_denied,
        firearm_iterations: firearm_iters,
        firearm_ns_per_op,
        firearm_ops_per_sec: (firearm_iters as f64) / firearm_secs,
        firearm_allowed,
        firearm_denied,
        los_entities,
        los_queries,
        los_us_per_op,
        los_queries_per_sec: (los_queries as f64) / los_secs,
        los_clear,
        los_blocked,
        los_buffer_zero_alloc,
        gates_passed,
    }
}

#[derive(Serialize)]
struct CreatureReplication240pReport {
    players: usize,
    creatures: usize,
    ticks: usize,
    tick_stats: LatencyStats,
    total_reliable_packets: usize,
    total_unreliable_packets: usize,
    final_pending_purge_count: usize,
    final_registry_total_count: usize,
    final_registry_slot_capacity_len: usize,
    final_spatial_grid_len: usize,
    gates_passed: bool,
}

fn bench_creature_replication_240p() -> CreatureReplication240pReport {
    let num_players = 240usize;
    let num_creatures = 200usize;
    let ticks = 100usize;

    let mut rt = WorldReplicationRuntime::new(MIN_SERVER_STATE_FOR_CREATE, 250.0)
        .expect("create 240p creature replication runtime");

    for i in 0..num_players {
        let dpnid = (i as u32) + 1;
        let angle = (i as f32) * 0.25;
        let radius = ((i % 15) as f32) * 14.0;
        let pos = [
            6500.0 + angle.cos() * radius,
            10.0,
            2400.0 + angle.sin() * radius,
        ];
        rt.register_client(dpnid).unwrap();
        rt.spawn_player(
            dpnid,
            PlayerSpawnRequest {
                full_name: format!("Cre240_{dpnid}"),
                face: "SurvivorM_Mirek".to_owned(),
                position: pos,
                yaw_radians: angle,
                stance: 0,
                snap_to_terrain: false,
            },
            1,
        )
        .unwrap();
    }

    let mut creatures: Vec<(NetId, [f32; 3])> = Vec::with_capacity(num_creatures);
    for c in 0..num_creatures {
        let angle = (c as f32) * 0.31;
        let radius = ((c % 12) as f32) * 14.0;
        let pos = [
            6500.0 + angle.cos() * radius,
            10.0,
            2400.0 + angle.sin() * radius,
        ];
        let net_id = rt
            .spawn_world_object(
                NetworkObjectSpec {
                    kind: EntityKind::DayZCreature,
                    shape: "ZmbM_HermitSkinny_Beige".to_owned(),
                    position: pos,
                    ..Default::default()
                },
                (c as u64) + 2,
            )
            .unwrap();
        creatures.push((net_id, pos));
    }

    let mut batches: Vec<ClientOutboundBatch> = Vec::with_capacity(num_players);
    // Warmup initial BubbleEnter deferred batches (5 ticks) before measuring steady-state tick replication.
    for w in 0..6usize {
        rt.tick_replication_parallel_into((w as f64) * 0.05, w == 0, &mut batches)
            .unwrap();
    }

    let mut tick_us = Vec::with_capacity(ticks);
    let mut total_reliable_packets = 0usize;
    let mut total_unreliable_packets = 0usize;

    for tick in 0..ticks {
        let now_ms = 500 + ((tick as u64) + 1) * 33;
        let now_secs = 1.0 + (tick as f64) / 30.0;

        if tick > 0 && tick % 10 == 0 {
            let slot = (tick / 10) % creatures.len();
            let (old_id, pos) = creatures[slot];
            let _ = rt.mark_entity_destroyed(old_id, now_ms);
            let _ = rt.despawn_world_object(old_id).unwrap();
            let replacement = rt
                .spawn_world_object(
                    NetworkObjectSpec {
                        kind: EntityKind::DayZCreature,
                        shape: "ZmbM_PatrolNormal_PautRev".to_owned(),
                        position: pos,
                        ..Default::default()
                    },
                    now_ms,
                )
                .unwrap();
            creatures[slot] = (replacement, pos);
        }

        for (idx, (cid, pos)) in creatures.iter_mut().enumerate() {
            let angle = (tick as f32) * 0.08 + (idx as f32) * 0.13;
            pos[0] += angle.cos() * 0.12;
            pos[2] += angle.sin() * 0.12;
            rt.update_entity_transform(*cid, *pos, None, now_ms)
                .unwrap();
            if idx % 10 == tick % 10 {
                let health_lvl = ((tick + idx) % 4) as i32;
                rt.set_entity_health(*cid, health_lvl, false, now_ms)
                    .unwrap();
            }
        }

        let t_tick = Instant::now();
        rt.tick_replication_parallel_into(now_secs, false, &mut batches)
            .unwrap();
        tick_us.push(t_tick.elapsed().as_secs_f64() * 1_000_000.0);

        for batch in &batches {
            total_reliable_packets += batch.reliable_packets.len();
            total_unreliable_packets += batch.unreliable_packets.len();
        }
    }

    // Settle deleted creature tombstones after churn
    rt.tick_replication_parallel_into(10.0, true, &mut batches)
        .unwrap();

    let stats = summarize_us(&tick_us);
    let final_pending_purge_count = rt.pending_purge_count();
    let final_registry_total_count = rt.registry().total_count();
    let final_registry_slot_capacity_len = rt.registry().slot_capacity_len();
    let final_spatial_grid_len = rt.spatial_grid().len();
    let gates_passed = stats.p99_us < 3_500.0
        && final_pending_purge_count == 0
        && final_registry_total_count == final_registry_slot_capacity_len
        && final_spatial_grid_len == final_registry_total_count;

    CreatureReplication240pReport {
        players: num_players,
        creatures: num_creatures,
        ticks,
        tick_stats: stats,
        total_reliable_packets,
        total_unreliable_packets,
        final_pending_purge_count,
        final_registry_total_count,
        final_registry_slot_capacity_len,
        final_spatial_grid_len,
        gates_passed,
    }
}

#[derive(Serialize)]
struct EnforceVmAndModRpcReport {
    vm_hook_iterations: usize,
    vm_hook_ns_per_op: f64,
    vm_hooks_per_sec: f64,
    vm_total_steps_executed: u64,
    mod_rpc_iterations: usize,
    mod_rpc_ns_per_op: f64,
    mod_rpcs_per_sec: f64,
    cf_rpcs_routed: u64,
    vpp_admin_allowed: u64,
    vpp_admin_denied_unauthorized: u64,
    gates_passed: bool,
}

fn bench_enforce_vm_hooks_and_mod_rpcs() -> EnforceVmAndModRpcReport {
    let cf_mod = ModScriptSource::new(
        "@CF",
        r#"
        modded class MissionServer {
            override void OnInit() {
                super.OnInit();
                GetRPCManager().SendRPC("CF", "SyncCore", 1, "ok");
            }
        }
        "#,
    );
    let vpp_mod = ModScriptSource::new(
        "@VPPAdminTools",
        r#"
        modded class MissionServer {
            override void OnInit() {
                super.OnInit();
                int vpp_ready = 1;
            }
            override void StartingEquipSetup(PlayerBase player, bool clothesChosen) {
                super.StartingEquipSetup(player, clothesChosen);
                player.GetInventory().CreateInInventory("Compass");
            }
        }
        "#,
    );
    let mission_init = r#"
    void main() {
        int year, month, day, hour, minute;
        GetGame().GetWorld().GetDate(year, month, day, hour, minute);
        month = 9;
        day = 20;
        GetGame().GetWorld().SetDate(year, month, day, hour, minute);
    }
    class CustomMission : MissionServer {
        override void OnInit() {
            super.OnInit();
            GetGame().GetWorld().SetDate(2026, 9, 20, 12, 0);
        }
        override void StartingEquipSetup(PlayerBase player, bool clothesChosen) {
            player.GetInventory().CreateInInventory("BandageDressing");
            player.GetInventory().CreateInInventory("Apple");
        }
    }
    "#;

    let program = CompiledScriptProgram::compile_bundle(&[cf_mod, vpp_mod], mission_init)
        .expect("compile Wave 12 benchmark Enforce script bundle");

    let mut vm = EnforceVmRuntime::default();
    let mut ctx = VmExecContext {
        starting_inventory: Vec::with_capacity(8),
        item_healths: Vec::with_capacity(8),
        quickbar_shortcuts: Vec::with_capacity(8),
        print_log: Vec::with_capacity(8),
        emitted_cf_rpcs: Vec::with_capacity(8),
        ..VmExecContext::default()
    };

    // Warmup VM scratch buffers
    let _ = vm.run_main(&program, &mut ctx).unwrap();
    let _ = vm.run_mission_hook(&program, "OnInit", &mut ctx).unwrap();
    let _ = vm
        .run_mission_hook(&program, "StartingEquipSetup", &mut ctx)
        .unwrap();
    ctx.starting_inventory.clear();
    ctx.item_healths.clear();
    ctx.quickbar_shortcuts.clear();
    ctx.print_log.clear();
    ctx.emitted_cf_rpcs.clear();

    let vm_hook_iterations = 500_000usize;
    let mut vm_total_steps_executed = 0u64;
    let t_vm = Instant::now();
    for i in 0..vm_hook_iterations {
        let hook = if i & 1 == 0 {
            "OnInit"
        } else {
            "StartingEquipSetup"
        };
        let out = vm
            .run_mission_hook(black_box(&program), black_box(hook), &mut ctx)
            .unwrap();
        vm_total_steps_executed += u64::from(out.steps_used);
        ctx.starting_inventory.clear();
        ctx.item_healths.clear();
        ctx.quickbar_shortcuts.clear();
        ctx.print_log.clear();
        ctx.emitted_cf_rpcs.clear();
    }
    let vm_secs = t_vm.elapsed().as_secs_f64();
    let vm_hook_ns_per_op = (vm_secs * 1_000_000_000.0) / (vm_hook_iterations as f64);

    // Permission-gated @CF (10042) and @VPPAdminTools (10420) RPC dispatch (500,000 checks, < 200 ns/op target).
    let admin_id = "76561198000000001";
    let user_id = "76561198999999999";
    let mut router = ModRpcRouter::new([admin_id.to_owned(), "76561198000000002".to_owned()]);
    router.register_cf_rpc("CF", "SyncCore");
    let cf_params = [ModParamValue::Int(42)];
    let vpp_time_params = [
        ModParamValue::Int(2026),
        ModParamValue::Int(9),
        ModParamValue::Int(20),
        ModParamValue::Int(12),
        ModParamValue::Int(0),
    ];
    let vpp_heal_params = [ModParamValue::Str("target_1".to_owned())];

    let mod_rpc_iterations = 500_000usize;
    let t_rpc = Instant::now();
    for i in 0..mod_rpc_iterations {
        let decision = match i % 4 {
            0 | 1 => router.dispatch(
                black_box(user_id),
                black_box("CF"),
                black_box("SyncCore"),
                black_box(&cf_params),
            ),
            2 => router.dispatch(
                black_box(admin_id),
                black_box("VPPAdminTools"),
                black_box("VPP::SetTime"),
                black_box(&vpp_time_params),
            ),
            _ => router.dispatch(
                black_box(user_id),
                black_box("VPPAdminTools"),
                black_box("VPP::HealPlayer"),
                black_box(&vpp_heal_params),
            ),
        };
        match decision {
            ModRpcDecision::AllowedCfScript { .. }
            | ModRpcDecision::ExecutedVppAdmin(_)
            | ModRpcDecision::DeniedUnauthorized { .. } => {}
            other => panic!("unexpected Wave 12 mod RPC bench decision: {other:?}"),
        }
    }
    let rpc_secs = t_rpc.elapsed().as_secs_f64();
    let mod_rpc_ns_per_op = (rpc_secs * 1_000_000_000.0) / (mod_rpc_iterations as f64);
    let rpc_tel = router.telemetry();

    let gates_passed = vm_hook_ns_per_op < 500.0 && mod_rpc_ns_per_op < 200.0;

    EnforceVmAndModRpcReport {
        vm_hook_iterations,
        vm_hook_ns_per_op,
        vm_hooks_per_sec: (vm_hook_iterations as f64) / vm_secs,
        vm_total_steps_executed,
        mod_rpc_iterations,
        mod_rpc_ns_per_op,
        mod_rpcs_per_sec: (mod_rpc_iterations as f64) / rpc_secs,
        cf_rpcs_routed: rpc_tel.cf_routed,
        vpp_admin_allowed: rpc_tel.vpp_allowed,
        vpp_admin_denied_unauthorized: rpc_tel.denied_unauthorized,
        gates_passed,
    }
}

#[derive(Clone)]
#[allow(dead_code)]
struct LiveMetricsSnapshot {
    uptime_secs: u64,
    ticks: u64,
    p50_tick_us: u64,
    p95_tick_us: u64,
    p99_tick_us: u64,
    max_tick_us: u64,
    players_online: usize,
    players_spawned: u64,
    remote_players_replicated: u64,
    creatures_spawned: u64,
    world_objects_persisted: usize,
    verify_signatures: u32,
    pbo_verifications_passed: u64,
    pbo_verifications_rejected: u64,
    rcon_commands_handled: u64,
    anticheat_violations: u64,
    enforce_hooks_executed: u64,
    mod_rpcs_handled: u64,
    persistence_backups_enabled: usize,
    server_locked: bool,
    mods_loaded: Arc<[String]>,
}

#[derive(Serialize)]
struct OpsMetricsAndBackupReport {
    metrics_publish_iterations: usize,
    metrics_publish_ns_per_op: f64,
    metrics_publishes_per_sec: f64,
    metrics_publish_succeeded: usize,
    metrics_publish_contended_skipped: usize,
    metrics_concurrent_reads: u64,
    players_roundtrip_count: usize,
    world_objects_roundtrip_count: usize,
    players_export_json_ms: f64,
    players_import_json_ms: f64,
    world_export_json_ms: f64,
    world_import_json_ms: f64,
    async_backup_submit_max_us: f64,
    backup_files_verified: bool,
    gates_passed: bool,
}

fn bench_ops_metrics_and_backup_overhead() -> OpsMetricsAndBackupReport {
    // 1. 1,000,000 Arc<RwLock<LiveMetricsSnapshot>>::try_write() publishes with concurrent readers (< 500 ns/op).
    let shared = Arc::new(RwLock::new(LiveMetricsSnapshot {
        uptime_secs: 0,
        ticks: 0,
        p50_tick_us: 120,
        p95_tick_us: 190,
        p99_tick_us: 230,
        max_tick_us: 410,
        players_online: 120,
        players_spawned: 240,
        remote_players_replicated: 240,
        creatures_spawned: 180,
        world_objects_persisted: 2_000,
        verify_signatures: 2,
        pbo_verifications_passed: 240,
        pbo_verifications_rejected: 0,
        rcon_commands_handled: 12,
        anticheat_violations: 0,
        enforce_hooks_executed: 36,
        mod_rpcs_handled: 18,
        persistence_backups_enabled: 5,
        server_locked: false,
        mods_loaded: Arc::from(["@CF".to_owned(), "@VPPAdminTools".to_owned()]),
    }));

    let stop_readers = Arc::new(AtomicBool::new(false));
    let mut reader_handles = Vec::with_capacity(2);
    for _ in 0..2 {
        let s = Arc::clone(&shared);
        let stop = Arc::clone(&stop_readers);
        reader_handles.push(std::thread::spawn(move || {
            let mut reads = 0u64;
            while !stop.load(Ordering::Relaxed) {
                if let Ok(guard) = s.try_read() {
                    black_box(guard.ticks);
                    reads += 1;
                }
                std::thread::sleep(Duration::from_micros(100));
            }
            reads
        }));
    }

    let publish_iters = 1_000_000usize;
    let mut publish_succeeded = 0usize;
    let mut publish_contended_skipped = 0usize;
    let t_pub = Instant::now();
    for i in 0..publish_iters {
        match shared.try_write() {
            Ok(mut guard) => {
                guard.ticks = (i as u64) + 1;
                guard.uptime_secs = (i as u64) / 30;
                guard.p99_tick_us = 200 + ((i as u64) & 63);
                guard.players_online = 100 + (i & 31);
                publish_succeeded += 1;
            }
            Err(_) => {
                publish_contended_skipped += 1;
            }
        }
    }
    let pub_secs = t_pub.elapsed().as_secs_f64();
    let metrics_publish_ns_per_op = (pub_secs * 1_000_000_000.0) / (publish_iters as f64);

    stop_readers.store(true, Ordering::Relaxed);
    let mut metrics_concurrent_reads = 0u64;
    for h in reader_handles {
        metrics_concurrent_reads += h.join().unwrap_or(0);
    }

    // 2. Backup-rotated async flush (max_backups = 5) + 500-player & 2,000-world-object JSON export/import round-trip.
    let mut base_dir = std::env::temp_dir();
    base_dir.push(format!("dayz_wave13_ops_bench_{}", std::process::id()));
    let _ = fs::remove_dir_all(&base_dir);
    let primary_dir = base_dir.join("primary");
    let reimport_dir = base_dir.join("reimport");
    fs::create_dir_all(&primary_dir).expect("create Wave 13 primary dir");
    fs::create_dir_all(&reimport_dir).expect("create Wave 13 reimport dir");

    let num_players = 500usize;
    let num_objects = 2_000usize;

    let mut async_players = AsyncFilePlayersDb::open(&primary_dir).expect("open AsyncFilePlayersDb");
    async_players.set_max_backups(5);
    let mut async_world = AsyncWorldObjectStore::open(&primary_dir).expect("open AsyncWorldObjectStore");
    async_world.set_max_backups(5);

    let mut player_ids = Vec::with_capacity(num_players);
    let player_payload = vec![0x5Au8; 64];
    for i in 0..num_players {
        let uid = format!("765611981000{:05}", i + 1);
        let id = async_players.lookup_or_create_by_uid(&uid).unwrap().id();
        async_players.save_player(id, &player_payload).unwrap();
        player_ids.push(id);
    }
    for i in 0..num_objects {
        async_world
            .upsert(PersistedWorldObject {
                object_id: (i as u64) + 1,
                kind: WorldObjectKind::DynamicLoot,
                classname: "TacticalBaconCan".to_owned(),
                position: [6500.0 + ((i % 100) as f32), 10.0, 2400.0 + ((i / 100) as f32)],
                yaw: 0.25,
                health01: 1.0,
                state_flags: 1,
                payload: vec![0xCD; 16],
            })
            .unwrap();
    }

    // Flush gen 1 then mutate + flush gen 2 so `.bak.1` rotates cleanly on background threads.
    let mut async_backup_submit_max_us = 0.0f64;
    let t_s1 = Instant::now();
    let _ = async_players.submit_if_dirty().unwrap();
    let _ = async_world.submit_if_dirty().unwrap();
    async_backup_submit_max_us =
        async_backup_submit_max_us.max(t_s1.elapsed().as_secs_f64() * 1_000_000.0);
    async_players.flush_blocking().unwrap();
    async_world.flush_blocking().unwrap();

    async_players
        .save_player(player_ids[0], &[0x77u8; 64])
        .unwrap();
    async_world
        .upsert(PersistedWorldObject {
            object_id: 1,
            kind: WorldObjectKind::DynamicLoot,
            classname: "TacticalBaconCan".to_owned(),
            position: [6501.0, 10.0, 2401.0],
            yaw: 0.5,
            health01: 0.9,
            state_flags: 2,
            payload: vec![0xCE; 16],
        })
        .unwrap();

    let t_s2 = Instant::now();
    let _ = async_players.submit_if_dirty().unwrap();
    let _ = async_world.submit_if_dirty().unwrap();
    async_backup_submit_max_us =
        async_backup_submit_max_us.max(t_s2.elapsed().as_secs_f64() * 1_000_000.0);

    async_players.shutdown_and_flush().unwrap();
    async_world.shutdown_and_flush().unwrap();

    let backup_files_verified = primary_dir.join("players.bin.bak.1").is_file()
        && primary_dir.join("world_objects.bin.bak.1").is_file();

    let players_db = FilePlayersDb::open(&primary_dir).expect("reopen FilePlayersDb for export");
    let t_pe = Instant::now();
    let players_json = players_db.export_json().expect("export players json");
    let players_export_json_ms = t_pe.elapsed().as_secs_f64() * 1_000.0;

    let world_db = WorldObjectStore::open(&primary_dir).expect("reopen WorldObjectStore for export");
    let t_we = Instant::now();
    let world_json = world_db.export_json().expect("export world json");
    let world_export_json_ms = t_we.elapsed().as_secs_f64() * 1_000.0;

    let mut reimport_players =
        FilePlayersDb::open(&reimport_dir).expect("open target FilePlayersDb for import");
    let t_pi = Instant::now();
    let players_roundtrip_count = reimport_players
        .import_json_str(&players_json)
        .expect("import players json");
    let players_import_json_ms = t_pi.elapsed().as_secs_f64() * 1_000.0;

    let mut reimport_world =
        WorldObjectStore::open(&reimport_dir).expect("open target WorldObjectStore for import");
    let t_wi = Instant::now();
    let world_objects_roundtrip_count = reimport_world
        .import_json_str(&world_json)
        .expect("import world json");
    let world_import_json_ms = t_wi.elapsed().as_secs_f64() * 1_000.0;

    drop(players_db);
    drop(world_db);
    drop(reimport_players);
    drop(reimport_world);
    let _ = fs::remove_dir_all(&base_dir);

    let gates_passed = metrics_publish_ns_per_op < 500.0
        && backup_files_verified
        && players_roundtrip_count == num_players
        && world_objects_roundtrip_count == num_objects
        && async_backup_submit_max_us < 2_000.0;

    OpsMetricsAndBackupReport {
        metrics_publish_iterations: publish_iters,
        metrics_publish_ns_per_op,
        metrics_publishes_per_sec: (publish_iters as f64) / pub_secs,
        metrics_publish_succeeded: publish_succeeded,
        metrics_publish_contended_skipped: publish_contended_skipped,
        metrics_concurrent_reads,
        players_roundtrip_count,
        world_objects_roundtrip_count,
        players_export_json_ms,
        players_import_json_ms,
        world_export_json_ms,
        world_import_json_ms,
        async_backup_submit_max_us,
        backup_files_verified,
        gates_passed,
    }
}

#[derive(Serialize)]
struct ServerLoadBenchReport {
    suite: &'static str,
    enforce_120p_server_tick: EnforceBenchReport,
    batched_db_mode: BatchedDbTickReport,
    async_db_mode: AsyncDbTickReport,
    survival_and_combat: SurvivalAndCombatReport,
    async_world_object_store: AsyncWorldObjectStoreReport,
    sustained_soak_120p_1000_ticks: SustainedSoakReport,
    bercon_codec: BerconCodecReport,
    movement_anticheat: AntiCheatBenchReport,
    von_proximity_relay_240p: VonRelayBenchReport,
    mp_sync_240p_remote_updates: MpSync240pReport,
    combat_anticheat_and_los: CombatAnticheatAndLosReport,
    creature_replication_240p: CreatureReplication240pReport,
    enforce_vm_hooks_and_mod_rpcs: EnforceVmAndModRpcReport,
    ops_metrics_and_backup_overhead: OpsMetricsAndBackupReport,
    types_xml: TypesXmlBenchReport,
    dayz_pbo: PboBenchReport,
    pbo_parallel_scan: PboParallelScanReport,
}

fn main() {
    let args: Vec<_> = std::env::args().skip(1).collect();
    if !args.is_empty() {
        let usage = "usage: server_load_bench --simulate <players:2..120> <ticks:1000..2592000> [--replication-mode=parallel|sequential] [--reuse-batches|--no-reuse-batches] [--workers=<N>] [--cutoff=<N>] [--profile-ticks] [--profile-replication]";
        if args.len() < 3 || args[0] != "--simulate" {
            panic!("{usage}");
        }
        let players = args[1].parse::<usize>().expect(usage);
        let ticks = args[2].parse::<usize>().expect(usage);
        assert!(
            (2..=120).contains(&players) && (1000..=2_592_000).contains(&ticks),
            "{usage}"
        );
        let mut options = SoakOptions::default();
        for arg in &args[3..] {
            if arg == "--replication-mode=parallel" {
                options.replication_mode = ReplicationMode::Parallel;
            } else if arg == "--replication-mode=sequential" {
                options.replication_mode = ReplicationMode::Sequential;
            } else if arg == "--reuse-batches" {
                options.reuse_batches = true;
            } else if arg == "--no-reuse-batches" {
                options.reuse_batches = false;
            } else if let Some(val) = arg.strip_prefix("--workers=") {
                let n = val.parse::<usize>().expect(usage);
                assert!(n >= 1, "{usage}");
                options.workers_override = Some(n);
            } else if let Some(val) = arg.strip_prefix("--cutoff=") {
                let n = val.parse::<usize>().expect(usage);
                options.parallel_cutoff = Some(n);
            } else if arg == "--profile-ticks" {
                options.profile_ticks = true;
            } else if arg == "--profile-replication" {
                options.profile_replication = true;
            } else {
                panic!("unrecognized flag '{arg}'\n{usage}");
            }
        }
        let report = bench_sustained_soak_with_options(players, ticks, options);
        println!("{}", serde_json::to_string_pretty(&report).unwrap());
        if !report.flatness_passed {
            std::process::exit(1);
        }
        return;
    }
    let enforce = bench_enforce_120_players();
    let sync_mean_us = enforce.full_tick_with_db_batch_stats.mean_us;
    let report = ServerLoadBenchReport {
        suite: "dayz-bootstrap/server_load_bench",
        enforce_120p_server_tick: enforce,
        batched_db_mode: bench_batched_db_mode(),
        async_db_mode: bench_async_db_mode(sync_mean_us),
        survival_and_combat: bench_survival_and_combat(),
        async_world_object_store: bench_async_world_object_store(),
        sustained_soak_120p_1000_ticks: bench_sustained_soak(120, 1000),
        bercon_codec: bench_bercon_codec(),
        movement_anticheat: bench_movement_anticheat(),
        von_proximity_relay_240p: bench_von_proximity_relay_240p(),
        mp_sync_240p_remote_updates: bench_mp_sync_240p_remote_updates(),
        combat_anticheat_and_los: bench_combat_anticheat_and_los(),
        creature_replication_240p: bench_creature_replication_240p(),
        enforce_vm_hooks_and_mod_rpcs: bench_enforce_vm_hooks_and_mod_rpcs(),
        ops_metrics_and_backup_overhead: bench_ops_metrics_and_backup_overhead(),
        types_xml: bench_types_xml(),
        dayz_pbo: bench_pbo(),
        pbo_parallel_scan: bench_pbo_parallel_scan(),
    };
    println!(
        "{}",
        serde_json::to_string_pretty(&report).expect("serialize benchmark report")
    );
}
