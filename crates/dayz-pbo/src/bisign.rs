//! Pure-Rust parser for Bohemia Interactive `.bisign` and `.bikey` metadata.
//!
//! Only parses header/key/signature structure and computes SHA-256 fingerprints
//! without adding external crypto dependencies or modifying existing crate files.

use crate::rsa::{Rsa1PublicKey, compute_bisign_v2_hash2, verify_rsa1_pkcs1_sha1};
use sha1::Sha1;
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    fmt,
    fs::File,
    io::{self, BufReader, Read, Seek, SeekFrom},
    path::Path,
};

pub const MAX_BISIGN_FILE_BYTES: usize = 64 * 1024;
pub const MAX_BIKEY_FILE_BYTES: usize = 16 * 1024;
pub const MAX_KEY_NAME_LEN: usize = 256;
pub const MAX_KEY_BLOB_LEN: usize = 8 * 1024;
pub const MAX_SIG_COMPONENT_LEN: usize = 4 * 1024;

const RSA1_MAGIC: [u8; 4] = *b"RSA1";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BisignError {
    EmptyInput,
    FileTooLarge { max: usize, actual: usize },
    InvalidKeyName,
    Truncated,
    InvalidKeyBlobLength(usize),
    InvalidSignatureLength(usize),
    UnsupportedVersion(u32),
    TrailingBytes(usize),
    SignatureVerificationFailed,
    Io(String),
}

impl fmt::Display for BisignError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::EmptyInput => f.write_str("bisign/bikey input is empty"),
            Self::FileTooLarge { max, actual } => {
                write!(f, "bisign/bikey exceeds {max} byte limit ({actual} bytes)")
            }
            Self::InvalidKeyName => f.write_str("invalid or unterminated key name"),
            Self::Truncated => f.write_str("truncated bisign/bikey structure"),
            Self::InvalidKeyBlobLength(len) => write!(f, "invalid key blob length {len}"),
            Self::InvalidSignatureLength(len) => write!(f, "invalid signature length {len}"),
            Self::UnsupportedVersion(ver) => write!(f, "unsupported bisign version {ver}"),
            Self::TrailingBytes(rem) => write!(f, "unexpected {rem} trailing bytes"),
            Self::SignatureVerificationFailed => {
                f.write_str("RSA PKCS#1 v1.5 SHA-1 signature verification failed")
            }
            Self::Io(msg) => write!(f, "I/O error: {msg}"),
        }
    }
}

impl std::error::Error for BisignError {}

impl From<io::Error> for BisignError {
    fn from(err: io::Error) -> Self {
        Self::Io(err.to_string())
    }
}

fn read_u32_le(bytes: &[u8], pos: &mut usize) -> Result<u32, BisignError> {
    let end = pos.checked_add(4).ok_or(BisignError::Truncated)?;
    let slice = bytes.get(*pos..end).ok_or(BisignError::Truncated)?;
    *pos = end;
    Ok(u32::from_le_bytes(slice.try_into().unwrap()))
}

fn read_bounded_slice<'a>(
    bytes: &'a [u8],
    pos: &mut usize,
    len: usize,
) -> Result<&'a [u8], BisignError> {
    let end = pos.checked_add(len).ok_or(BisignError::Truncated)?;
    let slice = bytes.get(*pos..end).ok_or(BisignError::Truncated)?;
    *pos = end;
    Ok(slice)
}

struct ParsedKeyHeader<'a> {
    key_name: String,
    key_blob: &'a [u8],
    key_bit_length: Option<u32>,
    next_pos: usize,
}

fn parse_key_header(bytes: &[u8]) -> Result<ParsedKeyHeader<'_>, BisignError> {
    let search_limit = bytes.len().min(MAX_KEY_NAME_LEN + 1);
    let nul_pos = bytes[..search_limit]
        .iter()
        .position(|&b| b == 0)
        .ok_or(BisignError::InvalidKeyName)?;
    if nul_pos == 0 || nul_pos > MAX_KEY_NAME_LEN {
        return Err(BisignError::InvalidKeyName);
    }
    let key_name = std::str::from_utf8(&bytes[..nul_pos])
        .map_err(|_| BisignError::InvalidKeyName)?
        .to_owned();
    if key_name.contains('/') || key_name.contains('\\') || key_name.contains("..") {
        return Err(BisignError::InvalidKeyName);
    }

    let mut pos = nul_pos + 1;
    let key_blob_len = read_u32_le(bytes, &mut pos)? as usize;
    if key_blob_len == 0 || key_blob_len > MAX_KEY_BLOB_LEN {
        return Err(BisignError::InvalidKeyBlobLength(key_blob_len));
    }
    let key_blob = read_bounded_slice(bytes, &mut pos, key_blob_len)?;
    let key_bit_length = parse_rsa1_bit_length(key_blob);
    Ok(ParsedKeyHeader {
        key_name,
        key_blob,
        key_bit_length,
        next_pos: pos,
    })
}

