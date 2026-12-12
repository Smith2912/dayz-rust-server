//! Clean-room binary persistence codecs for Vanilla DayZ Central Economy (CE)
//! `storage_1/data/types.bin` and `storage_1/data/vehicles.bin`.
//!
//! Features:
//! - Deterministic binary serialization with magic headers, format versioning,
//!   and trailing IEEE 802.3 CRC-32 checksums.
//! - Atomic crash-safe writes (temp file + `sync_all` + rename) with DayZ-style
//!   `.001`/`.002` rolling backup rotation.
//! - Automatic backup fallback and optional `open_with_auto_fix` quarantine recovery.
//! - Strict bounds and finiteness validation on untrusted input files.

use crate::storage_file::crc32_ieee;
use serde::{Deserialize, Serialize};
use std::{
    collections::HashSet,
    fmt,
    fs::{self, File},
    io::Write,
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
};

pub const VANILLA_CE_DATA_SUBDIR: &str = "data";
pub const VANILLA_TYPES_FILENAME: &str = "types.bin";
pub const VANILLA_VEHICLES_FILENAME: &str = "vehicles.bin";
pub const VANILLA_TYPES_MAGIC: [u8; 8] = *b"DZCTYP01";
pub const VANILLA_VEHICLES_MAGIC: [u8; 8] = *b"DZCVEH01";
pub const VANILLA_CE_FORMAT_VERSION: u16 = 1;

pub const DEFAULT_VANILLA_CE_BACKUPS: usize = 2;
pub const MAX_VANILLA_CE_BACKUPS: usize = 32;

pub const MAX_CE_TYPE_ENTRIES: usize = 65_536;
pub const MAX_CE_PERSISTED_ITEMS: usize = 250_000;
pub const MAX_CE_PERSISTED_VEHICLES: usize = 16_384;
pub const MAX_CE_CLASSNAME_BYTES: usize = 256;
pub const MAX_CE_CHILDREN_PER_ITEM: usize = 512;
pub const MAX_CE_VEHICLE_PARTS: usize = 128;
pub const MAX_CE_VEHICLE_WHEELS: usize = 16;
pub const MAX_CE_VEHICLE_CARGO: usize = 512;
pub const MAX_CE_EXTRA_PAYLOAD_BYTES: usize = 64 * 1024;
pub const DEFAULT_ITEM_LIFETIME_SEC: u32 = 14_400;
pub const DEFAULT_STASH_LIFETIME_SEC: u32 = 3_888_000;
pub const DEFAULT_VEHICLE_LIFETIME_SEC: u32 = 3_888_000;

/// 8B magic + 2B version + 2B flags + 8B world_time + 4B type_count + 4B item_count + 4B crc32 = 32B
const MIN_TYPES_FILE_LEN: usize = 32;
/// 8B magic + 2B version + 2B flags + 8B world_time + 4B vehicle_count + 4B crc32 = 28B
const MIN_VEHICLES_FILE_LEN: usize = 28;

/// DayZ 128-bit persistent entity identifier `[b1, b2, b3, b4]`.
pub type PersistentId = [u32; 4];

/// Returns `<storage_dir>/data/types.bin`.
pub fn types_bin_path(storage_dir: &Path) -> PathBuf {
    storage_dir
        .join(VANILLA_CE_DATA_SUBDIR)
        .join(VANILLA_TYPES_FILENAME)
}

/// Returns `<storage_dir>/data/vehicles.bin`.
pub fn vehicles_bin_path(storage_dir: &Path) -> PathBuf {
    storage_dir
        .join(VANILLA_CE_DATA_SUBDIR)
        .join(VANILLA_VEHICLES_FILENAME)
}

/// Returns DayZ-style 3-digit zero-padded rolling backup path (`<path>.001`, `<path>.002`, ...).
pub fn vanilla_backup_path_for(path: &Path, index: usize) -> PathBuf {
    let mut os = path.as_os_str().to_os_string();
    os.push(format!(".{index:03}"));
    PathBuf::from(os)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VanillaCeError {
    Io(String),
    Truncated { len: usize, min: usize },
    BadMagic,
    UnsupportedVersion(u16),
    ChecksumMismatch { expected: u32, actual: u32 },
    CorruptRecord { offset: usize, reason: &'static str },
    LimitExceeded { kind: &'static str, count: usize, max: usize },
    InvalidEntry { reason: &'static str },
}

impl fmt::Display for VanillaCeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(msg) => write!(f, "vanilla CE storage I/O error: {msg}"),
            Self::Truncated { len, min } => {
                write!(f, "vanilla CE file truncated ({len} < {min} bytes)")
            }
            Self::BadMagic => write!(f, "vanilla CE file invalid magic header"),
            Self::UnsupportedVersion(v) => {
                write!(f, "vanilla CE file unsupported format version {v}")
            }
            Self::ChecksumMismatch { expected, actual } => write!(
                f,
                "vanilla CE CRC-32 mismatch: expected {expected:#010x}, got {actual:#010x}"
            ),
            Self::CorruptRecord { offset, reason } => {
                write!(f, "vanilla CE corrupt record at byte {offset}: {reason}")
            }
            Self::LimitExceeded { kind, count, max } => {
                write!(f, "vanilla CE {kind} count {count} exceeds limit {max}")
            }
            Self::InvalidEntry { reason } => write!(f, "invalid vanilla CE entry: {reason}"),
        }
    }
}

impl std::error::Error for VanillaCeError {}

/// CE `types.xml` economy tracking entry persisted inside `data/types.bin`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VanillaCeTypeEntry {
    pub classname: String,
    pub nominal: u32,
    pub spawned: u32,
    pub queued: u32,
    pub lifetime_sec: u32,
    pub restock_sec: u32,
}

/// Child cargo or attachment item persisted inside a container item or vehicle trunk.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct VanillaCeChildItem {
    pub persistent_id: PersistentId,
    pub classname: String,
    pub health01: f32,
    pub quantity: Option<f32>,
    pub wetness01: f32,
    pub is_attachment: bool,
}

/// Persisted world item category in `data/types.bin`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[repr(u8)]
pub enum VanillaCeItemKind {
    DynamicLoot = 0,
    StashContainer = 1,
    DoorState = 2,
    Fireplace = 4,
    BaseStructure = 5,
}

