//! Pure-Rust `.423` `storage_1\players.db` SQLite schema constants, UID normalizer,
//! `PlayersDbBackend` trait, deterministic in-memory backend, async batch command
//! stream (`cmd=0` Save / `cmd=1` Kill), and character binary blob v2 codec.

use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, fmt};

pub mod migration;
pub mod sqlite_store;
pub mod vanilla_ce;

pub const DB_FILE_NAME: &str = "players.db";
pub const MAX_UID_CHARS: usize = 64;
pub const MAX_CHARACTER_BLOB_BYTES: usize = 1024 * 1024;
pub const MAX_BATCH_COMMANDS: usize = 4096;

pub const BLOB_VERSION_V2: u16 = 2;
pub const BLOB_HEADER_V2_LEN: usize = 14;
pub const SCRIPT_VERSION_MIN: u32 = 0x64;
pub const SCRIPT_VERSION_MAX: u32 = 0x6A;

pub const DB_VERSION_ID: i32 = 1;
pub const DB_VERSION_STRUCTURE: i32 = 0;

/// Exact `.423` `DayZServer_x64.exe` SQLite DDL and query statements (`REPORT.md` §6.2).
pub mod sql {
    /// `0x1411CAA00` (`0x1408F7940`)
    pub const CHECK_DB_VERSIONS_TABLE: &str =
        "SELECT name FROM sqlite_master WHERE type='table' AND name='DB_Versions';";
    /// `0x1411CAB80` (`0x1408F7940`)
    pub const CREATE_DB_VERSIONS_TABLE: &str = "CREATE TABLE IF NOT EXISTS DB_Versions ( Id INTEGER PRIMARY KEY NOT NULL, Structure INTEGER NOT NULL DEFAULT 0 );";
    /// `0x1411CAA90` (`0x1408F7A05`, binds `1, 0`)
    pub const INSERT_DB_VERSION: &str =
        "INSERT OR REPLACE INTO DB_Versions (Id, Structure) VALUES (?, ?)";
    /// `0x1411CAC70` (`0x1408F7940`)
    pub const CREATE_PLAYERS_TABLE: &str = "CREATE TABLE IF NOT EXISTS Players ( Id INTEGER PRIMARY KEY NOT NULL, Alive INTEGER NOT NULL, UID CHAR(64) UNIQUE NOT NULL, Data BLOB NULL );";
    /// `0x1411CAFB8` (`0x1408F7F10`)
    pub const LOOKUP_BY_UID: &str = "SELECT Id, Alive FROM Players WHERE UID=?";
    /// `0x1411CAF78` (`0x1408F7F10`)
    pub const INSERT_NEW: &str = "INSERT INTO Players (Alive, UID, Data) VALUES (0,?,NULL)";
    /// `0x1411CB018` (`0x1408F7DB0`)
    pub const LOAD_BLOB: &str = "SELECT Alive, Data FROM Players WHERE Id=?";
    /// `0x1411CB308` (`0x1408F8110`)
    pub const SAVE_PLAYER: &str = "UPDATE Players SET Alive=1, Data=? WHERE Id=?";
    /// `0x1411CB338` (`0x1408F7D40`)
    pub const KILL_PLAYER: &str = "UPDATE Players SET Alive=0 WHERE Id=?";
    /// `0x1411CAD40` (`0x1408F8220` legacy Base64 -> Base64-URL UID rewrite expression)
    pub const MIGRATE_UID_NORMALIZE_EXPR: &str = "REPLACE(REPLACE(UID,'+','-'),'/','_')";
    /// `0x1411CB0D0` (`0x1408F8220`)
    pub const MIGRATE_ENUM_ROWS: &str = "SELECT Id, Alive FROM Players";
    /// `0x1411CB0F0` (`0x1408F8220`)
    pub const MIGRATE_READ_BLOB: &str = "SELECT Data FROM Players WHERE Id=?";
    /// `0x1411CB118` (`0x1408F8220`)
    pub const MIGRATE_WRITE_BLOB: &str = "UPDATE Players SET Data=?, Alive=1 WHERE Id=?";
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PlayersDbError {
    InvalidUid {
        reason: &'static str,
    },
    PlayerIdNotFound {
        id: i64,
    },
    InvalidPlayerId {
        id: i64,
    },
    BlobTooLarge {
        len: usize,
        max: usize,
    },
    TruncatedBlob {
        len: usize,
        min: usize,
    },
    UnsupportedBlobVersion {
        version: u16,
    },
    ScriptVersionOutOfRange {
        script_version: u32,
    },
    InvalidBatchStream {
        offset: usize,
        reason: &'static str,
    },
    BatchLimitExceeded {
        count: usize,
        max: usize,
    },
    StorageIo {
        detail: String,
    },
}

impl fmt::Display for PlayersDbError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidUid { reason } => write!(f, "invalid players.db UID: {reason}"),
            Self::PlayerIdNotFound { id } => write!(f, "players.db row Id={id} not found"),
            Self::InvalidPlayerId { id } => write!(f, "invalid players.db row Id={id}"),
            Self::BlobTooLarge { len, max } => {
                write!(f, "character blob size {len} exceeds limit {max}")
            }
            Self::TruncatedBlob { len, min } => {
                write!(f, "character blob truncated ({len} < {min} bytes)")
            }
            Self::UnsupportedBlobVersion { version } => {
                write!(f, "unsupported character blob version {version}")
            }
            Self::ScriptVersionOutOfRange { script_version } => write!(
                f,
                "character blob scriptVersion {script_version:#x} outside 0x64..=0x6A"
            ),
            Self::InvalidBatchStream { offset, reason } => {
                write!(f, "invalid batch stream at byte {offset}: {reason}")
            }
            Self::BatchLimitExceeded { count, max } => {
                write!(f, "batch command count {count} exceeds limit {max}")
            }
            Self::StorageIo { detail } => {
                write!(f, "players storage I/O error: {detail}")
            }
        }
    }
}

