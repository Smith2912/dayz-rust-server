//! Full DayZ Central Economy (`mapgroupproto.xml` + `mapgrouppos.xml` + `db/types.xml`)
//! interior/shelf/floor spawner and periodic restock/lifetime manager.

use crate::economy::LootTypeSpec;
use crate::entity::{EntityKind, NetworkObjectSpec};
use crate::net_id::NetId;
use crate::terrain::TerrainHeightfield;
use crate::world_runtime::WorldReplicationRuntime;
use std::collections::{HashMap, HashSet};

/// One spawn slot inside a building prototype `<container>` from `mapgroupproto.xml`.
#[derive(Debug, Clone, PartialEq)]
pub struct MapGroupPoint {
    pub local_pos: [f32; 3],
    pub range: f32,
    pub height: f32,
    pub flags: u32,
}

/// One `<container>` inside a `<group>` in `mapgroupproto.xml` (`lootFloor`, `lootshelves`, `lootweapons`, etc.).
#[derive(Debug, Clone, PartialEq)]
pub struct MapGroupContainer {
    pub name: String,
    pub lootmax: usize,
    pub categories: Vec<String>,
    pub tags: Vec<String>,
    pub usages: Vec<String>,
    pub points: Vec<MapGroupPoint>,
}

/// Building loot prototype `<group>` parsed from `mapgroupproto.xml`.
#[derive(Debug, Clone, PartialEq)]
pub struct MapGroupProto {
    pub name: String,
    pub lootmax: Option<usize>,
    pub usages: Vec<String>,
    pub containers: Vec<MapGroupContainer>,
}

/// Placed building instance `<group>` parsed from `mapgrouppos.xml`.
#[derive(Debug, Clone, PartialEq)]
pub struct MapGroupInstance {
    pub name: String,
    pub pos: [f32; 3],
    pub rpy_deg: [f32; 3],
    pub angle_deg: f32,
}

fn extract_attr<'a>(line: &'a str, key: &str) -> Option<&'a str> {
    let pat = format!("{key}=\"");
    let idx = line.find(&pat)?;
    let rest = &line[idx + pat.len()..];
    let end = rest.find('"')?;
    Some(&rest[..end])
}

fn parse_vec3_attr(raw: &str) -> Option<[f32; 3]> {
    let mut parts = raw.split_whitespace();
    let x = parts.next()?.parse::<f32>().ok()?;
    let y = parts.next()?.parse::<f32>().ok()?;
    let z = parts.next()?.parse::<f32>().ok()?;
    if x.is_finite() && y.is_finite() && z.is_finite() {
        Some([x, y, z])
    } else {
        None
    }
}

/// Parse `mapgroupproto.xml` into a prototype map keyed by lowercase building prototype name.
pub fn parse_mapgroupproto_xml(xml: &str) -> HashMap<String, MapGroupProto> {
    let mut protos = HashMap::new();
    let mut cur_group: Option<MapGroupProto> = None;
    let mut cur_container: Option<MapGroupContainer> = None;

    for raw_line in xml.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with("<!--") || line.starts_with("<?") {
            continue;
        }
        if line.starts_with("<group ") {
            if let Some(mut c) = cur_container.take()
                && let Some(g) = cur_group.as_mut()
                && !c.points.is_empty()
            {
                c.lootmax = c.lootmax.max(1);
                g.containers.push(c);
            }
            if let Some(g) = cur_group.take() {
                protos.insert(g.name.to_ascii_lowercase(), g);
            }
            if let Some(name) = extract_attr(line, "name") {
                let lootmax = extract_attr(line, "lootmax").and_then(|s| s.parse::<usize>().ok());
                let g = MapGroupProto {
                    name: name.to_owned(),
                    lootmax,
                    usages: Vec::new(),
                    containers: Vec::new(),
                };
                if line.ends_with("/>") {
                    protos.insert(g.name.to_ascii_lowercase(), g);
                } else {
                    cur_group = Some(g);
                }
            }
        } else if line.starts_with("</group>") {
            if let Some(c) = cur_container.take()
                && let Some(g) = cur_group.as_mut()
                && !c.points.is_empty()
            {
                g.containers.push(c);
            }
            if let Some(g) = cur_group.take() {
                protos.insert(g.name.to_ascii_lowercase(), g);
            }
        } else if line.starts_with("<container ") {
            if let Some(c) = cur_container.take()
                && let Some(g) = cur_group.as_mut()
                && !c.points.is_empty()
            {
                g.containers.push(c);
            }
            let name = extract_attr(line, "name").unwrap_or("loot").to_owned();
            let lootmax = extract_attr(line, "lootmax")
                .and_then(|s| s.parse::<usize>().ok())
                .unwrap_or(2);
            let c = MapGroupContainer {
                name,
                lootmax,
                categories: Vec::new(),
                tags: Vec::new(),
                usages: Vec::new(),
                points: Vec::new(),
            };
            if !line.ends_with("/>") {
                cur_container = Some(c);
            }
        } else if line.starts_with("</container>") {
            if let Some(c) = cur_container.take()
                && let Some(g) = cur_group.as_mut()
                && !c.points.is_empty()
            {
                g.containers.push(c);
            }
        } else if line.starts_with("<usage ") {
            if let Some(u) = extract_attr(line, "name") {
                if let Some(c) = cur_container.as_mut() {
                    c.usages.push(u.to_ascii_lowercase());
                } else if let Some(g) = cur_group.as_mut() {
                    g.usages.push(u.to_ascii_lowercase());
                }
            }
        } else if line.starts_with("<category ") {
            if let Some(cat) = extract_attr(line, "name")
                && let Some(c) = cur_container.as_mut()
            {
                c.categories.push(cat.to_ascii_lowercase());
            }
        } else if line.starts_with("<tag ") {
            if let Some(tag) = extract_attr(line, "name")
                && let Some(c) = cur_container.as_mut()
            {
                c.tags.push(tag.to_ascii_lowercase());
            }
        } else if line.starts_with("<point ")
            && let Some(c) = cur_container.as_mut()
            && let Some(pos_raw) = extract_attr(line, "pos")
            && let Some(local_pos) = parse_vec3_attr(pos_raw)
        {
            let range = extract_attr(line, "range")
                .and_then(|s| s.parse::<f32>().ok())
                .unwrap_or(0.35);
            let height = extract_attr(line, "height")
                .and_then(|s| s.parse::<f32>().ok())
                .unwrap_or(1.0);
            let flags = extract_attr(line, "flags")
                .and_then(|s| s.parse::<u32>().ok())
                .unwrap_or(0);
            c.points.push(MapGroupPoint {
                local_pos,
                range,
                height,
                flags,
            });
        }
    }

    if let Some(c) = cur_container.take()
        && let Some(g) = cur_group.as_mut()
        && !c.points.is_empty()
    {
        g.containers.push(c);
    }
    if let Some(g) = cur_group.take() {
        protos.insert(g.name.to_ascii_lowercase(), g);
    }
    protos
}

/// Parse `mapgrouppos.xml` instances.
pub fn parse_mapgrouppos_xml(xml: &str) -> Vec<MapGroupInstance> {
    let mut out = Vec::new();
    for raw_line in xml.lines() {
        let line = raw_line.trim();
        if !line.starts_with("<group ") {
            continue;
        }
        let Some(name) = extract_attr(line, "name") else {
            continue;
        };
        let Some(pos) = extract_attr(line, "pos").and_then(parse_vec3_attr) else {
            continue;
        };
        let rpy_deg = extract_attr(line, "rpy")
            .and_then(parse_vec3_attr)
            .unwrap_or([0.0, 0.0, 0.0]);
        let angle_deg = extract_attr(line, "a")
            .and_then(|s| s.parse::<f32>().ok())
            .filter(|a| a.is_finite())
            .unwrap_or(90.0 - rpy_deg[2]);
        out.push(MapGroupInstance {
            name: name.to_owned(),
            pos,
            rpy_deg,
            angle_deg,
        });
    }
    out
}

