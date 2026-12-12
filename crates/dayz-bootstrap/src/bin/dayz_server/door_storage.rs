//! DR01 stores flags, DR02 adds open positions, DR03 also stores closed
//! blockers. A missing position means unknown, never the building origin.
use std::collections::HashMap;
type Point = [f32; 3];
type Positions = HashMap<(u64, usize), Point>;

pub(super) fn encode_static_door_dr03_payload(
    oid: u64,
    doors: &[bool],
    open: &Positions,
    closed: &Positions,
) -> Vec<u8> {
    assert!((1..=256).contains(&doors.len()));
    let mut out = Vec::with_capacity(16 + doors.len() * 15);
    out.extend_from_slice(b"DR03");
    out.extend_from_slice(&oid.to_le_bytes());
    out.extend_from_slice(&(doors.len() as u16).to_le_bytes());
    out.extend(doors.iter().copied().map(u8::from));
    let offset = out.len();
    out.extend_from_slice(&[0; 2]);
    let mut count = 0u16;
    for (i, &is_open) in doors.iter().enumerate() {
        let positions = if is_open { open } else { closed };
        if let Some(p) = positions.get(&(oid, i))
            && p.iter().all(|v| v.is_finite())
        {
            count += 1;
            out.extend_from_slice(&(i as u16).to_le_bytes());
            for v in p {
                out.extend_from_slice(&v.to_le_bytes());
            }
        }
    }
    out[offset..offset + 2].copy_from_slice(&count.to_le_bytes());
    out
}

#[cfg(test)]
pub(super) fn encode_static_door_dr02_payload(
    oid: u64,
    doors: &[bool],
    open: &Positions,
) -> Vec<u8> {
    let mut out = encode_static_door_dr03_payload(oid, doors, open, &Positions::new());
    out[..4].copy_from_slice(b"DR02");
    out
}
#[cfg(test)]
pub(super) fn encode_static_door_dr01_payload(oid: u64, doors: &[bool]) -> Vec<u8> {
    let mut out = encode_static_door_dr02_payload(oid, doors, &Positions::new());
    out[..4].copy_from_slice(b"DR01");
    out.truncate(14 + doors.len());
    out
}

pub(super) fn decode_static_door_payload(
    data: &[u8],
) -> Option<(u64, Vec<bool>, Vec<(usize, Point)>)> {
    let magic = data.get(..4)?;
    let oid = u64::from_le_bytes(data.get(4..12)?.try_into().ok()?);
    let n = u16::from_le_bytes(data.get(12..14)?.try_into().ok()?) as usize;
    if oid == 0 || !(1..=256).contains(&n) {
        return None;
    }
    let flags = data.get(14..14 + n)?;
    if flags.iter().any(|&v| v > 1) {
        return None;
    }
    let doors = flags.iter().map(|&v| v == 1).collect::<Vec<_>>();
    if magic == b"DR01" {
        return (data.len() == 14 + n).then_some((oid, doors, vec![]));
    }
    if magic != b"DR02" && magic != b"DR03" {
        return None;
    }
    let count = u16::from_le_bytes(data.get(14 + n..16 + n)?.try_into().ok()?) as usize;
    if count > n || data.len() != 16 + n + 14 * count {
        return None;
    }
    let mut seen = [false; 256];
    let mut entries = Vec::with_capacity(count);
    for row in data[16 + n..].chunks_exact(14) {
        let idx = u16::from_le_bytes([row[0], row[1]]) as usize;
        if idx >= n || seen[idx] || (!doors[idx] && magic == b"DR02") {
            return None;
        }
        seen[idx] = true;
        let mut p = [0.; 3];
        for (v, bytes) in p.iter_mut().zip(row[2..].chunks_exact(4)) {
            *v = f32::from_le_bytes(bytes.try_into().ok()?);
            if !v.is_finite() {
                return None;
            }
        }
        entries.push((idx, p));
    }
    Some((oid, doors, entries))
}

#[derive(Default)]
pub(super) struct RestoredDoors {
    pub states: HashMap<u64, Vec<bool>>,
    pub open: Positions,
    pub closed: Positions,
}

/// Reconcile saved rows against the current map before enabling any portal.
pub(super) fn restore_doors(
    index: &dayz_world::StaticBuildingDoorIndex,
    colliders: &dayz_world::StaticBuildingColliderIndex,
    states: HashMap<u64, Vec<bool>>,
    saved: &Positions,
) -> RestoredDoors {
    let mut result = RestoredDoors::default();
    for (oid, mut flags) in states {
        let Some((inst, model)) = index.get_building(oid) else {
            // Preserve unloaded-map flags for diagnostics but never apply
            // foreign coordinates to this world's Detour polygons.
            if index.is_empty() {
                result.states.insert(oid, flags);
            }
            continue;
        };
        flags.resize(model.door_count, false);
        for (idx, &open) in flags.iter().enumerate() {
            let key = (oid, idx);
            colliders.set_door_open(oid, idx, open);
            let old = saved.get(&key).copied().filter(|p| {
                (0..3)
                    .map(|i| (p[i] - inst.position[i]).powi(2))
                    .sum::<f32>()
                    <= 64. * 64.
            });
            // Default-closed polygons already block. Only add explicit
            // blockers for a door that was closed during play.
            if let Some(pos) = index
                .anchor(oid, idx)
                .filter(|_| open || old.is_some())
                .or(old)
            {
                let positions = if open {
                    &mut result.open
                } else {
                    &mut result.closed
                };
                positions.insert(key, pos);
            }
        }
        result.states.insert(oid, flags);
    }
    result
}

