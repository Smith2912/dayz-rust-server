//! Bidirectional drop-in storage migrator between Vanilla DayZ storage
//! (`players.db` SQLite 3 + `data/types.bin` + `data/vehicles.bin`) and
//! `dayz-rust-server` binary storage (`players.bin` + `world_objects.bin`).

use crate::players_db::{
    DB_FILE_NAME, DB_VERSION_ID, DB_VERSION_STRUCTURE, PlayerDbRow, PlayersDbBackend,
    PlayersDbError,
    sqlite_store::{SqlitePlayersDb, SqliteStorageError},
    vanilla_ce::{
        DEFAULT_ITEM_LIFETIME_SEC, DEFAULT_STASH_LIFETIME_SEC, DEFAULT_VEHICLE_LIFETIME_SEC,
        MAX_CE_CLASSNAME_BYTES, MAX_CE_VEHICLE_CARGO, MAX_CE_VEHICLE_PARTS, PersistentId,
        VanillaCeChildItem, VanillaCeError, VanillaCeItemKind, VanillaCeItemRecord,
        VanillaCeTypeEntry, VanillaTypesBin, VanillaVehicleFluids, VanillaVehiclePart,
        VanillaVehicleRecord, VanillaVehiclesBin, has_primary_or_vanilla_backup, types_bin_path,
        vehicles_bin_path,
    },
};
use crate::storage_file::{
    FilePlayersDb, MAX_PERSISTENCE_BACKUPS, PLAYERS_BIN_FILENAME, PLAYERS_JSON_SCHEMA,
    StorageFileError, backup_path_for, crc32_ieee, decode_hex, encode_hex,
};
use crate::vehicles::{
    VEHICLE_PAYLOAD_TAG, VehicleRuntimeState, decode_vehicle_payload, encode_vehicle_payload,
};
use crate::world_storage::{
    MAX_WORLD_OBJECT_PAYLOAD_BYTES, PersistedChildItem, PersistedWorldObject, WORLD_JSON_SCHEMA,
    WORLD_OBJECTS_FILENAME, WorldObjectKind, WorldObjectStore, WorldStorageError,
    decode_world_container_payload, encode_world_container_payload,
};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, HashSet},
    fmt, fs,
    path::Path,
};

const ITEM_TRAILER_MAGIC: [u8; 4] = *b"VCE1";
const VEHICLE_TRAILER_MAGIC: [u8; 4] = *b"VCV1";
const DEFAULT_BRAKE_FLUID_L: f32 = 1.0;

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct VanillaMigrationReport {
    pub players_migrated: usize,
    pub legacy_uids_normalized: usize,
    pub type_entries_migrated: usize,
    pub world_items_migrated: usize,
    pub containers_migrated: usize,
    pub vehicles_migrated: usize,
    pub players_db_present: bool,
    pub types_bin_present: bool,
    pub vehicles_bin_present: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VanillaMigrationError {
    Io(String),
    Sqlite(SqliteStorageError),
    VanillaCe(VanillaCeError),
    PlayersFile(StorageFileError),
    WorldFile(WorldStorageError),
    PlayersDb(PlayersDbError),
    InvalidData(String),
}

impl fmt::Display for VanillaMigrationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(msg) => write!(f, "vanilla storage migration I/O error: {msg}"),
            Self::Sqlite(e) => write!(f, "vanilla storage migration sqlite error: {e}"),
            Self::VanillaCe(e) => write!(f, "vanilla storage migration CE error: {e}"),
            Self::PlayersFile(e) => write!(f, "vanilla storage migration players.bin error: {e}"),
            Self::WorldFile(e) => {
                write!(f, "vanilla storage migration world_objects.bin error: {e}")
            }
            Self::PlayersDb(e) => write!(f, "vanilla storage migration players DB error: {e}"),
            Self::InvalidData(msg) => write!(f, "vanilla storage migration invalid data: {msg}"),
        }
    }
}

impl std::error::Error for VanillaMigrationError {}

impl From<SqliteStorageError> for VanillaMigrationError {
    fn from(e: SqliteStorageError) -> Self {
        Self::Sqlite(e)
    }
}

impl From<VanillaCeError> for VanillaMigrationError {
    fn from(e: VanillaCeError) -> Self {
        Self::VanillaCe(e)
    }
}

impl From<StorageFileError> for VanillaMigrationError {
    fn from(e: StorageFileError) -> Self {
        Self::PlayersFile(e)
    }
}

impl From<WorldStorageError> for VanillaMigrationError {
    fn from(e: WorldStorageError) -> Self {
        Self::WorldFile(e)
    }
}

impl From<PlayersDbError> for VanillaMigrationError {
    fn from(e: PlayersDbError) -> Self {
        Self::PlayersDb(e)
    }
}

/// Bidirectional drop-in migrator between Vanilla DayZ storage (`players.db`, `data/types.bin`,
/// `data/vehicles.bin`) and `dayz-rust-server` storage (`players.bin`, `world_objects.bin`).
#[derive(Debug, Clone, Copy, Default)]
pub struct VanillaStorageMigrator;

impl VanillaStorageMigrator {
    /// Imports Vanilla `players.db`, `data/types.bin`, and `data/vehicles.bin` from
    /// `vanilla_storage_dir` into `players.bin` and `world_objects.bin` inside `rust_storage_dir`.
    /// Missing optional source files are handled gracefully.
    pub fn import_vanilla_storage(
        vanilla_storage_dir: &Path,
        rust_storage_dir: &Path,
    ) -> Result<VanillaMigrationReport, VanillaMigrationError> {
        Self::import_vanilla_storage_with_auto_fix(vanilla_storage_dir, rust_storage_dir, false)
    }

