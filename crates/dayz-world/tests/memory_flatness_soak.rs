use dayz_world::bubble::{DEFAULT_BUBBLE_RADIUS, SpatialGrid};
use dayz_world::creature_ai::{AiPlayerTarget, CreatureAiWorld, CreatureKind};
use dayz_world::entity::{EntityKind, EntityRegistry, NetworkObjectSpec};
use dayz_world::replication_wire::{MissionHeaderMsg, ReplicationMessage, merge_addon_lists};
use dayz_world::world_runtime::{PlayerSpawnRequest, WorldReplicationRuntime};
use std::collections::VecDeque;

#[test]
fn mission_header_merge_addon_lists_deduplicates_case_insensitively_and_roundtrips() {
    let base = vec![
        "DZ_Data".to_owned(),
        "".to_owned(),
        "DZ_Characters".to_owned(),
        "dz_data".to_owned(),
    ];
    let merged = merge_addon_lists(
        &base,
        ["  ", "dz_characters", "@CF;Dabs_Framework; ", " @cf "],
    );
    assert_eq!(
        merged,
        vec![
            "DZ_Data".to_owned(),
            "DZ_Characters".to_owned(),
            "@CF".to_owned(),
            "Dabs_Framework".to_owned(),
        ]
    );

    let mut hdr = MissionHeaderMsg {
        game_type: "Coop".to_owned(),
        island: "ChernarusPlus".to_owned(),
        name: "Modded Soak".to_owned(),
        add_ons: vec!["DZ_Worlds_ChernarusPlus".to_owned()],
        ..Default::default()
    }
    .with_extra_addons(["dz_worlds_chernarusplus", "CommunityFramework", "  ", "MyMod"]);
    hdr.merge_addons(["mymod", "AnotherMod"]);
    assert_eq!(
        hdr.add_ons,
        vec![
            "DZ_Worlds_ChernarusPlus".to_owned(),
            "CommunityFramework".to_owned(),
            "MyMod".to_owned(),
            "AnotherMod".to_owned(),
        ]
    );

    let msg = ReplicationMessage::MissionHeader(hdr);
    let wire = msg.encode_framed().unwrap();
    assert_eq!(ReplicationMessage::decode_framed(&wire).unwrap(), msg);
}