/// Build the exact `ChernarusPlus.wrp`-matched 3x3 orientation matrix `[aside, up, dir]`
/// for a `MapGroupInstance` (`yaw_to_mat3` for flat buildings, full orthonormal 3D Euler
/// `R_z(roll) * R_x(pitch) * R_y(yaw)` preserving `dDir` and `dUp` when rolled/pitched).
pub fn instance_orientation_matrix(inst: &MapGroupInstance) -> [f32; 9] {
    let r = inst.rpy_deg[0].to_radians();
    let p = inst.rpy_deg[1].to_radians();
    let y = inst.rpy_deg[2].to_radians();
    if r.abs() < 1e-4 && p.abs() < 1e-4 {
        let (sin_y, cos_y) = y.sin_cos();
        return [cos_y, 0.0, -sin_y, 0.0, 1.0, 0.0, sin_y, 0.0, cos_y];
    }
    let (sr, cr) = r.sin_cos();
    let (sp, cp) = p.sin_cos();
    let (sy, cy) = y.sin_cos();

    // Full 3D rotation R_z(r) * R_x(p) * R_y(y) preserving dDir and dUp:
    let dir_raw = [cp * sy, -sp, cp * cy];
    let up_raw = [
        -sr * cy + cr * sp * sy,
        cr * cp,
        sr * sy + cr * sp * cy,
    ];

    let dir_len = (dir_raw[0] * dir_raw[0] + dir_raw[1] * dir_raw[1] + dir_raw[2] * dir_raw[2])
        .sqrt()
        .max(1e-6);
    let dir_n = [
        dir_raw[0] / dir_len,
        dir_raw[1] / dir_len,
        dir_raw[2] / dir_len,
    ];

    let dot_ud = up_raw[0] * dir_n[0] + up_raw[1] * dir_n[1] + up_raw[2] * dir_n[2];
    let up_ortho = [
        up_raw[0] - dot_ud * dir_n[0],
        up_raw[1] - dot_ud * dir_n[1],
        up_raw[2] - dot_ud * dir_n[2],
    ];
    let up_len =
        (up_ortho[0] * up_ortho[0] + up_ortho[1] * up_ortho[1] + up_ortho[2] * up_ortho[2])
            .sqrt()
            .max(1e-6);
    let up_n = [
        up_ortho[0] / up_len,
        up_ortho[1] / up_len,
        up_ortho[2] / up_len,
    ];

    // Right-handed basis: aside = up x dir (`read_matrix3` fmt=12 computes row0 = row1 x row2).
    let aside_n = [
        up_n[1] * dir_n[2] - up_n[2] * dir_n[1],
        up_n[2] * dir_n[0] - up_n[0] * dir_n[2],
        up_n[0] * dir_n[1] - up_n[1] * dir_n[0],
    ];
    [
        aside_n[0], aside_n[1], aside_n[2], up_n[0], up_n[1], up_n[2], dir_n[0], dir_n[1],
        dir_n[2],
    ]
}

/// Transform a `mapgroupproto.xml` local `<point pos>` into exact vanilla DayZ world coordinates.
///
/// Verified directly against `DayZServer_x64.exe`:
/// - `0x1406BB1A0` (`rpy == [0, 0, 0]`): uses `inst.angle_deg` (`a = atan2(dir.z, dir.x) = 90° - rpy_z`):
///   `r = hypot(lx, lz)`, `phi = atan2(lz, lx) + a.to_radians()`,
///   `world = [pos.x + r * cos(phi), pos.y + ly, pos.z + r * sin(phi)]`
/// - `0x1406BB2E0` (`rpy != [0, 0, 0]`): uses `inst.rpy_deg[2]`:
///   `phi = -((-lx).atan2(-lz) + rpy_z.to_radians())`,
///   `world = [pos.x + r * cos(phi), pos.y + ly, pos.z + r * sin(phi)]`
#[inline]
pub fn transform_mapgroup_point(inst: &MapGroupInstance, local: [f32; 3]) -> [f32; 3] {
    let [lx, ly, lz] = local;
    let has_rpy = inst.rpy_deg[0].abs() > 1e-6
        || inst.rpy_deg[1].abs() > 1e-6
        || inst.rpy_deg[2].abs() > 1e-6;
    let r = lx.hypot(lz);
    let (wx, wz) = if r <= 1e-6 {
        (inst.pos[0], inst.pos[2])
    } else if has_rpy {
        let phi = -((-lx).atan2(-lz) + inst.rpy_deg[2].to_radians());
        let (s, c) = phi.sin_cos();
        (inst.pos[0] + r * c, inst.pos[2] + r * s)
    } else {
        let phi = lz.atan2(lx) + inst.angle_deg.to_radians();
        let (s, c) = phi.sin_cos();
        (inst.pos[0] + r * c, inst.pos[2] + r * s)
    };
    [wx, inst.pos[1] + ly, wz]
}

/// ChernarusPlus CE tier classification by `(x, z)` coordinates (`Tier1`..`Tier4`).
#[inline]
pub fn chernarus_tier_for_pos(x: f32, z: f32) -> &'static str {
    if z < 3600.0 || x > 11_800.0 {
        "tier1"
    } else if z < 7500.0 && x > 6500.0 {
        "tier2"
    } else if x > 3000.0 && z < 11_500.0 {
        "tier3"
    } else {
        "tier4"
    }
}

fn is_spawnable_ground_loot_spec(spec: &LootTypeSpec) -> bool {
    if spec.nominal == 0 || spec.flags.crafted || spec.flags.deloot {
        return false;
    }
    let low = spec.name.to_ascii_lowercase();
    let is_vehicle_part = low.contains("door")
        || low.contains("hood")
        || low.contains("trunk")
        || low.contains("wheel");
    if low.starts_with("land_")
        || low.starts_with("wreck_")
        || low.starts_with("staticobj_")
        || low.starts_with("zmb")
        || low.starts_with("animal_")
        || low.starts_with("survivor")
        || low.ends_with("_base")
        || low.contains("carscript")
        || (!is_vehicle_part
            && (low.starts_with("offroad")
                || low.starts_with("civilian")
                || low.starts_with("hatchback")
                || low.starts_with("sedan")
                || low.starts_with("truck_")
                || low.starts_with("boat_")))
        || low.contains("christmas")
        || low.contains("santa")
        || low == "pileofwoodenplanks"
    {
        return false;
    }
    if let Some(cat) = spec.category.as_deref() {
        let c = cat.to_ascii_lowercase();
        if !matches!(
            c.as_str(),
            "food"
                | "tools"
                | "clothes"
                | "containers"
                | "weapons"
                | "explosives"
                | "books"
                | "lootdispatch"
        ) {
            return false;
        }
    } else if spec.usages.is_empty() && !matches!(low.as_str(), "waterbottle" | "glassbottle") {
        return false;
    }
    true
}

fn is_oversized_container_or_tool(name: &str, category: Option<&str>) -> bool {
    if let Some(cat) = category
        && !matches!(cat, "containers" | "tools" | "lootdispatch")
    {
        return false;
    }
    let low = name.to_ascii_lowercase();
    low.contains("tent")
        || low.starts_with("shelter")
        || low.starts_with("barrel")
        || low.ends_with("wheel")
        || low.ends_with("wheeldouble")
        || low.contains("door")
        || low.contains("hood")
        || low.contains("trunk")
        || matches!(
            low.as_str(),
            "seachest"
                | "woodencrate"
                | "carradiator"
                | "carbattery"
                | "truckbattery"
                | "canistergasoline"
                | "powergenerator"
                | "cablereel"
                | "spotlight"
                | "metalplate"
                | "woodenplank"
                | "barbedwire"
                | "camonet"
                | "fencekit"
                | "watchtowerkit"
                | "sledgehammer"
                | "pickaxe"
                | "shovel"
                | "fieldshovel"
                | "woodaxe"
                | "firefighteraxe"
                | "farminghoe"
        )
}

#[derive(Debug, Clone)]
struct CandidatePoint {
    world_pos: [f32; 3],
    building_yaw_rad: f32,
    usages: Vec<String>,
    categories: Vec<String>,
    tier: &'static str,
    group_key: usize,
    container_key: usize,
    group_lootmax: usize,
    container_lootmax: usize,
    is_small_shelf_or_table: bool,
    sheltered: bool,
}

#[derive(Debug, Clone)]
struct NormalizedItemType {
    name: String,
    nominal: usize,
    min: usize,
    lifetime_secs: u64,
    restock_secs: u64,
    quantmin: i32,
    quantmax: i32,
    category: Option<String>,
    usages: Vec<String>,
    values: Vec<String>,
    rotation_flags: u32,
}

