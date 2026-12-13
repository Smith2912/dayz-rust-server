//! Read-only PBO indexing for the measured DayZ 1.30 package layout.
//! No extraction, compression decoder, signing, or script execution is provided.
use serde::Serialize;
use sha1::{Digest, Sha1};
use std::{
    fmt,
    fs::File,
    io::{BufRead, BufReader, Read, Seek, SeekFrom},
    path::Path,
};

mod fast_hash;
use fast_hash::FxHashSet;
mod package;
pub use package::Package;
mod shared;
pub use shared::{SharedPackageError, SharedPackageErrorKind, SharedPinnedPackage};
pub mod compress;
pub use compress::{
    decompress_lz4_block, decompress_lzo1x, decompress_segmented_payload, decompress_zlib,
};
pub mod rsa;
pub use rsa::{Rsa1PublicKey, compute_bisign_v2_hash2, verify_rsa1_pkcs1_sha1};
pub mod bisign;
pub use bisign::{
    BikeyAllowlist, BikeyMetadata, BisignError, BisignMetadata, MAX_BIKEY_FILE_BYTES,
    MAX_BISIGN_FILE_BYTES,
};
pub mod catalog;
pub use catalog::{
    DEFAULT_MAX_MOD_KEYS, DEFAULT_PARALLEL_SCAN_THRESHOLD, LoadedModKind, LoadedModSummary,
    ModSummary, PBO_SHA1_LEN, PBO_TRAILER_LEN, PboCatalog, PboCatalogEntry, PboScanConfig,
    PboScanError, ServerRootWithModsScan, bohemia_crc32, bohemia_prefix_hash37, cmp_pbo_name,
    decode_sha1_bytes, deterministic_entry_id, encode_sha1_hex, eq_pbo_name,
    extract_pbo_footer_sha1, extract_pbo_footer_sha1_from_bytes,
    extract_pbo_footer_sha1_from_reader, normalize_pbo_name,
};
pub mod wire;
pub use wire::{
    COMPRESSED_DATA_HEADER_LEN, COMPRESSED_END_LEN, COMPRESSED_SEGMENT_HEADER_LEN,
    CompletedSegmentedTransfer, CompressionType, INVALID_TRANSFER_ID, MAGIC_COMPRESSED_DATA,
    MAGIC_COMPRESSED_DATA_END, MAGIC_COMPRESSED_DATA_SEGMENT, MAX_PBO_DECOMPRESSED_LEN,
    MAX_PBO_ENTRY_COUNT, MAX_SEGMENTED_CHANNELS, MAX_SEGMENTED_TRANSFER_COMPRESSED_LEN,
    MAX_SEGMENT_PAYLOAD_LEN, PBO_CHANNEL_CHALLENGE, PBO_CHANNEL_MANIFEST, PBO_CHANNEL_VERDICT,
    PboChallengeEntry, PboChallengeMessage, PboChallengeModsMessage, PboChannelKind,
    PboManifestEntry, PboManifestMessage, PboModHashBucket, PboPayloadError, PboVerdictMessage,
    SegmentedDataError, SegmentedDataReceiver, SegmentedWireMessage, classify_raw_pbo_payload,
    encode_segmented_outbound,
};
pub mod wire_structured;
pub use wire_structured::{
    CompressedDataEndMessage, CompressedDataMessage, CompressedDataSegmentMessage,
    DataSignatureAnswerMessage, DataSignatureAskMessage, EID_COMPRESSED_DATA,
    EID_COMPRESSED_DATA_END, EID_COMPRESSED_DATA_SEGMENT, EID_DATA_SIGNATURE_ANSWER,
    EID_DATA_SIGNATURE_ASK, EID_FILE_SIGNATURE_ANSWER, EID_FILE_SIGNATURE_ASK, EID_HACKED_DATA,
    FileSignatureAnswerMessage, FileSignatureAskMessage, HackedDataMessage, StructuredPboMessage,
    StructuredWireError, decode_varint32, encode_structured_segmented_outbound, encode_varint32,
    zigzag_decode_i32, zigzag_encode_i32,
};
pub mod verify;
pub use verify::{
    AllowedPboSpec, PboMismatchKind, PboMismatchRecord, PboVerdictStatus, PboVerificationEngine,
    PboVerificationOutcome, PboVerificationPolicy, SignatureVerificationLevel,
    map_retail_verdict_word,
};
pub mod session_verifier;
pub use session_verifier::{
    ChallengeFraming, DEFAULT_ASK_TIMEOUT_MS, DEFAULT_CHALLENGE_TIMEOUT_MS, DEFAULT_MAX_KEYS,
    PBO_REJECT_CORRUPTED_DATA, PBO_REJECT_DUPLICATE_ENTRY, PBO_REJECT_GPROJ_MISMATCH,
    PBO_REJECT_HACKED_DATA, PBO_REJECT_HASH_MISMATCH, PBO_REJECT_INVALID_CONTEXT,
    PBO_REJECT_INVALID_SIGNATURE, PBO_REJECT_MISSING_PBO, PBO_REJECT_PROTOCOL_VIOLATION,
    PBO_REJECT_TIMEOUT, PBO_REJECT_UNEXPECTED_PBO, PBO_REJECT_UNTRUSTED_KEY, PboSessionState,
    PboSessionVerdict, PboSessionVerifier, PboSessionVerifierConfig, PboSessionVerifierError,
    PboVerifierStep, SigVerMode, load_server_keys_allowlist, map_outcome_reject_code,
};

