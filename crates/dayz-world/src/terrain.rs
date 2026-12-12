//! World-bounds, coordinate conversion, bilinear height interpolation, and
//! surface normal / slope queries over a decoded `wrp32::HeightCandidate` heightfield.

use crate::wrp32::HeightCandidate;
use std::fmt;

/// Errors returned by terrain heightfield construction or spatial queries.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TerrainError {
    /// Grid dimensions are zero, exceed supported limits, or have mismatched land/terrain ratios.
    InvalidDimensions,
    /// Cell size is non-finite or non-positive.
    InvalidCellSize,
    /// Height slice length does not match `columns * rows`.
    SampleCountMismatch,
    /// One or more heightfield samples are non-finite.
    NonFiniteHeight,
    /// Query coordinate `(x, z)` or `(gx, gz)` is NaN or infinite.
    NonFiniteCoordinate,
    /// Query coordinate lies outside the terrain's world bounds.
    OutOfBounds,
    /// Integer grid coordinate `(col, row)` is outside `0..columns` x `0..rows`.
    GridIndexOutOfRange,
    /// Arithmetic overflow during dimension or extent calculation.
    Arithmetic,
}

impl fmt::Display for TerrainError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let msg = match self {
            Self::InvalidDimensions => "invalid terrain heightfield dimensions",
            Self::InvalidCellSize => "invalid terrain cell size",
            Self::SampleCountMismatch => "height sample count does not match dimensions",
            Self::NonFiniteHeight => "non-finite height sample",
            Self::NonFiniteCoordinate => "non-finite query coordinate",
            Self::OutOfBounds => "coordinate is outside terrain world bounds",
            Self::GridIndexOutOfRange => "grid index out of range",
            Self::Arithmetic => "arithmetic overflow in terrain calculation",
        };
        f.write_str(msg)
    }
}

impl std::error::Error for TerrainError {}

/// Axis-aligned world-space extent of a terrain heightfield in meters.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct WorldBounds {
    pub min_x: f32,
    pub min_z: f32,
    pub max_x: f32,
    pub max_z: f32,
    pub cell_size: f32,
    pub columns: u32,
    pub rows: u32,
}

impl WorldBounds {
    /// Returns `true` if `(x, z)` is finite and within `[min_x, max_x] x [min_z, max_z]`.
    pub fn contains(&self, x: f32, z: f32) -> bool {
        x.is_finite()
            && z.is_finite()
            && x >= self.min_x
            && x <= self.max_x
            && z >= self.min_z
            && z <= self.max_z
    }

    /// World width along the X axis in meters.
    pub fn width(&self) -> f32 {
        self.max_x - self.min_x
    }

    /// World depth along the Z axis in meters.
    pub fn depth(&self) -> f32 {
        self.max_z - self.min_z
    }

    /// X coordinate of the rightmost sample column (`(columns - 1) * cell_size`).
    pub fn sample_max_x(&self) -> f32 {
        (self.columns.saturating_sub(1) as f32) * self.cell_size
    }

    /// Z coordinate of the topmost sample row (`(rows - 1) * cell_size`).
    pub fn sample_max_z(&self) -> f32 {
        (self.rows.saturating_sub(1) as f32) * self.cell_size
    }
}

/// Grid coordinates and sub-cell fractional offsets corresponding to a world position.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GridCoord {
    /// Base cell column index in `0..columns`.
    pub col: usize,
    /// Base cell row index in `0..rows`.
    pub row: usize,
    /// Fractional offset in `[0.0, 1.0]` within the column cell.
    pub u: f32,
    /// Fractional offset in `[0.0, 1.0]` within the row cell.
    pub v: f32,
    /// Continuous grid X coordinate (`x / cell_size`).
    pub gx: f32,
    /// Continuous grid Z coordinate (`z / cell_size`).
    pub gz: f32,
}

/// Unit-length upward-pointing surface normal in DayZ Y-up world space.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SurfaceNormal {
    pub x: f32,
    pub y: f32,
    pub z: f32,
}

/// Combined terrain surface evaluation at a world `(x, z)` position.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SurfaceSample {
    pub height: f32,
    pub normal: SurfaceNormal,
    pub slope_radians: f32,
    pub slope_degrees: f32,
}

/// Validated, queryable 2D terrain heightfield over a `.wrp` (`OPRW32`) height grid.
#[derive(Debug, Clone, PartialEq)]
pub struct TerrainHeightfield {
    columns: usize,
    rows: usize,
    land_columns: u32,
    land_rows: u32,
    land_cell_size: f32,
    cell_size: f32,
    inv_cell_size: f64,
    max_x: f32,
    max_z: f32,
    heights: Vec<f32>,
}

