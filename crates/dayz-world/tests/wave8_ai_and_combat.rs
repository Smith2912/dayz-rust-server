use dayz_world::bubble::SpatialGrid;
use dayz_world::combat_spatial::{
    CombatHitZone, HitColliderKind, MeleeHit, RayHit, closest_ray_entity_hit,
    query_melee_cone_into, raycast_spatial_grid_into,
};
use dayz_world::creature_ai::{
    AiBrainState, AiPlayerTarget, CreatureAiWorld, CreatureKind, CreatureSpawnZone,
};
use dayz_world::entity::{EntityKind, EntityRegistry, NetworkObjectSpec};
use dayz_world::terrain::TerrainHeightfield;

fn flat_terrain(height: f32) -> TerrainHeightfield {
    TerrainHeightfield::from_heights(64, 64, 50.0, vec![height; 64 * 64]).unwrap()
}

#[test]
fn creature_ai_spawning_aggro_attack_flee_death_and_parallel_parity_600_agents() {
    let tf = flat_terrain(18.5);
    let zones = vec![
        CreatureSpawnZone {
            name: "ChernoInfected".to_owned(),
            kind: CreatureKind::Infected,
            class_name: "ZmbM_PatrolNormal_Autumn".to_owned(),
            center: [500.0, 0.0, 500.0],
            radius: 35.0,
            count: 250,
        },
        CreatureSpawnZone {
            name: "WolfPack".to_owned(),
            kind: CreatureKind::Wolf,
            class_name: "Animal_CanisLupus_Grey".to_owned(),
            center: [600.0, 0.0, 500.0],
            radius: 40.0,
            count: 150,
        },
        CreatureSpawnZone {
            name: "DeerHerd".to_owned(),
            kind: CreatureKind::Deer,
            class_name: "Animal_CervusElaphus".to_owned(),
            center: [520.0, 0.0, 540.0],
            radius: 30.0,
            count: 200,
        },
    ];

    let mut seq = CreatureAiWorld::with_seed(600, 0xCAFE_BABE_1234_5678);
    let mut par = CreatureAiWorld::with_seed(600, 0xCAFE_BABE_1234_5678);
    seq.set_corpse_lifetime_secs(0.5);
    par.set_corpse_lifetime_secs(0.5);

    assert_eq!(seq.spawn_from_zones(&zones, Some(&tf)), 600);
    assert_eq!(par.spawn_from_zones(&zones, Some(&tf)), 600);
    assert_eq!(seq.agents(), par.agents());
    assert!(seq.agents().iter().all(|a| (a.position[1] - 18.5).abs() < 1e-4));

    // Cap enforcement rejects spawns beyond max_total_creatures.
    assert_eq!(
        seq.spawn_agent(CreatureKind::Bear, "Animal_UrsusArctos", [500.0, 0.0, 500.0], 10.0, Some(&tf)),
        None
    );

    // Damage & kill first infected and first deer deterministically in both worlds.
    let dead_id = seq.agents()[0].id;
    assert_eq!(seq.apply_damage(dead_id, 500.0), Some((true, 0.0)));
    assert_eq!(par.apply_damage(dead_id, 500.0), Some((true, 0.0)));
    assert_eq!(seq.agent(dead_id).unwrap().brain, AiBrainState::Dead);

    // Step 10 ticks with moving players triggering Chase, Attack, Flee, and corpse despawn.
    for tick in 0..10 {
        let players = vec![
            AiPlayerTarget {
                player_id: 1,
                position: [500.0 + (tick as f32) * 0.5, 18.5, 500.0],
                noise_radius: 15.0,
            },
            AiPlayerTarget {
                player_id: 2,
                position: [520.0, 18.5, 540.0],
                noise_radius: 10.0,
            },
        ];
        let out_seq = seq.step_ai(0.2, &players, Some(&tf), None);
        // Explicitly exercise multi-thread `std::thread::scope` parity at 600 agents.
        let out_par = par.tick_ai_parallel_with_threshold(0.2, &players, Some(&tf), None, 128);
        assert_eq!(out_par, out_seq, "parallel vs sequential mismatch at tick {tick}");
        assert_eq!(par.agents(), seq.agents(), "agent state mismatch at tick {tick}");
    }

    assert!(seq.agent(dead_id).is_none(), "expired corpse must despawn");
    assert!(
        seq.agents()
            .iter()
            .any(|a| a.kind == CreatureKind::Deer && a.brain == AiBrainState::Flee),
        "deer near player should enter Flee state"
    );
    assert!(
        seq.agents()
            .iter()
            .any(|a| a.kind.is_hostile() && matches!(a.brain, AiBrainState::Chase | AiBrainState::Attack)),
        "infected/wolf near player should Chase or Attack"
    );
    assert_eq!(dayz_world::creature_ai::DEFAULT_AI_PARALLEL_THRESHOLD, 4096);
    let out_default = par.tick_ai_parallel(0.2, &[], Some(&tf), None);
    let out_seq_tail = seq.step_ai(0.2, &[], Some(&tf), None);
    assert_eq!(out_default, out_seq_tail);
}

