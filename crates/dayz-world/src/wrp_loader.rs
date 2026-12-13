//! Real `.wrp` / `ChernarusPlus.wrp` loader supporting standalone `.wrp` files and
//! bounded streaming extraction from PBO containers (`worlds_chernarusplus.pbo`).

use crate::terrain::{TerrainError, TerrainHeightfield, WorldBounds};
use crate::wrp32::{self, DecodeError, HeightCandidate, Limits};
use std::fmt;
use std::fs::File;
use std::io::{BufReader, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

/// Maximum prefix read from a `.wrp` file/member (`96 MiB`, matching `wrp32::Limits::default().max_scan_bytes`).
pub const MAX_WRP_PREFIX_BYTES: usize = 96 << 20;

const PBO_VERS_TAG: u32 = 0x5665_7273;
const MAX_PBO_HEADER_BYTES: usize = 8 * 1024 * 1024;
const MAX_PBO_ENTRIES: usize = 200_000;
const MAX_PBO_STRING_LEN: usize = 4096;

#[derive(Debug)]
pub enum WrpLoadError {
    Io(std::io::Error),
    WrpDecode(DecodeError),
    Terrain(TerrainError),
    MalformedPbo(&'static str),
    CompressedMemberUnsupported,
    WrpMemberNotFound,
    InvalidHeader,
}

impl fmt::Display for WrpLoadError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(e) => write!(f, "I/O error loading WRP: {e}"),
            Self::WrpDecode(e) => write!(f, "WRP decode error: {e}"),
            Self::Terrain(e) => write!(f, "terrain heightfield error: {e}"),
            Self::MalformedPbo(msg) => write!(f, "malformed PBO container: {msg}"),
            Self::CompressedMemberUnsupported => {
                f.write_str("compressed WRP PBO member is not supported")
            }
            Self::WrpMemberNotFound => f.write_str("no matching .wrp member found in PBO"),
            Self::InvalidHeader => f.write_str("invalid or truncated OPRW32 header"),
        }
    }
}

impl std::error::Error for WrpLoadError {}

impl From<std::io::Error> for WrpLoadError {
    fn from(value: std::io::Error) -> Self {
        Self::Io(value)
    }
}

impl From<DecodeError> for WrpLoadError {
    fn from(value: DecodeError) -> Self {
        Self::WrpDecode(value)
    }
}

impl From<TerrainError> for WrpLoadError {
    fn from(value: TerrainError) -> Self {
        Self::Terrain(value)
    }
}

/// Lightweight 37-byte OPRW32 header metadata without decompressing the height grid.
#[derive(Debug, Clone, PartialEq)]
pub struct WrpHeaderInfo {
    pub version: u32,
    pub application_bytes: [u8; 8],
    pub extension: u8,
    pub land_columns: u32,
    pub land_rows: u32,
    pub terrain_columns: u32,
    pub terrain_rows: u32,
    pub land_cell_size: f32,
    pub terrain_cell_size: f32,
    pub world_bounds: WorldBounds,
}

/// Decoded WRP metadata plus queryable [`TerrainHeightfield`] and raw [`HeightCandidate`].
#[derive(Debug, Clone, PartialEq)]
pub struct LoadedWrp {
    pub member_name: Option<String>,
    pub metadata: WrpHeaderInfo,
    pub consumed_end: usize,
    pub source_bytes: usize,
    pub heightfield: TerrainHeightfield,
    pub candidate: HeightCandidate,
}

