//! Bohemia-compatible dedicated server CLI parser with fail-closed validation.

use std::ffi::OsStr;
use std::fmt;
use std::net::IpAddr;
use std::path::{Path, PathBuf};

pub const MIN_PORT: u16 = 1;
pub const MAX_PORT: u16 = u16::MAX;
pub const MIN_MAX_PLAYERS: u32 = 1;
pub const MAX_MAX_PLAYERS: u32 = 120;
pub const MIN_LIMIT_FPS: u32 = 1;
pub const MAX_LIMIT_FPS: u32 = 1000;
pub const MIN_DURATION_SECONDS: u64 = 1;
pub const MAX_DURATION_SECONDS: u64 = 86_400;
pub const MAX_PATH_BYTES: usize = 4096;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CliError {
    NonUtf8Argument {
        index: usize,
    },
    MissingValue {
        flag: &'static str,
    },
    UnexpectedValue {
        flag: &'static str,
    },
    InvalidNumber {
        flag: &'static str,
        value: String,
    },
    OutOfRange {
        flag: &'static str,
        value: String,
        min: u64,
        max: u64,
    },
    InvalidIp {
        flag: &'static str,
        value: String,
    },
    InvalidPath {
        flag: &'static str,
        reason: &'static str,
    },
    InvalidModList {
        flag: &'static str,
        reason: &'static str,
    },
    UnknownArgument {
        arg: String,
    },
}

impl fmt::Display for CliError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NonUtf8Argument { index } => {
                write!(f, "argument at index {index} is not valid UTF-8")
            }
            Self::MissingValue { flag } => write!(f, "flag '{flag}' requires a value"),
            Self::UnexpectedValue { flag } => {
                write!(f, "boolean flag '{flag}' does not accept a value")
            }
            Self::InvalidNumber { flag, value } => {
                write!(f, "flag '{flag}' expected integer, got '{value}'")
            }
            Self::OutOfRange {
                flag,
                value,
                min,
                max,
            } => {
                write!(
                    f,
                    "flag '{flag}' value '{value}' is out of range ({min}..={max})"
                )
            }
            Self::InvalidIp { flag, value } => {
                write!(f, "flag '{flag}' expected valid IP address, got '{value}'")
            }
            Self::InvalidPath { flag, reason } => {
                write!(f, "flag '{flag}' has invalid path: {reason}")
            }
            Self::InvalidModList { flag, reason } => {
                write!(f, "flag '{flag}' has invalid mod list: {reason}")
            }
            Self::UnknownArgument { arg } => write!(f, "unrecognized CLI argument '{arg}'"),
        }
    }
}

impl std::error::Error for CliError {}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DedicatedCliArgs {
    pub config_path: Option<PathBuf>,
    pub port: Option<u16>,
    pub profiles_dir: Option<PathBuf>,
    pub do_logs: bool,
    pub admin_log: bool,
    pub net_log: bool,
    pub freeze_check: bool,
    pub mods: Vec<String>,
    pub server_mods: Vec<String>,
    pub limit_fps: Option<u32>,
    pub no_file_patching: bool,
    pub bind_ip: Option<IpAddr>,
    pub steam_auth: bool,
    pub verify_signatures: Option<u32>,
    pub max_players: Option<u32>,
    pub persistence_dir: Option<PathBuf>,
    pub duration_seconds: Option<u64>,
}

impl DedicatedCliArgs {
    /// Parse process command-line arguments (skipping `argv[0]`).
    pub fn parse_env() -> Result<Self, CliError> {
        let args: Vec<_> = std::env::args_os().skip(1).collect();
        Self::parse_os(args)
    }

    /// Parse an iterator of `OsStr` arguments (without executable name).
    pub fn parse_os<I, S>(args: I) -> Result<Self, CliError>
    where
        I: IntoIterator<Item = S>,
        S: AsRef<OsStr>,
    {
        let mut owned = Vec::new();
        for (index, item) in args.into_iter().enumerate() {
            let s = item
                .as_ref()
                .to_str()
                .ok_or(CliError::NonUtf8Argument { index })?;
            owned.push(s.to_owned());
        }
        Self::parse(owned)
    }

