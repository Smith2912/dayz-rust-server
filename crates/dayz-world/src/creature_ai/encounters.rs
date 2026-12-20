use super::*;
use crate::traversal::Feature;
use crate::wire_codec::{
    decode_animal_update_state_with_transform, encode_animal_update_state_with_transform,
};
use crate::wrp_doors::StaticBuildingCollider;

fn infected() -> CreatureAiWorld {
    let mut world = CreatureAiWorld::new(8);
    world
        .spawn_agent(CreatureKind::Infected, "infected", [0.; 3], 5., None)
        .unwrap();
    world.agents[0].yaw_radians = 0.;
    world
}
fn alerted_infected() -> CreatureAiWorld {
    let mut world = infected();
    world.agents[0].alert_level = 100.;
    world
}
fn target(z: f32, noise_radius: f32) -> AiPlayerTarget {
    AiPlayerTarget {
        player_id: 9,
        position: [0., 0., z],
        noise_radius,
    }
}

#[test]
fn stance_and_direction_affect_detection_and_lost_targets_do_not_refresh_memory() {
    // Prone stealth (0.20 vis) at 12m in front is outside 40 * 0.20 = 8m vision range; quiet rear at -8m is undetected.
    let mut stealth = infected();
    stealth.set_player_visibility([(9, 0.20)]);
    for _ in 0..20 {
        stealth.step_ai(0.05, &[target(12., 0.)], None, None);
        assert_eq!(stealth.agents[0].alert_level, 0.0);
        assert!(matches!(stealth.agents[0].brain, AiBrainState::Idle | AiBrainState::Wander));
    }
    stealth.set_player_visibility([(9, 0.45)]);
    stealth.step_ai(0.05, &[target(-8., 0.)], None, None);
    assert_eq!(stealth.agents[0].alert_level, 0.0);

    // Standing erect in front at 12m builds vanilla alertness: Calm (<20) -> Alert (20..80) -> Chase (>=80).
    let mut world = infected();
    world.set_player_visibility([(9, 1.0)]);
    world.step_ai(0.05, &[target(12., 0.)], None, None);
    assert!(world.agents[0].alert_level > 0.0 && world.agents[0].alert_level < 20.0);
    assert!(matches!(world.agents[0].brain, AiBrainState::Idle | AiBrainState::Wander));
    let mut saw_alert = false;
    for _ in 0..120 {
        world.step_ai(0.05, &[target(12., 0.)], None, None);
        if world.agents[0].brain == AiBrainState::Alert {
            saw_alert = true;
        }
        if world.agents[0].brain == AiBrainState::Chase {
            break;
        }
    }
    assert!(saw_alert, "vanilla infected must pass through Alert before Chase");
    assert_eq!(world.agents[0].brain, AiBrainState::Chase);
    world.step_ai(0.05, &[target(-70., 0.)], None, None);
    assert_eq!(world.agents[0].brain, AiBrainState::Alert);
    assert!(world.agents[0].velocity[2] > 0.);
    for _ in 0..260 {
        world.step_ai(0.05, &[target(-70., 0.)], None, None);
    }
    assert_eq!(world.agents[0].target_player_id, None);
    assert!(world.agents[0].last_known.is_none());

    // Walking behind a zombie builds Alert first rather than instant aggro.
    let mut rear = infected();
    for _ in 0..25 {
        rear.step_ai(0.05, &[target(-5., 10.)], None, None);
    }
    assert_eq!(rear.agents[0].brain, AiBrainState::Alert);
    for _ in 0..60 {
        rear.step_ai(0.05, &[target(-5., 10.)], None, None);
    }
    assert!(rear.agents[0].alert_level >= 80.0);
    assert!(matches!(rear.agents[0].brain, AiBrainState::Chase | AiBrainState::Attack));
}

