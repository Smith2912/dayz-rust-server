//! Pure-Rust SQLite 3 persistence backend (`storage_1/players.db`) with full
//! read/write interoperability with stock `DayZServer_x64.exe` and the official
//! `sqlite3` CLI.
//!
//! Implements the SQLite 3 database file format (100-byte header, 4096-byte pages,
//! table B-tree leaf `0x0D` and interior `0x05` pages, index B-tree leaf `0x0A`
//! and interior `0x02` pages for `sqlite_autoindex_Players_1`, SQLite varints,
//! record serial types `0..=9`, `12+2N` BLOB, `13+2N` TEXT, and overflow chains
//! for character BLOBs up to `MAX_CHARACTER_BLOB_BYTES`).

use crate::fast_hash::{FxHashMap, FxHashSet, fx_hash_map_with_capacity};
use crate::players_db::{
    BatchApplyReport, CharacterBlobV2, DB_FILE_NAME, DB_VERSION_ID, DB_VERSION_STRUCTURE,
    DbBatchCommand, LoadBlobOutcome, LookupOutcome, MAX_CHARACTER_BLOB_BYTES, MAX_UID_CHARS,
    MigrationReport, PlayerDbRow, PlayersDbBackend, PlayersDbError, normalize_uid, sql,
};
use crate::storage_file::{
    AsyncDbMetrics, DEFAULT_MAX_PERSISTENCE_BACKUPS, open_with_backup_recovery_or_autofix,
    write_atomic_bytes_with_backups,
};
use std::{
    fmt, fs,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, AtomicUsize, Ordering},
        mpsc,
    },
    thread::{self, JoinHandle},
};

pub const SQLITE_HEADER_MAGIC: &[u8; 16] = b"SQLite format 3\0";
pub const SQLITE_PAGE_SIZE: usize = 4096;
pub const SQLITE_DB_HEADER_LEN: usize = 100;
pub const MAX_SQLITE_ROWS: usize = 100_000;
pub const MAX_SQLITE_BTREE_DEPTH: usize = 64;
pub const MAX_SQLITE_FILE_BYTES: usize = 256 * 1024 * 1024;
pub const MAX_SQLITE_PAGES: usize = MAX_SQLITE_FILE_BYTES / SQLITE_PAGE_SIZE;
const SQLITE_WRITER_VERSION_NUM: u32 = 3_050_006;

const PAGE_TYPE_INDEX_INTERIOR: u8 = 0x02;
const PAGE_TYPE_TABLE_INTERIOR: u8 = 0x05;
const PAGE_TYPE_INDEX_LEAF: u8 = 0x0A;
const PAGE_TYPE_TABLE_LEAF: u8 = 0x0D;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SqliteStorageError {
    Io(String),
    Truncated { len: usize, min: usize },
    FileTooLarge { len: usize, max: usize },
    BadMagic,
    InvalidHeader { reason: &'static str },
    InvalidPageNumber { page: u32, total_pages: u32 },
    CorruptPage { page: u32, reason: &'static str },
    CycleDetected { page: u32 },
    DepthLimitExceeded { max_depth: usize },
    CorruptRecord { offset: usize, reason: &'static str },
    MissingTable { name: &'static str },
    MissingColumn { table: &'static str, column: &'static str },
    TooManyRows { count: usize, max: usize },
    Db(PlayersDbError),
}

impl fmt::Display for SqliteStorageError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(msg) => write!(f, "sqlite players.db I/O error: {msg}"),
            Self::Truncated { len, min } => {
                write!(f, "sqlite players.db truncated ({len} < {min} bytes)")
            }
            Self::FileTooLarge { len, max } => {
                write!(f, "sqlite players.db size {len} exceeds limit {max} bytes")
            }
            Self::BadMagic => write!(f, "sqlite players.db invalid SQLite format 3 header magic"),
            Self::InvalidHeader { reason } => {
                write!(f, "sqlite players.db invalid header: {reason}")
            }
            Self::InvalidPageNumber { page, total_pages } => write!(
                f,
                "sqlite players.db page number {page} out of range 1..={total_pages}"
            ),
            Self::CorruptPage { page, reason } => {
                write!(f, "sqlite players.db corrupt page {page}: {reason}")
            }
            Self::CycleDetected { page } => {
                write!(f, "sqlite players.db cyclic page pointer to page {page}")
            }
            Self::DepthLimitExceeded { max_depth } => {
                write!(f, "sqlite players.db B-tree depth exceeded {max_depth}")
            }
            Self::CorruptRecord { offset, reason } => {
                write!(f, "sqlite players.db corrupt record at byte {offset}: {reason}")
            }
            Self::MissingTable { name } => {
                write!(f, "sqlite players.db missing required table '{name}'")
            }
            Self::MissingColumn { table, column } => {
                write!(f, "sqlite players.db table '{table}' missing column '{column}'")
            }
            Self::TooManyRows { count, max } => {
                write!(f, "sqlite players.db row count {count} exceeds limit {max}")
            }
            Self::Db(err) => write!(f, "{err}"),
        }
    }
}

impl std::error::Error for SqliteStorageError {}

impl From<PlayersDbError> for SqliteStorageError {
    fn from(err: PlayersDbError) -> Self {
        Self::Db(err)
    }
}

impl From<SqliteStorageError> for PlayersDbError {
    fn from(err: SqliteStorageError) -> Self {
        match err {
            SqliteStorageError::Db(inner) => inner,
            other => PlayersDbError::StorageIo {
                detail: other.to_string(),
            },
        }
    }
}

/// Decoded snapshot of a SQLite 3 `players.db` database.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SqlitePlayersSnapshot {
    pub db_version: (i32, i32),
    pub change_counter: u32,
    pub rows: Vec<PlayerDbRow>,
}

/// Pure-Rust SQLite 3 `players.db` backend implementing [`PlayersDbBackend`] with
/// atomic crash-safe writes (temp file + `sync_all` + `.bak.1..N` rotation + rename).
#[derive(Debug, Clone)]
pub struct SqlitePlayersDb {
    path: PathBuf,
    db_version: (i32, i32),
    change_counter: u32,
    is_fresh_db: bool,
    auto_flush: bool,
    dirty: bool,
    max_backups: usize,
    next_id: i64,
    rows: FxHashMap<i64, PlayerDbRow>,
    /// Exact raw UID -> row ID index (preserves legacy Base64 UIDs before migration).
    uid_index: FxHashMap<String, i64>,
    /// Normalized Base64-URL UID -> row ID index for fast lookup.
    norm_uid_index: FxHashMap<String, i64>,
    scratch_buf: Vec<u8>,
}

impl SqlitePlayersDb {
    /// Opens or creates `<storage_dir>/players.db`.
    pub fn open(storage_dir: impl AsRef<Path>) -> Result<Self, SqliteStorageError> {
        Self::open_with_auto_fix(storage_dir, false)
    }

    /// Opens or creates `<storage_dir>/players.db`, quarantining unrecoverable files when `auto_fix` is true.
    pub fn open_with_auto_fix(
        storage_dir: impl AsRef<Path>,
        auto_fix: bool,
    ) -> Result<Self, SqliteStorageError> {
        let dir = storage_dir.as_ref();
        fs::create_dir_all(dir).map_err(|e| SqliteStorageError::Io(e.to_string()))?;
        Self::open_file_with_auto_fix(dir.join(DB_FILE_NAME), auto_fix)
    }

    /// Opens or creates an explicit `players.db` file path, falling back to `.bak.1..N` if needed.
    pub fn open_file(path: impl AsRef<Path>) -> Result<Self, SqliteStorageError> {
        Self::open_file_with_auto_fix(path, false)
    }

    /// Opens or creates an explicit `players.db` file path with optional `auto_fix` quarantine recovery.
    pub fn open_file_with_auto_fix(
        path: impl AsRef<Path>,
        auto_fix: bool,
    ) -> Result<Self, SqliteStorageError> {
        let path = path.as_ref().to_path_buf();
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            fs::create_dir_all(parent).map_err(|e| SqliteStorageError::Io(e.to_string()))?;
        }

        if let Some(db) = open_with_backup_recovery_or_autofix(
            &path,
            auto_fix,
            |bytes| Self::from_sqlite_bytes(path.clone(), bytes),
            SqliteStorageError::Io,
        )? {
            return Ok(db);
        }