impl VanillaCeItemKind {
    pub const fn as_u8(self) -> u8 {
        self as u8
    }

    pub const fn from_u8(v: u8) -> Option<Self> {
        match v {
            0 => Some(Self::DynamicLoot),
            1 => Some(Self::StashContainer),
            2 => Some(Self::DoorState),
            4 => Some(Self::Fireplace),
            5 => Some(Self::BaseStructure),
            _ => None,
        }
    }
}

/// Persisted dynamic loot, stash, container, or static structure item in `data/types.bin`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct VanillaCeItemRecord {
    pub persistent_id: PersistentId,
    pub kind: VanillaCeItemKind,
    pub classname: String,
    pub position: [f32; 3],
    /// `[yaw, pitch, roll]` in radians.
    pub orientation: [f32; 3],
    pub health01: f32,
    pub quantity: Option<f32>,
    pub wetness01: f32,
    pub lifetime_sec: u32,
    pub state_flags: u32,
    pub children: Vec<VanillaCeChildItem>,
    pub extra_payload: Vec<u8>,
}

/// Persisted Central Economy `data/types.bin` snapshot.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct VanillaTypesBin {
    pub format_version: u16,
    pub world_time_sec: u64,
    pub type_entries: Vec<VanillaCeTypeEntry>,
    pub items: Vec<VanillaCeItemRecord>,
}

impl Default for VanillaTypesBin {
    fn default() -> Self {
        Self::new()
    }
}

impl VanillaTypesBin {
    pub fn new() -> Self {
        Self {
            format_version: VANILLA_CE_FORMAT_VERSION,
            world_time_sec: 0,
            type_entries: Vec::new(),
            items: Vec::new(),
        }
    }

    pub fn open(storage_dir: impl AsRef<Path>) -> Result<Self, VanillaCeError> {
        Self::open_with_auto_fix(storage_dir, false)
    }

    pub fn open_with_auto_fix(
        storage_dir: impl AsRef<Path>,
        auto_fix: bool,
    ) -> Result<Self, VanillaCeError> {
        Self::open_file_with_auto_fix(types_bin_path(storage_dir.as_ref()), auto_fix)
    }

    pub fn open_file(path: impl AsRef<Path>) -> Result<Self, VanillaCeError> {
        Self::open_file_with_auto_fix(path, false)
    }

    pub fn open_file_with_auto_fix(
        path: impl AsRef<Path>,
        auto_fix: bool,
    ) -> Result<Self, VanillaCeError> {
        match open_vanilla_with_backup_recovery_or_autofix(
            path.as_ref(),
            auto_fix,
            Self::decode,
            VanillaCeError::Io,
        )? {
            Some(decoded) => Ok(decoded),
            None => Ok(Self::new()),
        }
    }

    /// Saves atomically to `<storage_dir>/data/types.bin` with `.001`/`.002` rolling backups.
    pub fn save(&self, storage_dir: impl AsRef<Path>) -> Result<(), VanillaCeError> {
        self.save_file(
            types_bin_path(storage_dir.as_ref()),
            DEFAULT_VANILLA_CE_BACKUPS,
        )
    }

    /// Saves atomically to `path` with up to `max_backups` `.001`..`.032` rolling backups.
    pub fn save_file(
        &self,
        path: impl AsRef<Path>,
        max_backups: usize,
    ) -> Result<(), VanillaCeError> {
        let encoded = self.encode()?;
        write_atomic_vanilla_with_backups(path.as_ref(), &encoded, max_backups)
            .map_err(VanillaCeError::Io)
    }

    pub fn validate(&self) -> Result<(), VanillaCeError> {
        if self.format_version != VANILLA_CE_FORMAT_VERSION {
            return Err(VanillaCeError::UnsupportedVersion(self.format_version));
        }
        if self.type_entries.len() > MAX_CE_TYPE_ENTRIES {
            return Err(VanillaCeError::LimitExceeded {
                kind: "type_entries",
                count: self.type_entries.len(),
                max: MAX_CE_TYPE_ENTRIES,
            });
        }
        if self.items.len() > MAX_CE_PERSISTED_ITEMS {
            return Err(VanillaCeError::LimitExceeded {
                kind: "items",
                count: self.items.len(),
                max: MAX_CE_PERSISTED_ITEMS,
            });
        }

        let mut seen_types = HashSet::with_capacity(self.type_entries.len().min(1024));
        for entry in &self.type_entries {
            validate_classname(&entry.classname)?;
            if !seen_types.insert(entry.classname.as_str()) {
                return Err(VanillaCeError::InvalidEntry {
                    reason: "duplicate CE type_entry classname",
                });
            }
        }

        let mut seen_pids = HashSet::with_capacity(self.items.len().min(1024));
        for item in &self.items {
            if item.persistent_id == [0, 0, 0, 0] {
                return Err(VanillaCeError::InvalidEntry {
                    reason: "item persistent_id must be non-zero",
                });
            }
            if !seen_pids.insert(item.persistent_id) {
                return Err(VanillaCeError::InvalidEntry {
                    reason: "duplicate item persistent_id",
                });
            }
            validate_classname(&item.classname)?;
            if item.position.iter().any(|v| !v.is_finite())
                || item.orientation.iter().any(|v| !v.is_finite())
                || !item.health01.is_finite()
                || !item.wetness01.is_finite()
                || item.quantity.is_some_and(|q| !q.is_finite())
            {
                return Err(VanillaCeError::InvalidEntry {
                    reason: "item contains non-finite float",
                });
            }
            if item.children.len() > MAX_CE_CHILDREN_PER_ITEM {
                return Err(VanillaCeError::LimitExceeded {
                    kind: "item children",
                    count: item.children.len(),
                    max: MAX_CE_CHILDREN_PER_ITEM,
                });
            }
            for child in &item.children {
                validate_child_item(child)?;
            }
            if item.extra_payload.len() > MAX_CE_EXTRA_PAYLOAD_BYTES {
                return Err(VanillaCeError::LimitExceeded {
                    kind: "item extra_payload bytes",
                    count: item.extra_payload.len(),
                    max: MAX_CE_EXTRA_PAYLOAD_BYTES,
                });
            }
        }

        Ok(())
    }

