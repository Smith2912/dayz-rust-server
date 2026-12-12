//! Bounded ODOL geometry reader. Variable-size material and section records
//! differ by version, so validate both array boundaries before accepting a LOD.
use super::*;
use crate::static_mesh::{Part, Triangle, bounds};
use std::collections::BTreeMap;

fn word(data: &[u8], i: usize) -> Option<usize> {
    Some(u32::from_le_bytes(data.get(i..i + 4)?.try_into().ok()?) as usize)
}

fn point(data: &[u8]) -> Option<Point> {
    let mut p = [0.; 3];
    for (i, v) in p.iter_mut().enumerate() {
        *v = f32::from_bits(word(data, i * 4)? as u32);
        if !v.is_finite() || v.abs() > 2048. {
            return None;
        }
    }
    Some(p)
}

fn faces(seg: &[u8]) -> Option<(Vec<Vec<u16>>, usize)> {
    // Face count, byte span, reserved short, packed tri/quad index records.
    let mut budget = seg.len() * 2;
    for offset in 0..seg.len().saturating_sub(16) {
        if !matches!(seg[offset + 10], 3 | 4) || seg[offset + 8..offset + 10] != [0, 0] {
            continue;
        }
        let count = word(seg, offset)?;
        if !(1..=65_536).contains(&count) {
            continue;
        }
        let size = word(seg, offset + 4)?;
        if size < count * 7 || size > count * 10 + 10 || offset + 10 + count * 7 > seg.len() {
            continue;
        }
        let mut pos = offset + 10;
        let mut out = Vec::new();
        for _ in 0..count {
            budget = budget.checked_sub(1)?;
            let Some(&n @ (3 | 4)) = seg.get(pos) else {
                break;
            };
            pos += 1;
            let end = pos + 2 * n as usize;
            let Some(indices) = seg.get(pos..end) else {
                break;
            };
            out.push(
                indices
                    .chunks_exact(2)
                    .map(|b| u16::from_le_bytes([b[0], b[1]]))
                    .collect(),
            );
            pos = end;
        }
        let packed = pos - offset - 10;
        if out.len() == count && [packed, packed + count, packed + 2, packed + 10].contains(&size) {
            return Some((out, pos));
        }
    }
    None
}

fn vertices(seg: &[u8], start: usize, needed: usize) -> Option<Vec<Point>> {
    // First UV set with a shared or per-vertex value, total UV set count,
    // then the XYZ array. Geometry LODs use one set. Large arrays use LZO.
    let mut budget = 16 << 20;
    for offset in start..seg.len().saturating_sub(13) {
        let count = word(seg, offset)?;
        if !(needed..=65536).contains(&count) || seg[offset + 4] > 1 {
            continue;
        }
        let size = if seg[offset + 4] == 1 { 4 } else { 4 * count };
        if size < 1024 && word(seg, offset + 5 + size) != Some(1) {
            continue;
        }
        if size >= 1024 && !matches!(seg.get(offset + 5), Some(0..=15 | 18..=255)) {
            continue;
        }
        if budget < size {
            return None;
        }
        budget -= size;
        let mut pos = offset + 5;
        if crate::wrp32::read_array(seg, &mut pos, size).is_none()
            || word(seg, pos) != Some(1)
            || word(seg, pos + 4) != Some(count)
        {
            continue;
        }
        pos += 8;
        let Some(raw) = crate::wrp32::read_array(seg, &mut pos, 12 * count) else {
            continue;
        };
        if let Some(points) = raw.chunks_exact(12).map(point).collect() {
            return Some(points);
        }
    }
    None
}

fn decode_lod(
    seg: &[u8],
    doors: &[(String, String)],
) -> Option<BTreeMap<Option<usize>, Vec<Triangle>>> {
    let (polys, start) = faces(seg)?;
    let needed = usize::from(*polys.iter().flatten().max()?) + 1;
    if needed < 3 {
        return None;
    }
    let points = vertices(seg, start, needed)?;
    let selections = Selections::read(&seg[start..], doors);
    let mut owners = vec![None; polys.len()];
    for (idx, (faces, verts)) in selections.doors.iter().enumerate() {
        for &f in faces {
            *owners.get_mut(f as usize)? = Some(idx);
        }
        if !verts.is_empty() {
            for (i, poly) in polys.iter().enumerate() {
                if owners[i].is_none() && poly.iter().all(|v| verts.contains(v)) {
                    owners[i] = Some(idx)
                }
            }
        }
    }
    let mut parts = BTreeMap::<_, Vec<_>>::new();
    for (poly, owner) in polys.iter().zip(owners) {
        let p = |i: usize| points[poly[i] as usize];
        let tris = parts.entry(owner).or_default();
        tris.push([p(0), p(1), p(2)]);
        if poly.len() == 4 {
            tris.push([p(0), p(2), p(3)])
        }
    }
    Some(parts)
}

