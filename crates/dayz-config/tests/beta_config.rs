use dayz_config::beta_config::{
    AntiCheatConfig, BetaConfigError, DEFAULT_ANTI_CHEAT_ENABLE_LOS_CHECK,
    DEFAULT_ANTI_CHEAT_KICK_THRESHOLD, DEFAULT_ANTI_CHEAT_MAX_FIREARM_RANGE_M,
    DEFAULT_ANTI_CHEAT_MAX_MELEE_RANGE_M, DEFAULT_ANTI_CHEAT_MAX_REACH_METERS,
    DEFAULT_ANTI_CHEAT_MAX_SPEED_SLACK, DEFAULT_ANTI_CHEAT_MIN_SHOT_INTERVAL_MS,
    DEFAULT_ANTI_CHEAT_RESPAWN_COOLDOWN_SECS, DEFAULT_GAME_PORT, DEFAULT_MAX_PING,
    DEFAULT_METRICS_BIND, DEFAULT_PERSISTENCE_BACKUPS, DEFAULT_QUERY_PORT,
    DedicatedServerConfig, MAX_PERSISTENCE_BACKUPS, OpsConfig, ServerCfg,
};
use dayz_config::cli_compat::{CliError, DedicatedCliArgs};
use dayz_config::weather_xml::WeatherConfig;
use dayz_pbo::verify::SignatureVerificationLevel;
use std::fs;
use std::net::{IpAddr, SocketAddr};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

const BASE_SERVER_CFG: &str = r#"
hostname = "Rust DayZ Beta";
password = "secret";
passwordAdmin = "adminpass";
maxPlayers = 80;
verifySignatures = 2;
instanceId = 7;
class Missions {
    class DayZ {
        template = "dayzOffline.chernarusplus";
    };
};
"#;

const BASE_TYPES_XML: &str = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<types>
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
</types>"#;

const BASE_SPAWNS_XML: &str = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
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
        <generator_posbubbles>
            <group name="Cherno">
                <pos x="6063.0" z="1931.0" />
            </group>
        </generator_posbubbles>
    </fresh>
</playerspawnpoints>"#;

struct TempDirGuard(PathBuf);