    pub fn encode(&self) -> Result<Vec<u8>, VanillaCeError> {
        self.validate()?;
        let mut buf = Vec::with_capacity(
            MIN_TYPES_FILE_LEN + self.type_entries.len() * 32 + self.items.len() * 80,
        );
        buf.extend_from_slice(&VANILLA_TYPES_MAGIC);
        buf.extend_from_slice(&self.format_version.to_le_bytes());
        buf.extend_from_slice(&0u16.to_le_bytes()); // reserved flags
        buf.extend_from_slice(&self.world_time_sec.to_le_bytes());
        buf.extend_from_slice(&(self.type_entries.len() as u32).to_le_bytes());
        buf.extend_from_slice(&(self.items.len() as u32).to_le_bytes());

        for entry in &self.type_entries {
            write_str_u16(&mut buf, &entry.classname);
            buf.extend_from_slice(&entry.nominal.to_le_bytes());
            buf.extend_from_slice(&entry.spawned.to_le_bytes());
            buf.extend_from_slice(&entry.queued.to_le_bytes());
            buf.extend_from_slice(&entry.lifetime_sec.to_le_bytes());
            buf.extend_from_slice(&entry.restock_sec.to_le_bytes());
        }

        for item in &self.items {
            write_pid(&mut buf, item.persistent_id);
            buf.push(item.kind.as_u8());
            write_str_u16(&mut buf, &item.classname);
            for v in item.position {
                buf.extend_from_slice(&v.to_le_bytes());
            }
            for v in item.orientation {
                buf.extend_from_slice(&v.to_le_bytes());
            }
            buf.extend_from_slice(&item.health01.to_le_bytes());
            write_opt_f32(&mut buf, item.quantity);
            buf.extend_from_slice(&item.wetness01.to_le_bytes());
            buf.extend_from_slice(&item.lifetime_sec.to_le_bytes());
            buf.extend_from_slice(&item.state_flags.to_le_bytes());
            buf.extend_from_slice(&(item.children.len() as u16).to_le_bytes());
            for child in &item.children {
                write_child_item(&mut buf, child);
            }
            buf.extend_from_slice(&(item.extra_payload.len() as u32).to_le_bytes());
            buf.extend_from_slice(&item.extra_payload);
        }

        let crc = crc32_ieee(&buf);
        buf.extend_from_slice(&crc.to_le_bytes());
        Ok(buf)
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, VanillaCeError> {
        if bytes.len() < MIN_TYPES_FILE_LEN {
            return Err(VanillaCeError::Truncated {
                len: bytes.len(),
                min: MIN_TYPES_FILE_LEN,
            });
        }
        let payload_end = bytes.len() - 4;
        let expected_crc = u32::from_le_bytes(
            bytes[payload_end..bytes.len()]
                .try_into()
                .expect("4-byte CRC-32"),
        );
        let actual_crc = crc32_ieee(&bytes[..payload_end]);
        if actual_crc != expected_crc {
            return Err(VanillaCeError::ChecksumMismatch {
                expected: expected_crc,
                actual: actual_crc,
            });
        }
        if bytes[0..8] != VANILLA_TYPES_MAGIC {
            return Err(VanillaCeError::BadMagic);
        }
        let format_version = u16::from_le_bytes([bytes[8], bytes[9]]);
        if format_version != VANILLA_CE_FORMAT_VERSION {
            return Err(VanillaCeError::UnsupportedVersion(format_version));
        }
        let flags = u16::from_le_bytes([bytes[10], bytes[11]]);
        if flags != 0 {
            return Err(VanillaCeError::CorruptRecord {
                offset: 10,
                reason: "non-zero reserved flags in types.bin header",
            });
        }
        let world_time_sec =
            u64::from_le_bytes(bytes[12..20].try_into().expect("8-byte world_time_sec"));
        let type_count =
            u32::from_le_bytes(bytes[20..24].try_into().expect("4-byte type_count")) as usize;
        let item_count =
            u32::from_le_bytes(bytes[24..28].try_into().expect("4-byte item_count")) as usize;
        if type_count > MAX_CE_TYPE_ENTRIES {
            return Err(VanillaCeError::LimitExceeded {
                kind: "type_entries",
                count: type_count,
                max: MAX_CE_TYPE_ENTRIES,
            });
        }
        if item_count > MAX_CE_PERSISTED_ITEMS {
            return Err(VanillaCeError::LimitExceeded {
                kind: "items",
                count: item_count,
                max: MAX_CE_PERSISTED_ITEMS,
            });
        }

        let body = &bytes[..payload_end];
        let mut pos = 28usize;

        let mut type_entries = Vec::with_capacity(type_count.min(1024));
        let mut seen_types = HashSet::with_capacity(type_count.min(1024));
        for _ in 0..type_count {
            let classname = read_str_u16(body, &mut pos, MAX_CE_CLASSNAME_BYTES)?;
            if !seen_types.insert(classname.clone()) {
                return Err(VanillaCeError::CorruptRecord {
                    offset: pos,
                    reason: "duplicate CE type_entry classname",
                });
            }
            let nominal = read_u32(body, &mut pos)?;
            let spawned = read_u32(body, &mut pos)?;
            let queued = read_u32(body, &mut pos)?;
            let lifetime_sec = read_u32(body, &mut pos)?;
            let restock_sec = read_u32(body, &mut pos)?;
            type_entries.push(VanillaCeTypeEntry {
                classname,
                nominal,
                spawned,
                queued,
                lifetime_sec,
                restock_sec,
            });
        }

        let mut items = Vec::with_capacity(item_count.min(1024));
        let mut seen_pids = HashSet::with_capacity(item_count.min(1024));
        for _ in 0..item_count {
            let pid_off = pos;
            let persistent_id = read_pid(body, &mut pos)?;
            if persistent_id == [0, 0, 0, 0] {
                return Err(VanillaCeError::CorruptRecord {
                    offset: pid_off,
                    reason: "item persistent_id must be non-zero",
                });
            }
            if !seen_pids.insert(persistent_id) {
                return Err(VanillaCeError::CorruptRecord {
                    offset: pid_off,
                    reason: "duplicate item persistent_id",
                });
            }
            let kind_raw = read_u8(body, &mut pos)?;
            let kind = VanillaCeItemKind::from_u8(kind_raw).ok_or(
                VanillaCeError::CorruptRecord {
                    offset: pos - 1,
                    reason: "unknown VanillaCeItemKind discriminant",
                },
            )?;
            let classname = read_str_u16(body, &mut pos, MAX_CE_CLASSNAME_BYTES)?;
            let position = [
                read_finite_f32(body, &mut pos)?,
                read_finite_f32(body, &mut pos)?,
                read_finite_f32(body, &mut pos)?,
            ];
            let orientation = [
                read_finite_f32(body, &mut pos)?,
                read_finite_f32(body, &mut pos)?,
                read_finite_f32(body, &mut pos)?,
            ];
            let health01 = read_finite_f32(body, &mut pos)?;
            let quantity = read_opt_f32(body, &mut pos)?;
            let wetness01 = read_finite_f32(body, &mut pos)?;
            let lifetime_sec = read_u32(body, &mut pos)?;
            let state_flags = read_u32(body, &mut pos)?;
            let child_count = usize::from(read_u16(body, &mut pos)?);
            if child_count > MAX_CE_CHILDREN_PER_ITEM {
                return Err(VanillaCeError::LimitExceeded {
                    kind: "item children",
                    count: child_count,
                    max: MAX_CE_CHILDREN_PER_ITEM,
                });
            }
            let mut children = Vec::with_capacity(child_count.min(64));
            for _ in 0..child_count {
                children.push(read_child_item(body, &mut pos)?);
            }
            let extra_len = read_u32(body, &mut pos)? as usize;
            if extra_len > MAX_CE_EXTRA_PAYLOAD_BYTES {
                return Err(VanillaCeError::LimitExceeded {
                    kind: "item extra_payload bytes",
                    count: extra_len,
                    max: MAX_CE_EXTRA_PAYLOAD_BYTES,
                });
            }
            let extra_payload = body
                .get(pos..pos.saturating_add(extra_len))
                .ok_or(VanillaCeError::CorruptRecord {
                    offset: pos,
                    reason: "truncated item extra_payload",
                })?
                .to_vec();
            pos += extra_len;

            items.push(VanillaCeItemRecord {
                persistent_id,
                kind,
                classname,
                position,
                orientation,
                health01,
                quantity,
                wetness01,
                lifetime_sec,
                state_flags,
                children,
                extra_payload,
            });
        }

        if pos != payload_end {
            return Err(VanillaCeError::CorruptRecord {
                offset: pos,
                reason: "trailing bytes before CRC-32 footer in types.bin",
            });
        }

        Ok(Self {
            format_version,
            world_time_sec,
            type_entries,
            items,
        })
    }
}

/// Persisted vehicle fluid levels in liters.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct VanillaVehicleFluids {
    pub fuel_l: f32,
    pub oil_l: f32,
    pub coolant_l: f32,
    pub brake_l: f32,
}