#[test]
fn lure_is_a_location_and_smoke_expires_without_silencing_sound() {
    let mut world = infected();
    assert_eq!(world.alert_noise([5., 0., 0.], 6., None), 1);
    for _ in 0..45 {
        let step = world.step_ai(0.05, &[], None, None);
        assert!(step.combat_hits.is_empty());
        assert_eq!(world.agents[0].target_player_id, None);
    }
    assert!(world.agents[0].position[0] > 4.);

    // Smoke grenade pop puts infected into Alert (40.0); smoke blocks pure visual detection across 20 ticks.
    let mut world = infected();
    world.add_smoke([0., 0., 5.]);
    let post_pop_alert = world.agents[0].alert_level;
    assert_eq!(post_pop_alert, 40.0);
    for _ in 0..20 {
        world.step_ai(0.05, &[target(10., 0.)], None, None);
    }
    assert_eq!(world.agents[0].alert_level, post_pop_alert);
    assert_eq!(world.agents[0].target_player_id, None);
    // Sound penetrates smoke and builds alertness -> Chase; loud gunshot (noise >= 30) triggers instant aggro.
    let mut quiet = world.clone();
    world.step_ai(0.05, &[target(10., 35.)], None, None);
    assert_eq!(world.agents[0].brain, AiBrainState::Chase);
    quiet.perception.advance(25.);
    for _ in 0..100 {
        quiet.step_ai(0.05, &[target(10., 0.)], None, None);
        if matches!(quiet.agents[0].brain, AiBrainState::Chase | AiBrainState::Attack) {
            break;
        }
    }
    assert!(quiet.agents[0].alert_level >= 80.0);
    assert!(matches!(quiet.agents[0].brain, AiBrainState::Chase | AiBrainState::Attack));
}

#[test]
fn vanilla_infected_detection_covers_los_gunshot_and_damage() {
    // Wall blocks vision at 10m.
    let mut walled = infected();
    let wall = StaticBuildingCollider {
        building_oid: 99,
        min: [-5., 0., 4.5],
        max: [5., 3.0, 5.5],
    };
    walled.set_static_colliders(StaticBuildingColliderIndex::from_colliders(vec![wall]));
    for _ in 0..30 {
        walled.step_ai(0.05, &[target(10., 0.)], None, None);
    }
    assert_eq!(walled.agents[0].alert_level, 0.0);

    // Damage triggers instant full alertness (100.0).
    let id = walled.agents[0].id;
    walled.apply_damage_with_attacker(id, 10.0, Some(9));
    assert_eq!(walled.agents[0].alert_level, 100.0);
    assert_eq!(walled.agents[0].brain, AiBrainState::Chase);

    // Gunshot noise (>= 30.0) triggers instant aggro.
    let mut shot = infected();
    shot.step_ai(0.05, &[target(25., 50.)], None, None);
    assert_eq!(shot.agents[0].alert_level, 100.0);
    assert_eq!(shot.agents[0].brain, AiBrainState::Chase);
}

fn check_motion(a: &CreatureAgent, id: i32) {
    use crate::wire_codec::{
        InfectedUpdateState, decode_infected_update_state_with_transform,
        encode_infected_update_state_with_transform,
    };
    let command = a.infected_motion().unwrap();
    let bytes = encode_infected_update_state_with_transform(
        &InfectedUpdateState {
            commands: vec![command],
            ..Default::default()
        },
        Some(a.position),
        Some(a.yaw_radians),
    );
    let (state, pos, _) = decode_infected_update_state_with_transform(&bytes).unwrap();
    assert_eq!(state.commands[0].command_id, id);
    assert_eq!(pos, Some(a.position));
}

fn fence(height: f32) -> CreatureAiWorld {
    fence_at(height, 0.9, 1.1)
}

fn fence_at(height: f32, near: f32, far: f32) -> CreatureAiWorld {
    let mut world = alerted_infected();
    let wall = StaticBuildingCollider {
        building_oid: 77,
        min: [-4., 0., near],
        max: [4., height, far],
    };
    let mut index = StaticBuildingColliderIndex::from_colliders(vec![wall.clone()]);
    index.features.insert(Feature::Barrier, wall);
    world.set_static_colliders(index);
    world
}

