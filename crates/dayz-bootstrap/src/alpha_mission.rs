//! Source-bound mission owner with optional raw terrain candidate, no native or client execution.
use crate::alpha_inputs::AlphaInputs;
use dayz_config::{DeclaredValue, QueryLimits, world_member::WorldConfigMember};
use dayz_enforce::{Kind, tokenize};
use dayz_world::wrp32::{DecodeError, HeightCandidate, Limits, decode_candidate};
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::sync::atomic::AtomicBool;
use std::{fmt, fs::File, io::Read, ops::Range, path::Path};

const WORLD_BYTES: u64 = 235_160_017;
const HEADER_BYTES: usize = 223;
const WRP_BYTES: u64 = 235_121_515;
const CONFIG_BYTES: usize = 38_258;
const WORLD_HASH: &str = "2d0c90c0acd1c8e069d60007146790ef83977dfdc0e20d0c8c22aff307655b71";
const HEADER_HASH: &str = "d9436549efa7291255a10fdea9f457360c39078fc11978c38681a5e8d09e195b";
const WRP_HASH: &str = "f1620f507bbd79fe98ed2f7cc7619b1a4bd2654b9fdc95f0f25eb1ebdc57a9de";
const CONFIG_HASH: &str = "e0e1317c097c50d35378a2a5ba1e77b882f8380984667b17b1d4539bab2a27a7";
const PREFIX: &[u8] = b"DZ\\worlds\\chernarusplus\\world";
const WRP_NAME: &[u8] = b"ChernarusPlus.wrp";
const MAX_ELAPSED_MS: u64 = 60_000;