    /// Same as [`Self::import_vanilla_storage`], with optional `auto_fix` quarantine recovery.
    pub fn import_vanilla_storage_with_auto_fix(
        vanilla_storage_dir: &Path,
        rust_storage_dir: &Path,
        auto_fix: bool,
    ) -> Result<VanillaMigrationReport, VanillaMigrationError> {
        fs::create_dir_all(rust_storage_dir)
            .map_err(|e| VanillaMigrationError::Io(e.to_string()))?;

        let mut report = VanillaMigrationReport::default();

        // 1. Players: players.db -> players.bin (read-only on vanilla_storage_dir).
        let sqlite_path = vanilla_storage_dir.join(DB_FILE_NAME);
        let mut players_file = FilePlayersDb::open_with_auto_fix(rust_storage_dir, auto_fix)?;
        players_file.set_auto_flush(false);

        if has_primary_or_bak(&sqlite_path) {
            let mut sqlite_db =
                SqlitePlayersDb::open_with_auto_fix(vanilla_storage_dir, auto_fix)?;
            sqlite_db.set_auto_flush(false);
            let normalized = sqlite_db.migrate_legacy_uids()?;
            let db_version = sqlite_db.schema_version();
            let next_id = sqlite_db.next_id();
            let rows = sqlite_db.rows_sorted();

            let json = encode_players_json(db_version, next_id, &rows)?;
            players_file.import_json_str(&json)?;
            players_file.flush()?;

            report.players_db_present = true;
            report.players_migrated = rows.len();
            report.legacy_uids_normalized = normalized;
        } else {
            let json = encode_players_json((DB_VERSION_ID, DB_VERSION_STRUCTURE), 1, &[])?;
            players_file.import_json_str(&json)?;
            players_file.flush()?;
        }

        // 2. World objects: data/types.bin + data/vehicles.bin -> world_objects.bin.
        let mut used_ids: HashSet<u64> = HashSet::new();
        let mut world_objects: Vec<PersistedWorldObject> = Vec::new();

        let tpath = types_bin_path(vanilla_storage_dir);
        if has_primary_or_vanilla_backup(&tpath) {
            let types_bin = VanillaTypesBin::open_with_auto_fix(vanilla_storage_dir, auto_fix)?;
            report.types_bin_present = true;
            report.type_entries_migrated = types_bin.type_entries.len();

            for item in &types_bin.items {
                let obj = vanilla_item_to_world_object(item, &mut used_ids)?;
                if obj.kind == WorldObjectKind::StashContainer {
                    report.containers_migrated += 1;
                }
                report.world_items_migrated += 1;
                world_objects.push(obj);
            }
        }

        let vpath = vehicles_bin_path(vanilla_storage_dir);
        if has_primary_or_vanilla_backup(&vpath) {
            let vehicles_bin =
                VanillaVehiclesBin::open_with_auto_fix(vanilla_storage_dir, auto_fix)?;
            report.vehicles_bin_present = true;

            for veh in &vehicles_bin.vehicles {
                let obj = vanilla_vehicle_to_world_object(veh, &mut used_ids)?;
                report.vehicles_migrated += 1;
                world_objects.push(obj);
            }
        }

        let mut world_store = WorldObjectStore::open_with_auto_fix(rust_storage_dir, auto_fix)?;
        world_store.set_auto_flush(false);
        let world_json = encode_world_json(&world_objects)?;
        world_store.import_json_str(&world_json)?;
        world_store.flush()?;

        Ok(report)
    }

    /// Exports `dayz-rust-server` `players.bin` and `world_objects.bin` from `rust_storage_dir`
    /// into Vanilla SQLite `players.db`, `data/types.bin`, and `data/vehicles.bin` inside
    /// `vanilla_storage_dir`. Missing optional source files are handled gracefully.
    pub fn export_vanilla_storage(
        rust_storage_dir: &Path,
        vanilla_storage_dir: &Path,
    ) -> Result<VanillaMigrationReport, VanillaMigrationError> {
        Self::export_vanilla_storage_with_auto_fix(rust_storage_dir, vanilla_storage_dir, false)
    }

