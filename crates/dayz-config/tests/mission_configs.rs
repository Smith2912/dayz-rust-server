use dayz_config::economy_core::EconomyCoreConfig;
use dayz_config::events_xml::EventsConfig;
use dayz_config::messages_xml::MessagesConfig;
use dayz_config::server_cfg::{CfgValue, ServerCfgError, ServerDzConfig};
use dayz_config::spawn_points::{
    PlayerSpawnPointsConfig, SpawnBounds, SpawnConfigError, SpawnSelectError,
    SpawnSelectOptions, SpawnTerrainProbe,
};
use dayz_config::territories_xml::TerritoriesConfig;
use dayz_config::types_xml::{TypesDatabase, TypesValidationOrParseError, TypesXml, TypesXmlError};
use dayz_config::weather_xml::{WeatherConfig, WeatherXmlError};
use dayz_config::xml::{XmlError, parse_xml};

const SAMPLE_SPAWN_XML: &str = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes" ?>
<!-- Vanilla fresh/hop/travel subset -->
<playerspawnpoints>
    <fresh>
        <spawn_params>
            <min_dist_infected>30</min_dist_infected>
            <max_dist_infected>70</max_dist_infected>
            <min_dist_player>65</min_dist_player>
            <max_dist_player>150</max_dist_player>
            <min_dist_static>0</min_dist_static>
            <max_dist_static>2</max_dist_static>
        </spawn_params>
        <generator_params>
            <grid_density>4</grid_density>
            <grid_width>200</grid_width>
            <grid_height>200</grid_height>
            <min_dist_static>0</min_dist_static>
            <max_dist_static>2</max_dist_static>
            <min_steepness>-45</min_steepness>
            <max_steepness>45</max_steepness>
        </generator_params>
        <group_params>
            <enablegroups>true</enablegroups>
            <groups_as_regular>true</groups_as_regular>
            <lifetime>120</lifetime>
            <counter>2</counter>
        </group_params>
        <generator_posbubbles>
            <group name="WestCherno">
                <pos x="6063.0" z="1931.0" />
                <pos x="5933.5" z="2171.25" />
            </group>
            <group name="EastElektro">
                <pos x="10576.0" z="2050.0" />
                <pos x="10772.0" z="2277.0" />
            </group>
            <group name="CliffEdge">
                <pos x="15500.0" z="5000.0" />
            </group>
        </generator_posbubbles>
    </fresh>
    <hop>
        <spawn_params>
            <min_dist_infected>30.0</min_dist_infected>
            <max_dist_infected>70.0</max_dist_infected>
            <min_dist_player>25.0</min_dist_player>
            <max_dist_player>70.0</max_dist_player>
            <min_dist_static>0.5</min_dist_static>
            <max_dist_static>2.0</max_dist_static>
        </spawn_params>
        <generator_params>
            <grid_density>4</grid_density>
            <grid_width>150</grid_width>
            <grid_height>150</grid_height>
            <min_dist_static>0</min_dist_static>
            <max_dist_static>2</max_dist_static>
            <min_steepness>-45</min_steepness>
            <max_steepness>45</max_steepness>
        </generator_params>
        <group_params>
            <enablegroups>false</enablegroups>
            <groups_as_regular>true</groups_as_regular>
            <lifetime>360</lifetime>
            <counter>-1</counter>
        </group_params>
        <generator_posbubbles>
            <group name="Balota">
                <pos x="4320.89" z="2399.31" />
            </group>
        </generator_posbubbles>
    </hop>
</playerspawnpoints>
"#;

const SAMPLE_SERVER_CFG: &str = r#"
hostname = "Chernarus Alpha // Rust Café";  // comment after string
password = "";
passwordAdmin = "secret\"admin";
description = "Test ""quoted"" description";
enableWhitelist = 0;
maxPlayers = 60;
verifySignatures = 2;
forceSameBuild = 1;
disableVoN = 0;
vonCodecQuality = 20;
shardId = "123abc";
thirdPersonView = 1;
disableCrosshair = 0;
disablePersonalLight = 1;
lightingConfig = 0;
serverTime = "SystemTime";
serverTimeAcceleration = 12;
serverNightTimeAcceleration = 1.5;
serverTimePersistent = 0;
guaranteedUpdates = 1;
loginQueueConcurrentPlayers = 5;
loginQueueMaxPlayers = 500;
instanceId = 1;
storageAutoFix = 1;
motd[] = {"Welcome", "Have fun"};

