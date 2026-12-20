//! Static WRP placements, ODOL collisions and ViewGeometry door resolution.

use crate::fast_hash::{FxHashMap, FxHashSet, fx_hash_map_with_capacity};
use crate::static_mesh::{self, IDENTITY, Placed, Point, sub, transform};
use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::{self, BufReader, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, RwLock};

#[cfg(test)]
mod fixtures;
mod geometry;
mod placements;

const PBO_VERS_TAG: u32 = 0x5665_7273;
const MAX_PBO_ENTRIES: usize = 200_000;
const MAX_PBO_STRING_LEN: usize = 4096;
const MAX_WRP_SCAN_BYTES: usize = 24 * 1024 * 1024;
const VIEW_GEOMETRY_RES: f32 = 6.0e15;
const STATIC_COLLIDER_CELL_M: f32 = 64.0;
const INV_STATIC_COLLIDER_CELL_M: f32 = 1.0 / STATIC_COLLIDER_CELL_M;

/// World-space static AABB collider for a placed WRP building.
#[derive(Debug, Clone, PartialEq)]
pub struct StaticBuildingCollider {
    pub building_oid: u64,
    pub min: [f32; 3],
    pub max: [f32; 3],
}

/// Shared 64 m broad phase over WRP placements and optional triangle meshes.
#[derive(Debug, Clone, Default)]
pub struct StaticBuildingColliderIndex {
    pub features: crate::traversal::Features,
    meshes: Arc<FxHashMap<usize, Placed>>,
    open: Arc<RwLock<FxHashSet<(u64, usize)>>>,
    has_open_doors: Arc<AtomicBool>,
    colliders: Arc<[StaticBuildingCollider]>,
    cells: Arc<FxHashMap<(i32, i32), Vec<usize>>>,
}

impl StaticBuildingColliderIndex {
    pub fn empty() -> Self {
        Self::default()
    }

    pub fn from_colliders(colliders: Vec<StaticBuildingCollider>) -> Self {
        let mut cells: FxHashMap<(i32, i32), Vec<usize>> = FxHashMap::default();
        for (idx, c) in colliders.iter().enumerate() {
            if !(0..3)
                .all(|i| c.min[i].is_finite() && (0.0..=4096.).contains(&(c.max[i] - c.min[i])))
            {
                continue;
            }
            let min_cx = (c.min[0] * INV_STATIC_COLLIDER_CELL_M).floor() as i32;
            let max_cx = (c.max[0] * INV_STATIC_COLLIDER_CELL_M).floor() as i32;
            let min_cz = (c.min[2] * INV_STATIC_COLLIDER_CELL_M).floor() as i32;
            let max_cz = (c.max[2] * INV_STATIC_COLLIDER_CELL_M).floor() as i32;
            for cx in min_cx..=max_cx {
                for cz in min_cz..=max_cz {
                    cells.entry((cx, cz)).or_default().push(idx);
                }
            }
        }
        Self {
            colliders: colliders.into(),
            cells: Arc::new(cells),
            ..Default::default()
        }
    }

    pub fn from_solid_boxes(colliders: Vec<StaticBuildingCollider>) -> Self {
        let mut meshes = FxHashMap::default();
        for (idx, c) in colliders.iter().enumerate() {
            let hx = ((c.max[0] - c.min[0]) * 0.5).max(0.01);
            let hy = ((c.max[1] - c.min[1]) * 0.5).max(0.01);
            let hz = ((c.max[2] - c.min[2]) * 0.5).max(0.01);
            let v000 = [-hx, -hy, -hz];
            let v001 = [-hx, -hy, hz];
            let v010 = [-hx, hy, -hz];
            let v011 = [-hx, hy, hz];
            let v100 = [hx, -hy, -hz];
            let v101 = [hx, -hy, hz];
            let v110 = [hx, hy, -hz];
            let v111 = [hx, hy, hz];
            let tris = vec![
                [v000, v100, v110],
                [v000, v110, v010],
                [v001, v011, v111],
                [v001, v111, v101],
                [v000, v010, v011],
                [v000, v011, v001],
                [v100, v101, v111],
                [v100, v111, v110],
                [v000, v001, v101],
                [v000, v101, v100],
                [v010, v110, v111],
                [v010, v111, v011],
            ];
            if let Some(part) = crate::static_mesh::Part::new(None, tris) {
                meshes.insert(
                    idx,
                    Placed {
                        offset: [
                            (c.min[0] + c.max[0]) * 0.5,
                            (c.min[1] + c.max[1]) * 0.5,
                            (c.min[2] + c.max[2]) * 0.5,
                        ],
                        basis: crate::static_mesh::IDENTITY,
                        parts: Arc::from([part]),
                    },
                );
            }
        }
        let mut index = Self::from_colliders(colliders);
        index.meshes = Arc::new(meshes);
        index
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.colliders.is_empty()
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.colliders.len()
    }

    /// Returns `true` when `pos` lies within `radius_m` (XZ expanded AABB) of any static building collider.
    #[inline]
    pub fn has_collider_near(&self, pos: [f32; 3], radius_m: f32) -> bool {
        if self.colliders.is_empty()
            || !(pos[0].is_finite() && pos[1].is_finite() && pos[2].is_finite())
            || !radius_m.is_finite()
            || !(0.0..=50_000.0).contains(&radius_m)
        {
            return false;
        }
        let min_cx = ((pos[0] - radius_m) * INV_STATIC_COLLIDER_CELL_M).floor() as i32;
        let max_cx = ((pos[0] + radius_m) * INV_STATIC_COLLIDER_CELL_M).floor() as i32;
        let min_cz = ((pos[2] - radius_m) * INV_STATIC_COLLIDER_CELL_M).floor() as i32;
        let max_cz = ((pos[2] + radius_m) * INV_STATIC_COLLIDER_CELL_M).floor() as i32;
        let radius_sq = radius_m * radius_m;
        for cx in min_cx..=max_cx {
            for cz in min_cz..=max_cz {
                if let Some(indices) = self.cells.get(&(cx, cz)) {
                    for &idx in indices {
                        if let Some(c) = self.colliders.get(idx) {
                            let dx = if pos[0] < c.min[0] {
                                c.min[0] - pos[0]
                            } else if pos[0] > c.max[0] {
                                pos[0] - c.max[0]
                            } else {
                                0.0
                            };
                            let dy = if pos[1] < c.min[1] {
                                c.min[1] - pos[1]
                            } else if pos[1] > c.max[1] {
                                pos[1] - c.max[1]
                            } else {
                                0.0
                            };
                            let dz = if pos[2] < c.min[2] {
                                c.min[2] - pos[2]
                            } else if pos[2] > c.max[2] {
                                pos[2] - c.max[2]
                            } else {
                                0.0
                            };
                            if dx * dx + dy * dy + dz * dz <= radius_sq {
                                return true;
                            }
                        }
                    }
                }
            }
        }
        false
    }

    pub fn mesh_count(&self) -> usize {
        self.meshes.len()
    }
    pub fn uses_bullet(&self) -> bool {
        cfg!(bullet)
    }

    /// All clones, including the AI's, observe the same changes.
    pub fn set_door_open(&self, oid: u64, index: usize, open: bool) {
        let mut doors = self.open.write().unwrap();
        if open {
            doors.insert((oid, index));
        } else {
            doors.remove(&(oid, index));
        }
        self.has_open_doors.store(!doors.is_empty(), Ordering::Release);
    }

    #[inline]
    pub fn segment_intersects_static(&self, origin: Point, target: Point) -> bool {
        self.cast(origin, target, [0.; 3], false, true).is_some()
    }

    /// Closest intersection as (WRP id, fraction along the segment).
    #[inline]
    pub fn raycast(&self, origin: Point, target: Point) -> Option<(u64, f32)> {
        self.cast(origin, target, [0.; 3], false, false)
    }

    /// Closest intersection against precise building geometry triangles only (ignores coarse AABBs).
    #[inline]
    pub fn raycast_mesh(&self, origin: Point, target: Point) -> Option<(u64, f32)> {
        self.cast(origin, target, [0.; 3], true, false)
    }

    #[inline]
    pub fn mesh_occludes(&self, origin: Point, target: Point) -> bool {
        self.cast(origin, target, [0.; 3], true, true).is_some()
    }

    /// Sweep a torso, allowing a 35 cm step. A fallback building envelope
    /// cannot safely distinguish a wall from an entrance or a staircase.
    #[inline]
    pub fn blocks_movement(&self, mut a: Point, mut b: Point, height: f32) -> bool {
        let half_y = (height.clamp(0.5, 2.0) - 0.35) * 0.5;
        a[1] += half_y + 0.35;
        b[1] += half_y + 0.35;
        self.cast(a, b, [0.22, half_y, 0.22], true, true).is_some()
    }

    fn cast(
        &self,
        a: Point,
        b: Point,
        half: Point,
        precise_only: bool,
        any_hit: bool,
    ) -> Option<(u64, f32)> {
        if self.is_empty()
            || (precise_only && self.meshes.is_empty())
            || !(half[0].is_finite() && half[1].is_finite() && half[2].is_finite())
            || a == b
            || !(a[0].is_finite()
                && a[1].is_finite()
                && a[2].is_finite()
                && b[0].is_finite()
                && b[1].is_finite()
                && b[2].is_finite()
                && a[0].abs() <= 1_000_000.
                && a[1].abs() <= 1_000_000.
                && a[2].abs() <= 1_000_000.
                && b[0].abs() <= 1_000_000.
                && b[1].abs() <= 1_000_000.
                && b[2].abs() <= 1_000_000.)
        {
            return None;
        }
        let open_guard = (!self.meshes.is_empty() && self.has_open_doors.load(Ordering::Acquire))
            .then(|| self.open.read().unwrap());
        let dir = [b[0] - a[0], b[1] - a[1], b[2] - a[2]];
        let parallel = [
            dir[0].abs() < 1e-8,
            dir[1].abs() < 1e-8,
            dir[2].abs() < 1e-8,
        ];
        let inv_dir = [
            if parallel[0] { 0.0 } else { 1.0 / dir[0] },
            if parallel[1] { 0.0 } else { 1.0 / dir[1] },
            if parallel[2] { 0.0 } else { 1.0 / dir[2] },
        ];
        let mut best: Option<(u64, f32)> = None;
        let dx = dir[0];
        let dz = dir[2];
        let cell = |v: f32| (v * INV_STATIC_COLLIDER_CELL_M).floor() as i32;
        // Clip to each crossed X slab, visiting only the covered Z interval.
        // Include both sides of cell boundaries for wide sweeps.
        let min_x_cell = cell(a[0].min(b[0]) - half[0]);
        let max_x_cell = cell(a[0].max(b[0]) + half[0]);
        let pad = half[2] + 0.001;
        for x in min_x_cell..=max_x_cell {
            let (z0, z1) = if parallel[0] || dx.abs() < 1e-6 {
                (a[2], b[2])
            } else {
                let z_at = |px: f32| a[2] + dz * ((px - a[0]) * inv_dir[0]).clamp(0., 1.);
                (
                    z_at(x as f32 * STATIC_COLLIDER_CELL_M - half[0]),
                    z_at((x + 1) as f32 * STATIC_COLLIDER_CELL_M + half[0]),
                )
            };
            let min_z_cell = cell(z0.min(z1) - pad);
            let max_z_cell = cell(z0.max(z1) + pad);
            for z in min_z_cell..=max_z_cell {
                let Some(indices) = self.cells.get(&(x, z)) else {
                    continue;
                };
                for &idx in indices {
                    let c = &self.colliders[idx];
                    let lo = [c.min[0] - half[0], c.min[1] - half[1], c.min[2] - half[2]];
                    let hi = [c.max[0] + half[0], c.max[1] + half[1], c.max[2] + half[2]];
                    let Some(entry) = segment_entry_precomputed(a, parallel, inv_dir, lo, hi) else {
                        continue;
                    };
                    if best.is_some_and(|(_, t)| t < entry) {
                        continue;
                    }
                    let fraction = if let Some(placed) = self.meshes.get(&idx) {
                        let start = sub(a, placed.offset);
                        let end = sub(b, placed.offset);
                        if any_hit {
                            let mut hit_t = None;
                            for part in placed.parts.iter() {
                                if part.door.is_some_and(|d| {
                                    open_guard
                                        .as_ref()
                                        .is_some_and(|open| open.contains(&(c.building_oid, d)))
                                }) {
                                    continue;
                                }
                                if let Some(t) = part.cast(start, end, placed.basis, half) {
                                    hit_t = Some(t);
                                    break;
                                }
                            }
                            hit_t
                        } else {
                            placed
                                .parts
                                .iter()
                                .filter(|part| {
                                    part.door.is_none_or(|d| {
                                        open_guard
                                            .as_ref()
                                            .is_none_or(|open| !open.contains(&(c.building_oid, d)))
                                    })
                                })
                                .filter_map(|part| part.cast(start, end, placed.basis, half))
                                .min_by(f32::total_cmp)
                        }
                    } else if precise_only
                        || (point_inside_aabb(a, lo, hi) && point_inside_aabb(b, lo, hi))
                    {
                        None
                    } else {
                        Some(entry)
                    };
                    if let Some(t) = fraction {
                        if any_hit {
                            return Some((c.building_oid, t));
                        }
                        if best.is_none_or(|(id, old)| t < old || (t == old && c.building_oid < id))
                        {
                            best = Some((c.building_oid, t));
                        }
                    }
                }
            }
        }
        best
    }
}

