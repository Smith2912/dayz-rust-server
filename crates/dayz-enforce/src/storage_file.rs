//! Crash-safe atomic on-disk character persistence backend (`storage_1/players.bin`)
//! implementing `PlayersDbBackend` with magic/version/IEEE CRC-32 integrity checks,
//! temp-file + `sync_all` + atomic rename durability, and SQLite DDL/DML export helpers.

use crate::fast_hash::{FxHashMap, fx_hash_map_with_capacity, fx_hash_set_with_capacity};
use crate::players_db::{
    BatchApplyReport, DB_VERSION_ID, DB_VERSION_STRUCTURE, DbBatchCommand, LoadBlobOutcome,
    LookupOutcome, MAX_CHARACTER_BLOB_BYTES, MAX_UID_CHARS, PlayerDbRow, PlayersDbBackend,
    PlayersDbError, normalize_uid, sql,
};
use serde::{Deserialize, Serialize};
use std::{
    fmt,
    fs::{self, File},
    io::Write,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, AtomicUsize, Ordering},
        mpsc,
    },
    thread::{self, JoinHandle},
};

pub const PLAYERS_BIN_FILENAME: &str = "players.bin";
pub const STORAGE_MAGIC: [u8; 8] = *b"DZPLDB01";
pub const STORAGE_FORMAT_VERSION: u32 = 1;
pub const MAX_PERSISTED_PLAYERS: usize = 100_000;
pub const DEFAULT_MAX_PERSISTENCE_BACKUPS: usize = 5;
pub const MAX_PERSISTENCE_BACKUPS: usize = 32;
pub const PLAYERS_JSON_SCHEMA: &str = "dayz-enforce.players.v1";
/// 8B magic + 4B version + 4B db_id + 4B db_struct + 8B next_id + 4B row_count + 4B crc32 = 36B
const MIN_FILE_LEN: usize = 36;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StorageFileError {
    Io(String),
    Truncated { len: usize, min: usize },
    BadMagic,
    UnsupportedFormatVersion(u32),
    ChecksumMismatch { expected: u32, actual: u32 },
    CorruptRecord { offset: usize, reason: &'static str },
    TooManyRows { count: usize, max: usize },
    InvalidJson(String),
    Db(PlayersDbError),
}

impl fmt::Display for StorageFileError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(msg) => write!(f, "storage file I/O error: {msg}"),
            Self::Truncated { len, min } => {
                write!(f, "players.bin truncated ({len} < {min} bytes)")
            }
            Self::BadMagic => write!(f, "players.bin invalid magic header"),
            Self::UnsupportedFormatVersion(v) => {
                write!(f, "players.bin unsupported format version {v}")
            }
            Self::ChecksumMismatch { expected, actual } => write!(
                f,
                "players.bin CRC-32 mismatch: expected {expected:#010x}, got {actual:#010x}"
            ),
            Self::CorruptRecord { offset, reason } => {
                write!(f, "players.bin corrupt record at byte {offset}: {reason}")
            }
            Self::TooManyRows { count, max } => {
                write!(f, "players.bin row count {count} exceeds limit {max}")
            }
            Self::InvalidJson(msg) => write!(f, "players.bin invalid JSON: {msg}"),
            Self::Db(e) => write!(f, "{e}"),
        }
    }
}

impl std::error::Error for StorageFileError {}

impl From<PlayersDbError> for StorageFileError {
    fn from(e: PlayersDbError) -> Self {
        Self::Db(e)
    }
}

impl From<StorageFileError> for PlayersDbError {
    fn from(e: StorageFileError) -> Self {
        match e {
            StorageFileError::Db(inner) => inner,
            other => PlayersDbError::StorageIo {
                detail: other.to_string(),
            },
        }
    }
}

