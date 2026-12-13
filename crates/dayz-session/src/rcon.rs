//! BattlEye RCON (`BERCon` v2 UDP) server, packet codec, CRC32 LUT, and non-blocking UDP endpoint.
//!
//! Wire envelope (`BEServer_x64.dll` / DayZ `1.30.164423`):
//! `[0x42 ('B'), 0x45 ('E'), crc32_le[4], 0xFF, type, payload...]`
//! where `crc32_le` is standard IEEE CRC-32 (`0xEDB88320`) over `[0xFF, type, payload...]`.

use std::collections::{HashMap, VecDeque};
use std::fmt;
use std::io;
use std::net::{IpAddr, SocketAddr, UdpSocket};

pub const RCON_MAGIC_0: u8 = b'B';
pub const RCON_MAGIC_1: u8 = b'E';
pub const RCON_HEADER_FLAG: u8 = 0xFF;
pub const RCON_HEADER_LEN: usize = 7; // "BE" (2) + CRC32 (4) + 0xFF (1)
pub const RCON_MIN_PACKET_LEN: usize = 8; // header (7) + packet_type (1)
pub const RCON_MAX_UDP_PACKET_LEN: usize = 4096;
pub const RCON_DEFAULT_CHUNK_BYTES: usize = 1024;
pub const RCON_MAX_MULTIPART_CHUNKS: usize = 255;
pub const RCON_MAX_RESPONSE_BYTES: usize = RCON_DEFAULT_CHUNK_BYTES * RCON_MAX_MULTIPART_CHUNKS;
pub const RCON_MAX_PASSWORD_LEN: usize = 32;
pub const RCON_DEFAULT_MAX_ADMINS: usize = 16;
pub const RCON_DEFAULT_IDLE_TIMEOUT_MS: u64 = 45_000;
pub const RCON_DEFAULT_SERVER_MSG_RETRANSMIT_MS: u64 = 2_000;
pub const RCON_DEFAULT_SERVER_MSG_MAX_RETRIES: u8 = 5;
pub const RCON_DEFAULT_MAX_PENDING_SERVER_MSGS: usize = 32;
pub const RCON_DEFAULT_MAX_FAILED_AUTH_TRACKED: usize = 4096;
pub const RCON_BASE_AUTH_BACKOFF_MS: u64 = 1_000;
pub const RCON_MAX_AUTH_BACKOFF_SHIFT: u32 = 6; // 64s cap

pub const PACKET_TYPE_LOGIN: u8 = 0x00;
pub const PACKET_TYPE_COMMAND: u8 = 0x01;
pub const PACKET_TYPE_SERVER_MESSAGE: u8 = 0x02;

const fn build_crc32_tables() -> [[u32; 256]; 8] {
    let mut tables = [[0u32; 256]; 8];
    let mut i = 0usize;
    while i < 256 {
        let mut crc = i as u32;
        let mut bit = 0;
        while bit < 8 {
            crc = if (crc & 1) != 0 {
                (crc >> 1) ^ 0xEDB8_8320
            } else {
                crc >> 1
            };
            bit += 1;
        }
        tables[0][i] = crc;
        i += 1;
    }
    let mut t = 1usize;
    while t < 8 {
        let mut j = 0usize;
        while j < 256 {
            let prev = tables[t - 1][j];
            tables[t][j] = (prev >> 8) ^ tables[0][(prev & 0xFF) as usize];
            j += 1;
        }
        t += 1;
    }
    tables
}

const CRC32_SLICE8: [[u32; 256]; 8] = build_crc32_tables();

/// Compile-time 256-entry IEEE CRC-32 (`0xEDB88320`) lookup table.
pub const CRC32_TABLE: [u32; 256] = CRC32_SLICE8[0];

/// Running IEEE CRC-32 state after feeding `[RCON_HEADER_FLAG (0xFF)]` into `0xFFFF_FFFF`:
/// `((0xFFFF_FFFF ^ 0xFF) & 0xFF) == 0`, `CRC32_TABLE[0] == 0`, so `(0xFFFF_FFFF >> 8) == 0x00FF_FFFF`.
const CRC32_STATE_AFTER_FF: u32 = 0x00FF_FFFF;

#[inline(never)]
fn crc32_ieee_update_slice8(mut crc: u32, data: &[u8]) -> u32 {
    let (chunks, rem) = data.as_chunks::<8>();
    for chunk in chunks {
        let lo = crc ^ u32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]);
        let hi = u32::from_le_bytes([chunk[4], chunk[5], chunk[6], chunk[7]]);
        crc = CRC32_SLICE8[7][(lo & 0xFF) as usize]
            ^ CRC32_SLICE8[6][((lo >> 8) & 0xFF) as usize]
            ^ CRC32_SLICE8[5][((lo >> 16) & 0xFF) as usize]
            ^ CRC32_SLICE8[4][(lo >> 24) as usize]
            ^ CRC32_SLICE8[3][(hi & 0xFF) as usize]
            ^ CRC32_SLICE8[2][((hi >> 8) & 0xFF) as usize]
            ^ CRC32_SLICE8[1][((hi >> 16) & 0xFF) as usize]
            ^ CRC32_SLICE8[0][(hi >> 24) as usize];
    }
    for &byte in rem {
        let idx = ((crc ^ u32::from(byte)) & 0xFF) as usize;
        crc = (crc >> 8) ^ CRC32_TABLE[idx];
    }
    crc
}

#[inline]
fn crc32_ieee_update(mut crc: u32, data: &[u8]) -> u32 {
    if data.len() < 8 {
        for &byte in data {
            let idx = ((crc ^ u32::from(byte)) & 0xFF) as usize;
            crc = (crc >> 8) ^ CRC32_TABLE[idx];
        }
        return crc;
    }
    crc32_ieee_update_slice8(crc, data)
}

/// Computes standard IEEE CRC-32 (`0xEDB88320`) using a tiny inline 1-byte LUT
/// fast path for short buffers (`< 8` bytes) and slicing-by-8 for `>= 8` bytes.
#[inline]
pub fn crc32_ieee(data: &[u8]) -> u32 {
    !crc32_ieee_update(0xFFFF_FFFF_u32, data)
}

#[inline]
pub fn verify_rcon_crc32(frame: &[u8]) -> Result<&[u8], BeRconFrameError> {
    if frame.len() < RCON_MIN_PACKET_LEN {
        return Err(BeRconFrameError::Truncated);
    }
    if frame[0] != RCON_MAGIC_0 || frame[1] != RCON_MAGIC_1 || frame[6] != RCON_HEADER_FLAG {
        return Err(BeRconFrameError::InvalidMagic);
    }
    let declared = u32::from_le_bytes([frame[2], frame[3], frame[4], frame[5]]);
    let computed = crc32_ieee(&frame[6..]);
    if declared != computed {
        return Err(BeRconFrameError::CrcMismatch {
            declared,
            computed,
        });
    }
    Ok(&frame[7..])
}

/// Constant-time-friendly length+byte fold comparison.
#[inline]
fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    let max_len = a.len().max(b.len());
    let mut diff = a.len() ^ b.len();
    for i in 0..max_len {
        let ab = if i < a.len() { a[i] } else { 0 };
        let bb = if i < b.len() { b[i] } else { 0 };
        diff |= usize::from(ab ^ bb);
    }
    diff == 0
}

/// Encodes a single `BERCon` v2 frame into a caller-provided slice without allocating.
/// `body` starts at the packet type byte (i.e. `[packet_type, ...]`).
///
/// Computes the CRC-32 directly over `(0xFF, packet_type, body)` in registers and
/// from the read-only `body` slice before writing the 8-byte header in a single
/// store, eliminating store-to-load forwarding stalls on small frames.
#[inline]
pub fn write_rcon_frame_into(out: &mut [u8], packet_type: u8, body: &[u8]) -> Option<usize> {
    let total_len = RCON_MIN_PACKET_LEN.checked_add(body.len())?;
    if total_len > RCON_MAX_UDP_PACKET_LEN || out.len() < total_len {
        return None;
    }
    let crc = (CRC32_STATE_AFTER_FF >> 8)
        ^ CRC32_TABLE[(0xFF ^ usize::from(packet_type)) & 0xFF];
    let crc = !crc32_ieee_update(crc, body);
    let crc_bytes = crc.to_le_bytes();
    let header = [
        RCON_MAGIC_0,
        RCON_MAGIC_1,
        crc_bytes[0],
        crc_bytes[1],
        crc_bytes[2],
        crc_bytes[3],
        RCON_HEADER_FLAG,
        packet_type,
    ];
    let dst = &mut out[..total_len];
    dst[..8].copy_from_slice(&header);
    if body.len() == 1 {
        dst[8] = body[0];
    } else {
        dst[8..].copy_from_slice(body);
    }
    Some(total_len)
}

