//! Multi-client `WorldReplicationRuntime` combining `NetIdAllocator`, `ObjectIdAllocator`,
//! `EntityRegistry`, `SpatialGrid`, per-client `ClientBubble`, and outbound Stage 5 packets.

use crate::bubble::{
    BubbleError, BubbleRefreshScratch, ClientBubble, DEFAULT_BUBBLE_RADIUS, DeferredSyncItem,
    SpatialGrid,
};
use crate::entity::{
    DIRTY_HEALTH, DIRTY_TRANSFORM, EntityError, EntityKind, EntityRegistry,
    MIN_SERVER_STATE_FOR_CREATE, NetworkObject, NetworkObjectSpec,
};
use crate::fast_hash::{FxHashMap, FxHashSet, fx_hash_u64};
use crate::net_id::NetId;
use crate::replication_wire::{
    BuildingDoorState, CreateBuildingMsg, DOOR_STATE_CLOSED, DOOR_STATE_OPEN, MSG_CREATE_BOAT,
    MSG_CREATE_CAR, MSG_CREATE_DAYZ_CREATURE, MSG_CREATE_DAYZ_PLAYER, MSG_CREATE_ENTITY_AI,
    MSG_CREATE_VEHICLE, MSG_CREATE_WEAPON, MSG_DELETE_OBJECT, MSG_SELECT_PLAYER,
    MSG_UPDATE_CAR, MSG_UPDATE_DAYZ_CREATURE, MSG_UPDATE_DAYZ_PLAYER, MSG_UPDATE_ENTITY_AI,
    MSG_UPDATE_ITEM_RADIO, MSG_UPDATE_ITEM_TRANSMITTER, MSG_UPDATE_MAGAZINE,
    MSG_UPDATE_POSITION_VEHICLE, MSG_UPDATE_POSITION_WEAPON, MSG_UPDATE_TRANSPORT,
    MSG_UPDATE_VEHICLE, MSG_UPDATE_WEAPON, MagazineCartridge, ReplicationMessage,
    UpdateBuildingMsg, UpdateEntityAiIncrementalMsg, UpdateInventoryItemMsg, UpdatePersonMsg,
    UpdateVehicleMsg, UpdateWeaponMsg, ammo_type_net_id, is_firearm_weapon_class,
    item_update_msg_id,
};
use crate::terrain::{TerrainError, TerrainHeightfield};
use crate::wire_codec::{
    CreateLocation, CreatureAgrKind, ItemNetSyncLayout, PLAYER_UPDATE_STATE_BYTES, WireError,
    encode_attachment_create_location_array, encode_create_location_stack,
    encode_creature_initial_state_stack, encode_dayz_player_initial_state_array,
    encode_dayz_player_update_state_from_matrix3, encode_ground_create_location_array,
    encode_var_quantity_script_sync_for_layout, encode_var_quantity_script_sync_for_layout_stack,
    matrix3_from_quat, pack_matrix3_fmt12, quat_from_matrix3, write_byte_array, write_float,
    write_int, write_matrix3,
    write_presence_mask_u64, write_rstring, write_uleb128_u32, write_uleb128_u64,
    write_uleb128_u64_slice, write_vec3,
};
use std::fmt;
use std::panic::AssertUnwindSafe;
use std::sync::atomic::{AtomicBool, AtomicPtr, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::thread::JoinHandle;
use std::time::Instant;

static CACHED_PARALLELISM: OnceLock<usize> = OnceLock::new();

#[inline]
fn cached_available_parallelism() -> usize {
    *CACHED_PARALLELISM.get_or_init(|| {
        std::thread::available_parallelism()
            .map(usize::from)
            .unwrap_or(1)
    })
}

/// Default minimum client count before `tick_replication_parallel_into` engages worker threads.
pub const DEFAULT_PARALLEL_REPLICATION_CUTOFF: usize = 16;

/// Minimum tracked bubble fanout (`sum_c known_objects.len()`) before default auto-mode
/// (`parallel_workers_override == None && parallel_cutoff == DEFAULT_PARALLEL_REPLICATION_CUTOFF`)
/// wakes helper worker threads. Keeps sparse 120p ticks (~2k-3k tracked) 100% zero-CSW sequential
/// while dense 240p ticks (43k-105k tracked) engage the persistent worker pool automatically.
pub const DEFAULT_PARALLEL_AUTO_TRACKED_THRESHOLD: usize = 8_000;

/// Minimum client count for waking helper worker threads in default auto-mode when `force_refresh`
/// is requested (e.g. cold 240p initial burst before `total_tracked_objects` is populated).
pub const DEFAULT_PARALLEL_AUTO_FORCE_REFRESH_CLIENTS: usize = 64;

/// Minimum client count for waking helper worker threads in default auto-mode on a cold initial
/// tick (`total_tracked_objects == 0` with `force_refresh == false`, e.g. 240p first tick).
pub const DEFAULT_PARALLEL_AUTO_INITIAL_BURST_CLIENTS: usize = 160;

/// Per-worker timing, context-switch, and packet telemetry captured by opt-in Step 2 profiling.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ReplicationWorkerProfile {
    pub worker_index: usize,
    pub launch_delay_ns: u64,
    pub wall_ns: u64,
    pub thread_cpu_ns: u64,
    pub sched_wait_ns: u64,
    pub vol_csw: u64,
    pub invol_csw: u64,
    pub client_count: usize,
    pub refreshes: usize,
    pub entered_count: usize,
    pub left_count: usize,
    pub flushed_creates: usize,
    pub reliable_packets: usize,
    pub unreliable_packets: usize,
    pub bytes_emitted: usize,
}

/// Full per-tick breakdown of replication stages, thread scheduling wait vs CPU time, and context switches.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ReplicationTickProfile {
    pub used_parallel: bool,
    pub worker_count: usize,
    pub client_count: usize,
    pub dirty_entity_count: usize,
    pub dirty_slice_count: usize,
    pub wire_slab_bytes: usize,
    pub pending_purge_before: usize,
    pub pending_purge_after: usize,
    pub prepare_dirty_slab_ns: u64,
    pub worker_launch_ns: u64,
    pub worker_join_ns: u64,
    pub merge_ns: u64,
    pub finish_tick_ns: u64,
    pub total_wall_ns: u64,
    pub main_thread_cpu_ns: u64,
    pub proc_vol_csw: u64,
    pub proc_invol_csw: u64,
    pub slowest_chunk_wall_ns: u64,
    pub slowest_chunk_cpu_ns: u64,
    pub workers: Vec<ReplicationWorkerProfile>,
}

/// Retained internal buffer capacities reported for Step 4 allocation and memory-flatness inspection.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ReplicationCapacityStats {
    pub dirty_wire_slab_cap: usize,
    pub dirty_slices_cap: usize,
    pub dirty_entities_cap: usize,
    pub client_slots_cap: usize,
    pub total_client_known_cap: usize,
    pub total_client_dirty_seen_cap: usize,
    pub total_client_deferred_cap: usize,
    pub registry_slot_cap: usize,
    pub spatial_grid_cells: usize,
    pub pending_purge_cap: usize,
}

#[cfg(all(target_os = "linux", target_pointer_width = "64"))]
mod os_perf {
    use std::ffi::{c_int, c_long};

    const CLOCK_THREAD_CPUTIME_ID: c_int = 3;
    const RUSAGE_SELF: c_int = 0;
    const RUSAGE_THREAD: c_int = 1;

    #[repr(C)]
    #[derive(Default, Clone, Copy)]
    struct Timespec {
        tv_sec: c_long,
        tv_nsec: c_long,
    }

    #[repr(C)]
    #[derive(Default, Clone, Copy)]
    struct Timeval {
        tv_sec: c_long,
        tv_usec: c_long,
    }

    #[repr(C)]
    #[derive(Default, Clone, Copy)]
    struct Rusage {
        ru_utime: Timeval,
        ru_stime: Timeval,
        ru_maxrss: c_long,
        ru_ixrss: c_long,
        ru_idrss: c_long,
        ru_isrss: c_long,
        ru_minflt: c_long,
        ru_majflt: c_long,
        ru_nswap: c_long,
        ru_inblock: c_long,
        ru_oublock: c_long,
        ru_msgsnd: c_long,
        ru_msgrcv: c_long,
        ru_nsignals: c_long,
        ru_nvcsw: c_long,
        ru_nivcsw: c_long,
    }

    unsafe extern "C" {
        fn clock_gettime(clk_id: c_int, tp: *mut Timespec) -> c_int;
        fn getrusage(who: c_int, usage: *mut Rusage) -> c_int;
    }

    #[inline]
    pub(super) fn thread_cpu_time_ns() -> u64 {
        let mut ts = Timespec::default();
        // SAFETY: `ts` is a valid, aligned `Timespec` stack buffer matching Linux x86_64/aarch64 ABI.
        let rc = unsafe { clock_gettime(CLOCK_THREAD_CPUTIME_ID, &mut ts) };
        if rc != 0 || ts.tv_sec < 0 || ts.tv_nsec < 0 {
            return 0;
        }
        (ts.tv_sec as u64)
            .saturating_mul(1_000_000_000)
            .saturating_add(ts.tv_nsec as u64)
    }

    #[inline]
    fn rusage_csw(who: c_int) -> (u64, u64) {
        let mut ru = Rusage::default();
        // SAFETY: `ru` is a valid, aligned `Rusage` stack buffer matching Linux 64-bit ABI.
        let rc = unsafe { getrusage(who, &mut ru) };
        if rc != 0 {
            return (0, 0);
        }
        (ru.ru_nvcsw.max(0) as u64, ru.ru_nivcsw.max(0) as u64)
    }

    #[inline]
    pub(super) fn proc_csw() -> (u64, u64) {
        rusage_csw(RUSAGE_SELF)
    }

    #[inline]
    pub(super) fn thread_csw() -> (u64, u64) {
        rusage_csw(RUSAGE_THREAD)
    }
}

#[cfg(not(all(target_os = "linux", target_pointer_width = "64")))]
mod os_perf {
    #[inline]
    pub(super) fn thread_cpu_time_ns() -> u64 {
        0
    }

    #[inline]
    pub(super) fn proc_csw() -> (u64, u64) {
        (0, 0)
    }

    #[inline]
    pub(super) fn thread_csw() -> (u64, u64) {
        (0, 0)
    }
}

#[derive(Debug)]
pub enum WorldRuntimeError {
    ClientAlreadyRegistered(u32),
    ClientNotFound(u32),
    PlayerAlreadySpawned(u32),
    Entity(EntityError),
    Bubble(BubbleError),
    Terrain(TerrainError),
    Wire(WireError),
}

impl fmt::Display for WorldRuntimeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ClientAlreadyRegistered(dpnid) => {
                write!(f, "client {dpnid} is already registered")
            }
            Self::ClientNotFound(dpnid) => write!(f, "client {dpnid} is not registered"),
            Self::PlayerAlreadySpawned(dpnid) => {
                write!(f, "client {dpnid} already controls a spawned player")
            }
            Self::Entity(e) => write!(f, "entity error: {e}"),
            Self::Bubble(e) => write!(f, "bubble error: {e}"),
            Self::Terrain(e) => write!(f, "terrain error: {e}"),
            Self::Wire(e) => write!(f, "wire encoding error: {e}"),
        }
    }
}

impl std::error::Error for WorldRuntimeError {}

impl From<EntityError> for WorldRuntimeError {
    fn from(value: EntityError) -> Self {
        Self::Entity(value)
    }
}

impl From<BubbleError> for WorldRuntimeError {
    fn from(value: BubbleError) -> Self {
        Self::Bubble(value)
    }
}

impl From<TerrainError> for WorldRuntimeError {
    fn from(value: TerrainError) -> Self {
        Self::Terrain(value)
    }
}