#[derive(Debug)]
pub struct StartError {
    pub stage: &'static str,
    pub detail: String,
}
impl fmt::Display for StartError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.stage, self.detail)
    }
}
impl std::error::Error for StartError {}
fn err(stage: &'static str, detail: impl fmt::Display) -> StartError {
    StartError {
        stage,
        detail: detail.to_string(),
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct MissionDefinition {
    pub class_span: Range<usize>,
    pub factory_span: Range<usize>,
}

fn mission_definition(src: &[u8]) -> Result<MissionDefinition, StartError> {
    if src.len() != 2788 {
        return Err(err("mission", "unexpected source length"));
    }
    let tokens = tokenize(src).map_err(|e| err("mission tokenization", e))?;
    if tokens.len() > 8192 {
        return Err(err("mission", "token limit"));
    }
    let mut significant = Vec::new();
    significant
        .try_reserve_exact(tokens.len())
        .map_err(|e| err("mission allocation", e))?;
    significant.extend(tokens.iter().filter(|t| {
        !matches!(
            t.kind,
            Kind::Bom | Kind::Space | Kind::Newline | Kind::LineComment | Kind::BlockComment
        )
    }));
    let w = |i: usize| -> &[u8] { &src[significant[i].span.clone()] };
    let factory: [&[u8]; 14] = [
        b"Mission",
        b"CreateCustomMission",
        b"(",
        b"string",
        b"path",
        b")",
        b"{",
        b"return",
        b"new",
        b"CustomMission",
        b"(",
        b")",
        b";",
        b"}",
    ];
    let class: [&[u8]; 5] = [b"class", b"CustomMission", b":", b"MissionServer", b"{"];
    let mut depth = 0usize;
    let mut class_span = None;
    let mut factory_span = None;
    for i in 0..significant.len() {
        if significant[i].kind == Kind::Directive {
            return Err(err("mission", "directive unsupported"));
        }
        if depth == 0
            && w(i) == b"class"
            && i + class.len() <= significant.len()
            && (0..class.len()).all(|k| w(i + k) == class[k])
            && class_span
                .replace(significant[i].span.start..significant[i + 4].span.end)
                .is_some()
        {
            return Err(err("mission", "duplicate class"));
        }
        if depth == 0
            && w(i) == b"Mission"
            && i + factory.len() <= significant.len()
            && (0..factory.len()).all(|k| w(i + k) == factory[k])
            && factory_span
                .replace(significant[i].span.start..significant[i + 13].span.end)
                .is_some()
        {
            return Err(err("mission", "duplicate factory"));
        }
        match w(i) {
            b"{" => {
                depth = depth
                    .checked_add(1)
                    .ok_or_else(|| err("mission", "depth overflow"))?;
                if depth > 256 {
                    return Err(err("mission", "depth limit"));
                }
            }
            b"}" => {
                depth = depth
                    .checked_sub(1)
                    .ok_or_else(|| err("mission", "unbalanced braces"))?
            }
            _ => (),
        }
    }
    if depth != 0 {
        return Err(err("mission", "unbalanced braces"));
    }
    Ok(MissionDefinition {
        class_span: class_span.ok_or_else(|| err("mission", "class unavailable"))?,
        factory_span: factory_span.ok_or_else(|| err("mission", "factory unavailable"))?,
    })
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Header {
    wrp_offset: u64,
    config_offset: u64,
}
fn z<'a>(bytes: &'a [u8], pos: &mut usize) -> Result<&'a [u8], StartError> {
    let end = bytes
        .get(*pos..)
        .and_then(|s| s.iter().position(|b| *b == 0))
        .and_then(|n| pos.checked_add(n))
        .ok_or_else(|| err("header", "unterminated name"))?;
    let result = &bytes[*pos..end];
    *pos = end + 1;
    Ok(result)
}
fn fields(bytes: &[u8], pos: &mut usize) -> Result<[u32; 5], StartError> {
    let end = pos
        .checked_add(20)
        .ok_or_else(|| err("header", "range overflow"))?;
    let input = bytes
        .get(*pos..end)
        .ok_or_else(|| err("header", "truncated record"))?;
    let mut out = [0u32; 5];
    for (i, v) in out.iter_mut().enumerate() {
        *v = u32::from_le_bytes(
            input[i * 4..i * 4 + 4]
                .try_into()
                .map_err(|_| err("header", "field"))?,
        );
    }
    *pos = end;
    Ok(out)
}
fn parse_header(data: &[u8]) -> Result<Header, StartError> {
    if data.len() != HEADER_BYTES {
        return Err(err("header", "unexpected header size"));
    }
    let mut pos = 0;
    if !z(data, &mut pos)?.is_empty() || fields(data, &mut pos)? != [0x5665_7273, 0, 0, 0, 0] {
        return Err(err("header", "property header"));
    }
    let mut prefix = None;
    let mut keys: Vec<&[u8]> = Vec::new();
    keys.try_reserve_exact(16)
        .map_err(|e| err("header allocation", e))?;
    loop {
        let key = z(data, &mut pos)?;
        if key.is_empty() {
            break;
        }
        if keys.len() >= 16 || keys.iter().any(|x| x.eq_ignore_ascii_case(key)) {
            return Err(err("header", "duplicate or excessive properties"));
        }
        keys.push(key);
        let value = z(data, &mut pos)?;
        if key.eq_ignore_ascii_case(b"prefix") {
            prefix = Some(value);
        }
    }
    let prefix = prefix.ok_or_else(|| err("header", "missing prefix"))?;
    if prefix != PREFIX {
        return Err(err("header", "prefix mismatch"));
    }
    let name = z(data, &mut pos)?;
    let a = fields(data, &mut pos)?;
    if name != WRP_NAME || a[0] != 0 || a[1] != 0 || a[2] != 0 || u64::from(a[4]) != WRP_BYTES {
        return Err(err("header", "WRP member mismatch"));
    }
    let name = z(data, &mut pos)?;
    let b = fields(data, &mut pos)?;
    if name != b"config.bin" || b[0] != 0 || b[1] != 0 || b[2] != 0 || b[4] as usize != CONFIG_BYTES
    {
        return Err(err("header", "config member mismatch"));
    }
    if !z(data, &mut pos)?.is_empty() || fields(data, &mut pos)? != [0; 5] || pos != HEADER_BYTES {
        return Err(err("header", "end marker or extra members"));
    }
    let wrp_offset = pos as u64;
    let config_offset = wrp_offset
        .checked_add(u64::from(a[4]))
        .ok_or_else(|| err("header", "range overflow"))?;
    if wrp_offset != 223
        || config_offset != 235_121_738
        || config_offset.checked_add(u64::from(b[4])) != Some(235_159_996)
    {
        return Err(err("header", "member range mismatch"));
    }
    Ok(Header {
        wrp_offset,
        config_offset,
    })
}
fn sha_hex(digest: impl AsRef<[u8]>) -> String {
    digest.as_ref().iter().map(|b| format!("{b:02x}")).collect()
}
const WORLD_SNAPSHOT_CAP: usize = 256 * 1024 * 1024;

/// Capture once into owned storage, then authenticate the exact bytes consumed.
fn capture_owned(
    reader: &mut impl Read,
    expected_len: usize,
    capacity_limit: usize,
    expected_sha256: &str,
) -> Result<Vec<u8>, StartError> {
    if expected_len == 0 || expected_len > capacity_limit || capacity_limit > WORLD_SNAPSHOT_CAP {
        return Err(err("world capture", "invalid size or capacity limit"));
    }
    let mut bytes = Vec::new();
    bytes
        .try_reserve_exact(expected_len)
        .map_err(|e| err("world allocation", e))?;
    if bytes.capacity() > capacity_limit {
        return Err(err("world allocation", "actual capacity exceeds limit"));
    }
    bytes.resize(expected_len, 0);
    reader
        .read_exact(&mut bytes)
        .map_err(|e| err("world read", e))?;
    let mut extra = [0u8; 1];
    loop {
        match reader.read(&mut extra) {
            Ok(0) => break,
            Ok(_) => return Err(err("world capture", "extra trailing byte")),
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(err("world read", e)),
        }
    }
    if sha_hex(Sha256::digest(&bytes)) != expected_sha256 {
        return Err(err("world capture", "digest mismatch"));
    }
    Ok(bytes)
}

#[cfg(windows)]
fn open_custodied(path: &Path) -> Result<(File, Vec<File>), StartError> {
    use std::{
        fs::OpenOptions,
        os::windows::fs::{MetadataExt, OpenOptionsExt},
        path::{Component, PathBuf},
    };
    const SHARE_READ: u32 = 1;
    const OPEN_REPARSE: u32 = 0x0020_0000;
    const BACKUP_SEMANTICS: u32 = 0x0200_0000;
    const REPARSE: u32 = 0x400;
    let absolute = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()
            .map_err(|e| err("path", e))?
            .join(path)
    };
    if absolute
        .components()
        .any(|c| matches!(c, Component::ParentDir))
    {
        return Err(err("path", "parent traversal rejected"));
    }
    let parent = absolute
        .parent()
        .ok_or_else(|| err("path", "missing parent"))?;
    let mut current = PathBuf::new();
    let mut guards = Vec::new();
    for part in parent.components() {
        current.push(part.as_os_str());
        if matches!(part, Component::Prefix(_)) {
            continue;
        }
        let handle = OpenOptions::new()
            .access_mode(0)
            .share_mode(SHARE_READ)
            .custom_flags(OPEN_REPARSE | BACKUP_SEMANTICS)
            .open(&current)
            .map_err(|e| err("ancestor custody", e))?;
        let metadata = handle.metadata().map_err(|e| err("ancestor metadata", e))?;
        if !metadata.is_dir() || metadata.file_attributes() & REPARSE != 0 {
            return Err(err("ancestor custody", "reparse or non-directory"));
        }
        guards.push(handle);
    }
    let file = OpenOptions::new()
        .read(true)
        .share_mode(SHARE_READ)
        .custom_flags(OPEN_REPARSE)
        .open(&absolute)
        .map_err(|e| err("world custody", e))?;
    let meta = file.metadata().map_err(|e| err("world metadata", e))?;
    if !meta.is_file() || meta.file_attributes() & REPARSE != 0 {
        return Err(err("world custody", "reparse or non-file"));
    }
    Ok((file, guards))
}
#[cfg(target_os = "linux")]
fn open_custodied(path: &Path) -> Result<(File, Vec<File>), StartError> {
    use std::{
        ffi::CString,
        os::{
            fd::{AsRawFd, FromRawFd},
            unix::ffi::OsStrExt,
        },
        path::Component,
    };
    // Resolve each component against a pinned directory descriptor. Renames
    // cannot redirect an open descriptor. capture_owned authenticates the
    // entire snapshot since Linux permits writes through unrelated handles.
    let absolute = std::path::absolute(path).map_err(|e| err("path", e))?;
    let mut dir = File::open("/").map_err(|e| err("ancestor", e))?;
    let mut guards = Vec::new();
    let mut components = absolute.components().skip(1).peekable();
    while let Some(part) = components.next() {
        let Component::Normal(name) = part else {
            return Err(err("path", "parent traversal rejected"));
        };
        let name = CString::new(name.as_bytes()).map_err(|e| err("path", e))?;
        let last = components.peek().is_none();
        let flags = libc::O_CLOEXEC
            | libc::O_NOFOLLOW
            | if last {
                libc::O_RDONLY | libc::O_NONBLOCK
            } else {
                libc::O_PATH | libc::O_DIRECTORY
            };
        // SAFETY: live directory descriptor and NUL-terminated single component.
        let fd = unsafe { libc::openat(dir.as_raw_fd(), name.as_ptr(), flags) };
        if fd < 0 {
            return Err(err("world custody", std::io::Error::last_os_error()));
        }
        // SAFETY: sole owner of the descriptor returned by openat.
        let file = unsafe { File::from_raw_fd(fd) };
        guards.push(dir);
        if last {
            if !file
                .metadata()
                .map_err(|e| err("world metadata", e))?
                .is_file()
            {
                return Err(err("world custody", "non-file"));
            }
            return Ok((file, guards));
        }
        dir = file;
    }
    Err(err("world custody", "missing file"))
}