pub fn encode_rcon_frame_vec(packet_type: u8, body: &[u8]) -> Option<Vec<u8>> {
    let total_len = RCON_MIN_PACKET_LEN.checked_add(body.len())?;
    if total_len > RCON_MAX_UDP_PACKET_LEN {
        return None;
    }
    let mut buf = vec![0u8; total_len];
    let written = write_rcon_frame_into(&mut buf, packet_type, body)?;
    buf.truncate(written);
    Some(buf)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BeRconFrameError {
    Truncated,
    InvalidMagic,
    CrcMismatch { declared: u32, computed: u32 },
    UnsupportedPacketType(u8),
    InvalidMultipartHeader,
    InvalidUtf8,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BeRconCommand {
    Commands,
    Admins,
    Version,
    Players,
    Say {
        target: i32,
        message: String,
    },
    Kick {
        player_id: u32,
        reason: String,
    },
    Ban {
        player_id: u32,
        minutes: u32,
        reason: String,
    },
    BanIp {
        player_id: u32,
        minutes: u32,
        reason: String,
    },
    AddBan {
        uid: String,
        minutes: u32,
        reason: String,
    },
    Bans,
    RemoveBan {
        index: usize,
    },
    ReloadBans,
    Missions,
    Lock,
    Unlock,
    Shutdown,
    Restart,
    MaxPing(u32),
    Unknown(String),
}

#[inline]
fn is_ascii_ws_or_nul(b: u8) -> bool {
    matches!(b, b' ' | b'\t' | b'\n' | b'\r' | 0x0B | 0x0C | 0x00)
}

#[inline]
fn trim_ws_and_nul(s: &str) -> &str {
    let bytes = s.as_bytes();
    let mut start = 0;
    let mut end = bytes.len();
    while start < end && is_ascii_ws_or_nul(bytes[start]) {
        start += 1;
    }
    while end > start && is_ascii_ws_or_nul(bytes[end - 1]) {
        end -= 1;
    }
    let slice = &s[start..end];
    if slice.is_ascii() {
        slice
    } else {
        slice.trim_matches(|c: char| c.is_whitespace() || c == '\0')
    }
}

impl BeRconCommand {
    pub fn parse(raw: &str) -> Self {
        let trimmed = trim_ws_and_nul(raw);
        if trimmed.is_empty() {
            return Self::Unknown(String::new());
        }
        // Per BEServer_x64.dll 0x18000C716: strip leading '/' when present before dispatching.
        let has_slash_prefix = trimmed.as_bytes()[0] == b'/';
        let normalized = if has_slash_prefix {
            trim_start_ws(&trimmed[1..])
        } else {
            trimmed
        };
        let (verb, rest) = split_first_token(normalized);
        let vb = verb.as_bytes();
        if vb.is_empty() {
            return Self::Unknown(trimmed.to_owned());
        }
        match (vb.len(), vb[0].to_ascii_lowercase()) {
            (3, b's') if verb.eq_ignore_ascii_case("say") => {
                let (target_tok, msg) = split_first_token(rest);
                if let Ok(target) = target_tok.parse::<i32>()
                    && !msg.is_empty()
                {
                    return Self::Say {
                        target,
                        message: msg.to_owned(),
                    };
                }
            }
            (3, b'b') if verb.eq_ignore_ascii_case("ban") => {
                let (id_tok, after_id) = split_first_token(rest);
                let (min_tok, reason) = split_first_token(after_id);
                if let (Ok(player_id), Ok(minutes)) =
                    (id_tok.parse::<u32>(), min_tok.parse::<u32>())
                {
                    return Self::Ban {
                        player_id,
                        minutes,
                        reason: reason.to_owned(),
                    };
                }
            }
            (4, b'k') if verb.eq_ignore_ascii_case("kick") => {
                let (id_tok, reason) = split_first_token(rest);
                if let Ok(player_id) = id_tok.parse::<u32>() {
                    return Self::Kick {
                        player_id,
                        reason: reason.to_owned(),
                    };
                }
            }
            (4, b'b') if rest.is_empty() && verb.eq_ignore_ascii_case("bans") => {
                return Self::Bans;
            }
            (4, b'l') if has_slash_prefix && rest.is_empty() && verb.eq_ignore_ascii_case("lock") =>
            {
                return Self::Lock;
            }
            (5, b'#') if rest.is_empty() && verb.eq_ignore_ascii_case("#lock") => {
                return Self::Lock;
            }
            (5, b'b') if verb.eq_ignore_ascii_case("banip") => {
                let (id_tok, after_id) = split_first_token(rest);
                let (min_tok, reason) = split_first_token(after_id);
                if let (Ok(player_id), Ok(minutes)) =
                    (id_tok.parse::<u32>(), min_tok.parse::<u32>())
                {
                    return Self::BanIp {
                        player_id,
                        minutes,
                        reason: reason.to_owned(),
                    };
                }
            }
            (6, b'a') => {
                if rest.is_empty() && verb.eq_ignore_ascii_case("admins") {
                    return Self::Admins;
                }
                if verb.eq_ignore_ascii_case("addban") {
                    let (uid_tok, after_uid) = split_first_token(rest);
                    let (min_tok, reason) = split_first_token(after_uid);
                    if !uid_tok.is_empty()
                        && let Ok(minutes) = min_tok.parse::<u32>()
                    {
                        return Self::AddBan {
                            uid: uid_tok.to_owned(),
                            minutes,
                            reason: reason.to_owned(),
                        };
                    }
                }
            }
            (6, b'u')
                if has_slash_prefix && rest.is_empty() && verb.eq_ignore_ascii_case("unlock") =>
            {
                return Self::Unlock;
            }
            (7, b'p') if rest.is_empty() && verb.eq_ignore_ascii_case("players") => {
                return Self::Players;
            }
            (7, b'v') if rest.is_empty() && verb.eq_ignore_ascii_case("version") => {
                return Self::Version;
            }
            (7, b'm') if verb.eq_ignore_ascii_case("maxping") => {
                let (ms_tok, extra) = split_first_token(rest);
                if extra.is_empty()
                    && let Ok(ms) = ms_tok.parse::<u32>()
                {
                    return Self::MaxPing(ms);
                }
            }
            (7, b'#') if rest.is_empty() && verb.eq_ignore_ascii_case("#unlock") => {
                return Self::Unlock;
            }
            (7, b'r')
                if has_slash_prefix && rest.is_empty() && verb.eq_ignore_ascii_case("restart") =>
            {
                return Self::Restart;
            }
            (8, b'c') if rest.is_empty() && verb.eq_ignore_ascii_case("commands") => {
                return Self::Commands;
            }
            (8, b'l') if rest.is_empty() && verb.eq_ignore_ascii_case("loadbans") => {
                return Self::ReloadBans;
            }
            (8, b'm') if rest.is_empty() && verb.eq_ignore_ascii_case("missions") => {
                return Self::Missions;
            }
            (8, b'#') if rest.is_empty() && verb.eq_ignore_ascii_case("#restart") => {
                return Self::Restart;
            }
            (8, b's')
                if has_slash_prefix && rest.is_empty() && verb.eq_ignore_ascii_case("shutdown") =>
            {
                return Self::Shutdown;
            }
            (9, b'#') if rest.is_empty() && verb.eq_ignore_ascii_case("#shutdown") => {
                return Self::Shutdown;
            }
            (9, b'r') if verb.eq_ignore_ascii_case("removeban") => {
                let (idx_tok, extra) = split_first_token(rest);
                if extra.is_empty()
                    && let Ok(index) = idx_tok.parse::<usize>()
                {
                    return Self::RemoveBan { index };
                }
            }
            (10, b'r') if rest.is_empty() && verb.eq_ignore_ascii_case("reloadbans") => {
                return Self::ReloadBans;
            }
            _ => {}
        }
        Self::Unknown(trimmed.to_owned())
    }
}

#[inline]
fn trim_start_ws(s: &str) -> &str {
    let bytes = s.as_bytes();
    let mut start = 0;
    while start < bytes.len() && bytes[start].is_ascii_whitespace() {
        start += 1;
    }
    let rest = &s[start..];
    if rest.as_bytes().first().is_none_or(|&b| b < 0x80) {
        rest
    } else {
        rest.trim_start()
    }
}

#[inline]
fn split_first_token(s: &str) -> (&str, &str) {
    let trimmed = trim_start_ws(s);
    let bytes = trimmed.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if b < 0x80 {
            if b.is_ascii_whitespace() {
                return (&trimmed[..i], trim_start_ws(&trimmed[i + 1..]));
            }
            i += 1;
        } else {
            return match trimmed[i..].find(char::is_whitespace) {
                Some(rel) => {
                    let idx = i + rel;
                    (&trimmed[..idx], trimmed[idx..].trim_start())
                }
                None => (trimmed, ""),
            };
        }
    }
    (trimmed, "")
}

#[derive(Clone, PartialEq, Eq)]
pub struct BeRconConfig {
    password: String,
    pub max_admins: usize,
    pub idle_timeout_ms: u64,
    pub max_chunk_bytes: usize,
    pub server_msg_retransmit_ms: u64,
    pub server_msg_max_retries: u8,
    pub allowed_ips: Vec<IpAddr>,
}

impl Default for BeRconConfig {
    fn default() -> Self {
        Self {
            password: String::new(),
            max_admins: RCON_DEFAULT_MAX_ADMINS,
            idle_timeout_ms: RCON_DEFAULT_IDLE_TIMEOUT_MS,
            max_chunk_bytes: RCON_DEFAULT_CHUNK_BYTES,
            server_msg_retransmit_ms: RCON_DEFAULT_SERVER_MSG_RETRANSMIT_MS,
            server_msg_max_retries: RCON_DEFAULT_SERVER_MSG_MAX_RETRIES,
            allowed_ips: Vec::new(),
        }
    }
}

impl fmt::Debug for BeRconConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("BeRconConfig")
            .field("password_set", &!self.password.trim().is_empty())
            .field("password_len", &self.password.len())
            .field("max_admins", &self.max_admins)
            .field("idle_timeout_ms", &self.idle_timeout_ms)
            .field("max_chunk_bytes", &self.max_chunk_bytes)
            .finish()
    }
}

