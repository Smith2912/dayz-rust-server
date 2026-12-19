//! Merged dedicated-server runtime configuration (`serverDZ.cfg` + CLI + mission XMLs).

use crate::admin_lists::{
    AccessControlLists, AdminConfigError, BeServerConfig, VppPermissionsConfig,
};
use crate::cli_compat::{
    CliError, DedicatedCliArgs, MAX_MAX_PLAYERS, MIN_MAX_PLAYERS, validate_cli_path,
};
use crate::mission_economy::MissionEconomy;
use crate::economy_core::{CeFileType, EconomyCoreConfig, EconomyCoreXmlError};
use crate::events_xml::{EventsConfig, EventsXmlError};
use crate::messages_xml::{MessagesConfig, MessagesXmlError};
use crate::server_cfg::{
    CfgValue, ServerCfgError, ServerCfgValidationError, ServerDzConfig,
};
use crate::spawn_points::{PlayerSpawnPointsConfig, SpawnConfigError};
use crate::spawnable_types::{
    RandomPresetsConfig, SpawnableTypesConfig, SpawnableTypesXmlError,
};
use crate::territories_xml::{TerritoriesConfig, TerritoryXmlError};
use crate::types_xml::{
    TypesDatabase, TypesValidationError, TypesValidationOrParseError, TypesXmlError,
};
use crate::weather_xml::{WeatherConfig, WeatherXmlError};
use dayz_pbo::verify::SignatureVerificationLevel;
use std::fmt;
use std::fs::{self, File};
use std::io::{self, Read};
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::{Component, Path, PathBuf};

pub const DEFAULT_GAME_PORT: u16 = 2302;
pub const DEFAULT_QUERY_PORT: u16 = 27016;
pub const DEFAULT_DIAGNOSTIC_GAME_PORT: u16 = 29402;
pub const DEFAULT_DIAGNOSTIC_QUERY_PORT: u16 = 29416;
pub const DEFAULT_ANTI_CHEAT_MAX_REACH_METERS: f32 = 4.5;
pub const DEFAULT_ANTI_CHEAT_MAX_SPEED_SLACK: f32 = 1.25;
pub const DEFAULT_ANTI_CHEAT_KICK_THRESHOLD: u32 = 25;
pub const DEFAULT_ANTI_CHEAT_MAX_MELEE_RANGE_M: f32 = 3.5;
pub const DEFAULT_ANTI_CHEAT_MAX_FIREARM_RANGE_M: f32 = 1200.0;
pub const DEFAULT_ANTI_CHEAT_MIN_SHOT_INTERVAL_MS: u32 = 45;
pub const DEFAULT_ANTI_CHEAT_ENABLE_LOS_CHECK: bool = true;
pub const DEFAULT_ANTI_CHEAT_RESPAWN_COOLDOWN_SECS: f32 = 5.0;
pub const DEFAULT_METRICS_BIND: &str = "127.0.0.1";
pub const DEFAULT_PERSISTENCE_BACKUPS: usize = 5;
pub const MAX_PERSISTENCE_BACKUPS: usize = 32;
pub const DEFAULT_MAX_PING: u32 = 0;

const MAX_CFG_FILE_BYTES: usize = 4 * 1024 * 1024;
const MAX_TYPES_XML_BYTES: usize = 32 * 1024 * 1024;
const MAX_SPAWN_XML_BYTES: usize = 4 * 1024 * 1024;
const MAX_WEATHER_XML_BYTES: usize = 1024 * 1024;
const MAX_EVENTS_XML_BYTES: usize = 8 * 1024 * 1024;
const MAX_TERRITORY_XML_BYTES: usize = 4 * 1024 * 1024;

/// Alias for parsed `serverDZ.cfg` configuration.
pub type ServerCfg = ServerDzConfig;
pub type ServerConfig = ServerDzConfig;

/// Operational runtime settings with optional `serverDZ.cfg` overrides.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpsConfig {
    pub metrics_bind: String,
    pub metrics_port: Option<u16>,
    pub persistence_backups: usize,
    pub max_ping: u32,
}

impl Default for OpsConfig {
    fn default() -> Self {
        Self {
            metrics_bind: DEFAULT_METRICS_BIND.to_owned(),
            metrics_port: None,
            persistence_backups: DEFAULT_PERSISTENCE_BACKUPS,
            max_ping: DEFAULT_MAX_PING,
        }
    }
}

impl OpsConfig {
    /// Extract optional operational overrides (`metricsBind`, `metricsPort`,
    /// `persistenceBackups`, `maxPing`) from parsed `serverDZ.cfg`.
    pub fn from_server_cfg(cfg: &ServerDzConfig) -> Result<Self, BetaConfigError> {
        let mut out = Self::default();

        if let Some(v) = cfg.root.values.get("metricsBind") {
            out.metrics_bind = match v {
                CfgValue::String(s) => s.clone(),
                _ => {
                    return Err(BetaConfigError::InvalidField {
                        field: "metricsBind",
                        message: "must be an IPv4 string".to_owned(),
                    });
                }
            };
        }

        if let Some(v) = cfg.root.values.get("metricsPort") {
            out.metrics_port = match v {
                CfgValue::Int(i) if *i >= 0 && *i <= i64::from(u16::MAX) => Some(*i as u16),
                _ => {
                    return Err(BetaConfigError::InvalidField {
                        field: "metricsPort",
                        message: "must be an integer in 1..=65535".to_owned(),
                    });
                }
            };
        }

        if let Some(v) = cfg.root.values.get("persistenceBackups") {
            out.persistence_backups = match v {
                CfgValue::Int(i) if *i >= 0 => {
                    usize::try_from(*i).map_err(|_| BetaConfigError::InvalidField {
                        field: "persistenceBackups",
                        message: format!("must be an integer in 0..={MAX_PERSISTENCE_BACKUPS}"),
                    })?
                }
                _ => {
                    return Err(BetaConfigError::InvalidField {
                        field: "persistenceBackups",
                        message: format!("must be an integer in 0..={MAX_PERSISTENCE_BACKUPS}"),
                    });
                }
            };
        }

        if let Some(v) = cfg.root.values.get("maxPing") {
            out.max_ping = parse_cfg_u32("maxPing", v)?;
        }

        out.validate()?;
        Ok(out)
    }

    /// Validate operational bounds fail-closed.
    pub fn validate(&self) -> Result<(), BetaConfigError> {
        if self.metrics_bind.parse::<Ipv4Addr>().is_err() {
            return Err(BetaConfigError::InvalidField {
                field: "metricsBind",
                message: format!("'{}' must be a valid IPv4 address", self.metrics_bind),
            });
        }
        if self.metrics_port == Some(0) {
            return Err(BetaConfigError::InvalidField {
                field: "metricsPort",
                message: "must be nonzero when set".to_owned(),
            });
        }
        if self.persistence_backups > MAX_PERSISTENCE_BACKUPS {
            return Err(BetaConfigError::InvalidField {
                field: "persistenceBackups",
                message: format!(
                    "{} must be in 0..={MAX_PERSISTENCE_BACKUPS}",
                    self.persistence_backups
                ),
            });
        }
        Ok(())
    }
}