    /// Same as [`Self::export_vanilla_storage`], with optional `auto_fix` quarantine recovery.
    pub fn export_vanilla_storage_with_auto_fix(
        rust_storage_dir: &Path,
        vanilla_storage_dir: &Path,
        auto_fix: bool,
    ) -> Result<VanillaMigrationReport, VanillaMigrationError> {
        fs::create_dir_all(vanilla_storage_dir)
            .map_err(|e| VanillaMigrationError::Io(e.to_string()))?;

        let mut report = VanillaMigrationReport::default();

        // 1. Players: players.bin -> players.db
        let players_bin_path = rust_storage_dir.join(PLAYERS_BIN_FILENAME);
        let mut sqlite_db = SqlitePlayersDb::open_with_auto_fix(vanilla_storage_dir, auto_fix)?;
        sqlite_db.set_auto_flush(false);

        if has_primary_or_bak(&players_bin_path) {
            let players_file = FilePlayersDb::open_with_auto_fix(rust_storage_dir, auto_fix)?;
            let json = players_file.export_json()?;
            let (db_version, rows) = decode_players_json(&json)?;
            report.players_db_present = true;
            report.players_migrated = rows.len();
            sqlite_db.replace_rows(db_version, rows)?;
            sqlite_db.flush()?;
        } else {
            sqlite_db.replace_rows((DB_VERSION_ID, DB_VERSION_STRUCTURE), Vec::new())?;
            sqlite_db.flush()?;
        }

        // 2. World objects: world_objects.bin -> data/types.bin + data/vehicles.bin
        let mut types_bin = VanillaTypesBin::new();
        let mut vehicles_bin = VanillaVehiclesBin::new();
        let world_bin_path = rust_storage_dir.join(WORLD_OBJECTS_FILENAME);

        if has_primary_or_bak(&world_bin_path) {
            let world_store = WorldObjectStore::open_with_auto_fix(rust_storage_dir, auto_fix)?;
            let mut type_counts: BTreeMap<String, (u32, u32)> = BTreeMap::new();

            for obj in world_store.snapshot_sorted() {
                if obj.kind == WorldObjectKind::Vehicle {
                    let veh = world_object_to_vanilla_vehicle(&obj)?;
                    vehicles_bin.vehicles.push(veh);
                    report.vehicles_migrated += 1;
                } else {
                    let item = world_object_to_vanilla_item(&obj)?;
                    if item.kind == VanillaCeItemKind::StashContainer {
                        report.containers_migrated += 1;
                    }
                    let entry = type_counts
                        .entry(item.classname.clone())
                        .or_insert((0, item.lifetime_sec));
                    entry.0 = entry.0.saturating_add(1);
                    entry.1 = entry.1.max(item.lifetime_sec);
                    types_bin.items.push(item);
                    report.world_items_migrated += 1;
                }
            }

            for (classname, (count, lifetime_sec)) in type_counts {
                types_bin.type_entries.push(VanillaCeTypeEntry {
                    classname,
                    nominal: count,
                    spawned: count,
                    queued: 0,
                    lifetime_sec,
                    restock_sec: 0,
                });
            }

            report.types_bin_present = true;
            report.vehicles_bin_present = true;
            report.type_entries_migrated = types_bin.type_entries.len();
        }

        types_bin.save(vanilla_storage_dir)?;
        vehicles_bin.save(vanilla_storage_dir)?;

        Ok(report)
    }
}

/// Convenience wrapper for [`VanillaStorageMigrator::import_vanilla_storage`].
pub fn import_vanilla_storage(
    vanilla_storage_dir: &Path,
    rust_storage_dir: &Path,
) -> Result<VanillaMigrationReport, VanillaMigrationError> {
    VanillaStorageMigrator::import_vanilla_storage(vanilla_storage_dir, rust_storage_dir)
}

/// Convenience wrapper for [`VanillaStorageMigrator::export_vanilla_storage`].
pub fn export_vanilla_storage(
    rust_storage_dir: &Path,
    vanilla_storage_dir: &Path,
) -> Result<VanillaMigrationReport, VanillaMigrationError> {
    VanillaStorageMigrator::export_vanilla_storage(rust_storage_dir, vanilla_storage_dir)
}

// ============================================================================
// Object Conversion & Lossless Trailer Encoding
// ============================================================================

#[inline]
pub fn object_id_to_persistent_id(object_id: u64) -> PersistentId {
    [object_id as u32, (object_id >> 32) as u32, 0, 0]
}

pub fn persistent_id_to_object_id(pid: PersistentId, used_ids: &mut HashSet<u64>) -> u64 {
    let mut candidate = if pid[2] == 0 && pid[3] == 0 && (pid[0] != 0 || pid[1] != 0) {
        u64::from(pid[0]) | (u64::from(pid[1]) << 32)
    } else {
        // Deterministic 64-bit FNV-1a + SplitMix64 finalizer over all 16 persistent ID bytes.
        let mut h = 0xcbf2_9ce4_8422_2325u64;
        for word in pid {
            for b in word.to_le_bytes() {
                h ^= u64::from(b);
                h = h.wrapping_mul(0x0000_0100_0000_01b3);
            }
        }
        h ^= h >> 30;
        h = h.wrapping_mul(0xbf58_476d_1ce4_e5b9);
        h ^= h >> 27;
        h = h.wrapping_mul(0x94d0_49bb_1331_11eb);
        h ^ (h >> 31)
    };
    if candidate == 0 {
        candidate = 1;
    }
    while !used_ids.insert(candidate) {
        candidate = candidate.wrapping_add(1);
        if candidate == 0 {
            candidate = 1;
        }
    }
    candidate
}

fn default_lifetime_for_kind(kind: VanillaCeItemKind) -> u32 {
    match kind {
        VanillaCeItemKind::StashContainer | VanillaCeItemKind::BaseStructure => {
            DEFAULT_STASH_LIFETIME_SEC
        }
        VanillaCeItemKind::DynamicLoot
        | VanillaCeItemKind::DoorState
        | VanillaCeItemKind::Fireplace => DEFAULT_ITEM_LIFETIME_SEC,
    }
}

fn item_kind_to_world_kind(kind: VanillaCeItemKind) -> WorldObjectKind {
    match kind {
        VanillaCeItemKind::DynamicLoot => WorldObjectKind::DynamicLoot,
        VanillaCeItemKind::StashContainer => WorldObjectKind::StashContainer,
        VanillaCeItemKind::DoorState => WorldObjectKind::DoorState,
        VanillaCeItemKind::Fireplace => WorldObjectKind::Fireplace,
        VanillaCeItemKind::BaseStructure => WorldObjectKind::BaseStructure,
    }
}

fn world_kind_to_item_kind(kind: WorldObjectKind) -> VanillaCeItemKind {
    match kind {
        WorldObjectKind::DynamicLoot | WorldObjectKind::Vehicle => VanillaCeItemKind::DynamicLoot,
        WorldObjectKind::StashContainer => VanillaCeItemKind::StashContainer,
        WorldObjectKind::DoorState => VanillaCeItemKind::DoorState,
        WorldObjectKind::Fireplace => VanillaCeItemKind::Fireplace,
        WorldObjectKind::BaseStructure => VanillaCeItemKind::BaseStructure,
    }
}