impl TerrainHeightfield {
    /// Build a queryable heightfield from a decoded `wrp32::HeightCandidate`.
    pub fn from_wrp(candidate: &HeightCandidate) -> Result<Self, TerrainError> {
        let h = &candidate.header;
        if h.land_columns == 0
            || h.land_rows == 0
            || h.terrain_columns == 0
            || h.terrain_rows == 0
            || h.terrain_columns < h.land_columns
            || h.terrain_rows < h.land_rows
            || !h.terrain_columns.is_multiple_of(h.land_columns)
            || !h.terrain_rows.is_multiple_of(h.land_rows)
            || h.terrain_columns / h.land_columns != h.terrain_rows / h.land_rows
        {
            return Err(TerrainError::InvalidDimensions);
        }

        let land_cell_size = f32::from_bits(h.land_cell_bits);
        if !land_cell_size.is_finite() || land_cell_size <= 0.0 {
            return Err(TerrainError::InvalidCellSize);
        }

        let subdivision = h.terrain_columns / h.land_columns;
        let cell_size = (land_cell_size as f64 / subdivision as f64) as f32;
        if !cell_size.is_finite() || cell_size <= 0.0 {
            return Err(TerrainError::InvalidCellSize);
        }

        let columns = usize::try_from(h.terrain_columns).map_err(|_| TerrainError::Arithmetic)?;
        let rows = usize::try_from(h.terrain_rows).map_err(|_| TerrainError::Arithmetic)?;
        let expected = columns.checked_mul(rows).ok_or(TerrainError::Arithmetic)?;
        if candidate.height_words.len() != expected {
            return Err(TerrainError::SampleCountMismatch);
        }

        let mut heights = Vec::with_capacity(expected);
        for &bits in &candidate.height_words {
            let y = f32::from_bits(bits);
            if !y.is_finite() {
                return Err(TerrainError::NonFiniteHeight);
            }
            heights.push(y);
        }

        let max_x = ((columns as f64) * (cell_size as f64)) as f32;
        let max_z = ((rows as f64) * (cell_size as f64)) as f32;
        if !max_x.is_finite() || !max_z.is_finite() {
            return Err(TerrainError::InvalidCellSize);
        }
        Ok(Self {
            columns,
            rows,
            land_columns: h.land_columns,
            land_rows: h.land_rows,
            land_cell_size,
            cell_size,
            inv_cell_size: 1.0 / (cell_size as f64),
            max_x,
            max_z,
            heights,
        })
    }

    /// Construct a heightfield directly from row-major height samples (`row * columns + col`).
    pub fn from_heights(
        columns: usize,
        rows: usize,
        cell_size: f32,
        heights: Vec<f32>,
    ) -> Result<Self, TerrainError> {
        let cols_u32 = u32::try_from(columns).map_err(|_| TerrainError::InvalidDimensions)?;
        let rows_u32 = u32::try_from(rows).map_err(|_| TerrainError::InvalidDimensions)?;
        if cols_u32 == 0 || rows_u32 == 0 {
            return Err(TerrainError::InvalidDimensions);
        }
        if !cell_size.is_finite() || cell_size <= 0.0 {
            return Err(TerrainError::InvalidCellSize);
        }
        let expected = columns.checked_mul(rows).ok_or(TerrainError::Arithmetic)?;
        if heights.len() != expected {
            return Err(TerrainError::SampleCountMismatch);
        }
        for &y in &heights {
            if !y.is_finite() {
                return Err(TerrainError::NonFiniteHeight);
            }
        }
        let max_x = ((columns as f64) * (cell_size as f64)) as f32;
        let max_z = ((rows as f64) * (cell_size as f64)) as f32;
        if !max_x.is_finite() || !max_z.is_finite() {
            return Err(TerrainError::InvalidCellSize);
        }
        Ok(Self {
            columns,
            rows,
            land_columns: cols_u32,
            land_rows: rows_u32,
            land_cell_size: cell_size,
            cell_size,
            inv_cell_size: 1.0 / (cell_size as f64),
            max_x,
            max_z,
            heights,
        })
    }

    /// World-space bounding box covered by this terrain grid.
    #[inline]
    pub fn world_bounds(&self) -> WorldBounds {
        WorldBounds {
            min_x: 0.0,
            min_z: 0.0,
            max_x: self.max_x,
            max_z: self.max_z,
            cell_size: self.cell_size,
            columns: self.columns as u32,
            rows: self.rows as u32,
        }
    }

    /// Returns `true` if `(x, z)` is finite and inside [`Self::world_bounds`].
    #[inline]
    pub fn contains(&self, x: f32, z: f32) -> bool {
        x.is_finite()
            && z.is_finite()
            && x >= 0.0
            && z >= 0.0
            && x <= self.max_x
            && z <= self.max_z
    }

