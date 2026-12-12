//! BattlEye RCON (`BEServer_x64.cfg`) and DayZ `ban.txt` / `whitelist.txt` parsers.

use std::collections::HashSet;
use std::fmt;
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::net::{IpAddr, Ipv4Addr};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

const MAX_ADMIN_FILE_BYTES: usize = 4 * 1024 * 1024;
const MAX_BE_CFG_BYTES: usize = 256 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AdminConfigError {
    InvalidLine { line: usize, message: String },
    UnknownKey { line: usize, key: String },
    InvalidValue { line: usize, key: &'static str, value: String },
    InvalidIdentifier { line: usize, value: String },
    Io { path: PathBuf, message: String },
}

impl fmt::Display for AdminConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidLine { line, message } => write!(f, "line {line}: {message}"),
            Self::UnknownKey { line, key } => write!(f, "line {line}: unknown key '{key}'"),
            Self::InvalidValue { line, key, value } => {
                write!(f, "line {line}: invalid value '{value}' for '{key}'")
            }
            Self::InvalidIdentifier { line, value } => {
                write!(f, "line {line}: invalid player identifier '{value}'")
            }
            Self::Io { path, message } => write!(f, "I/O error at '{}': {message}", path.display()),
        }
    }
}

impl std::error::Error for AdminConfigError {}

/// Parsed `BEServer_x64.cfg` configuration (fail-closed RCON disabled when password empty or port 0).
#[derive(Clone, PartialEq, Eq)]
pub struct BeServerConfig {
    pub rcon_password: String,
    pub rcon_port: u16,
    pub rcon_ip: IpAddr,
    pub max_ping: Option<u32>,
    pub restrict_rcon: bool,
}

impl Default for BeServerConfig {
    fn default() -> Self {
        Self {
            rcon_password: String::new(),
            rcon_port: 0,
            rcon_ip: IpAddr::V4(Ipv4Addr::LOCALHOST),
            max_ping: None,
            restrict_rcon: false,
        }
    }
}

impl fmt::Debug for BeServerConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("BeServerConfig")
            .field(
                "rcon_password",
                if self.rcon_password.trim().is_empty() {
                    &"<empty>"
                } else {
                    &"<redacted>"
                },
            )
            .field("rcon_port", &self.rcon_port)
            .field("rcon_ip", &self.rcon_ip)
            .field("max_ping", &self.max_ping)
            .field("restrict_rcon", &self.restrict_rcon)
            .finish()
    }
}

impl BeServerConfig {
    /// Parse `BEServer_x64.cfg` text (`RConPassword`, `RConPort`, `RConIP`, `MaxPing`, `RestrictRCon`).
    pub fn parse_str(input: &str) -> Result<Self, AdminConfigError> {
        if input.len() > MAX_BE_CFG_BYTES {
            return Err(AdminConfigError::InvalidLine {
                line: 1,
                message: "BEServer_x64.cfg exceeds maximum size".to_owned(),
            });
        }
        let src = input.strip_prefix('\u{feff}').unwrap_or(input);
        let mut cfg = Self::default();

        for (idx, raw_line) in src.lines().enumerate() {
            let line_no = idx + 1;
            let no_comment = strip_line_comment(raw_line).trim();
            if no_comment.is_empty() {
                continue;
            }
            let (key, raw_val) = split_key_value(no_comment);
            let val = raw_val.trim();

            if key.eq_ignore_ascii_case("RConPassword") {
                cfg.rcon_password = val.to_owned();
            } else if key.eq_ignore_ascii_case("RConPort") {
                let port = val
                    .parse::<u16>()
                    .map_err(|_| AdminConfigError::InvalidValue {
                        line: line_no,
                        key: "RConPort",
                        value: val.to_owned(),
                    })?;
                cfg.rcon_port = port;
            } else if key.eq_ignore_ascii_case("RConIP") {
                let ip = val
                    .parse::<IpAddr>()
                    .map_err(|_| AdminConfigError::InvalidValue {
                        line: line_no,
                        key: "RConIP",
                        value: val.to_owned(),
                    })?;
                cfg.rcon_ip = ip;
            } else if key.eq_ignore_ascii_case("MaxPing") {
                let ping = val
                    .parse::<u32>()
                    .map_err(|_| AdminConfigError::InvalidValue {
                        line: line_no,
                        key: "MaxPing",
                        value: val.to_owned(),
                    })?;
                cfg.max_ping = Some(ping);
            } else if key.eq_ignore_ascii_case("RestrictRCon") {
                if val == "1" || val.eq_ignore_ascii_case("true") {
                    cfg.restrict_rcon = true;
                } else if val == "0" || val.eq_ignore_ascii_case("false") {
                    cfg.restrict_rcon = false;
                } else {
                    return Err(AdminConfigError::InvalidValue {
                        line: line_no,
                        key: "RestrictRCon",
                        value: val.to_owned(),
                    });
                }
            } else {
                return Err(AdminConfigError::UnknownKey {
                    line: line_no,
                    key: key.to_owned(),
                });
            }
        }

        Ok(cfg)
    }