#[test]
fn creature_ai_close_range_hostile_emits_attack_hits_with_cooldown() {
    let mut world = CreatureAiWorld::new(8);
    let cid = world
        .spawn_agent(
            CreatureKind::Infected,
            "ZmbM_HermitSkinny_Beige",
            [100.0, 0.0, 100.0],
            5.0,
            None,
        )
        .unwrap();
    let players = [AiPlayerTarget {
        player_id: 42,
        position: [101.0, 0.0, 100.0],
        noise_radius: 35.0, // loud stimulus triggers instant aggro to isolate windup/cooldown timing
    }];

    // Tick 1: enters Attack with 0.45s windup -> 0 hits; Tick 1b after windup -> deals 8.0 dmg
    let o_windup = world.step_ai(0.1, &players, None, None);
    assert!(o_windup.combat_hits.is_empty());
    let o1 = world.step_ai(0.5, &players, None, None);
    assert_eq!(o1.combat_hits.len(), 1);
    assert_eq!(o1.combat_hits[0].creature_id, cid);
    assert_eq!(o1.combat_hits[0].target_player_id, 42);
    assert_eq!(o1.combat_hits[0].damage, 8.0);

    // Tick 2 immediately after: still on 1.55s attack cooldown -> 0 hits
    let o2 = world.step_ai(0.2, &players, None, None);
    assert!(o2.combat_hits.is_empty());

    // Tick 3 before 1.35s remaining expires -> 0 hits; Tick 4 after cooldown expires -> attacks again
    let o3 = world.step_ai(1.2, &players, None, None);
    assert!(o3.combat_hits.is_empty());
    let o4 = world.step_ai(0.2, &players, None, None);
    assert_eq!(o4.combat_hits.len(), 1);
}