/* Multi-line block
   comment */
class Missions
{
    class DayZ
    {
        template = "dayzOffline.chernarusplus";
    };
};
"#;

const SAMPLE_TYPES_XML: &str = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<types>
    <type name="ACOGOptic">
        <nominal>10</nominal>
        <lifetime>14400</lifetime>
        <restock>1800</restock>
        <min>6</min>
        <quantmin>-1</quantmin>
        <quantmax>-1</quantmax>
        <cost>100</cost>
        <flags count_in_cargo="0" count_in_hoarder="0" count_in_map="1" count_in_player="0" crafted="0" deloot="0"/>
        <category name="weapons"/>
        <usage name="Military"/>
    </type>
    <type name="AK101">
        <nominal>4</nominal>
        <lifetime>28800</lifetime>
        <restock>3600</restock>
        <min>2</min>
        <quantmin>30</quantmin>
        <quantmax>80</quantmax>
        <cost>100</cost>
        <flags count_in_cargo="0" count_in_hoarder="0" count_in_map="1" count_in_player="0" crafted="0" deloot="1"/>
        <category name="weapons"/>
        <tag name="shelves"/>
        <usage name="Military"/>
        <value name="Tier3"/>
        <value name="Tier4"/>
    </type>
    <type name="BandageDressing">
        <nominal>45</nominal>
        <lifetime>7200</lifetime>
        <restock>0</restock>
        <min>25</min>
        <quantmin>100</quantmin>
        <quantmax>100</quantmax>
        <cost>100</cost>
        <flags count_in_cargo="0" count_in_hoarder="0" count_in_map="1" count_in_player="0" crafted="0" deloot="0"/>
        <category name="tools"/>
        <usage name="Medic"/>
    </type>
</types>
"#;

#[test]
fn xml_parser_handles_entities_comments_cdata_and_rejects_malformed() {
    let doc = parse_xml(
        "\u{feff}<?xml version=\"1.0\"?><!-- top --><root attr=\"a&amp;b&lt;c&#65;&#x42;\"><child>hi<![CDATA[ & <raw>]]></child></root>",
    )
    .unwrap();
    assert_eq!(doc.name, "root");
    assert_eq!(doc.attr("attr"), Some("a&b<cAB"));
    assert_eq!(doc.child("child").unwrap().text, "hi & <raw>");

    assert!(matches!(parse_xml("   "), Err(XmlError::EmptyDocument)));
    assert!(matches!(parse_xml("<a></b>"), Err(XmlError::MismatchedClosingTag { .. })));
    assert!(matches!(
        parse_xml("<a k='1' k='2'/>"),
        Err(XmlError::DuplicateAttribute(_))
    ));
    assert!(matches!(
        parse_xml("<a/><b/>"),
        Err(XmlError::MultipleRootElements)
    ));
    assert!(matches!(
        parse_xml("<!-- unclosed"),
        Err(XmlError::MalformedComment)
    ));
}

