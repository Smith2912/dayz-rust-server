//! Model-local triangle clouds shared by all placements of a P3D.
use std::sync::Arc;
pub type Point = [f32; 3];
pub type Triangle = [Point; 3];
pub const IDENTITY: [f32; 9] = [1., 0., 0., 0., 1., 0., 0., 0., 1.];

pub fn sub(a: Point, b: Point) -> Point {
    std::array::from_fn(|i| a[i] - b[i])
}
pub fn dot(a: Point, b: Point) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}
fn cross(a: Point, b: Point) -> Point {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}
pub fn transform(m: [f32; 9], offset: Point, p: Point) -> Point {
    std::array::from_fn(|i| offset[i] + m[i] * p[0] + m[i + 3] * p[1] + m[i + 6] * p[2])
}
pub fn bounds(points: impl Iterator<Item = Point>) -> (Point, Point) {
    let mut lo = [f32::INFINITY; 3];
    let mut hi = [f32::NEG_INFINITY; 3];
    for p in points {
        for i in 0..3 {
            lo[i] = lo[i].min(p[i]);
            hi[i] = hi[i].max(p[i]);
        }
    }
    (lo, hi)
}
pub fn placed_bounds(m: [f32; 9], offset: Point, (lo, hi): (Point, Point)) -> (Point, Point) {
    bounds((0..8).map(|mask| {
        transform(
            m,
            offset,
            std::array::from_fn(|i| if mask & (1 << i) == 0 { lo[i] } else { hi[i] }),
        )
    }))
}

#[derive(Debug)]
pub struct Part {
    pub door: Option<usize>,
    pub triangles: Vec<Triangle>,
    #[cfg(bullet)]
    native: Option<native::Bvh>,
}
impl Part {
    pub fn new(door: Option<usize>, mut triangles: Vec<Triangle>) -> Option<Self> {
        triangles.retain(|&[a, b, c]| {
            let n = cross(sub(b, a), sub(c, a));
            dot(n, n) > 1e-14
                && [a, b, c]
                    .into_iter()
                    .flatten()
                    .all(|v| v.is_finite() && v.abs() <= 2048.)
        });
        if triangles.is_empty() {
            return None;
        }
        Some(Self {
            door,
            #[cfg(bullet)]
            native: native::Bvh::new(&triangles),
            triangles,
        })
    }
    pub fn cast(&self, a: Point, b: Point, m: [f32; 9], half: Point) -> Option<f32> {
        #[cfg(bullet)]
        if let Some(bvh) = &self.native {
            // Bullet expects an orthonormal placement. Divide the entire
            // local query by the uniform scale to preserve the hit fraction.
            let inv = (m[0] * m[0] + m[1] * m[1] + m[2] * m[2]).sqrt().recip();
            let scale = |v: f32| v * inv;
            let t = bvh.cast(a.map(scale), b.map(scale), m.map(scale), half.map(scale));
            if t >= -1. {
                return (t >= 0.).then_some(t);
            }
        }
        self.triangles
            .iter()
            .filter_map(|tri| {
                let tri = tri.map(|p| transform(m, [0.; 3], p));
                sweep(tri, a, sub(b, a), half)
            })
            .min_by(f32::total_cmp)
    }
}

#[derive(Debug, Clone)]
pub struct Placed {
    pub offset: Point,
    pub basis: [f32; 9],
    pub parts: Arc<[Part]>,
}

// Continuous separating-axis test for an upright translating box and triangle.
// A ray is a zero-extent box. Ignore initial overlaps to allow walking away.
fn sweep(tri: Triangle, origin: Point, delta: Point, half: Point) -> Option<f32> {
    let [a, b, c] = tri;
    let edges = [sub(b, a), sub(c, b), sub(a, c)];
    let normal = cross(edges[0], edges[1]);
    if half[0] == 0. && dot(normal, delta).abs() < 1e-9 {
        return None;
    }
    let mut enter = f32::NEG_INFINITY;
    let mut exit = 1.0_f32;
    let mut overlaps = |axis: Point| {
        let [u, v, w] = tri.map(|p| dot(sub(p, origin), axis));
        let radius = dot(half, axis.map(f32::abs));
        let lo = u.min(v).min(w) - radius;
        let hi = u.max(v).max(w) + radius;
        let speed = dot(delta, axis);
        if speed.abs() < 1e-10 {
            return lo <= 0. && hi >= 0.;
        }
        let (t1, t2) = (lo / speed, hi / speed);
        enter = enter.max(t1.min(t2));
        exit = exit.min(t1.max(t2));
        enter <= exit + 1e-4 && exit >= -1e-4
    };
    if !overlaps(normal) {
        return None;
    }
    for axis in [[1., 0., 0.], [0., 1., 0.], [0., 0., 1.]] {
        if !overlaps(axis) || edges.iter().any(|&e| !overlaps(cross(e, axis))) {
            return None;
        }
    }
    (enter >= 0.).then_some(enter)
}

#[cfg(bullet)]
mod native {
    use super::*;
    use std::{ffi::c_void, ptr::NonNull};
    unsafe extern "C" {
        fn dz_mesh_new(vertices: *const f32, count: usize) -> *mut c_void;
        fn dz_mesh_cast(
            mesh: *const c_void,
            a: *const f32,
            b: *const f32,
            basis: *const f32,
            half: *const f32,
        ) -> f32;
        fn dz_mesh_free(mesh: *mut c_void);
    }
    #[derive(Debug)]
    pub struct Bvh(NonNull<c_void>);
    // The BVH owns a copy of the vertices, is never mutated after construction
    // and is only queried with stack-local collision objects and callbacks.
    unsafe impl Send for Bvh {}
    unsafe impl Sync for Bvh {}
    impl Bvh {
        pub fn new(tris: &[Triangle]) -> Option<Self> {
            // Each fixed-size nested array is nine contiguous floats.
            NonNull::new(unsafe { dz_mesh_new(tris.as_ptr().cast(), tris.len()) }).map(Self)
        }
        pub fn cast(&self, a: Point, b: Point, m: [f32; 9], half: Point) -> f32 {
            // All arrays live for the duration of this synchronous call.
            unsafe {
                dz_mesh_cast(
                    self.0.as_ptr(),
                    a.as_ptr(),
                    b.as_ptr(),
                    m.as_ptr(),
                    half.as_ptr(),
                )
            }
        }
    }
    impl Drop for Bvh {
        fn drop(&mut self) {
            unsafe { dz_mesh_free(self.0.as_ptr()) }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ray_cast_hits_diagonal_seam_and_edge_without_1ulp_dropout() {
        // Two triangles forming a vertical 1x1 wall at z = 0 (seam along diagonal (0,0)-(1,1)).
        let part = Part::new(
            None,
            vec![
                [[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [1.0, 1.0, 0.0]],
                [[0.0, 0.0, 0.0], [1.0, 1.0, 0.0], [0.0, 1.0, 0.0]],
            ],
        )
        .unwrap();
        // Ray piercing right through the shared diagonal seam and exact edge at non-power-of-two offset.
        assert!(
            part.cast([0.3, 0.3, 1.3], [0.3, 0.3, -0.7], IDENTITY, [0.0; 3])
                .is_some(),
            "diagonal seam ray must not drop due to 1-ULP rounding"
        );
        assert!(
            part.cast([0.5, 0.9, 1.1], [0.5, 0.9, -0.9], IDENTITY, [0.0; 3])
                .is_some()
        );
    }
}