/// Converts yaw and `CfgVehicles` `rotationFlags` (`RF_FRONT=1`, `RF_TOP=2`, `RF_LEFT=4`,
/// `RF_RIGHT=8`, `RF_BACK=16`, `RF_BOTTOM=32`, `RF_IGNORE=64`) into a valid RV Engine
/// row-vector orientation matrix (`det = +1`).
pub fn loot_orientation_matrix(yaw_rad: f32, rotation_flags: u32, choice_seed: u64) -> [f32; 9] {
    let (sin_y, cos_y) = yaw_rad.sin_cos();
    let upright = [cos_y, 0.0, -sin_y, 0.0, 1.0, 0.0, sin_y, 0.0, cos_y];
    if rotation_flags == 0 || (rotation_flags & 64) != 0 {
        return upright;
    }
    let mut choices = [0u32; 6];
    let mut count = 0usize;
    for bit in [1u32, 2, 4, 8, 16, 32] {
        if (rotation_flags & bit) != 0 {
            choices[count] = bit;
            count += 1;
        }
    }
    if count == 0 {
        return upright;
    }
    match choices[(choice_seed as usize) % count] {
        1 => [cos_y, 0.0, -sin_y, -sin_y, 0.0, -cos_y, 0.0, 1.0, 0.0],
        4 => [0.0, 1.0, 0.0, sin_y, 0.0, cos_y, cos_y, 0.0, -sin_y],
        8 => [0.0, -1.0, 0.0, sin_y, 0.0, cos_y, -cos_y, 0.0, sin_y],
        16 => [cos_y, 0.0, -sin_y, sin_y, 0.0, cos_y, 0.0, -1.0, 0.0],
        32 => [cos_y, 0.0, -sin_y, 0.0, -1.0, 0.0, -sin_y, 0.0, -cos_y],
        _ => upright,
    }
}

#[derive(Debug, Clone)]
struct ActiveSpawnedLoot {
    net_id: NetId,
    type_idx: usize,
    point_idx: Option<usize>,
    spawned_at_ms: u64,
    lifetime_secs: u64,
}

/// Stateful Central Economy loot spawner backed by `mapgroupproto.xml` + `mapgrouppos.xml` + `db/types.xml`.
#[derive(Debug)]
pub struct CeLootSpawner {
    points: Vec<CandidatePoint>,
    types: Vec<NormalizedItemType>,
    active_by_point: Vec<Option<usize>>,
    blocked_points: Vec<Option<NetId>>,
    removed: Vec<NetId>,
    restock_cursor: usize,
    pub restock_limit: usize,
    pub restock_type_limit: usize,
    active_counts_by_type: Vec<usize>,
    last_restock_ms: Vec<Option<u64>>,
    active_items: Vec<ActiveSpawnedLoot>,
    max_total_items: usize,
    rng_state: u64,
}

impl CeLootSpawner {
    pub fn build(
        protos: &HashMap<String, MapGroupProto>,
        instances: &[MapGroupInstance],
        types_db: &[LootTypeSpec],
        terrain: Option<&TerrainHeightfield>,
        max_total_items: usize,
        seed: u64,
    ) -> Self {
        let mut points = Vec::new();
        for (group_key, inst) in instances.iter().enumerate() {
            let Some(proto) = protos.get(&inst.name.to_ascii_lowercase()) else {
                continue;
            };
            if let Some(tf) = terrain
                && !tf.contains(inst.pos[0], inst.pos[2])
            {
                continue;
            }
            let total_pts: usize = proto.containers.iter().map(|c| c.points.len()).sum();
            let group_lootmax = proto.lootmax.unwrap_or_else(|| total_pts.min(6)).max(1);
            let building_yaw_rad = inst.rpy_deg[2].to_radians();

            for (c_idx, container) in proto.containers.iter().enumerate() {
                if container.points.is_empty() {
                    continue;
                }
                let mut usages = proto.usages.clone();
                for u in &container.usages {
                    if !usages.contains(u) {
                        usages.push(u.clone());
                    }
                }
                let categories = container.categories.clone();
                let c_low = container.name.to_ascii_lowercase();
                let has_shelf_tag = container.tags.iter().any(|t| {
                    matches!(t.as_str(), "shelves" | "shelf" | "table" | "desk" | "counter")
                });
                let is_exterior_ground = container.tags.iter().any(|t| t == "ground")
                    || c_low == "lootground"
                    || c_low.contains("ground");
                let name_is_shelf = c_low.contains("shelf")
                    || c_low.contains("shelves")
                    || c_low.contains("table")
                    || c_low.contains("desk")
                    || c_low.contains("counter")
                    || c_low.contains("medic");
                let container_key = (group_key << 8) | (c_idx & 0xFF);
                for pt in &container.points {
                    let mut wp = transform_mapgroup_point(inst, pt.local_pos);
                    if let Some(tf) = terrain {
                        if !tf.contains(wp[0], wp[2]) {
                            continue;
                        }
                        // Preserve interior/upper-floor/porch heights; only snap exterior ground
                        // points or points genuinely sunken > 2.0m beneath terrain.
                        if let Ok(ty) = tf.height_at(wp[0], wp[2])
                            && (wp[1] < ty - 2.0 || (is_exterior_ground && wp[1] < ty - 0.5))
                        {
                            wp[1] = ty + 0.05;
                        }
                    }
                    let tier = chernarus_tier_for_pos(wp[0], wp[2]);
                    let is_small_shelf_or_table =
                        has_shelf_tag || name_is_shelf || pt.range < 0.55 || pt.height < 0.90;
                    points.push(CandidatePoint {
                        world_pos: wp,
                        building_yaw_rad,
                        usages: usages.clone(),
                        categories: categories.clone(),
                        tier,
                        group_key,
                        container_key,
                        group_lootmax,
                        container_lootmax: container.lootmax.max(1),
                        is_small_shelf_or_table,
                        sheltered: !is_exterior_ground,
                    });
                }
            }
        }

        let types: Vec<NormalizedItemType> = types_db
            .iter()
            .filter(|s| is_spawnable_ground_loot_spec(s))
            .map(|s| NormalizedItemType {
                name: s.name.clone(),
                nominal: (s.nominal as usize).max(1),
                min: (s.min as usize).min((s.nominal as usize).max(1)),
                lifetime_secs: u64::from(s.lifetime),
                restock_secs: u64::from(s.restock),
                quantmin: s.quantmin,
                quantmax: s.quantmax,
                category: s.category.as_ref().map(|c| c.to_ascii_lowercase()),
                usages: s.usages.iter().map(|u| u.to_ascii_lowercase()).collect(),
                values: s.values.iter().map(|v| v.to_ascii_lowercase()).collect(),
                rotation_flags: 0,
            })
            .collect();

        let point_len = points.len();
        let type_len = types.len();
        Self {
            points,
            types,
            active_by_point: vec![None; point_len],
            blocked_points: vec![None; point_len],
            removed: Vec::new(),
            restock_cursor: 0,
            restock_limit: usize::MAX,
            restock_type_limit: usize::MAX,
            active_counts_by_type: vec![0; type_len],
            last_restock_ms: vec![None; type_len],
            active_items: Vec::new(),
            max_total_items,
            rng_state: seed.max(1),
        }
    }

    pub fn point_count(&self) -> usize {
        self.points.len()
    }

    pub fn type_count(&self) -> usize {
        self.types.len()
    }

    pub fn set_rotation_flags(&mut self, flags_lower: &HashMap<String, u32>) {
        for ty in &mut self.types {
            ty.rotation_flags = flags_lower
                .get(&ty.name.to_ascii_lowercase())
                .copied()
                .unwrap_or(0);
        }
    }

    pub fn active_item_count(&self) -> usize {
        self.active_items.len()
    }