#[cfg(not(any(windows, target_os = "linux")))]
fn open_custodied(_path: &Path) -> Result<(File, Vec<File>), StartError> {
    Err(err("world custody", "unsupported platform"))
}

struct AlphaWorld {
    snapshot: Vec<u8>,
    wrp_span: Range<usize>,
    declared_path: String,
    height_candidate: Option<HeightCandidate>,
}
impl fmt::Debug for AlphaWorld {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AlphaWorld")
            .field("snapshot_bytes", &self.snapshot.len())
            .field("declared_path", &self.declared_path)
            .finish()
    }
}
impl AlphaWorld {
    fn prepare_height_candidate(
        &mut self,
        limits: Limits,
        cancelled: &AtomicBool,
    ) -> Result<&HeightCandidate, PrepareHeightError> {
        if self.height_candidate.is_some() {
            return Err(PrepareHeightError::AlreadyPrepared);
        }
        let candidate = decode_candidate(&self.snapshot[self.wrp_span.clone()], limits, cancelled)
            .map_err(PrepareHeightError::Decode)?;
        Ok(self.height_candidate.insert(candidate))
    }
    fn open(path: &Path) -> Result<Self, StartError> {
        let (mut file, ancestors) = open_custodied(path)?;
        if file.metadata().map_err(|e| err("world metadata", e))?.len() != WORLD_BYTES {
            return Err(err("world", "package size mismatch"));
        }
        let snapshot = capture_owned(
            &mut file,
            WORLD_BYTES as usize,
            WORLD_SNAPSHOT_CAP,
            WORLD_HASH,
        )?;
        // No source file or ancestor handle survives publication of the owner.
        drop(file);
        drop(ancestors);
        let raw = snapshot
            .get(..HEADER_BYTES)
            .ok_or_else(|| err("header", "missing bytes"))?;
        if sha_hex(Sha256::digest(raw)) != HEADER_HASH {
            return Err(err("header", "digest mismatch"));
        }
        let header = parse_header(raw)?;
        let wrp_start = usize::try_from(header.wrp_offset).map_err(|e| err("WRP range", e))?;
        let config_start =
            usize::try_from(header.config_offset).map_err(|e| err("config range", e))?;
        let wrp = snapshot
            .get(wrp_start..config_start)
            .ok_or_else(|| err("WRP", "range unavailable"))?;
        if wrp.len() as u64 != WRP_BYTES || sha_hex(Sha256::digest(wrp)) != WRP_HASH {
            return Err(err("WRP", "size or digest mismatch"));
        }
        let config_end = config_start
            .checked_add(CONFIG_BYTES)
            .ok_or_else(|| err("config", "range overflow"))?;
        let config_slice = snapshot
            .get(config_start..config_end)
            .ok_or_else(|| err("config", "range unavailable"))?;
        if sha_hex(Sha256::digest(config_slice)) != CONFIG_HASH {
            return Err(err("config", "digest mismatch"));
        }
        let mut config = Vec::new();
        config
            .try_reserve_exact(CONFIG_BYTES)
            .map_err(|e| err("config allocation", e))?;
        config.extend_from_slice(config_slice);
        let member =
            WorldConfigMember::from_bytes(config).map_err(|e| err("config admission", e))?;
        let view = member.compiled_view();
        let result = view
            .query_declared(
                &[b"CfgWorlds", b"ChernarusPlus", b"worldName"],
                QueryLimits::default(),
            )
            .map_err(|e| err("world definition query", e))?;
        let DeclaredValue::StringBytes(value) = result.value.value else {
            return Err(err("world definition", "worldName is not string"));
        };
        if value
            .strip_prefix(PREFIX)
            .and_then(|v| v.strip_prefix(b"\\"))
            != Some(WRP_NAME)
        {
            return Err(err(
                "world definition",
                "worldName does not bind admitted member",
            ));
        }
        let text = std::str::from_utf8(value).map_err(|e| err("world definition", e))?;
        let mut declared_path = String::new();
        declared_path
            .try_reserve_exact(text.len())
            .map_err(|e| err("world definition allocation", e))?;
        declared_path.push_str(text);
        Ok(Self {
            snapshot,
            wrp_span: wrp_start..config_start,
            declared_path,
            height_candidate: None,
        })
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct MissionSnapshot {
    pub profile: &'static str,
    pub mission_lifecycle_running: bool,
    pub server_ready: bool,
    pub candidate_height_words: usize,
    pub tick_count: u64,
    pub elapsed_ms: u64,
    pub world_name: String,
    pub world_sha256: &'static str,
    pub wrp_sha256: &'static str,
    pub mission_definition: MissionDefinition,
    pub unavailable: [&'static str; 4],
}
pub struct AlphaMission {
    inputs: AlphaInputs,
    world: AlphaWorld,
    definition: MissionDefinition,
    ticks: u64,
    elapsed_ms: u64,
}

/// Read-only member borrow from the already authenticated, retained world bytes.
/// This view supplies byte custody, not terrain/coordinate/native qualification.
pub struct WorldWrpView<'a> {
    bytes: &'a [u8],
}
impl WorldWrpView<'_> {
    pub fn bytes(&self) -> &[u8] {
        self.bytes
    }
    pub fn member_sha256(&self) -> &'static str {
        WRP_HASH
    }
    pub fn package_sha256(&self) -> &'static str {
        WORLD_HASH
    }
}
impl fmt::Debug for WorldWrpView<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WorldWrpView")
            .field("bytes", &self.bytes.len())
            .field("member_sha256", &WRP_HASH)
            .finish()
    }
}
impl fmt::Debug for AlphaMission {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AlphaMission")
            .field("world_bytes", &self.world.snapshot.len())
            .field("world_sha256", &WORLD_HASH)
            .field("mission_bytes", &self.inputs.mission().len())
            .field("ticks", &self.ticks)
            .field("elapsed_ms", &self.elapsed_ms)
            .finish()
    }
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TickError {
    DurationLimit,
    CounterOverflow,
}
impl fmt::Display for TickError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{self:?}")
    }
}
impl std::error::Error for TickError {}
/// Candidate-data preparation errors do not publish partial terrain state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PrepareHeightError {
    AlreadyPrepared,
    Decode(DecodeError),
}
impl fmt::Display for PrepareHeightError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{self:?}")
    }
}
impl std::error::Error for PrepareHeightError {}
impl AlphaMission {
    /// Prepares raw source-indexed words only. Coordinates/collision remain unavailable.
    pub fn prepare_height_candidate(
        &mut self,
        limits: Limits,
        cancelled: &AtomicBool,
    ) -> Result<&HeightCandidate, PrepareHeightError> {
        self.world.prepare_height_candidate(limits, cancelled)
    }
    pub fn height_candidate(&self) -> Option<&HeightCandidate> {
        self.world.height_candidate.as_ref()
    }
    pub fn start(inputs: AlphaInputs, world_pbo: &Path) -> Result<Self, StartError> {
        let definition = mission_definition(inputs.mission())?;
        let world = AlphaWorld::open(world_pbo)?;
        Ok(Self {
            inputs,
            world,
            definition,
            ticks: 0,
            elapsed_ms: 0,
        })
    }
    pub fn snapshot(&self) -> MissionSnapshot {
        MissionSnapshot {
            profile: "alpha-owned-mission-foundation-v1",
            mission_lifecycle_running: true,
            server_ready: false,
            candidate_height_words: self
                .world
                .height_candidate
                .as_ref()
                .map_or(0, |h| h.height_words.len()),
            tick_count: self.ticks,
            elapsed_ms: self.elapsed_ms,
            world_name: self.world.declared_path.clone(),
            world_sha256: WORLD_HASH,
            wrp_sha256: WRP_HASH,
            mission_definition: self.definition.clone(),
            unavailable: [
                "native terrain coordinates and collision",
                "characters",
                "replication",
                "inventory",
            ],
        }
    }
    /// Borrows the actual validated directory span without reopening or copying.
    pub fn wrp_view(&self) -> WorldWrpView<'_> {
        WorldWrpView {
            bytes: &self.world.snapshot[self.world.wrp_span.clone()],
        }
    }
    pub fn tick(&mut self, elapsed_ms: u64) -> Result<MissionSnapshot, TickError> {
        if elapsed_ms > MAX_ELAPSED_MS {
            return Err(TickError::DurationLimit);
        }
        let ticks = self
            .ticks
            .checked_add(1)
            .ok_or(TickError::CounterOverflow)?;
        let elapsed = self
            .elapsed_ms
            .checked_add(elapsed_ms)
            .ok_or(TickError::CounterOverflow)?;
        self.ticks = ticks;
        self.elapsed_ms = elapsed;
        Ok(self.snapshot())
    }
    pub fn shutdown(self) -> MissionSnapshot {
        let mut result = self.snapshot();
        result.mission_lifecycle_running = false;
        // Explicit drop releases the owned world snapshot and inputs before return.
        drop(self.world);
        drop(self.inputs);
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn append_record(out: &mut Vec<u8>, name: &[u8], values: [u32; 5]) {
        out.extend_from_slice(name);
        out.push(0);
        for value in values {
            out.extend_from_slice(&value.to_le_bytes());
        }
    }
    fn header_fixture() -> Vec<u8> {
        let mut out = Vec::new();
        append_record(&mut out, b"", [0x5665_7273, 0, 0, 0, 0]);
        for (k, v) in [
            (b"product".as_slice(), b"dayz".as_slice()),
            (b"prefix", PREFIX),
            (b"version", b"128303"),
            (b"hash", b"BE535E453A231028FCDA23A5DEB3355BAC23B67B"),
        ] {
            out.extend_from_slice(k);
            out.push(0);
            out.extend_from_slice(v);
            out.push(0);
        }
        out.push(0);
        append_record(&mut out, WRP_NAME, [0, 0, 0, 1792264627, WRP_BYTES as u32]);
        append_record(
            &mut out,
            b"config.bin",
            [0, 0, 0, 1792264627, CONFIG_BYTES as u32],
        );
        append_record(&mut out, b"", [0; 5]);
        out
    }
    fn source_fixture(text: &[u8]) -> Vec<u8> {
        let mut source = text.to_vec();
        source.resize(2788, b' ');
        source
    }
    #[test]
    fn owned_capture_rejects_bad_length_digest_limit_and_read_failure() {
        let expected = sha_hex(Sha256::digest(b"abcd"));
        let capture = |data: &[u8]| capture_owned(&mut &*data, 4, 16, &expected);
        assert_eq!(capture(b"abcd").unwrap(), b"abcd");
        assert!(capture(b"abc").is_err());
        assert!(capture(b"abcde").is_err());
        assert!(capture(b"abce").is_err());
        assert!(capture_owned(&mut &b"abcd"[..], 4, 3, &expected).is_err());
        assert!(capture_owned(&mut &b"abcd"[..], 4, WORLD_SNAPSHOT_CAP + 1, &expected).is_err());
        struct Failing;
        impl Read for Failing {
            fn read(&mut self, _: &mut [u8]) -> std::io::Result<usize> {
                Err(std::io::Error::other("fixture read failure"))
            }
        }
        assert!(capture_owned(&mut Failing, 4, 16, &expected).is_err());
    }

    #[test]
    fn owned_capture_is_independent_of_later_source_mutation() {
        let mut source = b"abcd".to_vec();
        let expected = sha_hex(Sha256::digest(&source));
        let snapshot = capture_owned(&mut source.as_slice(), source.len(), 16, &expected).unwrap();
        source[0] = b'z';
        assert_eq!(snapshot, b"abcd");
        assert_ne!(sha_hex(Sha256::digest(&source)), expected);
        assert_eq!(sha_hex(Sha256::digest(&snapshot)), expected);
    }

    #[test]
    fn header_rejects_truncation_member_mutation_and_duplicate_property() {
        let good = header_fixture();
        assert_eq!(good.len(), HEADER_BYTES);
        let result = parse_header(&good).unwrap();
        assert_eq!(result.config_offset, 235_121_738);
        assert!(parse_header(&good[..good.len() - 1]).is_err());
        let mut wrong = good.clone();
        let index = wrong
            .windows(WRP_NAME.len())
            .position(|w| w == WRP_NAME)
            .unwrap();
        wrong[index] ^= 1;
        assert!(parse_header(&wrong).is_err());
        let mut duplicate = good;
        let start = duplicate.windows(7).position(|w| w == b"version").unwrap();
        duplicate[start..start + 7].copy_from_slice(b"product");
        assert!(parse_header(&duplicate).is_err());
    }
    #[test]
    fn mission_requires_unique_top_level_source_declarations() {
        let class = "class CustomMission : MissionServer { } ";
        let factory = "Mission CreateCustomMission(string path) { return new CustomMission(); }";
        let valid = source_fixture(format!("{class}{factory}").as_bytes());
        let def = mission_definition(&valid).unwrap();
        assert!(def.class_span.start < def.factory_span.start);
        let duplicate = source_fixture(format!("{class}{class}{factory}").as_bytes());
        assert!(mission_definition(&duplicate).is_err());
        let bad = source_fixture(
            format!("{class}Mission CreateCustomMission(string path) {{ return new Other(); }}")
                .as_bytes(),
        );
        assert!(mission_definition(&bad).is_err());
        let bad = source_fixture(format!("{class}{factory}}}").as_bytes());
        assert!(mission_definition(&bad).is_err());
    }
    #[cfg(target_os = "linux")]
    #[test]
    fn linux_custody_rejects_symlinks_and_parent_traversal() {
        use std::{fs, os::unix::fs::symlink};
        let dir = std::env::temp_dir().join(format!("custody-{}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        fs::write(dir.join("world"), b"owned").unwrap();
        symlink(dir.join("world"), dir.join("link")).unwrap();
        symlink(&dir, dir.join("alias")).unwrap();
        assert!(open_custodied(&dir.join("world")).is_ok());
        for name in ["alias/world", "link", "alias/../world", ".."] {
            assert!(open_custodied(&dir.join(name)).is_err());
        }
        fs::remove_dir_all(dir).unwrap();
    }
    #[cfg(not(any(windows, target_os = "linux")))]
    #[test]
    fn unsupported_platform_fails_closed() {
        assert!(open_custodied(Path::new("unused")).is_err());
    }
    #[cfg(windows)]
    #[test]
    fn owned_fixture_denies_write_delete_and_ancestor_rename_until_release() {
        use std::{
            fs,
            fs::OpenOptions,
            time::{SystemTime, UNIX_EPOCH},
        };
        struct Fixture(std::path::PathBuf);
        impl Drop for Fixture {
            fn drop(&mut self) {
                for name in ["nested", "renamed"] {
                    let directory = self.0.join(name);
                    let _ = fs::remove_file(directory.join("input.bin"));
                    let _ = fs::remove_dir(directory);
                }
                let _ = fs::remove_dir(&self.0);
            }
        }
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let target = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../target")
            .canonicalize()
            .expect("existing workspace target directory");
        let root = target.join(format!("c113-custody-{}-{nonce}", std::process::id()));
        // create_dir refuses collisions; cleanup only names under this newly created root.
        fs::create_dir(&root).expect("create exclusive fixture root");
        let _fixture = Fixture(root.clone());
        let nested = root.join("nested");
        let renamed = root.join("renamed");
        fs::create_dir(&nested).unwrap();
        let path = nested.join("input.bin");
        fs::write(&path, b"original").unwrap();
        // Establish rename permission on this exact directory before any guards exist.
        fs::rename(&nested, &renamed).expect("baseline rename before custody");
        assert!(!nested.exists());
        assert_eq!(fs::read(renamed.join("input.bin")).unwrap(), b"original");
        fs::rename(&renamed, &nested).expect("restore baseline directory");
        assert!(!renamed.exists());
        let (file, guards) = open_custodied(&path).expect("fixture custody");
        assert!(!guards.is_empty());
        assert!(
            OpenOptions::new().write(true).open(&path).is_err(),
            "conflicting writer opened"
        );
        assert!(fs::remove_file(&path).is_err(), "held input was deleted");
        assert!(
            fs::rename(&nested, &renamed).is_err(),
            "guarded ancestor renamed"
        );
        assert_eq!(fs::read(&path).unwrap(), b"original");
        drop(file);
        drop(guards);
        fs::write(&path, b"released").expect("write after release");
        fs::rename(&nested, &renamed).expect("rename after release");
        assert_eq!(fs::read(renamed.join("input.bin")).unwrap(), b"released");
    }

    #[cfg(windows)]
    #[test]
    #[ignore = "requires DAYZ_ALPHA_SERVER_ROOT current-cohort files"]
    fn installed_start_tick_overflow_and_shutdown() {
        let root =
            std::env::var_os("DAYZ_ALPHA_SERVER_ROOT").expect("DAYZ_ALPHA_SERVER_ROOT is required");
        let root = Path::new(&root);
        let inputs = AlphaInputs::load_files(
            &root.join("dta/bin.pbo"),
            &root.join("dta/scripts.pbo"),
            &root.join("mpmissions/dayzOffline.chernarusplus/init.c"),
        )
        .expect("current input admission");
        let mut mission =
            AlphaMission::start(inputs, &root.join("addons/worlds_chernarusplus.pbo"))
                .expect("source-bound mission start");
        assert_eq!(mission.world.snapshot.len(), WORLD_BYTES as usize);
        assert!(mission.world.snapshot.capacity() <= WORLD_SNAPSHOT_CAP);
        assert_eq!(sha_hex(Sha256::digest(&mission.world.snapshot)), WORLD_HASH);
        let first = mission.tick(10).unwrap();
        let second = mission.tick(20).unwrap();
        assert_eq!((first.tick_count, first.elapsed_ms), (1, 10));
        assert_eq!((second.tick_count, second.elapsed_ms), (2, 30));
        assert!(!second.server_ready);
        let diagnostic = format!("{mission:?}");
        assert!(diagnostic.len() < 512);
        assert!(!diagnostic.contains("CreateCustomMission"));
        assert_eq!(
            mission.tick(MAX_ELAPSED_MS + 1).unwrap_err(),
            TickError::DurationLimit
        );
        assert_eq!(
            (mission.snapshot().tick_count, mission.snapshot().elapsed_ms),
            (2, 30)
        );
        mission.elapsed_ms = u64::MAX;
        assert_eq!(mission.tick(1).unwrap_err(), TickError::CounterOverflow);
        assert_eq!(mission.snapshot().tick_count, 2);
        let stopped = mission.shutdown();
        assert!(!stopped.mission_lifecycle_running);
        assert!(!stopped.server_ready);
    }

    #[test]
    fn w98_candidate_owner_preserves_failure_and_rejects_replacement() {
        let mut bytes = b"OPRW".to_vec();
        bytes.extend_from_slice(&32u32.to_le_bytes());
        bytes.extend_from_slice(&[0; 9]);
        // land1x1, terrain2x2, scalar1; no recursive trees are needed.
        for d in [1u32, 1, 2, 2, 1f32.to_bits()] {
            bytes.extend_from_slice(&d.to_le_bytes());
        }
        bytes.extend_from_slice(&[0; 10]);
        bytes.extend_from_slice(&0u32.to_le_bytes());
        bytes.extend_from_slice(&[0; 5]);
        bytes.extend_from_slice(&0u32.to_le_bytes());
        let words = [
            0x8000_0000u32,
            1.25f32.to_bits(),
            (-3.5f32).to_bits(),
            12.75f32.to_bits(),
        ];
        for bits in words {
            bytes.extend_from_slice(&bits.to_le_bytes());
        }
        let len = bytes.len();
        // Private synthetic fixture; public construction requires authenticated files.
        let mut world = AlphaWorld {
            snapshot: bytes,
            wrp_span: 0..len,
            declared_path: "test".into(),
            height_candidate: None,
        };
        let input_pointer = world.snapshot.as_ptr();
        assert_eq!(
            world.prepare_height_candidate(Limits::default(), &AtomicBool::new(true)),
            Err(PrepareHeightError::Decode(DecodeError::Cancelled))
        );
        assert!(world.height_candidate.is_none());
        assert_eq!(
            world.prepare_height_candidate(
                Limits {
                    max_live_bytes: 0,
                    ..Limits::default()
                },
                &AtomicBool::new(false)
            ),
            Err(PrepareHeightError::Decode(DecodeError::ResourceLimit))
        );
        assert!(world.height_candidate.is_none());
        let candidate = world
            .prepare_height_candidate(Limits::default(), &AtomicBool::new(false))
            .unwrap();
        assert_eq!(candidate.height_words, words);
        let output_pointer = candidate.height_words.as_ptr();
        assert_eq!(
            world.prepare_height_candidate(Limits::default(), &AtomicBool::new(false)),
            Err(PrepareHeightError::AlreadyPrepared)
        );
        assert_eq!(
            world
                .height_candidate
                .as_ref()
                .unwrap()
                .height_words
                .as_ptr(),
            output_pointer
        );
        assert_eq!(world.height_candidate.as_ref().unwrap().height_words, words);
        assert_eq!(world.snapshot.as_ptr(), input_pointer);
        assert!(format!("{world:?}").len() < 128);
    }

    #[cfg(windows)]
    #[test]
    #[ignore = "requires DAYZ_ALPHA_SERVER_ROOT current-cohort files; candidate terrain only"]
    fn w95_installed_borrowed_world_height_candidate() {
        let root =
            std::env::var_os("DAYZ_ALPHA_SERVER_ROOT").expect("DAYZ_ALPHA_SERVER_ROOT is required");
        let root = Path::new(&root);
        let inputs = AlphaInputs::load_files(
            &root.join("dta/bin.pbo"),
            &root.join("dta/scripts.pbo"),
            &root.join("mpmissions/dayzOffline.chernarusplus/init.c"),
        )
        .expect("current input admission");
        let mut mission =
            AlphaMission::start(inputs, &root.join("addons/worlds_chernarusplus.pbo"))
                .expect("source-bound mission owner");
        assert!(mission.height_candidate().is_none());
        mission
            .prepare_height_candidate(Limits::default(), &AtomicBool::new(false))
            .expect("current-input candidate grammar; failure must remain explicit");
        assert_eq!(mission.snapshot().candidate_height_words, 2048 * 2048);
        let view = mission.wrp_view();
        assert_eq!(
            view.bytes().as_ptr(),
            mission.world.snapshot[223..].as_ptr()
        );
        assert_eq!(sha_hex(Sha256::digest(view.bytes())), view.member_sha256());
        assert_eq!(view.package_sha256(), WORLD_HASH);
        assert!(format!("{view:?}").len() < 512);
        let candidate = mission.height_candidate().expect("retained candidate");
        let mut hash = Sha256::new();
        for bits in &candidate.height_words {
            hash.update(bits.to_le_bytes());
        }
        let range = |r: &std::ops::Range<usize>| [r.start, r.end];
        let receipt = serde_json::json!({
            "schema": "w95-borrowed-current-candidate-v1",
            "wrpSha256": view.member_sha256(), "packageSha256": view.package_sha256(),
            "header": {
                "landDimensions": [candidate.header.land_columns,candidate.header.land_rows],
                "terrainDimensions": [candidate.header.terrain_columns,candidate.header.terrain_rows],
                "landCellBits": candidate.header.land_cell_bits
            },
            "sections": {
                "header":range(&candidate.sections.header), "geography":range(&candidate.sections.geography),
                "sound":range(&candidate.sections.sound), "peaks":range(&candidate.sections.peaks),
                "materialIndex":range(&candidate.sections.material_index),
                "preheight":range(&candidate.sections.preheight),
                "preheightEncoded":range(&candidate.sections.preheight_encoded),
                "heightEncoded":range(&candidate.sections.height_encoded)
            },
            "heightEncodedSha256": sha_hex(Sha256::digest(&view.bytes()[candidate.sections.height_encoded.clone()])),
            "heightWords":candidate.height_words.len(), "heightWordsLeSha256":sha_hex(hash.finalize()),
            "consumedEnd":candidate.consumed_end,
            "counters":{"scanBytes":candidate.counters.scanned_bytes,"treeNodes":candidate.counters.tree_nodes,
                "work":candidate.counters.work,"peakReaderBuffers":candidate.counters.peak_live_bytes},
            "nativeTerrainQualified":false,"worldCoordinatesQualified":false,"serverReady":false
        });
        println!("W95_CURRENT_CANDIDATE={receipt}");
        assert!(candidate.consumed_end < view.bytes().len());
        assert_eq!(candidate.height_words.len(), 2048 * 2048);
        let stopped = mission.shutdown();
        assert!(!stopped.server_ready);
        assert!(!stopped.mission_lifecycle_running);
    }
}