    pub fn from_file(path: impl AsRef<Path>) -> Result<Self, AdminConfigError> {
        let text = read_bounded_utf8(path.as_ref(), MAX_BE_CFG_BYTES)?;
        Self::parse_str(&text)
    }

    /// Fail-closed check: RCON is enabled only when password is non-empty/non-whitespace and port != 0.
    pub fn is_rcon_enabled(&self) -> bool {
        !self.rcon_password.trim().is_empty() && self.rcon_port != 0
    }
}

/// Normalized O(1) ban/whitelist access-control sets with mtime-gated hot-reload and atomic ban writes.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AccessControlLists {
    ban_path: Option<PathBuf>,
    whitelist_path: Option<PathBuf>,
    ban_mtime: Option<SystemTime>,
    whitelist_mtime: Option<SystemTime>,
    banned_ordered: Vec<String>,
    banned_set: HashSet<String>,
    whitelisted_set: HashSet<String>,
}

impl AccessControlLists {
    pub fn from_strs(
        ban_txt: Option<&str>,
        whitelist_txt: Option<&str>,
    ) -> Result<Self, AdminConfigError> {
        let (banned_ordered, banned_set) = match ban_txt {
            Some(s) => parse_id_list(s)?,
            None => (Vec::new(), HashSet::new()),
        };
        let (_, whitelisted_set) = match whitelist_txt {
            Some(s) => parse_id_list(s)?,
            None => (Vec::new(), HashSet::new()),
        };
        Ok(Self {
            ban_path: None,
            whitelist_path: None,
            ban_mtime: None,
            whitelist_mtime: None,
            banned_ordered,
            banned_set,
            whitelisted_set,
        })
    }

    pub fn from_files(
        ban_path: Option<PathBuf>,
        whitelist_path: Option<PathBuf>,
    ) -> Result<Self, AdminConfigError> {
        let mut acl = Self {
            ban_path,
            whitelist_path,
            ..Self::default()
        };
        acl.reload_if_changed()?;
        Ok(acl)
    }

    /// Check file modification timestamps and reload only files whose mtime changed.
    pub fn reload_if_changed(&mut self) -> Result<bool, AdminConfigError> {
        let mut changed = false;

        if let Some(path) = self.ban_path.as_deref() {
            match file_mtime_if_exists(path)? {
                Some(mtime) if self.ban_mtime != Some(mtime) => {
                    let text = read_bounded_utf8(path, MAX_ADMIN_FILE_BYTES)?;
                    let (ordered, set) = parse_id_list(&text)?;
                    self.banned_ordered = ordered;
                    self.banned_set = set;
                    self.ban_mtime = Some(mtime);
                    changed = true;
                }
                None if self.ban_mtime.is_some() || !self.banned_set.is_empty() => {
                    self.banned_ordered.clear();
                    self.banned_set.clear();
                    self.ban_mtime = None;
                    changed = true;
                }
                _ => {}
            }
        }

        if let Some(path) = self.whitelist_path.as_deref() {
            match file_mtime_if_exists(path)? {
                Some(mtime) if self.whitelist_mtime != Some(mtime) => {
                    let text = read_bounded_utf8(path, MAX_ADMIN_FILE_BYTES)?;
                    let (_, set) = parse_id_list(&text)?;
                    self.whitelisted_set = set;
                    self.whitelist_mtime = Some(mtime);
                    changed = true;
                }
                None if self.whitelist_mtime.is_some() || !self.whitelisted_set.is_empty() => {
                    self.whitelisted_set.clear();
                    self.whitelist_mtime = None;
                    changed = true;
                }
                _ => {}
            }
        }

        Ok(changed)
    }

    pub fn is_banned(&self, id: &str) -> bool {
        contains_normalized_id(&self.banned_set, id)
    }

    pub fn is_whitelisted(&self, id: &str) -> bool {
        contains_normalized_id(&self.whitelisted_set, id)
    }

    pub fn ban_count(&self) -> usize {
        self.banned_set.len()
    }