    /// Registers persisted/pre-restored ground items so initial CE spawn and restocks
    /// neither double-spawn on occupied points (within 1.5 m) nor exceed `nominal`.
    pub fn register_restored_items(&mut self, items: &[(String, [f32; 3], NetId)]) -> usize {
        if items.is_empty() {
            return 0;
        }
        const CELL_M: f32 = 4.0;
        const RADIUS_SQ: f32 = 1.5 * 1.5;

        let mut type_by_name: HashMap<String, usize> = HashMap::with_capacity(self.types.len());
        for (idx, ty) in self.types.iter().enumerate() {
            type_by_name.insert(ty.name.to_ascii_lowercase(), idx);
        }

        let mut pt_cells: HashMap<(i32, i32), Vec<usize>> =
            HashMap::with_capacity(self.points.len().min(65_536));
        for (pt_idx, pt) in self.points.iter().enumerate() {
            let cx = (pt.world_pos[0] / CELL_M).floor() as i32;
            let cz = (pt.world_pos[2] / CELL_M).floor() as i32;
            pt_cells.entry((cx, cz)).or_default().push(pt_idx);
        }

        let mut registered = 0usize;
        for (classname, pos, net_id) in items {
            let t_idx_opt = type_by_name.get(&classname.trim().to_ascii_lowercase()).copied();
            let cx = (pos[0] / CELL_M).floor() as i32;
            let cz = (pos[2] / CELL_M).floor() as i32;
            let mut best_pt: Option<(usize, f32)> = None;
            for dx_cell in -1..=1 {
                for dz_cell in -1..=1 {
                    let Some(cands) = pt_cells.get(&(cx + dx_cell, cz + dz_cell)) else {
                        continue;
                    };
                    for &pt_idx in cands {
                        if self.active_by_point[pt_idx].is_some()
                            || self.blocked_points[pt_idx].is_some()
                        {
                            continue;
                        }
                        let pt_pos = self.points[pt_idx].world_pos;
                        let dx = pt_pos[0] - pos[0];
                        let dy = pt_pos[1] - pos[1];
                        let dz = pt_pos[2] - pos[2];
                        let d_sq = dx * dx + dy * dy + dz * dz;
                        if d_sq <= RADIUS_SQ && best_pt.is_none_or(|(_, best_d)| d_sq < best_d) {
                            best_pt = Some((pt_idx, d_sq));
                        }
                    }
                }
            }
            match (best_pt, t_idx_opt) {
                (Some((pt_idx, _)), Some(type_idx)) => {
                    let active_idx = self.active_items.len();
                    self.active_items.push(ActiveSpawnedLoot {
                        net_id: *net_id,
                        type_idx,
                        point_idx: Some(pt_idx),
                        spawned_at_ms: 0,
                        lifetime_secs: self.types[type_idx].lifetime_secs,
                    });
                    self.active_by_point[pt_idx] = Some(active_idx);
                    self.active_counts_by_type[type_idx] += 1;
                    registered += 1;
                }
                (Some((pt_idx, _)), None) => {
                    self.blocked_points[pt_idx] = Some(*net_id);
                    registered += 1;
                }
                (None, Some(type_idx)) => {
                    self.active_items.push(ActiveSpawnedLoot {
                        net_id: *net_id,
                        type_idx,
                        point_idx: None,
                        spawned_at_ms: 0,
                        lifetime_secs: self.types[type_idx].lifetime_secs,
                    });
                    self.active_counts_by_type[type_idx] += 1;
                    registered += 1;
                }
                (None, None) => {}
            }
        }
        registered
    }

    #[inline]
    fn next_u64(&mut self) -> u64 {
        Self::step_rng(&mut self.rng_state)
    }

    #[inline]
    fn step_rng(state: &mut u64) -> u64 {
        let mut x = (*state).max(1);
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        *state = x;
        x
    }

    fn category_matches_point(item: &NormalizedItemType, pt: &CandidatePoint) -> bool {
        if pt.categories.is_empty() {
            return true;
        }
        match item.category.as_deref() {
            Some("lootdispatch") => pt
                .categories
                .iter()
                .any(|c| c == "tools" || c == "containers"),
            Some(cat) => pt.categories.iter().any(|c| c == cat),
            None => {
                let low = item.name.to_ascii_lowercase();
                if low.ends_with("bottle") {
                    pt.categories
                        .iter()
                        .any(|c| c == "food" || c == "containers")
                } else {
                    pt.categories
                        .iter()
                        .any(|c| c == "clothes" || c == "containers")
                }
            }
        }
    }

    fn item_matches_point(item: &NormalizedItemType, pt: &CandidatePoint) -> bool {
        if !Self::category_matches_point(item, pt) {
            return false;
        }
        if item.category.is_none()
            && item.usages.is_empty()
            && !pt.usages.is_empty()
            && !pt.usages.iter().any(|pu| {
                matches!(
                    pu.as_str(),
                    "town"
                        | "village"
                        | "farm"
                        | "coast"
                        | "industrial"
                        | "school"
                        | "office"
                )
            })
        {
            return false;
        }
        if !item.usages.is_empty()
            && !pt.usages.is_empty()
            && !item.usages.iter().any(|u| pt.usages.iter().any(|pu| pu == u))
        {
            return false;
        }
        if !item.values.is_empty() && !item.values.iter().any(|v| v == pt.tier) {
            return false;
        }
        if pt.is_small_shelf_or_table
            && is_oversized_container_or_tool(&item.name, item.category.as_deref())
        {
            return false;
        }
        true
    }

    fn spatially_balanced_point_order(&mut self) -> Vec<usize> {
        const REGION_CELL_M: f32 = 1024.0;
        let mut by_cell: std::collections::BTreeMap<(i32, i32), Vec<usize>> =
            std::collections::BTreeMap::new();
        for (idx, pt) in self.points.iter().enumerate() {
            let cx = (pt.world_pos[0] / REGION_CELL_M).floor() as i32;
            let cz = (pt.world_pos[2] / REGION_CELL_M).floor() as i32;
            by_cell.entry((cx, cz)).or_default().push(idx);
        }
        let mut cells: Vec<Vec<usize>> = by_cell.into_values().collect();
        for cell in &mut cells {
            for i in (1..cell.len()).rev() {
                let j = (self.next_u64() as usize) % (i + 1);
                cell.swap(i, j);
            }
        }
        for i in (1..cells.len()).rev() {
            let j = (self.next_u64() as usize) % (i + 1);
            cells.swap(i, j);
        }
        let mut order = Vec::with_capacity(self.points.len());
        let max_len = cells.iter().map(Vec::len).max().unwrap_or(0);
        for round in 0..max_len {
            for cell in &cells {
                if let Some(&pt_idx) = cell.get(round) {
                    order.push(pt_idx);
                }
            }
        }
        order
    }

    /// Perform initial Central Economy world loot pass, returning count spawned.
    pub fn spawn_initial(&mut self, world: &mut WorldReplicationRuntime, now_ms: u64) -> usize {
        if self.points.is_empty() || self.types.is_empty() {
            return 0;
        }
        let order = self.spatially_balanced_point_order();

        let mut group_counts: HashMap<usize, usize> = HashMap::new();
        let mut container_counts: HashMap<usize, usize> = HashMap::new();
        for item in &self.active_items {
            let Some(index) = item.point_idx else {
                continue;
            };
            let pt = &self.points[index];
            *group_counts.entry(pt.group_key).or_insert(0) += 1;
            *container_counts.entry(pt.container_key).or_insert(0) += 1;
        }
        let mut spawned = 0usize;

        // Partition types into category buckets once so per-point weighted matching avoids scanning irrelevant categories.
        let mut buckets: [Vec<usize>; 9] = std::array::from_fn(|_| Vec::new());
        let bucket_idx = |cat: Option<&str>| -> usize {
            match cat {
                Some("food") => 0,
                Some("tools") => 1,
                Some("clothes") => 2,
                Some("containers") => 3,
                Some("weapons") => 4,
                Some("explosives") => 5,
                Some("books") => 6,
                Some("lootdispatch") => 7,
                _ => 8,
            }
        };
        for (t_idx, ty) in self.types.iter().enumerate() {
            buckets[bucket_idx(ty.category.as_deref())].push(t_idx);
        }
        let mut candidates: Vec<(usize, u64)> = Vec::with_capacity(256);

        // Pass 1: iterate points in spatially balanced order respecting lootmax and remaining-nominal weights.
        for pt_idx in order {
            if self.active_items.len() >= self.max_total_items {
                break;
            }
            if self.active_by_point[pt_idx].is_some() || self.blocked_points[pt_idx].is_some() {
                continue;
            }
            let rand_deg = (Self::step_rng(&mut self.rng_state) % 360) as f32;
            let pt = &self.points[pt_idx];
            if group_counts.get(&pt.group_key).copied().unwrap_or(0) >= pt.group_lootmax {
                continue;
            }
            if container_counts.get(&pt.container_key).copied().unwrap_or(0) >= pt.container_lootmax
            {
                continue;
            }

            let mut mask: u16 = if pt.categories.is_empty() {
                (1u16 << 9) - 1
            } else {
                let mut m = 0u16;
                for c in &pt.categories {
                    match c.as_str() {
                        "food" => m |= (1 << 0) | (1 << 8),
                        "tools" => m |= (1 << 1) | (1 << 7),
                        "clothes" => m |= (1 << 2) | (1 << 8),
                        "containers" => m |= (1 << 3) | (1 << 7) | (1 << 8),
                        "weapons" => m |= 1 << 4,
                        "explosives" => m |= 1 << 5,
                        "books" => m |= 1 << 6,
                        _ => {}
                    }
                }
                m
            };

            candidates.clear();
            let mut total_weight = 0u64;
            while mask != 0 {
                let b = mask.trailing_zeros() as usize;
                mask &= mask - 1;
                for &t_idx in &buckets[b] {
                    let rem = self.types[t_idx]
                        .nominal
                        .saturating_sub(self.active_counts_by_type[t_idx]);
                    if rem == 0 {
                        continue;
                    }
                    if Self::item_matches_point(&self.types[t_idx], pt) {
                        let w = rem as u64;
                        total_weight += w;
                        candidates.push((t_idx, w));
                    }
                }
            }
            if total_weight == 0 {
                continue;
            }
            let pick = Self::step_rng(&mut self.rng_state) % total_weight;
            let mut accum = 0u64;
            let mut chosen_type = candidates[0].0;
            for &(t_idx, w) in &candidates {
                accum += w;
                if pick < accum {
                    chosen_type = t_idx;
                    break;
                }
            }
            if self.spawn_at_point(world, pt_idx, chosen_type, rand_deg, now_ms) {
                let pt = &self.points[pt_idx];
                *group_counts.entry(pt.group_key).or_insert(0) += 1;
                *container_counts.entry(pt.container_key).or_insert(0) += 1;
                spawned += 1;
            }
        }
        spawned
    }