impl Default for VanillaVehicleFluids {
    fn default() -> Self {
        Self {
            fuel_l: 0.0,
            oil_l: 0.0,
            coolant_l: 0.0,
            brake_l: 1.0,
        }
    }
}

/// Persisted attached vehicle part entry (wheels, doors, radiator, battery, spark/glow plug, headlights).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct VanillaVehiclePart {
    pub slot_name: String,
    pub classname: String,
    pub health01: f32,
    pub is_attached: bool,
}

/// Persisted vehicle record inside `data/vehicles.bin`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct VanillaVehicleRecord {
    pub persistent_id: PersistentId,
    pub classname: String,
    pub position: [f32; 3],
    /// `[yaw, pitch, roll]` in radians.
    pub orientation: [f32; 3],
    pub health01: f32,
    pub engine_health01: f32,
    pub lifetime_sec: u32,
    pub state_flags: u32,
    pub headlights_on: bool,
    pub doors_open_mask: u8,
    pub fluids: VanillaVehicleFluids,
    pub has_battery: bool,
    pub battery_health01: f32,
    pub has_ignition_plug: bool,
    pub ignition_plug_health01: f32,
    pub has_radiator: bool,
    pub radiator_health01: f32,
    pub wheel_healths: Vec<f32>,
    pub attached_parts: Vec<VanillaVehiclePart>,
    pub trunk_cargo: Vec<VanillaCeChildItem>,
}

/// Persisted Central Economy `data/vehicles.bin` snapshot.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct VanillaVehiclesBin {
    pub format_version: u16,
    pub world_time_sec: u64,
    pub vehicles: Vec<VanillaVehicleRecord>,
}

impl Default for VanillaVehiclesBin {
    fn default() -> Self {
        Self::new()
    }
}

impl VanillaVehiclesBin {
    pub fn new() -> Self {
        Self {
            format_version: VANILLA_CE_FORMAT_VERSION,
            world_time_sec: 0,
            vehicles: Vec::new(),
        }
    }

    pub fn open(storage_dir: impl AsRef<Path>) -> Result<Self, VanillaCeError> {
        Self::open_with_auto_fix(storage_dir, false)
    }

    pub fn open_with_auto_fix(
        storage_dir: impl AsRef<Path>,
        auto_fix: bool,
    ) -> Result<Self, VanillaCeError> {
        Self::open_file_with_auto_fix(vehicles_bin_path(storage_dir.as_ref()), auto_fix)
    }

    pub fn open_file(path: impl AsRef<Path>) -> Result<Self, VanillaCeError> {
        Self::open_file_with_auto_fix(path, false)
    }

    pub fn open_file_with_auto_fix(
        path: impl AsRef<Path>,
        auto_fix: bool,
    ) -> Result<Self, VanillaCeError> {
        match open_vanilla_with_backup_recovery_or_autofix(
            path.as_ref(),
            auto_fix,
            Self::decode,
            VanillaCeError::Io,
        )? {
            Some(decoded) => Ok(decoded),
            None => Ok(Self::new()),
        }
    }

    /// Saves atomically to `<storage_dir>/data/vehicles.bin` with `.001`/`.002` rolling backups.
    pub fn save(&self, storage_dir: impl AsRef<Path>) -> Result<(), VanillaCeError> {
        self.save_file(
            vehicles_bin_path(storage_dir.as_ref()),
            DEFAULT_VANILLA_CE_BACKUPS,
        )
    }