/// Server-authoritative anti-cheat thresholds with optional `serverDZ.cfg` overrides.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AntiCheatConfig {
    pub enabled: bool,
    pub max_reach_meters: f32,
    pub max_speed_slack: f32,
    pub kick_threshold: u32,
    pub max_melee_range_m: f32,
    pub max_firearm_range_m: f32,
    pub min_shot_interval_ms: u32,
    pub enable_los_check: bool,
    pub respawn_cooldown_secs: f32,
}

impl Default for AntiCheatConfig {
    fn default() -> Self {
        Self {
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
    }
}

impl AntiCheatConfig {
    /// Extract optional anti-cheat overrides from parsed `serverDZ.cfg` (`antiCheat*` or `class AntiCheat`).
    pub fn from_server_cfg(cfg: &ServerDzConfig) -> Result<Self, BetaConfigError> {
        let mut out = Self::default();
        let ac_class = cfg.root.classes.get("AntiCheat");

        let lookup = |top_key: &str, class_key: &str| -> Option<&CfgValue> {
            cfg.root
                .values
                .get(top_key)
                .or_else(|| ac_class.and_then(|c| c.values.get(class_key)))
        };

        if let Some(v) = lookup("antiCheatEnabled", "enabled") {
            out.enabled = parse_cfg_bool("antiCheatEnabled", v)?;
        }
        if let Some(v) = lookup("antiCheatMaxReachMeters", "maxReachMeters") {
            out.max_reach_meters = parse_cfg_f32("antiCheatMaxReachMeters", v)?;
        }
        if let Some(v) = lookup("antiCheatMaxSpeedSlack", "maxSpeedSlack") {
            out.max_speed_slack = parse_cfg_f32("antiCheatMaxSpeedSlack", v)?;
        }
        if let Some(v) = lookup("antiCheatKickThreshold", "kickThreshold") {
            out.kick_threshold = parse_cfg_u32("antiCheatKickThreshold", v)?;
        }
        if let Some(v) = lookup("antiCheatMaxMeleeRangeM", "maxMeleeRangeM") {
            out.max_melee_range_m = parse_cfg_f32("antiCheatMaxMeleeRangeM", v)?;
        }
        if let Some(v) = lookup("antiCheatMaxFirearmRangeM", "maxFirearmRangeM") {
            out.max_firearm_range_m = parse_cfg_f32("antiCheatMaxFirearmRangeM", v)?;
        }
        if let Some(v) = lookup("antiCheatMinShotIntervalMs", "minShotIntervalMs") {
            out.min_shot_interval_ms = parse_cfg_u32("antiCheatMinShotIntervalMs", v)?;
        }
        if let Some(v) = lookup("antiCheatEnableLosCheck", "enableLosCheck") {
            out.enable_los_check = parse_cfg_bool("antiCheatEnableLosCheck", v)?;
        }
        if let Some(v) = lookup("antiCheatRespawnCooldownSecs", "respawnCooldownSecs") {
            out.respawn_cooldown_secs = parse_cfg_f32("antiCheatRespawnCooldownSecs", v)?;
        }

        out.validate()?;
        Ok(out)
    }

    /// Return a copy with all numeric bounds clamped to safe retail server limits.
    pub fn clamped(mut self) -> Self {
        self.max_reach_meters = sanitize_f32(
            self.max_reach_meters,
            0.5,
            20.0,
            DEFAULT_ANTI_CHEAT_MAX_REACH_METERS,
        );
        self.max_speed_slack = sanitize_f32(
            self.max_speed_slack,
            1.0,
            5.0,
            DEFAULT_ANTI_CHEAT_MAX_SPEED_SLACK,
        );
        self.kick_threshold = self.kick_threshold.max(1);
        self.max_melee_range_m = sanitize_f32(
            self.max_melee_range_m,
            0.5,
            10.0,
            DEFAULT_ANTI_CHEAT_MAX_MELEE_RANGE_M,
        );
        self.max_firearm_range_m = sanitize_f32(
            self.max_firearm_range_m,
            10.0,
            5000.0,
            DEFAULT_ANTI_CHEAT_MAX_FIREARM_RANGE_M,
        );
        self.min_shot_interval_ms = self.min_shot_interval_ms.clamp(10, 2000);
        self.respawn_cooldown_secs = sanitize_f32(
            self.respawn_cooldown_secs,
            0.0,
            300.0,
            DEFAULT_ANTI_CHEAT_RESPAWN_COOLDOWN_SECS,
        );
        self
    }

    /// Validate all anti-cheat thresholds fail-closed.
    pub fn validate(&self) -> Result<(), BetaConfigError> {
        check_f32_range("antiCheatMaxReachMeters", self.max_reach_meters, 0.5, 20.0)?;
        check_f32_range("antiCheatMaxSpeedSlack", self.max_speed_slack, 1.0, 5.0)?;
        if self.kick_threshold == 0 {
            return Err(BetaConfigError::InvalidField {
                field: "antiCheatKickThreshold",
                message: "must be >= 1".to_owned(),
            });
        }
        check_f32_range("antiCheatMaxMeleeRangeM", self.max_melee_range_m, 0.5, 10.0)?;
        check_f32_range(
            "antiCheatMaxFirearmRangeM",
            self.max_firearm_range_m,
            10.0,
            5000.0,
        )?;
        if !(10..=2000).contains(&self.min_shot_interval_ms) {
            return Err(BetaConfigError::InvalidField {
                field: "antiCheatMinShotIntervalMs",
                message: format!("{} must be in 10..=2000", self.min_shot_interval_ms),
            });
        }
        check_f32_range(
            "antiCheatRespawnCooldownSecs",
            self.respawn_cooldown_secs,
            0.0,
            300.0,
        )?;
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BetaConfigError {
    Cli(CliError),
    ServerCfgParse(ServerCfgError),
    ServerCfgValidation(Vec<ServerCfgValidationError>),
    TypesXmlParse(TypesXmlError),
    TypesXmlValidation(Vec<TypesValidationError>),
    SpawnPoints(SpawnConfigError),
    Weather(WeatherXmlError),
    Events(EventsXmlError),
    Territories(TerritoryXmlError),
    Messages(MessagesXmlError),
    Admin(AdminConfigError),
    EconomyCore(EconomyCoreXmlError),
    SpawnableTypes(SpawnableTypesXmlError),
    MissingConfigPath,
    InvalidField {
        field: &'static str,
        message: String,
    },
    Io {
        path: PathBuf,
        message: String,
    },
}

impl fmt::Display for BetaConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Cli(e) => write!(f, "CLI error: {e}"),
            Self::ServerCfgParse(e) => write!(f, "serverDZ.cfg parse error: {e}"),
            Self::ServerCfgValidation(errs) => {
                write!(f, "serverDZ.cfg validation failed ({} error(s))", errs.len())?;
                if let Some(first) = errs.first() {
                    write!(f, ": {first}")?;
                }
                Ok(())
            }
            Self::TypesXmlParse(e) => write!(f, "types.xml parse error: {e}"),
            Self::TypesXmlValidation(errs) => {
                write!(f, "types.xml validation failed ({} error(s))", errs.len())?;
                if let Some(first) = errs.first() {
                    write!(f, ": {first}")?;
                }
                Ok(())
            }
            Self::SpawnPoints(e) => write!(f, "cfgplayerspawnpoints.xml error: {e}"),
            Self::Weather(e) => write!(f, "cfgweather.xml error: {e}"),
            Self::Events(e) => write!(f, "events.xml error: {e}"),
            Self::Territories(e) => write!(f, "territories.xml error: {e}"),
            Self::Messages(e) => write!(f, "messages.xml error: {e}"),
            Self::Admin(e) => write!(f, "admin config/list error: {e}"),
            Self::EconomyCore(e) => write!(f, "cfgeconomycore.xml error: {e}"),
            Self::SpawnableTypes(e) => write!(f, "cfgspawnabletypes.xml error: {e}"),
            Self::MissingConfigPath => {
                f.write_str("missing -config=<path> CLI argument for serverDZ.cfg")
            }
            Self::InvalidField { field, message } => write!(f, "{field}: {message}"),
            Self::Io { path, message } => write!(f, "I/O error at '{}': {message}", path.display()),
        }
    }
}

