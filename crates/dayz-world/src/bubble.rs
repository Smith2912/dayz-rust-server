//! Spatial grid & `NetworkBubble` / `SyncJIP` evaluator matching `.423`
//! `0x140837940`, `0x140855E80`, `0x140859DF0`, and `0x140832BF0..0x140833640`.

use crate::entity::{EntityKind, EntityRegistry, NetworkObject};
use crate::fast_hash::{FxHashMap, FxHashSet, fx_hash_u64};
use crate::net_id::NetId;
use std::collections::VecDeque;
use std::fmt;

/// Default bubble radius in meters (`[0x141655700]`, squared = `400.0`).
pub const DEFAULT_BUBBLE_RADIUS: f32 = 20.0;

/// Minimum squared movement distance before triggering a refresh (`0x140859DF0`).
pub const REFRESH_DIST_SQ_THRESHOLD: f32 = 100.0;

/// Minimum elapsed time in seconds before triggering a periodic refresh (`0x140859DF0`).
pub const REFRESH_INTERVAL_SECS: f64 = 3.0;

/// Per-tick deferred sync flush divisor (`1/5` of pending budget at `0x140832BF0`).
pub const DEFERRED_SYNC_DIVISOR: usize = 5;

const MAX_HIERARCHY_DEPTH: usize = 16;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BubbleError {
    InvalidRadius,
    InvalidCellSize,
    NonFiniteCoordinate,
}

impl fmt::Display for BubbleError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidRadius => f.write_str("bubble radius must be finite and > 0"),
            Self::InvalidCellSize => f.write_str("spatial grid cell size must be finite and > 0"),
            Self::NonFiniteCoordinate => f.write_str("non-finite coordinate in bubble query"),
        }
    }
}

impl std::error::Error for BubbleError {}

#[inline]
fn pack_cell_key(cx: i32, cz: i32) -> u64 {
    ((cx as u32 as u64) << 32) | (cz as u32 as u64)
}

#[derive(Debug, Clone, Default)]
struct SpatialCell {
    ids: Vec<NetId>,
    positions: Vec<[f32; 3]>,
}

/// Uniform 2D `(x, z)` spatial index for accelerating bubble neighborhood lookups.
#[derive(Debug, Clone)]
pub struct SpatialGrid {
    cell_size: f32,
    inv_cell_size: f32,
    cells: FxHashMap<u64, SpatialCell>,
    entity_cells: FxHashMap<NetId, (u64, u32)>,
}

impl Default for SpatialGrid {
    fn default() -> Self {
        Self::new(DEFAULT_BUBBLE_RADIUS).expect("default cell size is valid")
    }
}

impl SpatialGrid {
    pub fn new(cell_size: f32) -> Result<Self, BubbleError> {
        if !cell_size.is_finite() || cell_size <= 0.0 {
            return Err(BubbleError::InvalidCellSize);
        }
        Ok(Self {
            cell_size,
            inv_cell_size: 1.0 / cell_size,
            cells: FxHashMap::default(),
            entity_cells: FxHashMap::default(),
        })
    }

    #[inline]
    pub fn cell_size(&self) -> f32 {
        self.cell_size
    }

    /// Number of currently occupied spatial grid cells.
    #[inline]
    pub fn cell_count(&self) -> usize {
        self.cells.len()
    }

    #[inline]
    pub fn cell_for(&self, x: f32, z: f32) -> Result<(i32, i32), BubbleError> {
        if !x.is_finite() || !z.is_finite() {
            return Err(BubbleError::NonFiniteCoordinate);
        }
        let cx = (x * self.inv_cell_size)
            .floor()
            .clamp(i32::MIN as f32, i32::MAX as f32) as i32;
        let cz = (z * self.inv_cell_size)
            .floor()
            .clamp(i32::MIN as f32, i32::MAX as f32) as i32;
        Ok((cx, cz))
    }

    #[inline]
    fn remove_from_cell(&mut self, key: u64, slot: usize) {
        if let Some(cell) = self.cells.get_mut(&key) {
            let moved_id = if slot + 1 < cell.ids.len() {
                cell.ids.last().copied()
            } else {
                None
            };
            cell.ids.swap_remove(slot);
            cell.positions.swap_remove(slot);
            if cell.ids.is_empty() {
                self.cells.remove(&key);
            }
            if let Some(moved) = moved_id
                && let Some(entry) = self.entity_cells.get_mut(&moved)
            {
                entry.1 = slot as u32;
            }
        }
    }

    pub fn upsert(&mut self, net_id: NetId, position: [f32; 3]) -> Result<(), BubbleError> {
        let (cx, cz) = self.cell_for(position[0], position[2])?;
        let key = pack_cell_key(cx, cz);
        if let Some(&(old_key, old_slot)) = self.entity_cells.get(&net_id) {
            if old_key == key {
                if let Some(cell) = self.cells.get_mut(&key) {
                    cell.positions[old_slot as usize] = position;
                }
                return Ok(());
            }
            self.remove_from_cell(old_key, old_slot as usize);
            let cell = self.cells.entry(key).or_default();
            let new_slot = cell.ids.len() as u32;
            cell.ids.push(net_id);
            cell.positions.push(position);
            if let Some(entry) = self.entity_cells.get_mut(&net_id) {
                *entry = (key, new_slot);
            }
        } else {
            let cell = self.cells.entry(key).or_default();
            let new_slot = cell.ids.len() as u32;
            cell.ids.push(net_id);
            cell.positions.push(position);
            self.entity_cells.insert(net_id, (key, new_slot));
        }
        Ok(())
    }

    pub fn remove(&mut self, net_id: NetId) -> bool {
        let Some((old_key, old_slot)) = self.entity_cells.remove(&net_id) else {
            return false;
        };
        self.remove_from_cell(old_key, old_slot as usize);
        true
    }

    /// Rebuild grid index from all active entities in `registry`.
    pub fn rebuild_from_registry(&mut self, registry: &EntityRegistry) -> Result<(), BubbleError> {
        self.cells.clear();
        self.entity_cells.clear();
        for obj in registry.iter_active() {
            self.upsert(obj.net_id, obj.position)?;
        }
        Ok(())
    }

