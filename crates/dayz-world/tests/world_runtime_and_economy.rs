use dayz_world::bubble::{
    DEFAULT_BUBBLE_RADIUS, DEFERRED_SYNC_DIVISOR, REFRESH_DIST_SQ_THRESHOLD, REFRESH_INTERVAL_SECS,
};
use dayz_world::economy::{
    CentralEconomySpawner, EconomyError, LootFlags, LootSpawnPolicy, LootTypeSpec,
    default_chernarus_loot_bubbles,
};
use dayz_world::entity::{EntityKind, NetworkObjectSpec};
use dayz_world::net_id::NetId;
use dayz_world::replication_wire::{
    BuildingDoorState, DEFAULT_DAYZ_PLAYER_INITIAL_STATE_BYTES, ReplicationMessage,
};
use dayz_world::terrain::TerrainHeightfield;
use dayz_world::wire_codec::{
    CreateLocation, decode_create_location, decode_dayz_player_update_state,
};
use dayz_world::world_runtime::{
    ClientOutboundBatch, PlayerSpawnRequest, ReplicationCapacityStats, ReplicationTickProfile,
    SpawnedPlayerResult, WorldReplicationRuntime, WorldRuntimeError,
};
use dayz_world::wrp_loader::{
    WrpLoadError, load_chernarus_from_server_root, load_wrp_from_bytes, load_wrp_from_file,
    load_wrp_from_pbo, parse_wrp_header,
};
use std::path::PathBuf;

fn build_synthetic_wrp32(
    land_cols: u32,
    land_rows: u32,
    terrain_cols: u32,
    terrain_rows: u32,
    land_cell_size: f32,
    heights: &[f32],
) -> Vec<u8> {
    assert_eq!(heights.len(), (terrain_cols * terrain_rows) as usize);
    let mut v = b"OPRW".to_vec();
    v.extend_from_slice(&32u32.to_le_bytes());
    v.extend_from_slice(b"0FNE\x01\x00\x00\x00");
    v.push(0);
    v.extend_from_slice(&land_cols.to_le_bytes());
    v.extend_from_slice(&land_rows.to_le_bytes());
    v.extend_from_slice(&terrain_cols.to_le_bytes());
    v.extend_from_slice(&terrain_rows.to_le_bytes());
    v.extend_from_slice(&land_cell_size.to_bits().to_le_bytes());
    // Flat geography, sound, 0 peaks, flat material, 0 preheight
    v.extend_from_slice(&[0, 0, 0, 0, 0]);
    v.extend_from_slice(&[0, 0, 0, 0, 0]);
    v.extend_from_slice(&0u32.to_le_bytes());
    v.extend_from_slice(&[0, 0, 0, 0, 0]);
    v.extend_from_slice(&0u32.to_le_bytes());
    for &h in heights {
        v.extend_from_slice(&h.to_bits().to_le_bytes());
    }
    v
}

fn build_synthetic_pbo(members: &[(&str, u32, &[u8])]) -> Vec<u8> {
    let mut pbo = Vec::new();
    // Optional Vers header
    pbo.push(0);
    pbo.extend_from_slice(&0x5665_7273u32.to_le_bytes());
    pbo.extend_from_slice(&[0u8; 16]);
    pbo.extend_from_slice(b"prefix\0world\0\0");
    for (name, method, data) in members {
        pbo.extend_from_slice(name.as_bytes());
        pbo.push(0);
        pbo.extend_from_slice(&method.to_le_bytes());
        pbo.extend_from_slice(&0u32.to_le_bytes());
        pbo.extend_from_slice(&0u32.to_le_bytes());
        pbo.extend_from_slice(&0u32.to_le_bytes());
        pbo.extend_from_slice(&(data.len() as u32).to_le_bytes());
    }
    // Terminator entry
    pbo.push(0);
    pbo.extend_from_slice(&[0u8; 20]);
    for (_, _, data) in members {
        pbo.extend_from_slice(data);
    }
    pbo
}

fn temp_path(name: &str) -> PathBuf {
    let mut p = std::env::temp_dir();
    let pid = std::process::id();
    p.push(format!("dayz_world_test_{pid}_{name}"));
    p
}

#[test]
fn wrp_loader_reads_bytes_loose_file_and_streaming_pbo() {
    let heights: Vec<f32> = (0..16).map(|i| 10.0 + i as f32).collect();
    let mut wrp = build_synthetic_wrp32(2, 2, 4, 4, 60.0, &heights);
    wrp.extend_from_slice(b"trailing-object-placements");

    let hdr = parse_wrp_header(&wrp).unwrap();
    assert_eq!(hdr.version, 32);
    assert_eq!(hdr.land_columns, 2);
    assert_eq!(hdr.terrain_columns, 4);
    assert_eq!(hdr.terrain_cell_size, 30.0);
    assert_eq!(hdr.world_bounds.max_x, 120.0);

    let from_bytes = load_wrp_from_bytes(&wrp).unwrap();
    assert_eq!(from_bytes.heightfield.sample_grid(3, 3).unwrap(), 25.0);

    // Loose .wrp file
    let wrp_path = temp_path("sample.wrp");
    std::fs::write(&wrp_path, &wrp).unwrap();
    let from_file = load_wrp_from_file(&wrp_path).unwrap();
    assert_eq!(from_file.heightfield.height_range(), (10.0, 25.0));
    let _ = std::fs::remove_file(&wrp_path);

    // Streaming PBO extraction
    let pbo_bytes = build_synthetic_pbo(&[
        ("config.bin", 0, b"dummy"),
        ("world\\ChernarusPlus.wrp", 0, &wrp),
    ]);
    let pbo_path = temp_path("worlds.pbo");
    std::fs::write(&pbo_path, &pbo_bytes).unwrap();
    let from_pbo = load_wrp_from_pbo(&pbo_path, Some("ChernarusPlus.wrp")).unwrap();
    assert_eq!(
        from_pbo.member_name.as_deref(),
        Some("world\\ChernarusPlus.wrp")
    );
    assert_eq!(from_pbo.heightfield.sample_grid(1, 2).unwrap(), 19.0);
    assert!(matches!(
        load_wrp_from_pbo(&pbo_path, Some("Missing.wrp")),
        Err(WrpLoadError::WrpMemberNotFound)
    ));
    let _ = std::fs::remove_file(&pbo_path);
}

#[test]
fn central_economy_spawner_is_deterministic_and_respects_terrain_and_caps() {
    let bubbles = default_chernarus_loot_bubbles();
    assert!(bubbles.len() >= 7);

    // Flat 16000x16000 terrain at y=42.5m (4x4 grid, cell=4000m)
    let terrain = TerrainHeightfield::from_heights(4, 4, 4000.0, vec![42.5; 16]).unwrap();

    let types = vec![
        LootTypeSpec {
            name: "AK101".to_owned(),
            nominal: 3,
            min: 1,
            lifetime: 28800,
            restock: 3600,
            quantmin: 30,
            quantmax: 80,
            cost: 100,
            flags: LootFlags {
                count_in_map: true,
                ..Default::default()
            },
            category: Some("weapons".to_owned()),
            usages: vec!["Military".to_owned()],
            values: vec!["Tier3".to_owned(), "Tier4".to_owned()],
        },
        LootTypeSpec {
            name: "BandageDressing".to_owned(),
            nominal: 4,
            min: 2,
            lifetime: 7200,
            restock: 0,
            quantmin: 100,
            quantmax: 100,
            cost: 100,
            flags: LootFlags {
                count_in_map: true,
                ..Default::default()
            },
            category: Some("tools".to_owned()),
            usages: vec!["Medic".to_owned()],
            values: vec![],
        },
        LootTypeSpec {
            name: "CraftedOnly".to_owned(),
            nominal: 5,
            min: 0,
            lifetime: 3600,
            restock: 0,
            quantmin: -1,
            quantmax: -1,
            cost: 100,
            flags: LootFlags {
                count_in_map: true,
                crafted: true,
                ..Default::default()
            },
            category: None,
            usages: vec![],
            values: vec![],
        },
    ];

    let policy = LootSpawnPolicy::default();
    let plan_a = CentralEconomySpawner::spawn_initial_loot(&types, &bubbles, Some(&terrain), &policy)
        .unwrap();
    let plan_b = CentralEconomySpawner::spawn_initial_loot(&types, &bubbles, Some(&terrain), &policy)
        .unwrap();
    assert_eq!(plan_a, plan_b);
    assert_eq!(plan_a.items.len(), 7);
    assert_eq!(plan_a.skipped_unplaceable, 0);

    for item in &plan_a.items {
        assert_eq!(item.position[1], 42.5);
        if item.type_name == "AK101" {
            assert!(matches!(item.bubble_name.as_str(), "StarySobor" | "NWAF" | "Tisy"));
            let q = item.quantity_pct.unwrap();
            assert!((30..=80).contains(&q));
        }
        let msg = item.to_create_vehicle_msg(10);
        assert_eq!(msg.entity_type.as_deref(), Some(item.type_name.as_str()));
        assert_eq!(msg.create_location.as_ref().map(Vec::len), Some(16));
    }

    // Cap enforcement
    let capped = CentralEconomySpawner::spawn_initial_loot(
        &types,
        &bubbles,
        Some(&terrain),
        &LootSpawnPolicy {
            max_total_items: 2,
            ..policy
        },
    )
    .unwrap();
    assert_eq!(capped.items.len(), 2);
    assert_eq!(capped.truncated_by_cap, 5);

    assert_eq!(
        CentralEconomySpawner::spawn_initial_loot(&types, &[], None, &LootSpawnPolicy::default()),
        Err(EconomyError::NoSpawnBubbles)
    );
}