impl std::error::Error for BetaConfigError {}

impl From<CliError> for BetaConfigError {
    fn from(value: CliError) -> Self {
        Self::Cli(value)
    }
}

impl From<ServerCfgError> for BetaConfigError {
    fn from(value: ServerCfgError) -> Self {
        Self::ServerCfgParse(value)
    }
}

impl From<TypesXmlError> for BetaConfigError {
    fn from(value: TypesXmlError) -> Self {
        Self::TypesXmlParse(value)
    }
}

impl From<TypesValidationOrParseError> for BetaConfigError {
    fn from(value: TypesValidationOrParseError) -> Self {
        match value {
            TypesValidationOrParseError::Parse(e) => Self::TypesXmlParse(e),
            TypesValidationOrParseError::Validation(errs) => Self::TypesXmlValidation(errs),
        }
    }
}

impl From<SpawnConfigError> for BetaConfigError {
    fn from(value: SpawnConfigError) -> Self {
        Self::SpawnPoints(value)
    }
}

impl From<WeatherXmlError> for BetaConfigError {
    fn from(value: WeatherXmlError) -> Self {
        Self::Weather(value)
    }
}

impl From<EventsXmlError> for BetaConfigError {
    fn from(value: EventsXmlError) -> Self {
        Self::Events(value)
    }
}

impl From<TerritoryXmlError> for BetaConfigError {
    fn from(value: TerritoryXmlError) -> Self {
        Self::Territories(value)
    }
}

impl From<MessagesXmlError> for BetaConfigError {
    fn from(value: MessagesXmlError) -> Self {
        Self::Messages(value)
    }
}

impl From<AdminConfigError> for BetaConfigError {
    fn from(value: AdminConfigError) -> Self {
        Self::Admin(value)
    }
}

impl From<EconomyCoreXmlError> for BetaConfigError {
    fn from(value: EconomyCoreXmlError) -> Self {
        Self::EconomyCore(value)
    }
}

impl From<SpawnableTypesXmlError> for BetaConfigError {
    fn from(value: SpawnableTypesXmlError) -> Self {
        Self::SpawnableTypes(value)
    }
}

/// Validated, merged dedicated server configuration for beta `dayz-server` execution.
#[derive(Debug, Clone, PartialEq)]
pub struct DedicatedServerConfig {
    server_cfg: ServerDzConfig,
    cli: DedicatedCliArgs,
    mpmissions_dir: PathBuf,
    mission_dir: PathBuf,
    persistence_dir: PathBuf,
    game_port: u16,
    query_port: u16,
    bind_ip: IpAddr,
    types_db: TypesDatabase,
    spawn_points: PlayerSpawnPointsConfig,
    weather_config: WeatherConfig,
    events_config: EventsConfig,
    zombie_territories: TerritoriesConfig,
    wildlife_territories: Vec<(String, TerritoriesConfig)>,
    messages_config: MessagesConfig,
    messages_path: Option<PathBuf>,
    be_server_config: BeServerConfig,
    be_config_path: Option<PathBuf>,
    access_control: AccessControlLists,
    ban_list_path: Option<PathBuf>,
    whitelist_path: Option<PathBuf>,
    anti_cheat: AntiCheatConfig,
    ops: OpsConfig,
    economy_core: EconomyCoreConfig,
    mission_economy: MissionEconomy,
    spawnable_types: SpawnableTypesConfig,
    vpp_permissions: VppPermissionsConfig,
}

impl DedicatedServerConfig {
    /// Merge already-parsed `ServerDzConfig`, `DedicatedCliArgs`, `mpmissions` directory,
    /// `TypesDatabase`, and `PlayerSpawnPointsConfig` with default `WeatherConfig`.
    pub fn from_sources(
        server_cfg: ServerDzConfig,
        cli: DedicatedCliArgs,
        mpmissions_dir: impl AsRef<Path>,
        types_db: TypesDatabase,
        spawn_points: PlayerSpawnPointsConfig,
    ) -> Result<Self, BetaConfigError> {
        Self::from_sources_with_weather(
            server_cfg,
            cli,
            mpmissions_dir,
            types_db,
            spawn_points,
            WeatherConfig::default(),
        )
    }