const VERS: u32 = 0x5665_7273;
const MAX_ENTRIES: usize = 200_000;
const MAX_STRING: usize = 65_536;
const MAX_HEADER: usize = 64 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Error(pub String);
impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}
impl std::error::Error for Error {}
fn error(message: &str) -> Error {
    Error(message.to_owned())
}

#[derive(Debug, Serialize)]
pub struct Entry {
    pub name: String,
    pub method: u32,
    pub original_size: u32,
    pub reserved: u32,
    pub timestamp: u32,
    pub stored_size: u32,
    pub file_offset: usize,
}

#[derive(Debug, Serialize)]
pub struct Archive {
    pub properties: Vec<(String, String)>,
    pub entries: Vec<Entry>,
    pub payload_end: usize,
    /// True means the measured 21-byte trailer matches SHA-1 over preceding bytes.
    /// This is package integrity only; it does not authenticate a BISIGN signature.
    pub checksum_verified: bool,
}

trait HeaderByteSource {
    fn position(&self) -> usize;
    fn read_cstr(&mut self, max_len: usize) -> Result<String, Error>;
    fn read_u32_le(&mut self) -> Result<u32, Error>;
}

struct Cursor<'a> {
    data: &'a [u8],
    offset: usize,
}

impl HeaderByteSource for Cursor<'_> {
    #[inline]
    fn position(&self) -> usize {
        self.offset
    }

    fn read_cstr(&mut self, max_len: usize) -> Result<String, Error> {
        if self.offset >= MAX_HEADER {
            return Err(error("header exceeds limit"));
        }
        let tail = self
            .data
            .get(self.offset..)
            .ok_or_else(|| error("truncated string"))?;
        let limit = tail.len().min(max_len).min(MAX_HEADER - self.offset);
        let length = tail[..limit]
            .iter()
            .position(|b| *b == 0)
            .ok_or_else(|| error("unterminated or oversized header string"))?;
        let value = std::str::from_utf8(&tail[..length])
            .map_err(|_| error("non-UTF-8 header string unsupported"))?;
        self.offset += length + 1;
        Ok(value.to_owned())
    }

    fn read_u32_le(&mut self) -> Result<u32, Error> {
        let end = self
            .offset
            .checked_add(4)
            .ok_or_else(|| error("header overflow"))?;
        if end > MAX_HEADER {
            return Err(error("header exceeds limit"));
        }
        let bytes = self
            .data
            .get(self.offset..end)
            .ok_or_else(|| error("truncated numeric header"))?;
        self.offset = end;
        Ok(u32::from_le_bytes(
            bytes.try_into().map_err(|_| error("invalid u32"))?,
        ))
    }
}

struct StreamHeaderReader<'a, R: Read> {
    reader: BufReader<&'a mut R>,
    offset: usize,
    str_buf: Vec<u8>,
}

impl<'a, R: Read> StreamHeaderReader<'a, R> {
    fn new(reader: &'a mut R) -> Self {
        Self {
            reader: BufReader::with_capacity(8 * 1024, reader),
            offset: 0,
            str_buf: Vec::with_capacity(128),
        }
    }
}