#[test]
fn world_replication_runtime_multi_client_spawn_bubble_and_despawn() {
    let terrain = TerrainHeightfield::from_heights(4, 4, 100.0, vec![15.0; 16]).unwrap();
    let mut rt = WorldReplicationRuntime::new(7, 20.0)
        .unwrap()
        .with_terrain(terrain);

    // Spawn a static crate near (100, 100)
    let crate_id = rt
        .spawn_world_object(
            NetworkObjectSpec {
                kind: EntityKind::Item,
                shape: "WoodenCrate".to_owned(),
                position: [105.0, 15.0, 100.0],
                ..Default::default()
            },
            0,
        )
        .unwrap();

    rt.register_client(10).unwrap();
    rt.register_client(20).unwrap();
    assert!(matches!(
        rt.register_client(10),
        Err(WorldRuntimeError::ClientAlreadyRegistered(10))
    ));

    // Client 10 spawns at (100, 100) -> terrain snaps y to 15.0, sees crate + later client 20
    let p1 = rt
        .spawn_player(
            10,
            PlayerSpawnRequest {
                full_name: "Alice".to_owned(),
                face: "SurvivorF_Eva".to_owned(),
                position: [100.0, 0.0, 100.0],
                yaw_radians: 0.5,
                stance: 0,
                snap_to_terrain: true,
            },
            10,
        )
        .unwrap();
    assert_eq!(p1.position[1], 15.0);
    assert!(matches!(
        ReplicationMessage::decode_framed(&p1.create_player_packet).unwrap(),
        ReplicationMessage::CreateDayZPlayer(ref m)
            if m.vehicle.object_id == p1.object_id
                && m.full_name.as_deref() == Some("Alice")
                && m.vehicle.create_location.as_ref().map(Vec::len) == Some(16)
                && m.initial_state.as_ref().map(Vec::len) == Some(DEFAULT_DAYZ_PLAYER_INITIAL_STATE_BYTES)
    ));
    assert!(matches!(
        ReplicationMessage::decode_framed(&p1.select_player_packet).unwrap(),
        ReplicationMessage::SelectPlayer(ref m) if m.id == p1.object_id
    ));

    // Client 20 spawns nearby at (108, 100)
    let p2 = rt
        .spawn_player(
            20,
            PlayerSpawnRequest {
                full_name: "Bob".to_owned(),
                face: "SurvivorM_Mirek".to_owned(),
                position: [108.0, 0.0, 100.0],
                yaw_radians: 0.0,
                stance: 0,
                snap_to_terrain: true,
            },
            10,
        )
        .unwrap();

    let batches1 = rt.tick_replication(0.0, false).unwrap();
    assert_eq!(batches1.len(), 2);
    let b10 = batches1.iter().find(|b| b.dpnid == 10).unwrap();
    let b20 = batches1.iter().find(|b| b.dpnid == 20).unwrap();
    assert!(b10.entered.contains(&crate_id));
    assert!(b10.entered.contains(&p2.net_id));
    assert!(b20.entered.contains(&p1.net_id));
    assert!(!b10.reliable_packets.is_empty());

    // Drain remaining 1/5 deferred enter items
    let batches2 = rt.tick_replication(0.1, false).unwrap();
    assert!(batches2.iter().any(|b| !b.reliable_packets.is_empty()));

    // Move Bob far away to (250, 250) -> Bob leaves Alice's bubble (DeleteObject)
    rt.update_player_state(20, [250.0, 15.0, 250.0], 1.0, 1, 200)
        .unwrap();
    let batches3 = rt.tick_replication(3.5, false).unwrap();
    let b10_after = batches3.iter().find(|b| b.dpnid == 10).unwrap();
    assert!(b10_after.left.contains(&p2.net_id));
    assert!(b10_after.reliable_packets.iter().any(|pkt| {
        matches!(
            ReplicationMessage::decode_framed(pkt),
            Ok(ReplicationMessage::DeleteObject(ref d)) if d.id == p2.object_id
        )
    }));

    // Unregister Bob -> deletes Bob's player entity cleanly
    assert_eq!(rt.unregister_client(20).unwrap(), Some(p2.net_id));
    assert_eq!(rt.client_count(), 1);
}

#[test]
fn world_replication_runtime_tracks_same_ms_revision_updates_after_spawn() {
    let mut rt = WorldReplicationRuntime::default();
    rt.register_client(10).unwrap();
    let crate_id = rt
        .spawn_world_object(
            NetworkObjectSpec {
                kind: EntityKind::Item,
                shape: "WoodenCrate".to_owned(),
                position: [100.0, 0.0, 100.0],
                ..Default::default()
            },
            50,
        )
        .unwrap();
    rt.spawn_player(
        10,
        PlayerSpawnRequest {
            position: [100.0, 0.0, 100.0],
            snap_to_terrain: false,
            ..Default::default()
        },
        50,
    )
    .unwrap();

    // Tick 1: crate enters bubble and flushes CreateVehicle (no spurious update packets)
    let b1 = &rt.tick_replication(0.0, false).unwrap()[0];
    assert!(b1.entered.contains(&crate_id));
    assert_eq!(b1.reliable_packets.len(), 1);
    assert!(b1.unreliable_packets.is_empty());

    // Move crate twice within the SAME millisecond (now_ms = 100): both ticks must emit updates.
    rt.update_entity_transform(crate_id, [101.0, 0.0, 100.0], None, 100)
        .unwrap();
    let b2 = &rt.tick_replication(0.05, false).unwrap()[0];
    assert_eq!(b2.unreliable_packets.len(), 1);

    rt.update_entity_transform(crate_id, [102.0, 0.0, 100.0], None, 100)
        .unwrap();
    let b3 = &rt.tick_replication(0.10, false).unwrap()[0];
    assert_eq!(b3.unreliable_packets.len(), 1);
    assert!(matches!(
        ReplicationMessage::decode_framed(&b3.unreliable_packets[0]),
        Ok(ReplicationMessage::UpdatePositionVehicle(ref u)) if u.position == Some([102.0, 0.0, 100.0])
    ));

    // No transform changes on tick 4 -> zero unreliable packets emitted.
    let b4 = &rt.tick_replication(0.15, false).unwrap()[0];
    assert!(b4.unreliable_packets.is_empty());
}

#[test]
fn world_replication_runtime_emits_attachment_location_and_player_update_state() {
    let mut rt = WorldReplicationRuntime::default();
    rt.register_client(10).unwrap();
    rt.register_client(20).unwrap();
    let p1 = rt
        .spawn_player(
            10,
            PlayerSpawnRequest {
                position: [200.0, 0.0, 200.0],
                snap_to_terrain: false,
                ..Default::default()
            },
            10,
        )
        .unwrap();
    let p2 = rt
        .spawn_player(
            20,
            PlayerSpawnRequest {
                position: [205.0, 0.0, 200.0],
                snap_to_terrain: false,
                ..Default::default()
            },
            10,
        )
        .unwrap();
    // Attach an item to p2 so Alice observes ATTACHMENT createLocation pointing to p2.object_id.
    let _attached = rt
        .spawn_world_object(
            NetworkObjectSpec {
                kind: EntityKind::Item,
                shape: "Rag".to_owned(),
                position: [205.0, 0.0, 200.0],
                parent_net_id: Some(p2.net_id),
                ..Default::default()
            },
            10,
        )
        .unwrap();

    // Flush both bubble entries (p2 + attached item) to Alice.
    let mut saw_attachment = false;
    for step in 0..4 {
        let batches = rt.tick_replication((step as f64) * 0.05, false).unwrap();
        let b10 = batches.iter().find(|b| b.dpnid == 10).unwrap();
        for pkt in &b10.reliable_packets {
            if let ReplicationMessage::CreateEntityAi(ce) =
                ReplicationMessage::decode_framed(pkt).unwrap()
                && let Some(loc_bytes) = ce.vehicle.create_location.as_deref()
            {
                assert_eq!(
                    decode_create_location(loc_bytes).unwrap(),
                    CreateLocation::Attachment {
                        parent_net_id: p2.object_id,
                        slot_id: 0,
                    }
                );
                saw_attachment = true;
            }
        }
    }
    assert!(saw_attachment);

    // Move Bob (client 20) -> Alice receives UpdateDayZPlayer(53) carrying 51B ([49u16_le][49B]) update_state with Bob's new position.
    let new_pos = [207.5, 1.0, 201.0];
    rt.update_player_state(20, new_pos, 0.5, 1, 200).unwrap();
    let batches = rt.tick_replication(0.25, false).unwrap();
    let b10 = batches.iter().find(|b| b.dpnid == 10).unwrap();
    assert_eq!(b10.unreliable_packets.len(), 1);
    match ReplicationMessage::decode_framed(&b10.unreliable_packets[0]).unwrap() {
        ReplicationMessage::UpdateDayZPlayer(upd) => {
            assert_eq!(upd.object_id, p2.object_id);
            let bytes = upd.update_state.expect("20B chunked update_state");
            assert_eq!(bytes.len(), 20);
            assert_eq!(&bytes[..2], &18u16.to_le_bytes());
            let (dec_pos, _) = decode_dayz_player_update_state(&bytes).unwrap();
            assert_eq!(dec_pos, new_pos);
        }
        other => panic!("unexpected packet: {other:?}"),
    }
    let _ = p1;
}

#[test]
fn tick_replication_parallel_matches_sequential_identically_across_64_clients() {
    let mut seq = WorldReplicationRuntime::default();
    let mut par = WorldReplicationRuntime::default();

    // Seed 200 world objects in a dense cluster so bubbles overlap substantially.
    let mut obj_ids = Vec::new();
    for e in 0..200 {
        let pos = [500.0 + ((e % 20) as f32) * 3.0, 0.0, 500.0 + ((e / 20) as f32) * 3.0];
        let spec = NetworkObjectSpec {
            kind: if e % 5 == 0 {
                EntityKind::Vehicle
            } else {
                EntityKind::Item
            },
            shape: "WoodenCrate".to_owned(),
            position: pos,
            ..Default::default()
        };
        let id_s = seq.spawn_world_object(spec.clone(), 10).unwrap();
        let id_p = par.spawn_world_object(spec, 10).unwrap();
        assert_eq!(id_s, id_p);
        obj_ids.push((id_s, pos));
    }

    // Register & spawn 64 clients across the area (reversed dpnid order to verify deterministic sorting).
    for c in (0..64u32).rev() {
        let dpnid = 1000 + c * 7;
        let pos = [505.0 + ((c % 8) as f32) * 6.0, 0.0, 505.0 + ((c / 8) as f32) * 6.0];
        let req = PlayerSpawnRequest {
            full_name: format!("Player{c}"),
            face: "SurvivorM_Mirek".to_owned(),
            position: pos,
            yaw_radians: (c as f32) * 0.1,
            stance: 0,
            snap_to_terrain: false,
        };
        seq.register_client(dpnid).unwrap();
        par.register_client(dpnid).unwrap();
        seq.spawn_player(dpnid, req.clone(), 20).unwrap();
        par.spawn_player(dpnid, req, 20).unwrap();
    }

    // Unregister one client before tick to exercise swap_remove index maintenance.
    seq.unregister_client(1000 + 31 * 7).unwrap();
    par.unregister_client(1000 + 31 * 7).unwrap();

    for tick in 0..4u64 {
        let now_ms = 100 + tick * 50;
        let now_secs = (tick as f64) * 0.05;
        if tick > 0 {
            for (idx, (id, pos)) in obj_ids.iter_mut().enumerate() {
                if idx % 3 == (tick as usize % 3) {
                    pos[0] += 0.5;
                    seq.update_entity_transform(*id, *pos, None, now_ms).unwrap();
                    par.update_entity_transform(*id, *pos, None, now_ms).unwrap();
                }
            }
            for c in 0..64u32 {
                if c == 31 {
                    continue;
                }
                let dpnid = 1000 + c * 7;
                let new_pos = [
                    505.0 + ((c % 8) as f32) * 6.0 + (tick as f32) * 4.0,
                    0.0,
                    505.0 + ((c / 8) as f32) * 6.0,
                ];
                seq.update_player_state(dpnid, new_pos, 0.2 * (tick as f32), 0, now_ms)
                    .unwrap();
                par.update_player_state(dpnid, new_pos, 0.2 * (tick as f32), 0, now_ms)
                    .unwrap();
            }
        }
        let seq_batches = seq.tick_replication(now_secs, false).unwrap();
        let par_batches = par.tick_replication_parallel(now_secs, false).unwrap();
        assert_eq!(seq_batches.len(), 63);
        assert!(seq_batches.windows(2).all(|w| w[0].dpnid < w[1].dpnid));
        assert_eq!(par_batches, seq_batches);
    }
}

#[test]
#[ignore = "requires local DayZServer installation with ChernarusPlus PBO"]
fn local_installed_chernarus_wrp_smoke_test() {
    let loaded =
        load_chernarus_from_server_root(r"C:\Program Files (x86)\Steam\steamapps\common\DayZServer")
            .unwrap();
    assert_eq!(loaded.metadata.terrain_columns, 2048);
    assert_eq!(loaded.metadata.terrain_rows, 2048);
    assert_eq!(loaded.metadata.terrain_cell_size, 7.5);
    assert_eq!(loaded.metadata.world_bounds.max_x, 15360.0);
    // NWAF / Chernogorsk ground check: finite elevation
    let h = loaded.heightfield.height_at(6063.0, 1931.0).unwrap();
    assert!(h.is_finite());
}