#[inline]
fn point_inside_aabb(p: [f32; 3], min: [f32; 3], max: [f32; 3]) -> bool {
    p[0] >= min[0]
        && p[0] <= max[0]
        && p[1] >= min[1]
        && p[1] <= max[1]
        && p[2] >= min[2]
        && p[2] <= max[2]
}

#[inline]
fn segment_entry_precomputed(
    origin: [f32; 3],
    parallel: [bool; 3],
    inv_dir: [f32; 3],
    min: [f32; 3],
    max: [f32; 3],
) -> Option<f32> {
    let mut t_min = 0.0f32;
    let mut t_max = 1.0f32;
    for axis in 0..3 {
        if parallel[axis] {
            if origin[axis] < min[axis] || origin[axis] > max[axis] {
                return None;
            }
        } else {
            let inv = inv_dir[axis];
            let mut t1 = (min[axis] - origin[axis]) * inv;
            let mut t2 = (max[axis] - origin[axis]) * inv;
            if t1 > t2 {
                core::mem::swap(&mut t1, &mut t2);
            }
            t_min = t_min.max(t1);
            t_max = t_max.min(t2);
            if t_min > t_max {
                return None;
            }
        }
    }
    Some(t_min)
}

/// Parse `ODOL` v50+ `ModelInfo` local `bboxMin` / `bboxMax` (`base + 48..72` bytes).
pub fn parse_odol_model_bbox(bytes: &[u8]) -> Option<([f32; 3], [f32; 3])> {
    if bytes.len() < 16 || &bytes[..4] != b"ODOL" {
        return None;
    }
    let ver = u32::from_le_bytes(bytes[4..8].try_into().ok()?);
    let lod_cnt = u32::from_le_bytes(bytes[8..12].try_into().ok()?) as usize;
    if ver < 50 || !(1..=32).contains(&lod_cnt) {
        return None;
    }
    let bbox_off = 12 + lod_cnt * 4 + 48;
    if bbox_off + 24 > bytes.len() {
        return None;
    }
    let min = [
        f32::from_le_bytes(bytes[bbox_off..bbox_off + 4].try_into().ok()?),
        f32::from_le_bytes(bytes[bbox_off + 4..bbox_off + 8].try_into().ok()?),
        f32::from_le_bytes(bytes[bbox_off + 8..bbox_off + 12].try_into().ok()?),
    ];
    let max = [
        f32::from_le_bytes(bytes[bbox_off + 12..bbox_off + 16].try_into().ok()?),
        f32::from_le_bytes(bytes[bbox_off + 16..bbox_off + 20].try_into().ok()?),
        f32::from_le_bytes(bytes[bbox_off + 20..bbox_off + 24].try_into().ok()?),
    ];
    if !min.iter().all(|v| v.is_finite()) || !max.iter().all(|v| v.is_finite()) {
        return None;
    }
    for axis in 0..3 {
        let ext = max[axis] - min[axis];
        if !ext.is_finite() || !(0.5..=250.0).contains(&ext) {
            return None;
        }
    }
    Some((min, max))
}

fn fallback_building_local_bbox(class_lower: &str) -> ([f32; 3], [f32; 3]) {
    if class_lower.contains("fence") || class_lower.contains("railing") {
        ([-1.5, -0.5, -0.15], [1.5, 1.2, 0.15])
    } else if class_lower.contains("shed") || class_lower.contains("garage") {
        ([-2.5, -1.5, -2.5], [2.5, 2.5, 2.5])
    } else if class_lower.contains("barn")
        || class_lower.contains("hangar")
        || class_lower.contains("factory")
        || class_lower.contains("ind_")
    {
        ([-8.0, -3.0, -10.0], [8.0, 6.0, 10.0])
    } else {
        ([-4.5, -2.5, -4.5], [4.5, 4.5, 4.5])
    }
}

/// Door metadata & `ViewGeometry` `componentIndex -> doorIndex` lookup for a building model.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StaticBuildingModel {
    pub class_name: String,
    pub door_count: usize,
    pub anim_count: usize,
    pub door_to_anim: Vec<usize>,
    pub component_to_door: HashMap<i32, usize>,
}

/// A pre-baked static WRP map building instance with its `.423` network `object_id`.
#[derive(Debug, Clone, PartialEq)]
pub struct StaticBuildingInstance {
    pub object_id: u64,
    pub position: [f32; 3],
    pub model_idx: usize,
}

/// Authoritative index mapping pre-baked map `object_id` and `componentIndex` to `doorIndex`.
#[derive(Debug, Clone, Default)]
pub struct StaticBuildingDoorIndex {
    extra_animations: FxHashMap<usize, Vec<(usize, usize)>>,
    anchors: FxHashMap<(u64, usize), Vec<Point>>,
    models: Vec<StaticBuildingModel>,
    models_by_class: FxHashMap<String, usize>,
    model_local_anchors: FxHashMap<usize, Vec<(usize, Vec<Point>)>>,
    by_object_id: FxHashMap<u64, StaticBuildingInstance>,
}

impl StaticBuildingDoorIndex {
    pub fn empty() -> Self {
        Self::default()
    }

    pub fn from_parts(
        models: Vec<StaticBuildingModel>,
        instances: Vec<StaticBuildingInstance>,
    ) -> Self {
        let mut models_by_class = fx_hash_map_with_capacity(models.len());
        for (idx, model) in models.iter().enumerate() {
            models_by_class.insert(model.class_name.to_ascii_lowercase(), idx);
        }
        let mut by_object_id = fx_hash_map_with_capacity(instances.len());
        for inst in instances {
            if inst.model_idx < models.len() {
                by_object_id.insert(inst.object_id, inst);
            }
        }
        Self {
            models,
            models_by_class,
            by_object_id,
            ..Default::default()
        }
    }

    pub fn is_empty(&self) -> bool {
        self.by_object_id.is_empty()
    }

    pub fn building_count(&self) -> usize {
        self.by_object_id.len()
    }

    pub fn model_count(&self) -> usize {
        self.models.len()
    }

    pub fn iter_instances(&self) -> impl Iterator<Item = &StaticBuildingInstance> {
        self.by_object_id.values()
    }

    #[inline]
    pub fn get_building(
        &self,
        object_id: u64,
    ) -> Option<(&StaticBuildingInstance, &StaticBuildingModel)> {
        let inst = self.by_object_id.get(&object_id)?;
        let model = self.models.get(inst.model_idx)?;
        Some((inst, model))
    }

    pub fn anchor(&self, oid: u64, door: usize) -> Option<Point> {
        self.door_points(oid, door).first().copied()
    }

    /// Doorway center followed by additional portal samples for broad gates.
    #[inline]
    pub fn door_points(&self, oid: u64, door: usize) -> &[Point] {
        self.anchors.get(&(oid, door)).map_or(&[], Vec::as_slice)
    }

