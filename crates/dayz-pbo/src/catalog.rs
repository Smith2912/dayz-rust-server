//! Bounded, safe server PBO directory scanner (`*.pbo` + `*.bisign`).
//!
//! Extracts the 20-byte SHA-1 footer from the last 21 bytes (`0x00` + 20B SHA-1)
//! in O(1) memory without reading multi-hundred-megabyte PBO payloads into RAM,
//! and matches sibling `*.bisign` signature files deterministically.

use crate::{
    bisign::{BikeyAllowlist, BisignError, BisignMetadata, MAX_BISIGN_FILE_BYTES},
    fast_hash::{FxHashMap, FxHashSet},
    wire::{MAX_PBO_ENTRY_COUNT, PboChallengeEntry, PboChallengeMessage, PboPayloadError},
};
use sha1::{Digest, Sha1};
use sha2::Sha256;
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    fmt,
    fs::{self, File},
    io::{self, Read, Seek, SeekFrom},
    path::{Path, PathBuf},
};

pub const PBO_TRAILER_LEN: usize = 21;
pub const PBO_SHA1_LEN: usize = 20;
pub const DEFAULT_MAX_CATALOG_ENTRIES: usize = 4_096;
pub const DEFAULT_MAX_BISIGNS_PER_PBO: usize = 16;
pub const DEFAULT_MAX_PBO_FILE_BYTES: u64 = 4 * 1024 * 1024 * 1024;
pub const DEFAULT_MAX_FULL_VERIFY_BYTES: u64 = 64 * 1024 * 1024;
pub const DEFAULT_PARALLEL_SCAN_THRESHOLD: usize = 8;
pub const DEFAULT_MAX_MOD_KEYS: usize = 512;
const PBO_IO_SCRATCH_BYTES: usize = 256 * 1024;
const PBO_METHOD_CPRS: u32 = 0x4370_7273;
const MAX_HASH3_MEMBER_BYTES: usize = 64 * 1024 * 1024;
const MAX_CONFIG_EXTRACT_BYTES: usize = 4 * 1024 * 1024;
const HASH3_NOTHING_BYTES: &[u8] = b"gnihton";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PboScanError {
    InvalidDirectory(String),
    InvalidName(String),
    DuplicatePboName(String),
    CatalogCapacityExceeded { max: usize },
    PboTooSmall { name: String, actual: u64 },
    PboTooLarge { name: String, max: u64, actual: u64 },
    MissingTrailerMarker { name: String, marker: u8 },
    FooterChecksumMismatch { name: String },
    TooManyBisigns { name: String, max: usize },
    InvalidBisign { file_name: String, error: BisignError },
    BisignKeyNameMismatch { file_name: String, expected: String, actual: String },
    PboNotFound(String),
    MissingSourcePath(String),
    MemberExtraction { name: String, error: String },
    Io(String),
}

impl fmt::Display for PboScanError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidDirectory(msg) => write!(f, "invalid PBO directory: {msg}"),
            Self::InvalidName(name) => write!(f, "invalid PBO file name: {name}"),
            Self::DuplicatePboName(name) => write!(f, "duplicate PBO entry: {name}"),
            Self::CatalogCapacityExceeded { max } => {
                write!(f, "PBO catalog exceeds max_entries ({max})")
            }
            Self::PboTooSmall { name, actual } => {
                write!(f, "PBO '{name}' too small for 21-byte trailer ({actual} bytes)")
            }
            Self::PboTooLarge { name, max, actual } => {
                write!(f, "PBO '{name}' exceeds max size {max} ({actual} bytes)")
            }
            Self::MissingTrailerMarker { name, marker } => {
                write!(f, "PBO '{name}' invalid trailer marker {marker:#04x}")
            }
            Self::FooterChecksumMismatch { name } => {
                write!(f, "PBO '{name}' full-file SHA-1 does not match footer")
            }
            Self::TooManyBisigns { name, max } => {
                write!(f, "PBO '{name}' exceeds max_bisigns_per_pbo ({max})")
            }
            Self::InvalidBisign { file_name, error } => {
                write!(f, "invalid bisign '{file_name}': {error}")
            }
            Self::BisignKeyNameMismatch {
                file_name,
                expected,
                actual,
            } => write!(
                f,
                "bisign '{file_name}' key suffix '{expected}' != header key_name '{actual}'"
            ),
            Self::PboNotFound(name) => write!(f, "PBO '{name}' not found in catalog"),
            Self::MissingSourcePath(name) => {
                write!(f, "PBO '{name}' has no filesystem backing path")
            }
            Self::MemberExtraction { name, error } => {
                write!(f, "failed extracting member from PBO '{name}': {error}")
            }
            Self::Io(msg) => write!(f, "I/O error: {msg}"),
        }
    }
}

impl std::error::Error for PboScanError {}

impl From<io::Error> for PboScanError {
    fn from(err: io::Error) -> Self {
        Self::Io(err.to_string())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PboScanConfig {
    pub max_entries: usize,
    pub max_bisigns_per_pbo: usize,
    pub max_bisign_bytes: usize,
    pub max_pbo_bytes: u64,
    pub verify_full_sha1: bool,
    pub max_full_verify_bytes: u64,
    pub follow_symlinks: bool,
    pub require_filename_key_match: bool,
}

impl Default for PboScanConfig {
    fn default() -> Self {
        Self {
            max_entries: DEFAULT_MAX_CATALOG_ENTRIES,
            max_bisigns_per_pbo: DEFAULT_MAX_BISIGNS_PER_PBO,
            max_bisign_bytes: MAX_BISIGN_FILE_BYTES,
            max_pbo_bytes: DEFAULT_MAX_PBO_FILE_BYTES,
            verify_full_sha1: false,
            max_full_verify_bytes: DEFAULT_MAX_FULL_VERIFY_BYTES,
            follow_symlinks: false,
            require_filename_key_match: true,
        }
    }
}

/// Normalizes a PBO name or relative path using DayZ's ASCII-lowercase + `/` policy.
pub fn normalize_pbo_name(name: &str) -> String {
    if name.bytes().all(|b| b != b'\\' && !b.is_ascii_uppercase()) {
        return name.to_owned();
    }
    let mut out = String::with_capacity(name.len());
    for ch in name.chars() {
        out.push(if ch == '\\' {
            '/'
        } else {
            ch.to_ascii_lowercase()
        });
    }
    out
}

#[inline]
fn normalize_pbo_byte(byte: u8) -> u8 {
    if byte == b'\\' {
        b'/'
    } else {
        byte.to_ascii_lowercase()
    }
}

/// Zero-allocation PBO name equality under DayZ's ASCII-lowercase + `\`/`/` policy.
#[inline]
pub fn eq_pbo_name(left: &str, right: &str) -> bool {
    left.len() == right.len()
        && left
            .bytes()
            .zip(right.bytes())
            .all(|(a, b)| normalize_pbo_byte(a) == normalize_pbo_byte(b))
}

/// Zero-allocation PBO name ordering under DayZ's ASCII-lowercase + `\`/`/` policy.
#[inline]
pub fn cmp_pbo_name(left: &str, right: &str) -> std::cmp::Ordering {
    left.bytes()
        .map(normalize_pbo_byte)
        .cmp(right.bytes().map(normalize_pbo_byte))
}

/// Normalizes `name` onto a stack buffer (`<= 256` bytes) without heap allocation when possible.
#[inline]
pub(crate) fn with_normalized_pbo_name<R>(name: &str, f: impl FnOnce(&str) -> R) -> R {
    if name.bytes().all(|b| b != b'\\' && !b.is_ascii_uppercase()) {
        return f(name);
    }
    if name.len() <= 256 {
        let mut buf = [0u8; 256];
        for (dst, src) in buf.iter_mut().zip(name.bytes()) {
            *dst = normalize_pbo_byte(src);
        }
        // Replacing ASCII '\\' -> '/' and 'A'..='Z' -> 'a'..='z' preserves UTF-8 validity.
        if let Ok(s) = std::str::from_utf8(&buf[..name.len()]) {
            return f(s);
        }
    }
    let owned = normalize_pbo_name(name);
    f(&owned)
}

pub fn is_safe_pbo_component(name: &str) -> bool {
    !name.is_empty()
        && !name.contains('\0')
        && !name.contains('/')
        && !name.contains('\\')
        && !name.contains("..")
}

pub fn is_safe_relative_pbo_path(path: &str) -> bool {
    !path.is_empty()
        && !path.contains('\0')
        && !path.starts_with('/')
        && !path.starts_with('\\')
        && !path.split(['/', '\\']).any(|seg| seg.is_empty() || seg == "." || seg == "..")
}

/// Deterministic 64-bit FNV-1a ID derived from a canonical PBO name.
pub fn deterministic_entry_id(canonical_name: &str) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in canonical_name.as_bytes() {
        hash ^= u64::from(b);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    hash
}

const BOHEMIA_CRC32_TABLE: [u32; 256] = {
    let mut table = [0u32; 256];
    let mut i = 0usize;
    while i < 256 {
        let mut crc = (i as u32) << 24;
        let mut bit = 0;
        while bit < 8 {
            if (crc & 0x8000_0000) != 0 {
                crc = (crc << 1) ^ 0x04C1_1DB7;
            } else {
                crc <<= 1;
            }
            bit += 1;
        }
        table[i] = crc;
        i += 1;
    }
    table
};

/// Bohemia/Enfusion MSB-first CRC32 (`0x04C11DB7`) matching `DayZServer_x64.exe` `0x1403C0DC0`.
/// Used on `dayz.gproj` (`[[g_Game+0x128]+0xD0]`) and PBO bank hash tokens.
pub fn bohemia_crc32(bytes: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for &b in bytes {
        let idx = (crc >> 24) as usize;
        crc = BOHEMIA_CRC32_TABLE[idx] ^ ((crc << 8) | u32::from(b));
    }
    !crc
}

/// Normalizes a bank prefix string into retail `[QFBank+0x38]` form (`/` -> `\`, trailing `\`).
pub(crate) fn format_bank_prefix(prefix: &str) -> String {
    let trimmed = prefix.trim_end_matches(['/', '\\']);
    let mut out = String::with_capacity(trimmed.len() + 1);
    for ch in trimmed.chars() {
        out.push(if ch == '/' { '\\' } else { ch });
    }
    out.push('\\');
    out
}

/// Normalizes a bank prefix into lowercase `[QFBank+0x38]` form (`/` -> `\`, trailing `\`)
/// on a stack buffer (`<= 256` bytes) without heap allocation when possible.
#[inline]
pub(crate) fn with_normalized_bank_prefix<R>(prefix: &str, f: impl FnOnce(&str) -> R) -> R {
    let trimmed = prefix.trim_end_matches(['/', '\\']);
    let out_len = trimmed.len() + 1;
    if out_len <= 256 {
        let mut buf = [0u8; 256];
        for (dst, src) in buf.iter_mut().zip(trimmed.bytes()) {
            *dst = if src == b'/' {
                b'\\'
            } else {
                src.to_ascii_lowercase()
            };
        }
        buf[trimmed.len()] = b'\\';
        if let Ok(s) = std::str::from_utf8(&buf[..out_len]) {
            return f(s);
        }
    }
    let owned = format_bank_prefix(prefix).to_ascii_lowercase();
    f(&owned)
}

#[inline]
pub(crate) fn is_ebo_filename(name: &str) -> bool {
    name.len() > 4 && name[name.len() - 4..].eq_ignore_ascii_case(".ebo")
}

#[inline]
fn is_bank_filename(name: &str) -> bool {
    name.len() > 4
        && (name[name.len() - 4..].eq_ignore_ascii_case(".pbo")
            || name[name.len() - 4..].eq_ignore_ascii_case(".ebo"))
}

/// Derives fallback `[QFBank+0x38]` (`"<stem>\\"`) when a PBO/EBO header lacks `'Vers' "prefix"`.
pub(crate) fn fallback_bank_prefix(pbo_name: &str) -> String {
    let stem = if is_bank_filename(pbo_name) {
        &pbo_name[..pbo_name.len() - 4]
    } else {
        pbo_name
    };
    format_bank_prefix(stem)
}

/// Computes retail `QFBank::SetPrefix` base-37 lowercase-ASCII polynomial hash (`u32 [pbo+0x40]`).
///
/// Matches `DayZServer_x64.exe` `0x140B010B0` -> `0x140B01130`:
/// `h = 0; for b in bank_prefix { h = h * 0x25 + sign_extend_i8(b.to_ascii_lowercase()); }`
pub fn bohemia_prefix_hash37(prefix: &str) -> u32 {
    let normalized = format_bank_prefix(prefix);
    let mut h: u32 = 0;
    for &b in normalized.as_bytes() {
        let c = b.to_ascii_lowercase();
        h = h.wrapping_mul(0x25).wrapping_add((c as i8) as i32 as u32);
    }
    h
}

/// Parses either a raw 20-byte SHA-1 digest or a 40-character ASCII hex SHA-1 string.
pub fn decode_sha1_bytes(bytes: &[u8]) -> Option<[u8; PBO_SHA1_LEN]> {
    match bytes.len() {
        PBO_SHA1_LEN => bytes.try_into().ok(),
        40 => {
            let mut out = [0u8; PBO_SHA1_LEN];
            for (idx, pair) in bytes.chunks_exact(2).enumerate() {
                let hi = hex_nibble(pair[0])?;
                let lo = hex_nibble(pair[1])?;
                out[idx] = (hi << 4) | lo;
            }
            Some(out)
        }
        _ => None,
    }
}

#[inline]
fn hex_nibble(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

pub fn encode_sha1_hex(digest: &[u8; PBO_SHA1_LEN]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(PBO_SHA1_LEN * 2);
    for &b in digest {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0F) as usize] as char);
    }
    out
}

