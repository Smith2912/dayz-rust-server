use dayz_enforce::{
    CharacterBlobV2, DbBatchCommand, FilePlayersDb, PersistedChildItem, PersistedWorldObject,
    PlayersDbBackend, VehicleRuntimeState, WorldObjectKind, WorldObjectStore,
    decode_vehicle_payload, decode_world_base_structure_payload, decode_world_container_payload,
    decode_world_fireplace_payload, decode_world_weapon_payload, encode_vehicle_payload,
    encode_world_base_structure_payload, encode_world_container_payload,
    encode_world_fireplace_payload, encode_world_weapon_payload,
    players_db::{
        DB_FILE_NAME, LoadBlobOutcome, LookupOutcome, MAX_CHARACTER_BLOB_BYTES, PlayerDbRow,
        PlayersDbError,
        migration::{VanillaStorageMigrator, export_vanilla_storage, import_vanilla_storage},
        sqlite_store::{
            AsyncSqlitePlayersDb, MAX_SQLITE_FILE_BYTES, SQLITE_PAGE_SIZE, SqlitePlayersDb,
            SqliteStorageError,
        },
        vanilla_ce::{
            DEFAULT_ITEM_LIFETIME_SEC, VanillaCeChildItem, VanillaCeError, VanillaCeItemKind,
            VanillaCeItemRecord, VanillaCeTypeEntry, VanillaTypesBin, VanillaVehicleFluids,
            VanillaVehiclePart, VanillaVehicleRecord, VanillaVehiclesBin, types_bin_path,
            vanilla_backup_path_for, vehicles_bin_path,
        },
    },
    storage_file::PLAYERS_BIN_FILENAME,
    world_storage::WORLD_OBJECTS_FILENAME,
};
use std::{
    fs,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{
        OnceLock,
        atomic::{AtomicU64, Ordering},
    },
};

static TEST_DIR_SEQ: AtomicU64 = AtomicU64::new(1);

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        let seq = TEST_DIR_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "dayz_vanilla_storage_{tag}_{}_{}",
            std::process::id(),
            seq
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("create temp test dir");
        Self(dir)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[derive(Debug, Clone)]
enum SqliteEngine {
    Cli(PathBuf),
    Python(PathBuf),
}

const PYTHON_SQLITE_RUNNER: &str = r#"
import sqlite3, sys
con = sqlite3.connect(sys.argv[1], isolation_level=None)
cur = con.cursor()
buf = ""
for line in sys.stdin:
    buf += line
    if sqlite3.complete_statement(buf):
        stmt = buf.strip()
        buf = ""
        if stmt:
            cur.execute(stmt)
            if cur.description is not None:
                for row in cur.fetchall():
                    print("|".join("" if v is None else str(v) for v in row))
if buf.strip():
    cur.execute(buf.strip())
    if cur.description is not None:
        for row in cur.fetchall():
            print("|".join("" if v is None else str(v) for v in row))
con.close()
"#;

fn probe_python_sqlite_engine() -> Option<SqliteEngine> {
    for py in ["python3", "python"] {
        if let Ok(output) = Command::new(py)
            .args(["-c", "import sqlite3; print(sqlite3.sqlite_version)"])
            .output()
            && output.status.success()
        {
            return Some(SqliteEngine::Python(PathBuf::from(py)));
        }
    }
    None
}

fn find_sqlite_engine() -> Option<&'static SqliteEngine> {
    static ENGINE: OnceLock<Option<SqliteEngine>> = OnceLock::new();
    ENGINE
        .get_or_init(|| {
            let mut cli_candidates = Vec::new();
            if let Some(env_bin) = std::env::var_os("SQLITE3_BIN")
                && !env_bin.is_empty()
            {
                cli_candidates.push(PathBuf::from(env_bin));
            }
            cli_candidates.push(PathBuf::from("/opt/android-sdk/platform-tools/sqlite3"));
            cli_candidates.push(PathBuf::from("sqlite3"));
            cli_candidates.push(PathBuf::from("sqlite3.exe"));

            for candidate in cli_candidates {
                if let Ok(output) = Command::new(&candidate).arg("--version").output()
                    && output.status.success()
                {
                    return Some(SqliteEngine::Cli(candidate));
                }
            }
            probe_python_sqlite_engine()
        })
        .as_ref()
}

fn run_sqlite_with_engine(engine: &SqliteEngine, db_path: &Path, sql_script: &str) -> String {
    let mut cmd = match engine {
        SqliteEngine::Cli(cli) => {
            let mut c = Command::new(cli);
            c.arg("-batch").arg("-noheader").arg(db_path);
            c
        }
        SqliteEngine::Python(py) => {
            let mut c = Command::new(py);
            c.arg("-c").arg(PYTHON_SQLITE_RUNNER).arg(db_path);
            c
        }
    };
    let mut child = cmd
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn external sqlite engine");
    {
        use std::io::Write;
        let stdin = child.stdin.as_mut().expect("sqlite stdin");
        stdin
            .write_all(sql_script.as_bytes())
            .expect("write sql to sqlite stdin");
    }
    let output = child.wait_with_output().expect("wait external sqlite");
    assert!(
        output.status.success(),
        "external sqlite failed (engine={engine:?}, status={:?}): stderr={}",
        output.status,
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).expect("sqlite stdout UTF-8")
}

fn try_run_sqlite3(db_path: &Path, sql_script: &str) -> Option<String> {
    find_sqlite_engine().map(|eng| run_sqlite_with_engine(eng, db_path, sql_script))
}

fn assert_sqlite_integrity_if_available(db_path: &Path) {
    if let Some(out) = try_run_sqlite3(db_path, "PRAGMA integrity_check;") {
        assert_eq!(out.trim(), "ok");
    }
}

fn make_blob_v2(script_version: u32, payload: Vec<u8>) -> Vec<u8> {
    CharacterBlobV2::new(script_version, payload)
        .expect("valid v2 blob")
        .to_bytes()
        .expect("encode v2 blob")
}

fn hex_upper(bytes: &[u8]) -> String {
    let mut s = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        use std::fmt::Write;
        let _ = write!(s, "{b:02X}");
    }
    s
}