fn parse_rsa1_bit_length(key_blob: &[u8]) -> Option<u32> {
    if key_blob.len() < 20 || key_blob[8..12] != RSA1_MAGIC {
        return None;
    }
    let bit_len = u32::from_le_bytes(key_blob[12..16].try_into().ok()?);
    let modulus_bytes = (bit_len as usize).checked_div(8)?;
    (20 + modulus_bytes == key_blob.len()).then_some(bit_len)
}

pub(crate) fn read_bounded_file_into(
    path: &Path,
    max_bytes: usize,
    out: &mut Vec<u8>,
) -> Result<(), BisignError> {
    let meta = std::fs::symlink_metadata(path)?;
    if !meta.file_type().is_file() {
        return Err(BisignError::Io("not a regular file".to_owned()));
    }
    let len = usize::try_from(meta.len()).map_err(|_| BisignError::FileTooLarge {
        max: max_bytes,
        actual: usize::MAX,
    })?;
    if len == 0 {
        return Err(BisignError::EmptyInput);
    }
    if len > max_bytes {
        return Err(BisignError::FileTooLarge {
            max: max_bytes,
            actual: len,
        });
    }
    out.clear();
    if out.capacity() < len {
        out.reserve(len - out.capacity());
    }
    let file = File::open(path)?;
    BufReader::new(file)
        .take((max_bytes + 1) as u64)
        .read_to_end(out)?;
    if out.is_empty() {
        return Err(BisignError::EmptyInput);
    }
    if out.len() > max_bytes {
        return Err(BisignError::FileTooLarge {
            max: max_bytes,
            actual: out.len(),
        });
    }
    Ok(())
}

fn read_bounded_file(path: &Path, max_bytes: usize) -> Result<Vec<u8>, BisignError> {
    let mut buf = Vec::new();
    read_bounded_file_into(path, max_bytes, &mut buf)?;
    Ok(buf)
}

/// Parsed `.bikey` public key metadata.
#[derive(Clone, PartialEq, Eq)]
pub struct BikeyMetadata {
    pub key_name: String,
    pub key_bit_length: Option<u32>,
    pub raw_sha256: [u8; 32],
    pub raw_len: usize,
    key_blob: Vec<u8>,
    raw_bytes: Vec<u8>,
}

impl fmt::Debug for BikeyMetadata {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("BikeyMetadata")
            .field("key_name", &self.key_name)
            .field("key_bit_length", &self.key_bit_length)
            .field("raw_len", &self.raw_len)
            .field("raw_sha256", &self.raw_sha256)
            .finish()
    }
}

impl BikeyMetadata {
    pub fn parse(bytes: &[u8]) -> Result<Self, BisignError> {
        if bytes.is_empty() {
            return Err(BisignError::EmptyInput);
        }
        if bytes.len() > MAX_BIKEY_FILE_BYTES {
            return Err(BisignError::FileTooLarge {
                max: MAX_BIKEY_FILE_BYTES,
                actual: bytes.len(),
            });
        }
        let ParsedKeyHeader {
            key_name,
            key_blob,
            key_bit_length,
            next_pos: pos,
        } = parse_key_header(bytes)?;
        if pos != bytes.len() {
            return Err(BisignError::TrailingBytes(bytes.len() - pos));
        }
        let raw_sha256: [u8; 32] = Sha256::digest(bytes).into();
        Ok(Self {
            key_name,
            key_bit_length,
            raw_sha256,
            raw_len: bytes.len(),
            key_blob: key_blob.to_vec(),
            raw_bytes: bytes.to_vec(),
        })
    }

