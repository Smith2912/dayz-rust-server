use super::*;

fn word(buf: &mut Vec<u8>, n: usize) {
    buf.extend((n as u32).to_le_bytes());
}
fn floats(buf: &mut Vec<u8>, v: &[f32]) {
    for f in v {
        buf.extend(f.to_le_bytes());
    }
}
fn string(buf: &mut Vec<u8>, s: &str) {
    buf.extend(s.as_bytes());
    buf.push(0);
}
fn archive(path: PathBuf, files: &[(&str, Vec<u8>)]) {
    let mut buf = vec![];
    for (name, bytes) in files {
        string(&mut buf, name);
        buf.extend([0; 16]);
        word(&mut buf, bytes.len());
    }
    buf.extend([0; 21]);
    for (_, bytes) in files {
        buf.extend(bytes);
    }
    std::fs::write(path, buf).unwrap();
}

fn config() -> Vec<u8> {
    let mut data = b"\0raP".to_vec();
    data.resize(16, 0);
    let mut offsets = vec![];
    for children in [
        vec!["CfgVehicles"],
        vec!["TestGate"],
        vec!["Doors", "AnimationSources"],
        vec!["gate", "side"],
        vec!["gate_left", "light", "gate_right", "side"],
        vec![],
        vec![],
        vec![],
        vec![],
        vec![],
        vec![],
    ]
    .into_iter()
    .enumerate()
    {
        let (index, names) = children;
        if index > 0 {
            let addr = (data.len() as u32).to_le_bytes();
            let pos: usize = offsets[index - 1];
            data[pos..pos + 4].copy_from_slice(&addr);
        }
        data.extend([0, names.len() as u8]);
        for name in names {
            data.push(0);
            string(&mut data, name);
            offsets.push(data.len());
            word(&mut data, 0);
        }
    }
    data
}

fn model(proxy: bool) -> Vec<u8> {
    let mut data = b"ODOL".to_vec();
    word(&mut data, 56);
    word(&mut data, 1);
    floats(&mut data, &[1e13]);
    data.resize(100, 0);
    word(&mut data, 108);
    word(&mut data, 0);
    word(&mut data, usize::from(proxy));
    if proxy {
        string(&mut data, "\\objects/ladder");
        floats(&mut data, &IDENTITY);
        floats(&mut data, &[0., 0., 4.]);
        data.extend([0; 16]);
    }
    // Four disconnected panels with a gap between the last two.
    word(&mut data, 4);
    word(&mut data, 36);
    data.extend([0; 2]);
    for i in 0u16..4 {
        data.push(4);
        for v in 4 * i..4 * i + 4 {
            data.extend(v.to_le_bytes())
        }
    }
    word(&mut data, 7);
    for (i, name) in [
        "component01",
        "component05",
        "component12",
        "component13",
        "gate_left",
        "gate_right",
        "side",
    ]
    .iter()
    .enumerate()
    {
        super::tests::push_named_selection(&mut data, name, &[(i % 4) as u16], &[]);
    }
    word(&mut data, 16);
    data.push(1);
    word(&mut data, 0);
    word(&mut data, 1);
    word(&mut data, 16);
    for x in [-1., 0., 1., 3.] {
        for p in [[x, 0., 0.], [x + 1., 0., 0.], [x + 1., 2., 0.], [x, 2., 0.]] {
            floats(&mut data, &p);
        }
    }
    let len = (data.len() as u32).to_le_bytes();
    data[104..108].copy_from_slice(&len);
    data
}

const OID: u64 = 0x8000_0000_0000_1245;
fn wrp() -> Vec<u8> {
    let mut data = b"OPRW".to_vec();
    word(&mut data, 32);
    word(&mut data, 4);
    for name in [
        "objects/gate.p3d",
        "trees/oak.p3d",
        "rocks/test.p3d",
        "objects/ladder.p3d",
    ] {
        string(&mut data, name)
    }
    word(&mut data, 2);
    for (i, cls, path, z) in [
        (0, "TestGate", "objects/gate.p3d", 10.),
        (1, "Ladder", "objects/ladder.p3d", 70.),
    ] {
        string(&mut data, cls);
        string(&mut data, path);
        floats(&mut data, &[10., 0., z]);
        data.extend((OID + i).to_le_bytes());
    }
    for i in 0..3 {
        word(&mut data, 0x8000_0000 + i);
        word(&mut data, i);
        let scale = if i == 1 { 2.0 } else { 1.0 };
        floats(&mut data, &IDENTITY.map(|v| v * scale));
        floats(&mut data, &[10., 0., 10. + i as f32 * 20.]);
    }
    data
}

