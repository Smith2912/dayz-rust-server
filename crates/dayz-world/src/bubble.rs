//! Spatial grid & `NetworkBubble` / `SyncJIP` evaluator matching `.423`
//! `0x140837940`, `0x140855E80`, `0x140859DF0`, and `0x140832BF0..0x140833640`.

use crate::entity::{EntityKind, EntityRegistry, NetworkObject};
use crate::net_id::NetId;
use std::collections::{HashMap, HashSet, VecDeque};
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

/// Uniform 2D `(x, z)` spatial index for accelerating bubble neighborhood lookups.
#[derive(Debug, Clone)]
pub struct SpatialGrid {
    cell_size: f32,
    inv_cell_size: f32,
    cells: HashMap<u64, Vec<NetId>>,
    entity_cells: HashMap<NetId, u64>,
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
            cells: HashMap::new(),
            entity_cells: HashMap::new(),
        })
    }

    #[inline]
    pub fn cell_size(&self) -> f32 {
        self.cell_size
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

    fn remove_from_cell(&mut self, key: u64, net_id: NetId) {
        if let Some(bucket) = self.cells.get_mut(&key) {
            if let Some(pos) = bucket.iter().position(|&id| id == net_id) {
                bucket.swap_remove(pos);
            }
            if bucket.is_empty() {
                self.cells.remove(&key);
            }
        }
    }

    pub fn upsert(&mut self, net_id: NetId, position: [f32; 3]) -> Result<(), BubbleError> {
        let (cx, cz) = self.cell_for(position[0], position[2])?;
        let key = pack_cell_key(cx, cz);
        if let Some(old_slot) = self.entity_cells.get_mut(&net_id) {
            let old_key = *old_slot;
            if old_key == key {
                return Ok(());
            }
            *old_slot = key;
            self.remove_from_cell(old_key, net_id);
        } else {
            self.entity_cells.insert(net_id, key);
        }
        self.cells.entry(key).or_default().push(net_id);
        Ok(())
    }

    pub fn remove(&mut self, net_id: NetId) -> bool {
        let Some(old_key) = self.entity_cells.remove(&net_id) else {
            return false;
        };
        self.remove_from_cell(old_key, net_id);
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
            .map_or(&[], Vec::as_slice)
    }

    /// Populate `out` with candidate `NetId`s from all grid cells overlapping `[center - radius, center + radius]`.
    pub fn query_candidates_into(
        &self,
        center: [f32; 3],
        radius: f32,
        out: &mut Vec<NetId>,
    ) -> Result<(), BubbleError> {
        out.clear();
        if !radius.is_finite() || radius <= 0.0 {
            return Err(BubbleError::InvalidRadius);
        }
        let (min_cx, min_cz) = self.cell_for(center[0] - radius, center[2] - radius)?;
        let (max_cx, max_cz) = self.cell_for(center[0] + radius, center[2] + radius)?;
        for cz in min_cz..=max_cz {
            for cx in min_cx..=max_cx {
                if let Some(ids) = self.cells.get(&pack_cell_key(cx, cz)) {
                    out.extend_from_slice(ids);
                }
            }
        }
        Ok(())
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
    known_objects: HashSet<NetId>,
    deferred_sync_queue: VecDeque<DeferredSyncItem>,
    deferred_queued: HashSet<NetId>,
    desired_buf: HashSet<NetId>,
    candidates_buf: Vec<NetId>,
    bfs_stack: Vec<(NetId, usize)>,
    left_set_buf: HashSet<NetId>,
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
            known_objects: HashSet::new(),
            deferred_sync_queue: VecDeque::new(),
            deferred_queued: HashSet::new(),
            desired_buf: HashSet::new(),
            candidates_buf: Vec::new(),
            bfs_stack: Vec::new(),
            left_set_buf: HashSet::new(),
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

    pub fn known_objects(&self) -> &HashSet<NetId> {
        &self.known_objects
    }

    /// Returns `true` if `net_id` is still known to or queued for this client bubble.
    #[inline]
    pub fn tracks_object(&self, net_id: NetId) -> bool {
        self.known_objects.contains(&net_id) || self.deferred_queued.contains(&net_id)
    }

    /// Returns `true` iff `net_id` is in `known_objects` AND its `Create*` packet has already
    /// been flushed out of `deferred_sync_queue` (so the client actually holds the entity).
    #[inline]
    pub fn is_entity_created(&self, net_id: NetId) -> bool {
        self.known_objects.contains(&net_id) && !self.deferred_queued.contains(&net_id)
    }

    pub fn deferred_pending(&self) -> usize {
        self.deferred_sync_queue.len()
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

    /// Run `SyncJIP` / bubble evaluation and flush up to `1/5` of the deferred sync queue.
    pub fn tick_sync(
        &mut self,
        new_center: [f32; 3],
        now_secs: f64,
        registry: &EntityRegistry,
        grid: Option<&SpatialGrid>,
        force_refresh: bool,
    ) -> Result<BubbleTickOutcome, BubbleError> {
        if !new_center.iter().all(|v| v.is_finite()) || !now_secs.is_finite() {
            return Err(BubbleError::NonFiniteCoordinate);
        }
        self.center = new_center;
        let mut outcome = BubbleTickOutcome::default();

        if force_refresh || self.should_refresh(new_center, now_secs)? {
            outcome.refreshed = true;
            self.initialized = true;
            self.last_refresh_center = new_center;
            self.last_refresh_time_secs = now_secs;

            self.populate_desired_buf(registry, grid)?;
            for &id in &self.desired_buf {
                if !self.known_objects.contains(&id) {
                    outcome.entered.push(id);
                }
            }
            if outcome.entered.len() > 1 {
                outcome.entered.sort_unstable();
            }
            let mut high_priority: Vec<NetId> = Vec::new();
            for &id in &outcome.entered {
                let is_actor = Some(id) != self.controlled_object
                    && registry.get(id).is_some_and(|obj| {
                        matches!(obj.kind, EntityKind::DayZCreature | EntityKind::DayZPlayer)
                    });
                if is_actor {
                    high_priority.push(id);
                } else if self.deferred_queued.insert(id) {
                    self.deferred_sync_queue.push_back(DeferredSyncItem {
                        net_id: id,
                        kind: DeferredSyncKind::BubbleEnter,
                    });
                }
            }
            for id in high_priority.into_iter().rev() {
                if self.deferred_queued.insert(id) {
                    self.deferred_sync_queue.push_front(DeferredSyncItem {
                        net_id: id,
                        kind: DeferredSyncKind::BubbleEnter,
                    });
                }
            }
            for &id in &self.known_objects {
                if !self.desired_buf.contains(&id) {
                    outcome.left.push(id);
                }
            }
            if outcome.left.len() > 1 {
                outcome.left.sort_unstable();
            }
            if !outcome.left.is_empty() {
                self.left_set_buf.clear();
                self.left_set_buf.extend(outcome.left.iter().copied());
                for &left_id in &outcome.left {
                    self.deferred_queued.remove(&left_id);
                }
                self.deferred_sync_queue
                    .retain(|item| !self.left_set_buf.contains(&item.net_id));
            }
            std::mem::swap(&mut self.known_objects, &mut self.desired_buf);
        }

        // Deferred sync flush (`0x140832BF0..0x140833640`): 1/5 of pending budget per tick.
        let pending = self.deferred_sync_queue.len();
        let cap = deferred_flush_cap(pending);
        outcome.deferred_flushed.reserve(cap);
        for _ in 0..cap {
            if let Some(item) = self.deferred_sync_queue.pop_front() {
                self.deferred_queued.remove(&item.net_id);
                outcome.deferred_flushed.push(item);
            }
        }

        Ok(outcome)
    }

    fn populate_desired_buf(
        &mut self,
        registry: &EntityRegistry,
        grid: Option<&SpatialGrid>,
    ) -> Result<(), BubbleError> {
        self.desired_buf.clear();
        self.bfs_stack.clear();
        if let Some(g) = grid {
            g.query_candidates_into(self.center, self.radius, &mut self.candidates_buf)?;
            let radius_sq = self.radius * self.radius;
            for i in 0..self.candidates_buf.len() {
                let id = self.candidates_buf[i];
                let in_bubble = if let Some(obj) = registry.get(id) {
                    obj.is_active()
                        && (Some(id) == self.controlled_object
                            || dist_sq_3d(obj.position, self.center) <= radius_sq
                            || (obj.parent_net_id.is_some()
                                && self.should_object_be_in_bubble(id, registry)))
                } else {
                    false
                };
                if in_bubble && self.desired_buf.insert(id) && !registry.children_of(id).is_empty()
                {
                    self.bfs_stack.push((id, 0));
                }
            }
            if let Some(ctrl) = self.controlled_object
                && self.should_object_be_in_bubble(ctrl, registry)
                && self.desired_buf.insert(ctrl)
                && !registry.children_of(ctrl).is_empty()
            {
                self.bfs_stack.push((ctrl, 0));
            }
            // Traverse attached/parented descendants via O(1) children_of edges.
            while let Some((parent_id, depth)) = self.bfs_stack.pop() {
                if depth + 1 >= MAX_HIERARCHY_DEPTH {
                    continue;
                }
                for &child_id in registry.children_of(parent_id) {
                    if let Some(child_obj) = registry.get(child_id)
                        && child_obj.is_active()
                        && self.desired_buf.insert(child_id)
                        && !registry.children_of(child_id).is_empty()
                    {
                        self.bfs_stack.push((child_id, depth + 1));
                    }
                }
            }
        } else {
            for obj in registry.iter_active() {
                if self.should_object_be_in_bubble(obj.net_id, registry) {
                    self.desired_buf.insert(obj.net_id);
                }
            }
        }
        Ok(())
    }
}

/// Exact `1/5` deferred flush cap (`0x140832BF0`), flushing at least 1 item while non-empty.
pub fn deferred_flush_cap(pending: usize) -> usize {
    if pending == 0 {
        0
    } else {
        (pending / DEFERRED_SYNC_DIVISOR).max(1)
    }
}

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
}
