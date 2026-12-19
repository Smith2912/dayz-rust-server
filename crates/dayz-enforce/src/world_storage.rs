//! Non-blocking crash-safe binary `DZWO01` world object persistence store
//! (`storage_1/world_objects.bin`) for dynamic loot, stashes, door states, and vehicles.

use crate::fast_hash::{FxHashMap, fx_hash_map_with_capacity, fx_hash_set_with_capacity};
use crate::storage_file::{
    DEFAULT_MAX_PERSISTENCE_BACKUPS, crc32_ieee, decode_hex, encode_hex,
    open_with_backup_recovery_or_autofix, write_atomic_bytes_with_backups,
};
use serde::{Deserialize, Serialize};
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

pub const WORLD_OBJECTS_FILENAME: &str = "world_objects.bin";
pub const WORLD_STORAGE_MAGIC: [u8; 6] = *b"DZWO01";
pub const WORLD_STORAGE_VERSION: u16 = 1;
pub const MAX_PERSISTED_WORLD_OBJECTS: usize = 250_000;
pub const MAX_WORLD_CLASSNAME_BYTES: usize = 256;
pub const MAX_WORLD_OBJECT_PAYLOAD_BYTES: usize = 64 * 1024;
pub const WORLD_JSON_SCHEMA: &str = "dayz-enforce.world_objects.v1";
/// 6B magic + 2B version + 4B count + 4B flags + 4B CRC-32 = 20B
const MIN_WORLD_FILE_LEN: usize = 20;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[repr(u8)]
pub enum WorldObjectKind {
    DynamicLoot = 0,
    StashContainer = 1,
    DoorState = 2,
    Vehicle = 3,
    Fireplace = 4,
    BaseStructure = 5,
}

impl WorldObjectKind {
    pub const fn as_u8(self) -> u8 {
        self as u8
    }

    pub const fn from_u8(v: u8) -> Option<Self> {
        match v {
            0 => Some(Self::DynamicLoot),
            1 => Some(Self::StashContainer),
            2 => Some(Self::DoorState),
            3 => Some(Self::Vehicle),
            4 => Some(Self::Fireplace),
            5 => Some(Self::BaseStructure),
            _ => None,
        }
    }
}

/// Compact persisted fireplace state payload stored inside `PersistedWorldObject::payload`.
pub fn encode_world_fireplace_payload(
    is_burning: bool,
    has_ashes: bool,
    is_oven: bool,
    has_stone_circle: bool,
    roof_above: bool,
    fire_state: i32,
    fuel_energy: f32,
    kindling_energy: f32,
    wetness01: f32,
) -> Vec<u8> {
    let mut out = Vec::with_capacity(21);
    out.extend_from_slice(b"FP01");
    let flags = u8::from(is_burning)
        | (u8::from(has_ashes) << 1)
        | (u8::from(is_oven) << 2)
        | (u8::from(has_stone_circle) << 3)
        | (u8::from(roof_above) << 4);
    out.push(flags);
    out.extend_from_slice(&fire_state.to_le_bytes());
    out.extend_from_slice(&fuel_energy.to_le_bytes());
    out.extend_from_slice(&kindling_energy.to_le_bytes());
    out.extend_from_slice(&wetness01.to_le_bytes());
    out
}

pub fn decode_world_fireplace_payload(
    payload: &[u8],
) -> Option<(bool, bool, bool, bool, bool, i32, f32, f32, f32)> {
    if payload.len() < 21 || &payload[0..4] != b"FP01" {
        return None;
    }
    let flags = payload[4];
    let fire_state = i32::from_le_bytes(payload[5..9].try_into().ok()?);
    let fuel = f32::from_le_bytes(payload[9..13].try_into().ok()?);
    let kindling = f32::from_le_bytes(payload[13..17].try_into().ok()?);
    let wet = f32::from_le_bytes(payload[17..21].try_into().ok()?);
    Some((
        (flags & 1) != 0,
        (flags & 2) != 0,
        (flags & 4) != 0,
        (flags & 8) != 0,
        (flags & 16) != 0,
        fire_state,
        fuel,
        kindling,
        wet,
    ))
}

/// Compact persisted base-structure & optional combo-lock payload stored inside `PersistedWorldObject::payload`.
#[allow(clippy::too_many_arguments)]
pub fn encode_world_base_structure_payload(
    sync_parts_01: i32,
    sync_parts_02: i32,
    sync_parts_03: i32,
    gate_state: i32,
    has_base: bool,
    is_opened: bool,
    lock_info: Option<(u64, u8, u32, bool)>,
) -> Vec<u8> {
    let mut out = Vec::with_capacity(38);
    out.extend_from_slice(b"BB01");
    out.extend_from_slice(&sync_parts_01.to_le_bytes());
    out.extend_from_slice(&sync_parts_02.to_le_bytes());
    out.extend_from_slice(&sync_parts_03.to_le_bytes());
    out.extend_from_slice(&gate_state.to_le_bytes());
    out.push(u8::from(has_base) | (u8::from(is_opened) << 1) | (u8::from(lock_info.is_some()) << 2));
    if let Some((lock_oid, digits, combo, is_locked)) = lock_info {
        out.extend_from_slice(&lock_oid.to_le_bytes());
        out.push(digits);
        out.extend_from_slice(&combo.to_le_bytes());
        out.push(u8::from(is_locked));
    }
    out
}

pub fn decode_world_base_structure_payload(
    payload: &[u8],
) -> Option<(i32, i32, i32, i32, bool, bool, Option<(u64, u8, u32, bool)>)> {
    if payload.len() < 21 || &payload[0..4] != b"BB01" {
        return None;
    }
    let p1 = i32::from_le_bytes(payload[4..8].try_into().ok()?);
    let p2 = i32::from_le_bytes(payload[8..12].try_into().ok()?);
    let p3 = i32::from_le_bytes(payload[12..16].try_into().ok()?);
    let gate = i32::from_le_bytes(payload[16..20].try_into().ok()?);
    let flags = payload[20];
    let has_base = (flags & 1) != 0;
    let is_opened = (flags & 2) != 0;
    let lock_info = if (flags & 4) != 0 && payload.len() >= 35 {
        let lock_oid = u64::from_le_bytes(payload[21..29].try_into().ok()?);
        let digits = payload[29];
        let combo = u32::from_le_bytes(payload[30..34].try_into().ok()?);
        let is_locked = payload[34] != 0;
        Some((lock_oid, digits, combo, is_locked))
    } else {
        None
    };
    Some((p1, p2, p3, gate, has_base, is_opened, lock_info))
}

/// Compact persisted firearm / magazine payload (`b"WP01"`).
pub fn encode_world_weapon_payload(
    chambered: bool,
    is_jammed: bool,
    fire_mode_idx: u8,
    durability_hp: f32,
    ammo_or_mag_count: u16,
    attached_mag_oid: u64,
) -> Vec<u8> {
    let mut out = Vec::with_capacity(21);
    out.extend_from_slice(b"WP01");
    out.push(u8::from(chambered) | (u8::from(is_jammed) << 1));
    out.push(fire_mode_idx);
    out.extend_from_slice(&durability_hp.to_le_bytes());
    out.extend_from_slice(&ammo_or_mag_count.to_le_bytes());
    out.extend_from_slice(&attached_mag_oid.to_le_bytes());
    out
}