/// Extracts the 20-byte SHA-1 footer from an in-memory PBO buffer (`0x00` + 20B SHA-1).
pub fn extract_pbo_footer_sha1_from_bytes(
    name: &str,
    bytes: &[u8],
) -> Result<[u8; PBO_SHA1_LEN], PboScanError> {
    if bytes.len() < PBO_TRAILER_LEN {
        return Err(PboScanError::PboTooSmall {
            name: name.to_owned(),
            actual: bytes.len() as u64,
        });
    }
    let trailer = &bytes[bytes.len() - PBO_TRAILER_LEN..];
    if trailer[0] != 0x00 {
        return Err(PboScanError::MissingTrailerMarker {
            name: name.to_owned(),
            marker: trailer[0],
        });
    }
    Ok(trailer[1..PBO_TRAILER_LEN].try_into().unwrap())
}

/// Extracts the 20-byte SHA-1 footer from a seekable reader without loading the PBO into RAM.
pub fn extract_pbo_footer_sha1_from_reader<R: Read + Seek>(
    name: &str,
    reader: &mut R,
    file_len: u64,
) -> Result<[u8; PBO_SHA1_LEN], PboScanError> {
    if file_len < PBO_TRAILER_LEN as u64 {
        return Err(PboScanError::PboTooSmall {
            name: name.to_owned(),
            actual: file_len,
        });
    }
    reader.seek(SeekFrom::End(-(PBO_TRAILER_LEN as i64)))?;
    let mut trailer = [0u8; PBO_TRAILER_LEN];
    reader.read_exact(&mut trailer)?;
    if trailer[0] != 0x00 {
        return Err(PboScanError::MissingTrailerMarker {
            name: name.to_owned(),
            marker: trailer[0],
        });
    }
    Ok(trailer[1..PBO_TRAILER_LEN].try_into().unwrap())
}

fn verify_stream_sha1_with_scratch(
    name: &str,
    file: &mut File,
    file_len: u64,
    expected_sha1: &[u8; PBO_SHA1_LEN],
    hasher: &mut Sha1,
    scratch: &mut [u8],
) -> Result<(), PboScanError> {
    file.seek(SeekFrom::Start(0))?;
    hasher.reset();
    let mut remaining = file_len - PBO_TRAILER_LEN as u64;
    while remaining > 0 {
        let to_read = (remaining as usize).min(scratch.len());
        file.read_exact(&mut scratch[..to_read])?;
        hasher.update(&scratch[..to_read]);
        remaining -= to_read as u64;
    }
    let actual: [u8; PBO_SHA1_LEN] = hasher.finalize_reset().into();
    if &actual != expected_sha1 {
        return Err(PboScanError::FooterChecksumMismatch {
            name: name.to_owned(),
        });
    }
    Ok(())
}

fn extract_bank_prefix_from_reader(pbo_name: &str, file: &mut File) -> String {
    if let Ok(props) = crate::Archive::parse_vers_properties_from_reader(file)
        && let Some((_, val)) = props
            .into_iter()
            .find(|(k, v)| k.eq_ignore_ascii_case("prefix") && !v.is_empty())
    {
        return format_bank_prefix(&val);
    }
    fallback_bank_prefix(pbo_name)
}

fn read_ebo_vers_and_digest(
    pbo_name: &str,
    file: &mut File,
    file_size: u64,
) -> Result<([u8; PBO_SHA1_LEN], String), PboScanError> {
    let props = crate::Archive::parse_vers_properties_from_reader(file)
        .map_err(|_| PboScanError::InvalidName(pbo_name.to_owned()))?;
    if props.is_empty() {
        return Err(PboScanError::InvalidName(pbo_name.to_owned()));
    }
    let mut bank_prefix: Option<String> = None;
    let mut header_digest: Option<[u8; PBO_SHA1_LEN]> = None;
    for (k, v) in props {
        if bank_prefix.is_none() && k.eq_ignore_ascii_case("prefix") && !v.is_empty() {
            bank_prefix = Some(format_bank_prefix(&v));
        } else if header_digest.is_none() && k.eq_ignore_ascii_case("hash") {
            header_digest = decode_sha1_bytes(v.as_bytes());
        }
    }
    let digest = if let Some(d) = header_digest {
        d
    } else {
        if file_size < PBO_SHA1_LEN as u64 {
            return Err(PboScanError::PboTooSmall {
                name: pbo_name.to_owned(),
                actual: file_size,
            });
        }
        let mut tail = [0u8; PBO_SHA1_LEN];
        file.seek(SeekFrom::End(-(PBO_SHA1_LEN as i64)))?;
        file.read_exact(&mut tail)?;
        tail
    };
    Ok((
        digest,
        bank_prefix.unwrap_or_else(|| fallback_bank_prefix(pbo_name)),
    ))
}

fn has_hash3_extension(name: &str) -> bool {
    let base = name.rsplit(['/', '\\']).next().unwrap_or(name);
    let Some((_, ext)) = base.rsplit_once('.') else {
        return false;
    };
    ext.eq_ignore_ascii_case("inc")
        || ext.eq_ignore_ascii_case("bikb")
        || ext.eq_ignore_ascii_case("ext")
        || ext.eq_ignore_ascii_case("hpp")
        || ext.eq_ignore_ascii_case("cfg")
        || ext.eq_ignore_ascii_case("h")
        || ext.eq_ignore_ascii_case("c")
}

/// Bounded Bohemia PBO `'Cprs'` (LZSS + 4-byte LE checksum, `0x140AFBD30`) decompressor.
fn decompress_pbo_lzss(src: &[u8], expected_len: usize, out: &mut Vec<u8>) -> Option<()> {
    out.clear();
    if expected_len > MAX_HASH3_MEMBER_BYTES {
        return None;
    }
    if expected_len == 0 {
        return Some(());
    }
    if src.len() < 4 {
        return None;
    }
    let data = &src[..src.len() - 4];
    out.reserve(expected_len.saturating_sub(out.capacity()));
    let mut ip = 0usize;
    while out.len() < expected_len {
        let flags = *data.get(ip)?;
        ip += 1;
        for bit in 0..8u8 {
            if out.len() >= expected_len {
                break;
            }
            if (flags & (1u8 << bit)) != 0 {
                let lit = *data.get(ip)?;
                ip += 1;
                out.push(lit);
            } else {
                let b0 = *data.get(ip)? as usize;
                let b1 = *data.get(ip + 1)? as usize;
                ip += 2;
                let rpos = b0 | ((b1 & 0xF0) << 4);
                let rlen = ((b1 & 0x0F) + 3).min(expected_len - out.len());
                if rpos == 0 {
                    return None;
                }
                if rpos <= out.len() {
                    let cur = out.len();
                    if rpos >= rlen {
                        let start = cur - rpos;
                        out.extend_from_within(start..start + rlen);
                    } else if rpos == 1 {
                        let byte = out[cur - 1];
                        out.resize(cur + rlen, byte);
                    } else {
                        let base = cur - rpos;
                        let mut copied = 0usize;
                        let mut avail = rpos;
                        while copied < rlen {
                            let chunk = (rlen - copied).min(avail);
                            out.extend_from_within(base..base + chunk);
                            copied += chunk;
                            avail += chunk;
                        }
                    }
                } else {
                    for _ in 0..rlen {
                        let byte = if rpos <= out.len() {
                            out[out.len() - rpos]
                        } else {
                            b' '
                        };
                        out.push(byte);
                    }
                }
            }
        }
    }
    Some(())
}

fn format_virtual_wrp_path(bank_prefix: &str, entry_name: &str) -> String {
    let norm_entry = entry_name.replace('/', "\\");
    let trimmed_entry = norm_entry.trim_start_matches('\\');
    let prefix_trimmed = bank_prefix.trim_end_matches('\\');
    if trimmed_entry.len() > prefix_trimmed.len()
        && trimmed_entry[..prefix_trimmed.len()].eq_ignore_ascii_case(prefix_trimmed)
        && trimmed_entry.as_bytes().get(prefix_trimmed.len()) == Some(&b'\\')
    {
        return trimmed_entry.to_owned();
    }
    format!("{bank_prefix}{trimmed_entry}")
}

fn is_wrp_entry(name: &str) -> bool {
    name.len() > 4 && name[name.len() - 4..].eq_ignore_ascii_case(".wrp")
}

fn is_config_entry(name: &str) -> bool {
    let base = name.rsplit(['/', '\\']).next().unwrap_or(name);
    base.eq_ignore_ascii_case("config.bin") || base.eq_ignore_ascii_case("config.cpp")
}

fn rap_read_cstr<'a>(data: &'a [u8], pos: &mut usize) -> Option<&'a str> {
    let tail = data.get(*pos..)?;
    let limit = tail.len().min(1024);
    let nul = tail[..limit].iter().position(|&b| b == 0)?;
    *pos += nul + 1;
    std::str::from_utf8(&tail[..nul]).ok()
}