#[test]
fn spawn_points_parse_and_deterministic_selection_with_terrain_filter() {
    let cfg = PlayerSpawnPointsConfig::parse(SAMPLE_SPAWN_XML).unwrap();
    assert_eq!(cfg.fresh.groups.len(), 3);
    assert_eq!(cfg.fresh.position_count(), 5);
    assert_eq!(cfg.fresh.generator_params.max_steepness, 45.0);
    assert!(cfg.hop.is_some());
    assert!(cfg.travel.is_none());

    // Without terrain probe, bounds filter excludes CliffEdge (x=15500 > 15360).
    let opts = SpawnSelectOptions {
        bounds: Some(SpawnBounds {
            min_x: 0.0,
            min_z: 0.0,
            max_x: 15360.0,
            max_z: 15360.0,
        }),
        ..Default::default()
    };
    let s1 = cfg.select_fresh_spawn(42, &opts).unwrap();
    let s2 = cfg.select_fresh_spawn(42, &opts).unwrap();
    assert_eq!(s1, s2);
    assert_eq!(s1.total_candidates, 4);
    assert!(s1.x <= 15360.0);
    assert_eq!(s1.slope_degrees, None);

    // With terrain probe: WestCherno first point has steep 60 deg cliff, second is flat 4 deg at y=12.5,
    // EastElektro first is underwater (-1.0), second is flat 10 deg at y=8.0, CliffEdge is None (OOB).
    let terrain_opts = SpawnSelectOptions {
        min_height: Some(0.5),
        max_slope_degrees: Some(30.0),
        ..Default::default()
    };
    let mut probe = |x: f32, _z: f32| -> Option<SpawnTerrainProbe> {
        if (x - 6063.0).abs() < 0.1 {
            Some(SpawnTerrainProbe {
                height: 25.0,
                slope_degrees: 60.0,
            })
        } else if (x - 5933.5).abs() < 0.1 {
            Some(SpawnTerrainProbe {
                height: 12.5,
                slope_degrees: 4.0,
            })
        } else if (x - 10576.0).abs() < 0.1 {
            Some(SpawnTerrainProbe {
                height: -1.0,
                slope_degrees: 1.0,
            })
        } else if (x - 10772.0).abs() < 0.1 {
            Some(SpawnTerrainProbe {
                height: 8.0,
                slope_degrees: 10.0,
            })
        } else {
            None
        }
    };

    let filtered = cfg
        .filter_fresh_candidates(&terrain_opts, Some(&mut probe))
        .unwrap();
    assert_eq!(filtered.len(), 2);
    assert_eq!(filtered[0].0, Some("WestCherno"));
    assert_eq!(filtered[1].0, Some("EastElektro"));

    let chosen_a = cfg
        .select_fresh_spawn_with_terrain(7, &terrain_opts, &mut probe)
        .unwrap();
    let chosen_b = cfg
        .select_fresh_spawn_with_terrain(7, &terrain_opts, &mut probe)
        .unwrap();
    assert_eq!(chosen_a, chosen_b);
    assert_eq!(chosen_a.total_candidates, 2);
    assert!(chosen_a.y >= 0.5);
    assert!(chosen_a.slope_degrees.unwrap() <= 30.0);

    // Group filter narrowing
    let group_opts = SpawnSelectOptions {
        group_filter: Some("EastElektro".to_owned()),
        min_height: Some(0.5),
        ..Default::default()
    };
    let only_elektro = cfg
        .select_fresh_spawn_with_terrain(999, &group_opts, &mut probe)
        .unwrap();
    assert_eq!(only_elektro.group_name.as_deref(), Some("EastElektro"));
    assert_eq!(only_elektro.x, 10772.0);
    assert_eq!(only_elektro.y, 8.0);
}

#[test]
fn spawn_points_reject_invalid_configs_and_empty_filters() {
    let cfg = PlayerSpawnPointsConfig::parse(SAMPLE_SPAWN_XML).unwrap();
    let bad_group = SpawnSelectOptions {
        group_filter: Some("NoSuchGroup".to_owned()),
        ..Default::default()
    };
    assert_eq!(
        cfg.select_fresh_spawn(1, &bad_group),
        Err(SpawnSelectError::NoValidSpawnPoints)
    );

    let bad_bounds = SpawnSelectOptions {
        bounds: Some(SpawnBounds {
            min_x: 100.0,
            min_z: 0.0,
            max_x: 50.0,
            max_z: 100.0,
        }),
        ..Default::default()
    };
    assert_eq!(
        cfg.select_fresh_spawn(1, &bad_bounds),
        Err(SpawnSelectError::InvalidFilter)
    );

    let bad_xml = SAMPLE_SPAWN_XML.replace("<min_steepness>-45</min_steepness>", "<min_steepness>60</min_steepness>");
    assert!(matches!(
        PlayerSpawnPointsConfig::parse(&bad_xml),
        Err(SpawnConfigError::Validation(_))
    ));
}

