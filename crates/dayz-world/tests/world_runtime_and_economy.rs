use dayz_world::economy::{
    CentralEconomySpawner, EconomyError, LootFlags, LootSpawnPolicy, LootTypeSpec,
    default_chernarus_loot_bubbles,
};
use dayz_world::entity::{EntityKind, NetworkObjectSpec};
use dayz_world::replication_wire::{DEFAULT_DAYZ_PLAYER_INITIAL_STATE_BYTES, ReplicationMessage};
use dayz_world::terrain::TerrainHeightfield;
use dayz_world::wire_codec::{
    CreateLocation, decode_create_location, decode_dayz_player_update_state,
};
use dayz_world::world_runtime::{PlayerSpawnRequest, WorldReplicationRuntime, WorldRuntimeError};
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
