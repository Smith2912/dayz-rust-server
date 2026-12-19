#[cfg(windows)]
mod win_timer {
    #[link(name = "winmm")]
    unsafe extern "system" {
        fn timeBeginPeriod(uPeriod: u32) -> u32;
        fn timeEndPeriod(uPeriod: u32) -> u32;
    }

    pub struct HighResTimerGuard {
        period_ms: u32,
        active: bool,
    }

    impl HighResTimerGuard {
        pub fn request_1ms() -> Self {
            // SAFETY: `timeBeginPeriod(1)` is a thread-safe WinMM API returning `TIMERR_NOERROR (0)` on success.
            let active = unsafe { timeBeginPeriod(1) == 0 };
            Self {
                period_ms: 1,
                active,
            }
        }
    }

    impl Drop for HighResTimerGuard {
        fn drop(&mut self) {
            if self.active {
                // SAFETY: matches our paired `timeBeginPeriod(self.period_ms)` call.
                unsafe {
                    let _ = timeEndPeriod(self.period_ms);
                }
            }
        }
    }
}

#[cfg(not(windows))]
mod win_timer {
    pub struct HighResTimerGuard;
    impl HighResTimerGuard {
        pub fn request_1ms() -> Self {
            Self
        }
    }
}

use super::{
    MissionGuard, cli::RunCliArgs, ensure_steam_app_id_env,
    journal::{EVENT_LIMIT, diagnostic_record, emit},
    metrics_http::{LiveMetricsSnapshot, MetricsHttpServer},
    mission,
    stage4::{Stage4Coordinator, drain_game_datagrams, pump_steam_auth},
    transport::{
        DiagnosticServices, EnumerationConfig, Io, LocalTransportAdmission, VonBridge,
        expire_diagnostic_transports, is_udp_conn_reset,
    },
};
use dayz_bootstrap::{
    owned_lifecycle::OwnedMissionLifecycle, server_runtime_windows::ServerRuntime,
};
use dayz_config::{beta_config::DedicatedServerConfig, cli_compat::DedicatedCliArgs};
use dayz_enforce::{
    players_db::migration::VanillaStorageMigrator,
    storage_file::{AsyncFilePlayersDb, FilePlayersDb},
    world_storage::{AsyncWorldObjectStore, WorldObjectStore},
};
use dayz_session::{
    SessionId,
    handshake::{
        HandshakeOwner, WindowsHandshakeCrypto,
        manager_windows::{
            ControlValues, DisconnectCompletionOutcome, ManagerControl, PlayerLoginServerMeta,
            WindowsInputManager,
        },
        server_input_windows::ServerInputRuntime,
        steam_auth_windows::{SteamGameServerAuth, SteamServerInitOptions},
    },
    outer_association::OuterAssociations,
    rcon::{BeRconConfig, BeRconUdpEndpoint},
};
use dayz_transport::{
    RawSendOutcome, WindowsReceiver, control_event_windows::OwnedControlEvent,
    peer_keys_windows::PeerKeyProvider, receive_crypto_windows::HashMode,
    rsa_public_windows::RsaBindingProvider,
};
use std::{
    cell::RefCell,
    error::Error,
    fs::{self, File, OpenOptions},
    io::{self, BufWriter, Write},
    net::{SocketAddr, UdpSocket},
    path::{Path, PathBuf},
    rc::Rc,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

struct ServerFileLogs {
    console: Option<BufWriter<File>>,
    admin: Option<BufWriter<File>>,
    net: Option<BufWriter<File>>,
}

impl ServerFileLogs {
    fn open(cfg: &DedicatedServerConfig) -> Self {
        let log_dir = cfg.profiles_dir().unwrap_or_else(|| cfg.persistence_dir());
        let _ = fs::create_dir_all(log_dir);
        let open_append = |name: &str| {
            OpenOptions::new()
                .create(true)
                .append(true)
                .open(log_dir.join(name))
                .ok()
                .map(BufWriter::new)
        };
        Self {
            console: cfg.do_logs().then(|| open_append("server_console.log")).flatten(),
            admin: cfg.admin_log().then(|| open_append("admin.log")).flatten(),
            net: cfg.net_log().then(|| open_append("net.log")).flatten(),
        }
    }

    #[inline]
    fn has_net(&self) -> bool {
        self.net.is_some()
    }

    #[inline]
    fn has_admin(&self) -> bool {
        self.admin.is_some()
    }

    fn log_console(&mut self, msg: &str) {
        if let Some(f) = self.console.as_mut() {
            let _ = writeln!(f, "{msg}");
        }
    }

    fn log_admin(&mut self, msg: &str) {
        if let Some(f) = self.admin.as_mut() {
            let _ = writeln!(f, "{msg}");
        }
    }

    fn log_net(&mut self, msg: &str) {
        if let Some(f) = self.net.as_mut() {
            let _ = writeln!(f, "{msg}");
        }
    }

    fn flush_all(&mut self) {
        if let Some(f) = self.console.as_mut() {
            let _ = f.flush();
        }
        if let Some(f) = self.admin.as_mut() {
            let _ = f.flush();
        }
        if let Some(f) = self.net.as_mut() {
            let _ = f.flush();
        }
    }
}

static CTRL_C_REQUESTED: AtomicBool = AtomicBool::new(false);

#[cfg(windows)]
unsafe extern "system" {
    fn SetConsoleCtrlHandler(
        handler_routine: Option<unsafe extern "system" fn(u32) -> i32>,
        add: i32,
    ) -> i32;
}

#[cfg(windows)]
unsafe extern "system" fn console_ctrl_handler(ctrl_type: u32) -> i32 {
    if matches!(ctrl_type, 0..=2) {
        CTRL_C_REQUESTED.store(true, Ordering::SeqCst);
        1
    } else {
        0
    }
}

#[cfg(target_os = "linux")]
extern "C" fn shutdown_signal(_: libc::c_int) {
    CTRL_C_REQUESTED.store(true, Ordering::SeqCst);
}

pub(super) struct CtrlHandlerGuard {
    #[cfg(target_os = "linux")]
    previous: Vec<(libc::c_int, libc::sigaction)>,
    #[cfg(windows)]
    installed: bool,
}

impl CtrlHandlerGuard {
    pub(super) fn install() -> std::io::Result<Self> {
        CTRL_C_REQUESTED.store(false, Ordering::SeqCst);
        #[cfg(windows)]
        let installed = unsafe { SetConsoleCtrlHandler(Some(console_ctrl_handler), 1) != 0 };
        #[cfg(windows)]
        return Ok(Self { installed });
        #[cfg(target_os = "linux")]
        {
            let mut guard = Self {
                previous: Vec::with_capacity(2),
            };
            for signal in [libc::SIGINT, libc::SIGTERM] {
                // SAFETY: initialized mask, process-lifetime handler performing
                // only an atomic store. Drop restores even a partial installation.
                unsafe {
                    let mut action: libc::sigaction = std::mem::zeroed();
                    action.sa_sigaction = shutdown_signal as *const () as libc::sighandler_t;
                    action.sa_flags = libc::SA_RESTART;
                    libc::sigemptyset(&mut action.sa_mask);
                    let mut old = std::mem::zeroed();
                    if libc::sigaction(signal, &action, &mut old) != 0 {
                        return Err(std::io::Error::last_os_error());
                    }
                    guard.previous.push((signal, old));
                }
            }
            Ok(guard)
        }
    }
}

impl Drop for CtrlHandlerGuard {
    fn drop(&mut self) {
        #[cfg(target_os = "linux")]
        for (signal, old) in &self.previous {
            // SAFETY: restore the action captured by install for this signal.
            unsafe {
                libc::sigaction(*signal, old, std::ptr::null_mut());
            }
        }
        #[cfg(windows)]
        if self.installed {
            unsafe {
                let _ = SetConsoleCtrlHandler(Some(console_ctrl_handler), 0);
            }
        }
    }
}

#[inline]
pub(super) fn ctrl_c_requested() -> bool {
    CTRL_C_REQUESTED.load(Ordering::Relaxed)
}

pub(super) fn world_name_from_mission_template(template: &str) -> String {
    let trimmed = template.trim();
    let raw = trimmed.rsplit('.').next().map(str::trim).unwrap_or("");
    dayz_world::WorldMapSpec::from_world_name(raw)
        .world_name
        .to_ascii_lowercase()
}

pub(super) fn listing_tags(
    cfg: &DedicatedServerConfig,
    clock_hhmm: (i32, i32),
    battleye: bool,
) -> String {
    let etm = cfg.server_time_acceleration().clamp(0.1, 64.0);
    let entm = cfg.server_night_time_acceleration().clamp(0.1, 64.0);
    let shard_raw = cfg
        .server_cfg()
        .shard_id
        .clone()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| format!("{:06x}", cfg.instance_id()));
    let shard = if shard_raw.starts_with("shard") {
        shard_raw
    } else {
        format!("shard{shard_raw}")
    };
    let (hh, mm) = (clock_hhmm.0.clamp(0, 23), clock_hhmm.1.clamp(0, 59));
    let mut tags: Vec<String> = Vec::with_capacity(10);
    if battleye {
        tags.push("battleye".to_owned());
    }
    if cfg.server_cfg().third_person_view == 0 {
        tags.push("no3rd".to_owned());
    }
    tags.push("external".to_owned());
    tags.push("privHive".to_owned());
    if !cfg.mods().is_empty() {
        tags.push("mod".to_owned());
    }
    if !cfg.no_file_patching() {
        tags.push("allowedFilePatching".to_owned());
    }
    tags.push(shard);
    tags.push("lqs0".to_owned());
    tags.push(format!("etm{etm:.6}"));
    tags.push(format!("entm{entm:.6}"));
    tags.push(format!("{hh:02}:{mm:02}"));
    tags.join(",")
}

