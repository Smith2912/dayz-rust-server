use super::*;
use crate::fast_hash::{FxHashMap, fx_hash_u64};

const HASH_PLAYER_CELL_SIZE_M: f32 = 32.0;
const INV_HASH_PLAYER_CELL_SIZE_M: f32 = 1.0 / HASH_PLAYER_CELL_SIZE_M;
const FLAT_GRID_DIM: usize = 64;
const FLAT_GRID_CELLS: usize = FLAT_GRID_DIM * FLAT_GRID_DIM;
const IDX_NONE: u32 = u32::MAX;
const COORD_GRID_LIMIT: f32 = 1.0e7;

#[inline(always)]
fn pack_cell_key(cx: i32, cz: i32) -> u64 {
    ((cx as u32 as u64) << 32) | (cz as u32 as u64)
}

/// Exact 2-instruction finiteness test avoiding LLVM's multi-instruction `llvm.is.fpclass` lowering.
#[inline(always)]
pub(super) fn fast_is_finite(v: f32) -> bool {
    (v.to_bits() & 0x7F80_0000) != 0x7F80_0000
}

#[inline(always)]
pub(super) fn fast_all3_finite(a: f32, b: f32, c: f32) -> bool {
    fast_is_finite(a) & fast_is_finite(b) & fast_is_finite(c)
}

/// Exact branchless `floor(v) as i32` for finite `|v| <= 2^24` (covers all grid-bounded coords up to `1e7`)
/// using 2 SSE2 instructions instead of an out-of-line `floorf@PLT` libm call.
#[inline(always)]
pub(super) fn fast_floor_i32(v: f32) -> i32 {
    let i = v as i32;
    i - i32::from(v < i as f32)
}

#[cold]
#[inline(never)]
fn sin_cos_large_fallback(rad: f32) -> (f32, f32) {
    rad.sin_cos()
}

/// Inline cross-platform-deterministic Cody-Waite + Estrin `sin_cos(rad)` with max error `< 1e-7`
/// (`< 1 ULP` of `f32` across `[-1024, 1024]`), avoiding libm `sincosf@PLT` calls and register spills.
#[inline(always)]
pub(super) fn fast_sin_cos(rad: f32) -> (f32, f32) {
    if !(rad.abs() <= 1024.0) {
        return sin_cos_large_fallback(rad);
    }
    const FRAC_2_PI: f32 = std::f32::consts::FRAC_2_PI;
    const PIO2_1: f32 = 1.570_312_5_f32;
    const PIO2_2: f32 = 4.837_513e-4_f32;
    const PIO2_3: f32 = 7.549_79e-8_f32;

    let u = rad * FRAC_2_PI;
    let q = (u + 0.5_f32.copysign(u)) as i32;
    let qf = q as f32;
    let r = ((rad - qf * PIO2_1) - qf * PIO2_2) - qf * PIO2_3;
    let r2 = r * r;
    let r4 = r2 * r2;

    // Degree-9 sin and degree-8 cos on [-pi/4, pi/4] evaluated via Estrin's scheme (< 0.5 ULP).
    let s01 = 1.0_f32 + r2 * -0.166_666_67_f32;
    let s23 = 0.008_333_334_f32 + r2 * -0.000_198_412_7_f32;
    let s = r * ((s01 + r4 * s23) + (r4 * r4) * 2.755_732e-6_f32);

    let c01 = 1.0_f32 + r2 * -0.5_f32;
    let c23 = 0.041_666_668_f32 + r2 * -0.001_388_888_9_f32;
    let c = (c01 + r4 * c23) + (r4 * r4) * 2.480_158_7e-5_f32;

    let (mut so, mut co) = if (q & 1) == 0 { (s, c) } else { (c, -s) };
    if (q & 2) != 0 {
        so = -so;
        co = -co;
    }
    (so, co)
}

#[inline(always)]
pub(super) fn range_mask_u64(lo: u32, hi: u32) -> u64 {
    debug_assert!(lo <= hi && hi < 64);
    let width = hi - lo + 1;
    (u64::MAX >> (64 - width)) << lo
}

#[derive(Clone, Debug, Default)]
pub(super) struct Perception {
    visibility: FxHashMap<u64, f32>,
    smoke: Vec<([f32; 3], f32)>,
}

impl Perception {
    #[inline(always)]
    pub(super) fn has_smoke(&self) -> bool {
        !self.smoke.is_empty()
    }

    /// Stance-aware LOS target height derived from `set_player_visibility` scale
    /// (`<= 0.30` prone -> `0.35 m`, `<= 0.60` crouch -> `0.80 m`, erect -> `1.20 m`;
    /// defaults to `1.20 m` when unset).
    #[inline]
    pub(super) fn target_los_height(&self, player_id: u64) -> f32 {
        match self.visibility.get(&player_id).copied() {
            Some(v) if v <= 0.30 => 0.35,
            Some(v) if v <= 0.60 => 0.80,
            _ => 1.20,
        }
    }

    pub(super) fn advance(&mut self, dt: f32) {
        if !self.smoke.is_empty() {
            self.smoke.retain_mut(|(_, ttl)| {
                *ttl -= dt;
                *ttl > 0.
            });
        }
    }

