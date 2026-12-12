//! Structured `.423` Enfusion wire codecs (`eid = 74, 75, 76, 77, 78, 79, 87, 88`)
//! aligned with `SPEC_STAGE4.md` §1.4 & §4.
//!
//! All eight messages bind `[vt+0x58] = [vt+0x70] = 0x14015C870` (`ret 0`), so no
//! optional-field presence bitmask is written on the wire after `WriteVarint32(eid)`.

use crate::wire::{
    CompressionType, INVALID_TRANSFER_ID, MAX_PBO_DECOMPRESSED_LEN, MAX_SEGMENTED_CHANNELS,
    MAX_SEGMENTED_TRANSFER_COMPRESSED_LEN, MAX_SEGMENT_PAYLOAD_LEN, SegmentedDataError,
    SegmentedWireMessage,
};
use std::fmt;

pub const EID_COMPRESSED_DATA_SEGMENT: u32 = 74;
pub const EID_COMPRESSED_DATA_END: u32 = 75;
pub const EID_COMPRESSED_DATA: u32 = 76;
pub const EID_DATA_SIGNATURE_ASK: u32 = 77;
pub const EID_DATA_SIGNATURE_ANSWER: u32 = 78;
pub const EID_HACKED_DATA: u32 = 79;
pub const EID_FILE_SIGNATURE_ASK: u32 = 87;
pub const EID_FILE_SIGNATURE_ANSWER: u32 = 88;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StructuredWireError {
    Truncated,
    VarintOverflow,
    InteriorNul,
    InvalidUtf8,
    PayloadTooLarge,
    UnsupportedEid(u32),
    UnexpectedEid { expected: u32, actual: u32 },
    TrailingBytes(usize),
}

impl fmt::Display for StructuredWireError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Truncated => f.write_str("truncated structured Enfusion wire message"),
            Self::VarintOverflow => f.write_str("ULEB128 varint exceeds 32-bit bound"),
            Self::InteriorNul => f.write_str("NMT[5] string contains interior NUL byte"),
            Self::InvalidUtf8 => f.write_str("NMT[5] string is not valid UTF-8"),
            Self::PayloadTooLarge => f.write_str("structured wire message exceeds 8 MiB bound"),
            Self::UnsupportedEid(eid) => write!(f, "unsupported structured PBO eid {eid}"),
            Self::UnexpectedEid { expected, actual } => {
                write!(f, "expected eid {expected}, got {actual}")
            }
            Self::TrailingBytes(n) => write!(f, "unexpected {n} trailing bytes"),
        }
    }
}

impl std::error::Error for StructuredWireError {}

/// Standard unsigned 32-bit LEB128 (`WriteVarint32` at `0x14085D670`).
pub fn encode_varint32(mut value: u32, out: &mut Vec<u8>) {
    loop {
        let mut byte = (value & 0x7F) as u8;
        value >>= 7;
        if value != 0 {
            byte |= 0x80;
        }
        out.push(byte);
        if value == 0 {
            break;
        }
    }
}

/// Decodes a canonical or bounded unsigned 32-bit LEB128 varint (`<= 5` bytes).
pub fn decode_varint32(bytes: &[u8], pos: &mut usize) -> Result<u32, StructuredWireError> {
    let mut result: u32 = 0;
    let mut shift: u32 = 0;
    for _ in 0..5 {
        let byte = *bytes.get(*pos).ok_or(StructuredWireError::Truncated)?;
        *pos += 1;
        let low = u32::from(byte & 0x7F);
        if shift == 28 && low > 0x0F {
            return Err(StructuredWireError::VarintOverflow);
        }
        result |= low << shift;
        if byte & 0x80 == 0 {
            return Ok(result);
        }
        shift += 7;
    }
    Err(StructuredWireError::VarintOverflow)
}

/// DayZ `NMT[2], comp=2` ZigZag encoding: `(v << 1) ^ (v >> 31)`.
#[inline]
pub const fn zigzag_encode_i32(value: i32) -> u32 {
    ((value << 1) ^ (value >> 31)) as u32
}

/// DayZ `NMT[2], comp=2` ZigZag decoding.
#[inline]
pub const fn zigzag_decode_i32(value: u32) -> i32 {
    ((value >> 1) as i32) ^ (-((value & 1) as i32))
}