#[test]
fn sqlite_store_writes_valid_db_verified_by_real_sqlite3_cli() {
    let dir = TempDir::new("sqlite_write_cli");
    let db_path = dir.path().join(DB_FILE_NAME);

    // 1. Fresh empty DB flush passes sqlite3 PRAGMA integrity_check and has exact vanilla DDL.
    {
        let mut db = SqlitePlayersDb::open(dir.path()).expect("open fresh sqlite db");
        assert_eq!(db.schema_version(), (1, 0));
        assert!(db.is_fresh_db());
        db.flush().expect("flush empty db");
        assert!(!db.is_fresh_db());
    }

    if let Some(check) = try_run_sqlite3(&db_path, "PRAGMA integrity_check;") {
        assert_eq!(check.trim(), "ok");
        let master = try_run_sqlite3(
            &db_path,
            "SELECT type, name, tbl_name, coalesce(sql, '') FROM sqlite_master ORDER BY rowid;",
        )
        .unwrap();
        let master_lines: Vec<&str> = master.lines().collect();
        assert_eq!(master_lines.len(), 3);
        assert_eq!(
            master_lines[0],
            "table|DB_Versions|DB_Versions|CREATE TABLE DB_Versions ( Id INTEGER PRIMARY KEY NOT NULL, Structure INTEGER NOT NULL DEFAULT 0 )"
        );
        assert_eq!(
            master_lines[1],
            "table|Players|Players|CREATE TABLE Players ( Id INTEGER PRIMARY KEY NOT NULL, Alive INTEGER NOT NULL, UID CHAR(64) UNIQUE NOT NULL, Data BLOB NULL )"
        );
        assert_eq!(
            master_lines[2],
            "index|sqlite_autoindex_Players_1|Players|"
        );
        assert_eq!(
            try_run_sqlite3(&db_path, "SELECT Id, Structure FROM DB_Versions;")
                .unwrap()
                .trim(),
            "1|0"
        );
    }

    // 2. Mutate via PlayersDbBackend and verify every row via both pure-Rust reload and external SQLite.
    let blob1 = make_blob_v2(0x6A, b"survivor-chernarus-alpha".to_vec());
    let blob3 = make_blob_v2(0x68, Vec::new());
    {
        let mut db = SqlitePlayersDb::open(dir.path()).expect("reopen sqlite db");
        let r1 = db.lookup_or_create_by_uid("uid+one/abc=").unwrap();
        assert_eq!(r1, LookupOutcome::CreatedNew { id: 1 });
        let r2 = db.lookup_or_create_by_uid("uid-two_def=").unwrap();
        assert_eq!(r2, LookupOutcome::CreatedNew { id: 2 });
        let r3 = db.lookup_or_create_by_uid("uid_three==").unwrap();
        assert_eq!(r3, LookupOutcome::CreatedNew { id: 3 });

        let batch = vec![
            DbBatchCommand::Save {
                player_id: 1,
                data: blob1.clone(),
            },
            DbBatchCommand::Kill { player_id: 2 },
            DbBatchCommand::Save {
                player_id: 3,
                data: blob3.clone(),
            },
        ];
        let report = db.apply_batch(&batch).expect("apply batch");
        assert_eq!(report.commands_applied, 3);
        assert_eq!(report.saved_count, 2);
        assert_eq!(report.killed_count, 1);
    }

    // Pure-Rust reload check always runs regardless of external SQLite availability.
    {
        let reloaded = SqlitePlayersDb::open(dir.path()).expect("reopen after batch");
        assert_eq!(reloaded.row_count(), 3);
        assert_eq!(
            reloaded.load_blob(1).unwrap(),
            LoadBlobOutcome::Loaded {
                data: blob1.clone()
            }
        );
        assert_eq!(reloaded.load_blob(2).unwrap(), LoadBlobOutcome::NotAlive);
        assert_eq!(
            reloaded.load_blob(3).unwrap(),
            LoadBlobOutcome::Loaded {
                data: blob3.clone()
            }
        );
    }

    // Also verify Python stdlib sqlite3 fallback produces identical output when python3/python is installed.
    if let Some(py_engine) = probe_python_sqlite_engine() {
        let py_out = run_sqlite_with_engine(
            &py_engine,
            &db_path,
            "PRAGMA integrity_check;\nSELECT Id, Alive FROM Players WHERE UID='uid-one_abc=';",
        );
        assert_eq!(py_out.lines().collect::<Vec<_>>(), vec!["ok", "1|1"]);
    }

    if let Some(check) = try_run_sqlite3(&db_path, "PRAGMA integrity_check;") {
        assert_eq!(check.trim(), "ok");
        let rows_out = try_run_sqlite3(
            &db_path,
            "SELECT Id, Alive, UID, coalesce(length(Data), -1), CASE WHEN Data IS NULL THEN 'NULL' ELSE hex(Data) END FROM Players ORDER BY Id;",
        )
        .unwrap();
        let lines: Vec<&str> = rows_out.lines().collect();
        assert_eq!(lines.len(), 3);
        assert_eq!(
            lines[0],
            format!("1|1|uid-one_abc=|{}|{}", blob1.len(), hex_upper(&blob1))
        );
        assert_eq!(lines[1], "2|0|uid-two_def=|-1|NULL");
        assert_eq!(
            lines[2],
            format!("3|1|uid_three==|{}|{}", blob3.len(), hex_upper(&blob3))
        );

        // Indexed lookup via sqlite_autoindex_Players_1.
        assert_eq!(
            try_run_sqlite3(
                &db_path,
                "SELECT Id, Alive FROM Players WHERE UID='uid-one_abc=';"
            )
            .unwrap()
            .trim(),
            "1|1"
        );

        // 3. Mutate the Rust-generated SQLite file directly using external SQLite, then reload in Rust!
        let blob4 = make_blob_v2(0x69, b"inserted-by-sqlite3-cli".to_vec());
        let sql_mutate = format!(
            "INSERT INTO Players (Id, Alive, UID, Data) VALUES (42, 1, 'cli+inserted/42=', X'{}');\n\
             UPDATE Players SET Alive = 0 WHERE Id = 3;\n\
             PRAGMA integrity_check;",
            hex_upper(&blob4)
        );
        assert_eq!(try_run_sqlite3(&db_path, &sql_mutate).unwrap().trim(), "ok");

        let mut reopened = SqlitePlayersDb::open(dir.path()).expect("reopen after sqlite3 mutation");
        assert_eq!(reopened.row_count(), 4);
        assert_eq!(reopened.next_id(), 43);
        assert_eq!(
            reopened.load_blob(1).unwrap(),
            LoadBlobOutcome::Loaded { data: blob1 }
        );
        assert_eq!(reopened.load_blob(2).unwrap(), LoadBlobOutcome::NotAlive);
        assert_eq!(reopened.load_blob(3).unwrap(), LoadBlobOutcome::NotAlive);
        assert_eq!(
            reopened.load_blob(42).unwrap(),
            LoadBlobOutcome::Loaded {
                data: blob4.clone()
            }
        );
        assert_eq!(reopened.row(42).unwrap().uid, "cli+inserted/42=");
        assert_eq!(
            reopened.lookup_by_uid("cli-inserted_42=").unwrap(),
            Some(LookupOutcome::AliveExisting { id: 42 })
        );
        assert_eq!(reopened.migrate_legacy_uids().unwrap(), 1);
        assert_eq!(reopened.row(42).unwrap().uid, "cli-inserted_42=");
        assert_sqlite_integrity_if_available(&db_path);
    }
}

#[test]
fn sqlite_store_multi_page_btree_interior_and_overflow_chains_with_real_sqlite3() {
    let dir = TempDir::new("sqlite_multipage_ovf");
    let db_path = dir.path().join(DB_FILE_NAME);

    // 260 rows force both multi-page table B-tree (0x05 interior) and multi-page index B-tree (0x02 interior).
    // Include blobs spanning single-page, multi-page overflow, and full 1 MiB MAX_CHARACTER_BLOB_BYTES!
    let mut rows = Vec::with_capacity(260);
    let max_payload_len = MAX_CHARACTER_BLOB_BYTES - CharacterBlobV2::MIN_ENCODED_LEN;
    let blob_5k = make_blob_v2(0x6A, vec![0x5A; 5_000]);
    let blob_64k = make_blob_v2(0x69, (0..65_536u32).map(|i| (i % 251) as u8).collect());
    let blob_1m = make_blob_v2(
        0x6A,
        (0..max_payload_len).map(|i| ((i * 31) & 0xFF) as u8).collect(),
    );
    assert_eq!(blob_1m.len(), MAX_CHARACTER_BLOB_BYTES);

    for i in 1..=260i64 {
        let uid = format!("survivor_uid_padded_for_index_split_{i:06}==========");
        let data = match i {
            1 => Some(blob_5k.clone()),
            130 => Some(blob_64k.clone()),
            260 => Some(blob_1m.clone()),
            n if n % 7 == 0 => None,
            n if n % 11 == 0 => Some(Vec::new()),
            n => Some(make_blob_v2(0x6A, vec![(n & 0xFF) as u8; 180])),
        };
        rows.push(PlayerDbRow {
            id: i * 3, // non-contiguous rowids
            alive: data.is_some(),
            uid,
            data,
        });
    }

    let mut db = SqlitePlayersDb::open(dir.path()).expect("open");
    db.set_auto_flush(false);
    db.replace_rows((1, 0), rows.clone()).expect("replace rows");
    db.flush().expect("flush multi-page sqlite db");

    // Inspect raw page types to verify we actually generated interior table (0x05) and interior index (0x02) pages!
    let raw = fs::read(&db_path).expect("read players.db");
    assert_eq!(raw.len() % SQLITE_PAGE_SIZE, 0);
    let mut saw_table_interior = false;
    let mut saw_index_interior = false;
    for page in raw.as_chunks::<SQLITE_PAGE_SIZE>().0.iter().skip(1) {
        if page[0] == 0x05 {
            saw_table_interior = true;
        } else if page[0] == 0x02 {
            saw_index_interior = true;
        }
    }
    assert!(saw_table_interior, "expected 0x05 interior table B-tree page");
    assert!(saw_index_interior, "expected 0x02 interior index B-tree page");

    // External SQLite PRAGMA integrity_check + full data verification when engine is available.
    if let Some(check) = try_run_sqlite3(&db_path, "PRAGMA integrity_check;") {
        assert_eq!(check.trim(), "ok");
        let summary = try_run_sqlite3(
            &db_path,
            "SELECT count(*), (SELECT length(Data) FROM Players WHERE Id=3), (SELECT length(Data) FROM Players WHERE Id=390), (SELECT length(Data) FROM Players WHERE Id=780) FROM Players;",
        )
        .unwrap();
        assert_eq!(
            summary.trim(),
            format!("260|{}|{}|{}", blob_5k.len(), blob_64k.len(), blob_1m.len())
        );
    }

    // Reload via pure-Rust SqlitePlayersDb and verify every single row byte-for-byte.
    let reloaded = SqlitePlayersDb::open(dir.path()).expect("reopen multi-page db");
    assert_eq!(reloaded.rows_sorted(), rows);
}