    /// Resolves the closest door at a cursor hit point on `oid`, using `want_open` / `current_states`
    /// as a tie-breaker when two adjacent doors are within 0.35 m of each other, falling back to a
    /// wider 3.5 m leaf search for open/wide gates.
    pub fn resolve_at_hit_with_state(
        &self,
        oid: u64,
        hit: Point,
        want_open: Option<bool>,
        current_states: Option<&[bool]>,
    ) -> Option<(&StaticBuildingInstance, &StaticBuildingModel, usize)> {
        let tight = self.resolve_at_hit_with_state_bounds(
            oid,
            hit,
            want_open,
            current_states,
            1.8,
            1.6,
            0.35,
        );
        if let (Some((_, _, d)), Some(want), Some(states)) = (tight, want_open, current_states)
            && states.get(d).copied().unwrap_or(false) == want
            && let Some(wide) = self.resolve_at_hit_with_state_bounds(
                oid,
                hit,
                want_open,
                current_states,
                3.5,
                2.2,
                3.5,
            )
            && states.get(wide.2).copied().unwrap_or(false) != want
        {
            return Some(wide);
        }
        tight.or_else(|| {
            self.resolve_at_hit_with_state_bounds(
                oid,
                hit,
                want_open,
                current_states,
                3.5,
                2.2,
                3.5,
            )
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn resolve_at_hit_with_state_bounds(
        &self,
        oid: u64,
        hit: Point,
        want_open: Option<bool>,
        current_states: Option<&[bool]>,
        max_horiz_m: f32,
        max_vert_m: f32,
        tie_window_m: f32,
    ) -> Option<(&StaticBuildingInstance, &StaticBuildingModel, usize)> {
        let (inst, model) = self.get_building(oid)?;
        let max_horiz_sq = max_horiz_m * max_horiz_m;
        let mut best: Option<(usize, f32)> = None;
        for d in 0..model.door_count {
            let Some(door_dist_sq) = self
                .door_points(oid, d)
                .iter()
                .filter_map(|p| {
                    let dx = p[0] - hit[0];
                    let dy = p[1] - hit[1];
                    let dz = p[2] - hit[2];
                    (dx * dx + dz * dz <= max_horiz_sq && dy.abs() <= max_vert_m)
                        .then_some(dx * dx + dy * dy + dz * dz)
                })
                .min_by(f32::total_cmp)
            else {
                continue;
            };
            let replace = match best {
                None => true,
                Some((best_d, best_sq)) => {
                    let best_dist = best_sq.sqrt();
                    let cur_dist = door_dist_sq.sqrt();
                    if (cur_dist - best_dist).abs() <= tie_window_m
                        && let (Some(want), Some(states)) = (want_open, current_states)
                    {
                        let best_matches_want = states.get(best_d).copied().unwrap_or(false) != want;
                        let cur_matches_want = states.get(d).copied().unwrap_or(false) != want;
                        if cur_matches_want != best_matches_want {
                            cur_matches_want
                        } else {
                            door_dist_sq < best_sq
                        }
                    } else {
                        door_dist_sq < best_sq
                    }
                }
            };
            if replace {
                best = Some((d, door_dist_sq));
            }
        }
        best.map(|(idx, _)| (inst, model, idx))
    }

    /// Spatial fallback resolving the nearest door anchor to `hit` within `max_dist_m`
    /// even when the client sent an unmapped or unmatched `component_idx`.
    pub fn resolve_door_near_hit(
        &self,
        hit: Point,
        max_dist_m: f32,
        want_open: Option<bool>,
        is_open: impl Fn(u64, usize) -> bool,
    ) -> Option<(&StaticBuildingInstance, &StaticBuildingModel, usize)> {
        if !hit.iter().all(|c| c.is_finite()) || !max_dist_m.is_finite() || max_dist_m <= 0.0 {
            return None;
        }
        let max_horiz_sq = max_dist_m * max_dist_m;
        let mut best: Option<(&StaticBuildingInstance, &StaticBuildingModel, usize, f32, bool)> =
            None;
        for inst in self.by_object_id.values() {
            if (inst.position[0] - hit[0]).abs() > 60.0
                || (inst.position[2] - hit[2]).abs() > 60.0
            {
                continue;
            }
            let Some(model) = self.models.get(inst.model_idx) else {
                continue;
            };
            for d in 0..model.door_count {
                let Some(door_dist_sq) = self
                    .door_points(inst.object_id, d)
                    .iter()
                    .filter_map(|p| {
                        let dx = p[0] - hit[0];
                        let dy = p[1] - hit[1];
                        let dz = p[2] - hit[2];
                        (dx * dx + dz * dz <= max_horiz_sq && dy.abs() <= 2.0)
                            .then_some(dx * dx + dy * dy + dz * dz)
                    })
                    .min_by(f32::total_cmp)
                else {
                    continue;
                };
                let matches_want =
                    want_open.is_some_and(|want| is_open(inst.object_id, d) != want);
                let replace = match best {
                    None => true,
                    Some((_, _, _, best_sq, best_matches)) => {
                        let best_dist = best_sq.sqrt();
                        let cur_dist = door_dist_sq.sqrt();
                        if want_open.is_some()
                            && (cur_dist - best_dist).abs() <= 0.35
                            && matches_want != best_matches
                        {
                            matches_want
                        } else {
                            door_dist_sq < best_sq
                        }
                    }
                };
                if replace {
                    best = Some((inst, model, d, door_dist_sq, matches_want));
                }
            }
        }
        best.map(|(inst, model, d, _, _)| (inst, model, d))
    }

    /// For unknown component numbers accept only a unique hit on the
    /// requested building. Two adjacent candidate leaves are ambiguous.
    pub fn resolve_at_hit(
        &self,
        oid: u64,
        hit: Point,
    ) -> Option<(&StaticBuildingInstance, &StaticBuildingModel, usize)> {
        let (inst, model) = self.get_building(oid)?;
        let mut matches = (0..model.door_count).filter(|&d| {
            self.door_points(oid, d).iter().any(|p| {
                let dx = p[0] - hit[0];
                let dz = p[2] - hit[2];
                dx * dx + dz * dz <= 1.1 * 1.1 && (p[1] - hit[1]).abs() <= 1.25
            })
        });
        let idx = matches.next()?;
        matches.next().is_none().then_some((inst, model, idx))
    }

    pub fn animation_phases_for_model(&self, model_idx: usize, doors: &[bool]) -> Option<Vec<f32>> {
        let model = self.models.get(model_idx)?;
        let mut phases = vec![0.; model.anim_count];
        for (d, a) in model.door_to_anim.iter().copied().enumerate().chain(
            self.extra_animations
                .get(&model_idx)
                .into_iter()
                .flatten()
                .copied(),
        ) {
            if doors.get(d) == Some(&true) {
                *phases.get_mut(a)? = 1.
            }
        }
        Some(phases)
    }

    pub fn animation_phases(&self, oid: u64, doors: &[bool]) -> Option<Vec<f32>> {
        let inst = self.by_object_id.get(&oid)?;
        self.animation_phases_for_model(inst.model_idx, doors)
    }

    /// Look up a door model definition by classname (case-insensitive), falling back
    /// to stripping a trailing `_DE` dynamic-event suffix when inherited aliases are absent.
    pub fn get_model_by_class(&self, class_name: &str) -> Option<(usize, &StaticBuildingModel)> {
        let low = class_name.to_ascii_lowercase();
        let idx = self
            .models_by_class
            .get(&low)
            .copied()
            .or_else(|| {
                low.strip_suffix("_de")
                    .and_then(|base| self.models_by_class.get(base).copied())
            })?;
        self.models.get(idx).map(|m| (idx, m))
    }

    /// Resolve a door index for a dynamic or template-backed `EntityKind::Building` instance.
    #[allow(clippy::too_many_arguments)]
    pub fn resolve_model_door(
        &self,
        model_idx: usize,
        component_index: i32,
        building_pos: [f32; 3],
        building_basis: [f32; 9],
        hit: Option<Point>,
        want_open: Option<bool>,
        current_states: Option<&[bool]>,
    ) -> Option<usize> {
        let model = self.models.get(model_idx)?;
        if model.door_count == 0 {
            return None;
        }
        if component_index >= 0
            && let Some(&door_idx) = model.component_to_door.get(&component_index)
            && door_idx < model.door_count
        {
            return Some(door_idx);
        }
        if let Some(hit_pos) = hit
            && let Some(local_anchors) = self.model_local_anchors.get(&model_idx)
        {
            let mut best: Option<(usize, f32)> = None;
            for (d, points) in local_anchors {
                if *d >= model.door_count {
                    continue;
                }
                let Some(door_dist_sq) = points
                    .iter()
                    .filter_map(|&local_p| {
                        let p = transform(building_basis, building_pos, local_p);
                        let dx = p[0] - hit_pos[0];
                        let dy = p[1] - hit_pos[1];
                        let dz = p[2] - hit_pos[2];
                        (dx * dx + dz * dz <= 2.5 * 2.5 && dy.abs() <= 2.0)
                            .then_some(dx * dx + dy * dy + dz * dz)
                    })
                    .min_by(f32::total_cmp)
                else {
                    continue;
                };
                let replace = match best {
                    None => true,
                    Some((best_d, best_sq)) => {
                        let best_dist = best_sq.sqrt();
                        let cur_dist = door_dist_sq.sqrt();
                        if (cur_dist - best_dist).abs() <= 0.15
                            && let (Some(want), Some(states)) = (want_open, current_states)
                        {
                            let best_matches_want =
                                states.get(best_d).copied().unwrap_or(false) != want;
                            let cur_matches_want = states.get(*d).copied().unwrap_or(false) != want;
                            if cur_matches_want != best_matches_want {
                                cur_matches_want
                            } else {
                                door_dist_sq < best_sq
                            }
                        } else {
                            door_dist_sq < best_sq
                        }
                    }
                };
                if replace {
                    best = Some((*d, door_dist_sq));
                }
            }
            if let Some((door_idx, _)) = best {
                return Some(door_idx);
            }
        }
        if model.door_count == 1 {
            return Some(0);
        }
        // Retail models like `Land_Container_1Bo_DE` / `Land_Train_Wagon_Box_DE` can emit twin
        // missing-geometry warnings with `component_index >= 0` and no mapped ViewGeo components.
        if component_index >= 0 {
            let mut idx = (component_index as usize) % model.door_count;
            if let (Some(want), Some(states)) = (want_open, current_states)
                && states.get(idx).copied().unwrap_or(false) == want
                && let Some(alt) = (0..model.door_count)
                    .find(|&d| states.get(d).copied().unwrap_or(false) != want)
            {
                idx = alt;
            }
            return Some(idx);
        }
        None
    }

    pub fn resolve_door(
        &self,
        object_id: u64,
        component_index: i32,
    ) -> Option<(&StaticBuildingInstance, &StaticBuildingModel, usize)> {
        let (inst, model) = self.get_building(object_id)?;
        if model.door_count == 0 || component_index < 0 {
            return None;
        }
        if let Some(&door_idx) = model.component_to_door.get(&component_index)
            && door_idx < model.door_count
        {
            return Some((inst, model, door_idx));
        }
        if model.door_count == 1 && model.component_to_door.is_empty() {
            return Some((inst, model, 0));
        }
        None
    }

    /// Bounded `component_index % door_count` fallback (preferring `!= want_open`) for static
    /// multi-door buildings when both `component_to_door` and door `anchors` are empty.
    pub fn resolve_multi_door_fallback(
        &self,
        object_id: u64,
        component_index: i32,
        want_open: Option<bool>,
        current_states: Option<&[bool]>,
    ) -> Option<(&StaticBuildingInstance, &StaticBuildingModel, usize)> {
        let (inst, model) = self.get_building(object_id)?;
        if model.door_count <= 1 || component_index < 0 || !model.component_to_door.is_empty() {
            return None;
        }
        if (0..model.door_count).any(|d| !self.door_points(object_id, d).is_empty()) {
            return None;
        }
        let mut idx = (component_index as usize) % model.door_count;
        if let (Some(want), Some(states)) = (want_open, current_states)
            && states.get(idx).copied().unwrap_or(false) == want
            && let Some(alt) = (0..model.door_count)
                .find(|&d| states.get(d).copied().unwrap_or(false) != want)
        {
            idx = alt;
        }
        Some((inst, model, idx))
    }

    pub fn resolve_door_near(
        &self,
        anchor: [f32; 3],
        component_index: i32,
        max_dist_m: f32,
    ) -> Option<(&StaticBuildingInstance, &StaticBuildingModel, usize)> {
        if !anchor.iter().all(|c| c.is_finite()) || !max_dist_m.is_finite() || max_dist_m <= 0.0 {
            return None;
        }
        let max_dist_sq = max_dist_m * max_dist_m;
        let single_fallback_max_sq = max_dist_m.min(14.0).powi(2);

        let mut best_exact: Option<(f32, &StaticBuildingInstance, &StaticBuildingModel, usize)> =
            None;
        let mut best_single: Option<(f32, &StaticBuildingInstance, &StaticBuildingModel, usize)> =
            None;

        for inst in self.by_object_id.values() {
            let Some((_, model, door)) = self.resolve_door(inst.object_id, component_index) else {
                continue;
            };
            let points = self.door_points(inst.object_id, door);
            let distance = |&p: &Point| {
                let delta = sub(p, anchor);
                static_mesh::dot(delta, delta)
            };
            let dist_sq = points
                .iter()
                .map(distance)
                .min_by(f32::total_cmp)
                .unwrap_or_else(|| distance(&inst.position));
            let fallback = model.component_to_door.is_empty();
            if dist_sq > max_dist_sq || (fallback && dist_sq > single_fallback_max_sq) {
                continue;
            }
            let best = if fallback {
                &mut best_single
            } else {
                &mut best_exact
            };
            if best.is_none_or(|(d, old, ..)| (dist_sq, inst.object_id) < (d, old.object_id)) {
                *best = Some((dist_sq, inst, model, door));
            }
        }

        best_exact
            .or(best_single)
            .map(|(_, inst, model, door_idx)| (inst, model, door_idx))
    }

    /// Load classified WRP buildings + `structures*.pbo` `config.bin` & ODOL v56 `ViewGeometry`
    /// door mappings from `server_root/addons` (default `ChernarusPlus`).
    pub fn load_from_server_root(server_root: &Path) -> io::Result<Self> {
        let (doors, _) = Self::load_with_colliders_from_server_root(server_root)?;
        Ok(doors)
    }

    /// Load classified WRP doors for a named world (`ChernarusPlus`, `Enoch`, `Sakhal`, etc.).
    pub fn load_for_world(server_root: &Path, world_name: &str) -> io::Result<Self> {
        let (doors, _) = Self::load_for_world_with_colliders(server_root, world_name)?;
        Ok(doors)
    }

    /// Load classified WRP door mappings and placed ODOL colliders for `ChernarusPlus`.
    pub fn load_with_colliders_from_server_root(
        server_root: &Path,
    ) -> io::Result<(Self, StaticBuildingColliderIndex)> {
        Self::load_for_world_with_colliders(server_root, "ChernarusPlus")
    }

    /// Load classified WRP door mappings and placed ODOL colliders for `world_name`.
    pub fn load_for_world_with_colliders(
        server_root: &Path,
        world_name: &str,
    ) -> io::Result<(Self, StaticBuildingColliderIndex)> {
        Self::load_with_placements(server_root, world_name, Vec::new())
    }

    pub fn load_with_placements(
        server_root: &Path,
        world_name: &str,
        groups: Vec<crate::MapGroupInstance>,
    ) -> io::Result<(Self, StaticBuildingColliderIndex)> {
        let spec = crate::wrp_loader::WorldMapSpec::from_world_name(world_name);
        let addon_dirs: Vec<_> = crate::wrp_loader::addon_dirs(server_root).collect();
        if addon_dirs.is_empty() {
            return Ok((Self::empty(), StaticBuildingColliderIndex::empty()));
        }

        let mut wrp_pbo: Option<PathBuf> = None;
        'outer: for hint in &spec.pbo_hints {
            let low = hint.to_ascii_lowercase();
            for dir in &addon_dirs {
                if let Some(found) = find_case_insensitive_file(dir, &low) {
                    wrp_pbo = Some(found);
                    break 'outer;
                }
            }
        }
        let Some(wrp_pbo) = wrp_pbo else {
            return Ok((Self::empty(), StaticBuildingColliderIndex::empty()));
        };

        Self::load_from_world_pbo_with_placements(
            &wrp_pbo,
            &spec.wrp_filename,
            &[server_root],
            groups,
        )
    }

    pub fn load_from_world_pbo(
        wrp_pbo: &Path,
        wrp_filename: &str,
        roots: &[&Path],
    ) -> io::Result<(Self, StaticBuildingColliderIndex)> {
        Self::load_from_world_pbo_with_placements(wrp_pbo, wrp_filename, roots, Vec::new())
    }

    /// Use the terrain resolver's exact PBO and member, with mission placements
    /// as the orientation fallback for instances without a WRP transform.
    pub fn load_from_world_pbo_with_placements(
        wrp_pbo: &Path,
        wrp_filename: &str,
        roots: &[&Path],
        groups: Vec<crate::MapGroupInstance>,
    ) -> io::Result<(Self, StaticBuildingColliderIndex)> {
        let addon_dirs: Vec<_> = roots
            .iter()
            .flat_map(|root| crate::wrp_loader::addon_dirs(root))
            .collect();
        let mut p3d_index: HashMap<String, PboMemberLoc> = HashMap::new();
        let mut cfg_classes: HashMap<String, CfgVehicleDoors> = HashMap::new();

        for dir in &addon_dirs {
            let mut paths = std::fs::read_dir(dir)?
                .map(|e| e.map(|v| v.path()))
                .collect::<io::Result<Vec<_>>>()?;
            paths.sort();
            for path in paths {
                if !path.is_file() {
                    continue;
                }
                let Some(fname) = path.file_name().and_then(|n| n.to_str()) else {
                    continue;
                };
                let lower = fname.to_ascii_lowercase();
                let structures = lower.contains("structures") || lower.contains("buildings");
                let terrain_models = ["plants", "rocks", "ponds", "water", "nature"]
                    .iter()
                    .any(|name| lower.contains(name));
                if !(lower.ends_with(".pbo") && (structures || terrain_models)) {
                    continue;
                }
                let Ok(members) = read_pbo_directory(&path) else {
                    continue;
                };
                for m in members {
                    if m.packing != 0 {
                        continue;
                    }
                    if m.full_name.ends_with(".p3d") {
                        p3d_index.insert(
                            m.full_name.clone(),
                            PboMemberLoc {
                                pbo_path: path.clone(),
                                offset: m.offset,
                                size: m.data_size,
                            },
                        );
                    } else if structures
                        && m.full_name.ends_with("config.bin")
                        && m.data_size <= 64 << 20
                        && let Ok(cfg_bytes) = read_span(&path, m.offset, m.data_size)
                    {
                        let _ = parse_cfg_vehicles_doors(&cfg_bytes, &mut cfg_classes);
                    }
                }
            }
        }

        let wrp_entries = load_wrp_classified_buildings(wrp_pbo, wrp_filename)?;
        if wrp_entries.is_empty() {
            return Ok((Self::empty(), StaticBuildingColliderIndex::empty()));
        }

        let mut cache = HashMap::new();
        let mut doors = Self::default();
        let mut meshes = FxHashMap::default();
        let mut colliders = Vec::with_capacity(wrp_entries.len());
        use crate::traversal::{Feature, Features};
        let mut features = Features::default();
        let mut orientations = HashMap::new();
        for mut inst in groups {
            if inst.rpy_deg == [0.; 3] {
                inst.rpy_deg[2] = 90. - inst.angle_deg
            }
            orientations.insert(
                (
                    inst.name.to_ascii_lowercase(),
                    inst.pos.map(|v| v.round() as i32),
                ),
                crate::instance_orientation_matrix(&inst),
            );
        }

        for rec in wrp_entries {
            let feature =
                Feature::classify(&rec.class_lower).or_else(|| Feature::classify(&rec.p3d_lower));
            let basis = rec
                .basis
                .or_else(|| {
                    orientations
                        .get(&(
                            rec.class_lower.clone(),
                            rec.position.map(|v| v.round() as i32),
                        ))
                        .copied()
                })
                .unwrap_or(IDENTITY);
            let (model_idx, local_bbox, geometry) = cache
                .entry((rec.class_lower.clone(), rec.p3d_lower.clone()))
                .or_insert_with(|| {
                    let cfg = inherited_config(&rec.class_lower, &cfg_classes);
                    let bytes = p3d_index
                        .get(&rec.p3d_lower)
                        .filter(|loc| loc.size <= 64 << 20)
                        .and_then(|loc| read_span(&loc.pbo_path, loc.offset, loc.size).ok())
                        .unwrap_or_default();
                    let idx = build_static_building_model(&rec.class_lower, &cfg, &bytes).map(
                        |(model, extra)| {
                            let idx = doors.models.len();
                            doors.models.push(model);
                            doors.models_by_class.insert(rec.class_lower.clone(), idx);
                            if !extra.is_empty() {
                                doors.extra_animations.insert(idx, extra);
                            }
                            idx
                        },
                    );
                    let geo = geometry::load(&bytes, &cfg, &p3d_index);
                    if let (Some(model_idx), Some(geo_ref)) = (idx, geo.as_ref())
                        && !geo_ref.anchors.is_empty()
                    {
                        let mut local = geo_ref.anchors.clone();
                        local.sort_by_key(|(d, _)| *d);
                        doors.model_local_anchors.insert(model_idx, local);
                    }
                    let bbox = geo
                        .as_ref()
                        .map(|g| g.bounds)
                        .or_else(|| parse_odol_model_bbox(&bytes))
                        .unwrap_or_else(|| fallback_building_local_bbox(&rec.class_lower));
                    (idx, bbox, geo)
                });
            if rec.class_lower.is_empty() && geometry.is_none() {
                continue;
            }
            let (min, max) = static_mesh::placed_bounds(basis, rec.position, *local_bbox);
            let bounds = StaticBuildingCollider {
                building_oid: rec.object_id,
                min,
                max,
            };
            if let Some(kind) = feature {
                let mut area = bounds.clone();
                if kind == Feature::Pond {
                    area.min[1] = rec.position[1] - 12.;
                    area.max[1] = rec.position[1];
                }
                // A gate's full envelope would allow vaulting a closed panel
                // or charge a vault when walking through its open doorway.
                if kind != Feature::Barrier || model_idx.is_none() || geometry.is_none() {
                    features.insert(kind, area);
                }
                if kind == Feature::Pond {
                    continue;
                }
            }
            if let Some(geo) = geometry {
                meshes.insert(
                    colliders.len(),
                    Placed {
                        basis,
                        offset: rec.position,
                        parts: geo.parts.clone(),
                    },
                );
                for (d, points) in &geo.anchors {
                    doors.anchors.insert(
                        (rec.object_id, *d),
                        points
                            .iter()
                            .map(|&p| transform(basis, rec.position, p))
                            .collect(),
                    );
                }
            }
            colliders.push(bounds);
            if let Some(model_idx) = *model_idx {
                doors.by_object_id.insert(
                    rec.object_id,
                    StaticBuildingInstance {
                        object_id: rec.object_id,
                        position: rec.position,
                        model_idx,
                    },
                );
            }
        }
        let mut remaining_classes: Vec<&String> = cfg_classes
            .keys()
            .filter(|cls| !doors.models_by_class.contains_key(*cls))
            .collect();
        remaining_classes.sort();
        for class_lower in remaining_classes {
            let cfg = inherited_config(class_lower, &cfg_classes);
            if cfg.doors.is_empty() {
                continue;
            }
            let mut ancestor_match: Option<usize> = None;
            let mut cur = cfg_classes
                .get(class_lower)
                .map_or("", |c| c.parent_lower.as_str());
            let mut seen = HashSet::new();
            while !cur.is_empty() && seen.insert(cur) {
                if let Some(&parent_idx) = doors.models_by_class.get(cur)
                    && let Some(parent_model) = doors.models.get(parent_idx)
                    && parent_model.door_count == cfg.doors.len()
                    && parent_model.anim_count >= cfg.anim_sources.len()
                {
                    ancestor_match = Some(parent_idx);
                    break;
                }
                cur = cfg_classes.get(cur).map_or("", |c| c.parent_lower.as_str());
            }
            if ancestor_match.is_none()
                && let Some(base) = class_lower.strip_suffix("_de")
                && let Some(&base_idx) = doors.models_by_class.get(base)
                && let Some(base_model) = doors.models.get(base_idx)
                && base_model.door_count == cfg.doors.len()
                && base_model.anim_count >= cfg.anim_sources.len()
            {
                ancestor_match = Some(base_idx);
            }
            if let Some(parent_idx) = ancestor_match {
                doors.models_by_class.insert(class_lower.clone(), parent_idx);
            } else if let Some((model, extra)) = build_static_building_model(class_lower, &cfg, &[])
            {
                let idx = doors.models.len();
                doors.models.push(model);
                doors.models_by_class.insert(class_lower.clone(), idx);
                if !extra.is_empty() {
                    doors.extra_animations.insert(idx, extra);
                }
            }
        }
        let mut index = StaticBuildingColliderIndex::from_colliders(colliders);
        index.meshes = Arc::new(meshes);
        index.features = features;
        Ok((doors, index))
    }
}

#[derive(Debug, Clone)]
struct PboMember {
    full_name: String,
    packing: u32,
    data_size: u32,
    offset: u64,
}

#[derive(Debug, Clone)]
struct PboMemberLoc {
    pbo_path: PathBuf,
    offset: u64,
    size: u32,
}

#[derive(Debug, Clone, Default)]
struct CfgVehicleDoors {
    parent_lower: String,
    doors: Vec<(String, String)>,
    anim_sources: Vec<String>,
    door_sources: HashMap<String, String>,
}

#[derive(Debug, Clone)]
struct WrpClassifiedRecord {
    basis: Option<[f32; 9]>,
    class_lower: String,
    p3d_lower: String,
    position: [f32; 3],
    object_id: u64,
}

fn find_case_insensitive_file(dir: &Path, expected_lower: &str) -> Option<PathBuf> {
    let entries = std::fs::read_dir(dir).ok()?;
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_file()
            && let Some(name) = path.file_name().and_then(|n| n.to_str())
            && name.to_ascii_lowercase() == expected_lower
        {
            return Some(path);
        }
    }
    None
}

fn read_span(path: &Path, offset: u64, size: u32) -> io::Result<Vec<u8>> {
    let mut file = File::open(path)?;
    file.seek(SeekFrom::Start(offset))?;
    let mut buf = vec![0u8; size as usize];
    file.read_exact(&mut buf)?;
    Ok(buf)
}

fn read_pbo_cstring<R: Read>(reader: &mut R) -> io::Result<String> {
    let mut out = Vec::new();
    let mut byte = [0u8; 1];
    loop {
        reader.read_exact(&mut byte)?;
        if byte[0] == 0 {
            break;
        }
        if out.len() >= MAX_PBO_STRING_LEN {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "PBO header string too long",
            ));
        }
        out.push(byte[0]);
    }
    Ok(String::from_utf8_lossy(&out).into_owned())
}