impl std::error::Error for PlayersDbError {}

/// Normalizes a DayZ Bohemia/Steam UID from Base64 to Base64-URL (`+` -> `-`, `/` -> `_`),
/// matching `0x1408F8220` (`REPLACE(REPLACE(UID,'+','-'),'/','_')`) and enforcing `CHAR(64)`.
pub fn normalize_uid(uid: &str) -> Result<String, PlayersDbError> {
    with_normalized_uid(uid, str::to_owned)
}

/// Zero-allocation stack-buffered UID normalizer (`<= MAX_UID_CHARS = 64` bytes).
#[inline]
pub(crate) fn with_normalized_uid<R>(
    uid: &str,
    f: impl FnOnce(&str) -> R,
) -> Result<R, PlayersDbError> {
    let bytes = uid.as_bytes();
    if bytes.is_empty() {
        return Err(PlayersDbError::InvalidUid {
            reason: "must not be empty",
        });
    }
    if bytes.len() > MAX_UID_CHARS {
        return Err(PlayersDbError::InvalidUid {
            reason: "exceeds CHAR(64) limit",
        });
    }
    let mut buf = [0u8; MAX_UID_CHARS];
    let mut changed = false;
    for (dst, &b) in buf.iter_mut().zip(bytes.iter()) {
        if b.is_ascii_control() {
            return Err(PlayersDbError::InvalidUid {
                reason: "contains control characters",
            });
        }
        *dst = match b {
            b'+' => {
                changed = true;
                b'-'
            }
            b'/' => {
                changed = true;
                b'_'
            }
            other => other,
        };
    }
    if !changed {
        return Ok(f(uid));
    }
    let norm = std::str::from_utf8(&buf[..bytes.len()]).map_err(|_| PlayersDbError::InvalidUid {
        reason: "invalid UTF-8 uid",
    })?;
    Ok(f(norm))
}

/// Exact `.423` `LookupByUid` (`0x1408F7F10`) status outcome.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum LookupOutcome {
    /// Existing row with `Alive == 0` (status `0`).
    DeadExisting { id: i64 },
    /// Existing row with `Alive == 1` (status `1`).
    AliveExisting { id: i64 },
    /// Newly inserted row with `Alive = 0, Data = NULL` (status `2`).
    CreatedNew { id: i64 },
}