#[test]
fn sqlite_store_reads_real_sqlite3_created_db_with_reordered_columns_legacy_uids_and_overflow() {
    let Some(engine) = find_sqlite_engine() else {
        return;
    };

    let dir = TempDir::new("sqlite_read_cli");
    let db_path = dir.path().join(DB_FILE_NAME);

    // Create DB directly with external SQLite using 1024-byte pages (to trigger multi-level interior B-trees quickly)
    // and REORDERED column layout + table-level `PRIMARY KEY (Id)` in `Players` to test DDL schema column discovery!
    let big_blob = make_blob_v2(0x6A, (0..24_000u32).map(|i| ((i * 17) & 0xFF) as u8).collect());
    let mut sql = String::from(
        "PRAGMA page_size = 1024;\n\
         PRAGMA auto_vacuum = NONE;\n\
         CREATE TABLE DB_Versions ( Structure INTEGER NOT NULL DEFAULT 0, Id INTEGER NOT NULL, PRIMARY KEY (Id) );\n\
         INSERT INTO DB_Versions (Id, Structure) VALUES (1, 0);\n\
         CREATE TABLE Players ( UID CHAR(64) UNIQUE NOT NULL, Data BLOB NULL, Alive INTEGER NOT NULL, Id INTEGER NOT NULL, PRIMARY KEY (Id) );\n\
         BEGIN TRANSACTION;\n",
    );
    for i in 1..=120 {
        let uid = if i == 1 {
            "legacy+first/row=".to_string()
        } else if i == 50 {
            "legacy+mid/row==".to_string()
        } else {
            format!("sqlite3_player_{i:04}")
        };
        let rowid = i * 5;
        if i == 1 {
            sql.push_str(&format!(
                "INSERT INTO Players (Id, Alive, UID, Data) VALUES ({rowid}, 1, '{uid}', X'{}');\n",
                hex_upper(&big_blob)
            ));
        } else if i % 10 == 0 {
            sql.push_str(&format!(
                "INSERT INTO Players (Id, Alive, UID, Data) VALUES ({rowid}, 0, '{uid}', NULL);\n"
            ));
        } else {
            let b = make_blob_v2(0x67, format!("row-body-{i}").into_bytes());
            sql.push_str(&format!(
                "INSERT INTO Players (Id, Alive, UID, Data) VALUES ({rowid}, 1, '{uid}', X'{}');\n",
                hex_upper(&b)
            ));
        }
    }
    sql.push_str("COMMIT;\nPRAGMA integrity_check;\n");
    assert_eq!(run_sqlite_with_engine(engine, &db_path, &sql).trim(), "ok");

    let mut db = SqlitePlayersDb::open(dir.path()).expect("open sqlite3-created db");
    assert_eq!(db.schema_version(), (1, 0));
    assert_eq!(db.row_count(), 120);
    assert_eq!(db.row(5).unwrap().uid, "legacy+first/row=");
    assert_eq!(db.row(5).unwrap().data.as_deref(), Some(big_blob.as_slice()));
    assert_eq!(db.row(250).unwrap().uid, "legacy+mid/row==");
    assert!(!db.row(50).unwrap().alive);
    assert!(db.row(50).unwrap().data.is_none());

    // Normalize legacy UIDs and verify resulting rewritten 4096-byte page SQLite file passes sqlite3 integrity_check.
    let migrated = db.migrate_legacy_uids().expect("migrate legacy UIDs");
    assert_eq!(migrated, 2);
    assert_eq!(db.row(5).unwrap().uid, "legacy-first_row=");
    assert_eq!(db.row(250).unwrap().uid, "legacy-mid_row==");
    assert_eq!(
        run_sqlite_with_engine(engine, &db_path, "PRAGMA integrity_check;").trim(),
        "ok"
    );
    assert_eq!(
        run_sqlite_with_engine(engine, &db_path, "SELECT count(*) FROM Players;").trim(),
        "120"
    );
}

#[test]
fn sqlite_store_async_writer_backups_auto_fix_and_batch_atomicity() {
    let dir = TempDir::new("sqlite_async_backups");
    let db_path = dir.path().join(DB_FILE_NAME);

    {
        let mut async_db = AsyncSqlitePlayersDb::open(dir.path()).expect("open async sqlite");
        async_db.set_max_backups(3);
        assert!(!async_db.submit_if_dirty().expect("clean submit"));

        let id1 = async_db
            .upsert_player("alpha+one/1=", &make_blob_v2(0x6A, b"state-1".to_vec()))
            .expect("upsert 1");
        assert_eq!(id1, 1);
        async_db.flush_blocking().expect("flush 1");

        // Second mutation creates .bak.1
        let id2 = async_db
            .upsert_player("beta-two_2=", &make_blob_v2(0x6A, b"state-2".to_vec()))
            .expect("upsert 2");
        assert_eq!(id2, 2);
        async_db.flush_blocking().expect("flush 2");

        // Atomic batch failure must NOT mutate row 1!
        let bad_batch = vec![
            DbBatchCommand::Kill { player_id: 1 },
            DbBatchCommand::Kill { player_id: 999 },
        ];
        assert!(matches!(
            async_db.apply_batch(&bad_batch),
            Err(PlayersDbError::PlayerIdNotFound { id: 999 })
        ));
        assert!(async_db.row(1).unwrap().alive);

        // Third mutation rotates .bak.1 -> .bak.2
        async_db.kill_player(2).expect("kill 2");
        let metrics = async_db.metrics();
        assert!(metrics.submitted_snapshots >= 2);
        async_db.shutdown_and_flush().expect("shutdown and flush");
    }

    assert_sqlite_integrity_if_available(&db_path);
    let bak1 = PathBuf::from(format!("{}.bak.1", db_path.display()));
    let bak2 = PathBuf::from(format!("{}.bak.2", db_path.display()));
    assert!(bak1.exists(), "expected .bak.1");
    assert!(bak2.exists(), "expected .bak.2");

    // Corrupt primary -> open recovers from .bak.1 and heals primary.
    fs::write(&db_path, b"CORRUPTED_PRIMARY").expect("corrupt primary");
    let recovered = SqlitePlayersDb::open(dir.path()).expect("recover from .bak.1");
    assert_eq!(recovered.row_count(), 2);
    assert!(recovered.row(2).unwrap().alive); // .bak.1 had state before kill_player(2)

    // Corrupt primary AND all backups -> open fails, open_with_auto_fix quarantines and starts fresh.
    fs::write(&db_path, b"CORRUPT_ALL").unwrap();
    fs::write(&bak1, b"CORRUPT_BAK1").unwrap();
    fs::write(&bak2, b"CORRUPT_BAK2").unwrap();
    assert!(SqlitePlayersDb::open(dir.path()).is_err());

    let fresh = SqlitePlayersDb::open_with_auto_fix(dir.path(), true).expect("auto_fix recovery");
    assert!(fresh.is_fresh_db());
    assert_eq!(fresh.row_count(), 0);
    let has_quarantined = fs::read_dir(dir.path())
        .unwrap()
        .filter_map(Result::ok)
        .any(|e| e.file_name().to_string_lossy().contains(".corrupt."));
    assert!(has_quarantined, "expected quarantined .corrupt file");
}