fn encode_nmt5_cstring(s: &str, out: &mut Vec<u8>) -> Result<(), StructuredWireError> {
    if s.as_bytes().contains(&0) {
        return Err(StructuredWireError::InteriorNul);
    }
    if out
        .len()
        .checked_add(s.len())
        .and_then(|n| n.checked_add(1))
        .is_none_or(|total| total > MAX_PBO_DECOMPRESSED_LEN)
    {
        return Err(StructuredWireError::PayloadTooLarge);
    }
    out.extend_from_slice(s.as_bytes());
    out.push(0);
    Ok(())
}

fn decode_nmt5_cstring(bytes: &[u8], pos: &mut usize) -> Result<String, StructuredWireError> {
    let tail = bytes.get(*pos..).ok_or(StructuredWireError::Truncated)?;
    let nul_offset = tail
        .iter()
        .position(|&b| b == 0)
        .ok_or(StructuredWireError::Truncated)?;
    if *pos + nul_offset + 1 > MAX_PBO_DECOMPRESSED_LEN {
        return Err(StructuredWireError::PayloadTooLarge);
    }
    let s = std::str::from_utf8(&tail[..nul_offset])
        .map_err(|_| StructuredWireError::InvalidUtf8)?
        .to_owned();
    *pos += nul_offset + 1;
    Ok(s)
}

fn encode_nmt7_bytes(data: &[u8], out: &mut Vec<u8>) -> Result<(), StructuredWireError> {
    let len = u32::try_from(data.len()).map_err(|_| StructuredWireError::PayloadTooLarge)?;
    if data.len() > MAX_PBO_DECOMPRESSED_LEN {
        return Err(StructuredWireError::PayloadTooLarge);
    }
    encode_varint32(len, out);
    if out
        .len()
        .checked_add(data.len())
        .is_none_or(|total| total > MAX_PBO_DECOMPRESSED_LEN)
    {
        return Err(StructuredWireError::PayloadTooLarge);
    }
    out.extend_from_slice(data);
    Ok(())
}

fn decode_nmt7_bytes(bytes: &[u8], pos: &mut usize) -> Result<Vec<u8>, StructuredWireError> {
    let len = decode_varint32(bytes, pos)? as usize;
    if len > MAX_PBO_DECOMPRESSED_LEN {
        return Err(StructuredWireError::PayloadTooLarge);
    }
    let end = pos
        .checked_add(len)
        .ok_or(StructuredWireError::PayloadTooLarge)?;
    let slice = bytes
        .get(*pos..end)
        .ok_or(StructuredWireError::Truncated)?;
    *pos = end;
    Ok(slice.to_vec())
}

fn decode_exact_eid(
    bytes: &[u8],
    expected: u32,
) -> Result<usize, StructuredWireError> {
    if bytes.len() > MAX_PBO_DECOMPRESSED_LEN {
        return Err(StructuredWireError::PayloadTooLarge);
    }
    let mut pos = 0usize;
    let actual = decode_varint32(bytes, &mut pos)?;
    if actual != expected {
        return Err(StructuredWireError::UnexpectedEid { expected, actual });
    }
    Ok(pos)
}

fn ensure_eof(bytes: &[u8], pos: usize) -> Result<(), StructuredWireError> {
    if pos != bytes.len() {
        return Err(StructuredWireError::TrailingBytes(bytes.len() - pos));
    }
    Ok(())
}

/// `eid = 74`: `NetworkMessageCompressedDataSegment`
/// (`ID(2,1), type(2,1), data(7,0), offset(2,1), totSize(2,1)`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompressedDataSegmentMessage {
    pub id: u32,
    pub channel_type: u32,
    pub data: Vec<u8>,
    pub offset: u32,
    pub tot_size: u32,
}

impl CompressedDataSegmentMessage {
    pub fn encode(&self) -> Result<Vec<u8>, StructuredWireError> {
        let mut out = Vec::with_capacity(20 + self.data.len());
        encode_varint32(EID_COMPRESSED_DATA_SEGMENT, &mut out);
        self.encode_fields(&mut out)?;
        Ok(out)
    }