pub(super) fn build_a2s_info_bytes(
    cfg: &DedicatedServerConfig,
    players: u8,
    steam_id: Option<u64>,
    steam_secure: bool,
    tags: String,
) -> Result<Vec<u8>, Box<dyn Error>> {
    let info = dayz_query::Info {
        protocol: 17,
        name: cfg.hostname().to_owned(),
        map: world_name_from_mission_template(cfg.mission_template()),
        folder: "dayz".to_owned(),
        game: String::new(),
        app_id: 0,
        players,
        max_players: cfg.max_players().clamp(1, 120) as u8,
        bots: 0,
        server_type: b'd',
        environment: b'w',
        password_protected: cfg.passworded(),
        secure: steam_secure,
        version: "1.30.164484".to_owned(),
        extra: Some(dayz_query::Extra {
            game_port: Some(cfg.game_port()),
            steam_id,
            spectator: None,
            keywords: Some(tags),
            game_id: Some(221_100),
        }),
    };
    Ok(dayz_query::encode_reply(&dayz_query::Reply::Info(
        Box::new(info),
    ))?)
}

fn truncate_utf8_bytes(s: &str, max_bytes: usize) -> &[u8] {
    if s.len() <= max_bytes {
        return s.as_bytes();
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    &s.as_bytes()[..end]
}

fn fnv1a_32(bytes: &[u8]) -> u32 {
    let mut hash: u32 = 0x811C_9DC5;
    for &b in bytes {
        hash ^= u32::from(b);
        hash = hash.wrapping_mul(0x0100_0193);
    }
    hash
}

fn push_short_string(out: &mut Vec<u8>, s: &str) {
    let bytes = truncate_utf8_bytes(s, usize::from(u8::MAX));
    out.push(bytes.len() as u8);
    out.extend_from_slice(bytes);
}

pub(super) fn build_a2s_rules_bytes(
    cfg: &DedicatedServerConfig,
    mods_loaded: &[String],
    signatures: &[String],
) -> Result<Vec<u8>, Box<dyn Error>> {
    let meta: Vec<(String, Option<i64>)> = mods_loaded.iter().map(|m| (m.clone(), None)).collect();
    build_a2s_rules_bytes_with_meta(cfg, &meta, signatures)
}

pub(super) fn build_a2s_rules_bytes_with_meta(
    cfg: &DedicatedServerConfig,
    mods_meta: &[(String, Option<i64>)],
    signatures: &[String],
) -> Result<Vec<u8>, Box<dyn Error>> {
    let fallback_sig = ["dayz".to_owned()];
    let sig_slice: &[String] = if signatures.is_empty() && cfg.verify_signatures() > 0 {
        &fallback_sig
    } else {
        signatures
    };

    let build_escaped = |flags: u8| -> Vec<u8> {
        let mut raw = Vec::with_capacity(256);
        raw.push(2u8); // DayZ browser-v2 protocol version
        raw.push(flags);
        raw.extend_from_slice(&0u16.to_le_bytes()); // dlc_mask

        if (flags & dayz_query::rules::FLAG_MOD_LIST_OVERFLOWED) == 0 {
            let mod_cap = mods_meta.len().min(usize::from(u8::MAX));
            raw.push(mod_cap as u8);
            for (mod_name, pub_id_opt) in &mods_meta[..mod_cap] {
                let hash = fnv1a_32(mod_name.as_bytes());
                raw.extend_from_slice(&hash.to_le_bytes());
                match (*pub_id_opt).filter(|&id| id > 0) {
                    Some(id) => {
                        raw.push(8u8); // mod_flags=0, id_width=8
                        raw.extend_from_slice(&(id as u64).to_le_bytes());
                    }
                    None => {
                        raw.push(4u8); // mod_flags=0, id_width=4
                        raw.extend_from_slice(&0u32.to_le_bytes());
                    }
                }
                push_short_string(&mut raw, mod_name);
            }
        }

        if (flags
            & (dayz_query::rules::FLAG_MOD_LIST_OVERFLOWED
                | dayz_query::rules::FLAG_SIGNATURE_LIST_OVERFLOWED))
            == 0
        {
            let sig_cap = sig_slice.len().min(usize::from(u8::MAX));
            raw.push(sig_cap as u8);
            for sig in &sig_slice[..sig_cap] {
                push_short_string(&mut raw, sig);
            }
        }

        if (flags & dayz_query::rules::FLAG_DESCRIPTION_OVERFLOWED) == 0 {
            raw.push(0u8); // empty description short string
        }

        let mut escaped = Vec::with_capacity(raw.len() + 16);
        for byte in raw {
            match byte {
                0x01 => escaped.extend_from_slice(&[0x01, 0x01]),
                0x00 => escaped.extend_from_slice(&[0x01, 0x02]),
                0xFF => escaped.extend_from_slice(&[0x01, 0x03]),
                other => escaped.push(other),
            }
        }
        escaped
    };

    let max_chunks = usize::from(dayz_query::rules::MAX_RULES_PAGES);
    let mut chosen = build_escaped(0);
    if chosen.chunks(127).count() > max_chunks {
        for fallback_flags in [
            dayz_query::rules::FLAG_DESCRIPTION_OVERFLOWED,
            dayz_query::rules::FLAG_DESCRIPTION_OVERFLOWED
                | dayz_query::rules::FLAG_SIGNATURE_LIST_OVERFLOWED,
            dayz_query::rules::FLAG_DESCRIPTION_OVERFLOWED
                | dayz_query::rules::FLAG_SIGNATURE_LIST_OVERFLOWED
                | dayz_query::rules::FLAG_MOD_LIST_OVERFLOWED,
        ] {
            chosen = build_escaped(fallback_flags);
            if chosen.chunks(127).count() <= max_chunks {
                break;
            }
        }
    }

    let chunks: Vec<&[u8]> = chosen.chunks(127).collect();
    if chunks.len() > max_chunks {
        return Err("A2S_RULES payload exceeds 64 browser-v2 pages".into());
    }
    let total_pages = chunks.len() as u8;
    let mut entries: Vec<dayz_query::rules::Rule> = chunks
        .into_iter()
        .enumerate()
        .map(|(idx, chunk)| dayz_query::rules::Rule {
            key: vec![(idx + 1) as u8, total_pages],
            value: chunk.to_vec(),
        })
        .collect();
    let island_name = world_name_from_mission_template(cfg.mission_template());
    for (k, v) in [
        ("allowedBuild", "0"),
        ("clientPort", "0"),
        ("dedicated", "1"),
        ("island", island_name.as_str()),
        ("language", "65545"),
        ("platform", "win"),
        ("requiredBuild", "0"),
        ("requiredVersion", "130"),
        ("timeLeft", "15"),
    ] {
        entries.push(dayz_query::rules::Rule {
            key: k.as_bytes().to_vec(),
            value: v.as_bytes().to_vec(),
        });
    }
    Ok(dayz_query::rules::encode_rules(&dayz_query::rules::Rules {
        entries,
    })?)
}

pub(super) fn build_a2s_player_bytes(players: &[(&str, f32)]) -> Vec<u8> {
    let mut out = Vec::with_capacity(6 + players.len() * 24);
    out.extend_from_slice(&[0xFF, 0xFF, 0xFF, 0xFF, 0x44, 0u8]);
    let mut encoded_count = 0u8;
    for &(name, duration) in players.iter().take(usize::from(u8::MAX)) {
        let name_bytes = truncate_utf8_bytes(name, 255);
        // Reserve 1(index) + name.len() + 1(NUL) + 4(score) + 4(duration) bytes within MAX_DATAGRAM.
        let needed = 10 + name_bytes.len();
        if out.len() + needed > dayz_query::MAX_DATAGRAM {
            break;
        }
        out.push(encoded_count);
        for &b in name_bytes {
            if b != 0 {
                out.push(b);
            }
        }
        out.push(0);
        out.extend_from_slice(&0i32.to_le_bytes());
        out.extend_from_slice(&duration.to_le_bytes());
        encoded_count += 1;
    }
    out[5] = encoded_count;
    out
}

fn send_query_reply(query: &UdpSocket, source: SocketAddr, bytes: &[u8]) -> io::Result<()> {
    match query.send_to(bytes, source) {
        Ok(_) => Ok(()),
        Err(err) if err.kind() == io::ErrorKind::WouldBlock || is_udp_conn_reset(&err) => Ok(()),
        Err(err) => Err(err),
    }
}

fn drain_steam_packets(
    gs: &mut SteamGameServerAuth,
    socket: &UdpSocket,
    buf: &mut [u8; 2048],
) -> io::Result<u64> {
    let mut sent = 0;
    for _ in 0..64 {
        let Some((dest, len)) = gs.next_shared_packet(buf) else {
            break;
        };
        match socket.send_to(&buf[..len], dest) {
            Ok(_) => sent += 1,
            Err(e) if e.kind() == io::ErrorKind::WouldBlock || is_udp_conn_reset(&e) => break,
            Err(e) => return Err(e),
        }
    }
    Ok(sent)
}

fn resolve_server_root(args: &RunCliArgs) -> Option<PathBuf> {
    if let Some(root) = &args.server_root {
        return Some(root.clone());
    }
    if let Some(cfg) = &args.config
        && let Some(parent) = cfg.parent()
        && parent.join("mpmissions").is_dir()
    {
        return Some(parent.to_path_buf());
    }
    None
}

pub(super) fn open_controlled_mission(
    server_root: Option<&Path>,
    cfg: &DedicatedServerConfig,
) -> Result<OwnedMissionLifecycle, Box<dyn Error>> {
    let world_name = world_name_from_mission_template(cfg.mission_template());
    if world_name == "chernarusplus"
        && let Some(root) = server_root
        && root.join("dta/bin.pbo").is_file()
        && root.join("dta/scripts.pbo").is_file()
        && root.join("addons/worlds_chernarusplus.pbo").is_file()
        && root
            .join("mpmissions/dayzOffline.chernarusplus/init.c")
            .is_file()
        && let Ok(lc) = mission(root)
    {
        return Ok(lc);
    }
    let init_c_path = cfg.mission_dir().join("init.c");
    if server_root.is_some() || cfg.mission_dir().is_dir() || init_c_path.is_file() {
        let mut lc = OwnedMissionLifecycle::new_dynamic(
            world_name,
            init_c_path.is_file().then_some(init_c_path),
        );
        if let Err(err) = lc.initialize(Default::default(), &AtomicBool::new(false)) {
            let _ = lc.shutdown();
            return Err(format!("dynamic mission initialization: {err:?}").into());
        }
        if let Err(err) = lc.start() {
            let _ = lc.shutdown();
            return Err(format!("dynamic mission start: {err:?}").into());
        }
        return Ok(lc);
    }
    Err(format!(
        "dedicated run requires server root or mission directory for {}",
        cfg.mission_dir().display()
    )
    .into())
}

pub(super) fn run_dedicated(args: RunCliArgs) -> Result<(), Box<dyn Error>> {
    if args.steam_auth {
        ensure_steam_app_id_env();
    }
    let _ctrl_guard = CtrlHandlerGuard::install()?;
    let start = Instant::now();
    let server_root = resolve_server_root(&args);
    let cli_args = DedicatedCliArgs {
        config_path: args.config.clone(),
        port: args.port,
        profiles_dir: args.profiles.clone(),
        do_logs: args.dologs,
        admin_log: args.adminlog,
        net_log: args.netlog,
        freeze_check: args.freezecheck,
        mods: args.mods.clone(),
        server_mods: args.server_mods.clone(),
        limit_fps: args.limit_fps,
        no_file_patching: args.no_file_patching,
        bind_ip: Some(args.bind_ip),
        steam_auth: args.steam_auth,
        verify_signatures: args.verify_signatures.map(u32::from),
        max_players: args.max_players.map(u32::from),
        persistence_dir: args.persistence_dir.clone(),
        duration_seconds: args.duration_seconds,
    };
    let cfg = if let Some(root) = server_root.as_deref() {
        DedicatedServerConfig::load_from_server_root(root, cli_args)?
    } else {
        return Err("dedicated run mode requires --server-root=<path> or -config=<serverRoot/serverDZ.cfg>".into());
    };

    let bind_ip = cfg.bind_ip();
    let game_port = cfg.game_port();
    let query_port = args.query_port.unwrap_or_else(|| cfg.query_port());
    if (args.steam_public || args.battleye_adapter.is_some())
        && (cfg.verify_signatures() != 2 || !cfg.anti_cheat().enabled)
    {
        return Err(
            "public listing and BattlEye require verifySignatures=2 and server anti-cheat".into(),
        );
    }
    if query_port == game_port || query_port == 0 {
        return Err("use a distinct, nonzero UDP query port".into());
    }
    let max_peers = cfg.max_players().clamp(1, 120) as usize;
    let tick_ms = cfg
        .limit_fps()
        .map(|fps| (1000 / fps.max(1)).clamp(5, 50) as u64)
        .unwrap_or(10);
    let persistence_backups = args
        .persistence_backups
        .unwrap_or_else(|| cfg.persistence_backups());
    let auto_fix = cfg.server_cfg().storage_auto_fix;
    let mut file_logs = ServerFileLogs::open(&cfg);
    file_logs.log_console(&format!(
        "[startup] hostname={} port={} query_port={} storageAutoFix={} noFilePatching={}",
        cfg.hostname(),
        game_port,
        query_port,
        auto_fix,
        cfg.no_file_patching()
    ));
    if cfg.no_file_patching() {
        file_logs.log_console("[startup] -noFilePatching enforced (loose script file overrides disabled)");
    }

    {
        let mut init_players = FilePlayersDb::open_with_auto_fix(cfg.persistence_dir(), auto_fix)?;
        init_players.set_max_backups(persistence_backups);
        init_players.flush()?;
    }
    let mut players_db = AsyncFilePlayersDb::open_with_auto_fix(cfg.persistence_dir(), auto_fix)?;
    players_db.set_max_backups(persistence_backups);
    let mut world_store =
        AsyncWorldObjectStore::open_with_auto_fix(cfg.persistence_dir(), auto_fix)?;
    world_store.set_max_backups(persistence_backups);

    let owned_mission = open_controlled_mission(server_root.as_deref(), &cfg)?;
    let mut mission_guard = MissionGuard(Some(owned_mission));

    let mut events = Vec::new();
    events.try_reserve_exact(EVENT_LIMIT)?;
    let journal = Rc::new(RefCell::new(events));

    let mut steam_auth = if cfg.steam_auth() {
        let dll_path = server_root
            .as_ref()
            .ok_or("missing server root")?
            .join(dayz_session::handshake::steam_auth_windows::STEAM_LIBRARY);
        let world_map = world_name_from_mission_template(cfg.mission_template());
        let gs = SteamGameServerAuth::init_with_options(
            &dll_path,
            &SteamServerInitOptions {
                game_port,
                // Rust owns the real query socket and pumps Steamworks shared-port traffic.
                query_port: u16::MAX,
                map_name: &world_map,
                server_name: cfg.hostname(),
                max_players: cfg.max_players().clamp(1, 120) as i32,
                advertise: args.steam_public,
                password_protected: cfg.passworded(),
                tags: "",
                version: "1.30.164484",
            },
        )?;
        Some(gs)
    } else {
        None
    };
    let mut steam_logged_on = steam_auth
        .as_ref()
        .is_some_and(SteamGameServerAuth::is_logged_on);

    let rsa_provider = RsaBindingProvider::new(1).map_err(|e| format!("RSA provider: {e:?}"))?;
    let (mut left, mut right) = (None, None);
    if rsa_provider.provision(&mut left, &mut right) != 0 {
        return Err("RSA provisioning unavailable".into());
    }
    let rsa = right.ok_or("RSA owner unavailable")?;
    let mut peers = PeerKeyProvider::new(max_peers, HashMode::Ephemeral)
        .map_err(|e| format!("peer provider: {e:?}"))?;
    let mut crypto = WindowsHandshakeCrypto::new(&rsa, &rsa_provider, &mut peers);
    let mut manager = WindowsInputManager::new(
        HandshakeOwner::new(max_peers, max_peers)
            .map_err(|e| format!("handshake owner: {e:?}"))?,
        OuterAssociations::new(256, max_peers)
            .map_err(|e| format!("outer associations: {e:?}"))?,
        ManagerControl {
            state: 0,
            flag: false,
            timer_bits: 0,
        },
        ControlValues {
            client: 0,
            server: 0,
        },
        OwnedControlEvent::new(false, false).map_err(|e| format!("control event: {e:?}"))?,
    );
    manager.set_steam_auth_enabled(cfg.steam_auth());
    manager.set_login_queue_limits(
        cfg.server_cfg().login_queue_concurrent_players,
        cfg.server_cfg().login_queue_max_players,
    );

    let services = DiagnosticServices::with_config(
        journal.clone(),
        EnumerationConfig {
            server_name: cfg.hostname().to_owned(),
            game_port,
            query_port,
            loopback_only: bind_ip.is_loopback(),
        },
    )
    .map_err(|e| format!("packet storage: {e:?}"))?;

    let query_addr = SocketAddr::new(bind_ip, query_port);
    let game_addr = SocketAddr::new(bind_ip, game_port);
    let query = UdpSocket::bind(query_addr)?;
    query.set_nonblocking(true)?;
    let game = UdpSocket::bind(game_addr)?;
    let von_tx_socket = game.try_clone().ok();
    let von_bridge = Rc::new(RefCell::new(VonBridge {
        tx_socket: von_tx_socket,
        ..VonBridge::default()
    }));

    let input = ServerInputRuntime::new(
        Io {
            receiver: WindowsReceiver::from_socket(game)?,
            journal: journal.clone(),
            log_datagrams: cfg.net_log(),
            von_bridge: Some(von_bridge.clone()),
        },
        manager,
        LocalTransportAdmission::with_policy(
            max_peers,
            bind_ip.is_loopback(),
            Duration::from_secs(120),
        ),
        services,
    );

    let mut server = match ServerRuntime::attach(
        mission_guard.0.take().ok_or("mission owner missing")?,
        input,
    ) {
        Ok(server) => server,
        Err(mut owners) => {
            owners.input.stop();
            let _ = owners.mission.shutdown();
            drop(owners.input);
            return Err("controlled mission attachment refused".into());
        }
    };
    let mut stage4 = Stage4Coordinator::try_from_dedicated_config(
        &cfg,
        server_root.as_deref(),
        players_db,
        world_store,
        args.synthetic_peers > 0,
        args.world_size,
    )?;
    stage4.set_synthetic_peers(usize::from(args.synthetic_peers));
    if let Some(be_max_ping) = cfg.be_server_config().max_ping
        && be_max_ping > 0
    {
        stage4.max_ping_ms = if stage4.max_ping_ms == 0 {
            be_max_ping
        } else {
            stage4.max_ping_ms.min(be_max_ping)
        };
    }
    if cfg.verify_signatures() > 0
        && stage4.pbo_engine.as_ref().is_none_or(|engine| {
            engine.catalog().is_empty() || engine.policy().allowed_bikeys.is_empty()
        })
    {
        return Err(
            "signature verification requires a complete PBO/mod scan and trusted .bikey files"
                .into(),
        );
    }
    if let Some(path) = args.battleye_adapter.as_deref() {
        // SAFETY: the operator explicitly selects a trusted implementation of
        // docs/dayz_be_adapter.h. This thread owns it through shutdown.
        stage4.battleye =
            Some(unsafe { dayz_session::battleye::Adapter::load(path, game_port, query_port)? });
    }
    let battleye = stage4.battleye.is_some();
    let shard_id = cfg
        .server_cfg()
        .shard_id
        .clone()
        .unwrap_or_else(|| cfg.instance_id().to_string());
    server.input_mut().set_server_password(cfg.password());
    server.input_mut().set_player_login_meta(PlayerLoginServerMeta {
        hostname: cfg.hostname().to_owned(),
        shard_id,
        von_disabled: cfg.disable_von(),
        von_codec_quality: i32::try_from(cfg.von_codec_quality().max(1)).unwrap_or(20),
        battl_eye: battleye,
        sig_ver_required: cfg.verify_signatures(),
        populate_player_name: true,
    });

    let rcon_password = args
        .rcon_password
        .clone()
        .unwrap_or_else(|| cfg.be_server_config().rcon_password.clone());
    let rcon_port = args.rcon_port.unwrap_or(cfg.be_server_config().rcon_port);
    let rcon_ip = cfg.be_server_config().rcon_ip;
    let mut rcon_cfg = BeRconConfig::new(rcon_password);
    if cfg.be_server_config().restrict_rcon {
        let allowed_ip = if rcon_ip.is_unspecified() {
            std::net::IpAddr::V4(std::net::Ipv4Addr::LOCALHOST)
        } else {
            rcon_ip
        };
        rcon_cfg.allowed_ips = vec![allowed_ip];
    }
    let mut rcon = if rcon_cfg.is_enabled() && rcon_port > 0 {
        Some(BeRconUdpEndpoint::bind(
            SocketAddr::new(rcon_ip, rcon_port),
            rcon_cfg,
        )?)
    } else {
        None
    };
    let metrics_port = args.metrics_port.or_else(|| cfg.metrics_port());
    if metrics_port.is_some() {
        server.set_transport_timing_enabled(true);
    }
    let metrics_bind_ip = args.metrics_bind.unwrap_or_else(|| {
        cfg.metrics_bind()
            .parse::<std::net::Ipv4Addr>()
            .unwrap_or(std::net::Ipv4Addr::LOCALHOST)
    });
    let mut metrics_http = if let Some(mport) = metrics_port {
        let initial_snapshot = LiveMetricsSnapshot {
            uptime_secs: 0,
            ticks: 0,
            p50_tick_us: 0,
            p95_tick_us: 0,
            p99_tick_us: 0,
            max_tick_us: 0,
            synthetic_peers: stage4.synthetic_peers.len(),
            players_online: usize::from(stage4.active_player_count()),
            players_spawned: stage4.players_spawned,
            remote_players_replicated: stage4.remote_players_replicated,
            creatures_spawned: stage4.creatures_spawned,
            world_objects_persisted: stage4.world_objects_persisted,
            ce_active_loot: stage4
                .ce_loot_spawner
                .as_ref()
                .map_or(0, |s| s.active_item_count()) as u64,
            ce_expired_total: stage4.ce_expired_total,
            ce_restocked_total: stage4.ce_restocked_total,
            ce_active_events: stage4.dynamic_events.len() as u64,
            ce_events_expired_total: stage4.dynamic_events.expired_total,
            verify_signatures: cfg.verify_signatures(),
            pbo_verifications_passed: stage4.pbo_verifications_passed,
            pbo_verifications_rejected: stage4.pbo_verifications_rejected,
            rcon_commands_handled: stage4.rcon_commands_handled,
            anticheat_violations: stage4.total_anticheat_violations(),
            mods_loaded: Arc::from(stage4.mods_loaded.as_slice()),
            enforce_hooks_executed: stage4.enforce_hooks_executed,
            mod_rpcs_handled: stage4.mod_rpcs_handled,
            persistence_backups_enabled: persistence_backups,
            server_locked: stage4.server_locked,
            server_ready: true,
            ..Default::default()
        };
        Some(MetricsHttpServer::start(
            SocketAddr::new(metrics_bind_ip.into(), mport),
            initial_snapshot,
        )?)
    } else {
        None
    };
    let mut last_info = None;
    let mut cached_info = Vec::new();
    let mut trusted_sigs: Vec<String> = stage4
        .pbo_engine
        .as_ref()
        .map(|engine| {
            engine
                .policy()
                .allowed_bikeys
                .iter()
                .map(|meta| meta.key_name.clone())
                .collect()
        })
        .unwrap_or_default();
    trusted_sigs.sort();
    trusted_sigs.dedup();
    let cached_rules =
        build_a2s_rules_bytes_with_meta(&cfg, &stage4.client_mods_meta, &trusted_sigs)?;
    let challenges = dayz_query::responder::Challenges::default();
    let mut sdk_packets_sent = 0u64;
    let mut listing_activations = 0u64;

    let deadline = cfg
        .duration_seconds()
        .map(|secs| start + Duration::from_secs(secs));

    emit(&diagnostic_record(&serde_json::json!({
        "mode": "dedicated_run",
        "world": stage4.world_name,
        "world_size_m": [stage4.bounds.width(), stage4.bounds.depth()],
        "terrain_loaded": stage4.terrain.is_some(),
        "server_ready": true,
        "hostname": cfg.hostname(),
        "game": game_addr.to_string(),
        "query": query_addr.to_string(),
        "rcon_enabled": rcon.is_some(),
        "rcon_port": rcon.as_ref().and_then(|r| r.local_addr().ok().map(|a| a.port())),
        "metrics_enabled": metrics_http.is_some(),
        "metrics": metrics_http.as_ref().map(|m| m.local_addr().to_string()),
        "persistence_backups": persistence_backups,
        "max_players": cfg.max_players(),
        "verify_signatures": cfg.verify_signatures(),
        "mods_loaded": stage4.mods_loaded,
        "steam_auth": cfg.steam_auth(),
        "steam_public_requested": args.steam_public,
        "battleye_adapter_active": battleye,
        "synthetic_peers": stage4.synthetic_peers.len(),
        "disable_von": cfg.disable_von(),
        "von_codec_quality": cfg.von_codec_quality(),
        "persistence_dir": cfg.persistence_dir(),
        "world_objects_spawned": stage4.world_runtime.registry().active_count(),
        "static_buildings_indexed": stage4.static_building_doors.building_count(),
        "static_colliders": stage4.static_building_colliders.len(),
        "static_mesh_colliders": stage4.static_building_colliders.mesh_count(),
        "static_bullet_enabled": stage4.static_building_colliders.uses_bullet(),
        "static_building_models": stage4.static_building_doors.model_count(),
        "navmesh_loaded": stage4.navmesh_loaded,
        "navmesh_tiles": stage4.navmesh_tiles,
        "zombie_territory_zones": stage4.zombie_zones.len(),
    }))?)?;

    let mut max_tick_us = 0u64;
    let mut tick_count = 0usize;
    let mut packets_drained_total = 0u64;
    let mut tick_us_ring = [0u64; 1024];
    let mut last_metrics_publish = Instant::now();
    let mut graceful_shutdown_reason: Option<String> = None;

    let run_res = (|| -> Result<(), Box<dyn Error>> {
        let _high_res_timer = win_timer::HighResTimerGuard::request_1ms();
        const MAX_QUERY_PER_TICK: usize = 64;
        const MAX_RCON_PER_TICK: usize = 16;
        const MAX_EXTRA_TIMERS_PER_TICK: usize = 64;
        const MAX_EXTRA_AUTH_PER_TICK: usize = 16;
        const MAX_EXTRA_DATAGRAMS_PER_TICK: usize = 512;
        let tick_dur = Duration::from_millis(tick_ms);
        let mut next_tick_at = Instant::now() + tick_dur;
        let mut query_bytes = [0u8; 2048];
        let mut retire_buf = Vec::with_capacity(8);
        let mut auth_sessions_buf: Vec<SessionId> = Vec::with_capacity(16);
        let mut login_retry = false;
        while deadline.is_none_or(|d| Instant::now() < d) {
            if ctrl_c_requested() {
                graceful_shutdown_reason = Some("ctrl_c".to_owned());
                break;
            }
            let tick_start = Instant::now();
            stage4.pump_protection(server.input_mut(), &journal)?;
            let current_players = stage4.active_player_count();
            let current_steam_id = steam_auth
                .as_ref()
                .filter(|gs| gs.is_logged_on())
                .map(SteamGameServerAuth::steam_id)
                .filter(|&id| id != 0);
            let cur_dt = stage4.environment.date_time();
            let cur_hhmm = (i32::from(cur_dt.hour), i32::from(cur_dt.minute));
            let secure = current_steam_id.is_some()
                && steam_auth
                    .as_ref()
                    .is_some_and(SteamGameServerAuth::is_secure);
            let info_state = (current_players, current_steam_id, secure, cur_hhmm);
            if last_info != Some(info_state) {
                let tags = listing_tags(&cfg, cur_hhmm, battleye);
                if let Some(gs) = steam_auth.as_mut() {
                    gs.set_listing_tags(&tags)?;
                }
                cached_info =
                    build_a2s_info_bytes(&cfg, current_players, current_steam_id, secure, tags)?;
                last_info = Some(info_state);
            }
            if let Some(gs) = steam_auth.as_mut()
                && let Some(active) = gs.sync_listing()
            {
                listing_activations += u64::from(active);
                let msg =
                    format!("[steam] advertising={active} game={game_addr} query={query_addr}");
                file_logs.log_console(&msg);
                eprintln!("{msg}");
            }

            for _ in 0..MAX_QUERY_PER_TICK {
                match query.recv_from(&mut query_bytes) {
                    Ok((length, source)) => {
                        let allowed_source = !bind_ip.is_loopback() || source.ip().is_loopback();
                        if !allowed_source {
                            continue;
                        }
                        let pkt = &query_bytes[..length];
                        use dayz_query::responder::Request;
                        match challenges.classify(
                            source.ip(),
                            start.elapsed().as_secs(),
                            args.steam_public,
                            pkt,
                        ) {
                            Request::Info => send_query_reply(&query, source, &cached_info)?,
                            Request::Rules => send_query_reply(&query, source, &cached_rules)?,
                            Request::Player => {
                                let now_ms = stage4.elapsed_ms();
                                let mut active: Vec<_> = stage4
                                    .sessions
                                    .values()
                                    .filter(|s| s.client_state >= 6)
                                    .map(|s| {
                                        (
                                            s.name.as_str(),
                                            now_ms.saturating_sub(s.joined_at_ms) as f32 / 1000.0,
                                        )
                                    })
                                    .collect();
                                active.sort_by(|a, b| a.0.cmp(b.0));
                                send_query_reply(&query, source, &build_a2s_player_bytes(&active))?;
                            }
                            Request::Challenge(value) => {
                                let reply =
                                    dayz_query::encode_reply(&dayz_query::Reply::Challenge(value))?;
                                send_query_reply(&query, source, &reply)?;
                            }
                            Request::Steam => {
                                if let (Some(gs), SocketAddr::V4(peer)) =
                                    (steam_auth.as_mut(), source)
                                {
                                    gs.handle_shared_packet(peer, pkt);
                                }
                            }
                            Request::Ignore => {}
                        }
                    }
                    // Winsock drops the remainder of oversized UDP messages.
                    Err(err) if err.raw_os_error() == Some(10040) => continue,
                    Err(err)
                        if err.kind() == io::ErrorKind::WouldBlock || is_udp_conn_reset(&err) =>
                    {
                        break;
                    }
                    Err(err) => return Err(err.into()),
                }
            }

            if let Some(gs) = steam_auth.as_mut() {
                sdk_packets_sent += drain_steam_packets(gs, &query, &mut query_bytes)?;
            }

            let _ = expire_diagnostic_transports(&mut server, Instant::now());
            let now_us = server.elapsed_us();
            server
                .input_mut()
                .retire_inactive_sessions_into(now_us, 4, &mut retire_buf);
            for outcome in retire_buf.drain(..) {
                if let DisconnectCompletionOutcome::Retired { token, .. } = outcome {
                    stage4.on_session_disconnected(token.session);
                }
            }
            if let Some(gs) = steam_auth.as_mut() {
                pump_steam_auth(
                    gs,
                    &mut steam_logged_on,
                    server.input_mut(),
                    &mut stage4,
                    &journal,
                );
            }

            let step = server
                .step(tick_ms, &mut crypto)
                .map_err(|e| format!("step: {e:?}"))?;

            if matches!(step.channel_timers, Ok(Some(_))) {
                for _ in 0..MAX_EXTRA_TIMERS_PER_TICK {
                    match server.process_channel_timers_once() {
                        Ok(Some(_)) => {}
                        Ok(None) | Err(_) => break,
                    }
                }
            }

            let mut auth_progressed = matches!(step.auth_queue, Ok(Some(RawSendOutcome::Positive { .. })));
            if matches!(step.auth_queue, Ok(Some(_))) {
                for _ in 0..MAX_EXTRA_AUTH_PER_TICK {
                    match server.process_auth_queue_once() {
                        Ok(Some(RawSendOutcome::Positive { .. })) => auth_progressed = true,
                        Ok(Some(_)) => {}
                        Ok(None) | Err(_) => break,
                    }
                }
            }
            if auth_progressed || login_retry {
                login_retry = false;
                if let Some(gs) = steam_auth.as_mut() {
                    pump_steam_auth(
                        gs,
                        &mut steam_logged_on,
                        server.input_mut(),
                        &mut stage4,
                        &journal,
                    );
                }
                let (gs_steam_id, gs_secure) = steam_auth
                    .as_ref()
                    .map_or((0, false), |gs| (gs.steam_id(), gs.is_secure()));
                server
                    .input_mut()
                    .active_auth_sessions_into(&mut auth_sessions_buf);
                for &session in &auth_sessions_buf {
                    login_retry |= server.send_pending_player_login_for_session(
                        session,
                        gs_steam_id,
                        gs_secure,
                    ).is_err();
                }
            }

            let first_input = step.input.map_err(|_| "input stopped")?;
            let (drained, _) = drain_game_datagrams(
                &mut server,
                &mut stage4,
                &mut steam_auth,
                &mut crypto,
                &journal,
                first_input,
                MAX_EXTRA_DATAGRAMS_PER_TICK,
                false,
            )?;
            packets_drained_total = packets_drained_total.saturating_add(drained as u64);
            if drained > 0 && file_logs.has_net() {
                file_logs.log_net(&format!(
                    "[net] tick={} drained={} total={}",
                    tick_count, drained, packets_drained_total
                ));
            }

            if let Some(gs) = steam_auth.as_mut() {
                pump_steam_auth(
                    gs,
                    &mut steam_logged_on,
                    server.input_mut(),
                    &mut stage4,
                    &journal,
                );
            }
            stage4.process_von_udp_queue(server.input_mut(), &von_bridge, &journal);
            von_bridge.borrow_mut().flush_tx();
            stage4.tick_world(server.input_mut(), tick_ms, &journal);
            if let Some(endpoint) = rcon.as_mut() {
                let rcon_now_ms = stage4.elapsed_ms();
                let _ = endpoint.poll(MAX_RCON_PER_TICK, rcon_now_ms, |admin, _seq, cmd| {
                    if file_logs.has_admin() {
                        file_logs.log_admin(&format!("[rcon] admin={admin} cmd={cmd:?}"));
                    }
                    stage4.handle_rcon_command(server.input_mut(), admin, cmd, &journal)
                });
            }
            for (steam_id, request_id) in server.drain_pending_steam_closures() {
                if let Some(gs) = steam_auth.as_mut() {
                    gs.end_auth_session(steam_id);
                }
                let _ = server.mark_provider_stream_closed(steam_id, request_id);
            }
            let work_us = tick_start.elapsed().as_micros().min(u64::MAX as u128) as u64;
            if cfg.freeze_check() && work_us > 5_000_000 {
                let msg = format!(
                    "[freezecheck] tick={} exceeded 5000ms ({} us)",
                    tick_count, work_us
                );
                eprintln!("{msg}");
                file_logs.log_console(&msg);
            }
            max_tick_us = max_tick_us.max(work_us);
            let ring_len = tick_us_ring.len();
            tick_us_ring[tick_count % ring_len] = work_us;
            tick_count = tick_count.saturating_add(1);

            if let Some(http) = metrics_http.as_ref()
                && last_metrics_publish.elapsed() >= Duration::from_secs(1)
            {
                last_metrics_publish = Instant::now();
                let (p50_tick_us, p95_tick_us, p99_tick_us) =
                    compute_tick_percentiles_us(&tick_us_ring, tick_count);
                let uptime_secs = start.elapsed().as_secs();
                let players_online = usize::from(stage4.active_player_count());
                let players_spawned = stage4.players_spawned;
                let remote_players_replicated = stage4.remote_players_replicated;
                let creatures_spawned = stage4.creatures_spawned;
                let world_objects_persisted = stage4.world_objects_persisted;
                let verify_signatures = cfg.verify_signatures();
                let pbo_verifications_passed = stage4.pbo_verifications_passed;
                let pbo_verifications_rejected = stage4.pbo_verifications_rejected;
                let rcon_commands_handled = stage4.rcon_commands_handled;
                let anticheat_violations = stage4.total_anticheat_violations();
                let enforce_hooks_executed = stage4.enforce_hooks_executed;
                let mod_rpcs_handled = stage4.mod_rpcs_handled;
                let server_locked = stage4.server_locked;
                let ticks_u64 = tick_count as u64;
                let rep_tick = stage4.replication_tick_timing;
                let rep_disp = stage4.replication_dispatch_timing;
                let persist = stage4.persistence_timing;
                let transport = server.transport_telemetry();
                let rep_batches = stage4.replication_batches_dispatched;
                let rep_rel = stage4.replication_reliable_packets_sent;
                let rep_unrel = stage4.replication_unreliable_packets_sent;
                let rep_bytes = stage4.replication_wire_bytes_sent;
                http.update_nonblocking(|snap| {
                    snap.uptime_secs = uptime_secs;
                    snap.ticks = ticks_u64;
                    snap.p50_tick_us = p50_tick_us;
                    snap.p95_tick_us = p95_tick_us;
                    snap.p99_tick_us = p99_tick_us;
                    snap.max_tick_us = max_tick_us;
                    snap.players_online = players_online;
                    snap.players_spawned = players_spawned;
                    snap.remote_players_replicated = remote_players_replicated;
                    snap.creatures_spawned = creatures_spawned;
                    snap.world_objects_persisted = world_objects_persisted;
                    snap.ce_active_loot = stage4
                        .ce_loot_spawner
                        .as_ref()
                        .map_or(0, |s| s.active_item_count())
                        as u64;
                    snap.ce_expired_total = stage4.ce_expired_total;
                    snap.ce_restocked_total = stage4.ce_restocked_total;
                    snap.ce_active_events = stage4.dynamic_events.len() as u64;
                    snap.ce_events_expired_total = stage4.dynamic_events.expired_total;
                    snap.verify_signatures = verify_signatures;
                    snap.pbo_verifications_passed = pbo_verifications_passed;
                    snap.pbo_verifications_rejected = pbo_verifications_rejected;
                    snap.rcon_commands_handled = rcon_commands_handled;
                    snap.anticheat_violations = anticheat_violations;
                    snap.enforce_hooks_executed = enforce_hooks_executed;
                    snap.mod_rpcs_handled = mod_rpcs_handled;
                    snap.persistence_backups_enabled = persistence_backups;
                    snap.server_locked = server_locked;
                    snap.replication_tick_us_total = rep_tick.total_us;
                    snap.replication_tick_count = rep_tick.count;
                    snap.replication_tick_max_us = rep_tick.max_us;
                    snap.replication_dispatch_us_total = rep_disp.total_us;
                    snap.replication_dispatch_count = rep_disp.count;
                    snap.replication_dispatch_max_us = rep_disp.max_us;
                    snap.transport_encrypt_us_total = transport.transport_encrypt_ns / 1_000;
                    snap.transport_encrypt_count = transport.transport_encrypt_count;
                    snap.transport_encrypt_max_us = transport.transport_encrypt_max_ns / 1_000;
                    snap.transport_udp_send_us_total = transport.transport_udp_send_ns / 1_000;
                    snap.transport_udp_send_count = transport.transport_udp_send_count;
                    snap.transport_udp_send_max_us = transport.transport_udp_send_max_ns / 1_000;
                    snap.persistence_us_total = persist.total_us;
                    snap.persistence_count = persist.count;
                    snap.persistence_max_us = persist.max_us;
                    snap.replication_batches_dispatched = rep_batches;
                    snap.replication_reliable_packets_sent = rep_rel;
                    snap.replication_unreliable_packets_sent = rep_unrel;
                    snap.replication_wire_bytes_sent = rep_bytes;
                    snap.reliable_packets_acked = transport.reliable_packets_acked;
                    snap.reliable_unacked_inflight = transport.reliable_unacked_inflight;
                    snap.reliable_overflow_drops = transport.reliable_overflow_drops;
                    snap.reliable_retry_exhausted_drops = transport.reliable_retry_exhausted_drops;
                });
            }

            if let Some(reason) = stage4.shutdown_requested_reason.clone() {
                graceful_shutdown_reason = Some(reason);
                break;
            }
            if ctrl_c_requested() {
                graceful_shutdown_reason = Some("ctrl_c".to_owned());
                break;
            }

            let now = Instant::now();
            if now < next_tick_at {
                let rem = next_tick_at - now;
                let spin_guard = Duration::from_micros(150);
                if rem > spin_guard {
                    std::thread::sleep(rem - spin_guard);
                }
                while Instant::now() < next_tick_at {
                    std::hint::spin_loop();
                }
                next_tick_at += tick_dur;
            } else {
                next_tick_at += tick_dur;
                if next_tick_at + tick_dur * 4 < now {
                    next_tick_at = now + tick_dur;
                }
            }
        }
        Ok(())
    })();

    if let Some(gs) = steam_auth.as_mut() {
        gs.stop_advertising();
        // Best effort final SDK traffic before releasing the query socket.
        sdk_packets_sent += drain_steam_packets(gs, &query, &mut [0; 2048]).unwrap_or(0);
    }
    let final_transport = server.transport_telemetry();
    let shutdown_persist_start = Instant::now();
    stage4.flush_persistence_on_shutdown();
    let shutdown_persist_us = shutdown_persist_start
        .elapsed()
        .as_micros()
        .min(u64::MAX as u128) as u64;
    stage4.persistence_timing.record_us(shutdown_persist_us);
    let mut stopped = server.shutdown();
    let committed_sessions: Vec<_> = stopped
        .input
        .admission_policy()
        .retained
        .iter()
        .flatten()
        .map(|entry| entry.admission.session)
        .collect();
    for session in committed_sessions {
        stage4.on_session_disconnected(session);
        stopped.input.disconnect(session);
    }
    stage4.shutdown_persistence();
    for (steam_id, request_id) in stopped.input.drain_pending_steam_closures() {
        if let Some(gs) = steam_auth.as_mut() {
            gs.end_auth_session(steam_id);
        }
        let _ = stopped
            .input
            .mark_provider_stream_closed(steam_id, request_id);
    }
    let metrics_requests_served = metrics_http
        .as_ref()
        .map_or(0, MetricsHttpServer::requests_served);
    if let Some(mut http) = metrics_http.take() {
        http.stop();
    }
    file_logs.flush_all();
    drop(rcon);
    drop(stage4.battleye.take());
    drop(steam_auth);
    drop(stopped.input);
    drop(query);
    if graceful_shutdown_reason.is_none() && run_res.is_ok() {
        graceful_shutdown_reason = Some("duration_elapsed".to_owned());
    }

    let (_, _, p99_tick_us) = compute_tick_percentiles_us(&tick_us_ring, tick_count);

    let mut stopped_value = serde_json::json!({
        "mode": "dedicated_stopped",
        "steam_listing_activations": listing_activations,
        "steam_shared_packets_sent": sdk_packets_sent,
        "mission": stopped.mission,
        "persistence_dir": cfg.persistence_dir(),
        "events_count": journal.borrow().len(),
        "ticks": tick_count,
        "max_tick_us": max_tick_us,
        "p99_tick_us": p99_tick_us,
        "packets_drained": packets_drained_total,
        "verify_signatures": cfg.verify_signatures(),
        "pbo_verifications_passed": stage4.pbo_verifications_passed,
        "pbo_verifications_rejected": stage4.pbo_verifications_rejected,
        "last_pbo_reject_code": stage4.last_pbo_reject_code,
        "last_pbo_reject_reason": stage4.last_pbo_reject_reason,
        "rcon_commands_handled": stage4.rcon_commands_handled,
        "bans_enforced": stage4.bans_enforced,
        "whitelist_rejections": stage4.whitelist_rejections,
        "scheduled_messages_sent": stage4.scheduled_messages_sent,
        "mods_loaded": stage4.mods_loaded,
        "graceful_shutdown_reason": graceful_shutdown_reason,
        "creatures_spawned": stage4.creatures_spawned,
        "creatures_replicated": stage4.creatures_replicated,
        "ai_ticks": stage4.ai_ticks,
        "world_objects_persisted": stage4.world_objects_persisted,
        "combat_events": stage4.combat_events,
        "combat_hits_validated": stage4.combat_hits_validated,
        "combat_anticheat_denials": stage4.combat_anticheat_denials,
        "kills_recorded": stage4.kills_recorded,
        "respawns_completed": stage4.respawns_completed,
        "rate_limited_packets": stage4.rate_limited_packets,
        "max_client_state_reached": stage4.max_client_state_reached,
        "inputs_received": stage4.inputs_received,
        "batches_coalesced": stage4.batches_coalesced,
        "players_spawned": stage4.players_spawned,
        "remote_players_replicated": stage4.remote_players_replicated,
        "movement_updates_broadcast": stage4.movement_updates_broadcast,
        "door_events_broadcast": stage4.door_events_broadcast,
        "inventory_ops_applied": stage4.inventory_ops_applied,
        "von_frames_relayed": stage4.von_relay.stats().frames_relayed,
        "anticheat_violations": stage4.total_anticheat_violations(),
    });
    if let Some(obj) = stopped_value.as_object_mut() {
        obj.insert(
            "synthetic_peers".to_owned(),
            stage4.synthetic_peers.len().into(),
        );
        obj.insert("central_economy".to_owned(), serde_json::json!({
            "ce_active_loot": stage4.ce_loot_spawner.as_ref().map_or(0, |s| s.active_item_count()) as u64,
            "ce_expired_total": stage4.ce_expired_total,
            "ce_restocked_total": stage4.ce_restocked_total,
            "ce_active_events": stage4.dynamic_events.len() as u64,
            "ce_events_expired_total": stage4.dynamic_events.expired_total,
        }));
        obj.insert(
            "transfer_telemetry".to_owned(),
            serde_json::json!({
                "transport_timing_enabled": final_transport.timing_enabled,
                "replication_batches_dispatched": stage4.replication_batches_dispatched,
                "replication_reliable_packets_sent": stage4.replication_reliable_packets_sent,
                "replication_unreliable_packets_sent": stage4.replication_unreliable_packets_sent,
                "replication_wire_bytes_sent": stage4.replication_wire_bytes_sent,
                "reliable_packets_acked": final_transport.reliable_packets_acked,
                "reliable_unacked_inflight": final_transport.reliable_unacked_inflight,
                "reliable_overflow_drops": final_transport.reliable_overflow_drops,
                "reliable_retry_exhausted_drops": final_transport.reliable_retry_exhausted_drops,
                "replication_tick_us_total": stage4.replication_tick_timing.total_us,
                "replication_tick_count": stage4.replication_tick_timing.count,
                "replication_tick_max_us": stage4.replication_tick_timing.max_us,
                "replication_dispatch_us_total": stage4.replication_dispatch_timing.total_us,
                "replication_dispatch_count": stage4.replication_dispatch_timing.count,
                "replication_dispatch_max_us": stage4.replication_dispatch_timing.max_us,
                "transport_encrypt_us_total": final_transport.transport_encrypt_ns / 1_000,
                "transport_encrypt_count": final_transport.transport_encrypt_count,
                "transport_encrypt_max_us": final_transport.transport_encrypt_max_ns / 1_000,
                "transport_udp_send_us_total": final_transport.transport_udp_send_ns / 1_000,
                "transport_udp_send_count": final_transport.transport_udp_send_count,
                "transport_udp_send_max_us": final_transport.transport_udp_send_max_ns / 1_000,
                "persistence_us_total": stage4.persistence_timing.total_us,
                "persistence_count": stage4.persistence_timing.count,
                "persistence_max_us": stage4.persistence_timing.max_us,
            }),
        );
        obj.insert(
            "enforce_hooks_executed".to_owned(),
            serde_json::json!(stage4.enforce_hooks_executed),
        );
        obj.insert(
            "mod_rpcs_handled".to_owned(),
            serde_json::json!(stage4.mod_rpcs_handled),
        );
        obj.insert(
            "mod_rpcs_denied".to_owned(),
            serde_json::json!(stage4.mod_rpcs_denied),
        );
        obj.insert(
            "economy_overrides_loaded".to_owned(),
            serde_json::json!(stage4.economy_overrides_loaded),
        );
        obj.insert(
            "metrics_requests_served".to_owned(),
            serde_json::json!(metrics_requests_served),
        );
        obj.insert(
            "persistence_backups".to_owned(),
            serde_json::json!(persistence_backups),
        );
        obj.insert(
            "server_locked".to_owned(),
            serde_json::json!(stage4.server_locked),
        );
    }
    let emit_res = emit(&diagnostic_record(&stopped_value)?);
    match (run_res, emit_res) {
        (Err(e), _) => Err(e),
        (Ok(()), Err(e)) => Err(e.into()),
        (Ok(()), Ok(())) => Ok(()),
    }
}

pub(super) const STORAGE_BUNDLE_SCHEMA: &str = "dayz-rust.storage-bundle.v1";

fn compute_tick_percentiles_us(ring: &[u64; 1024], tick_count: usize) -> (u64, u64, u64) {
    let sample_len = tick_count.min(ring.len());
    if sample_len == 0 {
        return (0, 0, 0);
    }
    let mut scratch = [0u64; 1024];
    scratch[..sample_len].copy_from_slice(&ring[..sample_len]);
    scratch[..sample_len].sort_unstable();
    let last = sample_len - 1;
    (
        scratch[(last * 50) / 100],
        scratch[(last * 95) / 100],
        scratch[(last * 99) / 100],
    )
}

pub(super) fn run_export_json(
    storage_dir: &Path,
    out_json_path: &Path,
) -> Result<(), Box<dyn Error>> {
    let players_db = FilePlayersDb::open(storage_dir)?;
    let world_store = WorldObjectStore::open(storage_dir)?;
    let players_json_raw = players_db.export_json()?;
    let world_json_raw = world_store.export_json()?;
    let players_value: serde_json::Value = serde_json::from_str(&players_json_raw)?;
    let world_value: serde_json::Value = serde_json::from_str(&world_json_raw)?;
    let bundle = serde_json::json!({
        "schema": STORAGE_BUNDLE_SCHEMA,
        "players": players_value,
        "world_objects": world_value,
    });
    let encoded = serde_json::to_string_pretty(&bundle)?;
    if let Some(parent) = out_json_path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent)?;
    }
    let tmp_path = out_json_path.with_extension("json.tmp");
    std::fs::write(&tmp_path, encoded.as_bytes())?;
    std::fs::rename(&tmp_path, out_json_path)?;
    let players_count = players_value
        .get("players")
        .and_then(serde_json::Value::as_array)
        .map_or(0, Vec::len);
    emit(&diagnostic_record(&serde_json::json!({
        "mode": "export_json",
        "schema": STORAGE_BUNDLE_SCHEMA,
        "storage_dir": storage_dir,
        "out_json": out_json_path,
        "players": players_count,
        "world_objects": world_store.len(),
    }))?)?;
    Ok(())
}