#[test]
fn sqlite_store_rejects_corrupt_and_adversarial_files() {
    // 1. Truncated header
    assert!(matches!(
        SqlitePlayersDb::decode_sqlite_bytes(&[0u8; 50]),
        Err(SqliteStorageError::Truncated { .. })
    ));

    // 2. Bad magic
    let mut bad_magic = vec![0u8; SQLITE_PAGE_SIZE];
    bad_magic[0..16].copy_from_slice(b"NotASqliteFile!\0");
    assert!(matches!(
        SqlitePlayersDb::decode_sqlite_bytes(&bad_magic),
        Err(SqliteStorageError::BadMagic)
    ));

    // 3. Build a valid DB to mutate into specific adversarial cases.
    let dir = TempDir::new("sqlite_adversarial");
    let mut db = SqlitePlayersDb::open(dir.path()).unwrap();
    db.set_auto_flush(false);
    let id = db.lookup_or_create_by_uid("victim_uid").unwrap().id();
    db.save_player(id, &vec![0xAA; 10_000]).unwrap(); // creates 2-page overflow chain
    let valid_bytes = db.encode_sqlite_bytes().unwrap();

    // 3a. Truncated page
    assert!(matches!(
        SqlitePlayersDb::decode_sqlite_bytes(&valid_bytes[..valid_bytes.len() - 10]),
        Err(SqliteStorageError::Truncated { .. })
    ));

    // 3b. Invalid header page size (not power of 2)
    let mut bad_ps = valid_bytes.clone();
    bad_ps[16..18].copy_from_slice(&3000u16.to_be_bytes());
    assert!(matches!(
        SqlitePlayersDb::decode_sqlite_bytes(&bad_ps),
        Err(SqliteStorageError::InvalidHeader { .. })
    ));

    // Locate the Players table leaf root page (0x0D page after Page 1 sqlite_master and Page 2 DB_Versions).
    let players_root_pno = (3..=(valid_bytes.len() / SQLITE_PAGE_SIZE))
        .find(|&pno| valid_bytes[(pno - 1) * SQLITE_PAGE_SIZE] == 0x0D)
        .expect("locate Players root leaf page") as u32;
    let pr_off = (players_root_pno as usize - 1) * SQLITE_PAGE_SIZE;

    // 3c. Cyclic B-tree pointer: turn Players root page into an interior page pointing back to itself.
    let mut cyclic_btree = valid_bytes.clone();
    let pr = &mut cyclic_btree[pr_off..pr_off + SQLITE_PAGE_SIZE];
    pr.fill(0);
    pr[0] = 0x05; // interior table page
    pr[3..5].copy_from_slice(&1u16.to_be_bytes()); // 1 cell
    pr[5..7].copy_from_slice(&4090u16.to_be_bytes());
    pr[8..12].copy_from_slice(&players_root_pno.to_be_bytes()); // right_most = self
    pr[12..14].copy_from_slice(&4090u16.to_be_bytes()); // cell ptr
    pr[4090..4094].copy_from_slice(&players_root_pno.to_be_bytes()); // left_child = self (cycle!)
    pr[4094] = 1; // rowid key = 1
    assert!(matches!(
        SqlitePlayersDb::decode_sqlite_bytes(&cyclic_btree),
        Err(SqliteStorageError::CycleDetected { page }) if page == players_root_pno
    ));

    // 3d. Cyclic overflow pointer: make the first overflow page point back to itself.
    let mut cyclic_ovf = valid_bytes.clone();
    let cell_ptr =
        u16::from_be_bytes([cyclic_ovf[pr_off + 8], cyclic_ovf[pr_off + 9]]) as usize;
    assert!(cell_ptr < SQLITE_PAGE_SIZE);
    let ovf_pno = u32::from_be_bytes(
        cyclic_ovf[pr_off + SQLITE_PAGE_SIZE - 4..pr_off + SQLITE_PAGE_SIZE]
            .try_into()
            .unwrap(),
    );
    assert!(ovf_pno >= 3 && ovf_pno != players_root_pno);
    let ovf_off = (ovf_pno as usize - 1) * SQLITE_PAGE_SIZE;
    cyclic_ovf[ovf_off..ovf_off + 4].copy_from_slice(&ovf_pno.to_be_bytes());
    assert!(matches!(
        SqlitePlayersDb::decode_sqlite_bytes(&cyclic_ovf),
        Err(SqliteStorageError::CycleDetected { page }) if page == ovf_pno
    ));

    // 3e. Out-of-range overflow page pointer.
    let mut oob_ovf = valid_bytes.clone();
    oob_ovf[pr_off + SQLITE_PAGE_SIZE - 4..pr_off + SQLITE_PAGE_SIZE]
        .copy_from_slice(&999_999u32.to_be_bytes());
    assert!(matches!(
        SqlitePlayersDb::decode_sqlite_bytes(&oob_ovf),
        Err(SqliteStorageError::InvalidPageNumber { page: 999_999, .. })
    ));

    // 3f. Oversized payload varint (> MAX_CHARACTER_BLOB_BYTES).
    let mut huge_varint = valid_bytes.clone();
    let cell_start = pr_off + cell_ptr;
    // 0xFF 0xFF 0x7F encodes 2,097,151 (~2 MiB) > MAX_CHARACTER_BLOB_BYTES (1 MiB).
    huge_varint[cell_start] = 0xFF;
    huge_varint[cell_start + 1] = 0xFF;
    huge_varint[cell_start + 2] = 0x7F;
    assert!(matches!(
        SqlitePlayersDb::decode_sqlite_bytes(&huge_varint),
        Err(SqliteStorageError::Db(PlayersDbError::BlobTooLarge { .. }))
    ));
}