#[test]
fn spawn_world_object_routes_firearm_to_create_weapon_and_shirt_to_create_entity_ai() {
    let mut rt = WorldReplicationRuntime::default();
    rt.register_client(10).unwrap();
    let _p1 = rt
        .spawn_player(
            10,
            PlayerSpawnRequest {
                position: [200.0, 0.0, 200.0],
                snap_to_terrain: false,
                ..Default::default()
            },
            10,
        )
        .unwrap();

    rt.spawn_world_object(
        NetworkObjectSpec {
            kind: EntityKind::Item,
            shape: "AK101".to_owned(),
            position: [201.0, 0.0, 200.0],
            ..Default::default()
        },
        10,
    )
    .unwrap();
    rt.spawn_world_object(
        NetworkObjectSpec {
            kind: EntityKind::Item,
            shape: "TShirt_Beige".to_owned(),
            position: [202.0, 0.0, 200.0],
            ..Default::default()
        },
        10,
    )
    .unwrap();

    let mut saw_weapon = false;
    let mut saw_shirt = false;
    for step in 0..4 {
        let batches = rt.tick_replication((step as f64) * 0.05, false).unwrap();
        let b10 = batches.iter().find(|b| b.dpnid == 10).unwrap();
        for pkt in &b10.reliable_packets {
            match ReplicationMessage::decode_framed(pkt).unwrap() {
                ReplicationMessage::CreateWeapon(cw)
                    if cw.vehicle.entity_type.as_deref() == Some("AK101") =>
                {
                    saw_weapon = true;
                }
                ReplicationMessage::CreateEntityAi(ce)
                    if ce.vehicle.entity_type.as_deref() == Some("TShirt_Beige") =>
                {
                    saw_shirt = true;
                }
                _ => {}
            }
        }
    }
    assert!(saw_weapon, "expected AK101 to encode as CreateWeapon(43)");
    assert!(saw_shirt, "expected TShirt_Beige to encode as CreateEntityAI(44)");
}

// ============================================================================
// Extended Replication Parity Test Suite (15 / 16 / 120 clients, workers 1..=8,
// dynamic worker switches, reused buffers, full lifecycle & 500-tick ABA churn)
// ============================================================================

const PARITY_SENTINEL_DPNID: u32 = 0xDEAD_BEEF;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ParityMode {
    SeqFresh,
    SeqReused,
    ParFreshDefault,
    ParReusedDefault,
    ParReusedWorkers(usize),
    ParReusedDynamicWorkers,
    SeqProfiled,
    ParProfiledWorkers(usize),
}

impl ParityMode {
    fn label(self) -> String {
        match self {
            Self::SeqFresh => "seq_fresh".to_owned(),
            Self::SeqReused => "seq_reused".to_owned(),
            Self::ParFreshDefault => "par_fresh_default".to_owned(),
            Self::ParReusedDefault => "par_reused_default".to_owned(),
            Self::ParReusedWorkers(w) => format!("par_reused_w{w}"),
            Self::ParReusedDynamicWorkers => "par_reused_dynamic_workers".to_owned(),
            Self::SeqProfiled => "seq_profiled".to_owned(),
            Self::ParProfiledWorkers(w) => format!("par_profiled_w{w}"),
        }
    }
}

struct ParityRunner {
    label: String,
    mode: ParityMode,
    rt: WorldReplicationRuntime,
    reused_batches: Vec<ClientOutboundBatch>,
    profile: ReplicationTickProfile,
}

impl ParityRunner {
    fn new(mode: ParityMode, bubble_radius: f32) -> Self {
        let mut rt = WorldReplicationRuntime::new(7, bubble_radius).unwrap();
        match mode {
            ParityMode::ParReusedWorkers(w) | ParityMode::ParProfiledWorkers(w) => {
                rt.set_parallel_workers(Some(w));
                assert_eq!(rt.parallel_workers_override(), Some(w.max(1)));
            }
            _ => {}
        }
        Self {
            label: mode.label(),
            mode,
            rt,
            reused_batches: Vec::new(),
            profile: ReplicationTickProfile::default(),
        }
    }

    fn seed_sentinel(&mut self, extra_slots: usize) {
        let target_len = self.rt.client_count() + extra_slots;
        self.reused_batches.clear();
        for i in 0..target_len {
            self.reused_batches.push(ClientOutboundBatch {
                dpnid: PARITY_SENTINEL_DPNID.wrapping_sub(i as u32),
                refreshed: true,
                entered: vec![NetId(999_000 + i as u64)],
                left: vec![NetId(888_000 + i as u64)],
                reliable_packets: vec![vec![0xFE; 17]],
                unreliable_packets: vec![vec![0xED; 13]],
            });
        }
    }

    fn run_tick(
        &mut self,
        now_secs: f64,
        force_refresh: bool,
        dynamic_workers: Option<usize>,
    ) -> &[ClientOutboundBatch] {
        match self.mode {
            ParityMode::SeqFresh => {
                self.reused_batches = self.rt.tick_replication(now_secs, force_refresh).unwrap();
            }
            ParityMode::SeqReused => {
                self.rt
                    .tick_replication_into(now_secs, force_refresh, &mut self.reused_batches)
                    .unwrap();
            }
            ParityMode::ParFreshDefault => {
                self.reused_batches = self
                    .rt
                    .tick_replication_parallel(now_secs, force_refresh)
                    .unwrap();
            }
            ParityMode::ParReusedDefault | ParityMode::ParReusedWorkers(_) => {
                self.rt
                    .tick_replication_parallel_into(
                        now_secs,
                        force_refresh,
                        &mut self.reused_batches,
                    )
                    .unwrap();
            }
            ParityMode::ParReusedDynamicWorkers => {
                if let Some(w) = dynamic_workers {
                    self.rt.set_parallel_workers(Some(w));
                    assert_eq!(self.rt.parallel_workers_override(), Some(w.max(1)));
                }
                self.rt
                    .tick_replication_parallel_into(
                        now_secs,
                        force_refresh,
                        &mut self.reused_batches,
                    )
                    .unwrap();
            }
            ParityMode::SeqProfiled => {
                self.rt
                    .tick_replication_into_profiled(
                        now_secs,
                        force_refresh,
                        &mut self.reused_batches,
                        &mut self.profile,
                    )
                    .unwrap();
            }
            ParityMode::ParProfiledWorkers(_) => {
                self.rt
                    .tick_replication_parallel_into_profiled(
                        now_secs,
                        force_refresh,
                        &mut self.reused_batches,
                        &mut self.profile,
                    )
                    .unwrap();
            }
        }
        &self.reused_batches
    }
}

struct ParityFleet {
    runners: Vec<ParityRunner>,
}

impl ParityFleet {
    fn new(bubble_radius: f32, modes: &[ParityMode]) -> Self {
        assert!(!modes.is_empty());
        assert_eq!(
            modes[0],
            ParityMode::SeqFresh,
            "runner 0 must be SeqFresh oracle"
        );
        let runners = modes
            .iter()
            .copied()
            .map(|m| ParityRunner::new(m, bubble_radius))
            .collect();
        Self { runners }
    }

    fn oracle(&self) -> &WorldReplicationRuntime {
        &self.runners[0].rt
    }

    fn set_parallel_cutoff_all(&mut self, min_clients: usize) {
        for r in &mut self.runners {
            r.rt.set_parallel_cutoff(min_clients);
            assert_eq!(r.rt.parallel_cutoff(), min_clients);
        }
    }

    fn seed_sentinel_reused_batches(&mut self, extra_slots: usize) {
        for r in &mut self.runners {
            if !matches!(r.mode, ParityMode::SeqFresh | ParityMode::ParFreshDefault) {
                r.seed_sentinel(extra_slots);
            }
        }
    }

    fn register_client(&mut self, dpnid: u32) {
        for r in &mut self.runners {
            r.rt.register_client(dpnid).unwrap();
        }
    }

    fn unregister_client(&mut self, dpnid: u32) -> Option<NetId> {
        let expected = self.runners[0].rt.unregister_client(dpnid).unwrap();
        for r in &mut self.runners[1..] {
            let got = r.rt.unregister_client(dpnid).unwrap();
            assert_eq!(got, expected, "unregister_client mismatch in {}", r.label);
        }
        expected
    }

    fn set_client_replication_ready(&mut self, dpnid: u32, ready: bool) {
        for r in &mut self.runners {
            r.rt.set_client_replication_ready(dpnid, ready);
        }
    }

    fn spawn_player(
        &mut self,
        dpnid: u32,
        req: PlayerSpawnRequest,
        now_ms: u64,
    ) -> SpawnedPlayerResult {
        let expected = self.runners[0]
            .rt
            .spawn_player(dpnid, req.clone(), now_ms)
            .unwrap();
        for r in &mut self.runners[1..] {
            let got = r.rt.spawn_player(dpnid, req.clone(), now_ms).unwrap();
            assert_eq!(got, expected, "spawn_player mismatch in {}", r.label);
        }
        expected
    }

    fn spawn_world_object(&mut self, spec: NetworkObjectSpec, now_ms: u64) -> NetId {
        let expected = self.runners[0]
            .rt
            .spawn_world_object(spec.clone(), now_ms)
            .unwrap();
        for r in &mut self.runners[1..] {
            let got = r.rt.spawn_world_object(spec.clone(), now_ms).unwrap();
            assert_eq!(got, expected, "spawn_world_object mismatch in {}", r.label);
        }
        expected
    }

    fn spawn_building(
        &mut self,
        pos: [f32; 3],
        rot: [f32; 9],
        shape: &str,
        doors: Vec<BuildingDoorState>,
        now_ms: u64,
    ) -> NetId {
        let expected = self.runners[0]
            .rt
            .spawn_building(pos, rot, shape, doors.clone(), now_ms)
            .unwrap();
        for r in &mut self.runners[1..] {
            let got = r
                .rt
                .spawn_building(pos, rot, shape, doors.clone(), now_ms)
                .unwrap();
            assert_eq!(got, expected, "spawn_building mismatch in {}", r.label);
        }
        expected.0
    }

    fn despawn_world_object(&mut self, net_id: NetId) -> Option<Vec<u8>> {
        let expected = self.runners[0].rt.despawn_world_object(net_id).unwrap();
        for r in &mut self.runners[1..] {
            let got = r.rt.despawn_world_object(net_id).unwrap();
            assert_eq!(got, expected, "despawn_world_object mismatch in {}", r.label);
        }
        expected
    }

    fn update_entity_transform(
        &mut self,
        net_id: NetId,
        pos: [f32; 3],
        rot: Option<[f32; 9]>,
        now_ms: u64,
    ) {
        for r in &mut self.runners {
            r.rt.update_entity_transform(net_id, pos, rot, now_ms)
                .unwrap();
        }
    }

    fn update_player_state(
        &mut self,
        dpnid: u32,
        pos: [f32; 3],
        heading: f32,
        stance: i32,
        now_ms: u64,
    ) -> NetId {
        let expected = self.runners[0]
            .rt
            .update_player_state(dpnid, pos, heading, stance, now_ms)
            .unwrap();
        for r in &mut self.runners[1..] {
            let got = r
                .rt
                .update_player_state(dpnid, pos, heading, stance, now_ms)
                .unwrap();
            assert_eq!(got, expected, "update_player_state mismatch in {}", r.label);
        }
        expected
    }

    fn set_entity_health(&mut self, net_id: NetId, health: i32, destroyed: bool, now_ms: u64) {
        for r in &mut self.runners {
            r.rt.set_entity_health(net_id, health, destroyed, now_ms)
                .unwrap();
        }
    }

    fn consume_item_quantity(&mut self, net_id: NetId, delta: f32, now_ms: u64) {
        let expected = self.runners[0]
            .rt
            .consume_item_quantity(net_id, delta, now_ms)
            .unwrap();
        for r in &mut self.runners[1..] {
            let got = r.rt.consume_item_quantity(net_id, delta, now_ms).unwrap();
            assert_eq!(got, expected, "consume_item_quantity mismatch in {}", r.label);
        }
    }

