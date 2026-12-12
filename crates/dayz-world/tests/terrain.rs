use dayz_world::wrp32::{self, DecodeError, Header, HeightCandidate, Limits, Sections, Counters};
use dayz_world::{
    SurfaceNormal, TerrainError, TerrainHeightfield, WorldBounds,
};
use std::sync::atomic::AtomicBool;

fn build_wrp32_bytes(
    land_cols: u32,
    land_rows: u32,
    terrain_cols: u32,
    terrain_rows: u32,
    land_cell_size: f32,
    heights: &[f32],
) -> Vec<u8> {
    assert_eq!(heights.len(), (terrain_cols * terrain_rows) as usize);
    let mut v = b"OPRW".to_vec();
    v.extend_from_slice(&32u32.to_le_bytes());
    v.extend_from_slice(b"testwrp!");
    v.push(0); // extension
    v.extend_from_slice(&land_cols.to_le_bytes());
    v.extend_from_slice(&land_rows.to_le_bytes());
    v.extend_from_slice(&terrain_cols.to_le_bytes());
    v.extend_from_slice(&terrain_rows.to_le_bytes());
    v.extend_from_slice(&land_cell_size.to_bits().to_le_bytes());
    // Minimal flat trees for geography, sound, material
    v.extend_from_slice(&[0, 0, 0, 0, 0]);
    v.extend_from_slice(&[0, 0, 0, 0, 0]);
    v.extend_from_slice(&0u32.to_le_bytes()); // peaks count = 0
    v.extend_from_slice(&[0, 0, 0, 0, 0]);
    v.extend_from_slice(&0u32.to_le_bytes()); // preheight count = 0
    // Raw heights (allowed when expected < 1024 bytes, i.e. <= 255 samples)
    for &h in heights {
        v.extend_from_slice(&h.to_bits().to_le_bytes());
    }
    v
}

#[test]
fn wrp32_subdivision_bounds_and_cell_size() {
    // 2x2 land grid at 15.0m/land-cell, 4x4 terrain grid => 3.75m terrain cell, 30m x 30m world.
    let mut heights = Vec::with_capacity(16);
    for r in 0..4 {
        for c in 0..4 {
            heights.push((r * 10 + c) as f32);
        }
    }
    let bytes = build_wrp32_bytes(2, 2, 4, 4, 7.5, &heights);
    let cand = wrp32::decode_candidate(&bytes, Limits::default(), &AtomicBool::new(false)).unwrap();
    let tf = TerrainHeightfield::from_wrp(&cand).unwrap();

    assert_eq!(tf.columns(), 4);
    assert_eq!(tf.rows(), 4);
    assert_eq!(tf.land_columns(), 2);
    assert_eq!(tf.land_rows(), 2);
    assert_eq!(tf.land_cell_size(), 7.5);
    assert_eq!(tf.cell_size(), 3.75);

    let bounds: WorldBounds = tf.world_bounds();
    assert_eq!(bounds.min_x, 0.0);
    assert_eq!(bounds.min_z, 0.0);
    assert_eq!(bounds.max_x, 15.0);
    assert_eq!(bounds.max_z, 15.0);
    assert_eq!(bounds.width(), 15.0);
    assert_eq!(bounds.depth(), 15.0);
    assert_eq!(bounds.sample_max_x(), 11.25);
    assert_eq!(bounds.sample_max_z(), 11.25);
    assert!(tf.contains(0.0, 0.0));
    assert!(tf.contains(15.0, 15.0));
    assert!(!tf.contains(-0.001, 0.0));
    assert!(!tf.contains(15.001, 5.0));
    assert!(!tf.contains(f32::NAN, 5.0));
    assert_eq!(tf.height_range(), (0.0, 33.0));
}

#[test]
fn grid_coordinate_roundtrips_and_oob() {
    let heights = vec![0.0; 16];
    let tf = TerrainHeightfield::from_heights(4, 4, 10.0, heights).unwrap();

    for row in 0..4 {
        for col in 0..4 {
            let (wx, wz) = tf.grid_to_world(col, row).unwrap();
            assert_eq!(wx, col as f32 * 10.0);
            assert_eq!(wz, row as f32 * 10.0);
            let gc = tf.world_to_grid(wx, wz).unwrap();
            assert_eq!(gc.col, col);
            assert_eq!(gc.row, row);
            assert_eq!(gc.u, 0.0);
            assert_eq!(gc.v, 0.0);
        }
    }

    let gc = tf.world_to_grid(12.5, 27.5).unwrap();
    assert_eq!(gc.col, 1);
    assert_eq!(gc.row, 2);
    assert!((gc.u - 0.25).abs() < 1e-6);
    assert!((gc.v - 0.75).abs() < 1e-6);
    assert_eq!(tf.grid_frac_to_world(gc.gx, gc.gz).unwrap(), (12.5, 27.5));

    assert_eq!(tf.grid_to_world(4, 0), Err(TerrainError::GridIndexOutOfRange));
    assert_eq!(tf.grid_to_world(0, 4), Err(TerrainError::GridIndexOutOfRange));
    assert_eq!(tf.world_to_grid(-1.0, 0.0), Err(TerrainError::OutOfBounds));
    assert_eq!(tf.world_to_grid(40.1, 0.0), Err(TerrainError::OutOfBounds));
    assert_eq!(tf.world_to_grid(f32::INFINITY, 0.0), Err(TerrainError::NonFiniteCoordinate));
    assert_eq!(tf.grid_frac_to_world(4.1, 0.0), Err(TerrainError::OutOfBounds));
    assert_eq!(tf.grid_frac_to_world(f32::NAN, 0.0), Err(TerrainError::NonFiniteCoordinate));
}