fn vanilla_item_to_world_object(
    item: &VanillaCeItemRecord,
    used_ids: &mut HashSet<u64>,
) -> Result<PersistedWorldObject, VanillaMigrationError> {
    let object_id = persistent_id_to_object_id(item.persistent_id, used_ids);
    let world_kind = item_kind_to_world_kind(item.kind);

    let mut payload = if !item.extra_payload.is_empty() {
        item.extra_payload.clone()
    } else if matches!(
        item.kind,
        VanillaCeItemKind::DynamicLoot | VanillaCeItemKind::StashContainer
    ) || !item.children.is_empty()
        || item.quantity.is_some()
        || item.wetness01 != 0.0
    {
        let children: Vec<PersistedChildItem> = item
            .children
            .iter()
            .map(|c| PersistedChildItem {
                classname: c.classname.clone(),
                health01: c.health01,
                quantity: c.quantity,
                wetness01: c.wetness01,
                is_attachment: c.is_attachment,
            })
            .collect();
        encode_world_container_payload(item.wetness01, item.quantity, &children)
    } else {
        Vec::new()
    };

    let needs_trailer = item.persistent_id != object_id_to_persistent_id(object_id)
        || item.orientation[1] != 0.0
        || item.orientation[2] != 0.0
        || item.lifetime_sec != default_lifetime_for_kind(item.kind)
        || item.children.iter().any(|c| c.persistent_id != [0; 4]);

    if needs_trailer {
        let child_pids: Vec<PersistentId> = item.children.iter().map(|c| c.persistent_id).collect();
        let trailer = encode_item_trailer(
            item.persistent_id,
            item.orientation[1],
            item.orientation[2],
            item.lifetime_sec,
            &child_pids,
        );
        if payload.len() + trailer.len() > MAX_WORLD_OBJECT_PAYLOAD_BYTES {
            return Err(VanillaMigrationError::InvalidData(format!(
                "migrated item '{}' payload exceeds {MAX_WORLD_OBJECT_PAYLOAD_BYTES} byte limit",
                item.classname
            )));
        }
        payload.extend_from_slice(&trailer);
    }

    Ok(PersistedWorldObject {
        object_id,
        kind: world_kind,
        classname: item.classname.clone(),
        position: item.position,
        yaw: item.orientation[0],
        health01: item.health01,
        state_flags: item.state_flags,
        payload,
    })
}

fn world_object_to_vanilla_item(
    obj: &PersistedWorldObject,
) -> Result<VanillaCeItemRecord, VanillaMigrationError> {
    let kind = world_kind_to_item_kind(obj.kind);
    let default_pid = object_id_to_persistent_id(obj.object_id);
    let default_lifetime = default_lifetime_for_kind(kind);

    if let Some((wetness01, quantity, children)) = decode_world_container_payload(&obj.payload) {
        let prefix_len = ct01_prefix_len(&obj.payload).unwrap_or(obj.payload.len());
        let trailer = decode_item_trailer(&obj.payload[prefix_len..]);
        let (persistent_id, pitch, roll, lifetime_sec, child_pids) = match trailer {
            Some(t) => t,
            None => (default_pid, 0.0, 0.0, default_lifetime, Vec::new()),
        };
        let vanilla_children: Vec<VanillaCeChildItem> = children
            .into_iter()
            .enumerate()
            .map(|(idx, c)| VanillaCeChildItem {
                persistent_id: child_pids.get(idx).copied().unwrap_or([0; 4]),
                classname: c.classname,
                health01: c.health01,
                quantity: c.quantity,
                wetness01: c.wetness01,
                is_attachment: c.is_attachment,
            })
            .collect();
        return Ok(VanillaCeItemRecord {
            persistent_id,
            kind,
            classname: obj.classname.clone(),
            position: obj.position,
            orientation: [obj.yaw, pitch, roll],
            health01: obj.health01,
            quantity,
            wetness01,
            lifetime_sec,
            state_flags: obj.state_flags,
            children: vanilla_children,
            extra_payload: Vec::new(),
        });
    }

    // Preserve FP01 / BB01 / WP01 / custom payloads while stripping any VCE1 trailer if present.
    let (raw_prefix, trailer) = split_known_prefix_and_item_trailer(&obj.payload);
    let (persistent_id, pitch, roll, lifetime_sec) = match trailer {
        Some((pid, pitch, roll, lifetime, _)) => (pid, pitch, roll, lifetime),
        None => (default_pid, 0.0, 0.0, default_lifetime),
    };

    Ok(VanillaCeItemRecord {
        persistent_id,
        kind,
        classname: obj.classname.clone(),
        position: obj.position,
        orientation: [obj.yaw, pitch, roll],
        health01: obj.health01,
        quantity: None,
        wetness01: 0.0,
        lifetime_sec,
        state_flags: obj.state_flags,
        children: Vec::new(),
        extra_payload: raw_prefix.to_vec(),
    })
}