pub(super) fn run_import_json(
    in_json_path: &Path,
    storage_dir: &Path,
) -> Result<(), Box<dyn Error>> {
    let raw = std::fs::read_to_string(in_json_path)?;
    let parsed: serde_json::Value = serde_json::from_str(&raw)?;
    let schema = parsed
        .get("schema")
        .and_then(serde_json::Value::as_str)
        .unwrap_or_default();
    if schema != STORAGE_BUNDLE_SCHEMA {
        return Err(format!(
            "unsupported storage bundle schema '{schema}', expected '{STORAGE_BUNDLE_SCHEMA}'"
        )
        .into());
    }
    let players_val = parsed
        .get("players")
        .ok_or("storage bundle missing 'players' object")?;
    let world_val = parsed
        .get("world_objects")
        .ok_or("storage bundle missing 'world_objects' object")?;
    let players_str = serde_json::to_string(players_val)?;
    let world_str = serde_json::to_string(world_val)?;

    let mut players_db = FilePlayersDb::open(storage_dir)?;
    let mut world_store = WorldObjectStore::open(storage_dir)?;
    let players_imported = players_db.import_json_str(&players_str)?;
    players_db.flush()?;
    let world_objects_imported = world_store.import_json_str(&world_str)?;
    emit(&diagnostic_record(&serde_json::json!({
        "mode": "import_json",
        "schema": STORAGE_BUNDLE_SCHEMA,
        "storage_dir": storage_dir,
        "in_json": in_json_path,
        "players_imported": players_imported,
        "world_objects_imported": world_objects_imported,
    }))?)?;
    Ok(())
}

