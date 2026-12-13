use std::{
    ffi::OsString,
    net::{IpAddr, Ipv4Addr},
    path::PathBuf,
};

pub(super) const USAGE: &str = "usage: dayz-server --help | check <server-root> | observe <server-root> <seconds:1..300> <reviewed-query-info.bin> [new-private-report.jsonl] [--steam-auth] | export-json <storage-dir> <out-json> | import-json <in-json> <storage-dir> | import-vanilla <vanilla-storage-dir> <rust-storage-dir> | export-vanilla <rust-storage-dir> <vanilla-storage-dir> | run -config=<serverDZ.cfg> [-port=<1..65535>] [-profiles=<dir>] [-dologs] [-adminlog] [-netlog] [-freezecheck] [-mod=<a;b>] [-serverMod=<a;b>] [-limitFPS=<1..1000>] [-noFilePatching] [--bind-ip=<ipv4|ipv6>] [--query-port=<1..65535>] [--rcon-port=<1..65535>] [--rcon-password=<pwd>] [--metrics-port=<1..65535>] [--metrics-bind=<ipv4>] [--persistence-backups=<0..32>] [--steam-auth] [--steam-public] [--battleye-adapter=<absolute-library-path>] [--verify-signatures=<0|1|2>] [--max-players=<1..120>] [--synthetic-peers=<0..120>] [--persistence-dir=<dir>] [--world-size=<width>x<depth>] [--duration-seconds=<u64>] [server-root]\nobserve binds loopback UDP 29402/29416; requires a separately authorized runtime scenario and reviewed matching-build query fixture; admission_ready=false";

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct RunCliArgs {
    pub server_root: Option<PathBuf>,
    pub config: Option<PathBuf>,
    pub port: Option<u16>,
    pub query_port: Option<u16>,
    pub rcon_port: Option<u16>,
    pub rcon_password: Option<String>,
    pub profiles: Option<PathBuf>,
    pub bind_ip: IpAddr,
    pub steam_auth: bool,
    pub steam_public: bool,
    pub battleye_adapter: Option<PathBuf>,
    pub verify_signatures: Option<u8>,
    pub max_players: Option<u16>,
    pub synthetic_peers: u16,
    pub persistence_dir: Option<PathBuf>,
    pub persistence_backups: Option<usize>,
    pub metrics_bind: Option<Ipv4Addr>,
    pub metrics_port: Option<u16>,
    pub world_size: Option<(u32, u32)>,
    pub duration_seconds: Option<u64>,
    pub dologs: bool,
    pub adminlog: bool,
    pub netlog: bool,
    pub freezecheck: bool,
    pub no_file_patching: bool,
    pub limit_fps: Option<u32>,
    pub mods: Vec<String>,
    pub server_mods: Vec<String>,
}