    pub fn whitelist_count(&self) -> usize {
        self.whitelisted_set.len()
    }

    pub fn banned_entries(&self) -> &[String] {
        &self.banned_ordered
    }

    pub fn ban_path(&self) -> Option<&Path> {
        self.ban_path.as_deref()
    }

    pub fn whitelist_path(&self) -> Option<&Path> {
        self.whitelist_path.as_deref()
    }

    /// Validate, add an identifier to the ban set, and atomically persist `ban.txt` if a path is configured.
    pub fn add_ban_and_persist(&mut self, id: &str) -> Result<bool, AdminConfigError> {
        let normalized = normalize_player_id(id).ok_or_else(|| AdminConfigError::InvalidIdentifier {
            line: 1,
            value: id.to_owned(),
        })?;
        if !self.banned_set.insert(normalized.clone()) {
            return Ok(false);
        }
        self.banned_ordered.push(normalized);
        self.persist_bans()?;
        Ok(true)
    }

    /// Remove a banned identifier (by ID string) and atomically persist `ban.txt` if a path is configured.
    pub fn remove_ban_and_persist(&mut self, id: &str) -> Result<bool, AdminConfigError> {
        let normalized = normalize_player_id(id).ok_or_else(|| AdminConfigError::InvalidIdentifier {
            line: 1,
            value: id.to_owned(),
        })?;
        if !self.banned_set.remove(&normalized) {
            return Ok(false);
        }
        self.banned_ordered.retain(|item| item != &normalized);
        self.persist_bans()?;
        Ok(true)
    }

    /// Remove a banned identifier by 0-based index (matching RCON `removeban <index>`) and persist.
    pub fn remove_ban_by_index_and_persist(
        &mut self,
        index: usize,
    ) -> Result<Option<String>, AdminConfigError> {
        if index >= self.banned_ordered.len() {
            return Ok(None);
        }
        let removed = self.banned_ordered.remove(index);
        self.banned_set.remove(&removed);
        self.persist_bans()?;
        Ok(Some(removed))
    }

    fn persist_bans(&mut self) -> Result<(), AdminConfigError> {
        let Some(path) = self.ban_path.as_deref() else {
            return Ok(());
        };
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            fs::create_dir_all(parent).map_err(|e| io_err(parent, e))?;
        }
        let mut content = String::new();
        for entry in &self.banned_ordered {
            content.push_str(entry);
            content.push('\n');
        }
        let tmp_name = format!(
            ".{}.tmp.{}",
            path.file_name()
                .and_then(|s| s.to_str())
                .unwrap_or("ban.txt"),
            std::process::id()
        );
        let tmp_path = path.with_file_name(tmp_name);
        {
            let mut file = File::create(&tmp_path).map_err(|e| io_err(&tmp_path, e))?;
            file.write_all(content.as_bytes())
                .map_err(|e| io_err(&tmp_path, e))?;
            file.sync_all().map_err(|e| io_err(&tmp_path, e))?;
        }
        if let Err(e) = fs::rename(&tmp_path, path) {
            let _ = fs::remove_file(&tmp_path);
            return Err(io_err(path, e));
        }
        self.ban_mtime = file_mtime_if_exists(path)?;
        Ok(())
    }
}

fn strip_line_comment(line: &str) -> &str {
    if let Some(idx) = line.find("//") {
        &line[..idx]
    } else if let Some(idx) = line.find('#') {
        &line[..idx]
    } else {
        line
    }
}

fn split_key_value(line: &str) -> (&str, &str) {
    let bytes = line.as_bytes();
    for (idx, &b) in bytes.iter().enumerate() {
        if b.is_ascii_whitespace() || b == b'=' {
            return (&line[..idx], line[idx + 1..].trim_start_matches([' ', '\t', '=']));
        }
    }
    (line, "")
}

fn parse_id_list(input: &str) -> Result<(Vec<String>, HashSet<String>), AdminConfigError> {
    let src = input.strip_prefix('\u{feff}').unwrap_or(input);
    let mut ordered = Vec::new();
    let mut set = HashSet::new();

    for (idx, raw_line) in src.lines().enumerate() {
        let line_no = idx + 1;
        let without_comment = if let Some(pos) = raw_line.find("//") {
            &raw_line[..pos]
        } else {
            raw_line
        };
        for token in without_comment.split([' ', '\t', ',', ';']) {
            let trimmed = token.trim();
            if trimmed.is_empty() {
                continue;
            }
            let normalized =
                normalize_player_id(trimmed).ok_or_else(|| AdminConfigError::InvalidIdentifier {
                    line: line_no,
                    value: trimmed.to_owned(),
                })?;
            if set.insert(normalized.clone()) {
                ordered.push(normalized);
            }
        }
    }

    Ok((ordered, set))
}