#[test]
fn vanilla_types_bin_roundtrip_rolling_backups_and_auto_fix() {
    let dir = TempDir::new("ce_types_bin");
    let gen1 = VanillaTypesBin {
        format_version: 1,
        world_time_sec: 12_345,
        type_entries: vec![
            VanillaCeTypeEntry {
                classname: "AKM".to_string(),
                nominal: 10,
                spawned: 4,
                queued: 1,
                lifetime_sec: 14_400,
                restock_sec: 1800,
            },
            VanillaCeTypeEntry {
                classname: "WoodenCrate".to_string(),
                nominal: 0,
                spawned: 1,
                queued: 0,
                lifetime_sec: 3_888_000,
                restock_sec: 0,
            },
        ],
        items: vec![
            VanillaCeItemRecord {
                persistent_id: [0x1111_2222, 0x3333_4444, 0x5555_6666, 0x7777_8888],
                kind: VanillaCeItemKind::DynamicLoot,
                classname: "AKM".to_string(),
                position: [4512.5, 339.25, 10244.0],
                orientation: [1.25, -0.05, 0.02],
                health01: 0.85,
                quantity: None,
                wetness01: 0.15,
                lifetime_sec: 14_400,
                state_flags: 0,
                children: vec![VanillaCeChildItem {
                    persistent_id: [1, 2, 3, 4],
                    classname: "Mag_AKM_30Rnd".to_string(),
                    health01: 0.9,
                    quantity: Some(27.0),
                    wetness01: 0.05,
                    is_attachment: true,
                }],
                extra_payload: Vec::new(),
            },
            VanillaCeItemRecord {
                persistent_id: [0xAAAA_0001, 0xBBBB_0002, 0xCCCC_0003, 0xDDDD_0004],
                kind: VanillaCeItemKind::StashContainer,
                classname: "WoodenCrate".to_string(),
                position: [6500.0, 12.5, 2500.0],
                orientation: [0.5, 0.0, 0.0],
                health01: 1.0,
                quantity: None,
                wetness01: 0.0,
                lifetime_sec: 3_888_000,
                state_flags: 0x03,
                children: vec![VanillaCeChildItem {
                    persistent_id: [9, 8, 7, 6],
                    classname: "BakedBeansCan".to_string(),
                    health01: 1.0,
                    quantity: Some(100.0),
                    wetness01: 0.0,
                    is_attachment: false,
                }],
                extra_payload: Vec::new(),
            },
        ],
    };

    let bytes = gen1.encode().expect("encode types.bin");
    let decoded = VanillaTypesBin::decode(&bytes).expect("decode types.bin");
    assert_eq!(decoded, gen1);

    // Save 3 generations -> verify .001 (gen2) and .002 (gen1) rolling backups.
    gen1.save(dir.path()).expect("save gen1");
    let mut gen2 = gen1.clone();
    gen2.world_time_sec = 20_000;
    gen2.save(dir.path()).expect("save gen2");
    let mut gen3 = gen2.clone();
    gen3.world_time_sec = 30_000;
    gen3.save(dir.path()).expect("save gen3");

    let primary = types_bin_path(dir.path());
    let bak1 = vanilla_backup_path_for(&primary, 1);
    let bak2 = vanilla_backup_path_for(&primary, 2);
    assert!(primary.exists());
    assert!(bak1.exists());
    assert!(bak2.exists());
    assert_eq!(VanillaTypesBin::open_file(&bak1).unwrap().world_time_sec, 20_000);
    assert_eq!(VanillaTypesBin::open_file(&bak2).unwrap().world_time_sec, 12_345);

    // Corrupt primary -> open recovers gen2 from .001!
    let mut corrupted = fs::read(&primary).unwrap();
    corrupted[15] ^= 0xFF;
    fs::write(&primary, &corrupted).unwrap();
    let recovered = VanillaTypesBin::open(dir.path()).expect("recover from .001");
    assert_eq!(recovered.world_time_sec, 20_000);

    // Corrupt primary + .001 + .002 -> open fails with ChecksumMismatch, auto_fix quarantines!
    fs::write(&primary, &corrupted).unwrap();
    fs::write(&bak1, &corrupted).unwrap();
    fs::write(&bak2, &corrupted).unwrap();
    assert!(matches!(
        VanillaTypesBin::open(dir.path()),
        Err(VanillaCeError::ChecksumMismatch { .. })
    ));
    let fixed = VanillaTypesBin::open_with_auto_fix(dir.path(), true).expect("auto_fix types.bin");
    assert!(fixed.items.is_empty());
    assert!(fixed.type_entries.is_empty());
}

#[test]
fn vanilla_vehicles_bin_roundtrip_rolling_backups_and_corruption_guards() {
    let dir = TempDir::new("ce_vehicles_bin");
    let vbin = VanillaVehiclesBin {
        format_version: 1,
        world_time_sec: 99_999,
        vehicles: vec![VanillaVehicleRecord {
            persistent_id: [0x1020_3040, 0x5060_7080, 0x90A0_B0C0, 0xD0E0_F001],
            classname: "OffroadHatchback".to_string(),
            position: [7210.25, 211.5, 8155.75],
            orientation: [1.57, 0.04, -0.02],
            health01: 0.78,
            engine_health01: 0.91,
            lifetime_sec: 3_888_000,
            state_flags: 0x10,
            headlights_on: true,
            doors_open_mask: 0b0010,
            fluids: VanillaVehicleFluids {
                fuel_l: 28.5,
                oil_l: 3.4,
                coolant_l: 10.2,
                brake_l: 0.85,
            },
            has_battery: true,
            battery_health01: 0.95,
            has_ignition_plug: true,
            ignition_plug_health01: 0.88,
            has_radiator: true,
            radiator_health01: 0.67,
            wheel_healths: vec![1.0, 0.8, 0.4, 0.9],
            attached_parts: vec![
                VanillaVehiclePart {
                    slot_name: "CarBattery".to_string(),
                    classname: "CarBattery".to_string(),
                    health01: 0.95,
                    is_attached: true,
                },
                VanillaVehiclePart {
                    slot_name: "HatchbackHood".to_string(),
                    classname: "HatchbackHood".to_string(),
                    health01: 0.6,
                    is_attached: true,
                },
            ],
            trunk_cargo: vec![VanillaCeChildItem {
                persistent_id: [77, 88, 99, 100],
                classname: "CanisterGasoline".to_string(),
                health01: 1.0,
                quantity: Some(15000.0),
                wetness01: 0.0,
                is_attachment: false,
            }],
        }],
    };

    let encoded = vbin.encode().expect("encode vehicles.bin");
    assert_eq!(VanillaVehiclesBin::decode(&encoded).expect("decode"), vbin);

    vbin.save(dir.path()).expect("save gen1");
    let mut vbin2 = vbin.clone();
    vbin2.world_time_sec = 100_500;
    vbin2.save(dir.path()).expect("save gen2");
    let primary = vehicles_bin_path(dir.path());
    assert!(vanilla_backup_path_for(&primary, 1).exists());
    assert_eq!(VanillaVehiclesBin::open(dir.path()).unwrap(), vbin2);

    // Corruption guards: truncated, bad magic, NaN float, zero persistent_id, flipped CRC.
    assert!(matches!(
        VanillaVehiclesBin::decode(&encoded[..10]),
        Err(VanillaCeError::Truncated { .. })
    ));
    let mut bad_crc = encoded.clone();
    bad_crc[12] ^= 1;
    assert!(matches!(
        VanillaVehiclesBin::decode(&bad_crc),
        Err(VanillaCeError::ChecksumMismatch { .. })
    ));

    let mut bad_nan = vbin.clone();
    bad_nan.vehicles[0].fluids.fuel_l = f32::NAN;
    assert!(matches!(
        bad_nan.encode(),
        Err(VanillaCeError::InvalidEntry { .. })
    ));

    let mut bad_pid = vbin.clone();
    bad_pid.vehicles[0].persistent_id = [0, 0, 0, 0];
    assert!(matches!(
        bad_pid.encode(),
        Err(VanillaCeError::InvalidEntry { .. })
    ));
}