const fn make_crc32_tables() -> [[u32; 256]; 8] {
    let mut tables = [[0u32; 256]; 8];
    let mut i = 0usize;
    while i < 256 {
        let mut crc = i as u32;
        let mut bit = 0;
        while bit < 8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0xEDB8_8320 & mask);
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

const CRC32_TABLES: [[u32; 256]; 8] = make_crc32_tables();

/// Computes standard IEEE 802.3 CRC-32 (`0xEDB88320` reflected polynomial) using Slice-by-8
/// with a direct 1-byte LUT fast path for tiny (`< 16B`) buffers.
#[inline]
pub fn crc32_ieee(bytes: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    if bytes.len() < 16 {
        for &byte in bytes {
            let idx = ((crc ^ u32::from(byte)) & 0xFF) as usize;
            crc = (crc >> 8) ^ CRC32_TABLES[0][idx];
        }
        return !crc;
    }
    let chunks = bytes.chunks_exact(8);
    let rem = chunks.remainder();
    for chunk in chunks {
        let lo = u32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]) ^ crc;
        let hi = u32::from_le_bytes([chunk[4], chunk[5], chunk[6], chunk[7]]);
        crc = CRC32_TABLES[7][(lo & 0xFF) as usize]
            ^ CRC32_TABLES[6][((lo >> 8) & 0xFF) as usize]
            ^ CRC32_TABLES[5][((lo >> 16) & 0xFF) as usize]
            ^ CRC32_TABLES[4][(lo >> 24) as usize]
            ^ CRC32_TABLES[3][(hi & 0xFF) as usize]
            ^ CRC32_TABLES[2][((hi >> 8) & 0xFF) as usize]
            ^ CRC32_TABLES[1][((hi >> 16) & 0xFF) as usize]
            ^ CRC32_TABLES[0][(hi >> 24) as usize];
    }
    for &byte in rem {
        let idx = ((crc ^ u32::from(byte)) & 0xFF) as usize;
        crc = (crc >> 8) ^ CRC32_TABLES[0][idx];
    }
    !crc
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct PlayersJsonExport {
    schema: String,
    db_version: [i32; 2],
    next_id: i64,
    players: Vec<PlayerJsonRecord>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct PlayerJsonRecord {
    id: i64,
    alive: bool,
    uid: String,
    data_hex: Option<String>,
}

/// Crash-safe file-backed `PlayersDbBackend` persisting to `storage_1/players.bin`.
#[derive(Debug, Clone)]
pub struct FilePlayersDb {
    path: PathBuf,
    db_version: (i32, i32),
    is_fresh_db: bool,
    auto_flush: bool,
    dirty: bool,
    max_backups: usize,
    next_id: i64,
    rows: FxHashMap<i64, PlayerDbRow>,
    uid_index: FxHashMap<String, i64>,
    sorted_ids: Vec<i64>,
    scratch_buf: Vec<u8>,
}

impl FilePlayersDb {
    /// Opens or creates `<storage_dir>/players.bin`.
    pub fn open(storage_dir: impl AsRef<Path>) -> Result<Self, StorageFileError> {
        Self::open_with_auto_fix(storage_dir, false)
    }

    /// Opens or creates `<storage_dir>/players.bin`, optionally quarantining corrupt files when `auto_fix` is true.
    pub fn open_with_auto_fix(
        storage_dir: impl AsRef<Path>,
        auto_fix: bool,
    ) -> Result<Self, StorageFileError> {
        let dir = storage_dir.as_ref();
        fs::create_dir_all(dir).map_err(|e| StorageFileError::Io(e.to_string()))?;
        Self::open_file_with_auto_fix(dir.join(PLAYERS_BIN_FILENAME), auto_fix)
    }

    /// Opens or creates an explicit `players.bin` file path, falling back to `.bak.1..N`
    /// if the primary file is missing, truncated, or corrupted.
    pub fn open_file(path: impl AsRef<Path>) -> Result<Self, StorageFileError> {
        Self::open_file_with_auto_fix(path, false)
    }

    /// Opens or creates an explicit `players.bin` file path, quarantining unrecoverable files when `auto_fix` is true.
    pub fn open_file_with_auto_fix(
        path: impl AsRef<Path>,
        auto_fix: bool,
    ) -> Result<Self, StorageFileError> {
        let path = path.as_ref().to_path_buf();
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            fs::create_dir_all(parent).map_err(|e| StorageFileError::Io(e.to_string()))?;
        }

        if let Some(db) = open_with_backup_recovery_or_autofix(
            &path,
            auto_fix,
            |bytes| Self::decode_snapshot(path.clone(), bytes),
            StorageFileError::Io,
        )? {
            return Ok(db);
        }

        Ok(Self {
            path,
            db_version: (DB_VERSION_ID, DB_VERSION_STRUCTURE),
            is_fresh_db: true,
            auto_flush: true,
            dirty: false,
            max_backups: DEFAULT_MAX_PERSISTENCE_BACKUPS,
            next_id: 1,
            rows: FxHashMap::default(),
            uid_index: FxHashMap::default(),
            sorted_ids: Vec::new(),
            scratch_buf: Vec::new(),
        })
    }

    /// Controls whether mutations flush immediately (`true` by default).
    pub fn set_auto_flush(&mut self, auto_flush: bool) {
        self.auto_flush = auto_flush;
    }

    pub fn auto_flush(&self) -> bool {
        self.auto_flush
    }

    /// Sets how many `.bak.1..N` generations are kept before atomic rename on flush (`0` disables).
    pub fn set_max_backups(&mut self, max_backups: usize) {
        self.max_backups = max_backups;
    }

    pub fn max_backups(&self) -> usize {
        self.max_backups
    }

    pub fn is_dirty(&self) -> bool {
        self.dirty
    }

    /// Marks the in-memory mirror as clean after handing off an encoded snapshot.
    pub fn clear_dirty(&mut self) {
        self.dirty = false;
    }

    /// Flushes only if in-memory state has unpersisted mutations, reusing the scratch buffer.
    pub fn flush_if_dirty(&mut self) -> Result<bool, StorageFileError> {
        if !self.dirty {
            return Ok(false);
        }
        let mut buf = std::mem::take(&mut self.scratch_buf);
        let max_backups = self.max_backups;
        let res = self
            .encode_snapshot_into(&mut buf)
            .and_then(|()| write_atomic_with_backups(&self.path, &buf, max_backups));
        self.scratch_buf = buf;
        res?;
        self.dirty = false;
        Ok(true)
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn row(&self, id: i64) -> Option<&PlayerDbRow> {
        self.rows.get(&id)
    }

    pub fn row_by_uid(&self, uid: &str) -> Result<Option<&PlayerDbRow>, PlayersDbError> {
        let norm = normalize_uid(uid)?;
        Ok(self.uid_index.get(&norm).and_then(|id| self.rows.get(id)))
    }

    pub fn row_count(&self) -> usize {
        self.rows.len()
    }

    /// Encodes the full database snapshot (`DZPLDB01` + rows + trailing CRC-32) into `buf`.
    pub fn encode_snapshot_into(&self, buf: &mut Vec<u8>) -> Result<(), StorageFileError> {
        if self.rows.len() > MAX_PERSISTED_PLAYERS {
            return Err(StorageFileError::TooManyRows {
                count: self.rows.len(),
                max: MAX_PERSISTED_PLAYERS,
            });
        }
        buf.clear();
        let needed = MIN_FILE_LEN + self.rows.len() * 64;
        if buf.capacity() < needed {
            buf.reserve(needed - buf.capacity());
        }
        buf.extend_from_slice(&STORAGE_MAGIC);
        buf.extend_from_slice(&STORAGE_FORMAT_VERSION.to_le_bytes());
        buf.extend_from_slice(&self.db_version.0.to_le_bytes());
        buf.extend_from_slice(&self.db_version.1.to_le_bytes());
        buf.extend_from_slice(&self.next_id.to_le_bytes());
        buf.extend_from_slice(&(self.rows.len() as u32).to_le_bytes());

        for &id in &self.sorted_ids {
            let row = self.rows.get(&id).expect("sorted_ids key present in rows");
            let uid_bytes = row.uid.as_bytes();
            if uid_bytes.is_empty() || uid_bytes.len() > MAX_UID_CHARS {
                return Err(StorageFileError::Db(PlayersDbError::InvalidUid {
                    reason: "row UID length out of CHAR(64) range",
                }));
            }
            buf.extend_from_slice(&row.id.to_le_bytes());
            buf.push(u8::from(row.alive));
            buf.extend_from_slice(&(uid_bytes.len() as u16).to_le_bytes());
            buf.extend_from_slice(uid_bytes);
            match &row.data {
                Some(data) => {
                    if data.len() > MAX_CHARACTER_BLOB_BYTES {
                        return Err(StorageFileError::Db(PlayersDbError::BlobTooLarge {
                            len: data.len(),
                            max: MAX_CHARACTER_BLOB_BYTES,
                        }));
                    }
                    buf.push(1u8);
                    buf.extend_from_slice(&(data.len() as u32).to_le_bytes());
                    buf.extend_from_slice(data);
                }
                None => {
                    buf.push(0u8);
                }
            }
        }

        let crc = crc32_ieee(buf);
        buf.extend_from_slice(&crc.to_le_bytes());
        Ok(())
    }

    /// Encodes the full database snapshot (`DZPLDB01` + rows + trailing CRC-32).
    pub fn encode_snapshot(&self) -> Result<Vec<u8>, StorageFileError> {
        let mut buf = Vec::new();
        self.encode_snapshot_into(&mut buf)?;
        Ok(buf)
    }

    fn decode_snapshot(path: PathBuf, bytes: &[u8]) -> Result<Self, StorageFileError> {
        if bytes.len() < MIN_FILE_LEN {
            return Err(StorageFileError::Truncated {
                len: bytes.len(),
                min: MIN_FILE_LEN,
            });
        }
        let payload_end = bytes.len() - 4;
        let expected_crc = u32::from_le_bytes(
            bytes[payload_end..bytes.len()]
                .try_into()
                .expect("4-byte crc32"),
        );
        let actual_crc = crc32_ieee(&bytes[..payload_end]);
        if actual_crc != expected_crc {
            return Err(StorageFileError::ChecksumMismatch {
                expected: expected_crc,
                actual: actual_crc,
            });
        }
        if bytes[0..8] != STORAGE_MAGIC {
            return Err(StorageFileError::BadMagic);
        }
        let format_version = u32::from_le_bytes(bytes[8..12].try_into().expect("4-byte version"));
        if format_version != STORAGE_FORMAT_VERSION {
            return Err(StorageFileError::UnsupportedFormatVersion(format_version));
        }
        let ver_id = i32::from_le_bytes(bytes[12..16].try_into().expect("4-byte db_id"));
        let ver_struct = i32::from_le_bytes(bytes[16..20].try_into().expect("4-byte db_struct"));
        let next_id = i64::from_le_bytes(bytes[20..28].try_into().expect("8-byte next_id"));
        let row_count =
            u32::from_le_bytes(bytes[28..32].try_into().expect("4-byte row_count")) as usize;
        if next_id < 1 {
            return Err(StorageFileError::CorruptRecord {
                offset: 20,
                reason: "next_id must be >= 1",
            });
        }
        if row_count > MAX_PERSISTED_PLAYERS {
            return Err(StorageFileError::TooManyRows {
                count: row_count,
                max: MAX_PERSISTED_PLAYERS,
            });
        }

        let mut pos = 32usize;
        let body = &bytes[..payload_end];
        let mut rows = fx_hash_map_with_capacity(row_count);
        let mut uid_index = fx_hash_map_with_capacity(row_count);
        let mut sorted_ids = Vec::with_capacity(row_count);

        for _ in 0..row_count {
            let id = read_i64(body, &mut pos)?;
            if id <= 0 {
                return Err(StorageFileError::CorruptRecord {
                    offset: pos - 8,
                    reason: "row id must be > 0",
                });
            }
            let alive_byte = read_u8(body, &mut pos)?;
            if alive_byte > 1 {
                return Err(StorageFileError::CorruptRecord {
                    offset: pos - 1,
                    reason: "alive byte must be 0 or 1",
                });
            }
            let alive = alive_byte == 1;
            let uid_len = usize::from(read_u16(body, &mut pos)?);
            if uid_len == 0 || uid_len > MAX_UID_CHARS {
                return Err(StorageFileError::CorruptRecord {
                    offset: pos - 2,
                    reason: "uid length out of 1..=64",
                });
            }
            let uid_slice = body
                .get(pos..pos + uid_len)
                .ok_or(StorageFileError::CorruptRecord {
                    offset: pos,
                    reason: "truncated uid",
                })?;
            pos += uid_len;
            let raw_uid = std::str::from_utf8(uid_slice).map_err(|_| {
                StorageFileError::CorruptRecord {
                    offset: pos - uid_len,
                    reason: "invalid UTF-8 uid",
                }
            })?;
            let uid = normalize_uid(raw_uid)?;

            let has_data = read_u8(body, &mut pos)?;
            let data = match has_data {
                0 => None,
                1 => {
                    let data_len = read_u32(body, &mut pos)? as usize;
                    if data_len > MAX_CHARACTER_BLOB_BYTES {
                        return Err(StorageFileError::Db(PlayersDbError::BlobTooLarge {
                            len: data_len,
                            max: MAX_CHARACTER_BLOB_BYTES,
                        }));
                    }
                    let slice = body
                        .get(pos..pos + data_len)
                        .ok_or(StorageFileError::CorruptRecord {
                            offset: pos,
                            reason: "truncated blob data",
                        })?;
                    pos += data_len;
                    Some(slice.to_vec())
                }
                _ => {
                    return Err(StorageFileError::CorruptRecord {
                        offset: pos - 1,
                        reason: "has_data flag must be 0 or 1",
                    });
                }
            };

            if rows.contains_key(&id) || uid_index.contains_key(&uid) {
                return Err(StorageFileError::CorruptRecord {
                    offset: pos,
                    reason: "duplicate player id or uid",
                });
            }
            uid_index.insert(uid.clone(), id);
            sorted_ids.push(id);
            rows.insert(
                id,
                PlayerDbRow {
                    id,
                    alive,
                    uid,
                    data,
                },
            );
        }

        if pos != payload_end {
            return Err(StorageFileError::CorruptRecord {
                offset: pos,
                reason: "trailing bytes before CRC-32 footer",
            });
        }
        sorted_ids.sort_unstable();

        Ok(Self {
            path,
            db_version: (ver_id, ver_struct),
            is_fresh_db: false,
            auto_flush: true,
            dirty: false,
            max_backups: DEFAULT_MAX_PERSISTENCE_BACKUPS,
            next_id,
            rows,
            uid_index,
            sorted_ids,
            scratch_buf: Vec::new(),
        })
    }

    /// Atomically persists the current snapshot via temp file + `sync_all` + backup rotation + rename.
    pub fn flush(&self) -> Result<(), StorageFileError> {
        let encoded = self.encode_snapshot()?;
        write_atomic_with_backups(&self.path, &encoded, self.max_backups)
    }

    /// Exports the full `players.bin` state into deterministic, schema-versioned admin JSON.
    pub fn export_json(&self) -> Result<String, StorageFileError> {
        let mut sorted_rows: Vec<&PlayerDbRow> = self.rows.values().collect();
        sorted_rows.sort_unstable_by_key(|r| r.id);

        let players = sorted_rows
            .into_iter()
            .map(|row| PlayerJsonRecord {
                id: row.id,
                alive: row.alive,
                uid: row.uid.clone(),
                data_hex: row.data.as_deref().map(encode_hex),
            })
            .collect();

        let export = PlayersJsonExport {
            schema: PLAYERS_JSON_SCHEMA.to_string(),
            db_version: [self.db_version.0, self.db_version.1],
            next_id: self.next_id,
            players,
        };
        serde_json::to_string_pretty(&export)
            .map_err(|e| StorageFileError::InvalidJson(e.to_string()))
    }

    /// Validates and atomically imports an admin JSON snapshot, returning the imported row count.
    pub fn import_json_str(&mut self, json: &str) -> Result<usize, StorageFileError> {
        let parsed: PlayersJsonExport = serde_json::from_str(json)
            .map_err(|e| StorageFileError::InvalidJson(e.to_string()))?;
        if parsed.schema != PLAYERS_JSON_SCHEMA {
            return Err(StorageFileError::InvalidJson(format!(
                "unsupported schema '{}', expected '{PLAYERS_JSON_SCHEMA}'",
                parsed.schema
            )));
        }
        if parsed.next_id <= 0 {
            return Err(StorageFileError::InvalidJson(format!(
                "next_id must be positive, got {}",
                parsed.next_id
            )));
        }
        if parsed.players.len() > MAX_PERSISTED_PLAYERS {
            return Err(StorageFileError::TooManyRows {
                count: parsed.players.len(),
                max: MAX_PERSISTED_PLAYERS,
            });
        }

        let mut rows = fx_hash_map_with_capacity(parsed.players.len());
        let mut uid_index = fx_hash_map_with_capacity(parsed.players.len());
        let mut seen_ids = fx_hash_set_with_capacity(parsed.players.len());
        let mut sorted_ids = Vec::with_capacity(parsed.players.len());
        let mut max_id = 0i64;

        for rec in parsed.players {
            if rec.id <= 0 {
                return Err(StorageFileError::Db(PlayersDbError::InvalidPlayerId {
                    id: rec.id,
                }));
            }
            if !seen_ids.insert(rec.id) {
                return Err(StorageFileError::InvalidJson(format!(
                    "duplicate player id {}",
                    rec.id
                )));
            }
            if rec.uid.trim().is_empty() {
                return Err(StorageFileError::Db(PlayersDbError::InvalidUid {
                    reason: "must not be empty or whitespace",
                }));
            }
            let uid = normalize_uid(&rec.uid)?;
            if uid_index.contains_key(&uid) {
                return Err(StorageFileError::InvalidJson(format!(
                    "duplicate player uid '{uid}'"
                )));
            }
            let data = match rec.data_hex {
                Some(hex) => {
                    let bytes = decode_hex(&hex).map_err(|reason| {
                        StorageFileError::InvalidJson(format!(
                            "player {} data_hex: {reason}",
                            rec.id
                        ))
                    })?;
                    if bytes.len() > MAX_CHARACTER_BLOB_BYTES {
                        return Err(StorageFileError::Db(PlayersDbError::BlobTooLarge {
                            len: bytes.len(),
                            max: MAX_CHARACTER_BLOB_BYTES,
                        }));
                    }
                    Some(bytes)
                }
                None => None,
            };

            max_id = max_id.max(rec.id);
            uid_index.insert(uid.clone(), rec.id);
            sorted_ids.push(rec.id);
            rows.insert(
                rec.id,
                PlayerDbRow {
                    id: rec.id,
                    alive: rec.alive,
                    uid,
                    data,
                },
            );
        }

        sorted_ids.sort_unstable();
        let count = rows.len();
        self.db_version = (parsed.db_version[0], parsed.db_version[1]);
        self.next_id = parsed.next_id.max(max_id.saturating_add(1));
        self.rows = rows;
        self.uid_index = uid_index;
        self.sorted_ids = sorted_ids;
        self.is_fresh_db = false;
        self.maybe_flush()?;
        Ok(count)
    }

    fn maybe_flush(&mut self) -> Result<(), PlayersDbError> {
        self.dirty = true;
        if self.auto_flush {
            self.flush_if_dirty().map_err(PlayersDbError::from)?;
        }
        Ok(())
    }

    /// Exports exact `.423` `DB_Versions` and `Players` SQLite DDL statements.
    pub fn export_sqlite_ddl(&self) -> String {
        format!(
            "{}\nINSERT OR REPLACE INTO DB_Versions (ID, Structure) VALUES ({}, {});\n{}\n",
            sql::CREATE_DB_VERSIONS_TABLE,
            self.db_version.0,
            self.db_version.1,
            sql::CREATE_PLAYERS_TABLE,
        )
    }

    /// Exports deterministic SQLite DML (`INSERT OR REPLACE INTO Players ...`) for all rows.
    pub fn export_sqlite_dml(&self) -> String {
        let mut out = String::new();
        for &id in &self.sorted_ids {
            let row = self.rows.get(&id).expect("sorted_ids key present in rows");
            let alive_num = i32::from(row.alive);
            let escaped_uid = row.uid.replace('\'', "''");
            let data_sql = match &row.data {
                Some(bytes) => {
                    let mut hex = String::with_capacity(bytes.len() * 2 + 3);
                    hex.push_str("X'");
                    for b in bytes {
                        use std::fmt::Write;
                        let _ = write!(hex, "{b:02X}");
                    }
                    hex.push('\'');
                    hex
                }
                None => "NULL".to_string(),
            };
            use std::fmt::Write;
            let _ = writeln!(
                out,
                "INSERT OR REPLACE INTO Players (Id, Alive, UID, Data) VALUES ({}, {}, '{}', {});",
                row.id, alive_num, escaped_uid, data_sql
            );
        }
        out
    }

    /// Exports a transactional SQLite script combining DDL + DML.
    pub fn export_sqlite_script(&self) -> String {
        let ddl = self.export_sqlite_ddl();
        let dml = self.export_sqlite_dml();
        format!("BEGIN TRANSACTION;\n{ddl}\n{dml}COMMIT;\n")
    }
}

impl PlayersDbBackend for FilePlayersDb {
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
        if self.sorted_ids.last().is_none_or(|&last| id > last) {
            self.sorted_ids.push(id);
        } else if let Err(pos) = self.sorted_ids.binary_search(&id) {
            self.sorted_ids.insert(pos, id);
        }
        self.maybe_flush()?;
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
        self.maybe_flush()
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
        self.maybe_flush()
    }

    fn apply_batch(&mut self, commands: &[DbBatchCommand]) -> Result<BatchApplyReport, PlayersDbError> {
        // Validate every command up front so batches commit atomically on disk.
        for cmd in commands {
            match cmd {
                DbBatchCommand::Save { player_id, data } => {
                    let id = i64::from(*player_id);
                    if id <= 0 {
                        return Err(PlayersDbError::InvalidPlayerId { id });
                    }
                    if data.len() > MAX_CHARACTER_BLOB_BYTES {
                        return Err(PlayersDbError::BlobTooLarge {
                            len: data.len(),
                            max: MAX_CHARACTER_BLOB_BYTES,
                        });
                    }
                    if !self.rows.contains_key(&id) {
                        return Err(PlayersDbError::PlayerIdNotFound { id });
                    }
                }
                DbBatchCommand::Kill { player_id } => {
                    let id = i64::from(*player_id);
                    if id <= 0 {
                        return Err(PlayersDbError::InvalidPlayerId { id });
                    }
                    if !self.rows.contains_key(&id) {
                        return Err(PlayersDbError::PlayerIdNotFound { id });
                    }
                }
            }
        }

        let mut report = BatchApplyReport::default();
        for cmd in commands {
            match cmd {
                DbBatchCommand::Save { player_id, data } => {
                    let row = self
                        .rows
                        .get_mut(&i64::from(*player_id))
                        .expect("validated row exists");
                    row.alive = true;
                    if let Some(existing) = &mut row.data {
                        existing.clear();
                        existing.extend_from_slice(data);
                    } else {
                        row.data = Some(data.clone());
                    }
                    report.saved_count += 1;
                }
                DbBatchCommand::Kill { player_id } => {
                    let row = self
                        .rows
                        .get_mut(&i64::from(*player_id))
                        .expect("validated row exists");
                    row.alive = false;
                    report.killed_count += 1;
                }
            }
            report.commands_applied += 1;
        }
        self.maybe_flush()?;
        Ok(report)
    }
}