        Ok(Self {
            path,
            db_version: (DB_VERSION_ID, DB_VERSION_STRUCTURE),
            change_counter: 0,
            is_fresh_db: true,
            auto_flush: true,
            dirty: false,
            max_backups: DEFAULT_MAX_PERSISTENCE_BACKUPS,
            next_id: 1,
            rows: FxHashMap::default(),
            uid_index: FxHashMap::default(),
            norm_uid_index: FxHashMap::default(),
            scratch_buf: Vec::new(),
        })
    }

    /// Parses raw SQLite 3 `players.db` bytes into a [`SqlitePlayersSnapshot`].
    pub fn decode_sqlite_bytes(bytes: &[u8]) -> Result<SqlitePlayersSnapshot, SqliteStorageError> {
        read_sqlite_players_db(bytes)
    }

    fn from_sqlite_bytes(path: PathBuf, bytes: &[u8]) -> Result<Self, SqliteStorageError> {
        let snap = read_sqlite_players_db(bytes)?;
        let mut rows = fx_hash_map_with_capacity(snap.rows.len());
        let mut uid_index = fx_hash_map_with_capacity(snap.rows.len());
        let mut norm_uid_index = fx_hash_map_with_capacity(snap.rows.len());
        let mut max_id = 0i64;

        for row in snap.rows {
            if row.id <= 0 {
                return Err(SqliteStorageError::Db(PlayersDbError::InvalidPlayerId {
                    id: row.id,
                }));
            }
            if row.uid.is_empty()
                || row.uid.len() > MAX_UID_CHARS
                || row.uid.bytes().any(|b| b.is_ascii_control())
            {
                return Err(SqliteStorageError::Db(PlayersDbError::InvalidUid {
                    reason: "players.db row UID invalid or exceeds CHAR(64)",
                }));
            }
            if let Some(data) = &row.data
                && data.len() > MAX_CHARACTER_BLOB_BYTES
            {
                return Err(SqliteStorageError::Db(PlayersDbError::BlobTooLarge {
                    len: data.len(),
                    max: MAX_CHARACTER_BLOB_BYTES,
                }));
            }
            if rows.contains_key(&row.id) || uid_index.contains_key(&row.uid) {
                return Err(SqliteStorageError::CorruptRecord {
                    offset: 0,
                    reason: "duplicate player Id or UID",
                });
            }
            max_id = max_id.max(row.id);
            let norm = normalize_uid(&row.uid)?;
            uid_index.insert(row.uid.clone(), row.id);
            norm_uid_index.entry(norm).or_insert(row.id);
            rows.insert(row.id, row);
        }

        Ok(Self {
            path,
            db_version: snap.db_version,
            change_counter: snap.change_counter,
            is_fresh_db: false,
            auto_flush: true,
            dirty: false,
            max_backups: DEFAULT_MAX_PERSISTENCE_BACKUPS,
            next_id: max_id.saturating_add(1).max(1),
            rows,
            uid_index,
            norm_uid_index,
            scratch_buf: Vec::new(),
        })
    }

    pub fn set_auto_flush(&mut self, auto_flush: bool) {
        self.auto_flush = auto_flush;
    }

    pub fn auto_flush(&self) -> bool {
        self.auto_flush
    }

    pub fn set_max_backups(&mut self, max_backups: usize) {
        self.max_backups = max_backups;
    }

    pub fn max_backups(&self) -> usize {
        self.max_backups
    }

    pub fn is_dirty(&self) -> bool {
        self.dirty
    }

    pub fn clear_dirty(&mut self) {
        self.dirty = false;
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn next_id(&self) -> i64 {
        self.next_id
    }

    pub fn row(&self, id: i64) -> Option<&PlayerDbRow> {
        self.rows.get(&id)
    }

    pub fn row_count(&self) -> usize {
        self.rows.len()
    }

    /// Returns all persisted player rows ordered ascending by `Id`.
    pub fn rows_sorted(&self) -> Vec<PlayerDbRow> {
        let mut out: Vec<PlayerDbRow> = self.rows.values().cloned().collect();
        out.sort_unstable_by_key(|r| r.id);
        out
    }

    /// Read-only lookup by UID (normalizing Base64 `+`/`/` to Base64-URL `-`/`_`).
    pub fn row_by_uid(&self, uid: &str) -> Result<Option<&PlayerDbRow>, PlayersDbError> {
        let norm = normalize_uid(uid)?;
        if let Some(&id) = self.uid_index.get(uid) {
            return Ok(self.rows.get(&id));
        }
        Ok(self
            .norm_uid_index
            .get(&norm)
            .and_then(|id| self.rows.get(id)))
    }

    /// Read-only lookup returning `AliveExisting` / `DeadExisting` without inserting a row.
    pub fn lookup_by_uid(&self, uid: &str) -> Result<Option<LookupOutcome>, PlayersDbError> {
        let Some(row) = self.row_by_uid(uid)? else {
            return Ok(None);
        };
        Ok(Some(if row.alive {
            LookupOutcome::AliveExisting { id: row.id }
        } else {
            LookupOutcome::DeadExisting { id: row.id }
        }))
    }

    /// Replaces the entire table contents (preserving exact row `Id`s) and flushes if `auto_flush` is set.
    pub fn replace_rows(
        &mut self,
        db_version: (i32, i32),
        new_rows: Vec<PlayerDbRow>,
    ) -> Result<(), SqliteStorageError> {
        if new_rows.len() > MAX_SQLITE_ROWS {
            return Err(SqliteStorageError::TooManyRows {
                count: new_rows.len(),
                max: MAX_SQLITE_ROWS,
            });
        }
        let mut rows = fx_hash_map_with_capacity(new_rows.len());
        let mut uid_index = fx_hash_map_with_capacity(new_rows.len());
        let mut norm_uid_index = fx_hash_map_with_capacity(new_rows.len());
        let mut max_id = 0i64;
        for row in new_rows {
            if row.id <= 0 {
                return Err(SqliteStorageError::Db(PlayersDbError::InvalidPlayerId {
                    id: row.id,
                }));
            }
            if row.uid.is_empty()
                || row.uid.len() > MAX_UID_CHARS
                || row.uid.bytes().any(|b| b.is_ascii_control())
            {
                return Err(SqliteStorageError::Db(PlayersDbError::InvalidUid {
                    reason: "row UID invalid or exceeds CHAR(64)",
                }));
            }
            if let Some(data) = &row.data
                && data.len() > MAX_CHARACTER_BLOB_BYTES
            {
                return Err(SqliteStorageError::Db(PlayersDbError::BlobTooLarge {
                    len: data.len(),
                    max: MAX_CHARACTER_BLOB_BYTES,
                }));
            }
            if rows.contains_key(&row.id) || uid_index.contains_key(&row.uid) {
                return Err(SqliteStorageError::CorruptRecord {
                    offset: 0,
                    reason: "duplicate player Id or UID",
                });
            }
            let norm = normalize_uid(&row.uid)?;
            max_id = max_id.max(row.id);
            uid_index.insert(row.uid.clone(), row.id);
            norm_uid_index.entry(norm).or_insert(row.id);
            rows.insert(row.id, row);
        }
        self.db_version = db_version;
        self.next_id = max_id.saturating_add(1).max(1);
        self.rows = rows;
        self.uid_index = uid_index;
        self.norm_uid_index = norm_uid_index;
        self.is_fresh_db = false;
        self.maybe_flush().map_err(SqliteStorageError::from)
    }

    /// Normalizes all legacy Base64 UIDs (`+` -> `-`, `/` -> `_`), returning the count of updated rows.
    pub fn migrate_legacy_uids(&mut self) -> Result<usize, PlayersDbError> {
        let mut ids: Vec<i64> = self.rows.keys().copied().collect();
        ids.sort_unstable();

        // Validate up front so collisions fail atomically without partially mutating state.
        let mut normalized_map: FxHashMap<String, i64> = fx_hash_map_with_capacity(self.rows.len());
        let mut updates: Vec<(i64, String)> = Vec::new();
        for &id in &ids {
            let row = self
                .rows
                .get(&id)
                .ok_or(PlayersDbError::PlayerIdNotFound { id })?;
            let norm = normalize_uid(&row.uid)?;
            if normalized_map.insert(norm.clone(), id).is_some() {
                return Err(PlayersDbError::InvalidUid {
                    reason: "normalized UID collision between legacy rows",
                });
            }
            if norm != row.uid {
                updates.push((id, norm));
            }
        }

        if updates.is_empty() {
            return Ok(0);
        }

        let count = updates.len();
        for (id, norm) in updates {
            if let Some(row) = self.rows.get_mut(&id) {
                self.uid_index.remove(&row.uid);
                row.uid = norm.clone();
                self.uid_index.insert(norm, id);
            }
        }
        self.norm_uid_index = normalized_map;
        self.maybe_flush()?;
        Ok(count)
    }

    /// Mirrors `DayZServer_x64.exe!0x1408F8220` legacy UID + v1->v2 character blob migration.
    pub fn migrate_legacy(&mut self) -> Result<MigrationReport, PlayersDbError> {
        let prev_auto_flush = self.auto_flush;
        self.auto_flush = false;
        let res = (|| -> Result<MigrationReport, PlayersDbError> {
            let mut report = MigrationReport {
                uids_normalized: self.migrate_legacy_uids()?,
                ..MigrationReport::default()
            };
            let mut ids: Vec<i64> = self.rows.keys().copied().collect();
            ids.sort_unstable();
            let mut mutated = report.uids_normalized > 0;

            for id in ids {
                let Some(row) = self.rows.get_mut(&id) else {
                    continue;
                };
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
                            mutated = true;
                        }
                    } else {
                        row.alive = false;
                        report.invalid_rows_killed += 1;
                        mutated = true;
                    }
                }
            }
            if mutated {
                self.dirty = true;
            }
            Ok(report)
        })();
        self.auto_flush = prev_auto_flush;
        let report = res?;
        if self.auto_flush && self.dirty {
            self.flush_if_dirty().map_err(PlayersDbError::from)?;
        }
        Ok(report)
    }

    /// Encodes the full database into valid SQLite 3 binary bytes inside `buf`.
    pub fn encode_sqlite_into(&self, buf: &mut Vec<u8>) -> Result<(), SqliteStorageError> {
        if self.rows.len() > MAX_SQLITE_ROWS {
            return Err(SqliteStorageError::TooManyRows {
                count: self.rows.len(),
                max: MAX_SQLITE_ROWS,
            });
        }
        let mut sorted_rows: Vec<&PlayerDbRow> = self.rows.values().collect();
        sorted_rows.sort_unstable_by_key(|r| r.id);
        let next_counter = self.change_counter.saturating_add(1).max(1);
        write_sqlite_players_db_into(self.db_version, next_counter, &sorted_rows, buf)
    }

    /// Encodes the full database into a fresh SQLite 3 byte vector.
    pub fn encode_sqlite_bytes(&self) -> Result<Vec<u8>, SqliteStorageError> {
        let mut buf = Vec::new();
        self.encode_sqlite_into(&mut buf)?;
        Ok(buf)
    }

    /// Atomically persists the SQLite 3 `players.db` file via temp + `sync_all` + `.bak.1..N` + rename.
    pub fn flush(&mut self) -> Result<(), SqliteStorageError> {
        let mut buf = std::mem::take(&mut self.scratch_buf);
        let max_backups = self.max_backups;
        let res = self.encode_sqlite_into(&mut buf).and_then(|()| {
            write_atomic_bytes_with_backups(&self.path, &buf, max_backups)
                .map_err(SqliteStorageError::Io)
        });
        self.scratch_buf = buf;
        res?;
        self.change_counter = self.change_counter.saturating_add(1).max(1);
        self.dirty = false;
        self.is_fresh_db = false;
        Ok(())
    }

    /// Flushes only if in-memory state has unpersisted mutations.
    pub fn flush_if_dirty(&mut self) -> Result<bool, SqliteStorageError> {
        if !self.dirty {
            return Ok(false);
        }
        self.flush()?;
        Ok(true)
    }

    fn maybe_flush(&mut self) -> Result<(), PlayersDbError> {
        self.dirty = true;
        if self.auto_flush {
            self.flush_if_dirty().map_err(PlayersDbError::from)?;
        }
        Ok(())
    }
}

impl PlayersDbBackend for SqlitePlayersDb {
    fn schema_version(&self) -> (i32, i32) {
        self.db_version
    }

    fn is_fresh_db(&self) -> bool {
        self.is_fresh_db
    }

