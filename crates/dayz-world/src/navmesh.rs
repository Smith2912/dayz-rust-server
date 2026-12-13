//! Demand-paged Recast/Detour `.nm` (`MSET` v9 / `DNAV` v12) navigation mesh loader,
//! polygon A* + Simple Stupid Funnel pathfinding, and dynamic closed-door blocking.
//!
//! Designed specifically so 640 MB+ archives (`worlds_chernarusplus_nav.pbo -> navmesh.nm`)
//! are NEVER loaded wholesale into RAM: only the lightweight `(tx, ty)` slice index
//! (cached on disk as `navmesh_index.bin`) resides in memory, and individual 50 m × 50 m
//! tiles are seek-read on demand into a bounded LRU cache of immutable `Arc<NavTile>`s.

use crate::fast_hash::{FxHashMap, fx_hash_map_with_capacity};
use crate::terrain::TerrainHeightfield;
use crate::wrp_loader::{WrpLoadError, locate_pbo_member_span};
use std::cmp::Ordering;
use std::collections::BinaryHeap;
use std::fmt;
use std::fs::File;
use std::io::{BufReader, BufWriter, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

const MSET_MAGIC: u32 = 0x4D53_4554; // "MSET"
const MSET_VERSION: i32 = 9;
const DNAV_MAGIC: u32 = 0x444E_4156; // "DNAV"
const DNAV_VERSION: i32 = 12;

const NAVMESH_SET_HEADER_BYTES: usize = 48;
const TILE_FILE_HEADER_BYTES: usize = 16;
const DT_MESH_HEADER_BYTES: usize = 104;
const DT_POLY_BYTES: usize = 32;
const DT_VERTS_PER_POLYGON: usize = 6;
const DT_EXT_LINK: u16 = 0x8000;

/// Retail `3_game/ai/aiworld.c` `PGPolyFlags` & `PGAreaType` constants from DayZ `1.30.164446` `navmesh.nm`.
pub const POLY_FLAG_WALK: u16 = 0x0001;
pub const POLY_FLAG_DISABLED: u16 = 0x0002;
pub const POLY_FLAG_DOOR: u16 = 0x0004;
pub const POLY_FLAG_INSIDE: u16 = 0x0008;
pub const POLY_FLAG_SWIM: u16 = 0x0010;
pub const POLY_FLAG_SWIM_SEA: u16 = 0x0020;
/// Compatibility alias for `POLY_FLAG_SWIM_SEA`.
pub const POLY_FLAG_DISABLED_OR_SEA: u16 = POLY_FLAG_SWIM_SEA;
pub const POLY_FLAG_UNREACHABLE: u16 = 0x8000;

pub const POLY_AREA_GROUND: u8 = 1;
pub const POLY_AREA_WATER_SHALLOW: u8 = 2;
pub const POLY_AREA_WATER_DEEP: u8 = 3;
pub const POLY_AREA_WATER_SEA: u8 = 4;
pub const POLY_AREA_WATER: u8 = 5;
pub const POLY_AREA_BUILDING: u8 = 8;
pub const POLY_AREA_DOOR_OPENED: u8 = 12;
pub const POLY_AREA_DOOR_CLOSED: u8 = 13;

const INDEX_CACHE_MAGIC: &[u8; 4] = b"NVIX";
const INDEX_CACHE_VERSION: u32 = 1;
const DEFAULT_LRU_TILE_CAPACITY: usize = 256;
const DEFAULT_CLOSED_DOOR_RADIUS_XZ: f32 = 1.25;
const DEFAULT_CLOSED_DOOR_RADIUS_Y: f32 = 1.85;
const DEFAULT_OPEN_DOOR_RADIUS_XZ: f32 = 1.65;
const DEFAULT_OPEN_DOOR_RADIUS_Y: f32 = 2.40;

#[derive(Debug)]
pub enum NavMeshError {
    Io(std::io::Error),
    Wrp(WrpLoadError),
    InvalidHeader(&'static str),
    EmptyOrCorrupt,
}

impl fmt::Display for NavMeshError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(e) => write!(f, "navmesh I/O error: {e}"),
            Self::Wrp(e) => write!(f, "navmesh PBO error: {e}"),
            Self::InvalidHeader(msg) => write!(f, "invalid navmesh header: {msg}"),
            Self::EmptyOrCorrupt => f.write_str("navmesh has zero tiles or corrupt data"),
        }
    }
}

impl std::error::Error for NavMeshError {}

impl From<std::io::Error> for NavMeshError {
    fn from(value: std::io::Error) -> Self {
        Self::Io(value)
    }
}