/// Commands queued onto the dedicated [`AsyncFilePlayersDb`] background writer thread.
pub enum DbWriteCmd {
    WriteSnapshot(Vec<u8>),
    FlushBarrier(mpsc::SyncSender<Result<(), StorageFileError>>),
    Shutdown(mpsc::SyncSender<Result<(), StorageFileError>>),
}

impl fmt::Debug for DbWriteCmd {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::WriteSnapshot(bytes) => f
                .debug_tuple("WriteSnapshot")
                .field(&format_args!("{} bytes", bytes.len()))
                .finish(),
            Self::FlushBarrier(_) => f.write_str("FlushBarrier(..)"),
            Self::Shutdown(_) => f.write_str("Shutdown(..)"),
        }
    }
}

/// Snapshot of non-blocking background persistence counters.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct AsyncDbMetrics {
    pub submitted_snapshots: u64,
    pub disk_writes_completed: u64,
    pub coalesced_snapshots: u64,
    pub disk_write_errors: u64,
}

#[derive(Debug, Default)]
struct AsyncDbCounters {
    submitted_snapshots: AtomicU64,
    disk_writes_completed: AtomicU64,
    coalesced_snapshots: AtomicU64,
    disk_write_errors: AtomicU64,
}

impl AsyncDbCounters {
    fn snapshot(&self) -> AsyncDbMetrics {
        AsyncDbMetrics {
            submitted_snapshots: self.submitted_snapshots.load(Ordering::Relaxed),
            disk_writes_completed: self.disk_writes_completed.load(Ordering::Relaxed),
            coalesced_snapshots: self.coalesced_snapshots.load(Ordering::Relaxed),
            disk_write_errors: self.disk_write_errors.load(Ordering::Relaxed),
        }
    }
}

