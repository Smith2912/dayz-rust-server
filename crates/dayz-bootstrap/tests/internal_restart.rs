//! Offline restart fixture with a private, timestamp-free JSON record.

#![cfg(any(windows, target_os = "linux"))]

use dayz_bootstrap::read_bounded;
use dayz_session::{SessionId, SessionRegistry};
use dayz_world::disposable_play::{CharacterSlot, DisposablePlay, ItemId, PlayError};
use serde::{Deserialize, Serialize};
use std::env;
use std::fs::{self, File};
use std::io::{self, Write};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::process::{self, Child, Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const POSITION: [i32; 3] = [-23, 9, 117];
const ITEM: u32 = 701;
const RECORD_LIMIT: usize = 128;
const RECORD_FILE: &str = "fixture-character.json";
const RESTORED_FILE: &str = "restored-character.json";
const SCRATCH_ENV: &str = "DAYZ_INTERNAL_RESTART_SCRATCH";

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct CharacterRecord {
    position: [i32; 3],
    inventory_item: u32,
}

impl CharacterRecord {
    fn from_slot(slot: &CharacterSlot) -> Self {
        Self {
            position: slot.position().unwrap(),
            inventory_item: slot.inventory_item().unwrap(),
        }
    }
}

fn write_record(path: &Path, record: &CharacterRecord) -> io::Result<()> {
    let bytes = serde_json::to_vec(record).map_err(io::Error::other)?;
    File::create_new(path)?.write_all(&bytes)
}

fn read_record(path: &Path) -> io::Result<CharacterRecord> {
    let bytes = read_bounded(File::open(path)?, RECORD_LIMIT)?;
    serde_json::from_slice(&bytes).map_err(io::Error::other)
}

static NEXT_SCRATCH_ID: AtomicU64 = AtomicU64::new(0);

struct Scratch(PathBuf);

impl Scratch {
    fn new() -> Self {
        let suffix = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let seq = NEXT_SCRATCH_ID.fetch_add(1, Ordering::Relaxed);
        let path = Path::new(env!("CARGO_TARGET_TMPDIR"))
            .join(format!("internal-restart-{}-{suffix}-{seq}", process::id()));
        fs::create_dir(&path).unwrap();
        Self(path)
    }

    fn record_path(&self) -> PathBuf {
        self.0.join(RECORD_FILE)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_file(self.record_path());
        let _ = fs::remove_file(self.0.join(RESTORED_FILE));
        let _ = fs::remove_dir(&self.0);
    }
}

fn persist_character(
    path: &Path,
    peer: SocketAddr,
    initial: &CharacterRecord,
) -> (SessionId, ItemId) {
    let mut sessions = SessionRegistry::new(1).unwrap();
    let session = sessions.admit(peer, CharacterSlot::default()).unwrap();
    let slot = sessions.get_mut(session).unwrap();
    let mut world = DisposablePlay::new(initial.position, initial.inventory_item);
    let item = world.item_id();
    world.spawn(slot).unwrap();
    world.pickup(slot, &item).unwrap();
    write_record(path, &CharacterRecord::from_slot(slot)).unwrap();
    // The registry, character and world drop here. Only stale handles leave.
    (session, item)
}

#[test]
fn picked_up_character_reloads_under_a_fresh_registry() {
    let scratch = Scratch::new();
    let path = scratch.record_path();
    let peer = SocketAddr::from(([127, 0, 0, 1], 4000));
    let initial = CharacterRecord {
        position: POSITION,
        inventory_item: ITEM,
    };
    let (old_session, old_item) = persist_character(&path, peer, &initial);

    let replacement = CharacterRecord {
        position: [0; 3],
        inventory_item: 0,
    };
    assert_eq!(
        write_record(&path, &replacement).unwrap_err().kind(),
        io::ErrorKind::AlreadyExists
    );

    let mut sessions = SessionRegistry::new(1).unwrap();
    let session = sessions.admit(peer, CharacterSlot::default()).unwrap();
    assert!(sessions.get_mut(old_session).is_none());
    let slot = sessions.get_mut(session).unwrap();
    assert_eq!(slot.position(), None);
    assert_eq!(slot.inventory_item(), None);

    let record = read_record(&path).unwrap();
    // Reconstruct through existing fixture operations using the reopened bytes.
    let mut world = DisposablePlay::new(record.position, record.inventory_item);
    world.spawn(slot).unwrap();
    assert_eq!(world.pickup(slot, &old_item), Err(PlayError::ForeignItem));
    assert_eq!(slot.inventory_item(), None);
    world.pickup(slot, &world.item_id()).unwrap();

    assert_eq!(slot.position(), Some(POSITION));
    assert_eq!(slot.inventory_item(), Some(ITEM));
    assert_eq!(world.world_item(), None);
}

#[test]
fn picked_up_character_reloads_in_a_separate_process() {
    let scratch = Scratch::new();
    let writer = run_restart_child("restart_writer_child", &scratch);
    // Keep the exited writer's Windows process handle alive through the read.
    let reader = run_restart_child("restart_reader_child", &scratch);
    assert_ne!(writer.id(), process::id());
    assert_ne!(reader.id(), process::id());
    assert_ne!(writer.id(), reader.id());

    let restored = read_record(&scratch.0.join(RESTORED_FILE)).unwrap();
    assert_eq!(restored, writer_record(writer.id()));
    println!(
        "restart parent pid={} observed position={:?} inventory_item={}",
        process::id(),
        restored.position,
        restored.inventory_item
    );
}

fn writer_record(pid: u32) -> CharacterRecord {
    let offset = i32::try_from(pid % 10_000).unwrap();
    CharacterRecord {
        position: [-100 - offset, 20 + offset, 300 + 2 * offset],
        inventory_item: pid,
    }
}

#[test]
#[ignore = "entry point for the separate-process restart fixture"]
fn restart_writer_child() {
    let dir = child_scratch();
    let peer = SocketAddr::from(([127, 0, 0, 1], 4000));
    persist_character(&dir.join(RECORD_FILE), peer, &writer_record(process::id()));
}

#[test]
#[ignore = "entry point for the separate-process restart fixture"]
fn restart_reader_child() {
    let dir = child_scratch();
    let record = read_record(&dir.join(RECORD_FILE)).unwrap();
    let peer = SocketAddr::from(([127, 0, 0, 1], 4000));
    let mut sessions = SessionRegistry::new(1).unwrap();
    let session = sessions.admit(peer, CharacterSlot::default()).unwrap();
    let slot = sessions.get_mut(session).unwrap();
    assert_eq!(slot.position(), None);
    assert_eq!(slot.inventory_item(), None);

    let mut world = DisposablePlay::new(record.position, record.inventory_item);
    world.spawn(slot).unwrap();
    world.pickup(slot, &world.item_id()).unwrap();
    assert_eq!(world.world_item(), None);
    write_record(&dir.join(RESTORED_FILE), &CharacterRecord::from_slot(slot)).unwrap();
}

fn child_scratch() -> PathBuf {
    let dir = PathBuf::from(env::var_os(SCRATCH_ENV).expect("restart child requires scratch"));
    assert_eq!(dir.parent(), Some(Path::new(env!("CARGO_TARGET_TMPDIR"))));
    assert!(dir.is_dir());
    dir
}

fn run_restart_child(selector: &str, scratch: &Scratch) -> Child {
    let mut child = Command::new(env::current_exe().unwrap())
        .args(["--ignored", "--exact", selector, "--nocapture"])
        .env_clear()
        .env(SCRATCH_ENV, &scratch.0)
        .stdin(Stdio::null())
        .spawn()
        .unwrap_or_else(|err| panic!("could not spawn {selector}: {err}"));
    let pid = child.id();
    let status = match wait_for_child(&mut child, Duration::from_secs(15)) {
        Ok(Some(status)) => status,
        outcome => {
            let kill = child.kill();
            let settled = wait_for_child(&mut child, Duration::from_secs(5));
            panic!(
                "{selector} pid={pid} did not settle: {outcome:?}, kill={kill:?}, exit={settled:?}"
            );
        }
    };
    println!("{selector} pid={pid} exit={:?}", status.code());
    assert!(status.success(), "{selector} pid={pid} failed: {status}");
    child
}

fn wait_for_child(child: &mut Child, timeout: Duration) -> io::Result<Option<ExitStatus>> {
    let deadline = Instant::now() + timeout;
    loop {
        let status = child.try_wait()?;
        if status.is_some() || Instant::now() >= deadline {
            return Ok(status);
        }
        thread::sleep(Duration::from_millis(10));
    }
}