impl From<WrpLoadError> for NavMeshError {
    fn from(value: WrpLoadError) -> Self {
        Self::Wrp(value)
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct NavMeshSetHeader {
    pub version: i32,
    pub num_tiles: u32,
    pub grid_w: i32,
    pub grid_h: i32,
    pub orig: [f32; 3],
    pub tile_w: f32,
    pub tile_h: f32,
    pub max_tiles: i32,
    pub max_polys: i32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct TileKey {
    pub tx: i32,
    pub ty: i32,
    pub layer: i32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct NavPolyRef {
    pub tile: TileKey,
    pub poly_idx: u16,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct TileSlice {
    key: TileKey,
    file_offset: u64,
    data_size: u32,
}

#[derive(Debug, Clone)]
pub struct NavPoly {
    pub verts: [u16; DT_VERTS_PER_POLYGON],
    pub neis: [u16; DT_VERTS_PER_POLYGON],
    pub flags: u16,
    pub vert_count: u8,
    pub area: u8,
    pub poly_type: u8,
    pub walkable: bool,
    pub center: [f32; 3],
    pub bmin_xz: [f32; 2],
    pub bmax_xz: [f32; 2],
}

#[derive(Debug, Clone)]
pub struct NavTile {
    pub key: TileKey,
    pub bmin: [f32; 3],
    pub bmax: [f32; 3],
    pub verts: Vec<[f32; 3]>,
    pub polys: Vec<NavPoly>,
    pub off_mesh_base: usize,
    /// For each exterior boundary side index (`0 => +X(0), 1 => +Z(2), 2 => -X(4), 3 => -Z(6)`),
    /// lists `(poly_idx, edge_idx)` pairs on walkable polygons touching that tile border.
    ext_edges_by_side: [Vec<(u16, u8)>; 4],
}

#[derive(Debug, Clone, PartialEq)]
pub struct NavPathResult {
    pub waypoints: Vec<[f32; 3]>,
    pub reached_goal: bool,
    pub visited_nodes: usize,
}

/// Result of a connected navmesh surface step (`DetourNavMesh::move_along_surface`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct NavMoveResult {
    pub position: [f32; 3],
    pub poly_ref: NavPolyRef,
    pub poly_area: u8,
    pub hit_wall: bool,
}

/// Resolve authoritative surface Y for a navmesh polygon sample.
///
/// Retail `navmesh.nm` sets `detailMeshCount = 0` on all tiles and represents open terrain with
/// coarse exterior `area == 1` polygons spanning up to 50 m × 50 m, whose interpolated Y can
/// drift several meters above/below sloped `.wrp` terrain. For `area == 1` ground polygons we
/// therefore ground directly to exact `TerrainHeightfield::height_at(x, z)`, while keeping
/// polygon-interpolated Y for building floors, porches, and stairs (`area != 1`).
#[inline]
pub fn resolve_nav_surface_y(
    x: f32,
    z: f32,
    nav_y: f32,
    poly_area: u8,
    terrain: Option<&TerrainHeightfield>,
) -> f32 {
    if poly_area == POLY_AREA_GROUND
        && let Some(tf) = terrain
        && tf.contains(x, z)
        && let Ok(h) = tf.height_at(x, z)
        && h.is_finite()
    {
        return h;
    }
    nav_y
}

enum NavSource {
    File(Mutex<File>),
    Memory(Vec<u8>),
}

const LRU_NONE: u32 = u32::MAX;

struct LruNode {
    key: TileKey,
    tile: Arc<NavTile>,
    prev: u32,
    next: u32,
}

/// O(1) arena-indexed intrusive doubly-linked LRU cache with zero post-warmup allocations.
struct NavLruCache {
    capacity: usize,
    nodes: Vec<LruNode>,
    index: FxHashMap<TileKey, u32>,
    head: u32, // least recently used
    tail: u32, // most recently used
}

impl NavLruCache {
    fn new(capacity: usize) -> Self {
        let cap = capacity.max(8);
        Self {
            capacity: cap,
            nodes: Vec::with_capacity(cap.min(64)),
            index: fx_hash_map_with_capacity(cap.min(64)),
            head: LRU_NONE,
            tail: LRU_NONE,
        }
    }

    #[inline]
    fn move_to_tail(&mut self, slot: u32) {
        if slot == self.tail {
            return;
        }
        let s = slot as usize;
        let prev = self.nodes[s].prev;
        let next = self.nodes[s].next;
        if prev != LRU_NONE {
            self.nodes[prev as usize].next = next;
        } else {
            self.head = next;
        }
        if next != LRU_NONE {
            self.nodes[next as usize].prev = prev;
        }
        let old_tail = self.tail;
        self.nodes[old_tail as usize].next = slot;
        self.nodes[s].prev = old_tail;
        self.nodes[s].next = LRU_NONE;
        self.tail = slot;
    }

    #[inline]
    fn get(&mut self, key: TileKey) -> Option<Arc<NavTile>> {
        let slot = *self.index.get(&key)?;
        self.move_to_tail(slot);
        Some(self.nodes[slot as usize].tile.clone())
    }

    fn insert(&mut self, key: TileKey, tile: Arc<NavTile>) {
        if let Some(&slot) = self.index.get(&key) {
            self.nodes[slot as usize].tile = tile;
            self.move_to_tail(slot);
            return;
        }
        if self.nodes.len() < self.capacity {
            let slot = self.nodes.len() as u32;
            let old_tail = self.tail;
            self.nodes.push(LruNode {
                key,
                tile,
                prev: old_tail,
                next: LRU_NONE,
            });
            if old_tail != LRU_NONE {
                self.nodes[old_tail as usize].next = slot;
            } else {
                self.head = slot;
            }
            self.tail = slot;
            self.index.insert(key, slot);
        } else {
            let evict_slot = self.head;
            debug_assert!(evict_slot != LRU_NONE);
            let old_key = self.nodes[evict_slot as usize].key;
            self.index.remove(&old_key);
            self.nodes[evict_slot as usize].key = key;
            self.nodes[evict_slot as usize].tile = tile;
            self.move_to_tail(evict_slot);
            self.index.insert(key, evict_slot);
        }
    }
}

/// Demand-paged Recast/Detour `navmesh.nm` query handle (`Send + Sync`).
pub struct DetourNavMesh {
    header: NavMeshSetHeader,
    inv_tile_w: f32,
    inv_tile_h: f32,
    source: NavSource,
    slices_by_grid: FxHashMap<(i32, i32), Vec<TileSlice>>,
    slices_by_key: FxHashMap<TileKey, TileSlice>,
    cache: Mutex<NavLruCache>,
}

impl fmt::Debug for DetourNavMesh {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DetourNavMesh")
            .field("header", &self.header)
            .field("indexed_tiles", &self.slices_by_key.len())
            .finish()
    }
}

impl DetourNavMesh {
    /// Open `worlds_chernarusplus_nav.pbo` (or `<world>_nav.pbo` / sibling Steam client `DayZ/addons`)
    /// from `server_root` without loading the 640 MB archive into memory.
    pub fn open_from_server_root(
        server_root: &Path,
        world_name: &str,
        cache_dir: Option<&Path>,
    ) -> Result<Option<Arc<Self>>, NavMeshError> {
        let Some(pbo_path) = find_navmesh_pbo(server_root, world_name) else {
            return Ok(None);
        };
        let cache_file = cache_dir.map(|d| d.join("navmesh_index.bin"));
        let mesh = Self::open_pbo(&pbo_path, cache_file.as_deref())?;
        Ok(Some(Arc::new(mesh)))
    }

    /// Open a PBO archive containing `navmesh.nm` (e.g. `worlds_chernarusplus_nav.pbo`).
    pub fn open_pbo(pbo_path: impl AsRef<Path>, index_cache_path: Option<&Path>) -> Result<Self, NavMeshError> {
        let pbo_path = pbo_path.as_ref();
        let (file, file_len, span) = locate_pbo_member_span(pbo_path, Some("navmesh.nm"))?;
        Self::open_file_range(
            file,
            file_len,
            span.offset,
            u64::from(span.stored_size),
            index_cache_path,
        )
    }

    /// Open a standalone extracted `navmesh.nm` file.
    pub fn open_nm_file(nm_path: impl AsRef<Path>, index_cache_path: Option<&Path>) -> Result<Self, NavMeshError> {
        let file = File::open(nm_path)?;
        let len = file.metadata()?.len();
        Self::open_file_range(file, len, 0, len, index_cache_path)
    }

    /// Open an in-memory `navmesh.nm` buffer (primarily for deterministic unit tests).
    pub fn from_bytes(bytes: Vec<u8>) -> Result<Self, NavMeshError> {
        if bytes.len() < NAVMESH_SET_HEADER_BYTES {
            return Err(NavMeshError::InvalidHeader("buffer smaller than 48B MSET header"));
        }
        let header = parse_mset_header(&bytes[..NAVMESH_SET_HEADER_BYTES])?;
        let table_bytes = (header.num_tiles as usize)
            .checked_mul(4)
            .ok_or(NavMeshError::InvalidHeader("tile table overflow"))?;
        let tile_base = NAVMESH_SET_HEADER_BYTES
            .checked_add(table_bytes)
            .ok_or(NavMeshError::InvalidHeader("tile base overflow"))?;
        if tile_base > bytes.len() {
            return Err(NavMeshError::InvalidHeader("tile offset table truncated"));
        }
        let mut offsets = Vec::with_capacity(header.num_tiles as usize);
        for chunk in bytes[NAVMESH_SET_HEADER_BYTES..tile_base].chunks_exact(4) {
            offsets.push(u32::from_le_bytes(chunk.try_into().expect("4B")));
        }

        let mut slices_by_grid: FxHashMap<(i32, i32), Vec<TileSlice>> = FxHashMap::default();
        let mut slices_by_key: FxHashMap<TileKey, TileSlice> = FxHashMap::default();
        for &rel_off in &offsets {
            let start = tile_base + (rel_off as usize);
            if start + TILE_FILE_HEADER_BYTES + 20 > bytes.len() {
                continue;
            }
            let data_size = i32::from_le_bytes(bytes[start + 8..start + 12].try_into().expect("4B"));
            if data_size <= DT_MESH_HEADER_BYTES as i32 {
                continue;
            }
            let hdr_start = start + TILE_FILE_HEADER_BYTES;
            let magic = u32::from_le_bytes(bytes[hdr_start..hdr_start + 4].try_into().expect("4B"));
            let ver = i32::from_le_bytes(bytes[hdr_start + 4..hdr_start + 8].try_into().expect("4B"));
            if magic != DNAV_MAGIC || ver != DNAV_VERSION {
                continue;
            }
            let tx = i32::from_le_bytes(bytes[hdr_start + 8..hdr_start + 12].try_into().expect("4B"));
            let ty = i32::from_le_bytes(bytes[hdr_start + 12..hdr_start + 16].try_into().expect("4B"));
            let layer = i32::from_le_bytes(bytes[hdr_start + 16..hdr_start + 20].try_into().expect("4B"));
            let key = TileKey { tx, ty, layer };
            let slice = TileSlice {
                key,
                file_offset: hdr_start as u64,
                data_size: data_size as u32,
            };
            slices_by_grid.entry((tx, ty)).or_default().push(slice);
            slices_by_key.insert(key, slice);
        }

        Ok(Self {
            inv_tile_w: 1.0 / header.tile_w,
            inv_tile_h: 1.0 / header.tile_h,
            header,
            source: NavSource::Memory(bytes),
            slices_by_grid,
            slices_by_key,
            cache: Mutex::new(NavLruCache::new(DEFAULT_LRU_TILE_CAPACITY)),
        })
    }

    fn open_file_range(
        mut file: File,
        source_file_len: u64,
        nm_offset: u64,
        nm_len: u64,
        index_cache_path: Option<&Path>,
    ) -> Result<Self, NavMeshError> {
        if nm_len < NAVMESH_SET_HEADER_BYTES as u64 {
            return Err(NavMeshError::InvalidHeader("navmesh member smaller than 48B"));
        }
        file.seek(SeekFrom::Start(nm_offset))?;
        let mut hdr_buf = [0u8; NAVMESH_SET_HEADER_BYTES];
        file.read_exact(&mut hdr_buf)?;
        let header = parse_mset_header(&hdr_buf)?;

        let table_bytes_len = (header.num_tiles as u64)
            .checked_mul(4)
            .ok_or(NavMeshError::InvalidHeader("tile table overflow"))?;
        let tile_base = nm_offset
            .checked_add(NAVMESH_SET_HEADER_BYTES as u64 + table_bytes_len)
            .ok_or(NavMeshError::InvalidHeader("tile base overflow"))?;
        if tile_base > nm_offset.saturating_add(nm_len) {
            return Err(NavMeshError::InvalidHeader("tile table extends past navmesh"));
        }

        if let Some(cache_path) = index_cache_path
            && let Ok(cached) =
                try_load_index_cache(cache_path, source_file_len, nm_len, &header)
            && !cached.is_empty()
        {
            let mut slices_by_grid: FxHashMap<(i32, i32), Vec<TileSlice>> =
                fx_hash_map_with_capacity(cached.len());
            let mut slices_by_key: FxHashMap<TileKey, TileSlice> =
                fx_hash_map_with_capacity(cached.len());
            for slice in cached {
                slices_by_grid
                    .entry((slice.key.tx, slice.key.ty))
                    .or_default()
                    .push(slice);
                slices_by_key.insert(slice.key, slice);
            }
            return Ok(Self {
                inv_tile_w: 1.0 / header.tile_w,
                inv_tile_h: 1.0 / header.tile_h,
                header,
                source: NavSource::File(Mutex::new(file)),
                slices_by_grid,
                slices_by_key,
                cache: Mutex::new(NavLruCache::new(DEFAULT_LRU_TILE_CAPACITY)),
            });
        }

        let mut table_raw = vec![0u8; table_bytes_len as usize];
        file.read_exact(&mut table_raw)?;

        let mut slices = Vec::with_capacity(header.num_tiles as usize);
        let nm_end = nm_offset.saturating_add(nm_len);
        let mut prefix = [0u8; TILE_FILE_HEADER_BYTES + 20];
        for chunk in table_raw.chunks_exact(4) {
            let rel_off = u32::from_le_bytes(chunk.try_into().expect("4B"));
            let tile_start = tile_base.saturating_add(u64::from(rel_off));
            if tile_start.saturating_add(prefix.len() as u64) > nm_end {
                continue;
            }
            file.seek(SeekFrom::Start(tile_start))?;
            if file.read_exact(&mut prefix).is_err() {
                continue;
            }
            let data_size = i32::from_le_bytes(prefix[8..12].try_into().expect("4B"));
            if data_size <= DT_MESH_HEADER_BYTES as i32 {
                continue;
            }
            let hdr_off = tile_start + TILE_FILE_HEADER_BYTES as u64;
            if hdr_off.saturating_add(data_size as u64) > nm_end {
                continue;
            }
            let magic = u32::from_le_bytes(prefix[16..20].try_into().expect("4B"));
            let ver = i32::from_le_bytes(prefix[20..24].try_into().expect("4B"));
            if magic != DNAV_MAGIC || ver != DNAV_VERSION {
                continue;
            }
            let tx = i32::from_le_bytes(prefix[24..28].try_into().expect("4B"));
            let ty = i32::from_le_bytes(prefix[28..32].try_into().expect("4B"));
            let layer = i32::from_le_bytes(prefix[32..36].try_into().expect("4B"));
            slices.push(TileSlice {
                key: TileKey { tx, ty, layer },
                file_offset: hdr_off,
                data_size: data_size as u32,
            });
        }

        if slices.is_empty() {
            return Err(NavMeshError::EmptyOrCorrupt);
        }

        if let Some(cache_path) = index_cache_path {
            let _ = save_index_cache(cache_path, source_file_len, nm_len, &header, &slices);
        }

        let mut slices_by_grid: FxHashMap<(i32, i32), Vec<TileSlice>> =
            fx_hash_map_with_capacity(slices.len());
        let mut slices_by_key: FxHashMap<TileKey, TileSlice> =
            fx_hash_map_with_capacity(slices.len());
        for slice in slices {
            slices_by_grid
                .entry((slice.key.tx, slice.key.ty))
                .or_default()
                .push(slice);
            slices_by_key.insert(slice.key, slice);
        }

        Ok(Self {
            inv_tile_w: 1.0 / header.tile_w,
            inv_tile_h: 1.0 / header.tile_h,
            header,
            source: NavSource::File(Mutex::new(file)),
            slices_by_grid,
            slices_by_key,
            cache: Mutex::new(NavLruCache::new(DEFAULT_LRU_TILE_CAPACITY)),
        })
    }

    pub fn header(&self) -> &NavMeshSetHeader {
        &self.header
    }

    pub fn indexed_tile_count(&self) -> usize {
        self.slices_by_key.len()
    }

    /// Map world `(x, z)` to `(tx, ty)` tile grid coordinates.
    #[inline]
    pub fn world_to_tile_xy(&self, x: f32, z: f32) -> (i32, i32) {
        let tx = ((x - self.header.orig[0]) * self.inv_tile_w).floor() as i32;
        let ty = ((z - self.header.orig[2]) * self.inv_tile_h).floor() as i32;
        (tx, ty)
    }

    /// Load a parsed `NavTile` through the LRU cache on demand.
    pub fn get_tile(&self, key: TileKey) -> Option<Arc<NavTile>> {
        if let Ok(mut guard) = self.cache.lock()
            && let Some(cached) = guard.get(key)
        {
            return Some(cached);
        }
        let slice = *self.slices_by_key.get(&key)?;
        let parsed = match &self.source {
            NavSource::Memory(buf) => {
                let start = slice.file_offset as usize;
                let end = start.checked_add(slice.data_size as usize)?;
                Arc::new(parse_nav_tile(key, buf.get(start..end)?)?)
            }
            NavSource::File(file_mtx) => {
                let mut tmp = vec![0u8; slice.data_size as usize];
                {
                    let mut guard = file_mtx.lock().ok()?;
                    guard.seek(SeekFrom::Start(slice.file_offset)).ok()?;
                    guard.read_exact(&mut tmp).ok()?;
                }
                Arc::new(parse_nav_tile(key, &tmp)?)
            }
        };
        if let Ok(mut guard) = self.cache.lock() {
            guard.insert(key, parsed.clone());
        }
        Some(parsed)
    }

    /// Invoke `f` for every layered tile matching grid cell `(tx, ty)` with zero heap allocation.
    #[inline]
    fn for_each_tile_at_grid(&self, tx: i32, ty: i32, mut f: impl FnMut(&NavTile)) {
        let Some(slices) = self.slices_by_grid.get(&(tx, ty)) else {
            return;
        };
        for slice in slices {
            if let Some(tile) = self.get_tile(slice.key) {
                f(&tile);
            }
        }
    }

    /// Sample walkable polygon surface `(y, area)` at `(pos.x, pos.z)` within `±4.5m` of `pos.y`,
    /// respecting dynamic closed/opened doors (`POLY_AREA_DOOR_CLOSED` is blocked unless opened).
    pub fn sample_walkable_height_and_area_with_doors(
        &self,
        pos: [f32; 3],
        closed_doors: &[[f32; 3]],
        open_doors: &[[f32; 3]],
    ) -> Option<(f32, u8)> {
        let (tx, ty) = self.world_to_tile_xy(pos[0], pos[2]);
        let mut best: Option<(f32, f32, u8)> = None;
        self.for_each_tile_at_grid(tx, ty, |tile| {
            for poly in &tile.polys {
                if !is_poly_passable_with_doors(poly, None, closed_doors, open_doors)
                    || poly.vert_count < 3
                {
                    continue;
                }
                if pos[0] < poly.bmin_xz[0] - 0.05
                    || pos[0] > poly.bmax_xz[0] + 0.05
                    || pos[2] < poly.bmin_xz[1] - 0.05
                    || pos[2] > poly.bmax_xz[1] + 0.05
                {
                    continue;
                }
                if !point_in_poly_xz(pos[0], pos[2], poly, &tile.verts) {
                    continue;
                }
                let y = interpolate_poly_y(pos[0], pos[2], poly, &tile.verts);
                let dy = (y - pos[1]).abs();
                if dy <= 4.5 && best.is_none_or(|(best_dy, _, _)| dy < best_dy) {
                    best = Some((dy, y, poly.area));
                }
            }
        });
        best.map(|(_, y, area)| (y, area))
    }

    /// Sample walkable polygon surface `(y, area)` at `(pos.x, pos.z)` within `±4.5m` of `pos.y`.
    pub fn sample_walkable_height_and_area(&self, pos: [f32; 3]) -> Option<(f32, u8)> {
        self.sample_walkable_height_and_area_with_doors(pos, &[], &[])
    }

    /// Sample exact walkable polygon surface Y at `(pos.x, pos.z)` within `±4.5m` of `pos.y`.
    pub fn sample_walkable_height(&self, pos: [f32; 3]) -> Option<f32> {
        self.sample_walkable_height_and_area(pos).map(|(y, _)| y)
    }

    /// Locate the closest passable polygon inside `pos ± extents`, returning `(poly_ref, clamped_pos, area)`.
    /// `POLY_AREA_DOOR_CLOSED` polygons are excluded unless unlocked by `open_doors`.
    pub fn find_nearest_poly_with_doors(
        &self,
        pos: [f32; 3],
        extents: [f32; 3],
        closed_doors: &[[f32; 3]],
        open_doors: &[[f32; 3]],
    ) -> Option<(NavPolyRef, [f32; 3], u8)> {
        let (min_tx, min_ty) = self.world_to_tile_xy(pos[0] - extents[0], pos[2] - extents[2]);
        let (max_tx, max_ty) = self.world_to_tile_xy(pos[0] + extents[0], pos[2] + extents[2]);

        let mut best: Option<(f32, NavPolyRef, [f32; 3], u8)> = None;
        for ty in min_ty..=max_ty {
            for tx in min_tx..=max_tx {
                self.for_each_tile_at_grid(tx, ty, |tile| {
                    if pos[0] + extents[0] < tile.bmin[0]
                        || pos[0] - extents[0] > tile.bmax[0]
                        || pos[2] + extents[2] < tile.bmin[2]
                        || pos[2] - extents[2] > tile.bmax[2]
                    {
                        return;
                    }
                    for (poly_idx, poly) in tile.polys.iter().enumerate() {
                        if !is_poly_passable_with_doors(poly, None, closed_doors, open_doors)
                            || poly.vert_count < 3
                        {
                            continue;
                        }
                        if pos[0] + extents[0] < poly.bmin_xz[0]
                            || pos[0] - extents[0] > poly.bmax_xz[0]
                            || pos[2] + extents[2] < poly.bmin_xz[1]
                            || pos[2] - extents[2] > poly.bmax_xz[1]
                        {
                            continue;
                        }
                        let (inside, closest_xz, dist_xz_sq) =
                            closest_point_on_poly_xz(pos[0], pos[2], poly, &tile.verts);
                        let surf_y = if inside {
                            interpolate_poly_y(pos[0], pos[2], poly, &tile.verts)
                        } else {
                            interpolate_poly_y(closest_xz[0], closest_xz[1], poly, &tile.verts)
                        };
                        let dy = (surf_y - pos[1]).abs();
                        if dy > extents[1] {
                            continue;
                        }
                        let score = dist_xz_sq + dy * dy * 1.5;
                        let cand_pos = [closest_xz[0], surf_y, closest_xz[1]];
                        let cand_ref = NavPolyRef {
                            tile: tile.key,
                            poly_idx: poly_idx as u16,
                        };
                        if best.is_none_or(|(best_score, _, _, _)| score < best_score) {
                            best = Some((score, cand_ref, cand_pos, poly.area));
                        }
                    }
                });
            }
        }
        best.map(|(_, r, p, area)| (r, p, area))
    }

    /// Locate the closest walkable polygon inside `pos ± extents`, returning `(poly_ref, clamped_pos, area)`.
    pub fn find_nearest_poly_with_area(
        &self,
        pos: [f32; 3],
        extents: [f32; 3],
    ) -> Option<(NavPolyRef, [f32; 3], u8)> {
        self.find_nearest_poly_with_doors(pos, extents, &[], &[])
    }

    /// Locate the closest walkable polygon inside `pos ± extents` and clamp `pos` onto it.
    pub fn find_nearest_poly(&self, pos: [f32; 3], extents: [f32; 3]) -> Option<(NavPolyRef, [f32; 3])> {
        self.find_nearest_poly_with_area(pos, extents)
            .map(|(r, p, _)| (r, p))
    }

    /// Advance along connected walkable navmesh polygons from `from` toward `to`
    /// (`dtNavMeshQuery::moveAlongSurface` semantics), blocking any wall edge (`nei == 0`),
    /// unwalkable neighbor, closed `POLY_AREA_DOOR_CLOSED` polygon (unless unlocked by `open_doors`),
    /// or portal blocked by `closed_doors`.
    pub fn move_along_surface_with_doors(
        &self,
        from: [f32; 3],
        to: [f32; 3],
        closed_doors: &[[f32; 3]],
        open_doors: &[[f32; 3]],
    ) -> Option<NavMoveResult> {
        let (start_ref, start_clamped, _) =
            self.find_nearest_poly_with_doors(from, [2.0, 6.0, 2.0], closed_doors, open_doors)?;
        let mut visited = [start_ref; 16];
        let mut visited_len = 1usize;
        let mut cur_ref = start_ref;
        let mut cur_xz = [start_clamped[0], start_clamped[2]];

        for _ in 0..16 {
            let cur_tile = self.get_tile(cur_ref.tile)?;
            let cur_poly = cur_tile.polys.get(usize::from(cur_ref.poly_idx))?;
            if point_in_poly_xz(to[0], to[2], cur_poly, &cur_tile.verts) {
                let y = interpolate_poly_y(to[0], to[2], cur_poly, &cur_tile.verts);
                return Some(NavMoveResult {
                    position: [to[0], y, to[2]],
                    poly_ref: cur_ref,
                    poly_area: cur_poly.area,
                    hit_wall: false,
                });
            }

            let Some((edge_idx, exit_xz)) =
                segment_exits_poly_edge(cur_xz[0], cur_xz[1], to[0], to[2], cur_poly, &cur_tile.verts)
            else {
                let (_, cl_xz, _) = closest_point_on_poly_xz(to[0], to[2], cur_poly, &cur_tile.verts);
                let y = interpolate_poly_y(cl_xz[0], cl_xz[1], cur_poly, &cur_tile.verts);
                let dist_sq = (to[0] - cl_xz[0]).powi(2) + (to[2] - cl_xz[1]).powi(2);
                return Some(NavMoveResult {
                    position: [cl_xz[0], y, cl_xz[1]],
                    poly_ref: cur_ref,
                    poly_area: cur_poly.area,
                    hit_wall: dist_sq > 1e-4,
                });
            };

            let vc = usize::from(cur_poly.vert_count).min(DT_VERTS_PER_POLYGON);
            let va = cur_tile.verts[usize::from(cur_poly.verts[edge_idx])];
            let vb = cur_tile.verts[usize::from(cur_poly.verts[(edge_idx + 1) % vc])];
            let nei = cur_poly.neis[edge_idx];

            let mut next_opt: Option<NavPolyRef> = None;
            if nei == 0 {
                // Solid boundary / wall edge.
            } else if nei & DT_EXT_LINK == 0 {
                let next_idx = nei - 1;
                let portal_mid = midpoint_3d(va, vb);
                if let Some(npoly) = cur_tile.polys.get(usize::from(next_idx))
                    && is_poly_passable_with_doors(npoly, Some(portal_mid), closed_doors, open_doors)
                    && !is_portal_blocked_by_closed_door(portal_mid, closed_doors)
                {
                    next_opt = Some(NavPolyRef {
                        tile: cur_ref.tile,
                        poly_idx: next_idx,
                    });
                }
            } else {
                let side = (nei & 0x0F) as u8;
                if let Some((dx, dy, opp_side)) = ext_side_delta(side)
                    && let Some(neighbor_slices) = self
                        .slices_by_grid
                        .get(&(cur_ref.tile.tx + dx, cur_ref.tile.ty + dy))
                {
                    let opp_idx = usize::from(opp_side / 2);
                    'outer: for slice in neighbor_slices {
                        let Some(ntile) = self.get_tile(slice.key) else {
                            continue;
                        };
                        for &(npoly_idx, nedge_idx) in &ntile.ext_edges_by_side[opp_idx] {
                            let npoly = &ntile.polys[usize::from(npoly_idx)];
                            let nvc = usize::from(npoly.vert_count).min(DT_VERTS_PER_POLYGON);
                            let nva = ntile.verts[usize::from(npoly.verts[usize::from(nedge_idx)])];
                            let nvb = ntile.verts
                                [usize::from(npoly.verts[(usize::from(nedge_idx) + 1) % nvc])];
                            let Some((pa, pb)) = clip_border_portal(side, va, vb, nva, nvb) else {
                                continue;
                            };
                            let portal_mid = midpoint_3d(pa, pb);
                            if point_to_segment_dist_sq_xz(exit_xz[0], exit_xz[1], pa, pb)
                                <= 0.45 * 0.45
                                && is_poly_passable_with_doors(
                                    npoly,
                                    Some(portal_mid),
                                    closed_doors,
                                    open_doors,
                                )
                                && !is_portal_blocked_by_closed_door(portal_mid, closed_doors)
                            {
                                next_opt = Some(NavPolyRef {
                                    tile: slice.key,
                                    poly_idx: npoly_idx,
                                });
                                break 'outer;
                            }
                        }
                    }
                }
            }

            let Some(next_ref) = next_opt else {
                let (_, cl_xz, _) = closest_point_on_poly_xz(to[0], to[2], cur_poly, &cur_tile.verts);
                let y = interpolate_poly_y(cl_xz[0], cl_xz[1], cur_poly, &cur_tile.verts);
                return Some(NavMoveResult {
                    position: [cl_xz[0], y, cl_xz[1]],
                    poly_ref: cur_ref,
                    poly_area: cur_poly.area,
                    hit_wall: true,
                });
            };
            if visited[..visited_len].contains(&next_ref) {
                let (_, cl_xz, _) = closest_point_on_poly_xz(to[0], to[2], cur_poly, &cur_tile.verts);
                let y = interpolate_poly_y(cl_xz[0], cl_xz[1], cur_poly, &cur_tile.verts);
                return Some(NavMoveResult {
                    position: [cl_xz[0], y, cl_xz[1]],
                    poly_ref: cur_ref,
                    poly_area: cur_poly.area,
                    hit_wall: true,
                });
            }
            if visited_len < visited.len() {
                visited[visited_len] = next_ref;
                visited_len += 1;
            }
            cur_ref = next_ref;
            cur_xz = exit_xz;
        }

        let cur_tile = self.get_tile(cur_ref.tile)?;
        let cur_poly = cur_tile.polys.get(usize::from(cur_ref.poly_idx))?;
        let (_, cl_xz, _) = closest_point_on_poly_xz(to[0], to[2], cur_poly, &cur_tile.verts);
        let y = interpolate_poly_y(cl_xz[0], cl_xz[1], cur_poly, &cur_tile.verts);
        Some(NavMoveResult {
            position: [cl_xz[0], y, cl_xz[1]],
            poly_ref: cur_ref,
            poly_area: cur_poly.area,
            hit_wall: true,
        })
    }

    /// Advance along connected walkable navmesh polygons from `from` toward `to`
    /// (`dtNavMeshQuery::moveAlongSurface` semantics), blocking any wall edge (`nei == 0`),
    /// unwalkable neighbor, closed `POLY_AREA_DOOR_CLOSED` polygon, or portal blocked by `closed_doors`.
    pub fn move_along_surface(
        &self,
        from: [f32; 3],
        to: [f32; 3],
        closed_doors: &[[f32; 3]],
    ) -> Option<NavMoveResult> {
        self.move_along_surface_with_doors(from, to, closed_doors, &[])
    }

    /// Returns `true` iff a short straight surface ray from `from` to `to` stays on connected
    /// passable navmesh polygons without hitting a wall edge or a closed door.
    ///
    /// Clamps `to` onto its nearest passable polygon first so a target hugging a room wall
    /// (slightly outside Detour's eroded polygon border in the same room) remains reachable while
    /// a target on the opposite side of a wall or closed door maps to a disconnected polygon.
    pub fn is_walkable_segment_clear(
        &self,
        from: [f32; 3],
        to: [f32; 3],
        closed_doors: &[[f32; 3]],
        open_doors: &[[f32; 3]],
    ) -> bool {
        let Some((goal_ref, goal_clamped, _)) =
            self.find_nearest_poly_with_doors(to, [1.2, 2.2, 1.2], closed_doors, open_doors)
        else {
            return false;
        };
        let clamp_dx = to[0] - goal_clamped[0];
        let clamp_dz = to[2] - goal_clamped[2];
        let clamp_dy = (to[1] - goal_clamped[1]).abs();
        if clamp_dx * clamp_dx + clamp_dz * clamp_dz > 0.75 * 0.75 || clamp_dy > 2.2 {
            return false;
        }
        let Some(mv) =
            self.move_along_surface_with_doors(from, goal_clamped, closed_doors, open_doors)
        else {
            return false;
        };
        if mv.hit_wall && mv.poly_ref != goal_ref {
            return false;
        }
        let dx = mv.position[0] - goal_clamped[0];
        let dz = mv.position[2] - goal_clamped[2];
        let dy = (mv.position[1] - goal_clamped[1]).abs();
        dx * dx + dz * dz <= 0.25 * 0.25 && dy <= 2.2
    }

    /// Compute a smoothed 3D navigation path from `start` to `goal`, blocking closed
    /// `POLY_AREA_DOOR_CLOSED` polygons (unless unlocked by `open_doors`) and explicit `closed_doors`.
    pub fn find_path_with_doors(
        &self,
        start: [f32; 3],
        goal: [f32; 3],
        closed_doors: &[[f32; 3]],
        open_doors: &[[f32; 3]],
        max_nodes: usize,
    ) -> Option<NavPathResult> {
        let extents = [4.0, 6.0, 4.0];
        let (start_ref, start_pos, _) =
            self.find_nearest_poly_with_doors(start, extents, closed_doors, open_doors)?;
        let (goal_ref, goal_pos, _) =
            self.find_nearest_poly_with_doors(goal, extents, closed_doors, open_doors)?;

        if start_ref == goal_ref {
            return Some(NavPathResult {
                waypoints: vec![goal_pos],
                reached_goal: true,
                visited_nodes: 1,
            });
        }

        let budget = max_nodes.clamp(16, 1024);
        let mut tile_cache: FxHashMap<TileKey, Arc<NavTile>> = fx_hash_map_with_capacity(8);
        let mut nodes: FxHashMap<NavPolyRef, AStarNode> =
            fx_hash_map_with_capacity(budget.min(64));
        let mut open = BinaryHeap::with_capacity(budget.min(64));

        let h0 = dist_3d(start_pos, goal_pos);
        nodes.insert(
            start_ref,
            AStarNode {
                g: 0.0,
                f: h0,
                parent: None,
                portal_left: start_pos,
                portal_right: start_pos,
                pos: start_pos,
                closed: false,
            },
        );
        open.push(HeapEntry { f: h0, poly: start_ref });

        let mut best_ref = start_ref;
        let mut best_h = h0;
        let mut visited = 0usize;
        let mut reached_goal = false;

        while let Some(top) = open.pop() {
            let cur = top.poly;
            let (cur_g, cur_pos) = match nodes.get_mut(&cur) {
                Some(n) => {
                    if n.closed {
                        continue;
                    }
                    n.closed = true;
                    (n.g, n.pos)
                }
                None => continue,
            };
            visited += 1;

            if cur == goal_ref {
                best_ref = cur;
                reached_goal = true;
                break;
            }
            let h_cur = dist_3d(cur_pos, goal_pos);
            if h_cur < best_h {
                best_h = h_cur;
                best_ref = cur;
            }
            if visited >= budget {
                break;
            }

            let cur_tile = match tile_cache.get(&cur.tile) {
                Some(t) => t.clone(),
                None => {
                    let Some(t) = self.get_tile(cur.tile) else {
                        continue;
                    };
                    tile_cache.insert(cur.tile, t.clone());
                    t
                }
            };
            let Some(cur_poly) = cur_tile.polys.get(usize::from(cur.poly_idx)) else {
                continue;
            };
            let vc = usize::from(cur_poly.vert_count).min(DT_VERTS_PER_POLYGON);
            for edge_idx in 0..vc {
                let nei = cur_poly.neis[edge_idx];
                if nei == 0 {
                    continue;
                }
                let va = cur_tile.verts[usize::from(cur_poly.verts[edge_idx])];
                let vb = cur_tile.verts[usize::from(cur_poly.verts[(edge_idx + 1) % vc])];

                if nei & DT_EXT_LINK == 0 {
                    let next_idx = nei - 1;
                    let Some(npoly) = cur_tile.polys.get(usize::from(next_idx)) else {
                        continue;
                    };
                    let (left, right) = orient_portal_lr(cur_poly.center, va, vb);
                    let portal_mid = midpoint_3d(left, right);
                    if !is_poly_passable_with_doors(npoly, Some(portal_mid), closed_doors, open_doors)
                        || is_portal_blocked_by_closed_door(portal_mid, closed_doors)
                    {
                        continue;
                    }
                    let next_ref = NavPolyRef {
                        tile: cur.tile,
                        poly_idx: next_idx,
                    };
                    let edge_cost = dist_3d(cur_pos, portal_mid);
                    let tent_g = cur_g + edge_cost;
                    if nodes.get(&next_ref).is_some_and(|n| tent_g >= n.g) {
                        continue;
                    }
                    let h = dist_3d(portal_mid, goal_pos);
                    let f = tent_g + h;
                    nodes.insert(
                        next_ref,
                        AStarNode {
                            g: tent_g,
                            f,
                            parent: Some(cur),
                            portal_left: left,
                            portal_right: right,
                            pos: portal_mid,
                            closed: false,
                        },
                    );
                    open.push(HeapEntry { f, poly: next_ref });
                } else {
                    let side = (nei & 0x0F) as u8;
                    let Some((dx, dy, opp_side)) = ext_side_delta(side) else {
                        continue;
                    };
                    let ngrid = (cur.tile.tx + dx, cur.tile.ty + dy);
                    let Some(neighbor_slices) = self.slices_by_grid.get(&ngrid) else {
                        continue;
                    };
                    let opp_idx = usize::from(opp_side / 2);
                    for slice in neighbor_slices {
                        let ntile = match tile_cache.get(&slice.key) {
                            Some(t) => t.clone(),
                            None => {
                                let Some(t) = self.get_tile(slice.key) else {
                                    continue;
                                };
                                tile_cache.insert(slice.key, t.clone());
                                t
                            }
                        };
                        for &(npoly_idx, nedge_idx) in &ntile.ext_edges_by_side[opp_idx] {
                            let npoly = &ntile.polys[usize::from(npoly_idx)];
                            let nvc = usize::from(npoly.vert_count).min(DT_VERTS_PER_POLYGON);
                            let nva = ntile.verts[usize::from(npoly.verts[usize::from(nedge_idx)])];
                            let nvb = ntile.verts
                                [usize::from(npoly.verts[(usize::from(nedge_idx) + 1) % nvc])];
                            let Some((pa, pb)) = clip_border_portal(side, va, vb, nva, nvb) else {
                                continue;
                            };
                            let (left, right) = orient_portal_lr(cur_poly.center, pa, pb);
                            let portal_mid = midpoint_3d(left, right);
                            if !is_poly_passable_with_doors(
                                npoly,
                                Some(portal_mid),
                                closed_doors,
                                open_doors,
                            ) || is_portal_blocked_by_closed_door(portal_mid, closed_doors)
                            {
                                continue;
                            }
                            let next_ref = NavPolyRef {
                                tile: slice.key,
                                poly_idx: npoly_idx,
                            };
                            let edge_cost = dist_3d(cur_pos, portal_mid);
                            let tent_g = cur_g + edge_cost;
                            if nodes.get(&next_ref).is_some_and(|n| tent_g >= n.g) {
                                continue;
                            }
                            let h = dist_3d(portal_mid, goal_pos);
                            let f = tent_g + h;
                            nodes.insert(
                                next_ref,
                                AStarNode {
                                    g: tent_g,
                                    f,
                                    parent: Some(cur),
                                    portal_left: left,
                                    portal_right: right,
                                    pos: portal_mid,
                                    closed: false,
                                },
                            );
                            open.push(HeapEntry { f, poly: next_ref });
                        }
                    }
                }
            }
        }

        // Reconstruct corridor portals from start_ref to best_ref.
        let mut chain = Vec::new();
        let mut trace = Some(best_ref);
        while let Some(r) = trace {
            let Some(node) = nodes.get(&r) else {
                break;
            };
            chain.push((node.portal_left, node.portal_right));
            trace = node.parent;
        }
        chain.reverse();

        let end_point = if reached_goal {
            goal_pos
        } else {
            let mut fallback = if let Some(&(l, r)) = chain.last() {
                midpoint_3d(l, r)
            } else {
                start_pos
            };
            if let Some(best_tile) = tile_cache.get(&best_ref.tile).cloned().or_else(|| self.get_tile(best_ref.tile))
                && let Some(best_poly) = best_tile.polys.get(usize::from(best_ref.poly_idx))
            {
                let (_in_p, cl_xz, _) =
                    closest_point_on_poly_xz(goal[0], goal[2], best_poly, &best_tile.verts);
                let cl_y = interpolate_poly_y(cl_xz[0], cl_xz[1], best_poly, &best_tile.verts);
                let mut cand = [cl_xz[0], cl_y, cl_xz[1]];
                // Back off slightly from a closed door so creatures halt cleanly in front of it.
                if is_portal_blocked_by_closed_door(cand, closed_doors) {
                    let dx = fallback[0] - cand[0];
                    let dz = fallback[2] - cand[2];
                    let len_sq = dx * dx + dz * dz;
                    if len_sq > 0.75 * 0.75 {
                        let backoff = 0.65 / len_sq.sqrt();
                        cand[0] += dx * backoff;
                        cand[2] += dz * backoff;
                    }
                }
                fallback = cand;
            }
            fallback
        };

        let mut portals = Vec::with_capacity(chain.len() + 2);
        portals.push((start_pos, start_pos));
        if chain.len() > 1 {
            portals.extend_from_slice(&chain[1..]);
        }
        portals.push((end_point, end_point));

        let waypoints = string_pull_funnel(&portals);
        Some(NavPathResult {
            waypoints,
            reached_goal,
            visited_nodes: visited,
        })
    }

    /// Compute a smoothed 3D navigation path from `start` to `goal`, blocking edges whose
    /// portal midpoints lie within `1.25m` XZ / `1.85m` Y of any position in `closed_doors`
    /// and blocking all `POLY_AREA_DOOR_CLOSED` polygons.
    pub fn find_path(
        &self,
        start: [f32; 3],
        goal: [f32; 3],
        closed_doors: &[[f32; 3]],
        max_nodes: usize,
    ) -> Option<NavPathResult> {
        self.find_path_with_doors(start, goal, closed_doors, &[], max_nodes)
    }
}

#[derive(Debug, Clone)]
struct AStarNode {
    g: f32,
    #[allow(dead_code)]
    f: f32,
    parent: Option<NavPolyRef>,
    portal_left: [f32; 3],
    portal_right: [f32; 3],
    pos: [f32; 3],
    closed: bool,
}

#[derive(Debug, Clone, Copy)]
struct HeapEntry {
    f: f32,
    poly: NavPolyRef,
}

impl PartialEq for HeapEntry {
    fn eq(&self, other: &Self) -> bool {
        self.f.to_bits() == other.f.to_bits() && self.poly == other.poly
    }
}

impl Eq for HeapEntry {}

impl Ord for HeapEntry {
    fn cmp(&self, other: &Self) -> Ordering {
        other.f.total_cmp(&self.f)
    }
}

impl PartialOrd for HeapEntry {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

fn find_navmesh_pbo(server_root: &Path, world_name: &str) -> Option<PathBuf> {
    let name = crate::WorldMapSpec::from_world_name(world_name)
        .world_name
        .to_ascii_lowercase();
    let pbo_names = [format!("worlds_{name}_nav.pbo"), format!("{name}_nav.pbo")];

    let mut search_roots = vec![server_root.to_path_buf()];
    if server_root.join("addons").is_dir() {
        if let Some(parent) = server_root.parent() {
            search_roots.push(parent.join("DayZ"));
            search_roots.push(parent.join("DayZServer"));
        }
        let std_steam = PathBuf::from(r"C:\Program Files (x86)\Steam\steamapps\common\DayZ");
        if !search_roots.contains(&std_steam) {
            search_roots.push(std_steam);
        }
    }

    for root in search_roots {
        for dir in crate::wrp_loader::addon_dirs(&root).chain(std::iter::once(root.clone())) {
            for name in &pbo_names {
                let cand = dir.join(name);
                if cand.is_file() {
                    return Some(cand);
                }
            }
            if let Ok(entries) = std::fs::read_dir(dir) {
                let mut matches: Vec<_> = entries
                    .flatten()
                    .map(|e| e.path())
                    .filter(|p| {
                        p.file_name().is_some_and(|n| {
                            pbo_names
                                .iter()
                                .any(|name| n.eq_ignore_ascii_case(name.as_str()))
                        }) && p.is_file()
                    })
                    .collect();
                matches.sort();
                if let Some(path) = matches.into_iter().next() {
                    return Some(path);
                }
            }
        }
    }
    None
}

fn parse_mset_header(buf: &[u8]) -> Result<NavMeshSetHeader, NavMeshError> {
    if buf.len() < NAVMESH_SET_HEADER_BYTES {
        return Err(NavMeshError::InvalidHeader("MSET header < 48 bytes"));
    }
    let magic = u32::from_le_bytes(buf[0..4].try_into().expect("4B"));
    if magic != MSET_MAGIC {
        return Err(NavMeshError::InvalidHeader("bad MSET magic"));
    }
    let version = i32::from_le_bytes(buf[4..8].try_into().expect("4B"));
    if version != MSET_VERSION {
        return Err(NavMeshError::InvalidHeader("unsupported MSET version"));
    }
    let num_tiles = i32::from_le_bytes(buf[8..12].try_into().expect("4B"));
    let grid_w = i32::from_le_bytes(buf[12..16].try_into().expect("4B"));
    let grid_h = i32::from_le_bytes(buf[16..20].try_into().expect("4B"));
    let orig = [
        f32::from_le_bytes(buf[20..24].try_into().expect("4B")),
        f32::from_le_bytes(buf[24..28].try_into().expect("4B")),
        f32::from_le_bytes(buf[28..32].try_into().expect("4B")),
    ];
    let tile_w = f32::from_le_bytes(buf[32..36].try_into().expect("4B"));
    let tile_h = f32::from_le_bytes(buf[36..40].try_into().expect("4B"));
    let max_tiles = i32::from_le_bytes(buf[40..44].try_into().expect("4B"));
    let max_polys = i32::from_le_bytes(buf[44..48].try_into().expect("4B"));
    if num_tiles <= 0
        || grid_w <= 0
        || grid_h <= 0
        || !tile_w.is_finite()
        || !tile_h.is_finite()
        || tile_w <= 0.0
        || tile_h <= 0.0
    {
        return Err(NavMeshError::InvalidHeader("invalid grid or tile dimensions"));
    }
    Ok(NavMeshSetHeader {
        version,
        num_tiles: num_tiles as u32,
        grid_w,
        grid_h,
        orig,
        tile_w,
        tile_h,
        max_tiles,
        max_polys,
    })
}

fn parse_nav_tile(key: TileKey, raw: &[u8]) -> Option<NavTile> {
    if raw.len() < DT_MESH_HEADER_BYTES {
        return None;
    }
    let magic = u32::from_le_bytes(raw[0..4].try_into().ok()?);
    let ver = i32::from_le_bytes(raw[4..8].try_into().ok()?);
    if magic != DNAV_MAGIC || ver != DNAV_VERSION {
        return None;
    }
    let poly_count = i32::from_le_bytes(raw[24..28].try_into().ok()?) as usize;
    let vert_count = i32::from_le_bytes(raw[28..32].try_into().ok()?) as usize;
    let off_mesh_base = i32::from_le_bytes(raw[56..60].try_into().ok()?).max(0) as usize;
    let bmin = [
        f32::from_le_bytes(raw[72..76].try_into().ok()?),
        f32::from_le_bytes(raw[76..80].try_into().ok()?),
        f32::from_le_bytes(raw[80..84].try_into().ok()?),
    ];
    let bmax = [
        f32::from_le_bytes(raw[84..88].try_into().ok()?),
        f32::from_le_bytes(raw[88..92].try_into().ok()?),
        f32::from_le_bytes(raw[92..96].try_into().ok()?),
    ];

    let verts_end = DT_MESH_HEADER_BYTES.checked_add(vert_count.checked_mul(12)?)?;
    let polys_end = verts_end.checked_add(poly_count.checked_mul(DT_POLY_BYTES)?)?;
    if polys_end > raw.len() {
        return None;
    }

    let mut verts = Vec::with_capacity(vert_count);
    for chunk in raw[DT_MESH_HEADER_BYTES..verts_end].chunks_exact(12) {
        verts.push([
            f32::from_le_bytes(chunk[0..4].try_into().expect("4B")),
            f32::from_le_bytes(chunk[4..8].try_into().expect("4B")),
            f32::from_le_bytes(chunk[8..12].try_into().expect("4B")),
        ]);
    }

    let mut polys = Vec::with_capacity(poly_count);
    let mut ext_edges_by_side: [Vec<(u16, u8)>; 4] = [Vec::new(), Vec::new(), Vec::new(), Vec::new()];
    for (pi, chunk) in raw[verts_end..polys_end]
        .chunks_exact(DT_POLY_BYTES)
        .enumerate()
    {
        let mut pverts = [0u16; DT_VERTS_PER_POLYGON];
        let mut pneis = [0u16; DT_VERTS_PER_POLYGON];
        for i in 0..DT_VERTS_PER_POLYGON {
            pverts[i] = u16::from_le_bytes(chunk[4 + i * 2..6 + i * 2].try_into().expect("2B"));
            pneis[i] = u16::from_le_bytes(chunk[16 + i * 2..18 + i * 2].try_into().expect("2B"));
        }
        let flags = u16::from_le_bytes(chunk[28..30].try_into().expect("2B"));
        let vert_count_p = chunk[30].min(DT_VERTS_PER_POLYGON as u8);
        let area_and_type = chunk[31];
        let area = area_and_type & 0x3F;
        let poly_type = area_and_type >> 6;
        let walkable = poly_type == 0
            && pi < off_mesh_base
            && (flags & POLY_FLAG_WALK) != 0
            && (flags & POLY_FLAG_UNREACHABLE) == 0
            && (flags & POLY_FLAG_SWIM_SEA) == 0
            && !((flags & POLY_FLAG_DISABLED) != 0 && (flags & POLY_FLAG_DOOR) == 0)
            && !matches!(
                area,
                POLY_AREA_WATER_DEEP | POLY_AREA_WATER_SEA | POLY_AREA_WATER
            )
            && vert_count_p >= 3;

        let mut center = [0.0f32; 3];
        let mut bmin_xz = [f32::INFINITY, f32::INFINITY];
        let mut bmax_xz = [f32::NEG_INFINITY, f32::NEG_INFINITY];
        let vc = usize::from(vert_count_p);
        let mut valid_verts = true;
        for &vi in &pverts[..vc] {
            let Some(&v) = verts.get(usize::from(vi)) else {
                valid_verts = false;
                break;
            };
            center[0] += v[0];
            center[1] += v[1];
            center[2] += v[2];
            bmin_xz[0] = bmin_xz[0].min(v[0]);
            bmin_xz[1] = bmin_xz[1].min(v[2]);
            bmax_xz[0] = bmax_xz[0].max(v[0]);
            bmax_xz[1] = bmax_xz[1].max(v[2]);
        }
        if valid_verts && vc > 0 {
            let inv = 1.0 / (vc as f32);
            center[0] *= inv;
            center[1] *= inv;
            center[2] *= inv;
        }
        let walkable = walkable && valid_verts;
        if walkable {
            for (ei, &nei) in pneis[..vc].iter().enumerate() {
                if nei & DT_EXT_LINK != 0 {
                    let side = (nei & 0x0F) as u8;
                    if matches!(side, 0 | 2 | 4 | 6) {
                        ext_edges_by_side[usize::from(side / 2)].push((pi as u16, ei as u8));
                    }
                }
            }
        }
        polys.push(NavPoly {
            verts: pverts,
            neis: pneis,
            flags,
            vert_count: vert_count_p,
            area,
            poly_type,
            walkable,
            center,
            bmin_xz,
            bmax_xz,
        });
    }

    Some(NavTile {
        key,
        bmin,
        bmax,
        verts,
        polys,
        off_mesh_base,
        ext_edges_by_side,
    })
}

fn try_load_index_cache(
    cache_path: &Path,
    source_file_len: u64,
    nm_len: u64,
    hdr: &NavMeshSetHeader,
) -> Result<Vec<TileSlice>, NavMeshError> {
    let f = File::open(cache_path)?;
    let mut rd = BufReader::new(f);
    let mut head = [0u8; 40];
    rd.read_exact(&mut head)?;
    if &head[0..4] != INDEX_CACHE_MAGIC {
        return Err(NavMeshError::InvalidHeader("bad index cache magic"));
    }
    let ver = u32::from_le_bytes(head[4..8].try_into().expect("4B"));
    let src_len = u64::from_le_bytes(head[8..16].try_into().expect("8B"));
    let cached_nm_len = u64::from_le_bytes(head[16..24].try_into().expect("8B"));
    let grid_w = i32::from_le_bytes(head[24..28].try_into().expect("4B"));
    let grid_h = i32::from_le_bytes(head[28..32].try_into().expect("4B"));
    let num_tiles = u32::from_le_bytes(head[32..36].try_into().expect("4B"));
    let count = u32::from_le_bytes(head[36..40].try_into().expect("4B")) as usize;
    if ver != INDEX_CACHE_VERSION
        || src_len != source_file_len
        || cached_nm_len != nm_len
        || grid_w != hdr.grid_w
        || grid_h != hdr.grid_h
        || num_tiles != hdr.num_tiles
        || count > 500_000
    {
        return Err(NavMeshError::InvalidHeader("stale navmesh index cache"));
    }
    let mut out = Vec::with_capacity(count);
    let mut rec = [0u8; 24];
    for _ in 0..count {
        rd.read_exact(&mut rec)?;
        out.push(TileSlice {
            key: TileKey {
                tx: i32::from_le_bytes(rec[0..4].try_into().expect("4B")),
                ty: i32::from_le_bytes(rec[4..8].try_into().expect("4B")),
                layer: i32::from_le_bytes(rec[8..12].try_into().expect("4B")),
            },
            file_offset: u64::from_le_bytes(rec[12..20].try_into().expect("8B")),
            data_size: u32::from_le_bytes(rec[20..24].try_into().expect("4B")),
        });
    }
    Ok(out)
}

fn save_index_cache(
    cache_path: &Path,
    source_file_len: u64,
    nm_len: u64,
    hdr: &NavMeshSetHeader,
    slices: &[TileSlice],
) -> Result<(), NavMeshError> {
    if let Some(parent) = cache_path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let tmp_path = cache_path.with_extension("bin.tmp");
    let f = File::create(&tmp_path)?;
    {
        let mut wr = BufWriter::new(f);
        wr.write_all(INDEX_CACHE_MAGIC)?;
        wr.write_all(&INDEX_CACHE_VERSION.to_le_bytes())?;
        wr.write_all(&source_file_len.to_le_bytes())?;
        wr.write_all(&nm_len.to_le_bytes())?;
        wr.write_all(&hdr.grid_w.to_le_bytes())?;
        wr.write_all(&hdr.grid_h.to_le_bytes())?;
        wr.write_all(&hdr.num_tiles.to_le_bytes())?;
        wr.write_all(&(slices.len() as u32).to_le_bytes())?;
        for s in slices {
            wr.write_all(&s.key.tx.to_le_bytes())?;
            wr.write_all(&s.key.ty.to_le_bytes())?;
            wr.write_all(&s.key.layer.to_le_bytes())?;
            wr.write_all(&s.file_offset.to_le_bytes())?;
            wr.write_all(&s.data_size.to_le_bytes())?;
        }
        wr.flush()?;
    }
    if cache_path.exists() {
        let _ = std::fs::remove_file(cache_path);
    }
    std::fs::rename(&tmp_path, cache_path)?;
    Ok(())
}

#[inline]
fn ext_side_delta(side: u8) -> Option<(i32, i32, u8)> {
    match side {
        0 => Some((1, 0, 4)),
        2 => Some((0, 1, 6)),
        4 => Some((-1, 0, 0)),
        6 => Some((0, -1, 2)),
        _ => None,
    }
}

fn clip_border_portal(
    side: u8,
    va: [f32; 3],
    vb: [f32; 3],
    nva: [f32; 3],
    nvb: [f32; 3],
) -> Option<([f32; 3], [f32; 3])> {
    let (a0, b0, c0, d0, y0a, y0b, y1a, y1b, x_border) = match side {
        0 | 4 => (va[2], vb[2], nva[2], nvb[2], va[1], vb[1], nva[1], nvb[1], va[0]),
        2 | 6 => (va[0], vb[0], nva[0], nvb[0], va[1], vb[1], nva[1], nvb[1], va[2]),
        _ => return None,
    };
    let min0 = a0.min(b0);
    let max0 = a0.max(b0);
    let min1 = c0.min(d0);
    let max1 = c0.max(d0);
    let ov_min = min0.max(min1);
    let ov_max = max0.min(max1);
    if ov_max < ov_min + 0.05 {
        return None;
    }

    let mid_coord = 0.5 * (ov_min + ov_max);
    let y0 = interp_edge_y(a0, b0, y0a, y0b, mid_coord);
    let y1 = interp_edge_y(c0, d0, y1a, y1b, mid_coord);
    if (y0 - y1).abs() > 0.85 {
        return None;
    }

    let ya = interp_edge_y(a0, b0, y0a, y0b, ov_min);
    let yb = interp_edge_y(a0, b0, y0a, y0b, ov_max);
    let (pa, pb) = if matches!(side, 0 | 4) {
        ([x_border, ya, ov_min], [x_border, yb, ov_max])
    } else {
        ([ov_min, ya, x_border], [ov_max, yb, x_border])
    };
    Some((pa, pb))
}

#[inline]
fn interp_edge_y(c0: f32, c1: f32, y0: f32, y1: f32, c: f32) -> f32 {
    let span = c1 - c0;
    if span.abs() <= 1e-5 {
        return 0.5 * (y0 + y1);
    }
    let t = ((c - c0) / span).clamp(0.0, 1.0);
    y0 + (y1 - y0) * t
}

#[inline]
fn tri_area2_xz(a: [f32; 3], b: [f32; 3], c: [f32; 3]) -> f32 {
    (c[0] - a[0]) * (b[2] - a[2]) - (b[0] - a[0]) * (c[2] - a[2])
}

/// Ensure `(left, right)` are ordered consistently when crossing outward from `poly_center`
/// (`tri_area2_xz(poly_center, right, left) >= 0` matches our right/left convention).
#[inline]
fn orient_portal_lr(poly_center: [f32; 3], a: [f32; 3], b: [f32; 3]) -> ([f32; 3], [f32; 3]) {
    let cross = (a[0] - poly_center[0]) * (b[2] - poly_center[2])
        - (a[2] - poly_center[2]) * (b[0] - poly_center[0]);
    // In XZ with +X right and +Z forward: from center, left-to-right cross `(R - C) x (L - C)`
    //Wait: test `(0,0)` looking North `(0,1)`: `L=(-1,1), R=(1,1)` -> `cross(L, R) = (-1)(1) - (1)(1) = -2 < 0`!
    // Look North `(0, +Z)`: `a=(-1,1), b=(1,1)` has `a_x*b_z - a_z*b_x = -2 < 0`, so if `cross < 0`, `(a, b)` IS `(left, right)`!
    if cross <= 0.0 { (a, b) } else { (b, a) }
}

/// Standard Detour `dtNavMeshQuery::findStraightPath` (Simple Stupid Funnel Algorithm)
/// operating in `(x, z)` while carrying each portal vertex's exact 3D `y`.
fn string_pull_funnel(portals: &[([f32; 3], [f32; 3])]) -> Vec<[f32; 3]> {
    if portals.is_empty() {
        return Vec::new();
    }
    if portals.len() == 1 {
        return vec![portals[0].0];
    }

    let mut path = Vec::with_capacity(portals.len());
    let mut portal_apex = portals[0].0;
    let mut portal_left = portals[0].0;
    let mut portal_right = portals[0].1;
    let mut left_index = 0usize;
    let mut right_index = 0usize;

    let mut i = 1usize;
    while i < portals.len() {
        let (left, right) = portals[i];

        // Update right vertex.
        if tri_area2_xz(portal_apex, portal_right, right) <= 0.0 {
            if same_xz(portal_apex, portal_right)
                || tri_area2_xz(portal_apex, portal_left, right) > 0.0
            {
                portal_right = right;
                right_index = i;
            } else {
                path.push(portal_left);
                portal_apex = portal_left;
                let apex_index = left_index;
                portal_left = portal_apex;
                portal_right = portal_apex;
                left_index = apex_index;
                right_index = apex_index;
                i = apex_index + 1;
                continue;
            }
        }

        // Update left vertex.
        if tri_area2_xz(portal_apex, portal_left, left) >= 0.0 {
            if same_xz(portal_apex, portal_left)
                || tri_area2_xz(portal_apex, portal_right, left) < 0.0
            {
                portal_left = left;
                left_index = i;
            } else {
                path.push(portal_right);
                portal_apex = portal_right;
                let apex_index = right_index;
                portal_left = portal_apex;
                portal_right = portal_apex;
                left_index = apex_index;
                right_index = apex_index;
                i = apex_index + 1;
                continue;
            }
        }
        i += 1;
    }

    let goal = portals[portals.len() - 1].0;
    if path.last().is_none_or(|&p| !same_xz(p, goal)) {
        path.push(goal);
    }
    path
}

#[inline]
fn same_xz(a: [f32; 3], b: [f32; 3]) -> bool {
    (a[0] - b[0]).abs() < 1e-4 && (a[2] - b[2]).abs() < 1e-4
}

#[inline]
fn midpoint_3d(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [(a[0] + b[0]) * 0.5, (a[1] + b[1]) * 0.5, (a[2] + b[2]) * 0.5]
}

#[inline]
fn dist_3d(a: [f32; 3], b: [f32; 3]) -> f32 {
    let dx = b[0] - a[0];
    let dy = b[1] - a[1];
    let dz = b[2] - a[2];
    (dx * dx + dy * dy + dz * dz).sqrt()
}

#[inline]
fn is_point_near_door(pos: [f32; 3], doors: &[[f32; 3]], radius_xz: f32, radius_y: f32) -> bool {
    let r2 = radius_xz * radius_xz;
    doors.iter().any(|&door| {
        let dx = pos[0] - door[0];
        let dz = pos[2] - door[2];
        let dy = (pos[1] - door[1]).abs();
        dx * dx + dz * dz <= r2 && dy <= radius_y
    })
}

#[inline]
fn is_portal_blocked_by_closed_door(portal_mid: [f32; 3], closed_doors: &[[f32; 3]]) -> bool {
    is_point_near_door(
        portal_mid,
        closed_doors,
        DEFAULT_CLOSED_DOOR_RADIUS_XZ,
        DEFAULT_CLOSED_DOOR_RADIUS_Y,
    )
}

#[inline]
fn is_poly_passable_with_doors(
    poly: &NavPoly,
    portal_mid: Option<[f32; 3]>,
    closed_doors: &[[f32; 3]],
    open_doors: &[[f32; 3]],
) -> bool {
    if !poly.walkable {
        return false;
    }
    if poly.area == POLY_AREA_DOOR_CLOSED {
        let unlocked = is_point_near_door(
            poly.center,
            open_doors,
            DEFAULT_OPEN_DOOR_RADIUS_XZ,
            DEFAULT_OPEN_DOOR_RADIUS_Y,
        ) || portal_mid.is_some_and(|mid| {
            is_point_near_door(
                mid,
                open_doors,
                DEFAULT_OPEN_DOOR_RADIUS_XZ,
                DEFAULT_OPEN_DOOR_RADIUS_Y,
            )
        });
        unlocked && !is_portal_blocked_by_closed_door(poly.center, closed_doors)
    } else {
        true
    }
}

fn point_in_poly_xz(x: f32, z: f32, poly: &NavPoly, verts: &[[f32; 3]]) -> bool {
    let vc = usize::from(poly.vert_count);
    let mut inside = false;
    let mut j = vc - 1;
    for i in 0..vc {
        let vi = verts[usize::from(poly.verts[i])];
        let vj = verts[usize::from(poly.verts[j])];
        if ((vi[2] > z) != (vj[2] > z))
            && (x < (vj[0] - vi[0]) * (z - vi[2]) / ((vj[2] - vi[2]).abs().max(1e-6) * (vj[2] - vi[2]).signum()) + vi[0])
        {
            inside = !inside;
        }
        j = i;
    }
    inside
}

fn closest_point_on_poly_xz(
    x: f32,
    z: f32,
    poly: &NavPoly,
    verts: &[[f32; 3]],
) -> (bool, [f32; 2], f32) {
    if point_in_poly_xz(x, z, poly, verts) {
        return (true, [x, z], 0.0);
    }
    let vc = usize::from(poly.vert_count);
    let mut best_d2 = f32::INFINITY;
    let mut best_pt = [poly.center[0], poly.center[2]];
    for i in 0..vc {
        let a = verts[usize::from(poly.verts[i])];
        let b = verts[usize::from(poly.verts[(i + 1) % vc])];
        let abx = b[0] - a[0];
        let abz = b[2] - a[2];
        let denom = abx * abx + abz * abz;
        let t = if denom <= 1e-8 {
            0.0
        } else {
            (((x - a[0]) * abx + (z - a[2]) * abz) / denom).clamp(0.0, 1.0)
        };
        let cx = a[0] + abx * t;
        let cz = a[2] + abz * t;
        let d2 = (x - cx) * (x - cx) + (z - cz) * (z - cz);
        if d2 < best_d2 {
            best_d2 = d2;
            best_pt = [cx, cz];
        }
    }
    (false, best_pt, best_d2)
}

#[inline]
fn point_to_segment_dist_sq_xz(px: f32, pz: f32, a: [f32; 3], b: [f32; 3]) -> f32 {
    let abx = b[0] - a[0];
    let abz = b[2] - a[2];
    let denom = abx * abx + abz * abz;
    let t = if denom <= 1e-8 {
        0.0
    } else {
        (((px - a[0]) * abx + (pz - a[2]) * abz) / denom).clamp(0.0, 1.0)
    };
    let cx = a[0] + abx * t;
    let cz = a[2] + abz * t;
    (px - cx) * (px - cx) + (pz - cz) * (pz - cz)
}

/// Determine which edge of `poly` the directed 2D segment `(ax, az) -> (bx, bz)` exits across.
/// Uses an orientation-independent outward normal test so CW and CCW windings both behave identically.
fn segment_exits_poly_edge(
    ax: f32,
    az: f32,
    bx: f32,
    bz: f32,
    poly: &NavPoly,
    verts: &[[f32; 3]],
) -> Option<(usize, [f32; 2])> {
    let rx = bx - ax;
    let rz = bz - az;
    if rx * rx + rz * rz <= 1e-10 {
        return None;
    }
    let vc = usize::from(poly.vert_count).min(DT_VERTS_PER_POLYGON);
    let mut best: Option<(f32, usize, [f32; 2])> = None;
    for edge_idx in 0..vc {
        let va = verts[usize::from(poly.verts[edge_idx])];
        let vb = verts[usize::from(poly.verts[(edge_idx + 1) % vc])];
        let sx = vb[0] - va[0];
        let sz = vb[2] - va[2];
        let mut nx = -sz;
        let mut nz = sx;
        if nx * (poly.center[0] - va[0]) + nz * (poly.center[2] - va[2]) > 0.0 {
            nx = -nx;
            nz = -nz;
        }
        if rx * nx + rz * nz <= 1e-6 {
            continue;
        }
        let denom = rx * sz - rz * sx;
        if denom.abs() <= 1e-8 {
            continue;
        }
        let qx = va[0] - ax;
        let qz = va[2] - az;
        let t = (qx * sz - qz * sx) / denom;
        let u = (qx * rz - qz * rx) / denom;
        if (-0.05..=1.05).contains(&t) && (-0.05..=1.05).contains(&u) {
            let tc = t.clamp(0.0, 1.0);
            let exit = [ax + rx * tc, az + rz * tc];
            if best.is_none_or(|(best_t, _, _)| tc < best_t) {
                best = Some((tc, edge_idx, exit));
            }
        }
    }
    if let Some((_, edge_idx, exit)) = best {
        return Some((edge_idx, exit));
    }
    // Fallback for grazing corner hits: nearest outward-facing edge to destination `(bx, bz)`.
    let mut fallback: Option<(f32, usize, [f32; 2])> = None;
    for edge_idx in 0..vc {
        let va = verts[usize::from(poly.verts[edge_idx])];
        let vb = verts[usize::from(poly.verts[(edge_idx + 1) % vc])];
        let sx = vb[0] - va[0];
        let sz = vb[2] - va[2];
        let mut nx = -sz;
        let mut nz = sx;
        if nx * (poly.center[0] - va[0]) + nz * (poly.center[2] - va[2]) > 0.0 {
            nx = -nx;
            nz = -nz;
        }
        if rx * nx + rz * nz <= 1e-6 {
            continue;
        }
        let d2 = point_to_segment_dist_sq_xz(bx, bz, va, vb);
        if fallback.is_none_or(|(best_d2, _, _)| d2 < best_d2) {
            let uc = if sx * sx + sz * sz > 1e-8 {
                (((bx - va[0]) * sx + (bz - va[2]) * sz) / (sx * sx + sz * sz)).clamp(0.0, 1.0)
            } else {
                0.5
            };
            fallback = Some((d2, edge_idx, [va[0] + sx * uc, va[2] + sz * uc]));
        }
    }
    fallback.map(|(_, edge_idx, exit)| (edge_idx, exit))
}

fn interpolate_poly_y(x: f32, z: f32, poly: &NavPoly, verts: &[[f32; 3]]) -> f32 {
    let vc = usize::from(poly.vert_count);
    let v0 = verts[usize::from(poly.verts[0])];
    for i in 1..(vc - 1) {
        let v1 = verts[usize::from(poly.verts[i])];
        let v2 = verts[usize::from(poly.verts[i + 1])];
        let d0x = v1[0] - v0[0];
        let d0z = v1[2] - v0[2];
        let d1x = v2[0] - v0[0];
        let d1z = v2[2] - v0[2];
        let denom = d0x * d1z - d1x * d0z;
        if denom.abs() <= 1e-7 {
            continue;
        }
        let px = x - v0[0];
        let pz = z - v0[2];
        let u = (px * d1z - d1x * pz) / denom;
        let v = (d0x * pz - px * d0z) / denom;
        if u >= -0.02 && v >= -0.02 && u + v <= 1.02 {
            let w = (1.0 - u - v).clamp(0.0, 1.0);
            return w * v0[1] + u.max(0.0) * v1[1] + v.max(0.0) * v2[1];
        }
    }
    poly.center[1]
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub(crate) struct SyntheticTileSpec<'a> {
        pub(crate) tx: i32,
        pub(crate) ty: i32,
        pub(crate) layer: i32,
        pub(crate) verts: &'a [[f32; 3]],
        /// `(verts, neis, flags, vert_count, area)`
        pub(crate) polys: &'a [([u16; 6], [u16; 6], u16, u8, u8)],
    }

    pub(crate) fn build_synthetic_nm(
        grid_w: i32,
        grid_h: i32,
        tile_w: f32,
        tiles: &[SyntheticTileSpec<'_>],
    ) -> Vec<u8> {
        let mut tile_blobs = Vec::with_capacity(tiles.len());
        let mut total_tiles_bytes = 0usize;
        for t in tiles {
            let vc = t.verts.len();
            let pc = t.polys.len();
            let dsz = DT_MESH_HEADER_BYTES + vc * 12 + pc * DT_POLY_BYTES;
            let mut blob = vec![0u8; TILE_FILE_HEADER_BYTES + dsz];
            // NavMeshTileHeader
            blob[8..12].copy_from_slice(&(dsz as i32).to_le_bytes());
            // dtMeshHeader
            let h = TILE_FILE_HEADER_BYTES;
            blob[h..h + 4].copy_from_slice(&DNAV_MAGIC.to_le_bytes());
            blob[h + 4..h + 8].copy_from_slice(&DNAV_VERSION.to_le_bytes());
            blob[h + 8..h + 12].copy_from_slice(&t.tx.to_le_bytes());
            blob[h + 12..h + 16].copy_from_slice(&t.ty.to_le_bytes());
            blob[h + 16..h + 20].copy_from_slice(&t.layer.to_le_bytes());
            blob[h + 24..h + 28].copy_from_slice(&(pc as i32).to_le_bytes());
            blob[h + 28..h + 32].copy_from_slice(&(vc as i32).to_le_bytes());
            blob[h + 56..h + 60].copy_from_slice(&(pc as i32).to_le_bytes()); // off_mesh_base = pc
            let mut bmin = [f32::INFINITY; 3];
            let mut bmax = [f32::NEG_INFINITY; 3];
            for (vi, v) in t.verts.iter().enumerate() {
                for a in 0..3 {
                    bmin[a] = bmin[a].min(v[a]);
                    bmax[a] = bmax[a].max(v[a]);
                }
                let vo = h + DT_MESH_HEADER_BYTES + vi * 12;
                blob[vo..vo + 4].copy_from_slice(&v[0].to_le_bytes());
                blob[vo + 4..vo + 8].copy_from_slice(&v[1].to_le_bytes());
                blob[vo + 8..vo + 12].copy_from_slice(&v[2].to_le_bytes());
            }
            for a in 0..3 {
                blob[h + 72 + a * 4..h + 76 + a * 4].copy_from_slice(&bmin[a].to_le_bytes());
                blob[h + 84 + a * 4..h + 88 + a * 4].copy_from_slice(&bmax[a].to_le_bytes());
            }
            for (pi, (pv, pn, flags, p_vc, area)) in t.polys.iter().enumerate() {
                let po = h + DT_MESH_HEADER_BYTES + vc * 12 + pi * DT_POLY_BYTES;
                for i in 0..6 {
                    blob[po + 4 + i * 2..po + 6 + i * 2].copy_from_slice(&pv[i].to_le_bytes());
                    blob[po + 16 + i * 2..po + 18 + i * 2].copy_from_slice(&pn[i].to_le_bytes());
                }
                blob[po + 28..po + 30].copy_from_slice(&flags.to_le_bytes());
                blob[po + 30] = *p_vc;
                blob[po + 31] = *area & 0x3F;
            }
            total_tiles_bytes += blob.len();
            tile_blobs.push(blob);
        }

        let mut out = Vec::with_capacity(NAVMESH_SET_HEADER_BYTES + tiles.len() * 4 + total_tiles_bytes);
        out.extend_from_slice(&MSET_MAGIC.to_le_bytes());
        out.extend_from_slice(&MSET_VERSION.to_le_bytes());
        out.extend_from_slice(&(tiles.len() as i32).to_le_bytes());
        out.extend_from_slice(&grid_w.to_le_bytes());
        out.extend_from_slice(&grid_h.to_le_bytes());
        out.extend_from_slice(&[0u8; 12]); // orig = (0,0,0)
        out.extend_from_slice(&tile_w.to_le_bytes());
        out.extend_from_slice(&tile_w.to_le_bytes());
        out.extend_from_slice(&(tiles.len() as i32).to_le_bytes());
        out.extend_from_slice(&1024i32.to_le_bytes());
        let mut cursor = 0u32;
        for blob in &tile_blobs {
            out.extend_from_slice(&cursor.to_le_bytes());
            cursor += blob.len() as u32;
        }
        for blob in tile_blobs {
            out.extend_from_slice(&blob);
        }
        out
    }

    #[test]
    fn funnel_paths_around_l_corridor_across_tiles_and_respects_closed_doors() {
        // Tile (0,0) spans [0..50, 0..50] with 2 polys forming an L:
        //   P0: (0,0)-(10,0)-(10,20)-(0,20) [entry corridor going North]
        //   P1: (10,10)-(50,10)-(50,20)-(10,20) [corridor turning East to border x=50]
        // Tile (1,0) spans [50..100, 0..50]:
        //   P0: (50,10)-(70,10)-(70,20)-(50,20) [sloped ramp rising from y=10 to y=13]
        // Water poly P2 in Tile (0,0) has area=5/flag=0x0020 and must never be walked.
        let verts0 = [
            [0.0, 10.0, 0.0],   // 0
            [10.0, 10.0, 0.0],  // 1
            [10.0, 10.0, 10.0], // 2
            [10.0, 10.0, 20.0], // 3
            [0.0, 10.0, 20.0],  // 4
            [50.0, 10.0, 10.0], // 5
            [50.0, 10.0, 20.0], // 6
        ];
        // CW winding (0 -> 4 -> 3 -> 2 -> 1): edge (3->2) is at x=10, z=[20..10] connecting to P1!
        let p0_0 = ([0, 4, 3, 2, 1, 0], [0, 0, 2, 0, 0, 0], POLY_FLAG_WALK, 5, 12);
        // P1: (2 -> 3 -> 6 -> 5): edge 0=(2->3) connects back to P0(1-based=1), edge 2=(6->5) is at x=50 (side 0 = +X)
        let p0_1 = (
            [2, 3, 6, 5, 0, 0],
            [1, 0, DT_EXT_LINK | 0, 0, 0, 0],
            POLY_FLAG_WALK,
            4,
            12,
        );
        // Unwalkable water polygon in tile (0,0)
        let p0_water = ([0, 1, 2, 3, 0, 0], [0; 6], POLY_FLAG_DISABLED_OR_SEA, 4, POLY_AREA_WATER);

        let verts1 = [
            [50.0, 10.0, 10.0], // 0
            [50.0, 10.0, 20.0], // 1
            [70.0, 13.0, 20.0], // 2
            [70.0, 13.0, 10.0], // 3
        ];
        // P0 in tile (1,0): edge 0=(0->1) at x=50 (side 4 = -X)
        let p1_0 = ([0, 1, 2, 3, 0, 0], [DT_EXT_LINK | 4, 0, 0, 0, 0, 0], POLY_FLAG_WALK, 4, 1);

        let nm = build_synthetic_nm(
            4,
            4,
            50.0,
            &[
                SyntheticTileSpec {
                    tx: 0,
                    ty: 0,
                    layer: 0,
                    verts: &verts0,
                    polys: &[p0_0, p0_1, p0_water],
                },
                SyntheticTileSpec {
                    tx: 1,
                    ty: 0,
                    layer: 0,
                    verts: &verts1,
                    polys: &[p1_0],
                },
            ],
        );

        let mesh = DetourNavMesh::from_bytes(nm).unwrap();
        assert_eq!(mesh.indexed_tile_count(), 2);

        // Ramp Y height sampling in Tile (1,0)
        let mid_y = mesh.sample_walkable_height([60.0, 11.0, 15.0]).unwrap();
        assert!((mid_y - 11.5).abs() < 0.05, "expected sloped ramp y~11.5 got {mid_y}");

        // Cross-tile L-corridor pathing with funnel corner waypoint around (10, *, 10)
        let res = mesh
            .find_path([5.0, 10.0, 2.0], [65.0, 12.5, 15.0], &[], 128)
            .expect("path must succeed");
        assert!(res.reached_goal);
        assert!(
            res.waypoints.iter().any(|w| (w[0] - 10.0).abs() < 0.25 && (w[2] - 10.0).abs() < 0.25),
            "funnel should hug inner L-corner (10,*,10), got {:?}",
            res.waypoints
        );

        // Closing the tile-boundary doorway at (50, 10, 15) stops path at doorway without reaching goal.
        let blocked = mesh
            .find_path([5.0, 10.0, 2.0], [65.0, 12.5, 15.0], &[[50.0, 10.0, 15.0]], 128)
            .expect("partial path must still guide up to closed door");
        assert!(!blocked.reached_goal);
        assert!(
            blocked.waypoints.last().unwrap()[0] < 49.8,
            "path must halt before closed doorway, got {:?}",
            blocked.waypoints
        );
    }

    #[test]
    fn retail_chernarusplus_navmesh_loads_berezino_if_present() {
        let std_pbo = Path::new(r"C:\Program Files (x86)\Steam\steamapps\common\DayZ\addons\worlds_chernarusplus_nav.pbo");
        if !std_pbo.is_file() {
            return;
        }
        let cache_dir = std::env::temp_dir().join("dayz_nav_test_cache");
        let _ = std::fs::remove_dir_all(&cache_dir);
        let mesh = DetourNavMesh::open_pbo(std_pbo, Some(&cache_dir.join("navmesh_index.bin"))).unwrap();
        assert_eq!(mesh.header().grid_w, 307);
        assert_eq!(mesh.header().tile_w, 50.0);
        assert!(mesh.indexed_tile_count() > 90_000);

        // Warm reload via cache must also work
        let mesh2 = DetourNavMesh::open_pbo(std_pbo, Some(&cache_dir.join("navmesh_index.bin"))).unwrap();
        assert_eq!(mesh2.indexed_tile_count(), mesh.indexed_tile_count());

        // Path in Berezino across a real street/tile boundary
        let y0 = mesh2.sample_walkable_height([12210.0, 20.5, 9505.0]);
        assert!(y0.is_some(), "expected walkable navmesh polygon in Berezino");
        let path = mesh2
            .find_path([12210.0, y0.unwrap(), 9505.0], [12265.0, 19.0, 9510.0], &[], 256)
            .expect("Berezino cross-tile path must succeed");
        assert!(path.reached_goal, "expected cross-tile Berezino path to reach goal");
        let _ = std::fs::remove_dir_all(&cache_dir);
    }

    #[test]
    fn move_along_surface_blocks_wall_crossing_between_disconnected_polys() {
        // P0: x=[0..10], z=[0..10], P1: x=[10.1..20], z=[0..10], separated by a thin 0.1m wall (nei=0).
        // Even with a wide step that lands inside P1, move_along_surface must hit the wall and stay in P0.
        let verts = [
            [0.0, 10.0, 0.0],   // 0
            [10.0, 10.0, 0.0],  // 1
            [10.0, 10.0, 10.0], // 2
            [0.0, 10.0, 10.0],  // 3
            [10.1, 10.0, 0.0],  // 4
            [20.0, 10.0, 0.0],  // 5
            [20.0, 10.0, 10.0], // 6
            [10.1, 10.0, 10.0], // 7
        ];
        let p0 = ([0, 3, 2, 1, 0, 0], [0; 6], POLY_FLAG_WALK, 4, POLY_AREA_GROUND);
        let p1 = ([4, 7, 6, 5, 0, 0], [0; 6], POLY_FLAG_WALK, 4, 8);
        let nm = build_synthetic_nm(
            2,
            2,
            50.0,
            &[SyntheticTileSpec {
                tx: 0,
                ty: 0,
                layer: 0,
                verts: &verts,
                polys: &[p0, p1],
            }],
        );
        let mesh = DetourNavMesh::from_bytes(nm).unwrap();
        let mv = mesh
            .move_along_surface([9.8, 10.0, 5.0], [10.4, 10.0, 5.5], &[])
            .expect("starting on P0 should clamp cleanly");
        assert!(mv.hit_wall, "thin wall between disconnected polys must block crossing");
        assert!(
            mv.position[0] <= 10.001,
            "clamped position must stay on starting poly side, got {:?}",
            mv.position
        );
        assert_eq!(mv.poly_area, POLY_AREA_GROUND);
    }

    #[test]
    fn move_along_surface_crosses_open_portal_and_blocks_closed_door() {
        let verts = [
            [0.0, 5.0, 0.0],   // 0
            [10.0, 5.0, 0.0],  // 1
            [10.0, 5.0, 10.0], // 2
            [0.0, 5.0, 10.0],  // 3
            [20.0, 5.0, 0.0],  // 4
            [20.0, 5.0, 10.0], // 5
        ];
        // P0 edge 2 = (2 -> 1) connects to P1 (1-based = 2)
        let p0 = ([0, 3, 2, 1, 0, 0], [0, 0, 2, 0, 0, 0], POLY_FLAG_WALK, 4, POLY_AREA_GROUND);
        // P1 edge 0 = (1 -> 2) connects back to P0 (1-based = 1)
        let p1 = ([1, 2, 5, 4, 0, 0], [1, 0, 0, 0, 0, 0], POLY_FLAG_WALK, 4, 8);
        let nm = build_synthetic_nm(
            2,
            2,
            50.0,
            &[SyntheticTileSpec {
                tx: 0,
                ty: 0,
                layer: 0,
                verts: &verts,
                polys: &[p0, p1],
            }],
        );
        let mesh = DetourNavMesh::from_bytes(nm).unwrap();

        let open_mv = mesh
            .move_along_surface([9.7, 5.0, 5.0], [10.4, 5.0, 5.0], &[])
            .unwrap();
        assert!(!open_mv.hit_wall, "connected open portal must allow crossing");
        assert!((open_mv.position[0] - 10.4).abs() < 1e-3);
        assert_eq!(open_mv.poly_area, 8);

        let door_mv = mesh
            .move_along_surface([9.7, 5.0, 5.0], [10.4, 5.0, 5.0], &[[10.0, 5.0, 5.0]])
            .unwrap();
        assert!(door_mv.hit_wall, "closed door at portal midpoint must block crossing");
        assert!(door_mv.position[0] <= 10.001, "must stay on P0 side: {:?}", door_mv.position);
        assert_eq!(door_mv.poly_area, POLY_AREA_GROUND);
    }

    #[test]
    fn resolve_nav_surface_y_uses_exact_terrain_for_area_1_and_nav_y_for_interior() {
        let terrain = TerrainHeightfield::from_heights(4, 4, 10.0, vec![12.5; 16]).unwrap();
        // Coarse area=1 exterior polygon keeps exact terrain height 12.5 instead of inflated 20.0.
        let exterior_y = resolve_nav_surface_y(15.0, 15.0, 20.0, POLY_AREA_GROUND, Some(&terrain));
        assert!((exterior_y - 12.5).abs() < 1e-4, "got {exterior_y}");

        // Interior building floor (area=8) retains elevated navmesh Y 16.2.
        let interior_y = resolve_nav_surface_y(15.0, 15.0, 16.2, 8, Some(&terrain));
        assert!((interior_y - 16.2).abs() < 1e-4, "got {interior_y}");
    }

    #[test]
    fn unreachable_roof_polys_and_deep_water_are_excluded() {
        let verts = [
            // P0: walkable ground floor at y=5.0
            [0.0, 5.0, 0.0],
            [10.0, 5.0, 0.0],
            [10.0, 5.0, 10.0],
            [0.0, 5.0, 10.0],
            // P1: UNREACHABLE roof directly above at y=13.0 (flags = WALK | UNREACHABLE = 0x8001)
            [0.0, 13.0, 0.0],
            [10.0, 13.0, 0.0],
            [10.0, 13.0, 10.0],
            [0.0, 13.0, 10.0],
            // P2: deep water at x=[12..20], area=3
            [12.0, 5.0, 0.0],
            [20.0, 5.0, 0.0],
            [20.0, 5.0, 10.0],
            [12.0, 5.0, 10.0],
        ];
        let p0 = ([0, 3, 2, 1, 0, 0], [0; 6], POLY_FLAG_WALK, 4, POLY_AREA_GROUND);
        let p1 = (
            [4, 7, 6, 5, 0, 0],
            [0; 6],
            POLY_FLAG_WALK | POLY_FLAG_UNREACHABLE,
            4,
            POLY_AREA_GROUND,
        );
        let p2 = (
            [8, 11, 10, 9, 0, 0],
            [0; 6],
            POLY_FLAG_WALK | POLY_FLAG_SWIM,
            4,
            POLY_AREA_WATER_DEEP,
        );
        let nm = build_synthetic_nm(
            2,
            2,
            50.0,
            &[SyntheticTileSpec {
                tx: 0,
                ty: 0,
                layer: 0,
                verts: &verts,
                polys: &[p0, p1, p2],
            }],
        );
        let mesh = DetourNavMesh::from_bytes(nm).unwrap();

        // Query right at roof height y=12.5 must NOT match the UNREACHABLE roof; it snaps to ground y=5.0.
        let (_, near, _) = mesh
            .find_nearest_poly_with_area([5.0, 12.5, 5.0], [2.0, 10.0, 2.0])
            .expect("should fall back to ground floor");
        assert!((near[1] - 5.0).abs() < 1e-3, "snapped onto unreachable roof: {near:?}");
        assert!(
            mesh.sample_walkable_height([5.0, 13.0, 5.0]).is_none(),
            "unreachable roof must not be sampleable"
        );
        assert!(
            mesh.sample_walkable_height([15.0, 5.0, 5.0]).is_none(),
            "deep water polygon must not be walkable"
        );
    }

    #[test]
    fn retail_door_closed_area_13_is_blocked_by_default_and_unlocked_when_opened() {
        // Exterior P0 (x in [0..10]) -> Door threshold P1 (area=13, flags=0x0007 WALK|DISABLED|DOOR, x in [10..11]) -> Interior P2 (area=8, x in [11..20]).
        let verts = [
            [0.0, 6.0, 0.0],   // 0
            [10.0, 6.0, 0.0],  // 1
            [10.0, 6.0, 10.0], // 2
            [0.0, 6.0, 10.0],  // 3
            [11.0, 6.0, 0.0],  // 4
            [11.0, 6.0, 10.0], // 5
            [20.0, 6.0, 0.0],  // 6
            [20.0, 6.0, 10.0], // 7
        ];
        // P0 edge 2 (2->1) -> P1 (1-based=2)
        let p0 = ([0, 3, 2, 1, 0, 0], [0, 0, 2, 0, 0, 0], POLY_FLAG_WALK, 4, POLY_AREA_GROUND);
        // P1 edge 0 (1->2) -> P0 (1), edge 2 (5->4) -> P2 (3)
        let p1 = (
            [1, 2, 5, 4, 0, 0],
            [1, 0, 3, 0, 0, 0],
            POLY_FLAG_WALK | POLY_FLAG_DISABLED | POLY_FLAG_DOOR,
            4,
            POLY_AREA_DOOR_CLOSED,
        );
        // P2 edge 0 (4->5) -> P1 (2)
        let p2 = (
            [4, 5, 7, 6, 0, 0],
            [2, 0, 0, 0, 0, 0],
            POLY_FLAG_WALK | POLY_FLAG_INSIDE,
            4,
            POLY_AREA_BUILDING,
        );
        let nm = build_synthetic_nm(
            2,
            2,
            50.0,
            &[SyntheticTileSpec {
                tx: 0,
                ty: 0,
                layer: 0,
                verts: &verts,
                polys: &[p0, p1, p2],
            }],
        );
        let mesh = DetourNavMesh::from_bytes(nm).unwrap();

        // With empty open_doors, the unopened area=13 door MUST block pathing, surface stepping, and melee LOS!
        let closed_path = mesh
            .find_path_with_doors([5.0, 6.0, 5.0], [15.0, 6.0, 5.0], &[], &[], 64)
            .unwrap();
        assert!(!closed_path.reached_goal, "closed area=13 door must block path by default");
        let closed_mv = mesh
            .move_along_surface_with_doors([9.6, 6.0, 5.0], [11.5, 6.0, 5.0], &[], &[])
            .unwrap();
        assert!(closed_mv.hit_wall, "closed area=13 door must block move_along_surface");
        assert!(closed_mv.position[0] <= 10.005);
        assert!(
            !mesh.is_walkable_segment_clear([9.6, 6.0, 5.0], [11.5, 6.0, 5.0], &[], &[]),
            "segment across closed area=13 door must NOT be clear"
        );

        // Open the door (player cursor hit at y=7.3 above floor y=6.0): path, step, and LOS now pass!
        let open_doors = [[10.5, 7.3, 5.0]];
        let open_path = mesh
            .find_path_with_doors([5.0, 6.0, 5.0], [15.0, 6.0, 5.0], &[], &open_doors, 64)
            .unwrap();
        assert!(open_path.reached_goal, "opened area=13 door must allow pathing");
        let open_mv = mesh
            .move_along_surface_with_doors([9.6, 6.0, 5.0], [11.5, 6.0, 5.0], &[], &open_doors)
            .unwrap();
        assert!(!open_mv.hit_wall, "opened area=13 door must allow move_along_surface");
        assert!((open_mv.position[0] - 11.5).abs() < 1e-3);
        assert!(
            mesh.is_walkable_segment_clear([9.6, 6.0, 5.0], [11.5, 6.0, 5.0], &[], &open_doors),
            "segment across opened area=13 door must be clear"
        );
    }

    #[test]
    fn walkable_segment_allows_same_room_wall_hugger_and_blocks_across_wall() {
        // Two disconnected rooms separated by a 0.90m navmesh erosion gap (wall at x=10.0,
        // Room A poly x=[0.0..9.55], Room B poly x=[10.45..20.0]).
        let verts = [
            [0.0, 6.0, 0.0],
            [9.55, 6.0, 0.0],
            [9.55, 6.0, 10.0],
            [0.0, 6.0, 10.0],
            [10.45, 6.0, 0.0],
            [20.0, 6.0, 0.0],
            [20.0, 6.0, 10.0],
            [10.45, 6.0, 10.0],
        ];
        let p0 = ([0, 3, 2, 1, 0, 0], [0; 6], POLY_FLAG_WALK | POLY_FLAG_INSIDE, 4, POLY_AREA_BUILDING);
        let p1 = ([4, 7, 6, 5, 0, 0], [0; 6], POLY_FLAG_WALK | POLY_FLAG_INSIDE, 4, POLY_AREA_BUILDING);
        let nm = build_synthetic_nm(
            2,
            2,
            50.0,
            &[SyntheticTileSpec {
                tx: 0,
                ty: 0,
                layer: 0,
                verts: &verts,
                polys: &[p0, p1],
            }],
        );
        let mesh = DetourNavMesh::from_bytes(nm).unwrap();

        // Player hugs Room A wall at x=9.80 (0.25m past eroded edge 9.55, still on Room A side of wall):
        // zombie at x=8.50 in Room A MUST have clear melee segment!
        assert!(
            mesh.is_walkable_segment_clear([8.50, 6.0, 5.0], [9.80, 6.0, 5.0], &[], &[]),
            "same-room player backed up against a wall must remain hittable"
        );

        // Player on Room B side of wall at x=10.25 (closer to Room B poly x=10.45):
        // zombie at x=8.50 in Room A MUST be blocked!
        assert!(
            !mesh.is_walkable_segment_clear([8.50, 6.0, 5.0], [10.25, 6.0, 5.0], &[], &[]),
            "player on opposite side of interior wall must NOT be hittable"
        );
    }

    #[test]
    #[ignore = "requires local DayZServer installation with ChernarusPlus navmesh PBO"]
    fn local_chernarusplus_land_house_2b01_doors_and_roof_parity() {
        let pbo = Path::new(r"C:\Program Files (x86)\Steam\steamapps\common\DayZServer\addons\worlds_chernarusplus_nav.pbo");
        assert!(pbo.is_file(), "missing retail ChernarusPlus navmesh PBO at {}", pbo.display());
        let cache_env = std::env::var_os("DAYZ_NAVMESH_CACHE");
        let cache_opt = cache_env.as_deref().map(Path::new).filter(|p| p.is_file());
        let mesh = DetourNavMesh::open_pbo(pbo, cache_opt).expect("open retail navmesh");

        let outside_front = [13004.05f32, 6.01, 8214.58];
        let inside_hall = [13001.12f32, 6.04, 8213.10];
        let front_door_hit = [13002.20f32, 7.30, 8214.37];
        let back_ext_door_hit = [12996.43f32, 7.20, 8207.62]; // tile (259,164) pi=22 area=13 flags=0x0007
        let interior_door_hit = [13001.57f32, 7.20, 8210.30]; // tile (260,164) pi=14 area=13 flags=0x0007

        // 1. All doors unopened -> zombie outside CANNOT path into house through front OR back door!
        let closed = mesh
            .find_path_with_doors(outside_front, inside_hall, &[], &[], 256)
            .expect("path query should return partial path");
        assert!(
            !closed.reached_goal,
            "zombie must NOT enter land_house_2b01 when all doors are closed! waypoints={:?}",
            closed.waypoints
        );

        // 2. Open front door -> zombie CAN path right into hallway!
        let front_open = mesh
            .find_path_with_doors(outside_front, inside_hall, &[], &[front_door_hit], 256)
            .expect("path query with open front door");
        assert!(
            front_open.reached_goal,
            "zombie must enter land_house_2b01 once front door is opened! waypoints={:?}",
            front_open.waypoints
        );

        // 3. Close front door and open back exterior door ONLY -> reaches back room across tile boundary,
        //    but STILL cannot pass closed interior door pi=14 into inside_hall!
        let back_only = mesh
            .find_path_with_doors(
                outside_front,
                inside_hall,
                &[front_door_hit],
                &[back_ext_door_hit],
                512,
            )
            .expect("path query with only back exterior door open");
        assert!(
            !back_only.reached_goal,
            "closed interior door pi=14 must still block entry into inside_hall"
        );

        // 4. Open BOTH back exterior door (0x0007) AND interior door (0x0007) -> zombie wraps around house,
        //    crosses tile boundary (260,164)->(259,164)->(260,164), and reaches inside_hall!
        let back_and_interior_open = mesh
            .find_path_with_doors(
                outside_front,
                inside_hall,
                &[front_door_hit],
                &[back_ext_door_hit, interior_door_hit],
                512,
            )
            .expect("path query with back + interior doors open");
        assert!(
            back_and_interior_open.reached_goal,
            "zombie must reach inside_hall via opened back + interior doors! waypoints={:?}",
            back_and_interior_open.waypoints
        );

        // 5. Roof height query must NOT snap onto UNREACHABLE roof (y ~ 13.1m); must snap to interior floor <= 9.5m!
        let (_, roof_snap, _) = mesh
            .find_nearest_poly_with_area([13001.40, 13.11, 8211.60], [3.0, 10.0, 3.0])
            .expect("should find walkable interior floor below roof");
        assert!(
            roof_snap[1] < 10.0,
            "must NOT snap onto UNREACHABLE roof polygon at y=13.1m, got {roof_snap:?}"
        );
    }
}