#[test]
fn migrator_vanilla_to_rust_to_vanilla_full_roundtrip_and_sqlite3_check() {
    let vanilla_src = TempDir::new("mig_v2r2v_src");
    let rust_mid = TempDir::new("mig_v2r2v_rust");
    let vanilla_dst = TempDir::new("mig_v2r2v_dst");

    // 1. Seed players.db with legacy Base64 UIDs and an overflow-spanning 16 KiB blob
    //    (using real external SQLite when available, else pure-Rust SqlitePlayersDb).
    let big_char_blob = make_blob_v2(0x6A, (0..16_384u32).map(|i| (i % 239) as u8).collect());
    let small_char_blob = make_blob_v2(0x68, b"coastal-freshie".to_vec());
    let src_db_path = vanilla_src.path().join(DB_FILE_NAME);
    if let Some(engine) = find_sqlite_engine() {
        let seed_sql = format!(
            "PRAGMA auto_vacuum = NONE;\n\
             CREATE TABLE DB_Versions ( Id INTEGER PRIMARY KEY NOT NULL, Structure INTEGER NOT NULL DEFAULT 0 );\n\
             INSERT INTO DB_Versions (Id, Structure) VALUES (1, 0);\n\
             CREATE TABLE Players ( Id INTEGER PRIMARY KEY NOT NULL, Alive INTEGER NOT NULL, UID CHAR(64) UNIQUE NOT NULL, Data BLOB NULL );\n\
             INSERT INTO Players (Id, Alive, UID, Data) VALUES (1, 1, 'legacy+alpha/1=', X'{}');\n\
             INSERT INTO Players (Id, Alive, UID, Data) VALUES (5, 0, 'legacy+dead/5==', NULL);\n\
             INSERT INTO Players (Id, Alive, UID, Data) VALUES (12, 1, 'clean-bravo_12=', X'{}');\n\
             PRAGMA integrity_check;",
            hex_upper(&big_char_blob),
            hex_upper(&small_char_blob),
        );
        assert_eq!(
            run_sqlite_with_engine(engine, &src_db_path, &seed_sql).trim(),
            "ok"
        );
    } else {
        let mut seed_db = SqlitePlayersDb::open(vanilla_src.path()).expect("seed sqlite db");
        seed_db
            .replace_rows(
                (1, 0),
                vec![
                    PlayerDbRow {
                        id: 1,
                        alive: true,
                        uid: "legacy+alpha/1=".to_string(),
                        data: Some(big_char_blob.clone()),
                    },
                    PlayerDbRow {
                        id: 5,
                        alive: false,
                        uid: "legacy+dead/5==".to_string(),
                        data: None,
                    },
                    PlayerDbRow {
                        id: 12,
                        alive: true,
                        uid: "clean-bravo_12=".to_string(),
                        data: Some(small_char_blob.clone()),
                    },
                ],
            )
            .expect("seed rows");
    }

    // 2. Seed Vanilla data/types.bin and data/vehicles.bin.
    let src_types = VanillaTypesBin {
        format_version: 1,
        world_time_sec: 44_444,
        type_entries: vec![
            VanillaCeTypeEntry {
                classname: "M4A1".to_string(),
                nominal: 5,
                spawned: 1,
                queued: 0,
                lifetime_sec: 14_400,
                restock_sec: 1800,
            },
            VanillaCeTypeEntry {
                classname: "WoodenCrate".to_string(),
                nominal: 0,
                spawned: 1,
                queued: 0,
                lifetime_sec: 3_888_000,
                restock_sec: 0,
            },
        ],
        items: vec![
            VanillaCeItemRecord {
                persistent_id: [0xCAFE_0001, 0xBEEF_0002, 0x1234_5678, 0x9ABC_DEF0],
                kind: VanillaCeItemKind::DynamicLoot,
                classname: "M4A1".to_string(),
                position: [4500.0, 339.0, 10200.0],
                orientation: [0.75, 0.12, -0.08],
                health01: 0.92,
                quantity: None,
                wetness01: 0.2,
                lifetime_sec: 28_800,
                state_flags: 0x05,
                children: vec![VanillaCeChildItem {
                    persistent_id: [10, 20, 30, 40],
                    classname: "ACOGOptic".to_string(),
                    health01: 1.0,
                    quantity: None,
                    wetness01: 0.1,
                    is_attachment: true,
                }],
                extra_payload: Vec::new(),
            },
            VanillaCeItemRecord {
                persistent_id: [0xDEAD_0010, 0xBEEF_0020, 0x4444_0030, 0x8888_0040],
                kind: VanillaCeItemKind::StashContainer,
                classname: "WoodenCrate".to_string(),
                position: [6100.5, 18.25, 2200.75],
                orientation: [2.1, 0.0, 0.0],
                health01: 0.88,
                quantity: None,
                wetness01: 0.05,
                lifetime_sec: 3_888_000,
                state_flags: 0x01,
                children: vec![
                    VanillaCeChildItem {
                        persistent_id: [11, 12, 13, 14],
                        classname: "TacticalBaconCan".to_string(),
                        health01: 0.95,
                        quantity: Some(80.0),
                        wetness01: 0.0,
                        is_attachment: false,
                    },
                    VanillaCeChildItem {
                        persistent_id: [21, 22, 23, 24],
                        classname: "BandageDressing".to_string(),
                        health01: 1.0,
                        quantity: Some(4.0),
                        wetness01: 0.0,
                        is_attachment: false,
                    },
                ],
                extra_payload: Vec::new(),
            },
        ],
    };
    src_types.save(vanilla_src.path()).expect("save src types.bin");

    let src_vehicles = VanillaVehiclesBin {
        format_version: 1,
        world_time_sec: 44_444,
        vehicles: vec![VanillaVehicleRecord {
            persistent_id: [0x5500_0001, 0x6600_0002, 0x7700_0003, 0x8800_0004],
            classname: "CivilianSedan".to_string(),
            position: [5200.0, 45.0, 3100.0],
            orientation: [2.75, 0.05, -0.03],
            health01: 0.81,
            engine_health01: 0.93,
            lifetime_sec: 1_234_567,
            state_flags: 0x02,
            headlights_on: true,
            doors_open_mask: 0b0101,
            fluids: VanillaVehicleFluids {
                fuel_l: 31.5,
                oil_l: 3.1,
                coolant_l: 9.75,
                brake_l: 0.65,
            },
            has_battery: true,
            battery_health01: 0.9,
            has_ignition_plug: true,
            ignition_plug_health01: 0.77,
            has_radiator: true,
            radiator_health01: 0.84,
            wheel_healths: vec![1.0, 0.75, 0.5, 0.95],
            attached_parts: vec![VanillaVehiclePart {
                slot_name: "CivSedanDoors_Driver".to_string(),
                classname: "CivSedanDoors_Driver".to_string(),
                health01: 0.82,
                is_attached: true,
            }],
            trunk_cargo: vec![VanillaCeChildItem {
                persistent_id: [301, 302, 303, 304],
                classname: "TireRepairKit".to_string(),
                health01: 0.75,
                quantity: Some(60.0),
                wetness01: 0.0,
                is_attachment: false,
            }],
        }],
    };
    src_vehicles
        .save(vanilla_src.path())
        .expect("save src vehicles.bin");

    // 3. Vanilla -> Rust migration.
    let imp = import_vanilla_storage(vanilla_src.path(), rust_mid.path())
        .expect("import vanilla storage");
    assert!(imp.players_db_present);
    assert!(imp.types_bin_present);
    assert!(imp.vehicles_bin_present);
    assert_eq!(imp.players_migrated, 3);
    assert_eq!(imp.legacy_uids_normalized, 2);
    assert_eq!(imp.type_entries_migrated, 2);
    assert_eq!(imp.world_items_migrated, 2);
    assert_eq!(imp.containers_migrated, 1);
    assert_eq!(imp.vehicles_migrated, 1);

    // Verify Rust players.bin & world_objects.bin are readable by stock Rust stores + payload decoders.
    let rust_players = FilePlayersDb::open(rust_mid.path()).expect("open rust players.bin");
    assert_eq!(rust_players.row_count(), 3);
    assert_eq!(rust_players.row(1).unwrap().uid, "legacy-alpha_1=");
    assert_eq!(
        rust_players.load_blob(1).unwrap(),
        LoadBlobOutcome::Loaded {
            data: big_char_blob.clone()
        }
    );
    assert_eq!(rust_players.row(5).unwrap().uid, "legacy-dead_5==");
    assert_eq!(rust_players.load_blob(5).unwrap(), LoadBlobOutcome::NotAlive);

    let rust_world = WorldObjectStore::open(rust_mid.path()).expect("open rust world_objects.bin");
    assert_eq!(rust_world.len(), 3);
    let crate_obj = rust_world
        .snapshot_sorted()
        .into_iter()
        .find(|o| o.classname == "WoodenCrate")
        .expect("WoodenCrate migrated");
    assert_eq!(crate_obj.kind, WorldObjectKind::StashContainer);
    let (wet, qty, children) =
        decode_world_container_payload(&crate_obj.payload).expect("CT01 decodes cleanly");
    assert!((wet - 0.05).abs() < 1e-5);
    assert_eq!(qty, None);
    assert_eq!(children.len(), 2);
    assert_eq!(children[0].classname, "TacticalBaconCan");

    let sedan_obj = rust_world
        .snapshot_sorted()
        .into_iter()
        .find(|o| o.classname == "CivilianSedan")
        .expect("CivilianSedan migrated");
    assert_eq!(sedan_obj.kind, WorldObjectKind::Vehicle);
    let vh_snap = decode_vehicle_payload(&sedan_obj.payload).expect("VH01 decodes cleanly");
    assert!((vh_snap.fuel_l - 31.5).abs() < 1e-4);
    assert!(vh_snap.headlights_on);
    assert_eq!(vh_snap.doors_open_mask, 0b0101);
    assert_eq!(vh_snap.wheel_healths, vec![1.0, 0.75, 0.5, 0.95]);

    // 4. Rust -> Vanilla export & verify lossless round-trip!
    let exp = export_vanilla_storage(rust_mid.path(), vanilla_dst.path())
        .expect("export vanilla storage");
    assert!(exp.players_db_present);
    assert!(exp.types_bin_present);
    assert!(exp.vehicles_bin_present);
    assert_eq!(exp.players_migrated, 3);
    assert_eq!(exp.world_items_migrated, 2);
    assert_eq!(exp.containers_migrated, 1);
    assert_eq!(exp.vehicles_migrated, 1);

    let dst_db_path = vanilla_dst.path().join(DB_FILE_NAME);
    assert_sqlite_integrity_if_available(&dst_db_path);
    let dst_sqlite = SqlitePlayersDb::open(vanilla_dst.path()).expect("open exported players.db");
    assert_eq!(dst_sqlite.row_count(), 3);
    assert_eq!(dst_sqlite.row(1).unwrap().uid, "legacy-alpha_1=");
    assert_eq!(
        dst_sqlite.row(1).unwrap().data.as_deref(),
        Some(big_char_blob.as_slice())
    );
    assert_eq!(dst_sqlite.row(12).unwrap().data.as_deref(), Some(small_char_blob.as_slice()));

    let mut dst_types = VanillaTypesBin::open(vanilla_dst.path()).expect("open exported types.bin");
    let mut expected_items = src_types.items.clone();
    dst_types.items.sort_by_key(|i| i.persistent_id);
    expected_items.sort_by_key(|i| i.persistent_id);
    assert_eq!(dst_types.items, expected_items);

    let dst_vehicles =
        VanillaVehiclesBin::open(vanilla_dst.path()).expect("open exported vehicles.bin");
    assert_eq!(dst_vehicles.vehicles, src_vehicles.vehicles);
}