#[test]
fn server_cfg_parses_and_validates_vanilla_and_invalid_inputs() {
    let cfg = ServerDzConfig::parse(SAMPLE_SERVER_CFG).unwrap();
    cfg.validate().unwrap();

    assert_eq!(cfg.hostname, "Chernarus Alpha // Rust Café");
    assert_eq!(cfg.password_admin, "secret\"admin");
    assert_eq!(cfg.description, "Test \"quoted\" description");
    assert_eq!(cfg.max_players, 60);
    assert_eq!(cfg.verify_signatures, 2);
    assert!(cfg.force_same_build);
    assert_eq!(cfg.shard_id.as_deref(), Some("123abc"));
    assert_eq!(cfg.server_time_acceleration, 12.0);
    assert_eq!(cfg.server_night_time_acceleration, 1.5);
    assert_eq!(
        cfg.mission_template.as_deref(),
        Some("dayzOffline.chernarusplus")
    );
    assert_eq!(
        cfg.root.values.get("motd"),
        Some(&CfgValue::Array(vec![
            CfgValue::String("Welcome".to_owned()),
            CfgValue::String("Have fun".to_owned()),
        ]))
    );

    // Specific datetime format is accepted
    let dated = SAMPLE_SERVER_CFG.replace("\"SystemTime\"", "\"2026/10/25/14/30\"");
    ServerDzConfig::parse(&dated).unwrap().validate().unwrap();

    // Validation catches out-of-range and malformed fields
    let broken = SAMPLE_SERVER_CFG
        .replace("hostname = \"Chernarus Alpha // Rust Café\";", "hostname = \"\";")
        .replace("maxPlayers = 60;", "maxPlayers = 0;")
        .replace("vonCodecQuality = 20;", "vonCodecQuality = 45;")
        .replace("shardId = \"123abc\";", "shardId = \"bad\";")
        .replace("serverTimeAcceleration = 12;", "serverTimeAcceleration = 99;")
        .replace("guaranteedUpdates = 1;", "guaranteedUpdates = 0;")
        .replace("\"SystemTime\"", "\"2026/13/99/25/61\"");
    let errs = ServerDzConfig::parse(&broken).unwrap().validate().unwrap_err();
    let fields: Vec<&str> = errs.iter().map(|e| e.field).collect();
    assert!(fields.contains(&"hostname"));
    assert!(fields.contains(&"maxPlayers"));
    assert!(fields.contains(&"vonCodecQuality"));
    assert!(fields.contains(&"shardId"));
    assert!(fields.contains(&"serverTimeAcceleration"));
    assert!(fields.contains(&"guaranteedUpdates"));
    assert!(fields.contains(&"serverTime"));

    // Syntax & type errors
    assert!(matches!(
        ServerDzConfig::parse("maxPlayers = \"sixty\";"),
        Err(ServerCfgError::TypeMismatch { .. })
    ));
    assert!(matches!(
        ServerDzConfig::parse("maxPlayers = 10"),
        Err(ServerCfgError::Syntax { .. })
    ));
}

#[test]
fn types_xml_parses_queries_and_validates_ce_rules() {
    let db = TypesDatabase::parse_and_validate(SAMPLE_TYPES_XML).unwrap();
    assert_eq!(db.len(), 3);
    assert!(!db.is_empty());

    let ak = db.get("AK101").unwrap();
    assert_eq!(ak.nominal, 4);
    assert_eq!(ak.min, 2);
    assert_eq!(ak.quantmin, 30);
    assert_eq!(ak.quantmax, 80);
    assert!(ak.flags.count_in_map);
    assert!(ak.flags.deloot);
    assert!(!ak.flags.crafted);
    assert_eq!(ak.category.as_deref(), Some("weapons"));
    assert_eq!(ak.tags, vec!["shelves"]);
    assert_eq!(ak.usages, vec!["Military"]);
    assert_eq!(ak.values, vec!["Tier3", "Tier4"]);

    assert_eq!(db.by_category("weapons").len(), 2);
    assert_eq!(db.by_usage("Medic").len(), 1);
    assert!(db.get("MissingItem").is_none());

    // Invalid min > nominal (when nominal > 0), mismatched quantmin/quantmax, cost > MAX_TYPE_COST, duplicate type
    let bad_ce = r#"<types>
        <type name="BadItem">
            <nominal>2</nominal><lifetime>100</lifetime><restock>0</restock>
            <min>5</min><quantmin>10</quantmin><quantmax>-1</quantmax><cost>1001</cost>
            <flags count_in_cargo="0" count_in_hoarder="0" count_in_map="1" count_in_player="0" crafted="0" deloot="0"/>
        </type>
        <type name="BadItem">
            <nominal>1</nominal><lifetime>100</lifetime><restock>0</restock>
            <min>1</min><quantmin>-1</quantmin><quantmax>-1</quantmax><cost>100</cost>
            <flags count_in_cargo="0" count_in_hoarder="0" count_in_map="1" count_in_player="0" crafted="0" deloot="0"/>
        </type>
    </types>"#;
    let err = TypesDatabase::parse_and_validate(bad_ce).unwrap_err();
    match err {
        TypesValidationOrParseError::Validation(list) => {
            assert_eq!(list.len(), 4);
        }
        other => panic!("expected validation errors, got {other:?}"),
    }

    let bad_flag = SAMPLE_TYPES_XML.replace("deloot=\"0\"", "deloot=\"2\"");
    assert!(matches!(
        TypesDatabase::parse(&bad_flag),
        Err(TypesXmlError::InvalidFlag { .. })
    ));
}