    fn spawn_at_point(
        &mut self,
        world: &mut WorldReplicationRuntime,
        pt_idx: usize,
        t_idx: usize,
        rand_deg: f32,
        now_ms: u64,
    ) -> bool {
        let seed = Self::step_rng(&mut self.rng_state);
        let pt = &self.points[pt_idx];
        let rot_flags = self.types[t_idx].rotation_flags;
        let yaw = pt.building_yaw_rad + rand_deg.to_radians();
        let orientation = loot_orientation_matrix(yaw, rot_flags, seed);
        let spec = NetworkObjectSpec {
            kind: EntityKind::Item,
            shape: self.types[t_idx].name.clone(),
            position: pt.world_pos,
            orientation,
            scale: 1.0,
            parent_net_id: None,
            local: false,
            initial_flags: 0,
        };
        if let Ok(net_id) = world.spawn_world_object(spec, now_ms) {
            if pt.sheltered {
                world.shelter_loot(net_id);
            }
            Self::apply_quant_range(
                world,
                net_id,
                self.types[t_idx].quantmin,
                self.types[t_idx].quantmax,
                &mut self.rng_state,
                now_ms,
            );
            let active_idx = self.active_items.len();
            self.active_items.push(ActiveSpawnedLoot {
                net_id,
                type_idx: t_idx,
                point_idx: Some(pt_idx),
                spawned_at_ms: now_ms,
                lifetime_secs: self.types[t_idx].lifetime_secs,
            });
            self.active_by_point[pt_idx] = Some(active_idx);
            self.active_counts_by_type[t_idx] += 1;
            true
        } else {
            false
        }
    }