#[test]
fn migrator_rust_to_vanilla_to_rust_bit_exact_roundtrip() {
    let rust_src = TempDir::new("mig_r2v2r_src");
    let vanilla_mid = TempDir::new("mig_r2v2r_van");
    let rust_dst = TempDir::new("mig_r2v2r_dst");

    // Seed FilePlayersDb.
    let mut pdb = FilePlayersDb::open(rust_src.path()).expect("open src players.bin");
    let p1 = pdb.lookup_or_create_by_uid("rust-player-1").unwrap().id();
    pdb.save_player(p1, &make_blob_v2(0x6A, b"gear-alpha".to_vec()))
        .unwrap();
    let p2 = pdb.lookup_or_create_by_uid("rust-player-2").unwrap().id();
    pdb.kill_player(p2).unwrap();

    // Seed WorldObjectStore with all 6 WorldObjectKind variants!
    let mut wstore = WorldObjectStore::open(rust_src.path()).expect("open src world_objects.bin");
    wstore.set_auto_flush(false);

    let mut car = VehicleRuntimeState::new_with_defaults(
        7001,
        "OffroadHatchback",
        [6500.0, 10.0, 2500.0],
        0.75,
    );
    car.fluids.fuel_l = 18.25;
    car.headlights_on = true;
    car.parts.doors_open_mask = 0b01;
    car.parts.wheel_healths = vec![1.0, 0.9, 0.6, 0.8];

    let objects = vec![
        PersistedWorldObject {
            object_id: 1001,
            kind: WorldObjectKind::DynamicLoot,
            classname: "SodaCan_Cola".to_string(),
            position: [100.0, 5.0, 200.0],
            yaw: 0.25,
            health01: 0.95,
            state_flags: 0,
            payload: encode_world_container_payload(0.1, Some(100.0), &[]),
        },
        PersistedWorldObject {
            object_id: 1002,
            kind: WorldObjectKind::DynamicLoot,
            classname: "AK74".to_string(),
            position: [102.0, 5.0, 204.0],
            yaw: 1.5,
            health01: 0.8,
            state_flags: 2,
            payload: encode_world_weapon_payload(true, false, 1, 0.85, 29, 9999),
        },
        PersistedWorldObject {
            object_id: 2001,
            kind: WorldObjectKind::StashContainer,
            classname: "SeaChest".to_string(),
            position: [300.0, 12.0, 400.0],
            yaw: 2.0,
            health01: 1.0,
            state_flags: 1,
            payload: encode_world_container_payload(
                0.0,
                None,
                &[PersistedChildItem {
                    classname: "M4A1".to_string(),
                    health01: 0.9,
                    quantity: None,
                    wetness01: 0.0,
                    is_attachment: false,
                }],
            ),
        },
        PersistedWorldObject {
            object_id: 3001,
            kind: WorldObjectKind::DoorState,
            classname: "Land_House_1W01".to_string(),
            position: [500.0, 15.0, 600.0],
            yaw: 0.0,
            health01: 1.0,
            state_flags: 0x05,
            payload: Vec::new(),
        },
        PersistedWorldObject {
            object_id: 4001,
            kind: WorldObjectKind::Fireplace,
            classname: "Fireplace".to_string(),
            position: [700.0, 20.0, 800.0],
            yaw: 0.4,
            health01: 1.0,
            state_flags: 0,
            payload: encode_world_fireplace_payload(true, true, false, true, false, 2, 120.0, 30.0, 0.0),
        },
        PersistedWorldObject {
            object_id: 5001,
            kind: WorldObjectKind::BaseStructure,
            classname: "Fence".to_string(),
            position: [900.0, 25.0, 1000.0],
            yaw: 3.0,
            health01: 0.75,
            state_flags: 0,
            payload: encode_world_base_structure_payload(1, 2, 3, 1, true, false, Some((8888, 4, 1337, true))),
        },
        PersistedWorldObject {
            object_id: 7001,
            kind: WorldObjectKind::Vehicle,
            classname: "OffroadHatchback".to_string(),
            position: [6500.0, 10.0, 2500.0],
            yaw: 0.75,
            health01: 1.0,
            state_flags: 0,
            payload: encode_vehicle_payload(&car),
        },
    ];
    for obj in &objects {
        wstore.upsert(obj.clone()).unwrap();
    }
    wstore.flush().unwrap();

    // Rust -> Vanilla
    let exp = VanillaStorageMigrator::export_vanilla_storage(rust_src.path(), vanilla_mid.path())
        .expect("export rust -> vanilla");
    assert_eq!(exp.players_migrated, 2);
    assert_eq!(exp.world_items_migrated, 6);
    assert_eq!(exp.containers_migrated, 1);
    assert_eq!(exp.vehicles_migrated, 1);
    assert_sqlite_integrity_if_available(&vanilla_mid.path().join(DB_FILE_NAME));

    // Vanilla -> Rust
    let imp = VanillaStorageMigrator::import_vanilla_storage(vanilla_mid.path(), rust_dst.path())
        .expect("import vanilla -> rust");
    assert_eq!(imp.players_migrated, 2);
    assert_eq!(imp.world_items_migrated, 6);
    assert_eq!(imp.containers_migrated, 1);
    assert_eq!(imp.vehicles_migrated, 1);

    let dst_pdb = FilePlayersDb::open(rust_dst.path()).expect("open dst players.bin");
    assert_eq!(dst_pdb.export_json().unwrap(), pdb.export_json().unwrap());

    let dst_wstore = WorldObjectStore::open(rust_dst.path()).expect("open dst world_objects.bin");
    assert_eq!(dst_wstore.snapshot_sorted(), wstore.snapshot_sorted());

    // Verify all specialized decoders still work cleanly after round-trip.
    assert!(decode_world_weapon_payload(&dst_wstore.get(1002).unwrap().payload).is_some());
    assert!(decode_world_fireplace_payload(&dst_wstore.get(4001).unwrap().payload).is_some());
    assert!(decode_world_base_structure_payload(&dst_wstore.get(5001).unwrap().payload).is_some());
    assert!(decode_vehicle_payload(&dst_wstore.get(7001).unwrap().payload).is_some());
}