fn vanilla_vehicle_to_world_object(
    veh: &VanillaVehicleRecord,
    used_ids: &mut HashSet<u64>,
) -> Result<PersistedWorldObject, VanillaMigrationError> {
    let object_id = persistent_id_to_object_id(veh.persistent_id, used_ids);
    let mut runtime = VehicleRuntimeState::new_with_defaults(
        object_id,
        &veh.classname,
        veh.position,
        veh.orientation[0],
    );
    runtime.pitch = veh.orientation[1];
    runtime.roll = veh.orientation[2];
    runtime.fluids.fuel_l = veh.fluids.fuel_l;
    runtime.fluids.coolant_l = veh.fluids.coolant_l;
    runtime.fluids.oil_l = veh.fluids.oil_l;
    runtime.engine_health01 = veh.engine_health01;
    runtime.chassis_health01 = veh.health01;
    runtime.headlights_on = veh.headlights_on;
    runtime.parts.doors_open_mask = veh.doors_open_mask;
    runtime.parts.has_battery = veh.has_battery;
    runtime.parts.battery_health01 = veh.battery_health01;
    runtime.parts.has_ignition_plug = veh.has_ignition_plug;
    runtime.parts.ignition_plug_health01 = veh.ignition_plug_health01;
    runtime.parts.has_radiator = veh.has_radiator;
    runtime.parts.radiator_health01 = veh.radiator_health01;
    runtime.parts.wheel_healths = veh.wheel_healths.clone();

    let mut payload = encode_vehicle_payload(&runtime);

    let needs_trailer = veh.persistent_id != object_id_to_persistent_id(object_id)
        || veh.orientation[1] != 0.0
        || veh.orientation[2] != 0.0
        || veh.lifetime_sec != DEFAULT_VEHICLE_LIFETIME_SEC
        || (veh.fluids.brake_l - DEFAULT_BRAKE_FLUID_L).abs() > f32::EPSILON
        || !veh.attached_parts.is_empty()
        || !veh.trunk_cargo.is_empty();

    if needs_trailer {
        let trailer = encode_vehicle_trailer(
            veh.persistent_id,
            veh.orientation[1],
            veh.orientation[2],
            veh.lifetime_sec,
            veh.fluids.brake_l,
            &veh.attached_parts,
            &veh.trunk_cargo,
        );
        if payload.len() + trailer.len() > MAX_WORLD_OBJECT_PAYLOAD_BYTES {
            return Err(VanillaMigrationError::InvalidData(format!(
                "migrated vehicle '{}' payload exceeds {MAX_WORLD_OBJECT_PAYLOAD_BYTES} byte limit",
                veh.classname
            )));
        }
        payload.extend_from_slice(&trailer);
    }

    Ok(PersistedWorldObject {
        object_id,
        kind: WorldObjectKind::Vehicle,
        classname: veh.classname.clone(),
        position: veh.position,
        yaw: veh.orientation[0],
        health01: veh.health01,
        state_flags: veh.state_flags,
        payload,
    })
}

fn world_object_to_vanilla_vehicle(
    obj: &PersistedWorldObject,
) -> Result<VanillaVehicleRecord, VanillaMigrationError> {
    let default_pid = object_id_to_persistent_id(obj.object_id);
    if let Some(snap) = decode_vehicle_payload(&obj.payload) {
        let prefix_len = vh01_prefix_len(&obj.payload).unwrap_or(obj.payload.len());
        let trailer = decode_vehicle_trailer(&obj.payload[prefix_len..]);
        let (persistent_id, pitch, roll, lifetime_sec, brake_l, attached_parts, trunk_cargo) =
            match trailer {
                Some(t) => t,
                None => (
                    default_pid,
                    0.0,
                    0.0,
                    DEFAULT_VEHICLE_LIFETIME_SEC,
                    DEFAULT_BRAKE_FLUID_L,
                    Vec::new(),
                    Vec::new(),
                ),
            };
        return Ok(VanillaVehicleRecord {
            persistent_id,
            classname: obj.classname.clone(),
            position: obj.position,
            orientation: [obj.yaw, pitch, roll],
            health01: snap.chassis_health01,
            engine_health01: snap.engine_health01,
            lifetime_sec,
            state_flags: obj.state_flags,
            headlights_on: snap.headlights_on,
            doors_open_mask: snap.doors_open_mask,
            fluids: VanillaVehicleFluids {
                fuel_l: snap.fuel_l,
                oil_l: snap.oil_l,
                coolant_l: snap.coolant_l,
                brake_l,
            },
            has_battery: snap.has_battery,
            battery_health01: snap.battery_health01,
            has_ignition_plug: snap.has_ignition_plug,
            ignition_plug_health01: snap.ignition_plug_health01,
            has_radiator: snap.has_radiator,
            radiator_health01: snap.radiator_health01,
            wheel_healths: snap.wheel_healths,
            attached_parts,
            trunk_cargo,
        });
    }

    // Fallback for vehicle WorldObjects without a VH01 payload.
    let defaults =
        VehicleRuntimeState::new_with_defaults(obj.object_id, &obj.classname, obj.position, obj.yaw);
    Ok(VanillaVehicleRecord {
        persistent_id: default_pid,
        classname: obj.classname.clone(),
        position: obj.position,
        orientation: [obj.yaw, 0.0, 0.0],
        health01: obj.health01,
        engine_health01: defaults.engine_health01,
        lifetime_sec: DEFAULT_VEHICLE_LIFETIME_SEC,
        state_flags: obj.state_flags,
        headlights_on: defaults.headlights_on,
        doors_open_mask: defaults.parts.doors_open_mask,
        fluids: VanillaVehicleFluids {
            fuel_l: defaults.fluids.fuel_l,
            oil_l: defaults.fluids.oil_l,
            coolant_l: defaults.fluids.coolant_l,
            brake_l: DEFAULT_BRAKE_FLUID_L,
        },
        has_battery: defaults.parts.has_battery,
        battery_health01: defaults.parts.battery_health01,
        has_ignition_plug: defaults.parts.has_ignition_plug,
        ignition_plug_health01: defaults.parts.ignition_plug_health01,
        has_radiator: defaults.parts.has_radiator,
        radiator_health01: defaults.parts.radiator_health01,
        wheel_healths: defaults.parts.wheel_healths,
        attached_parts: Vec::new(),
        trunk_cargo: Vec::new(),
    })
}

// ============================================================================
// Prefix Lengths & Tagged Trailer Codecs (`VCE1` / `VCV1`)
// ============================================================================

