//! `NetworkObject` lifecycle and `EntityRegistry` matching `.423` `0x1408710E0` / `0x140871210`
//! and `DeleteObject(32)` (`0x140843031`).

use crate::fast_hash::FxHashMap;
use crate::net_id::{MAX_VALID_OBJECT_ID, NetId, NetIdAllocator, NetIdError};
use std::fmt;

pub(crate) const DIRTY_TRANSFORM: u8 = 1 << 0;
pub(crate) const DIRTY_HEALTH: u8 = 1 << 1;
pub(crate) const DIRTY_QUEUED: u8 = 1 << 2;

#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct HotEntityMeta {
    pub(crate) dirty_flags: u8,
    pub(crate) tracker_count: u32,
}

/// Minimum `serverState` required to create/register network objects (`0x140871210`).
pub const MIN_SERVER_STATE_FOR_CREATE: u32 = 7;

/// Minimum `serverState` required to process `DeleteObject(32)` (`0x140843031`).
pub const MIN_SERVER_STATE_FOR_DELETE: u32 = 3;

/// Object flags bitmask matching `[obj + 0x38] & 0x8200_0000` (`0x140871210`).
pub const FLAG_PENDING_DELETE: u32 = 0x0200_0000;
pub const FLAG_DELETED: u32 = 0x8000_0000;
pub const DELETED_OR_PENDING_MASK: u32 = FLAG_PENDING_DELETE | FLAG_DELETED;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EntityKind {
    Vehicle,
    DayZPlayer,
    DayZCreature,
    StaticObject,
    Building,
    Item,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EntityLifecycle {
    Active,
    PendingDelete,
    Deleted,
}

impl EntityLifecycle {
    pub fn from_flags(flags: u32) -> Self {
        if (flags & FLAG_DELETED) != 0 {
            Self::Deleted
        } else if (flags & FLAG_PENDING_DELETE) != 0 {
            Self::PendingDelete
        } else {
            Self::Active
        }
    }

    pub fn is_deleted_or_pending(self) -> bool {
        !matches!(self, Self::Active)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct NetworkObjectSpec {
    pub kind: EntityKind,
    pub shape: String,
    pub position: [f32; 3],
    pub orientation: [f32; 9],
    pub scale: f32,
    pub parent_net_id: Option<NetId>,
    pub local: bool,
    pub initial_flags: u32,
}

impl Default for NetworkObjectSpec {
    fn default() -> Self {
        Self {
            kind: EntityKind::StaticObject,
            shape: String::new(),
            position: [0.0, 0.0, 0.0],
            orientation: [1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0],
            scale: 1.0,
            parent_net_id: None,
            local: true,
            initial_flags: 0,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct NetworkObject {
    pub net_id: NetId,
    pub object_id: u64,
    pub kind: EntityKind,
    pub shape: String,
    pub position: [f32; 3],
    pub orientation: [f32; 9],
    pub scale: f32,
    pub parent_net_id: Option<NetId>,
    pub local: bool,
    pub flags: u32,
    pub lifecycle: EntityLifecycle,
    pub is_destroyed: bool,
    pub global_health_level: i32,
    pub owner_dpnid: Option<u32>,
    pub last_update_ms: u64,
    pub revision: u64,
}

impl NetworkObject {
    pub fn is_active(&self) -> bool {
        self.lifecycle == EntityLifecycle::Active && (self.flags & DELETED_OR_PENDING_MASK) == 0
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EntityError {
    ServerStateTooLow { required: u32, actual: u32 },
    ObjectDeletedOrPending,
    NonFiniteTransform,
    ParentNotFound(NetId),
    NotFound,
    AlreadyExists(NetId),
    Allocator(NetIdError),
}

impl fmt::Display for EntityError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ServerStateTooLow { required, actual } => {
                write!(f, "serverState {actual} < required {required}")
            }
            Self::ObjectDeletedOrPending => {
                f.write_str("creation skipped: object is deleted or pending delete")
            }
            Self::NonFiniteTransform => f.write_str("object position/orientation/scale is non-finite"),
            Self::ParentNotFound(id) => write!(f, "parent {id} not found or deleted"),
            Self::NotFound => f.write_str("network object not found"),
            Self::AlreadyExists(id) => write!(f, "duplicate network object {id}"),
            Self::Allocator(e) => write!(f, "ID allocation failed: {e}"),
        }
    }
}

impl std::error::Error for EntityError {}

impl From<NetIdError> for EntityError {
    fn from(value: NetIdError) -> Self {
        Self::Allocator(value)
    }
}

/// Authoritative server registry of `NetworkObject` instances indexed by `NetId` and `objectId`.
///
/// Backed by a dense `Vec<NetworkObject>` + `swap_remove` index maps so long-horizon
/// spawn/despawn churn leaves zero tombstones and keeps iteration `O(live_entities)`.
#[derive(Debug, Clone)]
pub struct EntityRegistry {
    net_ids: NetIdAllocator,
    object_ids: NetIdAllocator,
    objects: Vec<NetworkObject>,
    hot_meta: Vec<HotEntityMeta>,
    by_net_id: FxHashMap<NetId, usize>,
    active_count: usize,
    total_count: usize,
    revision: u64,
    by_object_id: FxHashMap<u64, NetId>,
    children_by_parent: FxHashMap<NetId, Vec<NetId>>,
}

impl Default for EntityRegistry {
    fn default() -> Self {
        Self::new()
    }
}

#[inline(always)]
fn is_finite_f32(v: f32) -> bool {
    (v.to_bits() & 0x7F80_0000) != 0x7F80_0000
}

#[inline(always)]
fn all_finite_f32<const N: usize>(vals: &[f32; N]) -> bool {
    let mut ok = true;
    for &v in vals {
        ok &= is_finite_f32(v);
    }
    ok
}

impl EntityRegistry {
    pub fn new() -> Self {
        Self {
            net_ids: NetIdAllocator::new(),
            object_ids: NetIdAllocator::with_start(2).expect("2 >= 1"),
            objects: Vec::new(),
            hot_meta: Vec::new(),
            by_net_id: FxHashMap::default(),
            active_count: 0,
            total_count: 0,
            revision: 0,
            by_object_id: FxHashMap::default(),
            children_by_parent: FxHashMap::default(),
        }
    }

    #[inline]
    pub(crate) fn slot_index(&self, net_id: NetId) -> Option<usize> {
        self.by_net_id.get(&net_id).copied()
    }

    /// Resolve `net_id`'s dense slot index in O(1) without hashing when `slot_hint` still matches.
    #[inline]
    pub(crate) fn resolve_slot(&self, net_id: NetId, slot_hint: u32) -> Option<usize> {
        let hint = slot_hint as usize;
        if let Some(obj) = self.objects.get(hint)
            && obj.net_id == net_id
        {
            return Some(hint);
        }
        self.slot_index(net_id)
    }

    #[inline]
    pub(crate) fn get_by_slot(&self, idx: usize) -> Option<&NetworkObject> {
        self.objects.get(idx)
    }

    #[inline]
    pub(crate) fn hot_meta_at(&self, idx: usize) -> HotEntityMeta {
        self.hot_meta[idx]
    }

    /// Number of dense backing storage entries currently held in `EntityRegistry`.
    #[inline]
    pub fn slot_capacity_len(&self) -> usize {
        self.objects.len()
    }

    #[inline]
    pub fn active_count(&self) -> usize {
        self.active_count
    }

    #[inline]
    pub fn total_count(&self) -> usize {
        self.total_count
    }

    #[inline]
    pub fn net_id_allocator(&self) -> &NetIdAllocator {
        &self.net_ids
    }

    /// Returns `true` iff any active/tracked entity currently has parented children.
    #[inline]
    pub fn has_any_children(&self) -> bool {
        !self.children_by_parent.is_empty()
    }

    /// Number of distinct parent entities currently owning at least one child.
    #[inline]
    pub(crate) fn parent_count(&self) -> usize {
        self.children_by_parent.len()
    }

    /// Attached child `NetId`s directly parented to `parent` (`O(1)` lookup).
    #[inline]
    pub fn children_of(&self, parent: NetId) -> &[NetId] {
        if self.children_by_parent.is_empty() {
            return &[];
        }
        self.children_by_parent
            .get(&parent)
            .map_or(&[], Vec::as_slice)
    }

    #[inline]
    pub(crate) fn inc_tracker(&mut self, net_id: NetId) {
        if let Some(idx) = self.slot_index(net_id) {
            self.hot_meta[idx].tracker_count = self.hot_meta[idx].tracker_count.saturating_add(1);
        }
    }

    #[inline]
    pub(crate) fn dec_tracker(&mut self, net_id: NetId) {
        if let Some(idx) = self.slot_index(net_id) {
            self.hot_meta[idx].tracker_count = self.hot_meta[idx].tracker_count.saturating_sub(1);
        }
    }

    #[inline]
    pub(crate) fn tracker_count(&self, net_id: NetId) -> u32 {
        self.slot_index(net_id)
            .map_or(0, |idx| self.hot_meta[idx].tracker_count)
    }

    /// OR `flag | DIRTY_QUEUED` into `net_id`'s hot metadata; returns `Some((slot_idx, newly_queued))`
    /// where `newly_queued` is `true` iff `DIRTY_QUEUED` was NOT previously set.
    #[inline]
    pub(crate) fn mark_dirty_flags(&mut self, net_id: NetId, flag: u8) -> Option<(usize, bool)> {
        let idx = self.slot_index(net_id)?;
        let meta = &mut self.hot_meta[idx];
        let newly_queued = (meta.dirty_flags & DIRTY_QUEUED) == 0;
        meta.dirty_flags |= flag | DIRTY_QUEUED;
        Some((idx, newly_queued))
    }

    #[inline]
    pub(crate) fn clear_dirty_flags_at(&mut self, idx: usize) {
        if let Some(meta) = self.hot_meta.get_mut(idx) {
            meta.dirty_flags = 0;
        }
    }

    /// Advance and return the monotonic state revision for `net_id`.
    #[inline]
    pub fn bump_revision(&mut self, net_id: NetId) -> Option<u64> {
        let rev = self.revision + 1;
        let obj = self.get_mut(net_id)?;
        obj.revision = rev;
        self.revision = rev;
        Some(rev)
    }

    /// Create and register a new `NetworkObject` (`0x140871210` + `0x1408710E0`).
    /// Enforces `server_state >= 7` and rejects objects flagged `0x8200_0000`.
    pub fn create_object(
        &mut self,
        server_state: u32,
        spec: NetworkObjectSpec,
        now_ms: u64,
    ) -> Result<&NetworkObject, EntityError> {
        if server_state < MIN_SERVER_STATE_FOR_CREATE {
            return Err(EntityError::ServerStateTooLow {
                required: MIN_SERVER_STATE_FOR_CREATE,
                actual: server_state,
            });
        }
        if (spec.initial_flags & DELETED_OR_PENDING_MASK) != 0 {
            return Err(EntityError::ObjectDeletedOrPending);
        }
        if !spec.position.iter().all(|v| v.is_finite())
            || !spec.orientation.iter().all(|v| v.is_finite())
            || !spec.scale.is_finite()
        {
            return Err(EntityError::NonFiniteTransform);
        }
        if let Some(parent) = spec.parent_net_id {
            let ok = self.get(parent).is_some_and(NetworkObject::is_active);
            if !ok {
                return Err(EntityError::ParentNotFound(parent));
            }
        }

        let net_id = self.net_ids.allocate()?;
        let object_id = self.object_ids.allocate()?.raw();
        if object_id == 0 || object_id > MAX_VALID_OBJECT_ID {
            return Err(EntityError::Allocator(NetIdError::Exhausted));
        }
        self.revision += 1;
        let rev = self.revision;
        let parent_net_id = spec.parent_net_id;
        let obj = NetworkObject {
            net_id,
            object_id,
            kind: spec.kind,
            shape: spec.shape,
            position: spec.position,
            orientation: spec.orientation,
            scale: spec.scale,
            parent_net_id,
            local: spec.local,
            flags: spec.initial_flags,
            lifecycle: EntityLifecycle::Active,
            is_destroyed: false,
            global_health_level: 0,
            owner_dpnid: None,
            last_update_ms: now_ms,
            revision: rev,
        };
        let idx = self.objects.len();
        self.objects.push(obj);
        self.hot_meta.push(HotEntityMeta::default());
        self.by_net_id.insert(net_id, idx);
        self.active_count += 1;
        self.total_count += 1;
        self.by_object_id.insert(object_id, net_id);
        if let Some(parent) = parent_net_id {
            self.children_by_parent
                .entry(parent)
                .or_default()
                .push(net_id);
        }
        Ok(&self.objects[idx])
    }

    #[inline]
    pub fn get(&self, net_id: NetId) -> Option<&NetworkObject> {
        let idx = self.slot_index(net_id)?;
        self.objects.get(idx)
    }

    #[inline]
    pub fn get_mut(&mut self, net_id: NetId) -> Option<&mut NetworkObject> {
        let idx = self.slot_index(net_id)?;
        self.objects.get_mut(idx)
    }

    #[inline]
    pub fn get_by_object_id(&self, object_id: u64) -> Option<&NetworkObject> {
        let net_id = *self.by_object_id.get(&object_id)?;
        self.get(net_id)
    }

    pub fn bind_owner(&mut self, object_id: u64, dpnid: u32) -> Result<NetId, EntityError> {
        let net_id = *self
            .by_object_id
            .get(&object_id)
            .ok_or(EntityError::NotFound)?;
        let rev = self.revision + 1;
        let obj = self.get_mut(net_id).ok_or(EntityError::NotFound)?;
        if !obj.is_active() {
            return Err(EntityError::ObjectDeletedOrPending);
        }
        obj.owner_dpnid = Some(dpnid);
        obj.revision = rev;
        self.revision = rev;
        Ok(net_id)
    }

    pub fn update_transform(
        &mut self,
        net_id: NetId,
        position: [f32; 3],
        orientation: Option<[f32; 9]>,
        now_ms: u64,
    ) -> Result<(), EntityError> {
        if !all_finite_f32(&position) {
            return Err(EntityError::NonFiniteTransform);
        }
        if let Some(m) = orientation
            && !all_finite_f32(&m)
        {
            return Err(EntityError::NonFiniteTransform);
        }
        let rev = self.revision + 1;
        let obj = self.get_mut(net_id).ok_or(EntityError::NotFound)?;
        if !obj.is_active() {
            return Err(EntityError::ObjectDeletedOrPending);
        }
        obj.position = position;
        if let Some(m) = orientation {
            obj.orientation = m;
        }
        obj.last_update_ms = now_ms;
        obj.revision = rev;
        self.revision = rev;
        Ok(())
    }

    /// Single-lookup active child position update for moving-vehicle child propagation where
    /// `position` has already been verified finite for the parent vehicle.
    /// Returns `true` iff `net_id` exists and is active (and was updated).
    #[inline]
    pub(crate) fn update_active_child_position_finite(
        &mut self,
        net_id: NetId,
        position: [f32; 3],
        now_ms: u64,
    ) -> bool {
        let Some(idx) = self.slot_index(net_id) else {
            return false;
        };
        let obj = &mut self.objects[idx];
        if !obj.is_active() {
            return false;
        }
        let rev = self.revision + 1;
        obj.position = position;
        obj.last_update_ms = now_ms;
        obj.revision = rev;
        self.revision = rev;
        true
    }

    /// Single-lookup transform update + `DIRTY_TRANSFORM | DIRTY_QUEUED` mark for `WorldReplicationRuntime`.
    /// Returns `(kind, slot_idx, newly_queued)`.
    #[inline]
    pub(crate) fn update_transform_and_mark_dirty(
        &mut self,
        net_id: NetId,
        position: [f32; 3],
        orientation: Option<[f32; 9]>,
        now_ms: u64,
    ) -> Result<(EntityKind, usize, bool), EntityError> {
        self.update_transform_and_mark_dirty_with_hint(
            net_id,
            u32::MAX,
            position,
            orientation,
            now_ms,
        )
    }

    /// Slot-hint accelerated transform update + `DIRTY_TRANSFORM | DIRTY_QUEUED` mark.
    /// Avoids `by_net_id` hash lookup when `slot_hint` still points to `net_id`.
    #[inline]
    pub(crate) fn update_transform_and_mark_dirty_with_hint(
        &mut self,
        net_id: NetId,
        slot_hint: u32,
        position: [f32; 3],
        orientation: Option<[f32; 9]>,
        now_ms: u64,
    ) -> Result<(EntityKind, usize, bool), EntityError> {
        if !all_finite_f32(&position) {
            return Err(EntityError::NonFiniteTransform);
        }
        if let Some(m) = orientation
            && !all_finite_f32(&m)
        {
            return Err(EntityError::NonFiniteTransform);
        }
        let idx = self
            .resolve_slot(net_id, slot_hint)
            .ok_or(EntityError::NotFound)?;
        let obj = &mut self.objects[idx];
        if !obj.is_active() {
            return Err(EntityError::ObjectDeletedOrPending);
        }
        let rev = self.revision + 1;
        obj.position = position;
        if let Some(m) = orientation {
            obj.orientation = m;
        }
        obj.last_update_ms = now_ms;
        obj.revision = rev;
        let kind = obj.kind;
        self.revision = rev;
        let meta = &mut self.hot_meta[idx];
        let newly_queued = (meta.dirty_flags & DIRTY_QUEUED) == 0;
        meta.dirty_flags |= DIRTY_TRANSFORM | DIRTY_QUEUED;
        Ok((kind, idx, newly_queued))
    }

    /// Re-parent an active object (`new_parent == None` moves it back to world/ground), maintaining
    /// [`Self::children_of`] invariants and advancing `revision`.
    pub fn set_parent(
        &mut self,
        net_id: NetId,
        new_parent: Option<NetId>,
        now_ms: u64,
    ) -> Result<(), EntityError> {
        if let Some(parent) = new_parent {
            if parent == net_id {
                return Err(EntityError::ParentNotFound(parent));
            }
            if !self.get(parent).is_some_and(NetworkObject::is_active) {
                return Err(EntityError::ParentNotFound(parent));
            }
        }
        let rev = self.revision + 1;
        let old_parent = {
            let obj = self.get_mut(net_id).ok_or(EntityError::NotFound)?;
            if !obj.is_active() {
                return Err(EntityError::ObjectDeletedOrPending);
            }
            let old = obj.parent_net_id;
            obj.parent_net_id = new_parent;
            obj.last_update_ms = now_ms;
            obj.revision = rev;
            old
        };
        self.revision = rev;
        if old_parent != new_parent {
            if let Some(old_p) = old_parent
                && let Some(children) = self.children_by_parent.get_mut(&old_p)
            {
                if let Some(pos) = children.iter().position(|&id| id == net_id) {
                    children.swap_remove(pos);
                }
                if children.is_empty() {
                    self.children_by_parent.remove(&old_p);
                }
            }
            if let Some(new_p) = new_parent {
                self.children_by_parent
                    .entry(new_p)
                    .or_default()
                    .push(net_id);
            }
        }
        Ok(())
    }

    /// Update an active entity's health level (`0..=4`) and destruction flag, advancing `revision`.
    pub fn set_health_state(
        &mut self,
        net_id: NetId,
        global_health_level: i32,
        is_destroyed: bool,
        now_ms: u64,
    ) -> Result<(), EntityError> {
        let rev = self.revision + 1;
        let obj = self.get_mut(net_id).ok_or(EntityError::NotFound)?;
        if !obj.is_active() {
            return Err(EntityError::ObjectDeletedOrPending);
        }
        obj.global_health_level = global_health_level;
        obj.is_destroyed = is_destroyed;
        obj.last_update_ms = now_ms;
        obj.revision = rev;
        self.revision = rev;
        Ok(())
    }

    /// Single-lookup health update + `DIRTY_HEALTH | DIRTY_QUEUED` mark for `WorldReplicationRuntime`.
    /// Returns `(slot_idx, newly_queued)`.
    #[inline]
    pub(crate) fn set_health_and_mark_dirty(
        &mut self,
        net_id: NetId,
        global_health_level: i32,
        is_destroyed: bool,
        now_ms: u64,
    ) -> Result<(usize, bool), EntityError> {
        let idx = self.slot_index(net_id).ok_or(EntityError::NotFound)?;
        let obj = &mut self.objects[idx];
        if !obj.is_active() {
            return Err(EntityError::ObjectDeletedOrPending);
        }
        let rev = self.revision + 1;
        obj.global_health_level = global_health_level;
        obj.is_destroyed = is_destroyed;
        obj.last_update_ms = now_ms;
        obj.revision = rev;
        self.revision = rev;
        let meta = &mut self.hot_meta[idx];
        let newly_queued = (meta.dirty_flags & DIRTY_QUEUED) == 0;
        meta.dirty_flags |= DIRTY_HEALTH | DIRTY_QUEUED;
        Ok((idx, newly_queued))
    }

    /// Mark an object pending deletion (`FLAG_PENDING_DELETE`).
    pub fn mark_pending_delete(&mut self, net_id: NetId) -> Result<(), EntityError> {
        let rev = self.revision + 1;
        let obj = self.get_mut(net_id).ok_or(EntityError::NotFound)?;
        if obj.lifecycle == EntityLifecycle::Deleted {
            return Err(EntityError::ObjectDeletedOrPending);
        }
        let was_active = obj.is_active();
        obj.flags |= FLAG_PENDING_DELETE;
        obj.lifecycle = EntityLifecycle::PendingDelete;
        obj.revision = rev;
        self.revision = rev;
        if was_active {
            self.active_count -= 1;
        }
        Ok(())
    }

    /// Execute `DeleteObject(32)` (`0x140843031`), enforcing `server_state >= 3`.
    /// Marks the object `Deleted` (`FLAG_DELETED`) and prevents reactivation.
    pub fn delete_by_object_id(
        &mut self,
        server_state: u32,
        object_id: u64,
    ) -> Result<NetId, EntityError> {
        if server_state < MIN_SERVER_STATE_FOR_DELETE {
            return Err(EntityError::ServerStateTooLow {
                required: MIN_SERVER_STATE_FOR_DELETE,
                actual: server_state,
            });
        }
        let net_id = *self
            .by_object_id
            .get(&object_id)
            .ok_or(EntityError::NotFound)?;
        self.delete_by_net_id(server_state, net_id)?;
        Ok(net_id)
    }

    pub fn delete_by_net_id(
        &mut self,
        server_state: u32,
        net_id: NetId,
    ) -> Result<(), EntityError> {
        if server_state < MIN_SERVER_STATE_FOR_DELETE {
            return Err(EntityError::ServerStateTooLow {
                required: MIN_SERVER_STATE_FOR_DELETE,
                actual: server_state,
            });
        }
        let idx = self.slot_index(net_id).ok_or(EntityError::NotFound)?;
        let rev = self.revision + 1;
        let obj = &mut self.objects[idx];
        if obj.lifecycle == EntityLifecycle::Deleted {
            return Err(EntityError::ObjectDeletedOrPending);
        }
        let was_active = obj.is_active();
        obj.flags |= FLAG_DELETED;
        obj.lifecycle = EntityLifecycle::Deleted;
        obj.revision = rev;
        self.revision = rev;
        self.hot_meta[idx].dirty_flags = 0;
        if was_active {
            self.active_count -= 1;
        }
        Ok(())
    }

    /// Single-lookup delete for `WorldReplicationRuntime::despawn_world_object`:
    /// marks `net_id` deleted, clears its dirty flags, and returns `(object_id, kind, tracker_count)`.
    #[inline]
    pub(crate) fn delete_and_inspect(
        &mut self,
        server_state: u32,
        net_id: NetId,
    ) -> Result<(u64, EntityKind, u32), EntityError> {
        if server_state < MIN_SERVER_STATE_FOR_DELETE {
            return Err(EntityError::ServerStateTooLow {
                required: MIN_SERVER_STATE_FOR_DELETE,
                actual: server_state,
            });
        }
        let idx = self.slot_index(net_id).ok_or(EntityError::NotFound)?;
        let obj = &mut self.objects[idx];
        if obj.lifecycle == EntityLifecycle::Deleted {
            return Err(EntityError::ObjectDeletedOrPending);
        }
        let rev = self.revision + 1;
        let was_active = obj.is_active();
        let object_id = obj.object_id;
        let kind = obj.kind;
        obj.flags |= FLAG_DELETED;
        obj.lifecycle = EntityLifecycle::Deleted;
        obj.revision = rev;
        self.revision = rev;
        let meta = &mut self.hot_meta[idx];
        meta.dirty_flags = 0;
        let tracker_count = meta.tracker_count;
        if was_active {
            self.active_count -= 1;
        }
        Ok((object_id, kind, tracker_count))
    }

    /// Purge tombstone records only after all clients have observed deletion.
    pub fn purge_deleted(&mut self, net_id: NetId) -> Option<NetworkObject> {
        let idx = self.slot_index(net_id)?;
        let is_deleted = self
            .objects
            .get(idx)
            .is_some_and(|o| o.lifecycle == EntityLifecycle::Deleted);
        if !is_deleted {
            return None;
        }
        let obj = self.objects.swap_remove(idx);
        let _ = self.hot_meta.swap_remove(idx);
        self.by_net_id.remove(&net_id);
        if let Some(moved) = self.objects.get(idx) {
            self.by_net_id.insert(moved.net_id, idx);
        }
        self.total_count -= 1;
        self.by_object_id.remove(&obj.object_id);
        if !self.children_by_parent.is_empty() {
            self.children_by_parent.remove(&net_id);
            if let Some(parent) = obj.parent_net_id
                && let Some(children) = self.children_by_parent.get_mut(&parent)
            {
                if let Some(pos) = children.iter().position(|&id| id == net_id) {
                    children.swap_remove(pos);
                }
                if children.is_empty() {
                    self.children_by_parent.remove(&parent);
                }
            }
        }
        Some(obj)
    }

    pub fn iter_active(&self) -> impl Iterator<Item = &NetworkObject> {
        self.objects.iter().filter(|o| o.is_active())
    }

    pub fn iter_all(&self) -> impl Iterator<Item = &NetworkObject> {
        self.objects.iter()
    }
}