    fn lookup_or_create_by_uid(&mut self, uid: &str) -> Result<LookupOutcome, PlayersDbError> {
        let norm = normalize_uid(uid)?;
        if let Some(&id) = self.uid_index.get(uid).or_else(|| self.norm_uid_index.get(&norm)) {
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

        if self.rows.len() >= MAX_SQLITE_ROWS {
            return Err(PlayersDbError::StorageIo {
                detail: format!("players.db row limit {MAX_SQLITE_ROWS} reached"),
            });
        }

        let id = self.next_id;
        if id <= 0 || self.rows.contains_key(&id) {
            return Err(PlayersDbError::InvalidPlayerId { id });
        }
        self.next_id = id.saturating_add(1);
        self.rows.insert(
            id,
            PlayerDbRow {
                id,
                alive: false,
                uid: norm.clone(),
                data: None,
            },
        );
        self.uid_index.insert(norm.clone(), id);
        self.norm_uid_index.insert(norm, id);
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
        // Validate every command up front so batches commit atomically.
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

enum SqliteWriteCmd {
    WriteSnapshot(Vec<u8>),
    FlushBarrier(mpsc::SyncSender<Result<(), SqliteStorageError>>),
    Shutdown(mpsc::SyncSender<Result<(), SqliteStorageError>>),
}

#[derive(Debug, Default)]
struct AsyncSqliteCounters {
    submitted_snapshots: AtomicU64,
    disk_writes_completed: AtomicU64,
    coalesced_snapshots: AtomicU64,
    disk_write_errors: AtomicU64,
}

impl AsyncSqliteCounters {
    fn snapshot(&self) -> AsyncDbMetrics {
        AsyncDbMetrics {
            submitted_snapshots: self.submitted_snapshots.load(Ordering::Relaxed),
            disk_writes_completed: self.disk_writes_completed.load(Ordering::Relaxed),
            coalesced_snapshots: self.coalesced_snapshots.load(Ordering::Relaxed),
            disk_write_errors: self.disk_write_errors.load(Ordering::Relaxed),
        }
    }
}

/// Non-blocking SQLite 3 `players.db` backend pairing an O(1) in-memory [`SqlitePlayersDb`]
/// mirror with a dedicated background OS writer thread that coalesces queued snapshots.
#[derive(Debug)]
pub struct AsyncSqlitePlayersDb {
    db: SqlitePlayersDb,
    tx: Option<mpsc::Sender<SqliteWriteCmd>>,
    recycle_rx: mpsc::Receiver<Vec<u8>>,
    worker: Option<JoinHandle<()>>,
    counters: Arc<AsyncSqliteCounters>,
    max_backups: Arc<AtomicUsize>,
    last_error: Arc<Mutex<Option<SqliteStorageError>>>,
    encode_scratch: Vec<u8>,
}

impl AsyncSqlitePlayersDb {
    /// Opens or creates `<storage_dir>/players.db` with a dedicated background writer thread.
    pub fn open(storage_dir: impl AsRef<Path>) -> Result<Self, SqliteStorageError> {
        Self::open_with_auto_fix(storage_dir, false)
    }

    /// Opens or creates `<storage_dir>/players.db` with optional `auto_fix` quarantine recovery.
    pub fn open_with_auto_fix(
        storage_dir: impl AsRef<Path>,
        auto_fix: bool,
    ) -> Result<Self, SqliteStorageError> {
        let dir = storage_dir.as_ref();
        fs::create_dir_all(dir).map_err(|e| SqliteStorageError::Io(e.to_string()))?;
        Self::open_file_with_auto_fix(dir.join(DB_FILE_NAME), auto_fix)
    }

    /// Opens or creates an explicit `players.db` file path with a dedicated background writer thread.
    pub fn open_file(path: impl AsRef<Path>) -> Result<Self, SqliteStorageError> {
        Self::open_file_with_auto_fix(path, false)
    }

    /// Opens or creates an explicit `players.db` file path with optional `auto_fix` quarantine recovery.
    pub fn open_file_with_auto_fix(
        path: impl AsRef<Path>,
        auto_fix: bool,
    ) -> Result<Self, SqliteStorageError> {
        let mut db = SqlitePlayersDb::open_file_with_auto_fix(path, auto_fix)?;
        db.set_auto_flush(false);
        Self::spawn_with_db(db)
    }

    fn spawn_with_db(db: SqlitePlayersDb) -> Result<Self, SqliteStorageError> {
        let (tx, rx) = mpsc::channel::<SqliteWriteCmd>();
        let (recycle_tx, recycle_rx) = mpsc::sync_channel::<Vec<u8>>(4);
        let counters = Arc::new(AsyncSqliteCounters::default());
        let max_backups = Arc::new(AtomicUsize::new(db.max_backups()));
        let last_error = Arc::new(Mutex::new(None));
        let worker_path = db.path().to_path_buf();
        let worker_counters = Arc::clone(&counters);
        let worker_max_backups = Arc::clone(&max_backups);
        let worker_last_error = Arc::clone(&last_error);

        let worker = thread::Builder::new()
            .name("sqlite-players-db-writer".to_string())
            .spawn(move || {
                run_sqlite_writer_loop(
                    &worker_path,
                    rx,
                    recycle_tx,
                    &worker_counters,
                    &worker_max_backups,
                    &worker_last_error,
                );
            })
            .map_err(|e| SqliteStorageError::Io(format!("spawn sqlite-players-db-writer: {e}")))?;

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

    pub fn lookup_by_uid(&self, uid: &str) -> Result<Option<LookupOutcome>, PlayersDbError> {
        self.db.lookup_by_uid(uid)
    }

    pub fn row(&self, id: i64) -> Option<&PlayerDbRow> {
        self.db.row(id)
    }

    pub fn row_by_uid(&self, uid: &str) -> Result<Option<&PlayerDbRow>, PlayersDbError> {
        self.db.row_by_uid(uid)
    }

    pub fn rows_sorted(&self) -> Vec<PlayerDbRow> {
        self.db.rows_sorted()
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

    pub fn set_max_backups(&mut self, max_backups: usize) {
        self.db.set_max_backups(max_backups);
        self.max_backups.store(max_backups, Ordering::Release);
    }

    pub fn max_backups(&self) -> usize {
        self.db.max_backups()
    }

    pub fn migrate_legacy_uids(&mut self) -> Result<usize, PlayersDbError> {
        self.db.migrate_legacy_uids()
    }

    pub fn migrate_legacy(&mut self) -> Result<MigrationReport, PlayersDbError> {
        self.db.migrate_legacy()
    }

    pub fn mirror(&self) -> &SqlitePlayersDb {
        &self.db
    }

    pub fn metrics(&self) -> AsyncDbMetrics {
        self.counters.snapshot()
    }

    fn sticky_error(&self) -> Option<SqliteStorageError> {
        self.last_error
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// Encodes the dirty mirror into a SQLite 3 file image and enqueues it onto the background writer.
    pub fn submit_if_dirty(&mut self) -> Result<bool, SqliteStorageError> {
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
        if let Err(err) = self.db.encode_sqlite_into(&mut buf) {
            self.encode_scratch = buf;
            return Err(err);
        }

        let tx = self.tx.as_ref().ok_or_else(|| {
            SqliteStorageError::Io("async sqlite players-db writer channel is closed".to_string())
        })?;
        tx.send(SqliteWriteCmd::WriteSnapshot(buf)).map_err(|_| {
            SqliteStorageError::Io(
                "async sqlite players-db writer thread exited unexpectedly".to_string(),
            )
        })?;

        self.db.change_counter = self.db.change_counter.saturating_add(1).max(1);
        self.db.clear_dirty();
        self.db.is_fresh_db = false;
        self.counters
            .submitted_snapshots
            .fetch_add(1, Ordering::Relaxed);
        Ok(true)
    }

    /// Submits any dirty mutations and blocks until all previously queued writes complete on disk.
    pub fn flush_blocking(&mut self) -> Result<(), SqliteStorageError> {
        let _ = self.submit_if_dirty()?;
        let (ack_tx, ack_rx) = mpsc::sync_channel(1);
        let tx = self.tx.as_ref().ok_or_else(|| {
            SqliteStorageError::Io("async sqlite players-db writer channel is closed".to_string())
        })?;
        tx.send(SqliteWriteCmd::FlushBarrier(ack_tx)).map_err(|_| {
            SqliteStorageError::Io(
                "async sqlite players-db writer thread exited unexpectedly".to_string(),
            )
        })?;
        ack_rx.recv().map_err(|_| {
            SqliteStorageError::Io("async sqlite players-db writer dropped flush ack".to_string())
        })??;
        if let Some(err) = self.sticky_error() {
            return Err(err);
        }
        Ok(())
    }

    /// Submits any remaining dirty state, flushes all queued snapshots on disk, and joins the writer thread.
    pub fn shutdown_and_flush(mut self) -> Result<(), SqliteStorageError> {
        self.finish_shutdown()
    }

    fn finish_shutdown(&mut self) -> Result<(), SqliteStorageError> {
        let submit_res = if self.tx.is_some() {
            self.submit_if_dirty().map(|_| ())
        } else {
            Ok(())
        };

        let ack_rx = if let Some(tx) = self.tx.take() {
            let (ack_tx, ack_rx) = mpsc::sync_channel(1);
            if tx.send(SqliteWriteCmd::Shutdown(ack_tx)).is_ok() {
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
                Err(_) => Err(SqliteStorageError::Io(
                    "async sqlite players-db writer dropped shutdown ack".to_string(),
                )),
            },
            None => Ok(()),
        };

        let join_res = if let Some(handle) = self.worker.take() {
            handle.join().map_err(|_| {
                SqliteStorageError::Io("async sqlite players-db writer thread panicked".to_string())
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

impl Drop for AsyncSqlitePlayersDb {
    fn drop(&mut self) {
        let _ = self.finish_shutdown();
    }
}

impl PlayersDbBackend for AsyncSqlitePlayersDb {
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

fn run_sqlite_writer_loop(
    path: &Path,
    rx: mpsc::Receiver<SqliteWriteCmd>,
    recycle_tx: mpsc::SyncSender<Vec<u8>>,
    counters: &AsyncSqliteCounters,
    max_backups: &AtomicUsize,
    last_error: &Mutex<Option<SqliteStorageError>>,
) {
    let flush_pending = |pending: &mut Option<Vec<u8>>| -> Result<(), SqliteStorageError> {
        let Some(mut bytes) = pending.take() else {
            return Ok(());
        };
        let res = write_atomic_bytes_with_backups(path, &bytes, max_backups.load(Ordering::Acquire))
            .map_err(SqliteStorageError::Io);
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

    let current_sticky_or_ok = || -> Result<(), SqliteStorageError> {
        match last_error.lock().unwrap_or_else(|e| e.into_inner()).clone() {
            Some(err) => Err(err),
            None => Ok(()),
        }
    };

    while let Ok(first) = rx.recv() {
        let mut pending: Option<Vec<u8>> = None;
        let mut shutdown_ack: Option<mpsc::SyncSender<Result<(), SqliteStorageError>>> = None;

        let mut handle_cmd = |cmd: SqliteWriteCmd| -> bool {
            match cmd {
                SqliteWriteCmd::WriteSnapshot(bytes) => {
                    if let Some(mut stale) = pending.replace(bytes) {
                        stale.clear();
                        let _ = recycle_tx.try_send(stale);
                        counters.coalesced_snapshots.fetch_add(1, Ordering::Relaxed);
                    }
                    false
                }
                SqliteWriteCmd::FlushBarrier(ack) => {
                    let res = if pending.is_some() {
                        flush_pending(&mut pending)
                    } else {
                        current_sticky_or_ok()
                    };
                    let _ = ack.send(res);
                    false
                }
                SqliteWriteCmd::Shutdown(ack) => {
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

// ============================================================================
// Pure-Rust SQLite 3 Binary File Format Implementation (Reader & Writer)
// ============================================================================

#[derive(Debug, Clone, PartialEq)]
enum SqliteValue<'a> {
    Null,
    Integer(i64),
    #[allow(dead_code)]
    Float(f64),
    Blob(&'a [u8]),
    Text(&'a str),
}

#[derive(Debug, Clone, PartialEq)]
enum OwnedSqliteValue {
    Null,
    Integer(i64),
    #[allow(dead_code)]
    Float(f64),
    Blob(Vec<u8>),
    Text(String),
}

#[inline]
fn varint_len(v: u64) -> usize {
    if v < (1u64 << 7) {
        1
    } else if v < (1u64 << 14) {
        2
    } else if v < (1u64 << 21) {
        3
    } else if v < (1u64 << 28) {
        4
    } else if v < (1u64 << 35) {
        5
    } else if v < (1u64 << 42) {
        6
    } else if v < (1u64 << 49) {
        7
    } else if v < (1u64 << 56) {
        8
    } else {
        9
    }
}

fn encode_varint(v: u64, out: &mut Vec<u8>) {
    if v <= 0x7F {
        out.push(v as u8);
        return;
    }
    if v >= (1u64 << 56) {
        let mut buf = [0u8; 9];
        buf[8] = (v & 0xFF) as u8;
        let mut rem = v >> 8;
        for i in (0..8).rev() {
            buf[i] = ((rem & 0x7F) as u8) | 0x80;
            rem >>= 7;
        }
        out.extend_from_slice(&buf);
        return;
    }
    let n = varint_len(v);
    let mut buf = [0u8; 8];
    let mut rem = v;
    for i in (0..n).rev() {
        let mut b = (rem & 0x7F) as u8;
        if i + 1 < n {
            b |= 0x80;
        }
        buf[i] = b;
        rem >>= 7;
    }
    out.extend_from_slice(&buf[..n]);
}

fn decode_varint(bytes: &[u8], pos: &mut usize) -> Result<u64, SqliteStorageError> {
    let mut acc = 0u64;
    for i in 0..9 {
        let b = *bytes.get(*pos).ok_or(SqliteStorageError::CorruptRecord {
            offset: *pos,
            reason: "truncated SQLite varint",
        })?;
        *pos += 1;
        if i == 8 {
            acc = (acc << 8) | u64::from(b);
            return Ok(acc);
        }
        acc = (acc << 7) | u64::from(b & 0x7F);
        if (b & 0x80) == 0 {
            return Ok(acc);
        }
    }
    Ok(acc)
}

fn serial_type_for(val: &SqliteValue<'_>) -> u64 {
    match val {
        SqliteValue::Null => 0,
        SqliteValue::Integer(0) => 8,
        SqliteValue::Integer(1) => 9,
        SqliteValue::Integer(v) => {
            if (-128..=127).contains(v) {
                1
            } else if (-32768..=32767).contains(v) {
                2
            } else if (-(1 << 23)..=(1 << 23) - 1).contains(v) {
                3
            } else if i32::try_from(*v).is_ok() {
                4
            } else if (-(1i64 << 47)..=(1i64 << 47) - 1).contains(v) {
                5
            } else {
                6
            }
        }
        SqliteValue::Float(_) => 7,
        SqliteValue::Blob(b) => 12 + (b.len() as u64) * 2,
        SqliteValue::Text(s) => 13 + (s.len() as u64) * 2,
    }
}

fn encode_record(values: &[SqliteValue<'_>]) -> Vec<u8> {
    let mut serials = Vec::with_capacity(values.len());
    let mut types_len = 0usize;
    let mut body_len = 0usize;
    for v in values {
        let st = serial_type_for(v);
        serials.push(st);
        types_len += varint_len(st);
        body_len += match st {
            0 | 8 | 9 => 0,
            1 => 1,
            2 => 2,
            3 => 3,
            4 => 4,
            5 => 6,
            6 | 7 => 8,
            n if n >= 12 => ((n - 12) / 2) as usize,
            _ => 0,
        };
    }
    let mut hs_varint_len = varint_len((types_len + 1) as u64);
    while varint_len((types_len + hs_varint_len) as u64) != hs_varint_len {
        hs_varint_len += 1;
    }
    let header_size = types_len + hs_varint_len;
    let mut out = Vec::with_capacity(header_size + body_len);
    encode_varint(header_size as u64, &mut out);
    for st in &serials {
        encode_varint(*st, &mut out);
    }
    for (v, &st) in values.iter().zip(&serials) {
        match (v, st) {
            (SqliteValue::Null, 0) | (SqliteValue::Integer(0), 8) | (SqliteValue::Integer(1), 9) => {}
            (SqliteValue::Integer(n), 1) => out.push((*n as i8) as u8),
            (SqliteValue::Integer(n), 2) => out.extend_from_slice(&(*n as i16).to_be_bytes()),
            (SqliteValue::Integer(n), 3) => {
                let b = n.to_be_bytes();
                out.extend_from_slice(&b[5..8]);
            }
            (SqliteValue::Integer(n), 4) => out.extend_from_slice(&(*n as i32).to_be_bytes()),
            (SqliteValue::Integer(n), 5) => {
                let b = n.to_be_bytes();
                out.extend_from_slice(&b[2..8]);
            }
            (SqliteValue::Integer(n), 6) => out.extend_from_slice(&n.to_be_bytes()),
            (SqliteValue::Float(x), 7) => out.extend_from_slice(&x.to_be_bytes()),
            (SqliteValue::Blob(bytes), _) => out.extend_from_slice(bytes),
            (SqliteValue::Text(s), _) => out.extend_from_slice(s.as_bytes()),
            _ => unreachable!("serial type matches value variant"),
        }
    }
    out
}

fn decode_record(
    payload: &[u8],
    text_encoding: u32,
) -> Result<Vec<OwnedSqliteValue>, SqliteStorageError> {
    let mut hdr_pos = 0usize;
    let header_size_u64 = decode_varint(payload, &mut hdr_pos)?;
    let header_size = usize::try_from(header_size_u64).map_err(|_| {
        SqliteStorageError::CorruptRecord {
            offset: 0,
            reason: "record header size overflow",
        }
    })?;
    if header_size < hdr_pos || header_size > payload.len() {
        return Err(SqliteStorageError::CorruptRecord {
            offset: 0,
            reason: "record header size out of payload bounds",
        });
    }

    let mut serial_types = Vec::new();
    while hdr_pos < header_size {
        if serial_types.len() >= 1024 {
            return Err(SqliteStorageError::CorruptRecord {
                offset: hdr_pos,
                reason: "too many columns in record",
            });
        }
        serial_types.push(decode_varint(payload, &mut hdr_pos)?);
    }
    if hdr_pos != header_size {
        return Err(SqliteStorageError::CorruptRecord {
            offset: hdr_pos,
            reason: "record header varint overran header_size",
        });
    }

    let mut body_pos = header_size;
    let mut values = Vec::with_capacity(serial_types.len());
    for st in serial_types {
        let val = match st {
            0 => OwnedSqliteValue::Null,
            1 => {
                let b = *payload.get(body_pos).ok_or(SqliteStorageError::CorruptRecord {
                    offset: body_pos,
                    reason: "truncated i8 column",
                })?;
                body_pos += 1;
                OwnedSqliteValue::Integer(i64::from(b as i8))
            }
            2 => {
                let s = payload
                    .get(body_pos..body_pos + 2)
                    .ok_or(SqliteStorageError::CorruptRecord {
                        offset: body_pos,
                        reason: "truncated i16 column",
                    })?;
                body_pos += 2;
                OwnedSqliteValue::Integer(i64::from(i16::from_be_bytes([s[0], s[1]])))
            }
            3 => {
                let s = payload
                    .get(body_pos..body_pos + 3)
                    .ok_or(SqliteStorageError::CorruptRecord {
                        offset: body_pos,
                        reason: "truncated i24 column",
                    })?;
                body_pos += 3;
                let sign = if (s[0] & 0x80) != 0 { 0xFFu8 } else { 0x00u8 };
                let v = i32::from_be_bytes([sign, s[0], s[1], s[2]]);
                OwnedSqliteValue::Integer(i64::from(v))
            }
            4 => {
                let s: [u8; 4] = payload
                    .get(body_pos..body_pos + 4)
                    .and_then(|x| x.try_into().ok())
                    .ok_or(SqliteStorageError::CorruptRecord {
                        offset: body_pos,
                        reason: "truncated i32 column",
                    })?;
                body_pos += 4;
                OwnedSqliteValue::Integer(i64::from(i32::from_be_bytes(s)))
            }
            5 => {
                let s = payload
                    .get(body_pos..body_pos + 6)
                    .ok_or(SqliteStorageError::CorruptRecord {
                        offset: body_pos,
                        reason: "truncated i48 column",
                    })?;
                body_pos += 6;
                let sign = if (s[0] & 0x80) != 0 { 0xFFu8 } else { 0x00u8 };
                let v = i64::from_be_bytes([sign, sign, s[0], s[1], s[2], s[3], s[4], s[5]]);
                OwnedSqliteValue::Integer(v)
            }
            6 => {
                let s: [u8; 8] = payload
                    .get(body_pos..body_pos + 8)
                    .and_then(|x| x.try_into().ok())
                    .ok_or(SqliteStorageError::CorruptRecord {
                        offset: body_pos,
                        reason: "truncated i64 column",
                    })?;
                body_pos += 8;
                OwnedSqliteValue::Integer(i64::from_be_bytes(s))
            }
            7 => {
                let s: [u8; 8] = payload
                    .get(body_pos..body_pos + 8)
                    .and_then(|x| x.try_into().ok())
                    .ok_or(SqliteStorageError::CorruptRecord {
                        offset: body_pos,
                        reason: "truncated f64 column",
                    })?;
                body_pos += 8;
                OwnedSqliteValue::Float(f64::from_be_bytes(s))
            }
            8 => OwnedSqliteValue::Integer(0),
            9 => OwnedSqliteValue::Integer(1),
            10 | 11 => {
                return Err(SqliteStorageError::CorruptRecord {
                    offset: body_pos,
                    reason: "reserved internal SQLite serial type 10/11",
                });
            }
            n if n >= 12 && (n & 1) == 0 => {
                let len = usize::try_from((n - 12) / 2).map_err(|_| {
                    SqliteStorageError::CorruptRecord {
                        offset: body_pos,
                        reason: "blob length overflow",
                    }
                })?;
                if len > MAX_CHARACTER_BLOB_BYTES {
                    return Err(SqliteStorageError::Db(PlayersDbError::BlobTooLarge {
                        len,
                        max: MAX_CHARACTER_BLOB_BYTES,
                    }));
                }
                let slice = payload
                    .get(body_pos..body_pos.saturating_add(len))
                    .ok_or(SqliteStorageError::CorruptRecord {
                        offset: body_pos,
                        reason: "truncated BLOB column",
                    })?;
                body_pos += len;
                OwnedSqliteValue::Blob(slice.to_vec())
            }
            n => {
                let len = usize::try_from((n - 13) / 2).map_err(|_| {
                    SqliteStorageError::CorruptRecord {
                        offset: body_pos,
                        reason: "text length overflow",
                    }
                })?;
                if len > MAX_CHARACTER_BLOB_BYTES {
                    return Err(SqliteStorageError::CorruptRecord {
                        offset: body_pos,
                        reason: "text column exceeds size ceiling",
                    });
                }
                let slice = payload
                    .get(body_pos..body_pos.saturating_add(len))
                    .ok_or(SqliteStorageError::CorruptRecord {
                        offset: body_pos,
                        reason: "truncated TEXT column",
                    })?;
                body_pos += len;
                let text = decode_sqlite_text(slice, text_encoding, body_pos - len)?;
                OwnedSqliteValue::Text(text)
            }
        };
        values.push(val);
    }

    Ok(values)
}

fn decode_sqlite_text(
    bytes: &[u8],
    text_encoding: u32,
    offset: usize,
) -> Result<String, SqliteStorageError> {
    match text_encoding {
        1 => std::str::from_utf8(bytes)
            .map(str::to_owned)
            .map_err(|_| SqliteStorageError::CorruptRecord {
                offset,
                reason: "invalid UTF-8 TEXT column",
            }),
        2 | 3 => {
            if !bytes.len().is_multiple_of(2) {
                return Err(SqliteStorageError::CorruptRecord {
                    offset,
                    reason: "odd-length UTF-16 TEXT column",
                });
            }
            let units: Vec<u16> = bytes
                .as_chunks::<2>()
                .0
                .iter()
                .map(|c| {
                    if text_encoding == 2 {
                        u16::from_le_bytes(*c)
                    } else {
                        u16::from_be_bytes(*c)
                    }
                })
                .collect();
            String::from_utf16(&units).map_err(|_| SqliteStorageError::CorruptRecord {
                offset,
                reason: "invalid UTF-16 TEXT column",
            })
        }
        _ => Err(SqliteStorageError::InvalidHeader {
            reason: "unsupported SQLite text encoding",
        }),
    }
}

#[derive(Debug, Clone)]
struct TableColumnDef {
    name: String,
    index: usize,
    is_integer_type: bool,
    is_integer_primary_key: bool,
}

fn parse_create_table_columns(ddl: &str) -> Result<Vec<TableColumnDef>, SqliteStorageError> {
    let open = ddl.find('(').ok_or(SqliteStorageError::CorruptRecord {
        offset: 0,
        reason: "CREATE TABLE DDL missing opening '('",
    })?;
    let close = ddl.rfind(')').ok_or(SqliteStorageError::CorruptRecord {
        offset: 0,
        reason: "CREATE TABLE DDL missing closing ')'",
    })?;
    if close <= open {
        return Err(SqliteStorageError::CorruptRecord {
            offset: 0,
            reason: "malformed CREATE TABLE column list",
        });
    }

    let inner = &ddl[open + 1..close];
    let parts = split_sql_top_level_commas(inner);

    let mut cols: Vec<TableColumnDef> = Vec::new();
    let mut table_pk_col: Option<String> = None;

    for part in parts {
        if part.is_empty() {
            continue;
        }
        let tokens = tokenize_sql_clause(part);
        if tokens.is_empty() {
            continue;
        }
        let first_upper = tokens[0].to_ascii_uppercase();
        if matches!(
            first_upper.as_str(),
            "PRIMARY" | "UNIQUE" | "CHECK" | "FOREIGN" | "CONSTRAINT"
        ) {
            if let Some(pk_name) = extract_table_level_single_pk_column(part, &tokens) {
                table_pk_col = Some(pk_name);
            }
            continue;
        }
        let name = unquote_sql_ident(&tokens[0]);
        let type_is_integer = tokens
            .get(1)
            .is_some_and(|t| t.eq_ignore_ascii_case("INTEGER"));
        let has_primary_key = tokens
            .windows(2)
            .any(|w| w[0].eq_ignore_ascii_case("PRIMARY") && w[1].eq_ignore_ascii_case("KEY"));
        let index = cols.len();
        cols.push(TableColumnDef {
            name,
            index,
            is_integer_type: type_is_integer,
            is_integer_primary_key: type_is_integer && has_primary_key,
        });
    }

    if let Some(pk_name) = table_pk_col {
        for col in &mut cols {
            if col.is_integer_type && col.name.eq_ignore_ascii_case(&pk_name) {
                col.is_integer_primary_key = true;
            }
        }
    }

    Ok(cols)
}

fn split_sql_top_level_commas(input: &str) -> Vec<&str> {
    let mut parts = Vec::new();
    let mut start = 0usize;
    let mut paren_depth = 0usize;
    let mut in_quote: Option<u8> = None;
    let bytes = input.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        let b = bytes[i];
        if let Some(q) = in_quote {
            if b == q {
                if q != b']' && bytes.get(i + 1) == Some(&q) {
                    i += 2;
                    continue;
                }
                in_quote = None;
            }
        } else {
            match b {
                b'\'' | b'"' | b'`' => in_quote = Some(b),
                b'[' => in_quote = Some(b']'),
                b'(' => paren_depth += 1,
                b')' => paren_depth = paren_depth.saturating_sub(1),
                b',' if paren_depth == 0 => {
                    parts.push(input[start..i].trim());
                    start = i + 1;
                }
                _ => {}
            }
        }
        i += 1;
    }
    let tail = input[start..].trim();
    if !tail.is_empty() {
        parts.push(tail);
    }
    parts
}

fn extract_table_level_single_pk_column(part: &str, tokens: &[String]) -> Option<String> {
    let is_primary_key_constraint = match tokens {
        [a, b, ..] if a.eq_ignore_ascii_case("PRIMARY") && b.eq_ignore_ascii_case("KEY") => true,
        [a, _, b, c, ..]
            if a.eq_ignore_ascii_case("CONSTRAINT")
                && b.eq_ignore_ascii_case("PRIMARY")
                && c.eq_ignore_ascii_case("KEY") =>
        {
            true
        }
        _ => false,
    };
    if !is_primary_key_constraint {
        return None;
    }
    let open = part.find('(')?;
    let close = part[open + 1..].find(')')? + open + 1;
    let pk_inner = &part[open + 1..close];
    let pk_cols = split_sql_top_level_commas(pk_inner);
    if pk_cols.len() != 1 {
        return None;
    }
    let pk_tokens = tokenize_sql_clause(pk_cols[0]);
    pk_tokens.first().map(|tok| unquote_sql_ident(tok))
}

fn tokenize_sql_clause(clause: &str) -> Vec<String> {
    let mut out = Vec::new();
    let bytes = clause.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i].is_ascii_whitespace() {
            i += 1;
            continue;
        }
        if matches!(bytes[i], b'"' | b'`' | b'\'' | b'[') {
            let end_char = if bytes[i] == b'[' { b']' } else { bytes[i] };
            let start = i;
            i += 1;
            while i < bytes.len() {
                if bytes[i] == end_char {
                    if end_char != b']' && bytes.get(i + 1) == Some(&end_char) {
                        i += 2;
                        continue;
                    }
                    i += 1;
                    break;
                }
                i += 1;
            }
            out.push(clause[start..i].to_string());
        } else if bytes[i] == b'(' {
            let mut depth = 1usize;
            i += 1;
            while i < bytes.len() && depth > 0 {
                if bytes[i] == b'(' {
                    depth += 1;
                } else if bytes[i] == b')' {
                    depth -= 1;
                }
                i += 1;
            }
        } else {
            let start = i;
            while i < bytes.len()
                && !bytes[i].is_ascii_whitespace()
                && !matches!(bytes[i], b'(' | b')' | b',' | b';')
            {
                i += 1;
            }
            if i > start {
                out.push(clause[start..i].to_string());
            } else {
                i += 1;
            }
        }
    }
    out
}

fn unquote_sql_ident(raw: &str) -> String {
    let bytes = raw.as_bytes();
    if bytes.len() >= 2 {
        match (bytes[0], bytes[bytes.len() - 1]) {
            (b'"', b'"') => return raw[1..raw.len() - 1].replace("\"\"", "\""),
            (b'`', b'`') => return raw[1..raw.len() - 1].replace("``", "`"),
            (b'[', b']') => return raw[1..raw.len() - 1].to_string(),
            _ => {}
        }
    }
    raw.to_string()
}

struct SqliteReader<'a> {
    bytes: &'a [u8],
    page_size: usize,
    usable_size: usize,
    total_pages: u32,
    text_encoding: u32,
    change_counter: u32,
}

impl<'a> SqliteReader<'a> {
    fn new(bytes: &'a [u8]) -> Result<Self, SqliteStorageError> {
        if bytes.len() > MAX_SQLITE_FILE_BYTES {
            return Err(SqliteStorageError::FileTooLarge {
                len: bytes.len(),
                max: MAX_SQLITE_FILE_BYTES,
            });
        }
        if bytes.len() < SQLITE_DB_HEADER_LEN {
            return Err(SqliteStorageError::Truncated {
                len: bytes.len(),
                min: SQLITE_DB_HEADER_LEN,
            });
        }
        if &bytes[0..16] != SQLITE_HEADER_MAGIC {
            return Err(SqliteStorageError::BadMagic);
        }
        let raw_page_size = u16::from_be_bytes([bytes[16], bytes[17]]);
        let page_size = if raw_page_size == 1 {
            65536usize
        } else {
            usize::from(raw_page_size)
        };
        if !(512..=65536).contains(&page_size) || !page_size.is_power_of_two() {
            return Err(SqliteStorageError::InvalidHeader {
                reason: "page size must be a power of 2 in 512..=65536",
            });
        }
        let write_ver = bytes[18];
        let read_ver = bytes[19];
        if !(1..=2).contains(&write_ver) || !(1..=2).contains(&read_ver) {
            return Err(SqliteStorageError::InvalidHeader {
                reason: "unsupported file format read/write version",
            });
        }
        let reserved_space = usize::from(bytes[20]);
        if page_size <= reserved_space || page_size - reserved_space < 480 {
            return Err(SqliteStorageError::InvalidHeader {
                reason: "usable page size must be >= 480 bytes",
            });
        }
        let usable_size = page_size - reserved_space;
        if bytes[21] != 64 || bytes[22] != 32 || bytes[23] != 32 {
            return Err(SqliteStorageError::InvalidHeader {
                reason: "embedded payload fractions must be 64, 32, 32",
            });
        }
        let change_counter = u32::from_be_bytes([bytes[24], bytes[25], bytes[26], bytes[27]]);
        let header_db_pages = u32::from_be_bytes([bytes[28], bytes[29], bytes[30], bytes[31]]);
        let text_encoding = u32::from_be_bytes([bytes[56], bytes[57], bytes[58], bytes[59]]);
        let version_valid_for = u32::from_be_bytes([bytes[92], bytes[93], bytes[94], bytes[95]]);
        if !(1..=3).contains(&text_encoding) {
            return Err(SqliteStorageError::InvalidHeader {
                reason: "text encoding must be 1 (UTF-8), 2 (UTF-16le), or 3 (UTF-16be)",
            });
        }

        if bytes.len() < page_size {
            return Err(SqliteStorageError::Truncated {
                len: bytes.len(),
                min: page_size,
            });
        }
        if !bytes.len().is_multiple_of(page_size) {
            return Err(SqliteStorageError::Truncated {
                len: bytes.len(),
                min: ((bytes.len() / page_size) + 1) * page_size,
            });
        }
        let actual_pages = u32::try_from(bytes.len() / page_size).map_err(|_| {
            SqliteStorageError::InvalidHeader {
                reason: "database page count exceeds u32",
            }
        })?;
        let use_header_pages = header_db_pages != 0 && version_valid_for == change_counter;
        if use_header_pages && header_db_pages > actual_pages {
            return Err(SqliteStorageError::Truncated {
                len: bytes.len(),
                min: (header_db_pages as usize).saturating_mul(page_size),
            });
        }
        let total_pages = if use_header_pages {
            header_db_pages
        } else {
            actual_pages
        };

        Ok(Self {
            bytes,
            page_size,
            usable_size,
            total_pages,
            text_encoding,
            change_counter,
        })
    }

    fn page_slice(&self, page_no: u32) -> Result<&'a [u8], SqliteStorageError> {
        if page_no == 0 || page_no > self.total_pages {
            return Err(SqliteStorageError::InvalidPageNumber {
                page: page_no,
                total_pages: self.total_pages,
            });
        }
        let start = (page_no as usize - 1) * self.page_size;
        let end = start + self.page_size;
        self.bytes
            .get(start..end)
            .ok_or(SqliteStorageError::Truncated {
                len: self.bytes.len(),
                min: end,
            })
    }

    fn read_table_rows(
        &self,
        root_page: u32,
        max_rows: usize,
    ) -> Result<Vec<(i64, Vec<OwnedSqliteValue>)>, SqliteStorageError> {
        let mut visited_pages = FxHashSet::default();
        let mut out = Vec::new();
        self.walk_table_page(root_page, 0, max_rows, &mut visited_pages, &mut out)?;
        Ok(out)
    }

    fn walk_table_page(
        &self,
        page_no: u32,
        depth: usize,
        max_rows: usize,
        visited_pages: &mut FxHashSet<u32>,
        out: &mut Vec<(i64, Vec<OwnedSqliteValue>)>,
    ) -> Result<(), SqliteStorageError> {
        if depth > MAX_SQLITE_BTREE_DEPTH {
            return Err(SqliteStorageError::DepthLimitExceeded {
                max_depth: MAX_SQLITE_BTREE_DEPTH,
            });
        }
        if !visited_pages.insert(page_no) {
            return Err(SqliteStorageError::CycleDetected { page: page_no });
        }

        let page = self.page_slice(page_no)?;
        let hdr_off = if page_no == 1 {
            SQLITE_DB_HEADER_LEN
        } else {
            0
        };
        let page_type = page[hdr_off];
        let cell_count = usize::from(u16::from_be_bytes([page[hdr_off + 3], page[hdr_off + 4]]));

        match page_type {
            PAGE_TYPE_TABLE_LEAF => {
                let ptr_start = hdr_off + 8;
                let ptr_end = ptr_start + cell_count * 2;
                if ptr_end > self.usable_size {
                    return Err(SqliteStorageError::CorruptPage {
                        page: page_no,
                        reason: "leaf cell pointer array exceeds usable page size",
                    });
                }
                for i in 0..cell_count {
                    if out.len() >= max_rows {
                        return Err(SqliteStorageError::TooManyRows {
                            count: out.len() + 1,
                            max: max_rows,
                        });
                    }
                    let ptr_off = ptr_start + i * 2;
                    let cell_off = usize::from(u16::from_be_bytes([page[ptr_off], page[ptr_off + 1]]));
                    if cell_off < ptr_end || cell_off >= self.usable_size {
                        return Err(SqliteStorageError::CorruptPage {
                            page: page_no,
                            reason: "leaf cell offset out of page bounds",
                        });
                    }
                    let (rowid, payload) =
                        self.read_table_leaf_cell(page_no, page, cell_off, visited_pages)?;
                    let values = decode_record(&payload, self.text_encoding)?;
                    out.push((rowid, values));
                }
                Ok(())
            }
            PAGE_TYPE_TABLE_INTERIOR => {
                let ptr_start = hdr_off + 12;
                let ptr_end = ptr_start + cell_count * 2;
                if ptr_end > self.usable_size {
                    return Err(SqliteStorageError::CorruptPage {
                        page: page_no,
                        reason: "interior cell pointer array exceeds usable page size",
                    });
                }
                let right_most = u32::from_be_bytes([
                    page[hdr_off + 8],
                    page[hdr_off + 9],
                    page[hdr_off + 10],
                    page[hdr_off + 11],
                ]);
                for i in 0..cell_count {
                    let ptr_off = ptr_start + i * 2;
                    let cell_off = usize::from(u16::from_be_bytes([page[ptr_off], page[ptr_off + 1]]));
                    if cell_off < ptr_end || cell_off + 4 >= self.usable_size {
                        return Err(SqliteStorageError::CorruptPage {
                            page: page_no,
                            reason: "interior cell offset out of page bounds",
                        });
                    }
                    let left_child = u32::from_be_bytes([
                        page[cell_off],
                        page[cell_off + 1],
                        page[cell_off + 2],
                        page[cell_off + 3],
                    ]);
                    // Validate interior key varint lies within page.
                    let mut kpos = cell_off + 4;
                    let _key = decode_varint(&page[..self.usable_size], &mut kpos)?;
                    self.walk_table_page(left_child, depth + 1, max_rows, visited_pages, out)?;
                }
                self.walk_table_page(right_most, depth + 1, max_rows, visited_pages, out)
            }
            _ => Err(SqliteStorageError::CorruptPage {
                page: page_no,
                reason: "expected table B-tree page (0x05 or 0x0D)",
            }),
        }
    }

    fn read_table_leaf_cell(
        &self,
        page_no: u32,
        page: &[u8],
        cell_off: usize,
        visited_pages: &mut FxHashSet<u32>,
    ) -> Result<(i64, Vec<u8>), SqliteStorageError> {
        let usable = &page[..self.usable_size];
        let mut pos = cell_off;
        let payload_len_u64 = decode_varint(usable, &mut pos)?;
        let rowid_u64 = decode_varint(usable, &mut pos)?;
        let rowid = rowid_u64 as i64;

        let max_record_len = MAX_CHARACTER_BLOB_BYTES.saturating_add(4096);
        let payload_len = usize::try_from(payload_len_u64).map_err(|_| {
            SqliteStorageError::Db(PlayersDbError::BlobTooLarge {
                len: usize::MAX,
                max: MAX_CHARACTER_BLOB_BYTES,
            })
        })?;
        if payload_len > max_record_len {
            return Err(SqliteStorageError::Db(PlayersDbError::BlobTooLarge {
                len: payload_len,
                max: MAX_CHARACTER_BLOB_BYTES,
            }));
        }

        let local_len = table_leaf_local_payload_len(payload_len, self.usable_size);
        let local_end = pos.checked_add(local_len).ok_or(SqliteStorageError::CorruptPage {
            page: page_no,
            reason: "local payload length overflow",
        })?;
        if local_end > self.usable_size {
            return Err(SqliteStorageError::CorruptPage {
                page: page_no,
                reason: "local payload extends past usable page size",
            });
        }

        let mut payload = Vec::with_capacity(payload_len);
        payload.extend_from_slice(&usable[pos..local_end]);

        if local_len < payload_len {
            if local_end + 4 > self.usable_size {
                return Err(SqliteStorageError::CorruptPage {
                    page: page_no,
                    reason: "missing overflow page pointer",
                });
            }
            let mut ovf_page = u32::from_be_bytes([
                usable[local_end],
                usable[local_end + 1],
                usable[local_end + 2],
                usable[local_end + 3],
            ]);
            let chunk_cap = self.usable_size - 4;
            while payload.len() < payload_len {
                if ovf_page == 0 {
                    return Err(SqliteStorageError::CorruptPage {
                        page: page_no,
                        reason: "overflow chain terminated early",
                    });
                }
                if !visited_pages.insert(ovf_page) {
                    return Err(SqliteStorageError::CycleDetected { page: ovf_page });
                }
                let ovf = self.page_slice(ovf_page)?;
                let next_ovf = u32::from_be_bytes([ovf[0], ovf[1], ovf[2], ovf[3]]);
                let remaining = payload_len - payload.len();
                let take = remaining.min(chunk_cap);
                payload.extend_from_slice(&ovf[4..4 + take]);
                ovf_page = next_ovf;
            }
            if ovf_page != 0 {
                return Err(SqliteStorageError::CorruptPage {
                    page: ovf_page,
                    reason: "overflow chain has extra trailing pages",
                });
            }
        }

        Ok((rowid, payload))
    }
}

#[inline]
fn table_leaf_local_payload_len(payload_len: usize, usable_size: usize) -> usize {
    let x = usable_size - 35;
    if payload_len <= x {
        return payload_len;
    }
    let m = ((usable_size - 12) * 32 / 255) - 23;
    let k = m + ((payload_len - m) % (usable_size - 4));
    if k <= x { k } else { m }
}

#[inline]
fn index_local_payload_len(payload_len: usize, usable_size: usize) -> usize {
    let x = ((usable_size - 12) * 64 / 255) - 23;
    if payload_len <= x {
        return payload_len;
    }
    let m = ((usable_size - 12) * 32 / 255) - 23;
    let k = m + ((payload_len - m) % (usable_size - 4));
    if k <= x { k } else { m }
}

fn read_sqlite_players_db(bytes: &[u8]) -> Result<SqlitePlayersSnapshot, SqliteStorageError> {
    let reader = SqliteReader::new(bytes)?;
    let master_rows = reader.read_table_rows(1, 1024)?;

    let mut db_versions_entry: Option<(u32, String)> = None;
    let mut players_entry: Option<(u32, String)> = None;

    for (_rowid, cols) in master_rows {
        if cols.len() < 5 {
            continue;
        }
        let OwnedSqliteValue::Text(obj_type) = &cols[0] else {
            continue;
        };
        if !obj_type.eq_ignore_ascii_case("table") {
            continue;
        }
        let OwnedSqliteValue::Text(name) = &cols[1] else {
            continue;
        };
        let OwnedSqliteValue::Integer(root_i64) = cols[3] else {
            continue;
        };
        let root_page = u32::try_from(root_i64).map_err(|_| SqliteStorageError::CorruptRecord {
            offset: 0,
            reason: "invalid sqlite_master rootpage",
        })?;
        let OwnedSqliteValue::Text(ddl) = &cols[4] else {
            continue;
        };
        if name.eq_ignore_ascii_case("DB_Versions") {
            db_versions_entry = Some((root_page, ddl.clone()));
        } else if name.eq_ignore_ascii_case("Players") {
            players_entry = Some((root_page, ddl.clone()));
        }
    }

    let (players_root, players_ddl) =
        players_entry.ok_or(SqliteStorageError::MissingTable { name: "Players" })?;

    // Read DB_Versions (optional default (1, 0) if table absent/empty).
    let mut db_version = (DB_VERSION_ID, DB_VERSION_STRUCTURE);
    if let Some((ver_root, ver_ddl)) = db_versions_entry {
        let ver_cols = parse_create_table_columns(&ver_ddl)?;
        let id_col = ver_cols.iter().find(|c| c.name.eq_ignore_ascii_case("Id"));
        let struct_col = ver_cols
            .iter()
            .find(|c| c.name.eq_ignore_ascii_case("Structure"));
        let ver_rows = reader.read_table_rows(ver_root, 128)?;
        if let Some((rowid, cols)) = ver_rows.last() {
            let ver_id = match id_col {
                Some(col) if col.is_integer_primary_key => {
                    match cols.get(col.index) {
                        Some(OwnedSqliteValue::Integer(v)) => *v,
                        _ => *rowid,
                    }
                }
                Some(col) => match cols.get(col.index) {
                    Some(OwnedSqliteValue::Integer(v)) => *v,
                    _ => *rowid,
                },
                None => *rowid,
            };
            let ver_struct = match struct_col.and_then(|c| cols.get(c.index)) {
                Some(OwnedSqliteValue::Integer(v)) => *v,
                _ => i64::from(DB_VERSION_STRUCTURE),
            };
            db_version = (
                i32::try_from(ver_id).unwrap_or(DB_VERSION_ID),
                i32::try_from(ver_struct).unwrap_or(DB_VERSION_STRUCTURE),
            );
        }
    }

    // Discover Players schema column positions by name.
    let player_cols = parse_create_table_columns(&players_ddl)?;
    let id_col = player_cols
        .iter()
        .find(|c| c.name.eq_ignore_ascii_case("Id"))
        .ok_or(SqliteStorageError::MissingColumn {
            table: "Players",
            column: "Id",
        })?;
    let alive_col = player_cols
        .iter()
        .find(|c| c.name.eq_ignore_ascii_case("Alive"))
        .ok_or(SqliteStorageError::MissingColumn {
            table: "Players",
            column: "Alive",
        })?;
    let uid_col = player_cols
        .iter()
        .find(|c| c.name.eq_ignore_ascii_case("UID"))
        .ok_or(SqliteStorageError::MissingColumn {
            table: "Players",
            column: "UID",
        })?;
    let data_col = player_cols
        .iter()
        .find(|c| c.name.eq_ignore_ascii_case("Data"))
        .ok_or(SqliteStorageError::MissingColumn {
            table: "Players",
            column: "Data",
        })?;

    let raw_rows = reader.read_table_rows(players_root, MAX_SQLITE_ROWS)?;
    let mut rows = Vec::with_capacity(raw_rows.len());
    for (rowid, cols) in raw_rows {
        let id = if id_col.is_integer_primary_key {
            match cols.get(id_col.index) {
                Some(OwnedSqliteValue::Integer(v)) => *v,
                Some(OwnedSqliteValue::Null) | None => rowid,
                _ => {
                    return Err(SqliteStorageError::CorruptRecord {
                        offset: 0,
                        reason: "Players.Id column is not integer or NULL",
                    });
                }
            }
        } else {
            match cols.get(id_col.index) {
                Some(OwnedSqliteValue::Integer(v)) => *v,
                _ => {
                    return Err(SqliteStorageError::CorruptRecord {
                        offset: 0,
                        reason: "Players.Id column missing integer value",
                    });
                }
            }
        };

        let alive = match cols.get(alive_col.index) {
            Some(OwnedSqliteValue::Integer(v)) => *v != 0,
            _ => {
                return Err(SqliteStorageError::CorruptRecord {
                    offset: 0,
                    reason: "Players.Alive column is not integer",
                });
            }
        };

        let uid = match cols.get(uid_col.index) {
            Some(OwnedSqliteValue::Text(s)) => s.clone(),
            _ => {
                return Err(SqliteStorageError::CorruptRecord {
                    offset: 0,
                    reason: "Players.UID column is not TEXT",
                });
            }
        };

        let data = match cols.get(data_col.index) {
            Some(OwnedSqliteValue::Null) | None => None,
            Some(OwnedSqliteValue::Blob(b)) => Some(b.clone()),
            Some(OwnedSqliteValue::Text(s)) => Some(s.as_bytes().to_vec()),
            _ => {
                return Err(SqliteStorageError::CorruptRecord {
                    offset: 0,
                    reason: "Players.Data column is not BLOB or NULL",
                });
            }
        };

        rows.push(PlayerDbRow {
            id,
            alive,
            uid,
            data,
        });
    }

    Ok(SqlitePlayersSnapshot {
        db_version,
        change_counter: reader.change_counter,
        rows,
    })
}

fn canonical_master_ddl(stmt: &str) -> String {
    stmt.trim()
        .trim_end_matches(';')
        .trim()
        .replacen("CREATE TABLE IF NOT EXISTS ", "CREATE TABLE ", 1)
}

struct SqlitePageAllocator {
    pages: Vec<[u8; SQLITE_PAGE_SIZE]>,
    max_pages: usize,
}

impl SqlitePageAllocator {
    fn new(max_pages: usize) -> Self {
        // Reserve Page 1 for DB header + sqlite_master.
        Self {
            pages: vec![[0u8; SQLITE_PAGE_SIZE]],
            max_pages: max_pages.max(1),
        }
    }

    fn alloc_page(&mut self) -> Result<u32, SqliteStorageError> {
        if self.pages.len() >= self.max_pages {
            return Err(SqliteStorageError::FileTooLarge {
                len: self.pages.len().saturating_add(1).saturating_mul(SQLITE_PAGE_SIZE),
                max: self.max_pages.saturating_mul(SQLITE_PAGE_SIZE),
            });
        }
        self.pages.push([0u8; SQLITE_PAGE_SIZE]);
        Ok(self.pages.len() as u32)
    }

    fn page_mut(&mut self, page_no: u32) -> &mut [u8; SQLITE_PAGE_SIZE] {
        &mut self.pages[(page_no as usize) - 1]
    }

    fn alloc_overflow_chain(&mut self, overflow_bytes: &[u8]) -> Result<u32, SqliteStorageError> {
        let chunk_cap = SQLITE_PAGE_SIZE - 4;
        let num_pages = overflow_bytes.len().div_ceil(chunk_cap);
        let mut page_nums = Vec::with_capacity(num_pages);
        for _ in 0..num_pages {
            page_nums.push(self.alloc_page()?);
        }
        for (idx, &pno) in page_nums.iter().enumerate() {
            let next_pno = page_nums.get(idx + 1).copied().unwrap_or(0);
            let start = idx * chunk_cap;
            let end = (start + chunk_cap).min(overflow_bytes.len());
            let page = self.page_mut(pno);
            page[0..4].copy_from_slice(&next_pno.to_be_bytes());
            page[4..4 + (end - start)].copy_from_slice(&overflow_bytes[start..end]);
        }
        Ok(page_nums[0])
    }

    fn write_btree_page(
        &mut self,
        page_no: u32,
        page_type: u8,
        cells: &[Vec<u8>],
        right_most: Option<u32>,
    ) {
        let hdr_off = if page_no == 1 {
            SQLITE_DB_HEADER_LEN
        } else {
            0
        };
        let is_interior = right_most.is_some();
        let page_hdr_len = if is_interior { 12 } else { 8 };
        let ptr_start = hdr_off + page_hdr_len;
        let ptr_end = ptr_start + cells.len() * 2;

        let page = self.page_mut(page_no);
        let mut cursor = SQLITE_PAGE_SIZE;
        for (idx, cell) in cells.iter().enumerate() {
            cursor -= cell.len();
            debug_assert!(cursor >= ptr_end, "cell area overlaps pointer array");
            page[cursor..cursor + cell.len()].copy_from_slice(cell);
            let ptr_off = ptr_start + idx * 2;
            page[ptr_off..ptr_off + 2].copy_from_slice(&(cursor as u16).to_be_bytes());
        }

        page[hdr_off] = page_type;
        page[hdr_off + 1..hdr_off + 3].copy_from_slice(&0u16.to_be_bytes());
        page[hdr_off + 3..hdr_off + 5].copy_from_slice(&(cells.len() as u16).to_be_bytes());
        let content_start_u16 = if cursor == 65536 { 0u16 } else { cursor as u16 };
        page[hdr_off + 5..hdr_off + 7].copy_from_slice(&content_start_u16.to_be_bytes());
        page[hdr_off + 7] = 0;
        if let Some(rm) = right_most {
            page[hdr_off + 8..hdr_off + 12].copy_from_slice(&rm.to_be_bytes());
        }
    }

    fn encode_table_leaf_cell(
        &mut self,
        rowid: i64,
        payload: &[u8],
    ) -> Result<Vec<u8>, SqliteStorageError> {
        let p = payload.len();
        let local_len = table_leaf_local_payload_len(p, SQLITE_PAGE_SIZE);
        let first_ovf = if local_len < p {
            Some(self.alloc_overflow_chain(&payload[local_len..])?)
        } else {
            None
        };
        let mut cell = Vec::with_capacity(18 + local_len + 4);
        encode_varint(p as u64, &mut cell);
        encode_varint(rowid as u64, &mut cell);
        cell.extend_from_slice(&payload[..local_len]);
        if let Some(ovf) = first_ovf {
            cell.extend_from_slice(&ovf.to_be_bytes());
        }
        Ok(cell)
    }

    fn encode_index_cell_body(&mut self, payload: &[u8]) -> Result<Vec<u8>, SqliteStorageError> {
        let p = payload.len();
        let local_len = index_local_payload_len(p, SQLITE_PAGE_SIZE);
        let first_ovf = if local_len < p {
            Some(self.alloc_overflow_chain(&payload[local_len..])?)
        } else {
            None
        };
        let mut body = Vec::with_capacity(9 + local_len + 4);
        encode_varint(p as u64, &mut body);
        body.extend_from_slice(&payload[..local_len]);
        if let Some(ovf) = first_ovf {
            body.extend_from_slice(&ovf.to_be_bytes());
        }
        Ok(body)
    }

    /// Builds a table B-tree (`0x0D` leaves + `0x05` interiors) for `(rowid, payload)` sorted ascending by `rowid`.
    fn build_table_btree(&mut self, rows: &[(i64, Vec<u8>)]) -> Result<u32, SqliteStorageError> {
        if rows.is_empty() {
            let root = self.alloc_page()?;
            self.write_btree_page(root, PAGE_TYPE_TABLE_LEAF, &[], None);
            return Ok(root);
        }

        let leaf_avail = SQLITE_PAGE_SIZE - 8;
        let mut level: Vec<(u32, i64)> = Vec::new();
        let mut cur_cells: Vec<Vec<u8>> = Vec::new();
        let mut cur_used = 0usize;
        let mut cur_max_rowid = 0i64;

        for (rowid, payload) in rows {
            let cell = self.encode_table_leaf_cell(*rowid, payload)?;
            let need = 2 + cell.len();
            if !cur_cells.is_empty() && cur_used + need > leaf_avail {
                let pno = self.alloc_page()?;
                self.write_btree_page(pno, PAGE_TYPE_TABLE_LEAF, &cur_cells, None);
                level.push((pno, cur_max_rowid));
                cur_cells.clear();
                cur_used = 0;
            }
            cur_used += need;
            cur_max_rowid = *rowid;
            cur_cells.push(cell);
        }
        if !cur_cells.is_empty() {
            let pno = self.alloc_page()?;
            self.write_btree_page(pno, PAGE_TYPE_TABLE_LEAF, &cur_cells, None);
            level.push((pno, cur_max_rowid));
        }

        let int_avail = SQLITE_PAGE_SIZE - 12;
        while level.len() > 1 {
            // Partition `level` into groups of >= 2 children that each fit on one 0x05 interior page.
            let mut groups: Vec<Vec<(u32, i64)>> = Vec::new();
            let mut cur_group: Vec<(u32, i64)> = Vec::new();
            let mut cur_bytes = 0usize;

            for item in level {
                if cur_group.is_empty() {
                    cur_group.push(item);
                    cur_bytes = 0;
                } else {
                    // Adding `item` turns the previous last element into an interior cell.
                    let prev_rowid = cur_group.last().expect("non-empty").1;
                    let cell_cost = 2 + 4 + varint_len(prev_rowid as u64);
                    if cur_bytes + cell_cost > int_avail {
                        groups.push(std::mem::take(&mut cur_group));
                        cur_group.push(item);
                        cur_bytes = 0;
                    } else {
                        cur_bytes += cell_cost;
                        cur_group.push(item);
                    }
                }
            }
            if !cur_group.is_empty() {
                groups.push(cur_group);
            }

            // Ensure no interior page ends up with 0 cells (1 child): borrow 1 child from previous sibling.
            if groups.len() >= 2 && groups.last().expect("non-empty").len() == 1 {
                let last_idx = groups.len() - 1;
                let borrowed = groups[last_idx - 1].pop().expect("prev group has many children");
                groups[last_idx].insert(0, borrowed);
            }

            let mut next_level = Vec::with_capacity(groups.len());
            for group in groups {
                debug_assert!(group.len() >= 2);
                let (right_most, max_rowid) = *group.last().expect("group len >= 2");
                let mut cells = Vec::with_capacity(group.len() - 1);
                for &(child_pno, child_max_rowid) in &group[..group.len() - 1] {
                    let mut c = Vec::with_capacity(4 + 9);
                    c.extend_from_slice(&child_pno.to_be_bytes());
                    encode_varint(child_max_rowid as u64, &mut c);
                    cells.push(c);
                }
                let pno = self.alloc_page()?;
                self.write_btree_page(pno, PAGE_TYPE_TABLE_INTERIOR, &cells, Some(right_most));
                next_level.push((pno, max_rowid));
            }
            level = next_level;
        }

        Ok(level[0].0)
    }

    /// Builds an index B-tree (`0x0A` leaves + `0x02` interiors) for sorted index record payloads.
    fn build_index_btree(&mut self, payloads: &[Vec<u8>]) -> Result<u32, SqliteStorageError> {
        if payloads.is_empty() {
            let root = self.alloc_page()?;
            self.write_btree_page(root, PAGE_TYPE_INDEX_LEAF, &[], None);
            return Ok(root);
        }

        let mut bodies = Vec::with_capacity(payloads.len());
        for p in payloads {
            bodies.push(self.encode_index_cell_body(p)?);
        }

        let leaf_avail = SQLITE_PAGE_SIZE - 8;
        let single_leaf_bytes: usize = bodies.iter().map(|b| 2 + b.len()).sum();
        if single_leaf_bytes <= leaf_avail {
            let root = self.alloc_page()?;
            self.write_btree_page(root, PAGE_TYPE_INDEX_LEAF, &bodies, None);
            return Ok(root);
        }

        // Split into multiple 0x0A leaf pages with promoted separators between adjacent leaves.
        let mut child_pages: Vec<u32> = Vec::new();
        let mut separators: Vec<Vec<u8>> = Vec::new();
        let mut i = 0usize;
        while i < bodies.len() {
            let mut leaf_cells: Vec<Vec<u8>> = Vec::new();
            let mut used = 0usize;
            while i < bodies.len() {
                let need = 2 + bodies[i].len();
                if !leaf_cells.is_empty() && used + need > leaf_avail {
                    break;
                }
                used += need;
                leaf_cells.push(bodies[i].clone());
                i += 1;
            }
            if i == bodies.len() {
                let pno = self.alloc_page()?;
                self.write_btree_page(pno, PAGE_TYPE_INDEX_LEAF, &leaf_cells, None);
                child_pages.push(pno);
                break;
            }
            // Need at least 2 remaining items: 1 promoted separator + >= 1 item for the right leaf.
            if bodies.len() - i == 1 {
                leaf_cells.pop().expect("leaf holds >= 2 index cells");
                i -= 1;
            }
            let pno = self.alloc_page()?;
            self.write_btree_page(pno, PAGE_TYPE_INDEX_LEAF, &leaf_cells, None);
            child_pages.push(pno);
            separators.push(bodies[i].clone());
            i += 1;
        }

        // Build 0x02 interior levels bottom-up until a single root page holds all remaining separators.
        let int_avail = SQLITE_PAGE_SIZE - 12;
        loop {
            debug_assert_eq!(child_pages.len(), separators.len() + 1);
            let single_int_bytes: usize = separators.iter().map(|s| 2 + 4 + s.len()).sum();
            if single_int_bytes <= int_avail {
                let mut cells = Vec::with_capacity(separators.len());
                for (idx, sep) in separators.iter().enumerate() {
                    let mut c = Vec::with_capacity(4 + sep.len());
                    c.extend_from_slice(&child_pages[idx].to_be_bytes());
                    c.extend_from_slice(sep);
                    cells.push(c);
                }
                let right_most = *child_pages.last().expect("non-empty child_pages");
                let root = self.alloc_page()?;
                self.write_btree_page(root, PAGE_TYPE_INDEX_INTERIOR, &cells, Some(right_most));
                return Ok(root);
            }

            let mut next_children: Vec<u32> = Vec::new();
            let mut next_seps: Vec<Vec<u8>> = Vec::new();
            let mut s_idx = 0usize;
            while s_idx < separators.len() {
                let mut int_cells: Vec<Vec<u8>> = Vec::new();
                let mut used = 0usize;
                while s_idx < separators.len() {
                    let need = 2 + 4 + separators[s_idx].len();
                    if !int_cells.is_empty() && used + need > int_avail {
                        break;
                    }
                    let mut c = Vec::with_capacity(4 + separators[s_idx].len());
                    c.extend_from_slice(&child_pages[s_idx].to_be_bytes());
                    c.extend_from_slice(&separators[s_idx]);
                    used += need;
                    int_cells.push(c);
                    s_idx += 1;
                }
                if s_idx == separators.len() {
                    let right_most = child_pages[s_idx];
                    let pno = self.alloc_page()?;
                    self.write_btree_page(
                        pno,
                        PAGE_TYPE_INDEX_INTERIOR,
                        &int_cells,
                        Some(right_most),
                    );
                    next_children.push(pno);
                    break;
                }
                // Need >= 2 remaining separators: 1 to promote + >= 1 for the final right interior page.
                if separators.len() - s_idx == 1 {
                    int_cells.pop().expect("interior holds >= 2 index cells");
                    s_idx -= 1;
                }
                let right_most = child_pages[s_idx];
                let pno = self.alloc_page()?;
                self.write_btree_page(pno, PAGE_TYPE_INDEX_INTERIOR, &int_cells, Some(right_most));
                next_children.push(pno);
                next_seps.push(separators[s_idx].clone());
                s_idx += 1;
            }
            child_pages = next_children;
            separators = next_seps;
        }
    }
}

fn write_sqlite_players_db_into(
    db_version: (i32, i32),
    change_counter: u32,
    sorted_rows: &[&PlayerDbRow],
    out: &mut Vec<u8>,
) -> Result<(), SqliteStorageError> {
    write_sqlite_players_db_into_with_limit(
        db_version,
        change_counter,
        sorted_rows,
        out,
        MAX_SQLITE_FILE_BYTES,
    )
}

fn write_sqlite_players_db_into_with_limit(
    db_version: (i32, i32),
    change_counter: u32,
    sorted_rows: &[&PlayerDbRow],
    out: &mut Vec<u8>,
    max_file_bytes: usize,
) -> Result<(), SqliteStorageError> {
    if max_file_bytes < SQLITE_PAGE_SIZE {
        return Err(SqliteStorageError::FileTooLarge {
            len: SQLITE_PAGE_SIZE,
            max: max_file_bytes,
        });
    }
    let mut raw_total = SQLITE_PAGE_SIZE;
    for row in sorted_rows {
        if row.id <= 0 {
            return Err(SqliteStorageError::Db(PlayersDbError::InvalidPlayerId {
                id: row.id,
            }));
        }
        if row.uid.is_empty() || row.uid.len() > MAX_UID_CHARS {
            return Err(SqliteStorageError::Db(PlayersDbError::InvalidUid {
                reason: "row UID length out of CHAR(64) bounds",
            }));
        }
        if let Some(data) = &row.data
            && data.len() > MAX_CHARACTER_BLOB_BYTES
        {
            return Err(SqliteStorageError::Db(PlayersDbError::BlobTooLarge {
                len: data.len(),
                max: MAX_CHARACTER_BLOB_BYTES,
            }));
        }
        raw_total = raw_total
            .saturating_add(row.uid.len())
            .saturating_add(row.data.as_ref().map_or(0, Vec::len));
        if raw_total > max_file_bytes {
            return Err(SqliteStorageError::FileTooLarge {
                len: raw_total,
                max: max_file_bytes,
            });
        }
    }

    let max_pages = max_file_bytes / SQLITE_PAGE_SIZE;
    let mut alloc = SqlitePageAllocator::new(max_pages);

    // 1. DB_Versions table B-tree.
    let ver_record = encode_record(&[
        SqliteValue::Null, // INTEGER PRIMARY KEY alias stored in cell rowid
        SqliteValue::Integer(i64::from(db_version.1)),
    ]);
    let db_versions_root = alloc.build_table_btree(&[(i64::from(db_version.0), ver_record)])?;

    // 2. Players table B-tree (rows already sorted ascending by Id).
    let mut player_records = Vec::with_capacity(sorted_rows.len());
    for row in sorted_rows {
        let data_val = match row.data.as_deref() {
            Some(bytes) => SqliteValue::Blob(bytes),
            None => SqliteValue::Null,
        };
        let rec = encode_record(&[
            SqliteValue::Null, // Id INTEGER PRIMARY KEY alias stored in cell rowid
            SqliteValue::Integer(i64::from(row.alive)),
            SqliteValue::Text(&row.uid),
            data_val,
        ]);
        player_records.push((row.id, rec));
    }
    let players_root = alloc.build_table_btree(&player_records)?;

    // 3. sqlite_autoindex_Players_1 index B-tree for `UID CHAR(64) UNIQUE NOT NULL`.
    let mut uid_sorted: Vec<&PlayerDbRow> = sorted_rows.to_vec();
    uid_sorted.sort_unstable_by(|a, b| a.uid.as_bytes().cmp(b.uid.as_bytes()).then(a.id.cmp(&b.id)));
    let index_records: Vec<Vec<u8>> = uid_sorted
        .iter()
        .map(|row| {
            encode_record(&[
                SqliteValue::Text(&row.uid),
                SqliteValue::Integer(row.id),
            ])
        })
        .collect();
    let uid_index_root = alloc.build_index_btree(&index_records)?;

    // 4. Populate sqlite_master on Page 1 with exact vanilla DDL from `players_db::sql`.
    let db_versions_ddl = canonical_master_ddl(sql::CREATE_DB_VERSIONS_TABLE);
    let players_ddl = canonical_master_ddl(sql::CREATE_PLAYERS_TABLE);
    let master_payloads = [
        (
            1i64,
            encode_record(&[
                SqliteValue::Text("table"),
                SqliteValue::Text("DB_Versions"),
                SqliteValue::Text("DB_Versions"),
                SqliteValue::Integer(i64::from(db_versions_root)),
                SqliteValue::Text(&db_versions_ddl),
            ]),
        ),
        (
            2i64,
            encode_record(&[
                SqliteValue::Text("table"),
                SqliteValue::Text("Players"),
                SqliteValue::Text("Players"),
                SqliteValue::Integer(i64::from(players_root)),
                SqliteValue::Text(&players_ddl),
            ]),
        ),
        (
            3i64,
            encode_record(&[
                SqliteValue::Text("index"),
                SqliteValue::Text("sqlite_autoindex_Players_1"),
                SqliteValue::Text("Players"),
                SqliteValue::Integer(i64::from(uid_index_root)),
                SqliteValue::Null,
            ]),
        ),
    ];
    let mut master_cells = Vec::with_capacity(master_payloads.len());
    for (rowid, payload) in &master_payloads {
        master_cells.push(alloc.encode_table_leaf_cell(*rowid, payload)?);
    }
    alloc.write_btree_page(1, PAGE_TYPE_TABLE_LEAF, &master_cells, None);

    // 5. Write 100-byte SQLite 3 database header at offset 0 of Page 1.
    let total_pages = alloc.pages.len() as u32;
    let total_bytes = alloc
        .pages
        .len()
        .checked_mul(SQLITE_PAGE_SIZE)
        .ok_or(SqliteStorageError::FileTooLarge {
            len: usize::MAX,
            max: max_file_bytes,
        })?;
    if total_bytes > max_file_bytes {
        return Err(SqliteStorageError::FileTooLarge {
            len: total_bytes,
            max: max_file_bytes,
        });
    }
    let hdr = &mut alloc.pages[0][0..SQLITE_DB_HEADER_LEN];
    hdr[0..16].copy_from_slice(SQLITE_HEADER_MAGIC);
    hdr[16..18].copy_from_slice(&(SQLITE_PAGE_SIZE as u16).to_be_bytes());
    hdr[18] = 1; // legacy rollback journal write version
    hdr[19] = 1; // legacy rollback journal read version
    hdr[20] = 0; // reserved space per page
    hdr[21] = 64; // max embedded payload fraction
    hdr[22] = 32; // min embedded payload fraction
    hdr[23] = 32; // leaf payload fraction
    hdr[24..28].copy_from_slice(&change_counter.to_be_bytes());
    hdr[28..32].copy_from_slice(&total_pages.to_be_bytes());
    hdr[32..36].copy_from_slice(&0u32.to_be_bytes()); // first freelist trunk page
    hdr[36..40].copy_from_slice(&0u32.to_be_bytes()); // total freelist pages
    hdr[40..44].copy_from_slice(&1u32.to_be_bytes()); // schema cookie
    hdr[44..48].copy_from_slice(&4u32.to_be_bytes()); // schema format 4 (supports serial types 8/9)
    hdr[48..52].copy_from_slice(&0u32.to_be_bytes()); // default page cache size
    hdr[52..56].copy_from_slice(&0u32.to_be_bytes()); // largest root b-tree page (auto_vacuum = NONE)
    hdr[56..60].copy_from_slice(&1u32.to_be_bytes()); // text encoding = UTF-8
    hdr[60..64].copy_from_slice(&0u32.to_be_bytes()); // user version
    hdr[64..68].copy_from_slice(&0u32.to_be_bytes()); // incremental vacuum mode
    hdr[68..72].copy_from_slice(&0u32.to_be_bytes()); // application id
    hdr[72..92].fill(0); // reserved for expansion
    hdr[92..96].copy_from_slice(&change_counter.to_be_bytes()); // version-valid-for
    hdr[96..100].copy_from_slice(&SQLITE_WRITER_VERSION_NUM.to_be_bytes());

    // 6. Flatten pages into output buffer.
    out.clear();
    out.reserve(total_bytes);
    for page in &alloc.pages {
        out.extend_from_slice(page);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sqlite_varint_roundtrips_all_byte_widths_1_through_9() {
        let cases: &[u64] = &[
            0,
            1,
            0x7F,
            0x80,
            0x3FFF,
            0x4000,
            (1u64 << 21) - 1,
            1u64 << 21,
            (1u64 << 28) - 1,
            1u64 << 28,
            (1u64 << 35) - 1,
            1u64 << 35,
            (1u64 << 42) - 1,
            1u64 << 42,
            (1u64 << 49) - 1,
            1u64 << 49,
            (1u64 << 56) - 1,
            1u64 << 56,
            i64::MAX as u64,
            u64::MAX,
        ];
        for &val in cases {
            let mut buf = Vec::new();
            encode_varint(val, &mut buf);
            assert_eq!(buf.len(), varint_len(val), "width mismatch for {val:#x}");
            let mut pos = 0;
            let decoded = decode_varint(&buf, &mut pos).expect("decode varint");
            assert_eq!(decoded, val, "roundtrip mismatch for {val:#x}");
            assert_eq!(pos, buf.len());
        }
    }

    #[test]
    fn sqlite_record_roundtrips_all_serial_types_and_rejects_reserved() {
        let blob = [0xDEu8, 0xAD, 0xBE, 0xEF];
        let values = [
            SqliteValue::Null,                       // serial 0
            SqliteValue::Integer(-42),               // serial 1 (i8)
            SqliteValue::Integer(12_345),            // serial 2 (i16)
            SqliteValue::Integer(-500_000),          // serial 3 (i24)
            SqliteValue::Integer(100_000_000),       // serial 4 (i32)
            SqliteValue::Integer(-50_000_000_000),   // serial 5 (i48)
            SqliteValue::Integer(i64::MIN / 2),       // serial 6 (i64)
            SqliteValue::Float(std::f64::consts::PI), // serial 7 (f64)
            SqliteValue::Integer(0),                  // serial 8 (const 0)
            SqliteValue::Integer(1),                  // serial 9 (const 1)
            SqliteValue::Blob(&[]),                   // serial 12 (0B blob)
            SqliteValue::Blob(&blob),                 // serial 20 (4B blob)
            SqliteValue::Text(""),                    // serial 13 (0B text)
            SqliteValue::Text("chernarus_uid-1="),    // serial 45 (16B text)
        ];
        let encoded = encode_record(&values);
        let decoded = decode_record(&encoded, 1).expect("decode record");
        assert_eq!(
            decoded,
            vec![
                OwnedSqliteValue::Null,
                OwnedSqliteValue::Integer(-42),
                OwnedSqliteValue::Integer(12_345),
                OwnedSqliteValue::Integer(-500_000),
                OwnedSqliteValue::Integer(100_000_000),
                OwnedSqliteValue::Integer(-50_000_000_000),
                OwnedSqliteValue::Integer(i64::MIN / 2),
                OwnedSqliteValue::Float(std::f64::consts::PI),
                OwnedSqliteValue::Integer(0),
                OwnedSqliteValue::Integer(1),
                OwnedSqliteValue::Blob(Vec::new()),
                OwnedSqliteValue::Blob(blob.to_vec()),
                OwnedSqliteValue::Text(String::new()),
                OwnedSqliteValue::Text("chernarus_uid-1=".to_string()),
            ]
        );

        // Reserved internal serial type 10 must be rejected.
        assert!(matches!(
            decode_record(&[0x02, 10], 1),
            Err(SqliteStorageError::CorruptRecord { .. })
        ));
        assert!(matches!(
            decode_record(&[0x02, 11], 1),
            Err(SqliteStorageError::CorruptRecord { .. })
        ));
    }

    #[test]
    fn sqlite_ddl_parser_handles_quoted_identifiers_and_constraints() {
        let ddl = r#"CREATE TABLE "Players" ( "UID" CHAR(64) NOT NULL, [Id] INTEGER PRIMARY KEY NOT NULL, `Alive` INTEGER NOT NULL DEFAULT (0), Data BLOB NULL, UNIQUE("UID") )"#;
        let cols = parse_create_table_columns(ddl).expect("parse ddl");
        assert_eq!(cols.len(), 4);
        assert_eq!(cols[0].name, "UID");
        assert!(!cols[0].is_integer_primary_key);
        assert_eq!(cols[1].name, "Id");
        assert!(cols[1].is_integer_primary_key);
        assert_eq!(cols[2].name, "Alive");
        assert_eq!(cols[3].name, "Data");

        // Single-column table-level PRIMARY KEY (Id) makes an INTEGER column a rowid alias.
        let table_pk_ddl = "CREATE TABLE Players ( Id INTEGER NOT NULL, Alive INTEGER NOT NULL, UID CHAR(64) UNIQUE NOT NULL, Data BLOB NULL, PRIMARY KEY (Id) )";
        let cols2 = parse_create_table_columns(table_pk_ddl).expect("parse table-level pk");
        assert!(cols2[0].is_integer_primary_key);
        assert!(!cols2[1].is_integer_primary_key);

        let named_pk_ddl = r#"CREATE TABLE Players ( Id INTEGER NOT NULL, Alive INTEGER NOT NULL, UID CHAR(64) NOT NULL, Data BLOB NULL, CONSTRAINT pk_players PRIMARY KEY ("Id" ASC) )"#;
        let cols3 = parse_create_table_columns(named_pk_ddl).expect("parse named pk");
        assert!(cols3[0].is_integer_primary_key);

        // Composite PRIMARY KEY (Id, UID) must NOT alias rowid.
        let composite_pk_ddl = "CREATE TABLE Players ( Id INTEGER NOT NULL, Alive INTEGER NOT NULL, UID CHAR(64) NOT NULL, Data BLOB NULL, PRIMARY KEY (Id, UID) )";
        let cols4 = parse_create_table_columns(composite_pk_ddl).expect("parse composite pk");
        assert!(!cols4[0].is_integer_primary_key);
    }

    #[test]
    fn sqlite_store_fails_closed_when_rowid_reaches_i64_max() {
        let mut db = SqlitePlayersDb {
            path: PathBuf::from("unused_in_memory.db"),
            db_version: (DB_VERSION_ID, DB_VERSION_STRUCTURE),
            change_counter: 0,
            is_fresh_db: true,
            auto_flush: false,
            dirty: false,
            max_backups: 0,
            next_id: 1,
            rows: FxHashMap::default(),
            uid_index: FxHashMap::default(),
            norm_uid_index: FxHashMap::default(),
            scratch_buf: Vec::new(),
        };

        // Case 1: existing row at i64::MAX - 1 -> first insert takes i64::MAX, second fails closed without overwriting.
        db.replace_rows(
            (1, 0),
            vec![PlayerDbRow {
                id: i64::MAX - 1,
                alive: true,
                uid: "existing_penultimate".to_string(),
                data: Some(vec![1, 2, 3]),
            }],
        )
        .expect("seed penultimate");

        let created = db
            .lookup_or_create_by_uid("final_max_player")
            .expect("i64::MAX slot succeeds");
        assert_eq!(created, LookupOutcome::CreatedNew { id: i64::MAX });
        db.save_player(i64::MAX, &[9, 8, 7]).expect("save max row");

        let err = db
            .lookup_or_create_by_uid("overflow_player")
            .expect_err("must fail closed after i64::MAX is occupied");
        assert_eq!(err, PlayersDbError::InvalidPlayerId { id: i64::MAX });
        assert_eq!(db.row_count(), 2);
        assert_eq!(db.row(i64::MAX).unwrap().uid, "final_max_player");
        assert_eq!(db.row(i64::MAX).unwrap().data.as_deref(), Some(&[9, 8, 7][..]));
        assert!(db.row_by_uid("overflow_player").unwrap().is_none());

        // Case 2: freshly decoded DB containing row Id == i64::MAX also fails closed on new insert.
        let bytes = db.encode_sqlite_bytes().expect("encode max-rowid db");
        let mut decoded =
            SqlitePlayersDb::from_sqlite_bytes(PathBuf::from("decoded.db"), &bytes)
                .expect("decode max-rowid db");
        decoded.set_auto_flush(false);
        assert_eq!(
            decoded.lookup_or_create_by_uid("another_overflow"),
            Err(PlayersDbError::InvalidPlayerId { id: i64::MAX })
        );
        assert_eq!(decoded.row(i64::MAX).unwrap().uid, "final_max_player");
    }

    #[test]
    fn sqlite_writer_enforces_file_size_ceiling_before_overwriting_output() {
        let rows = [
            PlayerDbRow {
                id: 1,
                alive: true,
                uid: "uid_page_overhead_1".to_string(),
                data: Some(vec![0xAA; 3000]),
            },
            PlayerDbRow {
                id: 2,
                alive: true,
                uid: "uid_page_overhead_2".to_string(),
                data: Some(vec![0xBB; 3000]),
            },
            PlayerDbRow {
                id: 3,
                alive: true,
                uid: "uid_page_overhead_3".to_string(),
                data: Some(vec![0xCC; 3000]),
            },
        ];
        let refs: Vec<&PlayerDbRow> = rows.iter().collect();

        // Raw data is ~9 KiB, well under a 16 KiB limit, yet page/index/header overhead pushes
        // total pages beyond 4 pages (16 KiB) -> allocator must fail closed without clearing `out`.
        let sentinel = b"KEEP_EXISTING_OUTPUT_BUFFER".to_vec();
        let mut out = sentinel.clone();
        let err = write_sqlite_players_db_into_with_limit(
            (DB_VERSION_ID, DB_VERSION_STRUCTURE),
            1,
            &refs,
            &mut out,
            4 * SQLITE_PAGE_SIZE,
        )
        .expect_err("page overhead exceeding max_file_bytes must fail");
        assert!(
            matches!(err, SqliteStorageError::FileTooLarge { max, .. } if max == 4 * SQLITE_PAGE_SIZE)
        );
        assert_eq!(out, sentinel, "output buffer must remain intact on error");
    }
}