    /// Borrow all indexed `NetId`s inside grid cell `(cx, cz)` with zero allocation.
    #[inline]
    pub fn cell_entities(&self, cx: i32, cz: i32) -> &[NetId] {
        self.cells
            .get(&pack_cell_key(cx, cz))
            .map_or(&[], |c| c.ids.as_slice())
    }

    /// Visit each occupied cell overlapping `[center - radius, center + radius]` directly without
    /// intermediate copying, passing its parallel `(ids, positions)` slices of equal length.
    #[inline]
    pub(crate) fn for_each_cell_in_radius(
        &self,
        center: [f32; 3],
        radius: f32,
        mut f: impl FnMut(&[NetId], &[[f32; 3]]),
    ) -> Result<(), BubbleError> {
        if !radius.is_finite() || radius <= 0.0 {
            return Err(BubbleError::InvalidRadius);
        }
        let (min_cx, min_cz) = self.cell_for(center[0] - radius, center[2] - radius)?;
        let (max_cx, max_cz) = self.cell_for(center[0] + radius, center[2] + radius)?;
        for cz in min_cz..=max_cz {
            for cx in min_cx..=max_cx {
                if let Some(cell) = self.cells.get(&pack_cell_key(cx, cz)) {
                    let n = cell.ids.len().min(cell.positions.len());
                    f(&cell.ids[..n], &cell.positions[..n]);
                }
            }
        }
        Ok(())
    }

    /// Populate `out` with candidate `NetId`s from all grid cells overlapping `[center - radius, center + radius]`.
    pub fn query_candidates_into(
        &self,
        center: [f32; 3],
        radius: f32,
        out: &mut Vec<NetId>,
    ) -> Result<(), BubbleError> {
        out.clear();
        self.for_each_cell_in_radius(center, radius, |ids, _| {
            out.extend_from_slice(ids);
        })
    }

    /// Return candidate `NetId`s from all grid cells overlapping `[center - radius, center + radius]`.
    pub fn query_candidates(
        &self,
        center: [f32; 3],
        radius: f32,
    ) -> Result<Vec<NetId>, BubbleError> {
        let mut out = Vec::with_capacity(64);
        self.query_candidates_into(center, radius, &mut out)?;
        Ok(out)
    }