    #[inline]
    fn obscured(&self, a: [f32; 3], b: [f32; 3]) -> bool {
        if self.smoke.is_empty() {
            return false;
        }
        let dx = b[0] - a[0];
        let dy = b[1] - a[1];
        let dz = b[2] - a[2];
        let denom = (dx * dx + dy * dy + dz * dz).max(0.001);
        let inv_denom = 1.0 / denom;
        for &(center, _) in &self.smoke {
            let dot = (center[0] - a[0]) * dx + (center[1] - a[1]) * dy + (center[2] - a[2]) * dz;
            let t = (dot * inv_denom).clamp(0., 1.);
            let ex = a[0] + dx * t - center[0];
            let ey = a[1] + dy * t - center[1];
            let ez = a[2] + dz * t - center[2];
            if ex * ex + ey * ey + ez * ez <= 16.0 {
                return true;
            }
        }
        false
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub(super) struct TargetHot {
    pub player_id: u64,
    pub position: [f32; 3],
    pub noise: f32,
    pub noise_sq: f32,
    pub rear_noise_sq: f32,
    pub visibility: f32,
    pub orig_idx: u32,
}

#[derive(Clone, Copy, Debug, Default)]
struct CellSlot {
    key: u64,
    epoch: u32,
    head: u32,
}

#[derive(Clone, Copy, Debug, Default)]
struct IdSlot {
    player_id: u64,
    epoch: u32,
    hot_idx: u32,
}

/// Reusable, zero-allocation (in steady state) hybrid spatial player index:
/// - Fast path: direct 2D flat grid (up to 64x64 cells with dynamic 16/32/64m cell size),
///   `u64` row/column occupancy bitmasks, single `flat_spans` table + tiny dense dirty counts,
///   direct-scatter CSR slices (no intermediate copy), and compact `nearest_other_d2: Vec<f32>`.
/// - Fallback: epoch-stamped 32m open-addressed spatial hash grid for huge player spreads (>4km).
/// - O(1) `player_id` index for target lookup and `fresh_hit` bypass.
#[derive(Clone, Debug)]
pub(super) struct PlayerSpatialIndex {
    pub(super) targets: Vec<TargetHot>,
    /// Conservative lower bound on squared XZ distance to the closest other player (`Q != self`),
    /// stored densely in a compact `Vec<f32>` (480B for 120 players) for L1-resident triangle-inequality pruning.
    nearest_other_d2: Vec<f32>,
    target_dirty_idx: Vec<u16>,
    dirty_cells: Vec<u16>,
    dirty_counts: Vec<u16>,
    dirty_write: Vec<u16>,
    flat_spans: Vec<u32>,
    row_masks: [u64; FLAT_GRID_DIM],
    nonempty_rows: u64,
    flat_cell_size: f32,
    flat_inv_cell_size: f32,
    flat_origin_x: f32,
    flat_origin_z: f32,
    flat_w: usize,
    flat_h: usize,
    flat_active: bool,
    // Hash fallback storage (allocated lazily only when player cloud exceeds 64x64 @ 64m = 4096m).
    next: Vec<u32>,
    cell_slots: Vec<CellSlot>,
    cell_mask: usize,
    cell_epoch: u32,
    // O(1) player_id lookup table.
    id_slots: Vec<IdSlot>,
    id_mask: usize,
    id_epoch: u32,
    max_noise: f32,
    min_x: f32,
    max_x: f32,
    min_z: f32,
    max_z: f32,
    grid_usable: bool,
    has_duplicate_ids: bool,
    has_non_finite: bool,
    all_vis_one: bool,
}

impl Default for PlayerSpatialIndex {
    fn default() -> Self {
        Self {
            targets: Vec::new(),
            nearest_other_d2: Vec::new(),
            target_dirty_idx: Vec::new(),
            dirty_cells: Vec::new(),
            dirty_counts: Vec::new(),
            dirty_write: Vec::new(),
            flat_spans: Vec::new(),
            row_masks: [0u64; FLAT_GRID_DIM],
            nonempty_rows: 0,
            flat_cell_size: 16.0,
            flat_inv_cell_size: 1.0 / 16.0,
            flat_origin_x: 0.0,
            flat_origin_z: 0.0,
            flat_w: 0,
            flat_h: 0,
            flat_active: false,
            next: Vec::new(),
            cell_slots: Vec::new(),
            cell_mask: 0,
            cell_epoch: 0,
            id_slots: Vec::new(),
            id_mask: 0,
            id_epoch: 0,
            max_noise: 0.0,
            min_x: f32::INFINITY,
            max_x: f32::NEG_INFINITY,
            min_z: f32::INFINITY,
            max_z: f32::NEG_INFINITY,
            grid_usable: false,
            has_duplicate_ids: false,
            has_non_finite: false,
            all_vis_one: true,
        }
    }
}

impl PlayerSpatialIndex {
    pub(super) fn build(&mut self, players: &[AiPlayerTarget], perception: &Perception) {
        self.target_dirty_idx.clear();
        self.next.clear();
        self.max_noise = 0.0;
        self.min_x = f32::INFINITY;
        self.max_x = f32::NEG_INFINITY;
        self.min_z = f32::INFINITY;
        self.max_z = f32::NEG_INFINITY;
        self.grid_usable = true;
        self.flat_active = false;
        self.has_duplicate_ids = false;
        self.has_non_finite = false;
        self.all_vis_one = true;

        if players.is_empty() {
            self.targets.clear();
            return;
        }

        // Pass 1: lightweight scan over compact 24B `AiPlayerTarget`s to compute AABB, max_noise, and finiteness.
        let mut n = 0usize;
        for p in players {
            let [px, py, pz] = p.position;
            if !fast_all3_finite(px, py, pz) {
                self.has_non_finite = true;
                continue;
            }
            n += 1;
            let noise = p.noise_radius.max(0.0);
            if noise > self.max_noise {
                self.max_noise = noise;
            }
            if px < self.min_x {
                self.min_x = px;
            }
            if px > self.max_x {
                self.max_x = px;
            }
            if pz < self.min_z {
                self.min_z = pz;
            }
            if pz > self.max_z {
                self.max_z = pz;
            }
            if px.abs() > COORD_GRID_LIMIT
                || pz.abs() > COORD_GRID_LIMIT
                || !fast_is_finite(noise)
                || noise > 2000.0
            {
                self.grid_usable = false;
            }
        }

        if n == 0 {
            self.targets.clear();
            return;
        }

        let needed = (n.saturating_mul(2)).next_power_of_two().max(64);
        self.id_epoch = self.id_epoch.wrapping_add(1);
        if self.id_slots.len() < needed {
            self.id_slots.clear();
            self.id_slots.resize(needed, IdSlot::default());
            self.id_mask = needed - 1;
            self.id_epoch = 1;
        } else if self.id_epoch == 0 {
            self.id_slots.fill(IdSlot::default());
            self.id_epoch = 1;
        }

        // Select smallest power-of-2 cell size in {16, 32, 64} covering the player cloud in <=64x64 cells.
        if self.grid_usable && n > 8 && n <= u16::MAX as usize {
            let span_m = (self.max_x - self.min_x).max(self.max_z - self.min_z);
            let mut cs = if span_m < 1000.0 {
                16.0f32
            } else if span_m < 2000.0 {
                32.0
            } else {
                64.0
            };
            while cs <= 64.0 {
                let inv = 1.0 / cs;
                let min_cx = fast_floor_i32(self.min_x * inv);
                let max_cx = fast_floor_i32(self.max_x * inv);
                let min_cz = fast_floor_i32(self.min_z * inv);
                let max_cz = fast_floor_i32(self.max_z * inv);
                let wx = i64::from(max_cx) - i64::from(min_cx) + 1;
                let wz = i64::from(max_cz) - i64::from(min_cz) + 1;
                if (1..=FLAT_GRID_DIM as i64).contains(&wx)
                    && (1..=FLAT_GRID_DIM as i64).contains(&wz)
                {
                    self.flat_active = true;
                    self.flat_cell_size = cs;
                    self.flat_inv_cell_size = inv;
                    self.flat_origin_x = (min_cx as f32) * cs;
                    self.flat_origin_z = (min_cz as f32) * cs;
                    self.flat_w = wx as usize;
                    self.flat_h = wz as usize;
                    break;
                }
                cs *= 2.0;
            }
        }

        let id_epoch = self.id_epoch;
        let id_mask = self.id_mask;
        let vis_empty = perception.visibility.is_empty();

        if self.flat_active {
            if self.flat_spans.len() < FLAT_GRID_CELLS {
                self.flat_spans.resize(FLAT_GRID_CELLS, 0);
            } else {
                for &cell in &self.dirty_cells {
                    self.flat_spans[cell as usize] = 0;
                }
                self.dirty_cells.clear();
                self.dirty_counts.clear();
                let mut rm = self.nonempty_rows;
                while rm != 0 {
                    let r = rm.trailing_zeros() as usize;
                    rm &= rm - 1;
                    self.row_masks[r] = 0;
                }
                self.nonempty_rows = 0;
            }

            if self.target_dirty_idx.capacity() < n {
                self.target_dirty_idx
                    .reserve(n - self.target_dirty_idx.capacity());
            }
            let inv = self.flat_inv_cell_size;
            let ox = self.flat_origin_x;
            let oz = self.flat_origin_z;
            let max_rx_i = self.flat_w - 1;
            let max_rz_i = self.flat_h - 1;
            let has_non_finite = self.has_non_finite;

            // Pass 2: count per-cell occupancy directly from `players`.
            for p in players {
                let [px, py, pz] = p.position;
                if has_non_finite && (!px.is_finite() || !py.is_finite() || !pz.is_finite()) {
                    continue;
                }
                let rx = (((px - ox) * inv) as usize).min(max_rx_i);
                let rz = (((pz - oz) * inv) as usize).min(max_rz_i);
                let cell = (rz << 6) | rx;
                let tag = self.flat_spans[cell];
                if tag == 0 {
                    let d_idx = self.dirty_cells.len() as u16;
                    self.flat_spans[cell] = u32::from(d_idx) + 1;
                    self.dirty_cells.push(cell as u16);
                    self.dirty_counts.push(1);
                    self.target_dirty_idx.push(d_idx);
                    self.row_masks[rz] |= 1u64 << rx;
                    self.nonempty_rows |= 1u64 << rz;
                } else {
                    let d_idx = (tag - 1) as usize;
                    self.dirty_counts[d_idx] += 1;
                    self.target_dirty_idx.push(d_idx as u16);
                }
            }

            // Pass 3: prefix sum over occupied cells only (~50 cells).
            self.dirty_write.clear();
            let mut offset = 0u32;
            for (&cell, &cnt) in self.dirty_cells.iter().zip(self.dirty_counts.iter()) {
                let c = u32::from(cnt);
                self.flat_spans[cell as usize] = (offset << 16) | c;
                self.dirty_write.push(offset as u16);
                offset += c;
            }

            // Pass 4: direct single-copy scatter of `TargetHot` into CSR cell slices + O(1) id index.
            if self.targets.len() < n {
                self.targets.resize(n, TargetHot::default());
            } else {
                self.targets.truncate(n);
            }
            let mut finite_i = 0usize;
            for (orig_idx, p) in players.iter().enumerate() {
                let [px, py, pz] = p.position;
                if has_non_finite && (!px.is_finite() || !py.is_finite() || !pz.is_finite()) {
                    continue;
                }
                let d = self.target_dirty_idx[finite_i] as usize;
                finite_i += 1;
                let dst = self.dirty_write[d] as usize;
                self.dirty_write[d] = (dst + 1) as u16;
                let noise = p.noise_radius.max(0.0);
                let rear_noise = noise * 0.65;
                let visibility = if vis_empty {
                    1.0
                } else {
                    let v = perception.visibility.get(&p.player_id).copied().unwrap_or(1.0);
                    if v != 1.0 {
                        self.all_vis_one = false;
                    }
                    v
                };
                self.targets[dst] = TargetHot {
                    player_id: p.player_id,
                    position: p.position,
                    noise,
                    noise_sq: noise * noise,
                    rear_noise_sq: rear_noise * rear_noise,
                    visibility,
                    orig_idx: orig_idx as u32,
                };

                let mut id_pos = (fx_hash_u64(p.player_id) as usize) & id_mask;
                loop {
                    let s = &mut self.id_slots[id_pos];
                    if s.epoch != id_epoch {
                        s.player_id = p.player_id;
                        s.epoch = id_epoch;
                        s.hot_idx = dst as u32;
                        break;
                    }
                    if s.player_id == p.player_id {
                        self.has_duplicate_ids = true;
                        break;
                    }
                    id_pos = (id_pos + 1) & id_mask;
                }
            }

            // Pass 5: O(P) symmetric forward-only lower bound `nearest_other_d2` in compact 480B Vec<f32>
            // with branchless `f32::min` (`minss`).
            let outer_bound_d2 = self.flat_cell_size * self.flat_cell_size;
            if self.nearest_other_d2.len() < n {
                self.nearest_other_d2.resize(n, outer_bound_d2);
            } else {
                self.nearest_other_d2.truncate(n);
            }
            self.nearest_other_d2.fill(outer_bound_d2);
            let nearest = &mut self.nearest_other_d2;
            let targets = &self.targets;
            let flat_w = self.flat_w;
            let flat_h = self.flat_h;

            for &cell_u16 in &self.dirty_cells {
                let cell = cell_u16 as usize;
                let span = self.flat_spans[cell];
                let start = (span >> 16) as usize;
                let end = start + (span & 0xFFFF) as usize;

                for i in start..end {
                    let px = targets[i].position[0];
                    let pz = targets[i].position[2];
                    let mut min_i = nearest[i];
                    for j in (i + 1)..end {
                        let dx = targets[j].position[0] - px;
                        let dz = targets[j].position[2] - pz;
                        let d2 = dx * dx + dz * dz;
                        min_i = min_i.min(d2);
                        nearest[j] = nearest[j].min(d2);
                    }
                    nearest[i] = min_i;
                }

                let rx = cell & 63;
                let rz = cell >> 6;
                let mut fwd = [0u32; 4];
                let mut fwd_len = 0usize;
                if rx + 1 < flat_w && (self.row_masks[rz] & (1u64 << (rx + 1))) != 0 {
                    fwd[fwd_len] = self.flat_spans[cell + 1];
                    fwd_len += 1;
                }
                if rz + 1 < flat_h {
                    let next_row_mask = self.row_masks[rz + 1];
                    if next_row_mask != 0 {
                        let lo = rx.saturating_sub(1) as u32;
                        let hi = (rx + 1).min(flat_w - 1) as u32;
                        let mut cbits = next_row_mask & range_mask_u64(lo, hi);
                        let row_base = (rz + 1) << 6;
                        while cbits != 0 {
                            let qx = cbits.trailing_zeros() as usize;
                            cbits &= cbits - 1;
                            fwd[fwd_len] = self.flat_spans[row_base | qx];
                            fwd_len += 1;
                        }
                    }
                }
                for &nspan in &fwd[..fwd_len] {
                    let ns = (nspan >> 16) as usize;
                    let ne = ns + (nspan & 0xFFFF) as usize;
                    for i in start..end {
                        let px = targets[i].position[0];
                        let pz = targets[i].position[2];
                        let mut min_i = nearest[i];
                        for j in ns..ne {
                            let dx = targets[j].position[0] - px;
                            let dz = targets[j].position[2] - pz;
                            let d2 = dx * dx + dz * dz;
                            min_i = min_i.min(d2);
                            nearest[j] = nearest[j].min(d2);
                        }
                        nearest[i] = min_i;
                    }
                }
            }
            return;
        }

        // Fallback path (small player count <= 8, non-usable coords, or >4km spread).
        self.build_fallback(players, perception, n, needed);
    }

    #[cold]
    #[inline(never)]
    fn build_fallback(
        &mut self,
        players: &[AiPlayerTarget],
        perception: &Perception,
        n: usize,
        needed: usize,
    ) {
        self.targets.clear();
        if self.targets.capacity() < n {
            self.targets.reserve(n - self.targets.capacity());
        }
        let vis_empty = perception.visibility.is_empty();
        for (orig_idx, p) in players.iter().enumerate() {
            let [px, py, pz] = p.position;
            if !px.is_finite() || !py.is_finite() || !pz.is_finite() {
                continue;
            }
            let noise = p.noise_radius.max(0.0);
            let rear_noise = noise * 0.65;
            let visibility = if vis_empty {
                1.0
            } else {
                let v = perception.visibility.get(&p.player_id).copied().unwrap_or(1.0);
                if v != 1.0 {
                    self.all_vis_one = false;
                }
                v
            };
            self.targets.push(TargetHot {
                player_id: p.player_id,
                position: p.position,
                noise,
                noise_sq: noise * noise,
                rear_noise_sq: rear_noise * rear_noise,
                visibility,
                orig_idx: orig_idx as u32,
            });
        }
        self.nearest_other_d2.clear();
        self.nearest_other_d2
            .resize(n, if n == 1 { f32::INFINITY } else { 0.0 });

        let build_hash = self.grid_usable && n > 16;
        if build_hash {
            self.cell_epoch = self.cell_epoch.wrapping_add(1);
            if self.cell_slots.len() < needed {
                self.cell_slots.clear();
                self.cell_slots.resize(needed, CellSlot::default());
                self.cell_mask = needed - 1;
                self.cell_epoch = 1;
            } else if self.cell_epoch == 0 {
                self.cell_slots.fill(CellSlot::default());
                self.cell_epoch = 1;
            }
            if self.next.capacity() < n {
                self.next.reserve(n - self.next.capacity());
            }
        }
        let id_epoch = self.id_epoch;
        let id_mask = self.id_mask;
        let cell_epoch = self.cell_epoch;
        let cell_mask = self.cell_mask;

        for (hot_idx, t) in self.targets.iter().enumerate() {
            let mut id_pos = (fx_hash_u64(t.player_id) as usize) & id_mask;
            loop {
                let s = &mut self.id_slots[id_pos];
                if s.epoch != id_epoch {
                    s.player_id = t.player_id;
                    s.epoch = id_epoch;
                    s.hot_idx = hot_idx as u32;
                    break;
                }
                if s.player_id == t.player_id {
                    self.has_duplicate_ids = true;
                    break;
                }
                id_pos = (id_pos + 1) & id_mask;
            }

            if build_hash {
                let cx = fast_floor_i32(t.position[0] * INV_HASH_PLAYER_CELL_SIZE_M);
                let cz = fast_floor_i32(t.position[2] * INV_HASH_PLAYER_CELL_SIZE_M);
                let key = pack_cell_key(cx, cz);
                let mut slot_pos = (fx_hash_u64(key) as usize) & cell_mask;
                let prev_head = loop {
                    let s = &mut self.cell_slots[slot_pos];
                    if s.epoch != cell_epoch {
                        s.key = key;
                        s.epoch = cell_epoch;
                        s.head = hot_idx as u32;
                        break IDX_NONE;
                    }
                    if s.key == key {
                        let old = s.head;
                        s.head = hot_idx as u32;
                        break old;
                    }
                    slot_pos = (slot_pos + 1) & cell_mask;
                };
                self.next.push(prev_head);
            }
        }
    }

    #[inline(always)]
    pub(super) fn find_idx_by_id(&self, player_id: u64) -> Option<usize> {
        if self.targets.is_empty() {
            return None;
        }
        let epoch = self.id_epoch;
        let mut pos = (fx_hash_u64(player_id) as usize) & self.id_mask;
        loop {
            let s = &self.id_slots[pos];
            if s.epoch != epoch {
                return None;
            }
            if s.player_id == player_id {
                return Some(s.hot_idx as usize);
            }
            pos = (pos + 1) & self.id_mask;
        }
    }

    #[inline]
    pub(super) fn find_player_position(
        &self,
        player_id: u64,
        raw_players: &[AiPlayerTarget],
    ) -> Option<[f32; 3]> {
        if self.has_non_finite {
            return raw_players
                .iter()
                .find(|p| p.player_id == player_id)
                .map(|p| p.position);
        }
        self.find_idx_by_id(player_id)
            .and_then(|idx| self.targets.get(idx))
            .map(|t| t.position)
    }

    #[inline(always)]
    fn cell_head(&self, cx: i32, cz: i32) -> u32 {
        let key = pack_cell_key(cx, cz);
        let epoch = self.cell_epoch;
        let mut pos = (fx_hash_u64(key) as usize) & self.cell_mask;
        loop {
            let s = &self.cell_slots[pos];
            if s.epoch != epoch {
                return IDX_NONE;
            }
            if s.key == key {
                return s.head;
            }
            pos = (pos + 1) & self.cell_mask;
        }
    }
}

impl CreatureAiWorld {
    /// Replace stance multipliers with the current player snapshot. Defaults to standing.
    pub fn set_player_visibility(&mut self, values: impl IntoIterator<Item = (u64, f32)>) {
        self.perception.visibility.clear();
        self.perception
            .visibility
            .extend(values.into_iter().filter(|(_, v)| (0.0..=1.0).contains(v)));
    }

    pub fn add_smoke(&mut self, origin: [f32; 3]) {
        if !origin.iter().all(|v| v.is_finite()) {
            return;
        }
        if self.perception.smoke.len() >= 32 {
            self.perception.smoke.remove(0);
        }
        self.perception.smoke.push((origin, 25.));
        self.alert_noise(origin, 28., None);
    }

    /// Unattributed noises lure infected to a location. Never synthesize a player
    /// id or authorize a melee swing against a sound.
    pub fn alert_noise(
        &mut self,
        origin: [f32; 3],
        radius_m: f32,
        source_player_id: Option<u64>,
    ) -> usize {
        if !radius_m.is_finite() || radius_m <= 0. || !origin.iter().all(|v| v.is_finite()) {
            return 0;
        }
        let r2 = radius_m * radius_m;
        let mut count = 0;
        for a in &mut self.agents {
            if !a.alive {
                continue;
            }
            let dx = a.position[0] - origin[0];
            let dy = a.position[1] - origin[1];
            let dz = a.position[2] - origin[2];
            if dx * dx + dy * dy + dz * dz > r2 {
                continue;
            }
            if source_player_id.is_none()
                && (a.kind != CreatureKind::Infected || a.brain == AiBrainState::Attack)
            {
                continue;
            }
            a.target_player_id = source_player_id;
            a.last_known = Some(origin);
            a.aggro_memory_secs = if source_player_id.is_some() { 10. } else { 6. };
            if a.kind == CreatureKind::Infected {
                a.alert_level = if source_player_id.is_some() {
                    100.0
                } else {
                    a.alert_level.max(40.0)
                };
                a.alert_decay_delay_secs = 1.0;
            }
            a.brain = if a.kind.is_prey() {
                AiBrainState::Flee
            } else if source_player_id.is_some() {
                AiBrainState::Chase
            } else {
                AiBrainState::Alert
            };
            a.path_waypoints.clear();
            a.revision = self.revision + 1;
            count += 1;
        }
        if count > 0 {
            self.revision += 1;
        }
        count
    }
}

pub(super) struct Goal {
    pub player: Option<u64>,
    pub position: [f32; 3],
    pub distance_sq: f32,
}

struct BestTarget {
    player: Option<u64>,
    pos: [f32; 3],
    d2: f32,
    orig_idx: u32,
    sorted_idx: u32,
}

#[derive(Clone, Copy)]
struct SenseCtx<'a> {
    x: f32,
    y: f32,
    z: f32,
    yaw: f32,
    base: f32,
    infected: bool,
    all_vis_one: bool,
    perception: &'a Perception,
    colliders: Option<&'a StaticBuildingColliderIndex>,
    nav: Option<&'a DetourNavMesh>,
    closed: &'a [[f32; 3]],
    open: &'a [[f32; 3]],
}

#[inline(always)]
fn passes_world_los<const HAS_WORLD_GEO: bool>(
    ctx: &SenseCtx<'_>,
    p: &TargetHot,
    distance: f32,
    contact: bool,
) -> bool {
    if !HAS_WORLD_GEO {
        return true;
    }
    let agent_pos = [ctx.x, ctx.y, ctx.z];
    if ctx.infected && !contact && ctx.perception.obscured(agent_pos, p.position) {
        return false;
    }
    if ctx.colliders.is_some_and(|sc| {
        let [px, py, pz] = p.position;
        let eye = [ctx.x, ctx.y + 1.4, ctx.z];
        let target = [px, py + 1.4 * p.visibility, pz];
        if distance <= 12.
            && ctx.nav.is_some_and(|nm| {
                nm.is_walkable_segment_clear(agent_pos, p.position, ctx.closed, ctx.open)
            })
        {
            sc.mesh_occludes(eye, target)
        } else {
            sc.segment_intersects_static(eye, target)
        }
    }) {
        return false;
    }
    true
}

#[inline(always)]
fn effective_audible<const HAS_WORLD_GEO: bool>(
    ctx: &SenseCtx<'_>,
    p: &TargetHot,
    d3_sq: f32,
    max_sq: f32,
) -> bool {
    if d3_sq > max_sq {
        return false;
    }
    if !HAS_WORLD_GEO || d3_sq <= max_sq * 0.1225 {
        return true;
    }
    // Solid static walls muffle sound to 35% range (`0.35^2 = 0.1225`); smoke does not muffle sound.
    !ctx.colliders.is_some_and(|sc| {
        let [px, py, pz] = p.position;
        sc.segment_intersects_static(
            [ctx.x, ctx.y + 1.4, ctx.z],
            [px, py + 1.4 * p.visibility, pz],
        )
    })
}

#[inline(always)]
fn eval_remembered<const HAS_WORLD_GEO: bool>(
    ctx: &SenseCtx<'_>,
    p: &TargetHot,
    s_idx: usize,
    has_memory: bool,
    is_fresh_hit_mode: bool,
    fwd_vec: &mut Option<(f32, f32)>,
    computed_new_trig: &mut bool,
    best: &mut BestTarget,
) {
    let [px, py, pz] = p.position;
    let dx = px - ctx.x;
    let dz = pz - ctx.z;
    let d2 = dx * dx + dz * dz;
    if !(d2 < best.d2 || (d2 == best.d2 && p.orig_idx < best.orig_idx)) {
        return;
    }
    let detect_r = ctx.base + p.noise;
    if !is_fresh_hit_mode && d2 > detect_r * detect_r {
        return;
    }
    if is_fresh_hit_mode {
        best.player = Some(p.player_id);
        best.pos = p.position;
        best.d2 = d2;
        best.orig_idx = p.orig_idx;
        best.sorted_idx = s_idx as u32;
        return;
    }
    let dy = py - ctx.y;
    let d3_sq = d2 + dy * dy;
    let hear_rear = effective_audible::<HAS_WORLD_GEO>(ctx, p, d3_sq, p.rear_noise_sq);
    let hear_main = effective_audible::<HAS_WORLD_GEO>(ctx, p, d3_sq, p.noise_sq);
    if hear_rear || (!ctx.infected && hear_main) {
        best.player = Some(p.player_id);
        best.pos = p.position;
        best.d2 = d2;
        best.orig_idx = p.orig_idx;
        best.sorted_idx = s_idx as u32;
        return;
    }
    let (fx, fz) = *fwd_vec.get_or_insert_with(|| {
        *computed_new_trig = true;
        fast_sin_cos(ctx.yaw)
    });
    let dot = dx * fx + dz * fz;
    let maybe_audible = ctx.infected && hear_main;
    if maybe_audible && dot >= 0.0 {
        best.player = Some(p.player_id);
        best.pos = p.position;
        best.d2 = d2;
        best.orig_idx = p.orig_idx;
        best.sorted_idx = s_idx as u32;
        return;
    }
    if !maybe_audible && ctx.infected && d2 > 4.0 && !has_memory && dot < 0.0 {
        return;
    }
    let distance = d2.sqrt();
    let forward = dot / distance.max(0.001);
    if maybe_audible && forward >= -0.5 {
        best.player = Some(p.player_id);
        best.pos = p.position;
        best.d2 = d2;
        best.orig_idx = p.orig_idx;
        best.sorted_idx = s_idx as u32;
        return;
    }
    let contact = distance <= 2.;
    let in_cone = !ctx.infected || contact || forward >= if has_memory { -0.5 } else { 0.342 };
    if !in_cone {
        return;
    }
    if !ctx.all_vis_one && !(contact || distance <= detect_r * p.visibility) {
        return;
    }
    if dy.abs() > 3. + distance * 0.6 {
        return;
    }
    if !passes_world_los::<HAS_WORLD_GEO>(ctx, p, distance, contact) {
        return;
    }
    best.player = Some(p.player_id);
    best.pos = p.position;
    best.d2 = d2;
    best.orig_idx = p.orig_idx;
    best.sorted_idx = s_idx as u32;
}

#[inline(always)]
fn eval_other<const HAS_WORLD_GEO: bool>(
    ctx: &SenseCtx<'_>,
    p: &TargetHot,
    s_idx: usize,
    fwd_vec: &mut Option<(f32, f32)>,
    computed_new_trig: &mut bool,
    best: &mut BestTarget,
) {
    let [px, py, pz] = p.position;
    let dx = px - ctx.x;
    let dz = pz - ctx.z;
    let d2 = dx * dx + dz * dz;
    if !(d2 < best.d2 || (d2 == best.d2 && p.orig_idx < best.orig_idx)) {
        return;
    }
    let detect_r = ctx.base + p.noise;
    if d2 > detect_r * detect_r {
        return;
    }
    let dy = py - ctx.y;
    let d3_sq = d2 + dy * dy;
    // Short-circuit 1: audible regardless of facing angle (no sqrt, no sin_cos).
    let hear_rear = effective_audible::<HAS_WORLD_GEO>(ctx, p, d3_sq, p.rear_noise_sq);
    let hear_main = effective_audible::<HAS_WORLD_GEO>(ctx, p, d3_sq, p.noise_sq);
    if hear_rear || (!ctx.infected && hear_main) {
        best.player = Some(p.player_id);
        best.pos = p.position;
        best.d2 = d2;
        best.orig_idx = p.orig_idx;
        best.sorted_idx = s_idx as u32;
        return;
    }
    let maybe_audible = ctx.infected && hear_main;
    if !maybe_audible && !ctx.all_vis_one && d2 > 4.0 {
        let vis_r = detect_r * p.visibility;
        if d2 > vis_r * vis_r {
            return;
        }
    }
    let (fx, fz) = *fwd_vec.get_or_insert_with(|| {
        *computed_new_trig = true;
        fast_sin_cos(ctx.yaw)
    });
    let dot = dx * fx + dz * fz;
    if maybe_audible && dot >= 0.0 {
        best.player = Some(p.player_id);
        best.pos = p.position;
        best.d2 = d2;
        best.orig_idx = p.orig_idx;
        best.sorted_idx = s_idx as u32;
        return;
    }
    // Conservative squared cone reject (0.116 < 0.342^2) skips sqrt/div for ~61% of non-audible candidates.
    if !maybe_audible && ctx.infected && d2 > 4.0 && (dot < 0.0 || dot * dot < 0.116 * d2) {
        return;
    }
    let distance = d2.sqrt();
    let forward = dot / distance.max(0.001);
    if maybe_audible && forward >= -0.5 {
        best.player = Some(p.player_id);
        best.pos = p.position;
        best.d2 = d2;
        best.orig_idx = p.orig_idx;
        best.sorted_idx = s_idx as u32;
        return;
    }
    let contact = distance <= 2.;
    if ctx.infected && !contact && forward < 0.342 {
        return;
    }
    if !ctx.all_vis_one && !(contact || distance <= detect_r * p.visibility) {
        return;
    }
    if dy.abs() > 3. + distance * 0.6 {
        return;
    }
    if !passes_world_los::<HAS_WORLD_GEO>(ctx, p, distance, contact) {
        return;
    }
    best.player = Some(p.player_id);
    best.pos = p.position;
    best.d2 = d2;
    best.orig_idx = p.orig_idx;
    best.sorted_idx = s_idx as u32;
}

#[derive(Clone, Copy)]
struct InfectedBestStim {
    player: Option<u64>,
    pos: [f32; 3],
    d2: f32,
    orig_idx: u32,
    sorted_idx: u32,
    gain_per_sec: f32,
    instant_aggro: bool,
}

impl Default for InfectedBestStim {
    fn default() -> Self {
        Self {
            player: None,
            pos: [0.0; 3],
            d2: f32::INFINITY,
            orig_idx: u32::MAX,
            sorted_idx: u32::MAX,
            gain_per_sec: 0.0,
            instant_aggro: false,
        }
    }
}

/// Vanilla DayZ `1.30` `CfgAIBehaviours.Infected` (`TargetSystemDZBase` + `AlertSystem`) stimulus evaluator.
#[inline]
#[allow(clippy::too_many_arguments)]
fn eval_infected_stimulus<const HAS_WORLD_GEO: bool>(
    ctx: &SenseCtx<'_>,
    p: &TargetHot,
    s_idx: usize,
    is_fresh_hit_mode: bool,
    already_aggro: bool,
    fwd_vec: &mut Option<(f32, f32)>,
    computed_new_trig: &mut bool,
    best: &mut InfectedBestStim,
) {
    let [px, py, pz] = p.position;
    let dx = px - ctx.x;
    let dz = pz - ctx.z;
    let d2 = dx * dx + dz * dz;
    if is_fresh_hit_mode {
        best.player = Some(p.player_id);
        best.pos = p.position;
        best.d2 = d2;
        best.orig_idx = p.orig_idx;
        best.sorted_idx = s_idx as u32;
        best.gain_per_sec = 1000.0;
        best.instant_aggro = true;
        return;
    }
    let vis_max_r = (40.0 * p.visibility).max(2.5);
    let max_r = vis_max_r.max(p.noise);
    if d2 > max_r * max_r {
        return;
    }
    let dy = py - ctx.y;
    let d3_sq = d2 + dy * dy;

    // 1. Audio stimulus (`NoiseSystemParams`, muffled to 35% through solid walls).
    let mut noise_gain = 0.0f32;
    let mut instant_aggro = false;
    if p.noise > 0.0 && effective_audible::<HAS_WORLD_GEO>(ctx, p, d3_sq, p.noise_sq) {
        if p.noise >= 30.0 {
            instant_aggro = true;
            noise_gain = 1000.0;
        } else {
            let d3 = d3_sq.sqrt();
            let closeness = (1.0 - d3 / p.noise).clamp(0.0, 1.0);
            noise_gain = closeness * p.noise * 4.5;
        }
    }

    // 2. Visual stimulus (`TargetSystemDZBase`: proximity 2.5m 360°, main cone 40m / 1.0 rad, peripheral 20m / 2.3 rad).
    let mut vis_gain = 0.0f32;
    if d2 <= vis_max_r * vis_max_r {
        let dist = d2.sqrt();
        if dy.abs() <= 3.0 + dist * 0.6 {
            let contact = dist <= 2.5;
            let mut raw_vis = 0.0f32;
            if contact {
                raw_vis = 2.0 * (1.0 - dist / 5.0).max(0.5);
            } else {
                let (fx, fz) = *fwd_vec.get_or_insert_with(|| {
                    *computed_new_trig = true;
                    fast_sin_cos(ctx.yaw)
                });
                let forward = (dx * fx + dz * fz) / dist.max(0.001);
                if already_aggro && dist <= 12.0 && forward >= -0.5 {
                    raw_vis = 1.0 * p.visibility.max(0.35);
                } else if forward >= 0.85 {
                    let close_r = (10.0 * p.visibility).max(2.5);
                    let vis_scale = p.visibility.max(0.35);
                    raw_vis = if dist <= close_r {
                        1.5 * vis_scale
                    } else {
                        let t = ((vis_max_r - dist) / (vis_max_r - close_r).max(1.0)).clamp(0.0, 1.0);
                        (0.15 + 0.85 * t) * vis_scale
                    };
                } else if forward >= 0.40 {
                    let periph_r = (20.0 * p.visibility).max(2.5);
                    if dist <= periph_r {
                        let t = ((periph_r - dist) / periph_r).clamp(0.0, 1.0);
                        raw_vis = 0.55 * (0.15 + 0.85 * t) * p.visibility.max(0.35);
                    }
                }
            }
            if raw_vis > 0.0 && passes_world_los::<HAS_WORLD_GEO>(ctx, p, dist, contact) {
                // `AlertSystem.visionToAlertMultiplier = 20.0`; sprinting movement boosts detection.
                let move_mult = if p.noise >= 12.0 { 1.4 } else { 1.0 };
                vis_gain = raw_vis * 20.0 * move_mult;
            }
        }
    }

    let gain = noise_gain + vis_gain;
    if gain <= 0.0 && !instant_aggro {
        return;
    }
    let better = best.player.is_none()
        || (instant_aggro && !best.instant_aggro)
        || (instant_aggro == best.instant_aggro
            && (gain > best.gain_per_sec + 1e-4
                || ((gain - best.gain_per_sec).abs() <= 1e-4
                    && (d2 < best.d2 - 1e-4
                        || ((d2 - best.d2).abs() <= 1e-4 && p.orig_idx < best.orig_idx)))));
    if better {
        best.player = Some(p.player_id);
        best.pos = p.position;
        best.d2 = d2;
        best.orig_idx = p.orig_idx;
        best.sorted_idx = s_idx as u32;
        best.gain_per_sec = gain;
        best.instant_aggro = instant_aggro;
    }
}

#[cold]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn sense_infected_hash_fallback<const HAS_WORLD_GEO: bool>(
    player_index: &PlayerSpatialIndex,
    ctx: &SenseCtx<'_>,
    max_r: f32,
    already_aggro: bool,
    fwd_vec: &mut Option<(f32, f32)>,
    computed_new_trig: &mut bool,
    best: &mut InfectedBestStim,
) {
    let x = ctx.x;
    let z = ctx.z;
    if !player_index.grid_usable
        || player_index.targets.len() <= 16
        || x.abs() > COORD_GRID_LIMIT
        || z.abs() > COORD_GRID_LIMIT
    {
        for (idx, hot) in player_index.targets.iter().enumerate() {
            eval_infected_stimulus::<HAS_WORLD_GEO>(
                ctx,
                hot,
                idx,
                false,
                already_aggro,
                fwd_vec,
                computed_new_trig,
                best,
            );
        }
        return;
    }
    let pad = (x.abs().max(z.abs()) * 1e-5).max(0.125);
    let q_r = max_r + pad;
    let min_cx = fast_floor_i32((x - q_r) * INV_HASH_PLAYER_CELL_SIZE_M);
    let max_cx = fast_floor_i32((x + q_r) * INV_HASH_PLAYER_CELL_SIZE_M);
    let min_cz = fast_floor_i32((z - q_r) * INV_HASH_PLAYER_CELL_SIZE_M);
    let max_cz = fast_floor_i32((z + q_r) * INV_HASH_PLAYER_CELL_SIZE_M);
    let span_x = (i64::from(max_cx) - i64::from(min_cx) + 1).max(0) as usize;
    let span_z = (i64::from(max_cz) - i64::from(min_cz) + 1).max(0) as usize;
    if span_x.saturating_mul(span_z) >= player_index.targets.len() {
        for (idx, hot) in player_index.targets.iter().enumerate() {
            eval_infected_stimulus::<HAS_WORLD_GEO>(
                ctx,
                hot,
                idx,
                false,
                already_aggro,
                fwd_vec,
                computed_new_trig,
                best,
            );
        }
        return;
    }
    for cz in min_cz..=max_cz {
        for cx in min_cx..=max_cx {
            let mut idx = player_index.cell_head(cx, cz);
            while idx != IDX_NONE {
                eval_infected_stimulus::<HAS_WORLD_GEO>(
                    ctx,
                    &player_index.targets[idx as usize],
                    idx as usize,
                    false,
                    already_aggro,
                    fwd_vec,
                    computed_new_trig,
                    best,
                );
                idx = player_index.next[idx as usize];
            }
        }
    }
}