/// Non-blocking file-backed `PlayersDbBackend` pairing an O(1) in-memory [`FilePlayersDb`]
/// mirror with a dedicated background OS writer thread that coalesces queued snapshots.
#[derive(Debug)]
pub struct AsyncFilePlayersDb {
    db: FilePlayersDb,
    tx: Option<mpsc::Sender<DbWriteCmd>>,
    recycle_rx: mpsc::Receiver<Vec<u8>>,
    worker: Option<JoinHandle<()>>,
    counters: Arc<AsyncDbCounters>,
    max_backups: Arc<AtomicUsize>,
    last_error: Arc<Mutex<Option<StorageFileError>>>,
    encode_scratch: Vec<u8>,
}

impl AsyncFilePlayersDb {
    /// Opens or creates `<storage_dir>/players.bin` with a dedicated background writer thread.
    pub fn open(storage_dir: impl AsRef<Path>) -> Result<Self, StorageFileError> {
        Self::open_with_auto_fix(storage_dir, false)
    }

    /// Opens or creates `<storage_dir>/players.bin` with `auto_fix` quarantine recovery and background writer.
    pub fn open_with_auto_fix(
        storage_dir: impl AsRef<Path>,
        auto_fix: bool,
    ) -> Result<Self, StorageFileError> {
        let dir = storage_dir.as_ref();
        fs::create_dir_all(dir).map_err(|e| StorageFileError::Io(e.to_string()))?;
        Self::open_file_with_auto_fix(dir.join(PLAYERS_BIN_FILENAME), auto_fix)
    }

    /// Opens or creates an explicit `players.bin` file path with a dedicated background writer thread.
    pub fn open_file(path: impl AsRef<Path>) -> Result<Self, StorageFileError> {
        Self::open_file_with_auto_fix(path, false)
    }

    /// Opens or creates an explicit `players.bin` file path with `auto_fix` quarantine recovery and background writer.
    pub fn open_file_with_auto_fix(
        path: impl AsRef<Path>,
        auto_fix: bool,
    ) -> Result<Self, StorageFileError> {
        let mut db = FilePlayersDb::open_file_with_auto_fix(path, auto_fix)?;
        db.set_auto_flush(false);
        Self::spawn_with_db(db)
    }

    fn spawn_with_db(db: FilePlayersDb) -> Result<Self, StorageFileError> {
        let (tx, rx) = mpsc::channel::<DbWriteCmd>();
        let (recycle_tx, recycle_rx) = mpsc::sync_channel::<Vec<u8>>(4);
        let counters = Arc::new(AsyncDbCounters::default());
        let max_backups = Arc::new(AtomicUsize::new(db.max_backups()));
        let last_error = Arc::new(Mutex::new(None));
        let worker_path = db.path().to_path_buf();
        let worker_counters = Arc::clone(&counters);
        let worker_max_backups = Arc::clone(&max_backups);
        let worker_last_error = Arc::clone(&last_error);

        let worker = thread::Builder::new()
            .name("players-db-writer".to_string())
            .spawn(move || {
                run_writer_loop(
                    &worker_path,
                    rx,
                    recycle_tx,
                    &worker_counters,
                    &worker_max_backups,
                    &worker_last_error,
                );
            })
            .map_err(|e| StorageFileError::Io(format!("spawn players-db-writer: {e}")))?;

        Ok(Self {
            db,
            tx: Some(tx),
            recycle_rx,
            worker: Some(worker),
            counters,
            max_backups,
            last_error,
            encode_scratch: Vec::new(),
        })
    }

    #[cfg(test)]
    fn open_gated_for_test(
        storage_dir: impl AsRef<Path>,
        gate: Arc<(Mutex<bool>, std::sync::Condvar)>,
    ) -> Result<Self, StorageFileError> {
        let dir = storage_dir.as_ref();
        fs::create_dir_all(dir).map_err(|e| StorageFileError::Io(e.to_string()))?;
        let mut db = FilePlayersDb::open_file(dir.join(PLAYERS_BIN_FILENAME))?;
        db.set_auto_flush(false);
        let (tx, rx) = mpsc::channel::<DbWriteCmd>();
        let (recycle_tx, recycle_rx) = mpsc::sync_channel::<Vec<u8>>(4);
        let counters = Arc::new(AsyncDbCounters::default());
        let max_backups = Arc::new(AtomicUsize::new(db.max_backups()));
        let last_error = Arc::new(Mutex::new(None));
        let worker_path = db.path().to_path_buf();
        let worker_counters = Arc::clone(&counters);
        let worker_max_backups = Arc::clone(&max_backups);
        let worker_last_error = Arc::clone(&last_error);
        let worker = thread::Builder::new()
            .name("players-db-writer-gated".to_string())
            .spawn(move || {
                let (lock, cvar) = &*gate;
                let mut ready = lock.lock().unwrap_or_else(|e| e.into_inner());
                while !*ready {
                    ready = cvar.wait(ready).unwrap_or_else(|e| e.into_inner());
                }
                drop(ready);
                run_writer_loop(
                    &worker_path,
                    rx,
                    recycle_tx,
                    &worker_counters,
                    &worker_max_backups,
                    &worker_last_error,
                );
            })
            .map_err(|e| StorageFileError::Io(format!("spawn players-db-writer-gated: {e}")))?;

        Ok(Self {
            db,
            tx: Some(tx),
            recycle_rx,
            worker: Some(worker),
            counters,
            max_backups,
            last_error,
            encode_scratch: Vec::new(),
        })
    }