impl<R: Read> HeaderByteSource for StreamHeaderReader<'_, R> {
    #[inline]
    fn position(&self) -> usize {
        self.offset
    }

    fn read_cstr(&mut self, max_len: usize) -> Result<String, Error> {
        if self.offset >= MAX_HEADER {
            return Err(error("header exceeds limit"));
        }
        self.str_buf.clear();
        let max_read = max_len.min(MAX_HEADER - self.offset);
        loop {
            let avail = self
                .reader
                .fill_buf()
                .map_err(|_| error("truncated string"))?;
            if avail.is_empty() {
                return Err(error("unterminated or oversized header string"));
            }
            let remaining_budget = max_read.saturating_sub(self.str_buf.len());
            let window = &avail[..avail.len().min(remaining_budget)];
            if let Some(nul_pos) = window.iter().position(|&b| b == 0) {
                self.str_buf.extend_from_slice(&window[..nul_pos]);
                let consumed = nul_pos + 1;
                self.reader.consume(consumed);
                self.offset += consumed;
                let value = std::str::from_utf8(&self.str_buf)
                    .map_err(|_| error("non-UTF-8 header string unsupported"))?;
                return Ok(value.to_owned());
            }
            if window.is_empty() {
                return Err(error("unterminated or oversized header string"));
            }
            self.str_buf.extend_from_slice(window);
            let consumed = window.len();
            self.reader.consume(consumed);
            self.offset += consumed;
            if self.str_buf.len() >= max_read {
                return Err(error("unterminated or oversized header string"));
            }
        }
    }

    fn read_u32_le(&mut self) -> Result<u32, Error> {
        let end = self
            .offset
            .checked_add(4)
            .ok_or_else(|| error("header overflow"))?;
        if end > MAX_HEADER {
            return Err(error("header exceeds limit"));
        }
        let mut bytes = [0u8; 4];
        self.reader
            .read_exact(&mut bytes)
            .map_err(|_| error("truncated numeric header"))?;
        self.offset = end;
        Ok(u32::from_le_bytes(bytes))
    }
}

struct ParsedHeader {
    properties: Vec<(String, String)>,
    entries: Vec<Entry>,
    payload_end: usize,
}

fn parse_header_with_source(
    src: &mut impl HeaderByteSource,
    total_len: u64,
) -> Result<ParsedHeader, Error> {
    let mut properties = Vec::new();
    let mut entries = Vec::new();
    let mut seen = FxHashSet::default();
    loop {
        let name = src.read_cstr(MAX_STRING)?;
        let fields = [
            src.read_u32_le()?,
            src.read_u32_le()?,
            src.read_u32_le()?,
            src.read_u32_le()?,
            src.read_u32_le()?,
        ];
        if name.is_empty() {
            if fields[0] == VERS {
                if !entries.is_empty()
                    || !properties.is_empty()
                    || fields[1..].iter().any(|v| *v != 0)
                {
                    return Err(error("unsupported extension header placement or fields"));
                }
                loop {
                    let key = src.read_cstr(MAX_STRING)?;
                    if key.is_empty() {
                        break;
                    }
                    properties.push((key, src.read_cstr(MAX_STRING)?));
                }
                continue;
            }
            if fields.iter().any(|v| *v != 0) {
                return Err(error("invalid directory terminator"));
            }
            break;
        }
        if entries.len() >= MAX_ENTRIES {
            return Err(error("entry count exceeds limit"));
        }
        let identity = normalize_pbo_name(&name);
        if !seen.insert(identity) {
            return Err(error("ambiguous duplicate member name"));
        }
        entries.push(Entry {
            name,
            method: fields[0],
            original_size: fields[1],
            reserved: fields[2],
            timestamp: fields[3],
            stored_size: fields[4],
            file_offset: 0,
        });
    }
    let mut payload_end = src.position();
    for entry in &mut entries {
        entry.file_offset = payload_end;
        let size = usize::try_from(entry.stored_size)
            .map_err(|_| error("payload size overflow"))?;
        payload_end = payload_end
            .checked_add(size)
            .ok_or_else(|| error("payload size overflow"))?;
        if (payload_end as u64) > total_len {
            return Err(error("member extends past archive"));
        }
    }
    Ok(ParsedHeader {
        properties,
        entries,
        payload_end,
    })
}