impl TempDirGuard {
    fn new(prefix: &str) -> Self {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let pid = std::process::id();
        let dir = std::env::temp_dir().join(format!("dayz_cfg_{prefix}_{pid}_{nanos}"));
        fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn parses_bohemia_flags_semicolon_mods_and_beta_extensions() {
    let cli = DedicatedCliArgs::parse([
        "-config=./serverDZ.cfg",
        "-port=2402",
        "-profiles=./profiles",
        "-dologs",
        "-adminlog",
        "-netlog",
        "-freezecheck",
        "-mod=@CF;@Community-Online-Tools;@VPPAdminTools",
        "-serverMod=@ServerModA;@ServerModB",
        "-limitFPS=144",
        "-noFilePatching",
        "--bind-ip=127.0.0.1",
        "--steam-auth",
        "--verify-signatures=1",
        "--max-players=100",
        "--persistence-dir=./storage_custom",
        "--duration-seconds=110",
    ])
    .unwrap();

    assert_eq!(cli.config_path.as_deref(), Some(Path::new("./serverDZ.cfg")));
    assert_eq!(cli.port, Some(2402));
    assert_eq!(cli.profiles_dir.as_deref(), Some(Path::new("./profiles")));
    assert!(cli.do_logs);
    assert!(cli.admin_log);
    assert!(cli.net_log);
    assert!(cli.freeze_check);
    assert_eq!(
        cli.mods,
        vec!["@CF", "@Community-Online-Tools", "@VPPAdminTools"]
    );
    assert_eq!(cli.server_mods, vec!["@ServerModA", "@ServerModB"]);
    assert_eq!(cli.limit_fps, Some(144));
    assert!(cli.no_file_patching);
    assert_eq!(cli.bind_ip, Some("127.0.0.1".parse::<IpAddr>().unwrap()));
    assert!(cli.steam_auth);
    assert_eq!(cli.verify_signatures, Some(1));
    assert_eq!(cli.max_players, Some(100));
    assert_eq!(
        cli.persistence_dir.as_deref(),
        Some(Path::new("./storage_custom"))
    );
    assert_eq!(cli.duration_seconds, Some(110));
}

#[test]
fn merges_server_cfg_with_cli_overrides_and_getters() {
    let server_cfg = ServerCfg::parse(BASE_SERVER_CFG).unwrap();
    let cli = DedicatedCliArgs::parse([
        "-port=29402",
        "-profiles=D:\\DayZ\\profiles",
        "--bind-ip=127.0.0.1",
        "--verify-signatures=1",
        "--max-players=50",
        "--steam-auth",
        "--duration-seconds=110",
        "-limitFPS=200",
        "-dologs",
        "-adminlog",
        "-netlog",
        "-freezecheck",
        "-noFilePatching",
    ])
    .unwrap();

    let types_db = dayz_config::types_xml::TypesDatabase::parse_and_validate(BASE_TYPES_XML).unwrap();
    let spawns =
        dayz_config::spawn_points::PlayerSpawnPointsConfig::parse(BASE_SPAWNS_XML).unwrap();

    let cfg = DedicatedServerConfig::from_sources(
        server_cfg,
        cli,
        "D:\\DayZ\\mpmissions",
        types_db,
        spawns,
    )
    .unwrap();

    assert_eq!(cfg.hostname(), "Rust DayZ Beta");
    assert_eq!(cfg.max_players(), 50);
    assert!(cfg.passworded());
    assert_eq!(cfg.game_port(), 29402);
    assert_eq!(cfg.query_port(), 29416);
    assert_eq!(cfg.bind_ip(), "127.0.0.1".parse::<IpAddr>().unwrap());
    assert_eq!(
        cfg.game_socket_addr(),
        "127.0.0.1:29402".parse::<SocketAddr>().unwrap()
    );
    assert_eq!(
        cfg.query_socket_addr(),
        "127.0.0.1:29416".parse::<SocketAddr>().unwrap()
    );
    assert_eq!(cfg.verify_signatures(), 1);
    assert_eq!(
        cfg.verify_signatures_level(),
        SignatureVerificationLevel::AllowlistedBisign
    );
    assert_eq!(
        cfg.mission_dir(),
        Path::new("D:\\DayZ\\mpmissions").join("dayzOffline.chernarusplus")
    );
    assert_eq!(
        cfg.persistence_dir(),
        Path::new("D:\\DayZ\\profiles").join("storage_7")
    );
    assert_eq!(cfg.instance_id(), 7);
    assert!(cfg.steam_auth());
    assert_eq!(cfg.duration_seconds(), Some(110));
    assert_eq!(cfg.limit_fps(), Some(200));
    assert!(cfg.do_logs());
    assert!(cfg.admin_log());
    assert!(cfg.net_log());
    assert!(cfg.freeze_check());
    assert!(cfg.no_file_patching());
    assert_eq!(cfg.types_db().len(), 1);
    assert_eq!(cfg.spawn_points().fresh.position_count(), 1);
}

#[test]
fn defaults_when_optional_cli_overrides_are_omitted() {
    let unpassworded = BASE_SERVER_CFG.replace("password = \"secret\";", "password = \"\";");
    let cfg = DedicatedServerConfig::from_raw_texts(
        &unpassworded,
        DedicatedCliArgs::default(),
        "mpmissions",
        BASE_TYPES_XML,
        BASE_SPAWNS_XML,
    )
    .unwrap();

    assert!(!cfg.passworded());
    assert_eq!(cfg.max_players(), 80);
    assert_eq!(cfg.game_port(), DEFAULT_GAME_PORT);
    assert_eq!(cfg.query_port(), DEFAULT_QUERY_PORT);
    assert_eq!(cfg.bind_ip(), "127.0.0.1".parse::<IpAddr>().unwrap());
    assert_eq!(cfg.verify_signatures(), 2);
    assert_eq!(
        cfg.verify_signatures_level(),
        SignatureVerificationLevel::Strict
    );
    assert_eq!(
        cfg.persistence_dir(),
        Path::new("mpmissions")
            .join("dayzOffline.chernarusplus")
            .join("storage_7")
    );
}

#[test]
fn loads_from_server_root_and_explicit_config_with_mpmissions() {
    let temp = TempDirGuard::new("load_ok");
    let root = temp.path();
    let mission_dir = root.join("mpmissions").join("dayzOffline.chernarusplus");
    fs::create_dir_all(mission_dir.join("db")).unwrap();
    fs::write(root.join("serverDZ.cfg"), BASE_SERVER_CFG).unwrap();
    fs::write(mission_dir.join("db").join("types.xml"), BASE_TYPES_XML).unwrap();
    fs::write(mission_dir.join("cfgplayerspawnpoints.xml"), BASE_SPAWNS_XML).unwrap();

    let cli = DedicatedCliArgs::parse([
        "-port=29402",
        "--bind-ip=127.0.0.1",
        "--verify-signatures=0",
        "--persistence-dir",
        root.join("storage_1").to_str().unwrap(),
    ])
    .unwrap();

    let loaded = DedicatedServerConfig::load_from_server_root(root, cli).unwrap();
    assert_eq!(loaded.game_port(), 29402);
    assert_eq!(loaded.query_port(), 29416);
    assert_eq!(loaded.verify_signatures(), 0);
    assert_eq!(loaded.mission_dir(), mission_dir);
    assert_eq!(loaded.persistence_dir(), root.join("storage_1"));
    assert_eq!(loaded.weather_config(), &WeatherConfig::default());
    assert_eq!(loaded.server_time(), "SystemTime");
    assert_eq!(loaded.server_time_acceleration(), 1.0);
    assert_eq!(loaded.server_night_time_acceleration(), 1.0);
    assert_eq!(loaded.lighting_config(), 0);

    // Optional cfgweather.xml present on disk overrides default WeatherConfig, and invalid cfgweather fails closed
    let custom_weather = r#"<weather reset="1" enable="1">
        <overcast>
            <current actual="0.75" time="60" duration="120" />
            <limits min="0.0" max="1.0" />
            <timelimits min="600" max="900" />
            <changelimits min="0.0" max="1.0" />
        </overcast>
        <storm density="0.8" threshold="0.85" timeout="30"/>
    </weather>"#;
    fs::write(mission_dir.join("cfgweather.xml"), custom_weather).unwrap();
    let loaded_weather =
        DedicatedServerConfig::load_from_server_root(root, DedicatedCliArgs::default()).unwrap();
    assert!(loaded_weather.weather_config().reset);
    assert!(loaded_weather.weather_config().enable);
    assert_eq!(loaded_weather.weather_config().overcast.current.actual, 0.75);
    assert_eq!(loaded_weather.weather_config().storm.timeout, 30.0);

    fs::write(mission_dir.join("cfgweather.xml"), "<weather><bad/></weather>").unwrap();
    assert!(matches!(
        DedicatedServerConfig::load_from_server_root(root, DedicatedCliArgs::default()),
        Err(BetaConfigError::Weather(_))
    ));
    fs::remove_file(mission_dir.join("cfgweather.xml")).unwrap();

    // Optional db/events.xml + env/*_territories.xml load cleanly and sort wildlife territories deterministically
    let events_xml = r#"<events>
        <event name="InfectedCity">
            <nominal>20</nominal><min>5</min><max>25</max><lifetime>300</lifetime><restock>0</restock>
            <saferadius>100</saferadius><distanceradius>50</distanceradius><cleanupradius>100</cleanupradius>
            <flags deletable="0" init_random="0" remove_damaged="0"/>
            <position>player</position><limit>mixed</limit><active>1</active>
            <children><child lootmax="0" lootmin="0" max="0" min="100" type="ZmbF_CitizenANormal_Blue"/></children>
        </event>
    </events>"#;
    let zombie_ter = r#"<territory-type><territory color="2193199729"><zone name="InfectedCity" smin="0" smax="0" dmin="4" dmax="8" x="6500" z="2500" r="100"/></territory></territory-type>"#;
    let wolf_ter = r#"<territory-type><territory color="4294923520"><zone name="Rest" smin="0" smax="0" dmin="2" dmax="4" x="3000" z="8000" r="150"/></territory></territory-type>"#;
    let bear_ter = r#"<territory-type><territory color="4294923520"><zone name="Graze" smin="0" smax="0" dmin="0" dmax="0" x="1920" z="13115" r="100"/></territory></territory-type>"#;

    fs::create_dir_all(mission_dir.join("env")).unwrap();
    fs::write(mission_dir.join("db").join("events.xml"), events_xml).unwrap();
    fs::write(mission_dir.join("env").join("zombie_territories.xml"), zombie_ter).unwrap();
    fs::write(mission_dir.join("env").join("wolf_territories.xml"), wolf_ter).unwrap();
    fs::write(mission_dir.join("env").join("bear_territories.xml"), bear_ter).unwrap();

    let with_env =
        DedicatedServerConfig::load_from_server_root(root, DedicatedCliArgs::default()).unwrap();
    assert_eq!(with_env.events_config().len(), 1);
    assert_eq!(with_env.zombie_territories().total_zones(), 1);
    assert_eq!(with_env.wildlife_territories().len(), 2);
    assert_eq!(with_env.wildlife_territories()[0].0, "bear");
    assert_eq!(with_env.wildlife_territories()[1].0, "wolf");

    fs::write(mission_dir.join("db").join("events.xml"), "<wrong/>").unwrap();
    assert!(matches!(
        DedicatedServerConfig::load_from_server_root(root, DedicatedCliArgs::default()),
        Err(BetaConfigError::Events(_))
    ));
    fs::write(mission_dir.join("db").join("events.xml"), events_xml).unwrap();

    fs::write(mission_dir.join("env").join("wolf_territories.xml"), "<wrong/>").unwrap();
    assert!(matches!(
        DedicatedServerConfig::load_from_server_root(root, DedicatedCliArgs::default()),
        Err(BetaConfigError::Territories(_))
    ));
    fs::write(mission_dir.join("env").join("wolf_territories.xml"), wolf_ter).unwrap();

    // Ops files: db/messages.xml, BattlEye/BEServer_x64.cfg, ban.txt, whitelist.txt, enableWhitelist
    let messages_xml = r#"<messages>
        <message><delay>1</delay><onconnect>1</onconnect><text>Welcome to #name</text></message>
        <message><deadline>60</deadline><shutdown>1</shutdown><text>#name restarts in #tmin min</text></message>
    </messages>"#;
    fs::write(mission_dir.join("db").join("messages.xml"), messages_xml).unwrap();
    fs::create_dir_all(root.join("BattlEye")).unwrap();
    fs::write(
        root.join("BattlEye").join("BEServer_x64.cfg"),
        "RConPassword wave9testpass\nRConPort 29417\nRConIP 127.0.0.1\nMaxPing 300\nRestrictRCon 1\n",
    )
    .unwrap();
    let banned_id = "76561198000000099";
    let whitelisted_id = "76561198000000042";
    fs::write(root.join("ban.txt"), format!("{banned_id} // griefing\n")).unwrap();
    fs::write(root.join("whitelist.txt"), format!("{whitelisted_id}\n")).unwrap();
    let wl_cfg = BASE_SERVER_CFG.replace("instanceId = 7;", "instanceId = 7;\nenableWhitelist = 1;");
    fs::write(root.join("serverDZ.cfg"), &wl_cfg).unwrap();

    let with_ops =
        DedicatedServerConfig::load_from_server_root(root, DedicatedCliArgs::default()).unwrap();
    assert!(with_ops.enable_whitelist());
    assert_eq!(with_ops.messages_config().len(), 2);
    assert_eq!(
        with_ops.messages_path(),
        Some(mission_dir.join("db").join("messages.xml").as_path())
    );
    assert!(with_ops.be_server_config().is_rcon_enabled());
    assert_eq!(with_ops.be_server_config().rcon_port, 29417);
    assert_eq!(
        with_ops.be_config_path(),
        Some(root.join("BattlEye").join("BEServer_x64.cfg").as_path())
    );
    assert!(with_ops.access_control().is_banned(banned_id));
    assert!(with_ops.access_control().is_whitelisted(whitelisted_id));
    assert_eq!(with_ops.ban_list_path(), Some(root.join("ban.txt").as_path()));
    assert_eq!(
        with_ops.whitelist_path(),
        Some(root.join("whitelist.txt").as_path())
    );
    assert!(with_ops.vpp_superadmins().is_empty());

    // cfgeconomycore.xml <ce> types override merge + VPPAdminTools SuperAdmins.txt discovery
    let ce_dir = mission_dir.join("mod_ce");
    fs::create_dir_all(&ce_dir).unwrap();
    fs::write(
        ce_dir.join("extra_types.xml"),
        r#"<types>
            <type name="BandageDressing">
                <nominal>90</nominal><lifetime>7200</lifetime><restock>0</restock>
                <min>50</min><quantmin>100</quantmin><quantmax>100</quantmax><cost>100</cost>
                <flags count_in_cargo="0" count_in_hoarder="0" count_in_map="1" count_in_player="0" crafted="0" deloot="0"/>
            </type>
            <type name="VPP_CustomItem">
                <nominal>5</nominal><lifetime>3600</lifetime><restock>0</restock>
                <min>2</min><quantmin>-1</quantmin><quantmax>-1</quantmax><cost>100</cost>
                <flags count_in_cargo="0" count_in_hoarder="0" count_in_map="1" count_in_player="0" crafted="0" deloot="0"/>
            </type>
        </types>"#,
    )
    .unwrap();
    fs::write(
        mission_dir.join("cfgeconomycore.xml"),
        r#"<economycore>
            <classes><rootclass name="DefaultWeapon"/></classes>
            <defaults><default name="dyn_radius" value="30"/></defaults>
            <ce folder="mod_ce"><file name="extra_types.xml" type="types"/></ce>
        </economycore>"#,
    )
    .unwrap();
    let vpp_dir = root.join("VPPAdminTools").join("Permissions").join("SuperAdmins");
    fs::create_dir_all(&vpp_dir).unwrap();
    fs::write(vpp_dir.join("SuperAdmins.txt"), "76561198000000042\n").unwrap();

    let with_mod_ce =
        DedicatedServerConfig::load_from_server_root(root, DedicatedCliArgs::default()).unwrap();
    assert_eq!(with_mod_ce.economy_core().ce_folders().len(), 1);
    assert_eq!(with_mod_ce.types_db().len(), 2);
    assert_eq!(
        with_mod_ce.types_db().get("BandageDressing").unwrap().nominal,
        90
    );
    assert_eq!(
        with_mod_ce.types_db().get("VPP_CustomItem").unwrap().nominal,
        5
    );
    assert_eq!(with_mod_ce.vpp_superadmins(), &["76561198000000042"]);
    assert!(with_mod_ce.is_vpp_superadmin("76561198000000042"));
    assert!(!with_mod_ce.is_vpp_superadmin("76561198000000001"));

    // Explicit -config= outside server root + mpmissions directory
    let custom_cfg = root.join("smoke-serverDZ.cfg");
    fs::write(&custom_cfg, BASE_SERVER_CFG).unwrap();
    let cli2 = DedicatedCliArgs::parse([
        &format!("-config={}", custom_cfg.display()),
        "-port=2302",
    ])
    .unwrap();
    let loaded2 =
        DedicatedServerConfig::load_with_mpmissions(cli2, root.join("mpmissions")).unwrap();
    assert_eq!(loaded2.game_port(), 2302);
    assert_eq!(loaded2.query_port(), 27016);
    assert_eq!(loaded2.config_path(), Some(custom_cfg.as_path()));
}

#[test]
fn rejects_invalid_cli_and_config_inputs_fail_closed() {
    // CLI rejections
    let bad_cli_cases = [
        vec!["-port=0"],
        vec!["-port=70000"],
        vec!["-port=notanumber"],
        vec!["--bind-ip=not.an.ip"],
        vec!["--bind-ip=127.0.0.1:29402"],
        vec!["-config="],
        vec!["-profiles=   "],
        vec!["--persistence-dir=\n"],
        vec!["-mod="],
        vec!["-mod=a;;b"],
        vec!["-mod=a;"],
        vec!["-serverMod=;x"],
        vec!["--max-players=0"],
        vec!["--max-players=121"],
        vec!["-limitFPS=0"],
        vec!["-limitFPS=1001"],
        vec!["--verify-signatures=3"],
        vec!["--duration-seconds=0"],
        vec!["--duration-seconds=86401"],
        vec!["-dologs=true"],
        vec!["--steam-auth=1"],
        vec!["--bogus-flag=1"],
        vec!["positional"],
    ];
    for case in bad_cli_cases {
        assert!(
            DedicatedCliArgs::parse(case.iter().copied()).is_err(),
            "expected error for CLI case {case:?}"
        );
    }

    // Missing -config for load_with_mpmissions
    assert!(matches!(
        DedicatedServerConfig::load_with_mpmissions(DedicatedCliArgs::default(), "mpmissions"),
        Err(BetaConfigError::MissingConfigPath)
    ));

    // Invalid types.xml
    let bad_types = BASE_TYPES_XML.replace("<min>25</min>", "<min>999</min>");
    assert!(matches!(
        DedicatedServerConfig::from_raw_texts(
            BASE_SERVER_CFG,
            DedicatedCliArgs::default(),
            "mpmissions",
            &bad_types,
            BASE_SPAWNS_XML
        ),
        Err(BetaConfigError::TypesXmlValidation(_))
    ));

    // Invalid cfgplayerspawnpoints.xml
    let bad_spawns = BASE_SPAWNS_XML.replace("<pos x=\"6063.0\" z=\"1931.0\" />", "");
    assert!(matches!(
        DedicatedServerConfig::from_raw_texts(
            BASE_SERVER_CFG,
            DedicatedCliArgs::default(),
            "mpmissions",
            BASE_TYPES_XML,
            &bad_spawns
        ),
        Err(BetaConfigError::SpawnPoints(_))
    ));

    // Invalid serverDZ.cfg (empty hostname)
    let bad_cfg = BASE_SERVER_CFG.replace("Rust DayZ Beta", "");
    assert!(matches!(
        DedicatedServerConfig::from_raw_texts(
            &bad_cfg,
            DedicatedCliArgs::default(),
            "mpmissions",
            BASE_TYPES_XML,
            BASE_SPAWNS_XML
        ),
        Err(BetaConfigError::ServerCfgValidation(_))
    ));

    // verifySignatures = 1 in serverDZ.cfg without CLI override fails closed
    let cfg_vs1 = BASE_SERVER_CFG.replace("verifySignatures = 2;", "verifySignatures = 1;");
    assert!(matches!(
        DedicatedServerConfig::from_raw_texts(
            &cfg_vs1,
            DedicatedCliArgs::default(),
            "mpmissions",
            BASE_TYPES_XML,
            BASE_SPAWNS_XML
        ),
        Err(BetaConfigError::ServerCfgValidation(_))
    ));

    // Missing template
    let no_template = r#"hostname = "No Template"; maxPlayers = 20;"#;
    assert!(matches!(
        DedicatedServerConfig::from_raw_texts(
            no_template,
            DedicatedCliArgs::default(),
            "mpmissions",
            BASE_TYPES_XML,
            BASE_SPAWNS_XML
        ),
        Err(BetaConfigError::ServerCfgValidation(_))
    ));
}

#[test]
fn exposes_von_and_anti_cheat_configs_with_defaults_overrides_and_bounds() {
    // Stock config defaults VoN (enabled, quality 20) and AntiCheat (4.5m, 1.25x, 25)
    let stock_cfg = DedicatedServerConfig::from_raw_texts(
        BASE_SERVER_CFG,
        DedicatedCliArgs::default(),
        "mpmissions",
        BASE_TYPES_XML,
        BASE_SPAWNS_XML,
    )
    .unwrap();
    assert!(!stock_cfg.disable_von());
    assert_eq!(stock_cfg.von_codec_quality(), 20);
    assert_eq!(
        stock_cfg.anti_cheat(),
        &AntiCheatConfig {
            enabled: true,
            max_reach_meters: DEFAULT_ANTI_CHEAT_MAX_REACH_METERS,
            max_speed_slack: DEFAULT_ANTI_CHEAT_MAX_SPEED_SLACK,
            kick_threshold: DEFAULT_ANTI_CHEAT_KICK_THRESHOLD,
            max_melee_range_m: DEFAULT_ANTI_CHEAT_MAX_MELEE_RANGE_M,
            max_firearm_range_m: DEFAULT_ANTI_CHEAT_MAX_FIREARM_RANGE_M,
            min_shot_interval_ms: DEFAULT_ANTI_CHEAT_MIN_SHOT_INTERVAL_MS,
            enable_los_check: DEFAULT_ANTI_CHEAT_ENABLE_LOS_CHECK,
            respawn_cooldown_secs: DEFAULT_ANTI_CHEAT_RESPAWN_COOLDOWN_SECS,
        }
    );
    assert_eq!(stock_cfg.max_melee_range_m(), 3.5);
    assert_eq!(stock_cfg.max_firearm_range_m(), 1200.0);
    assert_eq!(stock_cfg.min_shot_interval_ms(), 45);
    assert!(stock_cfg.enable_los_check());
    assert_eq!(stock_cfg.respawn_cooldown_secs(), 5.0);

    // Explicit VoN + top-level AntiCheat overrides (including combat anti-cheat fields)
    let overridden = format!(
        "{BASE_SERVER_CFG}\ndisableVoN = 1;\nvonCodecQuality = 30;\nantiCheatEnabled = 0;\nantiCheatMaxReachMeters = 6.0;\nantiCheatMaxSpeedSlack = 1.5;\nantiCheatKickThreshold = 10;\nantiCheatMaxMeleeRangeM = 4.0;\nantiCheatMaxFirearmRangeM = 1500.0;\nantiCheatMinShotIntervalMs = 60;\nantiCheatEnableLosCheck = 0;\nantiCheatRespawnCooldownSecs = 10.0;\n"
    );
    let parsed = DedicatedServerConfig::from_raw_texts(
        &overridden,
        DedicatedCliArgs::default(),
        "mpmissions",
        BASE_TYPES_XML,
        BASE_SPAWNS_XML,
    )
    .unwrap();
    assert!(parsed.disable_von());
    assert_eq!(parsed.von_codec_quality(), 30);
    assert!(!parsed.anti_cheat().enabled);
    assert_eq!(parsed.anti_cheat().max_reach_meters, 6.0);
    assert_eq!(parsed.anti_cheat().max_speed_slack, 1.5);
    assert_eq!(parsed.anti_cheat().kick_threshold, 10);
    assert_eq!(parsed.max_melee_range_m(), 4.0);
    assert_eq!(parsed.max_firearm_range_m(), 1500.0);
    assert_eq!(parsed.min_shot_interval_ms(), 60);
    assert!(!parsed.enable_los_check());
    assert_eq!(parsed.respawn_cooldown_secs(), 10.0);

    // class AntiCheat block overrides also work
    let class_cfg = format!(
        "{BASE_SERVER_CFG}\nclass AntiCheat {{ maxReachMeters = 5.0; kickThreshold = 40; maxMeleeRangeM = 2.5; minShotIntervalMs = 80; enableLosCheck = 1; respawnCooldownSecs = 3.0; }};\n"
    );
    let parsed_cls = DedicatedServerConfig::from_raw_texts(
        &class_cfg,
        DedicatedCliArgs::default(),
        "mpmissions",
        BASE_TYPES_XML,
        BASE_SPAWNS_XML,
    )
    .unwrap();
    assert_eq!(parsed_cls.anti_cheat().max_reach_meters, 5.0);
    assert_eq!(parsed_cls.anti_cheat().kick_threshold, 40);
    assert_eq!(parsed_cls.max_melee_range_m(), 2.5);
    assert_eq!(parsed_cls.min_shot_interval_ms(), 80);
    assert!(parsed_cls.enable_los_check());
    assert_eq!(parsed_cls.respawn_cooldown_secs(), 3.0);

    // Clamping helper produces valid bounded retail defaults
    let extreme = AntiCheatConfig {
        enabled: true,
        max_reach_meters: f32::NAN,
        max_speed_slack: 99.0,
        kick_threshold: 0,
        max_melee_range_m: 999.0,
        max_firearm_range_m: 1.0,
        min_shot_interval_ms: 1,
        enable_los_check: true,
        respawn_cooldown_secs: -5.0,
    }
    .clamped();
    extreme.validate().unwrap();
    assert_eq!(extreme.max_reach_meters, DEFAULT_ANTI_CHEAT_MAX_REACH_METERS);
    assert_eq!(extreme.max_speed_slack, 5.0);
    assert_eq!(extreme.kick_threshold, 1);
    assert_eq!(extreme.max_melee_range_m, 10.0);
    assert_eq!(extreme.max_firearm_range_m, 10.0);
    assert_eq!(extreme.min_shot_interval_ms, 10);
    assert_eq!(extreme.respawn_cooldown_secs, 0.0);

    // Fail-closed bounds checks on vonCodecQuality > 30 and invalid AntiCheat values
    let bad_von = format!("{BASE_SERVER_CFG}\nvonCodecQuality = 31;\n");
    assert!(matches!(
        DedicatedServerConfig::from_raw_texts(
            &bad_von,
            DedicatedCliArgs::default(),
            "mpmissions",
            BASE_TYPES_XML,
            BASE_SPAWNS_XML
        ),
        Err(BetaConfigError::ServerCfgValidation(_))
    ));

    let bad_reach = format!("{BASE_SERVER_CFG}\nantiCheatMaxReachMeters = 25.0;\n");
    assert!(matches!(
        DedicatedServerConfig::from_raw_texts(
            &bad_reach,
            DedicatedCliArgs::default(),
            "mpmissions",
            BASE_TYPES_XML,
            BASE_SPAWNS_XML
        ),
        Err(BetaConfigError::InvalidField {
            field: "antiCheatMaxReachMeters",
            ..
        })
    ));

    let bad_slack = format!("{BASE_SERVER_CFG}\nantiCheatMaxSpeedSlack = 0.5;\n");
    assert!(matches!(
        DedicatedServerConfig::from_raw_texts(
            &bad_slack,
            DedicatedCliArgs::default(),
            "mpmissions",
            BASE_TYPES_XML,
            BASE_SPAWNS_XML
        ),
        Err(BetaConfigError::InvalidField {
            field: "antiCheatMaxSpeedSlack",
            ..
        })
    ));

    let bad_kick = format!("{BASE_SERVER_CFG}\nantiCheatKickThreshold = 0;\n");
    assert!(matches!(
        DedicatedServerConfig::from_raw_texts(
            &bad_kick,
            DedicatedCliArgs::default(),
            "mpmissions",
            BASE_TYPES_XML,
            BASE_SPAWNS_XML
        ),
        Err(BetaConfigError::InvalidField {
            field: "antiCheatKickThreshold",
            ..
        })
    ));

    let bad_melee = format!("{BASE_SERVER_CFG}\nantiCheatMaxMeleeRangeM = 15.0;\n");
    assert!(matches!(
        DedicatedServerConfig::from_raw_texts(
            &bad_melee,
            DedicatedCliArgs::default(),
            "mpmissions",
            BASE_TYPES_XML,
            BASE_SPAWNS_XML
        ),
        Err(BetaConfigError::InvalidField {
            field: "antiCheatMaxMeleeRangeM",
            ..
        })
    ));

    let bad_firearm = format!("{BASE_SERVER_CFG}\nantiCheatMaxFirearmRangeM = 9000.0;\n");
    assert!(matches!(
        DedicatedServerConfig::from_raw_texts(
            &bad_firearm,
            DedicatedCliArgs::default(),
            "mpmissions",
            BASE_TYPES_XML,
            BASE_SPAWNS_XML
        ),
        Err(BetaConfigError::InvalidField {
            field: "antiCheatMaxFirearmRangeM",
            ..
        })
    ));

    let bad_shot_interval = format!("{BASE_SERVER_CFG}\nantiCheatMinShotIntervalMs = 2;\n");
    assert!(matches!(
        DedicatedServerConfig::from_raw_texts(
            &bad_shot_interval,
            DedicatedCliArgs::default(),
            "mpmissions",
            BASE_TYPES_XML,
            BASE_SPAWNS_XML
        ),
        Err(BetaConfigError::InvalidField {
            field: "antiCheatMinShotIntervalMs",
            ..
        })
    ));

    let bad_respawn = format!("{BASE_SERVER_CFG}\nantiCheatRespawnCooldownSecs = 999.0;\n");
    assert!(matches!(
        DedicatedServerConfig::from_raw_texts(
            &bad_respawn,
            DedicatedCliArgs::default(),
            "mpmissions",
            BASE_TYPES_XML,
            BASE_SPAWNS_XML
        ),
        Err(BetaConfigError::InvalidField {
            field: "antiCheatRespawnCooldownSecs",
            ..
        })
    ));
}

#[cfg(windows)]
#[test]
fn rejects_non_utf8_os_arguments_without_panicking() {
    use std::ffi::OsString;
    use std::os::windows::ffi::OsStringExt;

    let bad = OsString::from_wide(&[0xD800]);
    assert!(matches!(
        DedicatedCliArgs::parse_os([bad]),
        Err(CliError::NonUtf8Argument { index: 0 })
    ));
}

#[test]
fn exposes_ops_config_with_defaults_overrides_bounds_and_stock_cfg_compat() {
    let default_ops = OpsConfig::default();
    assert_eq!(default_ops.metrics_bind, DEFAULT_METRICS_BIND);
    assert_eq!(default_ops.metrics_bind, "127.0.0.1");
    assert_eq!(default_ops.metrics_port, None);
    assert_eq!(default_ops.persistence_backups, DEFAULT_PERSISTENCE_BACKUPS);
    assert_eq!(default_ops.persistence_backups, 5);
    assert_eq!(default_ops.max_ping, DEFAULT_MAX_PING);
    assert_eq!(default_ops.max_ping, 0);
    assert_eq!(MAX_PERSISTENCE_BACKUPS, 32);

    // Stock serverDZ.cfg compatibility (all standard retail directives, no ops keys).
    let stock_server_cfg = r#"
hostname = "Songs Test Server";
password = "";
passwordAdmin = "";
description = "";
enableWhitelist = 0;
maxPlayers = 1;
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
serverNightTimeAcceleration = 1;
serverTimePersistent = 0;
guaranteedUpdates = 1;
loginQueueConcurrentPlayers = 5;
loginQueueMaxPlayers = 500;
instanceId = 1;
storageAutoFix = 1;
class Missions {
    class DayZ {
        template = "dayzOffline.chernarusplus";
    };
};
"#;

    let stock_merged = DedicatedServerConfig::from_raw_texts(
        stock_server_cfg,
        DedicatedCliArgs::default(),
        "mpmissions",
        BASE_TYPES_XML,
        BASE_SPAWNS_XML,
    )
    .expect("stock serverDZ.cfg should load with default OpsConfig");
    assert_eq!(stock_merged.ops(), &default_ops);
    assert_eq!(stock_merged.ops_config(), &default_ops);
    assert_eq!(stock_merged.metrics_bind(), "127.0.0.1");
    assert_eq!(stock_merged.metrics_port(), None);
    assert_eq!(stock_merged.persistence_backups(), 5);
    assert_eq!(stock_merged.max_ping(), 0);

    // Explicit overrides + boundary values (0 and 32 backups).
    let overridden_cfg = format!(
        "{BASE_SERVER_CFG}\n\
         metricsBind = \"0.0.0.0\";\n\
         metricsPort = 29480;\n\
         persistenceBackups = 32;\n\
         maxPing = 250;\n"
    );
    let overridden = DedicatedServerConfig::from_raw_texts(
        &overridden_cfg,
        DedicatedCliArgs::default(),
        "mpmissions",
        BASE_TYPES_XML,
        BASE_SPAWNS_XML,
    )
    .expect("valid OpsConfig overrides should parse");
    assert_eq!(overridden.metrics_bind(), "0.0.0.0");
    assert_eq!(overridden.metrics_port(), Some(29480));
    assert_eq!(overridden.persistence_backups(), 32);
    assert_eq!(overridden.max_ping(), 250);

    let disabled_backups_cfg = format!("{BASE_SERVER_CFG}\npersistenceBackups = 0;\n");
    let disabled_backups = DedicatedServerConfig::from_raw_texts(
        &disabled_backups_cfg,
        DedicatedCliArgs::default(),
        "mpmissions",
        BASE_TYPES_XML,
        BASE_SPAWNS_XML,
    )
    .expect("persistenceBackups = 0 should disable rotation cleanly");
    assert_eq!(disabled_backups.persistence_backups(), 0);

    // Builder override path.
    let updated = disabled_backups
        .with_ops_config(OpsConfig {
            metrics_bind: "10.0.0.5".to_owned(),
            metrics_port: Some(9100),
            persistence_backups: 3,
            max_ping: 180,
        })
        .expect("with_ops_config should accept valid OpsConfig");
    assert_eq!(updated.metrics_bind(), "10.0.0.5");
    assert_eq!(updated.metrics_port(), Some(9100));
    assert_eq!(updated.persistence_backups(), 3);
    assert_eq!(updated.max_ping(), 180);

    // Invalid bounds and types must fail closed.
    let bad_cases = [
        ("persistenceBackups = 33;", "persistenceBackups"),
        ("persistenceBackups = -1;", "persistenceBackups"),
        ("persistenceBackups = \"5\";", "persistenceBackups"),
        ("metricsBind = \"not-an-ip\";", "metricsBind"),
        ("metricsBind = \"::1\";", "metricsBind"),
        ("metricsBind = \"\";", "metricsBind"),
        ("metricsBind = 127;", "metricsBind"),
        ("metricsPort = 0;", "metricsPort"),
        ("metricsPort = 65536;", "metricsPort"),
        ("metricsPort = -1;", "metricsPort"),
        ("metricsPort = \"29480\";", "metricsPort"),
        ("maxPing = -1;", "maxPing"),
        ("maxPing = \"200\";", "maxPing"),
    ];
    for (line, expected_field) in bad_cases {
        let bad_cfg = format!("{BASE_SERVER_CFG}\n{line}\n");
        let err = DedicatedServerConfig::from_raw_texts(
            &bad_cfg,
            DedicatedCliArgs::default(),
            "mpmissions",
            BASE_TYPES_XML,
            BASE_SPAWNS_XML,
        )
        .unwrap_err();
        assert!(
            matches!(err, BetaConfigError::InvalidField { field, .. } if field == expected_field),
            "expected InvalidField({expected_field}) for `{line}`, got {err:?}"
        );
    }

    assert!(matches!(
        updated.clone().with_ops_config(OpsConfig {
            metrics_port: Some(0),
            ..OpsConfig::default()
        }),
        Err(BetaConfigError::InvalidField {
            field: "metricsPort",
            ..
        })
    ));
    assert!(matches!(
        updated.clone().with_ops_config(OpsConfig {
            metrics_bind: "256.0.0.1".to_owned(),
            ..OpsConfig::default()
        }),
        Err(BetaConfigError::InvalidField {
            field: "metricsBind",
            ..
        })
    ));
    assert!(matches!(
        updated.with_ops_config(OpsConfig {
            persistence_backups: 33,
            ..OpsConfig::default()
        }),
        Err(BetaConfigError::InvalidField {
            field: "persistenceBackups",
            ..
        })
    ));
}

#[test]
fn mission_economy_loads_declared_files_and_merges_partial_overrides_in_order() {
    let tmp = TempDirGuard::new("mission_economy");
    let root = tmp.path();
    let dir = root.join("mpmissions/dayzOffline.chernarusplus");
    fs::create_dir_all(dir.join("db")).unwrap();
    fs::create_dir_all(dir.join("extra")).unwrap();
    fs::write(
        root.join("serverDZ.cfg"),
        format!("{BASE_SERVER_CFG}\nenableCfgGameplayFile = 1;"),
    )
    .unwrap();
    let write = |file: &str, text: &str| fs::write(dir.join(file), text).unwrap();
    write("db/types.xml", BASE_TYPES_XML);
    write("cfgplayerspawnpoints.xml", BASE_SPAWNS_XML);
    write(
        "cfglimitsdefinition.xml",
        r#"<lists><categories><category name="tools"/></categories></lists>"#,
    );
    write(
        "cfglimitsdefinitionuser.xml",
        r#"<user_lists><usageflags><user name="Aid"><usage name="Medic"/><usage name="Town"/></user></usageflags></user_lists>"#,
    );
    write(
        "cfgenvironment.xml",
        r#"<env><territories><file path="extra/cat_territories.xml"/></territories></env>"#,
    );
    write(
        "extra/cat_territories.xml",
        r#"<territory-type><territory color="1"><zone name="Rest" smin="0" smax="1" dmin="0" dmax="1" x="1" z="2" r="3"/></territory></territory-type>"#,
    );
    write(
        "db/globals.xml",
        r#"<variables><var name="LootDamageMin" type="1" value="0"/><var name="LootDamageMax" type="1" value="0.6"/></variables>"#,
    );
    write(
        "cfgspawnabletypes.xml",
        r#"<spawnabletypes><type name="Bag"><damage min="0.1" max="0.5"/><hoarder/><cargo><item name="Apple" chance="1"/></cargo><attachments preset="Kit"/></type></spawnabletypes>"#,
    );
    write(
        "db/events.xml",
        r#"<events><event name="StaticTrain">
        <nominal>2</nominal><min>1</min><max>3</max><lifetime>600</lifetime><restock>30</restock>
        <saferadius>10</saferadius><distanceradius>20</distanceradius><cleanupradius>25</cleanupradius>
        <flags deletable="1" init_random="0" remove_damaged="0"/><position>fixed</position><limit>child</limit><active>1</active>
        <children><child type="Box" min="1" max="2" lootmin="1" lootmax="3"/></children>
    </event></events>"#,
    );
    write(
        "cfgeventspawns.xml",
        r#"<eventposdef><event name="StaticTrain"><zone r="5"/><pos x="1" y="10" z="2" group="Freight" a="90"/></event></eventposdef>"#,
    );
    write(
        "cfgeventgroups.xml",
        r#"<eventgroupdef><group name="Freight"><child x="2" z="1" type="Box" deloot="1" lootmin="1" lootmax="2"/></group></eventgroupdef>"#,
    );
    write(
        "cfgEffectArea.json",
        r#"{"Areas":[{"AreaName":"Fog","Data":{"Pos":[12,0,15],"Radius":45}}],"SafePositions":[[0,10]]}"#,
    );
    write(
        "cfgundergroundtriggers.json",
        r#"{"Triggers":[{"Position":[12,0,15],"Size":[10,6,4],"Orientation":[90,0,0]}]}"#,
    );
    write(
        "cfggameplay.json",
        r#"{"version":1,"WorldsData":{"environmentMinTemps":[1,2,3,4,5,6,7,8,9,10,11,12],"environmentMaxTemps":[11,12,13,14,15,16,17,18,19,20,21,22]}}"#,
    );
    write(
        "cfgeconomycore.xml",
        r#"<economycore><ce folder="extra">
        <file name="types.xml" type="types"/><file name="events.xml" type="events"/>
        <file name="late.xml" type="events"/><file name="items.xml" type="spawnabletypes"/>
        <file name="globals.xml" type="globals"/>
    </ce></economycore>"#,
    );
    write(
        "extra/types.xml",
        r#"<types><type name="BandageDressing"><usage user="Aid"/><flags deloot="1"/></type></types>"#,
    );
    write(
        "extra/events.xml",
        r#"<events><event name="StaticTrain"><lifetime>20</lifetime><flags init_random="1"/><children><child type="Box" lootmax="5"/></children></event></events>"#,
    );
    write(
        "extra/late.xml",
        r#"<events><event name="StaticTrain"><lifetime>60</lifetime></event></events>"#,
    );
    write(
        "extra/items.xml",
        r#"<spawnabletypes><type name="Bag"><damage max="0.4"/><cargo/></type></spawnabletypes>"#,
    );
    write(
        "extra/globals.xml",
        r#"<variables><var name="LootDamageMin" value="0.25"/></variables>"#,
    );
    let load = || DedicatedServerConfig::load_from_server_root(root, DedicatedCliArgs::default());
    let cfg = load().unwrap();
    let ce = cfg.mission_economy();
    assert_eq!(ce.global("LootDamageMin", 0.), 0.25);
    assert_eq!(ce.limits["category"], ["tools"]);
    assert_eq!(ce.sites["StaticTrain"][0].y, Some(10.));
    assert!(ce.groups["Freight"][0].deloot);
    assert_eq!(ce.areas[0].radius, 45.);
    assert!(ce.underground[0].contains([12., 0., 19.]));
    assert!(!ce.underground[0].contains([16., 0., 15.]));
    assert_eq!(ce.ambient_temp(3, 14.), Some(13.));
    assert_eq!(cfg.wildlife_territories()[0].0, "cat");
    let ty = cfg.types_db().get("BandageDressing").unwrap();
    assert_eq!(ty.usages, ["Medic", "Town"]);
    assert!(ty.flags.deloot && ty.flags.count_in_map);
    let bag = cfg.spawnable_types().get("Bag").unwrap();
    assert!(bag.hoarder && bag.cargo.is_empty());
    assert_eq!(bag.attachments[0].preset.as_deref(), Some("Kit"));
    assert_eq!((bag.damage_min, bag.damage_max), (Some(0.1), Some(0.4)));
    let train = cfg.events_config().get("StaticTrain").unwrap();
    assert!(train.flags.deletable && train.flags.init_random);
    assert_eq!((train.lifetime, train.restock), (60, 30));
    assert_eq!(
        (train.children[0].loot_min, train.children[0].loot_max),
        (1, 5)
    );

    for (path, bad) in [
        (
            "cfgenvironment.xml",
            r#"<env><territories><file path="..\escape.xml"/></territories></env>"#,
        ),
        (
            "cfgeventspawns.xml",
            r#"<eventposdef><event name="Bad"><pos x="NaN" z="1"/></event></eventposdef>"#,
        ),
        (
            "extra/items.xml",
            r#"<spawnabletypes><type name="Bag"><damage max="0.01"/></type></spawnabletypes>"#,
        ),
        (
            "extra/late.xml",
            r#"<events><event name="Unknown"><active>1</active></event></events>"#,
        ),
        (
            "cfgEffectArea.json",
            r#"{"Areas":[{"Data":{"Radius":-1}}]}"#,
        ),
        (
            "cfgundergroundtriggers.json",
            r#"{"Triggers":[{"Size":[1,0,1],"Position":[0,0,0]}]}"#,
        ),
        (
            "cfggameplay.json",
            r#"{"WorldsData":{"environmentMinTemps":[0]}}"#,
        ),
    ] {
        let original = fs::read_to_string(dir.join(path)).unwrap();
        write(path, bad);
        assert!(load().is_err(), "{path}");
        write(path, &original);
    }
}