    pub fn from_file(path: &Path) -> Result<Self, BisignError> {
        let bytes = read_bounded_file(path, MAX_BIKEY_FILE_BYTES)?;
        Self::parse(&bytes)
    }

    pub fn raw_bytes(&self) -> &[u8] {
        &self.raw_bytes
    }

    pub fn key_blob(&self) -> &[u8] {
        &self.key_blob
    }

    pub fn rsa_public_key(&self) -> Option<Rsa1PublicKey<'_>> {
        Rsa1PublicKey::parse(&self.key_blob)
    }

    pub fn verify_pkcs1_sha1(&self, signature_le: &[u8], sha1: &[u8; 20]) -> bool {
        verify_rsa1_pkcs1_sha1(&self.key_blob, signature_le, sha1)
    }
}

/// Parsed `.bisign` v2/v3 metadata associated with a PBO archive.
#[derive(Clone, PartialEq, Eq)]
pub struct BisignMetadata {
    pub file_name: String,
    pub key_name: String,
    pub key_bit_length: Option<u32>,
    pub version: u32,
    pub sig_lengths: [usize; 3],
    pub bikey_sha256: [u8; 32],
    pub raw_sha256: [u8; 32],
    key_blob_range: (usize, usize),
    sig_ranges: [(usize, usize); 3],
    raw_bytes: Vec<u8>,
}

impl fmt::Debug for BisignMetadata {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("BisignMetadata")
            .field("file_name", &self.file_name)
            .field("key_name", &self.key_name)
            .field("key_bit_length", &self.key_bit_length)
            .field("version", &self.version)
            .field("sig_lengths", &self.sig_lengths)
            .field("bikey_sha256", &self.bikey_sha256)
            .field("raw_sha256", &self.raw_sha256)
            .field("raw_len", &self.raw_bytes.len())
            .finish()
    }
}

impl BisignMetadata {
    pub fn parse(bytes: &[u8]) -> Result<Self, BisignError> {
        Self::parse_with_file_name(String::new(), bytes)
    }

    pub fn parse_with_file_name(
        file_name: impl Into<String>,
        bytes: &[u8],
    ) -> Result<Self, BisignError> {
        if bytes.is_empty() {
            return Err(BisignError::EmptyInput);
        }
        if bytes.len() > MAX_BISIGN_FILE_BYTES {
            return Err(BisignError::FileTooLarge {
                max: MAX_BISIGN_FILE_BYTES,
                actual: bytes.len(),
            });
        }
        let ParsedKeyHeader {
            key_name,
            key_blob,
            key_bit_length,
            next_pos: mut pos,
        } = parse_key_header(bytes)?;
        let bikey_sha256: [u8; 32] = Sha256::digest(&bytes[..pos]).into();
        let key_blob_end = pos;
        let key_blob_start = key_blob_end - key_blob.len();

        let sig1_len = read_u32_le(bytes, &mut pos)? as usize;
        if sig1_len == 0 || sig1_len > MAX_SIG_COMPONENT_LEN {
            return Err(BisignError::InvalidSignatureLength(sig1_len));
        }
        let sig1_start = pos;
        let _sig1 = read_bounded_slice(bytes, &mut pos, sig1_len)?;
        let sig1_end = pos;

        let version = read_u32_le(bytes, &mut pos)?;
        if !matches!(version, 2 | 3) {
            return Err(BisignError::UnsupportedVersion(version));
        }

        let sig2_len = read_u32_le(bytes, &mut pos)? as usize;
        if sig2_len == 0 || sig2_len > MAX_SIG_COMPONENT_LEN {
            return Err(BisignError::InvalidSignatureLength(sig2_len));
        }
        let sig2_start = pos;
        let _sig2 = read_bounded_slice(bytes, &mut pos, sig2_len)?;
        let sig2_end = pos;

        let sig3_len = read_u32_le(bytes, &mut pos)? as usize;
        if sig3_len == 0 || sig3_len > MAX_SIG_COMPONENT_LEN {
            return Err(BisignError::InvalidSignatureLength(sig3_len));
        }
        let sig3_start = pos;
        let _sig3 = read_bounded_slice(bytes, &mut pos, sig3_len)?;
        let sig3_end = pos;

        if pos != bytes.len() {
            return Err(BisignError::TrailingBytes(bytes.len() - pos));
        }

        let raw_sha256: [u8; 32] = Sha256::digest(bytes).into();
        Ok(Self {
            file_name: file_name.into(),
            key_name,
            key_bit_length,
            version,
            sig_lengths: [sig1_len, sig2_len, sig3_len],
            bikey_sha256,
            raw_sha256,
            key_blob_range: (key_blob_start, key_blob_end),
            sig_ranges: [
                (sig1_start, sig1_end),
                (sig2_start, sig2_end),
                (sig3_start, sig3_end),
            ],
            raw_bytes: bytes.to_vec(),
        })
    }