fn rap_read_u32_le(data: &[u8], pos: &mut usize) -> Option<u32> {
    let end = pos.checked_add(4)?;
    let slice = data.get(*pos..end)?;
    *pos = end;
    Some(u32::from_le_bytes(slice.try_into().ok()?))
}

fn rap_read_compressed_uint(data: &[u8], pos: &mut usize) -> Option<usize> {
    let mut val = 0usize;
    let mut shift = 0u32;
    for _ in 0..5 {
        let b = *data.get(*pos)?;
        *pos += 1;
        val |= ((b & 0x7F) as usize) << shift;
        if (b & 0x80) == 0 {
            return Some(val);
        }
        shift += 7;
    }
    None
}

fn rap_skip_array(data: &[u8], pos: &mut usize, depth: u8) -> Option<()> {
    if depth >= 8 {
        return None;
    }
    let count = rap_read_compressed_uint(data, pos)?.min(16_384);
    for _ in 0..count {
        let elem_type = *data.get(*pos)?;
        *pos += 1;
        match elem_type {
            0 => {
                let _ = rap_read_cstr(data, pos)?;
            }
            1 | 2 => {
                *pos = pos.checked_add(4)?;
                if *pos > data.len() {
                    return None;
                }
            }
            3 => rap_skip_array(data, pos, depth + 1)?,
            4 => {
                *pos = pos.checked_add(8)?;
                if *pos > data.len() {
                    return None;
                }
            }
            _ => return None,
        }
    }
    Some(())
}

fn rap_skip_value(data: &[u8], pos: &mut usize, sub_type: u8) -> Option<()> {
    match sub_type {
        0 | 4 => {
            let _ = rap_read_cstr(data, pos)?;
            Some(())
        }
        1 | 2 => {
            *pos = pos.checked_add(4)?;
            (*pos <= data.len()).then_some(())
        }
        3 => rap_skip_array(data, pos, 0),
        6 => {
            *pos = pos.checked_add(8)?;
            (*pos <= data.len()).then_some(())
        }
        _ => None,
    }
}

fn rap_advance_entry(data: &[u8], pos: &mut usize) -> Option<(u8, Option<String>)> {
    let entry_type = *data.get(*pos)?;
    *pos += 1;
    match entry_type {
        0 => {
            let name = rap_read_cstr(data, pos)?.to_owned();
            let _offset = rap_read_u32_le(data, pos)?;
            Some((0, Some(name)))
        }
        1 => {
            let sub_type = *data.get(*pos)?;
            *pos += 1;
            let _name = rap_read_cstr(data, pos)?;
            rap_skip_value(data, pos, sub_type)?;
            Some((1, None))
        }
        2 => {
            let _name = rap_read_cstr(data, pos)?;
            rap_skip_array(data, pos, 0)?;
            Some((2, None))
        }
        3 => {
            let name = rap_read_cstr(data, pos)?.to_owned();
            Some((3, Some(name)))
        }
        4 => {
            let _name = rap_read_cstr(data, pos)?;
            Some((4, None))
        }
        5 => {
            *pos = pos.checked_add(4)?;
            if *pos > data.len() {
                return None;
            }
            let _name = rap_read_cstr(data, pos)?;
            rap_skip_array(data, pos, 0)?;
            Some((5, None))
        }
        _ => None,
    }
}

/// Parses `CfgPatches` subclass addon names from a binarized `\0raP` `config.bin` slice.
pub(crate) fn parse_rap_cfg_patches(data: &[u8]) -> Vec<String> {
    if data.len() < 16 || &data[..4] != b"\0raP" {
        return Vec::new();
    }
    let mut pos = 16usize;
    let Some(_) = rap_read_cstr(data, &mut pos) else {
        return Vec::new();
    };
    let Some(root_count) = rap_read_compressed_uint(data, &mut pos) else {
        return Vec::new();
    };
    let mut cfg_patches_offset: Option<usize> = None;
    for _ in 0..root_count.min(4096) {
        let Some(entry_type) = data.get(pos).copied() else {
            break;
        };
        if entry_type == 0 {
            pos += 1;
            let Some(name) = rap_read_cstr(data, &mut pos) else {
                break;
            };
            let Some(body_off) = rap_read_u32_le(data, &mut pos) else {
                break;
            };
            if name.eq_ignore_ascii_case("CfgPatches") {
                cfg_patches_offset = Some(body_off as usize);
                break;
            }
        } else if rap_advance_entry(data, &mut pos).is_none() {
            break;
        }
    }

    let Some(mut patch_pos) = cfg_patches_offset else {
        return Vec::new();
    };
    if rap_read_cstr(data, &mut patch_pos).is_none() {
        return Vec::new();
    }
    let Some(patch_count) = rap_read_compressed_uint(data, &mut patch_pos) else {
        return Vec::new();
    };
    let mut addons = Vec::new();
    for _ in 0..patch_count.min(1024) {
        let Some((ty, maybe_name)) = rap_advance_entry(data, &mut patch_pos) else {
            break;
        };
        if matches!(ty, 0 | 3)
            && let Some(name) = maybe_name
            && !name.is_empty()
            && !addons.iter().any(|existing: &String| existing.eq_ignore_ascii_case(&name))
        {
            addons.push(name);
        }
    }
    addons
}

fn strip_cpp_comments(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = String::with_capacity(text.len());
    let mut i = 0usize;
    let mut in_string = false;
    while i < bytes.len() {
        let b = bytes[i];
        if in_string {
            out.push(b as char);
            if b == b'"' {
                in_string = false;
            }
            i += 1;
            continue;
        }
        if b == b'"' {
            in_string = true;
            out.push('"');
            i += 1;
            continue;
        }
        if b == b'/' && bytes.get(i + 1) == Some(&b'/') {
            i += 2;
            while i < bytes.len() && bytes[i] != b'\n' {
                i += 1;
            }
            out.push('\n');
            continue;
        }
        if b == b'/' && bytes.get(i + 1) == Some(&b'*') {
            i += 2;
            while i + 1 < bytes.len() && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                i += 1;
            }
            i = (i + 2).min(bytes.len());
            out.push(' ');
            continue;
        }
        out.push(b as char);
        i += 1;
    }
    out
}

/// Parses `CfgPatches` subclass addon names from an unbinarized plaintext `config.cpp`.
pub(crate) fn parse_cpp_cfg_patches(text: &str) -> Vec<String> {
    let stripped = strip_cpp_comments(text);
    let bytes = stripped.as_bytes();
    let mut pos = 0usize;
    let mut depth = 0i32;
    let mut in_cfg_patches = false;
    let mut cfg_patches_depth = 0i32;
    let mut addons = Vec::new();

    while pos < bytes.len() {
        let b = bytes[pos];
        if b == b'"' {
            pos += 1;
            while pos < bytes.len() && bytes[pos] != b'"' {
                pos += 1;
            }
            pos = (pos + 1).min(bytes.len());
            continue;
        }
        if b == b'{' {
            depth += 1;
            pos += 1;
            continue;
        }
        if b == b'}' {
            if in_cfg_patches && depth == cfg_patches_depth {
                break;
            }
            depth -= 1;
            pos += 1;
            continue;
        }
        if b.is_ascii_alphabetic() || b == b'_' {
            let start = pos;
            while pos < bytes.len()
                && (bytes[pos].is_ascii_alphanumeric() || bytes[pos] == b'_')
            {
                pos += 1;
            }
            if stripped[start..pos].eq_ignore_ascii_case("class") {
                while pos < bytes.len() && bytes[pos].is_ascii_whitespace() {
                    pos += 1;
                }
                let name_start = pos;
                while pos < bytes.len()
                    && (bytes[pos].is_ascii_alphanumeric() || bytes[pos] == b'_')
                {
                    pos += 1;
                }
                let ident = &stripped[name_start..pos];
                if !ident.is_empty() {
                    if !in_cfg_patches && depth == 0 && ident.eq_ignore_ascii_case("CfgPatches") {
                        while pos < bytes.len() && bytes[pos] != b'{' && bytes[pos] != b';' {
                            pos += 1;
                        }
                        if pos < bytes.len() && bytes[pos] == b'{' {
                            depth += 1;
                            in_cfg_patches = true;
                            cfg_patches_depth = depth;
                            pos += 1;
                        }
                    } else if in_cfg_patches
                        && depth == cfg_patches_depth
                        && !addons.iter().any(|existing: &String| existing.eq_ignore_ascii_case(ident))
                    {
                        addons.push(ident.to_owned());
                    }
                }
            }
            continue;
        }
        pos += 1;
    }
    addons
}

fn read_archive_entry_bytes(
    file: &mut File,
    entry: &crate::Entry,
    file_size: u64,
    max_bytes: usize,
    out: &mut Vec<u8>,
) -> Option<()> {
    out.clear();
    let stored_len = entry.stored_size as usize;
    let orig_len = entry.original_size as usize;
    let end = (entry.file_offset as u64).saturating_add(entry.stored_size as u64);
    if stored_len > max_bytes || orig_len > max_bytes || end > file_size {
        return None;
    }
    file.seek(SeekFrom::Start(entry.file_offset as u64)).ok()?;
    match entry.method {
        0 => {
            out.resize(stored_len, 0);
            file.read_exact(out).ok()?;
            Some(())
        }
        PBO_METHOD_CPRS => {
            let mut comp = vec![0u8; stored_len];
            file.read_exact(&mut comp).ok()?;
            decompress_pbo_lzss(&comp, orig_len, out)
        }
        _ => None,
    }
}

struct PboContentScan {
    bank_prefix: String,
    hash3: Option<[u8; PBO_SHA1_LEN]>,
    cfg_patches_addons: Vec<String>,
    wrp_paths: Vec<String>,
}