fn proxies(seg: &[u8]) -> Option<Vec<(String, [f32; 9], Point)>> {
    let n = word(seg, 0)?;
    if n > 1024 {
        return None;
    }
    let mut out = Vec::new();
    let mut pos = 4;
    for _ in 0..n {
        let data = seg.get(pos..)?;
        let end = data.iter().take(261).position(|b| *b == 0)?;
        let mut name = std::str::from_utf8(&data[..end])
            .ok()?
            .replace('/', "\\")
            .trim_start_matches('\\')
            .to_ascii_lowercase();
        if !name.ends_with(".p3d") {
            name.push_str(".p3d")
        }
        let matrix = data.get(end + 1..end + 49)?;
        let mut m = [0.; 9];
        for (row, bytes) in m.chunks_exact_mut(3).zip(matrix.chunks_exact(12)) {
            row.copy_from_slice(&point(bytes)?);
        }
        out.push((name, m, point(&matrix[36..])?));
        pos += end + 1 + 48 + 16;
    }
    Some(out)
}

fn collect(
    bytes: &[u8],
    doors: &[(String, String)],
    index: &HashMap<String, PboMemberLoc>,
    depth: usize,
    budget: &mut usize,
) -> BTreeMap<Option<usize>, Vec<Triangle>> {
    let mut result = BTreeMap::new();
    // Prefer Geometry on ties. A LOD that does not distinguish movable
    // panels would keep the opening blocked after a successful interaction.
    let mut mapped = 0;
    for res in [1e13, VIEW_GEOMETRY_RES, 7e15] {
        let Some((a, b)) = lod_range(bytes, res) else {
            continue;
        };
        let seg = &bytes[a..b];
        if seg.len() > 16 << 20 {
            continue;
        }
        let mut candidate = decode_lod(seg, doors).unwrap_or_default();
        let coverage = candidate.keys().flatten().count();
        if !result.is_empty() && coverage <= mapped {
            continue;
        }
        if depth < 4
            && let Some(children) = proxies(seg)
        {
            for (name, m, offset) in children {
                let Some(loc) = index.get(&name) else {
                    continue;
                };
                if loc.size == 0 || loc.size as usize > *budget {
                    continue;
                }
                *budget -= loc.size as usize;
                let Ok(child) = read_span(&loc.pbo_path, loc.offset, loc.size) else {
                    continue;
                };
                for (door, tris) in collect(&child, &[], index, depth + 1, budget) {
                    candidate.entry(door).or_default().extend(
                        tris.into_iter()
                            .map(|tri| tri.map(|p| transform(m, offset, p))),
                    );
                }
            }
        }
        if !candidate.is_empty() {
            result = candidate;
            mapped = coverage;
            if mapped == doors.len() {
                break;
            }
        }
    }
    result
}

pub(super) struct Geometry {
    pub parts: Arc<[Part]>,
    pub bounds: (Point, Point),
    pub anchors: Vec<(usize, Vec<Point>)>,
}

pub(super) fn load(
    bytes: &[u8],
    cfg: &CfgVehicleDoors,
    index: &HashMap<String, PboMemberLoc>,
) -> Option<Geometry> {
    let mut budget = 64 << 20;
    let parts: Vec<_> = collect(bytes, &cfg.doors, index, 0, &mut budget)
        .into_iter()
        .filter_map(|(d, tris)| Part::new(d, tris))
        .collect();
    if parts.is_empty() {
        return None;
    }
    let extents = bounds(
        parts
            .iter()
            .flat_map(|part| part.triangles.iter().flatten().copied()),
    );
    let anchors = parts
        .iter()
        .filter_map(|part| {
            let d = part.door?;
            let (lo, hi) = bounds(part.triangles.iter().flatten().copied());
            let mut center: Point = std::array::from_fn(|i| (lo[i] + hi[i]) * 0.5);
            center[1] = center[1].min(lo[1] + 1.);
            let mut points = vec![center];
            let axis = if hi[0] - lo[0] > hi[2] - lo[2] { 0 } else { 2 };
            let width = hi[axis] - lo[axis];
            if width > 2. {
                // Follow the actual leaf direction, including diagonal panels.
                let vertices = part.triangles.iter().flatten();
                let a = vertices
                    .clone()
                    .min_by(|a, b| a[axis].total_cmp(&b[axis]))?;
                let b = vertices.max_by(|a, b| a[axis].total_cmp(&b[axis]))?;
                let n = ((b[0] - a[0]).hypot(b[2] - a[2]).ceil() as usize).min(64);
                for i in 0..n {
                    let t = (i as f32 + 0.5) / n as f32;
                    points.push([
                        a[0] + t * (b[0] - a[0]),
                        center[1],
                        a[2] + t * (b[2] - a[2]),
                    ]);
                }
            }
            Some((d, points))
        })
        .collect();
    Some(Geometry {
        parts: parts.into(),
        bounds: extents,
        anchors,
    })
}