/// Parse only the 37-byte OPRW32 header prefix without decoding trees or height grids.
pub fn parse_wrp_header(bytes: &[u8]) -> Result<WrpHeaderInfo, WrpLoadError> {
    if bytes.len() < 37 || &bytes[0..4] != b"OPRW" {
        return Err(WrpLoadError::InvalidHeader);
    }
    let version = u32::from_le_bytes(bytes[4..8].try_into().expect("checked"));
    if version != 32 {
        return Err(WrpLoadError::InvalidHeader);
    }
    let mut application_bytes = [0u8; 8];
    application_bytes.copy_from_slice(&bytes[8..16]);
    let extension = bytes[16];
    let land_columns = u32::from_le_bytes(bytes[17..21].try_into().expect("checked"));
    let land_rows = u32::from_le_bytes(bytes[21..25].try_into().expect("checked"));
    let terrain_columns = u32::from_le_bytes(bytes[25..29].try_into().expect("checked"));
    let terrain_rows = u32::from_le_bytes(bytes[29..33].try_into().expect("checked"));
    let land_cell_size = f32::from_bits(u32::from_le_bytes(bytes[33..37].try_into().expect("checked")));

    if land_columns == 0
        || land_rows == 0
        || terrain_columns == 0
        || terrain_rows == 0
        || terrain_columns < land_columns
        || terrain_rows < land_rows
        || !terrain_columns.is_multiple_of(land_columns)
        || !terrain_rows.is_multiple_of(land_rows)
        || terrain_columns / land_columns != terrain_rows / land_rows
        || !land_cell_size.is_finite()
        || land_cell_size <= 0.0
    {
        return Err(WrpLoadError::InvalidHeader);
    }
    let subdivision = terrain_columns / land_columns;
    let terrain_cell_size = (land_cell_size as f64 / subdivision as f64) as f32;
    let world_bounds = WorldBounds {
        min_x: 0.0,
        min_z: 0.0,
        max_x: (terrain_columns as f64 * terrain_cell_size as f64) as f32,
        max_z: (terrain_rows as f64 * terrain_cell_size as f64) as f32,
        cell_size: terrain_cell_size,
        columns: terrain_columns,
        rows: terrain_rows,
    };

    Ok(WrpHeaderInfo {
        version,
        application_bytes,
        extension,
        land_columns,
        land_rows,
        terrain_columns,
        terrain_rows,
        land_cell_size,
        terrain_cell_size,
        world_bounds,
    })
}

/// Decode a `.wrp` byte slice (or prefix) into [`LoadedWrp`].
pub fn load_wrp_from_bytes(bytes: &[u8]) -> Result<LoadedWrp, WrpLoadError> {
    load_wrp_from_bytes_named(bytes, None, bytes.len())
}

fn load_wrp_from_bytes_named(
    bytes: &[u8],
    member_name: Option<String>,
    total_source_bytes: usize,
) -> Result<LoadedWrp, WrpLoadError> {
    let header_info = parse_wrp_header(bytes)?;
    let cancel = AtomicBool::new(false);
    let candidate = wrp32::decode_candidate(bytes, Limits::default(), &cancel)?;
    let heightfield = TerrainHeightfield::from_wrp(&candidate)?;
    let consumed_end = candidate.consumed_end;
    Ok(LoadedWrp {
        member_name,
        metadata: header_info,
        consumed_end,
        source_bytes: total_source_bytes,
        heightfield,
        candidate,
    })
}

/// Load a standalone `.wrp` file, reading at most [`MAX_WRP_PREFIX_BYTES`] from disk.
pub fn load_wrp_from_file(path: impl AsRef<Path>) -> Result<LoadedWrp, WrpLoadError> {
    let file = File::open(path)?;
    let total_len = usize::try_from(file.metadata()?.len()).unwrap_or(MAX_WRP_PREFIX_BYTES);
    let to_read = total_len.min(MAX_WRP_PREFIX_BYTES);
    let mut buf = Vec::with_capacity(to_read);
    file.take(to_read as u64).read_to_end(&mut buf)?;
    load_wrp_from_bytes_named(&buf, None, total_len)
}

#[derive(Debug)]
pub(crate) struct PboMemberSpan {
    pub name: String,
    pub method: u32,
    pub stored_size: u32,
    pub offset: u64,
}