    fn move_inventory_item(&mut self, net_id: NetId, loc: CreateLocation, now_ms: u64) {
        let expected = self.runners[0]
            .rt
            .move_inventory_item(net_id, loc.clone(), now_ms)
            .unwrap();
        for r in &mut self.runners[1..] {
            let got = r.rt.move_inventory_item(net_id, loc.clone(), now_ms).unwrap();
            assert_eq!(got, expected, "move_inventory_item mismatch in {}", r.label);
        }
    }

    fn set_building_door_state(
        &mut self,
        net_id: NetId,
        door_idx: usize,
        open: bool,
        now_ms: u64,
    ) {
        let expected = self.runners[0]
            .rt
            .set_building_door_state(net_id, door_idx, open, now_ms)
            .unwrap();
        for r in &mut self.runners[1..] {
            let got = r
                .rt
                .set_building_door_state(net_id, door_idx, open, now_ms)
                .unwrap();
            assert_eq!(got, expected, "set_building_door_state mismatch in {}", r.label);
        }
    }

    fn assert_state_counts_match_oracle(&self, context: &str) {
        let oracle = &self.runners[0].rt;
        let exp_clients = oracle.client_count();
        let exp_dirty = oracle.pending_dirty_count();
        let exp_purge = oracle.pending_purge_count();
        let exp_profiles = oracle.player_profile_count();
        let exp_max_seen = oracle.max_client_dirty_seen_count();
        let exp_active = oracle.registry().active_count();
        let exp_total = oracle.registry().total_count();
        let exp_slots = oracle.registry().slot_capacity_len();
        let exp_grid = oracle.spatial_grid().len();

        for r in &self.runners {
            assert_eq!(
                r.rt.client_count(),
                exp_clients,
                "{context}: client_count mismatch in {}",
                r.label
            );
            assert_eq!(
                r.rt.pending_dirty_count(),
                exp_dirty,
                "{context}: pending_dirty_count mismatch in {}",
                r.label
            );
            assert_eq!(
                r.rt.pending_purge_count(),
                exp_purge,
                "{context}: pending_purge_count mismatch in {}",
                r.label
            );
            assert_eq!(
                r.rt.player_profile_count(),
                exp_profiles,
                "{context}: player_profile_count mismatch in {}",
                r.label
            );
            assert_eq!(
                r.rt.max_client_dirty_seen_count(),
                exp_max_seen,
                "{context}: max_client_dirty_seen_count mismatch in {}",
                r.label
            );
            assert_eq!(
                r.rt.registry().active_count(),
                exp_active,
                "{context}: registry.active_count mismatch in {}",
                r.label
            );
            assert_eq!(
                r.rt.registry().total_count(),
                exp_total,
                "{context}: registry.total_count mismatch in {}",
                r.label
            );
            assert_eq!(
                r.rt.registry().slot_capacity_len(),
                exp_slots,
                "{context}: registry.slot_capacity_len mismatch in {}",
                r.label
            );
            assert_eq!(
                r.rt.spatial_grid().len(),
                exp_grid,
                "{context}: spatial_grid.len mismatch in {}",
                r.label
            );
            let cap: ReplicationCapacityStats = r.rt.retained_capacity_stats();
            assert!(
                cap.registry_slot_cap >= exp_slots,
                "{context}: retained registry_slot_cap < slot_capacity_len in {}",
                r.label
            );
            assert!(
                cap.client_slots_cap >= exp_clients,
                "{context}: retained client_slots_cap < client_count in {}",
                r.label
            );
        }
    }

    fn tick_and_assert_parity(
        &mut self,
        tick_idx: usize,
        now_secs: f64,
        force_refresh: bool,
        dynamic_workers: Option<usize>,
    ) -> Vec<ClientOutboundBatch> {
        let pre_purge = self.runners[0].rt.pending_purge_count();
        let oracle_batches = self.runners[0]
            .run_tick(now_secs, force_refresh, dynamic_workers)
            .to_vec();
        let expected_clients = self.runners[0].rt.client_count();

        assert_eq!(
            oracle_batches.len(),
            expected_clients,
            "tick {tick_idx}: oracle batch count != client_count"
        );
        assert!(
            oracle_batches.windows(2).all(|w| w[0].dpnid < w[1].dpnid),
            "tick {tick_idx}: oracle dpnids not strictly sorted"
        );
        for b in &oracle_batches {
            assert!(
                b.entered.windows(2).all(|w| w[0] < w[1]),
                "tick {tick_idx}: oracle entered not strictly sorted for client {}",
                b.dpnid
            );
            assert!(
                b.left.windows(2).all(|w| w[0] < w[1]),
                "tick {tick_idx}: oracle left not strictly sorted for client {}",
                b.dpnid
            );
        }
        assert_eq!(
            self.runners[0].rt.pending_dirty_count(),
            0,
            "tick {tick_idx}: oracle pending_dirty_count not cleared"
        );

        for r in &mut self.runners[1..] {
            let label = r.label.clone();
            let mode = r.mode;
            let got_batches = r.run_tick(now_secs, force_refresh, dynamic_workers);
            assert_eq!(
                got_batches.len(),
                expected_clients,
                "tick {tick_idx}: batch len mismatch in {label}"
            );
            assert!(
                got_batches.windows(2).all(|w| w[0].dpnid < w[1].dpnid),
                "tick {tick_idx}: dpnids not strictly ascending in {label}"
            );
            for (idx, (got, exp)) in got_batches.iter().zip(oracle_batches.iter()).enumerate() {
                assert_ne!(
                    got.dpnid, PARITY_SENTINEL_DPNID,
                    "tick {tick_idx}: sentinel dpnid leaked into slot {idx} in {label}"
                );
                assert_eq!(
                    got.dpnid, exp.dpnid,
                    "tick {tick_idx}: dpnid mismatch at slot {idx} in {label}"
                );
                assert_eq!(
                    got.refreshed, exp.refreshed,
                    "tick {tick_idx}: refreshed mismatch for client {} in {label}",
                    exp.dpnid
                );
                assert_eq!(
                    got.entered, exp.entered,
                    "tick {tick_idx}: entered mismatch for client {} in {label}",
                    exp.dpnid
                );
                assert_eq!(
                    got.left, exp.left,
                    "tick {tick_idx}: left mismatch for client {} in {label}",
                    exp.dpnid
                );
                assert_eq!(
                    got.reliable_packets, exp.reliable_packets,
                    "tick {tick_idx}: reliable_packets bytes/order mismatch for client {} in {label}",
                    exp.dpnid
                );
                assert_eq!(
                    got.unreliable_packets, exp.unreliable_packets,
                    "tick {tick_idx}: unreliable_packets bytes/order mismatch for client {} in {label}",
                    exp.dpnid
                );
                assert_eq!(
                    got, exp,
                    "tick {tick_idx}: full ClientOutboundBatch mismatch for client {} in {label}",
                    exp.dpnid
                );
            }

            match mode {
                ParityMode::SeqProfiled => {
                    assert!(
                        !r.profile.used_parallel,
                        "tick {tick_idx}: SeqProfiled unexpectedly reported used_parallel=true"
                    );
                    assert_eq!(r.profile.client_count, expected_clients);
                    assert_eq!(r.profile.pending_purge_before, pre_purge);
                    assert_eq!(r.profile.pending_purge_after, r.rt.pending_purge_count());
                }
                ParityMode::ParProfiledWorkers(w) => {
                    let cutoff = r.rt.parallel_cutoff();
                    let expect_par = expected_clients >= cutoff && w.min(expected_clients) > 1;
                    assert_eq!(
                        r.profile.used_parallel, expect_par,
                        "tick {tick_idx}: ParProfiledWorkers({w}) used_parallel mismatch (clients={expected_clients}, cutoff={cutoff})"
                    );
                    assert_eq!(r.profile.client_count, expected_clients);
                    assert_eq!(r.profile.pending_purge_before, pre_purge);
                    assert_eq!(r.profile.pending_purge_after, r.rt.pending_purge_count());
                }
                _ => {}
            }
        }

        self.assert_state_counts_match_oracle(&format!("after tick {tick_idx}"));
        oracle_batches
    }
}

#[derive(Default)]
struct DecodedCoverage {
    create_player: usize,
    create_creature: usize,
    update_creature_lod: usize,
    create_weapon: usize,
    create_entity_ai: usize,
    create_vehicle_like: usize,
    create_building: usize,
    update_player_unreliable: usize,
    update_pos_vehicle_unreliable: usize,
    health_reliable: usize,
    delete_object: usize,
}

impl DecodedCoverage {
    fn observe(&mut self, batches: &[ClientOutboundBatch]) {
        for batch in batches {
            for pkt in &batch.reliable_packets {
                match ReplicationMessage::decode_framed(pkt).expect("valid reliable wire packet") {
                    ReplicationMessage::CreateDayZPlayer(_) => self.create_player += 1,
                    ReplicationMessage::CreateDayZCreature(_) => self.create_creature += 1,
                    ReplicationMessage::UpdateDayZCreature(_) => self.update_creature_lod += 1,
                    ReplicationMessage::CreateWeapon(_) => self.create_weapon += 1,
                    ReplicationMessage::CreateEntityAi(_) => self.create_entity_ai += 1,
                    ReplicationMessage::CreateVehicle(_)
                    | ReplicationMessage::CreateCar(_)
                    | ReplicationMessage::CreateBoat(_) => self.create_vehicle_like += 1,
                    ReplicationMessage::CreateBuilding(_) => self.create_building += 1,
                    ReplicationMessage::UpdateVehicle(_)
                    | ReplicationMessage::UpdateCar(_)
                    | ReplicationMessage::UpdateTransport(_)
                    | ReplicationMessage::UpdateInventoryItem(_)
                    | ReplicationMessage::UpdateWeapon(_)
                    | ReplicationMessage::UpdateMagazine(_)
                    | ReplicationMessage::UpdateItemRadio(_)
                    | ReplicationMessage::UpdateItemTransmitter(_)
                    | ReplicationMessage::UpdatePerson(_)
                    | ReplicationMessage::UpdateBuilding(_) => self.health_reliable += 1,
                    ReplicationMessage::DeleteObject(_) => self.delete_object += 1,
                    _ => {}
                }
            }
            for pkt in &batch.unreliable_packets {
                match ReplicationMessage::decode_framed(pkt).expect("valid unreliable wire packet")
                {
                    ReplicationMessage::UpdateDayZPlayer(_) => self.update_player_unreliable += 1,
                    ReplicationMessage::UpdatePositionVehicle(_)
                    | ReplicationMessage::UpdatePositionWeapon(_) => {
                        self.update_pos_vehicle_unreliable += 1
                    }
                    other => panic!("unexpected message on unreliable channel: {other:?}"),
                }
            }
        }
    }
}