#[test]
fn types_xml_accepts_stock_zero_nominal_with_nonzero_min_and_cost_up_to_1000() {
    let valid_stock_patterns = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
    <types>
        <type name="CraterellusMushroom">
            <nominal>0</nominal>
            <lifetime>1800</lifetime>
            <restock>0</restock>
            <min>1</min>
            <quantmin>-1</quantmin>
            <quantmax>-1</quantmax>
            <cost>100</cost>
            <flags count_in_cargo="0" count_in_hoarder="0" count_in_map="1" count_in_player="0" crafted="0" deloot="0"/>
        </type>
        <type name="Mag_SVD_10Rnd">
            <nominal>12</nominal>
            <lifetime>14400</lifetime>
            <restock>0</restock>
            <min>6</min>
            <quantmin>20</quantmin>
            <quantmax>100</quantmax>
            <cost>1000</cost>
            <flags count_in_cargo="0" count_in_hoarder="0" count_in_map="1" count_in_player="0" crafted="0" deloot="0"/>
        </type>
    </types>"#;
    let db = TypesDatabase::parse_and_validate(valid_stock_patterns).unwrap();
    assert_eq!(db.len(), 2);

    let invalid_min = valid_stock_patterns.replace("<nominal>12</nominal>", "<nominal>2</nominal>");
    assert!(matches!(
        TypesDatabase::parse_and_validate(&invalid_min),
        Err(TypesValidationOrParseError::Validation(list)) if list.len() == 1
    ));

    let invalid_cost = valid_stock_patterns.replace("<cost>1000</cost>", "<cost>1001</cost>");
    assert!(matches!(
        TypesDatabase::parse_and_validate(&invalid_cost),
        Err(TypesValidationOrParseError::Validation(list)) if list.len() == 1
    ));
}

#[test]
#[ignore = "requires local installed DayZServer mission XMLs"]
fn local_installed_chernarus_mission_configs_validate() {
    let mission_dir = std::path::Path::new(
        r"C:\Program Files (x86)\Steam\steamapps\common\DayZServer\mpmissions\dayzOffline.chernarusplus",
    );
    let types_xml = std::fs::read_to_string(mission_dir.join("db").join("types.xml")).unwrap();
    let db = TypesDatabase::parse_and_validate(&types_xml).unwrap();
    assert!(!db.is_empty());

    let spawn_xml = std::fs::read_to_string(mission_dir.join("cfgplayerspawnpoints.xml")).unwrap();
    let spawns = PlayerSpawnPointsConfig::parse(&spawn_xml).unwrap();
    assert!(spawns.fresh.position_count() > 0);
}