    /// Saves atomically to `path` with up to `max_backups` `.001`..`.032` rolling backups.
    pub fn save_file(
        &self,
        path: impl AsRef<Path>,
        max_backups: usize,
    ) -> Result<(), VanillaCeError> {
        let encoded = self.encode()?;
        write_atomic_vanilla_with_backups(path.as_ref(), &encoded, max_backups)
            .map_err(VanillaCeError::Io)
    }

    pub fn validate(&self) -> Result<(), VanillaCeError> {
        if self.format_version != VANILLA_CE_FORMAT_VERSION {
            return Err(VanillaCeError::UnsupportedVersion(self.format_version));
        }
        if self.vehicles.len() > MAX_CE_PERSISTED_VEHICLES {
            return Err(VanillaCeError::LimitExceeded {
                kind: "vehicles",
                count: self.vehicles.len(),
                max: MAX_CE_PERSISTED_VEHICLES,
            });
        }

        let mut seen_pids = HashSet::with_capacity(self.vehicles.len().min(256));
        for veh in &self.vehicles {
            if veh.persistent_id == [0, 0, 0, 0] {
                return Err(VanillaCeError::InvalidEntry {
                    reason: "vehicle persistent_id must be non-zero",
                });
            }
            if !seen_pids.insert(veh.persistent_id) {
                return Err(VanillaCeError::InvalidEntry {
                    reason: "duplicate vehicle persistent_id",
                });
            }
            validate_classname(&veh.classname)?;
            let scalars = [
                veh.position[0],
                veh.position[1],
                veh.position[2],
                veh.orientation[0],
                veh.orientation[1],
                veh.orientation[2],
                veh.health01,
                veh.engine_health01,
                veh.fluids.fuel_l,
                veh.fluids.oil_l,
                veh.fluids.coolant_l,
                veh.fluids.brake_l,
                veh.battery_health01,
                veh.ignition_plug_health01,
                veh.radiator_health01,
            ];
            if scalars.iter().any(|v| !v.is_finite())
                || veh.wheel_healths.iter().any(|v| !v.is_finite())
            {
                return Err(VanillaCeError::InvalidEntry {
                    reason: "vehicle contains non-finite float",
                });
            }
            if veh.wheel_healths.len() > MAX_CE_VEHICLE_WHEELS {
                return Err(VanillaCeError::LimitExceeded {
                    kind: "vehicle wheels",
                    count: veh.wheel_healths.len(),
                    max: MAX_CE_VEHICLE_WHEELS,
                });
            }
            if veh.attached_parts.len() > MAX_CE_VEHICLE_PARTS {
                return Err(VanillaCeError::LimitExceeded {
                    kind: "vehicle attached_parts",
                    count: veh.attached_parts.len(),
                    max: MAX_CE_VEHICLE_PARTS,
                });
            }
            for part in &veh.attached_parts {
                validate_classname(&part.slot_name)?;
                validate_classname(&part.classname)?;
                if !part.health01.is_finite() {
                    return Err(VanillaCeError::InvalidEntry {
                        reason: "vehicle part health01 is non-finite",
                    });
                }
            }
            if veh.trunk_cargo.len() > MAX_CE_VEHICLE_CARGO {
                return Err(VanillaCeError::LimitExceeded {
                    kind: "vehicle trunk_cargo",
                    count: veh.trunk_cargo.len(),
                    max: MAX_CE_VEHICLE_CARGO,
                });
            }
            for item in &veh.trunk_cargo {
                validate_child_item(item)?;
            }
        }

        Ok(())
    }