    /// Merge already-parsed `ServerDzConfig`, `DedicatedCliArgs`, `mpmissions` directory,
    /// `TypesDatabase`, `PlayerSpawnPointsConfig`, and `WeatherConfig` with fail-closed validation.
    pub fn from_sources_with_weather(
        server_cfg: ServerDzConfig,
        cli: DedicatedCliArgs,
        mpmissions_dir: impl AsRef<Path>,
        types_db: TypesDatabase,
        spawn_points: PlayerSpawnPointsConfig,
        weather_config: WeatherConfig,
    ) -> Result<Self, BetaConfigError> {
        cli.validate()?;

        let mpmissions_path = mpmissions_dir.as_ref().to_path_buf();
        validate_cli_path("mpmissions", &mpmissions_path)?;

        let mut merged_cfg = server_cfg;
        if let Some(max_players) = cli.max_players {
            merged_cfg.max_players = max_players;
        }
        merged_cfg
            .validate()
            .map_err(BetaConfigError::ServerCfgValidation)?;

        if !(MIN_MAX_PLAYERS..=MAX_MAX_PLAYERS).contains(&merged_cfg.max_players) {
            return Err(BetaConfigError::InvalidField {
                field: "maxPlayers",
                message: format!(
                    "{} is out of range ({MIN_MAX_PLAYERS}..={MAX_MAX_PLAYERS})",
                    merged_cfg.max_players
                ),
            });
        }

        let verify_signatures = cli
            .verify_signatures
            .unwrap_or(merged_cfg.verify_signatures);
        if verify_signatures > 2 {
            return Err(BetaConfigError::InvalidField {
                field: "verifySignatures",
                message: format!("{verify_signatures} must be 0, 1, or 2"),
            });
        }
        merged_cfg.verify_signatures = verify_signatures;

        let template = merged_cfg
            .mission_template
            .as_deref()
            .ok_or_else(|| BetaConfigError::InvalidField {
                field: "Missions.DayZ.template",
                message: "mission template must be configured".to_owned(),
            })?;
        let rel_template = validate_mission_template(template)?;
        let mission_dir = mpmissions_path.join(rel_template);

        types_db
            .validate()
            .map_err(BetaConfigError::TypesXmlValidation)?;
        spawn_points.validate()?;
        weather_config.validate()?;
        let anti_cheat = AntiCheatConfig::from_server_cfg(&merged_cfg)?;
        let ops = OpsConfig::from_server_cfg(&merged_cfg)?;

        let game_port = cli.port.unwrap_or(DEFAULT_GAME_PORT);
        if game_port == 0 {
            return Err(BetaConfigError::InvalidField {
                field: "game_port",
                message: "must be nonzero".to_owned(),
            });
        }
        let query_port = resolve_query_port(&merged_cfg, game_port)?;
        let bind_ip = cli.bind_ip.unwrap_or(IpAddr::V4(Ipv4Addr::LOCALHOST));

        let persistence_dir = if let Some(dir) = &cli.persistence_dir {
            dir.clone()
        } else if let Some(profiles) = &cli.profiles_dir {
            profiles.join(format!("storage_{}", merged_cfg.instance_id))
        } else {
            mission_dir.join(format!("storage_{}", merged_cfg.instance_id))
        };
        validate_cli_path("persistence_dir", &persistence_dir)?;

        let fallback_base = mpmissions_path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        let default_ban = fallback_base.join("ban.txt");
        let default_whitelist = fallback_base.join("whitelist.txt");

        Ok(Self {
            server_cfg: merged_cfg,
            cli,
            mpmissions_dir: mpmissions_path,
            mission_dir,
            persistence_dir,
            game_port,
            query_port,
            bind_ip,
            types_db,
            spawn_points,
            weather_config,
            events_config: EventsConfig::default(),
            zombie_territories: TerritoriesConfig::default(),
            wildlife_territories: Vec::new(),
            messages_config: MessagesConfig::default(),
            messages_path: None,
            be_server_config: BeServerConfig::default(),
            be_config_path: None,
            access_control: AccessControlLists::default(),
            ban_list_path: Some(default_ban),
            whitelist_path: Some(default_whitelist),
            anti_cheat,
            ops,
            economy_core: EconomyCoreConfig::default(),
            mission_economy: MissionEconomy::default(),
            spawnable_types: SpawnableTypesConfig::default(),
            vpp_permissions: VppPermissionsConfig::default(),
        })
    }

    /// Attach validated `EconomyCoreConfig` and `VppPermissionsConfig` onto this [`DedicatedServerConfig`].
    pub fn with_economy_and_vpp(
        mut self,
        economy_core: EconomyCoreConfig,
        vpp_permissions: VppPermissionsConfig,
    ) -> Result<Self, BetaConfigError> {
        economy_core.validate()?;
        self.economy_core = economy_core;
        self.vpp_permissions = vpp_permissions;
        Ok(self)
    }

    /// Override and validate [`AntiCheatConfig`] on this [`DedicatedServerConfig`].
    pub fn with_anti_cheat(
        mut self,
        anti_cheat: AntiCheatConfig,
    ) -> Result<Self, BetaConfigError> {
        anti_cheat.validate()?;
        self.anti_cheat = anti_cheat;
        Ok(self)
    }

    /// Override and validate [`OpsConfig`] on this [`DedicatedServerConfig`].
    pub fn with_ops_config(mut self, ops: OpsConfig) -> Result<Self, BetaConfigError> {
        ops.validate()?;
        self.ops = ops;
        Ok(self)
    }

    /// Attach validated `MessagesConfig`, `BeServerConfig`, `AccessControlLists`, and paths.
    #[allow(clippy::too_many_arguments)]
    pub fn with_ops_configs(
        mut self,
        messages_config: MessagesConfig,
        messages_path: Option<PathBuf>,
        be_server_config: BeServerConfig,
        be_config_path: Option<PathBuf>,
        access_control: AccessControlLists,
        ban_list_path: Option<PathBuf>,
        whitelist_path: Option<PathBuf>,
    ) -> Result<Self, BetaConfigError> {
        messages_config.validate()?;
        self.messages_config = messages_config;
        self.messages_path = messages_path;
        self.be_server_config = be_server_config;
        self.be_config_path = be_config_path;
        self.access_control = access_control;
        self.ban_list_path = ban_list_path;
        self.whitelist_path = whitelist_path;
        Ok(self)
    }

    /// Attach validated `EventsConfig`, zombie `TerritoriesConfig`, and named wildlife
    /// `TerritoriesConfig` entries onto an existing [`DedicatedServerConfig`].
    pub fn with_events_and_territories(
        mut self,
        events_config: EventsConfig,
        zombie_territories: TerritoriesConfig,
        wildlife_territories: Vec<(String, TerritoriesConfig)>,
    ) -> Result<Self, BetaConfigError> {
        events_config.validate()?;
        zombie_territories.validate()?;
        for (_, t) in &wildlife_territories {
            t.validate()?;
        }
        self.events_config = events_config;
        self.zombie_territories = zombie_territories;
        self.wildlife_territories = wildlife_territories;
        Ok(self)
    }

    /// Parse raw `serverDZ.cfg`, `types.xml`, and `cfgplayerspawnpoints.xml` texts and merge
    /// them with CLI overrides and `mpmissions_dir` (defaulting `WeatherConfig`).
    pub fn from_raw_texts(
        server_cfg_text: &str,
        cli: DedicatedCliArgs,
        mpmissions_dir: impl AsRef<Path>,
        types_xml_text: &str,
        spawn_points_xml_text: &str,
    ) -> Result<Self, BetaConfigError> {
        Self::from_raw_texts_with_weather(
            server_cfg_text,
            cli,
            mpmissions_dir,
            types_xml_text,
            spawn_points_xml_text,
            None,
        )
    }

    /// Parse raw `serverDZ.cfg`, `types.xml`, `cfgplayerspawnpoints.xml`, and optional
    /// `cfgweather.xml` texts and merge them with CLI overrides and `mpmissions_dir`.
    pub fn from_raw_texts_with_weather(
        server_cfg_text: &str,
        cli: DedicatedCliArgs,
        mpmissions_dir: impl AsRef<Path>,
        types_xml_text: &str,
        spawn_points_xml_text: &str,
        weather_xml_text: Option<&str>,
    ) -> Result<Self, BetaConfigError> {
        let server_cfg = ServerDzConfig::parse(server_cfg_text)?;
        let types_db = TypesDatabase::parse_and_validate(types_xml_text)?;
        let spawn_points = PlayerSpawnPointsConfig::parse(spawn_points_xml_text)?;
        let weather_config = match weather_xml_text {
            Some(text) => WeatherConfig::parse(text)?,
            None => WeatherConfig::default(),
        };
        Self::from_sources_with_weather(
            server_cfg,
            cli,
            mpmissions_dir,
            types_db,
            spawn_points,
            weather_config,
        )
    }

    /// Load `serverDZ.cfg` (from `cli.config_path`), mission `types.xml`, and
    /// `cfgplayerspawnpoints.xml` under `mpmissions_dir/<template>` from disk.
    pub fn load_with_mpmissions(
        cli: DedicatedCliArgs,
        mpmissions_dir: impl AsRef<Path>,
    ) -> Result<Self, BetaConfigError> {
        cli.validate()?;
        let cfg_path = cli
            .config_path
            .clone()
            .ok_or(BetaConfigError::MissingConfigPath)?;
        Self::load_with_paths(&cfg_path, mpmissions_dir.as_ref(), cli)
    }