    pub fn encode_fields(&self, out: &mut Vec<u8>) -> Result<(), StructuredWireError> {
        encode_varint32(self.id, out);
        encode_varint32(self.channel_type, out);
        encode_nmt7_bytes(&self.data, out)?;
        encode_varint32(self.offset, out);
        encode_varint32(self.tot_size, out);
        Ok(())
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, StructuredWireError> {
        let pos = decode_exact_eid(bytes, EID_COMPRESSED_DATA_SEGMENT)?;
        Self::decode_fields(&bytes[pos..])
    }

    pub fn decode_fields(bytes: &[u8]) -> Result<Self, StructuredWireError> {
        let mut pos = 0usize;
        let id = decode_varint32(bytes, &mut pos)?;
        let channel_type = decode_varint32(bytes, &mut pos)?;
        let data = decode_nmt7_bytes(bytes, &mut pos)?;
        let offset = decode_varint32(bytes, &mut pos)?;
        let tot_size = decode_varint32(bytes, &mut pos)?;
        ensure_eof(bytes, pos)?;
        Ok(Self {
            id,
            channel_type,
            data,
            offset,
            tot_size,
        })
    }
}

/// `eid = 75`: `NetworkMessageCompressedDataEnd`
/// (`ID(2,1), type(2,1), count(2,1), totSize(2,1), dataSizeDecompressed(2,1), compression(2,2)`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CompressedDataEndMessage {
    pub id: u32,
    pub channel_type: u32,
    pub count: u32,
    pub tot_size: u32,
    pub data_size_decompressed: u32,
    pub compression: i32,
}

impl CompressedDataEndMessage {
    pub fn encode(&self) -> Result<Vec<u8>, StructuredWireError> {
        let mut out = Vec::with_capacity(24);
        encode_varint32(EID_COMPRESSED_DATA_END, &mut out);
        self.encode_fields(&mut out)?;
        Ok(out)
    }

    pub fn encode_fields(&self, out: &mut Vec<u8>) -> Result<(), StructuredWireError> {
        encode_varint32(self.id, out);
        encode_varint32(self.channel_type, out);
        encode_varint32(self.count, out);
        encode_varint32(self.tot_size, out);
        encode_varint32(self.data_size_decompressed, out);
        encode_varint32(zigzag_encode_i32(self.compression), out);
        Ok(())
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, StructuredWireError> {
        let pos = decode_exact_eid(bytes, EID_COMPRESSED_DATA_END)?;
        Self::decode_fields(&bytes[pos..])
    }

    pub fn decode_fields(bytes: &[u8]) -> Result<Self, StructuredWireError> {
        let mut pos = 0usize;
        let id = decode_varint32(bytes, &mut pos)?;
        let channel_type = decode_varint32(bytes, &mut pos)?;
        let count = decode_varint32(bytes, &mut pos)?;
        let tot_size = decode_varint32(bytes, &mut pos)?;
        let data_size_decompressed = decode_varint32(bytes, &mut pos)?;
        let compression = zigzag_decode_i32(decode_varint32(bytes, &mut pos)?);
        ensure_eof(bytes, pos)?;
        Ok(Self {
            id,
            channel_type,
            count,
            tot_size,
            data_size_decompressed,
            compression,
        })
    }
}

/// `eid = 76`: `NetworkMessageCompressedData`
/// (`ID(2,1), type(2,1), count(2,1), data(7,0), dataSizeDecompressed(2,1), compression(2,2)`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompressedDataMessage {
    pub id: u32,
    pub channel_type: u32,
    pub count: u32,
    pub data: Vec<u8>,
    pub data_size_decompressed: u32,
    pub compression: i32,
}

impl CompressedDataMessage {
    pub fn encode(&self) -> Result<Vec<u8>, StructuredWireError> {
        let mut out = Vec::with_capacity(24 + self.data.len());
        encode_varint32(EID_COMPRESSED_DATA, &mut out);
        self.encode_fields(&mut out)?;
        Ok(out)
    }