/// Locate a single PBO member's byte span and open file without reading member contents.
pub(crate) fn locate_pbo_member_span(
    pbo_path: impl AsRef<Path>,
    member_filter: Option<&str>,
) -> Result<(File, u64, PboMemberSpan), WrpLoadError> {
    let file = File::open(pbo_path)?;
    let file_len = file.metadata()?.len();
    let mut reader = BufReader::new(file);

    let mut entries: Vec<(String, u32, u32)> = Vec::new();
    let mut header_bytes = 0usize;
    let mut saw_vers = false;

    loop {
        if entries.len() >= MAX_PBO_ENTRIES {
            return Err(WrpLoadError::MalformedPbo("entry count limit exceeded"));
        }
        let name = read_pbo_cstring(&mut reader, &mut header_bytes)?;
        let fields = read_pbo_fields(&mut reader, &mut header_bytes)?;
        if name.is_empty() {
            if fields[0] == PBO_VERS_TAG {
                if saw_vers || !entries.is_empty() || fields[1..].iter().any(|&v| v != 0) {
                    return Err(WrpLoadError::MalformedPbo("invalid Vers header placement"));
                }
                saw_vers = true;
                loop {
                    let key = read_pbo_cstring(&mut reader, &mut header_bytes)?;
                    if key.is_empty() {
                        break;
                    }
                    let _val = read_pbo_cstring(&mut reader, &mut header_bytes)?;
                }
                continue;
            }
            if fields.iter().any(|&v| v != 0) {
                return Err(WrpLoadError::MalformedPbo("invalid directory terminator"));
            }
            break;
        }
        entries.push((name, fields[0], fields[4]));
    }

    let mut cur_offset = reader.stream_position()?;
    let mut target: Option<PboMemberSpan> = None;
    let filter_norm = member_filter.map(|f| f.replace('\\', "/").to_ascii_lowercase());

    for (name, method, stored_size) in entries {
        let next_offset = cur_offset
            .checked_add(u64::from(stored_size))
            .ok_or(WrpLoadError::MalformedPbo("offset overflow"))?;
        if next_offset > file_len {
            return Err(WrpLoadError::MalformedPbo("member extends past EOF"));
        }
        let norm = name.replace('\\', "/").to_ascii_lowercase();
        let matches = match &filter_norm {
            Some(f) => norm == *f || norm.ends_with(&format!("/{f}")),
            None => norm.ends_with(".wrp"),
        };
        if matches && target.is_none() {
            target = Some(PboMemberSpan {
                name,
                method,
                stored_size,
                offset: cur_offset,
            });
        }
        cur_offset = next_offset;
    }

    let span = target.ok_or(WrpLoadError::WrpMemberNotFound)?;
    if span.method != 0 {
        return Err(WrpLoadError::CompressedMemberUnsupported);
    }
    Ok((reader.into_inner(), file_len, span))
}

/// Stream a PBO header and extract + decode a `.wrp` member without reading the entire PBO.
/// If `member_filter` is `None`, loads the first `*.wrp` member (case-insensitive).
pub fn load_wrp_from_pbo(
    pbo_path: impl AsRef<Path>,
    member_filter: Option<&str>,
) -> Result<LoadedWrp, WrpLoadError> {
    let (mut file, _file_len, span) = locate_pbo_member_span(pbo_path, member_filter)?;
    let to_read = (span.stored_size as usize).min(MAX_WRP_PREFIX_BYTES);
    file.seek(SeekFrom::Start(span.offset))?;
    let mut buf = Vec::with_capacity(to_read);
    file.take(to_read as u64).read_to_end(&mut buf)?;

    load_wrp_from_bytes_named(&buf, Some(span.name), span.stored_size as usize)
}

/// World `.wrp` selection & validation descriptor supporting stock `ChernarusPlus`
/// as well as official DLCs (`Enoch`, `Sakhal`) and custom mod maps (`BadlandsND`, `MohawkValley`).
#[derive(Debug, Clone, PartialEq)]
pub struct WorldMapSpec {
    pub world_name: String,
    pub wrp_filename: String,
    pub pbo_hints: Vec<String>,
    pub expected_size_m: Option<(f32, f32)>,
    pub sea_level_m: f32,
}

impl Default for WorldMapSpec {
    fn default() -> Self {
        Self::chernarus_plus()
    }
}

impl WorldMapSpec {
    /// Default stock `ChernarusPlus` world descriptor (`15360m x 15360m`, `worlds_chernarusplus.pbo`).
    pub fn chernarus_plus() -> Self {
        Self {
            world_name: "ChernarusPlus".to_owned(),
            wrp_filename: "ChernarusPlus.wrp".to_owned(),
            pbo_hints: vec!["worlds_chernarusplus.pbo".to_owned()],
            expected_size_m: Some((15_360.0, 15_360.0)),
            sea_level_m: 0.0,
        }
    }