fn ct01_prefix_len(payload: &[u8]) -> Option<usize> {
    if payload.len() < 15 || &payload[0..4] != b"CT01" {
        return None;
    }
    let count = usize::from(u16::from_le_bytes(payload[13..15].try_into().ok()?)).min(512);
    let mut pos = 15usize;
    for _ in 0..count {
        let cls_len = usize::from(u16::from_le_bytes(payload.get(pos..pos + 2)?.try_into().ok()?));
        pos += 2;
        if cls_len == 0 || cls_len > MAX_CE_CLASSNAME_BYTES {
            return None;
        }
        pos = pos.checked_add(cls_len)?.checked_add(14)?;
        if pos > payload.len() {
            return None;
        }
    }
    Some(pos)
}

fn vh01_prefix_len(payload: &[u8]) -> Option<usize> {
    if payload.len() < 40 || payload[..4] != VEHICLE_PAYLOAD_TAG || payload[4] != 1 {
        return None;
    }
    let wcount = usize::from(payload[7]);
    let end = 40usize.checked_add(wcount.checked_mul(4)?)?;
    (end <= payload.len()).then_some(end)
}

type DecodedItemTrailer = (PersistentId, f32, f32, u32, Vec<PersistentId>);
type DecodedVehicleTrailer = (
    PersistentId,
    f32,
    f32,
    u32,
    f32,
    Vec<VanillaVehiclePart>,
    Vec<VanillaCeChildItem>,
);

fn split_known_prefix_and_item_trailer(payload: &[u8]) -> (&[u8], Option<DecodedItemTrailer>) {
    let known_prefix_len = if payload.len() >= 21 && &payload[0..4] == b"FP01" {
        Some(21)
    } else if payload.len() >= 21 && &payload[0..4] == b"BB01" {
        if (payload[20] & 4) != 0 && payload.len() >= 35 {
            Some(35)
        } else {
            Some(21)
        }
    } else if payload.len() >= 20 && &payload[0..4] == b"WP01" {
        Some(20)
    } else if payload.starts_with(&ITEM_TRAILER_MAGIC) {
        Some(0)
    } else {
        None
    };

    if let Some(split) = known_prefix_len
        && split <= payload.len()
        && let Some(trailer) = decode_item_trailer(&payload[split..])
    {
        return (&payload[..split], Some(trailer));
    }
    (payload, None)
}

fn encode_item_trailer(
    pid: PersistentId,
    pitch: f32,
    roll: f32,
    lifetime_sec: u32,
    child_pids: &[PersistentId],
) -> Vec<u8> {
    let body_len = 16 + 4 + 4 + 4 + 2 + child_pids.len() * 16;
    let mut out = Vec::with_capacity(8 + body_len + 4);
    out.extend_from_slice(&ITEM_TRAILER_MAGIC);
    out.extend_from_slice(&(body_len as u32).to_le_bytes());
    for w in pid {
        out.extend_from_slice(&w.to_le_bytes());
    }
    out.extend_from_slice(&pitch.to_le_bytes());
    out.extend_from_slice(&roll.to_le_bytes());
    out.extend_from_slice(&lifetime_sec.to_le_bytes());
    out.extend_from_slice(&(child_pids.len() as u16).to_le_bytes());
    for cpid in child_pids {
        for w in *cpid {
            out.extend_from_slice(&w.to_le_bytes());
        }
    }
    let crc = crc32_ieee(&out);
    out.extend_from_slice(&crc.to_le_bytes());
    out
}

fn decode_item_trailer(tail: &[u8]) -> Option<DecodedItemTrailer> {
    if tail.len() < 12 || tail[0..4] != ITEM_TRAILER_MAGIC {
        return None;
    }
    let body_len = u32::from_le_bytes(tail[4..8].try_into().ok()?) as usize;
    if tail.len() != 8usize.checked_add(body_len)?.checked_add(4)? {
        return None;
    }
    let expected_crc = u32::from_le_bytes(tail[tail.len() - 4..].try_into().ok()?);
    if crc32_ieee(&tail[..tail.len() - 4]) != expected_crc {
        return None;
    }
    let body = &tail[8..8 + body_len];
    if body.len() < 30 {
        return None;
    }
    let pid = [
        u32::from_le_bytes(body[0..4].try_into().ok()?),
        u32::from_le_bytes(body[4..8].try_into().ok()?),
        u32::from_le_bytes(body[8..12].try_into().ok()?),
        u32::from_le_bytes(body[12..16].try_into().ok()?),
    ];
    let pitch = f32::from_le_bytes(body[16..20].try_into().ok()?);
    let roll = f32::from_le_bytes(body[20..24].try_into().ok()?);
    if !pitch.is_finite() || !roll.is_finite() {
        return None;
    }
    let lifetime_sec = u32::from_le_bytes(body[24..28].try_into().ok()?);
    let child_count = usize::from(u16::from_le_bytes(body[28..30].try_into().ok()?));
    if body.len() != 30usize.checked_add(child_count.checked_mul(16)?)? {
        return None;
    }
    let mut child_pids = Vec::with_capacity(child_count.min(64));
    let mut pos = 30;
    for _ in 0..child_count {
        let cpid = [
            u32::from_le_bytes(body[pos..pos + 4].try_into().ok()?),
            u32::from_le_bytes(body[pos + 4..pos + 8].try_into().ok()?),
            u32::from_le_bytes(body[pos + 8..pos + 12].try_into().ok()?),
            u32::from_le_bytes(body[pos + 12..pos + 16].try_into().ok()?),
        ];
        pos += 16;
        child_pids.push(cpid);
    }
    Some((pid, pitch, roll, lifetime_sec, child_pids))
}