#[test]
fn bilinear_height_interpolation_corners_midpoints_and_edge_strip() {
    // 2x2 cell grid of size 10m:
    // (0,0)=0, (1,0)=10
    // (0,1)=20, (1,1)=40
    let heights = vec![0.0, 10.0, 20.0, 40.0];
    let tf = TerrainHeightfield::from_heights(2, 2, 10.0, heights).unwrap();

    // Exact corners
    assert_eq!(tf.height_at(0.0, 0.0).unwrap(), 0.0);
    assert_eq!(tf.height_at(10.0, 0.0).unwrap(), 10.0);
    assert_eq!(tf.height_at(0.0, 10.0).unwrap(), 20.0);
    assert_eq!(tf.height_at(10.0, 10.0).unwrap(), 40.0);

    // Midpoints along edges
    assert!((tf.height_at(5.0, 0.0).unwrap() - 5.0).abs() < 1e-5);
    assert!((tf.height_at(0.0, 5.0).unwrap() - 10.0).abs() < 1e-5);
    assert!((tf.height_at(5.0, 10.0).unwrap() - 30.0).abs() < 1e-5);
    assert!((tf.height_at(10.0, 5.0).unwrap() - 25.0).abs() < 1e-5);

    // Center: average of 0, 10, 20, 40 = 17.5
    assert!((tf.height_at(5.0, 5.0).unwrap() - 17.5).abs() < 1e-5);

    // Asymmetric point u=0.25, v=0.75:
    // h0 = 0 + 10*0.25 = 2.5
    // h1 = 20 + 20*0.25 = 25.0
    // y  = 2.5 + (25.0 - 2.5)*0.75 = 19.375
    assert!((tf.height_at(2.5, 7.5).unwrap() - 19.375).abs() < 1e-5);

    // Trailing clamped strip (10.0..=20.0]
    assert_eq!(tf.height_at(15.0, 15.0).unwrap(), 40.0);
    assert_eq!(tf.height_at(20.0, 20.0).unwrap(), 40.0);
    assert!((tf.height_at(15.0, 5.0).unwrap() - 25.0).abs() < 1e-5);

    // Out of bounds
    assert_eq!(tf.height_at(-0.1, 0.0), Err(TerrainError::OutOfBounds));
    assert_eq!(tf.height_at(20.1, 0.0), Err(TerrainError::OutOfBounds));
    assert_eq!(tf.height_at(f32::NAN, 0.0), Err(TerrainError::NonFiniteCoordinate));
}

