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
fn target(z: f32, noise_radius: f32) -> AiPlayerTarget {
    AiPlayerTarget {
        player_id: 9,
        position: [0., 0., z],
        noise_radius,
    }
}

#[test]
fn stance_and_direction_affect_detection_and_lost_targets_do_not_refresh_memory() {
    let mut world = infected();
    world.set_player_visibility([(9, 0.3)]);
    for p in [target(12., 0.), target(-8., 10.)] {
        world.step_ai(0.05, &[p], None, None);
        assert_eq!(world.agents[0].target_player_id, None);
    }
    world.set_player_visibility([]);
    world.step_ai(0.05, &[target(12., 0.)], None, None);
    assert_eq!(world.agents[0].brain, AiBrainState::Chase);
    world.step_ai(0.05, &[target(-70., 0.)], None, None);
    assert_eq!(world.agents[0].brain, AiBrainState::Alert);
    assert!(world.agents[0].velocity[2] > 0.);
    for _ in 0..260 {
        world.step_ai(0.05, &[target(-70., 0.)], None, None);
    }
    assert_eq!(world.agents[0].target_player_id, None);
    assert!(world.agents[0].last_known.is_none());
    let mut rear = infected();
    rear.step_ai(0.05, &[target(-5., 10.)], None, None);
    assert_eq!(rear.agents[0].brain, AiBrainState::Chase);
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
    let mut world = infected();
    world.add_smoke([0., 0., 5.]);
    world.step_ai(0.05, &[target(10., 0.)], None, None);
    assert_eq!(world.agents[0].brain, AiBrainState::Alert);
    let mut quiet = world.clone();
    world.step_ai(0.05, &[target(10., 15.)], None, None);
    assert_eq!(world.agents[0].brain, AiBrainState::Chase);
    quiet.perception.advance(25.);
    quiet.step_ai(0.05, &[target(10., 0.)], None, None);
    assert_eq!(quiet.agents[0].brain, AiBrainState::Chase);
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
    let mut world = infected();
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
        let mut world = infected();
        world.step_ai(0.00001, &[polar(angle, r)], None, None);
        assert_eq!(world.agents[0].pending_attack_target_id.is_some(), expected);
    }
    for (angle, r, expected) in [(64.9, 1.649, true), (65.1, 1., false), (0., 1.651, false)] {
        let mut world = infected();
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
