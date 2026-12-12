use dayz_world::bubble::SpatialGrid;
use dayz_world::combat_spatial::has_line_of_sight;
use dayz_world::entity::{EntityKind, EntityRegistry, MIN_SERVER_STATE_FOR_CREATE, NetworkObjectSpec};
use dayz_world::replication_wire::{
    MSG_REQUEST_RESPAWN, ReplicationMessage,
};
use dayz_world::terrain::TerrainHeightfield;
use dayz_world::wire_codec::{
    ANIMAL_INITIAL_STATE_BYTES, INFECTED_INITIAL_STATE_BYTES,
};
use dayz_world::world_runtime::{PlayerSpawnRequest, WorldReplicationRuntime};

#[test]
fn has_line_of_sight_checks_buildings_static_objects_terrain_and_reuses_buffer() {
    let mut registry = EntityRegistry::new();
    let mut grid = SpatialGrid::new(50.0).unwrap();

    // Flat 32x32 terrain at height 10.0m, 10m cell spacing (310x310m).
    let flat_terrain =
        TerrainHeightfield::from_heights(32, 32, 10.0, vec![10.0; 32 * 32]).unwrap();

    let origin = [100.0, 12.0, 100.0];
    let target = [140.0, 12.0, 100.0];
    let mut candidates = Vec::with_capacity(64);
    let initial_cap = candidates.capacity();

    // Non-finite inputs fail closed cleanly.
    assert!(!has_line_of_sight(
        &grid,
        &registry,
        Some(&flat_terrain),
        [f32::NAN, 12.0, 100.0],
        target,
        None,
        None,
        &mut candidates,
    ));
    assert!(!has_line_of_sight(
        &grid,
        &registry,
        Some(&flat_terrain),
        origin,
        [140.0, f32::INFINITY, 100.0],
        None,
        None,
        &mut candidates,
    ));

    // Clear LOS over flat terrain with no obstacles.
    assert!(has_line_of_sight(
        &grid,
        &registry,
        Some(&flat_terrain),
        origin,
        target,
        None,
        None,
        &mut candidates,
    ));

    // Non-occluders (creature + loose item) along the ray must not block world LOS.
    let zmb = registry
        .create_object(
            MIN_SERVER_STATE_FOR_CREATE,
            NetworkObjectSpec {
                kind: EntityKind::DayZCreature,
                shape: "ZmbM_HermitSkinny_Beige".to_owned(),
                position: [115.0, 10.0, 100.0],
                ..Default::default()
            },
            1,
        )
        .unwrap();
    grid.upsert(zmb.net_id, zmb.position).unwrap();

    let item = registry
        .create_object(
            MIN_SERVER_STATE_FOR_CREATE,
            NetworkObjectSpec {
                kind: EntityKind::Item,
                shape: "BandageDressing".to_owned(),
                position: [125.0, 10.0, 100.0],
                ..Default::default()
            },
            2,
        )
        .unwrap();
    grid.upsert(item.net_id, item.position).unwrap();

    assert!(has_line_of_sight(
        &grid,
        &registry,
        Some(&flat_terrain),
        origin,
        target,
        None,
        None,
        &mut candidates,
    ));

    // A Building between origin and target blocks LOS unless explicitly ignored.
    let bldg = registry
        .create_object(
            MIN_SERVER_STATE_FOR_CREATE,
            NetworkObjectSpec {
                kind: EntityKind::Building,
                shape: "Land_House_1W01".to_owned(),
                position: [120.0, 10.0, 100.0],
                ..Default::default()
            },
            3,
        )
        .unwrap();
    let bldg_id = bldg.net_id;
    grid.upsert(bldg_id, bldg.position).unwrap();

    assert!(!has_line_of_sight(
        &grid,
        &registry,
        Some(&flat_terrain),
        origin,
        target,
        None,
        None,
        &mut candidates,
    ));
    assert!(has_line_of_sight(
        &grid,
        &registry,
        Some(&flat_terrain),
        origin,
        target,
        Some(bldg_id),
        None,
        &mut candidates,
    ));

    // Remove the building; insert a StaticObject (boulder/wall) and confirm it also occludes.
    grid.remove(bldg_id);
    registry
        .delete_by_net_id(MIN_SERVER_STATE_FOR_CREATE, bldg_id)
        .unwrap();
    let rock = registry
        .create_object(
            MIN_SERVER_STATE_FOR_CREATE,
            NetworkObjectSpec {
                kind: EntityKind::StaticObject,
                shape: "Static_Rock_Wall".to_owned(),
                position: [120.0, 10.0, 100.0],
                ..Default::default()
            },
            4,
        )
        .unwrap();
    let rock_id = rock.net_id;
    grid.upsert(rock_id, rock.position).unwrap();

    assert!(!has_line_of_sight(
        &grid,
        &registry,
        None,
        origin,
        target,
        None,
        None,
        &mut candidates,
    ));

    // Clear the rock, then raise a terrain hill across col 12 (x = 120.0) to 25.0m.
    grid.remove(rock_id);
    registry
        .delete_by_net_id(MIN_SERVER_STATE_FOR_CREATE, rock_id)
        .unwrap();

    let mut ridge_heights = vec![10.0; 32 * 32];
    for row in 0..32 {
        ridge_heights[row * 32 + 12] = 25.0;
    }
    let ridge_terrain = TerrainHeightfield::from_heights(32, 32, 10.0, ridge_heights).unwrap();

    assert!(!has_line_of_sight(
        &grid,
        &registry,
        Some(&ridge_terrain),
        origin,
        target,
        None,
        None,
        &mut candidates,
    ));

    // Shooting high above the ridge remains unobstructed.
    assert!(has_line_of_sight(
        &grid,
        &registry,
        Some(&ridge_terrain),
        [100.0, 30.0, 100.0],
        [140.0, 30.0, 100.0],
        None,
        None,
        &mut candidates,
    ));

    // Caller-owned candidate buffer stayed zero-alloc across every call.
    assert_eq!(candidates.capacity(), initial_cap);
}