    pub fn len(&self) -> usize {
        self.entity_cells.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entity_cells.is_empty()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeferredSyncKind {
    BubbleEnter,
    SyncJip,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DeferredSyncItem {
    pub net_id: NetId,
    pub kind: DeferredSyncKind,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct BubbleTickOutcome {
    pub refreshed: bool,
    pub entered: Vec<NetId>,
    pub left: Vec<NetId>,
    pub deferred_flushed: Vec<DeferredSyncItem>,
}

#[derive(Debug, Clone, Copy, Default)]
struct EpochMarkSlot {
    key: u64,
    epoch: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MarkResult {
    AlreadyDesired,
    KeptKnown,
    NewlyEntered,
}

/// Reusable per-worker L1-resident 2-epoch table & scratch vectors for zero-`HashSet` bubble refresh diffs.
///
/// Each refresh allocates two consecutive epoch stamps `(epoch_known, epoch_seen = epoch_known + 1)`:
/// 1. Existing `known_objects` are linearly inserted with `epoch_known`, recording their table indices
///    in `known_slots` (single sequential scan; zero random `known_objects` probes).
/// 2. Desired entities from `SpatialGrid` / hierarchy BFS probe the L1 table:
///    - `slot.epoch == epoch_seen` -> duplicate, ignored
///    - `slot.epoch == epoch_known` -> still in bubble; promoted to `epoch_seen` in 1 L1 write
///    - `slot.epoch < epoch_known` -> newly entered; written as `epoch_seen` and pushed to `entered_out`
/// 3. Left entities are found by linearly reading `slots[idx].epoch == epoch_known` over `known_slots`
///    (zero hash probes).
/// 4. Only the `(entered, left)` delta mutates `ClientBubble::known_objects`.
/// Upper bound on monotonic `NetId` range for the direct `u16` epoch array (`65,536 * 2B = 128 KiB`).
/// Above this span, `BubbleRefreshScratch` falls back transparently to its open-addressed L1 epoch table.
const DIRECT_EPOCH_MAX_LEN: usize = 65_536;

#[derive(Debug, Clone, Default)]
pub(crate) struct BubbleRefreshScratch {
    slots: Vec<EpochMarkSlot>,
    mask: usize,
    epoch: u32,
    active_len: usize,
    grew: bool,
    known_slots: Vec<u32>,
    direct_epochs: Vec<u16>,
    direct_epoch: u16,
    bfs_stack: Vec<(NetId, usize)>,
    high_priority_buf: Vec<NetId>,
    left_set_buf: FxHashSet<NetId>,
}

impl BubbleRefreshScratch {
    #[inline]
    fn begin_direct(&mut self, next_id: usize) -> (u16, u16) {
        self.bfs_stack.clear();
        let wanted = next_id.next_power_of_two().clamp(64, DIRECT_EPOCH_MAX_LEN);
        if self.direct_epochs.len() < wanted {
            self.direct_epochs.clear();
            self.direct_epochs.resize(wanted, 0);
            self.direct_epoch = 2;
            return (1, 2);
        }
        if self.direct_epoch >= u16::MAX - 2 {
            self.direct_epochs.fill(0);
            self.direct_epoch = 2;
            return (1, 2);
        }
        let epoch_known = self.direct_epoch + 1;
        let epoch_seen = self.direct_epoch + 2;
        self.direct_epoch = epoch_seen;
        (epoch_known, epoch_seen)
    }

    #[inline]
    fn begin(&mut self, expected_entries: usize) -> (u32, u32) {
        self.known_slots.clear();
        self.bfs_stack.clear();
        self.active_len = 0;
        self.grew = false;
        let wanted = expected_entries
            .saturating_mul(2)
            .saturating_add(16)
            .next_power_of_two()
            .max(64);
        if self.slots.len() < wanted {
            self.slots.clear();
            self.slots.resize(wanted, EpochMarkSlot::default());
            self.mask = wanted - 1;
            self.epoch = 2;
            return (1, 2);
        }
        self.mask = self.slots.len() - 1;
        if self.epoch >= u32::MAX - 2 {
            for slot in &mut self.slots {
                slot.epoch = 0;
            }
            self.epoch = 2;
            return (1, 2);
        }
        let epoch_known = self.epoch + 1;
        let epoch_seen = self.epoch + 2;
        self.epoch = epoch_seen;
        (epoch_known, epoch_seen)
    }

    #[cold]
    fn grow(&mut self, epoch_known: u32, epoch_seen: u32) {
        self.grew = true;
        let new_cap = (self.slots.len().saturating_mul(2)).max(64);
        let new_mask = new_cap - 1;
        let mut new_slots = vec![EpochMarkSlot::default(); new_cap];
        for slot in &self.slots {
            if slot.epoch >= epoch_known {
                debug_assert!(slot.epoch == epoch_known || slot.epoch == epoch_seen);
                let mut pos = (fx_hash_u64(slot.key) as usize) & new_mask;
                while new_slots[pos].epoch >= epoch_known {
                    pos = (pos + 1) & new_mask;
                }
                new_slots[pos] = *slot;
            }
        }
        self.slots = new_slots;
        self.mask = new_mask;
    }

    #[inline]
    fn insert_known(&mut self, raw: u64, epoch_known: u32, epoch_seen: u32) {
        if self.active_len.saturating_mul(2) >= self.slots.len() {
            self.grow(epoch_known, epoch_seen);
        }
        let mask = self.mask;
        let mut pos = (fx_hash_u64(raw) as usize) & mask;
        loop {
            let slot = &mut self.slots[pos];
            if slot.epoch < epoch_known {
                slot.key = raw;
                slot.epoch = epoch_known;
                self.active_len += 1;
                self.known_slots.push(pos as u32);
                return;
            }
            if slot.key == raw {
                self.known_slots.push(pos as u32);
                return;
            }
            pos = (pos + 1) & mask;
        }
    }

    #[inline]
    fn mark_desired(&mut self, raw: u64, epoch_known: u32, epoch_seen: u32) -> MarkResult {
        if self.active_len.saturating_mul(2) >= self.slots.len() {
            self.grow(epoch_known, epoch_seen);
        }
        let mask = self.mask;
        let mut pos = (fx_hash_u64(raw) as usize) & mask;
        loop {
            let slot = &mut self.slots[pos];
            if slot.epoch < epoch_known {
                slot.key = raw;
                slot.epoch = epoch_seen;
                self.active_len += 1;
                return MarkResult::NewlyEntered;
            }
            if slot.key == raw {
                if slot.epoch == epoch_seen {
                    return MarkResult::AlreadyDesired;
                }
                slot.epoch = epoch_seen;
                return MarkResult::KeptKnown;
            }
            pos = (pos + 1) & mask;
        }
    }

    #[inline]
    fn is_seen(&self, raw: u64, epoch_known: u32, epoch_seen: u32) -> bool {
        let mask = self.mask;
        let mut pos = (fx_hash_u64(raw) as usize) & mask;
        loop {
            let slot = self.slots[pos];
            if slot.epoch < epoch_known {
                return false;
            }
            if slot.key == raw {
                return slot.epoch == epoch_seen;
            }
            pos = (pos + 1) & mask;
        }
    }
}

/// Per-client `NetworkBubble` / `SyncJIP` state (`0x140837940`).
#[derive(Debug, Clone)]
pub struct ClientBubble {
    client_dpnid: u32,
    center: [f32; 3],
    last_refresh_center: [f32; 3],
    last_refresh_time_secs: f64,
    initialized: bool,
    radius: f32,
    controlled_object: Option<NetId>,
    known_objects: FxHashSet<NetId>,
    /// Contiguous dense mirror of `known_objects` for prefetch-friendly Phase 1/3 refresh scans
    /// (half the L2 footprint of scanning a sparse `FxHashSet` bucket table).
    known_list: Vec<NetId>,
    deferred_sync_queue: VecDeque<DeferredSyncItem>,
    deferred_queued: FxHashSet<NetId>,
    /// Lazy fallback scratch used only when standalone callers invoke `tick_sync`/`tick_sync_into`
    /// directly without a per-worker [`BubbleRefreshScratch`] (stays `None` in `WorldReplicationRuntime`).
    fallback_scratch: Option<Box<BubbleRefreshScratch>>,
}

impl ClientBubble {
    pub fn new(client_dpnid: u32, radius: f32) -> Result<Self, BubbleError> {
        if !radius.is_finite() || radius <= 0.0 {
            return Err(BubbleError::InvalidRadius);
        }
        Ok(Self {
            client_dpnid,
            center: [0.0, 0.0, 0.0],
            last_refresh_center: [0.0, 0.0, 0.0],
            last_refresh_time_secs: 0.0,
            initialized: false,
            radius,
            controlled_object: None,
            known_objects: FxHashSet::default(),
            known_list: Vec::new(),
            deferred_sync_queue: VecDeque::new(),
            deferred_queued: FxHashSet::default(),
            fallback_scratch: None,
        })
    }

    pub fn with_default_radius(client_dpnid: u32) -> Self {
        Self::new(client_dpnid, DEFAULT_BUBBLE_RADIUS).expect("default radius is valid")
    }

    pub fn client_dpnid(&self) -> u32 {
        self.client_dpnid
    }

    pub fn center(&self) -> [f32; 3] {
        self.center
    }

    pub fn radius(&self) -> f32 {
        self.radius
    }

    pub fn set_radius(&mut self, radius: f32) -> Result<(), BubbleError> {
        if !radius.is_finite() || radius <= 0.0 {
            return Err(BubbleError::InvalidRadius);
        }
        if self.radius != radius {
            self.initialized = false;
            self.radius = radius;
        }
        Ok(())
    }

    pub fn controlled_object(&self) -> Option<NetId> {
        self.controlled_object
    }

    pub fn set_controlled_object(&mut self, net_id: Option<NetId>) {
        if self.controlled_object != net_id {
            self.initialized = false;
            self.controlled_object = net_id;
        }
    }

    pub fn known_objects(&self) -> &FxHashSet<NetId> {
        &self.known_objects
    }

    /// Returns `true` if `net_id` is still known to or queued for this client bubble.
    #[inline]
    pub fn tracks_object(&self, net_id: NetId) -> bool {
        self.known_objects.contains(&net_id)
            || (!self.deferred_queued.is_empty() && self.deferred_queued.contains(&net_id))
    }

    /// Returns `true` iff `net_id` is in `known_objects` AND its `Create*` packet has already
    /// been flushed out of `deferred_sync_queue` (so the client actually holds the entity).
    #[inline]
    pub fn is_entity_created(&self, net_id: NetId) -> bool {
        self.known_objects.contains(&net_id)
            && (self.deferred_queued.is_empty() || !self.deferred_queued.contains(&net_id))
    }

    pub fn deferred_pending(&self) -> usize {
        self.deferred_sync_queue.len()
    }

    /// Retained capacity of the deferred creation queue.
    #[inline]
    pub fn deferred_capacity(&self) -> usize {
        self.deferred_sync_queue.capacity()
    }

    /// `0x140859DF0`: refresh when distance-squared >= 100.0 or elapsed time >= 3.0s (or first run).
    pub fn should_refresh(&self, center: [f32; 3], now_secs: f64) -> Result<bool, BubbleError> {
        if !center.iter().all(|v| v.is_finite()) || !now_secs.is_finite() {
            return Err(BubbleError::NonFiniteCoordinate);
        }
        if !self.initialized {
            return Ok(true);
        }
        let d2 = dist_sq_3d(center, self.last_refresh_center);
        let elapsed = now_secs - self.last_refresh_time_secs;
        Ok(d2 >= REFRESH_DIST_SQ_THRESHOLD || elapsed >= REFRESH_INTERVAL_SECS)
    }

    /// `ShouldObjectBeInBubble` (`0x140855E80`): active object within `radius^2`,
    /// controlled by this client, or attached/parented to an object inside the bubble.
    pub fn should_object_be_in_bubble(&self, net_id: NetId, registry: &EntityRegistry) -> bool {
        let radius_sq = self.radius * self.radius;
        let mut cur_id = Some(net_id);
        for _ in 0..MAX_HIERARCHY_DEPTH {
            let Some(id) = cur_id else {
                return false;
            };
            let Some(obj) = registry.get(id) else {
                return false;
            };
            if !obj.is_active() {
                return false;
            }
            if Some(id) == self.controlled_object {
                return true;
            }
            if dist_sq_3d(obj.position, self.center) <= radius_sq {
                return true;
            }
            cur_id = obj.parent_net_id;
        }
        false
    }

    /// Zero-allocation counterpart to [`Self::tick_sync`] writing into caller-reused output vectors.
    /// Returns `true` iff a bubble refresh occurred on this tick.
    #[allow(clippy::too_many_arguments)]
    pub fn tick_sync_into(
        &mut self,
        new_center: [f32; 3],
        now_secs: f64,
        registry: &EntityRegistry,
        grid: Option<&SpatialGrid>,
        force_refresh: bool,
        entered_out: &mut Vec<NetId>,
        left_out: &mut Vec<NetId>,
        deferred_flushed_out: &mut Vec<DeferredSyncItem>,
    ) -> Result<bool, BubbleError> {
        let mut scratch = self
            .fallback_scratch
            .take()
            .unwrap_or_else(|| Box::new(BubbleRefreshScratch::default()));
        let res = self.tick_sync_with_scratch_into(
            new_center,
            now_secs,
            registry,
            grid,
            force_refresh,
            false,
            entered_out,
            left_out,
            deferred_flushed_out,
            &mut scratch,
        );
        self.fallback_scratch = Some(scratch);
        res
    }

    /// Internal runtime fast path sharing a per-worker [`BubbleRefreshScratch`] across clients.
    /// When `active_grid_trusted` is `true`, the caller guarantees every entry currently stored in
    /// `grid` corresponds to an active (`NetworkObject::is_active`) entity in `registry`.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn tick_sync_with_scratch_into(
        &mut self,
        new_center: [f32; 3],
        now_secs: f64,
        registry: &EntityRegistry,
        grid: Option<&SpatialGrid>,
        force_refresh: bool,
        active_grid_trusted: bool,
        entered_out: &mut Vec<NetId>,
        left_out: &mut Vec<NetId>,
        deferred_flushed_out: &mut Vec<DeferredSyncItem>,
        scratch: &mut BubbleRefreshScratch,
    ) -> Result<bool, BubbleError> {
        if !new_center[0].is_finite()
            || !new_center[1].is_finite()
            || !new_center[2].is_finite()
            || !now_secs.is_finite()
        {
            return Err(BubbleError::NonFiniteCoordinate);
        }
        self.center = new_center;
        entered_out.clear();
        left_out.clear();
        deferred_flushed_out.clear();

        let do_refresh = force_refresh
            || !self.initialized
            || dist_sq_3d(new_center, self.last_refresh_center) >= REFRESH_DIST_SQ_THRESHOLD
            || (now_secs - self.last_refresh_time_secs) >= REFRESH_INTERVAL_SECS;

        let mut owned_priority_count = 0usize;
        if do_refresh {
            self.initialized = true;
            self.last_refresh_center = new_center;
            self.last_refresh_time_secs = now_secs;

            self.refresh_diff_into(
                registry,
                grid,
                active_grid_trusted,
                entered_out,
                left_out,
                scratch,
            )?;

            if !entered_out.is_empty() {
                if entered_out.len() > 1 {
                    entered_out.sort_unstable();
                }
                self.known_objects.reserve(entered_out.len());
                self.known_list.reserve(entered_out.len());
                self.deferred_sync_queue.reserve(entered_out.len());
                self.deferred_queued.reserve(entered_out.len());
                scratch.high_priority_buf.clear();
                for &id in entered_out.iter() {
                    if self.known_objects.insert(id) {
                        self.known_list.push(id);
                    }
                    let is_owned = is_owned_by_controlled(id, self.controlled_object, registry);
                    let is_actor = Some(id) != self.controlled_object
                        && registry.get(id).is_some_and(|obj| {
                            matches!(obj.kind, EntityKind::DayZCreature | EntityKind::DayZPlayer)
                        });
                    if is_owned {
                        owned_priority_count += 1;
                    }
                    if is_actor || is_owned {
                        scratch.high_priority_buf.push(id);
                    } else if self.deferred_queued.insert(id) {
                        self.deferred_sync_queue.push_back(DeferredSyncItem {
                            net_id: id,
                            kind: DeferredSyncKind::BubbleEnter,
                        });
                    }
                }
                for &id in scratch.high_priority_buf.iter().rev() {
                    if self.deferred_queued.insert(id) {
                        self.deferred_sync_queue.push_front(DeferredSyncItem {
                            net_id: id,
                            kind: DeferredSyncKind::BubbleEnter,
                        });
                    }
                }
            }

            if !left_out.is_empty() {
                if left_out.len() > 1 {
                    left_out.sort_unstable();
                }
                for &left_id in left_out.iter() {
                    self.known_objects.remove(&left_id);
                }
                if !self.deferred_sync_queue.is_empty() {
                    if left_out.len() == 1 {
                        let left_id = left_out[0];
                        if self.deferred_queued.remove(&left_id) {
                            self.deferred_sync_queue
                                .retain(|item| item.net_id != left_id);
                        }
                    } else {
                        scratch.left_set_buf.clear();
                        for &left_id in left_out.iter() {
                            if self.deferred_queued.remove(&left_id) {
                                scratch.left_set_buf.insert(left_id);
                            }
                        }
                        if !scratch.left_set_buf.is_empty() {
                            let left_set = &scratch.left_set_buf;
                            self.deferred_sync_queue
                                .retain(|item| !left_set.contains(&item.net_id));
                        }
                    }
                }
            }
            debug_assert_eq!(self.known_list.len(), self.known_objects.len());
        }

        // Deferred sync flush (`0x140832BF0..0x140833640`): 1/5 of pending budget per tick,
        // expanded when needed so newly spawned local player clothing/cargo flush on tick 1.
        let pending = self.deferred_sync_queue.len();
        if pending > 0 {
            let cap = deferred_flush_cap(pending)
                .max(owned_priority_count)
                .min(pending);
            deferred_flushed_out.reserve(cap);
            for _ in 0..cap {
                if let Some(item) = self.deferred_sync_queue.pop_front() {
                    self.deferred_queued.remove(&item.net_id);
                    deferred_flushed_out.push(item);
                }
            }
        }

        Ok(do_refresh)
    }

    /// Run `SyncJIP` / bubble evaluation and flush up to `1/5` of the deferred sync queue.
    pub fn tick_sync(
        &mut self,
        new_center: [f32; 3],
        now_secs: f64,
        registry: &EntityRegistry,
        grid: Option<&SpatialGrid>,
        force_refresh: bool,
    ) -> Result<BubbleTickOutcome, BubbleError> {
        let mut outcome = BubbleTickOutcome::default();
        outcome.refreshed = self.tick_sync_into(
            new_center,
            now_secs,
            registry,
            grid,
            force_refresh,
            &mut outcome.entered,
            &mut outcome.left,
            &mut outcome.deferred_flushed,
        )?;
        Ok(outcome)
    }

    /// Zero-hash direct-indexed `u16` epoch array refresh diff for `active_grid_trusted` runtimes
    /// whose monotonic `NetId` ceiling fits within `DIRECT_EPOCH_MAX_LEN` (<= 128 KiB, ~1 KiB on 240p).
    #[inline]
    fn refresh_diff_direct_into(
        &mut self,
        registry: &EntityRegistry,
        g: &SpatialGrid,
        next_id: usize,
        entered_out: &mut Vec<NetId>,
        left_out: &mut Vec<NetId>,
        scratch: &mut BubbleRefreshScratch,
    ) -> Result<(), BubbleError> {
        let known_len = self.known_list.len();
        let (epoch_known, epoch_seen) = scratch.begin_direct(next_id);
        let direct = scratch.direct_epochs.as_mut_slice();

        // Phase 1: Stamp all previously-known entities with `epoch_known` (1 L1 write each, zero hashing).
        for &id in &self.known_list {
            if let Some(slot) = direct.get_mut(id.raw() as usize) {
                *slot = epoch_known;
            }
        }

        // Phase 2: Scan contiguous SoA SpatialGrid positions and stamp `epoch_seen` directly.
        let center = self.center;
        let cx = center[0];
        let cy = center[1];
        let cz = center[2];
        let radius_sq = self.radius * self.radius;
        let controlled = self.controlled_object;

        if !registry.has_any_children() {
            g.for_each_cell_in_radius(center, self.radius, |ids, positions| {
                for i in 0..positions.len() {
                    let p = positions[i];
                    let dx = p[0] - cx;
                    let dy = p[1] - cy;
                    let dz = p[2] - cz;
                    if dx * dx + dy * dy + dz * dz <= radius_sq {
                        let id = ids[i];
                        if let Some(slot) = direct.get_mut(id.raw() as usize) {
                            let prev = *slot;
                            *slot = epoch_seen;
                            if prev < epoch_known {
                                entered_out.push(id);
                            }
                        }
                    }
                }
            })?;
            if let Some(ctrl) = controlled
                && registry.get(ctrl).is_some_and(NetworkObject::is_active)
                && let Some(slot) = direct.get_mut(ctrl.raw() as usize)
            {
                let prev = *slot;
                *slot = epoch_seen;
                if prev < epoch_known {
                    entered_out.push(ctrl);
                }
            }
        } else {
            let bfs_stack = &mut scratch.bfs_stack;
            g.for_each_cell_in_radius(center, self.radius, |ids, positions| {
                for i in 0..positions.len() {
                    let p = positions[i];
                    let dx = p[0] - cx;
                    let dy = p[1] - cy;
                    let dz = p[2] - cz;
                    if dx * dx + dy * dy + dz * dz <= radius_sq {
                        let id = ids[i];
                        if let Some(slot) = direct.get_mut(id.raw() as usize) {
                            let prev = *slot;
                            if prev != epoch_seen {
                                *slot = epoch_seen;
                                if prev < epoch_known {
                                    entered_out.push(id);
                                }
                                if !registry.children_of(id).is_empty() {
                                    bfs_stack.push((id, 0));
                                }
                            }
                        }
                    }
                }
            })?;
            if let Some(ctrl) = controlled
                && self.should_object_be_in_bubble(ctrl, registry)
                && let Some(slot) = direct.get_mut(ctrl.raw() as usize)
            {
                let prev = *slot;
                if prev != epoch_seen {
                    *slot = epoch_seen;
                    if prev < epoch_known {
                        entered_out.push(ctrl);
                    }
                    if !registry.children_of(ctrl).is_empty() {
                        bfs_stack.push((ctrl, 0));
                    }
                }
            }
            while let Some((parent_id, depth)) = bfs_stack.pop() {
                if depth + 1 >= MAX_HIERARCHY_DEPTH {
                    continue;
                }
                for &child_id in registry.children_of(parent_id) {
                    if let Some(child_obj) = registry.get(child_id)
                        && child_obj.is_active()
                        && let Some(slot) = direct.get_mut(child_id.raw() as usize)
                    {
                        let prev = *slot;
                        if prev != epoch_seen {
                            *slot = epoch_seen;
                            if prev < epoch_known {
                                entered_out.push(child_id);
                            }
                            if !registry.children_of(child_id).is_empty() {
                                bfs_stack.push((child_id, depth + 1));
                            }
                        }
                    }
                }
            }
        }

        // Phase 3: Any previously-known entity still stamped `epoch_known` left the bubble.
        if known_len > 0 {
            let mut i = 0usize;
            while i < self.known_list.len() {
                let id = self.known_list[i];
                if direct.get(id.raw() as usize).copied() == Some(epoch_known) {
                    left_out.push(self.known_list.swap_remove(i));
                } else {
                    i += 1;
                }
            }
        }
        Ok(())
    }

    /// Compute `(entered_out, left_out)` diff against `self.known_list` using the L1-resident
    /// 2-epoch table in `scratch` with zero `FxHashSet` rebuilds or random `known_objects` probes.
    /// Also removes any `left_out` entries from `self.known_list` in-place once Phase 2 succeeds.
    fn refresh_diff_into(
        &mut self,
        registry: &EntityRegistry,
        grid: Option<&SpatialGrid>,
        active_grid_trusted: bool,
        entered_out: &mut Vec<NetId>,
        left_out: &mut Vec<NetId>,
        scratch: &mut BubbleRefreshScratch,
    ) -> Result<(), BubbleError> {
        if active_grid_trusted
            && let Some(g) = grid
            && let Some(next_id) = registry.net_id_allocator().peek_next()
            && (next_id as usize) <= DIRECT_EPOCH_MAX_LEN
        {
            return self.refresh_diff_direct_into(
                registry,
                g,
                next_id as usize,
                entered_out,
                left_out,
                scratch,
            );
        }

        let known_len = self.known_list.len();
        let (epoch_known, epoch_seen) = scratch.begin(known_len);

        // Phase 1: Single contiguous sweep of `known_list` into L1 epoch table.
        if known_len > 0 {
            scratch.known_slots.reserve(known_len);
            for &id in &self.known_list {
                scratch.insert_known(id.raw(), epoch_known, epoch_seen);
            }
        }

        // Phase 2: Mark all desired entities directly in the L1 epoch table.
        if let Some(g) = grid {
            let center = self.center;
            let cx = center[0];
            let cy = center[1];
            let cz = center[2];
            let radius_sq = self.radius * self.radius;
            let controlled = self.controlled_object;
            let has_children = registry.has_any_children();

            if !has_children {
                if active_grid_trusted {
                    // Ultra-fast path: `WorldReplicationRuntime` guarantees all SpatialGrid entries
                    // are active and there are zero parented children — zero EntityRegistry probes!
                    g.for_each_cell_in_radius(center, self.radius, |ids, positions| {
                        for i in 0..positions.len() {
                            let p = positions[i];
                            let dx = p[0] - cx;
                            let dy = p[1] - cy;
                            let dz = p[2] - cz;
                            if dx * dx + dy * dy + dz * dz <= radius_sq {
                                let id = ids[i];
                                if scratch.mark_desired(id.raw(), epoch_known, epoch_seen)
                                    == MarkResult::NewlyEntered
                                {
                                    entered_out.push(id);
                                }
                            }
                        }
                    })?;
                } else {
                    g.for_each_cell_in_radius(center, self.radius, |ids, positions| {
                        for i in 0..positions.len() {
                            let p = positions[i];
                            let dx = p[0] - cx;
                            let dy = p[1] - cy;
                            let dz = p[2] - cz;
                            if dx * dx + dy * dy + dz * dz <= radius_sq {
                                let id = ids[i];
                                if registry.get(id).is_some_and(NetworkObject::is_active)
                                    && scratch.mark_desired(id.raw(), epoch_known, epoch_seen)
                                        == MarkResult::NewlyEntered
                                {
                                    entered_out.push(id);
                                }
                            }
                        }
                    })?;
                }
                if let Some(ctrl) = controlled
                    && registry.get(ctrl).is_some_and(NetworkObject::is_active)
                    && scratch.mark_desired(ctrl.raw(), epoch_known, epoch_seen)
                        == MarkResult::NewlyEntered
                {
                    entered_out.push(ctrl);
                }
            } else {
                // General hierarchy path: filter SoA positions directly, then BFS attached children.
                g.for_each_cell_in_radius(center, self.radius, |ids, positions| {
                    for i in 0..positions.len() {
                        let p = positions[i];
                        let dx = p[0] - cx;
                        let dy = p[1] - cy;
                        let dz = p[2] - cz;
                        if dx * dx + dy * dy + dz * dz <= radius_sq {
                            let id = ids[i];
                            if active_grid_trusted
                                || registry.get(id).is_some_and(NetworkObject::is_active)
                            {
                                match scratch.mark_desired(id.raw(), epoch_known, epoch_seen) {
                                    MarkResult::AlreadyDesired => {}
                                    MarkResult::KeptKnown => {
                                        if !registry.children_of(id).is_empty() {
                                            scratch.bfs_stack.push((id, 0));
                                        }
                                    }
                                    MarkResult::NewlyEntered => {
                                        entered_out.push(id);
                                        if !registry.children_of(id).is_empty() {
                                            scratch.bfs_stack.push((id, 0));
                                        }
                                    }
                                }
                            }
                        }
                    }
                })?;
                if let Some(ctrl) = controlled
                    && self.should_object_be_in_bubble(ctrl, registry)
                {
                    match scratch.mark_desired(ctrl.raw(), epoch_known, epoch_seen) {
                        MarkResult::AlreadyDesired => {}
                        MarkResult::KeptKnown => {
                            if !registry.children_of(ctrl).is_empty() {
                                scratch.bfs_stack.push((ctrl, 0));
                            }
                        }
                        MarkResult::NewlyEntered => {
                            entered_out.push(ctrl);
                            if !registry.children_of(ctrl).is_empty() {
                                scratch.bfs_stack.push((ctrl, 0));
                            }
                        }
                    }
                }
                // Traverse attached/parented descendants via O(1) children_of edges.
                while let Some((parent_id, depth)) = scratch.bfs_stack.pop() {
                    if depth + 1 >= MAX_HIERARCHY_DEPTH {
                        continue;
                    }
                    for &child_id in registry.children_of(parent_id) {
                        if let Some(child_obj) = registry.get(child_id)
                            && child_obj.is_active()
                        {
                            match scratch.mark_desired(child_id.raw(), epoch_known, epoch_seen) {
                                MarkResult::AlreadyDesired => {}
                                MarkResult::KeptKnown => {
                                    if !registry.children_of(child_id).is_empty() {
                                        scratch.bfs_stack.push((child_id, depth + 1));
                                    }
                                }
                                MarkResult::NewlyEntered => {
                                    entered_out.push(child_id);
                                    if !registry.children_of(child_id).is_empty() {
                                        scratch.bfs_stack.push((child_id, depth + 1));
                                    }
                                }
                            }
                        }
                    }
                }
            }
        } else {
            for obj in registry.iter_active() {
                if self.should_object_be_in_bubble(obj.net_id, registry)
                    && scratch.mark_desired(obj.net_id.raw(), epoch_known, epoch_seen)
                        == MarkResult::NewlyEntered
                {
                    entered_out.push(obj.net_id);
                }
            }
        }

        // Phase 3: Collect and remove any previously-known objects not stamped `epoch_seen`.
        if known_len > 0 {
            if !scratch.grew {
                let mut i = 0usize;
                while i < self.known_list.len() {
                    let slot_idx = scratch.known_slots[i] as usize;
                    if scratch.slots[slot_idx].epoch == epoch_known {
                        left_out.push(self.known_list.swap_remove(i));
                        scratch.known_slots.swap_remove(i);
                    } else {
                        i += 1;
                    }
                }
            } else {
                let mut i = 0usize;
                while i < self.known_list.len() {
                    let id = self.known_list[i];
                    if !scratch.is_seen(id.raw(), epoch_known, epoch_seen) {
                        left_out.push(self.known_list.swap_remove(i));
                    } else {
                        i += 1;
                    }
                }
            }
        }
        Ok(())
    }
}

/// Exact `1/5` deferred flush cap (`0x140832BF0`), flushing at least 1 item while non-empty.
#[inline]
pub fn deferred_flush_cap(pending: usize) -> usize {
    if pending == 0 {
        0
    } else {
        (pending / DEFERRED_SYNC_DIVISOR).max(1)
    }
}

#[inline]
fn is_owned_by_controlled(
    id: NetId,
    controlled: Option<NetId>,
    registry: &EntityRegistry,
) -> bool {
    let Some(ctrl) = controlled else {
        return false;
    };
    if id == ctrl {
        return false;
    }
    let mut cur = registry.get(id).and_then(|o| o.parent_net_id);
    for _ in 0..MAX_HIERARCHY_DEPTH {
        let Some(nid) = cur else {
            return false;
        };
        if nid == ctrl {
            return true;
        }
        cur = registry.get(nid).and_then(|o| o.parent_net_id);
    }
    false
}

#[inline]
pub fn dist_sq_3d(a: [f32; 3], b: [f32; 3]) -> f32 {
    let dx = a[0] - b[0];
    let dy = a[1] - b[1];
    let dz = a[2] - b[2];
    dx * dx + dy * dy + dz * dz
}

/// Evaluate whether `obj` is inside a bubble centered at `center` with `radius_sq`.
pub fn is_object_within_radius_sq(obj: &NetworkObject, center: [f32; 3], radius_sq: f32) -> bool {
    obj.is_active() && dist_sq_3d(obj.position, center) <= radius_sq
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::entity::NetworkObjectSpec;

    #[test]
    fn bubble_prioritizes_creatures_and_players_and_tracks_is_entity_created() {
        let mut reg = EntityRegistry::new();
        let mut grid = SpatialGrid::default();
        let mut item_ids = Vec::new();
        for i in 0..12u32 {
            let id = reg
                .create_object(
                    7,
                    NetworkObjectSpec {
                        kind: EntityKind::Item,
                        position: [100.0 + (i as f32) * 0.1, 0.0, 100.0],
                        ..Default::default()
                    },
                    0,
                )
                .unwrap()
                .net_id;
            grid.upsert(id, [100.0, 0.0, 100.0]).unwrap();
            item_ids.push(id);
        }
        let zed_id = reg
            .create_object(
                7,
                NetworkObjectSpec {
                    kind: EntityKind::DayZCreature,
                    position: [101.0, 0.0, 100.0],
                    ..Default::default()
                },
                0,
            )
            .unwrap()
            .net_id;
        grid.upsert(zed_id, [101.0, 0.0, 100.0]).unwrap();

        let mut bubble = ClientBubble::with_default_radius(1);
        let t1 = bubble
            .tick_sync([100.0, 0.0, 100.0], 0.0, &reg, Some(&grid), false)
            .unwrap();
        // 13 entered -> 13/5 = 2 flushed immediately; zed_id must flush in the first batch!
        assert_eq!(t1.deferred_flushed.len(), 2);
        assert!(t1.deferred_flushed.iter().any(|x| x.net_id == zed_id));
        assert!(bubble.is_entity_created(zed_id));
        // Still-queued ground items must report is_entity_created == false until flushed.
        let uncreated_item = item_ids
            .iter()
            .copied()
            .find(|id| !t1.deferred_flushed.iter().any(|x| x.net_id == *id))
            .expect("at least one item remains queued");
        assert!(bubble.tracks_object(uncreated_item));
        assert!(!bubble.is_entity_created(uncreated_item));
    }

    #[test]
    fn bubble_flushes_controlled_player_inventory_before_world_loot_in_parent_order() {
        let mut reg = EntityRegistry::new();
        let mut grid = SpatialGrid::default();
        for i in 0..100u32 {
            let id = reg
                .create_object(
                    7,
                    NetworkObjectSpec {
                        kind: EntityKind::Item,
                        position: [500.0 + (i as f32) * 0.05, 0.0, 500.0],
                        ..Default::default()
                    },
                    0,
                )
                .unwrap()
                .net_id;
            grid.upsert(id, [500.0, 0.0, 500.0]).unwrap();
        }
        let player_id = reg
            .create_object(
                7,
                NetworkObjectSpec {
                    kind: EntityKind::DayZPlayer,
                    position: [500.0, 0.0, 500.0],
                    ..Default::default()
                },
                0,
            )
            .unwrap()
            .net_id;
        let jacket_id = reg
            .create_object(
                7,
                NetworkObjectSpec {
                    kind: EntityKind::Item,
                    position: [500.0, 0.0, 500.0],
                    parent_net_id: Some(player_id),
                    ..Default::default()
                },
                0,
            )
            .unwrap()
            .net_id;
        let mut child_ids = Vec::new();
        for _ in 0..11 {
            let item_id = reg
                .create_object(
                    7,
                    NetworkObjectSpec {
                        kind: EntityKind::Item,
                        position: [500.0, 0.0, 500.0],
                        parent_net_id: Some(jacket_id),
                        ..Default::default()
                    },
                    0,
                )
                .unwrap()
                .net_id;
            child_ids.push(item_id);
        }

        let mut bubble = ClientBubble::with_default_radius(1);
        bubble.set_controlled_object(Some(player_id));
        let t1 = bubble
            .tick_sync([500.0, 0.0, 500.0], 0.0, &reg, Some(&grid), false)
            .unwrap();
        let flushed: Vec<NetId> = t1.deferred_flushed.iter().map(|i| i.net_id).collect();
        let pos_jacket = flushed.iter().position(|&id| id == jacket_id).expect("jacket flushed");
        for cid in child_ids {
            let pos_child = flushed.iter().position(|&id| id == cid).expect("cargo item flushed on tick 1");
            assert!(pos_jacket < pos_child, "jacket must flush before child item");
        }
        assert!(bubble.is_entity_created(jacket_id));
    }

    #[test]
    fn epoch_refresh_scratch_handles_direct_and_hash_growth_wraparound_and_hierarchy() {
        let mut reg = EntityRegistry::new();
        let mut grid = SpatialGrid::new(50.0).unwrap();
        let mut ids = Vec::new();
        // Spawn 200 entities inside radius 50m so an initially small 64-slot table must grow mid-refresh.
        for i in 0..200u32 {
            let pos = [100.0 + (i % 20) as f32 * 0.5, 0.0, 100.0 + (i / 20) as f32 * 0.5];
            let id = reg
                .create_object(
                    7,
                    NetworkObjectSpec {
                        kind: EntityKind::Item,
                        position: pos,
                        ..Default::default()
                    },
                    0,
                )
                .unwrap()
                .net_id;
            grid.upsert(id, pos).unwrap();
            ids.push(id);
        }

        // Verify both direct-indexed u16 epoch path (`active_grid_trusted = true`) and
        // hash-table fallback path (`active_grid_trusted = false`) produce identical diffs
        // across mid-refresh growth, epoch wraparound, and KeptKnown parent hierarchy BFS.
        for active_grid_trusted in [true, false] {
            let mut reg_c = reg.clone();
            let mut grid_c = grid.clone();
            let mut scratch = BubbleRefreshScratch::default();
            // Force epoch near wraparound boundary for both tables.
            scratch.slots = vec![EpochMarkSlot { key: 999_999, epoch: u32::MAX - 1 }; 64];
            scratch.mask = 63;
            scratch.epoch = u32::MAX - 2;
            scratch.direct_epochs = vec![u16::MAX - 1; 256];
            scratch.direct_epoch = u16::MAX - 2;

            let mut bubble = ClientBubble::new(42, 50.0).unwrap();
            let mut entered = Vec::new();
            let mut left = Vec::new();
            let mut flushed = Vec::new();

            let r1 = bubble
                .tick_sync_with_scratch_into(
                    [100.0, 0.0, 100.0],
                    0.0,
                    &reg_c,
                    Some(&grid_c),
                    true,
                    active_grid_trusted,
                    &mut entered,
                    &mut left,
                    &mut flushed,
                    &mut scratch,
                )
                .unwrap();
            assert!(r1);
            assert_eq!(entered.len(), 200);
            assert!(left.is_empty());
            assert_eq!(bubble.known_objects().len(), 200);

            // Attach a new child far outside radius to an already-known parent (tests KeptKnown -> BFS).
            let parent_id = ids[0];
            let child_id = reg_c
                .create_object(
                    7,
                    NetworkObjectSpec {
                        kind: EntityKind::Item,
                        parent_net_id: Some(parent_id),
                        position: [9999.0, 0.0, 9999.0],
                        ..Default::default()
                    },
                    1,
                )
                .unwrap()
                .net_id;
            grid_c.upsert(child_id, [9999.0, 0.0, 9999.0]).unwrap();
            for &rm in &ids[195..200] {
                reg_c.delete_by_net_id(7, rm).unwrap();
                grid_c.remove(rm);
            }

            let r2 = bubble
                .tick_sync_with_scratch_into(
                    [100.0, 0.0, 100.0],
                    4.0,
                    &reg_c,
                    Some(&grid_c),
                    false,
                    active_grid_trusted,
                    &mut entered,
                    &mut left,
                    &mut flushed,
                    &mut scratch,
                )
                .unwrap();
            assert!(r2);
            assert_eq!(entered, vec![child_id]);
            assert_eq!(left, ids[195..200].to_vec());
            assert_eq!(bubble.known_objects().len(), 196);
        }
    }
}