#[test]
fn vault_has_an_arc_and_never_bypasses_a_tall_wall_or_door() {
    let mut world = fence(1.1);
    let mut closed = world.clone();
    closed.set_closed_doors(vec![[0., 0., 1.]]);
    for mut blocked in [closed, fence(2.5)] {
        for _ in 0..12 {
            let step = blocked.step_ai(0.05, &[target(4., 10.)], None, None);
            assert!(step.combat_hits.is_empty());
            assert!(!blocked.agents[0].is_vaulting());
            assert!(blocked.agents[0].position[2] < 1.);
        }
    }
    for _ in 0..6 {
        let step = world.step_ai(0.05, &[target(4., 10.)], None, None);
        assert!(step.combat_hits.is_empty());
    }
    assert!(world.agents[0].is_vaulting());
    check_motion(&world.agents[0], crate::wire_codec::INFECTED_CMD_VAULT);
    assert!(world.agents[0].position[1] > 1.1);
    world.step_ai(0.35, &[], None, None);
    assert!(!world.agents[0].is_vaulting());
    assert_eq!(world.agents[0].position, [0., 0., 2.]);
}

#[test]
fn vault_clears_both_edges_of_off_center_fences() {
    for (near, far) in [(1.55, 1.65), (0.35, 0.45)] {
        let mut world = fence_at(1.1, near, far);
        // Traverse exactly two metres in 0.65 s. Check both faces and the middle.
        let mut prev = 0.;
        for z in [near, (near + far) * 0.5, far] {
            world.step_ai((z - prev) * 0.325, &[target(4., 10.)], None, None);
            let a = &world.agents[0];
            assert!(a.is_vaulting());
            assert!((a.position[2] - z).abs() < 0.001);
            assert!(a.position[1] > 1.1, "fence penetration at {:?}", a.position);
            prev = z;
        }
        world.step_ai((2. - prev) * 0.325 + 0.001, &[], None, None);
        assert_eq!(world.agents[0].position, [0., 0., 2.]);
    }
}

#[test]
fn interrupted_vault_stays_on_the_current_side_of_the_fence() {
    for (near, far, expected_z) in [(1.55, 1.65, 0.), (0.35, 0.45, 2.)] {
        let mut world = fence_at(1.1, near, far);
        world.step_ai(0.34, &[target(4., 10.)], None, None);
        assert!(world.agents[0].is_vaulting());
        world.apply_damage(world.agents[0].id, 1.);
        assert_eq!(world.agents[0].position, [0., 0., expected_z]);
    }
}

#[test]
fn vault_checks_obstacles_below_the_apex_on_both_legs() {
    for z in [0.3, 1.7] {
        let mut world = fence(1.1);
        let obstacle = StaticBuildingCollider {
            building_oid: 78,
            min: [-1., 0., z - 0.05],
            max: [1., 0.95, z + 0.05],
        };
        let mut index = StaticBuildingColliderIndex::from_colliders(vec![obstacle]);
        index.features = world.static_colliders.take().unwrap().features;
        world.set_static_colliders(index);
        world.step_ai(0.05, &[target(4., 10.)], None, None);
        assert!(!world.agents[0].is_vaulting());
    }
}

#[test]
fn leg_damage_accumulates_and_crawlers_cannot_vault() {
    let mut world = fence(1.1);
    let id = world.agents[0].id;
    world.apply_damage(id, 35.);
    world.apply_localized_damage(id, 15., Some(9), true);
    assert!(!world.agents[0].crawling);
    world.apply_localized_damage(id, 15., Some(9), true);
    assert!(world.agents[0].crawling);
    check_motion(&world.agents[0], crate::wire_codec::INFECTED_CMD_CRAWL);
    for _ in 0..40 {
        world.step_ai(0.05, &[target(4., 10.)], None, None);
        let a = &world.agents[0];
        assert!(!a.is_vaulting());
        assert!(a.position[2] < 1.);
        assert!(a.velocity[0].hypot(a.velocity[2]) <= 0.801);
    }
    assert!(world.agents[0].position[2] > 0.);
}