    /// Load configuration from a server root directory: uses `cli.config_path` if specified or
    /// `<server_root>/serverDZ.cfg`, and `<server_root>/mpmissions` for mission configs.
    pub fn load_from_server_root(
        server_root: impl AsRef<Path>,
        cli: DedicatedCliArgs,
    ) -> Result<Self, BetaConfigError> {
        cli.validate()?;
        let root = server_root.as_ref();
        validate_cli_path("server_root", root)?;
        let cfg_path = cli
            .config_path
            .clone()
            .unwrap_or_else(|| root.join("serverDZ.cfg"));
        let mpmissions_dir = root.join("mpmissions");
        Self::load_with_paths(&cfg_path, &mpmissions_dir, cli)
    }

    fn load_with_paths(
        cfg_path: &Path,
        mpmissions_dir: &Path,
        cli: DedicatedCliArgs,
    ) -> Result<Self, BetaConfigError> {
        validate_cli_path("-config", cfg_path)?;
        validate_cli_path("mpmissions", mpmissions_dir)?;
        if !mpmissions_dir.is_dir() {
            return Err(BetaConfigError::Io {
                path: mpmissions_dir.to_path_buf(),
                message: "mpmissions path is not an existing directory".to_owned(),
            });
        }

        let cfg_text = read_bounded_utf8(cfg_path, MAX_CFG_FILE_BYTES)?;
        let server_cfg = ServerDzConfig::parse(&cfg_text)?;
        let template = server_cfg
            .mission_template
            .as_deref()
            .ok_or_else(|| BetaConfigError::InvalidField {
                field: "Missions.DayZ.template",
                message: "mission template must be configured".to_owned(),
            })?;
        let rel_template = validate_mission_template(template)?;
        let mission_dir = mpmissions_dir.join(rel_template);
        if !mission_dir.is_dir() {
            return Err(BetaConfigError::Io {
                path: mission_dir,
                message: "mission directory does not exist".to_owned(),
            });
        }

        let types_db_path = mission_dir.join("db").join("types.xml");
        let types_xml_text = match read_bounded_utf8(&types_db_path, MAX_TYPES_XML_BYTES) {
            Ok(text) => text,
            Err(BetaConfigError::Io { .. }) if !types_db_path.exists() => {
                let flat_path = mission_dir.join("types.xml");
                read_bounded_utf8(&flat_path, MAX_TYPES_XML_BYTES)?
            }
            Err(err) => return Err(err),
        };

        let spawn_path = mission_dir.join("cfgplayerspawnpoints.xml");
        let spawn_xml_text = read_bounded_utf8(&spawn_path, MAX_SPAWN_XML_BYTES)?;

        let weather_path = mission_dir.join("cfgweather.xml");
        let weather_xml_text = if weather_path.exists() {
            Some(read_bounded_utf8(&weather_path, MAX_WEATHER_XML_BYTES)?)
        } else {
            None
        };

        let events_path = mission_dir.join("db").join("events.xml");
        let events_config = if events_path.exists() {
            let events_text = read_bounded_utf8(&events_path, MAX_EVENTS_XML_BYTES)?;
            EventsConfig::parse_and_validate(&events_text)?
        } else {
            EventsConfig::default()
        };

        let economy_core_path = mission_dir.join("cfgeconomycore.xml");
        let economy_core = if economy_core_path.is_file() {
            EconomyCoreConfig::from_file(&economy_core_path)?
        } else {
            EconomyCoreConfig::default()
        };

        let enabled = server_cfg
            .root
            .values
            .get("enableCfgGameplayFile")
            .map(|v| parse_cfg_bool("enableCfgGameplayFile", v))
            .transpose()?
            .unwrap_or(false);
        let mission_economy = MissionEconomy::load(&mission_dir, &economy_core, enabled)?;
        let mut zombie_territories = TerritoriesConfig::default();
        let mut wildlife_territories = Vec::new();
        let env_dir = mission_dir.join("env");
        if env_dir.is_dir() || !mission_economy.territory_files.is_empty() {
            let mut entries = Vec::new();
            if !mission_economy.territory_files.is_empty() {
                for rel in &mission_economy.territory_files {
                    let name = rel.file_name().unwrap().to_string_lossy().into_owned();
                    entries.push((name, mission_dir.join(rel)));
                }
            } else {
                for item in fs::read_dir(&env_dir).map_err(|e| io_err(&env_dir, e))? {
                    let entry = item.map_err(|e| io_err(&env_dir, e))?;
                    let path = entry.path();
                    if let Some(name) = path.file_name().and_then(|n| n.to_str())
                        && name.ends_with("_territories.xml")
                        && path.is_file()
                    {
                        entries.push((name.to_owned(), path));
                    }
                }
            }
            entries.sort_by(|a, b| a.0.cmp(&b.0));

            for (file_name, path) in entries {
                let xml_text = read_bounded_utf8(&path, MAX_TERRITORY_XML_BYTES)?;
                let parsed = TerritoriesConfig::parse_and_validate(&xml_text)?;
                if file_name == "zombie_territories.xml" {
                    zombie_territories = parsed;
                } else {
                    let key = file_name
                        .strip_suffix("_territories.xml")
                        .unwrap_or(&file_name)
                        .to_owned();
                    wildlife_territories.push((key, parsed));
                }
            }
        }

        let profile_messages = cli
            .profiles_dir
            .as_deref()
            .map(|p| p.join("messages.xml"))
            .filter(|p| p.is_file());
        let messages_candidate = profile_messages.unwrap_or_else(|| mission_dir.join("db").join("messages.xml"));
        let (messages_config, messages_path) = if messages_candidate.is_file() {
            (
                MessagesConfig::from_file(&messages_candidate)?,
                Some(messages_candidate),
            )
        } else {
            (MessagesConfig::default(), None)
        };

        let cfg_dir = cfg_path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        let root_dir = mpmissions_dir
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(cfg_dir);

        let be_config_path = discover_beserver_cfg(cli.profiles_dir.as_deref(), cfg_dir, root_dir);
        let be_server_config = match be_config_path.as_deref() {
            Some(p) => BeServerConfig::from_file(p)?,
            None => BeServerConfig::default(),
        };

        let ban_list_path = discover_ops_list_path("ban.txt", cli.profiles_dir.as_deref(), cfg_dir, root_dir);
        let whitelist_path =
            discover_ops_list_path("whitelist.txt", cli.profiles_dir.as_deref(), cfg_dir, root_dir);
        let access_control =
            AccessControlLists::from_files(Some(ban_list_path.clone()), Some(whitelist_path.clone()))?;

        let mut events_config = events_config;
        for rel_overlay in economy_core.files_of_type(CeFileType::Events) {
            let overlay_path = mission_dir.join(&rel_overlay);
            let overlay_text = read_bounded_utf8(&overlay_path, MAX_EVENTS_XML_BYTES)?;
            events_config.merge_partial_xml(&overlay_text)?;
        }

        let spawnable_path = mission_dir.join("cfgspawnabletypes.xml");
        let mut spawnable_types = if spawnable_path.is_file() {
            let text = read_bounded_utf8(&spawnable_path, MAX_TYPES_XML_BYTES)?;
            SpawnableTypesConfig::parse_str(&text)?
        } else {
            SpawnableTypesConfig::default()
        };
        for rel_overlay in economy_core.files_of_type(CeFileType::SpawnableTypes) {
            let overlay_path = mission_dir.join(&rel_overlay);
            let overlay_text = read_bounded_utf8(&overlay_path, MAX_TYPES_XML_BYTES)?;
            spawnable_types.merge_partial_xml(&overlay_text)?;
        }
        let random_presets_path = mission_dir.join("cfgrandompresets.xml");
        if random_presets_path.is_file() {
            let presets_text = read_bounded_utf8(&random_presets_path, MAX_TYPES_XML_BYTES)?;
            let random_presets = RandomPresetsConfig::parse_str(&presets_text)?;
            spawnable_types.resolve_random_presets(&random_presets);
        }

        let mut types_db = TypesDatabase::parse_and_validate(&types_xml_text)?;
        for rel_overlay in economy_core.files_of_type(CeFileType::Types) {
            let overlay_path = mission_dir.join(&rel_overlay);
            let overlay_text = read_bounded_utf8(&overlay_path, MAX_TYPES_XML_BYTES)?;
            let partial_entries = TypesDatabase::parse_overlay(&overlay_text)?;
            types_db.merge_partial_overrides(&partial_entries);
        }
        types_db.expand_user_lists(&mission_economy);
        types_db
            .validate()
            .map_err(BetaConfigError::TypesXmlValidation)?;
        let spawn_points = PlayerSpawnPointsConfig::parse(&spawn_xml_text)?;
        let weather_config = match weather_xml_text.as_deref() {
            Some(text) => WeatherConfig::parse(text)?,
            None => WeatherConfig::default(),
        };

        let mut vpp_candidates: Vec<&Path> = Vec::with_capacity(4);
        if let Some(p) = cli.profiles_dir.as_deref() {
            vpp_candidates.push(p);
        }
        vpp_candidates.push(cfg_dir);
        if root_dir != cfg_dir {
            vpp_candidates.push(root_dir);
        }
        let sc_dir = root_dir.join("SC");
        if sc_dir.is_dir() {
            vpp_candidates.push(&sc_dir);
        }
        let vpp_permissions = VppPermissionsConfig::discover_and_load(&vpp_candidates)?;

        let cfg = Self::from_sources_with_weather(
            server_cfg,
            cli,
            mpmissions_dir,
            types_db,
            spawn_points,
            weather_config,
        )?;
        let cfg = cfg.with_events_and_territories(
            events_config,
            zombie_territories,
            wildlife_territories,
        )?;
        let cfg = cfg.with_ops_configs(
            messages_config,
            messages_path,
            be_server_config,
            be_config_path,
            access_control,
            Some(ban_list_path),
            Some(whitelist_path),
        )?;
        let mut cfg = cfg.with_economy_and_vpp(economy_core, vpp_permissions)?;
        cfg.mission_economy = mission_economy;
        cfg.spawnable_types = spawnable_types;
        Ok(cfg)
    }