fn compute_pbo_prefix_and_hash3(
    pbo_name: &str,
    file: &mut File,
    file_size: u64,
    verify_full_sha1: Option<&[u8; PBO_SHA1_LEN]>,
    hasher: &mut Sha1,
    io_scratch: &mut Vec<u8>,
) -> Result<PboContentScan, PboScanError> {
    let Ok(archive) = crate::Archive::parse_header_from_reader(file) else {
        if let Some(expected_sha1) = verify_full_sha1 {
            if io_scratch.len() < PBO_IO_SCRATCH_BYTES {
                io_scratch.resize(PBO_IO_SCRATCH_BYTES, 0);
            }
            verify_stream_sha1_with_scratch(
                pbo_name,
                file,
                file_size,
                expected_sha1,
                hasher,
                io_scratch,
            )?;
        }
        return Ok(PboContentScan {
            bank_prefix: extract_bank_prefix_from_reader(pbo_name, file),
            hash3: None,
            cfg_patches_addons: Vec::new(),
            wrp_paths: Vec::new(),
        });
    };
    let bank_prefix = archive
        .properties
        .iter()
        .find(|(k, v)| k.eq_ignore_ascii_case("prefix") && !v.is_empty())
        .map(|(_, v)| format_bank_prefix(v))
        .unwrap_or_else(|| fallback_bank_prefix(pbo_name));

    let mut wrp_paths = Vec::new();
    let mut cfg_indices = Vec::new();
    let mut matched = Vec::new();
    for (idx, entry) in archive.entries.iter().enumerate() {
        if is_wrp_entry(&entry.name) {
            let virtual_wrp = format_virtual_wrp_path(&bank_prefix, &entry.name);
            if !wrp_paths
                .iter()
                .any(|existing: &String| existing.eq_ignore_ascii_case(&virtual_wrp))
            {
                wrp_paths.push(virtual_wrp);
            }
        }
        if is_config_entry(&entry.name) {
            cfg_indices.push(idx);
        }
        if has_hash3_extension(&entry.name) {
            matched.push(idx);
        }
    }

    let mut cfg_patches_addons = Vec::new();
    let mut cfg_buf = Vec::new();
    for idx in cfg_indices {
        let entry = &archive.entries[idx];
        if read_archive_entry_bytes(file, entry, file_size, MAX_CONFIG_EXTRACT_BYTES, &mut cfg_buf)
            .is_some()
        {
            let parsed = if cfg_buf.starts_with(b"\0raP") {
                parse_rap_cfg_patches(&cfg_buf)
            } else if let Ok(text) = std::str::from_utf8(&cfg_buf) {
                parse_cpp_cfg_patches(text)
            } else {
                Vec::new()
            };
            for addon in parsed {
                if !cfg_patches_addons
                    .iter()
                    .any(|existing: &String| existing.eq_ignore_ascii_case(&addon))
                {
                    cfg_patches_addons.push(addon);
                }
            }
        }
    }

    if matched.is_empty() {
        if let Some(expected_sha1) = verify_full_sha1 {
            if io_scratch.len() < PBO_IO_SCRATCH_BYTES {
                io_scratch.resize(PBO_IO_SCRATCH_BYTES, 0);
            }
            verify_stream_sha1_with_scratch(
                pbo_name,
                file,
                file_size,
                expected_sha1,
                hasher,
                io_scratch,
            )?;
        }
        hasher.reset();
        hasher.update(HASH3_NOTHING_BYTES);
        let digest: [u8; PBO_SHA1_LEN] = hasher.finalize_reset().into();
        return Ok(PboContentScan {
            bank_prefix,
            hash3: Some(digest),
            cfg_patches_addons,
            wrp_paths,
        });
    }
    matched.sort_by_key(|&idx| (archive.entries[idx].file_offset, idx));

    // Fast fused single-pass path: when verifying full-file SHA-1 and all hash3 members are
    // uncompressed, bounded, and strictly ascending inside `0..file_size - 21`, read the file
    // ONCE and feed both `full_hasher` and `hash3_hasher` from the same L2-resident scratch chunks.
    if let Some(expected_sha1) = verify_full_sha1 {
        let payload_limit = file_size - PBO_TRAILER_LEN as u64;
        let mut prev_end = 0u64;
        let can_fuse = matched.iter().all(|&idx| {
            let entry = &archive.entries[idx];
            let stored_len = entry.stored_size as usize;
            let orig_len = entry.original_size as usize;
            let start = entry.file_offset as u64;
            let end = start.saturating_add(entry.stored_size as u64);
            let ok = entry.method == 0
                && stored_len <= MAX_HASH3_MEMBER_BYTES
                && orig_len <= MAX_HASH3_MEMBER_BYTES
                && start >= prev_end
                && end <= payload_limit;
            prev_end = end;
            ok
        });
        if can_fuse {
            if io_scratch.len() < PBO_IO_SCRATCH_BYTES {
                io_scratch.resize(PBO_IO_SCRATCH_BYTES, 0);
            }
            file.seek(SeekFrom::Start(0))?;
            hasher.reset();
            let mut hash3_hasher = Sha1::new();
            let mut file_pos = 0u64;
            let mut m_idx = 0usize;
            while file_pos < payload_limit {
                let to_read = ((payload_limit - file_pos) as usize).min(io_scratch.len());
                file.read_exact(&mut io_scratch[..to_read])?;
                let chunk = &io_scratch[..to_read];
                hasher.update(chunk);

                let chunk_start = file_pos;
                let chunk_end = file_pos + to_read as u64;
                while m_idx < matched.len() {
                    let entry = &archive.entries[matched[m_idx]];
                    let e_start = entry.file_offset as u64;
                    if e_start >= chunk_end {
                        break;
                    }
                    let e_end = e_start + u64::from(entry.stored_size);
                    if e_end > chunk_start {
                        let ov_start = (e_start.max(chunk_start) - chunk_start) as usize;
                        let ov_end = (e_end.min(chunk_end) - chunk_start) as usize;
                        hash3_hasher.update(&chunk[ov_start..ov_end]);
                    }
                    if e_end <= chunk_end {
                        m_idx += 1;
                    } else {
                        break;
                    }
                }
                file_pos = chunk_end;
            }
            let actual: [u8; PBO_SHA1_LEN] = hasher.finalize_reset().into();
            if &actual != expected_sha1 {
                return Err(PboScanError::FooterChecksumMismatch {
                    name: pbo_name.to_owned(),
                });
            }
            let hash3_digest: [u8; PBO_SHA1_LEN] = hash3_hasher.finalize().into();
            return Ok(PboContentScan {
                bank_prefix,
                hash3: Some(hash3_digest),
                cfg_patches_addons,
                wrp_paths,
            });
        }
    }

    hasher.reset();
    let mut comp_buf = Vec::new();
    let mut decomp_buf = Vec::new();
    let mut hash3_ok = true;
    for idx in matched {
        let entry = &archive.entries[idx];
        let stored_len = entry.stored_size as usize;
        let orig_len = entry.original_size as usize;
        let end = (entry.file_offset as u64).saturating_add(entry.stored_size as u64);
        if stored_len > MAX_HASH3_MEMBER_BYTES
            || orig_len > MAX_HASH3_MEMBER_BYTES
            || end > file_size
        {
            hash3_ok = false;
            break;
        }
        if file.seek(SeekFrom::Start(entry.file_offset as u64)).is_err() {
            hash3_ok = false;
            break;
        }
        match entry.method {
            0 => {
                if io_scratch.len() < PBO_IO_SCRATCH_BYTES {
                    io_scratch.resize(PBO_IO_SCRATCH_BYTES, 0);
                }
                let mut remaining = stored_len;
                while remaining > 0 {
                    let chunk = remaining.min(io_scratch.len());
                    if file.read_exact(&mut io_scratch[..chunk]).is_err() {
                        hash3_ok = false;
                        break;
                    }
                    hasher.update(&io_scratch[..chunk]);
                    remaining -= chunk;
                }
                if !hash3_ok {
                    break;
                }
            }
            PBO_METHOD_CPRS => {
                comp_buf.resize(stored_len, 0);
                if file.read_exact(&mut comp_buf).is_err() {
                    hash3_ok = false;
                    break;
                }
                if decompress_pbo_lzss(&comp_buf, orig_len, &mut decomp_buf).is_none() {
                    hash3_ok = false;
                    break;
                }
                hasher.update(&decomp_buf);
            }
            _ => {
                hash3_ok = false;
                break;
            }
        }
    }
    let hash3 = if hash3_ok {
        Some(hasher.finalize_reset().into())
    } else {
        hasher.reset();
        None
    };
    if let Some(expected_sha1) = verify_full_sha1 {
        if io_scratch.len() < PBO_IO_SCRATCH_BYTES {
            io_scratch.resize(PBO_IO_SCRATCH_BYTES, 0);
        }
        verify_stream_sha1_with_scratch(
            pbo_name,
            file,
            file_size,
            expected_sha1,
            hasher,
            io_scratch,
        )?;
    }
    Ok(PboContentScan {
        bank_prefix,
        hash3,
        cfg_patches_addons,
        wrp_paths,
    })
}

struct ScannedPboMeta {
    file_size: u64,
    footer_sha1: [u8; PBO_SHA1_LEN],
    full_sha1_verified: bool,
    bank_prefix: String,
    hash3: Option<[u8; PBO_SHA1_LEN]>,
    cfg_patches_addons: Vec<String>,
    wrp_paths: Vec<String>,
}

fn read_pbo_footer_and_optionally_verify(
    pbo_name: &str,
    pbo_path: &Path,
    config: &PboScanConfig,
    hasher: &mut Sha1,
    io_scratch: &mut Vec<u8>,
) -> Result<ScannedPboMeta, PboScanError> {
    let meta = if config.follow_symlinks {
        fs::metadata(pbo_path)?
    } else {
        fs::symlink_metadata(pbo_path)?
    };
    if !meta.file_type().is_file() {
        return Err(PboScanError::InvalidName(pbo_name.to_owned()));
    }
    let file_size = meta.len();
    if file_size < PBO_TRAILER_LEN as u64 {
        return Err(PboScanError::PboTooSmall {
            name: pbo_name.to_owned(),
            actual: file_size,
        });
    }
    if file_size > config.max_pbo_bytes {
        return Err(PboScanError::PboTooLarge {
            name: pbo_name.to_owned(),
            max: config.max_pbo_bytes,
            actual: file_size,
        });
    }
    let mut file = File::open(pbo_path)?;
    if is_ebo_filename(pbo_name) {
        let (digest, bank_prefix) = read_ebo_vers_and_digest(pbo_name, &mut file, file_size)?;
        return Ok(ScannedPboMeta {
            file_size,
            footer_sha1: digest,
            full_sha1_verified: false,
            bank_prefix,
            hash3: None,
            cfg_patches_addons: Vec::new(),
            wrp_paths: Vec::new(),
        });
    }
    let footer_sha1 = extract_pbo_footer_sha1_from_reader(pbo_name, &mut file, file_size)?;
    let verify_full = if config.verify_full_sha1 {
        if file_size > config.max_full_verify_bytes {
            return Err(PboScanError::PboTooLarge {
                name: pbo_name.to_owned(),
                max: config.max_full_verify_bytes,
                actual: file_size,
            });
        }
        Some(&footer_sha1)
    } else {
        None
    };
    let content = compute_pbo_prefix_and_hash3(
        pbo_name,
        &mut file,
        file_size,
        verify_full,
        hasher,
        io_scratch,
    )?;
    Ok(ScannedPboMeta {
        file_size,
        footer_sha1,
        full_sha1_verified: verify_full.is_some(),
        bank_prefix: content.bank_prefix,
        hash3: content.hash3,
        cfg_patches_addons: content.cfg_patches_addons,
        wrp_paths: content.wrp_paths,
    })
}