impl LookupOutcome {
    pub fn id(self) -> i64 {
        match self {
            Self::DeadExisting { id } | Self::AliveExisting { id } | Self::CreatedNew { id } => id,
        }
    }

    /// Returns the exact integer status code from `DayZServer_x64.exe!0x1408F7F10`.
    pub fn status_code(self) -> u8 {
        match self {
            Self::DeadExisting { .. } => 0,
            Self::AliveExisting { .. } => 1,
            Self::CreatedNew { .. } => 2,
        }
    }
}

/// Exact `.423` `LoadBlob` (`0x1408F7DB0`) outcome.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum LoadBlobOutcome {
    /// Row has `Alive == 1` and returned `Data` bytes (status `1`).
    Loaded { data: Vec<u8> },
    /// Row has `Alive != 1` (status `2`; client spawns fresh).
    NotAlive,
}

impl LoadBlobOutcome {
    /// Returns the exact integer status code from `DayZServer_x64.exe!0x1408F7DB0`.
    pub fn status_code(&self) -> u8 {
        match self {
            Self::Loaded { .. } => 1,
            Self::NotAlive => 2,
        }
    }
}

/// Async batch persistence command (`0x1408FB9F0`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum DbBatchCommand {
    /// `cmd == 0`: `UPDATE Players SET Alive=1, Data=? WHERE Id=?`
    Save { player_id: i32, data: Vec<u8> },
    /// `cmd == 1`: `UPDATE Players SET Alive=0 WHERE Id=?`
    Kill { player_id: i32 },
}

/// Encodes `commands` into the `.423` batch command stream (`cmd=0` Save / `cmd=1` Kill).
pub fn encode_batch_stream(commands: &[DbBatchCommand]) -> Result<Vec<u8>, PlayersDbError> {
    if commands.len() > MAX_BATCH_COMMANDS {
        return Err(PlayersDbError::BatchLimitExceeded {
            count: commands.len(),
            max: MAX_BATCH_COMMANDS,
        });
    }
    let mut out = Vec::new();
    for cmd in commands {
        match cmd {
            DbBatchCommand::Save { player_id, data } => {
                if *player_id <= 0 {
                    return Err(PlayersDbError::InvalidPlayerId {
                        id: i64::from(*player_id),
                    });
                }
                if data.len() > MAX_CHARACTER_BLOB_BYTES {
                    return Err(PlayersDbError::BlobTooLarge {
                        len: data.len(),
                        max: MAX_CHARACTER_BLOB_BYTES,
                    });
                }
                let len_i32 = i32::try_from(data.len()).map_err(|_| PlayersDbError::BlobTooLarge {
                    len: data.len(),
                    max: MAX_CHARACTER_BLOB_BYTES,
                })?;
                out.push(0u8);
                out.extend_from_slice(&player_id.to_le_bytes());
                out.extend_from_slice(&len_i32.to_le_bytes());
                out.extend_from_slice(data);
            }
            DbBatchCommand::Kill { player_id } => {
                if *player_id <= 0 {
                    return Err(PlayersDbError::InvalidPlayerId {
                        id: i64::from(*player_id),
                    });
                }
                out.push(1u8);
                out.extend_from_slice(&player_id.to_le_bytes());
            }
        }
    }
    Ok(out)
}