    pub fn encode_fields(&self, out: &mut Vec<u8>) -> Result<(), StructuredWireError> {
        encode_varint32(self.id, out);
        encode_varint32(self.channel_type, out);
        encode_varint32(self.count, out);
        encode_nmt7_bytes(&self.data, out)?;
        encode_varint32(self.data_size_decompressed, out);
        encode_varint32(zigzag_encode_i32(self.compression), out);
        Ok(())
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, StructuredWireError> {
        let pos = decode_exact_eid(bytes, EID_COMPRESSED_DATA)?;
        Self::decode_fields(&bytes[pos..])
    }

    pub fn decode_fields(bytes: &[u8]) -> Result<Self, StructuredWireError> {
        let mut pos = 0usize;
        let id = decode_varint32(bytes, &mut pos)?;
        let channel_type = decode_varint32(bytes, &mut pos)?;
        let count = decode_varint32(bytes, &mut pos)?;
        let data = decode_nmt7_bytes(bytes, &mut pos)?;
        let data_size_decompressed = decode_varint32(bytes, &mut pos)?;
        let compression = zigzag_decode_i32(decode_varint32(bytes, &mut pos)?);
        ensure_eof(bytes, pos)?;
        Ok(Self {
            id,
            channel_type,
            count,
            data,
            data_size_decompressed,
            compression,
        })
    }
}

/// `eid = 77`: `NetworkMessageDataSignatureAsk` (`index(2,2), level(2,1)`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DataSignatureAskMessage {
    pub index: i32,
    pub level: u32,
}

impl DataSignatureAskMessage {
    pub fn encode(&self) -> Result<Vec<u8>, StructuredWireError> {
        let mut out = Vec::with_capacity(12);
        encode_varint32(EID_DATA_SIGNATURE_ASK, &mut out);
        self.encode_fields(&mut out)?;
        Ok(out)
    }

    pub fn encode_fields(&self, out: &mut Vec<u8>) -> Result<(), StructuredWireError> {
        encode_varint32(zigzag_encode_i32(self.index), out);
        encode_varint32(self.level, out);
        Ok(())
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, StructuredWireError> {
        let pos = decode_exact_eid(bytes, EID_DATA_SIGNATURE_ASK)?;
        Self::decode_fields(&bytes[pos..])
    }

    pub fn decode_fields(bytes: &[u8]) -> Result<Self, StructuredWireError> {
        let mut pos = 0usize;
        let index = zigzag_decode_i32(decode_varint32(bytes, &mut pos)?);
        let level = decode_varint32(bytes, &mut pos)?;
        ensure_eof(bytes, pos)?;
        Ok(Self { index, level })
    }
}

/// `eid = 78`: `NetworkMessageDataSignatureAnswer`
/// (`index(2,2), filename(5,0), keyName(5,0), keyContent(7,0), signature(7,0), hash(7,0), version(2,1), level(2,1)`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DataSignatureAnswerMessage {
    pub index: i32,
    pub filename: String,
    pub key_name: String,
    pub key_content: Vec<u8>,
    pub signature: Vec<u8>,
    pub hash: Vec<u8>,
    pub version: u32,
    pub level: u32,
}

impl DataSignatureAnswerMessage {
    pub fn encode(&self) -> Result<Vec<u8>, StructuredWireError> {
        let mut out = Vec::with_capacity(
            32 + self.filename.len()
                + self.key_name.len()
                + self.key_content.len()
                + self.signature.len()
                + self.hash.len(),
        );
        encode_varint32(EID_DATA_SIGNATURE_ANSWER, &mut out);
        self.encode_fields(&mut out)?;
        Ok(out)
    }