    pub fn hostname(&self) -> &str {
        &self.server_cfg.hostname
    }

    pub fn max_players(&self) -> u32 {
        self.server_cfg.max_players
    }

    pub fn passworded(&self) -> bool {
        !self.server_cfg.password.is_empty()
    }

    pub fn password(&self) -> &str {
        &self.server_cfg.password
    }

    pub fn game_port(&self) -> u16 {
        self.game_port
    }

    pub fn query_port(&self) -> u16 {
        self.query_port
    }

    pub fn bind_ip(&self) -> IpAddr {
        self.bind_ip
    }

    pub fn verify_signatures(&self) -> u32 {
        self.server_cfg.verify_signatures
    }

    pub fn verify_signatures_level(&self) -> SignatureVerificationLevel {
        match self.server_cfg.verify_signatures {
            0 => SignatureVerificationLevel::HashOnly,
            1 => SignatureVerificationLevel::AllowlistedBisign,
            _ => SignatureVerificationLevel::Strict,
        }
    }

    pub fn mission_dir(&self) -> &Path {
        &self.mission_dir
    }

    pub fn persistence_dir(&self) -> &Path {
        &self.persistence_dir
    }

    pub fn mpmissions_dir(&self) -> &Path {
        &self.mpmissions_dir
    }

    pub fn mission_template(&self) -> &str {
        self.server_cfg.mission_template.as_deref().unwrap_or("")
    }

    pub fn game_socket_addr(&self) -> SocketAddr {
        SocketAddr::new(self.bind_ip, self.game_port)
    }

    pub fn query_socket_addr(&self) -> SocketAddr {
        SocketAddr::new(self.bind_ip, self.query_port)
    }

    pub fn weather_config(&self) -> &WeatherConfig {
        &self.weather_config
    }

    pub fn events_config(&self) -> &EventsConfig {
        &self.events_config
    }

    pub fn zombie_territories(&self) -> &TerritoriesConfig {
        &self.zombie_territories
    }

    pub fn wildlife_territories(&self) -> &[(String, TerritoriesConfig)] {
        &self.wildlife_territories
    }

    pub fn enable_whitelist(&self) -> bool {
        self.server_cfg.enable_whitelist
    }

    pub fn messages_config(&self) -> &MessagesConfig {
        &self.messages_config
    }

    pub fn messages_path(&self) -> Option<&Path> {
        self.messages_path.as_deref()
    }

    pub fn be_server_config(&self) -> &BeServerConfig {
        &self.be_server_config
    }

    pub fn be_config_path(&self) -> Option<&Path> {
        self.be_config_path.as_deref()
    }

    pub fn access_control(&self) -> &AccessControlLists {
        &self.access_control
    }

    pub fn access_control_mut(&mut self) -> &mut AccessControlLists {
        &mut self.access_control
    }

    pub fn ban_list_path(&self) -> Option<&Path> {
        self.ban_list_path.as_deref()
    }

    pub fn whitelist_path(&self) -> Option<&Path> {
        self.whitelist_path.as_deref()
    }

    pub fn server_time(&self) -> &str {
        &self.server_cfg.server_time
    }

    pub fn server_time_acceleration(&self) -> f64 {
        self.server_cfg.server_time_acceleration
    }

    pub fn server_night_time_acceleration(&self) -> f64 {
        self.server_cfg.server_night_time_acceleration
    }

    pub fn server_time_persistent(&self) -> bool {
        self.server_cfg.server_time_persistent
    }

    pub fn lighting_config(&self) -> u32 {
        self.server_cfg.lighting_config
    }

    pub fn disable_von(&self) -> bool {
        self.server_cfg.disable_von
    }

    pub fn von_codec_quality(&self) -> u32 {
        self.server_cfg.von_codec_quality.min(30)
    }

    pub fn anti_cheat(&self) -> &AntiCheatConfig {
        &self.anti_cheat
    }

    pub fn max_melee_range_m(&self) -> f32 {
        self.anti_cheat.max_melee_range_m
    }

    pub fn max_firearm_range_m(&self) -> f32 {
        self.anti_cheat.max_firearm_range_m
    }