#[test]
fn dda_raycast_and_melee_cone_resolve_hitzones_over_5k_spatial_grid() {
    let mut reg = EntityRegistry::new();
    let mut grid = SpatialGrid::new(20.0).unwrap();

    // Populate 5,000 background static entities across the map.
    for i in 0..5_000 {
        let pos = [
            1000.0 + ((i % 100) as f32) * 25.0,
            0.0,
            1000.0 + ((i / 100) as f32) * 25.0,
        ];
        let id = reg
            .create_object(
                7,
                NetworkObjectSpec {
                    kind: EntityKind::StaticObject,
                    position: pos,
                    ..Default::default()
                },
                1,
            )
            .unwrap()
            .net_id;
        grid.upsert(id, pos).unwrap();
    }

    let shooter = reg
        .create_object(
            7,
            NetworkObjectSpec {
                kind: EntityKind::DayZPlayer,
                position: [100.0, 10.0, 100.0],
                ..Default::default()
            },
            1,
        )
        .unwrap()
        .net_id;
    grid.upsert(shooter, [100.0, 10.0, 100.0]).unwrap();

    // Target 1 straddles a cell boundary at x = 139.95 (grid cell edge 140.0), base_y = 10.0.
    let front_target = reg
        .create_object(
            7,
            NetworkObjectSpec {
                kind: EntityKind::DayZPlayer,
                position: [139.95, 10.0, 100.0],
                ..Default::default()
            },
            1,
        )
        .unwrap()
        .net_id;
    grid.upsert(front_target, [139.95, 10.0, 100.0]).unwrap();

    // Target 2 directly behind Target 1 at x = 185.0.
    let rear_target = reg
        .create_object(
            7,
            NetworkObjectSpec {
                kind: EntityKind::DayZCreature,
                position: [185.0, 10.0, 100.0],
                ..Default::default()
            },
            1,
        )
        .unwrap()
        .net_id;
    grid.upsert(rear_target, [185.0, 10.0, 100.0]).unwrap();

    let mut hits: Vec<RayHit> = Vec::new();

    // Headshot height: base 10.0 + 1.62m (frac 0.90 >= 0.78 -> Head)
    raycast_spatial_grid_into(
        &grid,
        &reg,
        [100.0, 11.62, 100.0],
        [1.0, 0.0, 0.0],
        150.0,
        Some(shooter),
        &mut hits,
    );
    assert_eq!(hits.len(), 2);
    assert_eq!(hits[0].net_id, front_target);
    assert_eq!(hits[0].collider, HitColliderKind::PlayerCapsule);
    assert_eq!(hits[0].hit_zone, CombatHitZone::Head);
    assert_eq!(hits[1].net_id, rear_target);
    assert_eq!(hits[1].collider, HitColliderKind::CreatureCapsule);

    // Torso shot (y = 11.0 -> frac 0.55) + Legs shot (y = 10.2 -> frac 0.11)
    let torso = closest_ray_entity_hit(
        &grid,
        &reg,
        [100.0, 11.0, 100.0],
        [1.0, 0.0, 0.0],
        150.0,
        Some(shooter),
        &mut hits,
    )
    .unwrap();
    assert_eq!(torso.hit_zone, CombatHitZone::Torso);

    let legs = closest_ray_entity_hit(
        &grid,
        &reg,
        [100.0, 10.2, 100.0],
        [1.0, 0.0, 0.0],
        150.0,
        Some(shooter),
        &mut hits,
    )
    .unwrap();
    assert_eq!(legs.hit_zone, CombatHitZone::Legs);

    // Melee cone query at close range: hits front infected, excludes shooter and rear entity behind arc.
    let close_zmb = reg
        .create_object(
            7,
            NetworkObjectSpec {
                kind: EntityKind::DayZCreature,
                position: [101.8, 10.0, 100.2],
                ..Default::default()
            },
            1,
        )
        .unwrap()
        .net_id;
    grid.upsert(close_zmb, [101.8, 10.0, 100.2]).unwrap();

    let behind_zmb = reg
        .create_object(
            7,
            NetworkObjectSpec {
                kind: EntityKind::DayZCreature,
                position: [98.5, 10.0, 100.0],
                ..Default::default()
            },
            1,
        )
        .unwrap()
        .net_id;
    grid.upsert(behind_zmb, [98.5, 10.0, 100.0]).unwrap();

    let mut cand_scratch = Vec::new();
    let mut melee_hits: Vec<MeleeHit> = Vec::new();
    query_melee_cone_into(
        &grid,
        &reg,
        [100.0, 11.1, 100.0],
        [1.0, 0.0, 0.0],
        2.5,
        0.5, // ~60 deg half-angle cone
        Some(shooter),
        &mut cand_scratch,
        &mut melee_hits,
    );
    assert_eq!(melee_hits.len(), 1);
    assert_eq!(melee_hits[0].net_id, close_zmb);
    assert_eq!(melee_hits[0].hit_zone, CombatHitZone::Torso);
}
