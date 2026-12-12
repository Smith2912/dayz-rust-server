//! Pure-Rust `serverDZ.cfg` parser and validator.

use std::collections::BTreeMap;
use std::fmt;

const MAX_CFG_BYTES: usize = 4 * 1024 * 1024;
const MAX_CFG_DEPTH: usize = 16;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ServerCfgError {
    InputTooLarge,
    UnexpectedEof,
    MaxDepthExceeded,
    Syntax { line: usize, message: String },
    TypeMismatch { key: String, expected: &'static str },
}

impl fmt::Display for ServerCfgError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InputTooLarge => f.write_str("serverDZ.cfg exceeds maximum size"),
            Self::UnexpectedEof => f.write_str("unexpected end of serverDZ.cfg"),
            Self::MaxDepthExceeded => f.write_str("class nesting exceeds maximum depth"),
            Self::Syntax { line, message } => write!(f, "line {line}: {message}"),
            Self::TypeMismatch { key, expected } => {
                write!(f, "config key '{key}' expected {expected}")
            }
        }
    }
}

impl std::error::Error for ServerCfgError {}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServerCfgValidationError {
    pub field: &'static str,
    pub message: String,
}

impl fmt::Display for ServerCfgValidationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.field, self.message)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum CfgValue {
    String(String),
    Int(i64),
    Float(f64),
    Array(Vec<CfgValue>),
}

