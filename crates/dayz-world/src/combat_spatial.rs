//! Zero-alloc 2D DDA `SpatialGrid` raycasting & melee sector cone queries for ballistic/melee combat.

use crate::bubble::SpatialGrid;
use crate::entity::{EntityKind, EntityRegistry};
use crate::net_id::NetId;
use crate::terrain::TerrainHeightfield;
use crate::wrp_doors::StaticBuildingColliderIndex;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HitColliderKind {
    PlayerCapsule,
    CreatureCapsule,
    VehicleSphere,
    WorldBox,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CombatHitZone {
    Head,
    Torso,
    Legs,
}

#[derive(Debug, Clone, PartialEq)]
pub struct RayHit {
    pub net_id: NetId,
    pub object_id: u64,
    pub kind: EntityKind,
    pub collider: HitColliderKind,
    pub hit_zone: CombatHitZone,
    pub distance: f32,
    pub point: [f32; 3],
    pub normal: [f32; 3],
}

#[derive(Debug, Clone, PartialEq)]
pub struct MeleeHit {
    pub net_id: NetId,
    pub object_id: u64,
    pub kind: EntityKind,
    pub hit_zone: CombatHitZone,
    pub distance: f32,
    pub point: [f32; 3],
}

#[inline]
fn collider_for_kind(kind: EntityKind) -> (HitColliderKind, f32, f32) {
    match kind {
        EntityKind::DayZPlayer => (HitColliderKind::PlayerCapsule, 0.42, 1.8),
        EntityKind::DayZCreature => (HitColliderKind::CreatureCapsule, 0.45, 1.7),
        EntityKind::Vehicle => (HitColliderKind::VehicleSphere, 2.2, 2.2),
        EntityKind::Building => (HitColliderKind::WorldBox, 2.5, 4.0),
        EntityKind::StaticObject => (HitColliderKind::WorldBox, 1.2, 2.0),
        EntityKind::Item => (HitColliderKind::WorldBox, 0.35, 0.35),
    }
}

#[inline]
fn hit_zone_from_height(hit_y: f32, base_y: f32, height: f32) -> CombatHitZone {
    let frac = ((hit_y - base_y) / height.max(0.1)).clamp(0.0, 1.0);
    if frac >= 0.78 {
        CombatHitZone::Head
    } else if frac >= 0.35 {
        CombatHitZone::Torso
    } else {
        CombatHitZone::Legs
    }
}

#[inline]
fn intersect_ray_sphere(
    origin: [f32; 3],
    dir: [f32; 3],
    max_dist: f32,
    center: [f32; 3],
    radius: f32,
) -> Option<(f32, [f32; 3])> {
    let ox = origin[0] - center[0];
    let oy = origin[1] - center[1];
    let oz = origin[2] - center[2];
    let b = ox * dir[0] + oy * dir[1] + oz * dir[2];
    let c = ox * ox + oy * oy + oz * oz - radius * radius;
    if c <= 0.0 {
        let len = (ox * ox + oy * oy + oz * oz).sqrt();
        let normal = if len > 1e-6 {
            [ox / len, oy / len, oz / len]
        } else {
            [-dir[0], -dir[1], -dir[2]]
        };
        return Some((0.0, normal));
    }
    if b > 0.0 {
        return None;
    }
    let disc = b * b - c;
    if disc < 0.0 {
        return None;
    }
    let t = -b - disc.sqrt();
    if t < 0.0 || t > max_dist {
        return None;
    }
    let hx = origin[0] + dir[0] * t - center[0];
    let hy = origin[1] + dir[1] * t - center[1];
    let hz = origin[2] + dir[2] * t - center[2];
    let inv_r = 1.0 / radius.max(1e-6);
    Some((t, [hx * inv_r, hy * inv_r, hz * inv_r]))
}

#[inline]
fn intersect_ray_vertical_capsule(
    origin: [f32; 3],
    dir: [f32; 3],
    max_dist: f32,
    base_pos: [f32; 3],
    radius: f32,
    height: f32,
) -> Option<(f32, [f32; 3], [f32; 3])> {
    let min_cap_y = base_pos[1] + radius.min(height * 0.5);
    let max_cap_y = (base_pos[1] + height - radius).max(min_cap_y);

    let mut best: Option<(f32, [f32; 3])> = None;

    // 1. Finite vertical cylinder between cap centers.
    let ox = origin[0] - base_pos[0];
    let oz = origin[2] - base_pos[2];
    let a = dir[0] * dir[0] + dir[2] * dir[2];
    let b = ox * dir[0] + oz * dir[2];
    let c = ox * ox + oz * oz - radius * radius;
    if c <= 0.0 && origin[1] >= min_cap_y && origin[1] <= max_cap_y {
        let len_xz = (ox * ox + oz * oz).sqrt();
        let n = if len_xz > 1e-6 {
            [ox / len_xz, 0.0, oz / len_xz]
        } else {
            [-dir[0], -dir[1], -dir[2]]
        };
        best = Some((0.0, n));
    } else if a > 1e-10 {
        let disc = b * b - a * c;
        if disc >= 0.0 {
            let t = (-b - disc.sqrt()) / a;
            if t >= 0.0 && t <= max_dist {
                let hy = origin[1] + dir[1] * t;
                if hy >= min_cap_y && hy <= max_cap_y {
                    let nx = (origin[0] + dir[0] * t - base_pos[0]) / radius;
                    let nz = (origin[2] + dir[2] * t - base_pos[2]) / radius;
                    best = Some((t, [nx, 0.0, nz]));
                }
            }
        }
    }

    // 2. Bottom and top hemisphere caps.
    for cap_y in [min_cap_y, max_cap_y] {
        if let Some((t, n)) =
            intersect_ray_sphere(origin, dir, max_dist, [base_pos[0], cap_y, base_pos[2]], radius)
            && best.is_none_or(|(bt, _)| t < bt)
        {
            best = Some((t, n));
        }
    }

    let (t, normal) = best?;
    let point = [
        origin[0] + dir[0] * t,
        origin[1] + dir[1] * t,
        origin[2] + dir[2] * t,
    ];
    Some((t, point, normal))
}

#[allow(clippy::too_many_arguments)]
fn test_cell_candidates(
    grid: &SpatialGrid,
    registry: &EntityRegistry,
    cx: i32,
    cz: i32,
    origin: [f32; 3],
    dir: [f32; 3],
    max_distance: f32,
    ignore_net_id: Option<NetId>,
    out: &mut Vec<RayHit>,
) {
    for &net_id in grid.cell_entities(cx, cz) {
        if Some(net_id) == ignore_net_id {
            continue;
        }
        let Some(obj) = registry.get(net_id) else {
            continue;
        };
        if !obj.is_active() {
            continue;
        }
        let (collider, radius, height) = collider_for_kind(obj.kind);
        let hit = match collider {
            HitColliderKind::VehicleSphere => intersect_ray_sphere(
                origin,
                dir,
                max_distance,
                [obj.position[0], obj.position[1] + 1.0, obj.position[2]],
                radius,
            )
            .map(|(distance, normal)| {
                (
                    distance,
                    [
                        origin[0] + dir[0] * distance,
                        origin[1] + dir[1] * distance,
                        origin[2] + dir[2] * distance,
                    ],
                    normal,
                )
            }),
            _ => intersect_ray_vertical_capsule(
                origin,
                dir,
                max_distance,
                obj.position,
                radius,
                height,
            ),
        };
        if let Some((distance, point, normal)) = hit {
            out.push(RayHit {
                net_id,
                object_id: obj.object_id,
                kind: obj.kind,
                collider,
                hit_zone: hit_zone_from_height(point[1], obj.position[1], height),
                distance,
                point,
                normal,
            });
        }
    }
}

/// Zero-alloc 2D Amanatides-Woo DDA grid traversal + 3D ray-capsule/sphere hit detection over
/// `&SpatialGrid` and `&EntityRegistry`. Results are sorted by ascending `distance` and deduplicated.
pub fn raycast_spatial_grid_into(
    grid: &SpatialGrid,
    registry: &EntityRegistry,
    origin: [f32; 3],
    dir: [f32; 3],
    max_distance: f32,
    ignore_net_id: Option<NetId>,
    out: &mut Vec<RayHit>,
) {
    raycast_spatial_grid_inner(grid, registry, origin, dir, max_distance, ignore_net_id, false, out);
}

/// Terrain-aware variant of [`raycast_spatial_grid_into`] that truncates the ray at the first
/// `TerrainHeightfield` ridge intersection so targets behind hills cannot be hit.
#[allow(clippy::too_many_arguments)]
pub fn raycast_spatial_grid_with_terrain_into(
    grid: &SpatialGrid,
    registry: &EntityRegistry,
    terrain: Option<&TerrainHeightfield>,
    origin: [f32; 3],
    dir: [f32; 3],
    max_distance: f32,
    ignore_net_id: Option<NetId>,
    out: &mut Vec<RayHit>,
) {
    let mut eff_max = max_distance;
    if let Some(tf) = terrain
        && eff_max > 0.0
        && origin.iter().all(|v| v.is_finite())
        && dir.iter().all(|v| v.is_finite())
    {
        let len_sq = dir[0] * dir[0] + dir[1] * dir[1] + dir[2] * dir[2];
        if len_sq > 1e-8 {
            let inv_len = len_sq.sqrt().recip();
            let d = [dir[0] * inv_len, dir[1] * inv_len, dir[2] * inv_len];
            let steps = ((eff_max / 2.0).ceil() as usize).clamp(2, 512);
            for i in 1..=steps {
                let t = eff_max * ((i as f32) / (steps as f32));
                let sx = origin[0] + d[0] * t;
                let sy = origin[1] + d[1] * t;
                let sz = origin[2] + d[2] * t;
                if let Ok(th) = tf.height_at(sx, sz)
                    && th > sy + 0.1
                {
                    eff_max = t;
                    break;
                }
            }
        }
    }
    raycast_spatial_grid_inner(grid, registry, origin, dir, eff_max, ignore_net_id, false, out);
}

#[inline]
fn intersect_ray_aabb(
    origin: [f32; 3],
    dir: [f32; 3],
    max_dist: f32,
    min_b: [f32; 3],
    max_b: [f32; 3],
) -> bool {
    let mut t_min = 0.0f32;
    let mut t_max = max_dist;
    for i in 0..3 {
        if dir[i].abs() < 1e-8 {
            if origin[i] < min_b[i] || origin[i] > max_b[i] {
                return false;
            }
        } else {
            let inv = 1.0 / dir[i];
            let mut t0 = (min_b[i] - origin[i]) * inv;
            let mut t1 = (max_b[i] - origin[i]) * inv;
            if t0 > t1 {
                std::mem::swap(&mut t0, &mut t1);
            }
            t_min = t_min.max(t0);
            t_max = t_max.min(t1);
            if t_min > t_max {
                return false;
            }
        }
    }
    true
}

/// Walk 2D Amanatides-Woo DDA cells along `(origin, d)` up to `limit` (initialized to
/// `max_distance` and updatable in place by `on_cell`), invoking `on_cell` with a 3x3 start
/// neighborhood and advancing 3-cell fronts.
fn walk_dda_cells_with_border<F>(
    grid: &SpatialGrid,
    origin: [f32; 3],
    d: [f32; 3],
    max_distance: f32,
    mut on_cell: F,
) where
    F: FnMut(i32, i32, &mut f32),
{
    let cell_size = grid.cell_size();
    let Ok((mut cx, mut cz)) = grid.cell_for(origin[0], origin[2]) else {
        return;
    };
    let mut limit = max_distance;

    for dz in -1..=1 {
        for dx in -1..=1 {
            on_cell(cx.saturating_add(dx), cz.saturating_add(dz), &mut limit);
        }
    }

    let step_x: i32 = if d[0] > 1e-8 {
        1
    } else if d[0] < -1e-8 {
        -1
    } else {
        0
    };
    let step_z: i32 = if d[2] > 1e-8 {
        1
    } else if d[2] < -1e-8 {
        -1
    } else {
        0
    };

    let t_delta_x = if step_x != 0 {
        cell_size / d[0].abs()
    } else {
        f32::INFINITY
    };
    let t_delta_z = if step_z != 0 {
        cell_size / d[2].abs()
    } else {
        f32::INFINITY
    };

    let mut t_max_x = if step_x > 0 {
        (((cx as f32) + 1.0) * cell_size - origin[0]) / d[0]
    } else if step_x < 0 {
        ((cx as f32) * cell_size - origin[0]) / d[0]
    } else {
        f32::INFINITY
    };
    let mut t_max_z = if step_z > 0 {
        (((cz as f32) + 1.0) * cell_size - origin[2]) / d[2]
    } else if step_z < 0 {
        ((cz as f32) * cell_size - origin[2]) / d[2]
    } else {
        f32::INFINITY
    };

    let max_steps = ((max_distance / cell_size).ceil() as usize) * 3 + 4;
    for _ in 0..max_steps {
        let t_next = t_max_x.min(t_max_z);
        if t_next > limit + cell_size {
            break;
        }
        if t_max_x <= t_max_z {
            cx = cx.saturating_add(step_x);
            t_max_x += t_delta_x;
            for dz in -1..=1 {
                on_cell(cx.saturating_add(step_x), cz.saturating_add(dz), &mut limit);
            }
        } else {
            cz = cz.saturating_add(step_z);
            t_max_z += t_delta_z;
            for dx in -1..=1 {
                on_cell(cx.saturating_add(dx), cz.saturating_add(step_z), &mut limit);
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn raycast_spatial_grid_inner(
    grid: &SpatialGrid,
    registry: &EntityRegistry,
    origin: [f32; 3],
    dir: [f32; 3],
    max_distance: f32,
    ignore_net_id: Option<NetId>,
    closest_only: bool,
    out: &mut Vec<RayHit>,
) {
    out.clear();
    if !origin.iter().all(|v| v.is_finite())
        || !dir.iter().all(|v| v.is_finite())
        || !max_distance.is_finite()
        || max_distance <= 0.0
    {
        return;
    }
    let len_sq = dir[0] * dir[0] + dir[1] * dir[1] + dir[2] * dir[2];
    if len_sq < 1e-12 {
        return;
    }
    let inv_len = 1.0 / len_sq.sqrt();
    let d = [dir[0] * inv_len, dir[1] * inv_len, dir[2] * inv_len];

    let mut best_dist = f32::INFINITY;

    walk_dda_cells_with_border(
        grid,
        origin,
        d,
        max_distance,
        |cx, cz, limit| {
            let prev_len = out.len();
            test_cell_candidates(
                grid,
                registry,
                cx,
                cz,
                origin,
                d,
                *limit,
                ignore_net_id,
                out,
            );
            if closest_only && out.len() > prev_len {
                for h in &out[prev_len..] {
                    if h.distance < best_dist {
                        best_dist = h.distance;
                    }
                }
                *limit = (*limit).min(best_dist);
            }
        },
    );

    out.sort_unstable_by(|a, b| {
        a.net_id
            .cmp(&b.net_id)
            .then_with(|| a.distance.total_cmp(&b.distance))
    });
    out.dedup_by_key(|h| h.net_id);
    out.sort_unstable_by(|a, b| {
        a.distance
            .total_cmp(&b.distance)
            .then_with(|| a.net_id.cmp(&b.net_id))
    });
}

/// Zero-alloc line-of-sight check between `origin` and `target` combining terrain ridge
/// sampling (`~2m` steps up to `256`, blocked if terrain rises `> 0.6m` above ray Y),
/// `SpatialGrid` DDA traversal against active `Building` / `StaticObject` colliders,
/// and optional pre-baked static WRP building AABB colliders.
#[allow(clippy::too_many_arguments)]
pub fn has_line_of_sight(
    grid: &SpatialGrid,
    registry: &EntityRegistry,
    terrain: Option<&TerrainHeightfield>,
    origin: [f32; 3],
    target: [f32; 3],
    ignore_a: Option<NetId>,
    ignore_b: Option<NetId>,
    candidates_buf: &mut Vec<NetId>,
) -> bool {
    has_line_of_sight_with_static(
        grid,
        registry,
        terrain,
        None,
        origin,
        target,
        ignore_a,
        ignore_b,
        candidates_buf,
    )
}

/// Extended zero-alloc line-of-sight check including static WRP building AABB colliders.
#[allow(clippy::too_many_arguments)]
pub fn has_line_of_sight_with_static(
    grid: &SpatialGrid,
    registry: &EntityRegistry,
    terrain: Option<&TerrainHeightfield>,
    static_colliders: Option<&StaticBuildingColliderIndex>,
    origin: [f32; 3],
    target: [f32; 3],
    ignore_a: Option<NetId>,
    ignore_b: Option<NetId>,
    candidates_buf: &mut Vec<NetId>,
) -> bool {
    candidates_buf.clear();
    if !origin.iter().all(|v| v.is_finite()) || !target.iter().all(|v| v.is_finite()) {
        return false;
    }

    let dx = target[0] - origin[0];
    let dy = target[1] - origin[1];
    let dz = target[2] - origin[2];
    let dist_sq = dx * dx + dy * dy + dz * dz;
    if dist_sq < 1e-8 {
        if let Some(tf) = terrain
            && let Ok(th) = tf.height_at(origin[0], origin[2])
            && th > origin[1] + 0.6
        {
            return false;
        }
        return true;
    }

    let dist = dist_sq.sqrt();
    let d = [dx / dist, dy / dist, dz / dist];

    if let Some(tf) = terrain {
        let steps = ((dist / 2.0).ceil() as usize).clamp(2, 256);
        for i in 1..steps {
            let t = (i as f32) / (steps as f32);
            let sx = origin[0] + dx * t;
            let sy = origin[1] + dy * t;
            let sz = origin[2] + dz * t;
            if let Ok(th) = tf.height_at(sx, sz)
                && th > sy + 0.6
            {
                return false;
            }
        }
    }

    if static_colliders.is_some_and(|sc| sc.segment_intersects_static(origin, target)) {
        return false;
    }

    walk_dda_cells_with_border(
        grid,
        origin,
        d,
        dist,
        |cx, cz, _| {
            candidates_buf.extend_from_slice(grid.cell_entities(cx, cz));
        },
    );

    for &net_id in candidates_buf.iter() {
        if Some(net_id) == ignore_a || Some(net_id) == ignore_b {
            continue;
        }
        let Some(obj) = registry.get(net_id) else {
            continue;
        };
        if !obj.is_active()
            || !matches!(obj.kind, EntityKind::Building | EntityKind::StaticObject)
        {
            continue;
        }
        let (_, half_xz_base, height_base) = collider_for_kind(obj.kind);
        let scale = if obj.scale.is_finite() && obj.scale > 0.1 {
            obj.scale
        } else {
            1.0
        };
        let half_xz = half_xz_base * scale;
        let height = height_base * scale;
        let min_b = [
            obj.position[0] - half_xz,
            obj.position[1],
            obj.position[2] - half_xz,
        ];
        let max_b = [
            obj.position[0] + half_xz,
            obj.position[1] + height,
            obj.position[2] + half_xz,
        ];
        if intersect_ray_aabb(origin, d, dist, min_b, max_b) {
            return false;
        }
    }

    true
}

/// Convenience wrapper returning the closest active entity hit along `(origin, dir)` with early-out.
pub fn closest_ray_entity_hit(
    grid: &SpatialGrid,
    registry: &EntityRegistry,
    origin: [f32; 3],
    dir: [f32; 3],
    max_distance: f32,
    ignore_net_id: Option<NetId>,
    hits_scratch: &mut Vec<RayHit>,
) -> Option<RayHit> {
    raycast_spatial_grid_inner(
        grid,
        registry,
        origin,
        dir,
        max_distance,
        ignore_net_id,
        true,
        hits_scratch,
    );
    hits_scratch.first().cloned()
}

/// Zero-alloc melee cone query over `&SpatialGrid` + `&EntityRegistry` using reusable scratch buffers.
#[allow(clippy::too_many_arguments)]
pub fn query_melee_cone_into(
    grid: &SpatialGrid,
    registry: &EntityRegistry,
    origin: [f32; 3],
    forward: [f32; 3],
    max_range: f32,
    cos_half_angle: f32,
    ignore_net_id: Option<NetId>,
    candidates_scratch: &mut Vec<NetId>,
    out: &mut Vec<MeleeHit>,
) {
    out.clear();
    if !origin.iter().all(|v| v.is_finite())
        || !forward.iter().all(|v| v.is_finite())
        || !max_range.is_finite()
        || max_range <= 0.0
    {
        return;
    }
    let f_len_sq = forward[0] * forward[0] + forward[1] * forward[1] + forward[2] * forward[2];
    if f_len_sq < 1e-12 {
        return;
    }
    let f_inv = 1.0 / f_len_sq.sqrt();
    let fwd = [forward[0] * f_inv, forward[1] * f_inv, forward[2] * f_inv];

    if grid
        .query_candidates_into(origin, max_range + 2.5, candidates_scratch)
        .is_err()
    {
        return;
    }

    for &net_id in candidates_scratch.iter() {
        if Some(net_id) == ignore_net_id {
            continue;
        }
        let Some(obj) = registry.get(net_id) else {
            continue;
        };
        if !obj.is_active() {
            continue;
        }
        let (_, radius, height) = collider_for_kind(obj.kind);
        let target_center = [
            obj.position[0],
            origin[1].clamp(obj.position[1], obj.position[1] + height),
            obj.position[2],
        ];
        let dx = target_center[0] - origin[0];
        let dy = target_center[1] - origin[1];
        let dz = target_center[2] - origin[2];
        let dist = (dx * dx + dy * dy + dz * dz).sqrt();
        if dist > max_range + radius {
            continue;
        }
        let dot_ok = if dist < 0.5 {
            true
        } else {
            let inv = 1.0 / dist;
            (dx * fwd[0] + dy * fwd[1] + dz * fwd[2]) * inv >= cos_half_angle
        };
        if !dot_ok {
            continue;
        }
        out.push(MeleeHit {
            net_id,
            object_id: obj.object_id,
            kind: obj.kind,
            hit_zone: hit_zone_from_height(target_center[1], obj.position[1], height),
            distance: (dist - radius).max(0.0),
            point: target_center,
        });
    }

    out.sort_unstable_by(|a, b| {
        a.net_id
            .cmp(&b.net_id)
            .then_with(|| a.distance.total_cmp(&b.distance))
    });
    out.dedup_by_key(|h| h.net_id);
    out.sort_unstable_by(|a, b| {
        a.distance
            .total_cmp(&b.distance)
            .then_with(|| a.net_id.cmp(&b.net_id))
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::wrp_doors::StaticBuildingCollider;

    #[test]
    fn static_los_blocks_walls_and_bypasses_same_room_indoor_shots() {
        let grid = SpatialGrid::new(32.0).unwrap();
        let registry = EntityRegistry::new();
        let mut buf = Vec::new();
        let static_idx = StaticBuildingColliderIndex::from_colliders(vec![StaticBuildingCollider {
            building_oid: 0x8001_0000_0000_0099,
            min: [46.0, 9.0, 46.0],
            max: [54.0, 15.0, 54.0],
        }]);

        // Through exterior walls -> blocked.
        assert!(!has_line_of_sight_with_static(
            &grid,
            &registry,
            None,
            Some(&static_idx),
            [30.0, 11.0, 50.0],
            [70.0, 11.0, 50.0],
            None,
            None,
            &mut buf,
        ));

        // Both inside same building AABB -> allowed (same-room indoor bypass).
        assert!(has_line_of_sight_with_static(
            &grid,
            &registry,
            None,
            Some(&static_idx),
            [47.5, 11.0, 50.0],
            [52.5, 11.0, 50.0],
            None,
            None,
            &mut buf,
        ));

        // 2m terrain ridge test on a 10m span with a mound peaking at x=5.0m (step i=2/5 or i=3/5 misses at 4m? No: 10m with 2m -> steps=5 (2,4,6,8), wait: 12m with 2m -> steps=6 (2,4,6,8,10), 4m -> steps=3 (4,8)! A ridge at x=6.0m is caught at 2m!).
        let heights: Vec<f32> = (0..16)
            .flat_map(|_z| (0..16).map(|x| if x == 3 { 15.0 } else { 10.0 }))
            .collect();
        let tf = TerrainHeightfield::from_heights(16, 16, 2.0, heights).unwrap();
        // Grid spacing = 2m => x=6.0m has height 15.0m; origin=(0,11,10), target=(12,11,10).
        // With 4m stepping (steps=3: x=4,8) ridge at x=6 was missed; with 2m stepping (steps=6: x=2,4,6,8,10) x=6 is sampled and blocked!
        assert!(!has_line_of_sight_with_static(
            &grid,
            &registry,
            Some(&tf),
            None,
            [0.0, 11.0, 10.0],
            [12.0, 11.0, 10.0],
            None,
            None,
            &mut buf,
        ));

        // Terrain-aware raycast clamps behind the ridge at x=6.0m so a target at x=12.0m is occluded.
        let mut rt = crate::world_runtime::WorldReplicationRuntime::new(7, 200.0).unwrap();
        let target_nid = rt
            .spawn_world_object(
                crate::entity::NetworkObjectSpec {
                    kind: EntityKind::DayZPlayer,
                    shape: "SurvivorM_Mirek".to_owned(),
                    position: [12.0, 10.0, 10.0],
                    orientation: [1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0],
                    scale: 1.0,
                    parent_net_id: None,
                    local: false,
                    initial_flags: 0,
                },
                10,
            )
            .unwrap();
        let mut hits = Vec::new();
        raycast_spatial_grid_with_terrain_into(
            rt.spatial_grid(),
            rt.registry(),
            Some(&tf),
            [0.0, 11.0, 10.0],
            [1.0, 0.0, 0.0],
            20.0,
            None,
            &mut hits,
        );
        assert!(
            hits.iter().all(|h| h.net_id != target_nid),
            "target behind terrain ridge must not be hit"
        );
    }
}