fn run_lifecycle_parity_scenario(initial_clients: usize) {
    let modes = [
        ParityMode::SeqFresh,
        ParityMode::SeqReused,
        ParityMode::ParFreshDefault,
        ParityMode::ParReusedDefault,
        ParityMode::ParReusedWorkers(1),
        ParityMode::ParReusedWorkers(2),
        ParityMode::ParReusedWorkers(3),
        ParityMode::ParReusedWorkers(4),
        ParityMode::ParReusedWorkers(8),
        ParityMode::ParReusedDynamicWorkers,
        ParityMode::SeqProfiled,
        ParityMode::ParProfiledWorkers(4),
    ];
    let mut fleet = ParityFleet::new(DEFAULT_BUBBLE_RADIUS, &modes);
    let ident_rot = [1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0];

    // Cluster 0 centered at (500, 0, 500): rich mix of every replicated entity kind & edge case.
    let bldg1 = fleet.spawn_building(
        [502.0, 0.0, 502.0],
        ident_rot,
        "Land_House_1W01",
        vec![BuildingDoorState::closed(false); 2],
        10,
    );
    let _bldg2 = fleet.spawn_building(
        [504.0, 0.0, 502.0],
        ident_rot,
        "Land_Garage_Row_Small",
        vec![BuildingDoorState::closed(false); 2],
        10,
    );
    let car_id = fleet.spawn_world_object(
        NetworkObjectSpec {
            kind: EntityKind::Vehicle,
            shape: "OffroadHatchback".to_owned(),
            position: [503.0, 0.0, 500.0],
            ..Default::default()
        },
        10,
    );
    let boat_id = fleet.spawn_world_object(
        NetworkObjectSpec {
            kind: EntityKind::Vehicle,
            shape: "Boat_01".to_owned(),
            position: [504.0, 0.0, 500.0],
            ..Default::default()
        },
        10,
    );
    let generic_veh_id = fleet.spawn_world_object(
        NetworkObjectSpec {
            kind: EntityKind::Vehicle,
            shape: "CustomTrailer".to_owned(),
            position: [505.0, 0.0, 500.0],
            ..Default::default()
        },
        10,
    );
    // Attached children of car_id placed outside 20m radius (BFS hierarchy pulls them into bubble).
    let _car_child_1 = fleet.spawn_world_object(
        NetworkObjectSpec {
            kind: EntityKind::Item,
            shape: "WoodenCrate".to_owned(),
            position: [525.0, 0.0, 500.0],
            parent_net_id: Some(car_id),
            ..Default::default()
        },
        10,
    );
    let _car_child_2 = fleet.spawn_world_object(
        NetworkObjectSpec {
            kind: EntityKind::Item,
            shape: "Rag".to_owned(),
            position: [526.0, 0.0, 500.0],
            parent_net_id: Some(car_id),
            ..Default::default()
        },
        10,
    );
    // Firearms (-> CreateWeapon)
    let _ak101 = fleet.spawn_world_object(
        NetworkObjectSpec {
            kind: EntityKind::Item,
            shape: "AK101".to_owned(),
            position: [501.0, 0.0, 501.0],
            ..Default::default()
        },
        10,
    );
    let _m4a1 = fleet.spawn_world_object(
        NetworkObjectSpec {
            kind: EntityKind::Item,
            shape: "M4A1".to_owned(),
            position: [501.5, 0.0, 501.0],
            ..Default::default()
        },
        10,
    );
    // Pre-damaged items (-> extra reliable UpdateInventoryItem immediately after CreateEntityAI)
    for i in 0..2 {
        let dmg_item = fleet.spawn_world_object(
            NetworkObjectSpec {
                kind: EntityKind::Item,
                shape: "Apple".to_owned(),
                position: [502.0 + i as f32 * 0.5, 0.0, 501.0],
                ..Default::default()
            },
            10,
        );
        fleet.set_entity_health(dmg_item, 2, false, 11);
    }
    // Non-default quantity items (-> scriptSynchronization on CreateEntityAI)
    let mut qty_apples = Vec::new();
    for i in 0..2 {
        let apple = fleet.spawn_world_object(
            NetworkObjectSpec {
                kind: EntityKind::Item,
                shape: "Apple".to_owned(),
                position: [503.0 + i as f32 * 0.5, 0.0, 501.0],
                ..Default::default()
            },
            10,
        );
        fleet.consume_item_quantity(apple, 40.0, 12);
        qty_apples.push(apple);
    }
    // 18 ground items in Cluster 0 so deferred_sync_queue spans >= 6 ticks at 1/5 flush cap.
    let mut cluster0_items = Vec::new();
    for i in 0..18 {
        let item = fleet.spawn_world_object(
            NetworkObjectSpec {
                kind: EntityKind::Item,
                shape: if i % 2 == 0 {
                    "Apple".to_owned()
                } else {
                    "WoodenCrate".to_owned()
                },
                position: [500.0 + (i % 6) as f32 * 0.8, 0.0, 498.0 + (i / 6) as f32 * 0.8],
                ..Default::default()
            },
            10,
        );
        cluster0_items.push(item);
    }
    // 4 creatures in Cluster 0 (high-priority actors; 2 reliable packets on create; no UpdatePositionVehicle)
    let mut creatures = Vec::new();
    for (idx, shape) in [
        "ZmbM_HermitSkinny_Beige",
        "ZmbM_PatrolNormal_Autumn",
        "Animal_CanisLupus_Grey",
        "Animal_CervusElaphus",
    ]
    .iter()
    .enumerate()
    {
        let cid = fleet.spawn_world_object(
            NetworkObjectSpec {
                kind: EntityKind::DayZCreature,
                shape: (*shape).to_owned(),
                position: [501.0 + idx as f32 * 1.2, 0.0, 499.0],
                ..Default::default()
            },
            10,
        );
        creatures.push(cid);
    }

    // Extra clusters for larger client counts (e.g. 16 or 120) so all clients have overlapping
    // bubbles without collapsing all 120 players into one giant 20m circle.
    let cluster0_players = initial_clients.min(6);
    let extra_clusters = (initial_clients.saturating_sub(cluster0_players)).div_ceil(10);
    let mut extra_objects = Vec::new();
    for cl in 0..extra_clusters {
        let base_x = 650.0 + (cl as f32) * 80.0;
        let base_z = 500.0;
        for j in 0..12 {
            let oid = fleet.spawn_world_object(
                NetworkObjectSpec {
                    kind: if j == 0 {
                        EntityKind::DayZCreature
                    } else if j == 1 {
                        EntityKind::Vehicle
                    } else {
                        EntityKind::Item
                    },
                    shape: if j == 0 {
                        "ZmbM_CitizenASkinny".to_owned()
                    } else {
                        "Apple".to_owned()
                    },
                    position: [base_x + (j % 4) as f32 * 2.0, 0.0, base_z + (j / 4) as f32 * 2.0],
                    ..Default::default()
                },
                10,
            );
            extra_objects.push(oid);
        }
    }

    // Register & spawn `initial_clients` in REVERSED non-contiguous dpnid order.
    let mut clients: Vec<(u32, NetId, u64, [f32; 3])> = Vec::with_capacity(initial_clients);
    let mut next_dpnid = 1000 + (initial_clients as u32) * 7 + 100;
    for c in (0..initial_clients).rev() {
        let dpnid = 1000 + (c as u32) * 7;
        let pos = if c < cluster0_players {
            [
                500.0 + (c % 3) as f32 * 2.0,
                0.0,
                500.0 + (c / 3) as f32 * 2.0,
            ]
        } else {
            let rel = c - cluster0_players;
            let cl = rel / 10;
            let slot = rel % 10;
            [
                650.0 + (cl as f32) * 80.0 + (slot % 5) as f32 * 2.0,
                0.0,
                500.0 + (slot / 5) as f32 * 2.0,
            ]
        };
        fleet.register_client(dpnid);
        let spawned = fleet.spawn_player(
            dpnid,
            PlayerSpawnRequest {
                full_name: format!("ParityP{c}"),
                face: "SurvivorM_Mirek".to_owned(),
                position: pos,
                yaw_radians: (c as f32) * 0.07,
                stance: 0,
                snap_to_terrain: false,
            },
            20,
        );
        clients.push((dpnid, spawned.net_id, spawned.object_id, pos));
    }
    // Sort local tracking table by dpnid so index 0 is lowest dpnid (Cluster 0).
    clients.sort_by_key(|c| c.0);

    // Attach 2 child items to client index 2 (in Cluster 0) so disconnecting it exercises BFS
    // descendant deletion into pending_purge.
    let _p2_child_a = fleet.spawn_world_object(
        NetworkObjectSpec {
            kind: EntityKind::Item,
            shape: "BandageDressing".to_owned(),
            position: clients[2].3,
            parent_net_id: Some(clients[2].1),
            ..Default::default()
        },
        21,
    );
    let _p2_child_b = fleet.spawn_world_object(
        NetworkObjectSpec {
            kind: EntityKind::Item,
            shape: "Rag".to_owned(),
            position: clients[2].3,
            parent_net_id: Some(clients[2].1),
            ..Default::default()
        },
        21,
    );

    // Hold client 0 not-ready until tick 3 to verify replication_ready gating parity.
    let gated_dpnid = clients[0].0;
    let observer_dpnid = clients[1].0;
    fleet.set_client_replication_ready(gated_dpnid, false);

    let dynamic_schedule = [1usize, 4, 2, 8, 3, 1, 8, 2, 4, 3, 8, 4, 2, 1, 8, 4];
    let mut coverage = DecodedCoverage::default();

    // Seed sentinel garbage in all reused buffers before Tick 0.
    fleet.seed_sentinel_reused_batches(5);

    // Tick 0: initial refresh + actor-priority 1/5 deferred flush.
    let t0 = fleet.tick_and_assert_parity(0, 0.0, false, Some(dynamic_schedule[0]));
    coverage.observe(&t0);
    let gated_b0 = t0.iter().find(|b| b.dpnid == gated_dpnid).unwrap();
    assert!(!gated_b0.refreshed && gated_b0.reliable_packets.is_empty());
    let obs_b0 = t0.iter().find(|b| b.dpnid == observer_dpnid).unwrap();
    assert!(obs_b0.refreshed && !obs_b0.entered.is_empty());
    // Retain Tick 0 reliable & unreliable packets to verify immutability across subsequent ticks.
    let retained_tick0_snapshot: Vec<(u32, Vec<Vec<u8>>, Vec<Vec<u8>>)> = t0
        .iter()
        .map(|b| {
            (
                b.dpnid,
                b.reliable_packets.clone(),
                b.unreliable_packets.clone(),
            )
        })
        .collect();
    let retained_tick0_ref = retained_tick0_snapshot.clone();

    // Tick 1: dirty an entity about to flush from deferred_sync_queue (just_created_scratch guard),
    // dirty a creature (must not emit UpdatePositionVehicle), and dirty a player.
    fleet.update_entity_transform(car_id, [503.2, 0.0, 500.1], None, 100);
    fleet.update_entity_transform(creatures[0], [501.3, 0.0, 499.2], None, 100);
    fleet.update_player_state(observer_dpnid, [502.2, 0.0, 500.1], 0.3, 0, 100);
    let t1 = fleet.tick_and_assert_parity(1, 0.05, false, Some(dynamic_schedule[1]));
    coverage.observe(&t1);

    // Tick 2: same-ms update (now_ms = 200), health-only reliable update, dual-channel
    // (transform + health) update, creature health update, phantom-delete (still queued),
    // and real-delete (already created).
    let created_vehicle = fleet
        .oracle()
        .client_bubble(observer_dpnid)
        .unwrap()
        .is_entity_created(car_id);
    assert!(
        created_vehicle,
        "car_id should have flushed into observer_dpnid bubble by tick 1"
    );
    fleet.set_entity_health(car_id, 2, false, 200); // health-only -> reliable only
    fleet.update_entity_transform(boat_id, [504.4, 0.0, 500.2], None, 200); // transform -> unreliable
    fleet.set_entity_health(creatures[0], 3, false, 200); // creature health -> reliable
    fleet.set_entity_health(bldg1, 1, false, 200); // building health -> reliable
    fleet.set_building_door_state(bldg1, 0, true, 200);
    // Dual-channel on player (transform + health in same tick)
    let p3_dpnid = clients[3].0;
    let p3_net_id = clients[3].1;
    fleet.update_player_state(p3_dpnid, [500.4, 0.0, 502.3], 0.5, 1, 200);
    fleet.set_entity_health(p3_net_id, 1, false, 200);

    // Pick a Cluster 0 item that is STILL queued (!is_entity_created) for observer_dpnid
    // and despawn it to verify the phantom-delete guard on refresh!
    let phantom_despawn_id = cluster0_items
        .iter()
        .copied()
        .find(|&id| {
            !fleet
                .oracle()
                .client_bubble(observer_dpnid)
                .unwrap()
                .is_entity_created(id)
        })
        .expect("expected still-queued item for phantom despawn");
    let phantom_despawn_oid = fleet
        .oracle()
        .registry()
        .get(phantom_despawn_id)
        .unwrap()
        .object_id;
    fleet.despawn_world_object(phantom_despawn_id);

    // Real delete of an ALREADY created world object (generic_veh_id) -> leaves pending_purge > 0
    assert!(
        fleet
            .oracle()
            .client_bubble(observer_dpnid)
            .unwrap()
            .is_entity_created(generic_veh_id)
    );
    let real_deleted_oid = fleet.oracle().registry().get(generic_veh_id).unwrap().object_id;
    fleet.despawn_world_object(generic_veh_id);
    assert!(
        fleet.oracle().pending_purge_count() > 0,
        "deleted tracked object must remain in pending_purge before bubble refresh"
    );

    let t2 = fleet.tick_and_assert_parity(2, 0.10, false, Some(dynamic_schedule[2]));
    coverage.observe(&t2);

    // Tick 3: second transform update on boat_id with the EXACT SAME now_ms = 200 (monotonic revision)
    // AND flip gated client 0 to replication_ready = true!
    fleet.update_entity_transform(boat_id, [504.9, 0.0, 500.3], None, 200);
    fleet.set_client_replication_ready(gated_dpnid, true);
    let t3 = fleet.tick_and_assert_parity(3, 0.15, false, Some(dynamic_schedule[3]));
    coverage.observe(&t3);
    assert!(
        t3.iter().find(|b| b.dpnid == gated_dpnid).unwrap().refreshed,
        "client 0 must refresh once replication_ready transitions false -> true"
    );

    // Tick 4: Disconnects across head, middle (with BFS children!), and tail; also specifically
    // exercise 16 -> 15 (crossing cutoff downward!) and 120 -> 118!
    let disconnect_indices: Vec<usize> = if initial_clients == 16 {
        vec![2] // 16 -> 15 crosses parallel cutoff downward; index 2 also has attached children
    } else {
        vec![2, initial_clients - 1] // 15 -> 13 or 120 -> 118
    };
    let mut disconnected_positions = Vec::new();
    for &idx in disconnect_indices.iter().rev() {
        let (dpnid, _, _, pos) = clients.remove(idx);
        fleet.unregister_client(dpnid);
        disconnected_positions.push(pos);
    }
    // Seed sentinel garbage with extra trailing slots after shrinking client count!
    fleet.seed_sentinel_reused_batches(4);
    let t4 = fleet.tick_and_assert_parity(4, 0.20, false, Some(dynamic_schedule[4]));
    coverage.observe(&t4);

    // Tick 5: Reconnect fresh higher dpnids (15 -> 16 crossing back above cutoff, or 118 -> 120!)
    for pos in disconnected_positions {
        let dpnid = next_dpnid;
        next_dpnid += 11;
        fleet.register_client(dpnid);
        let spawned = fleet.spawn_player(
            dpnid,
            PlayerSpawnRequest {
                full_name: format!("Rejoin{dpnid}"),
                face: "SurvivorF_Eva".to_owned(),
                position: pos,
                yaw_radians: 0.4,
                stance: 0,
                snap_to_terrain: false,
            },
            300,
        );
        clients.push((dpnid, spawned.net_id, spawned.object_id, pos));
    }
    clients.sort_by_key(|c| c.0);
    let t5 = fleet.tick_and_assert_parity(5, 0.25, false, Some(dynamic_schedule[5]));
    coverage.observe(&t5);

    // Tick 6: Move an inventory item into a player's Hands (must not emit UpdatePositionVehicle)
    // and continue draining deferred creates across all clients.
    let hands_item = qty_apples[0];
    let target_owner_oid = clients[1].2;
    fleet.move_inventory_item(
        hands_item,
        CreateLocation::Hands {
            parent_net_id: target_owner_oid,
        },
        350,
    );
    let t6 = fleet.tick_and_assert_parity(6, 0.30, false, Some(dynamic_schedule[6]));
    coverage.observe(&t6);

    // Ticks 7..=9: steady-state movement + worker switching + draining remaining deferred items.
    for tick in 7..=9usize {
        let now_ms = 350 + (tick as u64) * 50;
        let now_secs = (tick as f64) * 0.05;
        for (i, (dpnid, _, _, pos)) in clients.iter_mut().enumerate() {
            if i % 3 == tick % 3 {
                pos[0] += 0.4;
                fleet.update_player_state(*dpnid, *pos, 0.1 * tick as f32, 0, now_ms);
            }
        }
        fleet.update_entity_transform(
            boat_id,
            [505.0 + (tick as f32) * 0.2, 0.0, 500.3],
            None,
            now_ms,
        );
        let tb = fleet.tick_and_assert_parity(tick, now_secs, false, Some(dynamic_schedule[tick]));
        coverage.observe(&tb);
    }

    // Verify retained Tick 0 snapshot remained 100% immutable across ticks 1..=9.
    assert_eq!(retained_tick0_snapshot, retained_tick0_ref);

    // Spawn 12 fresh items in Cluster 0 right before Tick 10 so several stay in
    // deferred_sync_queue for the phantom-leave check on Tick 12's forced refresh.
    let mut fresh_deferred_items = Vec::with_capacity(12);
    for i in 0..12 {
        fresh_deferred_items.push(fleet.spawn_world_object(
            NetworkObjectSpec {
                kind: EntityKind::Item,
                shape: "Apple".to_owned(),
                position: [501.0 + (i % 4) as f32 * 0.5, 0.0, 500.0 + (i / 4) as f32 * 0.5],
                ..Default::default()
            },
            3490,
        ));
    }

    // Tick 10 (t = 3.50 >= REFRESH_INTERVAL_SECS): periodic refresh + move a player >= 10m away
    // to exercise distance-threshold refresh & DeleteObject emission.
    // Check phantom-delete guard on observer_dpnid: real_deleted_oid MUST emit DeleteObject,
    // while phantom_despawn_oid MUST NOT emit DeleteObject!
    let (far_client_dpnid, far_pos) = {
        let last = clients.last_mut().unwrap();
        last.3[0] += 35.0;
        (last.0, last.3)
    };
    fleet.update_player_state(far_client_dpnid, far_pos, 1.2, 0, 3500);
    let t10 = fleet.tick_and_assert_parity(10, 3.50, false, Some(dynamic_schedule[10]));
    coverage.observe(&t10);
    let obs_b10 = t10.iter().find(|b| b.dpnid == observer_dpnid).unwrap();
    assert!(obs_b10.refreshed);
    assert!(
        obs_b10.left.contains(&phantom_despawn_id),
        "phantom_despawn_id should appear in left on refresh"
    );
    let mut saw_real_del = false;
    for pkt in &obs_b10.reliable_packets {
        if let Ok(ReplicationMessage::DeleteObject(del)) = ReplicationMessage::decode_framed(pkt) {
            assert_ne!(
                del.id, phantom_despawn_oid,
                "uncreated despawned item must not emit phantom DeleteObject"
            );
            if del.id == real_deleted_oid {
                saw_real_del = true;
            }
        }
    }
    assert!(
        saw_real_del,
        "already-created deleted object must emit DeleteObject(32) on refresh"
    );

    // Tick 11: Despawn 2 more active objects (creature + item) right before forced refresh so
    // pending_purge_count > 0 immediately before Tick 12!
    assert!(fleet.despawn_world_object(creatures[1]).is_some());
    let active_c0_item = cluster0_items
        .iter()
        .copied()
        .find(|&id| id != phantom_despawn_id)
        .expect("distinct Cluster 0 item");
    assert!(fleet.despawn_world_object(active_c0_item).is_some());
    if let Some(&extra_id) = extra_objects.first() {
        assert!(fleet.despawn_world_object(extra_id).is_some());
    }
    let t11 = fleet.tick_and_assert_parity(11, 3.55, false, Some(dynamic_schedule[11]));
    coverage.observe(&t11);
    assert!(
        fleet.oracle().pending_purge_count() > 0,
        "expected nonzero pending_purge backlog immediately prior to forced refresh"
    );

    // Right before Tick 12's forced refresh, move one still-queued fresh item far out of range
    // to verify leaving a bubble before deferred Create* flushes never emits a phantom DeleteObject.
    let phantom_move_id = fresh_deferred_items
        .iter()
        .copied()
        .find(|&id| {
            let b = fleet.oracle().client_bubble(observer_dpnid).unwrap();
            b.tracks_object(id) && !b.is_entity_created(id)
        })
        .expect("expected still-queued fresh item right before Tick 12 forced refresh");
    let phantom_move_oid = fleet
        .oracle()
        .registry()
        .get(phantom_move_id)
        .unwrap()
        .object_id;
    fleet.update_entity_transform(phantom_move_id, [2500.0, 0.0, 2500.0], None, 3580);

    // Tick 12: FORCED REFRESH -> must purge ALL pending tombstones across all workers before
    // returning, leaving pending_purge_count == 0 and exact registry/slot/grid equality!
    let t12 = fleet.tick_and_assert_parity(12, 3.60, true, Some(dynamic_schedule[12]));
    coverage.observe(&t12);
    let obs_b12 = t12.iter().find(|b| b.dpnid == observer_dpnid).unwrap();
    assert!(obs_b12.left.contains(&phantom_move_id));
    for pkt in &obs_b12.reliable_packets {
        if let Ok(ReplicationMessage::DeleteObject(del)) = ReplicationMessage::decode_framed(pkt) {
            assert_ne!(
                del.id, phantom_move_oid,
                "uncreated out-of-range item must not emit phantom DeleteObject on forced refresh"
            );
        }
    }
    for r in &fleet.runners {
        assert_eq!(
            r.rt.pending_purge_count(),
            0,
            "pending_purge_count must be 0 after forced refresh in {}",
            r.label
        );
        assert_eq!(
            r.rt.pending_dirty_count(),
            0,
            "pending_dirty_count must be 0 after forced refresh in {}",
            r.label
        );
        let active = r.rt.registry().active_count();
        let total = r.rt.registry().total_count();
        let slots = r.rt.registry().slot_capacity_len();
        let grid_len = r.rt.spatial_grid().len();
        assert_eq!(active, total, "tombstones left after forced refresh in {}", r.label);
        assert_eq!(total, slots, "slot_capacity_len != total_count in {}", r.label);
        assert_eq!(grid_len, total, "spatial_grid.len != total_count in {}", r.label);
        assert_eq!(r.rt.client_count(), initial_clients);
    }

    // Ticks 13..=15: Post-refresh steady-state ticks verifying reused buffers & state stay clean.
    for tick in 13..=15usize {
        let now_ms = 3600 + (tick as u64) * 50;
        let now_secs = 3.60 + ((tick - 12) as f64) * 0.05;
        fleet.update_entity_transform(
            boat_id,
            [507.0 + (tick as f32) * 0.2, 0.0, 500.5],
            None,
            now_ms,
        );
        let tb = fleet.tick_and_assert_parity(tick, now_secs, false, Some(dynamic_schedule[tick]));
        coverage.observe(&tb);
    }

    // Non-vacuity checks: every major packet family was actually emitted & parity-verified!
    assert!(coverage.create_player > 0, "expected CreateDayZPlayer coverage");
    assert!(coverage.create_creature > 0, "expected CreateDayZCreature coverage");
    assert!(
        coverage.update_creature_lod > 0,
        "expected UpdateDayZCreature LOD/health coverage"
    );
    assert!(coverage.create_weapon > 0, "expected CreateWeapon coverage");
    assert!(coverage.create_entity_ai > 0, "expected CreateEntityAI coverage");
    assert!(
        coverage.create_vehicle_like > 0,
        "expected CreateVehicle/Car/Boat coverage"
    );
    assert!(coverage.create_building > 0, "expected CreateBuilding coverage");
    assert!(
        coverage.update_player_unreliable > 0,
        "expected unreliable UpdateDayZPlayer coverage"
    );
    assert!(
        coverage.update_pos_vehicle_unreliable > 0,
        "expected unreliable UpdatePositionVehicle coverage"
    );
    assert!(
        coverage.health_reliable > 0,
        "expected reliable health update coverage"
    );
    assert!(coverage.delete_object > 0, "expected DeleteObject coverage");
}