#[test]
fn creature_spawn_movement_and_death_replicate_via_dirty_wire_slab() {
    let mut rt = WorldReplicationRuntime::default();
    rt.register_client(10).unwrap();
    rt.register_client(20).unwrap();

    let _p1 = rt
        .spawn_player(
            10,
            PlayerSpawnRequest {
                full_name: "Alice".to_owned(),
                face: "SurvivorF_Eva".to_owned(),
                position: [5000.0, 10.0, 5000.0],
                yaw_radians: 0.0,
                stance: 0,
                snap_to_terrain: false,
            },
            1,
        )
        .unwrap();
    let _p2 = rt
        .spawn_player(
            20,
            PlayerSpawnRequest {
                full_name: "Bob".to_owned(),
                face: "SurvivorM_Mirek".to_owned(),
                position: [5020.0, 10.0, 5000.0],
                yaw_radians: 0.0,
                stance: 0,
                snap_to_terrain: false,
            },
            2,
        )
        .unwrap();

    let infected_id = rt
        .spawn_world_object(
            NetworkObjectSpec {
                kind: EntityKind::DayZCreature,
                shape: "ZmbM_HermitSkinny_Beige".to_owned(),
                position: [5010.0, 10.0, 5005.0],
                ..Default::default()
            },
            3,
        )
        .unwrap();
    let wolf_id = rt
        .spawn_world_object(
            NetworkObjectSpec {
                kind: EntityKind::DayZCreature,
                shape: "Animal_CanisLupus_Grey".to_owned(),
                position: [5012.0, 10.0, 5006.0],
                ..Default::default()
            },
            4,
        )
        .unwrap();

    let infected_oid = rt.registry().get(infected_id).unwrap().object_id;
    let wolf_oid = rt.registry().get(wolf_id).unwrap().object_id;

    // 1. Flush deferred 1/5th BubbleEnter creations across both peers (peer player + 2 creatures = 3 ticks).
    let mut saw_infected = [false; 2];
    let mut saw_wolf = [false; 2];
    for step in 0..5 {
        let batches = rt.tick_replication(1.0 + step as f64 * 0.05, step == 0).unwrap();
        assert_eq!(batches.len(), 2);
        for batch in &batches {
            let slot = usize::from(batch.dpnid == 20);
            for pkt in &batch.reliable_packets {
                if let Ok(ReplicationMessage::CreateDayZCreature(msg)) =
                    ReplicationMessage::decode_framed(pkt)
                {
                    assert!(msg.has_safe_initial_state());
                    if msg.vehicle.object_id == infected_oid {
                        assert_eq!(
                            msg.initial_state.as_ref().map(Vec::len),
                            Some(INFECTED_INITIAL_STATE_BYTES)
                        );
                        saw_infected[slot] = true;
                    } else if msg.vehicle.object_id == wolf_oid {
                        assert_eq!(
                            msg.initial_state.as_ref().map(Vec::len),
                            Some(ANIMAL_INITIAL_STATE_BYTES)
                        );
                        saw_wolf[slot] = true;
                    }
                }
            }
        }
    }
    assert_eq!(saw_infected, [true, true]);
    assert_eq!(saw_wolf, [true, true]);

    // 2. DayZCreature::TransferMsg (`0x140b7179f`) rejects UpdatePositionVehicle(37) (`op=1`),
    //    so creature transform updates stay silent on the UpdatePositionVehicle channel while
    //    bubble tracking updates server-side (locomotion travels on UpdateDayZCreatureAIIncremental(58)).
    rt.update_entity_transform(infected_id, [5011.5, 10.0, 5007.0], None, 5)
        .unwrap();
    let tick2 = rt.tick_replication(1.1, false).unwrap();
    for batch in &tick2 {
        assert!(
            batch.reliable_packets.is_empty(),
            "movement-only tick should not emit extra reliable packets"
        );
        assert!(
            !batch.unreliable_packets.iter().any(|p| {
                matches!(
                    ReplicationMessage::decode_framed(p),
                    Ok(ReplicationMessage::UpdatePositionVehicle(pos_msg))
                        if pos_msg.object_id == infected_oid
                )
            }),
            "DayZCreature must not emit UpdatePositionVehicle(37)"
        );
    }

    // 3. Same-tick movement + lethal damage emits UpdateDayZCreature(56) with
    //    is_destroyed=true, global_health_level=4 (reliable), without UpdatePositionVehicle(37).
    rt.update_entity_transform(infected_id, [5012.0, 10.0, 5007.5], None, 6)
        .unwrap();
    rt.mark_entity_destroyed(infected_id, 6).unwrap();

    let tick3 = rt.tick_replication(1.2, false).unwrap();
    for batch in &tick3 {
        let mut saw_death = false;
        for pkt in &batch.reliable_packets {
            if let Ok(ReplicationMessage::UpdateDayZCreature(upd)) =
                ReplicationMessage::decode_framed(pkt)
                && upd.vehicle.object_id == infected_oid
            {
                assert_eq!(upd.vehicle.is_destroyed, Some(true));
                assert_eq!(upd.vehicle.global_health_level, Some(4));
                saw_death = true;
            }
        }
        assert!(saw_death, "both observers must receive UpdateDayZCreature(56) death");

        assert!(!batch.unreliable_packets.iter().any(|pkt| {
            matches!(
                ReplicationMessage::decode_framed(pkt),
                Ok(ReplicationMessage::UpdatePositionVehicle(pos_msg))
                    if pos_msg.object_id == infected_oid
            )
        }));
    }

    // 4. Late-entering observer receives CreateDayZCreature(55) with destroyed flag preserved.
    rt.register_client(30).unwrap();
    let _p3 = rt
        .spawn_player(
            30,
            PlayerSpawnRequest {
                full_name: "Carol".to_owned(),
                face: "SurvivorF_Eva".to_owned(),
                position: [5015.0, 10.0, 5002.0],
                yaw_radians: 0.0,
                stance: 0,
                snap_to_terrain: false,
            },
            7,
        )
        .unwrap();
    let mut carol_saw_dead_infected = false;
    for step in 0..5 {
        let batches = rt.tick_replication(1.3 + step as f64 * 0.05, step == 0).unwrap();
        let carol_batch = batches.iter().find(|b| b.dpnid == 30).unwrap();
        if carol_batch.reliable_packets.iter().any(|pkt| {
            matches!(
                ReplicationMessage::decode_framed(pkt),
                Ok(ReplicationMessage::CreateDayZCreature(msg))
                    if msg.vehicle.object_id == infected_oid
                        && msg.vehicle.is_destroyed == Some(true)
            )
        }) {
            carol_saw_dead_infected = true;
        }
    }
    assert!(carol_saw_dead_infected);

    // 5. Despawning cleans up and emits DeleteObject(32) without leaking pending purges.
    let del_pkt = rt.despawn_world_object(infected_id).unwrap().unwrap();
    assert!(matches!(
        ReplicationMessage::decode_framed(&del_pkt),
        Ok(ReplicationMessage::DeleteObject(d)) if d.id == infected_oid
    ));
    let tick5 = rt.tick_replication(1.4, true).unwrap();
    for batch in &tick5 {
        assert!(batch.left.contains(&infected_id));
    }
    assert_eq!(rt.pending_purge_count(), 0);
}

#[test]
fn request_respawn_131_framed_roundtrip() {
    let encoded = ReplicationMessage::RequestRespawn
        .encode_framed()
        .expect("RequestRespawn encodes cleanly");
    assert_eq!(encoded, vec![0x83, 0x01], "131 ULEB128 wire tag");
    assert_eq!(MSG_REQUEST_RESPAWN, 131);
    let decoded =
        ReplicationMessage::decode_framed(&encoded).expect("RequestRespawn decodes cleanly");
    assert_eq!(decoded, ReplicationMessage::RequestRespawn);
}