#[inline]
fn is_steam64(s: &str) -> bool {
    (15..=20).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_digit())
}

#[inline]
fn is_dayz_uid(s: &str) -> bool {
    s.len() == 44
        && s.bytes().all(|b| {
            b.is_ascii_alphanumeric() || matches!(b, b'+' | b'/' | b'-' | b'_' | b'=')
        })
}

#[inline]
fn is_be_guid(s: &str) -> bool {
    s.len() == 32 && s.bytes().all(|b| b.is_ascii_hexdigit())
}

pub fn normalize_player_id(raw: &str) -> Option<String> {
    let s = raw.trim();
    if is_steam64(s) || is_dayz_uid(s) {
        Some(s.to_owned())
    } else if is_be_guid(s) {
        Some(s.to_ascii_lowercase())
    } else {
        None
    }
}

fn contains_normalized_id(set: &HashSet<String>, raw: &str) -> bool {
    if set.is_empty() {
        return false;
    }
    let s = raw.trim();
    if is_steam64(s) || is_dayz_uid(s) {
        return set.contains(s);
    }
    if is_be_guid(s) {
        if !s.bytes().any(|b| b.is_ascii_uppercase()) {
            return set.contains(s);
        }
        let mut buf = [0u8; 32];
        for (dst, &src) in buf.iter_mut().zip(s.as_bytes()) {
            *dst = src.to_ascii_lowercase();
        }
        if let Ok(lower) = std::str::from_utf8(&buf) {
            return set.contains(lower);
        }
    }
    false
}

fn file_mtime_if_exists(path: &Path) -> Result<Option<SystemTime>, AdminConfigError> {
    match fs::metadata(path) {
        Ok(meta) => meta.modified().map(Some).map_err(|e| io_err(path, e)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(io_err(path, e)),
    }
}

fn read_bounded_utf8(path: &Path, max_bytes: usize) -> Result<String, AdminConfigError> {
    let file = File::open(path).map_err(|e| io_err(path, e))?;
    let mut buf = Vec::new();
    file.take((max_bytes as u64).saturating_add(1))
        .read_to_end(&mut buf)
        .map_err(|e| io_err(path, e))?;
    if buf.len() > max_bytes {
        return Err(AdminConfigError::Io {
            path: path.to_path_buf(),
            message: format!("file exceeds maximum size ({max_bytes} bytes)"),
        });
    }
    String::from_utf8(buf).map_err(|_| AdminConfigError::Io {
        path: path.to_path_buf(),
        message: "file is not valid UTF-8".to_owned(),
    })
}

fn io_err(path: &Path, err: io::Error) -> AdminConfigError {
    AdminConfigError::Io {
        path: path.to_path_buf(),
        message: err.to_string(),
    }
}

/// VPPAdminTools SuperAdmins permission list (`VPPAdminTools/Permissions/SuperAdmins/SuperAdmins.txt`).
/// Defaults to an empty allowlist (fail-closed) when absent.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct VppPermissionsConfig {
    pub super_admins: Vec<String>,
    super_admin_set: HashSet<String>,
    source_path: Option<PathBuf>,
}

impl VppPermissionsConfig {
    pub fn parse_str(input: &str) -> Result<Self, AdminConfigError> {
        let (super_admins, super_admin_set) = parse_id_list(input)?;
        Ok(Self {
            super_admins,
            super_admin_set,
            source_path: None,
        })
    }

    /// Read `SuperAdmins.txt` from disk, returning a fail-closed empty list if the file is absent.
    pub fn from_file(path: impl AsRef<Path>) -> Result<Self, AdminConfigError> {
        let p = path.as_ref();
        match file_mtime_if_exists(p)? {
            Some(_) => {
                let text = read_bounded_utf8(p, MAX_ADMIN_FILE_BYTES)?;
                let mut cfg = Self::parse_str(&text)?;
                cfg.source_path = Some(p.to_path_buf());
                Ok(cfg)
            }
            None => Ok(Self::default()),
        }
    }

    /// Search `<root>/VPPAdminTools/Permissions/SuperAdmins/SuperAdmins.txt` across candidate roots.
    pub fn discover_and_load(candidates: &[&Path]) -> Result<Self, AdminConfigError> {
        for base in candidates {
            let candidate = base
                .join("VPPAdminTools")
                .join("Permissions")
                .join("SuperAdmins")
                .join("SuperAdmins.txt");
            if candidate.is_file() {
                return Self::from_file(candidate);
            }
        }
        Ok(Self::default())
    }