#[cold]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn sense_duplicate_target<const HAS_WORLD_GEO: bool>(
    player_index: &PlayerSpatialIndex,
    ctx: &SenseCtx<'_>,
    pid: u64,
    has_memory: bool,
    is_fresh_hit_mode: bool,
    fwd_vec: &mut Option<(f32, f32)>,
    computed_new_trig: &mut bool,
    best: &mut BestTarget,
) {
    for (idx, hot) in player_index.targets.iter().enumerate() {
        if hot.player_id == pid {
            eval_remembered::<HAS_WORLD_GEO>(
                ctx,
                hot,
                idx,
                has_memory,
                is_fresh_hit_mode,
                fwd_vec,
                computed_new_trig,
                best,
            );
        }
    }
}

#[cold]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn sense_step2_fallback<const HAS_WORLD_GEO: bool>(
    player_index: &PlayerSpatialIndex,
    ctx: &SenseCtx<'_>,
    eff_r: f32,
    fwd_vec: &mut Option<(f32, f32)>,
    computed_new_trig: &mut bool,
    best: &mut BestTarget,
) {
    let x = ctx.x;
    let z = ctx.z;
    if !player_index.grid_usable
        || player_index.targets.len() <= 16
        || x.abs() > COORD_GRID_LIMIT
        || z.abs() > COORD_GRID_LIMIT
    {
        for (idx, hot) in player_index.targets.iter().enumerate() {
            eval_other::<HAS_WORLD_GEO>(ctx, hot, idx, fwd_vec, computed_new_trig, best);
        }
        return;
    }

    let pad = (x.abs().max(z.abs()) * 1e-5).max(0.125);
    let q_r = eff_r + pad;
    let min_cx = fast_floor_i32((x - q_r) * INV_HASH_PLAYER_CELL_SIZE_M);
    let max_cx = fast_floor_i32((x + q_r) * INV_HASH_PLAYER_CELL_SIZE_M);
    let min_cz = fast_floor_i32((z - q_r) * INV_HASH_PLAYER_CELL_SIZE_M);
    let max_cz = fast_floor_i32((z + q_r) * INV_HASH_PLAYER_CELL_SIZE_M);
    let span_x = (i64::from(max_cx) - i64::from(min_cx) + 1).max(0) as usize;
    let span_z = (i64::from(max_cz) - i64::from(min_cz) + 1).max(0) as usize;
    if span_x.saturating_mul(span_z) >= player_index.targets.len() {
        for (idx, hot) in player_index.targets.iter().enumerate() {
            eval_other::<HAS_WORLD_GEO>(ctx, hot, idx, fwd_vec, computed_new_trig, best);
        }
        return;
    }

    let cx0 = fast_floor_i32(x * INV_HASH_PLAYER_CELL_SIZE_M);
    let cz0 = fast_floor_i32(z * INV_HASH_PLAYER_CELL_SIZE_M);
    if cx0 >= min_cx && cx0 <= max_cx && cz0 >= min_cz && cz0 <= max_cz {
        let mut idx = player_index.cell_head(cx0, cz0);
        while idx != IDX_NONE {
            eval_other::<HAS_WORLD_GEO>(
                ctx,
                &player_index.targets[idx as usize],
                idx as usize,
                fwd_vec,
                computed_new_trig,
                best,
            );
            idx = player_index.next[idx as usize];
        }
    }
    for cz in min_cz..=max_cz {
        let raw_dz = if cz > cz0 {
            (cz as f32) * HASH_PLAYER_CELL_SIZE_M - z
        } else if cz < cz0 {
            z - ((cz + 1) as f32) * HASH_PLAYER_CELL_SIZE_M
        } else {
            0.0
        };
        let cell_dz = (raw_dz - pad).max(0.0);
        let cell_dz_sq = cell_dz * cell_dz;
        if best.d2.is_finite() && cell_dz_sq > best.d2 {
            continue;
        }
        for cx in min_cx..=max_cx {
            if cx == cx0 && cz == cz0 {
                continue;
            }
            if best.d2.is_finite() {
                let raw_dx = if cx > cx0 {
                    (cx as f32) * HASH_PLAYER_CELL_SIZE_M - x
                } else if cx < cx0 {
                    x - ((cx + 1) as f32) * HASH_PLAYER_CELL_SIZE_M
                } else {
                    0.0
                };
                let cell_dx = (raw_dx - pad).max(0.0);
                if cell_dx * cell_dx + cell_dz_sq > best.d2 {
                    continue;
                }
            }
            let mut idx = player_index.cell_head(cx, cz);
            while idx != IDX_NONE {
                eval_other::<HAS_WORLD_GEO>(
                    ctx,
                    &player_index.targets[idx as usize],
                    idx as usize,
                    fwd_vec,
                    computed_new_trig,
                    best,
                );
                idx = player_index.next[idx as usize];
            }
        }
    }
}