    pub fn from_file(path: &Path) -> Result<Self, BisignError> {
        let mut scratch = Vec::new();
        let file_name = path
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or_default()
            .to_owned();
        Self::from_file_with_scratch(path, file_name, MAX_BISIGN_FILE_BYTES, &mut scratch)
    }

    pub(crate) fn from_file_with_scratch(
        path: &Path,
        file_name: impl Into<String>,
        max_bytes: usize,
        scratch: &mut Vec<u8>,
    ) -> Result<Self, BisignError> {
        read_bounded_file_into(path, max_bytes, scratch)?;
        Self::parse_with_file_name(file_name, scratch)
    }

    pub fn raw_bytes(&self) -> &[u8] {
        &self.raw_bytes
    }

    pub fn raw_len(&self) -> usize {
        self.raw_bytes.len()
    }

    pub fn key_blob(&self) -> &[u8] {
        &self.raw_bytes[self.key_blob_range.0..self.key_blob_range.1]
    }

    pub fn sig1(&self) -> &[u8] {
        &self.raw_bytes[self.sig_ranges[0].0..self.sig_ranges[0].1]
    }

    pub fn sig2(&self) -> &[u8] {
        &self.raw_bytes[self.sig_ranges[1].0..self.sig_ranges[1].1]
    }

    pub fn sig3(&self) -> &[u8] {
        &self.raw_bytes[self.sig_ranges[2].0..self.sig_ranges[2].1]
    }

    /// Selects the `.bisign` RSA signature slice matching `SRV 0x140B1B230`.
    pub fn signature_for_level(&self, level: u32) -> &[u8] {
        if self.version == 1 {
            self.sig1()
        } else if level <= 1 {
            self.sig2()
        } else {
            self.sig3()
        }
    }

    pub fn matches_bikey(&self, bikey: &BikeyMetadata) -> bool {
        self.bikey_sha256 == bikey.raw_sha256
    }

    /// Verifies `sig1` against the 20-byte PBO SHA-1 footer using `bikey`.
    pub fn verify_footer_sha1_with_bikey(
        &self,
        bikey: &BikeyMetadata,
        footer_sha1: &[u8; 20],
    ) -> bool {
        self.matches_bikey(bikey) && bikey.verify_pkcs1_sha1(self.sig1(), footer_sha1)
    }

    /// Verifies the level-selected signature against `sha1` using `bikey`.
    pub fn verify_sha1_with_bikey(
        &self,
        bikey: &BikeyMetadata,
        sha1: &[u8; 20],
        level: u32,
    ) -> bool {
        self.matches_bikey(bikey)
            && bikey.verify_pkcs1_sha1(self.signature_for_level(level), sha1)
    }