    pub fn is_super_admin(&self, id: &str) -> bool {
        contains_normalized_id(&self.super_admin_set, id)
    }

    pub fn super_admins(&self) -> &[String] {
        &self.super_admins
    }

    pub fn source_path(&self) -> Option<&Path> {
        self.source_path.as_deref()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::UNIX_EPOCH;

    #[test]
    fn parses_beserver_cfg_and_enforces_fail_closed_rcon() {
        let cfg = BeServerConfig::parse_str(
            "rconpassword secretPass\nrconport 29417\nrconip 127.0.0.1\nmaxping 350\nrestrictRCon 1\n",
        )
        .unwrap();
        assert!(cfg.is_rcon_enabled());
        assert_eq!(cfg.rcon_port, 29417);
        assert_eq!(cfg.rcon_ip, "127.0.0.1".parse::<IpAddr>().unwrap());
        assert_eq!(cfg.max_ping, Some(350));
        assert!(cfg.restrict_rcon);
        assert!(!format!("{cfg:?}").contains("secretPass"));

        let empty_pw = BeServerConfig::parse_str("RConPassword    \nRConPort 29417\n").unwrap();
        assert!(!empty_pw.is_rcon_enabled());

        let zero_port = BeServerConfig::parse_str("RConPassword secret\nRConPort 0\n").unwrap();
        assert!(!zero_port.is_rcon_enabled());

        assert!(matches!(
            BeServerConfig::parse_str("UnknownKey 1\n"),
            Err(AdminConfigError::UnknownKey { line: 1, .. })
        ));
    }

    #[test]
    fn parses_validates_and_reloads_ban_and_whitelist_files() {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("dayz_acl_test_{}_{nanos}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let ban_path = dir.join("ban.txt");
        let wl_path = dir.join("whitelist.txt");

        let steam = "76561198000000001";
        let uid = "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=";
        let guid = "0123456789ABCDEF0123456789ABCDEF";
        fs::write(&ban_path, format!("{steam}, {guid}; // bad players\n")).unwrap();
        fs::write(&wl_path, format!("// allowed\n{uid}\n")).unwrap();

        let mut acl = AccessControlLists::from_files(Some(ban_path.clone()), Some(wl_path)).unwrap();
        assert_eq!(acl.ban_count(), 2);
        assert_eq!(acl.whitelist_count(), 1);
        assert!(acl.is_banned(steam));
        assert!(acl.is_banned(&guid.to_ascii_lowercase()));
        assert!(acl.is_whitelisted(uid));
        assert!(!acl.reload_if_changed().unwrap());

        let new_steam = "76561198000000002";
        assert!(acl.add_ban_and_persist(new_steam).unwrap());
        assert!(!acl.add_ban_and_persist(new_steam).unwrap());
        assert_eq!(acl.ban_count(), 3);
        assert!(acl.remove_ban_and_persist(steam).unwrap());
        assert_eq!(acl.ban_count(), 2);
        let removed_idx = acl.remove_ban_by_index_and_persist(0).unwrap();
        assert_eq!(removed_idx.as_deref(), Some("0123456789abcdef0123456789abcdef"));

        let persisted = fs::read_to_string(&ban_path).unwrap();
        assert_eq!(persisted.trim(), new_steam);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn rejects_invalid_ban_identifiers() {
        assert!(matches!(
            AccessControlLists::from_strs(Some("not-a-valid-id"), None),
            Err(AdminConfigError::InvalidIdentifier { line: 1, .. })
        ));
    }

    #[test]
    fn parses_vpp_superadmins_and_defaults_empty_when_missing() {
        let missing =
            VppPermissionsConfig::from_file("Z:\\nonexistent_vpp_dir\\SuperAdmins.txt").unwrap();
        assert!(missing.super_admins().is_empty());
        assert!(!missing.is_super_admin("76561198000000042"));

        let parsed = VppPermissionsConfig::parse_str(
            "// VPP admins\n76561198000000042\n76561198000000042 // duplicate\n0123456789ABCDEF0123456789ABCDEF\n",
        )
        .unwrap();
        assert_eq!(parsed.super_admins().len(), 2);
        assert!(parsed.is_super_admin("76561198000000042"));
        assert!(parsed.is_super_admin("0123456789abcdef0123456789abcdef"));
        assert!(!parsed.is_super_admin("76561198000000000"));
    }
}