impl From<WireError> for WorldRuntimeError {
    fn from(value: WireError) -> Self {
        Self::Wire(value)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct PlayerSpawnRequest {
    pub full_name: String,
    pub face: String,
    pub position: [f32; 3],
    pub yaw_radians: f32,
    pub stance: i32,
    pub snap_to_terrain: bool,
}

impl Default for PlayerSpawnRequest {
    fn default() -> Self {
        Self {
            full_name: "Survivor".to_owned(),
            face: "SurvivorM_Mirek".to_owned(),
            position: [6500.0, 0.0, 2400.0],
            yaw_radians: 0.0,
            stance: 0,
            snap_to_terrain: true,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct SpawnedPlayerResult {
    pub net_id: NetId,
    pub object_id: u64,
    pub position: [f32; 3],
    pub create_player_packet: Vec<u8>,
    pub select_player_packet: Vec<u8>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ClientOutboundBatch {
    pub dpnid: u32,
    pub refreshed: bool,
    pub entered: Vec<NetId>,
    pub left: Vec<NetId>,
    pub reliable_packets: Vec<Vec<u8>>,
    pub unreliable_packets: Vec<Vec<u8>>,
}

const ENTITY_KIND_COUNT: usize = 6;
const SMALL_SEEN_LIMIT: usize = 16;

#[inline]
const fn entity_kind_index(kind: EntityKind) -> usize {
    match kind {
        EntityKind::Vehicle => 0,
        EntityKind::DayZPlayer => 1,
        EntityKind::DayZCreature => 2,
        EntityKind::StaticObject => 3,
        EntityKind::Building => 4,
        EntityKind::Item => 5,
    }
}

#[inline]
const fn entity_kind_bit(kind: EntityKind) -> u8 {
    1u8 << entity_kind_index(kind)
}

#[derive(Debug, Clone)]
enum KindSeenBucket {
    Small(Vec<(NetId, u64)>),
    Map(FxHashMap<NetId, u64>),
}

impl Default for KindSeenBucket {
    fn default() -> Self {
        Self::Small(Vec::new())
    }
}

impl KindSeenBucket {
    #[inline]
    fn len(&self) -> usize {
        match self {
            Self::Small(v) => v.len(),
            Self::Map(m) => m.len(),
        }
    }

    #[inline]
    fn is_empty(&self) -> bool {
        self.len() == 0
    }

    #[inline]
    fn capacity(&self) -> usize {
        match self {
            Self::Small(v) => v.capacity(),
            Self::Map(m) => m.capacity(),
        }
    }

    #[inline]
    fn insert(&mut self, net_id: NetId, revision: u64) -> bool {
        match self {
            Self::Small(v) => {
                for (id, rev) in v.iter_mut() {
                    if *id == net_id {
                        *rev = revision;
                        return false;
                    }
                }
                if v.len() < SMALL_SEEN_LIMIT {
                    v.push((net_id, revision));
                    return true;
                }
                let mut map = FxHashMap::with_capacity_and_hasher(
                    (SMALL_SEEN_LIMIT * 2).next_power_of_two(),
                    Default::default(),
                );
                for &(id, rev) in v.iter() {
                    map.insert(id, rev);
                }
                map.insert(net_id, revision);
                *self = Self::Map(map);
                true
            }
            Self::Map(m) => m.insert(net_id, revision).is_none(),
        }
    }

    #[inline]
    fn remove(&mut self, net_id: NetId) -> bool {
        match self {
            Self::Small(v) => {
                if let Some(pos) = v.iter().position(|(id, _)| *id == net_id) {
                    v.swap_remove(pos);
                    true
                } else {
                    false
                }
            }
            Self::Map(m) => m.remove(&net_id).is_some(),
        }
    }

    #[inline]
    fn get_mut(&mut self, net_id: NetId) -> Option<&mut u64> {
        match self {
            Self::Small(v) => {
                for (id, rev) in v.iter_mut() {
                    if *id == net_id {
                        return Some(rev);
                    }
                }
                None
            }
            Self::Map(m) => m.get_mut(&net_id),
        }
    }
}

/// Per-client created-entity revision tracker partitioned by immutable [`EntityKind`].
///
/// Enables O(1) bitmask skipping of static kinds (e.g. ground `Item`s on player-only dirty ticks)
/// and L1-hot flat `Small(Vec)` iteration for sparse dynamic neighborhoods while promoting
/// automatically to `FxHashMap` for dense 240p overlap.
#[derive(Debug, Clone, Default)]
struct ClientSeenSet {
    by_kind: [KindSeenBucket; ENTITY_KIND_COUNT],
    total_len: usize,
    active_kinds_mask: u8,
}

impl ClientSeenSet {
    #[inline]
    fn len(&self) -> usize {
        self.total_len
    }

    #[inline]
    fn capacity(&self) -> usize {
        let mut cap = 0usize;
        for b in &self.by_kind {
            cap += b.capacity();
        }
        cap
    }

    #[inline]
    fn insert(&mut self, kind: EntityKind, net_id: NetId, revision: u64) {
        let idx = entity_kind_index(kind);
        if self.by_kind[idx].insert(net_id, revision) {
            self.total_len += 1;
            self.active_kinds_mask |= 1u8 << idx;
        }
    }

    #[inline]
    fn remove_with_kind(&mut self, kind: EntityKind, net_id: NetId) -> bool {
        let idx = entity_kind_index(kind);
        if self.by_kind[idx].remove(net_id) {
            self.total_len -= 1;
            if self.by_kind[idx].is_empty() {
                self.active_kinds_mask &= !(1u8 << idx);
            }
            true
        } else {
            false
        }
    }

    #[cold]
    fn remove_any_kind(&mut self, net_id: NetId) -> bool {
        let mut mask = self.active_kinds_mask;
        while mask != 0 {
            let idx = mask.trailing_zeros() as usize;
            mask &= mask - 1;
            if self.by_kind[idx].remove(net_id) {
                self.total_len -= 1;
                if self.by_kind[idx].is_empty() {
                    self.active_kinds_mask &= !(1u8 << idx);
                }
                return true;
            }
        }
        false
    }

    #[inline]
    fn relevant_len(&self, kind_mask: u8) -> usize {
        let mut mask = kind_mask;
        let mut sum = 0usize;
        while mask != 0 {
            let idx = mask.trailing_zeros() as usize;
            mask &= mask - 1;
            sum += self.by_kind[idx].len();
        }
        sum
    }

    #[inline]
    fn get_mut_with_kind(&mut self, kind: EntityKind, net_id: NetId) -> Option<&mut u64> {
        self.by_kind[entity_kind_index(kind)].get_mut(net_id)
    }

    #[inline]
    fn bucket_mut(&mut self, kind_idx: usize) -> &mut KindSeenBucket {
        &mut self.by_kind[kind_idx]
    }
}

#[derive(Debug, Clone)]
struct ClientReplicationState {
    dpnid: u32,
    bubble: ClientBubble,
    player_net_id: Option<NetId>,
    player_object_id: Option<u64>,
    player_slot_hint: u32,
    seen: ClientSeenSet,
    replication_ready: bool,
}

#[derive(Debug, Clone)]
struct PlayerProfile {
    dpnid: u32,
    full_name: String,
    face: String,
    heading: f32,
    stance: i32,
}

#[derive(Debug, Clone, Copy)]
struct DirtyEntitySlice {
    net_id: NetId,
    kind: EntityKind,
    revision: u64,
    unreliable_offset: usize,
    unreliable_len: usize,
    reliable_offset: usize,
    reliable_len: usize,
}

#[derive(Debug, Clone, Copy, Default)]
struct DirtyLookupSlot {
    net_id_raw: u64,
    slice_idx: u32,
    epoch: u32,
}

/// L1-resident open-addressed lookup table mapping dirty `NetId` -> `slice_idx` in O(1) (~2 cycles),
/// cleared in O(1) via monotonic epoch stamping without zeroing memory each tick.
#[derive(Debug, Clone, Default)]
struct DirtyLookupTable {
    slots: Vec<DirtyLookupSlot>,
    mask: usize,
    epoch: u32,
}

impl DirtyLookupTable {
    #[inline]
    fn rebuild(&mut self, slices: &[DirtyEntitySlice]) {
        if slices.is_empty() {
            return;
        }
        let wanted = (slices.len().saturating_mul(4)).next_power_of_two().max(64);
        if self.slots.len() < wanted {
            self.slots.clear();
            self.slots.resize(wanted, DirtyLookupSlot::default());
            self.mask = wanted - 1;
            self.epoch = 1;
        } else {
            self.mask = self.slots.len() - 1;
            self.epoch = self.epoch.wrapping_add(1);
            if self.epoch == 0 {
                for slot in &mut self.slots {
                    slot.epoch = 0;
                }
                self.epoch = 1;
            }
        }
        let epoch = self.epoch;
        let mask = self.mask;
        for (idx, slice) in slices.iter().enumerate() {
            let raw = slice.net_id.raw();
            let mut pos = (fx_hash_u64(raw) as usize) & mask;
            loop {
                let slot = &mut self.slots[pos];
                if slot.epoch != epoch {
                    slot.net_id_raw = raw;
                    slot.slice_idx = idx as u32;
                    slot.epoch = epoch;
                    break;
                }
                pos = (pos + 1) & mask;
            }
        }
    }

    #[inline]
    fn get(&self, net_id_raw: u64) -> Option<usize> {
        let mask = self.mask;
        let epoch = self.epoch;
        let mut pos = (fx_hash_u64(net_id_raw) as usize) & mask;
        loop {
            let slot = self.slots[pos];
            if slot.epoch != epoch {
                return None;
            }
            if slot.net_id_raw == net_id_raw {
                return Some(slot.slice_idx as usize);
            }
            pos = (pos + 1) & mask;
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct CreateCacheSlot {
    net_id_raw: u64,
    revision: u64,
    epoch: u32,
    create_off: u32,
    create_len: u32,
    extra_off: u32,
    extra_len: u32,
    extra2_off: u32,
    extra2_len: u32,
    kind: EntityKind,
}

impl Default for CreateCacheSlot {
    fn default() -> Self {
        Self {
            net_id_raw: 0,
            revision: 0,
            epoch: 0,
            create_off: 0,
            create_len: 0,
            extra_off: 0,
            extra_len: 0,
            extra2_off: 0,
            extra2_len: 0,
            kind: EntityKind::StaticObject,
        }
    }
}

/// Per-worker epoch-stamped cache of serialized `Create*` (+ optional follow-up health/LOD0) packets
/// for the current tick. Because `Create*` bytes depend solely on immutable entity state during a tick,
/// dense 240p deferred-flush bursts encode each entity once per worker instead of 120-240 times.
#[derive(Debug, Default)]
struct CreatePacketCache {
    slots: Vec<CreateCacheSlot>,
    mask: usize,
    epoch: u32,
    active_len: usize,
    slab: Vec<u8>,
}

impl CreatePacketCache {
    #[inline]
    fn begin_tick(&mut self) {
        self.slab.clear();
        self.active_len = 0;
        if self.slots.is_empty() {
            return;
        }
        self.epoch = self.epoch.wrapping_add(1);
        if self.epoch == 0 {
            for slot in &mut self.slots {
                slot.epoch = 0;
            }
            self.epoch = 1;
        }
    }

    #[inline]
    fn get(&self, net_id_raw: u64) -> Option<CreateCacheSlot> {
        if self.active_len == 0 {
            return None;
        }
        let mask = self.mask;
        let epoch = self.epoch;
        let mut pos = (fx_hash_u64(net_id_raw) as usize) & mask;
        loop {
            let slot = self.slots[pos];
            if slot.epoch != epoch {
                return None;
            }
            if slot.net_id_raw == net_id_raw {
                return Some(slot);
            }
            pos = (pos + 1) & mask;
        }
    }

    #[cold]
    fn grow(&mut self) {
        let new_cap = (self.slots.len().saturating_mul(2)).max(64);
        let new_mask = new_cap - 1;
        let mut new_slots = vec![CreateCacheSlot::default(); new_cap];
        if self.epoch == 0 {
            self.epoch = 1;
        }
        let epoch = self.epoch;
        for slot in &self.slots {
            if slot.epoch == epoch {
                let mut pos = (fx_hash_u64(slot.net_id_raw) as usize) & new_mask;
                while new_slots[pos].epoch == epoch {
                    pos = (pos + 1) & new_mask;
                }
                new_slots[pos] = *slot;
            }
        }
        self.slots = new_slots;
        self.mask = new_mask;
    }

    #[inline]
    fn insert(&mut self, mut entry: CreateCacheSlot) {
        if self.active_len.saturating_mul(2) >= self.slots.len() {
            self.grow();
        }
        let epoch = self.epoch;
        entry.epoch = epoch;
        let mask = self.mask;
        let mut pos = (fx_hash_u64(entry.net_id_raw) as usize) & mask;
        loop {
            let slot = &mut self.slots[pos];
            if slot.epoch != epoch {
                *slot = entry;
                self.active_len += 1;
                return;
            }
            if slot.net_id_raw == entry.net_id_raw {
                *slot = entry;
                return;
            }
            pos = (pos + 1) & mask;
        }
    }
}

/// Reusable per-worker scratch buffers + bounded `Vec<u8>` packet buffer recyclers.
#[derive(Debug, Default)]
struct WorkerScratch {
    bubble_refresh: BubbleRefreshScratch,
    create_cache: CreatePacketCache,
    deferred_flushed: Vec<DeferredSyncItem>,
    matched_slices: Vec<u32>,
    reliable_pkt_pool: Vec<Vec<u8>>,
    unreliable_pkt_pool: Vec<Vec<u8>>,
}

impl Clone for WorkerScratch {
    fn clone(&self) -> Self {
        Self::default()
    }
}

const MAX_RECYCLED_PKT_BUFS: usize = 512;
const MAX_RETAINED_PKT_BUF_CAP: usize = 2048;

struct PacketSink<'a> {
    dst: &'a mut Vec<Vec<u8>>,
    pool: &'a mut Vec<Vec<u8>>,
    written: usize,
}

impl<'a> PacketSink<'a> {
    #[inline]
    fn new(dst: &'a mut Vec<Vec<u8>>, pool: &'a mut Vec<Vec<u8>>) -> Self {
        Self {
            dst,
            pool,
            written: 0,
        }
    }

    #[inline]
    fn reserve_total(&mut self, needed_total: usize) {
        if self.dst.capacity() < needed_total {
            self.dst.reserve_exact(needed_total - self.dst.len());
        }
    }

    #[inline]
    fn next_buf(&mut self, min_cap: usize) -> &mut Vec<u8> {
        let idx = self.written;
        self.written += 1;
        if idx < self.dst.len() {
            let b = &mut self.dst[idx];
            b.clear();
            if b.capacity() < min_cap {
                b.reserve(min_cap);
            }
            return b;
        }
        let mut b = self
            .pool
            .pop()
            .unwrap_or_else(|| Vec::with_capacity(min_cap));
        b.clear();
        if b.capacity() < min_cap {
            b.reserve(min_cap);
        }
        self.dst.push(b);
        &mut self.dst[idx]
    }

    #[inline]
    fn push_slice(&mut self, bytes: &[u8]) {
        let idx = self.written;
        self.written += 1;
        if idx < self.dst.len() {
            let b = &mut self.dst[idx];
            b.clear();
            b.extend_from_slice(bytes);
            return;
        }
        if let Some(mut b) = self.pool.pop() {
            b.clear();
            b.extend_from_slice(bytes);
            self.dst.push(b);
        } else {
            self.dst.push(bytes.to_vec());
        }
    }

    #[inline]
    fn finish(self) {
        while self.dst.len() > self.written {
            if let Some(mut extra) = self.dst.pop()
                && self.pool.len() < MAX_RECYCLED_PKT_BUFS
                && extra.capacity() <= MAX_RETAINED_PKT_BUF_CAP
            {
                extra.clear();
                self.pool.push(extra);
            }
        }
    }
}

type PoolJobFn = unsafe fn(*const (), usize, &mut WorkerScratch);

struct PoolShared {
    total_helpers: usize,
    next_client: AtomicUsize,
    helpers_remaining: AtomicUsize,
    job_fn: AtomicPtr<()>,
    job_ctx: AtomicPtr<()>,
    /// Atomically pairs `(job_gen, active_helpers)` so dynamic worker-count switches across
    /// back-to-back generations can never mis-associate a helper with a newer generation.
    wake_lock: Mutex<(u64, usize)>,
    wake_cv: Condvar,
    done_lock: Mutex<()>,
    done_cv: Condvar,
    panicked: AtomicBool,
}

/// Persistent bounded worker pool with atomic tile stealing, inline coordinator chunk execution,
/// single completion barrier, and clean `Drop` thread shutdown.
struct ReplicationWorkerPool {
    shared: Arc<PoolShared>,
    next_gen: u64,
    handles: Vec<JoinHandle<()>>,
}

impl fmt::Debug for ReplicationWorkerPool {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ReplicationWorkerPool")
            .field("helpers", &self.shared.total_helpers)
            .finish()
    }
}

impl ReplicationWorkerPool {
    fn new(helper_count: usize) -> Self {
        let shared = Arc::new(PoolShared {
            total_helpers: helper_count,
            next_client: AtomicUsize::new(0),
            helpers_remaining: AtomicUsize::new(0),
            job_fn: AtomicPtr::new(std::ptr::null_mut()),
            job_ctx: AtomicPtr::new(std::ptr::null_mut()),
            wake_lock: Mutex::new((0, 0)),
            wake_cv: Condvar::new(),
            done_lock: Mutex::new(()),
            done_cv: Condvar::new(),
            panicked: AtomicBool::new(false),
        });
        let mut handles = Vec::with_capacity(helper_count);
        for helper_id in 0..helper_count {
            let shared_c = Arc::clone(&shared);
            let h = std::thread::Builder::new()
                .name(format!("dayz-rep-w{}", helper_id + 1))
                .spawn(move || {
                    let mut scratch = WorkerScratch::default();
                    let mut seen_gen = 0u64;
                    loop {
                        let (job_gen, active) = {
                            let mut guard = shared_c.wake_lock.lock().unwrap();
                            while guard.0 == seen_gen {
                                guard = shared_c.wake_cv.wait(guard).unwrap();
                            }
                            *guard
                        };
                        if job_gen == u64::MAX {
                            break;
                        }
                        seen_gen = job_gen;
                        if helper_id >= active {
                            continue;
                        }
                        let fn_ptr = shared_c.job_fn.load(Ordering::Acquire);
                        let ctx_ptr = shared_c.job_ctx.load(Ordering::Acquire);
                        let res = std::panic::catch_unwind(AssertUnwindSafe(|| {
                            // SAFETY: Coordinator holds `BarrierGuard` keeping `ctx_ptr` live until
                            // `helpers_remaining == 0`, and `fn_ptr` is a valid `PoolJobFn`.
                            unsafe {
                                let func: PoolJobFn = std::mem::transmute(fn_ptr);
                                func(ctx_ptr, helper_id + 1, &mut scratch);
                            }
                        }));
                        if res.is_err() {
                            shared_c.panicked.store(true, Ordering::Release);
                        }
                        if shared_c.helpers_remaining.fetch_sub(1, Ordering::AcqRel) == 1 {
                            let _done = shared_c.done_lock.lock().unwrap();
                            shared_c.done_cv.notify_one();
                        }
                    }
                })
                .expect("spawn persistent replication worker");
            handles.push(h);
        }
        Self {
            shared,
            next_gen: 0,
            handles,
        }
    }

    #[inline]
    fn helper_count(&self) -> usize {
        self.shared.total_helpers
    }

    #[inline]
    fn wait_for_helpers(shared: &PoolShared) {
        let mut spins = 0u32;
        while shared.helpers_remaining.load(Ordering::Acquire) != 0 {
            if spins < 256 {
                spins += 1;
                std::hint::spin_loop();
            } else {
                let guard = shared.done_lock.lock().unwrap();
                if shared.helpers_remaining.load(Ordering::Acquire) == 0 {
                    break;
                }
                let _guard = shared.done_cv.wait(guard).unwrap();
            }
        }
    }

    /// Execute `job_fn(ctx, worker_index, scratch)` across coordinator (`worker_index = 0`) and
    /// `active_helpers` pool threads (`1..=active_helpers`), returning `(launch_ns, join_ns)`.
    ///
    /// # Safety
    /// `ctx` must remain valid and safe for concurrent access across disjoint tile indices until
    /// `dispatch_sync` returns.
    unsafe fn dispatch_sync<const PROFILE: bool>(
        &mut self,
        active_helpers: usize,
        job_fn: PoolJobFn,
        ctx: *const (),
        coord_scratch: &mut WorkerScratch,
    ) -> (u64, u64) {
        debug_assert!(active_helpers >= 1 && active_helpers <= self.shared.total_helpers);
        let launch_start = if PROFILE { Some(Instant::now()) } else { None };
        let shared = &self.shared;
        shared.next_client.store(0, Ordering::Relaxed);
        shared.panicked.store(false, Ordering::Relaxed);
        shared.job_fn.store(job_fn as *mut (), Ordering::Relaxed);
        shared.job_ctx.store(ctx as *mut (), Ordering::Relaxed);
        shared
            .helpers_remaining
            .store(active_helpers, Ordering::Release);

        self.next_gen = self.next_gen.wrapping_add(1);
        if self.next_gen == 0 || self.next_gen == u64::MAX {
            self.next_gen = 1;
        }
        let job_gen = self.next_gen;
        {
            let mut guard = shared.wake_lock.lock().unwrap();
            *guard = (job_gen, active_helpers);
        }
        if shared.total_helpers == 1 {
            shared.wake_cv.notify_one();
        } else {
            shared.wake_cv.notify_all();
        }
        let launch_ns = launch_start
            .map(|t| t.elapsed().as_nanos() as u64)
            .unwrap_or(0);

        struct BarrierGuard<'a>(&'a PoolShared);
        impl Drop for BarrierGuard<'_> {
            fn drop(&mut self) {
                ReplicationWorkerPool::wait_for_helpers(self.0);
            }
        }
        let guard = BarrierGuard(shared);

        // Coordinator executes tiles inline as worker 0 while helpers execute in parallel.
        unsafe {
            job_fn(ctx, 0, coord_scratch);
        }

        let join_start = if PROFILE { Some(Instant::now()) } else { None };
        drop(guard);
        let join_ns = join_start
            .map(|t| t.elapsed().as_nanos() as u64)
            .unwrap_or(0);

        if shared.panicked.load(Ordering::Acquire) {
            panic!("replication worker panicked");
        }
        (launch_ns, join_ns)
    }
}

impl Drop for ReplicationWorkerPool {
    fn drop(&mut self) {
        {
            let mut guard = self.shared.wake_lock.lock().unwrap();
            *guard = (u64::MAX, 0);
        }
        self.shared.wake_cv.notify_all();
        for h in self.handles.drain(..) {
            let _ = h.join();
        }
    }
}

#[derive(Debug, Default)]
struct PoolSlot(Option<ReplicationWorkerPool>);

impl Clone for PoolSlot {
    fn clone(&self) -> Self {
        // Cloned runtimes initialize their own pool lazily only if/when parallel ticks run.
        Self(None)
    }
}

impl PoolSlot {
    #[inline]
    fn ensure_helpers(&mut self, needed_helpers: usize) -> &mut ReplicationWorkerPool {
        let need_rebuild = match &self.0 {
            Some(pool) => pool.helper_count() < needed_helpers,
            None => true,
        };
        if need_rebuild {
            self.0 = None;
            self.0 = Some(ReplicationWorkerPool::new(needed_helpers));
        }
        self.0.as_mut().expect("pool initialized")
    }
}

/// Replicated `m_VarQuantity` state for an `EntityKind::Item` tracked in [`WorldReplicationRuntime`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ItemQuantityState {
    pub quantity: f32,
    pub quantity_init: f32,
    pub quantity_min: f32,
    pub quantity_max: f32,
    pub has_food_stage: bool,
    pub layout: ItemNetSyncLayout,
}

impl ItemQuantityState {
    pub const fn new(
        quantity_init: f32,
        quantity_min: f32,
        quantity_max: f32,
        has_food_stage: bool,
    ) -> Self {
        let layout = if has_food_stage {
            ItemNetSyncLayout::EdibleFoodStage
        } else {
            ItemNetSyncLayout::EdibleNoFoodStage
        };
        Self {
            quantity: quantity_init,
            quantity_init,
            quantity_min,
            quantity_max,
            has_food_stage,
            layout,
        }
    }

    pub const fn with_layout(
        quantity_init: f32,
        quantity_min: f32,
        quantity_max: f32,
        layout: ItemNetSyncLayout,
    ) -> Self {
        Self {
            quantity: quantity_init,
            quantity_init,
            quantity_min,
            quantity_max,
            has_food_stage: matches!(layout, ItemNetSyncLayout::EdibleFoodStage),
            layout,
        }
    }

    #[inline]
    pub fn is_non_default(&self) -> bool {
        (self.quantity - self.quantity_init).abs() > 0.05
    }

    #[inline]
    pub fn encode_script_sync(&self) -> Vec<u8> {
        encode_var_quantity_script_sync_for_layout(
            self.quantity,
            self.quantity_min,
            self.quantity_max,
            self.layout,
        )
    }

    #[inline]
    pub(crate) fn encode_script_sync_stack(&self) -> ([u8; 8], usize) {
        encode_var_quantity_script_sync_for_layout_stack(
            self.quantity,
            self.quantity_min,
            self.quantity_max,
            self.layout,
        )
    }
}

#[inline]
fn default_item_quantity_lower(low: &str) -> Option<ItemQuantityState> {
    if low == "apple" {
        return Some(ItemQuantityState::with_layout(
            125.0,
            0.0,
            125.0,
            ItemNetSyncLayout::EdibleFoodStage,
        ));
    }
    if low == "pear" {
        return Some(ItemQuantityState::with_layout(
            150.0,
            0.0,
            150.0,
            ItemNetSyncLayout::EdibleFoodStage,
        ));
    }
    if low == "plum" {
        return Some(ItemQuantityState::with_layout(
            75.0,
            0.0,
            75.0,
            ItemNetSyncLayout::EdibleFoodStage,
        ));
    }
    if low == "tomato" || low == "greenbellpepper" || low.contains("mushroom") {
        return Some(ItemQuantityState::with_layout(
            100.0,
            0.0,
            100.0,
            ItemNetSyncLayout::EdibleFoodStage,
        ));
    }
    if low == "zucchini" || low == "potato" {
        return Some(ItemQuantityState::with_layout(
            150.0,
            0.0,
            150.0,
            ItemNetSyncLayout::EdibleFoodStage,
        ));
    }
    if low == "pumpkin" || low == "slicedpumpkin" {
        return Some(ItemQuantityState::with_layout(
            200.0,
            0.0,
            200.0,
            ItemNetSyncLayout::EdibleFoodStage,
        ));
    }
    if low.ends_with("steakmeat")
        || low.ends_with("filletmeat")
        || low == "chickenbreastmeat"
        || low == "harelegmeat"
        || low == "lard"
    {
        return Some(ItemQuantityState::with_layout(
            250.0,
            0.0,
            250.0,
            ItemNetSyncLayout::EdibleFoodStage,
        ));
    }
    if matches!(low, "carp" | "mackerel" | "sardines" | "smallguts" | "guts") {
        return Some(ItemQuantityState::with_layout(
            200.0,
            0.0,
            200.0,
            ItemNetSyncLayout::EdibleFoodStage,
        ));
    }
    // Unopened food cans have `HasQuantity() == false` in retail `gear_food.pbo`.
    if matches!(
        low,
        "tacticalbaconcan_opened"
            | "bakedbeanscan_opened"
            | "peachescan_opened"
            | "spaghettican_opened"
            | "unknownfoodcan_opened"
    ) {
        return Some(ItemQuantityState::with_layout(
            400.0,
            0.0,
            400.0,
            ItemNetSyncLayout::EdibleNoFoodStage,
        ));
    }
    if low == "sardinescan_opened" {
        return Some(ItemQuantityState::with_layout(
            100.0,
            0.0,
            100.0,
            ItemNetSyncLayout::EdibleNoFoodStage,
        ));
    }
    if low == "tunacan_opened" {
        return Some(ItemQuantityState::with_layout(
            250.0,
            0.0,
            250.0,
            ItemNetSyncLayout::EdibleNoFoodStage,
        ));
    }
    if matches!(
        low,
        "pate_opened"
            | "lunchmeat_opened"
            | "brisketspread_opened"
            | "pajka_opened"
            | "dogfoodcan_opened"
            | "catfoodcan_opened"
            | "porkcan_opened"
            | "crabcan_opened"
            | "halvacan_opened"
            | "sarmacan_opened"
            | "powderedmilk"
    ) {
        return Some(ItemQuantityState::with_layout(
            200.0,
            0.0,
            200.0,
            ItemNetSyncLayout::EdibleNoFoodStage,
        ));
    }
    if low == "achar" {
        return Some(ItemQuantityState::with_layout(
            300.0,
            0.0,
            300.0,
            ItemNetSyncLayout::EdibleNoFoodStage,
        ));
    }
    if low == "boxcerealcrunchin" {
        return Some(ItemQuantityState::with_layout(
            250.0,
            0.0,
            250.0,
            ItemNetSyncLayout::EdibleNoFoodStage,
        ));
    }
    if matches!(low, "spicycrackers" | "saltymix" | "figs") {
        let layout = if low == "figs" {
            ItemNetSyncLayout::EdibleFoodStage
        } else {
            ItemNetSyncLayout::EdibleNoFoodStage
        };
        return Some(ItemQuantityState::with_layout(50.0, 0.0, 50.0, layout));
    }
    if matches!(low, "lizardmeat" | "dogsteakmeat") {
        return Some(ItemQuantityState::with_layout(
            150.0,
            0.0,
            150.0,
            ItemNetSyncLayout::EdibleFoodStage,
        ));
    }
    if low == "roundgoby" {
        return Some(ItemQuantityState::with_layout(
            500.0,
            0.0,
            500.0,
            ItemNetSyncLayout::EdibleFoodStage,
        ));
    }
    if low == "ayran" || low.starts_with("lassi_") {
        return Some(ItemQuantityState::with_layout(
            250.0,
            0.0,
            250.0,
            ItemNetSyncLayout::EdibleNoFoodStage,
        ));
    }
    if low.starts_with("smallglassbottle_") {
        return Some(ItemQuantityState::with_layout(
            355.0,
            0.0,
            355.0,
            ItemNetSyncLayout::EdibleNoFoodStage,
        ));
    }
    if low == "winebottle" {
        return Some(ItemQuantityState::with_layout(
            750.0,
            0.0,
            750.0,
            ItemNetSyncLayout::BottleBase,
        ));
    }
    if matches!(low, "marmalade" | "honey") {
        return Some(ItemQuantityState::with_layout(
            500.0,
            0.0,
            500.0,
            ItemNetSyncLayout::EdibleNoFoodStage,
        ));
    }
    if matches!(low, "crackers" | "chips" | "saltysticks") || low.starts_with("zagorky") {
        return Some(ItemQuantityState::with_layout(
            100.0,
            0.0,
            100.0,
            ItemNetSyncLayout::EdibleNoFoodStage,
        ));
    }
    if low.starts_with("sodacan_") {
        return Some(ItemQuantityState::with_layout(
            330.0,
            0.0,
            330.0,
            ItemNetSyncLayout::EdibleNoFoodStage,
        ));
    }
    if low == "rice" {
        return Some(ItemQuantityState::with_layout(
            1000.0,
            0.0,
            1000.0,
            ItemNetSyncLayout::EdibleNoFoodStage,
        ));
    }
    if matches!(
        low,
        "canistergasoline" | "gasolinecanister" | "canisteroil" | "motoroil"
    ) {
        let ml = if low.contains("oil") { 1000.0 } else { 20_000.0 };
        return Some(ItemQuantityState::with_layout(
            ml,
            0.0,
            ml,
            ItemNetSyncLayout::BottleBase,
        ));
    }
    if matches!(low, "waterbottle" | "canteen") {
        return Some(ItemQuantityState::with_layout(
            1000.0,
            0.0,
            1000.0,
            ItemNetSyncLayout::BottleBase,
        ));
    }
    if low == "pot" {
        return Some(ItemQuantityState::with_layout(
            2000.0,
            0.0,
            2000.0,
            ItemNetSyncLayout::BottleBase,
        ));
    }
    // Individual gathered pieces start at one. Larger stacks come from
    // combining, crafting, or an explicit CE quantity.
    let stack_max = match low {
        "woodenstick" | "firewood" | "metalplate" | "stone" => 10.,
        "woodenplank" | "bone" | "smallstone" => 20.,
        "nail" => 99.,
        "burlapstrip" => 10.,
        "netting" => 4.,
        "tomatoseeds" | "pepperseeds" | "pumpkinseeds" | "zucchiniseeds" => 20.,
        _ => 0.,
    };
    if stack_max > 0. {
        return Some(ItemQuantityState::with_layout(
            1.,
            0.,
            stack_max,
            ItemNetSyncLayout::InventoryBase,
        ));
    }
    if low == "bandagedressing" {
        return Some(ItemQuantityState::with_layout(
            4.0,
            0.0,
            4.0,
            ItemNetSyncLayout::InventoryBase,
        ));
    }
    if low == "rag" {
        return Some(ItemQuantityState::with_layout(
            6.0,
            0.0,
            6.0,
            ItemNetSyncLayout::InventoryBase,
        ));
    }
    if low == "disinfectantalcohol" {
        return Some(ItemQuantityState::with_layout(
            200.0,
            0.0,
            200.0,
            ItemNetSyncLayout::InventoryBase,
        ));
    }
    if matches!(low, "disinfectantspray" | "bloodbagfull") {
        return Some(ItemQuantityState::with_layout(
            500.0,
            0.0,
            500.0,
            ItemNetSyncLayout::InventoryBase,
        ));
    }
    if matches!(
        low,
        "charcoaltablets" | "painkillertablets" | "tetracyclineantibiotics"
    ) {
        return Some(ItemQuantityState::with_layout(
            12.0,
            0.0,
            12.0,
            ItemNetSyncLayout::InventoryBase,
        ));
    }
    if low == "vitaminbottle" {
        return Some(ItemQuantityState::with_layout(
            50.0,
            0.0,
            50.0,
            ItemNetSyncLayout::InventoryBase,
        ));
    }
    if low == "purificationtablets" {
        return Some(ItemQuantityState::with_layout(
            10.0,
            0.0,
            10.0,
            ItemNetSyncLayout::InventoryBase,
        ));
    }
    if matches!(
        low,
        "matchbox"
            | "ducttape"
            | "sewingkit"
            | "leathersewingkit"
            | "weaponcleaningkit"
            | "whetstone"
    ) {
        return Some(ItemQuantityState::with_layout(
            100.0,
            0.0,
            100.0,
            ItemNetSyncLayout::InventoryBase,
        ));
    }
    None
}

/// Retail DayZ `1.30.164423` `CfgVehicles` `varQuantity*` & `Edible_Base::HasFoodStage` defaults.
#[inline]
pub fn default_item_quantity_for_classname(classname: &str) -> Option<ItemQuantityState> {
    let trimmed = classname.trim();
    let bytes = trimmed.as_bytes();
    if bytes.is_empty() {
        return None;
    }
    if bytes.len() <= 64 {
        let mut stack = [0u8; 64];
        for (dst, &b) in stack[..bytes.len()].iter_mut().zip(bytes) {
            *dst = b.to_ascii_lowercase();
        }
        // SAFETY: ASCII case folding preserves UTF-8 validity of `trimmed`.
        let low = unsafe { std::str::from_utf8_unchecked(&stack[..bytes.len()]) };
        default_item_quantity_lower(low)
    } else {
        let low = trimmed.to_ascii_lowercase();
        default_item_quantity_lower(&low)
    }
}

/// Multi-client Stage 5 world replication coordinator (`EntityRegistry` + `SpatialGrid` + `ClientBubble`).
#[derive(Debug, Clone)]
pub struct WorldReplicationRuntime {
    server_state: u32,
    bubble_radius: f32,
    registry: EntityRegistry,
    grid: SpatialGrid,
    terrain: Option<TerrainHeightfield>,
    client_slots: Vec<ClientReplicationState>,
    client_index: FxHashMap<u32, usize>,
    clients_order_dirty: bool,
    player_profiles: FxHashMap<NetId, PlayerProfile>,
    building_doors: FxHashMap<NetId, Vec<BuildingDoorState>>,
    item_locations: FxHashMap<NetId, CreateLocation>,
    item_quantities: FxHashMap<NetId, ItemQuantityState>,
    magazine_ammo_sync: FxHashMap<NetId, (u16, i32, f32)>,
    item_wetness: FxHashMap<NetId, f32>,
    sheltered_loot: FxHashSet<NetId>,
    dirty_entities: Vec<(NetId, u32)>,
    dirty_slices: Vec<DirtyEntitySlice>,
    dirty_kinds_mask: u8,
    dirty_lookup: DirtyLookupTable,
    wire_slab: Vec<u8>,
    pending_purge: Vec<NetId>,
    total_tracked_objects: usize,
    child_bfs_scratch: Vec<NetId>,
    child_bfs_visited: FxHashSet<NetId>,
    coord_scratch: WorkerScratch,
    worker_pool: PoolSlot,
    input_timestamp: u32,
    parallel_workers_override: Option<usize>,
    parallel_cutoff: usize,
}

impl Default for WorldReplicationRuntime {
    fn default() -> Self {
        Self::new(MIN_SERVER_STATE_FOR_CREATE, DEFAULT_BUBBLE_RADIUS)
            .expect("default world runtime parameters are valid")
    }
}

impl WorldReplicationRuntime {
    pub fn new(server_state: u32, bubble_radius: f32) -> Result<Self, WorldRuntimeError> {
        let grid = SpatialGrid::new(bubble_radius)?;
        Ok(Self {
            server_state,
            bubble_radius,
            registry: EntityRegistry::new(),
            grid,
            terrain: None,
            client_slots: Vec::new(),
            client_index: FxHashMap::default(),
            clients_order_dirty: false,
            player_profiles: FxHashMap::default(),
            building_doors: FxHashMap::default(),
            item_locations: FxHashMap::default(),
            item_quantities: FxHashMap::default(),
            magazine_ammo_sync: FxHashMap::default(),
            item_wetness: FxHashMap::default(),
            sheltered_loot: FxHashSet::default(),
            dirty_entities: Vec::new(),
            dirty_slices: Vec::new(),
            dirty_kinds_mask: 0,
            dirty_lookup: DirtyLookupTable::default(),
            wire_slab: Vec::new(),
            pending_purge: Vec::new(),
            total_tracked_objects: 0,
            child_bfs_scratch: Vec::new(),
            child_bfs_visited: FxHashSet::default(),
            coord_scratch: WorkerScratch::default(),
            worker_pool: PoolSlot::default(),
            input_timestamp: 1,
            parallel_workers_override: None,
            parallel_cutoff: DEFAULT_PARALLEL_REPLICATION_CUTOFF,
        })
    }

    /// Override the worker thread count used by `tick_replication_parallel*` (`None` = system default).
    /// Any `Some(n)` is clamped to `n.max(1)`.
    pub fn set_parallel_workers(&mut self, workers: Option<usize>) {
        self.parallel_workers_override = workers.map(|n| n.max(1));
    }

    /// Current worker-count override, if any.
    pub fn parallel_workers_override(&self) -> Option<usize> {
        self.parallel_workers_override
    }

    /// Configure the minimum client count required before `tick_replication_parallel*` engages
    /// worker threads (defaults to [`DEFAULT_PARALLEL_REPLICATION_CUTOFF`] = `16`).
    pub fn set_parallel_cutoff(&mut self, min_clients: usize) {
        self.parallel_cutoff = min_clients;
    }

    /// Current minimum client count cutoff for parallel replication.
    pub fn parallel_cutoff(&self) -> usize {
        self.parallel_cutoff
    }

    /// O(1) total tracked object fanout across all active client bubbles (`sum_c known_objects.len()`).
    #[inline]
    pub fn total_tracked_objects(&self) -> usize {
        self.total_tracked_objects
    }

    /// Inspect retained buffer capacities across replication runtime tables for allocation/flatness audits.
    pub fn retained_capacity_stats(&self) -> ReplicationCapacityStats {
        let mut total_client_known_cap = 0usize;
        let mut total_client_dirty_seen_cap = 0usize;
        let mut total_client_deferred_cap = 0usize;
        for client in &self.client_slots {
            total_client_known_cap += client.bubble.known_objects().capacity();
            total_client_dirty_seen_cap += client.seen.capacity();
            total_client_deferred_cap += client.bubble.deferred_capacity();
        }
        ReplicationCapacityStats {
            dirty_wire_slab_cap: self.wire_slab.capacity(),
            dirty_slices_cap: self.dirty_slices.capacity(),
            dirty_entities_cap: self.dirty_entities.capacity(),
            client_slots_cap: self.client_slots.capacity(),
            total_client_known_cap,
            total_client_dirty_seen_cap,
            total_client_deferred_cap,
            registry_slot_cap: self.registry.slot_capacity_len(),
            spatial_grid_cells: self.grid.cell_count(),
            pending_purge_cap: self.pending_purge.capacity(),
        }
    }

    #[inline]
    fn client(&self, dpnid: u32) -> Option<&ClientReplicationState> {
        self.client_index
            .get(&dpnid)
            .and_then(|&idx| self.client_slots.get(idx))
    }

    #[inline]
    fn client_mut(&mut self, dpnid: u32) -> Option<&mut ClientReplicationState> {
        self.client_index
            .get(&dpnid)
            .copied()
            .and_then(|idx| self.client_slots.get_mut(idx))
    }

    #[inline]
    fn mark_dirty_with_flag(&mut self, net_id: NetId, flag: u8) {
        if let Some((slot_idx, true)) = self.registry.mark_dirty_flags(net_id, flag) {
            self.dirty_entities.push((net_id, slot_idx as u32));
        }
    }

    #[inline]
    fn ensure_clients_sorted(&mut self) {
        if self.clients_order_dirty {
            self.client_slots.sort_unstable_by_key(|c| c.dpnid);
            self.client_index.clear();
            for (idx, c) in self.client_slots.iter().enumerate() {
                self.client_index.insert(c.dpnid, idx);
            }
            self.clients_order_dirty = false;
        }
    }

    pub fn with_terrain(mut self, terrain: TerrainHeightfield) -> Self {
        self.terrain = Some(terrain);
        self
    }

    pub fn server_state(&self) -> u32 {
        self.server_state
    }

    pub fn set_server_state(&mut self, state: u32) {
        self.server_state = state;
    }

    pub fn terrain(&self) -> Option<&TerrainHeightfield> {
        self.terrain.as_ref()
    }

    pub fn registry(&self) -> &EntityRegistry {
        &self.registry
    }

    pub fn spatial_grid(&self) -> &SpatialGrid {
        &self.grid
    }

    pub fn client_count(&self) -> usize {
        self.client_slots.len()
    }

    pub fn pending_dirty_count(&self) -> usize {
        self.dirty_entities.len()
    }

    pub fn pending_purge_count(&self) -> usize {
        self.pending_purge.len()
    }

    pub fn player_profile_count(&self) -> usize {
        self.player_profiles.len()
    }

    pub fn max_client_dirty_seen_count(&self) -> usize {
        self.client_slots
            .iter()
            .map(|c| c.seen.len())
            .max()
            .unwrap_or(0)
    }

    /// Purge `Deleted` tombstones from [`EntityRegistry`] once no active [`ClientBubble`] tracks them.
    /// O(pending_purge) via exact per-entity `tracker_count` (zero client scans).
    pub fn purge_unreferenced_deleted(&mut self) -> usize {
        if self.pending_purge.is_empty() {
            return 0;
        }
        let registry = &mut self.registry;
        let mut purged = 0usize;
        self.pending_purge.retain(|&net_id| {
            if registry.tracker_count(net_id) > 0 {
                true
            } else {
                if registry.purge_deleted(net_id).is_some() {
                    purged += 1;
                }
                false
            }
        });
        purged
    }

    fn prepare_dirty_wire_slab(&mut self) -> Result<(), WorldRuntimeError> {
        self.wire_slab.clear();
        self.dirty_slices.clear();
        self.dirty_kinds_mask = 0;
        if self.dirty_entities.is_empty() {
            return Ok(());
        }
        let mut kinds_mask = 0u8;
        for &(net_id, slot_hint) in &self.dirty_entities {
            let Some(slot_idx) = self.registry.resolve_slot(net_id, slot_hint) else {
                continue;
            };
            let Some(obj) = self.registry.get_by_slot(slot_idx) else {
                continue;
            };
            if !obj.is_active() {
                continue;
            }
            let flags = self.registry.hot_meta_at(slot_idx).dirty_flags;
            let health_dirty = (flags & DIRTY_HEALTH) != 0;
            // `DayZCreature` never emits `UpdatePositionVehicle(37)`; skip transform-only dirties immediately.
            if obj.kind == EntityKind::DayZCreature && !health_dirty {
                continue;
            }
            let transform_dirty = (flags & DIRTY_TRANSFORM) != 0 || !health_dirty;

            let mut unreliable_offset = 0usize;
            let mut unreliable_len = 0usize;
            if transform_dirty {
                unreliable_offset = self.wire_slab.len();
                encode_update_for_object_into(obj, &mut self.wire_slab)?;
                unreliable_len = self.wire_slab.len() - unreliable_offset;
            }

            let mut reliable_offset = 0usize;
            let mut reliable_len = 0usize;
            if health_dirty {
                reliable_offset = self.wire_slab.len();
                let profile = if obj.kind == EntityKind::DayZPlayer {
                    self.player_profiles.get(&net_id)
                } else {
                    None
                };
                encode_health_update_into(obj, profile, &mut self.wire_slab)?;
                reliable_len = self.wire_slab.len() - reliable_offset;
            }

            if unreliable_len > 0 || reliable_len > 0 {
                kinds_mask |= entity_kind_bit(obj.kind);
                self.dirty_slices.push(DirtyEntitySlice {
                    net_id,
                    kind: obj.kind,
                    revision: obj.revision,
                    unreliable_offset,
                    unreliable_len,
                    reliable_offset,
                    reliable_len,
                });
            }
        }
        self.dirty_kinds_mask = kinds_mask;
        self.dirty_lookup.rebuild(&self.dirty_slices);
        Ok(())
    }

    #[inline]
    fn finish_replication_tick(&mut self, batches: &[ClientOutboundBatch]) {
        for batch in batches {
            if batch.refreshed {
                self.total_tracked_objects = self
                    .total_tracked_objects
                    .saturating_add(batch.entered.len())
                    .saturating_sub(batch.left.len());
                for &id in &batch.entered {
                    self.registry.inc_tracker(id);
                }
                for &id in &batch.left {
                    self.registry.dec_tracker(id);
                }
            }
        }
        debug_assert_eq!(
            self.total_tracked_objects,
            self.client_slots
                .iter()
                .map(|c| c.bubble.known_objects().len())
                .sum::<usize>()
        );
        for &(net_id, slot_hint) in &self.dirty_entities {
            if let Some(idx) = self.registry.resolve_slot(net_id, slot_hint) {
                self.registry.clear_dirty_flags_at(idx);
            }
        }
        self.dirty_entities.clear();
        self.dirty_slices.clear();
        self.dirty_kinds_mask = 0;
        self.purge_unreferenced_deleted();
    }

    pub fn client_bubble(&self, dpnid: u32) -> Option<&ClientBubble> {
        self.client(dpnid).map(|c| &c.bubble)
    }

    pub fn register_client(&mut self, dpnid: u32) -> Result<(), WorldRuntimeError> {
        if self.client_index.contains_key(&dpnid) {
            return Err(WorldRuntimeError::ClientAlreadyRegistered(dpnid));
        }
        let bubble = ClientBubble::new(dpnid, self.bubble_radius)?;
        let idx = self.client_slots.len();
        if idx > 0 && self.client_slots[idx - 1].dpnid > dpnid {
            self.clients_order_dirty = true;
        }
        self.client_slots.push(ClientReplicationState {
            dpnid,
            bubble,
            player_net_id: None,
            player_object_id: None,
            player_slot_hint: u32::MAX,
            seen: ClientSeenSet::default(),
            replication_ready: true,
        });
        self.client_index.insert(dpnid, idx);
        Ok(())
    }

    /// Gate per-client bubble evaluation & packet emission (e.g., hold at `false` during
    /// `ClientState 8` until the client reaches Stage 7 `ClientState 10`).
    pub fn set_client_replication_ready(&mut self, dpnid: u32, ready: bool) {
        if let Some(client) = self.client_mut(dpnid) {
            client.replication_ready = ready;
        }
    }

    /// Unregister a client and despawn its controlled player entity if present.
    pub fn unregister_client(&mut self, dpnid: u32) -> Result<Option<NetId>, WorldRuntimeError> {
        let removed_net_id = self.despawn_player(dpnid)?.map(|(id, _)| id);
        if let Some(idx) = self.client_index.remove(&dpnid) {
            let removed = self.client_slots.swap_remove(idx);
            if let Some(moved) = self.client_slots.get(idx) {
                self.client_index.insert(moved.dpnid, idx);
                self.clients_order_dirty = true;
            }
            let removed_known = removed.bubble.known_objects();
            self.total_tracked_objects = self
                .total_tracked_objects
                .saturating_sub(removed_known.len());
            for &known_id in removed_known {
                self.registry.dec_tracker(known_id);
            }
        }
        debug_assert_eq!(
            self.total_tracked_objects,
            self.client_slots
                .iter()
                .map(|c| c.bubble.known_objects().len())
                .sum::<usize>()
        );
        if self.client_slots.is_empty() {
            for &(net_id, slot_hint) in &self.dirty_entities {
                if let Some(idx) = self.registry.resolve_slot(net_id, slot_hint) {
                    self.registry.clear_dirty_flags_at(idx);
                }
            }
            self.dirty_entities.clear();
        }
        self.purge_unreferenced_deleted();
        Ok(removed_net_id)
    }

    /// Spawn a non-player world entity (vehicle, item, static object) and index it spatially.
    pub fn spawn_world_object(
        &mut self,
        spec: NetworkObjectSpec,
        now_ms: u64,
    ) -> Result<NetId, WorldRuntimeError> {
        let is_item = spec.kind == EntityKind::Item;
        let default_qty = if is_item {
            default_item_quantity_for_classname(&spec.shape)
        } else {
            None
        };
        let obj = self.registry.create_object(self.server_state, spec, now_ms)?;
        let net_id = obj.net_id;
        let pos = obj.position;
        if let Some(q) = default_qty {
            self.item_quantities.insert(net_id, q);
        }
        self.grid.upsert(net_id, pos)?;
        Ok(net_id)
    }

    /// Spawn a client's `DayZPlayer` entity, bind `SelectPlayer`, and emit initial spawn packets.
    pub fn spawn_player(
        &mut self,
        dpnid: u32,
        req: PlayerSpawnRequest,
        now_ms: u64,
    ) -> Result<SpawnedPlayerResult, WorldRuntimeError> {
        let client = self
            .client(dpnid)
            .ok_or(WorldRuntimeError::ClientNotFound(dpnid))?;
        if client.player_net_id.is_some() {
            return Err(WorldRuntimeError::PlayerAlreadySpawned(dpnid));
        }

        let mut pos = req.position;
        if req.snap_to_terrain
            && let Some(tf) = &self.terrain
        {
            pos[1] = tf.height_at(pos[0], pos[2])?;
        }
        let (sin_y, cos_y) = req.yaw_radians.sin_cos();
        let orientation = [cos_y, 0.0, -sin_y, 0.0, 1.0, 0.0, sin_y, 0.0, cos_y];

        let obj = self.registry.create_object(
            self.server_state,
            NetworkObjectSpec {
                kind: EntityKind::DayZPlayer,
                shape: req.face.clone(),
                position: pos,
                orientation,
                scale: 1.0,
                parent_net_id: None,
                local: true,
                initial_flags: 0,
            },
            now_ms,
        )?;
        let net_id = obj.net_id;
        let object_id = obj.object_id;
        let player_slot_hint = (self.registry.slot_capacity_len().saturating_sub(1)) as u32;
        self.registry.bind_owner(object_id, dpnid)?;
        self.grid.upsert(net_id, pos)?;

        let mut create_player_packet = Vec::with_capacity(288);
        encode_create_dayz_player_into(
            object_id,
            pos,
            orientation,
            &req.face,
            (!req.full_name.is_empty()).then_some(req.full_name.as_str()),
            Some(req.face.as_str()),
            &mut create_player_packet,
        )?;
        let mut select_player_packet = Vec::with_capacity(10);
        write_uleb128_u32(&mut select_player_packet, MSG_SELECT_PLAYER);
        write_uleb128_u64(&mut select_player_packet, object_id);

        self.player_profiles.insert(
            net_id,
            PlayerProfile {
                dpnid,
                full_name: req.full_name,
                face: req.face,
                heading: req.yaw_radians,
                stance: req.stance,
            },
        );
        let client_mut = self
            .client_mut(dpnid)
            .expect("client verified above");
        client_mut.player_net_id = Some(net_id);
        client_mut.player_object_id = Some(object_id);
        client_mut.player_slot_hint = player_slot_hint;
        client_mut.bubble.set_controlled_object(Some(net_id));

        Ok(SpawnedPlayerResult {
            net_id,
            object_id,
            position: pos,
            create_player_packet,
            select_player_packet,
        })
    }

    /// Detach a dead player entity from its controlling client so it remains
    /// in the world as a lootable corpse with all attached/cargo items intact.
    pub fn detach_dead_player_as_corpse(
        &mut self,
        dpnid: u32,
    ) -> Result<Option<NetId>, WorldRuntimeError> {
        let client = self
            .client_mut(dpnid)
            .ok_or(WorldRuntimeError::ClientNotFound(dpnid))?;
        let Some(net_id) = client.player_net_id.take() else {
            return Ok(None);
        };
        let _ = client.player_object_id.take();
        client.player_slot_hint = u32::MAX;
        client.bubble.set_controlled_object(None);
        if let Some(obj) = self.registry.get(net_id) {
            let oid = obj.object_id;
            let _ = self.registry.bind_owner(oid, 0);
        }
        Ok(Some(net_id))
    }

    /// Despawn a client's controlled player entity and emit a `DeleteObject(32)` wire packet.
    pub fn despawn_player(
        &mut self,
        dpnid: u32,
    ) -> Result<Option<(NetId, Vec<u8>)>, WorldRuntimeError> {
        let client = self
            .client_mut(dpnid)
            .ok_or(WorldRuntimeError::ClientNotFound(dpnid))?;
        let Some(net_id) = client.player_net_id.take() else {
            return Ok(None);
        };
        let object_id = client.player_object_id.take().unwrap_or(0);
        client.player_slot_hint = u32::MAX;
        client.bubble.set_controlled_object(None);

        if self.registry.has_any_children() && !self.registry.children_of(net_id).is_empty() {
            let mut descendants = Vec::new();
            let mut queue = std::collections::VecDeque::from([net_id]);
            while let Some(cur) = queue.pop_front() {
                for &child in self.registry.children_of(cur) {
                    descendants.push(child);
                    queue.push_back(child);
                }
            }
            for child_net_id in descendants {
                if !self.player_profiles.is_empty() {
                    self.player_profiles.remove(&child_net_id);
                }
                if !self.building_doors.is_empty() {
                    self.building_doors.remove(&child_net_id);
                }
                if !self.item_locations.is_empty() {
                    self.item_locations.remove(&child_net_id);
                }
                if !self.item_quantities.is_empty() {
                    self.item_quantities.remove(&child_net_id);
                }
                if !self.magazine_ammo_sync.is_empty() {
                    self.magazine_ammo_sync.remove(&child_net_id);
                }
                if !self.item_wetness.is_empty() {
                    self.item_wetness.remove(&child_net_id);
                }
                let _ = self
                    .registry
                    .delete_by_net_id(self.server_state, child_net_id);
                self.grid.remove(child_net_id);
                self.pending_purge.push(child_net_id);
            }
        }

        self.player_profiles.remove(&net_id);
        self.registry.delete_by_net_id(self.server_state, net_id)?;
        self.grid.remove(net_id);
        self.pending_purge.push(net_id);
        let mut pkt = Vec::with_capacity(10);
        write_uleb128_u32(&mut pkt, MSG_DELETE_OBJECT);
        write_uleb128_u64(&mut pkt, object_id);
        Ok(Some((net_id, pkt)))
    }

    /// Remove the current contents of a discarded CE object before deleting its root.
    /// Items already transferred to another parent are outside this tree.
    pub fn despawn_loot_tree(&mut self, root: NetId, removed: &mut Vec<NetId>) {
        let children = self.collect_children_bfs(root, self.registry.active_count());
        for id in children.into_iter().rev().chain([root]) {
            if let Ok(Some(_)) = self.despawn_world_object(id) {
                removed.push(id);
            }
        }
    }

    pub fn item_wetness(&self, id: NetId) -> f32 {
        self.item_wetness.get(&id).copied().unwrap_or_default()
    }

    pub fn set_item_wetness(&mut self, id: NetId, value: f32) {
        if value.is_finite() && self.registry.get(id).is_some_and(|o| o.is_active()) {
            self.item_wetness.insert(id, value.clamp(0.0, 1.0));
        }
    }

    pub(crate) fn shelter_loot(&mut self, id: NetId) {
        self.sheltered_loot.insert(id);
    }

    /// Rain wets exposed objects. Sheltered objects dry at the survival simulation rate.
    pub fn weather_ground_items(&mut self, rain: f32, elapsed_secs: f32) {
        self.weather_ground_items_with_updates(rain, elapsed_secs, |_, _| {});
    }

    /// Report changed values during the weather pass so storage can update only affected items.
    pub fn weather_ground_items_with_updates(
        &mut self,
        rain: f32,
        elapsed_secs: f32,
        mut changed: impl FnMut(NetId, f32),
    ) {
        if !rain.is_finite() || !elapsed_secs.is_finite() || elapsed_secs <= 0.0 {
            return;
        }
        let rain = rain.clamp(0.0, 1.0);
        for (id, wet) in &mut self.item_wetness {
            if let Some(obj) = self.registry.get(*id)
                && obj.is_active()
                && obj.parent_net_id.is_none()
            {
                let rate = if rain > 0.0 && !self.sheltered_loot.contains(id) {
                    rain * 0.025
                } else {
                    -0.004
                };
                let next = (*wet + rate * elapsed_secs).clamp(0.0, 1.0);
                if next != *wet {
                    *wet = next;
                    changed(*id, next);
                }
            }
        }
    }

    /// Despawn a non-player world entity (creature, vehicle, item), removing it from `SpatialGrid`
    /// and scheduling tombstone purge once surviving client bubbles stop tracking it.
    pub fn despawn_world_object(
        &mut self,
        net_id: NetId,
    ) -> Result<Option<Vec<u8>>, WorldRuntimeError> {
        let (object_id, kind, tracker_count) =
            match self.registry.delete_and_inspect(self.server_state, net_id) {
                Ok(v) => v,
                Err(EntityError::NotFound | EntityError::ObjectDeletedOrPending) => {
                    return Ok(None);
                }
                Err(e) => return Err(e.into()),
            };
        if kind == EntityKind::DayZPlayer && !self.player_profiles.is_empty() {
            self.player_profiles.remove(&net_id);
        } else if kind == EntityKind::Building && !self.building_doors.is_empty() {
            self.building_doors.remove(&net_id);
        } else if kind == EntityKind::Item && !self.item_quantities.is_empty() {
            self.item_quantities.remove(&net_id);
        }
        if kind == EntityKind::Item && !self.magazine_ammo_sync.is_empty() {
            self.magazine_ammo_sync.remove(&net_id);
        }
        if !self.item_locations.is_empty() {
            self.item_locations.remove(&net_id);
        }
        if !self.item_wetness.is_empty() {
            self.item_wetness.remove(&net_id);
        }
        if !self.sheltered_loot.is_empty() {
            self.sheltered_loot.remove(&net_id);
        }
        self.grid.remove(net_id);
        if tracker_count == 0 {
            self.registry.purge_deleted(net_id);
        } else {
            self.pending_purge.push(net_id);
        }
        let mut pkt = Vec::with_capacity(10);
        write_uleb128_u32(&mut pkt, MSG_DELETE_OBJECT);
        write_uleb128_u64(&mut pkt, object_id);
        Ok(Some(pkt))
    }

    /// Spawn a static `EntityKind::Building` with initial `doorStates` and return `(net_id, CreateBuilding(98))`.
    pub fn spawn_building(
        &mut self,
        position: [f32; 3],
        orientation: [f32; 9],
        shape: impl Into<String>,
        doors: Vec<BuildingDoorState>,
        now_ms: u64,
    ) -> Result<(NetId, Vec<u8>), WorldRuntimeError> {
        let shape_str = shape.into();
        let obj = self.registry.create_object(
            self.server_state,
            NetworkObjectSpec {
                kind: EntityKind::Building,
                shape: shape_str.clone(),
                position,
                orientation,
                scale: 1.0,
                parent_net_id: None,
                local: false,
                initial_flags: 0,
            },
            now_ms,
        )?;
        let net_id = obj.net_id;
        let object_id = obj.object_id;
        self.grid.upsert(net_id, position)?;
        let pkt = ReplicationMessage::CreateBuilding(CreateBuildingMsg::with_door_states(
            object_id,
            position,
            orientation,
            shape_str,
            &doors,
        ))
        .encode_framed()?;
        self.building_doors.insert(net_id, doors);
        Ok((net_id, pkt))
    }

    /// Register or overwrite an entity's initial `EntityAI::createLocation`.
    pub fn set_item_location(&mut self, net_id: NetId, location: CreateLocation) {
        self.item_locations.insert(net_id, location);
    }

    /// Inspect tracked `EntityAI::createLocation` for an item entity.
    pub fn item_location(&self, net_id: NetId) -> Option<&CreateLocation> {
        self.item_locations.get(&net_id)
    }

    /// Collects all direct and nested active child `NetId`s under `root` in BFS parent-first order.
    pub fn collect_children_bfs(&self, root: NetId, max_items: usize) -> Vec<NetId> {
        let mut out = Vec::new();
        if max_items == 0 || !self.registry.has_any_children() {
            return out;
        }
        let direct = self.registry.children_of(root);
        if direct.is_empty() {
            return out;
        }
        out.reserve(direct.len().min(max_items));
        let mut visited: Option<FxHashSet<NetId>> = None;
        let push_child = |out: &mut Vec<NetId>,
                          visited: &mut Option<FxHashSet<NetId>>,
                          child: NetId| {
            if let Some(set) = visited.as_mut() {
                if set.insert(child) {
                    out.push(child);
                }
            } else if !out.contains(&child) {
                out.push(child);
                if out.len() > 16 {
                    let mut set = FxHashSet::with_capacity_and_hasher(32, Default::default());
                    for &id in out.iter() {
                        set.insert(id);
                    }
                    *visited = Some(set);
                }
            }
        };
        for &child in direct {
            if out.len() >= max_items {
                return out;
            }
            if child != root && self.registry.get(child).is_some_and(NetworkObject::is_active) {
                push_child(&mut out, &mut visited, child);
            }
        }
        if self.registry.parent_count() <= 1 {
            return out;
        }
        let mut head = 0usize;
        while head < out.len() {
            let parent = out[head];
            head += 1;
            for &child in self.registry.children_of(parent) {
                if out.len() >= max_items {
                    return out;
                }
                if child != root && self.registry.get(child).is_some_and(NetworkObject::is_active) {
                    push_child(&mut out, &mut visited, child);
                }
            }
        }
        out
    }

    /// Inspect tracked `m_VarQuantity` state for an item entity.
    pub fn item_quantity(&self, net_id: NetId) -> Option<ItemQuantityState> {
        self.item_quantities.get(&net_id).copied()
    }

    /// Register or override tracked `m_VarQuantity` bounds for an item entity.
    pub fn register_item_quantity(&mut self, net_id: NetId, state: ItemQuantityState) {
        self.item_quantities.insert(net_id, state);
    }

    /// Set an item's `m_VarQuantity` (clamped to `[quantity_min, quantity_max]`), advancing its
    /// revision and returning a framed `UpdateEntityAIIncremental(46)` packet when tracked.
    pub fn set_item_quantity(
        &mut self,
        net_id: NetId,
        quantity: f32,
        now_ms: u64,
    ) -> Result<Option<Vec<u8>>, WorldRuntimeError> {
        let obj = self
            .registry
            .get(net_id)
            .ok_or(WorldRuntimeError::Entity(EntityError::NotFound))?;
        if !obj.is_active() {
            return Err(WorldRuntimeError::Entity(EntityError::ObjectDeletedOrPending));
        }
        let object_id = obj.object_id;
        let Some(q) = self.item_quantities.get_mut(&net_id) else {
            return Ok(None);
        };
        let safe_qty = if quantity.is_finite() {
            quantity.clamp(q.quantity_min, q.quantity_max)
        } else {
            q.quantity_min
        };
        q.quantity = safe_qty;
        let sync_bytes = q.encode_script_sync();
        if let Some(obj_mut) = self.registry.get_mut(net_id) {
            obj_mut.last_update_ms = now_ms;
        }
        self.registry.bump_revision(net_id);
        let pkt = ReplicationMessage::UpdateEntityAiIncremental(
            UpdateEntityAiIncrementalMsg::script_sync(object_id, sync_bytes),
        )
        .encode_framed()?;
        Ok(Some(pkt))
    }

    /// Consume `delta` units from an item's `m_VarQuantity`, returning `(remaining_qty, update_pkt)`.
    pub fn consume_item_quantity(
        &mut self,
        net_id: NetId,
        delta: f32,
        now_ms: u64,
    ) -> Result<(f32, Option<Vec<u8>>), WorldRuntimeError> {
        let Some(cur) = self.item_quantities.get(&net_id).copied() else {
            return Ok((0.0, None));
        };
        let safe_delta = if delta.is_finite() && delta > 0.0 {
            delta
        } else {
            0.0
        };
        let next_qty = (cur.quantity - safe_delta).clamp(cur.quantity_min, cur.quantity_max);
        let pkt = self.set_item_quantity(net_id, next_qty, now_ms)?;
        Ok((next_qty, pkt))
    }

    /// Build a framed `UpdateMagazine(96)` packet carrying the exact cartridge array (bit `18`)
    /// and record the state so newly entered clients receive it immediately after `CreateEntityAI(44)`.
    pub fn set_magazine_ammo_sync(
        &mut self,
        net_id: NetId,
        ammo_count: u16,
        bullet_classname: &str,
        damage: f32,
        now_ms: u64,
    ) -> Result<Vec<u8>, WorldRuntimeError> {
        let obj = self
            .registry
            .get(net_id)
            .ok_or(WorldRuntimeError::Entity(EntityError::NotFound))?;
        if !obj.is_active() {
            return Err(WorldRuntimeError::Entity(EntityError::ObjectDeletedOrPending));
        }
        let object_id = obj.object_id;
        let ammo_type_id = ammo_type_net_id(bullet_classname);
        let safe_dmg = if damage.is_finite() {
            damage.clamp(0.0, 1.0)
        } else {
            0.0
        };
        self.magazine_ammo_sync
            .insert(net_id, (ammo_count, ammo_type_id, safe_dmg));
        if let Some(obj_mut) = self.registry.get_mut(net_id) {
            obj_mut.last_update_ms = now_ms;
        }
        self.registry.bump_revision(net_id);
        self.encode_magazine_ammo_update(object_id, ammo_count, ammo_type_id, safe_dmg)
    }

    pub fn encode_magazine_ammo_update(
        &self,
        object_id: u64,
        ammo_count: u16,
        ammo_type_id: i32,
        damage: f32,
    ) -> Result<Vec<u8>, WorldRuntimeError> {
        let ammo = vec![
            MagazineCartridge {
                ammo_type_id,
                damage,
            };
            usize::from(ammo_count)
        ];
        Ok(ReplicationMessage::UpdateMagazine(UpdateInventoryItemMsg {
            vehicle: UpdateVehicleMsg {
                object_id,
                ..Default::default()
            },
            ammo: Some(ammo),
            ..Default::default()
        })
        .encode_framed()?)
    }

    /// Borrow stored door states for a registered building entity.
    pub fn building_doors(&self, building_net_id: NetId) -> Option<&[BuildingDoorState]> {
        self.building_doors.get(&building_net_id).map(Vec::as_slice)
    }

    /// Update a building door's open/closed state (`1 = open`, `2 = closed`) if unlocked,
    /// returning a framed `UpdateBuilding(99)` packet carrying updated `doorStates`.
    pub fn set_building_door_state(
        &mut self,
        building_net_id: NetId,
        door_idx: usize,
        open: bool,
        now_ms: u64,
    ) -> Result<Vec<u8>, WorldRuntimeError> {
        let obj = self
            .registry
            .get(building_net_id)
            .ok_or(WorldRuntimeError::Entity(EntityError::NotFound))?;
        if !obj.is_active() {
            return Err(WorldRuntimeError::Entity(EntityError::ObjectDeletedOrPending));
        }
        let object_id = obj.object_id;
        let doors = self
            .building_doors
            .get_mut(&building_net_id)
            .ok_or(WorldRuntimeError::Entity(EntityError::NotFound))?;
        let door = doors
            .get_mut(door_idx)
            .ok_or(WorldRuntimeError::Wire(WireError::InvalidCount(door_idx)))?;
        if open && door.locked {
            return Err(WorldRuntimeError::Wire(WireError::UnsupportedFormat(door_idx as u8)));
        }
        door.state = if open {
            DOOR_STATE_OPEN
        } else {
            DOOR_STATE_CLOSED
        };
        let pkt = ReplicationMessage::UpdateBuilding(UpdateBuildingMsg::door_states_update(
            object_id, doors,
        ))
        .encode_framed()?;
        if let Some(obj_mut) = self.registry.get_mut(building_net_id) {
            obj_mut.last_update_ms = now_ms;
        }
        self.registry.bump_revision(building_net_id);
        Ok(pkt)
    }

    /// Move an item between inventory locations (`Ground`, `Hands`, `Cargo`, `Attachment`, `ProxyCargo`),
    /// updating `EntityRegistry` parentage, `SpatialGrid`, and returning an `op = 0` hierarchy packet
    /// matching the entity's DayZ `.423` subclass (`Weapon(91)`, `Magazine(96)`, etc.).
    pub fn move_inventory_item(
        &mut self,
        item_net_id: NetId,
        new_location: CreateLocation,
        now_ms: u64,
    ) -> Result<Vec<u8>, WorldRuntimeError> {
        let (object_id, item_update_id) = {
            let obj = self
                .registry
                .get(item_net_id)
                .ok_or(WorldRuntimeError::Entity(EntityError::NotFound))?;
            (obj.object_id, item_update_msg_id(&obj.shape))
        };

        let (parent_wire_id, hier_pivot, target_pos, target_orient) = match new_location {
            CreateLocation::Ground { position, quat } => {
                (0u64, -1i32, position, Some(matrix3_from_quat(quat)))
            }
            CreateLocation::Attachment {
                parent_net_id,
                slot_id,
            } => {
                let p = self
                    .registry
                    .get_by_object_id(parent_net_id)
                    .ok_or(WorldRuntimeError::Entity(EntityError::NotFound))?;
                (p.object_id, slot_id, p.position, None)
            }
            CreateLocation::Hands { parent_net_id } => {
                let p = self
                    .registry
                    .get_by_object_id(parent_net_id)
                    .ok_or(WorldRuntimeError::Entity(EntityError::NotFound))?;
                (p.object_id, -1, p.position, None)
            }
            CreateLocation::Cargo {
                parent_net_id,
                cargo_idx,
                ..
            }
            | CreateLocation::ProxyCargo {
                parent_net_id,
                cargo_idx,
                ..
            } => {
                let p = self
                    .registry
                    .get_by_object_id(parent_net_id)
                    .ok_or(WorldRuntimeError::Entity(EntityError::NotFound))?;
                (p.object_id, i32::from(cargo_idx), p.position, None)
            }
        };

        let new_parent = if parent_wire_id == 0 {
            None
        } else {
            self.registry
                .get_by_object_id(parent_wire_id)
                .map(|p| p.net_id)
        };
        self.registry.set_parent(item_net_id, new_parent, now_ms)?;
        self.sheltered_loot.remove(&item_net_id);
        self.registry
            .update_transform(item_net_id, target_pos, target_orient, now_ms)?;
        self.grid.upsert(item_net_id, target_pos)?;
        if new_parent.is_none() {
            // Player-created inventory items may have no prior ground weather state.
            self.item_wetness.entry(item_net_id).or_default();
        }
        self.item_locations.insert(item_net_id, new_location);
        self.mark_dirty_with_flag(item_net_id, 0);

        let item = UpdateInventoryItemMsg {
            vehicle: UpdateVehicleMsg {
                object_id,
                entity_hier_parent: Some(parent_wire_id),
                entity_hier_pivot: Some(hier_pivot),
                entity_hier_position_only: Some(false),
                ..Default::default()
            },
            ..Default::default()
        };
        let pkt = match item_update_id {
            MSG_UPDATE_WEAPON => ReplicationMessage::UpdateWeapon(UpdateWeaponMsg {
                item,
                ..Default::default()
            }),
            MSG_UPDATE_MAGAZINE => ReplicationMessage::UpdateMagazine(item),
            MSG_UPDATE_ITEM_TRANSMITTER => ReplicationMessage::UpdateItemTransmitter(item),
            MSG_UPDATE_ITEM_RADIO => ReplicationMessage::UpdateItemRadio(item),
            _ => ReplicationMessage::UpdateInventoryItem(item),
        }
        .encode_framed()?;
        Ok(pkt)
    }

    /// Encode `UpdatePerson(51)` setting `remotePlayer` (`1` for remote observers, `0` for owner).
    pub fn encode_remote_player_flag(
        &self,
        player_net_id: NetId,
        is_remote: bool,
    ) -> Result<Vec<u8>, WorldRuntimeError> {
        let obj = self
            .registry
            .get(player_net_id)
            .ok_or(WorldRuntimeError::Entity(EntityError::NotFound))?;
        Ok(
            ReplicationMessage::UpdatePerson(UpdatePersonMsg::remote_player(
                obj.object_id,
                is_remote,
            ))
            .encode_framed()?,
        )
    }

    /// Update an entity's authoritative transform and re-index it in the spatial grid.
    pub fn update_entity_transform(
        &mut self,
        net_id: NetId,
        position: [f32; 3],
        orientation: Option<[f32; 9]>,
        now_ms: u64,
    ) -> Result<(), WorldRuntimeError> {
        let (kind, slot_idx, newly_queued) = self.registry.update_transform_and_mark_dirty(
            net_id,
            position,
            orientation,
            now_ms,
        )?;
        self.grid.upsert(net_id, position)?;
        // Attached parts and trunk contents follow the vehicle through spatial
        // bubbles. Clients already position these from their parent hierarchy.
        if kind == EntityKind::Vehicle && self.registry.has_any_children() {
            let direct = self.registry.children_of(net_id);
            if !direct.is_empty() {
                self.child_bfs_scratch.clear();
                self.child_bfs_scratch.extend_from_slice(direct);
                if self.registry.parent_count() <= 1 {
                    // Single-parent fast path: zero nested grandchildren, zero HashSet, zero allocs.
                    for i in 0..self.child_bfs_scratch.len() {
                        let child = self.child_bfs_scratch[i];
                        if child != net_id
                            && self.registry.update_active_child_position_finite(
                                child, position, now_ms,
                            )
                        {
                            self.grid.upsert(child, position)?;
                        }
                    }
                } else {
                    // General zero-alloc in-place BFS using `child_bfs_scratch` as queue + visited
                    // (promoting to `child_bfs_visited` only above 16 items so large trunks stay O(N)).
                    let max_items = self.registry.active_count();
                    let mut use_visited_set = false;
                    let mut head = 0usize;
                    let mut updated = 0usize;
                    if self.child_bfs_scratch.len() > 16 {
                        self.child_bfs_visited.clear();
                        for &c in &self.child_bfs_scratch {
                            self.child_bfs_visited.insert(c);
                        }
                        use_visited_set = true;
                    }
                    while head < self.child_bfs_scratch.len() && updated < max_items {
                        let child = self.child_bfs_scratch[head];
                        head += 1;
                        if child == net_id {
                            continue;
                        }
                        if !self
                            .registry
                            .update_active_child_position_finite(child, position, now_ms)
                        {
                            continue;
                        }
                        updated += 1;
                        self.grid.upsert(child, position)?;
                        let grand = self.registry.children_of(child);
                        if !grand.is_empty() {
                            for &gc in grand {
                                if gc == net_id {
                                    continue;
                                }
                                if use_visited_set {
                                    if self.child_bfs_visited.insert(gc) {
                                        self.child_bfs_scratch.push(gc);
                                    }
                                } else if !self.child_bfs_scratch.contains(&gc) {
                                    self.child_bfs_scratch.push(gc);
                                    if self.child_bfs_scratch.len() > 16 {
                                        self.child_bfs_visited.clear();
                                        for &id in &self.child_bfs_scratch {
                                            self.child_bfs_visited.insert(id);
                                        }
                                        use_visited_set = true;
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
        if newly_queued {
            self.dirty_entities.push((net_id, slot_idx as u32));
        }
        Ok(())
    }

    /// Update an entity's health state (`0..=4`) and destruction flag, queuing a reliable delta
    /// (`UpdateDayZCreature(56)` for creatures, `UpdateVehicle(36)` for other entities).
    pub fn set_entity_health(
        &mut self,
        net_id: NetId,
        global_health_level: i32,
        is_destroyed: bool,
        now_ms: u64,
    ) -> Result<(), WorldRuntimeError> {
        let (slot_idx, newly_queued) = self.registry.set_health_and_mark_dirty(
            net_id,
            global_health_level,
            is_destroyed,
            now_ms,
        )?;
        if newly_queued {
            self.dirty_entities.push((net_id, slot_idx as u32));
        }
        Ok(())
    }

    /// Mark an entity destroyed (`global_health_level = 4`, `is_destroyed = true`) and queue a
    /// reliable health/death replication delta for all observing peers.
    pub fn mark_entity_destroyed(
        &mut self,
        net_id: NetId,
        now_ms: u64,
    ) -> Result<(), WorldRuntimeError> {
        self.set_entity_health(net_id, 4, true, now_ms)
    }

    /// Update a client player's state (`heading`, `stance`, `position`, `orientation`).
    pub fn update_player_state(
        &mut self,
        dpnid: u32,
        position: [f32; 3],
        heading: f32,
        stance: i32,
        now_ms: u64,
    ) -> Result<NetId, WorldRuntimeError> {
        let client_idx = *self
            .client_index
            .get(&dpnid)
            .ok_or(WorldRuntimeError::ClientNotFound(dpnid))?;
        let (net_id, slot_hint) = {
            let client = &self.client_slots[client_idx];
            let nid = client
                .player_net_id
                .ok_or(WorldRuntimeError::Entity(EntityError::NotFound))?;
            (nid, client.player_slot_hint)
        };
        if let Some(profile) = self.player_profiles.get_mut(&net_id) {
            profile.heading = heading;
            profile.stance = stance;
        }
        let (sin_y, cos_y) = heading.sin_cos();
        let orientation = [cos_y, 0.0, -sin_y, 0.0, 1.0, 0.0, sin_y, 0.0, cos_y];
        let (_, slot_idx, newly_queued) = self.registry.update_transform_and_mark_dirty_with_hint(
            net_id,
            slot_hint,
            position,
            Some(orientation),
            now_ms,
        )?;
        if slot_idx as u32 != slot_hint {
            self.client_slots[client_idx].player_slot_hint = slot_idx as u32;
        }
        self.grid.upsert(net_id, position)?;
        if newly_queued {
            self.dirty_entities.push((net_id, slot_idx as u32));
        }
        Ok(net_id)
    }

    /// Advance one replication tick into a caller-reused batch buffer (amortized 0 allocations).
    pub fn tick_replication_into(
        &mut self,
        now_secs: f64,
        force_refresh: bool,
        batches: &mut Vec<ClientOutboundBatch>,
    ) -> Result<(), WorldRuntimeError> {
        self.tick_replication_into_core::<false>(now_secs, force_refresh, batches, None)
    }

    /// Opt-in profiled counterpart to [`Self::tick_replication_into`] populating `profile`
    /// (reusing `profile.workers` capacity).
    pub fn tick_replication_into_profiled(
        &mut self,
        now_secs: f64,
        force_refresh: bool,
        batches: &mut Vec<ClientOutboundBatch>,
        profile: &mut ReplicationTickProfile,
    ) -> Result<(), WorldRuntimeError> {
        self.tick_replication_into_core::<true>(now_secs, force_refresh, batches, Some(profile))
    }

    fn tick_replication_into_core<const PROFILE: bool>(
        &mut self,
        now_secs: f64,
        force_refresh: bool,
        batches: &mut Vec<ClientOutboundBatch>,
        mut profile: Option<&mut ReplicationTickProfile>,
    ) -> Result<(), WorldRuntimeError> {
        let (tick_start, main_cpu_start, proc_csw_start, dirty_entity_count, pending_purge_before) =
            if PROFILE {
                (
                    Some(Instant::now()),
                    os_perf::thread_cpu_time_ns(),
                    os_perf::proc_csw(),
                    self.dirty_entities.len(),
                    self.pending_purge.len(),
                )
            } else {
                (None, 0, (0, 0), 0, 0)
            };

        self.ensure_clients_sorted();
        let n_clients = self.client_slots.len();
        self.input_timestamp = self.input_timestamp.wrapping_add(1).max(1);
        let input_ts = self.input_timestamp;

        let prep_start = if PROFILE { Some(Instant::now()) } else { None };
        self.prepare_dirty_wire_slab()?;
        let prepare_dirty_slab_ns = prep_start
            .map(|t| t.elapsed().as_nanos() as u64)
            .unwrap_or(0);

        if batches.len() < n_clients {
            batches.resize_with(n_clients, ClientOutboundBatch::default);
        } else if batches.len() > n_clients {
            batches.truncate(n_clients);
        }

        let registry = &self.registry;
        let grid = &self.grid;
        let player_profiles = &self.player_profiles;
        let building_doors = &self.building_doors;
        let item_locations = &self.item_locations;
        let item_quantities = &self.item_quantities;
        let magazine_ammo_sync = &self.magazine_ammo_sync;
        let dirty_slices = self.dirty_slices.as_slice();
        let dirty_kinds_mask = self.dirty_kinds_mask;
        let dirty_lookup = &self.dirty_lookup;
        let wire_slab = self.wire_slab.as_slice();
        let use_create_cache = n_clients > 1;
        let scratch = &mut self.coord_scratch;
        scratch.create_cache.begin_tick();

        let (chunk_start, chunk_cpu_start, chunk_csw_start) = if PROFILE {
            (
                Some(Instant::now()),
                os_perf::thread_cpu_time_ns(),
                os_perf::thread_csw(),
            )
        } else {
            (None, 0, (0, 0))
        };
        let mut worker_prof = ReplicationWorkerProfile::default();

        for (client, batch) in self.client_slots.iter_mut().zip(batches.iter_mut()) {
            let flushed = process_single_client_into(
                client,
                now_secs,
                force_refresh,
                input_ts,
                use_create_cache,
                registry,
                grid,
                player_profiles,
                building_doors,
                item_locations,
                item_quantities,
                magazine_ammo_sync,
                dirty_slices,
                dirty_kinds_mask,
                dirty_lookup,
                wire_slab,
                batch,
                scratch,
            )?;
            if PROFILE {
                accumulate_worker_batch(&mut worker_prof, batch, flushed);
            }
        }

        if PROFILE {
            let wall_ns = chunk_start
                .map(|t| t.elapsed().as_nanos() as u64)
                .unwrap_or(0);
            let cpu_ns = os_perf::thread_cpu_time_ns().saturating_sub(chunk_cpu_start);
            let (vol1, invol1) = os_perf::thread_csw();
            worker_prof.worker_index = 0;
            worker_prof.launch_delay_ns = 0;
            worker_prof.wall_ns = wall_ns;
            worker_prof.thread_cpu_ns = cpu_ns;
            worker_prof.sched_wait_ns = wall_ns.saturating_sub(cpu_ns);
            worker_prof.vol_csw = vol1.saturating_sub(chunk_csw_start.0);
            worker_prof.invol_csw = invol1.saturating_sub(chunk_csw_start.1);
        }

        let finish_start = if PROFILE { Some(Instant::now()) } else { None };
        let dirty_slice_count = self.dirty_slices.len();
        let wire_slab_bytes = self.wire_slab.len();
        self.finish_replication_tick(batches);
        let finish_tick_ns = finish_start
            .map(|t| t.elapsed().as_nanos() as u64)
            .unwrap_or(0);

        if PROFILE
            && let Some(p) = profile.as_deref_mut()
        {
            let total_wall_ns = tick_start
                .map(|t| t.elapsed().as_nanos() as u64)
                .unwrap_or(0);
            let main_thread_cpu_ns = os_perf::thread_cpu_time_ns().saturating_sub(main_cpu_start);
            let (pvol1, pinvol1) = os_perf::proc_csw();
            p.used_parallel = false;
            p.worker_count = 1;
            p.client_count = n_clients;
            p.dirty_entity_count = dirty_entity_count;
            p.dirty_slice_count = dirty_slice_count;
            p.wire_slab_bytes = wire_slab_bytes;
            p.pending_purge_before = pending_purge_before;
            p.pending_purge_after = self.pending_purge.len();
            p.prepare_dirty_slab_ns = prepare_dirty_slab_ns;
            p.worker_launch_ns = 0;
            p.worker_join_ns = 0;
            p.merge_ns = 0;
            p.finish_tick_ns = finish_tick_ns;
            p.total_wall_ns = total_wall_ns;
            p.main_thread_cpu_ns = main_thread_cpu_ns;
            p.proc_vol_csw = pvol1.saturating_sub(proc_csw_start.0);
            p.proc_invol_csw = pinvol1.saturating_sub(proc_csw_start.1);
            p.slowest_chunk_wall_ns = worker_prof.wall_ns;
            p.slowest_chunk_cpu_ns = worker_prof.thread_cpu_ns;
            p.workers.clear();
            p.workers.push(worker_prof);
        }
        Ok(())
    }

    /// Advance one replication tick across all registered clients, evaluating each client's
    /// `NetworkBubble`, flushing up to `1/5` deferred `BubbleEnter` creations, emitting
    /// `BubbleLeave` `DeleteObject(32)` packets, and emitting delta updates for dirty entities.
    pub fn tick_replication(
        &mut self,
        now_secs: f64,
        force_refresh: bool,
    ) -> Result<Vec<ClientOutboundBatch>, WorldRuntimeError> {
        let mut batches = Vec::with_capacity(self.client_slots.len());
        self.tick_replication_into(now_secs, force_refresh, &mut batches)?;
        Ok(batches)
    }

    /// Multi-core counterpart to [`Self::tick_replication_into`] reusing caller-provided `batches`.
    pub fn tick_replication_parallel_into(
        &mut self,
        now_secs: f64,
        force_refresh: bool,
        batches: &mut Vec<ClientOutboundBatch>,
    ) -> Result<(), WorldRuntimeError> {
        self.tick_replication_parallel_into_core::<false>(now_secs, force_refresh, batches, None)
    }

    /// Opt-in profiled counterpart to [`Self::tick_replication_parallel_into`] populating `profile`
    /// (reusing `profile.workers` capacity).
    pub fn tick_replication_parallel_into_profiled(
        &mut self,
        now_secs: f64,
        force_refresh: bool,
        batches: &mut Vec<ClientOutboundBatch>,
        profile: &mut ReplicationTickProfile,
    ) -> Result<(), WorldRuntimeError> {
        self.tick_replication_parallel_into_core::<true>(
            now_secs,
            force_refresh,
            batches,
            Some(profile),
        )
    }

    fn tick_replication_parallel_into_core<const PROFILE: bool>(
        &mut self,
        now_secs: f64,
        force_refresh: bool,
        batches: &mut Vec<ClientOutboundBatch>,
        mut profile: Option<&mut ReplicationTickProfile>,
    ) -> Result<(), WorldRuntimeError> {
        let n_clients = self.client_slots.len();
        if n_clients < self.parallel_cutoff {
            return self.tick_replication_into_core::<PROFILE>(
                now_secs,
                force_refresh,
                batches,
                profile,
            );
        }
        // In default auto mode (`parallel_workers_override == None` and default cutoff), gate worker
        // wakeups on actual tracked fanout so sparse ticks stay 100% zero-CSW sequential while dense
        // 240p overlap engages the persistent pool automatically. Explicit worker/cutoff overrides
        // always honor `n_clients >= parallel_cutoff` strictly.
        let explicit_parallel_cfg = self.parallel_workers_override.is_some()
            || self.parallel_cutoff != DEFAULT_PARALLEL_REPLICATION_CUTOFF;
        if !explicit_parallel_cfg {
            let auto_work_enough = self.total_tracked_objects
                >= DEFAULT_PARALLEL_AUTO_TRACKED_THRESHOLD
                || (force_refresh && n_clients >= DEFAULT_PARALLEL_AUTO_FORCE_REFRESH_CLIENTS)
                || (self.total_tracked_objects == 0
                    && n_clients >= DEFAULT_PARALLEL_AUTO_INITIAL_BURST_CLIENTS);
            if !auto_work_enough {
                return self.tick_replication_into_core::<PROFILE>(
                    now_secs,
                    force_refresh,
                    batches,
                    profile,
                );
            }
        }
        let workers = match self.parallel_workers_override {
            Some(n) => n.max(1),
            None => cached_available_parallelism(),
        }
        .min(n_clients);
        if workers <= 1 {
            return self.tick_replication_into_core::<PROFILE>(
                now_secs,
                force_refresh,
                batches,
                profile,
            );
        }

        let (tick_start, main_cpu_start, proc_csw_start, dirty_entity_count, pending_purge_before) =
            if PROFILE {
                (
                    Some(Instant::now()),
                    os_perf::thread_cpu_time_ns(),
                    os_perf::proc_csw(),
                    self.dirty_entities.len(),
                    self.pending_purge.len(),
                )
            } else {
                (None, 0, (0, 0), 0, 0)
            };

        self.ensure_clients_sorted();
        self.input_timestamp = self.input_timestamp.wrapping_add(1).max(1);
        let input_ts = self.input_timestamp;

        let prep_start = if PROFILE { Some(Instant::now()) } else { None };
        self.prepare_dirty_wire_slab()?;
        let prepare_dirty_slab_ns = prep_start
            .map(|t| t.elapsed().as_nanos() as u64)
            .unwrap_or(0);

        if batches.len() < n_clients {
            batches.resize_with(n_clients, ClientOutboundBatch::default);
        } else if batches.len() > n_clients {
            batches.truncate(n_clients);
        }

        let active_helpers = workers - 1;
        let tile_size = (n_clients / (workers * 4)).clamp(1, 8);
        let pool = self.worker_pool.ensure_helpers(active_helpers);
        let next_client_ptr: *const AtomicUsize = &pool.shared.next_client;

        let mut worker_profiles_storage: Vec<ReplicationWorkerProfile> = if PROFILE {
            if let Some(p) = profile.as_deref_mut() {
                p.workers.clear();
                p.workers.resize(workers, ReplicationWorkerProfile::default());
                std::mem::take(&mut p.workers)
            } else {
                vec![ReplicationWorkerProfile::default(); workers]
            }
        } else {
            Vec::new()
        };
        let worker_profiles_ptr = if PROFILE {
            worker_profiles_storage.as_mut_ptr()
        } else {
            std::ptr::null_mut()
        };
        let dispatch_ts = if PROFILE { Some(Instant::now()) } else { None };

        struct ParallelJobCtx<'a> {
            next_client: *const AtomicUsize,
            n_clients: usize,
            tile_size: usize,
            now_secs: f64,
            force_refresh: bool,
            input_ts: u32,
            clients_ptr: *mut ClientReplicationState,
            batches_ptr: *mut ClientOutboundBatch,
            registry: &'a EntityRegistry,
            grid: &'a SpatialGrid,
            player_profiles: &'a FxHashMap<NetId, PlayerProfile>,
            building_doors: &'a FxHashMap<NetId, Vec<BuildingDoorState>>,
            item_locations: &'a FxHashMap<NetId, CreateLocation>,
            item_quantities: &'a FxHashMap<NetId, ItemQuantityState>,
            magazine_ammo_sync: &'a FxHashMap<NetId, (u16, i32, f32)>,
            dirty_slices: &'a [DirtyEntitySlice],
            dirty_kinds_mask: u8,
            dirty_lookup: &'a DirtyLookupTable,
            wire_slab: &'a [u8],
            has_err: AtomicBool,
            first_err: Mutex<Option<WorldRuntimeError>>,
            dispatch_ts: Option<Instant>,
            worker_profiles_ptr: *mut ReplicationWorkerProfile,
        }

        unsafe fn run_worker_tiles<const PROFILE: bool>(
            raw_ctx: *const (),
            worker_index: usize,
            scratch: &mut WorkerScratch,
        ) {
            let ctx = unsafe { &*(raw_ctx as *const ParallelJobCtx<'_>) };
            let (w_start, launch_delay_ns, w_cpu0, w_csw0) = if PROFILE {
                let now = Instant::now();
                let delay = if worker_index == 0 {
                    0
                } else {
                    ctx.dispatch_ts
                        .map(|t| now.saturating_duration_since(t).as_nanos() as u64)
                        .unwrap_or(0)
                };
                (
                    Some(now),
                    delay,
                    os_perf::thread_cpu_time_ns(),
                    os_perf::thread_csw(),
                )
            } else {
                (None, 0, 0, (0, 0))
            };

            scratch.create_cache.begin_tick();
            let mut w_prof = ReplicationWorkerProfile::default();
            let next_client = unsafe { &*ctx.next_client };
            loop {
                if ctx.has_err.load(Ordering::Relaxed) {
                    break;
                }
                let start = next_client.fetch_add(ctx.tile_size, Ordering::Relaxed);
                if start >= ctx.n_clients {
                    break;
                }
                let end = (start + ctx.tile_size).min(ctx.n_clients);
                for idx in start..end {
                    // SAFETY: Atomic `fetch_add` assigns each `idx` in `0..n_clients` to at most one worker.
                    let client = unsafe { &mut *ctx.clients_ptr.add(idx) };
                    let batch = unsafe { &mut *ctx.batches_ptr.add(idx) };
                    match process_single_client_into(
                        client,
                        ctx.now_secs,
                        ctx.force_refresh,
                        ctx.input_ts,
                        true,
                        ctx.registry,
                        ctx.grid,
                        ctx.player_profiles,
                        ctx.building_doors,
                        ctx.item_locations,
                        ctx.item_quantities,
                        ctx.magazine_ammo_sync,
                        ctx.dirty_slices,
                        ctx.dirty_kinds_mask,
                        ctx.dirty_lookup,
                        ctx.wire_slab,
                        batch,
                        scratch,
                    ) {
                        Ok(flushed) => {
                            if PROFILE {
                                accumulate_worker_batch(&mut w_prof, batch, flushed);
                            }
                        }
                        Err(e) => {
                            ctx.has_err.store(true, Ordering::Relaxed);
                            let mut err_slot = ctx.first_err.lock().unwrap();
                            if err_slot.is_none() {
                                *err_slot = Some(e);
                            }
                            break;
                        }
                    }
                }
            }

            if PROFILE && !ctx.worker_profiles_ptr.is_null() {
                let wall_ns = w_start
                    .map(|t| t.elapsed().as_nanos() as u64)
                    .unwrap_or(0);
                let cpu_ns = os_perf::thread_cpu_time_ns().saturating_sub(w_cpu0);
                let (vol1, invol1) = os_perf::thread_csw();
                w_prof.worker_index = worker_index;
                w_prof.launch_delay_ns = launch_delay_ns;
                w_prof.wall_ns = wall_ns;
                w_prof.thread_cpu_ns = cpu_ns;
                w_prof.sched_wait_ns = wall_ns.saturating_sub(cpu_ns);
                w_prof.vol_csw = vol1.saturating_sub(w_csw0.0);
                w_prof.invol_csw = invol1.saturating_sub(w_csw0.1);
                // SAFETY: Each worker owns its exclusive slot `worker_index` in `0..workers`.
                unsafe {
                    *ctx.worker_profiles_ptr.add(worker_index) = w_prof;
                }
            }
        }

        let ctx = ParallelJobCtx {
            next_client: next_client_ptr,
            n_clients,
            tile_size,
            now_secs,
            force_refresh,
            input_ts,
            clients_ptr: self.client_slots.as_mut_ptr(),
            batches_ptr: batches.as_mut_ptr(),
            registry: &self.registry,
            grid: &self.grid,
            player_profiles: &self.player_profiles,
            building_doors: &self.building_doors,
            item_locations: &self.item_locations,
            item_quantities: &self.item_quantities,
            magazine_ammo_sync: &self.magazine_ammo_sync,
            dirty_slices: self.dirty_slices.as_slice(),
            dirty_kinds_mask: self.dirty_kinds_mask,
            dirty_lookup: &self.dirty_lookup,
            wire_slab: self.wire_slab.as_slice(),
            has_err: AtomicBool::new(false),
            first_err: Mutex::new(None),
            dispatch_ts,
            worker_profiles_ptr,
        };

        let (worker_launch_ns, worker_join_ns) = unsafe {
            pool.dispatch_sync::<PROFILE>(
                active_helpers,
                run_worker_tiles::<PROFILE>,
                (&ctx as *const ParallelJobCtx<'_>).cast(),
                &mut self.coord_scratch,
            )
        };

        if let Some(err) = ctx.first_err.into_inner().unwrap() {
            if PROFILE
                && let Some(p) = profile.as_deref_mut()
            {
                p.workers = worker_profiles_storage;
            }
            return Err(err);
        }

        let finish_start = if PROFILE { Some(Instant::now()) } else { None };
        let dirty_slice_count = self.dirty_slices.len();
        let wire_slab_bytes = self.wire_slab.len();
        self.finish_replication_tick(batches);
        let finish_tick_ns = finish_start
            .map(|t| t.elapsed().as_nanos() as u64)
            .unwrap_or(0);

        if PROFILE
            && let Some(p) = profile.as_deref_mut()
        {
            let mut slowest_chunk_wall_ns = 0u64;
            let mut slowest_chunk_cpu_ns = 0u64;
            for w_prof in &worker_profiles_storage {
                if w_prof.wall_ns > slowest_chunk_wall_ns {
                    slowest_chunk_wall_ns = w_prof.wall_ns;
                }
                if w_prof.thread_cpu_ns > slowest_chunk_cpu_ns {
                    slowest_chunk_cpu_ns = w_prof.thread_cpu_ns;
                }
            }
            let total_wall_ns = tick_start
                .map(|t| t.elapsed().as_nanos() as u64)
                .unwrap_or(0);
            let main_thread_cpu_ns = os_perf::thread_cpu_time_ns().saturating_sub(main_cpu_start);
            let (pvol1, pinvol1) = os_perf::proc_csw();
            p.used_parallel = true;
            p.worker_count = worker_profiles_storage.len();
            p.client_count = n_clients;
            p.dirty_entity_count = dirty_entity_count;
            p.dirty_slice_count = dirty_slice_count;
            p.wire_slab_bytes = wire_slab_bytes;
            p.pending_purge_before = pending_purge_before;
            p.pending_purge_after = self.pending_purge.len();
            p.prepare_dirty_slab_ns = prepare_dirty_slab_ns;
            p.worker_launch_ns = worker_launch_ns;
            p.worker_join_ns = worker_join_ns;
            p.merge_ns = 0;
            p.finish_tick_ns = finish_tick_ns;
            p.total_wall_ns = total_wall_ns;
            p.main_thread_cpu_ns = main_thread_cpu_ns;
            p.proc_vol_csw = pvol1.saturating_sub(proc_csw_start.0);
            p.proc_invol_csw = pinvol1.saturating_sub(proc_csw_start.1);
            p.slowest_chunk_wall_ns = slowest_chunk_wall_ns;
            p.slowest_chunk_cpu_ns = slowest_chunk_cpu_ns;
            p.workers = worker_profiles_storage;
        }
        Ok(())
    }

    /// Multi-core counterpart to [`Self::tick_replication`] using a persistent bounded worker pool
    /// when `client_count >= parallel_cutoff` (default `16`) and auto work-gating thresholds are met
    /// (or always above `parallel_cutoff` when explicit worker/cutoff overrides are set). Produces
    /// byte-for-byte identical `dpnid`-sorted [`ClientOutboundBatch`] output to sequential
    /// [`Self::tick_replication`].
    pub fn tick_replication_parallel(
        &mut self,
        now_secs: f64,
        force_refresh: bool,
    ) -> Result<Vec<ClientOutboundBatch>, WorldRuntimeError> {
        let mut batches = Vec::with_capacity(self.client_slots.len());
        self.tick_replication_parallel_into(now_secs, force_refresh, &mut batches)?;
        Ok(batches)
    }
}

#[inline]
fn accumulate_worker_batch(
    wp: &mut ReplicationWorkerProfile,
    batch: &ClientOutboundBatch,
    flushed_creates: usize,
) {
    wp.client_count += 1;
    if batch.refreshed {
        wp.refreshes += 1;
    }
    wp.entered_count += batch.entered.len();
    wp.left_count += batch.left.len();
    wp.flushed_creates += flushed_creates;
    wp.reliable_packets += batch.reliable_packets.len();
    wp.unreliable_packets += batch.unreliable_packets.len();
    for pkt in &batch.reliable_packets {
        wp.bytes_emitted += pkt.len();
    }
    for pkt in &batch.unreliable_packets {
        wp.bytes_emitted += pkt.len();
    }
}

#[allow(clippy::too_many_arguments)]
fn process_single_client_into(
    client: &mut ClientReplicationState,
    now_secs: f64,
    force_refresh: bool,
    input_ts: u32,
    use_create_cache: bool,
    registry: &EntityRegistry,
    grid: &SpatialGrid,
    player_profiles: &FxHashMap<NetId, PlayerProfile>,
    building_doors: &FxHashMap<NetId, Vec<BuildingDoorState>>,
    item_locations: &FxHashMap<NetId, CreateLocation>,
    item_quantities: &FxHashMap<NetId, ItemQuantityState>,
    magazine_ammo_sync: &FxHashMap<NetId, (u16, i32, f32)>,
    dirty_slices: &[DirtyEntitySlice],
    dirty_kinds_mask: u8,
    dirty_lookup: &DirtyLookupTable,
    wire_slab: &[u8],
    batch: &mut ClientOutboundBatch,
    scratch: &mut WorkerScratch,
) -> Result<usize, WorldRuntimeError> {
    batch.dpnid = client.dpnid;
    if !client.replication_ready {
        batch.refreshed = false;
        batch.entered.clear();
        batch.left.clear();
        PacketSink::new(&mut batch.reliable_packets, &mut scratch.reliable_pkt_pool).finish();
        PacketSink::new(
            &mut batch.unreliable_packets,
            &mut scratch.unreliable_pkt_pool,
        )
        .finish();
        return Ok(0);
    }

    let center = if let Some(pid) = client.player_net_id {
        if let Some(idx) = registry.resolve_slot(pid, client.player_slot_hint) {
            if idx as u32 != client.player_slot_hint {
                client.player_slot_hint = idx as u32;
            }
            registry
                .get_by_slot(idx)
                .map_or_else(|| client.bubble.center(), |obj| obj.position)
        } else {
            client.bubble.center()
        }
    } else {
        client.bubble.center()
    };

    batch.refreshed = client.bubble.tick_sync_with_scratch_into(
        center,
        now_secs,
        registry,
        Some(grid),
        force_refresh,
        true,
        &mut batch.entered,
        &mut batch.left,
        &mut scratch.deferred_flushed,
        &mut scratch.bubble_refresh,
    )?;

    let mut flushed_creates = 0usize;
    let mut reliable =
        PacketSink::new(&mut batch.reliable_packets, &mut scratch.reliable_pkt_pool);
    let mut unreliable = PacketSink::new(
        &mut batch.unreliable_packets,
        &mut scratch.unreliable_pkt_pool,
    );

    if !scratch.deferred_flushed.is_empty() {
        reliable.reserve_total(scratch.deferred_flushed.len());
        let own_net_id = client.player_net_id;
        if use_create_cache {
            for item in &scratch.deferred_flushed {
                if Some(item.net_id) == own_net_id {
                    continue;
                }
                if let Some(entry) = scratch.create_cache.get(item.net_id.raw()) {
                    if entry.create_len > 0 {
                        let slab = scratch.create_cache.slab.as_slice();
                        let c0 = entry.create_off as usize;
                        reliable.push_slice(&slab[c0..c0 + entry.create_len as usize]);
                        if entry.extra_len > 0 {
                            let e0 = entry.extra_off as usize;
                            reliable.push_slice(&slab[e0..e0 + entry.extra_len as usize]);
                        }
                        if entry.extra2_len > 0 {
                            let e2 = entry.extra2_off as usize;
                            reliable.push_slice(&slab[e2..e2 + entry.extra2_len as usize]);
                        }
                        client.seen.insert(entry.kind, item.net_id, entry.revision);
                        flushed_creates += 1;
                    }
                    continue;
                }
                let Some(obj) = registry.get(item.net_id).filter(|o| o.is_active()) else {
                    scratch.create_cache.insert(CreateCacheSlot {
                        net_id_raw: item.net_id.raw(),
                        create_len: 0,
                        ..Default::default()
                    });
                    continue;
                };
                let parent_object_id = obj
                    .parent_net_id
                    .and_then(|pid| registry.get(pid))
                    .map(|p| p.object_id);
                let create_off = scratch.create_cache.slab.len();
                encode_create_for_object_into(
                    obj,
                    parent_object_id,
                    if obj.kind == EntityKind::DayZPlayer {
                        player_profiles.get(&obj.net_id)
                    } else {
                        None
                    },
                    if obj.kind == EntityKind::Building && !building_doors.is_empty() {
                        building_doors.get(&obj.net_id).map(Vec::as_slice)
                    } else {
                        None
                    },
                    if !item_locations.is_empty() {
                        item_locations.get(&obj.net_id)
                    } else {
                        None
                    },
                    if obj.kind == EntityKind::Item && !item_quantities.is_empty() {
                        item_quantities.get(&obj.net_id)
                    } else {
                        None
                    },
                    input_ts,
                    &mut scratch.create_cache.slab,
                )?;
                let create_len = scratch.create_cache.slab.len() - create_off;
                let extra_off = scratch.create_cache.slab.len();
                // Health dirtied before a peer entered the bubble would otherwise be lost.
                if obj.kind == EntityKind::Item
                    && (obj.global_health_level != 0 || obj.is_destroyed)
                {
                    encode_health_update_into(obj, None, &mut scratch.create_cache.slab)?;
                }
                if obj.kind == EntityKind::DayZCreature {
                    encode_creature_health_and_lod0_into(
                        obj.object_id,
                        obj.is_destroyed,
                        obj.global_health_level,
                        &mut scratch.create_cache.slab,
                    )?;
                }
                let extra_len = scratch.create_cache.slab.len() - extra_off;
                let extra2_off = scratch.create_cache.slab.len();
                if obj.kind == EntityKind::Item
                    && !magazine_ammo_sync.is_empty()
                    && let Some(&(cnt, ammo_type_id, dmg)) = magazine_ammo_sync.get(&obj.net_id)
                {
                    encode_magazine_ammo_update_into(
                        obj.object_id,
                        cnt,
                        ammo_type_id,
                        dmg,
                        &mut scratch.create_cache.slab,
                    )?;
                }
                let extra2_len = scratch.create_cache.slab.len() - extra2_off;
                scratch.create_cache.insert(CreateCacheSlot {
                    net_id_raw: obj.net_id.raw(),
                    revision: obj.revision,
                    epoch: 0,
                    create_off: create_off as u32,
                    create_len: create_len as u32,
                    extra_off: extra_off as u32,
                    extra_len: extra_len as u32,
                    extra2_off: extra2_off as u32,
                    extra2_len: extra2_len as u32,
                    kind: obj.kind,
                });
                let slab = scratch.create_cache.slab.as_slice();
                reliable.push_slice(&slab[create_off..create_off + create_len]);
                if extra_len > 0 {
                    reliable.push_slice(&slab[extra_off..extra_off + extra_len]);
                }
                if extra2_len > 0 {
                    reliable.push_slice(&slab[extra2_off..extra2_off + extra2_len]);
                }
                client.seen.insert(obj.kind, obj.net_id, obj.revision);
                flushed_creates += 1;
            }
        } else {
            for item in &scratch.deferred_flushed {
                if Some(item.net_id) == own_net_id {
                    continue;
                }
                if let Some(obj) = registry.get(item.net_id)
                    && obj.is_active()
                {
                    let parent_object_id = obj
                        .parent_net_id
                        .and_then(|pid| registry.get(pid))
                        .map(|p| p.object_id);
                    let create_buf = reliable.next_buf(if obj.kind == EntityKind::DayZPlayer {
                        288
                    } else {
                        128
                    });
                    encode_create_for_object_into(
                        obj,
                        parent_object_id,
                        if obj.kind == EntityKind::DayZPlayer {
                            player_profiles.get(&obj.net_id)
                        } else {
                            None
                        },
                        if obj.kind == EntityKind::Building && !building_doors.is_empty() {
                            building_doors.get(&obj.net_id).map(Vec::as_slice)
                        } else {
                            None
                        },
                        if !item_locations.is_empty() {
                            item_locations.get(&obj.net_id)
                        } else {
                            None
                        },
                        if obj.kind == EntityKind::Item && !item_quantities.is_empty() {
                            item_quantities.get(&obj.net_id)
                        } else {
                            None
                        },
                        input_ts,
                        create_buf,
                    )?;
                    // Health dirtied before a peer entered the bubble would otherwise be lost.
                    if obj.kind == EntityKind::Item
                        && (obj.global_health_level != 0 || obj.is_destroyed)
                    {
                        let health_buf = reliable.next_buf(24);
                        encode_health_update_into(obj, None, health_buf)?;
                    }
                    if obj.kind == EntityKind::Item
                        && !magazine_ammo_sync.is_empty()
                        && let Some(&(cnt, ammo_type_id, dmg)) = magazine_ammo_sync.get(&obj.net_id)
                    {
                        let mag_buf = reliable.next_buf(32 + usize::from(cnt) * 10);
                        encode_magazine_ammo_update_into(
                            obj.object_id,
                            cnt,
                            ammo_type_id,
                            dmg,
                            mag_buf,
                        )?;
                    }
                    if obj.kind == EntityKind::DayZCreature {
                        let lod_buf = reliable.next_buf(24);
                        encode_creature_health_and_lod0_into(
                            obj.object_id,
                            obj.is_destroyed,
                            obj.global_health_level,
                            lod_buf,
                        )?;
                    }
                    client.seen.insert(obj.kind, obj.net_id, obj.revision);
                    flushed_creates += 1;
                }
            }
        }
    }

    if !batch.left.is_empty() {
        for &left_id in &batch.left {
            // A deferred Create may have been cancelled by this refresh. Only
            // delete objects whose Create actually left the deferred queue.
            if let Some(obj) = registry.get(left_id) {
                if client.seen.remove_with_kind(obj.kind, left_id) {
                    let del_buf = reliable.next_buf(10);
                    write_uleb128_u32(del_buf, MSG_DELETE_OBJECT);
                    write_uleb128_u64(del_buf, obj.object_id);
                }
            } else {
                let _ = client.seen.remove_any_kind(left_id);
            }
        }
    }

    // Note: any entity created in `deferred_flushed` above already inserted `obj.revision == slice.revision`
    // into `client.seen`, so `*prev_rev >= slice.revision` suppresses redundant same-tick deltas in O(1).
    let active_dirty_mask = dirty_kinds_mask & client.seen.active_kinds_mask;
    if active_dirty_mask != 0 && !dirty_slices.is_empty() {
        let own_net_id = client.player_net_id;
        let relevant_seen = client.seen.relevant_len(active_dirty_mask);

        if relevant_seen.saturating_mul(2) < dirty_slices.len() {
            // Sparse visibility fast path (e.g. 120p 20m bubble): scan ONLY buckets whose kind is
            // dirty this tick (skipping all static ground items on player-only dirty ticks!),
            // probe L1 dirty lookup table, and sort matching slice indices to preserve exact order.
            let mut stack_hits = [0u32; 64];
            let mut stack_len = 0usize;
            let mut unrel_hits = 0usize;
            let mut rel_hits = 0usize;
            scratch.matched_slices.clear();

            let mut mask = active_dirty_mask;
            while mask != 0 {
                let kind_idx = mask.trailing_zeros() as usize;
                mask &= mask - 1;
                match client.seen.bucket_mut(kind_idx) {
                    KindSeenBucket::Small(entries) => {
                        for (net_id_ref, prev_rev) in entries.iter_mut() {
                            let net_id = *net_id_ref;
                            if Some(net_id) == own_net_id {
                                continue;
                            }
                            let Some(slice_idx) = dirty_lookup.get(net_id.raw()) else {
                                continue;
                            };
                            let slice = &dirty_slices[slice_idx];
                            if *prev_rev >= slice.revision {
                                continue;
                            }
                            *prev_rev = slice.revision;
                            unrel_hits += usize::from(slice.unreliable_len > 0);
                            rel_hits += usize::from(slice.reliable_len > 0);
                            if stack_len < 64 {
                                stack_hits[stack_len] = slice_idx as u32;
                                stack_len += 1;
                            } else {
                                if scratch.matched_slices.is_empty() {
                                    scratch.matched_slices.extend_from_slice(&stack_hits);
                                }
                                scratch.matched_slices.push(slice_idx as u32);
                            }
                        }
                    }
                    KindSeenBucket::Map(entries) => {
                        for (&net_id, prev_rev) in entries.iter_mut() {
                            if Some(net_id) == own_net_id {
                                continue;
                            }
                            let Some(slice_idx) = dirty_lookup.get(net_id.raw()) else {
                                continue;
                            };
                            let slice = &dirty_slices[slice_idx];
                            if *prev_rev >= slice.revision {
                                continue;
                            }
                            *prev_rev = slice.revision;
                            unrel_hits += usize::from(slice.unreliable_len > 0);
                            rel_hits += usize::from(slice.reliable_len > 0);
                            if stack_len < 64 {
                                stack_hits[stack_len] = slice_idx as u32;
                                stack_len += 1;
                            } else {
                                if scratch.matched_slices.is_empty() {
                                    scratch.matched_slices.extend_from_slice(&stack_hits);
                                }
                                scratch.matched_slices.push(slice_idx as u32);
                            }
                        }
                    }
                }
            }

            if unrel_hits > 0 {
                unreliable.reserve_total(unrel_hits);
            }
            if rel_hits > 0 {
                reliable.reserve_total(reliable.written + rel_hits);
            }
            let hits: &[u32] = if scratch.matched_slices.is_empty() {
                let s = &mut stack_hits[..stack_len];
                if s.len() > 1 {
                    s.sort_unstable();
                }
                s
            } else {
                scratch.matched_slices.sort_unstable();
                scratch.matched_slices.as_slice()
            };
            for &slice_idx in hits {
                let slice = &dirty_slices[slice_idx as usize];
                if slice.unreliable_len > 0 {
                    unreliable.push_slice(
                        &wire_slab
                            [slice.unreliable_offset..slice.unreliable_offset + slice.unreliable_len],
                    );
                }
                if slice.reliable_len > 0 {
                    reliable.push_slice(
                        &wire_slab
                            [slice.reliable_offset..slice.reliable_offset + slice.reliable_len],
                    );
                }
            }
        } else if dirty_kinds_mask.count_ones() == 1 {
            // Dense single-kind visibility path (e.g. 240p mp_sync / creature_replication):
            // hoist the KindSeenBucket dispatch outside the dirty_slices loop.
            let single_idx = dirty_kinds_mask.trailing_zeros() as usize;
            match client.seen.bucket_mut(single_idx) {
                KindSeenBucket::Map(map) => {
                    for slice in dirty_slices {
                        if Some(slice.net_id) == own_net_id {
                            continue;
                        }
                        let Some(prev_rev) = map.get_mut(&slice.net_id) else {
                            continue;
                        };
                        if *prev_rev >= slice.revision {
                            continue;
                        }
                        *prev_rev = slice.revision;
                        if slice.unreliable_len > 0 {
                            unreliable.push_slice(
                                &wire_slab[slice.unreliable_offset
                                    ..slice.unreliable_offset + slice.unreliable_len],
                            );
                        }
                        if slice.reliable_len > 0 {
                            reliable.push_slice(
                                &wire_slab[slice.reliable_offset
                                    ..slice.reliable_offset + slice.reliable_len],
                            );
                        }
                    }
                }
                KindSeenBucket::Small(entries) => {
                    for slice in dirty_slices {
                        if Some(slice.net_id) == own_net_id {
                            continue;
                        }
                        let Some((_, prev_rev)) =
                            entries.iter_mut().find(|(id, _)| *id == slice.net_id)
                        else {
                            continue;
                        };
                        if *prev_rev >= slice.revision {
                            continue;
                        }
                        *prev_rev = slice.revision;
                        if slice.unreliable_len > 0 {
                            unreliable.push_slice(
                                &wire_slab[slice.unreliable_offset
                                    ..slice.unreliable_offset + slice.unreliable_len],
                            );
                        }
                        if slice.reliable_len > 0 {
                            reliable.push_slice(
                                &wire_slab[slice.reliable_offset
                                    ..slice.reliable_offset + slice.reliable_len],
                            );
                        }
                    }
                }
            }
        } else {
            // Dense multi-kind visibility path: single scan over dirty_slices.
            for slice in dirty_slices {
                if (active_dirty_mask & entity_kind_bit(slice.kind)) == 0 {
                    continue;
                }
                if Some(slice.net_id) == own_net_id {
                    continue;
                }
                let Some(prev_rev) = client.seen.get_mut_with_kind(slice.kind, slice.net_id) else {
                    continue;
                };
                if *prev_rev >= slice.revision {
                    continue;
                }
                *prev_rev = slice.revision;
                if slice.unreliable_len > 0 {
                    unreliable.push_slice(
                        &wire_slab
                            [slice.unreliable_offset..slice.unreliable_offset + slice.unreliable_len],
                    );
                }
                if slice.reliable_len > 0 {
                    reliable.push_slice(
                        &wire_slab
                            [slice.reliable_offset..slice.reliable_offset + slice.reliable_len],
                    );
                }
            }
        }
    }

    reliable.finish();
    unreliable.finish();

    Ok(flushed_creates)
}

#[inline]
fn encode_creature_health_and_lod0_into(
    object_id: u64,
    is_destroyed: bool,
    global_health_level: i32,
    buf: &mut Vec<u8>,
) -> Result<(), WireError> {
    // UpdateDayZCreature(56): 18-bit mask with bits 0 (is_destroyed), 1 (global_health_level), 17 (sim_lod = 0).
    write_uleb128_u32(buf, MSG_UPDATE_DAYZ_CREATURE);
    write_presence_mask_u64(buf, (1 << 0) | (1 << 1) | (1 << 17), 18);
    write_uleb128_u64(buf, object_id);
    buf.push(u8::from(is_destroyed));
    write_int(buf, global_health_level, 0)?;
    buf.push(0); // sim_lod = 0 (fmt=1 ULEB128(0))
    Ok(())
}

#[inline]
fn encode_create_dayz_player_into(
    object_id: u64,
    position: [f32; 3],
    orientation: [f32; 9],
    entity_type: &str,
    full_name: Option<&str>,
    face: Option<&str>,
    buf: &mut Vec<u8>,
) -> Result<(), WireError> {
    const BASE_MASK: u64 =
        (1 << 4) | (1 << 5) | (1 << 7) | (1 << 11) | (1 << 12) | (1 << 13) | (1 << 17);
    let mask = BASE_MASK
        | (u64::from(full_name.is_some()) << 18)
        | (u64::from(face.is_some()) << 19);
    let quat = quat_from_matrix3(&orientation);
    let loc = encode_ground_create_location_array(position, quat);
    let init = encode_dayz_player_initial_state_array(position, quat);

    write_uleb128_u32(buf, MSG_CREATE_DAYZ_PLAYER);
    write_presence_mask_u64(buf, mask, 21);
    write_uleb128_u64(buf, object_id);
    write_vec3(buf, position, 0)?;
    write_matrix3(buf, orientation, 12)?;
    buf.push(0); // list = 0
    write_rstring(buf, entity_type, 2)?;
    buf.push(0); // shape = ""
    write_byte_array(buf, &loc);
    write_byte_array(buf, &init);
    if let Some(name) = full_name {
        write_rstring(buf, name, 0)?;
    }
    if let Some(f) = face {
        write_rstring(buf, f, 0)?;
    }
    Ok(())
}

/// Pre-encoded 2-byte presence mask for `COMMON_VEHICLE_MASK` (`0x38F7`, bits `{0,1,2,4,5,6,7,11,12,13}`).
const COMMON_VEHICLE_MASK_BYTES: [u8; 2] = [0xF7, 0x71];

#[inline]
fn write_create_vehicle_common_fields(
    obj: &NetworkObject,
    loc_bytes: &[u8],
    buf: &mut Vec<u8>,
) -> Result<(), WireError> {
    let mat = pack_matrix3_fmt12(&obj.orientation)?;
    // Fixed prefix: 1..10B oid + 3B bools + 12B pos + 10B mat3 + 4B scale + 1B list = 31..40B.
    let mut prefix = [0u8; 44];
    let oid_len = write_uleb128_u64_slice(&mut prefix, obj.object_id);
    prefix[oid_len] = 0; // is_static_creation = false
    prefix[oid_len + 1] = u8::from(obj.is_destroyed);
    prefix[oid_len + 2] = 0; // is_custom_primary = false
    prefix[oid_len + 3..oid_len + 7].copy_from_slice(&obj.position[0].to_le_bytes());
    prefix[oid_len + 7..oid_len + 11].copy_from_slice(&obj.position[1].to_le_bytes());
    prefix[oid_len + 11..oid_len + 15].copy_from_slice(&obj.position[2].to_le_bytes());
    prefix[oid_len + 15..oid_len + 25].copy_from_slice(&mat);
    prefix[oid_len + 25..oid_len + 29].copy_from_slice(&obj.scale.to_le_bytes());
    prefix[oid_len + 29] = 0; // list = 0
    let prefix_len = oid_len + 30;
    buf.reserve(prefix_len + obj.shape.len() + loc_bytes.len() + 6);
    buf.extend_from_slice(&prefix[..prefix_len]);
    write_rstring(buf, &obj.shape, 2)?;
    buf.push(0); // shape = ""
    write_byte_array(buf, loc_bytes);
    Ok(())
}

#[inline]
fn is_building_class(shape: &str) -> bool {
    let lower = shape.to_ascii_lowercase();
    lower.starts_with("land_")
        || lower.starts_with("wreck_")
        || lower.starts_with("staticobj_")
        || lower.starts_with("contaminatedarea")
        || lower.starts_with("bonfire")
        || lower.starts_with("christmastree")
}

#[inline]
fn encode_building_create_into(
    obj: &NetworkObject,
    building_doors: Option<&[BuildingDoorState]>,
    buf: &mut Vec<u8>,
) -> Result<(), WireError> {
    let doors = building_doors.unwrap_or(&[]);
    let mut msg = CreateBuildingMsg::with_door_states(
        obj.object_id,
        obj.position,
        obj.orientation,
        obj.shape.clone(),
        doors,
    );
    if doors.is_empty() {
        msg.door_states = Some(vec![0u8; 8]);
    }
    ReplicationMessage::CreateBuilding(msg).encode_framed_into(buf)
}

#[inline]
fn encode_building_health_update_into(obj: &NetworkObject, buf: &mut Vec<u8>) -> Result<(), WireError> {
    let health = UpdateVehicleMsg::health_update(
        obj.object_id,
        obj.is_destroyed,
        obj.global_health_level,
        None,
    );
    ReplicationMessage::UpdateBuilding(UpdateBuildingMsg {
        vehicle: health,
        door_states: Some(vec![0u8; 8]),
        ..Default::default()
    })
    .encode_framed_into(buf)
}

#[allow(clippy::too_many_arguments)]
fn encode_create_for_object_into(
    obj: &NetworkObject,
    parent_object_id: Option<u64>,
    player_profile: Option<&PlayerProfile>,
    building_doors: Option<&[BuildingDoorState]>,
    item_location: Option<&CreateLocation>,
    item_quantity: Option<&ItemQuantityState>,
    _input_ts: u32,
    buf: &mut Vec<u8>,
) -> Result<(), WireError> {
    const COMMON_VEHICLE_MASK: u64 = (1 << 0)
        | (1 << 1)
        | (1 << 2)
        | (1 << 4)
        | (1 << 5)
        | (1 << 6)
        | (1 << 7)
        | (1 << 11)
        | (1 << 12)
        | (1 << 13);

    match obj.kind {
        EntityKind::DayZPlayer => {
            let (full_name, face) = match player_profile {
                Some(p) => (p.full_name.as_str(), p.face.as_str()),
                None => (obj.shape.as_str(), obj.shape.as_str()),
            };
            encode_create_dayz_player_into(
                obj.object_id,
                obj.position,
                obj.orientation,
                face,
                (!full_name.is_empty()).then_some(full_name),
                (!face.is_empty()).then_some(face),
                buf,
            )
        }
        EntityKind::DayZCreature => {
            const CREATURE_BASE_MASK: u64 =
                (1 << 4) | (1 << 5) | (1 << 7) | (1 << 9) | (1 << 11) | (1 << 13) | (1 << 15);
            let mask = CREATURE_BASE_MASK | (u64::from(obj.is_destroyed) << 1);
            let quat = quat_from_matrix3(&obj.orientation);
            let loc = encode_ground_create_location_array(obj.position, quat);
            let (init_arr, init_len) = encode_creature_initial_state_stack(
                infer_creature_agr_kind(&obj.shape),
                obj.position,
                quat,
            );
            write_uleb128_u32(buf, MSG_CREATE_DAYZ_CREATURE);
            write_presence_mask_u64(buf, mask, 17);
            write_uleb128_u64(buf, obj.object_id);
            if obj.is_destroyed {
                buf.push(1);
            }
            write_vec3(buf, obj.position, 0)?;
            write_matrix3(buf, obj.orientation, 12)?;
            buf.push(0); // list = 0
            buf.push(0); // simulation_is_disabled = false
            write_rstring(buf, &obj.shape, 2)?;
            write_byte_array(buf, &loc);
            write_float(buf, 1.0, 0)?;
            write_byte_array(buf, &init_arr[..init_len]);
            Ok(())
        }
        EntityKind::Building => encode_building_create_into(obj, building_doors, buf),
        EntityKind::Item | EntityKind::StaticObject => {
            if obj.kind == EntityKind::StaticObject && is_building_class(&obj.shape) {
                return encode_building_create_into(obj, building_doors, buf);
            }
            let (loc_arr, loc_len) = if let Some(loc) = item_location {
                encode_create_location_stack(loc)
            } else if let Some(parent_oid) = parent_object_id {
                let mut a = [0u8; 16];
                a[..13].copy_from_slice(&encode_attachment_create_location_array(parent_oid, 0));
                (a, 13)
            } else {
                (
                    encode_ground_create_location_array(
                        obj.position,
                        quat_from_matrix3(&obj.orientation),
                    ),
                    16,
                )
            };
            let sync_opt = item_quantity
                .filter(|q| q.is_non_default())
                .map(ItemQuantityState::encode_script_sync_stack);
            let sync_bit = u64::from(sync_opt.is_some()) << 16;

            if is_firearm_weapon_class(&obj.shape) {
                let mask = COMMON_VEHICLE_MASK | sync_bit | (1 << 17) | (1 << 18) | (1 << 19);
                write_uleb128_u32(buf, MSG_CREATE_WEAPON);
                write_presence_mask_u64(buf, mask, 20);
                write_create_vehicle_common_fields(obj, &loc_arr[..loc_len], buf)?;
                if let Some((sync_arr, sync_len)) = sync_opt {
                    write_byte_array(buf, &sync_arr[..sync_len]);
                }
                // current_muzzle=0 (0x00), muzzles=[default_empty_muzzle] (0x01, 0x01, 0x00, 0x00), fsm_state=[0x00] (0x01, 0x00)
                buf.extend_from_slice(&[0x00, 0x01, 0x01, 0x00, 0x00, 0x01, 0x00]);
                Ok(())
            } else {
                if sync_bit == 0 {
                    buf.extend_from_slice(&[
                        MSG_CREATE_ENTITY_AI as u8,
                        COMMON_VEHICLE_MASK_BYTES[0],
                        COMMON_VEHICLE_MASK_BYTES[1],
                    ]);
                } else {
                    write_uleb128_u32(buf, MSG_CREATE_ENTITY_AI);
                    write_presence_mask_u64(buf, COMMON_VEHICLE_MASK | sync_bit, 17);
                }
                write_create_vehicle_common_fields(obj, &loc_arr[..loc_len], buf)?;
                if let Some((sync_arr, sync_len)) = sync_opt {
                    write_byte_array(buf, &sync_arr[..sync_len]);
                }
                Ok(())
            }
        }
        EntityKind::Vehicle => {
            let (loc_arr, loc_len) = if let Some(loc) = item_location {
                encode_create_location_stack(loc)
            } else if let Some(parent_oid) = parent_object_id {
                let mut a = [0u8; 16];
                a[..13].copy_from_slice(&encode_attachment_create_location_array(parent_oid, 0));
                (a, 13)
            } else {
                (
                    encode_ground_create_location_array(
                        obj.position,
                        quat_from_matrix3(&obj.orientation),
                    ),
                    16,
                )
            };
            let msg_id = if is_boat_vehicle_class(&obj.shape) {
                MSG_CREATE_BOAT as u8
            } else if is_car_vehicle_class(&obj.shape) {
                MSG_CREATE_CAR as u8
            } else {
                MSG_CREATE_VEHICLE as u8
            };
            buf.extend_from_slice(&[
                msg_id,
                COMMON_VEHICLE_MASK_BYTES[0],
                COMMON_VEHICLE_MASK_BYTES[1],
            ]);
            write_create_vehicle_common_fields(obj, &loc_arr[..loc_len], buf)
        }
    }
}

/// Exact `write_float(_, 0.05, 4)` quantized byte: `((0.05 * 254.0).round() as u8) == 13`.
const DELTA_T_005_FMT4: u8 = 13;

#[inline]
fn encode_update_for_object_into(
    obj: &NetworkObject,
    buf: &mut Vec<u8>,
) -> Result<(), WireError> {
    match obj.kind {
        EntityKind::DayZPlayer => {
            // UpdateDayZPlayer(53): ULEB128(53) + 1B mask (bits 0..1) + ULEB128(object_id) + 20B ([18u16_le][18B]) state + empty inputForRemotes.
            // `DayZ_x64.exe!0x140AFC06E -> 0x140995EC0(r8b=0)` reads `[u16_le chunk_len][chunk_len bytes]`
            // for `Human::updateState`, and `0x140AFC076` skips `OnInputForRemote` when `len == 0`.
            let state = encode_dayz_player_update_state_from_matrix3(obj.position, &obj.orientation);
            // Max length: 1B id + 1B mask + 10B ULEB128(u64) + 1B len + 2B chunk_len + 18B state + 1B empty remotes = 34B.
            let mut pkt = [0u8; 36];
            pkt[0] = MSG_UPDATE_DAYZ_PLAYER as u8;
            pkt[1] = 0b11;
            let oid_len = write_uleb128_u64_slice(&mut pkt[2..], obj.object_id);
            let p = 2 + oid_len;
            pkt[p] = (2 + PLAYER_UPDATE_STATE_BYTES) as u8;
            pkt[p + 1] = PLAYER_UPDATE_STATE_BYTES as u8;
            pkt[p + 2] = 0;
            pkt[p + 3..p + 3 + PLAYER_UPDATE_STATE_BYTES].copy_from_slice(&state);
            pkt[p + 3 + PLAYER_UPDATE_STATE_BYTES] = 0; // empty input_for_remotes
            buf.extend_from_slice(&pkt[..p + 4 + PLAYER_UPDATE_STATE_BYTES]);
            Ok(())
        }
        // `DayZCreature::TransferMsg` (`DayZ_x64.exe!0x140b7179f`) explicitly rejects `op = 1`
        // (`UpdatePositionVehicle(37)`); creatures are driven via `UpdateDayZCreatureAIIncremental(58)`.
        EntityKind::DayZCreature => Ok(()),
        // Parented items (hands/cargo/attachment) are positioned relative to their parent via
        // `SJ_INVENTORY(5)` / `UpdateInventoryItem` and must not emit stray world-space updates.
        EntityKind::Item if obj.parent_net_id.is_some() => Ok(()),
        _ => {
            // UpdatePositionVehicle(37) / UpdatePositionWeapon(92): ULEB128(msg_id) + 1B mask (0b1111) + ULEB128(object_id) + deltaT/pos/mat3/flags.
            // Max length: 1B id + 1B mask + 10B oid + 1B dt + 12B pos + 10B mat3 + 1B flags = 36B.
            let msg_id = if obj.kind == EntityKind::Item && is_firearm_weapon_class(&obj.shape) {
                MSG_UPDATE_POSITION_WEAPON as u8
            } else {
                MSG_UPDATE_POSITION_VEHICLE as u8
            };
            let mat = pack_matrix3_fmt12(&obj.orientation)?;
            let mut pkt = [0u8; 40];
            pkt[0] = msg_id;
            pkt[1] = 0x0F;
            let oid_len = write_uleb128_u64_slice(&mut pkt[2..], obj.object_id);
            let p = 2 + oid_len;
            pkt[p] = DELTA_T_005_FMT4;
            pkt[p + 1..p + 5].copy_from_slice(&obj.position[0].to_le_bytes());
            pkt[p + 5..p + 9].copy_from_slice(&obj.position[1].to_le_bytes());
            pkt[p + 9..p + 13].copy_from_slice(&obj.position[2].to_le_bytes());
            pkt[p + 13..p + 23].copy_from_slice(&mat);
            pkt[p + 23] = 1;
            buf.extend_from_slice(&pkt[..p + 24]);
            Ok(())
        }
    }
}

#[inline]
fn starts_with_ascii_icase(s: &str, prefix_lower: &[u8]) -> bool {
    let bytes = s.as_bytes();
    bytes.len() >= prefix_lower.len()
        && bytes[..prefix_lower.len()]
            .iter()
            .zip(prefix_lower)
            .all(|(&a, &b)| a.to_ascii_lowercase() == b)
}

#[inline]
pub fn is_car_vehicle_class(classname: &str) -> bool {
    let s = classname.trim();
    match s.as_bytes().first().map(u8::to_ascii_lowercase) {
        Some(b'o') => {
            starts_with_ascii_icase(s, b"offroadhatchback")
                || starts_with_ascii_icase(s, b"offroad_02")
        }
        Some(b'c') => {
            starts_with_ascii_icase(s, b"civiliansedan") || s.eq_ignore_ascii_case("carscript")
        }
        Some(b'h') => starts_with_ascii_icase(s, b"hatchback_02"),
        Some(b's') => starts_with_ascii_icase(s, b"sedan_02"),
        Some(b't') => starts_with_ascii_icase(s, b"truck_01"),
        Some(b'm') => starts_with_ascii_icase(s, b"motorbike_"),
        _ => false,
    }
}

#[inline]
pub fn is_boat_vehicle_class(classname: &str) -> bool {
    let s = classname.trim();
    match s.as_bytes().first().map(u8::to_ascii_lowercase) {
        Some(b'b') => {
            starts_with_ascii_icase(s, b"boat_") || s.eq_ignore_ascii_case("boatscript")
        }
        _ => false,
    }
}

#[inline]
fn infer_creature_agr_kind(shape: &str) -> CreatureAgrKind {
    if shape.starts_with("ZmbM_") || shape.starts_with("ZmbF_") {
        return CreatureAgrKind::Infected;
    }
    if shape.contains("CanisLupus") {
        CreatureAgrKind::Wolf
    } else if shape.contains("Ursus") {
        CreatureAgrKind::Bear
    } else if shape.contains("Cervus")
        || shape.contains("Capreolus")
        || shape.contains("Rangifer")
        || shape.contains("SusScrofa")
        || shape.contains("SusDomesticus")
        || shape.contains("BosTaurus")
        || shape.contains("CapraHircus")
        || shape.contains("OvisAries")
    {
        CreatureAgrKind::Herbivore
    } else if shape.contains("Lepus") || shape.contains("Gallus") || shape.contains("Vulpes") {
        CreatureAgrKind::AmbientLife
    } else {
        CreatureAgrKind::Infected
    }
}

#[inline]
fn encode_magazine_ammo_update_into(
    object_id: u64,
    ammo_count: u16,
    ammo_type_id: i32,
    damage: f32,
    buf: &mut Vec<u8>,
) -> Result<(), WireError> {
    if !damage.is_finite() {
        return Err(WireError::NonFiniteFloat);
    }
    buf.push(MSG_UPDATE_MAGAZINE as u8);
    write_presence_mask_u64(buf, 1u64 << 18, 19);
    write_uleb128_u64(buf, object_id);
    write_uleb128_u64(buf, u64::from(ammo_count));
    if ammo_count > 0 {
        let mut pw = crate::wire_codec::ParamsWriter::with_capacity(usize::from(ammo_count) * 10);
        for _ in 0..ammo_count {
            pw.write_int(ammo_type_id);
            pw.write_float(damage)?;
        }
        buf.extend_from_slice(pw.as_bytes());
    }
    Ok(())
}

#[inline]
fn encode_simple_health_update_into(
    msg_id: u8,
    object_id: u64,
    is_destroyed: bool,
    global_health_level: i32,
    buf: &mut Vec<u8>,
) {
    // Framed: 1B msg_id + 1B presence mask (0x03: is_destroyed + global_health_level) + 1..10B oid + 1B bool + 4B i32_le = 8..17B.
    let mut pkt = [0u8; 18];
    pkt[0] = msg_id;
    pkt[1] = 0x03;
    let oid_len = write_uleb128_u64_slice(&mut pkt[2..], object_id);
    let p = 2 + oid_len;
    pkt[p] = u8::from(is_destroyed);
    pkt[p + 1..p + 5].copy_from_slice(&global_health_level.to_le_bytes());
    buf.extend_from_slice(&pkt[..p + 5]);
}

#[inline]
fn encode_transport_health_update_into(
    msg_id: u8,
    object_id: u64,
    is_destroyed: bool,
    global_health_level: i32,
    buf: &mut Vec<u8>,
) {
    // Framed: 1B msg_id + 3B mask (bits 0,1,17 = [0x83, 0x80, 0x08])
    // + 1..10B oid + 1B bool + 4B i32_le + 1B crew len (8) + 8B zero crew ids = 19..28B.
    let mut pkt = [0u8; 28];
    pkt[0] = msg_id;
    pkt[1] = 0x83;
    pkt[2] = 0x80;
    pkt[3] = 0x08;
    let oid_len = write_uleb128_u64_slice(&mut pkt[4..], object_id);
    let p = 4 + oid_len;
    pkt[p] = u8::from(is_destroyed);
    pkt[p + 1..p + 5].copy_from_slice(&global_health_level.to_le_bytes());
    pkt[p + 5] = 8; // 8 empty seat NetworkId(0) bytes already zeroed in `pkt`
    buf.extend_from_slice(&pkt[..p + 14]);
}

fn encode_health_update_into(
    obj: &NetworkObject,
    player_profile: Option<&PlayerProfile>,
    buf: &mut Vec<u8>,
) -> Result<(), WireError> {
    match obj.kind {
        EntityKind::DayZCreature => encode_creature_health_and_lod0_into(
            obj.object_id,
            obj.is_destroyed,
            obj.global_health_level,
            buf,
        ),
        EntityKind::Vehicle => {
            if is_boat_vehicle_class(&obj.shape) {
                // `Transport::TransferMsg(op = 0)` reads `msg->crew.data[0..m_Crew.count]` without
                // checking `msg->crew.count`; stack-encode an 8-seat empty-crew header with zero allocs.
                encode_transport_health_update_into(
                    MSG_UPDATE_TRANSPORT as u8,
                    obj.object_id,
                    obj.is_destroyed,
                    obj.global_health_level,
                    buf,
                );
            } else if is_car_vehicle_class(&obj.shape) {
                encode_transport_health_update_into(
                    MSG_UPDATE_CAR as u8,
                    obj.object_id,
                    obj.is_destroyed,
                    obj.global_health_level,
                    buf,
                );
            } else {
                encode_simple_health_update_into(
                    MSG_UPDATE_VEHICLE as u8,
                    obj.object_id,
                    obj.is_destroyed,
                    obj.global_health_level,
                    buf,
                );
            }
            Ok(())
        }
        EntityKind::Item => {
            encode_simple_health_update_into(
                item_update_msg_id(&obj.shape) as u8,
                obj.object_id,
                obj.is_destroyed,
                obj.global_health_level,
                buf,
            );
            Ok(())
        }
        EntityKind::StaticObject => {
            if is_building_class(&obj.shape) {
                return encode_building_health_update_into(obj, buf);
            }
            encode_simple_health_update_into(
                MSG_UPDATE_ENTITY_AI as u8,
                obj.object_id,
                obj.is_destroyed,
                obj.global_health_level,
                buf,
            );
            Ok(())
        }
        EntityKind::DayZPlayer => {
            let health = UpdateVehicleMsg::health_update(
                obj.object_id,
                obj.is_destroyed,
                obj.global_health_level,
                None,
            );
            ReplicationMessage::UpdatePerson(UpdatePersonMsg {
                vehicle: health,
                remote_player: player_profile.map(|p| p.dpnid as i32),
                ..Default::default()
            })
            .encode_framed_into(buf)
        }
        EntityKind::Building => encode_building_health_update_into(obj, buf),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::replication_wire::{
        MSG_UPDATE_INVENTORY_ITEM, UpdatePositionWeaponMsg, decode_message_packet,
    };

    fn decode_framed(pkt: &[u8]) -> Result<ReplicationMessage, WireError> {
        let mut msgs = decode_message_packet(pkt)?;
        msgs.pop().ok_or(WireError::Truncated)
    }

    fn setup_runtime() -> WorldReplicationRuntime {
        let mut rt = WorldReplicationRuntime::new(7, 200.0).expect("runtime");
        rt.register_client(1).expect("client");
        rt.spawn_player(
            1,
            PlayerSpawnRequest {
                full_name: "Survivor".to_owned(),
                face: "SurvivorM_Mirek".to_owned(),
                position: [1000.0, 10.0, 1000.0],
                yaw_radians: 0.0,
                stance: 0,
                snap_to_terrain: false,
            },
            50,
        )
        .expect("spawn_player");
        rt.set_client_replication_ready(1, true);
        rt
    }

    #[test]
    fn firearm_spawns_with_valid_weapon_fsm_and_empty_muzzle() {
        let mut rt = setup_runtime();
        let _m4 = rt
            .spawn_world_object(
                NetworkObjectSpec {
                    kind: EntityKind::Item,
                    shape: "M4A1".to_owned(),
                    position: [1002.0, 10.0, 1002.0],
                    orientation: [1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0],
                    scale: 1.0,
                    parent_net_id: None,
                    local: false,
                    initial_flags: 0,
                },
                100,
            )
            .expect("spawn M4A1");
        let mut reliable = Vec::new();
        for step in 0..8 {
            let batches = rt
                .tick_replication(1.0 + f64::from(step) * 0.05, step == 0)
                .expect("tick");
            reliable.extend(batches[0].reliable_packets.iter().cloned());
        }
        let create_pkt = reliable
            .iter()
            .find_map(|p| match decode_framed(p).ok()? {
                ReplicationMessage::CreateWeapon(w) => Some(w),
                _ => None,
            })
            .expect("CreateWeapon message");
        assert_eq!(create_pkt.current_muzzle, Some(0));
        assert_eq!(
            create_pkt.muzzles.as_deref(),
            Some(&[vec![0x00, 0x00]][..]),
            "2-byte WeaponMuzzleCreate (currentMode=0, ammo=0)"
        );
        assert_eq!(
            create_pkt.fsm_state.as_deref(),
            Some(&[0x00u8][..]),
            "valid ParamsWriter WeaponFSM initial state"
        );
    }

    #[test]
    fn creature_transform_update_does_not_emit_update_position_vehicle() {
        let mut rt = setup_runtime();
        let zed = rt
            .spawn_world_object(
                NetworkObjectSpec {
                    kind: EntityKind::DayZCreature,
                    shape: "ZmbM_PatrolNormal_Autumn".to_owned(),
                    position: [1010.0, 10.0, 1010.0],
                    orientation: [1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0],
                    scale: 1.0,
                    parent_net_id: None,
                    local: false,
                    initial_flags: 0,
                },
                100,
            )
            .expect("spawn zed");
        let mut initial_reliable = Vec::new();
        for step in 0..8 {
            let batches = rt
                .tick_replication(1.0 + f64::from(step) * 0.05, step == 0)
                .expect("tick");
            initial_reliable.extend(batches[0].reliable_packets.iter().cloned());
        }
        assert!(initial_reliable.iter().any(|p| {
            matches!(
                decode_framed(p),
                Ok(ReplicationMessage::CreateDayZCreature(_))
            )
        }));
        assert!(initial_reliable.iter().any(|p| {
            matches!(
                decode_framed(p),
                Ok(ReplicationMessage::UpdateDayZCreature(_))
            )
        }));

        rt.update_entity_transform(zed, [1011.0, 10.0, 1010.0], None, 150)
            .expect("transform");
        let step2 = rt.tick_replication(1.50, false).expect("tick 2");
        assert!(
            step2[0].unreliable_packets.is_empty(),
            "DayZCreature must not emit UpdatePositionVehicle(37)"
        );
    }

    #[test]
    fn leaving_before_deferred_create_does_not_send_a_phantom_delete() {
        let mut rt = setup_runtime();
        let mut items = Vec::new();
        for _ in 0..12 {
            items.push(rt.spawn_world_object(NetworkObjectSpec {
                kind: EntityKind::Item,
                shape: "Apple".into(),
                position: [1001.0, 10.0, 1000.0],
                ..Default::default()
            }, 0).unwrap());
        }
        rt.tick_replication(0.0, true).unwrap();
        let pending = *items.iter().find(|&&id| !rt.client_bubble(1).unwrap().is_entity_created(id)).unwrap();
        let oid = rt.registry().get(pending).unwrap().object_id;
        rt.update_entity_transform(pending, [2000.0, 10.0, 1000.0], None, 1).unwrap();
        let tick = rt.tick_replication(0.1, true).unwrap();
        assert!(tick[0].left.contains(&pending));
        assert!(!tick[0].reliable_packets.iter().any(|pkt| {
            matches!(decode_framed(pkt), Ok(ReplicationMessage::DeleteObject(m)) if m.id == oid)
        }));
    }

    #[test]
    fn damaged_loot_replicates_health_after_entering_a_new_bubble() {
        let mut rt = setup_runtime();
        let id = rt
            .spawn_world_object(
                NetworkObjectSpec {
                    kind: EntityKind::Item,
                    shape: "Apple".into(),
                    position: [2000.0, 10.0, 1000.0],
                    ..Default::default()
                },
                0,
            )
            .unwrap();
        rt.set_entity_health(id, 2, false, 0).unwrap();
        rt.tick_replication(1.0, true).unwrap();
        assert_eq!(rt.pending_dirty_count(), 0);
        rt.update_entity_transform(id, [1001.0, 10.0, 1000.0], None, 1100)
            .unwrap();
        let mut messages = Vec::new();
        for step in 0..8 {
            let batch = rt
                .tick_replication(1.1 + f64::from(step) * 0.05, step == 0)
                .unwrap();
            messages.extend(
                batch[0]
                    .reliable_packets
                    .iter()
                    .map(|p| decode_framed(p).unwrap()),
            );
        }
        let oid = rt.registry().get(id).unwrap().object_id;
        let create = messages
            .iter()
            .position(|msg| {
                matches!(msg,
            ReplicationMessage::CreateEntityAi(m) if m.vehicle.object_id == oid)
            })
            .unwrap();
        assert!(
            matches!(&messages[create + 1], ReplicationMessage::UpdateInventoryItem(m)
            if m.vehicle.global_health_level == Some(2) && m.vehicle.object_id == oid)
        );
    }

    #[test]
    fn apple_quantity_tracking_emits_msg_46_create_sync_and_delete_32() {
        let mut rt = setup_runtime();
        let apple_id = rt
            .spawn_world_object(
                NetworkObjectSpec {
                    kind: EntityKind::Item,
                    shape: "Apple".to_owned(),
                    position: [1001.0, 10.0, 1001.0],
                    ..Default::default()
                },
                100,
            )
            .unwrap();
        let q = rt.item_quantity(apple_id).expect("apple quantity initialized");
        assert_eq!(q.quantity, 125.0);
        assert_eq!(q.quantity_min, 0.0);
        assert_eq!(q.quantity_max, 125.0);
        assert!(q.has_food_stage);

        let (rem, upd_pkt) = rt.consume_item_quantity(apple_id, 50.0, 110).unwrap();
        assert_eq!(rem, 75.0);
        let pkt = upd_pkt.expect("UpdateEntityAIIncremental(46) packet");
        match decode_framed(&pkt).unwrap() {
            ReplicationMessage::UpdateEntityAiIncremental(m) => {
                let sync = m.script_synchronization.expect("scriptSynchronization");
                assert_eq!(
                    crate::wire_codec::decode_var_quantity_script_sync(&sync, 0.0, 125.0, true)
                        .unwrap(),
                    Some(75.0)
                );
            }
            other => panic!("unexpected msg: {other:?}"),
        }

        // Entering a client bubble after consumption attaches scriptSynchronization on CreateEntityAI(44).
        let mut reliable = Vec::new();
        for step in 0..5 {
            let batches = rt
                .tick_replication(1.0 + f64::from(step) * 0.05, step == 0)
                .unwrap();
            reliable.extend(batches[0].reliable_packets.iter().cloned());
        }
        let create_apple = reliable
            .iter()
            .find_map(|p| match decode_framed(p).ok()? {
                ReplicationMessage::CreateEntityAi(m)
                    if m.vehicle.entity_type.as_deref() == Some("Apple") =>
                {
                    Some(m)
                }
                _ => None,
            })
            .expect("CreateEntityAi for Apple");
        let sync = create_apple
            .script_synchronization
            .expect("non-default quantity included on CreateEntityAI(44)");
        assert_eq!(
            crate::wire_codec::decode_var_quantity_script_sync(&sync, 0.0, 125.0, true).unwrap(),
            Some(75.0)
        );

        let del_pkt = rt.despawn_world_object(apple_id).unwrap().expect("DeleteObject(32)");
        assert!(matches!(
            decode_framed(&del_pkt),
            Ok(ReplicationMessage::DeleteObject(_))
        ));
        assert!(rt.item_quantity(apple_id).is_none());

        // Verify per-class retail quantity defaults & unopened can exclusion
        assert_eq!(
            default_item_quantity_for_classname("Pear").map(|s| (s.quantity, s.layout)),
            Some((150.0, ItemNetSyncLayout::EdibleFoodStage))
        );
        assert_eq!(
            default_item_quantity_for_classname("SardinesCan_Opened").map(|s| (s.quantity, s.layout)),
            Some((100.0, ItemNetSyncLayout::EdibleNoFoodStage))
        );
        assert_eq!(
            default_item_quantity_for_classname("TunaCan_Opened").map(|s| (s.quantity, s.layout)),
            Some((250.0, ItemNetSyncLayout::EdibleNoFoodStage))
        );
        assert_eq!(
            default_item_quantity_for_classname("WaterBottle").map(|s| (s.quantity, s.layout)),
            Some((1000.0, ItemNetSyncLayout::BottleBase))
        );
        assert_eq!(
            default_item_quantity_for_classname("BandageDressing").map(|s| (s.quantity, s.layout)),
            Some((4.0, ItemNetSyncLayout::InventoryBase))
        );
        for unopened in [
            "TunaCan",
            "BakedBeansCan",
            "PeachesCan",
            "TacticalBaconCan",
            "SardinesCan",
            "SpaghettiCan",
            "UnknownFoodCan",
            "Pate",
            "Lunchmeat",
        ] {
            assert_eq!(
                default_item_quantity_for_classname(unopened),
                None,
                "unopened {unopened} has HasQuantity() == false"
            );
        }
    }

    #[test]
    fn move_inventory_item_into_hands_does_not_emit_update_position_vehicle() {
        let mut rt = setup_runtime();
        let player_net_id = rt.client(1).unwrap().player_net_id.unwrap();
        let player_oid = rt.registry.get(player_net_id).unwrap().object_id;
        let apple_id = rt
            .spawn_world_object(
                NetworkObjectSpec {
                    kind: EntityKind::Item,
                    shape: "Apple".to_owned(),
                    position: [1001.0, 10.0, 1001.0],
                    ..Default::default()
                },
                100,
            )
            .unwrap();
        let apple_oid = rt.registry.get(apple_id).unwrap().object_id;
        for step in 0..8 {
            let _ = rt
                .tick_replication(1.0 + f64::from(step) * 0.05, step == 0)
                .unwrap();
        }

        let _ = rt
            .move_inventory_item(
                apple_id,
                CreateLocation::Hands {
                    parent_net_id: player_oid,
                },
                1100,
            )
            .unwrap();

        let batches = rt.tick_replication(1.45, false).unwrap();
        let all_pkts = batches[0]
            .reliable_packets
            .iter()
            .chain(batches[0].unreliable_packets.iter());
        for raw in all_pkts {
            if let Ok(ReplicationMessage::UpdatePositionVehicle(m)) = decode_framed(raw) {
                assert_ne!(
                    m.object_id, apple_oid,
                    "parented item in hands must not emit UpdatePositionVehicle(37)"
                );
            }
        }
    }

    #[test]
    fn building_create_and_health_update_carry_non_empty_door_states() {
        let mut rt = setup_runtime();
        let bldg_id = rt
            .spawn_world_object(
                NetworkObjectSpec {
                    kind: EntityKind::Building,
                    shape: "Land_House_1W01".to_owned(),
                    position: [1005.0, 10.0, 1005.0],
                    ..Default::default()
                },
                100,
            )
            .unwrap();
        let bldg_oid = rt.registry.get(bldg_id).unwrap().object_id;

        let mut reliable = Vec::new();
        for step in 0..8 {
            let batches = rt
                .tick_replication(1.0 + f64::from(step) * 0.05, step == 0)
                .unwrap();
            reliable.extend(batches[0].reliable_packets.iter().cloned());
        }
        let create_bldg = reliable
            .iter()
            .find_map(|p| match decode_framed(p).ok()? {
                ReplicationMessage::CreateBuilding(m) if m.vehicle.object_id == bldg_oid => Some(m),
                _ => None,
            })
            .expect("CreateBuilding(98)");
        assert!(
            create_bldg.door_states.as_deref().is_some_and(|ds| !ds.is_empty()),
            "CreateBuilding(98) must always carry non-empty door_states"
        );
        let obj = rt.registry.get(bldg_id).unwrap();
        let mut health_pkt = Vec::new();
        encode_health_update_into(obj, None, &mut health_pkt).unwrap();
        let update_bldg = match decode_framed(&health_pkt).expect("UpdateBuilding(99)") {
            ReplicationMessage::UpdateBuilding(m) => m,
            other => panic!("expected UpdateBuilding(99), got {other:?}"),
        };
        assert_eq!(update_bldg.vehicle.object_id, bldg_oid);
        assert!(
            update_bldg.door_states.as_deref().is_some_and(|ds| !ds.is_empty()),
            "UpdateBuilding(99) must always carry non-empty door_states"
        );
    }

    #[test]
    fn opened_food_cans_have_edible_no_food_stage_quantity_and_unopened_do_not() {
        for unopened in ["BrisketSpread", "Pajka", "BakedBeansCan", "UnknownFoodCan"] {
            assert_eq!(
                default_item_quantity_for_classname(unopened),
                None,
                "unopened {unopened} must have HasQuantity() == false"
            );
        }
        for (opened, expected_max) in [
            ("BrisketSpread_Opened", 200.0),
            ("Pajka_Opened", 200.0),
            ("BakedBeansCan_Opened", 400.0),
            ("SardinesCan_Opened", 100.0),
            ("TunaCan_Opened", 250.0),
            ("UnknownFoodCan_Opened", 400.0),
        ] {
            let q = default_item_quantity_for_classname(opened)
                .unwrap_or_else(|| panic!("expected quantity for {opened}"));
            assert_eq!(q.layout, ItemNetSyncLayout::EdibleNoFoodStage);
            assert!((q.quantity_max - expected_max).abs() < 1e-6);
            assert!((q.quantity - expected_max).abs() < 1e-6);
        }
    }

    #[test]
    fn profiled_replication_and_worker_controls_preserve_parity_and_populate_telemetry() {
        let mut seq = WorldReplicationRuntime::default();
        let mut par = WorldReplicationRuntime::default();
        assert_eq!(par.parallel_workers_override(), None);
        assert_eq!(par.parallel_cutoff(), DEFAULT_PARALLEL_REPLICATION_CUTOFF);

        par.set_parallel_workers(Some(0));
        assert_eq!(par.parallel_workers_override(), Some(1));
        par.set_parallel_workers(Some(4));
        assert_eq!(par.parallel_workers_override(), Some(4));
        par.set_parallel_cutoff(8);
        assert_eq!(par.parallel_cutoff(), 8);

        for c in 0..18u32 {
            let dpnid = 100 + c;
            let req = PlayerSpawnRequest {
                full_name: format!("P{c}"),
                face: "SurvivorM_Mirek".to_owned(),
                position: [500.0 + (c as f32) * 0.5, 0.0, 500.0],
                yaw_radians: 0.1 * (c as f32),
                stance: 0,
                snap_to_terrain: false,
            };
            seq.register_client(dpnid).unwrap();
            par.register_client(dpnid).unwrap();
            seq.spawn_player(dpnid, req.clone(), 10).unwrap();
            par.spawn_player(dpnid, req, 10).unwrap();
        }

        let mut seq_batches = Vec::new();
        let mut par_batches = Vec::new();
        let mut seq_prof = ReplicationTickProfile::default();
        let mut par_prof = ReplicationTickProfile::default();

        seq.tick_replication_into_profiled(0.0, false, &mut seq_batches, &mut seq_prof)
            .unwrap();
        par.tick_replication_parallel_into_profiled(0.0, false, &mut par_batches, &mut par_prof)
            .unwrap();

        assert_eq!(par_batches, seq_batches);
        assert!(!seq_prof.used_parallel);
        assert_eq!(seq_prof.worker_count, 1);
        assert_eq!(seq_prof.workers.len(), 1);
        assert_eq!(seq_prof.client_count, 18);
        assert_eq!(seq_prof.workers[0].client_count, 18);
        assert!(seq_prof.workers[0].flushed_creates > 0);
        assert!(seq_prof.workers[0].bytes_emitted > 0);

        assert!(par_prof.used_parallel);
        assert_eq!(par_prof.worker_count, 4);
        assert_eq!(par_prof.workers.len(), 4);
        assert_eq!(
            par_prof.workers.iter().map(|w| w.client_count).sum::<usize>(),
            18
        );
        assert_eq!(
            par_prof.workers.iter().map(|w| w.bytes_emitted).sum::<usize>(),
            seq_prof.workers[0].bytes_emitted
        );

        // Move one player and verify dirty slab metrics + workers Vec capacity reuse.
        let prev_workers_cap = par_prof.workers.capacity();
        seq.update_player_state(100, [501.0, 0.0, 500.5], 0.5, 0, 50)
            .unwrap();
        par.update_player_state(100, [501.0, 0.0, 500.5], 0.5, 0, 50)
            .unwrap();
        seq.tick_replication_into_profiled(0.05, false, &mut seq_batches, &mut seq_prof)
            .unwrap();
        par.tick_replication_parallel_into_profiled(0.05, false, &mut par_batches, &mut par_prof)
            .unwrap();
        assert_eq!(par_batches, seq_batches);
        assert_eq!(par_prof.dirty_entity_count, 1);
        assert_eq!(par_prof.dirty_slice_count, 1);
        assert!(par_prof.wire_slab_bytes > 0);
        assert_eq!(par_prof.workers.capacity(), prev_workers_cap);

        let cap = par.retained_capacity_stats();
        assert!(cap.dirty_wire_slab_cap >= par_prof.wire_slab_bytes);
        assert!(cap.client_slots_cap >= 18);
        assert_eq!(cap.registry_slot_cap, 18);
        assert!(cap.spatial_grid_cells >= 1);
        assert!(cap.total_client_known_cap >= 18);
    }

    #[test]
    fn zero_alloc_mtu_coalescer_matches_allocating_counterpart_byte_for_byte() {
        use crate::replication_wire::{
            MSG_MESSAGES_BATCH, coalesce_framed_packets_into_mtu_batches,
            coalesce_framed_packets_into_mtu_batches_into,
        };
        let mut framed: Vec<Vec<u8>> = Vec::new();
        for i in 0..270u64 {
            let mut pkt = Vec::new();
            write_uleb128_u32(&mut pkt, MSG_DELETE_OBJECT);
            write_uleb128_u64(&mut pkt, i + 2);
            framed.push(pkt);
        }
        // Inject an already-framed MessagesBatch(3) and an oversize standalone packet.
        framed.insert(5, vec![MSG_MESSAGES_BATCH as u8, 1, MSG_DELETE_OBJECT as u8, 9]);
        framed.insert(12, vec![MSG_DELETE_OBJECT as u8; 1400]);

        let expected = coalesce_framed_packets_into_mtu_batches(&framed, 1200).unwrap();
        let mut slab = Vec::new();
        let mut ranges = Vec::new();
        coalesce_framed_packets_into_mtu_batches_into(&framed, 1200, &mut slab, &mut ranges)
            .unwrap();
        let actual: Vec<Vec<u8>> = ranges.iter().map(|r| slab[r.clone()].to_vec()).collect();
        assert_eq!(actual, expected);

        // Second call must reuse capacities without reallocating.
        let slab_cap = slab.capacity();
        let ranges_cap = ranges.capacity();
        coalesce_framed_packets_into_mtu_batches_into(&framed, 1200, &mut slab, &mut ranges)
            .unwrap();
        assert_eq!(slab.capacity(), slab_cap);
        assert_eq!(ranges.capacity(), ranges_cap);
        let actual2: Vec<Vec<u8>> = ranges.iter().map(|r| slab[r.clone()].to_vec()).collect();
        assert_eq!(actual2, expected);
    }

    #[test]
    fn stack_player_update_state_and_soa_spatial_grid_preserve_exact_invariants() {
        use crate::wire_codec::{
            decode_dayz_player_update_state, encode_dayz_player_update_state_array, quat_from_yaw,
        };
        for deg in (-180..=180).step_by(5) {
            let yaw = (deg as f32).to_radians();
            let pos = [6500.25 + deg as f32 * 0.1, 12.5, 2400.75 - deg as f32 * 0.1];
            let arr = encode_dayz_player_update_state_array(pos, quat_from_yaw(yaw));
            let (dec_pos, dec_quat) =
                decode_dayz_player_update_state(&arr).expect("decode stack player state");
            assert_eq!(dec_pos, pos);
            assert!(dec_quat.iter().all(|c| c.is_finite()));
        }

        // Verify SoA SpatialGrid O(1) slot-swapping across dense same-cell & cross-cell churn.
        let mut grid = SpatialGrid::new(20.0).unwrap();
        let ids: Vec<NetId> = (1..=64).map(NetId::new).collect();
        for (i, &id) in ids.iter().enumerate() {
            grid.upsert(id, [100.0 + (i % 4) as f32 * 2.0, 0.0, 100.0]).unwrap();
        }
        assert_eq!(grid.len(), 64);
        assert_eq!(grid.cell_count(), 1);
        for (i, &id) in ids.iter().enumerate() {
            let x = if i % 2 == 0 { 105.0 } else { 145.0 };
            grid.upsert(id, [x, 1.0, 100.0 + (i % 3) as f32 * 25.0]).unwrap();
        }
        assert_eq!(grid.len(), 64);
        for &id in ids.iter().step_by(2) {
            assert!(grid.remove(id));
        }
        assert_eq!(grid.len(), 32);
        for &id in ids.iter().skip(1).step_by(2) {
            assert!(grid.remove(id));
        }
        assert_eq!(grid.len(), 0);
        assert_eq!(grid.cell_count(), 0);
    }

    #[test]
    fn dirty_lookup_table_resize_clears_stale_epoch_entries_in_sparse_visibility() {
        let mut rt = WorldReplicationRuntime::default();
        // Observer client at origin (0, 0, 0) sees only nearby items (sparse: seen.len() * 2 < dirty_slices.len()).
        rt.register_client(1).unwrap();
        rt.spawn_player(
            1,
            PlayerSpawnRequest {
                full_name: "Obs".to_owned(),
                face: "SurvivorM_Mirek".to_owned(),
                position: [0.0, 0.0, 0.0],
                yaw_radians: 0.0,
                stance: 0,
                snap_to_terrain: false,
            },
            1,
        )
        .unwrap();

        // 5 nearby objects inside bubble (20m) — dirtied on Tick 1 (table allocates 64 slots at epoch=1).
        let mut near_ids = Vec::new();
        for i in 0..5 {
            let id = rt
                .spawn_world_object(
                    NetworkObjectSpec {
                        kind: EntityKind::Item,
                        shape: "Apple".to_owned(),
                        position: [2.0 + i as f32, 0.0, 0.0],
                        ..Default::default()
                    },
                    1,
                )
                .unwrap();
            near_ids.push(id);
        }

        // 24 distant objects far outside bubble — dirtied on Tick 2 (forces resize 64 -> 128).
        let mut far_ids = Vec::new();
        for i in 0..24 {
            let id = rt
                .spawn_world_object(
                    NetworkObjectSpec {
                        kind: EntityKind::Item,
                        shape: "Apple".to_owned(),
                        position: [500.0 + i as f32 * 2.0, 0.0, 500.0],
                        ..Default::default()
                    },
                    1,
                )
                .unwrap();
            far_ids.push(id);
        }

        // Flush all deferred creates for the 5 nearby items.
        for step in 0..8 {
            let _ = rt.tick_replication(step as f64 * 0.05, step == 0).unwrap();
        }
        assert_eq!(rt.max_client_dirty_seen_count(), 5);

        // Tick 1: dirty ONLY the 5 nearby items (<= 16 -> table starts at 64 slots, epoch=1).
        for (i, &id) in near_ids.iter().enumerate() {
            rt.update_entity_transform(id, [2.5 + i as f32, 0.0, 0.1], None, 500)
                .unwrap();
        }
        let b1 = rt.tick_replication(0.5, false).unwrap();
        assert_eq!(b1[0].unreliable_packets.len(), 5);

        // Tick 2: dirty ONLY the 24 distant items (> 16 -> resize 64 -> 128; near_ids are clean!).
        // Client 1 has seen=5, dirty_slices=24 -> 5*2 < 24 enters sparse DirtyLookupTable path.
        // Without clearing slots before resize, near_ids would falsely hit stale epoch=1 entries.
        for (i, &id) in far_ids.iter().enumerate() {
            rt.update_entity_transform(id, [500.5 + i as f32 * 2.0, 0.0, 500.1], None, 550)
                .unwrap();
        }
        let b2 = rt.tick_replication(0.55, false).unwrap();
        assert_eq!(
            b2[0].unreliable_packets.len(),
            0,
            "clean near_ids must not match stale epoch=1 slots after DirtyLookupTable resize"
        );
        assert_eq!(b2[0].reliable_packets.len(), 0);
    }

    #[test]
    fn fast_wire_encoders_match_reference_bytes() {
        use crate::replication_wire::UpdateDayZCreatureMsg;
        use crate::wire_codec::{
            decode_dayz_player_update_state, encode_dayz_player_update_state_array,
        };

        // 1. DELTA_T_005_FMT4 matches `write_float(_, 0.05, 4)` exactly.
        let mut ref_f = Vec::new();
        write_float(&mut ref_f, 0.05, 4).unwrap();
        assert_eq!(ref_f, vec![DELTA_T_005_FMT4]);

        // 2. Direct creature health encoder matches ReplicationMessage::UpdateDayZCreature byte-for-byte.
        for (oid, destroyed, hl) in [(2u64, false, 0), (129, false, 2), (50_000, true, 4)] {
            let mut direct = Vec::new();
            encode_creature_health_and_lod0_into(oid, destroyed, hl, &mut direct).unwrap();
            let mut reference = Vec::new();
            ReplicationMessage::UpdateDayZCreature(UpdateDayZCreatureMsg::health_and_lod_update(
                oid,
                destroyed,
                hl,
                None,
                Some(0),
            ))
            .encode_framed_into(&mut reference)
            .unwrap();
            assert_eq!(direct, reference);
        }

        // 3. Pure-yaw matrix3 player update state matches decode roundtrip & quat path across full circle.
        let pos = [6512.25, 11.5, 2408.75];
        for step in -360..=360 {
            let yaw = (step as f32) * 0.5_f32.to_radians();
            let (s, c) = yaw.sin_cos();
            let mat = [c, 0.0, -s, 0.0, 1.0, 0.0, s, 0.0, c];
            let fast = encode_dayz_player_update_state_from_matrix3(pos, &mat);
            let via_quat = encode_dayz_player_update_state_array(pos, quat_from_matrix3(&mat));
            // Allow at most 1 quantization bin only if right on a .5 ULP rounding boundary; check pos exact.
            let (dp, _) = decode_dayz_player_update_state(&fast).unwrap();
            assert_eq!(dp, pos);
            assert_eq!(&fast[..14], &via_quat[..14]);
            assert_eq!(fast[16..18], via_quat[16..18]);
            // Check exact match on cardinal / standard angles (multiples of 5 degrees)
            if step % 10 == 0 {
                assert_eq!(fast, via_quat, "mismatch at step={step} (yaw={yaw})");
            }
        }
    }

    #[test]
    fn work_gated_auto_parallelism_gates_sparse_vs_dense_with_exact_parity() {
        let mut seq_sparse = WorldReplicationRuntime::new(7, 20.0).unwrap();
        let mut par_sparse = WorldReplicationRuntime::new(7, 20.0).unwrap();

        // 32 clients spread 100m apart (20m bubble -> only 1 object tracked per client = 32 << 8_000).
        for i in 0..32u32 {
            let dpnid = 10 + i;
            let req = PlayerSpawnRequest {
                full_name: format!("Sparse{i}"),
                face: "SurvivorM_Mirek".to_owned(),
                position: [(i as f32) * 100.0, 0.0, 100.0],
                yaw_radians: 0.1 * (i as f32),
                stance: 0,
                snap_to_terrain: false,
            };
            seq_sparse.register_client(dpnid).unwrap();
            par_sparse.register_client(dpnid).unwrap();
            seq_sparse.spawn_player(dpnid, req.clone(), 1).unwrap();
            par_sparse.spawn_player(dpnid, req, 1).unwrap();
        }
        let mut seq_b = Vec::new();
        let mut par_b = Vec::new();
        let mut prof = ReplicationTickProfile::default();
        seq_sparse
            .tick_replication_into(0.0, false, &mut seq_b)
            .unwrap();
        par_sparse
            .tick_replication_parallel_into_profiled(0.0, false, &mut par_b, &mut prof)
            .unwrap();
        assert_eq!(par_b, seq_b);
        assert_eq!(par_sparse.total_tracked_objects(), 32);
        assert!(
            !prof.used_parallel,
            "sparse auto mode (32 tracked << 8_000) must stay sequential"
        );

        // Explicit worker override still honors `client_count >= parallel_cutoff` strictly.
        par_sparse.set_parallel_workers(Some(2));
        seq_sparse
            .tick_replication_into(0.05, false, &mut seq_b)
            .unwrap();
        par_sparse
            .tick_replication_parallel_into_profiled(0.05, false, &mut par_b, &mut prof)
            .unwrap();
        assert_eq!(par_b, seq_b);
        assert!(
            prof.used_parallel,
            "explicit set_parallel_workers(Some(2)) must engage parallel above cutoff"
        );
        assert_eq!(prof.worker_count, 2);

        // Dense auto mode: 96 overlapping clients in 250m bubble -> 96 * 96 = 9,216 >= 8,000 tracked!
        let mut seq_dense = WorldReplicationRuntime::new(7, 250.0).unwrap();
        let mut par_dense = WorldReplicationRuntime::new(7, 250.0).unwrap();
        for i in 0..96u32 {
            let dpnid = 100 + i;
            let req = PlayerSpawnRequest {
                full_name: format!("Dense{i}"),
                face: "SurvivorM_Mirek".to_owned(),
                position: [1000.0 + (i % 10) as f32 * 2.0, 0.0, 1000.0 + (i / 10) as f32 * 2.0],
                yaw_radians: 0.05 * (i as f32),
                stance: 0,
                snap_to_terrain: false,
            };
            seq_dense.register_client(dpnid).unwrap();
            par_dense.register_client(dpnid).unwrap();
            seq_dense.spawn_player(dpnid, req.clone(), 1).unwrap();
            par_dense.spawn_player(dpnid, req, 1).unwrap();
        }
        // Tick 0 with force_refresh=true and 96 >= 64 clients engages parallel on cold start too.
        seq_dense
            .tick_replication_into(0.0, true, &mut seq_b)
            .unwrap();
        par_dense
            .tick_replication_parallel_into_profiled(0.0, true, &mut par_b, &mut prof)
            .unwrap();
        assert_eq!(par_b, seq_b);
        assert_eq!(par_dense.total_tracked_objects(), 96 * 96);
        let expect_par = cached_available_parallelism() > 1;
        assert_eq!(prof.used_parallel, expect_par);

        // Tick 1 with force_refresh=false engages parallel via `total_tracked_objects >= 8_000`.
        seq_dense
            .update_player_state(100, [1001.0, 0.0, 1001.0], 0.5, 0, 50)
            .unwrap();
        par_dense
            .update_player_state(100, [1001.0, 0.0, 1001.0], 0.5, 0, 50)
            .unwrap();
        seq_dense
            .tick_replication_into(0.05, false, &mut seq_b)
            .unwrap();
        par_dense
            .tick_replication_parallel_into_profiled(0.05, false, &mut par_b, &mut prof)
            .unwrap();
        assert_eq!(par_b, seq_b);
        assert_eq!(prof.used_parallel, expect_par);

        // Unregistering a client decrements total_tracked_objects cleanly.
        par_dense.unregister_client(100).unwrap();
        assert_eq!(par_dense.total_tracked_objects(), 95 * 96);
    }

    #[test]
    fn vehicle_wire_encoders_and_child_propagation_preserve_exact_parity() {
        use crate::replication_wire::{
            CreateHelicopterMsg, CreateTransportMsg, CreateVehicleMsg, UpdateEntityAiMsg,
            UpdateHelicopterMsg, UpdateInventoryItemMsg, UpdatePositionHelicopterMsg,
            UpdatePositionTransportIncrementalMsg, UpdatePositionVehicleMsg, UpdateTransportMsg,
        };
        use crate::wire_codec::encode_ground_create_location;

        // 1. Pre-encoded COMMON_VEHICLE_MASK_BYTES matches write_presence_mask_u64 across bit widths.
        const COMMON_MASK: u64 = (1 << 0)
            | (1 << 1)
            | (1 << 2)
            | (1 << 4)
            | (1 << 5)
            | (1 << 6)
            | (1 << 7)
            | (1 << 11)
            | (1 << 12)
            | (1 << 13);
        for bits in [16, 17, 18, 20] {
            let mut m = Vec::new();
            write_presence_mask_u64(&mut m, COMMON_MASK, bits);
            assert_eq!(m.as_slice(), &COMMON_VEHICLE_MASK_BYTES);
        }

        // 2. Vehicle class matchers handle all prefixes, case variants, whitespace, and non-matches.
        for cls in [
            "OffroadHatchback",
            "  offroadhatchback_blue ",
            "CivilianSedan",
            "Hatchback_02",
            "Sedan_02_Red",
            "Offroad_02",
            "Truck_01_Covered",
            "Motorbike_Test",
            "CarScript",
        ] {
            assert!(is_car_vehicle_class(cls), "expected car class: {cls}");
            assert!(!is_boat_vehicle_class(cls));
        }
        for cls in ["Boat_01_Orange", "  boat_01_blue ", "BoatScript"] {
            assert!(is_boat_vehicle_class(cls), "expected boat class: {cls}");
            assert!(!is_car_vehicle_class(cls));
        }
        assert!(!is_car_vehicle_class("Mi8_Civilian"));
        assert!(!is_boat_vehicle_class("Mi8_Civilian"));

        // 3. CreateCar / CreateBoat / CreateVehicle + UpdatePositionVehicle + UpdateVehicle health
        //    stack encoders match ReplicationMessage::encode_framed byte-for-byte.
        let yaw = 1.15f32;
        let (sy, cy) = yaw.sin_cos();
        let orient = [cy, 0.0, -sy, 0.0, 1.0, 0.0, sy, 0.0, cy];
        let pos = [6512.75, 11.25, 2409.5];
        let loc = encode_ground_create_location(pos, quat_from_matrix3(&orient));

        for (shape, kind, oid) in [
            ("OffroadHatchback", EntityKind::Vehicle, 0x2000_0001u64),
            ("Boat_01_Orange", EntityKind::Vehicle, 0x2000_0002u64),
            ("GenericVehicle", EntityKind::Vehicle, 0x2000_0003u64),
            ("Apple", EntityKind::Item, 0x3000_0001u64),
            ("AKM", EntityKind::Item, 0x3000_0002u64),
            ("Mag_IJ70_8Rnd", EntityKind::Item, 0x3000_0003u64),
            ("PersonalRadio", EntityKind::Item, 0x3000_0004u64),
            ("Radio", EntityKind::Item, 0x3000_0005u64),
            ("StaticBarrel", EntityKind::StaticObject, 0x4000_0001u64),
        ] {
            let obj = NetworkObject {
                net_id: NetId::new(10),
                object_id: oid,
                kind,
                shape: shape.to_owned(),
                position: pos,
                orientation: orient,
                scale: 1.0,
                parent_net_id: None,
                owner_dpnid: None,
                local: false,
                flags: 0,
                lifecycle: crate::entity::EntityLifecycle::Active,
                global_health_level: 2,
                is_destroyed: false,
                last_update_ms: 100,
                revision: 5,
            };

            // Create* byte-for-byte parity
            if kind == EntityKind::Vehicle {
                let mut fast_create = Vec::new();
                encode_create_for_object_into(
                    &obj,
                    None,
                    None,
                    None,
                    None,
                    None,
                    1,
                    &mut fast_create,
                )
                .unwrap();
                let cv = CreateVehicleMsg {
                    object_id: oid,
                    is_static_creation: Some(false),
                    is_destroyed: Some(false),
                    is_custom_primary: Some(false),
                    creation_position: Some(pos),
                    creation_orientation: Some(orient),
                    creation_scale: Some(1.0),
                    list: Some(0),
                    entity_type: Some(shape.to_owned()),
                    shape: Some(String::new()),
                    create_location: Some(loc.clone()),
                    ..Default::default()
                };
                let ref_create = if is_boat_vehicle_class(shape) {
                    ReplicationMessage::CreateBoat(CreateTransportMsg::from_vehicle(cv))
                } else if is_car_vehicle_class(shape) {
                    ReplicationMessage::CreateCar(CreateTransportMsg::from_vehicle(cv))
                } else {
                    ReplicationMessage::CreateVehicle(cv)
                }
                .encode_framed()
                .unwrap();
                assert_eq!(fast_create, ref_create, "create parity failed for {shape}");
            }

            // UpdatePositionVehicle(37) / UpdatePositionWeapon(92) byte-for-byte parity
            let mut fast_upd = Vec::new();
            encode_update_for_object_into(&obj, &mut fast_upd).unwrap();
            let pos_veh = UpdatePositionVehicleMsg {
                object_id: oid,
                delta_t: Some(0.05),
                position: Some(pos),
                orientation: Some(orient),
                pos_flags: Some(1),
            };
            let ref_upd = if kind == EntityKind::Item && is_firearm_weapon_class(shape) {
                ReplicationMessage::UpdatePositionWeapon(UpdatePositionWeaponMsg {
                    vehicle: pos_veh,
                    muzzles: None,
                })
            } else {
                ReplicationMessage::UpdatePositionVehicle(pos_veh)
            }
            .encode_framed()
            .unwrap();
            assert_eq!(fast_upd, ref_upd, "position update parity failed for {shape}");

            // Health update byte-for-byte parity (Car=63, Boat=60, Vehicle=36, Item subclasses, StaticObject=45)
            let mut fast_hl = Vec::new();
            encode_health_update_into(&obj, None, &mut fast_hl).unwrap();
            let hv = UpdateVehicleMsg::health_update(oid, false, 2, None);
            let ref_hl = match kind {
                EntityKind::Vehicle if is_boat_vehicle_class(shape) => {
                    ReplicationMessage::UpdateTransport(UpdateTransportMsg {
                        vehicle: hv,
                        crew: Some(vec![0u64; 8]),
                        ..Default::default()
                    })
                }
                EntityKind::Vehicle if is_car_vehicle_class(shape) => {
                    ReplicationMessage::UpdateCar(UpdateTransportMsg {
                        vehicle: hv,
                        crew: Some(vec![0u64; 8]),
                        ..Default::default()
                    })
                }
                EntityKind::Vehicle => ReplicationMessage::UpdateVehicle(hv),
                EntityKind::Item => {
                    let item = UpdateInventoryItemMsg {
                        vehicle: hv,
                        ..Default::default()
                    };
                    match item_update_msg_id(shape) {
                        MSG_UPDATE_WEAPON => ReplicationMessage::UpdateWeapon(UpdateWeaponMsg {
                            item,
                            ..Default::default()
                        }),
                        MSG_UPDATE_MAGAZINE => ReplicationMessage::UpdateMagazine(item),
                        MSG_UPDATE_ITEM_TRANSMITTER => {
                            ReplicationMessage::UpdateItemTransmitter(item)
                        }
                        MSG_UPDATE_ITEM_RADIO => ReplicationMessage::UpdateItemRadio(item),
                        _ => ReplicationMessage::UpdateInventoryItem(item),
                    }
                }
                EntityKind::StaticObject => {
                    ReplicationMessage::UpdateEntityAi(UpdateEntityAiMsg {
                        vehicle: hv,
                        ..Default::default()
                    })
                }
                _ => unreachable!(),
            }
            .encode_framed()
            .unwrap();
            assert_eq!(fast_hl, ref_hl, "health update parity failed for {shape}");
        }

        // 4. Transport/Car/Helicopter/Incremental messages roundtrip cleanly via fast encoders.
        let lights_msg =
            ReplicationMessage::UpdateCar(UpdateTransportMsg::lights_update(0x2000_0001, true));
        let lights_wire = lights_msg.encode_framed().unwrap();
        assert_eq!(ReplicationMessage::decode_framed(&lights_wire).unwrap(), lights_msg);

        let crew_msg = ReplicationMessage::UpdateTransport(UpdateTransportMsg::crew_update(
            0x2000_0002,
            vec![0x1000_0001, 0, 0x1000_0002, 0],
        ));
        let crew_wire = crew_msg.encode_framed().unwrap();
        assert_eq!(ReplicationMessage::decode_framed(&crew_wire).unwrap(), crew_msg);

        let inc_msg = ReplicationMessage::UpdatePositionTransportIncremental(
            UpdatePositionTransportIncrementalMsg {
                object_id: 0x2000_0003,
                update_state: Some(vec![1, 2, 3, 4, 5]),
            },
        );
        let inc_wire = inc_msg.encode_framed().unwrap();
        assert_eq!(ReplicationMessage::decode_framed(&inc_wire).unwrap(), inc_msg);

        for payload_len in [3usize, 64] {
            let ai_inc = ReplicationMessage::UpdateEntityAiIncremental(
                UpdateEntityAiIncrementalMsg::script_sync(0x2000_0004, vec![0xAB; payload_len]),
            );
            let ai_wire = ai_inc.encode_framed().unwrap();
            assert_eq!(ReplicationMessage::decode_framed(&ai_wire).unwrap(), ai_inc);
        }

        let heli_create = ReplicationMessage::CreateHelicopter(CreateHelicopterMsg {
            transport: CreateTransportMsg::from_vehicle(CreateVehicleMsg {
                object_id: 0x2000_0010,
                creation_position: Some(pos),
                creation_orientation: Some(orient),
                entity_type: Some("Mi8_Civilian".to_owned()),
                ..Default::default()
            }),
            rotor_speed: Some(0.75),
        });
        let heli_create_wire = heli_create.encode_framed().unwrap();
        let heli_create_dec = ReplicationMessage::decode_framed(&heli_create_wire).unwrap();
        assert_eq!(heli_create_dec.encode_framed().unwrap(), heli_create_wire);
        if let ReplicationMessage::CreateHelicopter(m) = heli_create_dec {
            assert_eq!(m.transport.vehicle.object_id, 0x2000_0010);
            assert_eq!(m.transport.vehicle.creation_position, Some(pos));
            assert!((m.rotor_speed.unwrap() - 0.75).abs() < 0.01);
        } else {
            panic!("expected CreateHelicopter");
        }

        let heli_upd = ReplicationMessage::UpdateHelicopter(UpdateHelicopterMsg {
            transport: UpdateTransportMsg::crew_update(0x2000_0010, vec![0x1000_0001]),
            rotor_speed_wanted: Some(0.9),
            hovering_autopilot: Some(true),
            ..Default::default()
        });
        let heli_upd_wire = heli_upd.encode_framed().unwrap();
        let heli_upd_dec = ReplicationMessage::decode_framed(&heli_upd_wire).unwrap();
        assert_eq!(heli_upd_dec.encode_framed().unwrap(), heli_upd_wire);
        if let ReplicationMessage::UpdateHelicopter(m) = heli_upd_dec {
            assert_eq!(m.transport.crew, Some(vec![0x1000_0001]));
            assert!((m.rotor_speed_wanted.unwrap() - 0.9).abs() < 0.01);
            assert_eq!(m.hovering_autopilot, Some(true));
        } else {
            panic!("expected UpdateHelicopter");
        }

        let heli_pos = ReplicationMessage::UpdatePositionHelicopter(UpdatePositionHelicopterMsg {
            vehicle: UpdatePositionVehicleMsg {
                object_id: 0x2000_0010,
                delta_t: Some(0.05),
                position: Some(pos),
                orientation: Some(orient),
                pos_flags: Some(1),
            },
            main_rotor_wanted: Some(0.5),
            ..Default::default()
        });
        let heli_pos_wire = heli_pos.encode_framed().unwrap();
        let heli_pos_dec = ReplicationMessage::decode_framed(&heli_pos_wire).unwrap();
        assert_eq!(heli_pos_dec.encode_framed().unwrap(), heli_pos_wire);
        if let ReplicationMessage::UpdatePositionHelicopter(m) = heli_pos_dec {
            assert_eq!(m.vehicle.object_id, 0x2000_0010);
            assert_eq!(m.vehicle.position, Some(pos));
            assert_eq!(m.vehicle.pos_flags, Some(1));
            assert!((m.vehicle.delta_t.unwrap() - 0.05).abs() < 0.01);
            assert!((m.main_rotor_wanted.unwrap() - 0.5).abs() < 0.02);
        } else {
            panic!("expected UpdatePositionHelicopter");
        }

        // 5. Moving vehicle child propagation updates both direct (>16) and nested grandchildren,
        //    preserves exact BFS order & SpatialGrid positions, and emits zero stray child updates.
        let mut rt = WorldReplicationRuntime::new(7, 250.0).unwrap();
        rt.register_client(1).unwrap();
        rt.spawn_player(
            1,
            PlayerSpawnRequest {
                full_name: "Driver".to_owned(),
                face: "SurvivorM_Mirek".to_owned(),
                position: [100.0, 10.0, 100.0],
                yaw_radians: 0.0,
                stance: 0,
                snap_to_terrain: false,
            },
            1,
        )
        .unwrap();
        let veh = rt
            .spawn_world_object(
                NetworkObjectSpec {
                    kind: EntityKind::Vehicle,
                    shape: "OffroadHatchback".to_owned(),
                    position: [100.0, 10.0, 100.0],
                    ..Default::default()
                },
                1,
            )
            .unwrap();
        // Attach 20 direct parts/cargo (exceeds 16-item dedup threshold) + 4 nested items in a crate.
        let mut direct_children = Vec::new();
        for i in 0..20 {
            let c = rt
                .spawn_world_object(
                    NetworkObjectSpec {
                        kind: EntityKind::Item,
                        shape: if i == 0 {
                            "WoodenCrate".to_owned()
                        } else {
                            "Apple".to_owned()
                        },
                        position: [100.0, 10.0, 100.0],
                        parent_net_id: Some(veh),
                        ..Default::default()
                    },
                    2,
                )
                .unwrap();
            direct_children.push(c);
        }
        // Test single-parent fast path first (only `veh` has children).
        let pos1 = [140.0, 10.0, 120.0];
        rt.update_entity_transform(veh, pos1, Some(orient), 10)
            .unwrap();
        for &c in &direct_children {
            assert_eq!(rt.registry().get(c).unwrap().position, pos1);
        }

        // Now attach 4 nested items inside `direct_children[0]` (multi-parent >16 BFS path).
        let crate_id = direct_children[0];
        let mut grandchildren = Vec::new();
        for _ in 0..4 {
            let gc = rt
                .spawn_world_object(
                    NetworkObjectSpec {
                        kind: EntityKind::Item,
                        shape: "BandageDressing".to_owned(),
                        position: pos1,
                        parent_net_id: Some(crate_id),
                        ..Default::default()
                    },
                    11,
                )
                .unwrap();
            grandchildren.push(gc);
        }
        let bfs = rt.collect_children_bfs(veh, 100);
        assert_eq!(bfs.len(), 24);
        assert_eq!(&bfs[..20], direct_children.as_slice());
        assert_eq!(&bfs[20..24], grandchildren.as_slice());

        // Move vehicle again; all 24 descendants must move to `pos2` and only `veh` is dirty.
        for _ in 0..20 {
            let _ = rt.tick_replication(0.1, true).unwrap();
        }
        let pos2 = [180.0, 10.0, 150.0];
        rt.update_entity_transform(veh, pos2, Some(orient), 50)
            .unwrap();
        assert_eq!(rt.pending_dirty_count(), 1);
        for &id in &bfs {
            assert_eq!(rt.registry().get(id).unwrap().position, pos2);
        }
        let out = rt.tick_replication(0.2, false).unwrap();
        assert_eq!(
            out[0].unreliable_packets.len(),
            1,
            "only parent vehicle must emit UpdatePositionVehicle(37), never parented children"
        );
    }

    #[test]
    fn item_and_vehicle_updates_match_client_cpp_subclass_message_ids() {
        let mut rt = setup_runtime();
        let pos = [1001.0, 10.0, 1001.0];
        let new_loc = CreateLocation::Ground {
            position: [1002.0, 10.0, 1002.0],
            quat: [0.0, 0.0, 0.0, 1.0],
        };

        for (shape, expected_op0_id, expected_op1_id) in [
            ("AKM", MSG_UPDATE_WEAPON, MSG_UPDATE_POSITION_WEAPON),
            ("MakarovIJ70", MSG_UPDATE_WEAPON, MSG_UPDATE_POSITION_WEAPON),
            ("Mag_IJ70_8Rnd", MSG_UPDATE_MAGAZINE, MSG_UPDATE_POSITION_VEHICLE),
            ("Ammo_9x19", MSG_UPDATE_MAGAZINE, MSG_UPDATE_POSITION_VEHICLE),
            ("PersonalRadio", MSG_UPDATE_ITEM_TRANSMITTER, MSG_UPDATE_POSITION_VEHICLE),
            ("BaseRadio", MSG_UPDATE_ITEM_TRANSMITTER, MSG_UPDATE_POSITION_VEHICLE),
            ("Megaphone", MSG_UPDATE_ITEM_TRANSMITTER, MSG_UPDATE_POSITION_VEHICLE),
            ("Radio", MSG_UPDATE_ITEM_RADIO, MSG_UPDATE_POSITION_VEHICLE),
            ("Apple", MSG_UPDATE_INVENTORY_ITEM, MSG_UPDATE_POSITION_VEHICLE),
            ("AmmoBox_9x19_25rnd", MSG_UPDATE_INVENTORY_ITEM, MSG_UPDATE_POSITION_VEHICLE),
            ("M67Grenade", MSG_UPDATE_INVENTORY_ITEM, MSG_UPDATE_POSITION_VEHICLE),
            ("BandageDressing", MSG_UPDATE_INVENTORY_ITEM, MSG_UPDATE_POSITION_VEHICLE),
        ] {
            let nid = rt
                .spawn_world_object(
                    NetworkObjectSpec {
                        kind: EntityKind::Item,
                        shape: shape.to_owned(),
                        position: pos,
                        ..Default::default()
                    },
                    10,
                )
                .unwrap();
            let obj = rt.registry().get(nid).unwrap().clone();
            let mut hl = Vec::new();
            encode_health_update_into(&obj, None, &mut hl).unwrap();
            let decoded_hl = decode_framed(&hl).unwrap();
            assert_eq!(
                decoded_hl.msg_type(),
                expected_op0_id,
                "health update msg id mismatch for {shape}"
            );

            let mut up = Vec::new();
            encode_update_for_object_into(&obj, &mut up).unwrap();
            let decoded_up = decode_framed(&up).unwrap();
            assert_eq!(
                decoded_up.msg_type(),
                expected_op1_id,
                "position update msg id mismatch for {shape}"
            );

            let mv = rt.move_inventory_item(nid, new_loc.clone(), 20).unwrap();
            let decoded_mv = decode_framed(&mv).unwrap();
            assert_eq!(
                decoded_mv.msg_type(),
                expected_op0_id,
                "move_inventory_item msg id mismatch for {shape}"
            );
        }

        for (veh_shape, expected_msg_id) in [
            ("OffroadHatchback", crate::replication_wire::MSG_UPDATE_CAR),
            ("Boat_01_Color1", crate::replication_wire::MSG_UPDATE_TRANSPORT),
        ] {
            let nid = rt
                .spawn_world_object(
                    NetworkObjectSpec {
                        kind: EntityKind::Vehicle,
                        shape: veh_shape.to_owned(),
                        position: pos,
                        ..Default::default()
                    },
                    30,
                )
                .unwrap();
            let obj = rt.registry().get(nid).unwrap().clone();
            let mut hl = Vec::new();
            encode_health_update_into(&obj, None, &mut hl).unwrap();
            let decoded = decode_framed(&hl).unwrap();
            assert_eq!(decoded.msg_type(), expected_msg_id);
            match decoded {
                ReplicationMessage::UpdateCar(m) | ReplicationMessage::UpdateTransport(m) => {
                    let crew = m.crew.expect("Transport::TransferMsg requires crew");
                    assert!(crew.len() >= 4, "crew buffer must cover all vehicle seats");
                }
                other => panic!("unexpected vehicle health message: {other:?}"),
            }
        }
    }

    #[test]
    fn dynamic_event_building_structures_encode_as_create_building_never_entity_ai() {
        let mut rt = setup_runtime();
        let pos = [1005.0, 10.0, 1005.0];
        for (idx, (kind, shape)) in [
            (EntityKind::Building, "Land_Container_1Bo_DE"),
            (EntityKind::StaticObject, "Land_Container_1Bo_DE"),
        ]
        .into_iter()
        .enumerate()
        {
            let nid = rt
                .spawn_world_object(
                    NetworkObjectSpec {
                        kind,
                        shape: shape.to_owned(),
                        position: [pos[0] + idx as f32 * 2.0, pos[1], pos[2]],
                        ..Default::default()
                    },
                    10 + idx as u64,
                )
                .unwrap();
            let obj = rt.registry().get(nid).unwrap().clone();
            let mut pkt = Vec::new();
            encode_create_for_object_into(&obj, None, None, None, None, None, 0, &mut pkt)
                .unwrap();
            match decode_framed(&pkt).unwrap() {
                ReplicationMessage::CreateBuilding(msg) => {
                    assert_eq!(msg.vehicle.entity_type.as_deref(), Some(shape));
                    assert!(
                        msg.door_states.as_ref().is_some_and(|d| d.len() >= 8),
                        "CreateBuilding must include doorStates >= 8 bytes for {shape}"
                    );
                }
                other => panic!("expected CreateBuilding for {kind:?} {shape}, got {other:?}"),
            }
        }

        let planks = rt
            .spawn_world_object(
                NetworkObjectSpec {
                    kind: EntityKind::Item,
                    shape: "PileOfWoodenPlanks".to_owned(),
                    position: [pos[0] + 6.0, pos[1], pos[2]],
                    ..Default::default()
                },
                20,
            )
            .unwrap();
        let planks_obj = rt.registry().get(planks).unwrap().clone();
        let mut planks_pkt = Vec::new();
        encode_create_for_object_into(
            &planks_obj,
            None,
            None,
            None,
            None,
            None,
            0,
            &mut planks_pkt,
        )
        .unwrap();
        assert!(matches!(
            decode_framed(&planks_pkt).unwrap(),
            ReplicationMessage::CreateEntityAi(_)
        ));
    }

    #[test]
    fn nasdara_130_foods_and_achar_have_retail_default_quantities() {
        let achar = default_item_quantity_for_classname("Achar").expect("Achar qty");
        assert_eq!(achar.quantity, 300.0);
        assert_eq!(achar.quantity_max, 300.0);
        assert_eq!(achar.layout, ItemNetSyncLayout::EdibleNoFoodStage);

        let crackers = default_item_quantity_for_classname("SpicyCrackers").expect("SpicyCrackers");
        assert_eq!(crackers.quantity_max, 50.0);
        let salty = default_item_quantity_for_classname("SaltyMix").expect("SaltyMix");
        assert_eq!(salty.quantity_max, 50.0);
        let figs = default_item_quantity_for_classname("Figs").expect("Figs");
        assert_eq!(figs.quantity_max, 50.0);
        assert_eq!(figs.layout, ItemNetSyncLayout::EdibleFoodStage);
        let ayran = default_item_quantity_for_classname("Ayran").expect("Ayran");
        assert_eq!(ayran.quantity_max, 250.0);
        let cereal = default_item_quantity_for_classname("BoxCerealCrunchin").expect("Cereal");
        assert_eq!(cereal.quantity_max, 250.0);
    }

    #[test]
    fn damaged_magazine_emits_three_separate_reliable_packets_via_create_cache() {
        let mut rt = setup_runtime();
        let mag = rt
            .spawn_world_object(
                NetworkObjectSpec {
                    kind: EntityKind::Item,
                    shape: "Mag_IJ70_8Rnd".to_owned(),
                    position: [1005.0, 10.0, 1005.0],
                    ..Default::default()
                },
                10,
            )
            .unwrap();
        let mag_oid = rt.registry().get(mag).unwrap().object_id;
        rt.set_entity_health(mag, 2, false, 15).unwrap();
        rt.set_magazine_ammo_sync(mag, 5, "Bullet_380", 0.5, 20)
            .unwrap();

        let mut reliable = Vec::new();
        for step in 0..5 {
            let batches = rt
                .tick_replication(1.0 + f64::from(step) * 0.05, step == 0)
                .unwrap();
            reliable.extend(batches[0].reliable_packets.iter().cloned());
        }
        let mag_pkts: Vec<ReplicationMessage> = reliable
            .iter()
            .filter_map(|p| decode_framed(p).ok())
            .filter(|m| match m {
                ReplicationMessage::CreateEntityAi(c) => c.vehicle.object_id == mag_oid,
                ReplicationMessage::UpdateMagazine(u) => u.vehicle.object_id == mag_oid,
                _ => false,
            })
            .collect();
        assert_eq!(
            mag_pkts.len(),
            3,
            "expected CreateEntityAI, UpdateMagazine(health), and UpdateMagazine(ammo) as 3 separate packets, got {mag_pkts:?}"
        );
        assert!(matches!(mag_pkts[0], ReplicationMessage::CreateEntityAi(_)));
        assert!(matches!(
            &mag_pkts[1],
            ReplicationMessage::UpdateMagazine(u) if u.vehicle.global_health_level == Some(2) && u.ammo.is_none()
        ));
        assert!(matches!(
            &mag_pkts[2],
            ReplicationMessage::UpdateMagazine(u) if u.ammo.as_ref().is_some_and(|a| a.len() == 5)
        ));
    }
}