impl Default for RunCliArgs {
    fn default() -> Self {
        Self {
            server_root: None,
            config: None,
            port: None,
            query_port: None,
            rcon_port: None,
            rcon_password: None,
            profiles: None,
            bind_ip: Ipv4Addr::LOCALHOST.into(),
            steam_auth: false,
            steam_public: false,
            battleye_adapter: None,
            verify_signatures: None,
            max_players: None,
            synthetic_peers: 0,
            persistence_dir: None,
            persistence_backups: None,
            metrics_bind: None,
            metrics_port: None,
            world_size: None,
            duration_seconds: None,
            dologs: false,
            adminlog: false,
            netlog: false,
            freezecheck: false,
            no_file_patching: false,
            limit_fps: None,
            mods: Vec::new(),
            server_mods: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Mode {
    Help,
    Check(PathBuf),
    Observe(PathBuf, u64, PathBuf, Option<PathBuf>, bool),
    ExportJson(PathBuf, PathBuf),
    ImportJson(PathBuf, PathBuf),
    ImportVanilla(PathBuf, PathBuf),
    ExportVanilla(PathBuf, PathBuf),
    Run(RunCliArgs),
}

pub(super) fn parse(args: &[OsString]) -> Result<Mode, String> {
    match args {
        [help] if help == "--help" => Ok(Mode::Help),
        [mode, root] if mode == "check" => Ok(Mode::Check(root.into())),
        [mode, root, seconds, query, rest @ ..] if mode == "observe" => {
            let seconds = seconds
                .to_str()
                .and_then(|v| v.parse::<u64>().ok())
                .filter(|v| (1..=300).contains(v))
                .ok_or_else(|| USAGE.to_owned())?;
            let (report, steam_auth) = match rest {
                [] => (None, false),
                [flag] if flag == "--steam-auth" => (None, true),
                [path] if !path.to_string_lossy().starts_with("--") => {
                    (Some(PathBuf::from(path)), false)
                }
                [path, flag]
                    if !path.to_string_lossy().starts_with("--") && flag == "--steam-auth" =>
                {
                    (Some(PathBuf::from(path)), true)
                }
                _ => return Err(USAGE.to_owned()),
            };
            Ok(Mode::Observe(
                root.into(),
                seconds,
                query.into(),
                report,
                steam_auth,
            ))
        }
        [mode, storage_dir, out_json] if mode == "export-json" => {
            if storage_dir.is_empty() || out_json.is_empty() {
                return Err(USAGE.to_owned());
            }
            Ok(Mode::ExportJson(storage_dir.into(), out_json.into()))
        }
        [mode, in_json, storage_dir] if mode == "import-json" => {
            if in_json.is_empty() || storage_dir.is_empty() {
                return Err(USAGE.to_owned());
            }
            Ok(Mode::ImportJson(in_json.into(), storage_dir.into()))
        }
        [mode, vanilla_storage_dir, rust_storage_dir] if mode == "import-vanilla" => {
            if vanilla_storage_dir.is_empty() || rust_storage_dir.is_empty() {
                return Err(USAGE.to_owned());
            }
            Ok(Mode::ImportVanilla(
                vanilla_storage_dir.into(),
                rust_storage_dir.into(),
            ))
        }
        [mode, rust_storage_dir, vanilla_storage_dir] if mode == "export-vanilla" => {
            if rust_storage_dir.is_empty() || vanilla_storage_dir.is_empty() {
                return Err(USAGE.to_owned());
            }
            Ok(Mode::ExportVanilla(
                rust_storage_dir.into(),
                vanilla_storage_dir.into(),
            ))
        }
        [mode, rest @ ..] if mode == "run" => parse_run(rest).map(Mode::Run),
        _ => Err(USAGE.to_owned()),
    }
}

fn parse_run(args: &[OsString]) -> Result<RunCliArgs, String> {
    let mut parsed = RunCliArgs::default();
    let mut args = args.iter();
    while let Some(raw) = args.next() {
        let s = raw
            .to_str()
            .ok_or_else(|| "run argument must be valid UTF-8".to_owned())?;
        if let Some(val) = s.strip_prefix("-config=") {
            if val.is_empty() {
                return Err("-config= must not be empty".to_owned());
            }
            parsed.config = Some(PathBuf::from(val));
        } else if let Some(val) = s.strip_prefix("-port=") {
            let port = val
                .parse::<u16>()
                .ok()
                .filter(|&p| p > 0)
                .ok_or_else(|| "invalid -port= value (expected 1..=65535)".to_owned())?;
            parsed.port = Some(port);
        } else if let Some(val) = s.strip_prefix("--query-port=") {
            let port = val
                .parse::<u16>()
                .ok()
                .filter(|&p| p > 0)
                .ok_or_else(|| "invalid --query-port= value (expected 1..=65535)".to_owned())?;
            parsed.query_port = Some(port);
        } else if let Some(val) = s.strip_prefix("--rcon-port=") {
            let port = val
                .parse::<u16>()
                .ok()
                .filter(|&p| p > 0)
                .ok_or_else(|| "invalid --rcon-port= value (expected 1..=65535)".to_owned())?;
            parsed.rcon_port = Some(port);
        } else if let Some(val) = s.strip_prefix("--rcon-password=") {
            if val.trim().is_empty() {
                return Err("--rcon-password= must not be empty or whitespace".to_owned());
            }
            parsed.rcon_password = Some(val.to_owned());
        } else if let Some(val) = s.strip_prefix("--metrics-port=") {
            let port = val
                .parse::<u16>()
                .ok()
                .filter(|&p| p > 0)
                .ok_or_else(|| "invalid --metrics-port= value (expected 1..=65535)".to_owned())?;
            parsed.metrics_port = Some(port);
        } else if let Some(val) = s.strip_prefix("--metrics-bind=") {
            let ip = val
                .parse::<Ipv4Addr>()
                .map_err(|_| "invalid --metrics-bind= IPv4 address".to_owned())?;
            parsed.metrics_bind = Some(ip);
        } else if let Some(val) = s.strip_prefix("--persistence-backups=") {
            let count = val
                .parse::<usize>()
                .ok()
                .filter(|&n| n <= 32)
                .ok_or_else(|| {
                    "invalid --persistence-backups= value (expected 0..=32)".to_owned()
                })?;
            parsed.persistence_backups = Some(count);
        } else if let Some(val) = s.strip_prefix("-profiles=") {
            if val.is_empty() {
                return Err("-profiles= must not be empty".to_owned());
            }
            parsed.profiles = Some(PathBuf::from(val));
        } else if let Some(val) = s.strip_prefix("--bind-ip=") {
            parsed.bind_ip = val
                .parse::<IpAddr>()
                .map_err(|_| "invalid --bind-ip= IPv4 or IPv6 address".to_owned())?;
        } else if s == "--steam-auth" {
            parsed.steam_auth = true;
        } else if s == "--steam-public" {
            parsed.steam_public = true;
        } else if let Some(val) = s.strip_prefix("--battleye-adapter=") {
            let path = PathBuf::from(val);
            if !path.is_absolute() || parsed.battleye_adapter.is_some() {
                return Err("expected one absolute --battleye-adapter path".into());
            }
            parsed.battleye_adapter = Some(path);
        } else if let Some(val) = s.strip_prefix("--verify-signatures=") {
            let mode = val
                .parse::<u8>()
                .ok()
                .filter(|&v| v <= 2)
                .ok_or_else(|| "invalid --verify-signatures= value (expected 0|1|2)".to_owned())?;
            parsed.verify_signatures = Some(mode);
        } else if let Some(val) = s.strip_prefix("--max-players=") {
            let max = val
                .parse::<u16>()
                .ok()
                .filter(|&v| (1..=120).contains(&v))
                .ok_or_else(|| "invalid --max-players= value (expected 1..=120)".to_owned())?;
            parsed.max_players = Some(max);
        } else if let Some(val) = s.strip_prefix("--synthetic-peers=") {
            let synth = val
                .parse::<u16>()
                .ok()
                .filter(|&v| v <= 120)
                .ok_or_else(|| {
                    "invalid --synthetic-peers= value (expected 0..=120)".to_owned()
                })?;
            parsed.synthetic_peers = synth;
        } else if let Some(val) = s.strip_prefix("--persistence-dir=") {
            if val.is_empty() {
                return Err("--persistence-dir= must not be empty".to_owned());
            }
            parsed.persistence_dir = Some(PathBuf::from(val));
        } else if let Some(val) = s.strip_prefix("--world-size=") {
            let error = "expected one --world-size=<width>x<depth> in positive whole meters";
            let (w, d) = val.split_once('x').ok_or(error)?;
            let meters = |s: &str| s.parse::<u32>().ok().filter(|v| *v > 0).ok_or(error);
            if parsed
                .world_size
                .replace((meters(w)?, meters(d)?))
                .is_some()
            {
                return Err(error.into());
            }
        } else if let Some(val) = s.strip_prefix("--duration-seconds=") {
            let secs = val
                .parse::<u64>()
                .ok()
                .filter(|&v| (1..=86_400).contains(&v))
                .ok_or_else(|| {
                    "invalid --duration-seconds= value (expected 1..=86400)".to_owned()
                })?;
            parsed.duration_seconds = Some(secs);
        } else if s == "-dologs" {
            parsed.dologs = true;
        } else if s == "-adminlog" {
            parsed.adminlog = true;
        } else if s == "-netlog" {
            parsed.netlog = true;
        } else if s == "-freezecheck" {
            parsed.freezecheck = true;
        } else if s == "-noFilePatching" {
            parsed.no_file_patching = true;
        } else if let Some(val) = s.strip_prefix("-limitFPS=") {
            let fps = val
                .parse::<u32>()
                .ok()
                .filter(|&v| (1..=1000).contains(&v))
                .ok_or_else(|| "invalid -limitFPS= value (expected 1..=1000)".to_owned())?;
            parsed.limit_fps = Some(fps);
        } else if s == "-mod" || s == "--mod" {
            let val = args
                .next()
                .ok_or_else(|| format!("{s} requires a value"))?;
            let val_s = val.to_string_lossy();
            parsed.mods.extend(
                val_s
                    .split(';')
                    .map(str::trim)
                    .filter(|item| !item.is_empty())
                    .map(str::to_owned),
            );
        } else if let Some(val) = s.strip_prefix("-mod=").or_else(|| s.strip_prefix("--mod=")) {
            parsed.mods.extend(
                val.split(';')
                    .map(str::trim)
                    .filter(|item| !item.is_empty())
                    .map(str::to_owned),
            );
        } else if s == "-serverMod" || s == "--server-mod" {
            let val = args
                .next()
                .ok_or_else(|| format!("{s} requires a value"))?;
            let val_s = val.to_string_lossy();
            parsed.server_mods.extend(
                val_s
                    .split(';')
                    .map(str::trim)
                    .filter(|item| !item.is_empty())
                    .map(str::to_owned),
            );
        } else if let Some(val) = s
            .strip_prefix("-serverMod=")
            .or_else(|| s.strip_prefix("--server-mod="))
        {
            parsed.server_mods.extend(
                val.split(';')
                    .map(str::trim)
                    .filter(|item| !item.is_empty())
                    .map(str::to_owned),
            );
        } else if let Some(val) = s.strip_prefix("--server-root=") {
            if val.is_empty() {
                return Err("--server-root= must not be empty".to_owned());
            }
            parsed.server_root = Some(PathBuf::from(val));
        } else if !s.starts_with('-') && parsed.server_root.is_none() {
            parsed.server_root = Some(PathBuf::from(s));
        } else {
            return Err(format!("unrecognized or duplicate run argument: {s}"));
        }
    }
    if parsed.config.is_none() && parsed.server_root.is_none() {
        return Err("run mode requires -config=<serverDZ.cfg> or <server-root>".to_owned());
    }
    if parsed.steam_public || parsed.battleye_adapter.is_some() {
        // Both the Steam shared socket API and the v1 adapter take IPv4 addresses.
        let IpAddr::V4(ip) = parsed.bind_ip else {
            return Err("public listing and BattlEye require an IPv4 bind".into());
        };
        if parsed.steam_public && (ip.is_loopback() || ip.is_multicast() || ip.is_broadcast()) {
            return Err("--steam-public requires a non-loopback unicast or wildcard bind".into());
        }
        if !parsed.steam_auth || parsed.synthetic_peers != 0 {
            return Err(
                "public listing and BattlEye require --steam-auth and no synthetic peers".into(),
            );
        }
        if parsed.verify_signatures.is_some_and(|level| level != 2) {
            return Err("public listing and BattlEye require --verify-signatures=2".into());
        }
    }
    Ok(parsed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bounds_require_one_positive_width_and_depth() {
        let parse = |value: &str| parse_run(&[".".into(), format!("--world-size={value}").into()]);
        assert_eq!(parse("24000x4096").unwrap().world_size, Some((24000, 4096)));
        for bad in ["0x1", "1x0", "inf", "1xNaN", "-2x3", "1x2x3"] {
            assert!(parse(bad).is_err());
        }
        assert!(
            parse_run(&[
                ".".into(),
                "--world-size=1x2".into(),
                "--world-size=3x4".into()
            ])
            .is_err()
        );
    }

    #[test]
    fn public_listing_is_explicit_and_requires_authenticated_real_players() {
        let parse_flags = |flags: &[&str]| {
            let mut args = vec![OsString::from("--server-root=.")];
            args.extend(flags.iter().map(OsString::from));
            parse_run(&args)
        };
        let mut flags = vec!["--steam-auth", "--bind-ip=0.0.0.0"];
        assert!(!parse_flags(&flags).unwrap().steam_public);
        flags.push("--steam-public");
        assert!(parse_flags(&flags).unwrap().steam_public);
        for bad in [
            "--synthetic-peers=1",
            "--verify-signatures=1",
            "--bind-ip=127.0.0.1",
            "--bind-ip=::",
        ] {
            flags.push(bad);
            assert!(parse_flags(&flags).is_err());
            flags.pop();
        }
        assert!(parse_flags(&flags[1..]).is_err());
        assert!(parse_flags(&["--steam-auth", "--battleye-adapter=relative.dll"]).is_err());
        let adapter = format!(
            "--battleye-adapter={}",
            std::env::temp_dir().join("adapter.dll").display()
        );
        assert!(parse_flags(&[&adapter]).is_err());
        assert!(parse_flags(&["--steam-auth", "--bind-ip=::1"]).is_ok());
        assert!(parse_flags(&["--steam-auth", "--bind-ip=::1", &adapter]).is_err());
        assert!(
            parse_flags(&["--steam-auth", &adapter])
                .unwrap()
                .battleye_adapter
                .is_some()
        );
    }
}