    /// Parse an iterator of UTF-8 arguments (without executable name).
    pub fn parse<I, S>(args: I) -> Result<Self, CliError>
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        let items: Vec<String> = args.into_iter().map(|s| s.as_ref().to_owned()).collect();
        let mut parsed = Self::default();
        let mut idx = 0usize;

        while idx < items.len() {
            let arg = items[idx].as_str();
            if let Some(handled) = parsed.try_parse_bool_flag(arg)?
                && handled
            {
                idx += 1;
                continue;
            }

            if let Some(val) = arg.strip_prefix("-config=") {
                validate_path_str("-config", val)?;
                parsed.config_path = Some(PathBuf::from(val));
            } else if let Some(val) = arg.strip_prefix("-port=") {
                parsed.port = Some(parse_bounded_u64(
                    "-port",
                    val,
                    u64::from(MIN_PORT),
                    u64::from(MAX_PORT),
                )? as u16);
            } else if let Some(val) = arg.strip_prefix("-profiles=") {
                validate_path_str("-profiles", val)?;
                parsed.profiles_dir = Some(PathBuf::from(val));
            } else if let Some(val) = arg.strip_prefix("-mod=") {
                let mut list = parse_mod_list("-mod", val)?;
                parsed.mods.append(&mut list);
            } else if let Some(val) = arg.strip_prefix("-serverMod=") {
                let mut list = parse_mod_list("-serverMod", val)?;
                parsed.server_mods.append(&mut list);
            } else if let Some(val) = arg.strip_prefix("-limitFPS=") {
                parsed.limit_fps = Some(parse_bounded_u64(
                    "-limitFPS",
                    val,
                    u64::from(MIN_LIMIT_FPS),
                    u64::from(MAX_LIMIT_FPS),
                )? as u32);
            } else if let Some((flag_name, val, consumed_next)) =
                extract_long_value_opt(&items, idx)?
            {
                match flag_name {
                    "--bind-ip" => {
                        if val.trim().is_empty() {
                            return Err(CliError::MissingValue { flag: "--bind-ip" });
                        }
                        let ip = val.parse::<IpAddr>().map_err(|_| CliError::InvalidIp {
                            flag: "--bind-ip",
                            value: val.to_owned(),
                        })?;
                        parsed.bind_ip = Some(ip);
                    }
                    "--verify-signatures" => {
                        parsed.verify_signatures =
                            Some(parse_bounded_u64("--verify-signatures", val, 0, 2)? as u32);
                    }
                    "--max-players" => {
                        parsed.max_players = Some(parse_bounded_u64(
                            "--max-players",
                            val,
                            u64::from(MIN_MAX_PLAYERS),
                            u64::from(MAX_MAX_PLAYERS),
                        )? as u32);
                    }
                    "--persistence-dir" => {
                        validate_path_str("--persistence-dir", val)?;
                        parsed.persistence_dir = Some(PathBuf::from(val));
                    }
                    "--duration-seconds" => {
                        parsed.duration_seconds = Some(parse_bounded_u64(
                            "--duration-seconds",
                            val,
                            MIN_DURATION_SECONDS,
                            MAX_DURATION_SECONDS,
                        )?);
                    }
                    _ => {
                        return Err(CliError::UnknownArgument {
                            arg: arg.to_owned(),
                        });
                    }
                }
                if consumed_next {
                    idx += 1;
                }
            } else if matches!(
                arg,
                "-config" | "-port" | "-profiles" | "-mod" | "-serverMod" | "-limitFPS"
            ) {
                return Err(CliError::MissingValue {
                    flag: match arg {
                        "-config" => "-config",
                        "-port" => "-port",
                        "-profiles" => "-profiles",
                        "-mod" => "-mod",
                        "-serverMod" => "-serverMod",
                        _ => "-limitFPS",
                    },
                });
            } else {
                return Err(CliError::UnknownArgument {
                    arg: arg.to_owned(),
                });
            }

            idx += 1;
        }