    pub fn encode(&self) -> Result<Vec<u8>, VanillaCeError> {
        self.validate()?;
        let mut buf = Vec::with_capacity(MIN_VEHICLES_FILE_LEN + self.vehicles.len() * 160);
        buf.extend_from_slice(&VANILLA_VEHICLES_MAGIC);
        buf.extend_from_slice(&self.format_version.to_le_bytes());
        buf.extend_from_slice(&0u16.to_le_bytes());
        buf.extend_from_slice(&self.world_time_sec.to_le_bytes());
        buf.extend_from_slice(&(self.vehicles.len() as u32).to_le_bytes());

        for veh in &self.vehicles {
            write_pid(&mut buf, veh.persistent_id);
            write_str_u16(&mut buf, &veh.classname);
            for v in veh.position {
                buf.extend_from_slice(&v.to_le_bytes());
            }
            for v in veh.orientation {
                buf.extend_from_slice(&v.to_le_bytes());
            }
            buf.extend_from_slice(&veh.health01.to_le_bytes());
            buf.extend_from_slice(&veh.engine_health01.to_le_bytes());
            buf.extend_from_slice(&veh.lifetime_sec.to_le_bytes());
            buf.extend_from_slice(&veh.state_flags.to_le_bytes());
            let part_flags = u8::from(veh.headlights_on)
                | (u8::from(veh.has_battery) << 1)
                | (u8::from(veh.has_ignition_plug) << 2)
                | (u8::from(veh.has_radiator) << 3);
            buf.push(part_flags);
            buf.push(veh.doors_open_mask);
            for v in [
                veh.fluids.fuel_l,
                veh.fluids.oil_l,
                veh.fluids.coolant_l,
                veh.fluids.brake_l,
                veh.battery_health01,
                veh.ignition_plug_health01,
                veh.radiator_health01,
            ] {
                buf.extend_from_slice(&v.to_le_bytes());
            }
            buf.push(veh.wheel_healths.len() as u8);
            for &wh in &veh.wheel_healths {
                buf.extend_from_slice(&wh.to_le_bytes());
            }
            buf.extend_from_slice(&(veh.attached_parts.len() as u16).to_le_bytes());
            for part in &veh.attached_parts {
                write_str_u16(&mut buf, &part.slot_name);
                write_str_u16(&mut buf, &part.classname);
                buf.extend_from_slice(&part.health01.to_le_bytes());
                buf.push(u8::from(part.is_attached));
            }
            buf.extend_from_slice(&(veh.trunk_cargo.len() as u16).to_le_bytes());
            for item in &veh.trunk_cargo {
                write_child_item(&mut buf, item);
            }
        }

        let crc = crc32_ieee(&buf);
        buf.extend_from_slice(&crc.to_le_bytes());
        Ok(buf)
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, VanillaCeError> {
        if bytes.len() < MIN_VEHICLES_FILE_LEN {
            return Err(VanillaCeError::Truncated {
                len: bytes.len(),
                min: MIN_VEHICLES_FILE_LEN,
            });
        }
        let payload_end = bytes.len() - 4;
        let expected_crc = u32::from_le_bytes(
            bytes[payload_end..bytes.len()]
                .try_into()
                .expect("4-byte CRC-32"),
        );
        let actual_crc = crc32_ieee(&bytes[..payload_end]);
        if actual_crc != expected_crc {
            return Err(VanillaCeError::ChecksumMismatch {
                expected: expected_crc,
                actual: actual_crc,
            });
        }
        if bytes[0..8] != VANILLA_VEHICLES_MAGIC {
            return Err(VanillaCeError::BadMagic);
        }
        let format_version = u16::from_le_bytes([bytes[8], bytes[9]]);
        if format_version != VANILLA_CE_FORMAT_VERSION {
            return Err(VanillaCeError::UnsupportedVersion(format_version));
        }
        let flags = u16::from_le_bytes([bytes[10], bytes[11]]);
        if flags != 0 {
            return Err(VanillaCeError::CorruptRecord {
                offset: 10,
                reason: "non-zero reserved flags in vehicles.bin header",
            });
        }
        let world_time_sec =
            u64::from_le_bytes(bytes[12..20].try_into().expect("8-byte world_time_sec"));
        let vehicle_count =
            u32::from_le_bytes(bytes[20..24].try_into().expect("4-byte vehicle_count")) as usize;
        if vehicle_count > MAX_CE_PERSISTED_VEHICLES {
            return Err(VanillaCeError::LimitExceeded {
                kind: "vehicles",
                count: vehicle_count,
                max: MAX_CE_PERSISTED_VEHICLES,
            });
        }

        let body = &bytes[..payload_end];
        let mut pos = 24usize;
        let mut vehicles = Vec::with_capacity(vehicle_count.min(256));
        let mut seen_pids = HashSet::with_capacity(vehicle_count.min(256));

        for _ in 0..vehicle_count {
            let pid_off = pos;
            let persistent_id = read_pid(body, &mut pos)?;
            if persistent_id == [0, 0, 0, 0] {
                return Err(VanillaCeError::CorruptRecord {
                    offset: pid_off,
                    reason: "vehicle persistent_id must be non-zero",
                });
            }
            if !seen_pids.insert(persistent_id) {
                return Err(VanillaCeError::CorruptRecord {
                    offset: pid_off,
                    reason: "duplicate vehicle persistent_id",
                });
            }
            let classname = read_str_u16(body, &mut pos, MAX_CE_CLASSNAME_BYTES)?;
            let position = [
                read_finite_f32(body, &mut pos)?,
                read_finite_f32(body, &mut pos)?,
                read_finite_f32(body, &mut pos)?,
            ];
            let orientation = [
                read_finite_f32(body, &mut pos)?,
                read_finite_f32(body, &mut pos)?,
                read_finite_f32(body, &mut pos)?,
            ];
            let health01 = read_finite_f32(body, &mut pos)?;
            let engine_health01 = read_finite_f32(body, &mut pos)?;
            let lifetime_sec = read_u32(body, &mut pos)?;
            let state_flags = read_u32(body, &mut pos)?;
            let part_flags = read_u8(body, &mut pos)?;
            if (part_flags & !0x0F) != 0 {
                return Err(VanillaCeError::CorruptRecord {
                    offset: pos - 1,
                    reason: "unknown bits set in vehicle part_flags",
                });
            }
            let doors_open_mask = read_u8(body, &mut pos)?;
            let fluids = VanillaVehicleFluids {
                fuel_l: read_finite_f32(body, &mut pos)?,
                oil_l: read_finite_f32(body, &mut pos)?,
                coolant_l: read_finite_f32(body, &mut pos)?,
                brake_l: read_finite_f32(body, &mut pos)?,
            };
            let battery_health01 = read_finite_f32(body, &mut pos)?;
            let ignition_plug_health01 = read_finite_f32(body, &mut pos)?;
            let radiator_health01 = read_finite_f32(body, &mut pos)?;

            let wheel_count = usize::from(read_u8(body, &mut pos)?);
            if wheel_count > MAX_CE_VEHICLE_WHEELS {
                return Err(VanillaCeError::LimitExceeded {
                    kind: "vehicle wheels",
                    count: wheel_count,
                    max: MAX_CE_VEHICLE_WHEELS,
                });
            }
            let mut wheel_healths = Vec::with_capacity(wheel_count);
            for _ in 0..wheel_count {
                wheel_healths.push(read_finite_f32(body, &mut pos)?);
            }

            let part_count = usize::from(read_u16(body, &mut pos)?);
            if part_count > MAX_CE_VEHICLE_PARTS {
                return Err(VanillaCeError::LimitExceeded {
                    kind: "vehicle attached_parts",
                    count: part_count,
                    max: MAX_CE_VEHICLE_PARTS,
                });
            }
            let mut attached_parts = Vec::with_capacity(part_count.min(32));
            for _ in 0..part_count {
                let slot_name = read_str_u16(body, &mut pos, MAX_CE_CLASSNAME_BYTES)?;
                let part_cls = read_str_u16(body, &mut pos, MAX_CE_CLASSNAME_BYTES)?;
                let part_hp = read_finite_f32(body, &mut pos)?;
                let is_attached = read_bool(body, &mut pos)?;
                attached_parts.push(VanillaVehiclePart {
                    slot_name,
                    classname: part_cls,
                    health01: part_hp,
                    is_attached,
                });
            }

            let cargo_count = usize::from(read_u16(body, &mut pos)?);
            if cargo_count > MAX_CE_VEHICLE_CARGO {
                return Err(VanillaCeError::LimitExceeded {
                    kind: "vehicle trunk_cargo",
                    count: cargo_count,
                    max: MAX_CE_VEHICLE_CARGO,
                });
            }
            let mut trunk_cargo = Vec::with_capacity(cargo_count.min(64));
            for _ in 0..cargo_count {
                trunk_cargo.push(read_child_item(body, &mut pos)?);
            }

            vehicles.push(VanillaVehicleRecord {
                persistent_id,
                classname,
                position,
                orientation,
                health01,
                engine_health01,
                lifetime_sec,
                state_flags,
                headlights_on: (part_flags & 1) != 0,
                doors_open_mask,
                fluids,
                has_battery: (part_flags & (1 << 1)) != 0,
                battery_health01,
                has_ignition_plug: (part_flags & (1 << 2)) != 0,
                ignition_plug_health01,
                has_radiator: (part_flags & (1 << 3)) != 0,
                radiator_health01,
                wheel_healths,
                attached_parts,
                trunk_cargo,
            });
        }

        if pos != payload_end {
            return Err(VanillaCeError::CorruptRecord {
                offset: pos,
                reason: "trailing bytes before CRC-32 footer in vehicles.bin",
            });
        }

        Ok(Self {
            format_version,
            world_time_sec,
            vehicles,
        })
    }
}

// ============================================================================
// Binary Encoding / Decoding Helpers
// ============================================================================

fn validate_classname(s: &str) -> Result<(), VanillaCeError> {
    if s.is_empty() || s.len() > MAX_CE_CLASSNAME_BYTES {
        return Err(VanillaCeError::InvalidEntry {
            reason: "classname length out of 1..=256 bytes",
        });
    }
    if s.bytes().any(|b| b.is_ascii_control()) {
        return Err(VanillaCeError::InvalidEntry {
            reason: "classname contains control characters",
        });
    }
    Ok(())
}

fn validate_child_item(child: &VanillaCeChildItem) -> Result<(), VanillaCeError> {
    validate_classname(&child.classname)?;
    if !child.health01.is_finite()
        || !child.wetness01.is_finite()
        || child.quantity.is_some_and(|q| !q.is_finite())
    {
        return Err(VanillaCeError::InvalidEntry {
            reason: "child item contains non-finite float",
        });
    }
    Ok(())
}

fn write_pid(buf: &mut Vec<u8>, pid: PersistentId) {
    for word in pid {
        buf.extend_from_slice(&word.to_le_bytes());
    }
}

fn write_str_u16(buf: &mut Vec<u8>, s: &str) {
    let bytes = s.as_bytes();
    buf.extend_from_slice(&(bytes.len() as u16).to_le_bytes());
    buf.extend_from_slice(bytes);
}

fn write_opt_f32(buf: &mut Vec<u8>, val: Option<f32>) {
    match val {
        Some(v) => {
            buf.push(1);
            buf.extend_from_slice(&v.to_le_bytes());
        }
        None => {
            buf.push(0);
            buf.extend_from_slice(&0.0f32.to_le_bytes());
        }
    }
}

fn write_child_item(buf: &mut Vec<u8>, child: &VanillaCeChildItem) {
    write_pid(buf, child.persistent_id);
    write_str_u16(buf, &child.classname);
    buf.extend_from_slice(&child.health01.to_le_bytes());
    write_opt_f32(buf, child.quantity);
    buf.extend_from_slice(&child.wetness01.to_le_bytes());
    buf.push(u8::from(child.is_attachment));
}

fn read_u8(buf: &[u8], pos: &mut usize) -> Result<u8, VanillaCeError> {
    let b = *buf.get(*pos).ok_or(VanillaCeError::CorruptRecord {
        offset: *pos,
        reason: "unexpected EOF reading u8",
    })?;
    *pos += 1;
    Ok(b)
}

fn read_bool(buf: &[u8], pos: &mut usize) -> Result<bool, VanillaCeError> {
    let b = read_u8(buf, pos)?;
    match b {
        0 => Ok(false),
        1 => Ok(true),
        _ => Err(VanillaCeError::CorruptRecord {
            offset: *pos - 1,
            reason: "boolean flag must be 0 or 1",
        }),
    }
}

fn read_u16(buf: &[u8], pos: &mut usize) -> Result<u16, VanillaCeError> {
    let arr: [u8; 2] = buf
        .get(*pos..*pos + 2)
        .and_then(|s| s.try_into().ok())
        .ok_or(VanillaCeError::CorruptRecord {
            offset: *pos,
            reason: "unexpected EOF reading u16",
        })?;
    *pos += 2;
    Ok(u16::from_le_bytes(arr))
}

fn read_u32(buf: &[u8], pos: &mut usize) -> Result<u32, VanillaCeError> {
    let arr: [u8; 4] = buf
        .get(*pos..*pos + 4)
        .and_then(|s| s.try_into().ok())
        .ok_or(VanillaCeError::CorruptRecord {
            offset: *pos,
            reason: "unexpected EOF reading u32",
        })?;
    *pos += 4;
    Ok(u32::from_le_bytes(arr))
}

fn read_finite_f32(buf: &[u8], pos: &mut usize) -> Result<f32, VanillaCeError> {
    let start = *pos;
    let arr: [u8; 4] = buf
        .get(start..start + 4)
        .and_then(|s| s.try_into().ok())
        .ok_or(VanillaCeError::CorruptRecord {
            offset: start,
            reason: "unexpected EOF reading f32",
        })?;
    *pos += 4;
    let val = f32::from_le_bytes(arr);
    if !val.is_finite() {
        return Err(VanillaCeError::CorruptRecord {
            offset: start,
            reason: "non-finite f32 value",
        });
    }
    Ok(val)
}

fn read_opt_f32(buf: &[u8], pos: &mut usize) -> Result<Option<f32>, VanillaCeError> {
    let present = read_bool(buf, pos)?;
    let val = read_finite_f32(buf, pos)?;
    Ok(present.then_some(val))
}

fn read_pid(buf: &[u8], pos: &mut usize) -> Result<PersistentId, VanillaCeError> {
    Ok([
        read_u32(buf, pos)?,
        read_u32(buf, pos)?,
        read_u32(buf, pos)?,
        read_u32(buf, pos)?,
    ])
}

fn read_str_u16(buf: &[u8], pos: &mut usize, max_len: usize) -> Result<String, VanillaCeError> {
    let len_off = *pos;
    let len = usize::from(read_u16(buf, pos)?);
    if len == 0 || len > max_len {
        return Err(VanillaCeError::CorruptRecord {
            offset: len_off,
            reason: "string length out of 1..=256 bounds",
        });
    }
    let slice = buf
        .get(*pos..pos.saturating_add(len))
        .ok_or(VanillaCeError::CorruptRecord {
            offset: *pos,
            reason: "truncated UTF-8 string",
        })?;
    let s = std::str::from_utf8(slice)
        .map_err(|_| VanillaCeError::CorruptRecord {
            offset: *pos,
            reason: "invalid UTF-8 string",
        })?
        .to_owned();
    *pos += len;
    if s.bytes().any(|b| b.is_ascii_control()) {
        return Err(VanillaCeError::CorruptRecord {
            offset: *pos - len,
            reason: "string contains control characters",
        });
    }
    Ok(s)
}

fn read_child_item(buf: &[u8], pos: &mut usize) -> Result<VanillaCeChildItem, VanillaCeError> {
    let persistent_id = read_pid(buf, pos)?;
    let classname = read_str_u16(buf, pos, MAX_CE_CLASSNAME_BYTES)?;
    let health01 = read_finite_f32(buf, pos)?;
    let quantity = read_opt_f32(buf, pos)?;
    let wetness01 = read_finite_f32(buf, pos)?;
    let is_attachment = read_bool(buf, pos)?;
    Ok(VanillaCeChildItem {
        persistent_id,
        classname,
        health01,
        quantity,
        wetness01,
        is_attachment,
    })
}

// ============================================================================
// Atomic Persistence & DayZ-Style `.001`/`.002` Rolling Backups
// ============================================================================

static VANILLA_TMP_SEQ: AtomicU64 = AtomicU64::new(1);

fn temp_path_for(path: &Path) -> PathBuf {
    let mut os = path.as_os_str().to_os_string();
    let seq = VANILLA_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    os.push(format!(".tmp.{}.{seq}", std::process::id()));
    PathBuf::from(os)
}

fn quarantine_corrupt_file(path: &Path) {
    let ts = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let mut os = path.as_os_str().to_os_string();
    os.push(format!(".corrupt.{ts}"));
    let _ = fs::rename(path, PathBuf::from(os));
}

pub(crate) fn has_primary_or_vanilla_backup(path: &Path) -> bool {
    if path.exists() {
        return true;
    }
    (1..=MAX_VANILLA_CE_BACKUPS).any(|idx| vanilla_backup_path_for(path, idx).exists())
}

fn write_atomic_vanilla_bytes(path: &Path, encoded: &[u8]) -> Result<(), String> {
    write_atomic_vanilla_with_backups(path, encoded, 0)
}

fn write_atomic_vanilla_with_backups(
    path: &Path,
    encoded: &[u8],
    max_backups: usize,
) -> Result<(), String> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }

    let tmp_path = temp_path_for(path);
    {
        let mut file = File::create(&tmp_path).map_err(|e| e.to_string())?;
        if let Err(e) = file.write_all(encoded).and_then(|_| file.sync_all()) {
            let _ = fs::remove_file(&tmp_path);
            return Err(e.to_string());
        }
    }

    let capped = max_backups.min(MAX_VANILLA_CE_BACKUPS);
    let has_existing = fs::metadata(path)
        .map(|m| m.is_file() && m.len() > 0)
        .unwrap_or(false);
    if capped > 0 && has_existing {
        let mut prune_idx = capped + 1;
        while prune_idx <= MAX_VANILLA_CE_BACKUPS {
            let stale = vanilla_backup_path_for(path, prune_idx);
            if !stale.exists() {
                break;
            }
            let _ = fs::remove_file(&stale);
            prune_idx += 1;
        }
        let oldest = vanilla_backup_path_for(path, capped);
        if oldest.exists() {
            let _ = fs::remove_file(&oldest);
        }
        for idx in (1..capped).rev() {
            let src = vanilla_backup_path_for(path, idx);
            if src.exists() {
                let dst = vanilla_backup_path_for(path, idx + 1);
                if let Err(e) = fs::rename(&src, &dst) {
                    let _ = fs::remove_file(&tmp_path);
                    return Err(format!("rotate backup .{idx:03} -> .{:03}: {e}", idx + 1));
                }
            }
        }
        let bak1 = vanilla_backup_path_for(path, 1);
        if bak1.exists() {
            let _ = fs::remove_file(&bak1);
        }
        if fs::hard_link(path, &bak1).is_err() {
            let bak_tmp = temp_path_for(&bak1);
            let copy_res = fs::copy(path, &bak_tmp)
                .and_then(|_| {
                    fs::OpenOptions::new()
                        .write(true)
                        .open(&bak_tmp)
                        .and_then(|f| f.sync_all())
                })
                .and_then(|()| fs::rename(&bak_tmp, &bak1));
            if let Err(e) = copy_res {
                let _ = fs::remove_file(&bak_tmp);
                let _ = fs::remove_file(&tmp_path);
                return Err(format!("create backup .001: {e}"));
            }
        }
    }

    if let Err(e) = fs::rename(&tmp_path, path) {
        let _ = fs::remove_file(&tmp_path);
        return Err(e.to_string());
    }
    Ok(())
}

fn open_vanilla_with_backup_recovery_or_autofix<T, E>(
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
                for idx in 1..=MAX_VANILLA_CE_BACKUPS {
                    let bak = vanilla_backup_path_for(path, idx);
                    if !bak.exists() {
                        continue;
                    }
                    if let Ok(bak_bytes) = fs::read(&bak)
                        && let Ok(decoded) = decode(&bak_bytes)
                    {
                        let _ = write_atomic_vanilla_bytes(path, &bak_bytes);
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
    for idx in 1..=MAX_VANILLA_CE_BACKUPS {
        let bak = vanilla_backup_path_for(path, idx);
        if !bak.exists() {
            continue;
        }
        match fs::read(&bak) {
            Ok(bak_bytes) => match decode(&bak_bytes) {
                Ok(decoded) => {
                    let _ = write_atomic_vanilla_bytes(path, &bak_bytes);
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