    /// Resolve a [`WorldMapSpec`] from a map name or `.wrp` filename (case-insensitive).
    /// Empty/`chernarus`/`chernarusplus` selects [`Self::chernarus_plus`].
    pub fn from_world_name(world_name: &str) -> Self {
        let base = world_name
            .trim()
            .rsplit(['/', '\\'])
            .next()
            .unwrap_or("")
            .trim();
        let stem =
            if base.len() > 4 && base.as_bytes()[base.len() - 4..].eq_ignore_ascii_case(b".wrp") {
                &base[..base.len() - 4]
            } else {
                base
            };
        let lower = stem.to_ascii_lowercase();
        match lower.as_str() {
            "" | "chernarus" | "chernarusplus" => Self::chernarus_plus(),
            "enoch" | "livonia" => Self {
                world_name: "Enoch".to_owned(),
                wrp_filename: "enoch.wrp".to_owned(),
                pbo_hints: vec![
                    "worlds_enoch.pbo".to_owned(),
                    "bliss_worlds_enoch.pbo".to_owned(),
                ],
                expected_size_m: Some((12_800.0, 12_800.0)),
                sea_level_m: 0.0,
            },
            "sakhal" | "sakhalin" => Self {
                world_name: "Sakhal".to_owned(),
                wrp_filename: "sakhal.wrp".to_owned(),
                pbo_hints: vec!["worlds_sakhal.pbo".to_owned()],
                expected_size_m: Some((15_360.0, 15_360.0)),
                sea_level_m: 0.0,
            },
            "badlandsnd" => Self {
                world_name: "BadlandsND".to_owned(),
                wrp_filename: "BadlandsND.wrp".to_owned(),
                pbo_hints: vec![
                    "badlandsnd.pbo".to_owned(),
                    "badlandsnd_world.pbo".to_owned(),
                    "worlds_badlandsnd.pbo".to_owned(),
                ],
                expected_size_m: None,
                sea_level_m: 0.0,
            },
            "mohawkvalley" => Self {
                world_name: "MohawkValley".to_owned(),
                wrp_filename: "MohawkValley.wrp".to_owned(),
                pbo_hints: vec![
                    "mohawkvalley.pbo".to_owned(),
                    "mohawkvalley_world.pbo".to_owned(),
                    "worlds_mohawkvalley.pbo".to_owned(),
                ],
                expected_size_m: None,
                sea_level_m: 0.0,
            },
            _ => Self {
                world_name: stem.to_owned(),
                wrp_filename: format!("{stem}.wrp"),
                pbo_hints: vec![format!("{lower}.pbo"), format!("worlds_{lower}.pbo")],
                expected_size_m: None,
                sea_level_m: 0.0,
            },
        }
    }

    /// Attach expected horizontal extent `(width_m, depth_m)` for custom heightfield validation.
    pub fn with_expected_size_m(mut self, width_m: f32, depth_m: f32) -> Self {
        self.expected_size_m = Some((width_m, depth_m));
        self
    }

    /// Validate a loaded or synthetic [`TerrainHeightfield`] against this world descriptor.
    pub fn validate_heightfield(
        &self,
        heightfield: &TerrainHeightfield,
    ) -> Result<WorldBounds, TerrainError> {
        if heightfield.columns() == 0 || heightfield.rows() == 0 {
            return Err(TerrainError::InvalidDimensions);
        }
        if !heightfield.cell_size().is_finite() || heightfield.cell_size() <= 0.0 {
            return Err(TerrainError::InvalidCellSize);
        }
        if !heightfield.heights().iter().all(|h| h.is_finite()) {
            return Err(TerrainError::NonFiniteHeight);
        }
        let bounds = heightfield.world_bounds();
        if bounds.width() <= 0.0 || bounds.depth() <= 0.0 {
            return Err(TerrainError::InvalidDimensions);
        }
        if let Some((exp_w, exp_d)) = self.expected_size_m {
            if !exp_w.is_finite() || !exp_d.is_finite() || exp_w <= 0.0 || exp_d <= 0.0 {
                return Err(TerrainError::InvalidDimensions);
            }
            let tol = bounds.cell_size + 1e-3;
            if (bounds.width() - exp_w).abs() > tol || (bounds.depth() - exp_d).abs() > tol {
                return Err(TerrainError::InvalidDimensions);
            }
        }
        Ok(bounds)
    }
}

/// Locate and load `ChernarusPlus.wrp` from an installed DayZ server root
/// (`<root>/addons/worlds_chernarusplus.pbo` or `<root>/ChernarusPlus.wrp`).
pub fn load_chernarus_from_server_root(
    server_root: impl AsRef<Path>,
) -> Result<LoadedWrp, WrpLoadError> {
    let root = server_root.as_ref();
    let pbo = root.join("addons").join("worlds_chernarusplus.pbo");
    if pbo.is_file() {
        return load_wrp_from_pbo(&pbo, Some("ChernarusPlus.wrp"));
    }
    let loose = root.join("ChernarusPlus.wrp");
    if loose.is_file() {
        return load_wrp_from_file(&loose);
    }
    Err(WrpLoadError::WrpMemberNotFound)
}

/// Search `search_roots` (server root and/or mod directories) for the world matching `world_name`
/// (preserving ChernarusPlus defaults when `world_name` is empty or `"ChernarusPlus"`).
pub fn load_world_from_roots<'a, I, P>(
    world_name: &str,
    search_roots: I,
) -> Result<LoadedWrp, WrpLoadError>
where
    I: IntoIterator<Item = &'a P>,
    P: AsRef<Path> + 'a + ?Sized,
{
    let spec = WorldMapSpec::from_world_name(world_name);
    spec.load_from_roots(search_roots.into_iter().map(AsRef::as_ref))
        .map(|(loaded, _)| loaded)
}