fn read_pbo_directory(pbo_path: &Path) -> io::Result<Vec<PboMember>> {
    let file = File::open(pbo_path)?;
    let file_len = file.metadata()?.len();
    let mut reader = BufReader::new(file);

    let mut raw_entries: Vec<(String, u32, u32)> = Vec::new();
    let mut prefix = String::new();
    let mut saw_vers = false;

    loop {
        if raw_entries.len() >= MAX_PBO_ENTRIES {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "PBO entry limit exceeded",
            ));
        }
        let name = read_pbo_cstring(&mut reader)?;
        let mut raw_fields = [0u8; 20];
        reader.read_exact(&mut raw_fields)?;
        let mut fields = [0u32; 5];
        for (i, chunk) in raw_fields.chunks_exact(4).enumerate() {
            fields[i] = u32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]);
        }
        if name.is_empty() {
            if fields[0] == PBO_VERS_TAG && !saw_vers && raw_entries.is_empty() {
                saw_vers = true;
                loop {
                    let k = read_pbo_cstring(&mut reader)?;
                    if k.is_empty() {
                        break;
                    }
                    let v = read_pbo_cstring(&mut reader)?;
                    if k.eq_ignore_ascii_case("prefix") {
                        prefix = v.replace('/', "\\").trim_matches('\\').to_ascii_lowercase();
                    }
                }
                continue;
            }
            break;
        }
        raw_entries.push((
            name.replace('/', "\\").to_ascii_lowercase(),
            fields[0],
            fields[4],
        ));
    }

    let mut cur = reader.stream_position()?;
    let mut out = Vec::with_capacity(raw_entries.len());
    for (name, packing, data_size) in raw_entries {
        let next = cur
            .checked_add(u64::from(data_size))
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "PBO offset overflow"))?;
        if next > file_len {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "PBO member exceeds EOF",
            ));
        }
        let full_name = if prefix.is_empty() {
            name
        } else {
            format!("{prefix}\\{name}")
        };
        out.push(PboMember {
            full_name,
            packing,
            data_size,
            offset: cur,
        });
        cur = next;
    }
    Ok(out)
}