fn encode_vehicle_trailer(
    pid: PersistentId,
    pitch: f32,
    roll: f32,
    lifetime_sec: u32,
    brake_l: f32,
    attached_parts: &[VanillaVehiclePart],
    trunk_cargo: &[VanillaCeChildItem],
) -> Vec<u8> {
    let mut body = Vec::with_capacity(36 + attached_parts.len() * 32 + trunk_cargo.len() * 48);
    for w in pid {
        body.extend_from_slice(&w.to_le_bytes());
    }
    body.extend_from_slice(&pitch.to_le_bytes());
    body.extend_from_slice(&roll.to_le_bytes());
    body.extend_from_slice(&lifetime_sec.to_le_bytes());
    body.extend_from_slice(&brake_l.to_le_bytes());
    body.extend_from_slice(&(attached_parts.len() as u16).to_le_bytes());
    for part in attached_parts {
        let slot_b = part.slot_name.as_bytes();
        body.extend_from_slice(&(slot_b.len() as u16).to_le_bytes());
        body.extend_from_slice(slot_b);
        let cls_b = part.classname.as_bytes();
        body.extend_from_slice(&(cls_b.len() as u16).to_le_bytes());
        body.extend_from_slice(cls_b);
        body.extend_from_slice(&part.health01.to_le_bytes());
        body.push(u8::from(part.is_attached));
    }
    body.extend_from_slice(&(trunk_cargo.len() as u16).to_le_bytes());
    for item in trunk_cargo {
        for w in item.persistent_id {
            body.extend_from_slice(&w.to_le_bytes());
        }
        let cls_b = item.classname.as_bytes();
        body.extend_from_slice(&(cls_b.len() as u16).to_le_bytes());
        body.extend_from_slice(cls_b);
        body.extend_from_slice(&item.health01.to_le_bytes());
        match item.quantity {
            Some(q) => {
                body.push(1);
                body.extend_from_slice(&q.to_le_bytes());
            }
            None => {
                body.push(0);
                body.extend_from_slice(&0.0f32.to_le_bytes());
            }
        }
        body.extend_from_slice(&item.wetness01.to_le_bytes());
        body.push(u8::from(item.is_attachment));
    }

    let mut out = Vec::with_capacity(8 + body.len() + 4);
    out.extend_from_slice(&VEHICLE_TRAILER_MAGIC);
    out.extend_from_slice(&(body.len() as u32).to_le_bytes());
    out.extend_from_slice(&body);
    let crc = crc32_ieee(&out);
    out.extend_from_slice(&crc.to_le_bytes());
    out
}

fn decode_vehicle_trailer(tail: &[u8]) -> Option<DecodedVehicleTrailer> {
    if tail.len() < 12 || tail[0..4] != VEHICLE_TRAILER_MAGIC {
        return None;
    }
    let body_len = u32::from_le_bytes(tail[4..8].try_into().ok()?) as usize;
    if tail.len() != 8usize.checked_add(body_len)?.checked_add(4)? {
        return None;
    }
    let expected_crc = u32::from_le_bytes(tail[tail.len() - 4..].try_into().ok()?);
    if crc32_ieee(&tail[..tail.len() - 4]) != expected_crc {
        return None;
    }
    let body = &tail[8..8 + body_len];
    if body.len() < 34 {
        return None;
    }
    let pid = [
        u32::from_le_bytes(body[0..4].try_into().ok()?),
        u32::from_le_bytes(body[4..8].try_into().ok()?),
        u32::from_le_bytes(body[8..12].try_into().ok()?),
        u32::from_le_bytes(body[12..16].try_into().ok()?),
    ];
    let pitch = f32::from_le_bytes(body[16..20].try_into().ok()?);
    let roll = f32::from_le_bytes(body[20..24].try_into().ok()?);
    let lifetime_sec = u32::from_le_bytes(body[24..28].try_into().ok()?);
    let brake_l = f32::from_le_bytes(body[28..32].try_into().ok()?);
    if !pitch.is_finite() || !roll.is_finite() || !brake_l.is_finite() {
        return None;
    }
    let part_count = usize::from(u16::from_le_bytes(body[32..34].try_into().ok()?));
    if part_count > MAX_CE_VEHICLE_PARTS {
        return None;
    }
    let mut pos = 34usize;

    let mut attached_parts = Vec::with_capacity(part_count.min(32));
    for _ in 0..part_count {
        let slot_len = usize::from(u16::from_le_bytes(body.get(pos..pos + 2)?.try_into().ok()?));
        pos += 2;
        if slot_len == 0 || slot_len > MAX_CE_CLASSNAME_BYTES {
            return None;
        }
        let slot_name = std::str::from_utf8(body.get(pos..pos + slot_len)?).ok()?.to_owned();
        pos += slot_len;
        let cls_len = usize::from(u16::from_le_bytes(body.get(pos..pos + 2)?.try_into().ok()?));
        pos += 2;
        if cls_len == 0 || cls_len > MAX_CE_CLASSNAME_BYTES {
            return None;
        }
        let classname = std::str::from_utf8(body.get(pos..pos + cls_len)?).ok()?.to_owned();
        pos += cls_len;
        let health01 = f32::from_le_bytes(body.get(pos..pos + 4)?.try_into().ok()?);
        if !health01.is_finite() {
            return None;
        }
        pos += 4;
        let is_attached = match *body.get(pos)? {
            0 => false,
            1 => true,
            _ => return None,
        };
        pos += 1;
        attached_parts.push(VanillaVehiclePart {
            slot_name,
            classname,
            health01,
            is_attached,
        });
    }

    let cargo_count = usize::from(u16::from_le_bytes(body.get(pos..pos + 2)?.try_into().ok()?));
    pos += 2;
    if cargo_count > MAX_CE_VEHICLE_CARGO {
        return None;
    }
    let mut trunk_cargo = Vec::with_capacity(cargo_count.min(64));
    for _ in 0..cargo_count {
        let cpid = [
            u32::from_le_bytes(body.get(pos..pos + 4)?.try_into().ok()?),
            u32::from_le_bytes(body.get(pos + 4..pos + 8)?.try_into().ok()?),
            u32::from_le_bytes(body.get(pos + 8..pos + 12)?.try_into().ok()?),
            u32::from_le_bytes(body.get(pos + 12..pos + 16)?.try_into().ok()?),
        ];
        pos += 16;
        let cls_len = usize::from(u16::from_le_bytes(body.get(pos..pos + 2)?.try_into().ok()?));
        pos += 2;
        if cls_len == 0 || cls_len > MAX_CE_CLASSNAME_BYTES {
            return None;
        }
        let classname = std::str::from_utf8(body.get(pos..pos + cls_len)?).ok()?.to_owned();
        pos += cls_len;
        let health01 = f32::from_le_bytes(body.get(pos..pos + 4)?.try_into().ok()?);
        pos += 4;
        let has_qty = match *body.get(pos)? {
            0 => false,
            1 => true,
            _ => return None,
        };
        pos += 1;
        let qty_val = f32::from_le_bytes(body.get(pos..pos + 4)?.try_into().ok()?);
        pos += 4;
        let wetness01 = f32::from_le_bytes(body.get(pos..pos + 4)?.try_into().ok()?);
        pos += 4;
        let is_attachment = match *body.get(pos)? {
            0 => false,
            1 => true,
            _ => return None,
        };
        pos += 1;
        if !health01.is_finite() || !qty_val.is_finite() || !wetness01.is_finite() {
            return None;
        }
        trunk_cargo.push(VanillaCeChildItem {
            persistent_id: cpid,
            classname,
            health01,
            quantity: has_qty.then_some(qty_val),
            wetness01,
            is_attachment,
        });
    }

    if pos != body.len() {
        return None;
    }

    Some((
        pid,
        pitch,
        roll,
        lifetime_sec,
        brake_l,
        attached_parts,
        trunk_cargo,
    ))
}