#[test]
fn infected_melee_edges_are_checked_at_both_frames() {
    let polar = |deg: f32, r: f32| {
        let (s, c) = deg.to_radians().sin_cos();
        AiPlayerTarget {
            position: [r * s, 0., r * c],
            ..target(0., 5.)
        }
    };
    for (angle, r, expected) in [(54.9, 1.449, true), (55.1, 1., false), (0., 1.451, false)] {
        let mut world = alerted_infected();
        world.step_ai(0.00001, &[polar(angle, r)], None, None);
        assert_eq!(world.agents[0].pending_attack_target_id.is_some(), expected);
    }
    for (angle, r, expected) in [(64.9, 1.649, true), (65.1, 1., false), (0., 1.651, false)] {
        let mut world = alerted_infected();
        world.step_ai(0.05, &[target(1., 5.)], None, None);
        let step = world.step_ai(0.45, &[polar(angle, r)], None, None);
        assert_eq!(!step.combat_hits.is_empty(), expected);
    }
}

#[test]
fn wildlife_motion_injury_and_stop_roundtrip_for_all_six_species() {
    use CreatureKind::*;
    for kind in [Wolf, Bear, Deer, Boar, Hare, Hen] {
        let mut world = CreatureAiWorld::new(1);
        let id = world
            .spawn_agent(kind, "animal", [0.; 3], 8., None)
            .unwrap();
        world.apply_damage(id, kind.base_health() * 0.45);
        world.step_ai(0.1, &[target(7., 0.)], None, None);
        for alive in [true, false] {
            if !alive {
                world.apply_damage(id, kind.base_health());
            }
            let a = world.agent(id).unwrap();
            let state = a.animal_update_state(Some(2));
            let bytes = encode_animal_update_state_with_transform(
                kind.agr_kind(),
                &state,
                Some(a.position),
                Some(a.yaw_radians),
            )
            .unwrap();
            let (decoded, pos, yaw) =
                decode_animal_update_state_with_transform(kind.agr_kind(), &bytes).unwrap();
            assert_eq!(decoded, state);
            assert_eq!(pos, Some(a.position));
            assert!(yaw.is_some());
            assert_eq!(decoded.speed > 0., alive);
            assert_eq!(decoded.alert_level.unwrap() > 0, alive);
            assert_eq!(decoded.injury_level, Some(if alive { 1 } else { 2 }));
        }
    }
}

#[test]
fn vault_type_matches_retail_height_bands_and_bleed_ticks_to_death() {
    for (h, expected_type) in [(0.5, 0), (1.1, 1), (1.5, 2)] {
        let mut world = fence_at(h, 0.95, 1.05);
        world.step_ai(0.05, &[target(4., 35.)], None, None);
        let motion = world.agents[0]
            .infected_motion()
            .expect("vaulting infected must emit INFECTED_CMD_VAULT");
        assert_eq!(motion.command_id, crate::wire_codec::INFECTED_CMD_VAULT);
        assert_eq!(motion.int_param, expected_type, "height={h}");
    }

    let mut world = infected();
    let id = world.agents[0].id;
    let start_hp = world.agents[0].health;
    assert!(world.apply_bleed(id, 6.0, 25.0));
    for _ in 0..40 {
        world.step_ai(0.05, &[], None, None);
    }
    assert!(world.agents[0].health < start_hp);
    let mut saw_died = false;
    for _ in 0..100 {
        let out = world.step_ai(0.05, &[], None, None);
        if out.events.iter().any(|e| matches!(e, CreatureAiEvent::Died { creature_id, .. } if *creature_id == id)) {
            saw_died = true;
        }
    }
    assert!(saw_died, "bleed DPS must emit Died event when HP hits 0");
    assert!(
        world.agents.is_empty() || (!world.agents[0].alive && world.agents[0].brain == AiBrainState::Dead),
        "bled-out infected must be dead or corpse-despawned"
    );
}