        parsed.validate()?;
        Ok(parsed)
    }

    fn try_parse_bool_flag(&mut self, arg: &str) -> Result<Option<bool>, CliError> {
        type BoolSetter = fn(&mut DedicatedCliArgs);
        let flags: [(&str, BoolSetter); 6] = [
            ("-dologs", |s| s.do_logs = true),
            ("-adminlog", |s| s.admin_log = true),
            ("-netlog", |s| s.net_log = true),
            ("-freezecheck", |s| s.freeze_check = true),
            ("-noFilePatching", |s| s.no_file_patching = true),
            ("--steam-auth", |s| s.steam_auth = true),
        ];

        for (name, setter) in flags {
            if arg == name {
                setter(self);
                return Ok(Some(true));
            }
            if let Some(rest) = arg.strip_prefix(name)
                && rest.starts_with('=')
            {
                return Err(CliError::UnexpectedValue { flag: name });
            }
        }
        Ok(None)
    }

    /// Re-validate all field bounds (useful when constructed or mutated directly).
    pub fn validate(&self) -> Result<(), CliError> {
        if let Some(path) = &self.config_path {
            validate_cli_path("-config", path)?;
        }
        if let Some(port) = self.port
            && port < MIN_PORT
        {
            return Err(CliError::OutOfRange {
                flag: "-port",
                value: port.to_string(),
                min: u64::from(MIN_PORT),
                max: u64::from(MAX_PORT),
            });
        }
        if let Some(dir) = &self.profiles_dir {
            validate_cli_path("-profiles", dir)?;
        }
        for m in &self.mods {
            validate_mod_entry("-mod", m)?;
        }
        for m in &self.server_mods {
            validate_mod_entry("-serverMod", m)?;
        }
        if let Some(fps) = self.limit_fps
            && !(MIN_LIMIT_FPS..=MAX_LIMIT_FPS).contains(&fps)
        {
            return Err(CliError::OutOfRange {
                flag: "-limitFPS",
                value: fps.to_string(),
                min: u64::from(MIN_LIMIT_FPS),
                max: u64::from(MAX_LIMIT_FPS),
            });
        }
        if let Some(vs) = self.verify_signatures
            && vs > 2
        {
            return Err(CliError::OutOfRange {
                flag: "--verify-signatures",
                value: vs.to_string(),
                min: 0,
                max: 2,
            });
        }
        if let Some(mp) = self.max_players
            && !(MIN_MAX_PLAYERS..=MAX_MAX_PLAYERS).contains(&mp)
        {
            return Err(CliError::OutOfRange {
                flag: "--max-players",
                value: mp.to_string(),
                min: u64::from(MIN_MAX_PLAYERS),
                max: u64::from(MAX_MAX_PLAYERS),
            });
        }
        if let Some(dir) = &self.persistence_dir {
            validate_cli_path("--persistence-dir", dir)?;
        }
        if let Some(dur) = self.duration_seconds
            && !(MIN_DURATION_SECONDS..=MAX_DURATION_SECONDS).contains(&dur)
        {
            return Err(CliError::OutOfRange {
                flag: "--duration-seconds",
                value: dur.to_string(),
                min: MIN_DURATION_SECONDS,
                max: MAX_DURATION_SECONDS,
            });
        }
        Ok(())
    }
}

fn extract_long_value_opt(
    items: &[String],
    idx: usize,
) -> Result<Option<(&'static str, &str, bool)>, CliError> {
    let arg = items[idx].as_str();
    let long_flags = [
        "--bind-ip",
        "--verify-signatures",
        "--max-players",
        "--persistence-dir",
        "--duration-seconds",
    ];

    for flag in long_flags {
        if let Some(val) = arg.strip_prefix(flag) {
            if let Some(eq_val) = val.strip_prefix('=') {
                return Ok(Some((flag, eq_val, false)));
            }
            if val.is_empty() {
                let next = items
                    .get(idx + 1)
                    .map(String::as_str)
                    .filter(|s| !s.starts_with('-'))
                    .ok_or(CliError::MissingValue { flag })?;
                return Ok(Some((flag, next, true)));
            }
        }
    }

    Ok(None)
}