// ============================================================================
// JSON Bridge Helpers for FilePlayersDb & WorldObjectStore
// ============================================================================

#[derive(Debug, Clone, Serialize, Deserialize)]
struct PlayersJsonBridge {
    schema: String,
    db_version: [i32; 2],
    next_id: i64,
    players: Vec<PlayerJsonBridgeRow>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct PlayerJsonBridgeRow {
    id: i64,
    alive: bool,
    uid: String,
    data_hex: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct WorldJsonBridge {
    schema: String,
    objects: Vec<WorldJsonBridgeRow>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct WorldJsonBridgeRow {
    object_id: u64,
    kind: WorldObjectKind,
    classname: String,
    position: [f32; 3],
    yaw: f32,
    health01: f32,
    state_flags: u32,
    payload_hex: String,
}

fn encode_players_json(
    db_version: (i32, i32),
    next_id: i64,
    rows: &[PlayerDbRow],
) -> Result<String, VanillaMigrationError> {
    let players = rows
        .iter()
        .map(|row| PlayerJsonBridgeRow {
            id: row.id,
            alive: row.alive,
            uid: row.uid.clone(),
            data_hex: row.data.as_deref().map(encode_hex),
        })
        .collect();
    let doc = PlayersJsonBridge {
        schema: PLAYERS_JSON_SCHEMA.to_string(),
        db_version: [db_version.0, db_version.1],
        next_id: next_id.max(1),
        players,
    };
    serde_json::to_string(&doc).map_err(|e| VanillaMigrationError::InvalidData(e.to_string()))
}

fn decode_players_json(json: &str) -> Result<((i32, i32), Vec<PlayerDbRow>), VanillaMigrationError> {
    let doc: PlayersJsonBridge = serde_json::from_str(json)
        .map_err(|e| VanillaMigrationError::InvalidData(e.to_string()))?;
    if doc.schema != PLAYERS_JSON_SCHEMA {
        return Err(VanillaMigrationError::InvalidData(format!(
            "unexpected players JSON schema '{}'",
            doc.schema
        )));
    }
    let mut rows = Vec::with_capacity(doc.players.len());
    for rec in doc.players {
        let data = match rec.data_hex {
            Some(hex) => Some(decode_hex(&hex).map_err(|r| {
                VanillaMigrationError::InvalidData(format!("player {} data_hex: {r}", rec.id))
            })?),
            None => None,
        };
        rows.push(PlayerDbRow {
            id: rec.id,
            alive: rec.alive,
            uid: rec.uid,
            data,
        });
    }
    Ok(((doc.db_version[0], doc.db_version[1]), rows))
}

fn encode_world_json(objects: &[PersistedWorldObject]) -> Result<String, VanillaMigrationError> {
    let rows = objects
        .iter()
        .map(|obj| WorldJsonBridgeRow {
            object_id: obj.object_id,
            kind: obj.kind,
            classname: obj.classname.clone(),
            position: obj.position,
            yaw: obj.yaw,
            health01: obj.health01,
            state_flags: obj.state_flags,
            payload_hex: encode_hex(&obj.payload),
        })
        .collect();
    let doc = WorldJsonBridge {
        schema: WORLD_JSON_SCHEMA.to_string(),
        objects: rows,
    };
    serde_json::to_string(&doc).map_err(|e| VanillaMigrationError::InvalidData(e.to_string()))
}

fn has_primary_or_bak(path: &Path) -> bool {
    if path.exists() {
        return true;
    }
    (1..=MAX_PERSISTENCE_BACKUPS).any(|idx| backup_path_for(path, idx).exists())
}