    pub fn encode_fields(&self, out: &mut Vec<u8>) -> Result<(), StructuredWireError> {
        encode_varint32(zigzag_encode_i32(self.index), out);
        encode_nmt5_cstring(&self.filename, out)?;
        encode_nmt5_cstring(&self.key_name, out)?;
        encode_nmt7_bytes(&self.key_content, out)?;
        encode_nmt7_bytes(&self.signature, out)?;
        encode_nmt7_bytes(&self.hash, out)?;
        encode_varint32(self.version, out);
        encode_varint32(self.level, out);
        Ok(())
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, StructuredWireError> {
        let pos = decode_exact_eid(bytes, EID_DATA_SIGNATURE_ANSWER)?;
        Self::decode_fields(&bytes[pos..])
    }

    pub fn decode_fields(bytes: &[u8]) -> Result<Self, StructuredWireError> {
        let mut pos = 0usize;
        let index = zigzag_decode_i32(decode_varint32(bytes, &mut pos)?);
        let filename = decode_nmt5_cstring(bytes, &mut pos)?;
        let key_name = decode_nmt5_cstring(bytes, &mut pos)?;
        let key_content = decode_nmt7_bytes(bytes, &mut pos)?;
        let signature = decode_nmt7_bytes(bytes, &mut pos)?;
        let hash = decode_nmt7_bytes(bytes, &mut pos)?;
        let version = decode_varint32(bytes, &mut pos)?;
        let level = decode_varint32(bytes, &mut pos)?;
        ensure_eof(bytes, pos)?;
        Ok(Self {
            index,
            filename,
            key_name,
            key_content,
            signature,
            hash,
            version,
            level,
        })
    }
}

/// `eid = 79`: `NetworkMessageHackedData` (`type(2,1), filename(5,0)`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HackedDataMessage {
    pub hack_type: u32,
    pub filename: String,
}

impl HackedDataMessage {
    pub fn encode(&self) -> Result<Vec<u8>, StructuredWireError> {
        let mut out = Vec::with_capacity(8 + self.filename.len());
        encode_varint32(EID_HACKED_DATA, &mut out);
        self.encode_fields(&mut out)?;
        Ok(out)
    }

    pub fn encode_fields(&self, out: &mut Vec<u8>) -> Result<(), StructuredWireError> {
        encode_varint32(self.hack_type, out);
        encode_nmt5_cstring(&self.filename, out)?;
        Ok(())
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, StructuredWireError> {
        let pos = decode_exact_eid(bytes, EID_HACKED_DATA)?;
        Self::decode_fields(&bytes[pos..])
    }

    pub fn decode_fields(bytes: &[u8]) -> Result<Self, StructuredWireError> {
        let mut pos = 0usize;
        let hack_type = decode_varint32(bytes, &mut pos)?;
        let filename = decode_nmt5_cstring(bytes, &mut pos)?;
        ensure_eof(bytes, pos)?;
        Ok(Self {
            hack_type,
            filename,
        })
    }
}

/// `eid = 87`: `NetworkMessageFileSignatureAsk` (`file(5,0), level(2,1)`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileSignatureAskMessage {
    pub file: String,
    pub level: u32,
}

impl FileSignatureAskMessage {
    pub fn encode(&self) -> Result<Vec<u8>, StructuredWireError> {
        let mut out = Vec::with_capacity(8 + self.file.len());
        encode_varint32(EID_FILE_SIGNATURE_ASK, &mut out);
        self.encode_fields(&mut out)?;
        Ok(out)
    }

    pub fn encode_fields(&self, out: &mut Vec<u8>) -> Result<(), StructuredWireError> {
        encode_nmt5_cstring(&self.file, out)?;
        encode_varint32(self.level, out);
        Ok(())
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, StructuredWireError> {
        let pos = decode_exact_eid(bytes, EID_FILE_SIGNATURE_ASK)?;
        Self::decode_fields(&bytes[pos..])
    }

    pub fn decode_fields(bytes: &[u8]) -> Result<Self, StructuredWireError> {
        let mut pos = 0usize;
        let file = decode_nmt5_cstring(bytes, &mut pos)?;
        let level = decode_varint32(bytes, &mut pos)?;
        ensure_eof(bytes, pos)?;
        Ok(Self { file, level })
    }
}

/// `eid = 88`: `NetworkMessageFileSignatureAnswer`
/// (`fileName(5,0), keyName(5,0), keyContent(7,0), signature(7,0), dataToHash(7,0), version(2,1), level(2,1), index(2,2)`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileSignatureAnswerMessage {
    pub file_name: String,
    pub key_name: String,
    pub key_content: Vec<u8>,
    pub signature: Vec<u8>,
    pub data_to_hash: Vec<u8>,
    pub version: u32,
    pub level: u32,
    pub index: i32,
}