fn read_cstr(buf: &[u8], off: usize) -> Option<(String, usize)> {
    let rel_end = buf.get(off..)?.iter().position(|&b| b == 0)?;
    let end = off + rel_end;
    let s = String::from_utf8_lossy(&buf[off..end]).into_owned();
    Some((s, end + 1))
}

fn read_rap_int(buf: &[u8], mut off: usize) -> Option<(usize, usize)> {
    let mut val = 0usize;
    let mut shift = 0u32;
    for _ in 0..5 {
        let b = *buf.get(off)?;
        off += 1;
        val |= usize::from(b & 0x7F) << shift;
        if (b & 0x80) == 0 {
            return Some((val, off));
        }
        shift += 7;
    }
    None
}

fn skip_rap_array(buf: &[u8], mut off: usize, depth: u8) -> Option<usize> {
    if depth > 16 {
        return None;
    }
    let (n, next) = read_rap_int(buf, off)?;
    off = next;
    for _ in 0..n {
        let t = *buf.get(off)?;
        off += 1;
        match t {
            0 | 4 => {
                let (_, n_off) = read_cstr(buf, off)?;
                off = n_off;
            }
            1 | 2 => {
                if off + 4 > buf.len() {
                    return None;
                }
                off += 4;
            }
            3 => {
                off = skip_rap_array(buf, off, depth + 1)?;
            }
            _ => return None,
        }
    }
    Some(off)
}

struct ParsedRapClass {
    parent_lower: String,
    subclasses: Vec<(String, usize)>,
    props_lower: HashMap<String, String>,
    ints_lower: HashMap<String, i32>,
}

fn parse_rap_class_shallow(buf: &[u8], mut off: usize) -> Option<ParsedRapClass> {
    let (parent, next) = read_cstr(buf, off)?;
    off = next;
    let (count, next) = read_rap_int(buf, off)?;
    off = next;
    let mut subclasses = Vec::new();
    let mut props_lower = HashMap::new();
    let mut ints_lower = HashMap::new();
    for _ in 0..count {
        let etype = *buf.get(off)?;
        off += 1;
        match etype {
            0 => {
                let (cname, n_off) = read_cstr(buf, off)?;
                off = n_off;
                if off + 4 > buf.len() {
                    return None;
                }
                let coff = u32::from_le_bytes(buf[off..off + 4].try_into().ok()?) as usize;
                off += 4;
                subclasses.push((cname, coff));
            }
            1 => {
                let vtype = *buf.get(off)?;
                off += 1;
                let (vname, n_off) = read_cstr(buf, off)?;
                off = n_off;
                match vtype {
                    0 | 4 => {
                        let (val, n_off) = read_cstr(buf, off)?;
                        off = n_off;
                        props_lower.insert(vname.to_ascii_lowercase(), val.to_ascii_lowercase());
                    }
                    1 => {
                        if off + 4 > buf.len() {
                            return None;
                        }
                        off += 4;
                    }
                    2 => {
                        if off + 4 > buf.len() {
                            return None;
                        }
                        let val = i32::from_le_bytes(buf[off..off + 4].try_into().ok()?);
                        off += 4;
                        ints_lower.insert(vname.to_ascii_lowercase(), val);
                    }
                    _ => return None,
                }
            }
            2 => {
                let (_, n_off) = read_cstr(buf, off)?;
                off = skip_rap_array(buf, n_off, 0)?;
            }
            3 | 4 => {
                let (_, n_off) = read_cstr(buf, off)?;
                off = n_off;
            }
            5 => {
                if off + 4 > buf.len() {
                    return None;
                }
                off += 4;
                let (_, n_off) = read_cstr(buf, off)?;
                off = skip_rap_array(buf, n_off, 0)?;
            }
            _ => return None,
        }
    }
    Some(ParsedRapClass {
        parent_lower: parent.to_ascii_lowercase(),
        subclasses,
        props_lower,
        ints_lower,
    })
}

fn parse_cfg_vehicles_doors(buf: &[u8], out: &mut HashMap<String, CfgVehicleDoors>) -> Option<()> {
    if buf.len() < 16 || &buf[..4] != b"\x00raP" {
        return None;
    }
    let root = parse_rap_class_shallow(buf, 16)?;
    for (name, coff) in root.subclasses {
        if !name.eq_ignore_ascii_case("CfgVehicles") {
            continue;
        }
        let cfg_vehicles = parse_rap_class_shallow(buf, coff)?;
        for (vname, voff) in cfg_vehicles.subclasses {
            let Some(veh) = parse_rap_class_shallow(buf, voff) else {
                continue;
            };
            let mut doors = Vec::new();
            let mut anim_sources = Vec::new();
            let mut door_sources = HashMap::new();
            for (ch_name, ch_off) in veh.subclasses {
                if ch_name.eq_ignore_ascii_case("Doors") {
                    if let Some(doors_cls) = parse_rap_class_shallow(buf, ch_off) {
                        for (dname, doff) in doors_cls.subclasses {
                            let d_cls = parse_rap_class_shallow(buf, doff);
                            let comp = d_cls
                                .as_ref()
                                .and_then(|d| d.props_lower.get("component").cloned())
                                .unwrap_or_else(|| dname.to_ascii_lowercase());
                            let dkey = dname.to_ascii_lowercase();
                            if let Some(src) = d_cls
                                .as_ref()
                                .and_then(|d| d.props_lower.get("source"))
                                .filter(|s| !s.is_empty())
                            {
                                door_sources.insert(dkey.clone(), src.clone());
                            }
                            doors.push((dkey, comp));
                        }
                    }
                } else if ch_name.eq_ignore_ascii_case("AnimationSources")
                    && let Some(anims_cls) = parse_rap_class_shallow(buf, ch_off)
                {
                    for (aname, _) in anims_cls.subclasses {
                        anim_sources.push(aname.to_ascii_lowercase());
                    }
                }
            }
            let entry = out.entry(vname.to_ascii_lowercase()).or_default();
            if !veh.parent_lower.is_empty() {
                entry.parent_lower = veh.parent_lower;
            }
            for d in doors {
                if let Some(old) = entry.doors.iter_mut().find(|old| old.0 == d.0) {
                    *old = d;
                } else {
                    entry.doors.push(d);
                }
            }
            for a in anim_sources {
                if !entry.anim_sources.contains(&a) {
                    entry.anim_sources.push(a);
                }
            }
            for (k, v) in door_sources {
                entry.door_sources.insert(k, v);
            }
        }
    }
    Some(())
}

fn parse_cfg_vehicles_rotation_flags(
    buf: &[u8],
    raw: &mut HashMap<String, (String, Option<u32>)>,
) -> Option<()> {
    if buf.len() < 16 || &buf[..4] != b"\x00raP" {
        return None;
    }
    let root = parse_rap_class_shallow(buf, 16)?;
    for (name, coff) in root.subclasses {
        if !name.eq_ignore_ascii_case("CfgVehicles") {
            continue;
        }
        let cfg_vehicles = parse_rap_class_shallow(buf, coff)?;
        for (vname, voff) in cfg_vehicles.subclasses {
            let Some(veh) = parse_rap_class_shallow(buf, voff) else {
                continue;
            };
            let rot = veh
                .ints_lower
                .get("rotationflags")
                .and_then(|&v| (v >= 0).then_some(v as u32));
            let key = vname.to_ascii_lowercase();
            let entry = raw
                .entry(key)
                .or_insert_with(|| (veh.parent_lower.clone(), None));
            if entry.0.is_empty() && !veh.parent_lower.is_empty() {
                entry.0 = veh.parent_lower;
            }
            if rot.is_some() {
                entry.1 = rot;
            }
        }
    }
    Some(())
}