pub fn extract_pbo_footer_sha1(
    path: &Path,
    max_pbo_bytes: u64,
    follow_symlinks: bool,
) -> Result<(u64, [u8; PBO_SHA1_LEN]), PboScanError> {
    let name = path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or_default()
        .to_owned();
    let meta = if follow_symlinks {
        fs::metadata(path)?
    } else {
        fs::symlink_metadata(path)?
    };
    if !meta.file_type().is_file() {
        return Err(PboScanError::InvalidName(name));
    }
    let len = meta.len();
    if len < PBO_TRAILER_LEN as u64 {
        return Err(PboScanError::PboTooSmall { name, actual: len });
    }
    if len > max_pbo_bytes {
        return Err(PboScanError::PboTooLarge {
            name,
            max: max_pbo_bytes,
            actual: len,
        });
    }
    let mut file = File::open(path)?;
    let sha1 = extract_pbo_footer_sha1_from_reader(&name, &mut file, len)?;
    Ok((len, sha1))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PboCatalogEntry {
    pub entry_id: u64,
    pub name: String,
    pub canonical_name: String,
    pub relative_path: String,
    pub file_size: u64,
    pub footer_sha1: [u8; PBO_SHA1_LEN],
    pub full_sha1_verified: bool,
    pub bisigns: Vec<BisignMetadata>,
    pub bank_prefix: String,
    pub prefix_hash37: u32,
    pub mod_id: i64,
    pub hash3: Option<[u8; PBO_SHA1_LEN]>,
    pub cfg_patches_addons: Vec<String>,
    pub wrp_paths: Vec<String>,
}

impl PboCatalogEntry {
    pub fn new(
        name: impl Into<String>,
        relative_path: impl Into<String>,
        file_size: u64,
        footer_sha1: [u8; PBO_SHA1_LEN],
        bisigns: Vec<BisignMetadata>,
    ) -> Result<Self, PboScanError> {
        let name = name.into();
        let relative_path = relative_path.into();
        if !is_safe_pbo_component(&name) {
            return Err(PboScanError::InvalidName(name));
        }
        if !is_safe_relative_pbo_path(&relative_path) {
            return Err(PboScanError::InvalidName(relative_path));
        }
        let canonical_name = normalize_pbo_name(&name);
        let entry_id = deterministic_entry_id(&canonical_name);
        let bank_prefix = fallback_bank_prefix(&name);
        let prefix_hash37 = bohemia_prefix_hash37(&bank_prefix);
        Ok(Self {
            entry_id,
            name,
            canonical_name,
            relative_path,
            file_size,
            footer_sha1,
            full_sha1_verified: false,
            bisigns,
            bank_prefix,
            prefix_hash37,
            mod_id: -1,
            hash3: None,
            cfg_patches_addons: Vec::new(),
            wrp_paths: Vec::new(),
        })
    }

    pub fn with_bank_prefix(mut self, prefix: impl Into<String>) -> Self {
        let formatted = format_bank_prefix(&prefix.into());
        self.prefix_hash37 = bohemia_prefix_hash37(&formatted);
        self.bank_prefix = formatted;
        self
    }

    pub fn with_mod_id(mut self, mod_id: i64) -> Self {
        self.mod_id = mod_id;
        self
    }

    pub fn with_hash3(mut self, hash3: Option<[u8; PBO_SHA1_LEN]>) -> Self {
        self.hash3 = hash3;
        self
    }

    pub fn with_cfg_patches_addons(mut self, addons: Vec<String>) -> Self {
        self.cfg_patches_addons = addons;
        self
    }

    pub fn with_wrp_paths(mut self, wrp_paths: Vec<String>) -> Self {
        self.wrp_paths = wrp_paths;
        self
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LoadedModKind {
    ClientMod,
    ServerMod,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoadedModSummary {
    pub name: String,
    pub path: PathBuf,
    pub kind: LoadedModKind,
    pub pbo_count: usize,
    pub bikey_count: usize,
    pub published_id: Option<i64>,
    pub cfg_patches_addons: Vec<String>,
    pub wrp_paths: Vec<String>,
}

/// Alias matching DayZ mod discovery terminology.
pub type ModSummary = LoadedModSummary;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServerRootWithModsScan {
    pub catalog: PboCatalog,
    pub bikeys: BikeyAllowlist,
    pub mods_loaded: Vec<LoadedModSummary>,
}

/// Deterministic, bounded catalog of server PBOs and matching `*.bisign` metadata.
#[derive(Debug, Clone, Default)]
pub struct PboCatalog {
    entries: Vec<PboCatalogEntry>,
    by_name: FxHashMap<String, usize>,
    by_relative_path: FxHashMap<String, usize>,
    by_bank_prefix: FxHashMap<String, Vec<usize>>,
    source_paths: FxHashMap<String, PathBuf>,
    server_only_pbos: FxHashSet<String>,
    server_only_relative_paths: FxHashSet<String>,
    mods_loaded: Vec<LoadedModSummary>,
    follow_symlinks: bool,
}

impl PartialEq for PboCatalog {
    fn eq(&self, other: &Self) -> bool {
        self.entries == other.entries
            && self.by_name == other.by_name
            && self.by_relative_path == other.by_relative_path
            && self.server_only_pbos == other.server_only_pbos
            && self.server_only_relative_paths == other.server_only_relative_paths
    }
}

impl Eq for PboCatalog {}

impl PboCatalog {
    pub fn new() -> Self {
        Self::default()
    }

    /// Scans `dir` for `*.pbo` and matching `*.bisign` metadata, automatically using
    /// `std::thread::scope` worker chunks when at least [`DEFAULT_PARALLEL_SCAN_THRESHOLD`]
    /// PBO files are discovered.
    pub fn scan_directory(dir: &Path, config: &PboScanConfig) -> Result<Self, PboScanError> {
        let label = directory_label(dir);
        Self::scan_named_directories_with_mode([(label, dir)], config, ScanParallelism::Auto)
    }

    /// Scans `dir` sequentially on the calling thread.
    pub fn scan_directory_sequential(
        dir: &Path,
        config: &PboScanConfig,
    ) -> Result<Self, PboScanError> {
        let label = directory_label(dir);
        Self::scan_named_directories_with_mode(
            [(label, dir)],
            config,
            ScanParallelism::Sequential,
        )
    }

    /// Scans `dir` using multi-core `std::thread::scope` workers with thread-local I/O
    /// and digest scratch buffers, producing deterministic catalog output.
    pub fn scan_directory_parallel(
        dir: &Path,
        config: &PboScanConfig,
    ) -> Result<Self, PboScanError> {
        let label = directory_label(dir);
        Self::scan_named_directories_with_mode([(label, dir)], config, ScanParallelism::Parallel)
    }

    /// Scans standard DayZ server PBO subdirectories (`dta`, `addons`, `bliss`)
    /// present under `root` in deterministic order.
    pub fn scan_server_root(root: &Path, config: &PboScanConfig) -> Result<Self, PboScanError> {
        let dirs = collect_base_server_dirs(root, config.follow_symlinks)?;
        Self::scan_named_directories(
            dirs.iter().map(|(label, path)| (label.as_str(), path.as_path())),
            config,
        )
    }

    /// Scans base server directories (`dta`/`addons`/`bliss` + `keys/`) along with `-mod=`
    /// and `-serverMod=` directories, collecting all PBOs, `.bisign`s, and `.bikey` public keys.
    pub fn scan_server_root_with_mods(
        server_root: &Path,
        client_mods: &[PathBuf],
        server_mods: &[PathBuf],
        parallel: bool,
    ) -> Result<ServerRootWithModsScan, PboScanError> {
        Self::scan_server_root_with_mods_config(
            server_root,
            client_mods,
            server_mods,
            &PboScanConfig::default(),
            DEFAULT_MAX_MOD_KEYS,
            parallel,
        )
    }

    /// Configurable variant of [`Self::scan_server_root_with_mods`].
    pub fn scan_server_root_with_mods_config(
        server_root: &Path,
        client_mods: &[PathBuf],
        server_mods: &[PathBuf],
        config: &PboScanConfig,
        max_keys: usize,
        parallel: bool,
    ) -> Result<ServerRootWithModsScan, PboScanError> {
        let follow_symlinks = config.follow_symlinks;
        let mut named_dirs = collect_base_server_dirs(server_root, follow_symlinks)?;

        let mut bikeys = BikeyAllowlist::new();
        if let Some(base_keys_dir) = find_child_dir_ci(server_root, "keys", follow_symlinks)? {
            bikeys.merge_from_directory(&base_keys_dir, max_keys).map_err(|err| {
                PboScanError::InvalidDirectory(format!("{}: {err}", base_keys_dir.display()))
            })?;
        }

        let mut mod_plans: Vec<(LoadedModSummary, Vec<String>)> =
            Vec::with_capacity(client_mods.len() + server_mods.len());
        let mut used_labels: HashMap<String, usize> = HashMap::new();
        for (label, _) in &named_dirs {
            used_labels.insert(normalize_pbo_name(label), 1);
        }
        let mut seen_mod_dirs: HashSet<PathBuf> = HashSet::new();

        let all_mods = client_mods
            .iter()
            .map(|p| (LoadedModKind::ClientMod, p))
            .chain(server_mods.iter().map(|p| (LoadedModKind::ServerMod, p)));

        for (mod_idx, (kind, raw_mod_path)) in all_mods.enumerate() {
            let mod_dir = if raw_mod_path.is_absolute() {
                raw_mod_path.to_path_buf()
            } else {
                server_root.join(raw_mod_path)
            };
            validate_is_dir(&mod_dir, follow_symlinks)?;
            let dedup_key = fs::canonicalize(&mod_dir).unwrap_or_else(|_| mod_dir.clone());
            if !seen_mod_dirs.insert(dedup_key) {
                continue;
            }

            let raw_name = mod_dir
                .file_name()
                .and_then(|s| s.to_str())
                .filter(|s| is_safe_pbo_component(s))
                .map(str::to_owned)
                .unwrap_or_else(|| format!("mod_{mod_idx}"));

            let bikey_count =
                if let Some(keys_dir) = find_child_dir_ci(&mod_dir, "keys", follow_symlinks)? {
                    bikeys
                        .merge_from_directory(&keys_dir, max_keys)
                        .map_err(|err| {
                            PboScanError::InvalidDirectory(format!("{}: {err}", keys_dir.display()))
                        })?
                } else {
                    0
                };

            let mut mod_dir_labels = Vec::new();
            for sub in ["addons", "dta"] {
                if let Some(sub_dir) = find_child_dir_ci(&mod_dir, sub, follow_symlinks)? {
                    let candidate = format!("{raw_name}/{sub}");
                    let candidate_key = normalize_pbo_name(&candidate);
                    let label = if let Some(seen) = used_labels.get_mut(&candidate_key) {
                        *seen += 1;
                        format!("mods/{mod_idx}_{raw_name}/{sub}")
                    } else {
                        used_labels.insert(candidate_key, 1);
                        candidate
                    };
                    named_dirs.push((label.clone(), sub_dir));
                    mod_dir_labels.push(label);
                }
            }
            let published_id = parse_mod_published_id_opt(&mod_dir, follow_symlinks);

            mod_plans.push((
                LoadedModSummary {
                    name: raw_name,
                    path: mod_dir,
                    kind,
                    pbo_count: 0,
                    bikey_count,
                    published_id,
                    cfg_patches_addons: Vec::new(),
                    wrp_paths: Vec::new(),
                },
                mod_dir_labels,
            ));
        }

        let parallelism = if parallel {
            ScanParallelism::Parallel
        } else {
            ScanParallelism::Sequential
        };

        let label_refs: Vec<(&str, &Path)> = named_dirs
            .iter()
            .map(|(label, path)| (label.as_str(), path.as_path()))
            .collect();
        let (mut catalog, counts_by_label) =
            Self::scan_named_directories_with_counts(label_refs, config, parallelism)?;

        let mut mods_loaded = Vec::with_capacity(mod_plans.len());
        let mut server_only_prefixes = Vec::new();
        let mut client_mod_prefixes: Vec<(usize, String, i64)> = Vec::new();
        for (mod_pos, (mut summary, dir_labels)) in mod_plans.into_iter().enumerate() {
            // Retail `0x1406740A7..0x1406747EE`: local mods without `meta.cpp` `publishedid`
            // leave `[ModInfo+0x130] = 0` (`mod_id = 0`).
            let effective_mod_id = summary.published_id.unwrap_or(0);
            for label in dir_labels {
                let norm = normalize_pbo_name(&label);
                summary.pbo_count += counts_by_label.get(&norm).copied().unwrap_or(0);
                if summary.kind == LoadedModKind::ServerMod {
                    server_only_prefixes.push(format!("{norm}/"));
                } else {
                    client_mod_prefixes.push((mod_pos, format!("{norm}/"), effective_mod_id));
                }
            }
            mods_loaded.push(summary);
        }
        if !server_only_prefixes.is_empty() || !client_mod_prefixes.is_empty() {
            for entry in &mut catalog.entries {
                let norm_rel = normalize_pbo_name(&entry.relative_path);
                if server_only_prefixes
                    .iter()
                    .any(|prefix| norm_rel.starts_with(prefix))
                {
                    catalog.server_only_relative_paths.insert(norm_rel);
                } else if let Some((mod_pos, _, mod_id)) = client_mod_prefixes
                    .iter()
                    .find(|(_, prefix, _)| norm_rel.starts_with(prefix))
                {
                    entry.mod_id = *mod_id;
                    let summary = &mut mods_loaded[*mod_pos];
                    for addon in &entry.cfg_patches_addons {
                        if !summary
                            .cfg_patches_addons
                            .iter()
                            .any(|existing| existing.eq_ignore_ascii_case(addon))
                        {
                            summary.cfg_patches_addons.push(addon.clone());
                        }
                    }
                    for wrp in &entry.wrp_paths {
                        if !summary
                            .wrp_paths
                            .iter()
                            .any(|existing| existing.eq_ignore_ascii_case(wrp))
                        {
                            summary.wrp_paths.push(wrp.clone());
                        }
                    }
                }
            }
            // Populate canonical-name server-only set strictly for names not also present as
            // vanilla/client PBOs, preventing e.g. `-serverMod=@Srv/addons/scripts.pbo` from
            // shadowing vanilla `dta/scripts.pbo` or `@CF/addons/scripts.pbo`.
            let non_server_names: HashSet<String> = catalog
                .entries
                .iter()
                .filter(|entry| {
                    !catalog
                        .server_only_relative_paths
                        .contains(&normalize_pbo_name(&entry.relative_path))
                })
                .map(|entry| entry.canonical_name.clone())
                .collect();
            for entry in &catalog.entries {
                let norm_rel = normalize_pbo_name(&entry.relative_path);
                if catalog.server_only_relative_paths.contains(&norm_rel)
                    && !non_server_names.contains(&entry.canonical_name)
                {
                    catalog.server_only_pbos.insert(entry.canonical_name.clone());
                }
            }
            catalog.sort_deterministic();
        }
        catalog.mods_loaded = mods_loaded.clone();

        Ok(ServerRootWithModsScan {
            catalog,
            bikeys,
            mods_loaded,
        })
    }

    pub fn scan_named_directories<'a>(
        dirs: impl IntoIterator<Item = (&'a str, &'a Path)>,
        config: &PboScanConfig,
    ) -> Result<Self, PboScanError> {
        Self::scan_named_directories_with_mode(dirs, config, ScanParallelism::Auto)
    }

    pub fn scan_named_directories_parallel<'a>(
        dirs: impl IntoIterator<Item = (&'a str, &'a Path)>,
        config: &PboScanConfig,
    ) -> Result<Self, PboScanError> {
        Self::scan_named_directories_with_mode(dirs, config, ScanParallelism::Parallel)
    }

    fn scan_named_directories_with_mode<'a>(
        dirs: impl IntoIterator<Item = (&'a str, &'a Path)>,
        config: &PboScanConfig,
        parallelism: ScanParallelism,
    ) -> Result<Self, PboScanError> {
        let (catalog, _) =
            Self::scan_named_directories_with_counts(dirs, config, parallelism)?;
        Ok(catalog)
    }

    fn scan_named_directories_with_counts<'a>(
        dirs: impl IntoIterator<Item = (&'a str, &'a Path)>,
        config: &PboScanConfig,
        parallelism: ScanParallelism,
    ) -> Result<(Self, HashMap<String, usize>), PboScanError> {
        let max_entries = config.max_entries.min(MAX_PBO_ENTRY_COUNT);
        let mut jobs = Vec::new();
        let mut counts_by_label: HashMap<String, usize> = HashMap::new();
        let mut capacity_exceeded = false;

        for (dir_label, dir_path) in dirs {
            if !is_safe_relative_pbo_path(dir_label) {
                return Err(PboScanError::InvalidDirectory(dir_label.to_owned()));
            }
            validate_is_dir(dir_path, config.follow_symlinks)?;

            let before = jobs.len();
            let exceeded = collect_directory_jobs(
                dir_label,
                dir_path,
                config,
                max_entries,
                &mut jobs,
            )?;
            let added = jobs.len() - before;
            *counts_by_label
                .entry(normalize_pbo_name(dir_label))
                .or_insert(0) += added;
            if exceeded {
                capacity_exceeded = true;
                break;
            }
        }

        let entries = run_pbo_jobs(&jobs, config, parallelism)?;
        let mut catalog = Self::new();
        catalog.follow_symlinks = config.follow_symlinks;
        for (job, entry) in jobs.into_iter().zip(entries) {
            let rel_key = normalize_pbo_name(&entry.relative_path);
            catalog.insert_bounded(entry, max_entries)?;
            catalog.source_paths.insert(rel_key, job.pbo_path);
        }
        if capacity_exceeded {
            return Err(PboScanError::CatalogCapacityExceeded { max: max_entries });
        }

        catalog.sort_deterministic();
        Ok((catalog, counts_by_label))
    }

    pub fn insert(&mut self, entry: PboCatalogEntry) -> Result<(), PboScanError> {
        self.insert_bounded(entry, MAX_PBO_ENTRY_COUNT)?;
        self.sort_deterministic();
        Ok(())
    }

    fn insert_bounded(
        &mut self,
        entry: PboCatalogEntry,
        max_entries: usize,
    ) -> Result<(), PboScanError> {
        if self.entries.len() >= max_entries {
            return Err(PboScanError::CatalogCapacityExceeded { max: max_entries });
        }
        let rel_key = normalize_pbo_name(&entry.relative_path);
        if self.by_relative_path.contains_key(&rel_key) {
            return Err(PboScanError::DuplicatePboName(entry.name));
        }
        let idx = self.entries.len();
        self.by_name.entry(entry.canonical_name.clone()).or_insert(idx);
        self.by_relative_path.insert(rel_key, idx);
        self.by_bank_prefix
            .entry(entry.bank_prefix.to_ascii_lowercase())
            .or_default()
            .push(idx);
        self.entries.push(entry);
        Ok(())
    }

    fn sort_deterministic(&mut self) {
        self.entries.sort_by(|a, b| {
            a.canonical_name
                .cmp(&b.canonical_name)
                .then_with(|| cmp_pbo_name(&a.relative_path, &b.relative_path))
        });
        self.by_name.clear();
        self.by_relative_path.clear();
        self.by_bank_prefix.clear();
        for (idx, entry) in self.entries.iter().enumerate() {
            let rel_key = normalize_pbo_name(&entry.relative_path);
            let is_srv = self.server_only_relative_paths.contains(&rel_key)
                || (self.server_only_relative_paths.is_empty()
                    && self.server_only_pbos.contains(&entry.canonical_name));
            match self.by_name.get(&entry.canonical_name).copied() {
                None => {
                    self.by_name.insert(entry.canonical_name.clone(), idx);
                }
                Some(prev_idx) => {
                    let prev_rel = normalize_pbo_name(&self.entries[prev_idx].relative_path);
                    let prev_is_srv = self.server_only_relative_paths.contains(&prev_rel);
                    if prev_is_srv && !is_srv {
                        self.by_name.insert(entry.canonical_name.clone(), idx);
                    }
                }
            }
            self.by_relative_path.insert(rel_key, idx);
            self.by_bank_prefix
                .entry(entry.bank_prefix.to_ascii_lowercase())
                .or_default()
                .push(idx);
        }
    }

    pub fn entries(&self) -> &[PboCatalogEntry] {
        &self.entries
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// O(1) lookup for an already-canonicalized lowercase PBO name (zero allocations).
    #[inline]
    pub fn get_by_canonical_name(&self, canonical: &str) -> Option<&PboCatalogEntry> {
        self.by_name.get(canonical).map(|&idx| &self.entries[idx])
    }

    #[inline]
    fn lookup_normalized_path(
        &self,
        norm: &str,
        has_sep: bool,
        last_sep: usize,
    ) -> Option<&PboCatalogEntry> {
        if has_sep {
            // `by_name` keys are bare filenames (never contain '/'), so probe `by_relative_path`
            // directly first and fall back to the basename in `by_name`.
            if let Some(&idx) = self.by_relative_path.get(norm) {
                return Some(&self.entries[idx]);
            }
            let base = &norm[last_sep + 1..];
            if let Some(&idx) = self.by_name.get(base) {
                return Some(&self.entries[idx]);
            }
            None
        } else {
            if let Some(&idx) = self.by_name.get(norm) {
                return Some(&self.entries[idx]);
            }
            if let Some(&idx) = self.by_relative_path.get(norm) {
                return Some(&self.entries[idx]);
            }
            None
        }
    }

    pub fn get_by_name(&self, query: &str) -> Option<&PboCatalogEntry> {
        let bytes = query.as_bytes();
        if bytes.is_empty() || bytes[0] == b'/' || bytes[0] == b'\\' {
            return None;
        }
        // Single-pass safety check + ASCII normalization onto stack without heap allocation.
        if bytes.len() <= 256 {
            let mut buf = [0u8; 256];
            let mut has_sep = false;
            let mut last_sep = 0usize;
            let mut seg_len = 0usize;
            let mut seg_all_dots = true;
            let mut needs_norm = false;
            for (i, &b) in bytes.iter().enumerate() {
                if b == 0 {
                    return None;
                }
                if b == b'/' || b == b'\\' {
                    if seg_len == 0 || (seg_all_dots && seg_len <= 2) {
                        return None;
                    }
                    if b == b'\\' {
                        needs_norm = true;
                    }
                    buf[i] = b'/';
                    has_sep = true;
                    last_sep = i;
                    seg_len = 0;
                    seg_all_dots = true;
                } else {
                    let norm_b = if b.is_ascii_uppercase() {
                        needs_norm = true;
                        b + 32
                    } else {
                        b
                    };
                    buf[i] = norm_b;
                    seg_len += 1;
                    if b != b'.' {
                        seg_all_dots = false;
                    }
                }
            }
            if seg_len == 0 || (seg_all_dots && seg_len <= 2) {
                return None;
            }
            let norm = if !needs_norm {
                query
            } else {
                std::str::from_utf8(&buf[..bytes.len()]).ok()?
            };
            return self.lookup_normalized_path(norm, has_sep, last_sep);
        }
        if !is_safe_relative_pbo_path(query) {
            return None;
        }
        let owned = normalize_pbo_name(query);
        let last_sep = owned.rfind('/');
        self.lookup_normalized_path(&owned, last_sep.is_some(), last_sep.unwrap_or(0))
    }

    /// Case-insensitive `_stricmp` lookup by `[QFBank+0x38]` `bank_prefix` (`0x140B1E860`).
    ///
    /// Prefers non-server-only entries when multiple archives share a prefix.
    pub fn get_by_bank_prefix(&self, bank_prefix: &str) -> Option<&PboCatalogEntry> {
        let indices = self.get_all_indices_by_bank_prefix(bank_prefix);
        self.prefer_non_server_only_entry(indices)
    }

    #[inline]
    fn prefer_non_server_only_entry(&self, indices: &[usize]) -> Option<&PboCatalogEntry> {
        if indices.is_empty() {
            return None;
        }
        indices
            .iter()
            .map(|&idx| &self.entries[idx])
            .find(|entry| !self.is_entry_server_only(entry))
            .or_else(|| indices.first().map(|&idx| &self.entries[idx]))
    }

    /// Resolves a client-virtual file path (e.g., `scripts\config.cpp`) to its owning catalog PBO
    /// by longest normalized `bank_prefix` match, mirroring `GFileBanks::FindBank` (`0x140BC2A40`).
    pub fn get_by_virtual_path(&self, virtual_path: &str) -> Option<&PboCatalogEntry> {
        let bytes = virtual_path.as_bytes();
        if bytes.is_empty()
            || bytes[0] == b'/'
            || bytes[0] == b'\\'
            || (bytes.len() >= 2 && bytes[1] == b':')
        {
            return None;
        }
        let lookup_norm = |norm: &str| -> Option<&PboCatalogEntry> {
            for (pos, _) in norm.rmatch_indices('\\') {
                let prefix = &norm[..=pos];
                if let Some(indices) = self.by_bank_prefix.get(prefix)
                    && let Some(entry) = self.prefer_non_server_only_entry(indices)
                {
                    return Some(entry);
                }
            }
            None
        };
        if bytes.len() <= 256 {
            let mut buf = [0u8; 256];
            for (i, &b) in bytes.iter().enumerate() {
                if b == 0 {
                    return None;
                }
                buf[i] = if b == b'/' {
                    b'\\'
                } else {
                    b.to_ascii_lowercase()
                };
            }
            let norm = std::str::from_utf8(&buf[..bytes.len()]).ok()?;
            return lookup_norm(norm);
        }
        if bytes.contains(&0) {
            return None;
        }
        let mut owned = String::with_capacity(virtual_path.len());
        for ch in virtual_path.chars() {
            owned.push(if ch == '/' {
                '\\'
            } else {
                ch.to_ascii_lowercase()
            });
        }
        lookup_norm(&owned)
    }

    /// Resolves either a PBO file/relative path (`dta\scripts.pbo` / `scripts.pbo`) or a mounted
    /// virtual file path inside a PBO (`scripts\config.cpp`).
    pub fn get_by_name_or_virtual_path(&self, query: &str) -> Option<&PboCatalogEntry> {
        self.get_by_name(query)
            .or_else(|| self.get_by_virtual_path(query))
    }

    /// Zero-allocation slice lookup of entry indices sharing `bank_prefix`.
    #[inline]
    pub(crate) fn get_all_indices_by_bank_prefix(&self, bank_prefix: &str) -> &[usize] {
        with_normalized_bank_prefix(bank_prefix, |key| {
            self.by_bank_prefix
                .get(key)
                .map(Vec::as_slice)
                .unwrap_or(&[])
        })
    }

    /// Returns all catalog entries sharing `bank_prefix` (case-insensitive `_stricmp` lookup).
    pub fn get_all_by_bank_prefix(&self, bank_prefix: &str) -> Vec<&PboCatalogEntry> {
        self.get_all_indices_by_bank_prefix(bank_prefix)
            .iter()
            .map(|&idx| &self.entries[idx])
            .collect()
    }

    /// Returns metadata describing `-mod=` and `-serverMod=` directories loaded into this catalog.
    pub fn mods_loaded(&self) -> &[LoadedModSummary] {
        &self.mods_loaded
    }

    /// Returns `true` when `entry` belongs to `-serverMod=` (server-only).
    #[inline]
    pub fn is_entry_server_only(&self, entry: &PboCatalogEntry) -> bool {
        if self.server_only_relative_paths.is_empty() {
            return !self.server_only_pbos.is_empty()
                && self.server_only_pbos.contains(&entry.canonical_name);
        }
        with_normalized_pbo_name(&entry.relative_path, |rel_key| {
            self.server_only_relative_paths.contains(rel_key)
        })
    }

    /// Returns `true` when `canonical_name` belongs exclusively to `-serverMod=` (server-only).
    #[inline]
    pub fn is_server_only(&self, canonical_name: &str) -> bool {
        self.server_only_pbos.contains(canonical_name)
    }

    /// Returns the filesystem path recorded for `pbo_name`, if scanned from disk.
    pub fn source_path(&self, pbo_name: &str) -> Option<&Path> {
        let entry = self.get_by_name(pbo_name)?;
        with_normalized_pbo_name(&entry.relative_path, |rel_key| {
            self.source_paths
                .get(rel_key)
                .or_else(|| self.source_paths.get(&entry.canonical_name))
                .map(PathBuf::as_path)
        })
    }

    /// Reads an uncompressed member (`config.bin`, `mission.c`, `$PBOPREFIX$`, etc.)
    /// directly from a scanned catalog PBO after verifying file size and footer SHA-1
    /// match the catalog boundary, enforcing `max_bytes`.
    pub fn read_member_by_name(
        &self,
        pbo_name: &str,
        member_name: &str,
        max_bytes: usize,
    ) -> Result<Vec<u8>, PboScanError> {
        let entry = self
            .get_by_name(pbo_name)
            .ok_or_else(|| PboScanError::PboNotFound(pbo_name.to_owned()))?;
        let rel_key = normalize_pbo_name(&entry.relative_path);
        let path = self
            .source_paths
            .get(&rel_key)
            .or_else(|| self.source_paths.get(&entry.canonical_name))
            .ok_or_else(|| PboScanError::MissingSourcePath(entry.name.clone()))?;

        let meta = if self.follow_symlinks {
            fs::metadata(path)?
        } else {
            fs::symlink_metadata(path)?
        };
        if !meta.file_type().is_file() {
            return Err(PboScanError::InvalidName(entry.name.clone()));
        }
        let file_size = meta.len();
        if file_size != entry.file_size {
            return Err(PboScanError::FooterChecksumMismatch {
                name: entry.name.clone(),
            });
        }

        let mut file = File::open(path)?;
        let footer_sha1 =
            extract_pbo_footer_sha1_from_reader(&entry.name, &mut file, file_size)?;
        if footer_sha1 != entry.footer_sha1 {
            return Err(PboScanError::FooterChecksumMismatch {
                name: entry.name.clone(),
            });
        }

        let archive =
            crate::Archive::parse_header_from_reader(&mut file).map_err(|err| {
                PboScanError::MemberExtraction {
                    name: entry.name.clone(),
                    error: err.0,
                }
            })?;
        let payload_end_with_trailer = (archive.payload_end as u64)
            .checked_add(PBO_TRAILER_LEN as u64)
            .ok_or_else(|| PboScanError::MemberExtraction {
                name: entry.name.clone(),
                error: "archive payload overflows trailer boundary".to_owned(),
            })?;
        if payload_end_with_trailer > file_size {
            return Err(PboScanError::MemberExtraction {
                name: entry.name.clone(),
                error: "archive payload overlaps 21-byte SHA-1 trailer".to_owned(),
            });
        }

        archive
            .extract_member_bytes_from_reader(&mut file, member_name, max_bytes)
            .map_err(|err| PboScanError::MemberExtraction {
                name: entry.name.clone(),
                error: err.0,
            })
    }

    /// Computes a deterministic SHA-256 digest covering all sorted catalog entries,
    /// SHA-1 footers, and parsed `.bisign` metadata.
    pub fn deterministic_digest(&self) -> [u8; 32] {
        let mut hasher = Sha256::new();
        hasher.update(b"dayz-pbo-catalog-v1");
        hasher.update((self.entries.len() as u64).to_le_bytes());
        for entry in &self.entries {
            hasher.update(entry.entry_id.to_le_bytes());
            update_len_prefixed_str(&mut hasher, &entry.name);
            update_len_prefixed_str(&mut hasher, &entry.canonical_name);
            update_len_prefixed_str(&mut hasher, &entry.relative_path);
            hasher.update(entry.file_size.to_le_bytes());
            hasher.update(entry.footer_sha1);
            hasher.update([u8::from(entry.full_sha1_verified)]);
            hasher.update((entry.bisigns.len() as u64).to_le_bytes());
            for bisign in &entry.bisigns {
                update_len_prefixed_str(&mut hasher, &bisign.file_name);
                update_len_prefixed_str(&mut hasher, &bisign.key_name);
                hasher.update(bisign.key_bit_length.unwrap_or(0).to_le_bytes());
                hasher.update([u8::from(bisign.key_bit_length.is_some())]);
                hasher.update(bisign.version.to_le_bytes());
                for sig_len in bisign.sig_lengths {
                    hasher.update((sig_len as u64).to_le_bytes());
                }
                hasher.update(bisign.bikey_sha256);
                hasher.update(bisign.raw_sha256);
            }
        }
        hasher.finalize().into()
    }

    /// Builds the Channel `0` (`Challenge`) wire payload from client-facing catalog entries.
    pub fn to_challenge_message(&self) -> Result<PboChallengeMessage, PboPayloadError> {
        let entries: Vec<PboChallengeEntry> = self
            .entries
            .iter()
            .filter(|entry| !self.is_entry_server_only(entry))
            .map(|entry| PboChallengeEntry {
                name: entry.name.as_bytes().to_vec(),
                hash: entry.footer_sha1.to_vec(),
            })
            .collect();
        if entries.len() > MAX_PBO_ENTRY_COUNT {
            return Err(PboPayloadError::EntryCountExceeded);
        }
        Ok(PboChallengeMessage { entries })
    }
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
enum ScanParallelism {
    Sequential,
    Auto,
    Parallel,
}

struct PendingPboJob<'a> {
    dir_label: &'a str,
    pbo_name: String,
    pbo_path: PathBuf,
    bisigns: Vec<(String, String, PathBuf)>,
}

fn directory_label(dir: &Path) -> &str {
    dir.file_name()
        .and_then(|s| s.to_str())
        .filter(|s| is_safe_pbo_component(s))
        .unwrap_or("root")
}

fn validate_is_dir(path: &Path, follow_symlinks: bool) -> Result<(), PboScanError> {
    let meta = if follow_symlinks {
        fs::metadata(path)
    } else {
        fs::symlink_metadata(path)
    }
    .map_err(|e| PboScanError::InvalidDirectory(format!("{}: {e}", path.display())))?;
    if !meta.file_type().is_dir() {
        return Err(PboScanError::InvalidDirectory(format!(
            "{} is not a directory",
            path.display()
        )));
    }
    Ok(())
}

fn find_child_dir_ci(
    parent: &Path,
    target_lower: &str,
    follow_symlinks: bool,
) -> Result<Option<PathBuf>, PboScanError> {
    let direct = parent.join(target_lower);
    let direct_meta = if follow_symlinks {
        fs::metadata(&direct)
    } else {
        fs::symlink_metadata(&direct)
    };
    if let Ok(m) = direct_meta
        && m.file_type().is_dir()
    {
        return Ok(Some(direct));
    }

    let mut entries: Vec<_> = fs::read_dir(parent)?.collect::<Result<Vec<_>, _>>()?;
    entries.sort_by_key(|a| a.file_name());
    for entry in entries {
        let name = entry.file_name();
        let Some(name_str) = name.to_str() else {
            continue;
        };
        if !name_str.eq_ignore_ascii_case(target_lower) {
            continue;
        }
        let path = entry.path();
        let meta = if follow_symlinks {
            fs::metadata(&path)?
        } else {
            fs::symlink_metadata(&path)?
        };
        if meta.file_type().is_dir() {
            return Ok(Some(path));
        }
    }
    Ok(None)
}

fn collect_base_server_dirs(
    root: &Path,
    follow_symlinks: bool,
) -> Result<Vec<(String, PathBuf)>, PboScanError> {
    validate_is_dir(root, follow_symlinks)?;
    let mut dirs = Vec::new();
    for sub in ["dta", "addons", "bliss"] {
        if let Some(candidate) = find_child_dir_ci(root, sub, follow_symlinks)? {
            dirs.push((sub.to_owned(), candidate));
        }
    }
    for exp in ["bliss", "sakhal", "nasdara"] {
        if let Some(exp_dir) = find_child_dir_ci(root, exp, follow_symlinks)?
            && let Some(exp_addons) = find_child_dir_ci(&exp_dir, "addons", follow_symlinks)?
        {
            dirs.push((format!("{exp}/addons"), exp_addons));
        }
    }
    if dirs.is_empty() {
        return Err(PboScanError::InvalidDirectory(format!(
            "{} contains none of dta/addons/bliss/sakhal/nasdara",
            root.display()
        )));
    }
    Ok(dirs)
}

fn parse_published_id_from_text(text: &str) -> Option<i64> {
    let cleaned = strip_cpp_comments(text);
    for stmt in cleaned.split(['\n', ';']) {
        let lower = stmt.to_ascii_lowercase();
        let bytes = lower.as_bytes();
        let Some(pos) = lower.find("publishedid") else {
            continue;
        };
        if pos > 0 && (bytes[pos - 1].is_ascii_alphanumeric() || bytes[pos - 1] == b'_') {
            continue;
        }
        let rest = &lower[pos + "publishedid".len()..];
        let Some(after_eq) = rest.trim_start().strip_prefix('=') else {
            continue;
        };
        let digits = after_eq
            .trim_start()
            .split(|c: char| !c.is_ascii_digit())
            .next()
            .unwrap_or("");
        if let Ok(val) = digits.parse::<u64>()
            && val > 0
            && val <= i64::MAX as u64
        {
            return Some(val as i64);
        }
    }
    None
}

fn parse_mod_published_id_opt(mod_dir: &Path, follow_symlinks: bool) -> Option<i64> {
    let Ok(entries) = fs::read_dir(mod_dir) else {
        return None;
    };
    for entry in entries.flatten() {
        let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
            continue;
        };
        if !name.eq_ignore_ascii_case("meta.cpp") {
            continue;
        }
        let path = entry.path();
        let meta = if follow_symlinks {
            fs::metadata(&path)
        } else {
            fs::symlink_metadata(&path)
        };
        if let Ok(m) = meta
            && m.file_type().is_file()
            && m.len() <= 64 * 1024
            && let Ok(text) = fs::read_to_string(&path)
            && let Some(id) = parse_published_id_from_text(&text)
        {
            return Some(id);
        }
    }
    None
}