#[derive(Debug, Clone, PartialEq)]
pub struct CfgClass {
    pub values: BTreeMap<String, CfgValue>,
    pub classes: BTreeMap<String, CfgClass>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ServerDzConfig {
    pub hostname: String,
    pub password: String,
    pub password_admin: String,
    pub description: String,
    pub enable_whitelist: bool,
    pub max_players: u32,
    pub verify_signatures: u32,
    pub force_same_build: bool,
    pub disable_von: bool,
    pub von_codec_quality: u32,
    pub shard_id: Option<String>,
    pub third_person_view: u32,
    pub disable_crosshair: bool,
    pub disable_personal_light: bool,
    pub lighting_config: u32,
    pub server_time: String,
    pub server_time_acceleration: f64,
    pub server_night_time_acceleration: f64,
    pub server_time_persistent: bool,
    pub guaranteed_updates: u32,
    pub login_queue_concurrent_players: u32,
    pub login_queue_max_players: u32,
    pub instance_id: u32,
    pub storage_auto_fix: bool,
    pub mission_template: Option<String>,
    pub root: CfgClass,
}

impl Default for ServerDzConfig {
    fn default() -> Self {
        Self {
            hostname: String::new(),
            password: String::new(),
            password_admin: String::new(),
            description: String::new(),
            enable_whitelist: false,
            max_players: 60,
            verify_signatures: 2,
            force_same_build: true,
            disable_von: false,
            von_codec_quality: 20,
            shard_id: None,
            third_person_view: 1,
            disable_crosshair: false,
            disable_personal_light: true,
            lighting_config: 0,
            server_time: "SystemTime".to_owned(),
            server_time_acceleration: 1.0,
            server_night_time_acceleration: 1.0,
            server_time_persistent: false,
            guaranteed_updates: 1,
            login_queue_concurrent_players: 5,
            login_queue_max_players: 500,
            instance_id: 1,
            storage_auto_fix: true,
            mission_template: None,
            root: CfgClass {
                values: BTreeMap::new(),
                classes: BTreeMap::new(),
            },
        }
    }
}

impl ServerDzConfig {
    /// Parse a `serverDZ.cfg` text document.
    pub fn parse(input: &str) -> Result<Self, ServerCfgError> {
        if input.len() > MAX_CFG_BYTES {
            return Err(ServerCfgError::InputTooLarge);
        }
        let src = input.strip_prefix('\u{feff}').unwrap_or(input);
        let mut parser = CfgParser {
            bytes: src.as_bytes(),
            pos: 0,
            line: 1,
        };
        let root = parser.parse_class_body(false, 0)?;

        let mut cfg = Self::default();
        if let Some(v) = root.values.get("hostname") {
            cfg.hostname = expect_string("hostname", v)?;
        }
        if let Some(v) = root.values.get("password") {
            cfg.password = expect_string("password", v)?;
        }
        if let Some(v) = root.values.get("passwordAdmin") {
            cfg.password_admin = expect_string("passwordAdmin", v)?;
        }
        if let Some(v) = root.values.get("description") {
            cfg.description = expect_string("description", v)?;
        }
        if let Some(v) = root.values.get("enableWhitelist") {
            cfg.enable_whitelist = expect_bool("enableWhitelist", v)?;
        }
        if let Some(v) = root.values.get("maxPlayers") {
            cfg.max_players = expect_u32("maxPlayers", v)?;
        }
        if let Some(v) = root.values.get("verifySignatures") {
            cfg.verify_signatures = expect_u32("verifySignatures", v)?;
        }
        if let Some(v) = root.values.get("forceSameBuild") {
            cfg.force_same_build = expect_bool("forceSameBuild", v)?;
        }
        if let Some(v) = root.values.get("disableVoN") {
            cfg.disable_von = expect_bool("disableVoN", v)?;
        }
        if let Some(v) = root.values.get("vonCodecQuality") {
            cfg.von_codec_quality = expect_u32("vonCodecQuality", v)?;
        }
        if let Some(v) = root.values.get("shardId") {
            cfg.shard_id = Some(expect_string("shardId", v)?);
        }
        if let Some(v) = root.values.get("thirdPersonView") {
            cfg.third_person_view = expect_u32("thirdPersonView", v)?;
        }
        if let Some(v) = root.values.get("disableCrosshair") {
            cfg.disable_crosshair = expect_bool("disableCrosshair", v)?;
        }
        if let Some(v) = root.values.get("disablePersonalLight") {
            cfg.disable_personal_light = expect_bool("disablePersonalLight", v)?;
        }
        if let Some(v) = root.values.get("lightingConfig") {
            cfg.lighting_config = expect_u32("lightingConfig", v)?;
        }
        if let Some(v) = root.values.get("serverTime") {
            cfg.server_time = expect_string("serverTime", v)?;
        }
        if let Some(v) = root.values.get("serverTimeAcceleration") {
            cfg.server_time_acceleration = expect_f64("serverTimeAcceleration", v)?;
        }
        if let Some(v) = root.values.get("serverNightTimeAcceleration") {
            cfg.server_night_time_acceleration = expect_f64("serverNightTimeAcceleration", v)?;
        }
        if let Some(v) = root.values.get("serverTimePersistent") {
            cfg.server_time_persistent = expect_bool("serverTimePersistent", v)?;
        }
        if let Some(v) = root.values.get("guaranteedUpdates") {
            cfg.guaranteed_updates = expect_u32("guaranteedUpdates", v)?;
        }
        if let Some(v) = root.values.get("loginQueueConcurrentPlayers") {
            cfg.login_queue_concurrent_players = expect_u32("loginQueueConcurrentPlayers", v)?;
        }
        if let Some(v) = root.values.get("loginQueueMaxPlayers") {
            cfg.login_queue_max_players = expect_u32("loginQueueMaxPlayers", v)?;
        }
        if let Some(v) = root.values.get("instanceId") {
            cfg.instance_id = expect_u32("instanceId", v)?;
        }
        if let Some(v) = root.values.get("storageAutoFix") {
            cfg.storage_auto_fix = expect_bool("storageAutoFix", v)?;
        }
        if let Some(missions) = root.classes.get("Missions")
            && let Some(dayz) = missions.classes.get("DayZ")
            && let Some(tpl) = dayz.values.get("template")
        {
            cfg.mission_template = Some(expect_string("Missions.DayZ.template", tpl)?);
        }
        cfg.root = root;
        Ok(cfg)
    }

    /// Validate all DayZ server config constraints, returning every violation found.
    pub fn validate(&self) -> Result<(), Vec<ServerCfgValidationError>> {
        let mut errors = Vec::new();
        let mut push = |field: &'static str, msg: String| {
            errors.push(ServerCfgValidationError { field, message: msg });
        };