/// Scans `addons_dir/*.pbo` for `CfgVehicles` `rotationFlags` integers and resolves inheritance.
pub fn load_item_rotation_flags(addons_dir: &Path) -> HashMap<String, u32> {
    let mut raw: HashMap<String, (String, Option<u32>)> = HashMap::new();
    let Ok(entries) = std::fs::read_dir(addons_dir) else {
        return HashMap::new();
    };
    let mut paths: Vec<std::path::PathBuf> = entries
        .filter_map(|e| e.ok().map(|v| v.path()))
        .filter(|p| {
            p.is_file()
                && p.extension()
                    .and_then(|e| e.to_str())
                    .is_some_and(|e| e.eq_ignore_ascii_case("pbo"))
        })
        .collect();
    paths.sort();
    for path in paths {
        let Ok(members) = read_pbo_directory(&path) else {
            continue;
        };
        for m in members {
            if m.packing != 0
                || m.data_size > (64 << 20)
                || !m.full_name.ends_with("config.bin")
            {
                continue;
            }
            if let Ok(cfg_bytes) = read_span(&path, m.offset, m.data_size) {
                let _ = parse_cfg_vehicles_rotation_flags(&cfg_bytes, &mut raw);
            }
        }
    }
    let mut out = HashMap::with_capacity(raw.len());
    for cls in raw.keys() {
        let mut cur = cls.as_str();
        for _ in 0..16 {
            let Some((parent, rot)) = raw.get(cur) else {
                break;
            };
            if let Some(val) = rot {
                out.insert(cls.clone(), *val);
                break;
            }
            if parent.is_empty() {
                break;
            }
            cur = parent.as_str();
        }
    }
    out
}

fn parse_wrp_record(buf: &[u8], mut off: usize) -> Option<(WrpClassifiedRecord, usize)> {
    let (cls, next) = read_cstr(buf, off)?;
    if cls.is_empty() || cls.len() > 128 || !cls.bytes().all(|b| (0x20..=0x7E).contains(&b)) {
        return None;
    }
    off = next;
    let (p3d, next) = read_cstr(buf, off)?;
    if p3d.len() < 5 || p3d.len() > 260 || !p3d.to_ascii_lowercase().ends_with(".p3d") {
        return None;
    }
    off = next;
    if off + 20 > buf.len() {
        return None;
    }
    let x = f32::from_le_bytes(buf[off..off + 4].try_into().ok()?);
    let y = f32::from_le_bytes(buf[off + 4..off + 8].try_into().ok()?);
    let z = f32::from_le_bytes(buf[off + 8..off + 12].try_into().ok()?);
    if !x.is_finite()
        || !y.is_finite()
        || !z.is_finite()
        || x.abs() > 50_000.0
        || y.abs() > 10_000.0
        || z.abs() > 50_000.0
    {
        return None;
    }
    let oid_lo = u32::from_le_bytes(buf[off + 12..off + 16].try_into().ok()?);
    let oid_hi = u32::from_le_bytes(buf[off + 16..off + 20].try_into().ok()?);
    if (oid_hi & 0x8000_0000) == 0 {
        return None;
    }
    off += 20;
    let object_id = (u64::from(oid_hi) << 32) | u64::from(oid_lo);
    Some((
        WrpClassifiedRecord {
            basis: None,
            class_lower: cls.to_ascii_lowercase(),
            p3d_lower: p3d
                .replace('/', "\\")
                .trim_start_matches('\\')
                .to_ascii_lowercase(),
            position: [x, y, z],
            object_id,
        },
        off,
    ))
}

fn find_wrp_classified_table_offset(buf: &[u8]) -> Option<(usize, usize)> {
    if buf.len() < 16 {
        return None;
    }
    for pos in 5..buf.len().saturating_sub(32) {
        if buf[pos] != 0 || buf[pos - 1].to_ascii_lowercase() != b'd' {
            continue;
        }
        if !buf[pos - 4..pos].eq_ignore_ascii_case(b".p3d") {
            continue;
        }
        let table_off = pos + 1;
        if table_off + 4 > buf.len() {
            continue;
        }
        let count = u32::from_le_bytes(buf[table_off..table_off + 4].try_into().ok()?) as usize;
        if !(1..=200_000).contains(&count) {
            continue;
        }
        let probe_n = count.min(5);
        let mut off = table_off + 4;
        let mut ok = true;
        for _ in 0..probe_n {
            let Some((_, next)) = parse_wrp_record(buf, off) else {
                ok = false;
                break;
            };
            off = next;
        }
        if ok {
            return Some((table_off + 4, count));
        }
    }
    None
}

fn load_wrp_classified_buildings(
    wrp_pbo: &Path,
    wrp_filename: &str,
) -> io::Result<Vec<WrpClassifiedRecord>> {
    let members = read_pbo_directory(wrp_pbo)?;
    let Some(wrp_member) = members.into_iter().find(|m| {
        m.packing == 0
            && m.full_name
                .rsplit(['/', '\\'])
                .next()
                .is_some_and(|name| name.eq_ignore_ascii_case(wrp_filename))
    }) else {
        return Ok(Vec::new());
    };
    let to_read = (wrp_member.data_size as usize).min(MAX_WRP_SCAN_BYTES);
    let buf = read_span(wrp_pbo, wrp_member.offset, to_read as u32)?;
    let Some((mut off, count)) = find_wrp_classified_table_offset(&buf) else {
        return Ok(Vec::new());
    };
    let table = off - 4;
    let mut out = Vec::with_capacity(count.min(32_768));
    for _ in 0..count {
        let Some((rec, next)) = parse_wrp_record(&buf, off) else {
            break;
        };
        off = next;
        out.push(rec);
    }
    if out.len() == count {
        placements::supplement(wrp_pbo, &wrp_member, &buf, table, off, &mut out)?;
    }
    Ok(out)
}

fn find_odol_view_geometry_range(bytes: &[u8]) -> Option<(usize, usize)> {
    lod_range(bytes, VIEW_GEOMETRY_RES)
}
fn lod_range(bytes: &[u8], resolution: f32) -> Option<(usize, usize)> {
    if bytes.len() < 16 || &bytes[..4] != b"ODOL" {
        return None;
    }
    let ver = u32::from_le_bytes(bytes[4..8].try_into().ok()?);
    let lod_cnt = u32::from_le_bytes(bytes[8..12].try_into().ok()?) as usize;
    if ver < 50 || !(1..=32).contains(&lod_cnt) || 12 + lod_cnt * 4 > bytes.len() {
        return None;
    }
    let mut resolutions = Vec::with_capacity(lod_cnt);
    for i in 0..lod_cnt {
        let o = 12 + i * 4;
        resolutions.push(f32::from_le_bytes(bytes[o..o + 4].try_into().ok()?));
    }
    let vg_idx = resolutions
        .iter()
        .position(|&r| (r - resolution).abs() < resolution * 0.01)?;

    let len_bytes = (bytes.len() as u32).to_le_bytes();
    let search_end = bytes.len().min(65_536);
    let min_base = 12 + lod_cnt * 4;
    let mut pos = min_base + lod_cnt * 4;
    while pos + 4 <= search_end {
        let Some(rel) = bytes[pos..search_end]
            .windows(4)
            .position(|w| w == len_bytes)
        else {
            break;
        };
        let p = pos + rel;
        let base = p.checked_sub(lod_cnt * 4)?;
        if base >= min_base && base + lod_cnt * 8 <= bytes.len() {
            let mut starts = Vec::with_capacity(lod_cnt);
            let mut ends = Vec::with_capacity(lod_cnt);
            let min_data = base + lod_cnt * 8;
            for i in 0..lod_cnt {
                let s_off = base + i * 4;
                let e_off = base + (lod_cnt + i) * 4;
                starts.push(u32::from_le_bytes(bytes[s_off..s_off + 4].try_into().ok()?) as usize);
                ends.push(u32::from_le_bytes(bytes[e_off..e_off + 4].try_into().ok()?) as usize);
            }
            let valid_bounds = (0..lod_cnt)
                .all(|i| starts[i] >= min_data && starts[i] < ends[i] && ends[i] <= bytes.len());
            let contiguous_desc = (0..lod_cnt.saturating_sub(1)).all(|i| starts[i] == ends[i + 1]);
            if valid_bounds && contiguous_desc {
                return Some((starts[vg_idx], ends[vg_idx]));
            }
        }
        pos = p + 1;
    }
    None
}

type Selection = (HashSet<u16>, HashSet<u16>);

fn parse_named_selection_body(seg: &[u8], mut o: usize) -> Option<Selection> {
    fn array(seg: &[u8], o: &mut usize, width: usize) -> Option<Vec<u8>> {
        let n = u32::from_le_bytes(seg.get(*o..*o + 4)?.try_into().ok()?) as usize;
        *o += 4;
        if n > 100_000 {
            return None;
        }
        crate::wrp32::read_array(seg, o, n * width)
    }
    fn indices(data: Vec<u8>) -> HashSet<u16> {
        data.chunks_exact(2)
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .collect()
    }
    let faces = indices(array(seg, &mut o, 2)?);
    if seg.get(o..o + 4)? != [0; 4] || *seg.get(o + 4)? > 1 {
        return None;
    }
    o += 5;
    array(seg, &mut o, 4)?;
    let verts = indices(array(seg, &mut o, 2)?);
    array(seg, &mut o, 1)?;
    Some((faces, verts))
}

// Match explicit class/component names first. Only consume a wing suffix if
// it is not itself the exact name of another independently operable door.
fn door_owner(name: &str, doors: &[(String, String)]) -> Option<usize> {
    let mut best = 0;
    let mut owner = None;
    for (idx, (door, comp)) in doors.iter().enumerate() {
        for key in [door, comp] {
            if key.is_empty() {
                continue;
            }
            let Some(suffix) = name.strip_prefix(key) else {
                continue;
            };
            let score = match suffix {
                "" => usize::MAX,
                "_l" | "_r" | "_left" | "_right" | "left" | "right" | "_1" | "_2" | "_a" | "_b"
                | "_wing1" | "_wing2" => key.len(),
                _ => continue,
            };
            if score > best {
                best = score;
                owner = Some(idx)
            } else if score == best && owner != Some(idx) {
                owner = None
            }
        }
    }
    owner
}

#[derive(Default)]
struct Selections {
    components: Vec<Selection>,
    doors: Vec<Selection>,
}

impl Selections {
    fn read(seg: &[u8], doors: &[(String, String)]) -> Self {
        let mut out = Self {
            components: vec![],
            doors: vec![Selection::default(); doors.len()],
        };
        if doors.is_empty() {
            return out;
        }
        let mut seen = HashSet::new();
        let mut pos = 0;
        while pos < seg.len() {
            let begin = pos;
            while pos < seg.len()
                && (seg[pos].is_ascii_alphanumeric() || matches!(seg[pos], b'_' | b'-'))
            {
                pos += 1
            }
            let end = pos;
            pos += 1;
            if end == begin || end - begin > 128 || seg.get(end) != Some(&0) {
                continue;
            }
            let name = String::from_utf8_lossy(&seg[begin..end]).to_ascii_lowercase();
            if let Some(num) = name
                .strip_prefix("component")
                .and_then(|v| v.parse::<u32>().ok())
                && num > 0
                && !seen.contains(&num)
                && let Some(sel) = parse_named_selection_body(seg, pos)
            {
                seen.insert(num);
                out.components.push(sel);
            }
            if let Some(idx) = door_owner(&name, doors)
                && let Some((faces, verts)) = parse_named_selection_body(seg, pos)
            {
                out.doors[idx].0.extend(faces);
                out.doors[idx].1.extend(verts);
            }
        }
        out
    }

    fn component_map(&self) -> HashMap<i32, usize> {
        let mut map = HashMap::new();
        for (ordinal, (cf, cv)) in self.components.iter().enumerate() {
            let mut best = (0, 0);
            let mut owner = None;
            for (idx, (faces, verts)) in self.doors.iter().enumerate() {
                let score = (
                    cf.intersection(faces).count(),
                    cv.intersection(verts).count(),
                );
                if score > best {
                    best = score;
                    owner = Some(idx)
                } else if score == best {
                    owner = None
                }
            }
            if let Some(idx) = owner {
                map.insert(ordinal as i32, idx);
            }
        }
        map
    }
}