/// Search only the selected server and enabled mod directories.
pub(crate) fn addon_dirs(root: &Path) -> impl Iterator<Item = PathBuf> {
    [
        "addons",
        "Addons",
        "bliss/addons",
        "sakhal/addons",
        "dlc/bliss/addons",
        "dlc/sakhal/addons",
    ]
    .into_iter()
    .map(|rel| root.join(rel))
    .filter(|p| p.is_dir())
}

impl WorldMapSpec {
    /// Return the actual container along with the heightfield so collision and
    /// door data can use exactly the same map even in a multi-world Workshop PBO.
    pub fn load_from_roots<'a>(
        &self,
        roots: impl IntoIterator<Item = &'a Path>,
    ) -> Result<(LoadedWrp, PathBuf), WrpLoadError> {
        for root in roots {
            let mut files = Vec::new();
            for dir in addon_dirs(root).chain(std::iter::once(root.to_owned())) {
                let Ok(entries) = std::fs::read_dir(dir) else {
                    continue;
                };
                for entry in entries.flatten() {
                    let path = entry.path();
                    let name = entry.file_name();
                    let name = name.to_string_lossy();
                    let rank = if name.eq_ignore_ascii_case(&self.wrp_filename) {
                        self.pbo_hints.len()
                    } else if path
                        .extension()
                        .is_some_and(|e| e.eq_ignore_ascii_case("pbo"))
                    {
                        self.pbo_hints
                            .iter()
                            .position(|h| name.eq_ignore_ascii_case(h))
                            .unwrap_or(self.pbo_hints.len() + 1)
                    } else {
                        continue;
                    };
                    files.push((rank, path));
                }
            }
            files.sort();
            for (_, path) in files {
                if path
                    .extension()
                    .is_some_and(|e| e.eq_ignore_ascii_case("wrp"))
                {
                    return load_wrp_from_file(&path).map(|loaded| (loaded, path));
                }
                if let Ok(loaded) = load_wrp_from_pbo(&path, Some(&self.wrp_filename)) {
                    return Ok((loaded, path));
                }
            }
        }
        Err(WrpLoadError::WrpMemberNotFound)
    }

    /// Fallback when a heightfield isn't available (e.g. encrypted DLC).
    pub fn expected_bounds(&self) -> Option<WorldBounds> {
        let (max_x, max_z) = self.expected_size_m?;
        if !max_x.is_finite() || !max_z.is_finite() || max_x <= 0.0 || max_z <= 0.0 {
            return None;
        }
        Some(WorldBounds {
            min_x: 0.0,
            min_z: 0.0,
            max_x,
            max_z,
            // There is no sample grid for a bounds-only map.
            cell_size: 0.0,
            columns: 0,
            rows: 0,
        })
    }
}

fn read_pbo_cstring<R: Read>(
    reader: &mut R,
    header_bytes: &mut usize,
) -> Result<String, WrpLoadError> {
    let mut buf = Vec::new();
    let mut byte = [0u8; 1];
    loop {
        if *header_bytes >= MAX_PBO_HEADER_BYTES {
            return Err(WrpLoadError::MalformedPbo("header exceeds 8 MiB limit"));
        }
        reader.read_exact(&mut byte)?;
        *header_bytes += 1;
        if byte[0] == 0 {
            break;
        }
        if buf.len() >= MAX_PBO_STRING_LEN {
            return Err(WrpLoadError::MalformedPbo("entry name exceeds limit"));
        }
        buf.push(byte[0]);
    }
    String::from_utf8(buf).map_err(|_| WrpLoadError::MalformedPbo("non-UTF-8 PBO member name"))
}

fn read_pbo_fields<R: Read>(
    reader: &mut R,
    header_bytes: &mut usize,
) -> Result<[u32; 5], WrpLoadError> {
    *header_bytes += 20;
    if *header_bytes > MAX_PBO_HEADER_BYTES {
        return Err(WrpLoadError::MalformedPbo("header exceeds 8 MiB limit"));
    }
    let mut raw = [0u8; 20];
    reader.read_exact(&mut raw)?;
    let mut fields = [0u32; 5];
    for (i, chunk) in raw.chunks_exact(4).enumerate() {
        fields[i] = u32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]);
    }
    Ok(fields)
}