#[test]
fn tick_replication_parity_across_15_16_and_120_clients_lifecycle_and_workers() {
    for client_count in [15usize, 16, 120] {
        run_lifecycle_parity_scenario(client_count);
    }
}

#[test]
fn tick_replication_parity_cutoff_boundary_and_live_transitions() {
    let modes = [
        ParityMode::SeqFresh,
        ParityMode::SeqReused,
        ParityMode::ParReusedWorkers(1),
        ParityMode::ParReusedWorkers(4),
        ParityMode::ParReusedWorkers(8),
        ParityMode::ParProfiledWorkers(4),
    ];
    let mut fleet = ParityFleet::new(DEFAULT_BUBBLE_RADIUS, &modes);
    // Verify clamping of Some(0) -> Some(1) and None clearing on an isolated runtime.
    let mut probe = WorldReplicationRuntime::default();
    assert_eq!(probe.parallel_cutoff(), 16);
    assert_eq!(probe.parallel_workers_override(), None);
    probe.set_parallel_workers(Some(0));
    assert_eq!(probe.parallel_workers_override(), Some(1));
    probe.set_parallel_workers(Some(8));
    assert_eq!(probe.parallel_workers_override(), Some(8));
    probe.set_parallel_workers(None);
    assert_eq!(probe.parallel_workers_override(), None);

    // Seed 20 overlapping world objects.
    let mut objs = Vec::new();
    for i in 0..20 {
        objs.push(fleet.spawn_world_object(
            NetworkObjectSpec {
                kind: if i % 4 == 0 {
                    EntityKind::Vehicle
                } else {
                    EntityKind::Item
                },
                shape: "Apple".to_owned(),
                position: [200.0 + (i % 5) as f32 * 2.0, 0.0, 200.0 + (i / 5) as f32 * 2.0],
                ..Default::default()
            },
            10,
        ));
    }

    // Start at 15 clients (just below default cutoff 16).
    let mut next_dpnid = 500u32;
    let mut active_dpnids = Vec::new();
    for i in 0..15usize {
        let dpnid = next_dpnid;
        next_dpnid += 3;
        fleet.register_client(dpnid);
        fleet.spawn_player(
            dpnid,
            PlayerSpawnRequest {
                full_name: format!("Edge{i}"),
                position: [200.0 + (i % 5) as f32 * 2.0, 0.0, 200.0 + (i / 5) as f32 * 2.0],
                snap_to_terrain: false,
                ..Default::default()
            },
            20,
        );
        active_dpnids.push(dpnid);
    }

    // Tick 0 @ 15 clients -> below cutoff 16 (!used_parallel).
    fleet.tick_and_assert_parity(0, 0.0, false, None);

    // Cross upward 15 -> 16 clients -> hits cutoff 16 (used_parallel == true for ParProfiledWorkers(4)).
    let d16 = next_dpnid;
    next_dpnid += 3;
    fleet.register_client(d16);
    fleet.spawn_player(
        d16,
        PlayerSpawnRequest {
            full_name: "Edge16".to_owned(),
            position: [203.0, 0.0, 203.0],
            snap_to_terrain: false,
            ..Default::default()
        },
        30,
    );
    active_dpnids.push(d16);
    fleet.update_entity_transform(objs[0], [200.5, 0.0, 200.0], None, 40);
    fleet.tick_and_assert_parity(1, 0.05, false, None);

    // Cross downward 16 -> 15 clients with sentinel batches pre-filled.
    let removed = active_dpnids.remove(7);
    fleet.unregister_client(removed);
    fleet.seed_sentinel_reused_batches(3);
    fleet.update_entity_transform(objs[1], [202.5, 0.0, 200.0], None, 60);
    fleet.tick_and_assert_parity(2, 0.10, false, None);

    // Switch cutoff dynamically to 8 and test 7 -> 8 -> 9 clients!
    fleet.set_parallel_cutoff_all(8);
    while active_dpnids.len() > 7 {
        let d = active_dpnids.pop().unwrap();
        fleet.unregister_client(d);
    }
    fleet.seed_sentinel_reused_batches(6);
    fleet.tick_and_assert_parity(3, 0.15, false, None); // 7 < 8 -> sequential

    for step in 0..2usize {
        let d = next_dpnid;
        next_dpnid += 3;
        fleet.register_client(d);
        fleet.spawn_player(
            d,
            PlayerSpawnRequest {
                full_name: format!("Cut{step}"),
                position: [201.0 + step as f32, 0.0, 201.0],
                snap_to_terrain: false,
                ..Default::default()
            },
            100 + step as u64 * 10,
        );
        active_dpnids.push(d);
        fleet.update_entity_transform(objs[step + 2], [204.5, 0.0, 200.5], None, 120 + step as u64);
        fleet.tick_and_assert_parity(4 + step, 0.20 + step as f64 * 0.05, false, None);
    }

    // Final forced refresh clears all tombstones from the disconnects.
    fleet.tick_and_assert_parity(6, 0.35, true, None);
    for r in &fleet.runners {
        assert_eq!(r.rt.pending_purge_count(), 0);
        assert_eq!(r.rt.registry().active_count(), r.rt.registry().total_count());
        assert_eq!(
            r.rt.registry().total_count(),
            r.rt.registry().slot_capacity_len()
        );
        assert_eq!(r.rt.spatial_grid().len(), r.rt.registry().total_count());
    }

    // Verify default auto-mode (`parallel_workers_override == None`, default cutoff 16):
    // sparse fanout (< 8,000 tracked) stays zero-CSW sequential, while dense fanout (>= 8,000)
    // engages parallel execution automatically with byte-exact parity against sequential.
    let mut seq_auto_sparse = WorldReplicationRuntime::new(7, DEFAULT_BUBBLE_RADIUS).unwrap();
    let mut par_auto_sparse = WorldReplicationRuntime::new(7, DEFAULT_BUBBLE_RADIUS).unwrap();
    for i in 0..24u32 {
        let dpnid = 2000 + i;
        let req = PlayerSpawnRequest {
            full_name: format!("AutoSparse{i}"),
            position: [(i as f32) * 100.0, 0.0, 200.0],
            snap_to_terrain: false,
            ..Default::default()
        };
        seq_auto_sparse.register_client(dpnid).unwrap();
        par_auto_sparse.register_client(dpnid).unwrap();
        seq_auto_sparse.spawn_player(dpnid, req.clone(), 10).unwrap();
        par_auto_sparse.spawn_player(dpnid, req, 10).unwrap();
    }
    let mut sb = Vec::new();
    let mut pb = Vec::new();
    let mut prof = ReplicationTickProfile::default();
    seq_auto_sparse
        .tick_replication_into(0.0, false, &mut sb)
        .unwrap();
    par_auto_sparse
        .tick_replication_parallel_into_profiled(0.0, false, &mut pb, &mut prof)
        .unwrap();
    assert_eq!(pb, sb);
    assert_eq!(par_auto_sparse.total_tracked_objects(), 24);
    assert!(!prof.used_parallel);

    let mut seq_auto_dense = WorldReplicationRuntime::new(7, 250.0).unwrap();
    let mut par_auto_dense = WorldReplicationRuntime::new(7, 250.0).unwrap();
    for i in 0..96u32 {
        let dpnid = 3000 + i;
        let req = PlayerSpawnRequest {
            full_name: format!("AutoDense{i}"),
            position: [500.0 + (i % 10) as f32 * 2.0, 0.0, 500.0 + (i / 10) as f32 * 2.0],
            snap_to_terrain: false,
            ..Default::default()
        };
        seq_auto_dense.register_client(dpnid).unwrap();
        par_auto_dense.register_client(dpnid).unwrap();
        seq_auto_dense.spawn_player(dpnid, req.clone(), 10).unwrap();
        par_auto_dense.spawn_player(dpnid, req, 10).unwrap();
    }
    seq_auto_dense
        .tick_replication_into(0.0, true, &mut sb)
        .unwrap();
    par_auto_dense
        .tick_replication_parallel_into_profiled(0.0, true, &mut pb, &mut prof)
        .unwrap();
    assert_eq!(pb, sb);
    assert_eq!(par_auto_dense.total_tracked_objects(), 96 * 96);
    let expect_auto_par = std::thread::available_parallelism()
        .map(usize::from)
        .unwrap_or(1)
        > 1;
    assert_eq!(prof.used_parallel, expect_auto_par);

    seq_auto_dense
        .update_player_state(3000, [501.0, 0.0, 501.0], 0.4, 0, 50)
        .unwrap();
    par_auto_dense
        .update_player_state(3000, [501.0, 0.0, 501.0], 0.4, 0, 50)
        .unwrap();
    seq_auto_dense
        .tick_replication_into(0.05, false, &mut sb)
        .unwrap();
    par_auto_dense
        .tick_replication_parallel_into_profiled(0.05, false, &mut pb, &mut prof)
        .unwrap();
    assert_eq!(pb, sb);
    assert_eq!(prof.used_parallel, expect_auto_par);
}