fn parse_bounded_u64(
    flag: &'static str,
    raw: &str,
    min: u64,
    max: u64,
) -> Result<u64, CliError> {
    if raw.is_empty() {
        return Err(CliError::MissingValue { flag });
    }
    if !raw.bytes().all(|b| b.is_ascii_digit()) {
        return Err(CliError::InvalidNumber {
            flag,
            value: raw.to_owned(),
        });
    }
    let val = raw.parse::<u64>().map_err(|_| CliError::OutOfRange {
        flag,
        value: raw.to_owned(),
        min,
        max,
    })?;
    if val < min || val > max {
        return Err(CliError::OutOfRange {
            flag,
            value: raw.to_owned(),
            min,
            max,
        });
    }
    Ok(val)
}

fn parse_mod_list(flag: &'static str, raw: &str) -> Result<Vec<String>, CliError> {
    if raw.is_empty() {
        return Err(CliError::InvalidModList {
            flag,
            reason: "mod list must not be empty",
        });
    }
    let mut entries = Vec::new();
    for part in raw.split(';') {
        validate_mod_entry(flag, part)?;
        entries.push(part.to_owned());
    }
    Ok(entries)
}

fn validate_mod_entry(flag: &'static str, entry: &str) -> Result<(), CliError> {
    if entry.trim().is_empty() {
        return Err(CliError::InvalidModList {
            flag,
            reason: "mod entry must not be empty",
        });
    }
    if entry.len() > MAX_PATH_BYTES {
        return Err(CliError::InvalidModList {
            flag,
            reason: "mod entry exceeds maximum path length",
        });
    }
    if entry.chars().any(char::is_control) {
        return Err(CliError::InvalidModList {
            flag,
            reason: "mod entry contains control characters",
        });
    }
    Ok(())
}

pub fn validate_path_str(flag: &'static str, raw: &str) -> Result<(), CliError> {
    if raw.trim().is_empty() {
        return Err(CliError::InvalidPath {
            flag,
            reason: "path must not be empty",
        });
    }
    if raw.len() > MAX_PATH_BYTES {
        return Err(CliError::InvalidPath {
            flag,
            reason: "path exceeds maximum length",
        });
    }
    if raw.chars().any(char::is_control) {
        return Err(CliError::InvalidPath {
            flag,
            reason: "path contains control characters",
        });
    }
    Ok(())
}

