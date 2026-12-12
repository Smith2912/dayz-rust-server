//! Bounded W103 direct-grid arithmetic. Grid coordinates are already scaled.
//! This does not establish world coordinates, native SurfaceY, collision or readiness.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GridError {
    InvalidProvenance,
    UnsupportedFloatingEnvironment,
    InvalidLayout,
    NonFinite,
    Subnormal,
    Conversion,
    Arithmetic,
    OutsideDirectGrid,
    Mask,
}

/// Caller-owned immutable raw IEEE binary32 words and an opaque provenance label.
/// The label identifies the caller's source; it does not authenticate it.
pub struct DirectGrid<'a> {
    pub words: &'a [u32],
    pub provenance: &'a str,
    pub stride: usize,
    pub mask: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Triangle {
    Lower,
    Upper,
}
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GridSample {
    pub value: f32,
    pub cell: (i32, i32),
    pub triangle: Triangle,
}

// Require x86-64 SSE nearest-even with FTZ/DAZ disabled and all FP exceptions
// masked. Reading MXCSR is thread-local; callers must not change it mid-call.
#[cfg(target_arch = "x86_64")]
#[allow(deprecated)]
fn environment_supported() -> bool {
    // SAFETY: x86-64 guarantees SSE, and this reads only the current thread's MXCSR.
    let csr = unsafe { std::arch::x86_64::_mm_getcsr() };
    supported_mxcsr(csr)
}
fn supported_mxcsr(csr: u32) -> bool {
    csr & (0x6000 | 0x8000 | 0x0040) == 0 && csr & 0x1f80 == 0x1f80
}
#[cfg(not(target_arch = "x86_64"))]
fn environment_supported() -> bool {
    false
}

fn finite_normal_or_zero(x: f32) -> Result<f32, GridError> {
    if !x.is_finite() {
        return Err(GridError::NonFinite);
    }
    if x.is_subnormal() {
        return Err(GridError::Subnormal);
    }
    Ok(x)
}
fn checked_op(
    a: f32,
    b: f32,
    op: fn(f32, f32) -> f32,
    exact: fn(f64, f64) -> f64,
) -> Result<f32, GridError> {
    let exact_value = exact(a as f64, b as f64);
    // Reject even a nonzero exact underflow rounded all the way to zero.
    if exact_value != 0.0 && exact_value.abs() < f32::MIN_POSITIVE as f64 {
        return Err(GridError::Subnormal);
    }
    finite_normal_or_zero(op(a, b))
}
fn add(a: f32, b: f32) -> Result<f32, GridError> {
    checked_op(a, b, |x, y| x + y, |x, y| x + y)
}
fn sub(a: f32, b: f32) -> Result<f32, GridError> {
    checked_op(a, b, |x, y| x - y, |x, y| x - y)
}
fn mul(a: f32, b: f32) -> Result<f32, GridError> {
    checked_op(a, b, |x, y| x * y, |x, y| x * y)
}
fn index_coord(value: f32) -> Result<i32, GridError> {
    let shifted = sub(finite_normal_or_zero(value)?, 0.5)?;
    let rounded = shifted.round_ties_even();
    if !rounded.is_finite()
        || (rounded as f64) < i32::MIN as f64
        || (rounded as f64) > i32::MAX as f64
    {
        return Err(GridError::Conversion);
    }
    Ok(rounded as i32)
}

fn checked_grid_index(x: i32, y: i32, stride: i32, len: usize) -> Result<usize, GridError> {
    let p = y
        .checked_mul(stride)
        .and_then(|z| z.checked_add(x))
        .ok_or(GridError::Arithmetic)?;
    let p = usize::try_from(p).map_err(|_| GridError::Arithmetic)?;
    if p >= len {
        return Err(GridError::OutsideDirectGrid);
    }
    p.checked_mul(std::mem::size_of::<u32>())
        .ok_or(GridError::Arithmetic)?;
    Ok(p)
}