impl FileSignatureAnswerMessage {
    pub fn encode(&self) -> Result<Vec<u8>, StructuredWireError> {
        let mut out = Vec::with_capacity(
            32 + self.file_name.len()
                + self.key_name.len()
                + self.key_content.len()
                + self.signature.len()
                + self.data_to_hash.len(),
        );
        encode_varint32(EID_FILE_SIGNATURE_ANSWER, &mut out);
        self.encode_fields(&mut out)?;
        Ok(out)
    }

    pub fn encode_fields(&self, out: &mut Vec<u8>) -> Result<(), StructuredWireError> {
        encode_nmt5_cstring(&self.file_name, out)?;
        encode_nmt5_cstring(&self.key_name, out)?;
        encode_nmt7_bytes(&self.key_content, out)?;
        encode_nmt7_bytes(&self.signature, out)?;
        encode_nmt7_bytes(&self.data_to_hash, out)?;
        encode_varint32(self.version, out);
        encode_varint32(self.level, out);
        encode_varint32(zigzag_encode_i32(self.index), out);
        Ok(())
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, StructuredWireError> {
        let pos = decode_exact_eid(bytes, EID_FILE_SIGNATURE_ANSWER)?;
        Self::decode_fields(&bytes[pos..])
    }

    pub fn decode_fields(bytes: &[u8]) -> Result<Self, StructuredWireError> {
        let mut pos = 0usize;
        let file_name = decode_nmt5_cstring(bytes, &mut pos)?;
        let key_name = decode_nmt5_cstring(bytes, &mut pos)?;
        let key_content = decode_nmt7_bytes(bytes, &mut pos)?;
        let signature = decode_nmt7_bytes(bytes, &mut pos)?;
        let data_to_hash = decode_nmt7_bytes(bytes, &mut pos)?;
        let version = decode_varint32(bytes, &mut pos)?;
        let level = decode_varint32(bytes, &mut pos)?;
        let index = zigzag_decode_i32(decode_varint32(bytes, &mut pos)?);
        ensure_eof(bytes, pos)?;
        Ok(Self {
            file_name,
            key_name,
            key_content,
            signature,
            data_to_hash,
            version,
            level,
            index,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StructuredPboMessage {
    CompressedDataSegment(CompressedDataSegmentMessage),
    CompressedDataEnd(CompressedDataEndMessage),
    CompressedData(CompressedDataMessage),
    DataSignatureAsk(DataSignatureAskMessage),
    DataSignatureAnswer(DataSignatureAnswerMessage),
    HackedData(HackedDataMessage),
    FileSignatureAsk(FileSignatureAskMessage),
    FileSignatureAnswer(FileSignatureAnswerMessage),
}

impl StructuredPboMessage {
    pub fn eid(&self) -> u32 {
        match self {
            Self::CompressedDataSegment(_) => EID_COMPRESSED_DATA_SEGMENT,
            Self::CompressedDataEnd(_) => EID_COMPRESSED_DATA_END,
            Self::CompressedData(_) => EID_COMPRESSED_DATA,
            Self::DataSignatureAsk(_) => EID_DATA_SIGNATURE_ASK,
            Self::DataSignatureAnswer(_) => EID_DATA_SIGNATURE_ANSWER,
            Self::HackedData(_) => EID_HACKED_DATA,
            Self::FileSignatureAsk(_) => EID_FILE_SIGNATURE_ASK,
            Self::FileSignatureAnswer(_) => EID_FILE_SIGNATURE_ANSWER,
        }
    }

    pub fn encode(&self) -> Result<Vec<u8>, StructuredWireError> {
        match self {
            Self::CompressedDataSegment(m) => m.encode(),
            Self::CompressedDataEnd(m) => m.encode(),
            Self::CompressedData(m) => m.encode(),
            Self::DataSignatureAsk(m) => m.encode(),
            Self::DataSignatureAnswer(m) => m.encode(),
            Self::HackedData(m) => m.encode(),
            Self::FileSignatureAsk(m) => m.encode(),
            Self::FileSignatureAnswer(m) => m.encode(),
        }
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, StructuredWireError> {
        if bytes.len() > MAX_PBO_DECOMPRESSED_LEN {
            return Err(StructuredWireError::PayloadTooLarge);
        }
        let mut pos = 0usize;
        let eid = decode_varint32(bytes, &mut pos)?;
        let rest = &bytes[pos..];
        match eid {
            EID_COMPRESSED_DATA_SEGMENT => Ok(Self::CompressedDataSegment(
                CompressedDataSegmentMessage::decode_fields(rest)?,
            )),
            EID_COMPRESSED_DATA_END => Ok(Self::CompressedDataEnd(
                CompressedDataEndMessage::decode_fields(rest)?,
            )),
            EID_COMPRESSED_DATA => Ok(Self::CompressedData(
                CompressedDataMessage::decode_fields(rest)?,
            )),
            EID_DATA_SIGNATURE_ASK => Ok(Self::DataSignatureAsk(
                DataSignatureAskMessage::decode_fields(rest)?,
            )),
            EID_DATA_SIGNATURE_ANSWER => Ok(Self::DataSignatureAnswer(
                DataSignatureAnswerMessage::decode_fields(rest)?,
            )),
            EID_HACKED_DATA => Ok(Self::HackedData(HackedDataMessage::decode_fields(rest)?)),
            EID_FILE_SIGNATURE_ASK => Ok(Self::FileSignatureAsk(
                FileSignatureAskMessage::decode_fields(rest)?,
            )),
            EID_FILE_SIGNATURE_ANSWER => Ok(Self::FileSignatureAnswer(
                FileSignatureAnswerMessage::decode_fields(rest)?,
            )),
            _ => Err(StructuredWireError::UnsupportedEid(eid)),
        }
    }

    /// Converts structured `SegmentedData` messages (`eid=74/75/76`) into `SegmentedWireMessage`
    /// with the exact `.423` segment/channel bounds checks (`<= 462B`, valid `transfer_id`, `0..=3` codec).
    pub fn to_segmented_wire_message(
        &self,
    ) -> Result<Option<SegmentedWireMessage<'_>>, SegmentedDataError> {
        match self {
            Self::CompressedData(msg) => {
                if msg.id == INVALID_TRANSFER_ID {
                    return Err(SegmentedDataError::InvalidTransferId);
                }
                if msg.data.len() > MAX_SEGMENT_PAYLOAD_LEN {
                    return Err(SegmentedDataError::InvalidSegmentLength);
                }
                if msg.data_size_decompressed == 0 {
                    return Err(SegmentedDataError::InvalidUncompressedLength);
                }
                let compression_type = CompressionType::try_from(
                    u32::try_from(msg.compression)
                        .map_err(|_| SegmentedDataError::UnsupportedCompressionType)?,
                )?;
                let compressed_len = msg.data.len() as u32;
                if compression_type == CompressionType::Raw
                    && compressed_len > msg.data_size_decompressed
                {
                    return Err(SegmentedDataError::RawLengthExceedsUncompressed);
                }
                Ok(Some(SegmentedWireMessage::CompressedData {
                    transfer_id: msg.id,
                    channel_id: msg.channel_type,
                    user_arg: msg.count,
                    compressed_len,
                    uncompressed_len: msg.data_size_decompressed,
                    compression_type,
                    data: &msg.data,
                }))
            }
            Self::CompressedDataSegment(msg) => {
                if msg.id == INVALID_TRANSFER_ID {
                    return Err(SegmentedDataError::InvalidTransferId);
                }
                if (msg.offset as i32) < 0 {
                    return Err(SegmentedDataError::InvalidSegmentOffset);
                }
                if msg.data.len() > MAX_SEGMENT_PAYLOAD_LEN {
                    return Err(SegmentedDataError::InvalidSegmentLength);
                }
                let end = u64::from(msg.offset) + msg.data.len() as u64;
                if msg.tot_size == 0 || end > u64::from(msg.tot_size) {
                    return Err(SegmentedDataError::InvalidSegmentOffset);
                }
                Ok(Some(SegmentedWireMessage::CompressedDataSegment {
                    transfer_id: msg.id,
                    channel_id: msg.channel_type,
                    segment_offset: msg.offset,
                    total_compressed_len: msg.tot_size,
                    segment_len: msg.data.len() as u32,
                    data: &msg.data,
                }))
            }
            Self::CompressedDataEnd(msg) => {
                if msg.id == INVALID_TRANSFER_ID {
                    return Err(SegmentedDataError::InvalidTransferId);
                }
                if msg.data_size_decompressed == 0 {
                    return Err(SegmentedDataError::InvalidUncompressedLength);
                }
                let compression_type = CompressionType::try_from(
                    u32::try_from(msg.compression)
                        .map_err(|_| SegmentedDataError::UnsupportedCompressionType)?,
                )?;
                if compression_type == CompressionType::Raw
                    && msg.tot_size > msg.data_size_decompressed
                {
                    return Err(SegmentedDataError::RawLengthExceedsUncompressed);
                }
                Ok(Some(SegmentedWireMessage::CompressedDataEnd {
                    transfer_id: msg.id,
                    channel_id: msg.channel_type,
                    user_arg: msg.count,
                    total_compressed_len: msg.tot_size,
                    uncompressed_len: msg.data_size_decompressed,
                    compression_type,
                }))
            }
            _ => Ok(None),
        }
    }
}

/// Outbound structured Enfusion `SegmentedDataManager` frame encoder (`eid=76` when
/// `<= 462` bytes; `eid=74` segments + `eid=75` end when `> 462` bytes), matching `0x1408D5330`.
pub fn encode_structured_segmented_outbound(
    transfer_id: u32,
    channel_id: u32,
    user_arg: u32,
    uncompressed_len: u32,
    compression_type: CompressionType,
    compressed_data: &[u8],
) -> Result<Vec<Vec<u8>>, SegmentedDataError> {
    if transfer_id == INVALID_TRANSFER_ID {
        return Err(SegmentedDataError::InvalidTransferId);
    }
    if uncompressed_len == 0 {
        return Err(SegmentedDataError::InvalidUncompressedLength);
    }
    if (channel_id as usize) >= MAX_SEGMENTED_CHANNELS {
        return Err(SegmentedDataError::ChannelOutOfRange);
    }
    let total_compressed_len = u32::try_from(compressed_data.len())
        .map_err(|_| SegmentedDataError::TransferLimitExceeded)?;
    if compressed_data.len() > MAX_SEGMENTED_TRANSFER_COMPRESSED_LEN {
        return Err(SegmentedDataError::TransferLimitExceeded);
    }
    if compression_type == CompressionType::Raw && total_compressed_len > uncompressed_len {
        return Err(SegmentedDataError::RawLengthExceedsUncompressed);
    }
    if compressed_data.is_empty() {
        return Ok(Vec::new());
    }
    if compressed_data.len() <= MAX_SEGMENT_PAYLOAD_LEN {
        let frame = CompressedDataMessage {
            id: transfer_id,
            channel_type: channel_id,
            count: user_arg,
            data: compressed_data.to_vec(),
            data_size_decompressed: uncompressed_len,
            compression: compression_type as i32,
        }
        .encode()
        .map_err(|_| SegmentedDataError::TransferLimitExceeded)?;
        return Ok(vec![frame]);
    }
    let mut frames =
        Vec::with_capacity(compressed_data.len().div_ceil(MAX_SEGMENT_PAYLOAD_LEN) + 1);
    for (idx, chunk) in compressed_data.chunks(MAX_SEGMENT_PAYLOAD_LEN).enumerate() {
        let offset = (idx * MAX_SEGMENT_PAYLOAD_LEN) as u32;
        let frame = CompressedDataSegmentMessage {
            id: transfer_id,
            channel_type: channel_id,
            data: chunk.to_vec(),
            offset,
            tot_size: total_compressed_len,
        }
        .encode()
        .map_err(|_| SegmentedDataError::TransferLimitExceeded)?;
        frames.push(frame);
    }
    let end_frame = CompressedDataEndMessage {
        id: transfer_id,
        channel_type: channel_id,
        count: user_arg,
        tot_size: total_compressed_len,
        data_size_decompressed: uncompressed_len,
        compression: compression_type as i32,
    }
    .encode()
    .map_err(|_| SegmentedDataError::TransferLimitExceeded)?;
    frames.push(end_frame);
    Ok(frames)
}