fn map_viewgeo_components_to_doors(seg: &[u8], doors: &[(String, String)]) -> HashMap<i32, usize> {
    Selections::read(seg, doors).component_map()
}

fn inherited_config<'a>(
    class_lower: &'a str,
    cfg_classes: &'a HashMap<String, CfgVehicleDoors>,
) -> CfgVehicleDoors {
    let mut cur = class_lower;
    let mut chain = Vec::new();
    let mut seen = HashSet::new();
    while !cur.is_empty() && seen.insert(cur) {
        let Some(cfg) = cfg_classes.get(cur) else {
            break;
        };
        chain.push(cfg);
        cur = &cfg.parent_lower;
    }
    let mut result = CfgVehicleDoors::default();
    for cfg in chain.into_iter().rev() {
        for d in &cfg.doors {
            if let Some(old) = result.doors.iter_mut().find(|old| old.0 == d.0) {
                *old = d.clone()
            } else {
                result.doors.push(d.clone())
            }
        }
        for a in &cfg.anim_sources {
            if !result.anim_sources.contains(a) {
                result.anim_sources.push(a.clone())
            }
        }
        for (k, v) in &cfg.door_sources {
            result.door_sources.insert(k.clone(), v.clone());
        }
    }
    result
}

fn build_static_building_model(
    class_lower: &str,
    cfg: &CfgVehicleDoors,
    bytes: &[u8],
) -> Option<(StaticBuildingModel, Vec<(usize, usize)>)> {
    let doors = &cfg.doors;
    if doors.is_empty() || doors.len() > 256 || cfg.anim_sources.len() > 4096 {
        return None;
    }
    let mut component_to_door = HashMap::new();
    let mut best_coverage = 0usize;
    for (start, end) in [
        find_odol_view_geometry_range(bytes),
        lod_range(bytes, 1e13),
        lod_range(bytes, 7e15),
    ]
    .into_iter()
    .flatten()
    {
        let map = map_viewgeo_components_to_doors(&bytes[start..end], doors);
        let mut seen_doors = vec![false; doors.len()];
        let mut coverage = 0usize;
        for &d in map.values() {
            if let Some(slot) = seen_doors.get_mut(d)
                && !*slot
            {
                *slot = true;
                coverage += 1;
            }
        }
        if coverage > best_coverage {
            best_coverage = coverage;
            component_to_door = map;
            if best_coverage == doors.len() {
                break;
            }
        }
    }
    let mut anim_count = cfg.anim_sources.len();
    let mut door_to_anim = Vec::new();
    let mut extra = Vec::new();
    for idx in 0..doors.len() {
        let explicit_slot = cfg.door_sources.get(&doors[idx].0).and_then(|src| {
            cfg.anim_sources
                .iter()
                .position(|a| a.eq_ignore_ascii_case(src))
        });
        let mut slots = cfg
            .anim_sources
            .iter()
            .enumerate()
            .filter_map(|(i, a)| (door_owner(a, doors) == Some(idx)).then_some(i));
        let first_slot = explicit_slot.or_else(|| slots.next()).unwrap_or_else(|| {
            anim_count += 1;
            anim_count - 1
        });
        door_to_anim.push(first_slot);
        extra.extend(slots.filter(|&slot| slot != first_slot).map(|slot| (idx, slot)));
    }
    Some((
        StaticBuildingModel {
            class_name: class_lower.to_owned(),
            door_count: doors.len(),
            anim_count,
            door_to_anim,
            component_to_door,
        },
        extra,
    ))
}
#[cfg(test)]
mod tests {
    use super::*;

    pub(super) fn push_named_selection(
        buf: &mut Vec<u8>,
        name: &str,
        faces: &[u16],
        verts: &[u16],
    ) {
        buf.extend_from_slice(name.as_bytes());
        buf.push(0);
        buf.extend_from_slice(&(faces.len() as u32).to_le_bytes());
        for &f in faces {
            buf.extend_from_slice(&f.to_le_bytes());
        }
        buf.extend_from_slice(&0u32.to_le_bytes()); // always0
        buf.push(0); // is_section
        buf.extend_from_slice(&0u32.to_le_bytes()); // section_count
        buf.extend_from_slice(&(verts.len() as u32).to_le_bytes());
        for &v in verts {
            buf.extend_from_slice(&v.to_le_bytes());
        }
        buf.extend_from_slice(&0u32.to_le_bytes()); // weight_count
    }

    #[test]
    fn maps_viewgeo_components_to_doors_including_twin_doors() {
        let mut seg = Vec::new();
        seg.extend_from_slice(&4u32.to_le_bytes());
        push_named_selection(&mut seg, "component57", &[10, 11], &[100, 101]);
        push_named_selection(&mut seg, "component58", &[12, 13], &[102, 103]);
        push_named_selection(&mut seg, "component59", &[20, 21], &[200, 201]);
        push_named_selection(&mut seg, "doorstwin1", &[10, 12], &[100, 102]);
        push_named_selection(&mut seg, "doors3", &[20], &[200]);

        let doors = vec![
            ("doorstwin1".to_owned(), "doorstwin1".to_owned()),
            ("doors3".to_owned(), "doors3".to_owned()),
        ];
        let map = map_viewgeo_components_to_doors(&seg, &doors);
        // 0-based ordinal indices in ViewGeometry `componentNN` list:
        // component57 -> 0, component58 -> 1 (both map to door 0); component59 -> 2 (door 1).
        assert_eq!(map.get(&0), Some(&0));
        assert_eq!(map.get(&1), Some(&0));
        assert_eq!(map.get(&2), Some(&1));
    }

    #[test]
    fn maps_skipped_viewgeo_component_numbers_by_ordinal_index() {
        // Reproduces Land_Shed_W3 (`shed_w3.p3d`): component01, component02, component12 (skipped 03..11).
        // Retail sends componentIndex = 2 (0-based ordinal), not 11.
        let mut seg = Vec::new();
        seg.extend_from_slice(&4u32.to_le_bytes());
        push_named_selection(&mut seg, "component01", &[0, 1], &[0, 1]);
        push_named_selection(&mut seg, "component02", &[2, 3], &[2, 3]);
        push_named_selection(&mut seg, "component12", &[4, 5], &[4, 5]);
        push_named_selection(&mut seg, "doors1", &[4, 5], &[4, 5]);

        let doors = vec![("doors1".to_owned(), "doors1".to_owned())];
        let map = map_viewgeo_components_to_doors(&seg, &doors);
        assert_eq!(map.get(&2), Some(&0));
        assert_eq!(map.get(&11), None);
    }

    #[test]
    fn retail_shed_w3_maps_component_8_to_door_0() {
        let pbo_path = Path::new(
            r"C:\Program Files (x86)\Steam\steamapps\common\DayZServer\addons\structures_residential.pbo",
        );
        if !pbo_path.exists() {
            return;
        }
        let entries = read_pbo_directory(pbo_path).expect("read structures_residential.pbo");
        let shed = entries
            .into_iter()
            .find(|e| {
                e.full_name
                    .replace('/', "\\")
                    .ends_with("residential\\sheds\\shed_w3.p3d")
            })
            .expect("shed_w3.p3d in structures_residential.pbo");
        let bytes = read_span(pbo_path, shed.offset, shed.data_size).expect("read shed_w3.p3d");
        let (vg_start, vg_end) =
            find_odol_view_geometry_range(&bytes).expect("ViewGeometry in shed_w3.p3d");
        let doors = vec![("doors1".to_owned(), "doors1".to_owned())];
        let map = map_viewgeo_components_to_doors(&bytes[vg_start..vg_end], &doors);
        assert_eq!(map.get(&8), Some(&0));
    }

    #[test]
    fn resolve_door_single_door_fallback_only_when_map_empty() {
        let idx = StaticBuildingDoorIndex::from_parts(
            vec![StaticBuildingModel {
                class_name: "land_shed_w2".to_owned(),
                door_count: 1,
                anim_count: 1,
                door_to_anim: vec![0],
                component_to_door: HashMap::new(),
            }],
            vec![StaticBuildingInstance {
                object_id: 0x8001_0000_0000_1234,
                position: [100.0, 10.0, 200.0],
                model_idx: 0,
            }],
        );
        let (_, _, door_idx) = idx
            .resolve_door(0x8001_0000_0000_1234, 8)
            .expect("single-door fallback");
        assert_eq!(door_idx, 0);
    }

    #[test]
    fn resolve_door_near_prefers_component_match_and_nearest_building() {
        let mut no_comp3_map = HashMap::new();
        no_comp3_map.insert(1, 0);
        let mut comp3_map = HashMap::new();
        comp3_map.insert(3, 1);

        let idx = StaticBuildingDoorIndex::from_parts(
            vec![
                StaticBuildingModel {
                    class_name: "land_shed_m1".to_owned(),
                    door_count: 1,
                    anim_count: 1,
                    door_to_anim: vec![0],
                    component_to_door: no_comp3_map,
                },
                StaticBuildingModel {
                    class_name: "land_house_1w09".to_owned(),
                    door_count: 2,
                    anim_count: 2,
                    door_to_anim: vec![0, 1],
                    component_to_door: comp3_map,
                },
            ],
            vec![
                StaticBuildingInstance {
                    object_id: 0x8004_0000_0000_0001,
                    position: [12415.0, 10.0, 9492.0],
                    model_idx: 0,
                },
                StaticBuildingInstance {
                    object_id: 0x8004_0000_0000_0002,
                    position: [12430.0, 10.0, 9492.0],
                    model_idx: 1,
                },
                StaticBuildingInstance {
                    object_id: 0x8004_0000_0000_0003,
                    position: [12420.0, 10.0, 9492.0],
                    model_idx: 1,
                },
            ],
        );

        let (inst, model, door_idx) = idx
            .resolve_door_near([12415.5, 11.0, 9492.5], 3, 36.0)
            .expect("should pick nearest building matching component 3");
        assert_eq!(inst.object_id, 0x8004_0000_0000_0003);
        assert_eq!(model.class_name, "land_house_1w09");
        assert_eq!(door_idx, 1);
    }

    #[test]
    fn resolve_door_near_handles_single_door_fallback_and_bounds() {
        let idx = StaticBuildingDoorIndex::from_parts(
            vec![StaticBuildingModel {
                class_name: "land_shed_w2".to_owned(),
                door_count: 1,
                anim_count: 1,
                door_to_anim: vec![0],
                component_to_door: HashMap::new(),
            }],
            vec![StaticBuildingInstance {
                object_id: 0x8001_0000_0000_1234,
                position: [100.0, 10.0, 200.0],
                model_idx: 0,
            }],
        );

        assert!(
            idx.resolve_door_near([f32::NAN, 10.0, 200.0], 3, 36.0)
                .is_none()
        );
        assert!(
            idx.resolve_door_near([100.0, 10.0, 200.0], 3, 0.0)
                .is_none()
        );
        assert!(
            idx.resolve_door_near([116.0, 10.0, 200.0], 3, 36.0)
                .is_none()
        );

        let (inst, _, door_idx) = idx
            .resolve_door_near([110.0, 10.0, 200.0], 3, 36.0)
            .expect("single-door fallback within 14m");
        assert_eq!(inst.object_id, 0x8001_0000_0000_1234);
        assert_eq!(door_idx, 0);
    }