    pub fn columns(&self) -> usize {
        self.columns
    }

    pub fn rows(&self) -> usize {
        self.rows
    }

    pub fn land_columns(&self) -> u32 {
        self.land_columns
    }

    pub fn land_rows(&self) -> u32 {
        self.land_rows
    }

    pub fn land_cell_size(&self) -> f32 {
        self.land_cell_size
    }

    pub fn cell_size(&self) -> f32 {
        self.cell_size
    }

    pub fn heights(&self) -> &[f32] {
        &self.heights
    }

    /// Minimum and maximum elevation values across all grid vertices.
    pub fn height_range(&self) -> (f32, f32) {
        let mut min_y = f32::INFINITY;
        let mut max_y = f32::NEG_INFINITY;
        for &y in &self.heights {
            if y < min_y {
                min_y = y;
            }
            if y > max_y {
                max_y = y;
            }
        }
        (min_y, max_y)
    }

    /// Return the exact vertex elevation at grid index `(col, row)`.
    pub fn sample_grid(&self, col: usize, row: usize) -> Result<f32, TerrainError> {
        if col >= self.columns || row >= self.rows {
            return Err(TerrainError::GridIndexOutOfRange);
        }
        Ok(self.heights[row * self.columns + col])
    }

    /// Convert world `(x, z)` meters into grid cell coordinates and sub-cell offsets.
    pub fn world_to_grid(&self, x: f32, z: f32) -> Result<GridCoord, TerrainError> {
        if !x.is_finite() || !z.is_finite() {
            return Err(TerrainError::NonFiniteCoordinate);
        }
        if !self.contains(x, z) {
            return Err(TerrainError::OutOfBounds);
        }
        let gx_f64 = (x as f64) * self.inv_cell_size;
        let gz_f64 = (z as f64) * self.inv_cell_size;
        let col = (gx_f64.floor() as usize).min(self.columns - 1);
        let row = (gz_f64.floor() as usize).min(self.rows - 1);
        let u = (gx_f64 - col as f64).clamp(0.0, 1.0) as f32;
        let v = (gz_f64 - row as f64).clamp(0.0, 1.0) as f32;
        Ok(GridCoord {
            col,
            row,
            u,
            v,
            gx: gx_f64 as f32,
            gz: gz_f64 as f32,
        })
    }

    /// Convert integer grid coordinates `(col, row)` into world-space `(x, z)` meters.
    pub fn grid_to_world(&self, col: usize, row: usize) -> Result<(f32, f32), TerrainError> {
        if col >= self.columns || row >= self.rows {
            return Err(TerrainError::GridIndexOutOfRange);
        }
        let x = ((col as f64) * (self.cell_size as f64)) as f32;
        let z = ((row as f64) * (self.cell_size as f64)) as f32;
        Ok((x, z))
    }

    /// Convert continuous grid coordinates `(gx, gz)` into world-space `(x, z)` meters.
    pub fn grid_frac_to_world(&self, gx: f32, gz: f32) -> Result<(f32, f32), TerrainError> {
        if !gx.is_finite() || !gz.is_finite() {
            return Err(TerrainError::NonFiniteCoordinate);
        }
        if gx < 0.0 || gz < 0.0 || gx > self.columns as f32 || gz > self.rows as f32 {
            return Err(TerrainError::OutOfBounds);
        }
        let x = (((gx as f64) * (self.cell_size as f64)) as f32).clamp(0.0, self.max_x);
        let z = (((gz as f64) * (self.cell_size as f64)) as f32).clamp(0.0, self.max_z);
        Ok((x, z))
    }

    /// Compute cell indices `(c0, c1, r0, r1)` and sub-cell interpolation parameters `(u, v)`.
    #[inline]
    fn interpolation_cell(
        &self,
        x: f32,
        z: f32,
    ) -> Result<(usize, usize, usize, usize, f64, f64), TerrainError> {
        if !x.is_finite() || !z.is_finite() {
            return Err(TerrainError::NonFiniteCoordinate);
        }
        if x < 0.0 || z < 0.0 || x > self.max_x || z > self.max_z {
            return Err(TerrainError::OutOfBounds);
        }

        let (c0, c1, u) = axis_cell(x, self.columns, self.inv_cell_size);
        let (r0, r1, v) = axis_cell(z, self.rows, self.inv_cell_size);
        Ok((c0, c1, r0, r1, u, v))
    }