pub(super) fn refresh_navigation(
    index: &dayz_world::StaticBuildingDoorIndex,
    ai: &mut dayz_world::CreatureAiWorld,
    open: &Positions,
    closed: &Positions,
) {
    let samples = |positions: &Positions| {
        let mut points = Vec::with_capacity(positions.len());
        for (&(oid, idx), &fallback) in positions {
            let portals = index.door_points(oid, idx);
            if portals.is_empty() {
                points.push(fallback)
            } else {
                points.extend_from_slice(portals)
            }
        }
        points
    };
    ai.set_door_positions(samples(open), samples(closed));
}

#[cfg(test)]
mod tests {
    use super::*;
    use dayz_enforce::world_storage::{
        AsyncWorldObjectStore, PersistedWorldObject, WorldObjectKind,
    };
    #[test]
    fn mixed_doors_survive_two_real_store_restarts() {
        let dir = std::env::temp_dir().join(format!(
            "static-door-restart-{}-{:?}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let oid = 0x8000_0000_0000_0717;
        let id = 0xD002_0000_0000_0000 ^ oid;
        let points = [[11., 2., 9.], [13., 2., 9.]];
        let index = dayz_world::StaticBuildingDoorIndex::from_parts(
            vec![dayz_world::StaticBuildingModel {
                class_name: "test_gate".into(),
                door_count: 2,
                anim_count: 2,
                door_to_anim: vec![1, 0],
                component_to_door: HashMap::from([(5, 0), (7, 1)]),
            }],
            vec![dayz_world::StaticBuildingInstance {
                object_id: oid,
                position: points[0],
                model_idx: 0,
            }],
        );
        for flags in [[true, false], [false, true]] {
            let mut store = AsyncWorldObjectStore::open(&dir).unwrap();
            let mut open = Positions::new();
            let mut closed = Positions::new();
            for i in 0..2 {
                let map = if flags[i] { &mut open } else { &mut closed };
                map.insert((oid, i), points[i]);
            }
            let payload = encode_static_door_dr03_payload(oid, &flags, &open, &closed);
            store
                .upsert(PersistedWorldObject {
                    object_id: id,
                    kind: WorldObjectKind::DoorState,
                    classname: "test_gate".into(),
                    position: points[0],
                    yaw: 0.,
                    health01: 1.,
                    state_flags: 1,
                    payload,
                })
                .unwrap();
            store.shutdown_and_flush().unwrap();
            let store = AsyncWorldObjectStore::open(&dir).unwrap();
            assert_eq!(store.len(), 1);
            let (key, bits, entries) =
                decode_static_door_payload(&store.get(id).unwrap().payload).unwrap();
            let positions = entries.into_iter().map(|(i, p)| ((key, i), p)).collect();
            let restored = restore_doors(
                &index,
                &dayz_world::StaticBuildingColliderIndex::empty(),
                HashMap::from([(key, bits)]),
                &positions,
            );
            assert_eq!(restored.states[&oid], flags);
            let mut ai = dayz_world::CreatureAiWorld::new(1);
            refresh_navigation(&index, &mut ai, &restored.open, &restored.closed);
            let which = usize::from(flags[1]);
            assert_eq!(ai.open_doors(), &[points[which]]);
            assert_eq!(ai.closed_doors(), &[points[1 - which]]);
            assert_eq!(
                index.animation_phases(oid, &restored.states[&oid]).unwrap(),
                [which as f32, (1 - which) as f32]
            );
            store.shutdown_and_flush().unwrap();
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn legacy_and_invalid_records() {
        let p = [1., 2., 3.];
        let positions = Positions::from([((42, 0), p), ((42, 1), p)]);
        let flags = [true, false];
        assert_eq!(
            decode_static_door_payload(&encode_static_door_dr01_payload(42, &flags))
                .unwrap()
                .2,
            vec![]
        );
        assert_eq!(
            decode_static_door_payload(&encode_static_door_dr02_payload(42, &flags, &positions))
                .unwrap()
                .2,
            vec![(0, p)]
        );
        let mut data = encode_static_door_dr03_payload(42, &flags, &positions, &positions);
        for n in 0..data.len() {
            assert!(decode_static_door_payload(&data[..n]).is_none())
        }
        data[32] = 0;
        assert!(decode_static_door_payload(&data).is_none());
        data[32] = 1;
        data[20..24].copy_from_slice(&f32::NAN.to_le_bytes());
        assert!(decode_static_door_payload(&data).is_none());
    }
}