    /// Synchronous O(1) upsert into the authoritative in-memory mirror.
    pub fn upsert_player(&mut self, uid: &str, data: &[u8]) -> Result<i64, PlayersDbError> {
        let id = match self.db.lookup_or_create_by_uid(uid)? {
            LookupOutcome::CreatedNew { id }
            | LookupOutcome::AliveExisting { id }
            | LookupOutcome::DeadExisting { id } => id,
        };
        self.db.save_player(id, data)?;
        Ok(id)
    }

    /// Synchronous O(1) player lookup by UID from the authoritative in-memory mirror.
    pub fn load_player(&self, uid: &str) -> Result<Option<PlayerDbRow>, PlayersDbError> {
        Ok(self.db.row_by_uid(uid)?.cloned())
    }

    pub fn row(&self, id: i64) -> Option<&PlayerDbRow> {
        self.db.row(id)
    }

    pub fn row_by_uid(&self, uid: &str) -> Result<Option<&PlayerDbRow>, PlayersDbError> {
        self.db.row_by_uid(uid)
    }

    pub fn row_count(&self) -> usize {
        self.db.row_count()
    }

    pub fn path(&self) -> &Path {
        self.db.path()
    }

    pub fn is_dirty(&self) -> bool {
        self.db.is_dirty()
    }

    /// Sets how many `.bak.1..N` generations are rotated in the background writer (`0` disables).
    pub fn set_max_backups(&mut self, max_backups: usize) {
        self.db.set_max_backups(max_backups);
        self.max_backups.store(max_backups, Ordering::Release);
    }

    pub fn max_backups(&self) -> usize {
        self.db.max_backups()
    }

    pub fn export_json(&self) -> Result<String, StorageFileError> {
        self.db.export_json()
    }

    pub fn import_json_str(&mut self, json: &str) -> Result<usize, StorageFileError> {
        self.db.import_json_str(json)
    }

    pub fn mirror(&self) -> &FilePlayersDb {
        &self.db
    }

    pub fn metrics(&self) -> AsyncDbMetrics {
        self.counters.snapshot()
    }

    fn sticky_error(&self) -> Option<StorageFileError> {
        self.last_error
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// Encodes the dirty in-memory mirror and enqueues it onto the background writer channel
    /// without blocking the caller on disk `write`, `sync_all`, or `rename`.
    pub fn submit_if_dirty(&mut self) -> Result<bool, StorageFileError> {
        if let Some(err) = self.sticky_error() {
            return Err(err);
        }
        if !self.db.is_dirty() {
            return Ok(false);
        }

        let mut buf = match self.recycle_rx.try_recv() {
            Ok(recycled) => recycled,
            Err(_) => std::mem::take(&mut self.encode_scratch),
        };
        if let Err(err) = self.db.encode_snapshot_into(&mut buf) {
            self.encode_scratch = buf;
            return Err(err);
        }

        let tx = self.tx.as_ref().ok_or_else(|| {
            StorageFileError::Io("async players-db writer channel is closed".to_string())
        })?;
        tx.send(DbWriteCmd::WriteSnapshot(buf)).map_err(|_| {
            StorageFileError::Io("async players-db writer thread exited unexpectedly".to_string())
        })?;

        self.db.clear_dirty();
        self.counters
            .submitted_snapshots
            .fetch_add(1, Ordering::Relaxed);
        Ok(true)
    }

    /// Submits any dirty mutations and waits until all previously queued writes finish on disk.
    pub fn flush_blocking(&mut self) -> Result<(), StorageFileError> {
        let _ = self.submit_if_dirty()?;
        let (ack_tx, ack_rx) = mpsc::sync_channel(1);
        let tx = self.tx.as_ref().ok_or_else(|| {
            StorageFileError::Io("async players-db writer channel is closed".to_string())
        })?;
        tx.send(DbWriteCmd::FlushBarrier(ack_tx)).map_err(|_| {
            StorageFileError::Io("async players-db writer thread exited unexpectedly".to_string())
        })?;
        ack_rx.recv().map_err(|_| {
            StorageFileError::Io("async players-db writer dropped flush ack".to_string())
        })??;
        if let Some(err) = self.sticky_error() {
            return Err(err);
        }
        Ok(())
    }

    /// Submits any remaining dirty state, drains and flushes all queued snapshots on disk,
    /// and cleanly joins the background writer thread.
    pub fn shutdown_and_flush(mut self) -> Result<(), StorageFileError> {
        self.finish_shutdown()
    }

    fn finish_shutdown(&mut self) -> Result<(), StorageFileError> {
        let submit_res = if self.tx.is_some() {
            self.submit_if_dirty().map(|_| ())
        } else {
            Ok(())
        };

        let ack_rx = if let Some(tx) = self.tx.take() {
            let (ack_tx, ack_rx) = mpsc::sync_channel(1);
            if tx.send(DbWriteCmd::Shutdown(ack_tx)).is_ok() {
                Some(ack_rx)
            } else {
                None
            }
        } else {
            None
        };

        let ack_res = match ack_rx {
            Some(rx) => match rx.recv() {
                Ok(res) => res,
                Err(_) => Err(StorageFileError::Io(
                    "async players-db writer dropped shutdown ack".to_string(),
                )),
            },
            None => Ok(()),
        };

        let join_res = if let Some(handle) = self.worker.take() {
            handle.join().map_err(|_| {
                StorageFileError::Io("async players-db writer thread panicked".to_string())
            })
        } else {
            Ok(())
        };

        submit_res?;
        ack_res?;
        join_res?;
        if let Some(err) = self.sticky_error() {
            return Err(err);
        }
        Ok(())
    }
}

impl Drop for AsyncFilePlayersDb {
    fn drop(&mut self) {
        let _ = self.finish_shutdown();
    }
}

impl PlayersDbBackend for AsyncFilePlayersDb {
    fn schema_version(&self) -> (i32, i32) {
        self.db.schema_version()
    }

    fn is_fresh_db(&self) -> bool {
        self.db.is_fresh_db()
    }

    fn lookup_or_create_by_uid(&mut self, uid: &str) -> Result<LookupOutcome, PlayersDbError> {
        self.db.lookup_or_create_by_uid(uid)
    }

    fn load_blob(&self, id: i64) -> Result<LoadBlobOutcome, PlayersDbError> {
        self.db.load_blob(id)
    }

    fn save_player(&mut self, id: i64, data: &[u8]) -> Result<(), PlayersDbError> {
        self.db.save_player(id, data)
    }

    fn kill_player(&mut self, id: i64) -> Result<(), PlayersDbError> {
        self.db.kill_player(id)
    }