// Separate function preserves the observed candidate operation order and makes
// the compiled scalar sequence independently inspectable.
#[inline(never)]
fn surface_candidate_value(
    a: f32,
    b: f32,
    c: f32,
    d: f32,
    u: f32,
    v: f32,
) -> Result<(f32, Triangle), GridError> {
    let sum = add(v, u)?;
    if sum <= 1.0 {
        let cv = mul(sub(c, a)?, v)?;
        let lower = add(cv, a)?;
        let bu = mul(sub(b, a)?, u)?;
        Ok((add(lower, bu)?, Triangle::Lower))
    } else {
        let base = sub(add(c, b)?, d)?;
        let du = mul(sub(d, c)?, u)?;
        let first = add(base, du)?;
        let dv = mul(sub(d, b)?, v)?;
        Ok((add(first, dv)?, Triangle::Upper))
    }
}

impl DirectGrid<'_> {
    /// Returns only a fully validated direct-path sample; no fallback is invoked.
    pub fn sample(&self, first: f32, second: f32) -> Result<GridSample, GridError> {
        self.sample_checked(first, second, environment_supported())
    }
    /// Candidate R122/N163 arithmetic over already-scaled grid coordinates.
    /// This is not a native SurfaceY invocation or world-coordinate binding.
    pub fn sample_surface_candidate(
        &self,
        first: f32,
        second: f32,
    ) -> Result<GridSample, GridError> {
        self.sample_variant(first, second, environment_supported(), true)
    }
    fn sample_checked(&self, first: f32, second: f32, env: bool) -> Result<GridSample, GridError> {
        self.sample_variant(first, second, env, false)
    }
    fn sample_variant(
        &self,
        first: f32,
        second: f32,
        env: bool,
        surface: bool,
    ) -> Result<GridSample, GridError> {
        if !env {
            return Err(GridError::UnsupportedFloatingEnvironment);
        }
        if self.provenance.is_empty() || self.provenance.len() > 1024 {
            return Err(GridError::InvalidProvenance);
        }
        if self.stride < 2
            || self.stride > i32::MAX as usize
            || !self.words.len().is_multiple_of(self.stride)
            || self.words.len() / self.stride < 2
        {
            return Err(GridError::InvalidLayout);
        }
        let i = index_coord(first)?;
        let j = index_coord(second)?;
        let ip = i.checked_add(1).ok_or(GridError::Arithmetic)?;
        let jp = j.checked_add(1).ok_or(GridError::Arithmetic)?;
        if i < 0
            || j < 0
            || ip as usize >= self.stride
            || jp as usize >= self.words.len() / self.stride
        {
            return Err(GridError::OutsideDirectGrid);
        }
        for (x, y) in [(i, j), (ip, j), (i, jp), (ip, jp)] {
            if (!self.mask & ((x as u32) | (y as u32))) != 0 {
                return Err(GridError::Mask);
            }
        }
        let idx = |x: i32, y: i32| checked_grid_index(x, y, self.stride as i32, self.words.len());
        let [a, b, c, d] = [idx(i, j)?, idx(ip, j)?, idx(i, jp)?, idx(ip, jp)?]
            .map(|n| f32::from_bits(self.words[n]));
        for x in [a, b, c, d] {
            finite_normal_or_zero(x)?;
        }
        let u = sub(first, i as f32)?;
        let v = sub(second, j as f32)?;
        let (value, triangle) = if surface {
            surface_candidate_value(a, b, c, d, u, v)?
        } else if u <= sub(1.0, v)? {
            let c_delta = sub(c, a)?;
            let b_delta = sub(b, a)?;
            let cv = mul(c_delta, v)?;
            let bu = mul(b_delta, u)?;
            (add(add(cv, a)?, bu)?, Triangle::Lower)
        } else {
            let b_delta = sub(b, d)?;
            let c_delta = sub(c, d)?;
            let bv = mul(b_delta, v)?;
            let cu = mul(c_delta, u)?;
            (sub(sub(add(c_delta, b)?, cu)?, bv)?, Triangle::Upper)
        };
        Ok(GridSample {
            value,
            cell: (i, j),
            triangle,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn grid<'a>(w: &'a [u32]) -> DirectGrid<'a> {
        DirectGrid {
            words: w,
            provenance: "synthetic",
            stride: 3,
            mask: 3,
        }
    }
    fn words() -> Vec<u32> {
        [0., 10., 99., 20., 50., 99.].map(f32::to_bits).to_vec()
    }
    #[test]
    fn triangles_and_diagonal() {
        let w = words();
        let g = grid(&w);
        let a = g.sample(0.25, 0.25).unwrap();
        assert_eq!(
            (a.cell, a.triangle, a.value),
            ((0, 0), Triangle::Lower, 7.5)
        );
        let b = g.sample(0.75, 0.75).unwrap();
        assert_eq!(
            (b.cell, b.triangle, b.value),
            ((0, 0), Triangle::Upper, 32.5)
        );
        let c = g.sample(0.5, 0.5).unwrap();
        assert_eq!((c.triangle, c.value), (Triangle::Lower, 15.));
    }
    #[test]
    fn ties_and_conversion() {
        assert_eq!(index_coord(1.0), Ok(0));
        assert_eq!(index_coord(2.0), Ok(2));
        assert_eq!(index_coord(-1.0), Ok(-2));
        assert_eq!(index_coord(0.0), Ok(0));
        assert_eq!(index_coord(f32::MAX), Err(GridError::Conversion));
    }
    #[test]
    fn reject_invalid_inputs_and_environment() {
        let w = words();
        let g = grid(&w);
        assert_eq!(
            g.sample_checked(0., 0., false),
            Err(GridError::UnsupportedFloatingEnvironment)
        );
        assert_eq!(g.sample(f32::NAN, 0.), Err(GridError::NonFinite));
        assert_eq!(g.sample(f32::from_bits(1), 0.), Err(GridError::Subnormal));
        assert_eq!(g.sample(-1., 0.), Err(GridError::OutsideDirectGrid));
        assert_eq!(
            DirectGrid { mask: 0, ..g }.sample(0., 0.),
            Err(GridError::Mask)
        );
    }
    #[test]
    fn layout_and_samples_reject_without_value() {
        let mut w = words();
        assert_eq!(
            DirectGrid {
                words: &w,
                provenance: "",
                stride: 3,
                mask: 3
            }
            .sample(0., 0.),
            Err(GridError::InvalidProvenance)
        );
        assert_eq!(
            DirectGrid {
                words: &w[..5],
                provenance: "x",
                stride: 3,
                mask: 3
            }
            .sample(0., 0.),
            Err(GridError::InvalidLayout)
        );
        w[0] = f32::INFINITY.to_bits();
        assert_eq!(grid(&w).sample(0., 0.), Err(GridError::NonFinite));
        w[0] = 1;
        assert_eq!(grid(&w).sample(0., 0.), Err(GridError::Subnormal));
    }
    #[test]
    fn intermediates_reject_overflow_and_underflow() {
        assert_eq!(mul(f32::MAX, 2.), Err(GridError::NonFinite));
        assert_eq!(mul(f32::MIN_POSITIVE, 0.25), Err(GridError::Subnormal));
        assert_eq!(
            mul(f32::MIN_POSITIVE, f32::MIN_POSITIVE),
            Err(GridError::Subnormal)
        );
        assert_eq!(
            checked_grid_index(1, 2, i32::MAX, usize::MAX),
            Err(GridError::Arithmetic)
        );
        assert_eq!(
            checked_grid_index(1, 1, i32::MAX, usize::MAX),
            Err(GridError::Arithmetic)
        );
    }
    #[test]
    fn surface_candidate_asymmetric_triangles_and_diagonal() {
        let w = words();
        let g = grid(&w);
        let low = g.sample_surface_candidate(0.25, 0.25).unwrap();
        assert_eq!(
            (low.cell, low.triangle, low.value),
            ((0, 0), Triangle::Lower, 7.5)
        );
        let high = g.sample_surface_candidate(0.75, 0.75).unwrap();
        assert_eq!(
            (high.cell, high.triangle, high.value),
            ((0, 0), Triangle::Upper, 32.5)
        );
        let diagonal = g.sample_surface_candidate(0.5, 0.5).unwrap();
        assert_eq!((diagonal.triangle, diagonal.value), (Triangle::Lower, 15.));
        // Existing API continues to produce its original values.
        assert_eq!(g.sample(0.75, 0.75).unwrap().value, 32.5);
    }
    #[test]
    fn candidate_rounded_sum_differs_from_prior_sampler() {
        let words = [0u32, 0, 0, 100_000_000.0f32.to_bits()];
        let g = DirectGrid {
            words: &words,
            provenance: "independent-n163-golden",
            stride: 2,
            mask: 1,
        };
        let u = f32::from_bits(0x3f000000);
        let v = f32::from_bits(0x3f000001);
        let new = g.sample_surface_candidate(u, v).unwrap();
        let old = g.sample(u, v).unwrap();
        assert_eq!(
            (new.triangle, new.value.to_bits()),
            (Triangle::Lower, 0.0f32.to_bits())
        );
        assert_eq!((old.triangle, old.value), (Triangle::Upper, 4.0));
    }
    #[test]
    fn candidate_uses_same_fail_closed_domain() {
        let mut w = words();
        let g = grid(&w);
        assert_eq!(
            g.sample_variant(0., 0., false, true),
            Err(GridError::UnsupportedFloatingEnvironment)
        );
        assert_eq!(
            g.sample_surface_candidate(f32::INFINITY, 0.),
            Err(GridError::NonFinite)
        );
        assert_eq!(
            g.sample_surface_candidate(-1., 0.),
            Err(GridError::OutsideDirectGrid)
        );
        assert_eq!(
            DirectGrid { mask: 0, ..g }.sample_surface_candidate(0., 0.),
            Err(GridError::Mask)
        );
        assert_eq!(
            DirectGrid {
                words: &w[..5],
                provenance: "test",
                stride: 3,
                mask: 3
            }
            .sample_surface_candidate(0., 0.),
            Err(GridError::InvalidLayout)
        );
        assert_eq!(
            DirectGrid {
                words: &w,
                provenance: "",
                stride: 3,
                mask: 3
            }
            .sample_surface_candidate(0., 0.),
            Err(GridError::InvalidProvenance)
        );
        w[4] = f32::NAN.to_bits();
        assert_eq!(
            grid(&w).sample_surface_candidate(0., 0.),
            Err(GridError::NonFinite)
        );
        w[4] = 1;
        assert_eq!(
            grid(&w).sample_surface_candidate(0., 0.),
            Err(GridError::Subnormal)
        );
        assert_eq!(index_coord(-1.0), Ok(-2));
        assert_eq!(index_coord(1.0), Ok(0));
        assert_eq!(
            checked_grid_index(1, 2, i32::MAX, usize::MAX),
            Err(GridError::Arithmetic)
        );
        assert_eq!(
            surface_candidate_value(0., f32::MAX, f32::MAX, 0., 0.75, 0.75),
            Err(GridError::NonFinite)
        );
    }
    #[test]
    fn mxcsr_modes_are_fail_closed() {
        assert!(supported_mxcsr(0x1f80));
        for bit in [0x2000, 0x4000, 0x8000, 0x0040] {
            assert!(!supported_mxcsr(0x1f80 | bit));
        }
        for bit in [0x0080, 0x0100, 0x0200, 0x0400, 0x0800, 0x1000] {
            assert!(!supported_mxcsr(0x1f80 & !bit));
        }
    }
}
