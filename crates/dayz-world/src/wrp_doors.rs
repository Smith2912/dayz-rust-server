//! Static ChernarusPlus WRP building & ODOL v56 `ViewGeometry` door-index resolution (`GetDoorIndex`).

use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::{self, BufReader, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

const PBO_VERS_TAG: u32 = 0x5665_7273;
const MAX_PBO_ENTRIES: usize = 200_000;
const MAX_PBO_STRING_LEN: usize = 4096;
const MAX_WRP_SCAN_BYTES: usize = 24 * 1024 * 1024;
const VIEW_GEOMETRY_RES: f32 = 6.0e15;
const STATIC_COLLIDER_CELL_M: f32 = 64.0;

/// World-space static AABB collider for a placed WRP building.
#[derive(Debug, Clone, PartialEq)]
pub struct StaticBuildingCollider {
    pub building_oid: u64,
    pub min: [f32; 3],
    pub max: [f32; 3],
}

/// 64m 2D spatial index over pre-baked static WRP building AABB colliders.
#[derive(Debug, Clone, Default)]
pub struct StaticBuildingColliderIndex {
    pub features: crate::traversal::Features,
    colliders: Vec<StaticBuildingCollider>,
    cells: HashMap<(i32, i32), Vec<usize>>,
}

impl StaticBuildingColliderIndex {
    pub fn empty() -> Self {
        Self::default()
    }

    pub fn from_colliders(colliders: Vec<StaticBuildingCollider>) -> Self {
        let mut cells: HashMap<(i32, i32), Vec<usize>> = HashMap::new();
        for (idx, c) in colliders.iter().enumerate() {
            let min_cx = (c.min[0] / STATIC_COLLIDER_CELL_M).floor() as i32;
            let max_cx = (c.max[0] / STATIC_COLLIDER_CELL_M).floor() as i32;
            let min_cz = (c.min[2] / STATIC_COLLIDER_CELL_M).floor() as i32;
            let max_cz = (c.max[2] / STATIC_COLLIDER_CELL_M).floor() as i32;
            for cx in min_cx..=max_cx {
                for cz in min_cz..=max_cz {
                    cells.entry((cx, cz)).or_default().push(idx);
                }
            }
        }
        Self {
            colliders,
            cells,
            features: Default::default(),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.colliders.is_empty()
    }

    pub fn len(&self) -> usize {
        self.colliders.len()
    }

    /// Returns `true` when `pos` lies within `radius_m` (XZ expanded AABB) of any static building collider.
    pub fn has_collider_near(&self, pos: [f32; 3], radius_m: f32) -> bool {
        if self.colliders.is_empty()
            || !pos.iter().all(|v| v.is_finite())
            || !radius_m.is_finite()
            || radius_m < 0.0
        {
            return false;
        }
        let min_cx = ((pos[0] - radius_m) / STATIC_COLLIDER_CELL_M).floor() as i32;
        let max_cx = ((pos[0] + radius_m) / STATIC_COLLIDER_CELL_M).floor() as i32;
        let min_cz = ((pos[2] - radius_m) / STATIC_COLLIDER_CELL_M).floor() as i32;
        let max_cz = ((pos[2] + radius_m) / STATIC_COLLIDER_CELL_M).floor() as i32;
        let mut seen = HashSet::new();
        for cx in min_cx..=max_cx {
            for cz in min_cz..=max_cz {
                if let Some(indices) = self.cells.get(&(cx, cz)) {
                    for &idx in indices {
                        if seen.insert(idx)
                            && let Some(c) = self.colliders.get(idx)
                        {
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
                            if dx * dx + dy * dy + dz * dz <= radius_m * radius_m {
                                return true;
                            }
                        }
                    }
                }
            }
        }
        false
    }

    /// Returns `true` if segment `(origin -> target)` intersects any static building collider AABB.
    /// Applies the indoor same-room bypass rule: a collider is skipped when BOTH endpoints lie
    /// strictly inside that same AABB.
    pub fn segment_intersects_static(&self, origin: [f32; 3], target: [f32; 3]) -> bool {
        if self.colliders.is_empty()
            || !origin.iter().all(|v| v.is_finite())
            || !target.iter().all(|v| v.is_finite())
        {
            return false;
        }
        let min_x = origin[0].min(target[0]);
        let max_x = origin[0].max(target[0]);
        let min_z = origin[2].min(target[2]);
        let max_z = origin[2].max(target[2]);
        let min_cx = (min_x / STATIC_COLLIDER_CELL_M).floor() as i32;
        let max_cx = (max_x / STATIC_COLLIDER_CELL_M).floor() as i32;
        let min_cz = (min_z / STATIC_COLLIDER_CELL_M).floor() as i32;
        let max_cz = (max_z / STATIC_COLLIDER_CELL_M).floor() as i32;

        // Bound cell traversal for degenerate long segments by stepping along DDA when span is large.
        let span = ((max_cx - min_cx + 1) as i64) * ((max_cz - min_cz + 1) as i64);
        if span <= 64 {
            for cx in min_cx..=max_cx {
                for cz in min_cz..=max_cz {
                    if self.check_cell_colliders(cx, cz, origin, target) {
                        return true;
                    }
                }
            }
        } else {
            let dx = target[0] - origin[0];
            let dz = target[2] - origin[2];
            let horiz = dx.hypot(dz);
            let steps = ((horiz / (STATIC_COLLIDER_CELL_M * 0.5)).ceil() as usize).clamp(2, 512);
            let mut prev_cell = None;
            for i in 0..=steps {
                let t = (i as f32) / (steps as f32);
                let cx = ((origin[0] + dx * t) / STATIC_COLLIDER_CELL_M).floor() as i32;
                let cz = ((origin[2] + dz * t) / STATIC_COLLIDER_CELL_M).floor() as i32;
                if prev_cell != Some((cx, cz)) {
                    prev_cell = Some((cx, cz));
                    if self.check_cell_colliders(cx, cz, origin, target) {
                        return true;
                    }
                }
            }
        }
        false
    }

    fn check_cell_colliders(
        &self,
        cx: i32,
        cz: i32,
        origin: [f32; 3],
        target: [f32; 3],
    ) -> bool {
        let Some(indices) = self.cells.get(&(cx, cz)) else {
            return false;
        };
        for &idx in indices {
            let c = &self.colliders[idx];
            if point_inside_aabb(origin, c.min, c.max) && point_inside_aabb(target, c.min, c.max) {
                continue;
            }
            if segment_hits_aabb(origin, target, c.min, c.max) {
                return true;
            }
        }
        false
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
fn segment_hits_aabb(origin: [f32; 3], target: [f32; 3], min: [f32; 3], max: [f32; 3]) -> bool {
    let dir = [
        target[0] - origin[0],
        target[1] - origin[1],
        target[2] - origin[2],
    ];
    let mut t_min = 0.0f32;
    let mut t_max = 1.0f32;
    for axis in 0..3 {
        if dir[axis].abs() < 1e-8 {
            if origin[axis] < min[axis] || origin[axis] > max[axis] {
                return false;
            }
        } else {
            let inv = 1.0 / dir[axis];
            let mut t1 = (min[axis] - origin[axis]) * inv;
            let mut t2 = (max[axis] - origin[axis]) * inv;
            if t1 > t2 {
                core::mem::swap(&mut t1, &mut t2);
            }
            t_min = t_min.max(t1);
            t_max = t_max.min(t2);
            if t_min > t_max {
                return false;
            }
        }
    }
    true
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
    models: Vec<StaticBuildingModel>,
    by_object_id: HashMap<u64, StaticBuildingInstance>,
}

impl StaticBuildingDoorIndex {
    pub fn empty() -> Self {
        Self::default()
    }

    pub fn from_parts(
        models: Vec<StaticBuildingModel>,
        instances: Vec<StaticBuildingInstance>,
    ) -> Self {
        let mut by_object_id = HashMap::with_capacity(instances.len());
        for inst in instances {
            if inst.model_idx < models.len() {
                by_object_id.insert(inst.object_id, inst);
            }
        }
        Self {
            models,
            by_object_id,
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

    pub fn get_building(
        &self,
        object_id: u64,
    ) -> Option<(&StaticBuildingInstance, &StaticBuildingModel)> {
        let inst = self.by_object_id.get(&object_id)?;
        let model = self.models.get(inst.model_idx)?;
        Some((inst, model))
    }

    pub fn resolve_door(
        &self,
        object_id: u64,
        component_index: i32,
    ) -> Option<(&StaticBuildingInstance, &StaticBuildingModel, usize)> {
        let (inst, model) = self.get_building(object_id)?;
        if model.door_count == 0 {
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
            let dx = inst.position[0] - anchor[0];
            let dz = inst.position[2] - anchor[2];
            let dist_sq = dx * dx + dz * dz;
            if dist_sq > max_dist_sq {
                continue;
            }
            let Some(model) = self.models.get(inst.model_idx) else {
                continue;
            };
            if model.door_count == 0 {
                continue;
            }
            if let Some(&door_idx) = model.component_to_door.get(&component_index)
                && door_idx < model.door_count
            {
                if best_exact.is_none_or(|(d, ..)| dist_sq < d) {
                    best_exact = Some((dist_sq, inst, model, door_idx));
                }
            } else if model.door_count == 1
                && model.component_to_door.is_empty()
                && dist_sq <= single_fallback_max_sq
                && best_single.is_none_or(|(d, ..)| dist_sq < d)
            {
                best_single = Some((dist_sq, inst, model, 0));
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

    /// Load classified WRP door mappings and static ODOL building AABB colliders for `ChernarusPlus`.
    pub fn load_with_colliders_from_server_root(
        server_root: &Path,
    ) -> io::Result<(Self, StaticBuildingColliderIndex)> {
        Self::load_for_world_with_colliders(server_root, "ChernarusPlus")
    }

    /// Load classified WRP door mappings and static ODOL building AABB colliders for `world_name`.
    pub fn load_for_world_with_colliders(
        server_root: &Path,
        world_name: &str,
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

        Self::load_from_world_pbo(&wrp_pbo, &spec.wrp_filename, &[server_root])
    }

    pub fn load_from_world_pbo(
        wrp_pbo: &Path,
        wrp_filename: &str,
        roots: &[&Path],
    ) -> io::Result<(Self, StaticBuildingColliderIndex)> {
        let addon_dirs: Vec<_> = roots
            .iter()
            .flat_map(|root| crate::wrp_loader::addon_dirs(root))
            .collect();
        let mut p3d_index: HashMap<String, PboMemberLoc> = HashMap::new();
        let mut cfg_classes: HashMap<String, CfgVehicleDoors> = HashMap::new();

        for dir in &addon_dirs {
            for entry in std::fs::read_dir(dir)? {
                let entry = entry?;
                let path = entry.path();
                if !path.is_file() {
                    continue;
                }
                let Some(fname) = path.file_name().and_then(|n| n.to_str()) else {
                    continue;
                };
                let lower = fname.to_ascii_lowercase();
                let structures = lower.contains("structures");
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

        let mut model_map: HashMap<(String, String), Option<usize>> = HashMap::new();
        let mut bbox_cache: HashMap<String, Option<([f32; 3], [f32; 3])>> = HashMap::new();
        let mut models: Vec<StaticBuildingModel> = Vec::new();
        let mut instances: Vec<StaticBuildingInstance> = Vec::with_capacity(wrp_entries.len());
        let mut colliders: Vec<StaticBuildingCollider> = Vec::with_capacity(wrp_entries.len());

        use crate::traversal::{Feature, Features};
        let mut features = Features::default();
        for rec in wrp_entries {
            let feature =
                Feature::classify(&rec.class_lower).or_else(|| Feature::classify(&rec.p3d_lower));
            let local_bbox = if let Some(&cached) = bbox_cache.get(&rec.p3d_lower) {
                cached
            } else {
                let parsed = p3d_index
                    .get(&rec.p3d_lower)
                    .and_then(|loc| {
                        read_span(&loc.pbo_path, loc.offset, loc.size.min(512)).ok()
                    })
                    .and_then(|hdr| parse_odol_model_bbox(&hdr));
                bbox_cache.insert(rec.p3d_lower.clone(), parsed);
                parsed
            };
            let (lmin, lmax) =
                local_bbox.unwrap_or_else(|| fallback_building_local_bbox(&rec.class_lower));
            let bounds = StaticBuildingCollider {
                building_oid: rec.object_id,
                min: [
                    rec.position[0] + lmin[0],
                    rec.position[1] + lmin[1],
                    rec.position[2] + lmin[2],
                ],
                max: [
                    rec.position[0] + lmax[0],
                    rec.position[1] + lmax[1],
                    rec.position[2] + lmax[2],
                ],
            };
            if let Some(kind) = feature {
                let mut area = bounds.clone();
                if kind == Feature::Pond {
                    area.min[1] = rec.position[1] - 12.0;
                    area.max[1] = rec.position[1];
                }
                features.insert(kind, area);
                if kind == Feature::Pond {
                    continue;
                }
            }
            colliders.push(bounds);

            let key = (rec.class_lower.clone(), rec.p3d_lower.clone());
            let model_idx_opt = if let Some(&cached) = model_map.get(&key) {
                cached
            } else {
                let built = build_static_building_model(
                    &rec.class_lower,
                    &rec.p3d_lower,
                    &cfg_classes,
                    &p3d_index,
                );
                let idx = built.map(|m| {
                    let i = models.len();
                    models.push(m);
                    i
                });
                model_map.insert(key, idx);
                idx
            };

            if let Some(model_idx) = model_idx_opt {
                instances.push(StaticBuildingInstance {
                    object_id: rec.object_id,
                    position: rec.position,
                    model_idx,
                });
            }
        }

        let mut index = StaticBuildingColliderIndex::from_colliders(colliders);
        index.features = features;
        Ok((Self::from_parts(models, instances), index))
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
}

#[derive(Debug, Clone)]
struct WrpClassifiedRecord {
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
}

fn parse_rap_class_shallow(buf: &[u8], mut off: usize) -> Option<ParsedRapClass> {
    let (parent, next) = read_cstr(buf, off)?;
    off = next;
    let (count, next) = read_rap_int(buf, off)?;
    off = next;
    let mut subclasses = Vec::new();
    let mut props_lower = HashMap::new();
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
                    1 | 2 => {
                        if off + 4 > buf.len() {
                            return None;
                        }
                        off += 4;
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
    })
}

fn parse_cfg_vehicles_doors(
    buf: &[u8],
    out: &mut HashMap<String, CfgVehicleDoors>,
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
            let mut doors = Vec::new();
            let mut anim_sources = Vec::new();
            for (ch_name, ch_off) in veh.subclasses {
                if ch_name.eq_ignore_ascii_case("Doors") {
                    if let Some(doors_cls) = parse_rap_class_shallow(buf, ch_off) {
                        for (dname, doff) in doors_cls.subclasses {
                            let comp = parse_rap_class_shallow(buf, doff)
                                .and_then(|d| d.props_lower.get("component").cloned())
                                .unwrap_or_else(|| dname.to_ascii_lowercase());
                            doors.push((dname.to_ascii_lowercase(), comp));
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
            out.insert(
                vname.to_ascii_lowercase(),
                CfgVehicleDoors {
                    parent_lower: veh.parent_lower,
                    doors,
                    anim_sources,
                },
            );
        }
    }
    Some(())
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
            class_lower: cls.to_ascii_lowercase(),
            p3d_lower: p3d.replace('/', "\\").to_ascii_lowercase(),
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
    let mut out = Vec::with_capacity(count.min(32_768));
    for _ in 0..count {
        let Some((rec, next)) = parse_wrp_record(&buf, off) else {
            break;
        };
        off = next;
        out.push(rec);
    }
    Ok(out)
}

fn find_odol_view_geometry_range(bytes: &[u8]) -> Option<(usize, usize)> {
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
        .position(|&r| (r - VIEW_GEOMETRY_RES).abs() < 1.0e14)?;

    let len_bytes = (bytes.len() as u32).to_le_bytes();
    let search_end = bytes.len().min(65_536);
    let min_base = 12 + lod_cnt * 4;
    let mut pos = min_base + lod_cnt * 4;
    while pos + 4 <= search_end {
        let Some(rel) = bytes[pos..search_end].windows(4).position(|w| w == len_bytes) else {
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

fn parse_named_selection_body(seg: &[u8], mut o: usize) -> Option<(HashSet<u16>, HashSet<u16>)> {
    if o + 4 > seg.len() {
        return None;
    }
    let fc = u32::from_le_bytes(seg[o..o + 4].try_into().ok()?) as usize;
    o += 4;
    if fc > 100_000 || o + fc * 2 + 9 > seg.len() {
        return None;
    }
    let mut faces = HashSet::with_capacity(fc);
    for _ in 0..fc {
        faces.insert(u16::from_le_bytes([seg[o], seg[o + 1]]));
        o += 2;
    }
    let always0 = u32::from_le_bytes(seg[o..o + 4].try_into().ok()?);
    o += 4;
    if always0 != 0 {
        return None;
    }
    if *seg.get(o)? > 1 {
        return None;
    }
    o += 1;
    let sc = u32::from_le_bytes(seg.get(o..o + 4)?.try_into().ok()?) as usize;
    o += 4;
    if sc > 10_000 || o + sc * 4 + 4 > seg.len() {
        return None;
    }
    o += sc * 4;
    let vc = u32::from_le_bytes(seg[o..o + 4].try_into().ok()?) as usize;
    o += 4;
    if vc > 100_000 || o + vc * 2 + 4 > seg.len() {
        return None;
    }
    let mut verts = HashSet::with_capacity(vc);
    for _ in 0..vc {
        verts.insert(u16::from_le_bytes([seg[o], seg[o + 1]]));
        o += 2;
    }
    let wc = u32::from_le_bytes(seg[o..o + 4].try_into().ok()?) as usize;
    o += 4;
    if wc > 100_000 || o + wc > seg.len() {
        return None;
    }
    Some((faces, verts))
}

#[inline]
fn is_selection_boundary(seg_low: &[u8], start: usize) -> bool {
    if start == 0 {
        return true;
    }
    let prev = seg_low[start - 1];
    !(prev.is_ascii_alphanumeric() || prev == b'_' || prev == b'\\' || prev == b'/')
}

fn map_viewgeo_components_to_doors(
    seg: &[u8],
    doors: &[(String, String)],
) -> HashMap<i32, usize> {
    let seg_low: Vec<u8> = seg.iter().map(|b| b.to_ascii_lowercase()).collect();
    let mut comps: Vec<(i32, HashSet<u16>, HashSet<u16>)> = Vec::new();
    let mut seen_comp_names: HashSet<i32> = HashSet::new();

    let comp_prefix = b"component";
    let mut pos = 0usize;
    while pos + comp_prefix.len() + 2 <= seg_low.len() {
        let Some(rel) = seg_low[pos..]
            .windows(comp_prefix.len())
            .position(|w| w == comp_prefix)
        else {
            break;
        };
        let p = pos + rel;
        if is_selection_boundary(&seg_low, p) {
            let digits_start = p + comp_prefix.len();
            if let Some(nul_rel) = seg_low[digits_start..]
                .iter()
                .take(12)
                .position(|&b| b == 0)
            {
                let digits = &seg_low[digits_start..digits_start + nul_rel];
                if !digits.is_empty()
                    && digits.iter().all(|b| b.is_ascii_digit())
                    && let Ok(num_str) = std::str::from_utf8(digits)
                    && let Ok(one_based) = num_str.parse::<i32>()
                    && one_based >= 1
                    && !seen_comp_names.contains(&one_based)
                    && let Some((faces, verts)) =
                        parse_named_selection_body(seg, digits_start + nul_rel + 1)
                {
                    seen_comp_names.insert(one_based);
                    let ordinal = comps.len() as i32;
                    comps.push((ordinal, faces, verts));
                }
            }
        }
        pos = p + comp_prefix.len();
    }

    let mut comp_to_door = HashMap::new();
    for (door_idx, (door_name, comp_name)) in doors.iter().enumerate() {
        let needles: Vec<&str> = if comp_name == door_name {
            vec![comp_name.as_str()]
        } else {
            vec![comp_name.as_str(), door_name.as_str()]
        };
        for needle in needles {
            if needle.is_empty() {
                continue;
            }
            let mut pat = Vec::with_capacity(needle.len() + 1);
            pat.extend_from_slice(needle.as_bytes());
            pat.push(0);
            let mut search_from = 0usize;
            while search_from + pat.len() <= seg_low.len() {
                let Some(rel) = seg_low[search_from..]
                    .windows(pat.len())
                    .position(|w| w == pat.as_slice())
                else {
                    break;
                };
                let p = search_from + rel;
                if is_selection_boundary(&seg_low, p)
                    && let Some((df, dv)) = parse_named_selection_body(seg, p + pat.len())
                {
                    for (c_idx, cf, cv) in &comps {
                        let face_hit = !df.is_empty() && df.iter().any(|f| cf.contains(f));
                        let vert_hit = !dv.is_empty() && dv.iter().any(|v| cv.contains(v));
                        if face_hit || vert_hit {
                            comp_to_door.insert(*c_idx, door_idx);
                        }
                    }
                }
                search_from = p + 1;
            }
        }
    }
    comp_to_door
}

fn build_static_building_model(
    class_lower: &str,
    p3d_lower: &str,
    cfg_classes: &HashMap<String, CfgVehicleDoors>,
    p3d_index: &HashMap<String, PboMemberLoc>,
) -> Option<StaticBuildingModel> {
    let mut cur = class_lower;
    let mut doors: Vec<(String, String)> = Vec::new();
    let mut anim_sources: Vec<String> = Vec::new();
    let mut seen: HashSet<&str> = HashSet::new();

    while !cur.is_empty() && seen.insert(cur) {
        let Some(cfg) = cfg_classes.get(cur) else {
            break;
        };
        if doors.is_empty() && !cfg.doors.is_empty() {
            doors = cfg.doors.clone();
        }
        if anim_sources.is_empty() && !cfg.anim_sources.is_empty() {
            anim_sources = cfg.anim_sources.clone();
        }
        cur = cfg.parent_lower.as_str();
    }

    if doors.is_empty() {
        return None;
    }

    let mut component_to_door = HashMap::new();
    if let Some(loc) = p3d_index.get(p3d_lower)
        && let Ok(p3d_bytes) = read_span(&loc.pbo_path, loc.offset, loc.size)
        && let Some((vg_start, vg_end)) = find_odol_view_geometry_range(&p3d_bytes)
    {
        component_to_door = map_viewgeo_components_to_doors(&p3d_bytes[vg_start..vg_end], &doors);
    }

    let door_count = doors.len();
    let mut door_to_anim = Vec::with_capacity(door_count);
    let anim_count = if anim_sources.is_empty() {
        door_to_anim.extend(0..door_count);
        door_count
    } else {
        let mut next_extra = anim_sources.len();
        for (d_idx, (dname, _)) in doors.iter().enumerate() {
            if let Some(pos) = anim_sources.iter().position(|a| a == dname) {
                door_to_anim.push(pos);
            } else {
                door_to_anim.push(next_extra);
                next_extra += 1;
            }
            let _ = d_idx;
        }
        next_extra
    };

    Some(StaticBuildingModel {
        class_name: class_lower.to_owned(),
        door_count,
        anim_count,
        door_to_anim,
        component_to_door,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn push_named_selection(buf: &mut Vec<u8>, name: &str, faces: &[u16], verts: &[u16]) {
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

        assert!(idx.resolve_door_near([f32::NAN, 10.0, 200.0], 3, 36.0).is_none());
        assert!(idx.resolve_door_near([100.0, 10.0, 200.0], 3, 0.0).is_none());
        assert!(idx.resolve_door_near([116.0, 10.0, 200.0], 3, 36.0).is_none());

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
    #[ignore = "requires local DayZ 1.30 install assets"]
    fn real_chernarus_assets_map_229_models_and_known_buildings() {
        let root = Path::new(r"C:\Program Files (x86)\Steam\steamapps\common\DayZ");
        let idx = StaticBuildingDoorIndex::load_from_server_root(root).expect("load WRP doors");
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
    }
}