        if self.hostname.trim().is_empty() {
            push("hostname", "must not be empty".to_owned());
        }
        if self.max_players == 0 {
            push("maxPlayers", "must be >= 1".to_owned());
        }
        if self.verify_signatures != 0 && self.verify_signatures != 2 {
            push(
                "verifySignatures",
                format!("unsupported value {} (expected 2, or 0 for disabled)", self.verify_signatures),
            );
        }
        if self.von_codec_quality > 30 {
            push(
                "vonCodecQuality",
                format!("{} exceeds maximum 30", self.von_codec_quality),
            );
        }
        if let Some(shard) = &self.shard_id
            && !shard.is_empty()
            && (shard.len() != 6 || !shard.bytes().all(|b| b.is_ascii_alphanumeric()))
        {
            push(
                "shardId",
                format!("'{shard}' must be 6 ASCII alphanumeric characters"),
            );
        }
        if self.third_person_view > 2 {
            push(
                "thirdPersonView",
                format!("{} must be 0, 1, or 2", self.third_person_view),
            );
        }
        if self.lighting_config > 1 {
            push(
                "lightingConfig",
                format!("{} must be 0 or 1", self.lighting_config),
            );
        }
        if !validate_server_time(&self.server_time) {
            push(
                "serverTime",
                format!("'{}' must be 'SystemTime' or 'YYYY/MM/DD/HH/MM'", self.server_time),
            );
        }
        if !self.server_time_acceleration.is_finite()
            || !(0.0..=24.0).contains(&self.server_time_acceleration)
        {
            push(
                "serverTimeAcceleration",
                format!("{} must be in 0.0..=24.0", self.server_time_acceleration),
            );
        }
        if !self.server_night_time_acceleration.is_finite()
            || !(0.1..=64.0).contains(&self.server_night_time_acceleration)
        {
            push(
                "serverNightTimeAcceleration",
                format!(
                    "{} must be in 0.1..=64.0",
                    self.server_night_time_acceleration
                ),
            );
        }
        if self.guaranteed_updates != 1 {
            push(
                "guaranteedUpdates",
                format!("{} must be 1", self.guaranteed_updates),
            );
        }
        if self.login_queue_concurrent_players == 0 {
            push("loginQueueConcurrentPlayers", "must be >= 1".to_owned());
        }
        if self.login_queue_max_players == 0 {
            push("loginQueueMaxPlayers", "must be >= 1".to_owned());
        }
        if self.instance_id == 0 {
            push("instanceId", "must be >= 1".to_owned());
        }
        match &self.mission_template {
            Some(t) if !t.trim().is_empty() => {}
            _ => push(
                "Missions.DayZ.template",
                "mission template must be configured and non-empty".to_owned(),
            ),
        }

        if errors.is_empty() {
            Ok(())
        } else {
            Err(errors)
        }
    }
}

fn validate_server_time(value: &str) -> bool {
    if value == "SystemTime" {
        return true;
    }
    let parts: Vec<&str> = value.split('/').collect();
    if parts.len() != 5 {
        return false;
    }
    let Ok(year) = parts[0].parse::<u32>() else {
        return false;
    };
    let Ok(month) = parts[1].parse::<u32>() else {
        return false;
    };
    let Ok(day) = parts[2].parse::<u32>() else {
        return false;
    };
    let Ok(hour) = parts[3].parse::<u32>() else {
        return false;
    };
    let Ok(minute) = parts[4].parse::<u32>() else {
        return false;
    };
    year >= 1970
        && (1..=12).contains(&month)
        && (1..=31).contains(&day)
        && hour <= 23
        && minute <= 59
}

fn expect_string(key: &str, v: &CfgValue) -> Result<String, ServerCfgError> {
    match v {
        CfgValue::String(s) => Ok(s.clone()),
        _ => Err(ServerCfgError::TypeMismatch {
            key: key.to_owned(),
            expected: "string",
        }),
    }
}

fn expect_u32(key: &str, v: &CfgValue) -> Result<u32, ServerCfgError> {
    match v {
        CfgValue::Int(i) if *i >= 0 && *i <= u32::MAX as i64 => Ok(*i as u32),
        _ => Err(ServerCfgError::TypeMismatch {
            key: key.to_owned(),
            expected: "unsigned integer",
        }),
    }
}

fn expect_bool(key: &str, v: &CfgValue) -> Result<bool, ServerCfgError> {
    match v {
        CfgValue::Int(0) => Ok(false),
        CfgValue::Int(1) => Ok(true),
        _ => Err(ServerCfgError::TypeMismatch {
            key: key.to_owned(),
            expected: "0 or 1",
        }),
    }
}

fn expect_f64(key: &str, v: &CfgValue) -> Result<f64, ServerCfgError> {
    match v {
        CfgValue::Float(f) if f.is_finite() => Ok(*f),
        CfgValue::Int(i) => Ok(*i as f64),
        _ => Err(ServerCfgError::TypeMismatch {
            key: key.to_owned(),
            expected: "number",
        }),
    }
}

struct CfgParser<'a> {
    bytes: &'a [u8],
    pos: usize,
    line: usize,
}

