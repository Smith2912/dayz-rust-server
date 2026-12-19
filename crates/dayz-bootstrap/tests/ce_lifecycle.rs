use dayz_bootstrap::ce_events::{DynamicEventKind, EventScheduler, initialize_condition};
use dayz_config::{
    events_xml::EventsConfig,
    mission_economy::{EffectArea, EventSite, GroupChild, MissionEconomy, UndergroundTrigger},
    spawnable_types::SpawnableTypesConfig,
    types_xml::TypesDatabase,
};
use dayz_world::{
    CeLootSpawner, EntityKind, LootTypeSpec, NetworkObjectSpec, WorldReplicationRuntime,
    parse_mapgrouppos_xml, parse_mapgroupproto_xml, wire_codec::CreateLocation,
};

fn scheduler(names: &[(&str, &str)]) -> EventScheduler {
    let mut text = "<events>".to_string();
    for (name, class) in names {
        let nominal = if name.contains("Contaminated") { 0 } else { 1 };
        text.push_str(&format!(r#"<event name="{name}">
        <nominal>{nominal}</nominal><min>1</min><max>2</max><lifetime>60</lifetime><restock>10</restock>
        <saferadius>40</saferadius><distanceradius>50</distanceradius><cleanupradius>10</cleanupradius>
        <flags deletable="1" init_random="0" remove_damaged="0"/><position>fixed</position><limit>parent</limit><active>1</active>
        <children><child type="{class}" min="1" max="1" lootmin="2" lootmax="2"/></children></event>"#));
    }
    text.push_str("</events>");
    let events = EventsConfig::parse_and_validate(&text).unwrap();
    let types = TypesDatabase::parse_and_validate(r#"<types><type name="Apple">
    <nominal>8</nominal><min>1</min><lifetime>180</lifetime><restock>0</restock><cost>1</cost>
    <quantmin>40</quantmin><quantmax>40</quantmax>
    <flags count_in_cargo="0" count_in_hoarder="0" count_in_map="1" count_in_player="0" crafted="0" deloot="1"/>
    </type></types>"#).unwrap();
    EventScheduler::new(&events, &types)
}

fn site(x: f32) -> EventSite {
    EventSite {
        x,
        z: 100.,
        y: Some(5.),
        ..Default::default()
    }
}

#[test]
fn grouped_events_use_configured_offsets_and_release_only_unclaimed_loot() {
    let mut events = scheduler(&[
        ("StaticHeliCrash", "Wreck"),
        ("StaticTrain", "Train"),
        ("StaticMilitaryConvoy", "Convoy"),
        ("StaticPoliceCar", "Police"),
    ]);
    let mut mission = MissionEconomy::default();
    mission.sites.insert(
        "StaticHeliCrash".into(),
        vec![site(100.), site(115.), site(200.)],
    );
    for (name, x) in [("StaticTrain", 300.), ("StaticMilitaryConvoy", 400.)] {
        mission.sites.insert(
            name.into(),
            vec![EventSite {
                angle_deg: 90.,
                group: Some(name.into()),
                ..site(x)
            }],
        );
        mission.groups.insert(
            name.into(),
            vec![
                GroupChild {
                    class: "Lead".into(),
                    offset: [0., 0., 0.],
                    angle_deg: 0.,
                    loot_min: 0,
                    loot_max: 0,
                    deloot: false,
                },
                GroupChild {
                    class: "Rear".into(),
                    offset: [10., 1., 0.],
                    angle_deg: 0.,
                    loot_min: 1,
                    loot_max: 1,
                    deloot: true,
                },
            ],
        );
    }
    mission
        .sites
        .insert("StaticPoliceCar".into(), vec![site(500.)]);
    let mut world = WorldReplicationRuntime::default();
    let start = events.tick(&mission, &mut world, None, 1000., &[[100., 5., 100.]], 0);
    assert_eq!(events.len(), 4);
    assert_eq!(start.loot.len(), 6);
    assert_eq!(
        events
            .iter()
            .find(|e| e.kind == DynamicEventKind::HeliCrash)
            .unwrap()
            .position[0],
        200.
    );
    assert!(events.iter().any(|e| e.kind == DynamicEventKind::Train));
    assert!(
        world
            .registry()
            .iter_active()
            .any(|o| o.shape == "Rear" && o.position == [300., 6., 90.])
    );
    for id in &start.loot {
        assert_eq!(world.item_quantity(*id).unwrap().quantity, 50.);
    }
    let held = start.loot[0];
    let parent = world
        .spawn_world_object(
            NetworkObjectSpec {
                shape: "Player".into(),
                kind: EntityKind::DayZPlayer,
                ..Default::default()
            },
            0,
        )
        .unwrap();
    let parent_net_id = world.registry().get(parent).unwrap().object_id;
    world
        .move_inventory_item(held, CreateLocation::Hands { parent_net_id }, 1)
        .unwrap();
    let dropped = start.loot[1];
    world
        .move_inventory_item(dropped, CreateLocation::Hands { parent_net_id }, 2)
        .unwrap();
    world
        .move_inventory_item(
            dropped,
            CreateLocation::Ground {
                position: [900., 5., 900.],
                quat: [0., 0., 0., 1.],
            },
            3,
        )
        .unwrap();
    let cleanup = events.tick(
        &mission,
        &mut world,
        None,
        1000.,
        &[[500., 5., 100.]],
        60_000,
    );
    assert_eq!(events.len(), 1);
    assert!(!cleanup.removed.contains(&held));
    events.tick(&mission, &mut world, None, 1000., &[], 65_000);
    assert!(events.is_empty());
    assert!(world.registry().get(dropped).unwrap().is_active());
    assert_eq!(world.registry().total_count(), 3);
    events.tick(&mission, &mut world, None, 1000., &[], 70_000);
    assert_eq!(events.len(), 3);
    events.tick(&mission, &mut world, None, 1000., &[], 75_000);
    assert_eq!(events.len(), 4);
}

#[test]
fn static_effects_survive_strike_rotation_and_underground_is_sheltered() {
    let mut events = scheduler(&[("StaticContaminatedArea", "ContaminatedArea_Dynamic")]);
    let mut mission = MissionEconomy::default();
    mission.areas.push(EffectArea {
        name: "Industrial".into(),
        class: "ContaminatedArea_Static".into(),
        position: [20., 5., 100.],
        above: 4.,
        below: 2.,
        radius: 10.,
    });
    mission.underground.push(UndergroundTrigger {
        position: [20., 5., 100.],
        orientation: [0.; 3],
        size: [5.; 3],
    });
    mission
        .sites
        .insert("StaticContaminatedArea".into(), vec![site(400.)]);
    mission.safe_positions = vec![[400., 100.], [600., 100.], [700., 100.]];
    let mut world = WorldReplicationRuntime::default();
    let strike = [400., 5., 100.];
    let start = events.tick(&mission, &mut world, None, 1000., &[], 0);
    assert_eq!(start.warnings, [strike]);
    assert!(!events.in_gas(&mission, strike));
    assert!(!events.in_gas(&mission, [20., 5., 100.]));
    assert!(events.in_gas(&mission, [25., 8., 100.]));
    assert!(!events.in_gas(&mission, [25., 10., 100.]));
    assert!(!events.in_gas(&mission, [25., 2., 100.]));
    for t in (5000..=8 * 3600 * 1000).step_by(5000) {
        events.tick(&mission, &mut world, None, 1000., &[], t);
        assert_eq!(
            events.in_gas(&mission, strike),
            (30_000..90_000).contains(&(t % 100_000))
        );
        assert!(events.in_gas(&mission, [25., 8., 100.]));
        assert!(world.registry().total_count() <= 2);
        if t == 30_000 {
            assert_eq!(
                events.safe_login(&mission, strike, None),
                Some([600., 5., 100.])
            );
        }
    }
}

#[test]
fn eight_hour_restock_soak_checks_quantity_condition_weather_and_nested_cleanup() {
    let proto = parse_mapgroupproto_xml(
        r#"<prototype>
<group name="House" lootmax="2">
<container name="lootGround" lootmax="1">
<category name="food"/>
<point pos="0 0 0" range="1" height="2"/>
</container>
<container name="floor" lootmax="1">
<category name="food"/>
<point pos="5 0 0" range="1" height="2"/>
</container>
</group>
</prototype>"#,
    );
    let positions = parse_mapgrouppos_xml(
        r#"<map>
<group name="House" pos="100 5 100" rpy="0 0 0" a="0"/>
</map>"#,
    );
    let ty = LootTypeSpec {
        name: "Apple".into(),
        nominal: 2,
        min: 2,
        lifetime: 60,
        restock: 0,
        quantmin: 20,
        quantmax: 50,
        cost: 1,
        flags: Default::default(),
        category: Some("food".into()),
        usages: vec![],
        values: vec![],
    };
    let mut ce = CeLootSpawner::build(&proto, &positions, &[ty], None, 2, 123);
    let mut world = WorldReplicationRuntime::default();
    let mission = MissionEconomy::default();
    let items=SpawnableTypesConfig::parse_str(r#"<spawnabletypes><type name="Apple"><damage min="0.6" max="0.6"/></type></spawnabletypes>"#).unwrap();
    assert_eq!(ce.spawn_initial(&mut world, 0), 2);
    let root = ce.active_ids().next().unwrap();
    let mut id = root;
    for _ in 0..2 {
        id = world
            .spawn_world_object(
                NetworkObjectSpec {
                    kind: EntityKind::Item,
                    parent_net_id: Some(id),
                    shape: "Test".into(),
                    ..Default::default()
                },
                1,
            )
            .unwrap();
    }
    for id in ce.active_ids() {
        initialize_condition(&mut world, id, &mission, &items, 0).unwrap();
    }
    let mut changes = Vec::new();
    world.weather_ground_items_with_updates(1., 60., |id, wet| changes.push((id, wet)));
    assert_eq!(changes.len(), 1);
    let exposed = changes[0].0;
    assert_eq!(world.registry().get(exposed).unwrap().position[0], 100.);
    assert_eq!(changes[0].1, 1.);
    world.weather_ground_items_with_updates(1., 60., |_, _| panic!("unchanged wetness"));
    for id in ce.active_ids() {
        let o = world.registry().get(id).unwrap();
        assert_eq!(o.global_health_level, 2);
        assert_eq!(
            world.item_wetness(id),
            if o.position[0] == 100. { 1. } else { 0. }
        );
    }
    changes.clear();
    world.weather_ground_items_with_updates(0., 300., |id, wet| changes.push((id, wet)));
    assert_eq!(changes, [(exposed, 0.)]);
    assert!(ce.active_ids().all(|id| world.item_wetness(id) == 0.));
    assert_eq!(
        ce.restock_with_avoidance(&mut world, &[[100., 5., 100.]], 0., 10., 60_000),
        (0, 0)
    );
    for minute in 2..=480 {
        let (expired, added) = ce.restock_tick(&mut world, minute * 60_000);
        assert!(expired > 0 && added > 0);
        assert!(world.registry().get(id).is_none());
        assert_eq!(world.registry().total_count(), ce.active_item_count());
        assert_eq!(world.pending_purge_count(), 0);
        for nid in ce.active_ids() {
            let q = world.item_quantity(nid).unwrap().quantity;
            assert!((25.0..=62.5).contains(&q));
            let health =
                initialize_condition(&mut world, nid, &mission, &items, minute * 60_000).unwrap();
            assert!((health - 0.4).abs() < 0.001);
        }
    }
}

#[test]
#[ignore = "large synthetic CE load test, run explicitly"]
fn eight_hours_at_map_scale() {
    use dayz_world::MapGroupInstance;
    const CAP: usize = 19_382;
    let proto = parse_mapgroupproto_xml(
        r#"<prototype>
<group name="House" lootmax="1">
<container name="lootGround" lootmax="1">
<category name="food"/>
<point pos="0 0 0" range="1" height="2"/>
</container>
</group>
</prototype>"#,
    );
    let positions: Vec<_> = (0..22_500)
        .map(|n| MapGroupInstance {
            name: "House".into(),
            pos: [
                (n % 150) as f32 * 100. + 50.,
                5.,
                (n / 150) as f32 * 100. + 50.,
            ],
            rpy_deg: [0.; 3],
            angle_deg: 0.,
        })
        .collect();
    let types: Vec<_> = (0..200)
        .map(|i| LootTypeSpec {
            name: format!("Sample{i}"),
            nominal: 100,
            min: 90,
            lifetime: 3600 + i * 60,
            restock: 60,
            quantmin: -1,
            quantmax: -1,
            cost: 1,
            flags: Default::default(),
            category: Some("food".into()),
            usages: vec![],
            values: vec![],
        })
        .collect();
    let mut ce = CeLootSpawner::build(&proto, &positions, &types, None, CAP, 234);
    let mut world = WorldReplicationRuntime::default();
    assert_eq!(ce.spawn_initial(&mut world, 0), CAP);
    let (mut expired, mut restocked) = (0, 0);
    for minute in 1..=480 {
        let players = [[50. + 100. * (minute % 150) as f32, 5., 50.]];
        let (removed, added) =
            ce.restock_with_avoidance(&mut world, &players, 100., 100., minute * 60_000);
        expired += removed;
        restocked += added;
        assert_eq!(ce.active_item_count(), CAP + restocked - expired);
        assert_eq!(world.registry().total_count(), ce.active_item_count());
        assert!(ce.active_item_count() <= CAP);
        assert_eq!(world.pending_purge_count(), 0);
    }
    assert!(expired > CAP && restocked > CAP);
    println!(
        "elapsed_hours=8 initial={CAP} expired={expired} restocked={restocked} final={}",
        ce.active_item_count()
    );
}

#[test]
fn item_planks_event_spawns_pile_of_wooden_planks_as_item_at_configured_site() {
    let events_xml = r#"<events><event name="ItemPlanks">
        <nominal>1</nominal><min>1</min><max>1</max><lifetime>7200</lifetime><restock>0</restock>
        <saferadius>250</saferadius><distanceradius>20</distanceradius><cleanupradius>100</cleanupradius>
        <flags deletable="0" init_random="0" remove_damaged="0"/><position>fixed</position><limit>mixed</limit><active>1</active>
        <children><child lootmax="0" lootmin="0" max="1" min="1" type="PileOfWoodenPlanks"/></children>
    </event></events>"#;
    let events_cfg = EventsConfig::parse_and_validate(events_xml).unwrap();
    let types = TypesDatabase::parse_and_validate("<types/>").unwrap();
    let mut events = EventScheduler::new(&events_cfg, &types);
    let mut mission = MissionEconomy::default();
    mission.sites.insert(
        "ItemPlanks".into(),
        vec![EventSite {
            x: 12957.666,
            z: 8183.511,
            y: None,
            angle_deg: 90.,
            group: None,
        }],
    );
    let mut world = WorldReplicationRuntime::default();
    let _ = events.tick_in_bounds(
        &mission,
        &mut world,
        None,
        dayz_world::WorldBounds {
            min_x: 0.,
            min_z: 0.,
            max_x: 15360.,
            max_z: 15360.,
            cell_size: 0.,
            columns: 0,
            rows: 0,
        },
        &[],
        0,
    );
    assert_eq!(events.len(), 1);
    let ev = events.iter().next().unwrap();
    assert_eq!(ev.kind, DynamicEventKind::Planks);
    assert_eq!(ev.entity_net_ids.len(), 1);
    let obj = world.registry().get(ev.entity_net_ids[0]).unwrap();
    assert_eq!(obj.shape, "PileOfWoodenPlanks");
    assert_eq!(obj.kind, EntityKind::Item);
    assert!((obj.position[0] - 12957.666).abs() < 1e-3);
    assert!((obj.position[2] - 8183.511).abs() < 1e-3);
}