impl Archive {
    pub fn parse(data: &[u8]) -> Result<Self, Error> {
        let mut cursor = Cursor { data, offset: 0 };
        let ParsedHeader {
            properties,
            entries,
            payload_end,
        } = parse_header_with_source(&mut cursor, data.len() as u64)?;
        let trailer = &data[payload_end..];
        let checksum_verified = match trailer.len() {
            0 => false,
            21 if trailer[0] == 0 => {
                if Sha1::digest(&data[..payload_end]).as_slice() != &trailer[1..] {
                    return Err(error("PBO checksum mismatch"));
                }
                true
            }
            _ => return Err(error("unsupported archive trailer")),
        };
        Ok(Self {
            properties,
            entries,
            payload_end,
            checksum_verified,
        })
    }

    /// Parses only the PBO `'Vers'` (`0x56657273`) extension key/value pairs from the start of
    /// a seekable stream, returning an empty list when no `'Vers'` block is present.
    pub fn parse_vers_properties_from_reader<R: Read + Seek>(
        reader: &mut R,
    ) -> Result<Vec<(String, String)>, Error> {
        reader
            .seek(SeekFrom::Start(0))
            .map_err(|e| Error(format!("seek start failed: {e}")))?;
        let mut src = StreamHeaderReader::new(reader);
        let name = src.read_cstr(MAX_STRING)?;
        let fields = [
            src.read_u32_le()?,
            src.read_u32_le()?,
            src.read_u32_le()?,
            src.read_u32_le()?,
            src.read_u32_le()?,
        ];
        if !name.is_empty() || fields[0] != VERS || fields[1..].iter().any(|&v| v != 0) {
            return Ok(Vec::new());
        }
        let mut properties = Vec::new();
        loop {
            let key = src.read_cstr(MAX_STRING)?;
            if key.is_empty() {
                break;
            }
            if properties.len() >= 128 {
                return Err(error("excessive Vers header property count"));
            }
            properties.push((key, src.read_cstr(MAX_STRING)?));
        }
        Ok(properties)
    }

    /// Parses only the PBO header and entry table from a seekable reader without loading
    /// the payload into memory. Validates all entry offsets/sizes against the stream length.
    pub fn parse_header_from_reader<R: Read + Seek>(reader: &mut R) -> Result<Self, Error> {
        let total_len = reader
            .seek(SeekFrom::End(0))
            .map_err(|e| Error(format!("seek end failed: {e}")))?;
        reader
            .seek(SeekFrom::Start(0))
            .map_err(|e| Error(format!("seek start failed: {e}")))?;
        let mut stream = StreamHeaderReader::new(reader);
        let ParsedHeader {
            properties,
            entries,
            payload_end,
        } = parse_header_with_source(&mut stream, total_len)?;
        Ok(Self {
            properties,
            entries,
            payload_end,
            checksum_verified: false,
        })
    }

    fn find_member_range(&self, name: &str, max_bytes: usize) -> Result<(usize, usize), Error> {
        let entry = self
            .entries
            .iter()
            .find(|e| eq_pbo_name(&e.name, name))
            .ok_or_else(|| error("member not found"))?;
        if entry.method != 0 {
            return Err(error("compressed or unknown member method unsupported"));
        }
        if entry.file_offset > self.payload_end {
            return Err(error("member offset past archive payload"));
        }
        let size = usize::try_from(entry.stored_size)
            .map_err(|_| error("member range overflow"))?;
        if size > max_bytes {
            return Err(error("member exceeds max_bytes limit"));
        }
        let end = entry
            .file_offset
            .checked_add(size)
            .ok_or_else(|| error("member range overflow"))?;
        if end > self.payload_end {
            return Err(error("member extends past archive payload"));
        }
        Ok((entry.file_offset, end))
    }