#[test]
fn weather_xml_parses_chernarus_subset_and_rejects_invalid_inputs() {
    let sample_weather = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes" ?>
    <weather reset="0" enable="1">
        <overcast>
            <current actual="0.45" time="120" duration="240" />
            <limits min="0.0" max="1.0" />
            <timelimits min="600" max="900" />
            <changelimits min="0.0" max="1.0" />
        </overcast>
        <rain>
            <current actual="0.0" time="60" duration="120" />
            <limits min="0.0" max="1.0" />
            <timelimits min="60" max="120" />
            <changelimits min="0.0" max="1.0" />
            <thresholds min="0.6" max="1.0" end="60" />
        </rain>
        <windDirection>
            <current actual="0.0" time="120" duration="240" />
            <limits min="-3.14" max="3.14" />
            <timelimits min="60" max="120" />
            <changelimits min="-1.0" max="1.0" />
        </windDirection>
        <storm density="1.0" threshold="0.9" timeout="45"/>
    </weather>"#;

    let parsed = WeatherConfig::parse(sample_weather).unwrap();
    assert!(!parsed.reset);
    assert!(parsed.enable);
    assert_eq!(parsed.overcast.current.actual, 0.45);
    assert_eq!(parsed.rain.thresholds.unwrap().min, 0.6);
    #[allow(clippy::approx_constant)]
    let expected_wind_min = -3.14_f32;
    assert_eq!(parsed.wind_direction.limits.min, expected_wind_min);
    assert_eq!(parsed.storm.timeout, 45.0);

    let bad = sample_weather.replace("actual=\"0.45\"", "actual=\"NaN\"");
    assert!(matches!(
        WeatherConfig::parse(&bad),
        Err(WeatherXmlError::InvalidNumber {
            element: "current",
            attr: "actual",
            ..
        })
    ));
}

#[test]
#[ignore = "requires local installed DayZServer cfgweather.xml"]
fn local_installed_chernarus_cfgweather_validates() {
    let weather_path = std::path::Path::new(
        r"C:\Program Files (x86)\Steam\steamapps\common\DayZServer\mpmissions\dayzOffline.chernarusplus\cfgweather.xml",
    );
    let xml = std::fs::read_to_string(weather_path).unwrap();
    let cfg = WeatherConfig::parse(&xml).unwrap();
    assert!(!cfg.reset);
    assert!(!cfg.enable);
    assert_eq!(cfg.overcast.current.actual, 0.45);
    assert_eq!(cfg.storm.timeout, 45.0);
}

#[test]
#[ignore = "requires local installed DayZServer events.xml and *_territories.xml"]
fn local_installed_chernarus_events_and_territories_validate() {
    let mission_dir = std::path::Path::new(
        r"C:\Program Files (x86)\Steam\steamapps\common\DayZServer\mpmissions\dayzOffline.chernarusplus",
    );
    let events_xml = std::fs::read_to_string(mission_dir.join("db").join("events.xml")).unwrap();
    let events = EventsConfig::parse_and_validate(&events_xml).unwrap();
    assert_eq!(events.len(), 61);
    assert!(events.get("StaticHeliCrash").is_some());
    assert!(events.get("InfectedArmy").is_some());

    let env_dir = mission_dir.join("env");
    let mut territory_files = Vec::new();
    for entry in std::fs::read_dir(&env_dir).unwrap() {
        let path = entry.unwrap().path();
        if path
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| n.ends_with("_territories.xml"))
        {
            territory_files.push(path);
        }
    }
    territory_files.sort();
    assert_eq!(territory_files.len(), 13);

    for path in territory_files {
        let xml = std::fs::read_to_string(&path).unwrap();
        let cfg = TerritoriesConfig::parse_and_validate(&xml).unwrap();
        assert!(
            cfg.total_zones() > 0,
            "expected non-empty zones in {}",
            path.display()
        );
    }
}

#[test]
#[ignore = "requires local installed DayZServer db/messages.xml"]
fn local_installed_chernarus_messages_xml_validate() {
    let messages_path = std::path::Path::new(
        r"C:\Program Files (x86)\Steam\steamapps\common\DayZServer\mpmissions\dayzOffline.chernarusplus\db\messages.xml",
    );
    let cfg = MessagesConfig::from_file(messages_path).unwrap();
    // Stock DayZServer messages.xml contains only commented examples by default.
    assert!(cfg.is_empty());
}