#[test]
fn normals_and_slopes_for_flat_and_tilted_planes() {
    // Flat plane -> normal (0, 1, 0), slope 0 deg
    let flat = TerrainHeightfield::from_heights(2, 2, 10.0, vec![5.0; 4]).unwrap();
    let s = flat.sample_surface(5.0, 5.0).unwrap();
    assert_eq!(s.height, 5.0);
    assert_eq!(
        s.normal,
        SurfaceNormal {
            x: 0.0,
            y: 1.0,
            z: 0.0
        }
    );
    assert_eq!(s.slope_radians, 0.0);
    assert_eq!(s.slope_degrees, 0.0);

    // 45-degree ramp rising in +X: h(x, z) = x (cell_size = 10 -> heights [0, 10, 0, 10])
    let ramp_x = TerrainHeightfield::from_heights(2, 2, 10.0, vec![0.0, 10.0, 0.0, 10.0]).unwrap();
    let sx = ramp_x.sample_surface(5.0, 5.0).unwrap();
    let inv_sqrt2 = std::f32::consts::FRAC_1_SQRT_2;
    assert!(
        (sx.normal.x + inv_sqrt2).abs() < 1e-5,
        "unexpected normal: {:?}, slope={}",
        sx.normal,
        sx.slope_degrees
    );
    assert!((sx.normal.y - inv_sqrt2).abs() < 1e-5);
    assert!(sx.normal.z.abs() < 1e-6);
    assert!((sx.slope_degrees - 45.0).abs() < 1e-4);

    // Ramp rising in +Z: slope 2:1 (atan(2) ~ 63.43495 deg)
    let ramp_z = TerrainHeightfield::from_heights(2, 2, 10.0, vec![0.0, 0.0, 20.0, 20.0]).unwrap();
    let sz = ramp_z.sample_surface(3.0, 7.0).unwrap();
    let len = (sz.normal.x * sz.normal.x + sz.normal.y * sz.normal.y + sz.normal.z * sz.normal.z).sqrt();
    assert!((len - 1.0).abs() < 1e-6);
    assert!(sz.normal.x.abs() < 1e-6);
    assert!(sz.normal.z < 0.0);
    assert!((sz.slope_degrees - 2.0f32.atan().to_degrees()).abs() < 1e-4);

    // Boundary vertex (10.0, 10.0) on 2x2 ramp_x still reports 45 deg
    assert!((ramp_x.slope_degrees_at(10.0, 10.0).unwrap() - 45.0).abs() < 1e-4);
    assert!((ramp_x.slope_radians_at(10.0, 10.0).unwrap() - std::f32::consts::FRAC_PI_4).abs() < 1e-5);
    let n = ramp_x.normal_at(0.0, 0.0).unwrap();
    assert!((n.x + inv_sqrt2).abs() < 1e-5);

    // Bilinear saddle at asymmetric point (u=0.25, v=0.75):
    // h00=0, h10=10, h01=20, h11=40, cell=10
    // dydx = (0.25*(10-0) + 0.75*(40-20))/10 = (2.5 + 15)/10 = 1.75
    // dydz = (0.75*(20-0) + 0.25*(40-10))/10 = (15 + 7.5)/10 = 2.25
    let saddle = TerrainHeightfield::from_heights(2, 2, 10.0, vec![0.0, 10.0, 20.0, 40.0]).unwrap();
    let ss = saddle.sample_surface(2.5, 7.5).unwrap();
    let norm_denom = (1.75f32 * 1.75 + 1.0 + 2.25 * 2.25).sqrt();
    assert!((ss.normal.x + 1.75 / norm_denom).abs() < 1e-5);
    assert!((ss.normal.y - 1.0 / norm_denom).abs() < 1e-5);
    assert!((ss.normal.z + 2.25 / norm_denom).abs() < 1e-5);
}

#[test]
fn single_cell_and_error_validation() {
    let single = TerrainHeightfield::from_heights(1, 1, 5.0, vec![42.0]).unwrap();
    assert_eq!(single.height_at(0.0, 0.0).unwrap(), 42.0);
    assert_eq!(single.height_at(5.0, 5.0).unwrap(), 42.0);
    assert_eq!(single.slope_degrees_at(2.5, 2.5).unwrap(), 0.0);

    assert_eq!(
        TerrainHeightfield::from_heights(0, 2, 1.0, vec![]),
        Err(TerrainError::InvalidDimensions)
    );
    assert_eq!(
        TerrainHeightfield::from_heights(2, 2, 0.0, vec![0.0; 4]),
        Err(TerrainError::InvalidCellSize)
    );
    assert_eq!(
        TerrainHeightfield::from_heights(2, 2, -1.0, vec![0.0; 4]),
        Err(TerrainError::InvalidCellSize)
    );
    assert_eq!(
        TerrainHeightfield::from_heights(2, 2, 1.0, vec![0.0; 3]),
        Err(TerrainError::SampleCountMismatch)
    );
    assert_eq!(
        TerrainHeightfield::from_heights(2, 2, 1.0, vec![0.0, f32::NAN, 0.0, 0.0]),
        Err(TerrainError::NonFiniteHeight)
    );

    // Synthetic malformed HeightCandidate checks
    let bad_cand = HeightCandidate {
        header: Header {
            application_bytes: [0; 8],
            extension: 0,
            land_columns: 4,
            land_rows: 4,
            terrain_columns: 2,
            terrain_rows: 2,
            land_cell_bits: 1.0f32.to_bits(),
        },
        sections: Sections {
            header: 0..0,
            geography: 0..0,
            sound: 0..0,
            peaks: 0..0,
            material_index: 0..0,
            preheight: 0..0,
            preheight_encoded: 0..0,
            height_encoded: 0..0,
        },
        consumed_end: 0,
        height_words: vec![0; 4],
        counters: Counters {
            scanned_bytes: 0,
            tree_nodes: 0,
            work: 0,
            peak_live_bytes: 0,
        },
    };
    assert_eq!(
        TerrainHeightfield::try_from(&bad_cand),
        Err(TerrainError::InvalidDimensions)
    );
    let _ = DecodeError::Truncated; // ensures wrp32::DecodeError remains exported alongside
}