    /// Return one stored member from the same byte buffer used for parsing.
    /// Callers retain ownership of that buffer; no filesystem path is resolved.
    pub fn stored_member<'a>(&self, data: &'a [u8], name: &str) -> Result<&'a [u8], Error> {
        let (start, end) = self.find_member_range(name, usize::MAX)?;
        data.get(start..end)
            .ok_or_else(|| error("member range unavailable"))
    }

    /// Extracts an uncompressed member's bytes from an in-memory PBO slice up to `max_bytes`.
    pub fn extract_member_bytes(
        &self,
        data: &[u8],
        member_name: &str,
        max_bytes: usize,
    ) -> Result<Vec<u8>, Error> {
        let (start, end) = self.find_member_range(member_name, max_bytes)?;
        let slice = data
            .get(start..end)
            .ok_or_else(|| error("member range unavailable"))?;
        Ok(slice.to_vec())
    }

    /// Extracts an uncompressed member's bytes directly from a seekable PBO reader up to `max_bytes`.
    pub fn extract_member_bytes_from_reader<R: Read + Seek>(
        &self,
        reader: &mut R,
        member_name: &str,
        max_bytes: usize,
    ) -> Result<Vec<u8>, Error> {
        let (start, end) = self.find_member_range(member_name, max_bytes)?;
        let total_len = reader
            .seek(SeekFrom::End(0))
            .map_err(|e| Error(format!("seek end failed: {e}")))?;
        if (self.payload_end as u64) > total_len || (end as u64) > total_len {
            return Err(error("member range unavailable"));
        }
        let len = end - start;
        if len == 0 {
            return Ok(Vec::new());
        }
        reader
            .seek(SeekFrom::Start(start as u64))
            .map_err(|e| Error(format!("seek member failed: {e}")))?;
        let mut out = vec![0u8; len];
        reader
            .read_exact(&mut out)
            .map_err(|_| error("truncated member payload"))?;
        Ok(out)
    }

    /// Extracts an uncompressed member's bytes directly from `path` up to `max_bytes`.
    pub fn extract_member_bytes_from_path(
        &self,
        path: &Path,
        member_name: &str,
        max_bytes: usize,
    ) -> Result<Vec<u8>, Error> {
        let mut file = File::open(path).map_err(|e| Error(format!("open failed: {e}")))?;
        self.extract_member_bytes_from_reader(&mut file, member_name, max_bytes)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture() -> Vec<u8> {
        let mut data = b"test.c\0".to_vec();
        for field in [0u32, 0, 0, 0, 3] {
            data.extend(field.to_le_bytes());
        }
        data.extend([0; 21]);
        data.extend(b"abc");
        let digest = Sha1::digest(&data);
        data.push(0);
        data.extend_from_slice(&digest);
        data
    }
    #[test]
    fn validates_checksum_and_reads_case_insensitive_member() {
        let data = fixture();
        let archive = Archive::parse(&data).unwrap();
        assert!(archive.checksum_verified);
        assert_eq!(archive.stored_member(&data, "TEST.c").unwrap(), b"abc");
    }
    #[test]
    fn rejects_truncated_members_and_corruption() {
        let mut data = fixture();
        let archive = Archive::parse(&data).unwrap();
        let offset = archive.entries[0].file_offset;
        assert!(Archive::parse(&data[..offset + 2]).is_err());
        data[offset] ^= 1;
        assert_eq!(
            Archive::parse(&data).unwrap_err().0,
            "PBO checksum mismatch"
        );
    }
    #[test]
    fn all_proper_prefixes_are_rejected_except_a_complete_unsigned_archive() {
        let data = fixture();
        let unsigned_len = data.len() - 21;
        for length in 0..data.len() {
            assert_eq!(
                Archive::parse(&data[..length]).is_ok(),
                length == unsigned_len,
                "length {length}"
            );
        }
    }
    #[test]
    fn indexes_compression_but_does_not_return_compressed_bytes_as_source() {
        let mut data = fixture();
        data[7..11].copy_from_slice(&0x4370_7273u32.to_le_bytes());
        data.truncate(data.len() - 21);
        let archive = Archive::parse(&data).unwrap();
        assert!(archive.stored_member(&data, "test.c").is_err());
    }
    #[test]
    fn reads_measured_extension_properties() {
        let mut data = vec![0];
        data.extend(VERS.to_le_bytes());
        data.extend([0; 16]);
        data.extend(b"product\0dayz\0prefix\0scripts\0\0");
        let unsigned = fixture();
        data.extend_from_slice(&unsigned[..unsigned.len() - 21]);
        let archive = Archive::parse(&data).unwrap();
        assert_eq!(
            archive.properties[1],
            ("prefix".to_owned(), "scripts".to_owned())
        );
        assert_eq!(archive.stored_member(&data, "test.c").unwrap(), b"abc");
    }
}