#[test]
fn entity_registry_and_world_runtime_10k_churn_is_memory_flat() {
    // 1. Direct 10,000-cycle EntityRegistry + SpatialGrid churn with steady-state cap = 64.
    const STEADY_POOL: usize = 64;
    const CHURN_CYCLES: usize = 10_000;

    let mut reg = EntityRegistry::new();
    let mut grid = SpatialGrid::new(DEFAULT_BUBBLE_RADIUS).unwrap();
    let mut active_pool = VecDeque::with_capacity(STEADY_POOL + 1);
    let mut touched_cells = Vec::new();

    for step in 0..CHURN_CYCLES {
        let pos = [
            1000.0 + ((step % 17) as f32) * 15.0,
            10.0,
            2000.0 + ((step % 13) as f32) * 15.0,
        ];
        let obj = reg
            .create_object(
                7,
                NetworkObjectSpec {
                    kind: EntityKind::Item,
                    shape: "WoodenCrate".to_owned(),
                    position: pos,
                    ..Default::default()
                },
                step as u64,
            )
            .unwrap();
        let net_id = obj.net_id;
        grid.upsert(net_id, pos).unwrap();
        touched_cells.push(grid.cell_for(pos[0], pos[2]).unwrap());
        active_pool.push_back(net_id);

        if active_pool.len() > STEADY_POOL {
            let old = active_pool.pop_front().unwrap();
            assert!(grid.remove(old));
            reg.delete_by_net_id(7, old).unwrap();
            assert!(reg.purge_deleted(old).is_some());
        }
        assert!(reg.slot_capacity_len() <= STEADY_POOL);
        assert_eq!(reg.total_count(), reg.slot_capacity_len());
        assert_eq!(grid.len(), active_pool.len());
    }

    // Drain remaining active entities and confirm zero tombstones / orphaned SpatialGrid IDs.
    while let Some(old) = active_pool.pop_front() {
        assert!(grid.remove(old));
        reg.delete_by_net_id(7, old).unwrap();
        assert!(reg.purge_deleted(old).is_some());
    }
    assert_eq!(reg.active_count(), 0);
    assert_eq!(reg.total_count(), 0);
    assert_eq!(reg.slot_capacity_len(), 0);
    assert_eq!(reg.iter_all().count(), 0);
    assert!(grid.is_empty());
    for (cx, cz) in touched_cells {
        assert!(grid.cell_entities(cx, cz).is_empty());
    }

    // 2. Full WorldReplicationRuntime + CreatureAiWorld 10,000+ operation churn.
    const PEER_WINDOW: usize = 16;
    const ITERATIONS: usize = 2_500;
    const MAX_CREATURES: usize = 64;

    let mut rt = WorldReplicationRuntime::new(7, DEFAULT_BUBBLE_RADIUS).unwrap();
    let mut ai = CreatureAiWorld::new(MAX_CREATURES);
    ai.set_corpse_lifetime_secs(0.05);

    let mut active_peers = VecDeque::with_capacity(PEER_WINDOW + 1);
    let mut active_world_objs = VecDeque::with_capacity(PEER_WINDOW + 1);

    for step in 0..ITERATIONS {
        let dpnid = (step + 1) as u32;
        let base_x = 4000.0 + ((step % 8) as f32) * 12.0;
        let base_z = 4000.0 + ((step % 8) as f32) * 12.0;

        // Join peer + spawn player
        rt.register_client(dpnid).unwrap();
        rt.spawn_player(
            dpnid,
            PlayerSpawnRequest {
                full_name: format!("Peer{dpnid}"),
                face: "SurvivorM_Mirek".to_owned(),
                position: [base_x, 0.0, base_z],
                snap_to_terrain: false,
                ..Default::default()
            },
            step as u64,
        )
        .unwrap();
        active_peers.push_back(dpnid);

        // Spawn a world object / creature in bubble
        let world_net_id = rt
            .spawn_world_object(
                NetworkObjectSpec {
                    kind: EntityKind::DayZCreature,
                    shape: "ZmbM_HermitSkinny_Beige".to_owned(),
                    position: [base_x + 3.0, 0.0, base_z + 2.0],
                    ..Default::default()
                },
                step as u64,
            )
            .unwrap();
        active_world_objs.push_back(world_net_id);

        // Dirty-epoch transform churn on player + world object
        rt.update_player_state(
            dpnid,
            [base_x + 0.5, 0.0, base_z + 0.5],
            0.25,
            0,
            step as u64 + 1,
        )
        .unwrap();
        rt.update_entity_transform(
            world_net_id,
            [base_x + 3.5, 0.0, base_z + 2.5],
            None,
            step as u64 + 1,
        )
        .unwrap();

        // Bounded CreatureAiWorld spawn/damage/death/cleanup churn
        if let Some(cid) = ai.spawn_agent(
            CreatureKind::Infected,
            "ZmbM_HermitSkinny_Beige",
            [base_x + 3.0, 0.0, base_z + 2.0],
            25.0,
            None,
        ) {
            ai.bind_net_id(cid, world_net_id);
            if step % 2 == 0 {
                ai.apply_damage(cid, 999.0);
            }
        }
        let target = [AiPlayerTarget {
            player_id: dpnid as u64,
            position: [base_x + 0.5, 0.0, base_z + 0.5],
            noise_radius: 15.0,
        }];
        let _ai_out = ai.step_ai(0.1, &target, None, None);
        assert!(ai.len() <= MAX_CREATURES);

        let force_refresh = step % 32 == 0;
        let _batches = rt
            .tick_replication_parallel((step as f64) * 0.05, force_refresh)
            .unwrap();
        assert_eq!(rt.pending_dirty_count(), 0);

        if active_peers.len() > PEER_WINDOW {
            let old_peer = active_peers.pop_front().unwrap();
            rt.unregister_client(old_peer).unwrap();
        }
        if active_world_objs.len() > PEER_WINDOW {
            let old_obj = active_world_objs.pop_front().unwrap();
            let pkt = rt.despawn_world_object(old_obj).unwrap();
            assert!(pkt.is_some());
        }

        // Dense EntityRegistry + pending_purge + active client counts stay strictly bounded.
        assert!(rt.client_count() <= PEER_WINDOW);
        assert!(rt.registry().slot_capacity_len() <= PEER_WINDOW * 4 + 32);
    }

    // Complete final churn teardown: despawn all world objects, expire remaining AI corpses,
    // and unregister all peers.
    while let Some(obj) = active_world_objs.pop_front() {
        let _ = rt.despawn_world_object(obj).unwrap();
    }
    while let Some(peer) = active_peers.pop_front() {
        rt.unregister_client(peer).unwrap();
    }
    // Expire any remaining living/corpse AI agents cleanly.
    let remaining_ids: Vec<u64> = ai.agents().iter().map(|a| a.id).collect();
    for id in remaining_ids {
        ai.apply_damage(id, 10_000.0);
    }
    let _ = ai.step_ai(0.2, &[], None, None);

    assert_eq!(rt.client_count(), 0);
    assert_eq!(rt.pending_dirty_count(), 0);
    assert_eq!(rt.pending_purge_count(), 0);
    assert_eq!(rt.player_profile_count(), 0);
    assert_eq!(rt.max_client_dirty_seen_count(), 0);
    assert_eq!(rt.registry().active_count(), 0);
    assert_eq!(rt.registry().total_count(), 0);
    assert_eq!(rt.registry().slot_capacity_len(), 0);
    assert!(rt.spatial_grid().is_empty());
    assert!(ai.is_empty());
}
