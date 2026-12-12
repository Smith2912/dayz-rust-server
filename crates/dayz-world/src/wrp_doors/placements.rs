//! Supplement classified objects (which lack a basis) with WRP32 transforms.
//! Only trust a model table ending at the classified table, and require
//! corroboration by model and position before adding unclassified placements.
use super::*;
use crate::static_mesh::dot;
use crate::wrp32_record::read_raw_v32;

fn model_table(prefix: &[u8]) -> Option<Vec<String>> {
    let mut paths = Vec::new();
    let mut end = prefix.len();
    while end >= 10 && paths.len() < 100_000 {
        if !prefix[end - 5..end].eq_ignore_ascii_case(b".p3d\0") {
            return None;
        }
        let start = (end.saturating_sub(261)..end - 1)
            .rev()
            .find(|&i| prefix[i] == 0)?
            + 1;
        let path = std::str::from_utf8(&prefix[start..end - 1]).ok()?;
        paths.push(
            path.replace('/', "\\")
                .trim_start_matches('\\')
                .to_ascii_lowercase(),
        );
        if start >= 4 && prefix[start - 4..start] == (paths.len() as u32).to_le_bytes() {
            paths.reverse();
            return Some(paths);
        }
        end = start;
    }
    None
}

struct Placement {
    model: usize,
    basis: [f32; 9],
    position: Point,
}

fn placement(data: &[u8], pos: &mut usize, count: usize) -> Option<Placement> {
    let mut next = *pos;
    let raw = read_raw_v32(data, &mut next, data.len()).ok()?;
    let model = raw.second_word as usize;
    if model >= count {
        return None;
    }
    let mut values = [0.; 12];
    for (v, b) in values.iter_mut().zip(raw.matrix_bytes.chunks_exact(4)) {
        *v = f32::from_le_bytes(b.try_into().ok()?);
        if !v.is_finite() {
            return None;
        }
    }
    let position: Point = values[9..].try_into().ok()?;
    if position[0].abs() > 50000. || position[2].abs() > 50000. || position[1].abs() > 10000. {
        return None;
    }
    let mut axes = [[0.; 3]; 3];
    for (axis, cols) in axes.iter_mut().zip(values.chunks_exact(3)) {
        axis.copy_from_slice(cols);
    }
    // Vegetation frequently uses a uniform per-instance scale.
    let scale_sq = dot(axes[0], axes[0]);
    if !(0.01..=100.).contains(&scale_sq)
        || axes
            .iter()
            .any(|&v| (dot(v, v) - scale_sq).abs() > scale_sq * 0.005)
        || [(0, 1), (1, 2), (0, 2)]
            .into_iter()
            .any(|(a, b)| dot(axes[a], axes[b]).abs() > scale_sq * 0.005)
    {
        return None;
    }
    *pos = next;
    Some(Placement {
        model,
        basis: values[..9].try_into().ok()?,
        position,
    })
}

fn key(p: Point) -> [i32; 3] {
    p.map(|x| (x * 100.).round() as i32)
}

pub(super) fn supplement(
    path: &Path,
    member: &PboMember,
    buf: &[u8],
    table: usize,
    start: usize,
    out: &mut Vec<WrpClassifiedRecord>,
) -> io::Result<()> {
    if !buf.starts_with(b"OPRW\x20\0\0\0") {
        return Ok(());
    }
    let Some(paths) = model_table(&buf[..table]) else {
        return Ok(());
    };
    let known: HashMap<_, _> = out
        .iter()
        .enumerate()
        .map(|(i, r)| (key(r.position), i))
        .collect();
    let mut pending = Vec::new();
    let mut matched = false;
    let mut file = BufReader::new(File::open(path)?);
    file.seek(SeekFrom::Start(member.offset + start as u64))?;
    let mut left = member.data_size as usize - start;
    let mut block = Vec::new();
    let mut run = Vec::new();
    let mut continuous = false;
    while left > 0 {
        let n = left.min(4 << 20);
        let tail = block.len();
        block.resize(tail + n, 0);
        file.read_exact(&mut block[tail..])?;
        left -= n;
        let mut pos = 0;
        while pos + if left > 0 { 64 } else { 56 } <= block.len() {
            // Cheap rejection before interpreting variable-width records.
            if block[pos + 7] != 0 || block[pos + 6] > 1 {
                pos += 1;
                run.clear();
                continuous = false;
                continue;
            }
            let Some(p) = placement(&block, &mut pos, paths.len()) else {
                pos += 1;
                run.clear();
                continuous = false;
                continue;
            };
            run.push(p);
            if !continuous && run.len() < 3 {
                continue;
            }
            continuous = true;
            for p in run.drain(..) {
                let path = &paths[p.model];
                if let Some(&idx) = known.get(&key(p.position)) {
                    if out[idx].p3d_lower == *path {
                        out[idx].basis = Some(p.basis);
                        matched = true;
                    }
                } else if crate::traversal::Feature::classify(path).is_some()
                    || path.contains("structures")
                    || path.contains("buildings")
                {
                    if pending.len() >= 2_000_000 {
                        // Keep the classified objects on unexpectedly large maps.
                        return Ok(());
                    }
                    pending.push(p);
                }
            }
        }
        block.drain(..pos);
    }
    if matched {
        for p in pending {
            // A local, non-networked id. These colliders never spawn entities.
            out.push(WrpClassifiedRecord {
                class_lower: String::new(),
                p3d_lower: paths[p.model].clone(),
                position: p.position,
                object_id: 0x4000_0000_0000_0000 | out.len() as u64,
                basis: Some(p.basis),
            });
        }
    }
    Ok(())
}