#[test]
fn synthetic_world_loads_gate_proxy_tree_rock_and_rotated_ladder() {
    let root = std::env::temp_dir().join(format!(
        "world-mesh-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let dir = root.join("addons");
    std::fs::create_dir_all(&dir).unwrap();
    // Resolve the requested terrain even when another WRP precedes it.
    archive(
        dir.join("worlds_chernarusplus.pbo"),
        &[("test.wrp", vec![0; 64]), ("maps/ChernarusPlus.wrp", wrp())],
    );
    archive(
        dir.join("structures_test.pbo"),
        &[
            ("config.bin", config()),
            ("objects/gate.p3d", model(true)),
            ("objects/ladder.p3d", model(false)),
            ("trees/oak.p3d", model(false)),
            ("rocks/test.p3d", model(false)),
        ],
    );
    let (doors, sc) = StaticBuildingDoorIndex::load_with_placements(
        &root,
        "chernarusplus",
        vec![crate::MapGroupInstance {
            name: "ladder".into(),
            pos: [10., 0., 70.],
            angle_deg: 0.,
            rpy_deg: [0., 0., 90.],
        }],
    )
    .unwrap();
    std::fs::remove_dir_all(root).unwrap();
    assert_eq!(doors.building_count(), 1);
    assert_eq!(sc.mesh_count(), 4);
    assert_eq!(doors.resolve_door(OID, 0).unwrap().2, 0);
    assert_eq!(doors.resolve_door(OID, 1).unwrap().2, 0);
    assert_eq!(doors.resolve_door(OID, 2).unwrap().2, 1);
    assert!(doors.resolve_door(OID, 3).is_none());
    assert_eq!(
        doors.animation_phases(OID, &[true, false]).unwrap(),
        [1., 0., 1., 0.]
    );
    assert_eq!(
        doors.animation_phases(OID, &[false, true]).unwrap(),
        [0., 0., 0., 1.]
    );
    assert_eq!(doors.anchor(OID, 0), Some([10., 1., 10.]));
    let ai = sc.clone();
    let blocked = |x, z: f32| ai.segment_intersects_static([x, 1., z - 1.], [x, 1., z + 1.]);
    let step = |x| sc.blocks_movement([x, 0., 9.], [x, 0., 11.], 1.75);
    assert!(step(9.5) && step(10.5));
    assert!(!blocked(12.5, 10.) && !step(12.5));
    assert!(step(12.1)); // shoulder catches the edge
    let hit = sc.raycast([9.5, 1., 8.], [9.5, 1., 16.]).unwrap();
    assert_eq!(hit.0, OID);
    assert!((hit.1 - 0.25).abs() < 0.001);
    sc.set_door_open(OID, 0, true);
    assert!(!blocked(9.5, 10.) && !blocked(10.5, 10.) && !step(10.5));
    assert!(blocked(11.5, 10.) && blocked(13.5, 10.));
    assert!(blocked(11.5, 14.)); // translated proxy
    assert!(blocked(8.5, 30.)); // enlarged tree
    assert!(!blocked(8.5, 50.)); // unscaled rock
    assert_eq!(doors.resolve_at_hit(OID, [9.5, 1., 10.]).unwrap().2, 0);
    assert!(doors.resolve_at_hit(OID, [10.75, 1., 10.]).is_none());
    assert!(blocked(9.5, 30.) && blocked(9.5, 50.));
    assert!(ai.segment_intersects_static([9., 1., 69.5], [11., 1., 69.5]));
    assert!(!blocked(13.5, 70.));
    sc.set_door_open(OID, 0, false);
    assert!(blocked(9.5, 10.) && step(9.5));
    assert!(sc.raycast([f32::NAN; 3], [0.; 3]).is_none());
}

#[test]
fn malformed_mesh_never_installs_a_partial_face_table() {
    let bytes = model(false);
    for n in 0..bytes.len() {
        assert!(
            geometry::load(&bytes[..n], &CfgVehicleDoors::default(), &HashMap::new()).is_none()
        );
    }
    let mut bad = bytes;
    bad[123..125].copy_from_slice(&u16::MAX.to_le_bytes());
    assert!(geometry::load(&bad, &CfgVehicleDoors::default(), &HashMap::new()).is_none());
}

#[test]
fn inheritance_shared_vertices_and_independent_wing_names() {
    let parent = CfgVehicleDoors {
        doors: vec![
            ("main".into(), "gate".into()),
            ("other".into(), "side".into()),
        ],
        anim_sources: vec!["main".into()],
        ..Default::default()
    };
    let child = CfgVehicleDoors {
        parent_lower: "base".into(),
        doors: vec![("other".into(), "gate_right".into())],
        anim_sources: vec!["other".into()],
        ..Default::default()
    };
    let cfg = inherited_config(
        "shed",
        &HashMap::from([("base".into(), parent), ("shed".into(), child)]),
    );
    assert_eq!(cfg.doors.len(), 2);
    let mut seg = vec![];
    super::tests::push_named_selection(&mut seg, "Component04", &[3], &[1, 2, 3]);
    super::tests::push_named_selection(&mut seg, "component09", &[4], &[2, 3, 4]);
    super::tests::push_named_selection(&mut seg, "Gate_LEFT", &[3], &[2, 3]);
    super::tests::push_named_selection(&mut seg, "gate_right", &[4], &[2, 3]);
    assert_eq!(
        map_viewgeo_components_to_doors(&seg, &cfg.doors),
        HashMap::from([(0, 0), (1, 1)])
    );
}

// A literal-only LZO stream with the v0 end marker.
fn compressed(data: &[u8]) -> Vec<u8> {
    let mut out = vec![0];
    let mut n = data.len() - 18;
    while n > 255 {
        out.push(0);
        n -= 255;
    }
    out.push(n as u8);
    out.extend(data);
    out.extend([17, 0, 0]);
    out
}

#[test]
fn compressed_points_and_selection_arrays() {
    let mut data = model(false);
    let xyz = data.split_off(data.len() - 16 * 12);
    let n = data.len();
    data[n - 4..].copy_from_slice(&96u32.to_le_bytes());
    data[n - 17..n - 13].copy_from_slice(&96u32.to_le_bytes());
    data.extend(compressed(&xyz.repeat(6)));
    let len = (data.len() as u32).to_le_bytes();
    data[104..108].copy_from_slice(&len);
    let geo = geometry::load(&data, &CfgVehicleDoors::default(), &HashMap::new()).unwrap();
    assert_eq!(geo.parts[0].triangles.len(), 8);
    let mut sel = vec![];
    word(&mut sel, 512);
    let faces: Vec<_> = (0u16..512).flat_map(u16::to_le_bytes).collect();
    sel.extend(compressed(&faces));
    sel.extend([0; 17]);
    assert_eq!(parse_named_selection_body(&sel, 0).unwrap().0.len(), 512);
    sel[10] = 0;
    sel.truncate(32);
    assert!(parse_named_selection_body(&sel, 0).is_none());
}

#[test]
fn long_negative_diagonal_hits_a_corner_cell() {
    let index = StaticBuildingColliderIndex::from_colliders(vec![
        StaticBuildingCollider {
            building_oid: 7,
            min: [63.98, 0., 64.],
            max: [63.999, 2., 64.02],
        },
        StaticBuildingCollider {
            building_oid: 3,
            min: [-10., 0., -10.],
            max: [-9., 2., -9.],
        },
    ]);
    assert_eq!(
        index
            .raycast([5000., 1., 5000.01], [-5000., 1., -4999.99])
            .unwrap()
            .0,
        7
    );
}