impl BeRconConfig {
    pub fn new(password: impl Into<String>) -> Self {
        Self {
            password: password.into(),
            ..Self::default()
        }
    }

    pub fn is_enabled(&self) -> bool {
        !self.password.trim().is_empty() && self.max_admins > 0
    }

    pub fn password_len(&self) -> usize {
        self.password.len()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BeRconOutboundPacket {
    pub target: SocketAddr,
    pub bytes: Vec<u8>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BeRconEvent {
    IgnoredInvalidPacket(BeRconFrameError),
    LoginAccepted {
        admin: SocketAddr,
    },
    LoginDenied {
        source: SocketAddr,
        locked_out: bool,
    },
    UnauthenticatedPacket {
        source: SocketAddr,
        packet_type: u8,
    },
    OutOfWindowSequence {
        admin: SocketAddr,
        seq: u8,
        expected_seq: u8,
    },
    Keepalive {
        admin: SocketAddr,
        seq: u8,
    },
    Command {
        admin: SocketAddr,
        seq: u8,
        command: BeRconCommand,
    },
    ServerMessageAcked {
        admin: SocketAddr,
        seq: u8,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
struct FailedAuthState {
    failures: u32,
    locked_until_ms: u64,
    last_attempt_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct PendingServerMessage {
    seq: u8,
    frame: Vec<u8>,
    last_sent_ms: u64,
    retries: u8,
}

#[derive(Debug, Clone)]
struct AdminSession {
    addr: SocketAddr,
    last_activity_ms: u64,
    last_rx_seq: u8,
    next_server_seq: u8,
    pending_server_msgs: VecDeque<PendingServerMessage>,
}

impl AdminSession {
    fn new(addr: SocketAddr, now_ms: u64) -> Self {
        Self {
            addr,
            last_activity_ms: now_ms,
            last_rx_seq: 0xFF,
            next_server_seq: 0,
            pending_server_msgs: VecDeque::new(),
        }
    }
}

/// Pure sans-I/O BattlEye RCON v2 protocol state machine.
pub struct BeRconServer {
    config: BeRconConfig,
    admins: Vec<AdminSession>,
    failed_auth: HashMap<IpAddr, FailedAuthState>,
    commands_handled: u64,
}

impl fmt::Debug for BeRconServer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("BeRconServer")
            .field("config", &self.config)
            .field("admin_count", &self.admins.len())
            .field("failed_auth_tracked", &self.failed_auth.len())
            .field("commands_handled", &self.commands_handled)
            .finish()
    }
}

impl BeRconServer {
    pub fn new(config: BeRconConfig) -> Self {
        Self {
            config,
            admins: Vec::with_capacity(RCON_DEFAULT_MAX_ADMINS),
            failed_auth: HashMap::new(),
            commands_handled: 0,
        }
    }

    pub fn config(&self) -> &BeRconConfig {
        &self.config
    }

    pub fn is_enabled(&self) -> bool {
        self.config.is_enabled()
    }

    pub fn admin_count(&self) -> usize {
        self.admins.len()
    }

    pub fn commands_handled(&self) -> u64 {
        self.commands_handled
    }

    pub fn is_authenticated(&self, addr: &SocketAddr) -> bool {
        self.admins.iter().any(|a| &a.addr == addr)
    }

    pub fn is_ip_allowed(&self, addr: &SocketAddr) -> bool {
        self.config.allowed_ips.is_empty() || self.config.allowed_ips.contains(&addr.ip())
    }

    pub fn is_ip_locked_out(&self, addr: &SocketAddr, now_ms: u64) -> bool {
        self.failed_auth
            .get(&addr.ip())
            .is_some_and(|st| now_ms < st.locked_until_ms)
    }

    /// Formats the BattlEye `admins` response matching `BEServer_x64.dll` (`0x180006A9F..0x180006B45`).
    pub fn format_admins_response(&self) -> String {
        use std::fmt::Write;
        let mut out = String::from(
            "Connected RCon admins:\n[#] [IP Address]:[Port]\n-----------------------------",
        );
        for (idx, admin) in self.admins.iter().enumerate() {
            let _ = write!(out, "\n{} {}:{}", idx, admin.addr.ip(), admin.addr.port());
        }
        out
    }

    /// Prunes admins idle for `>= idle_timeout_ms` and retransmits unacked `0x02` ServerMessages.
    pub fn tick(&mut self, now_ms: u64, out: &mut Vec<BeRconOutboundPacket>) -> usize {
        if self.admins.is_empty() {
            return 0;
        }
        let timeout = self.config.idle_timeout_ms;
        let before = self.admins.len();
        self.admins
            .retain(|admin| now_ms.saturating_sub(admin.last_activity_ms) < timeout);
        let pruned = before.saturating_sub(self.admins.len());

        let retransmit_ms = self.config.server_msg_retransmit_ms;
        let max_retries = self.config.server_msg_max_retries;
        for admin in &mut self.admins {
            admin.pending_server_msgs.retain_mut(|msg| {
                if now_ms.saturating_sub(msg.last_sent_ms) >= retransmit_ms {
                    if msg.retries >= max_retries {
                        return false;
                    }
                    msg.retries += 1;
                    msg.last_sent_ms = now_ms;
                    out.push(BeRconOutboundPacket {
                        target: admin.addr,
                        bytes: msg.frame.clone(),
                    });
                }
                true
            });
        }

        pruned
    }

    /// Processes a single incoming UDP datagram. Single-frame hot replies can be written
    /// directly via `reply_sink` using caller-owned stack scratch memory (zero heap allocation).
    pub fn handle_datagram_into<F>(
        &mut self,
        source: SocketAddr,
        frame: &[u8],
        now_ms: u64,
        scratch: &mut [u8; 2048],
        mut reply_sink: F,
    ) -> BeRconEvent
    where
        F: FnMut(SocketAddr, &[u8]),
    {
        if !self.is_ip_allowed(&source) {
            return BeRconEvent::LoginDenied {
                source,
                locked_out: false,
            };
        }
        let payload = match verify_rcon_crc32(frame) {
            Ok(p) => p,
            Err(err) => return BeRconEvent::IgnoredInvalidPacket(err),
        };
        let packet_type = payload[0];
        let body = &payload[1..];

        match packet_type {
            PACKET_TYPE_LOGIN => self.handle_login(source, body, now_ms, scratch, &mut reply_sink),
            PACKET_TYPE_COMMAND => {
                let Some(admin_idx) = self.refresh_admin(source, now_ms) else {
                    return BeRconEvent::UnauthenticatedPacket {
                        source,
                        packet_type,
                    };
                };
                let Some(&seq) = body.first() else {
                    return BeRconEvent::IgnoredInvalidPacket(BeRconFrameError::Truncated);
                };
                let last_rx_seq = self.admins[admin_idx].last_rx_seq;
                let expected_seq = last_rx_seq.wrapping_add(1);
                if seq != expected_seq && seq != last_rx_seq {
                    return BeRconEvent::OutOfWindowSequence {
                        admin: source,
                        seq,
                        expected_seq,
                    };
                }
                self.admins[admin_idx].last_rx_seq = seq;

                let cmd_bytes = &body[1..];
                if cmd_bytes.is_empty() {
                    if let Some(len) = write_rcon_frame_into(scratch, PACKET_TYPE_COMMAND, &[seq]) {
                        reply_sink(source, &scratch[..len]);
                    }
                    return BeRconEvent::Keepalive { admin: source, seq };
                }
                let Ok(cmd_str) = core::str::from_utf8(cmd_bytes) else {
                    return BeRconEvent::IgnoredInvalidPacket(BeRconFrameError::InvalidUtf8);
                };
                self.commands_handled = self.commands_handled.saturating_add(1);
                BeRconEvent::Command {
                    admin: source,
                    seq,
                    command: BeRconCommand::parse(cmd_str.trim_end_matches('\0')),
                }
            }
            PACKET_TYPE_SERVER_MESSAGE => {
                let Some(admin_idx) = self.refresh_admin(source, now_ms) else {
                    return BeRconEvent::UnauthenticatedPacket {
                        source,
                        packet_type,
                    };
                };
                let Some(&seq) = body.first() else {
                    return BeRconEvent::IgnoredInvalidPacket(BeRconFrameError::Truncated);
                };
                self.admins[admin_idx]
                    .pending_server_msgs
                    .retain(|m| m.seq != seq);
                BeRconEvent::ServerMessageAcked { admin: source, seq }
            }
            other => BeRconEvent::IgnoredInvalidPacket(BeRconFrameError::UnsupportedPacketType(other)),
        }
    }

    /// Convenience wrapper collecting any immediate reply packet into `out`.
    pub fn handle_datagram(
        &mut self,
        source: SocketAddr,
        frame: &[u8],
        now_ms: u64,
        out: &mut Vec<BeRconOutboundPacket>,
    ) -> BeRconEvent {
        let mut scratch = [0u8; 2048];
        self.handle_datagram_into(source, frame, now_ms, &mut scratch, |target, bytes| {
            out.push(BeRconOutboundPacket {
                target,
                bytes: bytes.to_vec(),
            });
        })
    }

    /// Encodes and emits command reply `0x01 <seq> <response>` (or multipart `0x00 <count> <idx> <chunk>`
    /// when `response.len() > max_chunk_bytes`).
    pub fn write_command_response_into<F>(
        &self,
        target: SocketAddr,
        seq: u8,
        response: &[u8],
        scratch: &mut [u8; 2048],
        mut reply_sink: F,
    ) where
        F: FnMut(SocketAddr, &[u8]),
    {
        let max_chunk = self
            .config
            .max_chunk_bytes
            .clamp(64, RCON_MAX_UDP_PACKET_LEN - 16)
            .min(scratch.len().saturating_sub(16));
        let crc_after_type = (CRC32_STATE_AFTER_FF >> 8)
            ^ CRC32_TABLE[(0xFF ^ usize::from(PACKET_TYPE_COMMAND)) & 0xFF];
        let crc_after_seq = (crc_after_type >> 8)
            ^ CRC32_TABLE[((crc_after_type ^ u32::from(seq)) & 0xFF) as usize];
        if response.len() <= max_chunk {
            let total_len = RCON_MIN_PACKET_LEN + 1 + response.len();
            if total_len <= scratch.len() && total_len <= RCON_MAX_UDP_PACKET_LEN {
                let crc = !crc32_ieee_update(crc_after_seq, response);
                let cb = crc.to_le_bytes();
                let header = [
                    RCON_MAGIC_0,
                    RCON_MAGIC_1,
                    cb[0],
                    cb[1],
                    cb[2],
                    cb[3],
                    RCON_HEADER_FLAG,
                    PACKET_TYPE_COMMAND,
                    seq,
                ];
                scratch[..9].copy_from_slice(&header);
                scratch[9..total_len].copy_from_slice(response);
                reply_sink(target, &scratch[..total_len]);
            }
            return;
        }
        let total = response
            .len()
            .div_ceil(max_chunk)
            .min(RCON_MAX_MULTIPART_CHUNKS) as u8;
        let crc_after_zero = (crc_after_seq >> 8) ^ CRC32_TABLE[(crc_after_seq & 0xFF) as usize];
        let crc_after_total = (crc_after_zero >> 8)
            ^ CRC32_TABLE[((crc_after_zero ^ u32::from(total)) & 0xFF) as usize];
        scratch[0] = RCON_MAGIC_0;
        scratch[1] = RCON_MAGIC_1;
        scratch[6] = RCON_HEADER_FLAG;
        scratch[7] = PACKET_TYPE_COMMAND;
        scratch[8] = seq;
        scratch[9] = 0x00;
        scratch[10] = total;
        for (idx, chunk) in response
            .chunks(max_chunk)
            .take(RCON_MAX_MULTIPART_CHUNKS)
            .enumerate()
        {
            let total_len = RCON_MIN_PACKET_LEN + 4 + chunk.len();
            if total_len <= scratch.len() && total_len <= RCON_MAX_UDP_PACKET_LEN {
                let idx_u8 = idx as u8;
                let crc_after_idx = (crc_after_total >> 8)
                    ^ CRC32_TABLE[((crc_after_total ^ u32::from(idx_u8)) & 0xFF) as usize];
                let crc = !crc32_ieee_update(crc_after_idx, chunk);
                scratch[2..6].copy_from_slice(&crc.to_le_bytes());
                scratch[11] = idx_u8;
                scratch[12..total_len].copy_from_slice(chunk);
                reply_sink(target, &scratch[..total_len]);
            }
        }
    }

    pub fn push_command_response(
        &self,
        target: SocketAddr,
        seq: u8,
        response: &[u8],
        out: &mut Vec<BeRconOutboundPacket>,
    ) {
        let mut scratch = [0u8; 2048];
        self.write_command_response_into(target, seq, response, &mut scratch, |dest, bytes| {
            out.push(BeRconOutboundPacket {
                target: dest,
                bytes: bytes.to_vec(),
            });
        });
    }

    /// Broadcasts a `0x02 <seq> <utf8_msg>` ServerMessage to every currently authenticated admin,
    /// queueing reliable retransmission tracking until ACKed.
    pub fn broadcast_server_message(
        &mut self,
        message: &str,
        now_ms: u64,
        out: &mut Vec<BeRconOutboundPacket>,
    ) -> usize {
        if self.admins.is_empty() {
            return 0;
        }
        let max_msg = self.config.max_chunk_bytes.min(1400);
        let bytes = message.as_bytes();
        let mut payload_len = bytes.len().min(max_msg);
        while payload_len > 0 && !message.is_char_boundary(payload_len) {
            payload_len -= 1;
        }
        let msg_slice = &bytes[..payload_len];

        let mut sent = 0usize;
        for admin in &mut self.admins {
            let seq = admin.next_server_seq;
            admin.next_server_seq = seq.wrapping_add(1);
            let mut body = Vec::with_capacity(1 + msg_slice.len());
            body.push(seq);
            body.extend_from_slice(msg_slice);
            if let Some(frame) = encode_rcon_frame_vec(PACKET_TYPE_SERVER_MESSAGE, &body) {
                if admin.pending_server_msgs.len() >= RCON_DEFAULT_MAX_PENDING_SERVER_MSGS {
                    admin.pending_server_msgs.pop_front();
                }
                admin.pending_server_msgs.push_back(PendingServerMessage {
                    seq,
                    frame: frame.clone(),
                    last_sent_ms: now_ms,
                    retries: 0,
                });
                out.push(BeRconOutboundPacket {
                    target: admin.addr,
                    bytes: frame,
                });
                sent += 1;
            }
        }
        sent
    }

    fn handle_login<F>(
        &mut self,
        source: SocketAddr,
        supplied_pw: &[u8],
        now_ms: u64,
        scratch: &mut [u8; 2048],
        reply_sink: &mut F,
    ) -> BeRconEvent
    where
        F: FnMut(SocketAddr, &[u8]),
    {
        // Fail-closed when password is empty/whitespace or RCON disabled.
        if !self.is_ip_allowed(&source) || !self.config.is_enabled() {
            if let Some(len) =
                write_rcon_frame_into(scratch, PACKET_TYPE_LOGIN, &[0x00])
            {
                reply_sink(source, &scratch[..len]);
            }
            return BeRconEvent::LoginDenied {
                source,
                locked_out: false,
            };
        }

        if self.is_ip_locked_out(&source, now_ms) {
            self.record_failed_auth(source, now_ms);
            if let Some(len) =
                write_rcon_frame_into(scratch, PACKET_TYPE_LOGIN, &[0x00])
            {
                reply_sink(source, &scratch[..len]);
            }
            return BeRconEvent::LoginDenied {
                source,
                locked_out: true,
            };
        }

        if supplied_pw.is_empty()
            || supplied_pw.len() > RCON_MAX_PASSWORD_LEN
            || !constant_time_eq(supplied_pw, self.config.password.as_bytes())
        {
            self.record_failed_auth(source, now_ms);
            if let Some(len) =
                write_rcon_frame_into(scratch, PACKET_TYPE_LOGIN, &[0x00])
            {
                reply_sink(source, &scratch[..len]);
            }
            return BeRconEvent::LoginDenied {
                source,
                locked_out: false,
            };
        }

        // Prune idle admins before capacity check so stale sessions don't wedge slots.
        let timeout = self.config.idle_timeout_ms;
        self.admins
            .retain(|a| now_ms.saturating_sub(a.last_activity_ms) < timeout);

        if let Some(existing) = self.admins.iter_mut().find(|a| a.addr == source) {
            existing.last_activity_ms = now_ms;
            existing.last_rx_seq = 0xFF;
            existing.next_server_seq = 0;
            existing.pending_server_msgs.clear();
        } else if self.admins.len() < self.config.max_admins {
            self.admins.push(AdminSession::new(source, now_ms));
        } else {
            if let Some(len) =
                write_rcon_frame_into(scratch, PACKET_TYPE_LOGIN, &[0x00])
            {
                reply_sink(source, &scratch[..len]);
            }
            return BeRconEvent::LoginDenied {
                source,
                locked_out: false,
            };
        }

        self.failed_auth.remove(&source.ip());
        if let Some(len) = write_rcon_frame_into(scratch, PACKET_TYPE_LOGIN, &[0x01]) {
            reply_sink(source, &scratch[..len]);
        }
        BeRconEvent::LoginAccepted { admin: source }
    }

    fn refresh_admin(&mut self, source: SocketAddr, now_ms: u64) -> Option<usize> {
        let timeout = self.config.idle_timeout_ms;
        let idx = self.admins.iter().position(|a| a.addr == source)?;
        if now_ms.saturating_sub(self.admins[idx].last_activity_ms) >= timeout {
            self.admins.swap_remove(idx);
            return None;
        }
        self.admins[idx].last_activity_ms = now_ms;
        Some(idx)
    }

    fn record_failed_auth(&mut self, source: SocketAddr, now_ms: u64) {
        let ip = source.ip();
        if self.failed_auth.len() >= RCON_DEFAULT_MAX_FAILED_AUTH_TRACKED
            && !self.failed_auth.contains_key(&ip)
        {
            self.failed_auth
                .retain(|_, st| now_ms < st.locked_until_ms || now_ms.saturating_sub(st.last_attempt_ms) < 60_000);
            if self.failed_auth.len() >= RCON_DEFAULT_MAX_FAILED_AUTH_TRACKED
                && let Some(oldest_key) = self
                    .failed_auth
                    .iter()
                    .min_by_key(|(_, st)| st.last_attempt_ms)
                    .map(|(k, _)| *k)
            {
                self.failed_auth.remove(&oldest_key);
            }
        }
        let st = self.failed_auth.entry(ip).or_default();
        st.failures = st.failures.saturating_add(1);
        st.last_attempt_ms = now_ms;
        let shift = st.failures.saturating_sub(1).min(RCON_MAX_AUTH_BACKOFF_SHIFT);
        let backoff = RCON_BASE_AUTH_BACKOFF_MS.saturating_mul(1u64 << shift);
        st.locked_until_ms = now_ms.saturating_add(backoff);
    }
}

/// One row in the BattlEye `players` response.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BeRconPlayerRow<'a> {
    pub id: u32,
    pub addr: SocketAddr,
    pub ping_ms: i32,
    pub guid: &'a str,
    pub guid_verified: bool,
    pub name: &'a str,
    pub in_lobby: bool,
}

/// Formats the BattlEye `players` response matching `BEServer_x64.dll` (`0x180007B88..0x180007CF0`).
pub fn format_players_response(players: &[BeRconPlayerRow<'_>]) -> String {
    use std::fmt::Write;
    let mut out = String::from(
        "Players on server:\n[#] [IP Address]:[Port] [Ping] [GUID] [Name]\n--------------------------------------------------",
    );
    for row in players {
        let endpoint = format!("{}:{}", row.addr.ip(), row.addr.port());
        let _ = write!(out, "\n{:<3} {:<21} {:<4} ", row.id, endpoint, row.ping_ms);
        if row.guid.is_empty() {
            out.push('-');
        } else if row.guid_verified {
            out.push_str(row.guid);
            out.push_str("(OK)");
        } else {
            out.push_str(row.guid);
            out.push_str("(?) ");
        }
        out.push(' ');
        out.push_str(row.name);
        if row.in_lobby {
            out.push_str(" (Lobby)");
        }
    }
    let _ = write!(out, "\n({} players in total)", players.len());
    out
}

/// One row in the BattlEye `bans` response (`GUID Bans:` / `IP Bans:`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BeRconBanRow<'a> {
    pub target: &'a str,
    pub minutes_left: Option<u32>,
    pub reason: &'a str,
}

/// Formats `GUID Bans:` + `\n\n` + `IP Bans:` matching `BEServer_x64.dll` (`0x180007FC8..0x1800082A5`).
pub fn format_bans_response(
    guid_bans: &[BeRconBanRow<'_>],
    ip_bans: &[BeRconBanRow<'_>],
) -> String {
    use std::fmt::Write;
    let mut out = String::from(
        "GUID Bans:\n[#] [GUID] [Minutes left] [Reason]\n----------------------------------------",
    );
    let mut idx = 0usize;
    for row in guid_bans {
        let mins = row
            .minutes_left
            .map_or_else(|| "perm".to_owned(), |m| m.to_string());
        let _ = write!(out, "\n{:<2} {} {:<4} {}", idx, row.target, mins, row.reason);
        idx += 1;
    }
    out.push_str(
        "\n\nIP Bans:\n[#] [IP Address] [Minutes left] [Reason]\n----------------------------------------------",
    );
    for row in ip_bans {
        let mins = row
            .minutes_left
            .map_or_else(|| "perm".to_owned(), |m| m.to_string());
        let _ = write!(out, "\n{:<2} {:<15} {:<4} {}", idx, row.target, mins, row.reason);
        idx += 1;
    }
    out
}

/// Formats `missions` matching `BEServer_x64.dll` (`0x1800088F3..0x180008AAE`).
pub fn format_missions_response(pbo_names: &[&str]) -> String {
    let mut out = String::from("Missions on server:");
    for name in pbo_names {
        let truncated: String = name.chars().take(64).collect();
        out.push('\n');
        out.push_str(&truncated);
    }
    out
}

/// Formats kick reason matching `BEServer_x64.dll` (`Admin Kick` or `Admin Kick (%.64s)`).
pub fn format_kick_reason(reason: &str) -> String {
    let trimmed = reason.trim();
    if trimmed.is_empty() {
        "Admin Kick".to_owned()
    } else {
        let capped: String = trimmed.chars().take(64).collect();
        format!("Admin Kick ({capped})")
    }
}

/// Formats ban reason matching `BEServer_x64.dll` (`Admin Ban` or `Admin Ban (%.64s)`).
pub fn format_ban_reason(reason: &str) -> String {
    let trimmed = reason.trim();
    if trimmed.is_empty() {
        "Admin Ban".to_owned()
    } else {
        let capped: String = trimmed.chars().take(64).collect();
        format!("Admin Ban ({capped})")
    }
}

/// Returns `true` if `s` is a valid 32-hex BattlEye GUID (`0-9a-fA-F`).
pub fn is_valid_be_guid_32_hex(s: &str) -> bool {
    s.len() == 32 && s.bytes().all(|b| b.is_ascii_hexdigit())
}

/// Non-blocking UDP wrapper for `BeRconServer` using pre-allocated recv/tx buffers.
pub struct BeRconUdpEndpoint {
    socket: UdpSocket,
    server: BeRconServer,
    recv_buf: [u8; 2048],
    tx_buf: [u8; 2048],
    outbound_scratch: Vec<BeRconOutboundPacket>,
}

impl BeRconUdpEndpoint {
    pub fn bind(addr: SocketAddr, config: BeRconConfig) -> io::Result<Self> {
        let socket = UdpSocket::bind(addr)?;
        socket.set_nonblocking(true)?;
        Ok(Self {
            socket,
            server: BeRconServer::new(config),
            recv_buf: [0u8; 2048],
            tx_buf: [0u8; 2048],
            outbound_scratch: Vec::with_capacity(16),
        })
    }

    pub fn local_addr(&self) -> io::Result<SocketAddr> {
        self.socket.local_addr()
    }

    pub fn server(&self) -> &BeRconServer {
        &self.server
    }

    pub fn server_mut(&mut self) -> &mut BeRconServer {
        &mut self.server
    }

    /// Polls up to `max_datagrams` pending UDP packets without blocking.
    /// `on_command` handles authenticated commands and returns the response payload bytes to send.
    pub fn poll<F>(
        &mut self,
        max_datagrams: usize,
        now_ms: u64,
        mut on_command: F,
    ) -> io::Result<usize>
    where
        F: FnMut(SocketAddr, u8, BeRconCommand) -> Option<String>,
    {
        let mut drained = 0usize;
        for _ in 0..max_datagrams {
            match self.socket.recv_from(&mut self.recv_buf) {
                Ok((len, source)) => {
                    drained += 1;
                    let socket = &self.socket;
                    let event = self.server.handle_datagram_into(
                        source,
                        &self.recv_buf[..len],
                        now_ms,
                        &mut self.tx_buf,
                        |dest, wire| {
                            let _ = socket.send_to(wire, dest);
                        },
                    );
                    if let BeRconEvent::Command { admin, seq, command } = event
                        && let Some(response) = on_command(admin, seq, command)
                    {
                        self.server.write_command_response_into(
                            admin,
                            seq,
                            response.as_bytes(),
                            &mut self.tx_buf,
                            |dest, wire| {
                                let _ = socket.send_to(wire, dest);
                            },
                        );
                    }
                }
                Err(err) if err.kind() == io::ErrorKind::WouldBlock => break,
                Err(err)
                    if err.kind() == io::ErrorKind::ConnectionReset
                        || err.raw_os_error() == Some(10054) =>
                {
                    continue;
                }
                Err(err) => return Err(err),
            }
        }

        if self.server.admin_count() > 0 {
            self.outbound_scratch.clear();
            let _ = self.server.tick(now_ms, &mut self.outbound_scratch);
            for pkt in self.outbound_scratch.drain(..) {
                let _ = self.socket.send_to(&pkt.bytes, pkt.target);
            }
        }
        Ok(drained)
    }

    pub fn broadcast_server_message(&mut self, message: &str, now_ms: u64) -> usize {
        self.outbound_scratch.clear();
        let count = self
            .server
            .broadcast_server_message(message, now_ms, &mut self.outbound_scratch);
        for pkt in self.outbound_scratch.drain(..) {
            let _ = self.socket.send_to(&pkt.bytes, pkt.target);
        }
        count
    }
}

/// Client-side / test helper codec for `BERCon` v2 packets.
pub struct BeRconClientCodec;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BeRconServerPacket {
    LoginResult {
        accepted: bool,
    },
    KeepaliveAck {
        seq: u8,
    },
    CommandResponse {
        seq: u8,
        body: Vec<u8>,
    },
    CommandResponsePart {
        seq: u8,
        total_packets: u8,
        packet_index: u8,
        chunk: Vec<u8>,
    },
    ServerMessage {
        seq: u8,
        message: String,
    },
}

impl BeRconClientCodec {
    pub fn encode_login(password: &str) -> Option<Vec<u8>> {
        encode_rcon_frame_vec(PACKET_TYPE_LOGIN, password.as_bytes())
    }

    pub fn encode_command(seq: u8, command: &str) -> Option<Vec<u8>> {
        let mut body = Vec::with_capacity(1 + command.len());
        body.push(seq);
        body.extend_from_slice(command.as_bytes());
        encode_rcon_frame_vec(PACKET_TYPE_COMMAND, &body)
    }

    pub fn encode_keepalive(seq: u8) -> [u8; 9] {
        let mut out = [0u8; 9];
        let _ = write_rcon_frame_into(&mut out, PACKET_TYPE_COMMAND, &[seq]);
        out
    }

    pub fn encode_server_message_ack(seq: u8) -> [u8; 9] {
        let mut out = [0u8; 9];
        let _ = write_rcon_frame_into(&mut out, PACKET_TYPE_SERVER_MESSAGE, &[seq]);
        out
    }

    pub fn decode_server_packet(frame: &[u8]) -> Result<BeRconServerPacket, BeRconFrameError> {
        let payload = verify_rcon_crc32(frame)?;
        let packet_type = payload[0];
        let body = &payload[1..];
        match packet_type {
            PACKET_TYPE_LOGIN => {
                let &flag = body.first().ok_or(BeRconFrameError::Truncated)?;
                Ok(BeRconServerPacket::LoginResult {
                    accepted: flag == 0x01,
                })
            }
            PACKET_TYPE_COMMAND => {
                let &seq = body.first().ok_or(BeRconFrameError::Truncated)?;
                let rest = &body[1..];
                if rest.is_empty() {
                    Ok(BeRconServerPacket::KeepaliveAck { seq })
                } else if rest.first() == Some(&0x00) {
                    if rest.len() < 3 {
                        return Err(BeRconFrameError::InvalidMultipartHeader);
                    }
                    let total_packets = rest[1];
                    let packet_index = rest[2];
                    if total_packets == 0 || packet_index >= total_packets {
                        return Err(BeRconFrameError::InvalidMultipartHeader);
                    }
                    Ok(BeRconServerPacket::CommandResponsePart {
                        seq,
                        total_packets,
                        packet_index,
                        chunk: rest[3..].to_vec(),
                    })
                } else {
                    Ok(BeRconServerPacket::CommandResponse {
                        seq,
                        body: rest.to_vec(),
                    })
                }
            }
            PACKET_TYPE_SERVER_MESSAGE => {
                let &seq = body.first().ok_or(BeRconFrameError::Truncated)?;
                let msg = core::str::from_utf8(&body[1..])
                    .map_err(|_| BeRconFrameError::InvalidUtf8)?;
                Ok(BeRconServerPacket::ServerMessage {
                    seq,
                    message: msg.to_owned(),
                })
            }
            other => Err(BeRconFrameError::UnsupportedPacketType(other)),
        }
    }
}

/// Reassembles multi-packet `0x01 <seq> 0x00 <total> <index> <chunk>` command responses.
#[derive(Debug, Default)]
pub struct BeRconMultipartAssembler {
    seq: Option<u8>,
    parts: Vec<Option<Vec<u8>>>,
    received: usize,
}

impl BeRconMultipartAssembler {
    pub fn push_part(
        &mut self,
        seq: u8,
        total_packets: u8,
        packet_index: u8,
        chunk: Vec<u8>,
    ) -> Result<Option<Vec<u8>>, BeRconFrameError> {
        if total_packets == 0 || packet_index >= total_packets {
            return Err(BeRconFrameError::InvalidMultipartHeader);
        }
        let total = usize::from(total_packets);
        if self.seq != Some(seq) || self.parts.len() != total {
            self.seq = Some(seq);
            self.parts = vec![None; total];
            self.received = 0;
        }
        let idx = usize::from(packet_index);
        if self.parts[idx].is_none() {
            self.parts[idx] = Some(chunk);
            self.received += 1;
        }
        if self.received < total {
            return Ok(None);
        }
        let mut full = Vec::new();
        for bytes in self.parts.drain(..).flatten() {
            full.extend_from_slice(&bytes);
        }
        self.seq = None;
        self.received = 0;
        Ok(Some(full))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::{IpAddr, Ipv4Addr};

    fn peer(port: u16) -> SocketAddr {
        SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), port)
    }

    #[test]
    fn crc32_ieee_matches_standard_test_vector_and_validates_envelope() {
        assert_eq!(crc32_ieee(b"123456789"), 0xCBF4_3926);
        let pkt = BeRconClientCodec::encode_login("secret123").unwrap();
        assert_eq!(&pkt[..2], b"BE");
        assert_eq!(pkt[6], 0xFF);
        assert_eq!(pkt[7], PACKET_TYPE_LOGIN);
        assert!(verify_rcon_crc32(&pkt).is_ok());

        let mut corrupted = pkt.clone();
        corrupted[8] ^= 0x01;
        assert!(matches!(
            verify_rcon_crc32(&corrupted),
            Err(BeRconFrameError::CrcMismatch { .. })
        ));
    }

    #[test]
    fn login_fail_closed_when_empty_and_exponential_backoff_locks_out() {
        // Empty / whitespace password refuses all logins fail-closed.
        let mut disabled = BeRconServer::new(BeRconConfig::new("   \t "));
        assert!(!disabled.is_enabled());
        let mut out = Vec::new();
        let login_pkt = BeRconClientCodec::encode_login("anything").unwrap();
        assert_eq!(
            disabled.handle_datagram(peer(5001), &login_pkt, 100, &mut out),
            BeRconEvent::LoginDenied {
                source: peer(5001),
                locked_out: false,
            }
        );
        assert_eq!(
            BeRconClientCodec::decode_server_packet(&out[0].bytes),
            Ok(BeRconServerPacket::LoginResult { accepted: false })
        );
        assert_eq!(disabled.admin_count(), 0);

        // Secret redaction in Debug output.
        let cfg = BeRconConfig::new("TopSecretRconPw");
        assert!(!format!("{cfg:?}").contains("TopSecretRconPw"));

        // Exponential backoff lockout after failed attempts.
        let mut srv = BeRconServer::new(cfg);
        let bad_pkt = BeRconClientCodec::encode_login("wrong").unwrap();
        let good_pkt = BeRconClientCodec::encode_login("TopSecretRconPw").unwrap();

        out.clear();
        assert_eq!(
            srv.handle_datagram(peer(5002), &bad_pkt, 1_000, &mut out),
            BeRconEvent::LoginDenied {
                source: peer(5002),
                locked_out: false,
            }
        );
        assert!(srv.is_ip_locked_out(&peer(5002), 1_500));

        // Even the right password is denied while locked out at t = 1_500.
        out.clear();
        assert_eq!(
            srv.handle_datagram(peer(5002), &good_pkt, 1_500, &mut out),
            BeRconEvent::LoginDenied {
                source: peer(5002),
                locked_out: true,
            }
        );
        assert!(!srv.is_authenticated(&peer(5002)));

        // After 2nd failure's 2s backoff expires (1_500 + 2_000 = 3_500), login succeeds at 4_000.
        out.clear();
        assert_eq!(
            srv.handle_datagram(peer(5002), &good_pkt, 4_000, &mut out),
            BeRconEvent::LoginAccepted { admin: peer(5002) }
        );
        assert_eq!(
            BeRconClientCodec::decode_server_packet(&out[0].bytes),
            Ok(BeRconServerPacket::LoginResult { accepted: true })
        );
        assert!(srv.is_authenticated(&peer(5002)));
    }

    #[test]
    fn command_parser_multipart_keepalive_and_server_message_retransmit_work() {
        assert_eq!(BeRconCommand::parse("commands"), BeRconCommand::Commands);
        assert_eq!(BeRconCommand::parse("admins"), BeRconCommand::Admins);
        assert_eq!(BeRconCommand::parse("version"), BeRconCommand::Version);
        assert_eq!(BeRconCommand::parse("players"), BeRconCommand::Players);
        assert_eq!(
            BeRconCommand::parse("SAY -1 Server restarting in 5 min"),
            BeRconCommand::Say {
                target: -1,
                message: "Server restarting in 5 min".to_owned(),
            }
        );
        assert_eq!(
            BeRconCommand::parse("kick 42 Teamkill"),
            BeRconCommand::Kick {
                player_id: 42,
                reason: "Teamkill".to_owned(),
            }
        );
        assert_eq!(
            BeRconCommand::parse("ban 7 60 Exploiting"),
            BeRconCommand::Ban {
                player_id: 7,
                minutes: 60,
                reason: "Exploiting".to_owned(),
            }
        );
        assert_eq!(
            BeRconCommand::parse("banIP 7 30 Flood"),
            BeRconCommand::BanIp {
                player_id: 7,
                minutes: 30,
                reason: "Flood".to_owned(),
            }
        );
        assert_eq!(
            BeRconCommand::parse("addban 76561198000000001 0 Perm"),
            BeRconCommand::AddBan {
                uid: "76561198000000001".to_owned(),
                minutes: 0,
                reason: "Perm".to_owned(),
            }
        );
        assert_eq!(BeRconCommand::parse("bans"), BeRconCommand::Bans);
        assert_eq!(
            BeRconCommand::parse("removeban 3"),
            BeRconCommand::RemoveBan { index: 3 }
        );
        assert_eq!(BeRconCommand::parse("loadBans"), BeRconCommand::ReloadBans);
        assert_eq!(BeRconCommand::parse("reloadbans"), BeRconCommand::ReloadBans);
        assert_eq!(BeRconCommand::parse("missions"), BeRconCommand::Missions);
        assert_eq!(BeRconCommand::parse("#shutdown"), BeRconCommand::Shutdown);
        assert_eq!(BeRconCommand::parse("/#shutdown"), BeRconCommand::Shutdown);
        assert_eq!(BeRconCommand::parse("/shutdown"), BeRconCommand::Shutdown);
        assert_eq!(BeRconCommand::parse("maxping 250"), BeRconCommand::MaxPing(250));

        let mut srv = BeRconServer::new(BeRconConfig::new("rconpass"));
        let admin = peer(6000);
        let mut out = Vec::new();
        assert_eq!(
            srv.handle_datagram(
                admin,
                &BeRconClientCodec::encode_login("rconpass").unwrap(),
                1_000,
                &mut out,
            ),
            BeRconEvent::LoginAccepted { admin }
        );

        // Out-of-window sequence (seq = 5 before seq = 0) is rejected cleanly.
        out.clear();
        assert_eq!(
            srv.handle_datagram(
                admin,
                &BeRconClientCodec::encode_keepalive(5),
                1_500,
                &mut out,
            ),
            BeRconEvent::OutOfWindowSequence {
                admin,
                seq: 5,
                expected_seq: 0,
            }
        );
        assert!(out.is_empty());

        // First command/keepalive expects seq = 0 (`last_rx_seq = 0xFF`).
        out.clear();
        assert_eq!(
            srv.handle_datagram(
                admin,
                &BeRconClientCodec::encode_keepalive(0),
                2_000,
                &mut out,
            ),
            BeRconEvent::Keepalive { admin, seq: 0 }
        );
        assert_eq!(
            BeRconClientCodec::decode_server_packet(&out[0].bytes),
            Ok(BeRconServerPacket::KeepaliveAck { seq: 0 })
        );

        // Duplicate seq == last_rx_seq (0) is also accepted cleanly per BEServer_x64.dll.
        out.clear();
        assert_eq!(
            srv.handle_datagram(
                admin,
                &BeRconClientCodec::encode_keepalive(0),
                2_100,
                &mut out,
            ),
            BeRconEvent::Keepalive { admin, seq: 0 }
        );

        // Multipart response splitting (> 1024 bytes) & client reassembly.
        let large_body = "PlayerLine\n".repeat(250); // 2,750 bytes -> 3 chunks of <= 1024B
        out.clear();
        srv.push_command_response(admin, 1, large_body.as_bytes(), &mut out);
        assert_eq!(out.len(), 3);
        let mut asm = BeRconMultipartAssembler::default();
        let mut reassembled = None;
        for pkt in &out {
            match BeRconClientCodec::decode_server_packet(&pkt.bytes).unwrap() {
                BeRconServerPacket::CommandResponsePart {
                    seq,
                    total_packets,
                    packet_index,
                    chunk,
                } => {
                    assert!(chunk.len() <= RCON_DEFAULT_CHUNK_BYTES);
                    reassembled = asm.push_part(seq, total_packets, packet_index, chunk).unwrap();
                }
                other => panic!("expected multipart response, got {other:?}"),
            }
        }
        assert_eq!(reassembled.as_deref(), Some(large_body.as_bytes()));

        // Server formatters check.
        let admins_txt = srv.format_admins_response();
        assert!(admins_txt.contains("Connected RCon admins:"));
        assert!(admins_txt.contains("0 127.0.0.1:6000"));
        let players_txt = format_players_response(&[BeRconPlayerRow {
            id: 0,
            addr: peer(2304),
            ping_ms: 12,
            guid: "0123456789abcdef0123456789abcdef",
            guid_verified: true,
            name: "Survivor",
            in_lobby: false,
        }]);
        assert!(players_txt.contains("(OK) Survivor"));
        assert!(players_txt.contains("(1 players in total)"));
        let bans_txt = format_bans_response(
            &[BeRconBanRow {
                target: "0123456789abcdef0123456789abcdef",
                minutes_left: None,
                reason: "Perm",
            }],
            &[BeRconBanRow {
                target: "127.0.0.2",
                minutes_left: Some(30),
                reason: "Temp",
            }],
        );
        assert!(bans_txt.contains("GUID Bans:\n"));
        assert!(bans_txt.contains("\n\nIP Bans:\n"));
        assert!(bans_txt.contains("perm Perm"));
        assert_eq!(format_kick_reason(""), "Admin Kick");
        assert_eq!(format_kick_reason("Rule 1"), "Admin Kick (Rule 1)");
        assert_eq!(format_ban_reason(""), "Admin Ban");
        assert!(is_valid_be_guid_32_hex("0123456789abcdef0123456789ABCDEF"));
        assert!(!is_valid_be_guid_32_hex("short"));

        // ServerMessage push + retransmit + ACK + 45s idle prune.
        out.clear();
        assert_eq!(srv.broadcast_server_message("Chat: hello", 5_000, &mut out), 1);
        let seq = match BeRconClientCodec::decode_server_packet(&out[0].bytes).unwrap() {
            BeRconServerPacket::ServerMessage { seq, message } => {
                assert_eq!(message, "Chat: hello");
                seq
            }
            other => panic!("expected ServerMessage, got {other:?}"),
        };

        out.clear();
        assert_eq!(srv.tick(7_500, &mut out), 0); // retransmits unacked msg after 2s
        assert_eq!(out.len(), 1);

        out.clear();
        assert_eq!(
            srv.handle_datagram(
                admin,
                &BeRconClientCodec::encode_server_message_ack(seq),
                8_000,
                &mut out,
            ),
            BeRconEvent::ServerMessageAcked { admin, seq }
        );
        out.clear();
        assert_eq!(srv.tick(15_000, &mut out), 0);
        assert!(out.is_empty());

        // Idle timeout >= 45s prunes admin cleanly.
        assert_eq!(srv.tick(8_000 + 45_000, &mut out), 1);
        assert_eq!(srv.admin_count(), 0);
    }

    #[test]
    fn live_udp_loopback_rcon_auth_command_multipart_keepalive_and_lockout() {
        let bind_addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0);
        let mut endpoint =
            BeRconUdpEndpoint::bind(bind_addr, BeRconConfig::new("LoopbackPw99")).unwrap();
        let server_addr = endpoint.local_addr().unwrap();

        let client_sock = UdpSocket::bind(bind_addr).unwrap();
        client_sock
            .set_read_timeout(Some(std::time::Duration::from_millis(500)))
            .unwrap();

        let mut buf = [0u8; 2048];

        // 1. Bad login denied + lockout.
        client_sock
            .send_to(
                &BeRconClientCodec::encode_login("wrongpw").unwrap(),
                server_addr,
            )
            .unwrap();
        let drained = endpoint
            .poll(16, 1_000, |_, _, _| None)
            .unwrap();
        assert_eq!(drained, 1);
        let (len, _) = client_sock.recv_from(&mut buf).unwrap();
        assert_eq!(
            BeRconClientCodec::decode_server_packet(&buf[..len]),
            Ok(BeRconServerPacket::LoginResult { accepted: false })
        );

        // 2. Same IP on another ephemeral port stays locked out until backoff expires, then succeeds.
        let admin_sock = UdpSocket::bind(bind_addr).unwrap();
        admin_sock
            .set_read_timeout(Some(std::time::Duration::from_millis(500)))
            .unwrap();
        admin_sock
            .send_to(
                &BeRconClientCodec::encode_login("LoopbackPw99").unwrap(),
                server_addr,
            )
            .unwrap();
        assert_eq!(endpoint.poll(16, 1_100, |_, _, _| None).unwrap(), 1);
        let (len, _) = admin_sock.recv_from(&mut buf).unwrap();
        assert_eq!(
            BeRconClientCodec::decode_server_packet(&buf[..len]),
            Ok(BeRconServerPacket::LoginResult { accepted: false })
        );
        admin_sock
            .send_to(
                &BeRconClientCodec::encode_login("LoopbackPw99").unwrap(),
                server_addr,
            )
            .unwrap();
        assert_eq!(endpoint.poll(16, 4_000, |_, _, _| None).unwrap(), 1);
        let (len, _) = admin_sock.recv_from(&mut buf).unwrap();
        assert_eq!(
            BeRconClientCodec::decode_server_packet(&buf[..len]),
            Ok(BeRconServerPacket::LoginResult { accepted: true })
        );

        admin_sock
            .send_to(&BeRconClientCodec::encode_keepalive(0), server_addr)
            .unwrap();
        admin_sock
            .send_to(
                &BeRconClientCodec::encode_command(1, "players").unwrap(),
                server_addr,
            )
            .unwrap();

        let long_players = format!("Players on server:\n{}", "0   127.0.0.1:2302  10  abcdef  Survivor\n".repeat(40));
        let drained = endpoint
            .poll(16, 4_100, |_, _, cmd| match cmd {
                BeRconCommand::Players => Some(long_players.clone()),
                _ => Some("unknown".to_owned()),
            })
            .unwrap();
        assert_eq!(drained, 2);

        // Receive Keepalive ACK + 2 multipart response packets.
        let (len, _) = admin_sock.recv_from(&mut buf).unwrap();
        assert_eq!(
            BeRconClientCodec::decode_server_packet(&buf[..len]),
            Ok(BeRconServerPacket::KeepaliveAck { seq: 0 })
        );
        let mut asm = BeRconMultipartAssembler::default();
        let mut assembled = None;
        while assembled.is_none() {
            let (len, _) = admin_sock.recv_from(&mut buf).unwrap();
            match BeRconClientCodec::decode_server_packet(&buf[..len]).unwrap() {
                BeRconServerPacket::CommandResponsePart {
                    seq,
                    total_packets,
                    packet_index,
                    chunk,
                } => {
                    assembled = asm.push_part(seq, total_packets, packet_index, chunk).unwrap();
                }
                other => panic!("unexpected packet {other:?}"),
            }
        }
        assert_eq!(assembled.as_deref(), Some(long_players.as_bytes()));
    }

    #[test]
    fn bercon_external_clients_battlemetrics_cftools_dart_compat() {
        // 1. Empty password always refuses fail-closed before admitting any external client.
        let mut empty_srv = BeRconServer::new(BeRconConfig::new(""));
        let mut out = Vec::new();
        let admin = peer(7100);
        assert_eq!(
            empty_srv.handle_datagram(
                admin,
                &BeRconClientCodec::encode_login("").unwrap(),
                100,
                &mut out,
            ),
            BeRconEvent::LoginDenied {
                source: admin,
                locked_out: false,
            }
        );
        assert_eq!(
            BeRconClientCodec::decode_server_packet(&out[0].bytes),
            Ok(BeRconServerPacket::LoginResult { accepted: false })
        );

        // 2. Command parsing parity across BattleMetrics / CFTools / DaRT / BERCon CLI.
        assert_eq!(BeRconCommand::parse("#lock"), BeRconCommand::Lock);
        assert_eq!(BeRconCommand::parse("/#lock"), BeRconCommand::Lock);
        assert_eq!(BeRconCommand::parse("/lock"), BeRconCommand::Lock);
        assert_eq!(BeRconCommand::parse("#unlock"), BeRconCommand::Unlock);
        assert_eq!(BeRconCommand::parse("/#unlock"), BeRconCommand::Unlock);
        assert_eq!(BeRconCommand::parse("/unlock"), BeRconCommand::Unlock);
        assert_eq!(BeRconCommand::parse("#restart"), BeRconCommand::Restart);
        assert_eq!(BeRconCommand::parse("/#restart"), BeRconCommand::Restart);
        assert_eq!(BeRconCommand::parse("/restart"), BeRconCommand::Restart);
        assert_eq!(BeRconCommand::parse("players\0\n"), BeRconCommand::Players);

        // 3. Full wire session: login, keepalive, multi-packet `players` (out-of-order + duplicate),
        //    `admins`, `bans`, `reloadbans`, `#lock`, `#unlock`, `#restart`, duplicate seq & CRC32.
        let mut srv = BeRconServer::new(BeRconConfig::new("CfToolsPw2026"));
        out.clear();
        assert_eq!(
            srv.handle_datagram(
                admin,
                &BeRconClientCodec::encode_login("CfToolsPw2026").unwrap(),
                1_000,
                &mut out,
            ),
            BeRconEvent::LoginAccepted { admin }
        );
        assert_eq!(
            BeRconClientCodec::decode_server_packet(&out[0].bytes),
            Ok(BeRconServerPacket::LoginResult { accepted: true })
        );

        // Keepalive seq = 0
        out.clear();
        assert_eq!(
            srv.handle_datagram(admin, &BeRconClientCodec::encode_keepalive(0), 2_000, &mut out),
            BeRconEvent::Keepalive { admin, seq: 0 }
        );
        assert_eq!(
            BeRconClientCodec::decode_server_packet(&out[0].bytes),
            Ok(BeRconServerPacket::KeepaliveAck { seq: 0 })
        );

        // Command seq = 1 (`players` with trailing NUL from external CLI) -> multi-packet > 2048B
        out.clear();
        assert_eq!(
            srv.handle_datagram(
                admin,
                &BeRconClientCodec::encode_command(1, "players\0").unwrap(),
                2_100,
                &mut out,
            ),
            BeRconEvent::Command {
                admin,
                seq: 1,
                command: BeRconCommand::Players,
            }
        );
        let rows: Vec<_> = (0..35)
            .map(|i| BeRconPlayerRow {
                id: i,
                addr: peer(2302 + i as u16),
                ping_ms: 15,
                guid: "0123456789abcdef0123456789abcdef",
                guid_verified: true,
                name: "SurvivorExternalCompat",
                in_lobby: false,
            })
            .collect();
        let players_body = format_players_response(&rows);
        assert!(players_body.len() > RCON_DEFAULT_CHUNK_BYTES * 3);
        srv.push_command_response(admin, 1, players_body.as_bytes(), &mut out);
        assert_eq!(out.len(), 4);

        // Reassemble out-of-order + duplicate chunk [3, 1, 0, 0, 2] -> exact byte match.
        let mut asm = BeRconMultipartAssembler::default();
        let order = [3usize, 1, 0, 0, 2];
        let mut assembled = None;
        for &idx in &order {
            match BeRconClientCodec::decode_server_packet(&out[idx].bytes).unwrap() {
                BeRconServerPacket::CommandResponsePart {
                    seq,
                    total_packets,
                    packet_index,
                    chunk,
                } => {
                    assert_eq!(seq, 1);
                    assert_eq!(total_packets, 4);
                    assembled = asm.push_part(seq, total_packets, packet_index, chunk).unwrap();
                }
                other => panic!("expected CommandResponsePart, got {other:?}"),
            }
        }
        assert_eq!(assembled.as_deref(), Some(players_body.as_bytes()));

        // Sequence progression for `admins`, `bans`, `reloadbans`, `#lock`, `#unlock`, `#restart`.
        let expected_cmds = [
            (2u8, "admins", BeRconCommand::Admins),
            (3u8, "bans", BeRconCommand::Bans),
            (4u8, "reloadbans", BeRconCommand::ReloadBans),
            (5u8, "#lock", BeRconCommand::Lock),
            (6u8, "#unlock", BeRconCommand::Unlock),
            (7u8, "#restart", BeRconCommand::Restart),
        ];
        for (seq, text, expected) in expected_cmds {
            out.clear();
            let ev = srv.handle_datagram(
                admin,
                &BeRconClientCodec::encode_command(seq, text).unwrap(),
                2_200 + u64::from(seq) * 10,
                &mut out,
            );
            assert_eq!(
                ev,
                BeRconEvent::Command {
                    admin,
                    seq,
                    command: expected,
                }
            );
        }

        // Duplicate seq == 7 accepted cleanly; CRC32-corrupted packet ignored cleanly.
        assert_eq!(
            srv.handle_datagram(
                admin,
                &BeRconClientCodec::encode_command(7, "#restart").unwrap(),
                2_400,
                &mut out,
            ),
            BeRconEvent::Command {
                admin,
                seq: 7,
                command: BeRconCommand::Restart,
            }
        );
        let mut bad_crc = BeRconClientCodec::encode_command(8, "admins").unwrap();
        bad_crc[3] ^= 0xFF;
        assert!(matches!(
            srv.handle_datagram(admin, &bad_crc, 2_500, &mut out),
            BeRconEvent::IgnoredInvalidPacket(BeRconFrameError::CrcMismatch { .. })
        ));
    }

    #[test]
    fn rcon_lockout_persists_across_ephemeral_ports_and_acl_enforced() {
        let mut cfg = BeRconConfig::new("secret");
        cfg.allowed_ips = vec!["127.0.0.1".parse().unwrap()];
        let mut srv = BeRconServer::new(cfg);
        let mut out = Vec::new();

        // Non-allowlisted IP is rejected cleanly before auth/command handling.
        let blocked: SocketAddr = "10.0.0.99:55000".parse().unwrap();
        assert_eq!(
            srv.handle_datagram(blocked, &BeRconClientCodec::encode_login("secret").unwrap(), 1_000, &mut out),
            BeRconEvent::LoginDenied {
                source: blocked,
                locked_out: false,
            }
        );

        // Wrong password from port 50001 locks out same IP even on port 50002.
        let p1: SocketAddr = "127.0.0.1:50001".parse().unwrap();
        let p2: SocketAddr = "127.0.0.1:50002".parse().unwrap();
        assert_eq!(
            srv.handle_datagram(p1, &BeRconClientCodec::encode_login("wrong").unwrap(), 2_000, &mut out),
            BeRconEvent::LoginDenied {
                source: p1,
                locked_out: false,
            }
        );
        assert!(srv.is_ip_locked_out(&p2, 2_100));
        assert_eq!(
            srv.handle_datagram(p2, &BeRconClientCodec::encode_login("secret").unwrap(), 2_100, &mut out),
            BeRconEvent::LoginDenied {
                source: p2,
                locked_out: true,
            }
        );
    }

    #[test]
    fn broadcast_server_message_truncates_utf8_on_char_boundary() {
        let mut cfg = BeRconConfig::new("secret");
        cfg.max_chunk_bytes = 5;
        let mut srv = BeRconServer::new(cfg);
        let admin: SocketAddr = "127.0.0.1:50010".parse().unwrap();
        let mut out = Vec::new();
        srv.handle_datagram(admin, &BeRconClientCodec::encode_login("secret").unwrap(), 100, &mut out);
        out.clear();

        // 4 bytes 'abcd' + 4-byte emoji (bytes 4..8): max_chunk_bytes=5 cuts inside emoji -> truncates to 4 bytes "abcd".
        let sent = srv.broadcast_server_message("abcd🚀", 200, &mut out);
        assert_eq!(sent, 1);
        let pkt = &out[0].bytes;
        let BeRconServerPacket::ServerMessage { message, .. } =
            BeRconClientCodec::decode_server_packet(pkt).unwrap()
        else {
            panic!("expected ServerMessage");
        };
        assert_eq!(message, "abcd");
    }
}