#[inline]
fn update_len_prefixed_str(hasher: &mut Sha256, value: &str) {
    hasher.update((value.len() as u64).to_le_bytes());
    hasher.update(value.as_bytes());
}

fn collect_directory_jobs<'a>(
    dir_label: &'a str,
    dir_path: &Path,
    config: &PboScanConfig,
    max_entries: usize,
    jobs: &mut Vec<PendingPboJob<'a>>,
) -> Result<bool, PboScanError> {
    let mut dir_entries: Vec<_> = fs::read_dir(dir_path)?.collect::<Result<Vec<_>, _>>()?;
    dir_entries.sort_by_key(|a| a.file_name());

    let mut pbo_files: BTreeMap<String, (String, PathBuf)> = BTreeMap::new();
    let mut bisign_files: BTreeMap<String, Vec<(String, String, PathBuf)>> = BTreeMap::new();

    for entry in dir_entries {
        let path = entry.path();
        let meta = if config.follow_symlinks {
            fs::metadata(&path)?
        } else {
            fs::symlink_metadata(&path)?
        };
        if !meta.file_type().is_file() {
            continue;
        }
        let Some(file_name) = entry.file_name().to_str().map(str::to_owned) else {
            continue;
        };
        if !is_safe_pbo_component(&file_name) {
            return Err(PboScanError::InvalidName(file_name));
        }
        if is_bank_filename(&file_name) {
            let lower = file_name.to_ascii_lowercase();
            if pbo_files.contains_key(&lower) {
                return Err(PboScanError::DuplicatePboName(file_name));
            }
            pbo_files.insert(lower, (file_name, path));
        } else if let Some((pbo_lower, key_suffix)) = split_bisign_filename(&file_name) {
            bisign_files.entry(pbo_lower).or_default().push((
                file_name,
                key_suffix,
                path,
            ));
        }
    }

    for (pbo_lower, (pbo_name, pbo_path)) in pbo_files {
        if jobs.len() >= max_entries {
            return Ok(true);
        }
        let bisigns = bisign_files.remove(&pbo_lower).unwrap_or_default();
        jobs.push(PendingPboJob {
            dir_label,
            pbo_name,
            pbo_path,
            bisigns,
        });
    }
    Ok(false)
}