pub(super) fn run_import_vanilla(
    vanilla_storage_dir: &Path,
    rust_storage_dir: &Path,
) -> Result<(), Box<dyn Error>> {
    let report =
        VanillaStorageMigrator::import_vanilla_storage(vanilla_storage_dir, rust_storage_dir)?;
    emit(&diagnostic_record(&serde_json::json!({
        "mode": "import_vanilla",
        "vanilla_storage_dir": vanilla_storage_dir,
        "rust_storage_dir": rust_storage_dir,
        "players_migrated": report.players_migrated,
        "legacy_uids_normalized": report.legacy_uids_normalized,
        "type_entries_migrated": report.type_entries_migrated,
        "world_items_migrated": report.world_items_migrated,
        "containers_migrated": report.containers_migrated,
        "vehicles_migrated": report.vehicles_migrated,
        "players_db_present": report.players_db_present,
        "types_bin_present": report.types_bin_present,
        "vehicles_bin_present": report.vehicles_bin_present,
    }))?)?;
    Ok(())
}

pub(super) fn run_export_vanilla(
    rust_storage_dir: &Path,
    vanilla_storage_dir: &Path,
) -> Result<(), Box<dyn Error>> {
    let report =
        VanillaStorageMigrator::export_vanilla_storage(rust_storage_dir, vanilla_storage_dir)?;
    emit(&diagnostic_record(&serde_json::json!({
        "mode": "export_vanilla",
        "rust_storage_dir": rust_storage_dir,
        "vanilla_storage_dir": vanilla_storage_dir,
        "players_migrated": report.players_migrated,
        "legacy_uids_normalized": report.legacy_uids_normalized,
        "type_entries_migrated": report.type_entries_migrated,
        "world_items_migrated": report.world_items_migrated,
        "containers_migrated": report.containers_migrated,
        "vehicles_migrated": report.vehicles_migrated,
        "players_db_present": report.players_db_present,
        "types_bin_present": report.types_bin_present,
        "vehicles_bin_present": report.vehicles_bin_present,
    }))?)?;
    Ok(())
}