    /// Streaming full-PBO SHA-1 + `RSA1` (`sig1` + `sig2`) verification against `bikey`.
    pub fn verify_pbo_reader<R: Read + Seek>(
        &self,
        bikey: &BikeyMetadata,
        reader: &mut R,
    ) -> Result<(), BisignError> {
        if !self.matches_bikey(bikey) {
            return Err(BisignError::SignatureVerificationFailed);
        }
        let file_len = reader.seek(SeekFrom::End(0))?;
        if file_len < crate::catalog::PBO_TRAILER_LEN as u64 {
            return Err(BisignError::Truncated);
        }
        reader.seek(SeekFrom::End(-(crate::catalog::PBO_TRAILER_LEN as i64)))?;
        let mut trailer = [0u8; crate::catalog::PBO_TRAILER_LEN];
        reader.read_exact(&mut trailer)?;
        if trailer[0] != 0x00 {
            return Err(BisignError::SignatureVerificationFailed);
        }
        let footer_sha1: [u8; 20] = trailer[1..].try_into().unwrap();

        reader.seek(SeekFrom::Start(0))?;
        let mut hasher = Sha1::new();
        let mut scratch = [0u8; 64 * 1024];
        let mut remaining = file_len - crate::catalog::PBO_TRAILER_LEN as u64;
        while remaining > 0 {
            let to_read = (remaining as usize).min(scratch.len());
            reader.read_exact(&mut scratch[..to_read])?;
            Digest::update(&mut hasher, &scratch[..to_read]);
            remaining -= to_read as u64;
        }
        let computed_footer: [u8; 20] = hasher.finalize().into();
        if computed_footer != footer_sha1 {
            return Err(BisignError::SignatureVerificationFailed);
        }

        if !self.verify_footer_sha1_with_bikey(bikey, &footer_sha1) {
            return Err(BisignError::SignatureVerificationFailed);
        }

        let archive = crate::Archive::parse_header_from_reader(reader)
            .map_err(|_| BisignError::SignatureVerificationFailed)?;
        let hash2 = compute_bisign_v2_hash2(&archive, &footer_sha1);
        if !bikey.verify_pkcs1_sha1(self.sig2(), &hash2) {
            return Err(BisignError::SignatureVerificationFailed);
        }

        Ok(())
    }
}

/// Deterministic allowlist of trusted `.bikey` public keys keyed by `raw_sha256`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BikeyAllowlist {
    keys: BTreeMap<[u8; 32], BikeyMetadata>,
}

impl BikeyAllowlist {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn insert(&mut self, bikey: BikeyMetadata) -> bool {
        self.keys.insert(bikey.raw_sha256, bikey).is_none()
    }

    /// Scans `dir` for `.bikey` files and merges them into this allowlist up to `max_keys` total.
    /// Returns the number of `.bikey` files discovered and parsed from `dir`.
    pub fn merge_from_directory(&mut self, dir: &Path, max_keys: usize) -> Result<usize, BisignError> {
        let mut entries: Vec<_> = std::fs::read_dir(dir)?
            .collect::<Result<Vec<_>, _>>()?;
        entries.sort_by_key(|a| a.file_name());

        let mut scratch = Vec::with_capacity(512);
        let mut parsed_count = 0usize;
        for entry in entries {
            let file_type = entry.file_type()?;
            if !file_type.is_file() {
                continue;
            }
            let file_name = entry.file_name();
            let Some(name_str) = file_name.to_str() else {
                continue;
            };
            if name_str.len() < 6 || !name_str[name_str.len() - 6..].eq_ignore_ascii_case(".bikey") {
                continue;
            }
            read_bounded_file_into(&entry.path(), MAX_BIKEY_FILE_BYTES, &mut scratch)?;
            let meta = BikeyMetadata::parse(&scratch)?;
            if !self.contains_sha256(&meta.raw_sha256) && self.len() >= max_keys {
                return Err(BisignError::Io(format!(
                    "bikey count exceeds max_keys ({max_keys})"
                )));
            }
            self.insert(meta);
            parsed_count += 1;
        }
        Ok(parsed_count)
    }

    pub fn scan_directory(dir: &Path, max_keys: usize) -> Result<Self, BisignError> {
        let mut list = Self::new();
        list.merge_from_directory(dir, max_keys)?;
        Ok(list)
    }

    pub fn contains_sha256(&self, bikey_sha256: &[u8; 32]) -> bool {
        self.keys.contains_key(bikey_sha256)
    }

    pub fn get_by_sha256(&self, bikey_sha256: &[u8; 32]) -> Option<&BikeyMetadata> {
        self.keys.get(bikey_sha256)
    }

    pub fn contains_bisign(&self, bisign: &BisignMetadata) -> bool {
        self.keys.contains_key(&bisign.bikey_sha256)
    }

    pub fn get_by_name(&self, key_name: &str) -> Option<&BikeyMetadata> {
        self.keys
            .values()
            .find(|k| k.key_name.eq_ignore_ascii_case(key_name))
    }

    pub fn len(&self) -> usize {
        self.keys.len()
    }

    pub fn is_empty(&self) -> bool {
        self.keys.is_empty()
    }

    pub fn iter(&self) -> impl Iterator<Item = &BikeyMetadata> {
        self.keys.values()
    }
}