fn process_single_pbo_job(
    job: &PendingPboJob<'_>,
    config: &PboScanConfig,
    hasher: &mut Sha1,
    io_scratch: &mut Vec<u8>,
    bisign_scratch: &mut Vec<u8>,
) -> Result<PboCatalogEntry, PboScanError> {
    let scanned = read_pbo_footer_and_optionally_verify(
        &job.pbo_name,
        &job.pbo_path,
        config,
        hasher,
        io_scratch,
    )?;

    if job.bisigns.len() > config.max_bisigns_per_pbo {
        return Err(PboScanError::TooManyBisigns {
            name: job.pbo_name.clone(),
            max: config.max_bisigns_per_pbo,
        });
    }

    let mut bisigns = Vec::with_capacity(job.bisigns.len());
    for (bisign_name, key_suffix, bisign_path) in &job.bisigns {
        let parsed = BisignMetadata::from_file_with_scratch(
            bisign_path,
            bisign_name.clone(),
            config.max_bisign_bytes,
            bisign_scratch,
        )
        .map_err(|error| PboScanError::InvalidBisign {
            file_name: bisign_name.clone(),
            error,
        })?;
        if config.require_filename_key_match && !parsed.key_name.eq_ignore_ascii_case(key_suffix) {
            return Err(PboScanError::BisignKeyNameMismatch {
                file_name: bisign_name.clone(),
                expected: key_suffix.clone(),
                actual: parsed.key_name,
            });
        }
        bisigns.push(parsed);
    }
    bisigns.sort_by(|a, b| {
        a.key_name
            .bytes()
            .map(|x| x.to_ascii_lowercase())
            .cmp(b.key_name.bytes().map(|x| x.to_ascii_lowercase()))
            .then_with(|| a.file_name.cmp(&b.file_name))
    });

    let rel_path = format!("{}\\{}", job.dir_label.replace('/', "\\"), job.pbo_name);
    let mut cat_entry = PboCatalogEntry::new(
        job.pbo_name.clone(),
        rel_path,
        scanned.file_size,
        scanned.footer_sha1,
        bisigns,
    )?
    .with_bank_prefix(scanned.bank_prefix)
    .with_hash3(scanned.hash3)
    .with_cfg_patches_addons(scanned.cfg_patches_addons)
    .with_wrp_paths(scanned.wrp_paths);
    cat_entry.full_sha1_verified = scanned.full_sha1_verified;
    Ok(cat_entry)
}