#[test]
fn tick_replication_parity_500_tick_heavy_churn_aba_slot_recycling() {
    // 24 clients + 80 world objects across 500 ticks:
    // - Replaces 2 clients every 5 ticks (198 client replacements)
    // - Replaces 4 objects every tick (2,000 object replacements)
    // Dense slot indices recycle ~25x while NetId climbs > 2,300, catching any ABA,
    // generation-mismatch, tracker_count, SoA swap_remove, or scratch-leak bug.
    const NUM_CLIENTS: usize = 24;
    const NUM_OBJECTS: usize = 80;
    const TICKS: usize = 500;

    let modes = [
        ParityMode::SeqFresh,
        ParityMode::SeqReused,
        ParityMode::ParReusedWorkers(1),
        ParityMode::ParReusedWorkers(2),
        ParityMode::ParReusedWorkers(4),
        ParityMode::ParReusedWorkers(8),
        ParityMode::ParReusedDynamicWorkers,
    ];
    let mut fleet = ParityFleet::new(DEFAULT_BUBBLE_RADIUS, &modes);
    let worker_cycle = [1usize, 2, 4, 8, 3, 4, 2, 8];

    let mut peers: Vec<(u32, [f32; 3])> = Vec::with_capacity(NUM_CLIENTS);
    let mut next_dpnid = 1u32;
    for i in 0..NUM_CLIENTS {
        let dpnid = next_dpnid;
        next_dpnid += 1;
        let pos = [
            1000.0 + (i % 6) as f32 * 8.0,
            0.0,
            1000.0 + (i / 6) as f32 * 8.0,
        ];
        fleet.register_client(dpnid);
        fleet.spawn_player(
            dpnid,
            PlayerSpawnRequest {
                full_name: format!("Churn{dpnid}"),
                face: "SurvivorM_Mirek".to_owned(),
                position: pos,
                yaw_radians: 0.0,
                stance: 0,
                snap_to_terrain: false,
            },
            1,
        );
        peers.push((dpnid, pos));
    }

    let mut objects: Vec<(NetId, [f32; 3])> = Vec::with_capacity(NUM_OBJECTS);
    for i in 0..NUM_OBJECTS {
        let pos = [
            995.0 + (i % 10) as f32 * 5.0,
            0.0,
            995.0 + (i / 10) as f32 * 5.0,
        ];
        let id = fleet.spawn_world_object(
            NetworkObjectSpec {
                kind: if i % 5 == 0 {
                    EntityKind::Vehicle
                } else if i % 7 == 0 {
                    EntityKind::DayZCreature
                } else {
                    EntityKind::Item
                },
                shape: if i % 7 == 0 {
                    "ZmbM_HermitSkinny_Beige".to_owned()
                } else {
                    "Apple".to_owned()
                },
                position: pos,
                ..Default::default()
            },
            1,
        );
        objects.push((id, pos));
    }

    fleet.seed_sentinel_reused_batches(4);
    let mut replaced_clients = 0usize;
    let mut replaced_objects = 0usize;

    for tick in 0..TICKS {
        let now_ms = ((tick as u64) + 1) * 33;
        let now_secs = (tick as f64) / 30.0;

        if tick > 0 && tick % 5 == 0 {
            for slot_off in 0..2 {
                let idx = (tick / 5 + slot_off) % peers.len();
                let (old_dpnid, pos) = peers[idx];
                fleet.unregister_client(old_dpnid);
                let new_dpnid = next_dpnid;
                next_dpnid += 1;
                fleet.register_client(new_dpnid);
                fleet.spawn_player(
                    new_dpnid,
                    PlayerSpawnRequest {
                        full_name: format!("Churn{new_dpnid}"),
                        face: "SurvivorM_Mirek".to_owned(),
                        position: pos,
                        yaw_radians: (tick as f32) * 0.05,
                        stance: 0,
                        snap_to_terrain: false,
                    },
                    now_ms,
                );
                peers[idx] = (new_dpnid, pos);
                replaced_clients += 1;
            }
        }

        for k in 0..4usize {
            let slot = (tick * 4 + k) % objects.len();
            let (old_id, pos) = objects[slot];
            fleet.despawn_world_object(old_id);
            let new_id = fleet.spawn_world_object(
                NetworkObjectSpec {
                    kind: if (tick + k) % 6 == 0 {
                        EntityKind::Vehicle
                    } else {
                        EntityKind::Item
                    },
                    shape: "Apple".to_owned(),
                    position: pos,
                    ..Default::default()
                },
                now_ms,
            );
            objects[slot] = (new_id, pos);
            replaced_objects += 1;
        }

        // Move subset of players + objects every tick to drive continuous dirty slices & refreshes.
        for (i, (dpnid, pos)) in peers.iter_mut().enumerate() {
            if (i + tick) % 4 == 0 {
                let phase = ((tick % 60) as f32) * 0.1;
                pos[0] = 1000.0 + (i % 6) as f32 * 8.0 + phase.sin() * 6.0;
                pos[2] = 1000.0 + (i / 6) as f32 * 8.0 + phase.cos() * 6.0;
                fleet.update_player_state(*dpnid, *pos, phase, 0, now_ms);
            }
        }
        let dirty_obj_idx = tick % objects.len();
        objects[dirty_obj_idx].1[0] += 0.1;
        let (oid, opos) = objects[dirty_obj_idx];
        fleet.update_entity_transform(oid, opos, None, now_ms);
        if tick % 11 == 0 {
            fleet.set_entity_health(oid, (tick % 4) as i32, false, now_ms);
        }

        let force_refresh = tick > 0 && tick % 100 == 0;
        let dyn_w = worker_cycle[tick % worker_cycle.len()];
        fleet.tick_and_assert_parity(tick, now_secs, force_refresh, Some(dyn_w));
    }

    assert_eq!(replaced_clients, 198);
    assert_eq!(replaced_objects, 2_000);

    // Final forced refresh flushes every remaining tombstone across all runners.
    fleet.tick_and_assert_parity(TICKS, (TICKS as f64) / 30.0 + 5.0, true, Some(4));
    for r in &fleet.runners {
        assert_eq!(r.rt.client_count(), NUM_CLIENTS);
        assert_eq!(r.rt.pending_purge_count(), 0);
        assert_eq!(r.rt.registry().active_count(), NUM_CLIENTS + NUM_OBJECTS);
        assert_eq!(r.rt.registry().total_count(), NUM_CLIENTS + NUM_OBJECTS);
        assert_eq!(
            r.rt.registry().slot_capacity_len(),
            NUM_CLIENTS + NUM_OBJECTS,
            "dense slot capacity must remain flat under heavy churn in {}",
            r.label
        );
        assert_eq!(r.rt.spatial_grid().len(), NUM_CLIENTS + NUM_OBJECTS);
    }
}