/// Decodes a serialized `.423` async batch command stream (`cmd=0` Save / `cmd=1` Kill).
pub fn decode_batch_stream(bytes: &[u8]) -> Result<Vec<DbBatchCommand>, PlayersDbError> {
    let mut pos = 0usize;
    let mut cmds = Vec::new();
    while pos < bytes.len() {
        if cmds.len() >= MAX_BATCH_COMMANDS {
            return Err(PlayersDbError::BatchLimitExceeded {
                count: cmds.len() + 1,
                max: MAX_BATCH_COMMANDS,
            });
        }
        let cmd_byte = bytes[pos];
        pos += 1;
        let id_bytes: [u8; 4] = bytes
            .get(pos..pos + 4)
            .and_then(|s| s.try_into().ok())
            .ok_or(PlayersDbError::InvalidBatchStream {
                offset: pos,
                reason: "truncated player id",
            })?;
        let player_id = i32::from_le_bytes(id_bytes);
        if player_id <= 0 {
            return Err(PlayersDbError::InvalidBatchStream {
                offset: pos,
                reason: "non-positive player id",
            });
        }
        pos += 4;

        match cmd_byte {
            0 => {
                let len_bytes: [u8; 4] = bytes
                    .get(pos..pos + 4)
                    .and_then(|s| s.try_into().ok())
                    .ok_or(PlayersDbError::InvalidBatchStream {
                        offset: pos,
                        reason: "truncated save payload length",
                    })?;
                let len_i32 = i32::from_le_bytes(len_bytes);
                if len_i32 < 0 {
                    return Err(PlayersDbError::InvalidBatchStream {
                        offset: pos,
                        reason: "negative save payload length",
                    });
                }
                let len = len_i32 as usize;
                if len > MAX_CHARACTER_BLOB_BYTES {
                    return Err(PlayersDbError::BlobTooLarge {
                        len,
                        max: MAX_CHARACTER_BLOB_BYTES,
                    });
                }
                pos += 4;
                let data = bytes
                    .get(pos..pos + len)
                    .ok_or(PlayersDbError::InvalidBatchStream {
                        offset: pos,
                        reason: "truncated save payload bytes",
                    })?
                    .to_vec();
                pos += len;
                cmds.push(DbBatchCommand::Save { player_id, data });
            }
            1 => {
                cmds.push(DbBatchCommand::Kill { player_id });
            }
            _ => {
                return Err(PlayersDbError::InvalidBatchStream {
                    offset: pos - 1,
                    reason: "unknown batch command opcode (expected 0 or 1)",
                });
            }
        }
    }
    Ok(cmds)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct BatchApplyReport {
    pub commands_applied: usize,
    pub saved_count: usize,
    pub killed_count: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct MigrationReport {
    pub uids_normalized: usize,
    pub blobs_upgraded: usize,
    pub invalid_rows_killed: usize,
}

/// Binary character blob v2 (`version=2`, 14B `0x0E` header, 4B `scriptVersion` in `0x64..=0x6A`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CharacterBlobV2 {
    pub version: u16,
    /// Trailing 12 bytes of the 14-byte (`0x0E`) engine header after `u16 version`.
    pub engine_header: [u8; 12],
    /// `0x64..=0x6A` (`100..=106`) validated at `DayZServer_x64.exe!0x1408F72B8`.
    pub script_version: u32,
    pub payload: Vec<u8>,
}

impl CharacterBlobV2 {
    pub const MIN_ENCODED_LEN: usize = BLOB_HEADER_V2_LEN + 4;

    pub fn new(script_version: u32, payload: Vec<u8>) -> Result<Self, PlayersDbError> {
        Self::with_engine_header([0u8; 12], script_version, payload)
    }

    pub fn with_engine_header(
        engine_header: [u8; 12],
        script_version: u32,
        payload: Vec<u8>,
    ) -> Result<Self, PlayersDbError> {
        if !(SCRIPT_VERSION_MIN..=SCRIPT_VERSION_MAX).contains(&script_version) {
            return Err(PlayersDbError::ScriptVersionOutOfRange { script_version });
        }
        let total = Self::MIN_ENCODED_LEN.saturating_add(payload.len());
        if total > MAX_CHARACTER_BLOB_BYTES {
            return Err(PlayersDbError::BlobTooLarge {
                len: total,
                max: MAX_CHARACTER_BLOB_BYTES,
            });
        }
        Ok(Self {
            version: BLOB_VERSION_V2,
            engine_header,
            script_version,
            payload,
        })
    }

    /// Parses a v2 character blob (`version == 2`, 14B header, `scriptVersion` in `0x64..=0x6A`).
    pub fn parse(bytes: &[u8]) -> Result<Self, PlayersDbError> {
        if bytes.len() > MAX_CHARACTER_BLOB_BYTES {
            return Err(PlayersDbError::BlobTooLarge {
                len: bytes.len(),
                max: MAX_CHARACTER_BLOB_BYTES,
            });
        }
        if bytes.len() < Self::MIN_ENCODED_LEN {
            return Err(PlayersDbError::TruncatedBlob {
                len: bytes.len(),
                min: Self::MIN_ENCODED_LEN,
            });
        }
        let version = u16::from_le_bytes([bytes[0], bytes[1]]);
        if version != BLOB_VERSION_V2 {
            return Err(PlayersDbError::UnsupportedBlobVersion { version });
        }
        let engine_header: [u8; 12] = bytes[2..BLOB_HEADER_V2_LEN]
            .try_into()
            .expect("12-byte engine header slice");
        let script_version = u32::from_le_bytes(
            bytes[BLOB_HEADER_V2_LEN..BLOB_HEADER_V2_LEN + 4]
                .try_into()
                .expect("4-byte scriptVersion"),
        );
        if !(SCRIPT_VERSION_MIN..=SCRIPT_VERSION_MAX).contains(&script_version) {
            return Err(PlayersDbError::ScriptVersionOutOfRange { script_version });
        }
        Ok(Self {
            version,
            engine_header,
            script_version,
            payload: bytes[Self::MIN_ENCODED_LEN..].to_vec(),
        })
    }

    /// Upgrades a legacy v1 (`version == 1`) or already-v2 blob to `CharacterBlobV2` (`0x1408F70F0`).
    pub fn migrate_from_legacy(bytes: &[u8]) -> Result<Self, PlayersDbError> {
        if bytes.len() > MAX_CHARACTER_BLOB_BYTES {
            return Err(PlayersDbError::BlobTooLarge {
                len: bytes.len(),
                max: MAX_CHARACTER_BLOB_BYTES,
            });
        }
        if bytes.len() < Self::MIN_ENCODED_LEN {
            return Err(PlayersDbError::TruncatedBlob {
                len: bytes.len(),
                min: Self::MIN_ENCODED_LEN,
            });
        }
        let version = u16::from_le_bytes([bytes[0], bytes[1]]);
        if version != 1 && version != BLOB_VERSION_V2 {
            return Err(PlayersDbError::UnsupportedBlobVersion { version });
        }
        let engine_header: [u8; 12] = bytes[2..BLOB_HEADER_V2_LEN]
            .try_into()
            .expect("12-byte engine header slice");
        let script_version = u32::from_le_bytes(
            bytes[BLOB_HEADER_V2_LEN..BLOB_HEADER_V2_LEN + 4]
                .try_into()
                .expect("4-byte scriptVersion"),
        );
        if !(SCRIPT_VERSION_MIN..=SCRIPT_VERSION_MAX).contains(&script_version) {
            return Err(PlayersDbError::ScriptVersionOutOfRange { script_version });
        }
        Ok(Self {
            version: BLOB_VERSION_V2,
            engine_header,
            script_version,
            payload: bytes[Self::MIN_ENCODED_LEN..].to_vec(),
        })
    }

    /// Serializes this blob into bytes (`version=2` + 12B `engine_header` + 4B `script_version` + `payload`).
    pub fn to_bytes(&self) -> Result<Vec<u8>, PlayersDbError> {
        if self.version != BLOB_VERSION_V2 {
            return Err(PlayersDbError::UnsupportedBlobVersion {
                version: self.version,
            });
        }
        if !(SCRIPT_VERSION_MIN..=SCRIPT_VERSION_MAX).contains(&self.script_version) {
            return Err(PlayersDbError::ScriptVersionOutOfRange {
                script_version: self.script_version,
            });
        }
        let total = Self::MIN_ENCODED_LEN + self.payload.len();
        if total > MAX_CHARACTER_BLOB_BYTES {
            return Err(PlayersDbError::BlobTooLarge {
                len: total,
                max: MAX_CHARACTER_BLOB_BYTES,
            });
        }
        let mut out = Vec::with_capacity(total);
        out.extend_from_slice(&self.version.to_le_bytes());
        out.extend_from_slice(&self.engine_header);
        out.extend_from_slice(&self.script_version.to_le_bytes());
        out.extend_from_slice(&self.payload);
        Ok(out)
    }
}

/// Persistence backend abstraction matching `DayZServer_x64.exe` `players.db` operations.
pub trait PlayersDbBackend {
    fn schema_version(&self) -> (i32, i32);
    fn is_fresh_db(&self) -> bool;
    fn lookup_or_create_by_uid(&mut self, uid: &str) -> Result<LookupOutcome, PlayersDbError>;
    fn load_blob(&self, id: i64) -> Result<LoadBlobOutcome, PlayersDbError>;
    fn save_player(&mut self, id: i64, data: &[u8]) -> Result<(), PlayersDbError>;
    fn kill_player(&mut self, id: i64) -> Result<(), PlayersDbError>;

    fn apply_batch(&mut self, commands: &[DbBatchCommand]) -> Result<BatchApplyReport, PlayersDbError> {
        let mut report = BatchApplyReport::default();
        for cmd in commands {
            match cmd {
                DbBatchCommand::Save { player_id, data } => {
                    self.save_player(i64::from(*player_id), data)?;
                    report.saved_count += 1;
                }
                DbBatchCommand::Kill { player_id } => {
                    self.kill_player(i64::from(*player_id))?;
                    report.killed_count += 1;
                }
            }
            report.commands_applied += 1;
        }
        Ok(report)
    }

    fn execute_batch_stream(&mut self, stream: &[u8]) -> Result<BatchApplyReport, PlayersDbError> {
        let cmds = decode_batch_stream(stream)?;
        self.apply_batch(&cmds)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlayerDbRow {
    pub id: i64,
    pub alive: bool,
    pub uid: String,
    pub data: Option<Vec<u8>>,
}

/// Deterministic in-memory `players.db` backend for offline simulation and testing.
#[derive(Debug, Clone)]
pub struct InMemoryPlayersDb {
    db_version: (i32, i32),
    is_fresh_db: bool,
    next_id: i64,
    rows: BTreeMap<i64, PlayerDbRow>,
    uid_index: BTreeMap<String, i64>,
}

impl Default for InMemoryPlayersDb {
    fn default() -> Self {
        Self::new()
    }
}

impl InMemoryPlayersDb {
    pub fn new() -> Self {
        Self {
            db_version: (DB_VERSION_ID, DB_VERSION_STRUCTURE),
            is_fresh_db: true,
            next_id: 1,
            rows: BTreeMap::new(),
            uid_index: BTreeMap::new(),
        }
    }

    /// Seeds a raw legacy row (for testing `0x1408F8220` UID & v1->v2 blob migration).
    pub fn seed_legacy_row(
        &mut self,
        raw_uid: &str,
        alive: bool,
        data: Option<Vec<u8>>,
    ) -> Result<i64, PlayersDbError> {
        if raw_uid.is_empty() || raw_uid.len() > MAX_UID_CHARS {
            return Err(PlayersDbError::InvalidUid {
                reason: "legacy UID out of bounds",
            });
        }
        self.is_fresh_db = false;
        let id = self.next_id;
        self.next_id += 1;
        self.rows.insert(
            id,
            PlayerDbRow {
                id,
                alive,
                uid: raw_uid.to_string(),
                data,
            },
        );
        self.uid_index.insert(raw_uid.to_string(), id);
        Ok(id)
    }

    pub fn row(&self, id: i64) -> Option<&PlayerDbRow> {
        self.rows.get(&id)
    }

    pub fn row_by_uid(&self, uid: &str) -> Result<Option<&PlayerDbRow>, PlayersDbError> {
        with_normalized_uid(uid, |norm| {
            self.uid_index.get(norm).and_then(|id| self.rows.get(id))
        })
    }

    pub fn row_count(&self) -> usize {
        self.rows.len()
    }

    /// Mirrors `DayZServer_x64.exe!0x1408F8220` legacy UID + v1->v2 blob migration.
    pub fn migrate_legacy(&mut self) -> Result<MigrationReport, PlayersDbError> {
        let mut report = MigrationReport::default();
        let ids: Vec<i64> = self.rows.keys().copied().collect();
        for id in ids {
            let Some(row) = self.rows.get_mut(&id) else {
                continue;
            };
            let norm = normalize_uid(&row.uid)?;
            if norm != row.uid {
                self.uid_index.remove(&row.uid);
                row.uid = norm.clone();
                self.uid_index.insert(norm, id);
                report.uids_normalized += 1;
            }
            if row.alive {
                let upgraded = match row.data.as_deref() {
                    Some(raw) => match CharacterBlobV2::migrate_from_legacy(raw) {
                        Ok(blob) => Some(blob.to_bytes()?),
                        Err(_) => None,
                    },
                    None => None,
                };
                if let Some(bytes) = upgraded {
                    let changed = row.data.as_deref() != Some(bytes.as_slice());
                    row.data = Some(bytes);
                    if changed {
                        report.blobs_upgraded += 1;
                    }
                } else {
                    row.alive = false;
                    report.invalid_rows_killed += 1;
                }
            }
        }
        Ok(report)
    }
}

impl PlayersDbBackend for InMemoryPlayersDb {
    fn schema_version(&self) -> (i32, i32) {
        self.db_version
    }

    fn is_fresh_db(&self) -> bool {
        self.is_fresh_db
    }

    fn lookup_or_create_by_uid(&mut self, uid: &str) -> Result<LookupOutcome, PlayersDbError> {
        let norm = normalize_uid(uid)?;
        if let Some(&id) = self.uid_index.get(&norm) {
            let row = self
                .rows
                .get(&id)
                .ok_or(PlayersDbError::PlayerIdNotFound { id })?;
            return Ok(if row.alive {
                LookupOutcome::AliveExisting { id }
            } else {
                LookupOutcome::DeadExisting { id }
            });
        }

        let id = self.next_id;
        self.next_id += 1;
        self.rows.insert(
            id,
            PlayerDbRow {
                id,
                alive: false,
                uid: norm.clone(),
                data: None,
            },
        );
        self.uid_index.insert(norm, id);
        Ok(LookupOutcome::CreatedNew { id })
    }

    fn load_blob(&self, id: i64) -> Result<LoadBlobOutcome, PlayersDbError> {
        if id <= 0 {
            return Err(PlayersDbError::InvalidPlayerId { id });
        }
        let row = self
            .rows
            .get(&id)
            .ok_or(PlayersDbError::PlayerIdNotFound { id })?;
        if !row.alive {
            return Ok(LoadBlobOutcome::NotAlive);
        }
        Ok(LoadBlobOutcome::Loaded {
            data: row.data.clone().unwrap_or_default(),
        })
    }

    fn save_player(&mut self, id: i64, data: &[u8]) -> Result<(), PlayersDbError> {
        if id <= 0 {
            return Err(PlayersDbError::InvalidPlayerId { id });
        }
        if data.len() > MAX_CHARACTER_BLOB_BYTES {
            return Err(PlayersDbError::BlobTooLarge {
                len: data.len(),
                max: MAX_CHARACTER_BLOB_BYTES,
            });
        }
        let row = self
            .rows
            .get_mut(&id)
            .ok_or(PlayersDbError::PlayerIdNotFound { id })?;
        row.alive = true;
        if let Some(existing) = &mut row.data {
            existing.clear();
            existing.extend_from_slice(data);
        } else {
            row.data = Some(data.to_vec());
        }
        Ok(())
    }

    fn kill_player(&mut self, id: i64) -> Result<(), PlayersDbError> {
        if id <= 0 {
            return Err(PlayersDbError::InvalidPlayerId { id });
        }
        let row = self
            .rows
            .get_mut(&id)
            .ok_or(PlayersDbError::PlayerIdNotFound { id })?;
        row.alive = false;
        Ok(())
    }
}