impl<'a> CfgParser<'a> {
    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }

    fn advance(&mut self) -> Option<u8> {
        let b = self.bytes.get(self.pos).copied()?;
        if b == b'\n' {
            self.line += 1;
        }
        self.pos += 1;
        Some(b)
    }

    fn skip_ws_and_comments(&mut self) -> Result<(), ServerCfgError> {
        loop {
            while let Some(b) = self.peek() {
                if b.is_ascii_whitespace() {
                    self.advance();
                } else {
                    break;
                }
            }
            if self.bytes.get(self.pos..self.pos + 2) == Some(b"//") {
                self.pos += 2;
                while let Some(b) = self.advance() {
                    if b == b'\n' {
                        break;
                    }
                }
            } else if self.bytes.get(self.pos..self.pos + 2) == Some(b"/*") {
                let start_line = self.line;
                self.pos += 2;
                let mut closed = false;
                while self.pos + 1 < self.bytes.len() {
                    if self.bytes[self.pos] == b'*' && self.bytes[self.pos + 1] == b'/' {
                        self.pos += 2;
                        closed = true;
                        break;
                    }
                    self.advance();
                }
                if !closed {
                    return Err(ServerCfgError::Syntax {
                        line: start_line,
                        message: "unterminated block comment".to_owned(),
                    });
                }
            } else {
                break;
            }
        }
        Ok(())
    }

    fn read_ident(&mut self) -> Result<String, ServerCfgError> {
        let start = self.pos;
        while let Some(b) = self.peek() {
            if b.is_ascii_alphanumeric() || b == b'_' {
                self.advance();
            } else {
                break;
            }
        }
        if self.pos == start {
            return Err(ServerCfgError::Syntax {
                line: self.line,
                message: "expected identifier".to_owned(),
            });
        }
        Ok(std::str::from_utf8(&self.bytes[start..self.pos])
            .map_err(|_| ServerCfgError::Syntax {
                line: self.line,
                message: "invalid UTF-8 in identifier".to_owned(),
            })?
            .to_owned())
    }

    fn read_string(&mut self) -> Result<String, ServerCfgError> {
        let start_line = self.line;
        if self.advance() != Some(b'"') {
            return Err(ServerCfgError::Syntax {
                line: start_line,
                message: "expected '\"'".to_owned(),
            });
        }
        let mut raw = Vec::new();
        while let Some(b) = self.advance() {
            if b == b'"' {
                // RV configs sometimes escape quotes as `""`
                if self.peek() == Some(b'"') {
                    self.advance();
                    raw.push(b'"');
                } else {
                    return String::from_utf8(raw).map_err(|_| ServerCfgError::Syntax {
                        line: start_line,
                        message: "invalid UTF-8 in string literal".to_owned(),
                    });
                }
            } else if b == b'\\' {
                let next = self.advance().ok_or(ServerCfgError::UnexpectedEof)?;
                match next {
                    b'n' => raw.push(b'\n'),
                    b'r' => raw.push(b'\r'),
                    b't' => raw.push(b'\t'),
                    b'\\' => raw.push(b'\\'),
                    b'"' => raw.push(b'"'),
                    other => {
                        raw.push(b'\\');
                        raw.push(other);
                    }
                }
            } else {
                raw.push(b);
            }
        }
        Err(ServerCfgError::Syntax {
            line: start_line,
            message: "unterminated string literal".to_owned(),
        })
    }

    fn read_number(&mut self) -> Result<CfgValue, ServerCfgError> {
        let start_line = self.line;
        let start = self.pos;
        if matches!(self.peek(), Some(b'-' | b'+')) {
            self.advance();
        }
        let mut has_dot_or_exp = false;
        while let Some(b) = self.peek() {
            if b.is_ascii_digit() {
                self.advance();
            } else if matches!(b, b'.' | b'e' | b'E') {
                has_dot_or_exp = true;
                self.advance();
                if matches!(b, b'e' | b'E') && matches!(self.peek(), Some(b'-' | b'+')) {
                    self.advance();
                }
            } else {
                break;
            }
        }
        let raw = std::str::from_utf8(&self.bytes[start..self.pos]).map_err(|_| {
            ServerCfgError::Syntax {
                line: start_line,
                message: "invalid UTF-8 in number".to_owned(),
            }
        })?;
        if has_dot_or_exp {
            let f = raw.parse::<f64>().map_err(|_| ServerCfgError::Syntax {
                line: start_line,
                message: format!("invalid float '{raw}'"),
            })?;
            Ok(CfgValue::Float(f))
        } else {
            let i = raw.parse::<i64>().map_err(|_| ServerCfgError::Syntax {
                line: start_line,
                message: format!("invalid integer '{raw}'"),
            })?;
            Ok(CfgValue::Int(i))
        }
    }

    fn read_value(&mut self, depth: usize) -> Result<CfgValue, ServerCfgError> {
        if depth > MAX_CFG_DEPTH {
            return Err(ServerCfgError::MaxDepthExceeded);
        }
        self.skip_ws_and_comments()?;
        match self.peek() {
            Some(b'"') => Ok(CfgValue::String(self.read_string()?)),
            Some(b'{') => {
                self.advance();
                let mut items = Vec::new();
                loop {
                    self.skip_ws_and_comments()?;
                    if self.peek() == Some(b'}') {
                        self.advance();
                        break;
                    }
                    items.push(self.read_value(depth + 1)?);
                    self.skip_ws_and_comments()?;
                    if self.peek() == Some(b',') {
                        self.advance();
                    } else if self.peek() != Some(b'}') {
                        return Err(ServerCfgError::Syntax {
                            line: self.line,
                            message: "expected ',' or '}' in array".to_owned(),
                        });
                    }
                }
                Ok(CfgValue::Array(items))
            }
            Some(b) if b.is_ascii_digit() || b == b'-' || b == b'+' || b == b'.' => {
                self.read_number()
            }
            Some(_) => Err(ServerCfgError::Syntax {
                line: self.line,
                message: "unexpected token in config value".to_owned(),
            }),
            None => Err(ServerCfgError::UnexpectedEof),
        }
    }

    fn parse_class_body(
        &mut self,
        expect_closing_brace: bool,
        depth: usize,
    ) -> Result<CfgClass, ServerCfgError> {
        if depth > MAX_CFG_DEPTH {
            return Err(ServerCfgError::MaxDepthExceeded);
        }
        let mut values = BTreeMap::new();
        let mut classes = BTreeMap::new();

        loop {
            self.skip_ws_and_comments()?;
            match self.peek() {
                None => {
                    if expect_closing_brace {
                        return Err(ServerCfgError::UnexpectedEof);
                    }
                    break;
                }
                Some(b'}') => {
                    if expect_closing_brace {
                        self.advance();
                        break;
                    }
                    return Err(ServerCfgError::Syntax {
                        line: self.line,
                        message: "unexpected '}' at top level".to_owned(),
                    });
                }
                Some(_) => {}
            }

            let ident = self.read_ident()?;
            self.skip_ws_and_comments()?;
            if ident == "class" {
                let class_name = self.read_ident()?;
                self.skip_ws_and_comments()?;
                // Optional inheritance `: BaseClass`
                if self.peek() == Some(b':') {
                    self.advance();
                    self.skip_ws_and_comments()?;
                    let _base = self.read_ident()?;
                    self.skip_ws_and_comments()?;
                }
                if self.peek() == Some(b';') {
                    // Forward declaration `class Foo;`
                    self.advance();
                    continue;
                }
                if self.peek() != Some(b'{') {
                    return Err(ServerCfgError::Syntax {
                        line: self.line,
                        message: format!("expected '{{' after class {class_name}"),
                    });
                }
                self.advance();
                let nested = self.parse_class_body(true, depth + 1)?;
                self.skip_ws_and_comments()?;
                if self.peek() == Some(b';') {
                    self.advance();
                }
                classes.insert(class_name, nested);
            } else {
                // Optional array suffix `[]`
                let mut is_array = false;
                if self.bytes.get(self.pos..self.pos + 2) == Some(b"[]") {
                    self.pos += 2;
                    is_array = true;
                    self.skip_ws_and_comments()?;
                }
                if self.peek() != Some(b'=') {
                    return Err(ServerCfgError::Syntax {
                        line: self.line,
                        message: format!("expected '=' after '{ident}'"),
                    });
                }
                self.advance();
                let val = self.read_value(depth + 1)?;
                if is_array && !matches!(val, CfgValue::Array(_)) {
                    return Err(ServerCfgError::Syntax {
                        line: self.line,
                        message: format!("expected '{{...}}' array for '{ident}[]'"),
                    });
                }
                self.skip_ws_and_comments()?;
                if self.peek() != Some(b';') {
                    return Err(ServerCfgError::Syntax {
                        line: self.line,
                        message: format!("expected ';' after value for '{ident}'"),
                    });
                }
                self.advance();
                values.insert(ident, val);
            }
        }

        Ok(CfgClass { values, classes })
    }
}