#[test]
fn tick_replication_parity_120_client_soak_churn_pattern_and_no_skip_constants() {
    // Verify bubble / cadence constants have not been weakened or altered.
    assert_eq!(DEFAULT_BUBBLE_RADIUS, 20.0);
    assert_eq!(REFRESH_DIST_SQ_THRESHOLD, 100.0);
    assert_eq!(REFRESH_INTERVAL_SECS, 3.0);
    assert_eq!(DEFERRED_SYNC_DIVISOR, 5);

    // Mirror bench_sustained_soak(120, 40) geometry & churn pattern (2 peer replacements / 10 ticks
    // after tick 0, 4 object replacements / tick, 120 players moving every tick).
    const NUM_CLIENTS: usize = 120;
    const NUM_OBJECTS: usize = 240;
    const TICKS: usize = 40;

    let modes = [
        ParityMode::SeqFresh,
        ParityMode::SeqReused,
        ParityMode::ParReusedWorkers(2),
        ParityMode::ParReusedWorkers(4),
        ParityMode::ParReusedWorkers(8),
        ParityMode::ParReusedDynamicWorkers,
    ];
    let mut fleet = ParityFleet::new(DEFAULT_BUBBLE_RADIUS, &modes);
    let worker_cycle = [8usize, 4, 2, 1, 3, 4];

    let mut peers: Vec<(u32, [f32; 3])> = Vec::with_capacity(NUM_CLIENTS);
    let mut next_dpnid = 1u32;
    for i in 0..NUM_CLIENTS {
        let dpnid = next_dpnid;
        next_dpnid += 1;
        let angle = (i as f32) * 0.25;
        let pos = [
            6500.0 + angle.cos() * 160.0,
            10.0,
            2400.0 + angle.sin() * 160.0,
        ];
        fleet.register_client(dpnid);
        fleet.spawn_player(
            dpnid,
            PlayerSpawnRequest {
                full_name: format!("SoakParity{dpnid}"),
                face: "SurvivorM_Mirek".to_owned(),
                position: pos,
                yaw_radians: 0.0,
                stance: 0,
                snap_to_terrain: false,
            },
            1,
        );
        peers.push((dpnid, pos));
    }

    let mut objects: Vec<NetId> = Vec::with_capacity(NUM_OBJECTS);
    for i in 0..NUM_OBJECTS {
        let pos = [
            6340.0 + ((i % 24) as f32) * 14.0,
            10.0,
            2240.0 + ((i / 24) as f32) * 32.0,
        ];
        objects.push(fleet.spawn_world_object(
            NetworkObjectSpec {
                kind: if i % 4 == 0 {
                    EntityKind::Vehicle
                } else {
                    EntityKind::Item
                },
                shape: "Apple".to_owned(),
                position: pos,
                ..Default::default()
            },
            1,
        ));
    }

    let mut total_reliable_pkts = 0usize;
    let mut total_unreliable_pkts = 0usize;

    for tick in 0..TICKS {
        let now_ms = ((tick as u64) + 1) * 1000 / 30;
        let now_secs = (tick as f64) / 30.0;

        if tick > 0 && tick % 10 == 0 {
            for slot in 0..2 {
                let idx = (tick / 10 + slot) % peers.len();
                let (old_dpnid, pos) = peers[idx];
                fleet.unregister_client(old_dpnid);
                let new_dpnid = next_dpnid;
                next_dpnid += 1;
                fleet.register_client(new_dpnid);
                fleet.spawn_player(
                    new_dpnid,
                    PlayerSpawnRequest {
                        full_name: format!("SoakParity{new_dpnid}"),
                        face: "SurvivorM_Mirek".to_owned(),
                        position: pos,
                        yaw_radians: 0.0,
                        stance: 0,
                        snap_to_terrain: false,
                    },
                    now_ms,
                );
                peers[idx] = (new_dpnid, pos);
            }
        }

        for k in 0..4usize {
            let slot = (tick * 4 + k) % objects.len();
            let old_id = objects[slot];
            fleet.despawn_world_object(old_id);
            let pos = [
                6340.0 + ((slot % 24) as f32) * 14.0,
                10.0,
                2240.0 + ((slot / 24) as f32) * 32.0,
            ];
            objects[slot] = fleet.spawn_world_object(
                NetworkObjectSpec {
                    kind: EntityKind::Item,
                    shape: "Apple".to_owned(),
                    position: pos,
                    ..Default::default()
                },
                now_ms,
            );
        }

        for (i, (dpnid, pos)) in peers.iter_mut().enumerate() {
            let heading = (tick as f32) * 0.02 + (i as f32) * 0.05;
            pos[0] += heading.cos() * 0.15;
            pos[2] += heading.sin() * 0.15;
            fleet.update_player_state(*dpnid, *pos, heading, 0, now_ms);
        }

        let batches = fleet.tick_and_assert_parity(
            tick,
            now_secs,
            false,
            Some(worker_cycle[tick % worker_cycle.len()]),
        );
        for b in &batches {
            total_reliable_pkts += b.reliable_packets.len();
            total_unreliable_pkts += b.unreliable_packets.len();
        }
    }

    assert!(total_reliable_pkts > 0, "expected nonzero reliable replication");
    assert!(
        total_unreliable_pkts > 0,
        "expected nonzero unreliable replication"
    );

    fleet.tick_and_assert_parity(TICKS, (TICKS as f64) / 30.0 + 5.0, true, Some(4));
    for r in &fleet.runners {
        assert_eq!(r.rt.client_count(), NUM_CLIENTS);
        assert_eq!(r.rt.pending_purge_count(), 0);
        assert_eq!(r.rt.registry().total_count(), NUM_CLIENTS + NUM_OBJECTS);
        assert_eq!(
            r.rt.registry().slot_capacity_len(),
            NUM_CLIENTS + NUM_OBJECTS
        );
        assert_eq!(r.rt.spatial_grid().len(), NUM_CLIENTS + NUM_OBJECTS);
    }

    // Verify repeated creation/drop of parallel runtimes cleans up any persistent worker pools cleanly.
    for round in 0..8u32 {
        let mut rt = WorldReplicationRuntime::default();
        rt.set_parallel_workers(Some(4));
        for c in 0..16u32 {
            let dpnid = round * 100 + c + 1;
            rt.register_client(dpnid).unwrap();
            rt.spawn_player(
                dpnid,
                PlayerSpawnRequest {
                    position: [100.0 + (c as f32), 0.0, 100.0],
                    snap_to_terrain: false,
                    ..Default::default()
                },
                1,
            )
            .unwrap();
        }
        let mut buf = Vec::new();
        rt.tick_replication_parallel_into(0.0, false, &mut buf)
            .unwrap();
        assert_eq!(buf.len(), 16);
    }
}