fn process_pbo_job_chunk(
    jobs: &[PendingPboJob<'_>],
    config: &PboScanConfig,
) -> Vec<Result<PboCatalogEntry, PboScanError>> {
    let mut hasher = Sha1::new();
    let mut io_scratch = vec![0u8; PBO_IO_SCRATCH_BYTES];
    let mut bisign_scratch = Vec::with_capacity(1024);
    let mut results = Vec::with_capacity(jobs.len());
    for job in jobs {
        results.push(process_single_pbo_job(
            job,
            config,
            &mut hasher,
            &mut io_scratch,
            &mut bisign_scratch,
        ));
    }
    results
}

fn run_pbo_jobs(
    jobs: &[PendingPboJob<'_>],
    config: &PboScanConfig,
    parallelism: ScanParallelism,
) -> Result<Vec<PboCatalogEntry>, PboScanError> {
    if jobs.is_empty() {
        return Ok(Vec::new());
    }

    let use_parallel = match parallelism {
        ScanParallelism::Sequential => false,
        ScanParallelism::Auto => jobs.len() >= DEFAULT_PARALLEL_SCAN_THRESHOLD,
        ScanParallelism::Parallel => jobs.len() >= 2,
    };

    let worker_count = if use_parallel {
        std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(1)
            .min(jobs.len())
    } else {
        1
    };

    let chunk_results: Vec<Vec<Result<PboCatalogEntry, PboScanError>>> = if worker_count <= 1 {
        vec![process_pbo_job_chunk(jobs, config)]
    } else {
        let chunk_size = jobs.len().div_ceil(worker_count);
        std::thread::scope(|scope| {
            let handles: Vec<_> = jobs
                .chunks(chunk_size)
                .map(|chunk| scope.spawn(move || process_pbo_job_chunk(chunk, config)))
                .collect();
            handles
                .into_iter()
                .map(|handle| {
                    handle.join().unwrap_or_else(|_| {
                        vec![Err(PboScanError::Io(
                            "parallel PBO scan worker panicked".to_owned(),
                        ))]
                    })
                })
                .collect()
        })
    };

    let mut entries = Vec::with_capacity(jobs.len());
    for chunk in chunk_results {
        for res in chunk {
            entries.push(res?);
        }
    }
    Ok(entries)
}

fn split_bisign_filename(file_name: &str) -> Option<(String, String)> {
    const BI_EXT_LEN: usize = ".bisign".len();
    const MARKER_LEN: usize = ".pbo.".len();
    if file_name.len() <= BI_EXT_LEN + MARKER_LEN {
        return None;
    }
    let ext_start = file_name.len() - BI_EXT_LEN;
    if !file_name[ext_start..].eq_ignore_ascii_case(".bisign") {
        return None;
    }
    let without_ext = &file_name[..ext_start];
    let marker_pos = without_ext
        .as_bytes()
        .windows(MARKER_LEN)
        .rposition(|w| w.eq_ignore_ascii_case(b".pbo.") || w.eq_ignore_ascii_case(b".ebo."))?;
    let pbo_end = marker_pos + ".pbo".len();
    let suffix_start = marker_pos + MARKER_LEN;
    let key_suffix = &without_ext[suffix_start..];
    if key_suffix.is_empty() {
        return None;
    }
    let pbo_lower = without_ext[..pbo_end].to_ascii_lowercase();
    Some((pbo_lower, key_suffix.to_owned()))
}