pub fn validate_cli_path(flag: &'static str, path: &Path) -> Result<(), CliError> {
    let s = path.to_str().ok_or(CliError::InvalidPath {
        flag,
        reason: "path must be valid UTF-8",
    })?;
    validate_path_str(flag, s)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_all_bohemia_and_beta_flags() {
        let parsed = DedicatedCliArgs::parse([
            "-config=C:\\DayZ\\serverDZ.cfg",
            "-port=29402",
            "-profiles=C:\\DayZ\\profiles",
            "-dologs",
            "-adminlog",
            "-netlog",
            "-freezecheck",
            "-mod=@CF;@Dabs Framework",
            "-serverMod=@AdminTools;@ServerCore",
            "-limitFPS=200",
            "-noFilePatching",
            "--bind-ip=127.0.0.1",
            "--steam-auth",
            "--verify-signatures=2",
            "--max-players=60",
            "--persistence-dir=C:\\DayZ\\storage_1",
            "--duration-seconds=110",
        ])
        .unwrap();

        assert_eq!(
            parsed.config_path.as_deref(),
            Some(Path::new("C:\\DayZ\\serverDZ.cfg"))
        );
        assert_eq!(parsed.port, Some(29402));
        assert_eq!(
            parsed.profiles_dir.as_deref(),
            Some(Path::new("C:\\DayZ\\profiles"))
        );
        assert!(parsed.do_logs);
        assert!(parsed.admin_log);
        assert!(parsed.net_log);
        assert!(parsed.freeze_check);
        assert_eq!(parsed.mods, vec!["@CF", "@Dabs Framework"]);
        assert_eq!(parsed.server_mods, vec!["@AdminTools", "@ServerCore"]);
        assert_eq!(parsed.limit_fps, Some(200));
        assert!(parsed.no_file_patching);
        assert_eq!(parsed.bind_ip, Some("127.0.0.1".parse().unwrap()));
        assert!(parsed.steam_auth);
        assert_eq!(parsed.verify_signatures, Some(2));
        assert_eq!(parsed.max_players, Some(60));
        assert_eq!(
            parsed.persistence_dir.as_deref(),
            Some(Path::new("C:\\DayZ\\storage_1"))
        );
        assert_eq!(parsed.duration_seconds, Some(110));
    }

    #[test]
    fn accumulates_repeated_mod_flags_and_supports_spaced_long_flags() {
        let parsed = DedicatedCliArgs::parse([
            "-mod=a;b",
            "-mod=c",
            "--bind-ip",
            "::1",
            "--verify-signatures",
            "1",
            "--max-players",
            "120",
            "--duration-seconds",
            "1",
        ])
        .unwrap();

        assert_eq!(parsed.mods, vec!["a", "b", "c"]);
        assert_eq!(parsed.bind_ip, Some("::1".parse().unwrap()));
        assert_eq!(parsed.verify_signatures, Some(1));
        assert_eq!(parsed.max_players, Some(120));
        assert_eq!(parsed.duration_seconds, Some(1));
    }

    #[test]
    fn rejects_invalid_bounds_and_malformed_inputs() {
        assert!(matches!(
            DedicatedCliArgs::parse(["-port=0"]),
            Err(CliError::OutOfRange { flag: "-port", .. })
        ));
        assert!(matches!(
            DedicatedCliArgs::parse(["-port=65536"]),
            Err(CliError::OutOfRange { flag: "-port", .. })
        ));
        assert!(matches!(
            DedicatedCliArgs::parse(["-port=abc"]),
            Err(CliError::InvalidNumber { flag: "-port", .. })
        ));
        assert!(matches!(
            DedicatedCliArgs::parse(["--bind-ip=999.0.0.1"]),
            Err(CliError::InvalidIp { .. })
        ));
        assert!(matches!(
            DedicatedCliArgs::parse(["--bind-ip=127.0.0.1:2302"]),
            Err(CliError::InvalidIp { .. })
        ));
        assert!(matches!(
            DedicatedCliArgs::parse(["--max-players=0"]),
            Err(CliError::OutOfRange {
                flag: "--max-players",
                ..
            })
        ));
        assert!(matches!(
            DedicatedCliArgs::parse(["--max-players=121"]),
            Err(CliError::OutOfRange {
                flag: "--max-players",
                ..
            })
        ));
        assert!(matches!(
            DedicatedCliArgs::parse(["-limitFPS=0"]),
            Err(CliError::OutOfRange {
                flag: "-limitFPS",
                ..
            })
        ));
        assert!(matches!(
            DedicatedCliArgs::parse(["-limitFPS=1001"]),
            Err(CliError::OutOfRange {
                flag: "-limitFPS",
                ..
            })
        ));
        assert!(matches!(
            DedicatedCliArgs::parse(["--verify-signatures=3"]),
            Err(CliError::OutOfRange {
                flag: "--verify-signatures",
                ..
            })
        ));
        assert!(matches!(
            DedicatedCliArgs::parse(["--duration-seconds=0"]),
            Err(CliError::OutOfRange {
                flag: "--duration-seconds",
                ..
            })
        ));
        assert!(matches!(
            DedicatedCliArgs::parse(["--duration-seconds=86401"]),
            Err(CliError::OutOfRange {
                flag: "--duration-seconds",
                ..
            })
        ));
        assert!(matches!(
            DedicatedCliArgs::parse(["-mod="]),
            Err(CliError::InvalidModList { flag: "-mod", .. })
        ));
        assert!(matches!(
            DedicatedCliArgs::parse(["-mod=a;;b"]),
            Err(CliError::InvalidModList { flag: "-mod", .. })
        ));
        assert!(matches!(
            DedicatedCliArgs::parse(["-config=\0bad"]),
            Err(CliError::InvalidPath {
                flag: "-config",
                ..
            })
        ));
        assert!(matches!(
            DedicatedCliArgs::parse(["-dologs=1"]),
            Err(CliError::UnexpectedValue { flag: "-dologs" })
        ));
        assert!(matches!(
            DedicatedCliArgs::parse(["--unknown"]),
            Err(CliError::UnknownArgument { .. })
        ));
        assert!(matches!(
            DedicatedCliArgs::parse(["--bind-ip"]),
            Err(CliError::MissingValue { flag: "--bind-ip" })
        ));
    }
}