pub fn decode_world_weapon_payload(
    payload: &[u8],
) -> Option<(bool, bool, u8, f32, u16, u64)> {
    if payload.len() < 20 || &payload[0..4] != b"WP01" {
        return None;
    }
    let flags = payload[4];
    let fire_mode = payload[5];
    let hp = f32::from_le_bytes(payload[6..10].try_into().ok()?);
    let ammo = u16::from_le_bytes(payload[10..12].try_into().ok()?);
    let mag_oid = u64::from_le_bytes(payload[12..20].try_into().ok()?);
    Some(((flags & 1) != 0, (flags & 2) != 0, fire_mode, hp, ammo, mag_oid))
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PersistedChildItem {
    pub classname: String,
    pub health01: f32,
    pub quantity: Option<f32>,
    pub wetness01: f32,
    pub is_attachment: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PersistedContainerChild {
    pub item: PersistedChildItem,
    pub food_stage: u8,
    pub ammo_count: Option<u16>,
    pub slot_id: i32,
    pub children: Vec<PersistedContainerChild>,
}

impl PersistedContainerChild {
    pub fn leaf(item: PersistedChildItem) -> Self {
        Self {
            item,
            food_stage: 0,
            ammo_count: None,
            slot_id: 0,
            children: Vec::new(),
        }
    }
}

const MAX_CONTAINER_TREE_DEPTH: usize = 16;
const MAX_CONTAINER_TREE_NODES: usize = 512;

fn has_nested_tree_data(children: &[PersistedContainerChild]) -> bool {
    children.iter().any(|c| {
        !c.children.is_empty() || c.food_stage != 0 || c.ammo_count.is_some() || c.slot_id != 0
    })
}

fn encode_child_item_fields(out: &mut Vec<u8>, child: &PersistedChildItem) {
    let cls_bytes = child.classname.as_bytes();
    let cls_len = cls_bytes.len().min(MAX_WORLD_CLASSNAME_BYTES);
    out.extend_from_slice(&(cls_len as u16).to_le_bytes());
    out.extend_from_slice(&cls_bytes[..cls_len]);
    out.extend_from_slice(&child.health01.clamp(0.0, 1.0).to_le_bytes());
    out.extend_from_slice(&child.wetness01.clamp(0.0, 1.0).to_le_bytes());
    out.push(u8::from(child.is_attachment));
    match child.quantity {
        Some(q) if q.is_finite() => {
            out.push(1);
            out.extend_from_slice(&q.to_le_bytes());
        }
        _ => {
            out.push(0);
            out.extend_from_slice(&0.0f32.to_le_bytes());
        }
    }
}

fn decode_child_item_fields(payload: &[u8], pos: &mut usize) -> Option<PersistedChildItem> {
    let cls_len = usize::from(u16::from_le_bytes(
        payload.get(*pos..*pos + 2)?.try_into().ok()?,
    ));
    *pos += 2;
    if cls_len == 0 || cls_len > MAX_WORLD_CLASSNAME_BYTES {
        return None;
    }
    let cls_slice = payload.get(*pos..*pos + cls_len)?;
    let classname = std::str::from_utf8(cls_slice).ok()?.to_owned();
    *pos += cls_len;
    let health01 = f32::from_le_bytes(payload.get(*pos..*pos + 4)?.try_into().ok()?);
    *pos += 4;
    let child_wet = f32::from_le_bytes(payload.get(*pos..*pos + 4)?.try_into().ok()?);
    *pos += 4;
    let is_attachment = *payload.get(*pos)? != 0;
    *pos += 1;
    let child_has_qty = *payload.get(*pos)? != 0;
    *pos += 1;
    let child_qty_val = f32::from_le_bytes(payload.get(*pos..*pos + 4)?.try_into().ok()?);
    *pos += 4;
    Some(PersistedChildItem {
        classname,
        health01,
        quantity: (child_has_qty && child_qty_val.is_finite()).then_some(child_qty_val),
        wetness01: child_wet,
        is_attachment,
    })
}

fn encode_nested_children(
    out: &mut Vec<u8>,
    children: &[PersistedContainerChild],
    depth: usize,
    budget: &mut usize,
) {
    if depth >= MAX_CONTAINER_TREE_DEPTH || *budget == 0 {
        out.extend_from_slice(&0u16.to_le_bytes());
        return;
    }
    let count = children.len().min(*budget).min(512);
    *budget -= count;
    out.extend_from_slice(&(count as u16).to_le_bytes());
    for node in &children[..count] {
        encode_child_item_fields(out, &node.item);
        out.push(node.food_stage);
        match node.ammo_count {
            Some(a) => {
                out.push(1);
                out.extend_from_slice(&a.to_le_bytes());
            }
            None => {
                out.push(0);
                out.extend_from_slice(&0u16.to_le_bytes());
            }
        }
        out.extend_from_slice(&node.slot_id.to_le_bytes());
        encode_nested_children(out, &node.children, depth + 1, budget);
    }
}

fn decode_nested_children(
    payload: &[u8],
    pos: &mut usize,
    depth: usize,
    budget: &mut usize,
) -> Option<Vec<PersistedContainerChild>> {
    if depth > MAX_CONTAINER_TREE_DEPTH {
        return None;
    }
    let count = usize::from(u16::from_le_bytes(
        payload.get(*pos..*pos + 2)?.try_into().ok()?,
    ));
    *pos += 2;
    if count > *budget {
        return None;
    }
    *budget -= count;
    let mut out = Vec::with_capacity(count);
    for _ in 0..count {
        let item = decode_child_item_fields(payload, pos)?;
        let food_stage = *payload.get(*pos)?;
        *pos += 1;
        let has_ammo = *payload.get(*pos)? != 0;
        *pos += 1;
        let ammo_val = u16::from_le_bytes(payload.get(*pos..*pos + 2)?.try_into().ok()?);
        *pos += 2;
        let slot_id = i32::from_le_bytes(payload.get(*pos..*pos + 4)?.try_into().ok()?);
        *pos += 4;
        let children = decode_nested_children(payload, pos, depth + 1, budget)?;
        out.push(PersistedContainerChild {
            item,
            food_stage,
            ammo_count: has_ammo.then_some(ammo_val),
            slot_id,
            children,
        });
    }
    Some(out)
}

/// Compact persisted container cargo/attachments/quantity/wetness payload (`b"CT01"`).
pub fn encode_world_container_payload(
    wetness01: f32,
    quantity: Option<f32>,
    children: &[PersistedChildItem],
) -> Vec<u8> {
    let mut out = Vec::with_capacity(16 + children.len() * 24);
    out.extend_from_slice(b"CT01");
    out.extend_from_slice(&wetness01.clamp(0.0, 1.0).to_le_bytes());
    match quantity {
        Some(q) if q.is_finite() => {
            out.push(1);
            out.extend_from_slice(&q.to_le_bytes());
        }
        _ => {
            out.push(0);
            out.extend_from_slice(&0.0f32.to_le_bytes());
        }
    }
    let count = children.len().min(512);
    out.extend_from_slice(&(count as u16).to_le_bytes());
    for child in &children[..count] {
        encode_child_item_fields(&mut out, child);
    }
    out
}

/// Encode `CT01` with an optional trailing `NC01` recursive nested-cargo block when nested
/// items or item metadata (`food_stage` / `ammo_count` / `slot_id`) are present.
pub fn encode_world_container_tree_payload(
    wetness01: f32,
    quantity: Option<f32>,
    children: &[PersistedContainerChild],
) -> Vec<u8> {
    let count = children.len().min(512);
    let direct: Vec<PersistedChildItem> = children[..count]
        .iter()
        .map(|c| c.item.clone())
        .collect();
    let mut out = encode_world_container_payload(wetness01, quantity, &direct);
    if !has_nested_tree_data(&children[..count]) {
        return out;
    }
    out.extend_from_slice(b"NC01");
    out.extend_from_slice(&(count as u16).to_le_bytes());
    let mut budget = MAX_CONTAINER_TREE_NODES.saturating_sub(count);
    for node in &children[..count] {
        out.push(node.food_stage);
        match node.ammo_count {
            Some(a) => {
                out.push(1);
                out.extend_from_slice(&a.to_le_bytes());
            }
            None => {
                out.push(0);
                out.extend_from_slice(&0u16.to_le_bytes());
            }
        }
        out.extend_from_slice(&node.slot_id.to_le_bytes());
        encode_nested_children(&mut out, &node.children, 1, &mut budget);
    }
    out
}

// A legacy WP01 record has a fixed 20-byte prefix. An optional CT01 suffix
// carries ground-item state while leaving the original metadata readable.
fn container_offset(payload: &[u8]) -> usize {
    if payload.starts_with(b"WP01") { 20 } else { 0 }
}

fn decode_ct01_with_end(
    payload: &[u8],
) -> Option<(f32, Option<f32>, Vec<PersistedChildItem>, usize)> {
    if payload.len() < 15 || &payload[0..4] != b"CT01" {
        return None;
    }
    let wetness01 = f32::from_le_bytes(payload[4..8].try_into().ok()?);
    let has_qty = payload[8] != 0;
    let qty_val = f32::from_le_bytes(payload[9..13].try_into().ok()?);
    let quantity = (has_qty && qty_val.is_finite()).then_some(qty_val);
    let count = usize::from(u16::from_le_bytes(payload[13..15].try_into().ok()?)).min(512);
    let mut pos = 15usize;
    let mut children = Vec::with_capacity(count);
    for _ in 0..count {
        children.push(decode_child_item_fields(payload, &mut pos)?);
    }
    Some((wetness01, quantity, children, pos))
}

pub fn decode_world_container_payload(
    payload: &[u8],
) -> Option<(f32, Option<f32>, Vec<PersistedChildItem>)> {
    let payload = payload.get(container_offset(payload)..)?;
    let (wetness01, quantity, children, _) = decode_ct01_with_end(payload)?;
    Some((wetness01, quantity, children))
}

pub fn decode_world_container_tree_payload(
    payload: &[u8],
) -> Option<(f32, Option<f32>, Vec<PersistedContainerChild>)> {
    let payload = payload.get(container_offset(payload)..)?;
    let (wetness01, quantity, direct, end_pos) = decode_ct01_with_end(payload)?;
    let rest = payload.get(end_pos..).unwrap_or(&[]);
    if !rest.starts_with(b"NC01") {
        return Some((
            wetness01,
            quantity,
            direct
                .into_iter()
                .map(PersistedContainerChild::leaf)
                .collect(),
        ));
    }
    let mut pos = end_pos + 4;
    let nc_count = usize::from(u16::from_le_bytes(
        payload.get(pos..pos + 2)?.try_into().ok()?,
    ));
    pos += 2;
    if nc_count != direct.len() {
        return None;
    }
    let mut budget = MAX_CONTAINER_TREE_NODES.saturating_sub(nc_count);
    let mut out = Vec::with_capacity(nc_count);
    for item in direct {
        let food_stage = *payload.get(pos)?;
        pos += 1;
        let has_ammo = *payload.get(pos)? != 0;
        pos += 1;
        let ammo_val = u16::from_le_bytes(payload.get(pos..pos + 2)?.try_into().ok()?);
        pos += 2;
        let slot_id = i32::from_le_bytes(payload.get(pos..pos + 4)?.try_into().ok()?);
        pos += 4;
        let children = decode_nested_children(payload, &mut pos, 1, &mut budget)?;
        out.push(PersistedContainerChild {
            item,
            food_stage,
            ammo_count: has_ammo.then_some(ammo_val),
            slot_id,
            children,
        });
    }
    Some((wetness01, quantity, out))
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PersistedWorldObject {
    pub object_id: u64,
    pub kind: WorldObjectKind,
    pub classname: String,
    pub position: [f32; 3],
    pub yaw: f32,
    pub health01: f32,
    pub state_flags: u32,
    pub payload: Vec<u8>,
}

impl PersistedWorldObject {
    fn validate(&self) -> Result<(), WorldStorageError> {
        if self.object_id == 0 {
            return Err(WorldStorageError::InvalidObject {
                reason: "object_id must be non-zero",
            });
        }
        let cls_len = self.classname.len();
        if cls_len == 0 || cls_len > MAX_WORLD_CLASSNAME_BYTES {
            return Err(WorldStorageError::InvalidObject {
                reason: "classname length out of 1..=256 bytes",
            });
        }
        if self.position.iter().any(|v| !v.is_finite())
            || !self.yaw.is_finite()
            || !self.health01.is_finite()
        {
            return Err(WorldStorageError::InvalidObject {
                reason: "transform or health contains non-finite float",
            });
        }
        if self.payload.len() > MAX_WORLD_OBJECT_PAYLOAD_BYTES {
            return Err(WorldStorageError::PayloadTooLarge {
                len: self.payload.len(),
                max: MAX_WORLD_OBJECT_PAYLOAD_BYTES,
            });
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WorldStorageError {
    Io(String),
    Truncated { len: usize, min: usize },
    BadMagic,
    UnsupportedVersion(u16),
    ChecksumMismatch { expected: u32, actual: u32 },
    CorruptRecord { offset: usize, reason: &'static str },
    TooManyObjects { count: usize, max: usize },
    PayloadTooLarge { len: usize, max: usize },
    InvalidObject { reason: &'static str },
    InvalidJson(String),
}

impl fmt::Display for WorldStorageError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(msg) => write!(f, "world storage I/O error: {msg}"),
            Self::Truncated { len, min } => {
                write!(f, "world_objects.bin truncated ({len} < {min} bytes)")
            }
            Self::BadMagic => write!(f, "world_objects.bin invalid DZWO01 magic"),
            Self::UnsupportedVersion(v) => {
                write!(f, "world_objects.bin unsupported version {v}")
            }
            Self::ChecksumMismatch { expected, actual } => write!(
                f,
                "world_objects.bin CRC-32 mismatch: expected {expected:#010x}, got {actual:#010x}"
            ),
            Self::CorruptRecord { offset, reason } => {
                write!(f, "world_objects.bin corrupt record at byte {offset}: {reason}")
            }
            Self::TooManyObjects { count, max } => {
                write!(f, "world_objects.bin object count {count} exceeds limit {max}")
            }
            Self::PayloadTooLarge { len, max } => {
                write!(f, "world object payload size {len} exceeds limit {max}")
            }
            Self::InvalidObject { reason } => write!(f, "invalid world object: {reason}"),
            Self::InvalidJson(msg) => write!(f, "world_objects.bin invalid JSON: {msg}"),
        }
    }
}

impl std::error::Error for WorldStorageError {}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct WorldStoreStats {
    pub object_count: usize,
    pub submitted_snapshots: u64,
    pub disk_writes_completed: u64,
    pub coalesced_snapshots: u64,
    pub disk_write_errors: u64,
}

#[derive(Debug, Default)]
struct WorldStoreCounters {
    submitted_snapshots: AtomicU64,
    disk_writes_completed: AtomicU64,
    coalesced_snapshots: AtomicU64,
    disk_write_errors: AtomicU64,
}

enum WorldWriteCmd {
    WriteSnapshot(Vec<u8>),
    FlushBarrier(mpsc::SyncSender<Result<(), WorldStorageError>>),
    Shutdown(mpsc::SyncSender<Result<(), WorldStorageError>>),
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct WorldJsonExport {
    schema: String,
    objects: Vec<WorldObjectJsonRecord>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct WorldObjectJsonRecord {
    object_id: u64,
    kind: WorldObjectKind,
    classname: String,
    position: [f32; 3],
    yaw: f32,
    health01: f32,
    state_flags: u32,
    payload_hex: String,
}

/// Crash-safe synchronous file-backed store for persisted world objects (`world_objects.bin`).
#[derive(Debug, Clone)]
pub struct WorldObjectStore {
    path: PathBuf,
    objects: FxHashMap<u64, PersistedWorldObject>,
    auto_flush: bool,
    dirty: bool,
    max_backups: usize,
    encode_scratch: Vec<u8>,
    id_scratch: Vec<u64>,
    ids_dirty: bool,
}

impl WorldObjectStore {
    /// Opens or creates `<storage_dir>/world_objects.bin`, recovering from `.bak.1..N` if needed.
    pub fn open(storage_dir: impl AsRef<Path>) -> Result<Self, WorldStorageError> {
        Self::open_with_auto_fix(storage_dir, false)
    }

    /// Opens or creates `<storage_dir>/world_objects.bin`, quarantining unrecoverable corruption when `auto_fix` is true.
    pub fn open_with_auto_fix(
        storage_dir: impl AsRef<Path>,
        auto_fix: bool,
    ) -> Result<Self, WorldStorageError> {
        let dir = storage_dir.as_ref();
        fs::create_dir_all(dir).map_err(|e| WorldStorageError::Io(e.to_string()))?;
        Self::open_file_with_auto_fix(dir.join(WORLD_OBJECTS_FILENAME), auto_fix)
    }

    /// Opens or creates an explicit `world_objects.bin` path, recovering from `.bak.1..N` if needed.
    pub fn open_file(path: impl AsRef<Path>) -> Result<Self, WorldStorageError> {
        Self::open_file_with_auto_fix(path, false)
    }

    /// Opens or creates an explicit `world_objects.bin` path with optional `auto_fix` quarantine recovery.
    pub fn open_file_with_auto_fix(
        path: impl AsRef<Path>,
        auto_fix: bool,
    ) -> Result<Self, WorldStorageError> {
        let path = path.as_ref().to_path_buf();
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            fs::create_dir_all(parent).map_err(|e| WorldStorageError::Io(e.to_string()))?;
        }
        let (objects, id_scratch) = match open_with_backup_recovery_or_autofix(
            &path,
            auto_fix,
            Self::decode_snapshot,
            WorldStorageError::Io,
        )? {
            Some(decoded) => {
                let mut map = fx_hash_map_with_capacity(decoded.len());
                let mut ids = Vec::with_capacity(decoded.len());
                for obj in decoded {
                    ids.push(obj.object_id);
                    map.insert(obj.object_id, obj);
                }
                ids.sort_unstable();
                (map, ids)
            }
            None => (FxHashMap::default(), Vec::new()),
        };
        Ok(Self {
            path,
            objects,
            auto_flush: true,
            dirty: false,
            max_backups: DEFAULT_MAX_PERSISTENCE_BACKUPS,
            encode_scratch: Vec::new(),
            id_scratch,
            ids_dirty: false,
        })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn set_auto_flush(&mut self, auto_flush: bool) {
        self.auto_flush = auto_flush;
    }

    pub fn auto_flush(&self) -> bool {
        self.auto_flush
    }

    /// Sets how many `.bak.1..N` generations are retained before atomic rename on flush (`0` disables).
    pub fn set_max_backups(&mut self, max_backups: usize) {
        self.max_backups = max_backups;
    }

    pub fn max_backups(&self) -> usize {
        self.max_backups
    }

    pub fn len(&self) -> usize {
        self.objects.len()
    }

    pub fn is_empty(&self) -> bool {
        self.objects.is_empty()
    }

    pub fn is_dirty(&self) -> bool {
        self.dirty
    }

    /// Marks the in-memory mirror as clean after handing off an encoded snapshot.
    pub fn clear_dirty(&mut self) {
        self.dirty = false;
    }

    /// Inserts or replaces a world object in O(1), auto-flushing if `auto_flush` is enabled.
    pub fn upsert(&mut self, obj: PersistedWorldObject) -> Result<(), WorldStorageError> {
        obj.validate()?;
        if let Some(existing) = self.objects.get_mut(&obj.object_id) {
            *existing = obj;
        } else {
            if self.objects.len() >= MAX_PERSISTED_WORLD_OBJECTS {
                return Err(WorldStorageError::TooManyObjects {
                    count: self.objects.len() + 1,
                    max: MAX_PERSISTED_WORLD_OBJECTS,
                });
            }
            let id = obj.object_id;
            self.objects.insert(id, obj);
            if !self.ids_dirty && self.id_scratch.last().is_none_or(|&last| id > last) {
                self.id_scratch.push(id);
            } else {
                self.ids_dirty = true;
            }
        }
        self.maybe_flush()
    }

    /// Removes a persisted world object by ID, auto-flushing if present and `auto_flush` is enabled.
    pub fn remove(&mut self, object_id: u64) -> Result<Option<PersistedWorldObject>, WorldStorageError> {
        let removed = self.objects.remove(&object_id);
        if removed.is_some() {
            self.ids_dirty = true;
            self.maybe_flush()?;
        }
        Ok(removed)
    }

    pub fn get(&self, object_id: u64) -> Option<&PersistedWorldObject> {
        self.objects.get(&object_id)
    }

    /// Returns a deterministic snapshot ordered ascending by `object_id`.
    pub fn snapshot_sorted(&self) -> Vec<PersistedWorldObject> {
        let mut out: Vec<PersistedWorldObject> = self.objects.values().cloned().collect();
        out.sort_unstable_by_key(|o| o.object_id);
        out
    }

    fn refresh_sorted_ids(&mut self) {
        if self.ids_dirty {
            self.id_scratch.clear();
            self.id_scratch.extend(self.objects.keys().copied());
            self.id_scratch.sort_unstable();
            self.ids_dirty = false;
        }
    }

    fn encode_snapshot_with_sorted_ids(
        &self,
        sorted_ids: &[u64],
        buf: &mut Vec<u8>,
    ) -> Result<(), WorldStorageError> {
        if self.objects.len() > MAX_PERSISTED_WORLD_OBJECTS {
            return Err(WorldStorageError::TooManyObjects {
                count: self.objects.len(),
                max: MAX_PERSISTED_WORLD_OBJECTS,
            });
        }

        buf.clear();
        let est = MIN_WORLD_FILE_LEN + sorted_ids.len() * 64;
        if buf.capacity() < est {
            buf.reserve(est - buf.capacity());
        }

        buf.extend_from_slice(&WORLD_STORAGE_MAGIC);
        buf.extend_from_slice(&WORLD_STORAGE_VERSION.to_le_bytes());
        buf.extend_from_slice(&(sorted_ids.len() as u32).to_le_bytes());
        buf.extend_from_slice(&0u32.to_le_bytes()); // reserved flags

        for &id in sorted_ids {
            let obj = self
                .objects
                .get(&id)
                .expect("sorted_ids key present in objects");
            if obj.payload.len() > MAX_WORLD_OBJECT_PAYLOAD_BYTES {
                return Err(WorldStorageError::PayloadTooLarge {
                    len: obj.payload.len(),
                    max: MAX_WORLD_OBJECT_PAYLOAD_BYTES,
                });
            }
            buf.extend_from_slice(&obj.object_id.to_le_bytes());
            buf.push(obj.kind.as_u8());
            for coord in obj.position {
                buf.extend_from_slice(&coord.to_le_bytes());
            }
            buf.extend_from_slice(&obj.yaw.to_le_bytes());
            buf.extend_from_slice(&obj.health01.to_le_bytes());
            buf.extend_from_slice(&obj.state_flags.to_le_bytes());
            buf.extend_from_slice(&(obj.classname.len() as u16).to_le_bytes());
            buf.extend_from_slice(obj.classname.as_bytes());
            buf.extend_from_slice(&(obj.payload.len() as u32).to_le_bytes());
            buf.extend_from_slice(&obj.payload);
        }

        let crc = crc32_ieee(buf);
        buf.extend_from_slice(&crc.to_le_bytes());
        Ok(())
    }

    /// Encodes all objects into `buf` using deterministic `object_id` sort order and trailing IEEE CRC-32.
    pub fn encode_snapshot_into(&mut self, buf: &mut Vec<u8>) -> Result<(), WorldStorageError> {
        self.refresh_sorted_ids();
        self.encode_snapshot_with_sorted_ids(&self.id_scratch, buf)
    }

    /// Encodes a fresh binary `DZWO01` snapshot vector.
    pub fn encode_snapshot(&self) -> Result<Vec<u8>, WorldStorageError> {
        let mut buf = Vec::new();
        if !self.ids_dirty {
            self.encode_snapshot_with_sorted_ids(&self.id_scratch, &mut buf)?;
        } else {
            let mut id_scratch: Vec<u64> = self.objects.keys().copied().collect();
            id_scratch.sort_unstable();
            self.encode_snapshot_with_sorted_ids(&id_scratch, &mut buf)?;
        }
        Ok(buf)
    }

    /// Atomically persists the current snapshot via temp file + `sync_all` + backup rotation + rename.
    pub fn flush(&self) -> Result<(), WorldStorageError> {
        let encoded = self.encode_snapshot()?;
        write_atomic_bytes_with_backups(&self.path, &encoded, self.max_backups)
            .map_err(WorldStorageError::Io)
    }

    /// Flushes only if dirty, reusing internal scratch buffers.
    pub fn flush_if_dirty(&mut self) -> Result<bool, WorldStorageError> {
        if !self.dirty {
            return Ok(false);
        }
        self.refresh_sorted_ids();
        let mut buf = std::mem::take(&mut self.encode_scratch);
        let max_backups = self.max_backups;
        let res = self
            .encode_snapshot_with_sorted_ids(&self.id_scratch, &mut buf)
            .and_then(|()| {
                write_atomic_bytes_with_backups(&self.path, &buf, max_backups)
                    .map_err(WorldStorageError::Io)
            });
        self.encode_scratch = buf;
        res?;
        self.dirty = false;
        Ok(true)
    }

    fn maybe_flush(&mut self) -> Result<(), WorldStorageError> {
        self.dirty = true;
        if self.auto_flush {
            self.flush_if_dirty()?;
        }
        Ok(())
    }

    /// Validates magic, version, CRC-32 footer, and decodes all `DZWO01` records.
    pub fn decode_snapshot(bytes: &[u8]) -> Result<Vec<PersistedWorldObject>, WorldStorageError> {
        AsyncWorldObjectStore::decode_snapshot(bytes)
    }

    /// Exports all world objects into deterministic, schema-versioned admin JSON.
    pub fn export_json(&self) -> Result<String, WorldStorageError> {
        let objects = self
            .snapshot_sorted()
            .into_iter()
            .map(|obj| WorldObjectJsonRecord {
                object_id: obj.object_id,
                kind: obj.kind,
                classname: obj.classname,
                position: obj.position,
                yaw: obj.yaw,
                health01: obj.health01,
                state_flags: obj.state_flags,
                payload_hex: encode_hex(&obj.payload),
            })
            .collect();
        let export = WorldJsonExport {
            schema: WORLD_JSON_SCHEMA.to_string(),
            objects,
        };
        serde_json::to_string_pretty(&export)
            .map_err(|e| WorldStorageError::InvalidJson(e.to_string()))
    }

    /// Validates and atomically imports an admin JSON world-object snapshot, returning object count.
    pub fn import_json_str(&mut self, json: &str) -> Result<usize, WorldStorageError> {
        let parsed: WorldJsonExport = serde_json::from_str(json)
            .map_err(|e| WorldStorageError::InvalidJson(e.to_string()))?;
        if parsed.schema != WORLD_JSON_SCHEMA {
            return Err(WorldStorageError::InvalidJson(format!(
                "unsupported schema '{}', expected '{WORLD_JSON_SCHEMA}'",
                parsed.schema
            )));
        }
        if parsed.objects.len() > MAX_PERSISTED_WORLD_OBJECTS {
            return Err(WorldStorageError::TooManyObjects {
                count: parsed.objects.len(),
                max: MAX_PERSISTED_WORLD_OBJECTS,
            });
        }

        let mut map = fx_hash_map_with_capacity(parsed.objects.len());
        let mut seen_ids = fx_hash_set_with_capacity(parsed.objects.len());

        for rec in parsed.objects {
            if !seen_ids.insert(rec.object_id) {
                return Err(WorldStorageError::InvalidJson(format!(
                    "duplicate object_id {}",
                    rec.object_id
                )));
            }
            if rec.classname.trim().is_empty() {
                return Err(WorldStorageError::InvalidObject {
                    reason: "classname must not be empty or whitespace",
                });
            }
            let payload = decode_hex(&rec.payload_hex).map_err(|reason| {
                WorldStorageError::InvalidJson(format!(
                    "object {} payload_hex: {reason}",
                    rec.object_id
                ))
            })?;
            let obj = PersistedWorldObject {
                object_id: rec.object_id,
                kind: rec.kind,
                classname: rec.classname,
                position: rec.position,
                yaw: rec.yaw,
                health01: rec.health01,
                state_flags: rec.state_flags,
                payload,
            };
            obj.validate()?;
            map.insert(obj.object_id, obj);
        }

        let count = map.len();
        self.objects = map;
        self.ids_dirty = true;
        self.maybe_flush()?;
        Ok(count)
    }
}

/// Non-blocking file-backed store for persisted world objects (`world_objects.bin`),
/// pairing an O(1) `HashMap` mirror with a dedicated `"world-store-writer"` OS thread.
#[derive(Debug)]
pub struct AsyncWorldObjectStore {
    store: WorldObjectStore,
    encode_scratch: Vec<u8>,
    tx: Option<mpsc::Sender<WorldWriteCmd>>,
    recycle_rx: mpsc::Receiver<Vec<u8>>,
    worker: Option<JoinHandle<()>>,
    counters: Arc<WorldStoreCounters>,
    max_backups: Arc<AtomicUsize>,
    last_error: Arc<Mutex<Option<WorldStorageError>>>,
}

impl AsyncWorldObjectStore {
    /// Opens or creates `<storage_dir>/world_objects.bin` with a background writer thread.
    pub fn open(storage_dir: impl AsRef<Path>) -> Result<Self, WorldStorageError> {
        Self::open_with_auto_fix(storage_dir, false)
    }

    /// Opens or creates `<storage_dir>/world_objects.bin` with optional `auto_fix` quarantine recovery.
    pub fn open_with_auto_fix(
        storage_dir: impl AsRef<Path>,
        auto_fix: bool,
    ) -> Result<Self, WorldStorageError> {
        let dir = storage_dir.as_ref();
        fs::create_dir_all(dir).map_err(|e| WorldStorageError::Io(e.to_string()))?;
        Self::open_file_with_auto_fix(dir.join(WORLD_OBJECTS_FILENAME), auto_fix)
    }

    /// Opens or creates an explicit `world_objects.bin` path with a background writer thread.
    pub fn open_file(path: impl AsRef<Path>) -> Result<Self, WorldStorageError> {
        Self::open_file_with_auto_fix(path, false)
    }

    /// Opens or creates an explicit `world_objects.bin` path with optional `auto_fix` quarantine recovery.
    pub fn open_file_with_auto_fix(
        path: impl AsRef<Path>,
        auto_fix: bool,
    ) -> Result<Self, WorldStorageError> {
        let mut store = WorldObjectStore::open_file_with_auto_fix(path, auto_fix)?;
        store.set_auto_flush(false);
        Self::spawn_with_store(store)
    }

    fn spawn_with_store(store: WorldObjectStore) -> Result<Self, WorldStorageError> {
        let (tx, rx) = mpsc::channel::<WorldWriteCmd>();
        let (recycle_tx, recycle_rx) = mpsc::sync_channel::<Vec<u8>>(4);
        let counters = Arc::new(WorldStoreCounters::default());
        let max_backups = Arc::new(AtomicUsize::new(store.max_backups()));
        let last_error = Arc::new(Mutex::new(None));
        let worker_path = store.path().to_path_buf();
        let worker_counters = Arc::clone(&counters);
        let worker_max_backups = Arc::clone(&max_backups);
        let worker_last_error = Arc::clone(&last_error);

        let worker = thread::Builder::new()
            .name("world-store-writer".to_string())
            .spawn(move || {
                run_world_writer_loop(
                    &worker_path,
                    rx,
                    recycle_tx,
                    &worker_counters,
                    &worker_max_backups,
                    &worker_last_error,
                );
            })
            .map_err(|e| WorldStorageError::Io(format!("spawn world-store-writer: {e}")))?;

        Ok(Self {
            store,
            encode_scratch: Vec::new(),
            tx: Some(tx),
            recycle_rx,
            worker: Some(worker),
            counters,
            max_backups,
            last_error,
        })
    }

    #[cfg(test)]
    fn open_gated_for_test(
        storage_dir: impl AsRef<Path>,
        gate: Arc<(Mutex<bool>, std::sync::Condvar)>,
    ) -> Result<Self, WorldStorageError> {
        let dir = storage_dir.as_ref();
        fs::create_dir_all(dir).map_err(|e| WorldStorageError::Io(e.to_string()))?;
        let mut store = WorldObjectStore::open_file(dir.join(WORLD_OBJECTS_FILENAME))?;
        store.set_auto_flush(false);
        let (tx, rx) = mpsc::channel::<WorldWriteCmd>();
        let (recycle_tx, recycle_rx) = mpsc::sync_channel::<Vec<u8>>(4);
        let counters = Arc::new(WorldStoreCounters::default());
        let max_backups = Arc::new(AtomicUsize::new(store.max_backups()));
        let last_error = Arc::new(Mutex::new(None));
        let worker_path = store.path().to_path_buf();
        let worker_counters = Arc::clone(&counters);
        let worker_max_backups = Arc::clone(&max_backups);
        let worker_last_error = Arc::clone(&last_error);
        let worker = thread::Builder::new()
            .name("world-store-writer-gated".to_string())
            .spawn(move || {
                let (lock, cvar) = &*gate;
                let mut ready = lock.lock().unwrap_or_else(|e| e.into_inner());
                while !*ready {
                    ready = cvar.wait(ready).unwrap_or_else(|e| e.into_inner());
                }
                drop(ready);
                run_world_writer_loop(
                    &worker_path,
                    rx,
                    recycle_tx,
                    &worker_counters,
                    &worker_max_backups,
                    &worker_last_error,
                );
            })
            .map_err(|e| WorldStorageError::Io(format!("spawn world-store-writer-gated: {e}")))?;

        Ok(Self {
            store,
            encode_scratch: Vec::new(),
            tx: Some(tx),
            recycle_rx,
            worker: Some(worker),
            counters,
            max_backups,
            last_error,
        })
    }

    pub fn path(&self) -> &Path {
        self.store.path()
    }

    pub fn len(&self) -> usize {
        self.store.len()
    }

    pub fn is_empty(&self) -> bool {
        self.store.is_empty()
    }

    pub fn is_dirty(&self) -> bool {
        self.store.is_dirty()
    }

    /// Sets how many `.bak.1..N` generations are rotated in the background writer (`0` disables).
    pub fn set_max_backups(&mut self, max_backups: usize) {
        self.store.set_max_backups(max_backups);
        self.max_backups.store(max_backups, Ordering::Release);
    }

    pub fn max_backups(&self) -> usize {
        self.store.max_backups()
    }

    pub fn mirror(&self) -> &WorldObjectStore {
        &self.store
    }

    pub fn export_json(&self) -> Result<String, WorldStorageError> {
        self.store.export_json()
    }

    pub fn import_json_str(&mut self, json: &str) -> Result<usize, WorldStorageError> {
        self.store.import_json_str(json)
    }

    /// Inserts or replaces a world object in O(1) without blocking on disk I/O.
    pub fn upsert(&mut self, obj: PersistedWorldObject) -> Result<(), WorldStorageError> {
        self.store.upsert(obj)
    }

    /// Patch only the wetness field, keeping quantity, children and any metadata intact.
    pub fn update_ground_wetness(&mut self, object_id: u64, wetness: f32) -> bool {
        let Some(obj) = self.store.objects.get_mut(&object_id) else {
            return false;
        };
        if !matches!(
            obj.kind,
            WorldObjectKind::DynamicLoot | WorldObjectKind::StashContainer
        ) || !(0.0..=1.0).contains(&wetness)
        {
            return false;
        }
        let offset = container_offset(&obj.payload);
        let Some(data) = obj.payload.get_mut(offset..) else {
            return false;
        };
        if data.is_empty() {
            if wetness == 0.0 {
                return false;
            }
            obj.payload
                .extend(encode_world_container_payload(wetness, None, &[]));
        } else if data.len() >= 15 && data.starts_with(b"CT01") {
            let bytes = wetness.to_le_bytes();
            if data[4..8] == bytes {
                return false;
            }
            data[4..8].copy_from_slice(&bytes);
        } else {
            // Unknown payloads must survive a weather tick unchanged.
            return false;
        }
        self.store.dirty = true;
        true
    }

    /// Removes a persisted world object by ID, marking dirty if present.
    pub fn remove(&mut self, object_id: u64) -> Option<PersistedWorldObject> {
        self.store
            .remove(object_id)
            .expect("auto_flush disabled on AsyncWorldObjectStore")
    }

    pub fn get(&self, object_id: u64) -> Option<&PersistedWorldObject> {
        self.store.get(object_id)
    }

    /// Returns a deterministic snapshot ordered ascending by `object_id`.
    pub fn snapshot_sorted(&self) -> Vec<PersistedWorldObject> {
        self.store.snapshot_sorted()
    }

    /// Encodes all objects into `buf` using deterministic `object_id` sort order and trailing IEEE CRC-32.
    pub fn encode_snapshot_into(&mut self, buf: &mut Vec<u8>) -> Result<(), WorldStorageError> {
        self.store.encode_snapshot_into(buf)
    }

    /// Validates magic, version, CRC-32 footer, and decodes all `DZWO01` records.
    pub fn decode_snapshot(bytes: &[u8]) -> Result<Vec<PersistedWorldObject>, WorldStorageError> {
        if bytes.len() < MIN_WORLD_FILE_LEN {
            return Err(WorldStorageError::Truncated {
                len: bytes.len(),
                min: MIN_WORLD_FILE_LEN,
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
            return Err(WorldStorageError::ChecksumMismatch {
                expected: expected_crc,
                actual: actual_crc,
            });
        }
        if bytes[0..6] != WORLD_STORAGE_MAGIC {
            return Err(WorldStorageError::BadMagic);
        }
        let version = u16::from_le_bytes(bytes[6..8].try_into().expect("2-byte version"));
        if version != WORLD_STORAGE_VERSION {
            return Err(WorldStorageError::UnsupportedVersion(version));
        }
        let count = u32::from_le_bytes(bytes[8..12].try_into().expect("4-byte count")) as usize;
        if count > MAX_PERSISTED_WORLD_OBJECTS {
            return Err(WorldStorageError::TooManyObjects {
                count,
                max: MAX_PERSISTED_WORLD_OBJECTS,
            });
        }
        let _flags = u32::from_le_bytes(bytes[12..16].try_into().expect("4-byte flags"));

        let body = &bytes[..payload_end];
        let mut pos = 16usize;
        let mut objects = Vec::with_capacity(count);
        let mut prev_id = 0u64;

        for idx in 0..count {
            let object_id = read_u64(body, &mut pos)?;
            if object_id == 0 || (idx > 0 && object_id <= prev_id) {
                return Err(WorldStorageError::CorruptRecord {
                    offset: pos - 8,
                    reason: "object_id must be non-zero and strictly ascending",
                });
            }
            prev_id = object_id;

            let kind_byte = read_u8(body, &mut pos)?;
            let kind = WorldObjectKind::from_u8(kind_byte).ok_or(
                WorldStorageError::CorruptRecord {
                    offset: pos - 1,
                    reason: "invalid WorldObjectKind tag",
                },
            )?;

            let position = [
                read_f32(body, &mut pos)?,
                read_f32(body, &mut pos)?,
                read_f32(body, &mut pos)?,
            ];
            let yaw = read_f32(body, &mut pos)?;
            let health01 = read_f32(body, &mut pos)?;
            let state_flags = read_u32(body, &mut pos)?;

            let cls_len = usize::from(read_u16(body, &mut pos)?);
            if cls_len == 0 || cls_len > MAX_WORLD_CLASSNAME_BYTES {
                return Err(WorldStorageError::CorruptRecord {
                    offset: pos - 2,
                    reason: "classname length out of 1..=256 bytes",
                });
            }
            let cls_slice = body
                .get(pos..pos + cls_len)
                .ok_or(WorldStorageError::CorruptRecord {
                    offset: pos,
                    reason: "truncated classname",
                })?;
            pos += cls_len;
            let classname = std::str::from_utf8(cls_slice)
                .map_err(|_| WorldStorageError::CorruptRecord {
                    offset: pos - cls_len,
                    reason: "invalid UTF-8 classname",
                })?
                .to_string();

            let payload_len = read_u32(body, &mut pos)? as usize;
            if payload_len > MAX_WORLD_OBJECT_PAYLOAD_BYTES {
                return Err(WorldStorageError::PayloadTooLarge {
                    len: payload_len,
                    max: MAX_WORLD_OBJECT_PAYLOAD_BYTES,
                });
            }
            let payload_slice =
                body.get(pos..pos + payload_len)
                    .ok_or(WorldStorageError::CorruptRecord {
                        offset: pos,
                        reason: "truncated object payload",
                    })?;
            pos += payload_len;

            let obj = PersistedWorldObject {
                object_id,
                kind,
                classname,
                position,
                yaw,
                health01,
                state_flags,
                payload: payload_slice.to_vec(),
            };
            obj.validate()?;
            objects.push(obj);
        }

        if pos != payload_end {
            return Err(WorldStorageError::CorruptRecord {
                offset: pos,
                reason: "trailing bytes before CRC-32 footer",
            });
        }

        Ok(objects)
    }

    pub fn stats(&self) -> WorldStoreStats {
        WorldStoreStats {
            object_count: self.store.len(),
            submitted_snapshots: self.counters.submitted_snapshots.load(Ordering::Relaxed),
            disk_writes_completed: self.counters.disk_writes_completed.load(Ordering::Relaxed),
            coalesced_snapshots: self.counters.coalesced_snapshots.load(Ordering::Relaxed),
            disk_write_errors: self.counters.disk_write_errors.load(Ordering::Relaxed),
        }
    }

    fn sticky_error(&self) -> Option<WorldStorageError> {
        self.last_error
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// Encodes and submits dirty world objects to the background writer thread in microseconds.
    pub fn submit_if_dirty(&mut self) -> Result<bool, WorldStorageError> {
        if let Some(err) = self.sticky_error() {
            return Err(err);
        }
        if !self.store.is_dirty() {
            return Ok(false);
        }

        let mut buf = match self.recycle_rx.try_recv() {
            Ok(recycled) => recycled,
            Err(_) => std::mem::take(&mut self.encode_scratch),
        };
        if let Err(err) = self.store.encode_snapshot_into(&mut buf) {
            self.encode_scratch = buf;
            return Err(err);
        }

        let tx = self.tx.as_ref().ok_or_else(|| {
            WorldStorageError::Io("async world store channel is closed".to_string())
        })?;
        tx.send(WorldWriteCmd::WriteSnapshot(buf)).map_err(|_| {
            WorldStorageError::Io("world-store-writer thread exited unexpectedly".to_string())
        })?;

        self.store.clear_dirty();
        self.counters
            .submitted_snapshots
            .fetch_add(1, Ordering::Relaxed);
        Ok(true)
    }

    /// Submits dirty objects and blocks until queued disk writes complete.
    pub fn flush_blocking(&mut self) -> Result<(), WorldStorageError> {
        let _ = self.submit_if_dirty()?;
        let (ack_tx, ack_rx) = mpsc::sync_channel(1);
        let tx = self.tx.as_ref().ok_or_else(|| {
            WorldStorageError::Io("async world store channel is closed".to_string())
        })?;
        tx.send(WorldWriteCmd::FlushBarrier(ack_tx)).map_err(|_| {
            WorldStorageError::Io("world-store-writer thread exited unexpectedly".to_string())
        })?;
        ack_rx.recv().map_err(|_| {
            WorldStorageError::Io("world-store-writer dropped flush ack".to_string())
        })??;
        if let Some(err) = self.sticky_error() {
            return Err(err);
        }
        Ok(())
    }

    /// Submits remaining dirty objects, flushes the queue to disk, and joins `"world-store-writer"`.
    pub fn shutdown_and_flush(mut self) -> Result<(), WorldStorageError> {
        self.finish_shutdown()
    }

    fn finish_shutdown(&mut self) -> Result<(), WorldStorageError> {
        let submit_res = if self.tx.is_some() {
            self.submit_if_dirty().map(|_| ())
        } else {
            Ok(())
        };

        let ack_rx = if let Some(tx) = self.tx.take() {
            let (ack_tx, ack_rx) = mpsc::sync_channel(1);
            if tx.send(WorldWriteCmd::Shutdown(ack_tx)).is_ok() {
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
                Err(_) => Err(WorldStorageError::Io(
                    "world-store-writer dropped shutdown ack".to_string(),
                )),
            },
            None => Ok(()),
        };

        let join_res = if let Some(handle) = self.worker.take() {
            handle.join().map_err(|_| {
                WorldStorageError::Io("world-store-writer thread panicked".to_string())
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

impl Drop for AsyncWorldObjectStore {
    fn drop(&mut self) {
        let _ = self.finish_shutdown();
    }
}

fn run_world_writer_loop(
    path: &Path,
    rx: mpsc::Receiver<WorldWriteCmd>,
    recycle_tx: mpsc::SyncSender<Vec<u8>>,
    counters: &WorldStoreCounters,
    max_backups: &AtomicUsize,
    last_error: &Mutex<Option<WorldStorageError>>,
) {
    let flush_pending = |pending: &mut Option<Vec<u8>>| -> Result<(), WorldStorageError> {
        let Some(mut bytes) = pending.take() else {
            return Ok(());
        };
        let res = write_atomic_bytes_with_backups(
            path,
            &bytes,
            max_backups.load(Ordering::Acquire),
        )
        .map_err(WorldStorageError::Io);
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

    let current_sticky_or_ok = || -> Result<(), WorldStorageError> {
        match last_error.lock().unwrap_or_else(|e| e.into_inner()).clone() {
            Some(err) => Err(err),
            None => Ok(()),
        }
    };

    while let Ok(first) = rx.recv() {
        let mut pending: Option<Vec<u8>> = None;
        let mut shutdown_ack: Option<mpsc::SyncSender<Result<(), WorldStorageError>>> = None;

        let mut handle_cmd = |cmd: WorldWriteCmd| -> bool {
            match cmd {
                WorldWriteCmd::WriteSnapshot(bytes) => {
                    if let Some(mut stale) = pending.replace(bytes) {
                        stale.clear();
                        let _ = recycle_tx.try_send(stale);
                        counters.coalesced_snapshots.fetch_add(1, Ordering::Relaxed);
                    }
                    false
                }
                WorldWriteCmd::FlushBarrier(ack) => {
                    let res = if pending.is_some() {
                        flush_pending(&mut pending)
                    } else {
                        current_sticky_or_ok()
                    };
                    let _ = ack.send(res);
                    false
                }
                WorldWriteCmd::Shutdown(ack) => {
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

fn read_u8(buf: &[u8], pos: &mut usize) -> Result<u8, WorldStorageError> {
    let b = *buf.get(*pos).ok_or(WorldStorageError::CorruptRecord {
        offset: *pos,
        reason: "unexpected EOF reading u8",
    })?;
    *pos += 1;
    Ok(b)
}

fn read_u16(buf: &[u8], pos: &mut usize) -> Result<u16, WorldStorageError> {
    let arr: [u8; 2] = buf
        .get(*pos..*pos + 2)
        .and_then(|s| s.try_into().ok())
        .ok_or(WorldStorageError::CorruptRecord {
            offset: *pos,
            reason: "unexpected EOF reading u16",
        })?;
    *pos += 2;
    Ok(u16::from_le_bytes(arr))
}

fn read_u32(buf: &[u8], pos: &mut usize) -> Result<u32, WorldStorageError> {
    let arr: [u8; 4] = buf
        .get(*pos..*pos + 4)
        .and_then(|s| s.try_into().ok())
        .ok_or(WorldStorageError::CorruptRecord {
            offset: *pos,
            reason: "unexpected EOF reading u32",
        })?;
    *pos += 4;
    Ok(u32::from_le_bytes(arr))
}

fn read_u64(buf: &[u8], pos: &mut usize) -> Result<u64, WorldStorageError> {
    let arr: [u8; 8] = buf
        .get(*pos..*pos + 8)
        .and_then(|s| s.try_into().ok())
        .ok_or(WorldStorageError::CorruptRecord {
            offset: *pos,
            reason: "unexpected EOF reading u64",
        })?;
    *pos += 8;
    Ok(u64::from_le_bytes(arr))
}

fn read_f32(buf: &[u8], pos: &mut usize) -> Result<f32, WorldStorageError> {
    let bits = read_u32(buf, pos)?;
    let val = f32::from_le_bytes(bits.to_le_bytes());
    if !val.is_finite() {
        return Err(WorldStorageError::CorruptRecord {
            offset: *pos - 4,
            reason: "non-finite f32 in record",
        });
    }
    Ok(val)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Condvar;

    static WORLD_TEST_SEQ: AtomicU64 = AtomicU64::new(1);

    struct TempWorldDir(PathBuf);

    impl TempWorldDir {
        fn new(tag: &str) -> Self {
            let seq = WORLD_TEST_SEQ.fetch_add(1, Ordering::Relaxed);
            let dir = std::env::temp_dir().join(format!(
                "dayz_enforce_world_{tag}_{}_{}",
                std::process::id(),
                seq
            ));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(&dir).expect("create temp world dir");
            Self(dir)
        }
    }

    impl Drop for TempWorldDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn sample_obj(id: u64, kind: WorldObjectKind, name: &str, health01: f32) -> PersistedWorldObject {
        PersistedWorldObject {
            object_id: id,
            kind,
            classname: name.to_string(),
            position: [1200.0 + id as f32, 12.5, 5300.0],
            yaw: 1.25,
            health01,
            state_flags: 0x03,
            payload: vec![1, 2, 3, 4],
        }
    }

    #[test]
    fn ground_wetness_survives_flush_and_shutdown_without_replacing_payloads() {
        let dir = TempWorldDir::new("ground_weather");
        let mut store = AsyncWorldObjectStore::open(&dir.0).unwrap();
        let child = PersistedChildItem {
            classname: "Apple".into(),
            health01: 0.25,
            quantity: Some(50.0),
            wetness01: 0.1,
            is_attachment: false,
        };
        let contents = encode_world_container_payload(0.5, Some(12.0), &[child]);
        let metadata = encode_world_weapon_payload(false, false, 0, 50.0, 0, 0);
        for (id, payload) in [
            (1, contents.clone()),
            (2, metadata.clone()),
            (3, Vec::new()),
            (4, b"unknown".to_vec()),
        ] {
            let mut obj = sample_obj(id, WorldObjectKind::DynamicLoot, "TestItem", 0.75);
            obj.payload = payload;
            store.upsert(obj).unwrap();
        }
        store.flush_blocking().unwrap();
        assert!(!store.update_ground_wetness(1, 0.5));
        assert!(!store.update_ground_wetness(1, f32::NAN));
        assert!(!store.update_ground_wetness(4, 1.0));
        assert!(!store.update_ground_wetness(5, 1.0));
        assert!(!store.is_dirty());

        for wet in [1.0, 0.0] {
            for id in 1..=3 {
                assert!(store.update_ground_wetness(id, wet));
            }
            assert!(store.is_dirty());
            if wet == 1.0 {
                assert!(store.submit_if_dirty().unwrap());
            }
            store.shutdown_and_flush().unwrap();
            store = AsyncWorldObjectStore::open(&dir.0).unwrap();
            for id in 1..=3 {
                let obj = store.get(id).unwrap();
                assert_eq!(decode_world_container_payload(&obj.payload).unwrap().0, wet);
                assert_eq!(obj.health01, 0.75);
                assert_eq!(obj.state_flags, 3);
            }
            assert_eq!(store.get(1).unwrap().payload[8..], contents[8..]);
            assert!(store.get(2).unwrap().payload.starts_with(&metadata));
            assert_eq!(store.get(4).unwrap().payload, b"unknown");
        }
    }

    #[test]
    fn world_store_100_write_coalescing_and_clean_disk_reload() {
        let dir = TempWorldDir::new("coalesce");
        let gate = Arc::new((Mutex::new(false), Condvar::new()));
        {
            let mut store =
                AsyncWorldObjectStore::open_gated_for_test(&dir.0, Arc::clone(&gate))
                    .expect("open gated world store");
            assert!(!store.submit_if_dirty().expect("clean submit returns false"));

            for step in 1..=100u64 {
                let id = ((step - 1) % 10) + 1;
                let kind = match id % 4 {
                    0 => WorldObjectKind::Vehicle,
                    1 => WorldObjectKind::DynamicLoot,
                    2 => WorldObjectKind::StashContainer,
                    _ => WorldObjectKind::DoorState,
                };
                let mut obj = sample_obj(id, kind, &format!("Object_{step}"), 0.85);
                obj.state_flags = step as u32;
                store.upsert(obj).expect("upsert");
                assert!(store.submit_if_dirty().expect("submit dirty"));
            }

            {
                let (lock, cvar) = &*gate;
                let mut ready = lock.lock().expect("lock gate");
                *ready = true;
                cvar.notify_all();
            }
            store.flush_blocking().expect("flush blocking");
            let st = store.stats();
            assert_eq!(st.object_count, 10);
            assert_eq!(st.submitted_snapshots, 100);
            assert_eq!(st.disk_writes_completed, 1);
            assert_eq!(st.coalesced_snapshots, 99);
            assert_eq!(st.disk_write_errors, 0);

            // Exercise removal before shutdown_and_flush.
            assert!(store.remove(10).is_some());
            assert!(store.is_dirty());
            store.shutdown_and_flush().expect("shutdown_and_flush");
        }

        let reopened = AsyncWorldObjectStore::open(&dir.0).expect("reopen world_objects.bin");
        assert_eq!(reopened.len(), 9);
        assert!(reopened.get(10).is_none());
        let obj9 = reopened.get(9).expect("object 9 persisted");
        assert_eq!(obj9.classname, "Object_99");
        assert_eq!(obj9.state_flags, 99);
        assert_eq!(obj9.kind, WorldObjectKind::DynamicLoot);
    }

    #[test]
    fn world_store_drop_flushes_and_corrupt_crc_is_rejected() {
        let dir = TempWorldDir::new("crc_drop");
        {
            let mut store = AsyncWorldObjectStore::open(&dir.0).expect("open world store");
            store
                .upsert(sample_obj(77, WorldObjectKind::Vehicle, "OffroadHatchback", 0.92))
                .expect("upsert");
            store
                .upsert(sample_obj(42, WorldObjectKind::DoorState, "Land_House_Door0", 1.0))
                .expect("upsert");
            // Drop without explicit submit or shutdown_and_flush.
        }

        let file_path = dir.0.join(WORLD_OBJECTS_FILENAME);
        let raw = fs::read(&file_path).expect("read persisted world_objects.bin");
        assert!(raw.starts_with(&WORLD_STORAGE_MAGIC));

        let snapshot = {
            let reopened = AsyncWorldObjectStore::open(&dir.0).expect("reopen valid store");
            reopened.snapshot_sorted()
        };
        assert_eq!(snapshot.len(), 2);
        assert_eq!(snapshot[0].object_id, 42);
        assert_eq!(snapshot[1].object_id, 77);

        let mut corrupted = raw.clone();
        let mid = corrupted.len() / 2;
        corrupted[mid] ^= 0x5A;
        fs::write(&file_path, &corrupted).expect("write corrupted world_objects.bin");
        match AsyncWorldObjectStore::open(&dir.0) {
            Err(WorldStorageError::ChecksumMismatch { .. }) => {}
            other => panic!("expected ChecksumMismatch, got {other:?}"),
        }
    }

    #[test]
    fn world_store_sync_and_async_backup_rotation_3_and_5_generations_and_zero_disable() {
        use crate::storage_file::backup_path_for;

        let dir = TempWorldDir::new("bak_rot_5_3");
        let mut store = WorldObjectStore::open(&dir.0).expect("open sync world store");
        assert_eq!(store.max_backups(), 5);
        store.set_auto_flush(false);

        for generation in 1..=7u32 {
            let mut obj = sample_obj(10, WorldObjectKind::Vehicle, "OffroadHatchback", 0.9);
            obj.state_flags = generation;
            store.upsert(obj).expect("upsert");
            store.flush().expect("flush");
        }

        let file_path = dir.0.join(WORLD_OBJECTS_FILENAME);
        for bak in 1..=5usize {
            let bak_path = backup_path_for(&file_path, bak);
            assert!(bak_path.exists(), "expected .bak.{bak}");
            let bytes = fs::read(&bak_path).expect("read world backup");
            let decoded = WorldObjectStore::decode_snapshot(&bytes).expect("decode world backup");
            assert_eq!(decoded.len(), 1);
            assert_eq!(decoded[0].state_flags, (7 - bak) as u32);
        }
        assert!(!backup_path_for(&file_path, 6).exists());

        store.set_max_backups(3);
        let mut obj8 = sample_obj(10, WorldObjectKind::Vehicle, "OffroadHatchback", 0.9);
        obj8.state_flags = 8;
        store.upsert(obj8).expect("upsert 8");
        store.flush().expect("flush 8");
        assert!(!backup_path_for(&file_path, 4).exists());
        assert!(!backup_path_for(&file_path, 5).exists());
        for bak in 1..=3usize {
            let bytes = fs::read(backup_path_for(&file_path, bak)).expect("read 3-gen");
            let decoded = WorldObjectStore::decode_snapshot(&bytes).expect("decode");
            assert_eq!(decoded[0].state_flags, (8 - bak) as u32);
        }

        let dir_zero = TempWorldDir::new("bak_rot_0");
        let mut store0 = WorldObjectStore::open(&dir_zero.0).expect("open store0");
        store0.set_max_backups(0);
        store0
            .upsert(sample_obj(1, WorldObjectKind::DynamicLoot, "Apple", 1.0))
            .expect("upsert 1");
        store0
            .upsert(sample_obj(2, WorldObjectKind::DynamicLoot, "Pear", 1.0))
            .expect("upsert 2");
        assert!(!backup_path_for(&dir_zero.0.join(WORLD_OBJECTS_FILENAME), 1).exists());

        let dir_async = TempWorldDir::new("bak_rot_async");
        {
            let mut astore = AsyncWorldObjectStore::open(&dir_async.0).expect("open async world");
            astore.set_max_backups(3);
            for generation in 1..=5u32 {
                let mut obj = sample_obj(5, WorldObjectKind::StashContainer, "SeaChest", 1.0);
                obj.state_flags = generation;
                astore.upsert(obj).expect("upsert");
                astore.flush_blocking().expect("flush_blocking");
            }
            astore.shutdown_and_flush().expect("shutdown");
        }
        let afile = dir_async.0.join(WORLD_OBJECTS_FILENAME);
        assert!(backup_path_for(&afile, 1).exists());
        assert!(backup_path_for(&afile, 3).exists());
        assert!(!backup_path_for(&afile, 4).exists());
        let b1 = fs::read(backup_path_for(&afile, 1)).unwrap();
        assert_eq!(WorldObjectStore::decode_snapshot(&b1).unwrap()[0].state_flags, 4);
    }

    #[test]
    fn world_store_auto_recovers_from_corrupt_primary_and_fails_closed_if_all_corrupt() {
        use crate::storage_file::backup_path_for;

        let dir = TempWorldDir::new("bak_recover");
        let mut store = WorldObjectStore::open(&dir.0).expect("open store");
        store.set_auto_flush(false);
        for generation in 1..=3u32 {
            let mut obj = sample_obj(9, WorldObjectKind::DoorState, "Land_Door", 1.0);
            obj.state_flags = generation;
            store.upsert(obj).expect("upsert");
            store.flush().expect("flush");
        }
        drop(store);

        let file_path = dir.0.join(WORLD_OBJECTS_FILENAME);
        fs::write(&file_path, b"DZWO01_CORRUPT").expect("corrupt primary");
        let rec1 = WorldObjectStore::open(&dir.0).expect("recover from .bak.1");
        assert_eq!(rec1.get(9).unwrap().state_flags, 2);

        fs::write(&file_path, b"corrupt-again").expect("corrupt primary");
        let mut bad_bak1 = fs::read(backup_path_for(&file_path, 1)).expect("read bak1");
        let mid = bad_bak1.len() / 2;
        bad_bak1[mid] ^= 0xFF;
        fs::write(backup_path_for(&file_path, 1), &bad_bak1).expect("corrupt bak1");
        let rec2 = AsyncWorldObjectStore::open(&dir.0).expect("async recover from .bak.2");
        assert_eq!(rec2.get(9).unwrap().state_flags, 1);
        drop(rec2);

        fs::remove_file(&file_path).expect("remove primary");
        let rec3 = WorldObjectStore::open(&dir.0).expect("recover missing primary");
        assert_eq!(rec3.get(9).unwrap().state_flags, 1);

        fs::write(&file_path, b"BAD").expect("truncate primary");
        fs::write(backup_path_for(&file_path, 2), b"BAD2").expect("truncate bak2");
        assert!(matches!(
            WorldObjectStore::open(&dir.0),
            Err(WorldStorageError::Truncated { .. })
        ));
    }

    #[test]
    fn world_store_json_export_import_roundtrip_and_fail_closed_validation() {
        let src_dir = TempWorldDir::new("json_src");
        let mut src = WorldObjectStore::open(&src_dir.0).expect("open src");
        src.upsert(sample_obj(10, WorldObjectKind::DynamicLoot, "M4A1", 0.95))
            .expect("loot");
        src.upsert(sample_obj(20, WorldObjectKind::StashContainer, "SeaChest", 0.8))
            .expect("stash");
        src.upsert(sample_obj(30, WorldObjectKind::DoorState, "Door_0", 1.0))
            .expect("door");
        src.upsert(PersistedWorldObject {
            object_id: 40,
            kind: WorldObjectKind::Vehicle,
            classname: "OffroadHatchback".to_string(),
            position: [6500.5, 42.25, 2400.75],
            yaw: 1.5,
            health01: 0.72,
            state_flags: 0xABCD_1234,
            payload: vec![0xDE, 0xAD, 0xBE, 0xEF],
        })
        .expect("vehicle");

        let json = src.export_json().expect("export_json");
        assert!(json.contains(WORLD_JSON_SCHEMA));

        let dst_dir = TempWorldDir::new("json_dst");
        let mut dst = WorldObjectStore::open(&dst_dir.0).expect("open dst");
        let count = dst.import_json_str(&json).expect("import_json_str");
        assert_eq!(count, 4);

        let reopened = WorldObjectStore::open(&dst_dir.0).expect("reopen persisted world_objects.bin");
        assert_eq!(reopened.snapshot_sorted(), src.snapshot_sorted());
        assert_eq!(reopened.export_json().expect("re-export"), json);

        // Fail-closed validation cases keep destination intact.
        for bad in [
            "{not-json",
            r#"{"schema":"wrong.v1","objects":[]}"#,
            r#"{"schema":"dayz-enforce.world_objects.v1","objects":[{"object_id":1,"kind":"Vehicle","classname":"Car","position":[1e40,0.0,0.0],"yaw":0.0,"health01":1.0,"state_flags":0,"payload_hex":""}]}"#,
            r#"{"schema":"dayz-enforce.world_objects.v1","objects":[{"object_id":1,"kind":"Vehicle","classname":"Car","position":[0.0,0.0,0.0],"yaw":1e40,"health01":1.0,"state_flags":0,"payload_hex":""}]}"#,
            r#"{"schema":"dayz-enforce.world_objects.v1","objects":[{"object_id":0,"kind":"DynamicLoot","classname":"Apple","position":[0.0,0.0,0.0],"yaw":0.0,"health01":1.0,"state_flags":0,"payload_hex":""}]}"#,
            r#"{"schema":"dayz-enforce.world_objects.v1","objects":[{"object_id":1,"kind":"DynamicLoot","classname":"   ","position":[0.0,0.0,0.0],"yaw":0.0,"health01":1.0,"state_flags":0,"payload_hex":""}]}"#,
            r#"{"schema":"dayz-enforce.world_objects.v1","objects":[{"object_id":1,"kind":"DynamicLoot","classname":"Apple","position":[0.0,0.0,0.0],"yaw":0.0,"health01":1.0,"state_flags":0,"payload_hex":"zz"}]}"#,
            r#"{"schema":"dayz-enforce.world_objects.v1","objects":[{"object_id":1,"kind":"DynamicLoot","classname":"Apple","position":[0.0,0.0,0.0],"yaw":0.0,"health01":1.0,"state_flags":0,"payload_hex":""},{"object_id":1,"kind":"DoorState","classname":"Door","position":[0.0,0.0,0.0],"yaw":0.0,"health01":1.0,"state_flags":0,"payload_hex":""}]}"#,
        ] {
            assert!(dst.import_json_str(bad).is_err(), "expected error for: {bad}");
            assert_eq!(dst.len(), 4);
        }
    }

    #[test]
    fn fireplace_base_structure_and_weapon_payloads_persist_and_reload() {
        let dir = TempWorldDir::new("extended_world_objects");
        let fp_payload = encode_world_fireplace_payload(true, true, false, true, false, 4, 88.5, 9.0, 0.1);
        let bb_payload =
            encode_world_base_structure_payload(0x89, 0, 0, 2, true, false, Some((9001, 4, 4210, true)));
        let wp_payload = encode_world_weapon_payload(true, false, 1, 77.5, 24, 8001);

        {
            let mut store = WorldObjectStore::open(&dir.0).expect("open");
            store
                .upsert(PersistedWorldObject {
                    object_id: 1001,
                    kind: WorldObjectKind::Fireplace,
                    classname: "Fireplace".to_owned(),
                    position: [6500.0, 10.0, 2500.0],
                    yaw: 0.5,
                    health01: 1.0,
                    state_flags: 4,
                    payload: fp_payload.clone(),
                })
                .unwrap();
            store
                .upsert(PersistedWorldObject {
                    object_id: 1002,
                    kind: WorldObjectKind::BaseStructure,
                    classname: "Fence".to_owned(),
                    position: [6510.0, 10.0, 2505.0],
                    yaw: 1.2,
                    health01: 0.9,
                    state_flags: 0x89,
                    payload: bb_payload.clone(),
                })
                .unwrap();
            store
                .upsert(PersistedWorldObject {
                    object_id: 1003,
                    kind: WorldObjectKind::DynamicLoot,
                    classname: "M4A1".to_owned(),
                    position: [6512.0, 10.0, 2505.0],
                    yaw: 0.0,
                    health01: 0.775,
                    state_flags: 0,
                    payload: wp_payload.clone(),
                })
                .unwrap();
            store.flush().unwrap();
        }

        let reopened = WorldObjectStore::open(&dir.0).expect("reopen");
        let fp = reopened.get(1001).expect("fireplace");
        assert_eq!(fp.kind, WorldObjectKind::Fireplace);
        let dec_fp = decode_world_fireplace_payload(&fp.payload).unwrap();
        assert!(dec_fp.0 && dec_fp.1 && dec_fp.3 && dec_fp.5 == 4);

        let bb = reopened.get(1002).expect("fence");
        assert_eq!(bb.kind, WorldObjectKind::BaseStructure);
        let dec_bb = decode_world_base_structure_payload(&bb.payload).unwrap();
        assert_eq!(dec_bb.0, 0x89);
        assert_eq!(dec_bb.6, Some((9001, 4, 4210, true)));

        let wp = reopened.get(1003).expect("m4a1");
        let dec_wp = decode_world_weapon_payload(&wp.payload).unwrap();
        assert!(dec_wp.0 && !dec_wp.1 && dec_wp.2 == 1 && dec_wp.4 == 24 && dec_wp.5 == 8001);
    }

    #[test]
    fn vehicle_vh01_payload_persists_and_reloads_in_world_object_store() {
        let dir = TempWorldDir::new("vehicle_world_objects");
        let mut car = crate::vehicles::VehicleRuntimeState::new_with_defaults(
            2001,
            "OffroadHatchback",
            [6500.0, 10.0, 2500.0],
            0.75,
        );
        car.fluids.fuel_l = 18.25;
        car.engine_health01 = 0.85;
        car.parts.doors_open_mask = 0b10;
        let vh_payload = crate::vehicles::encode_vehicle_payload(&car);
        {
            let mut store = WorldObjectStore::open(&dir.0).expect("open");
            store
                .upsert(PersistedWorldObject {
                    object_id: 2001,
                    kind: WorldObjectKind::Vehicle,
                    classname: "OffroadHatchback".to_owned(),
                    position: car.position,
                    yaw: car.yaw,
                    health01: car.chassis_health01,
                    state_flags: u32::from(car.parts.doors_open_mask),
                    payload: vh_payload.clone(),
                })
                .unwrap();
            store.flush().unwrap();
        }
        let reopened = WorldObjectStore::open(&dir.0).expect("reopen");
        let loaded = reopened.get(2001).expect("vehicle");
        assert_eq!(loaded.kind, WorldObjectKind::Vehicle);
        let snap = crate::vehicles::decode_vehicle_payload(&loaded.payload).unwrap();
        assert!((snap.fuel_l - 18.25).abs() < 1e-4);
        assert!((snap.engine_health01 - 0.85).abs() < 1e-4);
        assert_eq!(snap.doors_open_mask, 0b10);
    }

    #[test]
    fn container_ct01_payload_persists_cargo_attachments_quantity_and_wetness() {
        let dir = TempWorldDir::new("container_ct01");
        let children = vec![
            PersistedChildItem {
                classname: "Apple".to_owned(),
                health01: 0.9,
                quantity: Some(75.0),
                wetness01: 0.2,
                is_attachment: false,
            },
            PersistedChildItem {
                classname: "CamoNet".to_owned(),
                health01: 1.0,
                quantity: None,
                wetness01: 0.35,
                is_attachment: true,
            },
        ];
        let ct_payload = encode_world_container_payload(0.45, Some(1.0), &children);
        {
            let mut store = WorldObjectStore::open(&dir.0).expect("open");
            store
                .upsert(PersistedWorldObject {
                    object_id: 3001,
                    kind: WorldObjectKind::StashContainer,
                    classname: "MediumTent".to_owned(),
                    position: [4500.0, 20.0, 5500.0],
                    yaw: 1.2,
                    health01: 0.95,
                    state_flags: 0,
                    payload: ct_payload,
                })
                .unwrap();
            store.flush().unwrap();
        }
        let reopened = WorldObjectStore::open(&dir.0).expect("reopen");
        let loaded = reopened.get(3001).expect("container");
        let (wet, qty, decoded_children) = decode_world_container_payload(&loaded.payload).unwrap();
        assert!((wet - 0.45).abs() < 1e-4);
        assert_eq!(qty, Some(1.0));
        assert_eq!(decoded_children.len(), 2);
        assert_eq!(decoded_children[0].classname, "Apple");
        assert_eq!(decoded_children[0].quantity, Some(75.0));
        assert!(decoded_children[1].is_attachment);
    }

    #[test]
    fn nested_nc01_container_roundtrips_with_legacy_ct01_and_dr01_dr03_compatibility() {
        let dir = TempWorldDir::new("nested_nc01_legacy");

        // 1. Nested tree payload: UndergroundStash -> WoodenCrate -> SmallProtectorCase -> BandageDressing + Raw ChickenBreastMeat
        let tree = vec![PersistedContainerChild {
            item: PersistedChildItem {
                classname: "WoodenCrate".to_owned(),
                health01: 0.95,
                quantity: None,
                wetness01: 0.1,
                is_attachment: false,
            },
            food_stage: 0,
            ammo_count: None,
            slot_id: 0,
            children: vec![
                PersistedContainerChild {
                    item: PersistedChildItem {
                        classname: "SmallProtectorCase".to_owned(),
                        health01: 0.85,
                        quantity: None,
                        wetness01: 0.0,
                        is_attachment: false,
                    },
                    food_stage: 0,
                    ammo_count: None,
                    slot_id: 0,
                    children: vec![PersistedContainerChild {
                        item: PersistedChildItem {
                            classname: "BandageDressing".to_owned(),
                            health01: 1.0,
                            quantity: Some(4.0),
                            wetness01: 0.0,
                            is_attachment: false,
                        },
                        food_stage: 0,
                        ammo_count: None,
                        slot_id: 0,
                        children: Vec::new(),
                    }],
                },
                PersistedContainerChild {
                    item: PersistedChildItem {
                        classname: "ChickenBreastMeat".to_owned(),
                        health01: 1.0,
                        quantity: Some(250.0),
                        wetness01: 0.0,
                        is_attachment: false,
                    },
                    food_stage: 1, // Raw
                    ammo_count: None,
                    slot_id: 0,
                    children: Vec::new(),
                },
            ],
        }];
        let nc_payload = encode_world_container_tree_payload(0.25, None, &tree);

        // 2. Legacy CT01 record (no NC01 suffix)
        let legacy_ct01 = encode_world_container_payload(
            0.3,
            Some(2.0),
            &[PersistedChildItem {
                classname: "Rag".to_owned(),
                health01: 0.8,
                quantity: Some(3.0),
                wetness01: 0.1,
                is_attachment: false,
            }],
        );

        // 3. Legacy DR01, DR02, DR03 door-state records alongside StashContainer records
        let mut dr01 = b"DR01".to_vec();
        dr01.extend_from_slice(&0x8000_0000_0000_0001u64.to_le_bytes());
        dr01.extend_from_slice(&2u16.to_le_bytes());
        dr01.extend_from_slice(&[1, 0]);

        let mut dr02 = b"DR02".to_vec();
        dr02.extend_from_slice(&0x8000_0000_0000_0002u64.to_le_bytes());
        dr02.extend_from_slice(&1u16.to_le_bytes());
        dr02.push(1);
        dr02.extend_from_slice(&1u16.to_le_bytes());
        dr02.extend_from_slice(&0u16.to_le_bytes());
        dr02.extend_from_slice(&100.0f32.to_le_bytes());
        dr02.extend_from_slice(&10.0f32.to_le_bytes());
        dr02.extend_from_slice(&200.0f32.to_le_bytes());

        let mut dr03 = b"DR03".to_vec();
        dr03.extend_from_slice(&0x8000_0000_0000_0003u64.to_le_bytes());
        dr03.extend_from_slice(&1u16.to_le_bytes());
        dr03.push(0);
        dr03.extend_from_slice(&1u16.to_le_bytes());
        dr03.extend_from_slice(&0u16.to_le_bytes());
        dr03.extend_from_slice(&105.0f32.to_le_bytes());
        dr03.extend_from_slice(&10.0f32.to_le_bytes());
        dr03.extend_from_slice(&205.0f32.to_le_bytes());

        {
            let mut store = AsyncWorldObjectStore::open(&dir.0).unwrap();
            store
                .upsert(PersistedWorldObject {
                    object_id: 4001,
                    kind: WorldObjectKind::StashContainer,
                    classname: "UndergroundStash".to_owned(),
                    position: [4000.0, 10.0, 4000.0],
                    yaw: 0.0,
                    health01: 1.0,
                    state_flags: 0,
                    payload: nc_payload,
                })
                .unwrap();
            store
                .upsert(PersistedWorldObject {
                    object_id: 4002,
                    kind: WorldObjectKind::StashContainer,
                    classname: "WoodenCrate".to_owned(),
                    position: [4002.0, 10.0, 4002.0],
                    yaw: 0.5,
                    health01: 0.9,
                    state_flags: 0,
                    payload: legacy_ct01,
                })
                .unwrap();
            for (oid, dr) in [(4010, dr01.clone()), (4011, dr02.clone()), (4012, dr03.clone())] {
                store
                    .upsert(PersistedWorldObject {
                        object_id: oid,
                        kind: WorldObjectKind::DoorState,
                        classname: "Land_House_1W01".to_owned(),
                        position: [4010.0, 10.0, 4010.0],
                        yaw: 0.0,
                        health01: 1.0,
                        state_flags: 1,
                        payload: dr,
                    })
                    .unwrap();
            }
            // Patch wetness on nested container and ensure NC01 survives intact.
            assert!(store.update_ground_wetness(4001, 0.75));
            store.shutdown_and_flush().unwrap();
        }

        let reopened = AsyncWorldObjectStore::open(&dir.0).unwrap();
        let stash = reopened.get(4001).unwrap();
        // Legacy flat decoder still reads top-level WoodenCrate
        let (wet_flat, _, flat_children) = decode_world_container_payload(&stash.payload).unwrap();
        assert!((wet_flat - 0.75).abs() < 1e-4);
        assert_eq!(flat_children.len(), 1);
        assert_eq!(flat_children[0].classname, "WoodenCrate");

        // Tree decoder reads full nested hierarchy + food_stage
        let (wet_tree, _, dec_tree) = decode_world_container_tree_payload(&stash.payload).unwrap();
        assert!((wet_tree - 0.75).abs() < 1e-4);
        assert_eq!(dec_tree.len(), 1);
        assert_eq!(dec_tree[0].children.len(), 2);
        assert_eq!(dec_tree[0].children[0].item.classname, "SmallProtectorCase");
        assert_eq!(dec_tree[0].children[0].children[0].item.classname, "BandageDressing");
        assert_eq!(dec_tree[0].children[0].children[0].item.quantity, Some(4.0));
        assert_eq!(dec_tree[0].children[1].item.classname, "ChickenBreastMeat");
        assert_eq!(dec_tree[0].children[1].food_stage, 1);

        // Legacy CT01 decodes via tree decoder as 1-level leaf
        let legacy_loaded = reopened.get(4002).unwrap();
        let (lwet, lqty, ltree) = decode_world_container_tree_payload(&legacy_loaded.payload).unwrap();
        assert!((lwet - 0.3).abs() < 1e-4);
        assert_eq!(lqty, Some(2.0));
        assert_eq!(ltree.len(), 1);
        assert_eq!(ltree[0].item.classname, "Rag");
        assert!(ltree[0].children.is_empty());

        // DR01-DR03 bytes remain intact
        assert_eq!(reopened.get(4010).unwrap().payload, dr01);
        assert_eq!(reopened.get(4011).unwrap().payload, dr02);
        assert_eq!(reopened.get(4012).unwrap().payload, dr03);
    }
}