#[test]
fn migrator_handles_missing_optional_files_gracefully() {
    // 1. Empty vanilla dir -> clean empty Rust storage.
    let empty_van = TempDir::new("mig_empty_van");
    let rust_out = TempDir::new("mig_empty_rust_out");
    let imp = import_vanilla_storage(empty_van.path(), rust_out.path()).expect("import empty");
    assert!(!imp.players_db_present);
    assert!(!imp.types_bin_present);
    assert!(!imp.vehicles_bin_present);
    assert_eq!(imp.players_migrated, 0);
    assert_eq!(imp.world_items_migrated, 0);
    assert_eq!(imp.vehicles_migrated, 0);
    assert!(rust_out.path().join(PLAYERS_BIN_FILENAME).exists());
    assert!(rust_out.path().join(WORLD_OBJECTS_FILENAME).exists());

    // 2. Vanilla dir with ONLY players.db (no data/ directory at all).
    let players_only_van = TempDir::new("mig_players_only");
    let rust_players_only = TempDir::new("mig_players_only_out");
    {
        let mut db = SqlitePlayersDb::open(players_only_van.path()).unwrap();
        let id = db.lookup_or_create_by_uid("solo+player/1=").unwrap().id();
        db.save_player(id, &make_blob_v2(0x6A, b"solo".to_vec()))
            .unwrap();
    }
    let imp2 =
        import_vanilla_storage(players_only_van.path(), rust_players_only.path()).expect("import");
    assert!(imp2.players_db_present);
    assert!(!imp2.types_bin_present);
    assert!(!imp2.vehicles_bin_present);
    assert_eq!(imp2.players_migrated, 1);

    // 3. Empty Rust dir -> clean empty Vanilla storage passing sqlite3 integrity_check.
    let empty_rust = TempDir::new("mig_empty_rust");
    let van_out = TempDir::new("mig_empty_van_out");
    let exp = export_vanilla_storage(empty_rust.path(), van_out.path()).expect("export empty");
    assert!(!exp.players_db_present);
    assert!(!exp.types_bin_present);
    assert!(!exp.vehicles_bin_present);
    assert_sqlite_integrity_if_available(&van_out.path().join(DB_FILE_NAME));
    assert!(types_bin_path(van_out.path()).exists());
    assert!(vehicles_bin_path(van_out.path()).exists());
    assert_eq!(
        VanillaTypesBin::open(van_out.path()).unwrap().items.len(),
        0
    );
    assert_eq!(
        VanillaVehiclesBin::open(van_out.path())
            .unwrap()
            .vehicles
            .len(),
        0
    );

    // Silence unused import warning for DEFAULT_ITEM_LIFETIME_SEC when validating default constants.
    assert_eq!(DEFAULT_ITEM_LIFETIME_SEC, 14_400);
}

#[test]
fn sqlite_store_depth3_index_and_table_btree_passes_real_sqlite3_integrity_check() {
    let dir = TempDir::new("sqlite_depth3");
    let db_path = dir.path().join(DB_FILE_NAME);

    // 4,000 rows with 64-byte UIDs force a 3-level index B-tree (root 0x02 -> interior 0x02 -> leaf 0x0A)
    // and multi-page table B-tree (0x05 -> 0x0D).
    let mut rows = Vec::with_capacity(4_000);
    for i in 1..=4_000i64 {
        let uid = format!("depth3_survivor_uid_padded_to_exact_64_chars_aaaaaaaaaaa_{i:07}");
        assert_eq!(uid.len(), 64);
        rows.push(PlayerDbRow {
            id: i,
            alive: i % 2 == 1,
            uid,
            data: if i % 2 == 1 {
                Some(make_blob_v2(0x6A, vec![(i & 0xFF) as u8; 24]))
            } else {
                None
            },
        });
    }

    let mut db = SqlitePlayersDb::open(dir.path()).expect("open");
    db.set_auto_flush(false);
    db.replace_rows((1, 0), rows.clone()).expect("replace 4000 rows");
    db.flush().expect("flush depth-3 db");

    // Verify multiple 0x02 index interior pages exist (proving depth >= 3!).
    let raw = fs::read(&db_path).expect("read players.db");
    let index_interior_count = raw
        .as_chunks::<SQLITE_PAGE_SIZE>()
        .0
        .iter()
        .skip(1)
        .filter(|p| p[0] == 0x02)
        .count();
    assert!(
        index_interior_count >= 3,
        "expected >= 3 index interior (0x02) pages for depth-3 index B-tree, got {index_interior_count}"
    );

    if let Some(check) = try_run_sqlite3(&db_path, "PRAGMA integrity_check;") {
        assert_eq!(check.trim(), "ok");
        assert_eq!(
            try_run_sqlite3(
                &db_path,
                "SELECT count(*), min(Id), max(Id) FROM Players;"
            )
            .unwrap()
            .trim(),
            "4000|1|4000"
        );
        // Point lookup through the depth-3 index B-tree.
        assert_eq!(
            try_run_sqlite3(
                &db_path,
                "SELECT Id FROM Players WHERE UID='depth3_survivor_uid_padded_to_exact_64_chars_aaaaaaaaaaa_0002750';"
            )
            .unwrap()
            .trim(),
            "2750"
        );
    }

    // Verify in-place migration inside a single storage_1 directory also works seamlessly.
    let imp = VanillaStorageMigrator::import_vanilla_storage(dir.path(), dir.path())
        .expect("in-place import");
    assert_eq!(imp.players_migrated, 4_000);
    let reopened = SqlitePlayersDb::open(dir.path()).expect("reopen depth-3 db");
    assert_eq!(reopened.rows_sorted(), rows);
}

#[test]
fn sqlite_store_rejects_oversized_db_before_overwriting_existing_file() {
    let dir = TempDir::new("sqlite_size_ceiling");
    let db_path = dir.path().join(DB_FILE_NAME);
    let bak1_path = dir.path().join(format!("{DB_FILE_NAME}.bak.1"));

    let mut db = SqlitePlayersDb::open(dir.path()).expect("open");
    db.set_auto_flush(false);
    let seed_id = db.lookup_or_create_by_uid("seed_survivor").expect("seed").id();
    let seed_blob = make_blob_v2(0x6A, vec![0x42; 64]);
    db.save_player(seed_id, &seed_blob).expect("save seed");
    db.flush().expect("flush #1");

    // Mutate and flush #2 so both players.db and players.db.bak.1 exist on disk.
    let second_id = db.lookup_or_create_by_uid("second_survivor").expect("second").id();
    db.save_player(second_id, &make_blob_v2(0x6A, vec![0x77; 32]))
        .expect("save second");
    db.flush().expect("flush #2");

    let saved_db_bytes = fs::read(&db_path).expect("read existing players.db");
    let saved_bak1_bytes = fs::read(&bak1_path).expect("read existing players.db.bak.1");

    // 256 rows * 1 MiB blob = 256 MiB raw data (< MAX_SQLITE_ROWS), which exceeds
    // MAX_SQLITE_FILE_BYTES (256 MiB) once SQLite page/index/overflow overhead is included.
    let mut oversized_rows = Vec::with_capacity(256);
    for i in 1..=256i64 {
        oversized_rows.push(PlayerDbRow {
            id: i,
            alive: true,
            uid: format!("oversize_uid_{i:04}"),
            data: Some(vec![0x5Au8; MAX_CHARACTER_BLOB_BYTES]),
        });
    }
    db.replace_rows((1, 0), oversized_rows)
        .expect("in-memory rows fit below MAX_SQLITE_ROWS");

    assert!(matches!(
        db.encode_sqlite_bytes(),
        Err(SqliteStorageError::FileTooLarge {
            max: MAX_SQLITE_FILE_BYTES,
            ..
        })
    ));
    assert!(matches!(
        db.flush(),
        Err(SqliteStorageError::FileTooLarge {
            max: MAX_SQLITE_FILE_BYTES,
            ..
        })
    ));

    // Existing on-disk DB and backups must be completely untouched and still reopen cleanly.
    assert_eq!(fs::read(&db_path).expect("read db after failed flush"), saved_db_bytes);
    assert_eq!(
        fs::read(&bak1_path).expect("read bak1 after failed flush"),
        saved_bak1_bytes
    );
    let reopened = SqlitePlayersDb::open(dir.path()).expect("reopen intact db");
    assert_eq!(reopened.row_count(), 2);
    assert_eq!(reopened.row(seed_id).unwrap().data.as_deref(), Some(seed_blob.as_slice()));
}