    pub fn active_ids(&self) -> impl DoubleEndedIterator<Item = NetId> + '_ {
        self.active_items.iter().map(|item| item.net_id)
    }

    /// All objects actually deleted by the last pass, including cargo and attachments.
    pub fn removed_ids(&self) -> &[NetId] {
        &self.removed
    }

    pub fn apply_quant_range(
        world: &mut WorldReplicationRuntime,
        net_id: NetId,
        qmin: i32,
        qmax: i32,
        rng_state: &mut u64,
        now_ms: u64,
    ) {
        if !(0..=100).contains(&qmin) || !(0..=100).contains(&qmax) || qmin > qmax {
            return;
        }
        let Some(q_state) = world.item_quantity(net_id) else {
            return;
        };
        let span = (qmax - qmin + 1) as u64;
        let pct = qmin + ((Self::step_rng(rng_state) % span) as i32);
        let qty = q_state.quantity_min
            + (q_state.quantity_max - q_state.quantity_min) * ((pct as f32) / 100.0);
        let _ = world.set_item_quantity(net_id, qty, now_ms);
    }

    /// Periodic 60s CE cleanup + restock pass without player `safe_radius` exclusions.
    pub fn restock_tick(&mut self, world: &mut WorldReplicationRuntime, now_ms: u64) -> (usize, usize) {
        self.restock_tick_with_players(world, &[], 0.0, now_ms)
    }

    /// Periodic CE cleanup + restock pass enforcing per-type `restock` cooldowns, `quantmin`/`quantmax`,
    /// and excluding spawn points within `safe_radius_m` of active players.
    pub fn restock_tick_with_players(
        &mut self,
        world: &mut WorldReplicationRuntime,
        player_positions: &[[f32; 3]],
        safe_radius_m: f32,
        now_ms: u64,
    ) -> (usize, usize) {
        self.restock_with_avoidance(
            world,
            player_positions,
            safe_radius_m,
            safe_radius_m,
            now_ms,
        )
    }

    pub fn restock_with_avoidance(
        &mut self,
        world: &mut WorldReplicationRuntime,
        player_positions: &[[f32; 3]],
        safe_radius_m: f32,
        cleanup_radius_m: f32,
        now_ms: u64,
    ) -> (usize, usize) {
        self.removed.clear();
        let on_ground = |id, world: &WorldReplicationRuntime| {
            world
                .registry()
                .get(id)
                .is_some_and(|obj| obj.is_active() && obj.parent_net_id.is_none())
        };
        for blocked in &mut self.blocked_points {
            if blocked.is_some_and(|id| !on_ground(id, world)) {
                *blocked = None;
            }
        }
        let mut expired = 0usize;
        let mut i = 0usize;
        while i < self.active_items.len() {
            let item = &self.active_items[i];
            let still_on_ground = on_ground(item.net_id, world);
            let past_lifetime = still_on_ground
                && now_ms.saturating_sub(item.spawned_at_ms) >= item.lifetime_secs * 1000
                && world.registry().get(item.net_id).is_some_and(|obj| {
                    !player_positions.iter().any(|p| {
                        let dx = p[0] - obj.position[0];
                        let dz = p[2] - obj.position[2];
                        dx * dx + dz * dz < cleanup_radius_m * cleanup_radius_m
                    })
                });
            if !still_on_ground || past_lifetime {
                if past_lifetime {
                    world.despawn_loot_tree(item.net_id, &mut self.removed);
                    expired += 1;
                }
                if let Some(idx) = item.point_idx {
                    self.active_by_point[idx] = None;
                }
                self.active_counts_by_type[item.type_idx] =
                    self.active_counts_by_type[item.type_idx].saturating_sub(1);
                self.active_items.swap_remove(i);
                if i < self.active_items.len()
                    && let Some(moved_pt) = self.active_items[i].point_idx
                {
                    self.active_by_point[moved_pt] = Some(i);
                }
            } else {
                i += 1;
            }
        }

        if self.points.is_empty() || self.types.is_empty() || self.active_items.len() >= self.max_total_items {
            return (expired, 0);
        }

        let mut group_counts: HashMap<usize, usize> = HashMap::new();
        let mut container_counts: HashMap<usize, usize> = HashMap::new();
        for item in &self.active_items {
            let Some(index) = item.point_idx else {
                continue;
            };
            let pt = &self.points[index];
            *group_counts.entry(pt.group_key).or_insert(0) += 1;
            *container_counts.entry(pt.container_key).or_insert(0) += 1;
        }

        let mut restocked = 0usize;
        let n_pts = self.points.len();
        let type_len = self.types.len();
        let mut seen_groups: HashSet<usize> = HashSet::new();
        let safe_radius_sq = if safe_radius_m > 0.0 {
            safe_radius_m * safe_radius_m
        } else {
            0.0
        };

        let start_type = self.restock_cursor;
        let mut types_restocked = 0;
        for step in 0..type_len {
            if self.active_items.len() >= self.max_total_items
                || restocked >= self.restock_limit
                || types_restocked >= self.restock_type_limit
            {
                break;
            }
            let t_idx = (start_type + step) % type_len;
            self.restock_cursor = (t_idx + 1) % type_len;
            if self.active_counts_by_type[t_idx] >= self.types[t_idx].min {
                continue;
            }
            let restock_ms = self.types[t_idx].restock_secs.saturating_mul(1_000);
            if restock_ms > 0
                && let Some(prev_ms) = self.last_restock_ms[t_idx]
                && now_ms.saturating_sub(prev_ms) < restock_ms
            {
                continue;
            }
            let mut restocked_this_type = false;
            let target = self.types[t_idx].nominal;
            let start_pt = (self.next_u64() as usize) % n_pts;
            let probe_limit = n_pts.min(512);
            let stride = n_pts.div_ceil(probe_limit).max(1);
            for step in 0..probe_limit {
                if restocked >= self.restock_limit
                    || self.active_counts_by_type[t_idx] >= target
                    || self.active_items.len() >= self.max_total_items
                {
                    break;
                }
                let pt_idx = (start_pt + step * stride) % n_pts;
                if self.active_by_point[pt_idx].is_some() || self.blocked_points[pt_idx].is_some() {
                    continue;
                }
                let rand_deg = (Self::step_rng(&mut self.rng_state) % 360) as f32;
                let pt = &self.points[pt_idx];
                if safe_radius_sq > 0.0
                    && player_positions.iter().any(|p| {
                        let dx = pt.world_pos[0] - p[0];
                        let dz = pt.world_pos[2] - p[2];
                        dx * dx + dz * dz < safe_radius_sq
                    })
                {
                    continue;
                }
                if seen_groups.contains(&pt.group_key) {
                    continue;
                }
                if group_counts.get(&pt.group_key).copied().unwrap_or(0) >= pt.group_lootmax
                    || container_counts
                        .get(&pt.container_key)
                        .copied()
                        .unwrap_or(0)
                        >= pt.container_lootmax
                {
                    continue;
                }
                if !Self::item_matches_point(&self.types[t_idx], pt) {
                    continue;
                }
                if self.spawn_at_point(world, pt_idx, t_idx, rand_deg, now_ms) {
                    let pt = &self.points[pt_idx];
                    *group_counts.entry(pt.group_key).or_insert(0) += 1;
                    *container_counts.entry(pt.container_key).or_insert(0) += 1;
                    seen_groups.insert(pt.group_key);
                    restocked += 1;
                    restocked_this_type = true;
                }
            }
            if restocked_this_type {
                types_restocked += 1;
                self.last_restock_ms[t_idx] = Some(now_ms);
            }
        }
        (expired, restocked)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::economy::LootFlags;

    #[test]
    fn mapgroup_transform_matches_bohemia_and_preserves_shelf_elevation() {
        let inst = MapGroupInstance {
            name: "Land_House_1W01".to_owned(),
            pos: [1000.0, 25.0, 2000.0],
            rpy_deg: [0.0, 0.0, -90.0],
            angle_deg: 180.0,
        };
        // Verified against DayZServer_x64.exe!0x1406BB2E0 / 0x1406BB1A0:
        // local = (0, 1.5, 4.0) with a=180 deg / rpy_z=-90 deg -> phi=-90 deg -> (1000.0, 26.5, 1996.0).
        let wp = transform_mapgroup_point(&inst, [0.0, 1.5, 4.0]);
        assert!((wp[0] - 1000.0).abs() < 1e-4, "wx={}", wp[0]);
        assert!((wp[1] - 26.5).abs() < 1e-4, "wy={}", wp[1]);
        assert!((wp[2] - 1996.0).abs() < 1e-4, "wz={}", wp[2]);
    }

    #[test]
    fn land_house_1b01_pub_loot_points_match_bohemia_transform() {
        let inst_rpy = MapGroupInstance {
            name: "Land_House_1B01_Pub".to_owned(),
            pos: [12453.124, 11.405585, 9508.883],
            rpy_deg: [0.0, 0.0, 1.895478],
            angle_deg: 88.104515,
        };
        let inst_a_only = MapGroupInstance {
            rpy_deg: [0.0, 0.0, 0.0],
            ..inst_rpy.clone()
        };
        let local = [10.68994, -2.329689, -2.231203];
        let wp_rpy = transform_mapgroup_point(&inst_rpy, local);
        let wp_a = transform_mapgroup_point(&inst_a_only, local);
        assert!((wp_rpy[0] - 12455.706).abs() < 0.02, "wx={}", wp_rpy[0]);
        assert!((wp_rpy[1] - 9.075896).abs() < 1e-3, "wy={}", wp_rpy[1]);
        assert!((wp_rpy[2] - 9519.493).abs() < 0.02, "wz={}", wp_rpy[2]);
        assert!((wp_rpy[0] - wp_a[0]).abs() < 1e-3);
        assert!((wp_rpy[1] - wp_a[1]).abs() < 1e-3);
        assert!((wp_rpy[2] - wp_a[2]).abs() < 1e-3);
    }

    #[test]
    fn spawns_firearms_inside_weapons_containers_and_restocks_below_min() {
        let proto_xml = r#"
<prototype>
  <group name="Land_House_1W01" lootmax="4">
    <usage name="Town" />
    <container name="lootFloor" lootmax="2">
      <category name="food" />
      <point pos="1.0 0.2 1.0" range="0.4" height="1.0" />
    </container>
    <container name="lootweapons" lootmax="2">
      <category name="weapons" />
      <point pos="2.0 1.4 -1.0" range="0.2" height="0.5" />
    </container>
  </group>
</prototype>"#;
        let pos_xml = r#"
<map>
  <group name="Land_House_1W01" pos="12000.0 15.0 3000.0" rpy="0.0 0.0 0.0" a="90.0" />
  <group name="Land_House_1W01" pos="12100.0 15.0 3100.0" rpy="0.0 0.0 0.0" a="90.0" />
</map>"#;
        let protos = parse_mapgroupproto_xml(proto_xml);
        let instances = parse_mapgrouppos_xml(pos_xml);
        let specs = vec![
            LootTypeSpec {
                name: "Apple".to_owned(),
                nominal: 2,
                min: 1,
                lifetime: 600,
                restock: 0,
                quantmin: -1,
                quantmax: -1,
                cost: 100,
                flags: LootFlags::default(),
                category: Some("food".to_owned()),
                usages: vec!["Town".to_owned()],
                values: vec!["Tier1".to_owned()],
            },
            LootTypeSpec {
                name: "MakarovIJ70".to_owned(),
                nominal: 2,
                min: 1,
                lifetime: 600,
                restock: 0,
                quantmin: -1,
                quantmax: -1,
                cost: 100,
                flags: LootFlags::default(),
                category: Some("weapons".to_owned()),
                usages: vec!["Town".to_owned()],
                values: vec!["Tier1".to_owned()],
            },
        ];

        let mut spawner = CeLootSpawner::build(&protos, &instances, &specs, None, 64, 42);
        let mut rt = WorldReplicationRuntime::new(7, 200.0).unwrap();
        let spawned = spawner.spawn_initial(&mut rt, 100);
        assert_eq!(spawned, 4);

        // Verify firearm spawned at exact elevated point `y = 15.0 + 1.4 = 16.4`.
        let mut saw_weapon_on_shelf = false;
        let mut apple_net = None;
        for obj in rt.registry().iter_active() {
            if obj.shape == "MakarovIJ70" {
                assert!((obj.position[1] - 16.4).abs() < 1e-4);
                saw_weapon_on_shelf = true;
            } else if obj.shape == "Apple" && apple_net.is_none() {
                apple_net = Some(obj.net_id);
            }
        }
        assert!(saw_weapon_on_shelf);

        // Remove both Apples so active_count(0) < min(1), triggering restock.
        let apples: Vec<NetId> = rt
            .registry()
            .iter_active()
            .filter(|o| o.shape == "Apple")
            .map(|o| o.net_id)
            .collect();
        for a in apples {
            rt.despawn_world_object(a).unwrap();
        }
        let (_expired, restocked) = spawner.restock_tick(&mut rt, 200);
        assert!(restocked >= 1, "restocked={restocked}");
    }

    #[test]
    fn tilted_instance_orientation_matrix_is_orthonormal_and_preserves_pitch_roll() {
        let inst = MapGroupInstance {
            name: "Land_Wreck_Uaz".to_owned(),
            pos: [5000.0, 120.0, 5000.0],
            rpy_deg: [12.5, -8.0, 47.0],
            angle_deg: 43.0,
        };
        let m = instance_orientation_matrix(&inst);
        let aside = [m[0], m[1], m[2]];
        let up = [m[3], m[4], m[5]];
        let dir = [m[6], m[7], m[8]];

        assert!(aside[1].abs() > 0.1, "expected non-zero roll on aside.y");
        assert!(dir[1].abs() > 0.1, "expected non-zero pitch on dir.y");
        assert!(up[0].abs() > 0.05 || up[2].abs() > 0.05, "expected tilted up");

        let len = |v: [f32; 3]| (v[0] * v[0] + v[1] * v[1] + v[2] * v[2]).sqrt();
        let dot = |a: [f32; 3], b: [f32; 3]| a[0] * b[0] + a[1] * b[1] + a[2] * b[2];
        assert!((len(aside) - 1.0).abs() < 1e-5);
        assert!((len(up) - 1.0).abs() < 1e-5);
        assert!((len(dir) - 1.0).abs() < 1e-5);
        assert!(dot(aside, up).abs() < 1e-5);
        assert!(dot(up, dir).abs() < 1e-5);
        assert!(dot(aside, dir).abs() < 1e-5);

        let det = aside[0] * (up[1] * dir[2] - up[2] * dir[1])
            - aside[1] * (up[0] * dir[2] - up[2] * dir[0])
            + aside[2] * (up[0] * dir[1] - up[1] * dir[0]);
        assert!((det - 1.0).abs() < 1e-5, "det={det}");
    }

    #[test]
    fn shelves_reject_oversized_containers_and_tools_and_preserve_interior_y() {
        let proto_xml = r#"
<prototype>
  <group name="Land_House_1W01" lootmax="6">
    <usage name="Town" />
    <container name="lootshelves" lootmax="3">
      <tag name="shelves" />
      <category name="containers" />
      <category name="tools" />
      <point pos="1.0 -1.2 1.0" range="0.30" height="0.50" />
    </container>
    <container name="lootFloor" lootmax="3">
      <tag name="floor" />
      <category name="containers" />
      <category name="tools" />
      <point pos="2.0 3.4 2.0" range="1.10" height="1.80" />
    </container>
    <container name="lootGround" lootmax="2">
      <tag name="ground" />
      <category name="tools" />
      <point pos="4.0 -1.0 4.0" range="1.10" height="1.80" />
    </container>
  </group>
</prototype>"#;
        let pos_xml = r#"
<map>
  <group name="Land_House_1W01" pos="12000.0 20.0 3000.0" rpy="0.0 0.0 0.0" a="90.0" />
</map>"#;
        let terrain = TerrainHeightfield::from_heights(64, 64, 256.0, vec![20.0; 64 * 64]).unwrap();
        let protos = parse_mapgroupproto_xml(proto_xml);
        let instances = parse_mapgrouppos_xml(pos_xml);
        let specs = vec![
            LootTypeSpec {
                name: "LargeTent".to_owned(),
                nominal: 4,
                min: 2,
                lifetime: 600,
                restock: 0,
                quantmin: -1,
                quantmax: -1,
                cost: 100,
                flags: LootFlags::default(),
                category: Some("containers".to_owned()),
                usages: vec!["Town".to_owned()],
                values: vec!["Tier1".to_owned()],
            },
            LootTypeSpec {
                name: "Barrel_Blue".to_owned(),
                nominal: 4,
                min: 2,
                lifetime: 600,
                restock: 0,
                quantmin: -1,
                quantmax: -1,
                cost: 100,
                flags: LootFlags::default(),
                category: Some("tools".to_owned()),
                usages: vec!["Town".to_owned()],
                values: vec!["Tier1".to_owned()],
            },
            LootTypeSpec {
                name: "Pliers".to_owned(),
                nominal: 4,
                min: 2,
                lifetime: 600,
                restock: 0,
                quantmin: -1,
                quantmax: -1,
                cost: 100,
                flags: LootFlags::default(),
                category: Some("tools".to_owned()),
                usages: vec!["Town".to_owned()],
                values: vec!["Tier1".to_owned()],
            },
        ];

        let mut spawner =
            CeLootSpawner::build(&protos, &instances, &specs, Some(&terrain), 64, 7);
        let mut rt = WorldReplicationRuntime::new(7, 200.0).unwrap();
        let spawned = spawner.spawn_initial(&mut rt, 100);
        assert_eq!(spawned, 3);

        for obj in rt.registry().iter_active() {
            if matches!(obj.shape.as_str(), "LargeTent" | "Barrel_Blue") {
                // Must never spawn at the small shelf point (y = 18.8)
                assert!(
                    (obj.position[1] - 18.8).abs() > 0.2,
                    "oversized {} spawned on small shelf at y={}",
                    obj.shape,
                    obj.position[1]
                );
            }
            if (obj.position[0] - 11999.0).abs() < 0.01 && (obj.position[2] - 3001.0).abs() < 0.01 {
                // Interior shelf point at local_y = -1.2 (within 2.0m of terrain 20.0) preserved at 18.8!
                assert!((obj.position[1] - 18.8).abs() < 1e-4, "y={}", obj.position[1]);
                assert_eq!(obj.shape, "Pliers");
            }
            if (obj.position[0] - 11996.0).abs() < 0.01 && (obj.position[2] - 3004.0).abs() < 0.01 {
                // Exterior ground point sunken 1.0m below terrain snaps to 20.05
                assert!((obj.position[1] - 20.05).abs() < 1e-4, "y={}", obj.position[1]);
            }
        }
    }

    #[test]
    fn spawn_initial_balances_loot_across_regions_under_cap() {
        let proto_xml = r#"
<prototype>
  <group name="Land_House_1W01" lootmax="4">
    <usage name="Town" />
    <container name="lootFloor" lootmax="4">
      <category name="food" />
      <point pos="0.0 0.5 0.0" range="0.6" height="1.2" />
    </container>
  </group>
</prototype>"#;
        let mut pos_xml = String::from("<map>\n");
        // 40 buildings in MegaCity (x ~ 2100..2490, single 1km cell) and 4 in Village (x ~ 12300..12330)
        for i in 0..40 {
            pos_xml.push_str(&format!(
                "  <group name=\"Land_House_1W01\" pos=\"{}.0 10.0 2100.0\" rpy=\"0 0 0\" a=\"90\" />\n",
                2100 + i * 10
            ));
        }
        for i in 0..4 {
            pos_xml.push_str(&format!(
                "  <group name=\"Land_House_1W01\" pos=\"{}.0 10.0 12300.0\" rpy=\"0 0 0\" a=\"90\" />\n",
                12300 + i * 10
            ));
        }
        pos_xml.push_str("</map>");

        let protos = parse_mapgroupproto_xml(proto_xml);
        let instances = parse_mapgrouppos_xml(&pos_xml);
        let specs = vec![LootTypeSpec {
            name: "Apple".to_owned(),
            nominal: 100,
            min: 10,
            lifetime: 600,
            restock: 0,
            quantmin: -1,
            quantmax: -1,
            cost: 100,
            flags: LootFlags::default(),
            category: Some("food".to_owned()),
            usages: vec!["Town".to_owned()],
            values: vec![],
        }];

        // With global cap = 6 across 2 distinct 1km regions, each region gets ~3 items!
        let mut spawner = CeLootSpawner::build(&protos, &instances, &specs, None, 6, 99);
        let mut rt = WorldReplicationRuntime::new(7, 200.0).unwrap();
        assert_eq!(spawner.spawn_initial(&mut rt, 100), 6);
        let mega_cnt = rt
            .registry()
            .iter_active()
            .filter(|o| o.position[0] < 5000.0)
            .count();
        let village_cnt = rt
            .registry()
            .iter_active()
            .filter(|o| o.position[0] > 10000.0)
            .count();
        assert_eq!(mega_cnt, 3);
        assert_eq!(village_cnt, 3);
    }

    #[test]
    fn register_restored_items_prevents_double_spawn_and_respects_nominal() {
        let proto_xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<prototype>
  <group name="Land_House_1W01" lootmax="4">
    <usage name="Town" />
    <container name="lootFloor" lootmax="4">
      <category name="food" />
      <point pos="0.0 0.5 0.0" range="0.6" height="1.2" />
      <point pos="4.0 0.5 0.0" range="0.6" height="1.2" />
    </container>
  </group>
</prototype>"#;
        let pos_xml = r#"<map>
  <group name="Land_House_1W01" pos="2000.0 10.0 2000.0" rpy="0 0 0" a="0" />
</map>"#;
        let protos = parse_mapgroupproto_xml(proto_xml);
        let instances = parse_mapgrouppos_xml(pos_xml);
        let specs = vec![LootTypeSpec {
            name: "Apple".to_owned(),
            nominal: 1,
            min: 1,
            lifetime: 600,
            restock: 0,
            quantmin: -1,
            quantmax: -1,
            cost: 100,
            flags: LootFlags::default(),
            category: Some("food".to_owned()),
            usages: vec!["Town".to_owned()],
            values: vec![],
        }];

        let mut spawner = CeLootSpawner::build(&protos, &instances, &specs, None, 10, 42);
        assert_eq!(spawner.point_count(), 2);
        let mut rt = WorldReplicationRuntime::new(7, 200.0).unwrap();
        let restored_nid = rt
            .spawn_world_object(
                NetworkObjectSpec {
                    kind: EntityKind::Item,
                    shape: "Apple".to_owned(),
                    position: [2000.0, 10.5, 2000.0],
                    orientation: [1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0],
                    scale: 1.0,
                    parent_net_id: None,
                    local: false,
                    initial_flags: 0,
                },
                10,
            )
            .unwrap();
        let reg = spawner.register_restored_items(&[(
            "Apple".to_owned(),
            [2000.2, 10.5, 2000.0],
            restored_nid,
        )]);
        assert_eq!(reg, 1);
        // Nominal=1 is already satisfied and point 0 is occupied, so spawn_initial must spawn 0 items.
        assert_eq!(spawner.spawn_initial(&mut rt, 100), 0);
        assert_eq!(rt.registry().iter_active().count(), 1);
    }

    #[test]
    fn restock_tick_with_players_enforces_safe_radius_and_restock_delay() {
        let proto_xml = r#"<prototype>
  <group name="Land_House_1W01" lootmax="4">
    <usage name="Town" />
    <container name="lootFloor" lootmax="4">
      <category name="food" />
      <point pos="0.0 0.5 0.0" range="1.0" height="2.0" />
    </container>
  </group>
</prototype>"#;
        let pos_xml = r#"<map>
  <group name="Land_House_1W01" pos="2000.0 10.0 2000.0" rpy="0 0 0" a="0" />
</map>"#;
        let protos = parse_mapgroupproto_xml(proto_xml);
        let instances = parse_mapgrouppos_xml(pos_xml);
        let specs = vec![LootTypeSpec {
            name: "Apple".to_owned(),
            nominal: 1,
            min: 1,
            lifetime: 600,
            restock: 120,
            quantmin: -1,
            quantmax: -1,
            cost: 100,
            flags: LootFlags::default(),
            category: Some("food".to_owned()),
            usages: vec!["Town".to_owned()],
            values: vec![],
        }];

        let mut spawner = CeLootSpawner::build(&protos, &instances, &specs, None, 10, 7);
        let mut rt = WorldReplicationRuntime::new(7, 200.0).unwrap();
        // Player standing right at [2000, 10, 2000] within 35m blocks initial restock.
        assert_eq!(
            spawner.restock_tick_with_players(&mut rt, &[[2000.0, 10.0, 2000.0]], 35.0, 1_000),
            (0, 0)
        );
        // Once player moves away, restock spawns Apple and sets last_restock_ms.
        assert_eq!(
            spawner.restock_tick_with_players(&mut rt, &[[2200.0, 10.0, 2200.0]], 35.0, 2_000),
            (0, 1)
        );
        // Remove the item and try restocking before 120s cooldown -> blocked by restock timer.
        let apple_nid = rt.registry().iter_active().next().unwrap().net_id;
        let _ = rt.despawn_world_object(apple_nid);
        assert_eq!(
            spawner.restock_tick_with_players(&mut rt, &[], 35.0, 50_000),
            (0, 0)
        );
        // After 120s cooldown passes -> restocks again.
        assert_eq!(
            spawner.restock_tick_with_players(&mut rt, &[], 35.0, 130_000),
            (0, 1)
        );
    }

    #[test]
    fn excludes_event_driven_pile_of_wooden_planks_from_building_loot() {
        let spec = LootTypeSpec {
            name: "PileOfWoodenPlanks".to_owned(),
            nominal: 40,
            min: 20,
            lifetime: 28800,
            restock: 0,
            quantmin: -1,
            quantmax: -1,
            cost: 100,
            flags: LootFlags::default(),
            category: Some("tools".to_owned()),
            usages: vec!["Industrial".to_owned()],
            values: vec![],
        };
        assert!(!is_spawnable_ground_loot_spec(&spec));
    }

    #[test]
    fn loot_orientation_matrix_applies_rotation_flags_and_preserves_right_handed_det() {
        let mat3_det = |m: [f32; 9]| -> f32 {
            m[0] * (m[4] * m[8] - m[5] * m[7])
                - m[1] * (m[3] * m[8] - m[5] * m[6])
                + m[2] * (m[3] * m[7] - m[4] * m[6])
        };
        let upright = loot_orientation_matrix(0.75, 0, 0);
        assert!((upright[4] - 1.0).abs() < 1e-6);
        assert!((mat3_det(upright) - 1.0).abs() < 1e-5);

        // FishingRod rotationFlags = 17 (RF_FRONT=1 | RF_BACK=16) must lay flat (Row 1 Y == 0).
        for seed in 0..6 {
            let m = loot_orientation_matrix(1.1, 17, seed);
            assert!(m[4].abs() < 1e-6, "FishingRod upright Y must be 0, got {}", m[4]);
            assert!((mat3_det(m) - 1.0).abs() < 1e-5, "det must remain +1");
        }

        // Verify all 6 single-face flags preserve det == +1 and horizontal flags lay flat (Row 1 Y == 0).
        for bit in [1u32, 2, 4, 8, 16, 32, 64] {
            let m = loot_orientation_matrix(0.42, bit, 3);
            assert!((mat3_det(m) - 1.0).abs() < 1e-5, "bit {bit} det != +1");
            if matches!(bit, 1 | 4 | 8 | 16) {
                assert!(m[4].abs() < 1e-6, "bit {bit} upright Y must be 0, got {}", m[4]);
            }
        }
    }

    #[test]
    fn retail_lootdispatch_bottles_and_nbc_spawn_on_floor_not_shelves() {
        let proto_xml = r#"<prototype>
  <group name="Land_Garage" lootmax="6">
    <usage name="Industrial" />
    <usage name="Town" />
    <usage name="Military" />
    <container name="lootFloor" lootmax="6">
      <category name="tools" />
      <category name="food" />
      <category name="clothes" />
      <point pos="0.0 0.0 0.0" range="1.2" height="2.2" />
      <point pos="1.5 0.0 0.0" range="1.2" height="2.2" />
      <point pos="3.0 0.0 0.0" range="1.2" height="2.2" />
      <point pos="4.5 0.0 0.0" range="1.2" height="2.2" />
    </container>
    <container name="lootShelf" lootmax="2">
      <category name="tools" />
      <point pos="0.0 1.2 0.0" range="0.3" height="0.5" />
    </container>
  </group>
</prototype>"#;
        let pos_xml = r#"<map>
  <group name="Land_Garage" pos="2000.0 10.0 2000.0" rpy="0 0 0" a="0" />
</map>"#;
        let protos = parse_mapgroupproto_xml(proto_xml);
        let instances = parse_mapgrouppos_xml(pos_xml);
        let mk = |name: &str, nominal: u32, cat: Option<&str>, usages: Vec<&str>| LootTypeSpec {
            name: name.to_owned(),
            nominal,
            min: 1,
            lifetime: 600,
            restock: 0,
            quantmin: -1,
            quantmax: -1,
            cost: 100,
            flags: LootFlags::default(),
            category: cat.map(str::to_owned),
            usages: usages.into_iter().map(str::to_owned).collect(),
            values: vec![],
        };
        let specs = vec![
            mk("CivSedanDoors_Driver_BlackRust", 1, Some("lootdispatch"), vec!["Industrial"]),
            mk("WaterBottle", 1, None, vec![]),
            mk("GlassBottle", 1, None, vec![]),
            mk("NBCPack_Grey", 1, None, vec!["Military"]),
            mk("OffroadHatchback", 1, Some("lootdispatch"), vec!["Industrial"]),
        ];
        let mut spawner = CeLootSpawner::build(&protos, &instances, &specs, None, 20, 99);
        let mut rt = WorldReplicationRuntime::new(99, 200.0).unwrap();
        let spawned = spawner.spawn_initial(&mut rt, 1000);
        assert_eq!(spawned, 4, "all 4 valid retail specs must spawn, excluding OffroadHatchback hull");
        let names: Vec<String> = rt.registry().iter_active().map(|o| o.shape.clone()).collect();
        assert!(names.contains(&"CivSedanDoors_Driver_BlackRust".to_owned()));
        assert!(names.contains(&"WaterBottle".to_owned()));
        assert!(names.contains(&"GlassBottle".to_owned()));
        assert!(names.contains(&"NBCPack_Grey".to_owned()));
        assert!(!names.contains(&"OffroadHatchback".to_owned()));
        // CivSedanDoors must not spawn on small shelf (height 0.5m).
        let door = rt
            .registry()
            .iter_active()
            .find(|o| o.shape == "CivSedanDoors_Driver_BlackRust")
            .unwrap();
        assert!((door.position[1] - 10.0).abs() < 0.05);
    }
}