    pub fn min_shot_interval_ms(&self) -> u32 {
        self.anti_cheat.min_shot_interval_ms
    }

    pub fn enable_los_check(&self) -> bool {
        self.anti_cheat.enable_los_check
    }

    pub fn respawn_cooldown_secs(&self) -> f32 {
        self.anti_cheat.respawn_cooldown_secs
    }

    pub fn ops(&self) -> &OpsConfig {
        &self.ops
    }

    pub fn ops_config(&self) -> &OpsConfig {
        &self.ops
    }

    pub fn metrics_bind(&self) -> &str {
        &self.ops.metrics_bind
    }

    pub fn metrics_port(&self) -> Option<u16> {
        self.ops.metrics_port
    }

    pub fn persistence_backups(&self) -> usize {
        self.ops.persistence_backups
    }

    pub fn max_ping(&self) -> u32 {
        self.ops.max_ping
    }

    pub fn economy_core(&self) -> &EconomyCoreConfig {
        &self.economy_core
    }

    pub fn mission_economy(&self) -> &MissionEconomy {
        &self.mission_economy
    }

    pub fn spawnable_types(&self) -> &SpawnableTypesConfig {
        &self.spawnable_types
    }

    pub fn vpp_permissions(&self) -> &VppPermissionsConfig {
        &self.vpp_permissions
    }

    pub fn vpp_superadmins(&self) -> &[String] {
        self.vpp_permissions.super_admins()
    }

    pub fn is_vpp_superadmin(&self, id: &str) -> bool {
        self.vpp_permissions.is_super_admin(id)
    }

    pub fn instance_id(&self) -> u32 {
        self.server_cfg.instance_id
    }

    pub fn steam_auth(&self) -> bool {
        self.cli.steam_auth
    }

    pub fn duration_seconds(&self) -> Option<u64> {
        self.cli.duration_seconds
    }

    pub fn limit_fps(&self) -> Option<u32> {
        self.cli.limit_fps
    }

    pub fn mods(&self) -> &[String] {
        &self.cli.mods
    }

    pub fn server_mods(&self) -> &[String] {
        &self.cli.server_mods
    }

    pub fn profiles_dir(&self) -> Option<&Path> {
        self.cli.profiles_dir.as_deref()
    }

    pub fn config_path(&self) -> Option<&Path> {
        self.cli.config_path.as_deref()
    }

    pub fn do_logs(&self) -> bool {
        self.cli.do_logs
    }

    pub fn admin_log(&self) -> bool {
        self.cli.admin_log
    }

    pub fn net_log(&self) -> bool {
        self.cli.net_log
    }

    pub fn freeze_check(&self) -> bool {
        self.cli.freeze_check
    }

    pub fn no_file_patching(&self) -> bool {
        self.cli.no_file_patching
    }

    pub fn server_cfg(&self) -> &ServerDzConfig {
        &self.server_cfg
    }

    pub fn cli(&self) -> &DedicatedCliArgs {
        &self.cli
    }

    pub fn types_db(&self) -> &TypesDatabase {
        &self.types_db
    }

    pub fn spawn_points(&self) -> &PlayerSpawnPointsConfig {
        &self.spawn_points
    }
}

fn validate_mission_template(template: &str) -> Result<&Path, BetaConfigError> {
    if template.trim().is_empty() {
        return Err(BetaConfigError::InvalidField {
            field: "Missions.DayZ.template",
            message: "mission template must not be empty".to_owned(),
        });
    }
    if template.chars().any(char::is_control) {
        return Err(BetaConfigError::InvalidField {
            field: "Missions.DayZ.template",
            message: "mission template contains control characters".to_owned(),
        });
    }
    let path = Path::new(template);
    if path.is_absolute() {
        return Err(BetaConfigError::InvalidField {
            field: "Missions.DayZ.template",
            message: "mission template must be a relative path".to_owned(),
        });
    }
    let mut has_normal = false;
    for comp in path.components() {
        match comp {
            Component::Normal(_) => has_normal = true,
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(BetaConfigError::InvalidField {
                    field: "Missions.DayZ.template",
                    message: "mission template must not escape mpmissions directory".to_owned(),
                });
            }
        }
    }
    if !has_normal {
        return Err(BetaConfigError::InvalidField {
            field: "Missions.DayZ.template",
            message: "mission template must name a directory".to_owned(),
        });
    }
    Ok(path)
}

fn resolve_query_port(cfg: &ServerDzConfig, game_port: u16) -> Result<u16, BetaConfigError> {
    if let Some(val) = cfg.root.values.get("steamQueryPort") {
        let port = match val {
            CfgValue::Int(i) if *i >= 1 && *i <= i64::from(u16::MAX) => *i as u16,
            _ => {
                return Err(BetaConfigError::InvalidField {
                    field: "steamQueryPort",
                    message: "must be an integer in 1..=65535".to_owned(),
                });
            }
        };
        if port == game_port {
            return Err(BetaConfigError::InvalidField {
                field: "steamQueryPort",
                message: format!("query port ({port}) must differ from game port ({game_port})"),
            });
        }
        return Ok(port);
    }

    let derived = if game_port == DEFAULT_DIAGNOSTIC_GAME_PORT {
        DEFAULT_DIAGNOSTIC_QUERY_PORT
    } else if game_port != DEFAULT_QUERY_PORT {
        DEFAULT_QUERY_PORT
    } else {
        27017
    };
    Ok(derived)
}

fn parse_cfg_bool(field: &'static str, v: &CfgValue) -> Result<bool, BetaConfigError> {
    match v {
        CfgValue::Int(0) => Ok(false),
        CfgValue::Int(1) => Ok(true),
        _ => Err(BetaConfigError::InvalidField {
            field,
            message: "must be 0 or 1".to_owned(),
        }),
    }
}

fn parse_cfg_u32(field: &'static str, v: &CfgValue) -> Result<u32, BetaConfigError> {
    match v {
        CfgValue::Int(i) if *i >= 0 && *i <= i64::from(u32::MAX) => Ok(*i as u32),
        _ => Err(BetaConfigError::InvalidField {
            field,
            message: "must be a non-negative integer".to_owned(),
        }),
    }
}

fn check_f32_range(
    field: &'static str,
    val: f32,
    min: f32,
    max: f32,
) -> Result<(), BetaConfigError> {
    if !val.is_finite() || !(min..=max).contains(&val) {
        return Err(BetaConfigError::InvalidField {
            field,
            message: format!("{val} must be in {min}..={max}"),
        });
    }
    Ok(())
}

fn sanitize_f32(val: f32, min: f32, max: f32, default: f32) -> f32 {
    if val.is_finite() {
        val.clamp(min, max)
    } else {
        default
    }
}

fn parse_cfg_f32(field: &'static str, v: &CfgValue) -> Result<f32, BetaConfigError> {
    let val = match v {
        CfgValue::Float(f) => *f as f32,
        CfgValue::Int(i) => *i as f32,
        _ => {
            return Err(BetaConfigError::InvalidField {
                field,
                message: "must be a finite number".to_owned(),
            });
        }
    };
    if !val.is_finite() {
        return Err(BetaConfigError::InvalidField {
            field,
            message: "must be finite".to_owned(),
        });
    }
    Ok(val)
}