    /// Fetch the four corner heights `(h00, h10, h01, h11)` and `(c0, c1, r0, r1, u, v)` for `(x, z)`.
    #[inline]
    fn cell_corners(&self, x: f32, z: f32) -> Result<CellCorners, TerrainError> {
        let (c0, c1, r0, r1, u, v) = self.interpolation_cell(x, z)?;
        let row0 = r0 * self.columns;
        let row1 = r1 * self.columns;
        let h00 = self.heights[row0 + c0] as f64;
        let h10 = self.heights[row0 + c1] as f64;
        let h01 = self.heights[row1 + c0] as f64;
        let h11 = self.heights[row1 + c1] as f64;
        Ok(CellCorners {
            c0,
            c1,
            r0,
            r1,
            u,
            v,
            h00,
            h10,
            h01,
            h11,
        })
    }

    /// Bilinear terrain elevation interpolation at world `(x, z)` meters.
    #[inline]
    pub fn height_at(&self, x: f32, z: f32) -> Result<f32, TerrainError> {
        let c = self.cell_corners(x, z)?;
        let h0 = c.h00 + (c.h10 - c.h00) * c.u;
        let h1 = c.h01 + (c.h11 - c.h01) * c.u;
        Ok((h0 + (h1 - h0) * c.v) as f32)
    }

    /// Evaluate height, unit upward normal, and slope angles at world `(x, z)` meters.
    #[inline]
    pub fn sample_surface(&self, x: f32, z: f32) -> Result<SurfaceSample, TerrainError> {
        let c = self.cell_corners(x, z)?;
        let h0 = c.h00 + (c.h10 - c.h00) * c.u;
        let h1 = c.h01 + (c.h11 - c.h01) * c.u;
        let height = (h0 + (h1 - h0) * c.v) as f32;

        let dydx = if c.c0 == c.c1 {
            0.0
        } else {
            ((1.0 - c.v) * (c.h10 - c.h00) + c.v * (c.h11 - c.h01)) * self.inv_cell_size
        };
        let dydz = if c.r0 == c.r1 {
            0.0
        } else {
            ((1.0 - c.u) * (c.h01 - c.h00) + c.u * (c.h11 - c.h10)) * self.inv_cell_size
        };

        let grad_sq = dydx * dydx + dydz * dydz;
        let inv_len = 1.0 / (grad_sq + 1.0).sqrt();
        let normal = SurfaceNormal {
            x: (-dydx * inv_len) as f32,
            y: inv_len as f32,
            z: (-dydz * inv_len) as f32,
        };
        let slope_radians = grad_sq.sqrt().atan2(1.0) as f32;
        let slope_degrees = slope_radians.to_degrees();

        Ok(SurfaceSample {
            height,
            normal,
            slope_radians,
            slope_degrees,
        })
    }

    /// Unit upward surface normal at world `(x, z)` meters.
    pub fn normal_at(&self, x: f32, z: f32) -> Result<SurfaceNormal, TerrainError> {
        Ok(self.sample_surface(x, z)?.normal)
    }

    /// Surface slope angle from horizontal (`+Y` up) in radians `[0, pi/2)`.
    pub fn slope_radians_at(&self, x: f32, z: f32) -> Result<f32, TerrainError> {
        Ok(self.sample_surface(x, z)?.slope_radians)
    }

    /// Surface slope angle from horizontal (`+Y` up) in degrees `[0, 90)`.
    pub fn slope_degrees_at(&self, x: f32, z: f32) -> Result<f32, TerrainError> {
        Ok(self.sample_surface(x, z)?.slope_degrees)
    }
}

impl TryFrom<&HeightCandidate> for TerrainHeightfield {
    type Error = TerrainError;

    fn try_from(candidate: &HeightCandidate) -> Result<Self, Self::Error> {
        Self::from_wrp(candidate)
    }
}

struct CellCorners {
    c0: usize,
    c1: usize,
    r0: usize,
    r1: usize,
    u: f64,
    v: f64,
    h00: f64,
    h10: f64,
    h01: f64,
    h11: f64,
}

#[inline]
fn axis_cell(coord: f32, count: usize, inv_cell_size: f64) -> (usize, usize, f64) {
    if count <= 1 {
        return (0, 0, 0.0);
    }
    let last_sample_idx = count - 1;
    let g = (coord as f64) * inv_cell_size;
    let max_sample_g = last_sample_idx as f64;
    if g < max_sample_g {
        let i0 = (g.floor() as usize).min(last_sample_idx - 1);
        let u = (g - i0 as f64).clamp(0.0, 1.0);
        (i0, i0 + 1, u)
    } else if g == max_sample_g {
        (last_sample_idx - 1, last_sample_idx, 1.0)
    } else {
        // Trailing edge strip ((count - 1) * cell_size, count * cell_size]: clamp to edge sample.
        (last_sample_idx, last_sample_idx, 0.0)
    }
}