    #[test]
    fn odol_bbox_parses_valid_header_and_static_collider_handles_indoor_bypass() {
        let lod_cnt = 7usize;
        let bbox_off = 12 + lod_cnt * 4 + 48;
        let mut odol = vec![0u8; bbox_off + 24];
        odol[0..4].copy_from_slice(b"ODOL");
        odol[4..8].copy_from_slice(&56u32.to_le_bytes());
        odol[8..12].copy_from_slice(&(lod_cnt as u32).to_le_bytes());
        for (i, val) in [-5.0f32, -2.0, -4.0, 5.0, 4.0, 4.0].iter().enumerate() {
            odol[bbox_off + i * 4..bbox_off + (i + 1) * 4].copy_from_slice(&val.to_le_bytes());
        }
        let (lmin, lmax) = parse_odol_model_bbox(&odol).expect("parse ODOL bbox");
        assert_eq!(lmin, [-5.0, -2.0, -4.0]);
        assert_eq!(lmax, [5.0, 4.0, 4.0]);

        let colliders = StaticBuildingColliderIndex::from_colliders(vec![StaticBuildingCollider {
            building_oid: 0x8001_0000_0000_0001,
            min: [95.0, 8.0, 196.0],
            max: [105.0, 14.0, 204.0],
        }]);
        // Outside-to-outside across building is blocked.
        assert!(colliders.segment_intersects_static([80.0, 11.0, 200.0], [120.0, 11.0, 200.0]));
        // Outside-to-inside across exterior wall is blocked.
        assert!(colliders.segment_intersects_static([80.0, 11.0, 200.0], [100.0, 11.0, 200.0]));
        // Clear line missing building is unblocked.
        assert!(!colliders.segment_intersects_static([80.0, 11.0, 220.0], [120.0, 11.0, 220.0]));
        // Indoor same-room bypass: both endpoints inside the same AABB -> clear!
        assert!(!colliders.segment_intersects_static([97.0, 11.0, 199.0], [103.0, 11.0, 201.0]));
    }

    #[test]
    fn resolve_at_hit_with_state_picks_closest_adjacent_door_and_breaks_ties_by_state() {
        let mut idx = StaticBuildingDoorIndex::empty();
        idx.models.push(StaticBuildingModel {
            class_name: "Land_DoubleDoorTest".to_owned(),
            door_count: 2,
            anim_count: 2,
            door_to_anim: vec![0, 1],
            component_to_door: HashMap::new(),
        });
        let oid = 0x8009_0000_0000_0001u64;
        idx.by_object_id.insert(
            oid,
            StaticBuildingInstance {
                object_id: oid,
                position: [100.0, 10.0, 200.0],
                model_idx: 0,
            },
        );
        // Two doors only 0.8 m apart.
        idx.anchors.insert((oid, 0), vec![[100.0, 11.0, 200.0]]);
        idx.anchors.insert((oid, 1), vec![[100.8, 11.0, 200.0]]);

        let (_, _, d0) = idx
            .resolve_at_hit_with_state(oid, [100.1, 11.0, 200.0], None, None)
            .expect("door 0");
        assert_eq!(d0, 0);
        let (_, _, d1) = idx
            .resolve_at_hit_with_state(oid, [100.7, 11.0, 200.0], None, None)
            .expect("door 1");
        assert_eq!(d1, 1);

        // Near-tie at midpoint (100.38): if door 0 is already open and want_open=Some(true), picks closed door 1.
        let (_, _, tie) = idx
            .resolve_at_hit_with_state(oid, [100.38, 11.0, 200.0], Some(true), Some(&[true, false]))
            .expect("tie-breaker picks closed adjacent door");
        assert_eq!(tie, 1);
    }

    #[test]
    fn resolve_at_hit_with_state_handles_wide_open_leaf_beyond_1_5m() {
        let mut idx = StaticBuildingDoorIndex::empty();
        idx.models.push(StaticBuildingModel {
            class_name: "Land_WideGateTest".to_owned(),
            door_count: 2,
            anim_count: 2,
            door_to_anim: vec![0, 1],
            component_to_door: HashMap::new(),
        });
        let oid = 0x8009_0000_0000_0002u64;
        idx.by_object_id.insert(
            oid,
            StaticBuildingInstance {
                object_id: oid,
                position: [100.0, 10.0, 200.0],
                model_idx: 0,
            },
        );
        idx.anchors.insert((oid, 0), vec![[100.0, 11.0, 200.0]]);
        idx.anchors.insert((oid, 1), vec![[103.8, 11.0, 200.0]]);

        // Clicking a swung-open gate leaf 2.6 m from door 0 anchor must still resolve door 0,
        // and prefer closing an already-open door when want_open=Some(false).
        let (_, _, resolved) = idx
            .resolve_at_hit_with_state(oid, [102.6, 11.5, 200.0], Some(false), Some(&[true, false]))
            .expect("wide open leaf hit resolves door 0");
        assert_eq!(resolved, 0);
    }

    #[test]
    fn resolve_door_near_hit_resolves_unmapped_component_by_anchor() {
        let mut idx = StaticBuildingDoorIndex::empty();
        idx.models.push(StaticBuildingModel {
            class_name: "Land_WorkshopTest".to_owned(),
            door_count: 2,
            anim_count: 2,
            door_to_anim: vec![0, 1],
            component_to_door: HashMap::new(),
        });
        let oid_a = 0x8009_0000_0000_0010u64;
        let oid_b = 0x8009_0000_0000_0011u64;
        idx.by_object_id.insert(
            oid_a,
            StaticBuildingInstance {
                object_id: oid_a,
                position: [500.0, 10.0, 500.0],
                model_idx: 0,
            },
        );
        idx.by_object_id.insert(
            oid_b,
            StaticBuildingInstance {
                object_id: oid_b,
                position: [508.0, 10.0, 500.0],
                model_idx: 0,
            },
        );
        idx.anchors.insert((oid_a, 0), vec![[500.0, 11.0, 500.0]]);
        idx.anchors.insert((oid_a, 1), vec![[502.0, 11.0, 500.0]]);
        idx.anchors.insert((oid_b, 0), vec![[508.0, 11.0, 500.0]]);

        let (inst, _, door_idx) = idx
            .resolve_door_near_hit([507.6, 11.2, 500.1], 2.5, Some(true), |_, _| false)
            .expect("spatial anchor hit");
        assert_eq!(inst.object_id, oid_b);
        assert_eq!(door_idx, 0);
    }

    #[test]
    #[ignore = "requires local DayZ 1.30 install assets"]
    fn real_chernarus_assets_map_229_models_and_known_buildings() {
        let root = std::env::var_os("DAYZ_SERVER_ROOT")
            .map(PathBuf::from)
            .expect("set DAYZ_SERVER_ROOT to a local installation");
        let (idx, colliders) = StaticBuildingDoorIndex::load_with_colliders_from_server_root(&root)
            .expect("load WRP doors");
        let incomplete = idx
            .models
            .iter()
            .filter(|m| (0..m.door_count).any(|d| !m.component_to_door.values().any(|&id| id == d)))
            .count();
        eprintln!(
            "{} models, {} with incomplete component coverage, {} buildings, {} door anchors, {} mesh placements, {} bounds-only placements",
            idx.model_count(),
            incomplete,
            idx.building_count(),
            idx.anchors.len(),
            colliders.mesh_count(),
            colliders.len() - colliders.mesh_count()
        );
        assert!(colliders.mesh_count() > 0, "no collision LODs decoded");
        assert!(!idx.anchors.is_empty(), "no movable geometry found");
        let nav = crate::DetourNavMesh::open_from_server_root(&root, "ChernarusPlus", None)
            .unwrap()
            .expect("missing navmesh");
        assert!(nav.indexed_tile_count() > 0);
        crate::load_world_from_roots("ChernarusPlus", std::iter::once(&root)).expect("WRP terrain");
        assert!(
            idx.building_count() >= 10_000,
            "expected >=10k buildings, got {}",
            idx.building_count()
        );
        assert!(
            idx.model_count() >= 225,
            "expected >=225 door models, got {}",
            idx.model_count()
        );
        for dyn_cls in [
            "Land_Container_1Bo_DE",
            "Land_Container_1Aoh_DE",
            "Land_Train_Wagon_Box_DE",
        ] {
            let (_, model) = idx
                .get_model_by_class(dyn_cls)
                .unwrap_or_else(|| panic!("expected dynamic building door model for {dyn_cls}"));
            assert!(model.door_count > 0, "{dyn_cls} should have >=1 door");
        }
    }

    #[test]
    fn model_door_lookup_resolves_dynamic_de_classes_local_anchors_and_missing_components() {
        let mut component_to_door = HashMap::new();
        component_to_door.insert(2, 0);
        component_to_door.insert(3, 1);
        let mut idx = StaticBuildingDoorIndex::from_parts(
            vec![StaticBuildingModel {
                class_name: "land_container_1bo".to_owned(),
                door_count: 2,
                anim_count: 2,
                door_to_anim: vec![0, 1],
                component_to_door,
            }],
            vec![],
        );
        idx.model_local_anchors.insert(
            0,
            vec![
                (0, vec![[1.0, 1.0, 0.0]]),
                (1, vec![[-1.0, 1.0, 0.0]]),
            ],
        );

        let (model_idx, model) = idx
            .get_model_by_class("Land_Container_1Bo_DE")
            .expect("_DE suffix falls back to base model");
        assert_eq!(model_idx, 0);
        assert_eq!(model.door_count, 2);

        // Exact ViewGeometry component match.
        assert_eq!(
            idx.resolve_model_door(model_idx, 3, [100.0, 0.0, 200.0], IDENTITY, None, None, None),
            Some(1)
        );
        // Unmapped component resolves by transformed local door anchor near cursor hit.
        assert_eq!(
            idx.resolve_model_door(
                model_idx,
                5,
                [100.0, 10.0, 200.0],
                IDENTITY,
                Some([99.1, 10.9, 200.0]),
                None,
                None,
            ),
            Some(1)
        );
        // Unmapped component without hit falls back modulo door_count and skips already-open leaf.
        assert_eq!(
            idx.resolve_model_door(
                model_idx,
                5,
                [100.0, 10.0, 200.0],
                IDENTITY,
                None,
                Some(true),
                Some(&[false, true]),
            ),
            Some(0)
        );
        assert_eq!(
            idx.animation_phases_for_model(model_idx, &[false, true]),
            Some(vec![0.0, 1.0])
        );
    }

    #[test]
    fn resolve_multi_door_fallback_only_fires_when_map_and_anchors_are_empty() {
        let oid = 0x8009_0000_0000_0099u64;
        let mut idx = StaticBuildingDoorIndex::from_parts(
            vec![StaticBuildingModel {
                class_name: "land_multi_no_geo".to_owned(),
                door_count: 3,
                anim_count: 3,
                door_to_anim: vec![0, 1, 2],
                component_to_door: HashMap::new(),
            }],
            vec![StaticBuildingInstance {
                object_id: oid,
                position: [200.0, 10.0, 200.0],
                model_idx: 0,
            }],
        );
        // Component 4 % 3 == 1.
        let (_, _, d) = idx
            .resolve_multi_door_fallback(oid, 4, Some(true), Some(&[false, false, false]))
            .expect("multi-door fallback when map and anchors empty");
        assert_eq!(d, 1);

        // If door 1 is already open and want_open == Some(true), prefer door 0 (!= want_open).
        let (_, _, d_alt) = idx
            .resolve_multi_door_fallback(oid, 4, Some(true), Some(&[false, true, false]))
            .expect("multi-door fallback prefers closed door");
        assert_eq!(d_alt, 0);

        // Once anchors are populated, fallback must yield to anchor-based resolution.
        idx.anchors.insert((oid, 0), vec![[200.0, 11.0, 200.0]]);
        assert!(
            idx.resolve_multi_door_fallback(oid, 4, Some(true), None)
                .is_none()
        );
    }
}