pub(crate) fn read_bounded_utf8(path: &Path, max_bytes: usize) -> Result<String, BetaConfigError> {
    let file = File::open(path).map_err(|e| io_err(path, e))?;
    let mut buf = Vec::new();
    let mut limited = file.take((max_bytes as u64).saturating_add(1));
    limited
        .read_to_end(&mut buf)
        .map_err(|e| io_err(path, e))?;
    if buf.len() > max_bytes {
        return Err(BetaConfigError::Io {
            path: path.to_path_buf(),
            message: format!("file exceeds maximum size ({max_bytes} bytes)"),
        });
    }
    String::from_utf8(buf).map_err(|_| BetaConfigError::Io {
        path: path.to_path_buf(),
        message: "file is not valid UTF-8".to_owned(),
    })
}

fn discover_beserver_cfg(
    profiles_dir: Option<&Path>,
    cfg_dir: &Path,
    root_dir: &Path,
) -> Option<PathBuf> {
    let mut candidates = Vec::with_capacity(6);
    if let Some(profiles) = profiles_dir {
        candidates.push(profiles.join("BattlEye").join("BEServer_x64.cfg"));
        candidates.push(profiles.join("BEServer_x64.cfg"));
    }
    candidates.push(cfg_dir.join("BattlEye").join("BEServer_x64.cfg"));
    candidates.push(cfg_dir.join("BEServer_x64.cfg"));
    if root_dir != cfg_dir {
        candidates.push(root_dir.join("BattlEye").join("BEServer_x64.cfg"));
        candidates.push(root_dir.join("BEServer_x64.cfg"));
    }
    candidates.into_iter().find(|p| p.is_file())
}

fn discover_ops_list_path(
    file_name: &str,
    profiles_dir: Option<&Path>,
    cfg_dir: &Path,
    root_dir: &Path,
) -> PathBuf {
    if let Some(profiles) = profiles_dir {
        let p = profiles.join(file_name);
        if p.is_file() {
            return p;
        }
    }
    let cfg_candidate = cfg_dir.join(file_name);
    if cfg_candidate.is_file() {
        return cfg_candidate;
    }
    if root_dir != cfg_dir {
        let r = root_dir.join(file_name);
        if r.is_file() {
            return r;
        }
    }
    cfg_candidate
}

fn io_err(path: &Path, err: io::Error) -> BetaConfigError {
    BetaConfigError::Io {
        path: path.to_path_buf(),
        message: err.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE_CFG: &str = r#"
        hostname = "Beta Test Server";
        password = "";
        maxPlayers = 60;
        verifySignatures = 2;
        instanceId = 1;
        class Missions {
            class DayZ {
                template = "dayzOffline.chernarusplus";
            };
        };
    "#;

    const SAMPLE_TYPES: &str = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
    <types>
        <type name="Apple">
            <nominal>10</nominal>
            <lifetime>3600</lifetime>
            <restock>0</restock>
            <min>5</min>
            <quantmin>-1</quantmin>
            <quantmax>-1</quantmax>
            <cost>100</cost>
            <flags count_in_cargo="0" count_in_hoarder="0" count_in_map="1" count_in_player="0" crafted="0" deloot="0"/>
        </type>
    </types>"#;

    const SAMPLE_SPAWNS: &str = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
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
                <group name="Coast">
                    <pos x="6063.0" z="1931.0" />
                </group>
            </generator_posbubbles>
        </fresh>
    </playerspawnpoints>"#;

    #[test]
    fn merges_server_cfg_and_cli_overrides_with_defaults() {
        let cli = DedicatedCliArgs::parse([
            "-port=29402",
            "--bind-ip=127.0.0.1",
            "--verify-signatures=0",
            "--max-players=42",
            "--steam-auth",
            "--duration-seconds=110",
            "-mod=@CF;@VPP",
        ])
        .unwrap();

        let cfg = DedicatedServerConfig::from_raw_texts(
            SAMPLE_CFG,
            cli,
            "mpmissions",
            SAMPLE_TYPES,
            SAMPLE_SPAWNS,
        )
        .unwrap();

        assert_eq!(cfg.hostname(), "Beta Test Server");
        assert_eq!(cfg.max_players(), 42);
        assert!(!cfg.passworded());
        assert_eq!(cfg.game_port(), 29402);
        assert_eq!(cfg.query_port(), 29416);
        assert_eq!(cfg.bind_ip(), "127.0.0.1".parse::<IpAddr>().unwrap());
        assert_eq!(cfg.verify_signatures(), 0);
        assert_eq!(
            cfg.verify_signatures_level(),
            SignatureVerificationLevel::HashOnly
        );
        assert_eq!(
            cfg.mission_dir(),
            Path::new("mpmissions").join("dayzOffline.chernarusplus")
        );
        assert_eq!(
            cfg.persistence_dir(),
            Path::new("mpmissions")
                .join("dayzOffline.chernarusplus")
                .join("storage_1")
        );
        assert!(cfg.steam_auth());
        assert_eq!(cfg.duration_seconds(), Some(110));
        assert_eq!(cfg.mods(), &["@CF", "@VPP"]);
    }

    #[test]
    fn respects_explicit_steam_query_port_and_rejects_collisions() {
        let with_query = format!("{SAMPLE_CFG}\nsteamQueryPort = 27099;\n");
        let cli = DedicatedCliArgs::parse(["-port=2302"]).unwrap();
        let cfg = DedicatedServerConfig::from_raw_texts(
            &with_query,
            cli,
            "mpmissions",
            SAMPLE_TYPES,
            SAMPLE_SPAWNS,
        )
        .unwrap();
        assert_eq!(cfg.game_port(), 2302);
        assert_eq!(cfg.query_port(), 27099);

        let colliding = format!("{SAMPLE_CFG}\nsteamQueryPort = 2302;\n");
        let cli2 = DedicatedCliArgs::parse(["-port=2302"]).unwrap();
        assert!(matches!(
            DedicatedServerConfig::from_raw_texts(
                &colliding,
                cli2,
                "mpmissions",
                SAMPLE_TYPES,
                SAMPLE_SPAWNS
            ),
            Err(BetaConfigError::InvalidField {
                field: "steamQueryPort",
                ..
            })
        ));
    }

    #[test]
    fn rejects_template_traversal_and_over_cap_max_players() {
        let traversal = SAMPLE_CFG.replace(
            "\"dayzOffline.chernarusplus\"",
            "\"../outside/mission\"",
        );
        assert!(matches!(
            DedicatedServerConfig::from_raw_texts(
                &traversal,
                DedicatedCliArgs::default(),
                "mpmissions",
                SAMPLE_TYPES,
                SAMPLE_SPAWNS
            ),
            Err(BetaConfigError::InvalidField {
                field: "Missions.DayZ.template",
                ..
            })
        ));

        let too_many = SAMPLE_CFG.replace("maxPlayers = 60;", "maxPlayers = 121;");
        assert!(matches!(
            DedicatedServerConfig::from_raw_texts(
                &too_many,
                DedicatedCliArgs::default(),
                "mpmissions",
                SAMPLE_TYPES,
                SAMPLE_SPAWNS
            ),
            Err(BetaConfigError::InvalidField {
                field: "maxPlayers",
                ..
            })
        ));
    }
}