#[test]
fn types_xml_merge_overrides_replaces_existing_and_adds_new_last_wins() {
    let mut base = TypesXml::parse_and_validate(SAMPLE_TYPES_XML).unwrap();
    assert_eq!(base.len(), 3);
    assert_eq!(base.get("AK101").unwrap().nominal, 4);

    let overlay_xml = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
    <types>
        <type name="AK101">
            <nominal>25</nominal><lifetime>28800</lifetime><restock>0</restock>
            <min>10</min><quantmin>30</quantmin><quantmax>80</quantmax><cost>100</cost>
            <flags count_in_cargo="0" count_in_hoarder="0" count_in_map="1" count_in_player="0" crafted="0" deloot="1"/>
        </type>
        <type name="ModdedRifle_Custom">
            <nominal>8</nominal><lifetime>14400</lifetime><restock>0</restock>
            <min>4</min><quantmin>-1</quantmin><quantmax>-1</quantmax><cost>100</cost>
            <flags count_in_cargo="0" count_in_hoarder="0" count_in_map="1" count_in_player="0" crafted="0" deloot="0"/>
        </type>
    </types>"#;
    let overlay = TypesXml::parse_and_validate(overlay_xml).unwrap();
    let count = base.merge_overrides(&overlay);
    assert_eq!(count, 2);
    assert_eq!(base.len(), 4);
    assert_eq!(base.get("AK101").unwrap().nominal, 25);
    assert_eq!(base.get("AK101").unwrap().min, 10);
    assert_eq!(base.get("ModdedRifle_Custom").unwrap().nominal, 8);
}

#[test]
#[ignore = "requires local installed DayZServer cfgeconomycore.xml"]
fn local_installed_chernarus_cfgeconomycore_validate() {
    let path = std::path::Path::new(
        r"C:\Program Files (x86)\Steam\steamapps\common\DayZServer\mpmissions\dayzOffline.chernarusplus\cfgeconomycore.xml",
    );
    let cfg = EconomyCoreConfig::from_file(path).unwrap();
    assert!(!cfg.root_classes.is_empty());
    assert_eq!(cfg.default_value("dyn_radius"), Some("30"));
}

#[test]
fn partial_types_and_events_overlays_preserve_unspecified_fields() {
    let mut types_db = TypesXml::parse_and_validate(SAMPLE_TYPES_XML).unwrap();
    let partial = TypesXml::parse_overlay(
        r#"<types>
            <type name="AK101">
                <nominal>18</nominal>
                <flags deloot="1"/>
            </type>
            <type name="ModdedSniper">
                <nominal>3</nominal>
                <category name="weapons"/>
            </type>
        </types>"#,
    )
    .unwrap();
    let counts = types_db.merge_partial_overrides_detailed(&partial);
    assert_eq!(counts.overridden, 1);
    assert_eq!(counts.added, 1);
    types_db.validate().unwrap();

    let ak = types_db.get("AK101").unwrap();
    assert_eq!(ak.nominal, 18);
    assert_eq!(ak.lifetime, 28800);
    assert_eq!(ak.category.as_deref(), Some("weapons"));
    assert!(ak.flags.count_in_map);
    assert!(ak.flags.deloot);

    let sniper = types_db.get("ModdedSniper").unwrap();
    assert_eq!(sniper.nominal, 3);
    assert_eq!(sniper.lifetime, 3600);

    let mut events = EventsConfig::parse_and_validate(
        r#"<events>
            <event name="StaticHeliCrash">
                <nominal>3</nominal><min>1</min><max>3</max>
                <lifetime>2500</lifetime><restock>0</restock>
                <saferadius>1000</saferadius><distanceradius>1000</distanceradius><cleanupradius>1000</cleanupradius>
                <flags deletable="1" init_random="0" remove_damaged="0"/>
                <position>fixed</position><limit>child</limit><active>1</active>
            </event>
        </events>"#,
    )
    .unwrap();
    let ev_overlay = EventsConfig::parse_and_validate(
        r#"<events>
            <event name="StaticHeliCrash">
                <nominal>6</nominal><min>2</min><max>6</max>
                <lifetime>1800</lifetime><restock>0</restock>
                <saferadius>1000</saferadius><distanceradius>1000</distanceradius><cleanupradius>1000</cleanupradius>
                <flags deletable="1" init_random="0" remove_damaged="0"/>
                <position>fixed</position><limit>child</limit><active>1</active>
            </event>
        </events>"#,
    )
    .unwrap();
    assert_eq!(events.merge_overrides(&ev_overlay), 1);
    assert_eq!(events.get("StaticHeliCrash").unwrap().nominal, 6);
}