    fn apply_batch(&mut self, commands: &[DbBatchCommand]) -> Result<BatchApplyReport, PlayersDbError> {
        self.db.apply_batch(commands)
    }
}

fn run_writer_loop(
    path: &Path,
    rx: mpsc::Receiver<DbWriteCmd>,
    recycle_tx: mpsc::SyncSender<Vec<u8>>,
    counters: &AsyncDbCounters,
    max_backups: &AtomicUsize,
    last_error: &Mutex<Option<StorageFileError>>,
) {
    let flush_pending = |pending: &mut Option<Vec<u8>>| -> Result<(), StorageFileError> {
        let Some(mut bytes) = pending.take() else {
            return Ok(());
        };
        let res = write_atomic_with_backups(path, &bytes, max_backups.load(Ordering::Acquire));
        bytes.clear();
        let _ = recycle_tx.try_send(bytes);
        match res {
            Ok(()) => {
                counters
                    .disk_writes_completed
                    .fetch_add(1, Ordering::Relaxed);
                Ok(())
            }
            Err(err) => {
                counters.disk_write_errors.fetch_add(1, Ordering::Relaxed);
                *last_error.lock().unwrap_or_else(|e| e.into_inner()) = Some(err.clone());
                Err(err)
            }
        }
    };

    let current_sticky_or_ok = || -> Result<(), StorageFileError> {
        match last_error.lock().unwrap_or_else(|e| e.into_inner()).clone() {
            Some(err) => Err(err),
            None => Ok(()),
        }
    };

    while let Ok(first) = rx.recv() {
        let mut pending: Option<Vec<u8>> = None;
        let mut shutdown_ack: Option<mpsc::SyncSender<Result<(), StorageFileError>>> = None;

        let mut handle_cmd = |cmd: DbWriteCmd| -> bool {
            match cmd {
                DbWriteCmd::WriteSnapshot(bytes) => {
                    if let Some(mut stale) = pending.replace(bytes) {
                        stale.clear();
                        let _ = recycle_tx.try_send(stale);
                        counters.coalesced_snapshots.fetch_add(1, Ordering::Relaxed);
                    }
                    false
                }
                DbWriteCmd::FlushBarrier(ack) => {
                    let res = if pending.is_some() {
                        flush_pending(&mut pending)
                    } else {
                        current_sticky_or_ok()
                    };
                    let _ = ack.send(res);
                    false
                }
                DbWriteCmd::Shutdown(ack) => {
                    shutdown_ack = Some(ack);
                    true
                }
            }
        };

        let mut should_exit = handle_cmd(first);
        if !should_exit {
            while let Ok(cmd) = rx.try_recv() {
                if handle_cmd(cmd) {
                    should_exit = true;
                    break;
                }
            }
        }

        let flush_res = if pending.is_some() {
            flush_pending(&mut pending)
        } else {
            current_sticky_or_ok()
        };

        if let Some(ack) = shutdown_ack {
            let _ = ack.send(flush_res);
            break;
        }
        if should_exit {
            break;
        }
    }
}

static TEMP_FILE_SEQ: AtomicU64 = AtomicU64::new(1);

fn write_atomic_with_backups(
    path: &Path,
    encoded: &[u8],
    max_backups: usize,
) -> Result<(), StorageFileError> {
    write_atomic_bytes_with_backups(path, encoded, max_backups).map_err(StorageFileError::Io)
}

pub(crate) fn backup_path_for(path: &Path, index: usize) -> PathBuf {
    let mut os = path.as_os_str().to_os_string();
    os.push(format!(".bak.{index}"));
    PathBuf::from(os)
}

#[allow(dead_code)]
pub(crate) fn open_with_backup_recovery<T, E>(
    path: &Path,
    decode: impl FnMut(&[u8]) -> Result<T, E>,
    io_err: impl Fn(String) -> E,
) -> Result<Option<T>, E> {
    open_with_backup_recovery_or_autofix(path, false, decode, io_err)
}

fn quarantine_corrupt_file(path: &Path) {
    let ts = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let mut os = path.as_os_str().to_os_string();
    os.push(format!(".corrupt.{ts}"));
    let _ = fs::rename(path, PathBuf::from(os));
}

pub(crate) fn open_with_backup_recovery_or_autofix<T, E>(
    path: &Path,
    auto_fix: bool,
    mut decode: impl FnMut(&[u8]) -> Result<T, E>,
    io_err: impl Fn(String) -> E,
) -> Result<Option<T>, E> {
    if path.exists() {
        let bytes = fs::read(path).map_err(|e| io_err(e.to_string()))?;
        match decode(&bytes) {
            Ok(decoded) => return Ok(Some(decoded)),
            Err(primary_err) => {
                for idx in 1..=MAX_PERSISTENCE_BACKUPS {
                    let bak = backup_path_for(path, idx);
                    if !bak.exists() {
                        continue;
                    }
                    if let Ok(bak_bytes) = fs::read(&bak)
                        && let Ok(decoded) = decode(&bak_bytes)
                    {
                        // Heal the corrupted primary in place without rotating it into .bak.1.
                        let _ = write_atomic_bytes(path, &bak_bytes);
                        return Ok(Some(decoded));
                    }
                }
                if auto_fix {
                    quarantine_corrupt_file(path);
                    return Ok(None);
                }
                return Err(primary_err);
            }
        }
    }

    let mut first_backup_err: Option<E> = None;
    for idx in 1..=MAX_PERSISTENCE_BACKUPS {
        let bak = backup_path_for(path, idx);
        if !bak.exists() {
            continue;
        }
        match fs::read(&bak) {
            Ok(bak_bytes) => match decode(&bak_bytes) {
                Ok(decoded) => {
                    let _ = write_atomic_bytes(path, &bak_bytes);
                    return Ok(Some(decoded));
                }
                Err(e) => {
                    if first_backup_err.is_none() {
                        first_backup_err = Some(e);
                    }
                }
            },
            Err(e) => {
                if first_backup_err.is_none() {
                    first_backup_err = Some(io_err(e.to_string()));
                }
            }
        }
    }
    if let Some(err) = first_backup_err {
        if auto_fix {
            return Ok(None);
        }
        return Err(err);
    }
    Ok(None)
}

pub(crate) fn write_atomic_bytes(path: &Path, encoded: &[u8]) -> Result<(), String> {
    write_atomic_bytes_with_backups(path, encoded, 0)
}

pub(crate) fn write_atomic_bytes_with_backups(
    path: &Path,
    encoded: &[u8],
    max_backups: usize,
) -> Result<(), String> {
    let tmp_path = temp_path_for(path);
    {
        let mut file = File::create(&tmp_path).map_err(|e| e.to_string())?;
        if let Err(e) = file.write_all(encoded).and_then(|_| file.sync_all()) {
            let _ = fs::remove_file(&tmp_path);
            return Err(e.to_string());
        }
    }

    let capped = max_backups.min(MAX_PERSISTENCE_BACKUPS);
    let has_existing = fs::metadata(path)
        .map(|m| m.is_file() && m.len() > 0)
        .unwrap_or(false);
    if capped > 0 && has_existing {
        let mut prune_idx = capped + 1;
        while prune_idx <= MAX_PERSISTENCE_BACKUPS {
            let stale = backup_path_for(path, prune_idx);
            if !stale.exists() {
                break;
            }
            let _ = fs::remove_file(&stale);
            prune_idx += 1;
        }
        let oldest = backup_path_for(path, capped);
        if oldest.exists() {
            let _ = fs::remove_file(&oldest);
        }
        for idx in (1..capped).rev() {
            let src = backup_path_for(path, idx);
            if src.exists() {
                let dst = backup_path_for(path, idx + 1);
                if let Err(e) = fs::rename(&src, &dst) {
                    let _ = fs::remove_file(&tmp_path);
                    return Err(format!("rotate backup {idx} -> {}: {e}", idx + 1));
                }
            }
        }
        let bak1 = backup_path_for(path, 1);
        if bak1.exists() {
            let _ = fs::remove_file(&bak1);
        }
        if fs::hard_link(path, &bak1).is_err() {
            let bak_tmp = temp_path_for(&bak1);
            let copy_res = fs::copy(path, &bak_tmp)
                .and_then(|_| File::open(&bak_tmp).and_then(|f| f.sync_all()))
                .and_then(|()| fs::rename(&bak_tmp, &bak1));
            if let Err(e) = copy_res {
                let _ = fs::remove_file(&bak_tmp);
                let _ = fs::remove_file(&tmp_path);
                return Err(format!("create backup .bak.1: {e}"));
            }
        }
    }

    if let Err(e) = fs::rename(&tmp_path, path) {
        let _ = fs::remove_file(&tmp_path);
        return Err(e.to_string());
    }
    Ok(())
}

pub(crate) fn encode_hex(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0F) as usize] as char);
    }
    out
}

pub(crate) fn decode_hex(hex: &str) -> Result<Vec<u8>, &'static str> {
    let raw = hex.as_bytes();
    if !raw.len().is_multiple_of(2) {
        return Err("hex string length must be even");
    }
    let mut out = Vec::with_capacity(raw.len() / 2);
    for pair in raw.chunks_exact(2) {
        let hi = hex_nibble(pair[0]).ok_or("invalid hex character")?;
        let lo = hex_nibble(pair[1]).ok_or("invalid hex character")?;
        out.push((hi << 4) | lo);
    }
    Ok(out)
}

#[inline]
const fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn temp_path_for(path: &Path) -> PathBuf {
    let mut os = path.as_os_str().to_os_string();
    let seq = TEMP_FILE_SEQ.fetch_add(1, Ordering::Relaxed);
    os.push(format!(".tmp.{}.{seq}", std::process::id()));
    PathBuf::from(os)
}

fn read_u8(buf: &[u8], pos: &mut usize) -> Result<u8, StorageFileError> {
    let b = *buf.get(*pos).ok_or(StorageFileError::CorruptRecord {
        offset: *pos,
        reason: "unexpected EOF reading u8",
    })?;
    *pos += 1;
    Ok(b)
}

fn read_u16(buf: &[u8], pos: &mut usize) -> Result<u16, StorageFileError> {
    let arr: [u8; 2] = buf
        .get(*pos..*pos + 2)
        .and_then(|s| s.try_into().ok())
        .ok_or(StorageFileError::CorruptRecord {
            offset: *pos,
            reason: "unexpected EOF reading u16",
        })?;
    *pos += 2;
    Ok(u16::from_le_bytes(arr))
}

fn read_u32(buf: &[u8], pos: &mut usize) -> Result<u32, StorageFileError> {
    let arr: [u8; 4] = buf
        .get(*pos..*pos + 4)
        .and_then(|s| s.try_into().ok())
        .ok_or(StorageFileError::CorruptRecord {
            offset: *pos,
            reason: "unexpected EOF reading u32",
        })?;
    *pos += 4;
    Ok(u32::from_le_bytes(arr))
}