impl CreatureAgent {
    #[cfg(test)]
    #[allow(clippy::too_many_arguments)]
    pub(super) fn sense_indexed(
        &mut self,
        player_index: &PlayerSpatialIndex,
        perception: &Perception,
        dt: f32,
        colliders: Option<&StaticBuildingColliderIndex>,
        nav: Option<&DetourNavMesh>,
        closed: &[[f32; 3]],
        open: &[[f32; 3]],
    ) -> Option<Goal> {
        self.sense_indexed_ex::<true>(player_index, perception, dt, colliders, nav, closed, open)
    }

    #[inline]
    #[allow(clippy::too_many_arguments)]
    pub(super) fn sense_indexed_ex<const HAS_WORLD_GEO: bool>(
        &mut self,
        player_index: &PlayerSpatialIndex,
        perception: &Perception,
        dt: f32,
        colliders: Option<&StaticBuildingColliderIndex>,
        nav: Option<&DetourNavMesh>,
        closed: &[[f32; 3]],
        open: &[[f32; 3]],
    ) -> Option<Goal> {
        let [x, y, z] = self.position;
        let infected = self.kind == CreatureKind::Infected;
        if infected {
            let mut best = InfectedBestStim::default();
            if !player_index.targets.is_empty() && fast_is_finite(x) && fast_is_finite(z) {
                let has_memory = self.aggro_memory_secs > 0.;
                let is_fresh_hit_mode = has_memory && self.last_known.is_none();
                let yaw = self.yaw_radians;
                let yaw_bits = yaw.to_bits();
                let ctx = SenseCtx {
                    x,
                    y,
                    z,
                    yaw,
                    base: 40.0,
                    infected: true,
                    all_vis_one: player_index.all_vis_one,
                    perception,
                    colliders,
                    nav,
                    closed,
                    open,
                };
                let mut fwd_vec: Option<(f32, f32)> = if yaw_bits == self.cached_yaw_bits {
                    Some((self.cached_sin, self.cached_cos))
                } else {
                    None
                };
                let mut computed_new_trig = false;
                let max_r = 40.0_f32.max(player_index.max_noise);
                let in_bbox = x + max_r >= player_index.min_x
                    && x - max_r <= player_index.max_x
                    && z + max_r >= player_index.min_z
                    && z - max_r <= player_index.max_z;
                let already_aggro =
                    matches!(self.brain, AiBrainState::Chase | AiBrainState::Attack);
                if is_fresh_hit_mode
                    && let Some(pid) = self.target_player_id
                    && let Some(idx) = player_index.find_idx_by_id(pid)
                {
                    eval_infected_stimulus::<HAS_WORLD_GEO>(
                        &ctx,
                        &player_index.targets[idx],
                        idx,
                        true,
                        already_aggro,
                        &mut fwd_vec,
                        &mut computed_new_trig,
                        &mut best,
                    );
                } else if in_bbox {
                    if player_index.flat_active
                        && x.abs() <= COORD_GRID_LIMIT
                        && z.abs() <= COORD_GRID_LIMIT
                    {
                        let pad = (x.abs().max(z.abs()) * 1e-5).max(0.125);
                        let q_r = max_r + pad;
                        let inv_cs = player_index.flat_inv_cell_size;
                        let ox = player_index.flat_origin_x;
                        let oz = player_index.flat_origin_z;
                        let hi_x_f = (x + q_r - ox) * inv_cs;
                        let hi_z_f = (z + q_r - oz) * inv_cs;
                        if hi_x_f >= 0.0 && hi_z_f >= 0.0 {
                            let max_rx_lim = (player_index.flat_w - 1) as u32;
                            let max_rz_lim = (player_index.flat_h - 1) as u32;
                            let min_rx = (((x - q_r - ox) * inv_cs).max(0.0) as u32).min(max_rx_lim);
                            let max_rx = (hi_x_f as u32).min(max_rx_lim);
                            let min_rz = (((z - q_r - oz) * inv_cs).max(0.0) as u32).min(max_rz_lim);
                            let max_rz = (hi_z_f as u32).min(max_rz_lim);
                            let mut rbits =
                                player_index.nonempty_rows & range_mask_u64(min_rz, max_rz);
                            let col_mask = range_mask_u64(min_rx, max_rx);
                            while rbits != 0 {
                                let rz = rbits.trailing_zeros() as usize;
                                rbits &= rbits - 1;
                                let mut cbits = player_index.row_masks[rz] & col_mask;
                                while cbits != 0 {
                                    let rx = cbits.trailing_zeros() as usize;
                                    cbits &= cbits - 1;
                                    let span = player_index.flat_spans[(rz << 6) | rx];
                                    let start = (span >> 16) as usize;
                                    let len = (span & 0xFFFF) as usize;
                                    for (off, hot) in
                                        player_index.targets[start..start + len].iter().enumerate()
                                    {
                                        eval_infected_stimulus::<HAS_WORLD_GEO>(
                                            &ctx,
                                            hot,
                                            start + off,
                                            false,
                                            already_aggro,
                                            &mut fwd_vec,
                                            &mut computed_new_trig,
                                            &mut best,
                                        );
                                    }
                                }
                            }
                        }
                    } else {
                        sense_infected_hash_fallback::<HAS_WORLD_GEO>(
                            player_index,
                            &ctx,
                            max_r,
                            already_aggro,
                            &mut fwd_vec,
                            &mut computed_new_trig,
                            &mut best,
                        );
                    }
                }
                if computed_new_trig
                    && let Some((s, c)) = fwd_vec
                {
                    self.cached_yaw_bits = yaw_bits;
                    self.cached_sin = s;
                    self.cached_cos = c;
                }
            }

            if let Some(pid) = best.player {
                if best.instant_aggro {
                    self.alert_level = 100.0;
                } else {
                    self.alert_level = (self.alert_level + best.gain_per_sec * dt).min(100.0);
                }
                self.alert_decay_delay_secs = 1.0;
                if self.target_hint_idx != best.sorted_idx {
                    self.target_hint_idx = best.sorted_idx;
                }
                self.target_player_id = Some(pid);
                self.last_known = Some(best.pos);
                let already_aggro =
                    matches!(self.brain, AiBrainState::Chase | AiBrainState::Attack);
                if self.alert_level >= 80.0 || (already_aggro && self.alert_level >= 20.0) {
                    self.aggro_memory_secs = 10.0;
                    return Some(Goal {
                        player: Some(pid),
                        position: best.pos,
                        distance_sq: best.d2,
                    });
                }
                if self.alert_level >= 20.0 {
                    self.aggro_memory_secs = self.aggro_memory_secs.max(4.0);
                    return Some(Goal {
                        player: None,
                        position: best.pos,
                        distance_sq: best.d2,
                    });
                }
                return None;
            }

            if self.alert_decay_delay_secs > 0.0 {
                self.alert_decay_delay_secs = (self.alert_decay_delay_secs - dt).max(0.0);
            } else {
                let drop_speed = if self.alert_level > 20.0 { 2.5 } else { 1.0 };
                self.alert_level = (self.alert_level - drop_speed * dt).max(0.0);
            }
            self.aggro_memory_secs = (self.aggro_memory_secs - dt).max(0.);
            let position = self.last_known?;
            let dx = position[0] - x;
            let dz = position[2] - z;
            let distance_sq = dx * dx + dz * dz;
            if self.aggro_memory_secs <= 0. || distance_sq < 0.6 * 0.6 {
                self.last_known = None;
                return None;
            }
            return Some(Goal {
                player: None,
                position,
                distance_sq,
            });
        }
        if !player_index.targets.is_empty() && fast_is_finite(x) && fast_is_finite(z) {
            let base = self.kind.awareness_radius();
            let has_memory = self.aggro_memory_secs > 0.;
            let target_pid = self.target_player_id;
            let is_fresh_hit_mode = has_memory && self.last_known.is_none();
            let yaw = self.yaw_radians;
            let yaw_bits = yaw.to_bits();

            let ctx = SenseCtx {
                x,
                y,
                z,
                yaw,
                base,
                infected: false,
                all_vis_one: player_index.all_vis_one,
                perception,
                colliders,
                nav,
                closed,
                open,
            };

            let mut best = BestTarget {
                player: None,
                pos: [0.0; 3],
                d2: f32::INFINITY,
                orig_idx: 0,
                sorted_idx: u32::MAX,
            };
            let mut fwd_vec: Option<(f32, f32)> = if yaw_bits == self.cached_yaw_bits {
                Some((self.cached_sin, self.cached_cos))
            } else {
                None
            };
            let mut computed_new_trig = false;

            // 1. O(1) fast-path for existing `target_player_id` (0-hash hint check on 98%+ of ticks).
            let mut evaluated_idx = usize::MAX;
            let mut skip_step2 = false;
            if let Some(pid) = target_pid {
                if !player_index.has_duplicate_ids {
                    let hint = self.target_hint_idx as usize;
                    let found_idx = if let Some(hot) = player_index.targets.get(hint)
                        && hot.player_id == pid
                    {
                        Some(hint)
                    } else {
                        player_index.find_idx_by_id(pid)
                    };
                    if let Some(idx) = found_idx {
                        evaluated_idx = idx;
                        let hot = &player_index.targets[idx];
                        eval_remembered::<HAS_WORLD_GEO>(
                            &ctx,
                            hot,
                            idx,
                            has_memory,
                            is_fresh_hit_mode,
                            &mut fwd_vec,
                            &mut computed_new_trig,
                            &mut best,
                        );
                        // Triangle inequality early exit: if `2 * dist(A, P) < R_iso(P)` (with
                        // conservative 4.02 factor), no other player Q != P can have d2(A, Q) <= d2(A, P).
                        if best.player.is_some()
                            && best.d2 * 4.02 < player_index.nearest_other_d2[idx]
                        {
                            skip_step2 = true;
                        }
                    }
                } else {
                    sense_duplicate_target::<HAS_WORLD_GEO>(
                        player_index,
                        &ctx,
                        pid,
                        has_memory,
                        is_fresh_hit_mode,
                        &mut fwd_vec,
                        &mut computed_new_trig,
                        &mut best,
                    );
                }
            }

            // 2. Spatial range query for all other players within `min(base + max_noise, best_dist)`.
            if !skip_step2 {
                let started_with_best = best.player.is_some();
                let max_r = base + player_index.max_noise;
                let eff_r = if started_with_best {
                    max_r.min(best.d2.sqrt())
                } else {
                    max_r
                };
                let in_bbox = x + eff_r >= player_index.min_x
                    && x - eff_r <= player_index.max_x
                    && z + eff_r >= player_index.min_z
                    && z - eff_r <= player_index.max_z;

                if in_bbox {
                    if player_index.flat_active
                        && x.abs() <= COORD_GRID_LIMIT
                        && z.abs() <= COORD_GRID_LIMIT
                    {
                        let pad = (x.abs().max(z.abs()) * 1e-5).max(0.125);
                        let q_r = eff_r + pad;
                        let cs = player_index.flat_cell_size;
                        let inv_cs = player_index.flat_inv_cell_size;
                        let ox = player_index.flat_origin_x;
                        let oz = player_index.flat_origin_z;
                        let hi_x_f = (x + q_r - ox) * inv_cs;
                        let hi_z_f = (z + q_r - oz) * inv_cs;
                        if hi_x_f >= 0.0 && hi_z_f >= 0.0 {
                            let max_rx_lim = (player_index.flat_w - 1) as u32;
                            let max_rz_lim = (player_index.flat_h - 1) as u32;
                            let min_rx = (((x - q_r - ox) * inv_cs).max(0.0) as u32).min(max_rx_lim);
                            let max_rx = (hi_x_f as u32).min(max_rx_lim);
                            let min_rz = (((z - q_r - oz) * inv_cs).max(0.0) as u32).min(max_rz_lim);
                            let max_rz = (hi_z_f as u32).min(max_rz_lim);
                            let mut rbits =
                                player_index.nonempty_rows & range_mask_u64(min_rz, max_rz);
                            if rbits != 0 {
                                let col_mask = range_mask_u64(min_rx, max_rx);
                                let rel_x = x - ox;
                                let rel_z = z - oz;
                                let (rx0_i, rz0_i) = if started_with_best {
                                    (fast_floor_i32(rel_x * inv_cs), fast_floor_i32(rel_z * inv_cs))
                                } else {
                                    (0, 0)
                                };

                                while rbits != 0 {
                                    let rz = rbits.trailing_zeros() as usize;
                                    rbits &= rbits - 1;
                                    let mut cbits = player_index.row_masks[rz] & col_mask;
                                    if cbits == 0 {
                                        continue;
                                    }
                                    let cell_dz_sq = if started_with_best {
                                        let rz_i = rz as i32;
                                        if rz_i != rz0_i {
                                            let raw_dz = if rz_i > rz0_i {
                                                (rz_i as f32) * cs - rel_z
                                            } else {
                                                rel_z - ((rz_i + 1) as f32) * cs
                                            };
                                            let cell_dz = (raw_dz - pad).max(0.0);
                                            let sq = cell_dz * cell_dz;
                                            if sq > best.d2 {
                                                continue;
                                            }
                                            sq
                                        } else {
                                            0.0
                                        }
                                    } else {
                                        0.0
                                    };
                                    while cbits != 0 {
                                        let rx = cbits.trailing_zeros() as usize;
                                        cbits &= cbits - 1;
                                        let cell = (rz << 6) | rx;
                                        let span = player_index.flat_spans[cell];
                                        let start = (span >> 16) as usize;
                                        let len = (span & 0xFFFF) as usize;
                                        if len == 1 && start == evaluated_idx {
                                            continue;
                                        }
                                        if started_with_best {
                                            let rx_i = rx as i32;
                                            if rx_i != rx0_i {
                                                let raw_dx = if rx_i > rx0_i {
                                                    (rx_i as f32) * cs - rel_x
                                                } else {
                                                    rel_x - ((rx_i + 1) as f32) * cs
                                                };
                                                let cell_dx = (raw_dx - pad).max(0.0);
                                                if cell_dx * cell_dx + cell_dz_sq > best.d2 {
                                                    continue;
                                                }
                                            }
                                        }
                                        for (off, hot) in player_index.targets[start..start + len]
                                            .iter()
                                            .enumerate()
                                        {
                                            eval_other::<HAS_WORLD_GEO>(
                                                &ctx,
                                                hot,
                                                start + off,
                                                &mut fwd_vec,
                                                &mut computed_new_trig,
                                                &mut best,
                                            );
                                        }
                                    }
                                }
                            }
                        }
                    } else {
                        sense_step2_fallback::<HAS_WORLD_GEO>(
                            player_index,
                            &ctx,
                            eff_r,
                            &mut fwd_vec,
                            &mut computed_new_trig,
                            &mut best,
                        );
                    }
                }
            }

            if computed_new_trig
                && let Some((s, c)) = fwd_vec
            {
                self.cached_yaw_bits = yaw_bits;
                self.cached_sin = s;
                self.cached_cos = c;
            }

            if best.player.is_some() {
                if self.target_hint_idx != best.sorted_idx {
                    self.target_hint_idx = best.sorted_idx;
                }
                self.target_player_id = best.player;
                self.last_known = Some(best.pos);
                self.aggro_memory_secs = 12.;
                return Some(Goal {
                    player: best.player,
                    position: best.pos,
                    distance_sq: best.d2,
                });
            }
        }

        self.aggro_memory_secs = (self.aggro_memory_secs - dt).max(0.);
        let position = self.last_known?;
        let dx = position[0] - x;
        let dz = position[2] - z;
        let distance_sq = dx * dx + dz * dz;
        if self.aggro_memory_secs <= 0. || (!self.kind.is_prey() && distance_sq < 0.6 * 0.6) {
            self.last_known = None;
            return None;
        }
        Some(Goal {
            player: None,
            position,
            distance_sq,
        })
    }
}