fn read_i64(buf: &[u8], pos: &mut usize) -> Result<i64, StorageFileError> {
    let arr: [u8; 8] = buf
        .get(*pos..*pos + 8)
        .and_then(|s| s.try_into().ok())
        .ok_or(StorageFileError::CorruptRecord {
            offset: *pos,
            reason: "unexpected EOF reading i64",
        })?;
    *pos += 8;
    Ok(i64::from_le_bytes(arr))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Condvar;

    static ASYNC_TEST_SEQ: AtomicU64 = AtomicU64::new(1);

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(tag: &str) -> Self {
            let seq = ASYNC_TEST_SEQ.fetch_add(1, Ordering::Relaxed);
            let dir = std::env::temp_dir().join(format!(
                "dayz_enforce_async_{tag}_{}_{}",
                std::process::id(),
                seq
            ));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(&dir).expect("create temp dir");
            Self(dir)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn async_db_zero_lost_writes_and_clean_reload_after_shutdown_and_flush() {
        let dir = TempDir::new("reload");
        {
            let mut db = AsyncFilePlayersDb::open(&dir.0).expect("open async db");
            assert!(!db.submit_if_dirty().expect("clean submit returns false"));

            for idx in 0..12 {
                let uid = format!("uid+player/{idx}=");
                let payload = format!("blob-state-{idx}").into_bytes();
                let id = db.upsert_player(&uid, &payload).expect("upsert");
                assert_eq!(id, i64::from(idx + 1));

                let loaded = db
                    .load_player(&uid)
                    .expect("load_player")
                    .expect("row present in mirror");
                assert_eq!(loaded.id, id);
                assert!(loaded.alive);
                assert_eq!(loaded.uid, format!("uid-player_{idx}="));
                assert_eq!(loaded.data.as_deref(), Some(payload.as_slice()));
            }
            assert!(db.is_dirty());
            assert!(db.submit_if_dirty().expect("submit dirty"));
            assert!(!db.is_dirty());
            assert!(!db.submit_if_dirty().expect("second clean submit false"));

            db.kill_player(3).expect("kill player 3");
            db.save_player(5, b"updated-player-5")
                .expect("update player 5");
            assert!(db.is_dirty());

            db.shutdown_and_flush().expect("shutdown_and_flush");
        }

        let reopened = FilePlayersDb::open(&dir.0).expect("reopen persisted players.bin");
        assert_eq!(reopened.row_count(), 12);
        for idx in 0..12 {
            let uid = format!("uid-player_{idx}=");
            let row = reopened
                .row_by_uid(&uid)
                .expect("valid uid")
                .expect("persisted row exists");
            if idx + 1 == 3 {
                assert!(!row.alive);
            } else {
                assert!(row.alive);
            }
            if idx + 1 == 5 {
                assert_eq!(row.data.as_deref(), Some(b"updated-player-5".as_slice()));
            } else {
                assert_eq!(row.data, Some(format!("blob-state-{idx}").into_bytes()));
            }
        }

        let leftover_tmp = fs::read_dir(&dir.0)
            .expect("read dir")
            .filter_map(Result::ok)
            .filter(|e| e.file_name().to_string_lossy().contains(".tmp."))
            .count();
        assert_eq!(leftover_tmp, 0);
    }

    #[test]
    fn async_db_rapid_100_writes_coalesce_deterministically_and_in_burst() {
        let dir_gated = TempDir::new("coalesce_gated");
        let gate = Arc::new((Mutex::new(false), Condvar::new()));
        {
            let mut db =
                AsyncFilePlayersDb::open_gated_for_test(&dir_gated.0, Arc::clone(&gate))
                    .expect("open gated async db");

            for step in 1..=100u32 {
                let uid = format!("survivor_{}", step % 10);
                let payload = format!("step-{step:03}").into_bytes();
                db.upsert_player(&uid, &payload).expect("upsert");
                assert!(db.submit_if_dirty().expect("submit dirty"));
            }

            {
                let (lock, cvar) = &*gate;
                let mut ready = lock.lock().expect("lock gate");
                *ready = true;
                cvar.notify_all();
            }

            db.flush_blocking().expect("flush barrier");
            let metrics = db.metrics();
            assert_eq!(metrics.submitted_snapshots, 100);
            assert_eq!(metrics.disk_writes_completed, 1);
            assert_eq!(metrics.coalesced_snapshots, 99);
            assert_eq!(metrics.disk_write_errors, 0);

            db.shutdown_and_flush().expect("shutdown_and_flush");
        }

        let reopened_gated = FilePlayersDb::open(&dir_gated.0).expect("reopen gated db");
        assert_eq!(reopened_gated.row_count(), 10);
        for rem in 0..10u32 {
            let expected_step = if rem == 0 { 100 } else { 90 + rem };
            let uid = format!("survivor_{rem}");
            let row = reopened_gated
                .row_by_uid(&uid)
                .expect("valid uid")
                .expect("row present");
            assert_eq!(
                row.data,
                Some(format!("step-{expected_step:03}").into_bytes())
            );
        }

        let dir_burst = TempDir::new("coalesce_burst");
        {
            let mut db = AsyncFilePlayersDb::open(&dir_burst.0).expect("open burst async db");
            for step in 1..=100u32 {
                let uid = format!("burst_{}", step % 5);
                let payload = format!("burst-state-{step:03}").into_bytes();
                db.upsert_player(&uid, &payload).expect("upsert");
                assert!(db.submit_if_dirty().expect("submit dirty"));
            }
            db.flush_blocking().expect("flush blocking");
            let metrics = db.metrics();
            assert_eq!(metrics.submitted_snapshots, 100);
            assert_eq!(
                metrics.disk_writes_completed + metrics.coalesced_snapshots,
                100
            );
            assert_eq!(metrics.disk_write_errors, 0);
            assert!(metrics.disk_writes_completed >= 1);
            db.shutdown_and_flush().expect("shutdown");
        }

        let reopened_burst = FilePlayersDb::open(&dir_burst.0).expect("reopen burst db");
        assert_eq!(reopened_burst.row_count(), 5);
        for rem in 0..5u32 {
            let expected_step = if rem == 0 { 100 } else { 95 + rem };
            let row = reopened_burst
                .row_by_uid(&format!("burst_{rem}"))
                .expect("valid uid")
                .expect("row exists");
            assert_eq!(
                row.data,
                Some(format!("burst-state-{expected_step:03}").into_bytes())
            );
        }
    }

    #[test]
    fn async_db_drop_flushes_unsubmitted_mirror_and_joins_worker() {
        let dir = TempDir::new("drop_safety");
        {
            let mut db = AsyncFilePlayersDb::open(&dir.0).expect("open async db");
            db.upsert_player("drop_uid_1", b"drop-persisted-blob")
                .expect("upsert");
            assert!(db.is_dirty());
        }

        let reopened = FilePlayersDb::open(&dir.0).expect("reopen after drop");
        assert_eq!(reopened.row_count(), 1);
        let row = reopened
            .row_by_uid("drop_uid_1")
            .expect("valid uid")
            .expect("drop persisted row");
        assert!(row.alive);
        assert_eq!(row.data.as_deref(), Some(b"drop-persisted-blob".as_slice()));
    }

    #[test]
    fn file_and_async_db_backup_rotation_3_and_5_generations_and_zero_disable() {
        let dir = TempDir::new("backup_rot_5_3");
        let mut db = FilePlayersDb::open(&dir.0).expect("open sync db");
        assert_eq!(db.max_backups(), 5);
        db.set_auto_flush(false);
        let id = db.lookup_or_create_by_uid("rot_uid_1").expect("create").id();

        // 7 flushes => v7 in primary, v6..v2 in .bak.1..=5, and no .bak.6.
        for generation in 1..=7u32 {
            db.save_player(id, format!("gen-{generation}").as_bytes())
                .expect("save gen");
            db.flush().expect("flush gen");
        }
        let bin_path = dir.0.join(PLAYERS_BIN_FILENAME);
        assert_eq!(
            FilePlayersDb::open_file(&bin_path)
                .unwrap()
                .row(id)
                .unwrap()
                .data
                .as_deref(),
            Some(b"gen-7".as_slice())
        );
        for bak in 1..=5usize {
            let bak_path = backup_path_for(&bin_path, bak);
            assert!(bak_path.exists(), "expected .bak.{bak}");
            let bytes = fs::read(&bak_path).expect("read backup");
            let decoded = FilePlayersDb::decode_snapshot(bak_path, &bytes).expect("decode backup");
            let expected_gen = 7 - bak;
            assert_eq!(
                decoded.row(id).unwrap().data.as_deref(),
                Some(format!("gen-{expected_gen}").as_bytes())
            );
        }
        assert!(!backup_path_for(&bin_path, 6).exists());

        // Shrink retention to 3 backups and flush v8 -> .bak.4..5 pruned, .bak.1..=3 hold v7..v5.
        db.set_max_backups(3);
        db.save_player(id, b"gen-8").expect("save gen-8");
        db.flush().expect("flush gen-8");
        assert!(!backup_path_for(&bin_path, 4).exists());
        assert!(!backup_path_for(&bin_path, 5).exists());
        for bak in 1..=3usize {
            let bak_path = backup_path_for(&bin_path, bak);
            let bytes = fs::read(&bak_path).expect("read 3-gen backup");
            let decoded = FilePlayersDb::decode_snapshot(bak_path, &bytes).expect("decode");
            let expected_gen = 8 - bak;
            assert_eq!(
                decoded.row(id).unwrap().data.as_deref(),
                Some(format!("gen-{expected_gen}").as_bytes())
            );
        }

        // max_backups == 0 disables backup creation on a fresh directory.
        let dir_zero = TempDir::new("backup_rot_0");
        let mut db0 = FilePlayersDb::open(&dir_zero.0).expect("open db0");
        db0.set_max_backups(0);
        let id0 = db0.lookup_or_create_by_uid("uid_zero").expect("create").id();
        db0.save_player(id0, b"first").expect("save 1");
        db0.save_player(id0, b"second").expect("save 2");
        assert!(!backup_path_for(&dir_zero.0.join(PLAYERS_BIN_FILENAME), 1).exists());

        // AsyncFilePlayersDb respects set_max_backups(3) on the background writer thread.
        let dir_async = TempDir::new("backup_rot_async");
        {
            let mut adb = AsyncFilePlayersDb::open(&dir_async.0).expect("open async db");
            adb.set_max_backups(3);
            let aid = adb.lookup_or_create_by_uid("async_rot").expect("create").id();
            for generation in 1..=5u32 {
                adb.save_player(aid, format!("async-gen-{generation}").as_bytes())
                    .expect("save");
                adb.flush_blocking().expect("flush_blocking");
            }
            adb.shutdown_and_flush().expect("shutdown");
        }
        let abin = dir_async.0.join(PLAYERS_BIN_FILENAME);
        assert!(backup_path_for(&abin, 1).exists());
        assert!(backup_path_for(&abin, 3).exists());
        assert!(!backup_path_for(&abin, 4).exists());
        let b1 = fs::read(backup_path_for(&abin, 1)).unwrap();
        let d1 = FilePlayersDb::decode_snapshot(abin, &b1).unwrap();
        assert_eq!(d1.row(1).unwrap().data.as_deref(), Some(b"async-gen-4".as_slice()));
    }

    #[test]
    fn file_players_db_auto_recovers_from_newest_valid_backup_and_fails_closed_if_all_corrupt() {
        let dir = TempDir::new("backup_recovery");
        let mut db = FilePlayersDb::open(&dir.0).expect("open db");
        db.set_auto_flush(false);
        let id = db.lookup_or_create_by_uid("recover_uid").expect("create").id();

        for generation in 1..=3u32 {
            db.save_player(id, format!("state-{generation}").as_bytes())
                .expect("save");
            db.flush().expect("flush");
        }
        drop(db);

        let bin_path = dir.0.join(PLAYERS_BIN_FILENAME);
        // Truncate primary -> auto-recovers state-2 from .bak.1 and heals primary.
        fs::write(&bin_path, b"DZPLDB01_TRUNC").expect("corrupt primary");
        let recovered1 = FilePlayersDb::open(&dir.0).expect("recover from .bak.1");
        assert_eq!(
            recovered1.row(id).unwrap().data.as_deref(),
            Some(b"state-2".as_slice())
        );

        // Corrupt primary AND .bak.1 -> falls back to .bak.2 (state-1).
        fs::write(&bin_path, b"corrupt-primary").expect("corrupt primary");
        let mut bad_bak1 = fs::read(backup_path_for(&bin_path, 1)).expect("read bak1");
        bad_bak1[10] ^= 0xFF;
        fs::write(backup_path_for(&bin_path, 1), &bad_bak1).expect("corrupt bak1");
        let recovered2 = FilePlayersDb::open(&dir.0).expect("recover from .bak.2");
        assert_eq!(
            recovered2.row(id).unwrap().data.as_deref(),
            Some(b"state-1".as_slice())
        );

        // Missing primary + valid .bak.2 recovers cleanly.
        fs::remove_file(&bin_path).expect("remove primary");
        let recovered3 = FilePlayersDb::open(&dir.0).expect("recover missing primary");
        assert_eq!(
            recovered3.row(id).unwrap().data.as_deref(),
            Some(b"state-1".as_slice())
        );

        // Corrupt primary and all backups -> fails closed.
        let mut bad_primary = fs::read(&bin_path).expect("read healed primary");
        bad_primary[12] ^= 0xAA;
        fs::write(&bin_path, &bad_primary).expect("corrupt primary");
        fs::write(backup_path_for(&bin_path, 2), b"bad-bak2").expect("corrupt bak2");
        assert!(matches!(
            FilePlayersDb::open(&dir.0),
            Err(StorageFileError::ChecksumMismatch { .. })
        ));
    }

    #[test]
    fn storage_auto_fix_quarantines_unrecoverable_corrupt_primary_and_opens_fresh() {
        let dir = TempDir::new("autofix_players");
        let bin_path = dir.0.join(PLAYERS_BIN_FILENAME);
        fs::write(&bin_path, b"corrupt-primary-bytes").expect("write corrupt primary");
        fs::write(backup_path_for(&bin_path, 1), b"corrupt-bak1").expect("write corrupt bak1");

        assert!(FilePlayersDb::open_with_auto_fix(&dir.0, false).is_err());

        let mut recovered =
            FilePlayersDb::open_with_auto_fix(&dir.0, true).expect("autofix should recover fresh");
        assert_eq!(recovered.row_count(), 0);
        let entry = recovered.lookup_or_create_by_uid("uid_after_fix").expect("create row");
        assert!(entry.id() > 0);

        let quarantined = fs::read_dir(&dir.0)
            .expect("read_dir")
            .filter_map(|e| e.ok())
            .any(|e| {
                e.file_name()
                    .to_string_lossy()
                    .starts_with("players.bin.corrupt.")
            });
        assert!(quarantined, "corrupt primary should be quarantined");
    }

    #[test]
    fn file_players_db_json_export_import_roundtrip_and_fail_closed_validation() {
        let src_dir = TempDir::new("json_src");
        let mut src = FilePlayersDb::open(&src_dir.0).expect("open src");
        let id1 = src.lookup_or_create_by_uid("uid+alpha/1=").expect("u1").id();
        let id2 = src.lookup_or_create_by_uid("uid+beta/2=").expect("u2").id();
        src.save_player(id1, &[0x00, 0xFE, 0xCA, 0x19]).expect("save 1");
        src.save_player(id2, b"blob-two").expect("save 2");
        src.kill_player(id2).expect("kill 2");

        let json = src.export_json().expect("export_json");
        assert!(json.contains(PLAYERS_JSON_SCHEMA));

        let dst_dir = TempDir::new("json_dst");
        let mut dst = FilePlayersDb::open(&dst_dir.0).expect("open dst");
        let imported = dst.import_json_str(&json).expect("import_json_str");
        assert_eq!(imported, 2);

        let reopened = FilePlayersDb::open(&dst_dir.0).expect("reopen dst after auto_flush");
        assert_eq!(reopened.row_count(), 2);
        assert_eq!(reopened.row(id1), src.row(id1));
        assert_eq!(reopened.row(id2), src.row(id2));
        assert_eq!(
            reopened.export_json().expect("re-export"),
            json,
            "JSON export/import must round-trip identically"
        );

        // Fail-closed validation cases leave destination unmodified.
        for bad in [
            "{broken-json",
            r#"{"schema":"wrong.v1","db_version":[1,0],"next_id":2,"players":[]}"#,
            r#"{"schema":"dayz-enforce.players.v1","db_version":[1,0],"next_id":2,"players":[{"id":1,"alive":true,"uid":"   ","data_hex":null}]}"#,
            r#"{"schema":"dayz-enforce.players.v1","db_version":[1,0],"next_id":2,"players":[{"id":0,"alive":true,"uid":"ok_uid","data_hex":null}]}"#,
            r#"{"schema":"dayz-enforce.players.v1","db_version":[1,0],"next_id":3,"players":[{"id":1,"alive":true,"uid":"dup","data_hex":null},{"id":2,"alive":true,"uid":"dup","data_hex":null}]}"#,
            r#"{"schema":"dayz-enforce.players.v1","db_version":[1,0],"next_id":2,"players":[{"id":1,"alive":true,"uid":"bad_hex","data_hex":"xyz1"}]}"#,
            r#"{"schema":"dayz-enforce.players.v1","db_version":[1,0],"next_id":2,"players":[],"unexpected":true}"#,
        ] {
            assert!(dst.import_json_str(bad).is_err(), "expected failure for: {bad}");
            assert_eq!(dst.row_count(), 2);
        }
    }
}
