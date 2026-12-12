//! Pure-Rust `.423` `SegmentedDataManager` (`0x0D0369AA` / `0x0DAA0369` /
//! `0x03690DAA`) and inner PBO verification channel (`0..=2`) wire codecs.
//!
//! Wire layouts and validation bounds match `dayz-session`'s PE-verified
//! `post_ccca_wire` definitions byte-for-byte.

use std::fmt;

pub const MAGIC_COMPRESSED_DATA: u32 = 0x0D03_69AA;
pub const MAGIC_COMPRESSED_DATA_SEGMENT: u32 = 0x0DAA_0369;
pub const MAGIC_COMPRESSED_DATA_END: u32 = 0x0369_0DAA;

pub const MAX_SEGMENT_PAYLOAD_LEN: usize = 462;
pub const COMPRESSED_DATA_HEADER_LEN: usize = 28;
pub const COMPRESSED_SEGMENT_HEADER_LEN: usize = 24;
pub const COMPRESSED_END_LEN: usize = 28;
pub const INVALID_TRANSFER_ID: u32 = 0xFFFF_FFFF;

pub const MAX_PBO_DECOMPRESSED_LEN: usize = 0x80_0000;
pub const MAX_PBO_ENTRY_COUNT: usize = 0x8_0000;
pub const MAX_SEGMENTED_TRANSFER_COMPRESSED_LEN: usize = 0x80_0000;
pub const MAX_SEGMENTED_CHANNELS: usize = 4;

pub const PBO_CHANNEL_CHALLENGE: u32 = 0;
pub const PBO_CHANNEL_MANIFEST: u32 = 1;
pub const PBO_CHANNEL_VERDICT: u32 = 2;

#[inline]
fn read_u32_le(bytes: &[u8], offset: usize) -> Option<u32> {
    let slice = bytes.get(offset..offset + 4)?;
    Some(u32::from_le_bytes(slice.try_into().ok()?))
}

#[inline]
fn read_u64_le(bytes: &[u8], offset: usize) -> Option<u64> {
    let slice = bytes.get(offset..offset + 8)?;
    Some(u64::from_le_bytes(slice.try_into().ok()?))
}

fn read_len_prefixed_bytes(bytes: &[u8], pos: &mut usize) -> Result<Vec<u8>, PboPayloadError> {
    let len = read_u32_le(bytes, *pos).ok_or(PboPayloadError::Truncated)? as usize;
    let start = pos.checked_add(4).ok_or(PboPayloadError::LengthOverflow)?;
    let end = start.checked_add(len).ok_or(PboPayloadError::LengthOverflow)?;
    let slice = bytes.get(start..end).ok_or(PboPayloadError::Truncated)?;
    *pos = end;
    Ok(slice.to_vec())
}

fn write_len_prefixed_bytes(out: &mut Vec<u8>, bytes: &[u8]) -> Result<(), PboPayloadError> {
    let len = u32::try_from(bytes.len()).map_err(|_| PboPayloadError::LengthOverflow)?;
    if out
        .len()
        .checked_add(4)
        .and_then(|n| n.checked_add(bytes.len()))
        .is_none_or(|total| total > MAX_PBO_DECOMPRESSED_LEN)
    {
        return Err(PboPayloadError::PayloadTooLarge);
    }
    out.extend_from_slice(&len.to_le_bytes());
    out.extend_from_slice(bytes);
    Ok(())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CompressionType {
    Raw = 0,
    Lzo1x = 1,
    Lz4 = 2,
    Zlib = 3,
}

impl TryFrom<u32> for CompressionType {
    type Error = SegmentedDataError;

    fn try_from(value: u32) -> Result<Self, Self::Error> {
        match value {
            0 => Ok(Self::Raw),
            1 => Ok(Self::Lzo1x),
            2 => Ok(Self::Lz4),
            3 => Ok(Self::Zlib),
            _ => Err(SegmentedDataError::UnsupportedCompressionType),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PboChannelKind {
    Challenge,
    ChallengeMods,
    ManifestClientToServer,
    ManifestServerToClient,
    Verdict,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PboPayloadError {
    Truncated,
    LengthOverflow,
    PayloadTooLarge,
    EntryCountExceeded,
    TrailingBytes,
}

impl fmt::Display for PboPayloadError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Truncated => f.write_str("truncated PBO wire payload"),
            Self::LengthOverflow => f.write_str("length overflow in PBO wire payload"),
            Self::PayloadTooLarge => f.write_str("PBO wire payload exceeds 8 MiB bound"),
            Self::EntryCountExceeded => f.write_str("PBO wire entry count exceeds 0x80000 limit"),
            Self::TrailingBytes => f.write_str("unexpected trailing bytes in PBO wire payload"),
        }
    }
}

impl std::error::Error for PboPayloadError {}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SegmentedDataError {
    InvalidMagic,
    InvalidPayloadLength,
    InvalidTransferId,
    InvalidSegmentLength,
    InvalidSegmentOffset,
    InvalidUncompressedLength,
    UnsupportedCompressionType,
    RawLengthExceedsUncompressed,
    ChannelOutOfRange,
    TransferLimitExceeded,
    NoActiveTransfer,
    StaleTransferId,
    TotalLengthMismatch,
    OverlappingSegment,
    IncompleteTransfer,
    PayloadTooLarge,
    DecompressionFailed,
    InvalidPboPayload(PboPayloadError),
}

impl fmt::Display for SegmentedDataError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidMagic => f.write_str("invalid SegmentedData magic"),
            Self::InvalidPayloadLength => f.write_str("invalid SegmentedData payload length"),
            Self::InvalidTransferId => f.write_str("invalid SegmentedData transfer_id"),
            Self::InvalidSegmentLength => f.write_str("segment length exceeds 462-byte bound"),
            Self::InvalidSegmentOffset => f.write_str("invalid segment offset or bounds"),
            Self::InvalidUncompressedLength => f.write_str("uncompressed length must be non-zero"),
            Self::UnsupportedCompressionType => f.write_str("unsupported compression type"),
            Self::RawLengthExceedsUncompressed => {
                f.write_str("raw compressed length exceeds uncompressed length")
            }
            Self::ChannelOutOfRange => f.write_str("segmented channel out of range"),
            Self::TransferLimitExceeded => f.write_str("segmented transfer limit exceeded"),
            Self::NoActiveTransfer => f.write_str("no active segmented transfer on channel"),
            Self::StaleTransferId => f.write_str("stale transfer_id on channel"),
            Self::TotalLengthMismatch => f.write_str("segmented total length mismatch"),
            Self::OverlappingSegment => f.write_str("overlapping segmented data chunk"),
            Self::IncompleteTransfer => f.write_str("incomplete segmented transfer at end frame"),
            Self::PayloadTooLarge => f.write_str("segmented payload exceeds max allowed length"),
            Self::DecompressionFailed => f.write_str("segmented payload decompression failed"),
            Self::InvalidPboPayload(e) => write!(f, "invalid inner PBO payload: {e}"),
        }
    }
}

impl std::error::Error for SegmentedDataError {}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SegmentedWireMessage<'a> {
    CompressedData {
        transfer_id: u32,
        channel_id: u32,
        user_arg: u32,
        compressed_len: u32,
        uncompressed_len: u32,
        compression_type: CompressionType,
        data: &'a [u8],
    },
    CompressedDataSegment {
        transfer_id: u32,
        channel_id: u32,
        segment_offset: u32,
        total_compressed_len: u32,
        segment_len: u32,
        data: &'a [u8],
    },
    CompressedDataEnd {
        transfer_id: u32,
        channel_id: u32,
        user_arg: u32,
        total_compressed_len: u32,
        uncompressed_len: u32,
        compression_type: CompressionType,
    },
}

impl<'a> SegmentedWireMessage<'a> {
    pub fn decode_payload(payload: &'a [u8]) -> Result<Self, SegmentedDataError> {
        let magic = read_u32_le(payload, 0).ok_or(SegmentedDataError::InvalidPayloadLength)?;
        match magic {
            MAGIC_COMPRESSED_DATA => Self::decode_single(payload),
            MAGIC_COMPRESSED_DATA_SEGMENT => Self::decode_segment(payload),
            MAGIC_COMPRESSED_DATA_END => Self::decode_end(payload),
            _ => Err(SegmentedDataError::InvalidMagic),
        }
    }

    fn decode_single(payload: &'a [u8]) -> Result<Self, SegmentedDataError> {
        if payload.len() < COMPRESSED_DATA_HEADER_LEN {
            return Err(SegmentedDataError::InvalidPayloadLength);
        }
        let transfer_id = read_u32_le(payload, 4).unwrap();
        if transfer_id == INVALID_TRANSFER_ID {
            return Err(SegmentedDataError::InvalidTransferId);
        }
        let channel_id = read_u32_le(payload, 8).unwrap();
        let user_arg = read_u32_le(payload, 12).unwrap();
        let compressed_len = read_u32_le(payload, 16).unwrap();
        if compressed_len as usize > MAX_SEGMENT_PAYLOAD_LEN {
            return Err(SegmentedDataError::InvalidSegmentLength);
        }
        if payload.len() != COMPRESSED_DATA_HEADER_LEN + compressed_len as usize {
            return Err(SegmentedDataError::InvalidPayloadLength);
        }
        let uncompressed_len = read_u32_le(payload, 20).unwrap();
        if uncompressed_len == 0 {
            return Err(SegmentedDataError::InvalidUncompressedLength);
        }
        let compression_type = CompressionType::try_from(read_u32_le(payload, 24).unwrap())?;
        if compression_type == CompressionType::Raw && compressed_len > uncompressed_len {
            return Err(SegmentedDataError::RawLengthExceedsUncompressed);
        }
        Ok(Self::CompressedData {
            transfer_id,
            channel_id,
            user_arg,
            compressed_len,
            uncompressed_len,
            compression_type,
            data: &payload[COMPRESSED_DATA_HEADER_LEN..],
        })
    }

    fn decode_segment(payload: &'a [u8]) -> Result<Self, SegmentedDataError> {
        if payload.len() < COMPRESSED_SEGMENT_HEADER_LEN {
            return Err(SegmentedDataError::InvalidPayloadLength);
        }
        let transfer_id = read_u32_le(payload, 4).unwrap();
        if transfer_id == INVALID_TRANSFER_ID {
            return Err(SegmentedDataError::InvalidTransferId);
        }
        let channel_id = read_u32_le(payload, 8).unwrap();
        let segment_offset = read_u32_le(payload, 12).unwrap();
        if (segment_offset as i32) < 0 {
            return Err(SegmentedDataError::InvalidSegmentOffset);
        }
        let total_compressed_len = read_u32_le(payload, 16).unwrap();
        let segment_len = read_u32_le(payload, 20).unwrap();
        if segment_len as usize > MAX_SEGMENT_PAYLOAD_LEN {
            return Err(SegmentedDataError::InvalidSegmentLength);
        }
        if payload.len() != COMPRESSED_SEGMENT_HEADER_LEN + segment_len as usize {
            return Err(SegmentedDataError::InvalidPayloadLength);
        }
        let end = u64::from(segment_offset) + u64::from(segment_len);
        if total_compressed_len == 0 || end > u64::from(total_compressed_len) {
            return Err(SegmentedDataError::InvalidSegmentOffset);
        }
        Ok(Self::CompressedDataSegment {
            transfer_id,
            channel_id,
            segment_offset,
            total_compressed_len,
            segment_len,
            data: &payload[COMPRESSED_SEGMENT_HEADER_LEN..],
        })
    }

    fn decode_end(payload: &'a [u8]) -> Result<Self, SegmentedDataError> {
        if payload.len() != COMPRESSED_END_LEN {
            return Err(SegmentedDataError::InvalidPayloadLength);
        }
        let transfer_id = read_u32_le(payload, 4).unwrap();
        if transfer_id == INVALID_TRANSFER_ID {
            return Err(SegmentedDataError::InvalidTransferId);
        }
        let channel_id = read_u32_le(payload, 8).unwrap();
        let user_arg = read_u32_le(payload, 12).unwrap();
        let total_compressed_len = read_u32_le(payload, 16).unwrap();
        let uncompressed_len = read_u32_le(payload, 20).unwrap();
        if uncompressed_len == 0 {
            return Err(SegmentedDataError::InvalidUncompressedLength);
        }
        let compression_type = CompressionType::try_from(read_u32_le(payload, 24).unwrap())?;
        if compression_type == CompressionType::Raw && total_compressed_len > uncompressed_len {
            return Err(SegmentedDataError::RawLengthExceedsUncompressed);
        }
        Ok(Self::CompressedDataEnd {
            transfer_id,
            channel_id,
            user_arg,
            total_compressed_len,
            uncompressed_len,
            compression_type,
        })
    }
}

/// Outbound `SegmentedDataManager` frame encoder matching `.423` (`0x1408D5330` / `0x1408D55E0`).
pub fn encode_segmented_outbound(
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
        let mut frame = Vec::with_capacity(COMPRESSED_DATA_HEADER_LEN + compressed_data.len());
        frame.extend_from_slice(&MAGIC_COMPRESSED_DATA.to_le_bytes());
        frame.extend_from_slice(&transfer_id.to_le_bytes());
        frame.extend_from_slice(&channel_id.to_le_bytes());
        frame.extend_from_slice(&user_arg.to_le_bytes());
        frame.extend_from_slice(&total_compressed_len.to_le_bytes());
        frame.extend_from_slice(&uncompressed_len.to_le_bytes());
        frame.extend_from_slice(&(compression_type as u32).to_le_bytes());
        frame.extend_from_slice(compressed_data);
        return Ok(vec![frame]);
    }
    let mut frames =
        Vec::with_capacity(compressed_data.len().div_ceil(MAX_SEGMENT_PAYLOAD_LEN) + 1);
    for (idx, chunk) in compressed_data.chunks(MAX_SEGMENT_PAYLOAD_LEN).enumerate() {
        let offset = (idx * MAX_SEGMENT_PAYLOAD_LEN) as u32;
        let seg_len = chunk.len() as u32;
        let mut frame = Vec::with_capacity(COMPRESSED_SEGMENT_HEADER_LEN + chunk.len());
        frame.extend_from_slice(&MAGIC_COMPRESSED_DATA_SEGMENT.to_le_bytes());
        frame.extend_from_slice(&transfer_id.to_le_bytes());
        frame.extend_from_slice(&channel_id.to_le_bytes());
        frame.extend_from_slice(&offset.to_le_bytes());
        frame.extend_from_slice(&total_compressed_len.to_le_bytes());
        frame.extend_from_slice(&seg_len.to_le_bytes());
        frame.extend_from_slice(chunk);
        frames.push(frame);
    }
    let mut end_frame = Vec::with_capacity(COMPRESSED_END_LEN);
    end_frame.extend_from_slice(&MAGIC_COMPRESSED_DATA_END.to_le_bytes());
    end_frame.extend_from_slice(&transfer_id.to_le_bytes());
    end_frame.extend_from_slice(&channel_id.to_le_bytes());
    end_frame.extend_from_slice(&user_arg.to_le_bytes());
    end_frame.extend_from_slice(&total_compressed_len.to_le_bytes());
    end_frame.extend_from_slice(&uncompressed_len.to_le_bytes());
    end_frame.extend_from_slice(&(compression_type as u32).to_le_bytes());
    frames.push(end_frame);
    Ok(frames)
}

#[derive(Debug)]
struct ActiveSegmentedTransfer {
    transfer_id: u32,
    total_compressed_len: u32,
    received_bytes: u32,
    buf: Vec<u8>,
    covered_bits: Vec<u8>,
}

impl ActiveSegmentedTransfer {
    fn new(transfer_id: u32, total_compressed_len: u32) -> Result<Self, SegmentedDataError> {
        let len = total_compressed_len as usize;
        if len > MAX_SEGMENTED_TRANSFER_COMPRESSED_LEN {
            return Err(SegmentedDataError::TransferLimitExceeded);
        }
        let bit_bytes = len.div_ceil(8);
        let mut buf = Vec::new();
        buf.try_reserve_exact(len)
            .map_err(|_| SegmentedDataError::TransferLimitExceeded)?;
        buf.resize(len, 0);
        let mut covered_bits = Vec::new();
        covered_bits
            .try_reserve_exact(bit_bytes)
            .map_err(|_| SegmentedDataError::TransferLimitExceeded)?;
        covered_bits.resize(bit_bytes, 0);
        Ok(Self {
            transfer_id,
            total_compressed_len,
            received_bytes: 0,
            buf,
            covered_bits,
        })
    }

    fn write_segment(&mut self, offset: u32, data: &[u8]) -> Result<(), SegmentedDataError> {
        let start = offset as usize;
        let end = start + data.len();
        for idx in start..end {
            let mask = 1u8 << (idx & 7);
            if self.covered_bits[idx >> 3] & mask != 0 {
                return Err(SegmentedDataError::OverlappingSegment);
            }
        }
        for idx in start..end {
            self.covered_bits[idx >> 3] |= 1u8 << (idx & 7);
        }
        self.buf[start..end].copy_from_slice(data);
        self.received_bytes = self
            .received_bytes
            .checked_add(data.len() as u32)
            .filter(|&sum| sum <= self.total_compressed_len)
            .ok_or(SegmentedDataError::TotalLengthMismatch)?;
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompletedSegmentedTransfer {
    pub transfer_id: u32,
    pub channel_id: u32,
    pub user_arg: u32,
    pub uncompressed_len: u32,
    pub compression_type: CompressionType,
    pub payload: Vec<u8>,
    pub pbo_channel: Option<PboChannelKind>,
}

impl CompletedSegmentedTransfer {
    /// Decompresses `self.payload` (when `compression_type != Raw`) bounded against
    /// `MAX_PBO_DECOMPRESSED_LEN`, and classifies the resulting inner PBO channel.
    pub fn into_decompressed(self) -> Result<Self, SegmentedDataError> {
        if self.compression_type == CompressionType::Raw {
            return Ok(self);
        }
        let decompressed = crate::compress::decompress_segmented_payload(
            self.compression_type,
            &self.payload,
            self.uncompressed_len as usize,
        )?;
        let pbo_channel = classify_raw_pbo_payload(self.channel_id, &decompressed)
            .map_err(SegmentedDataError::InvalidPboPayload)?;
        Ok(Self {
            transfer_id: self.transfer_id,
            channel_id: self.channel_id,
            user_arg: self.user_arg,
            uncompressed_len: self.uncompressed_len,
            compression_type: CompressionType::Raw,
            payload: decompressed,
            pbo_channel,
        })
    }
}

/// Bounded multi-channel reassembler for `SegmentedDataManager` frames.
#[derive(Debug, Default)]
pub struct SegmentedDataReceiver {
    channels: [Option<ActiveSegmentedTransfer>; MAX_SEGMENTED_CHANNELS],
}

impl SegmentedDataReceiver {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn feed(
        &mut self,
        msg: SegmentedWireMessage<'_>,
    ) -> Result<Option<CompletedSegmentedTransfer>, SegmentedDataError> {
        match msg {
            SegmentedWireMessage::CompressedData {
                transfer_id,
                channel_id,
                user_arg,
                uncompressed_len,
                compression_type,
                data,
                ..
            } => {
                if (channel_id as usize) >= MAX_SEGMENTED_CHANNELS {
                    return Err(SegmentedDataError::ChannelOutOfRange);
                }
                let pbo_channel = if compression_type == CompressionType::Raw {
                    classify_raw_pbo_payload(channel_id, data)
                        .map_err(SegmentedDataError::InvalidPboPayload)?
                } else {
                    None
                };
                Ok(Some(CompletedSegmentedTransfer {
                    transfer_id,
                    channel_id,
                    user_arg,
                    uncompressed_len,
                    compression_type,
                    payload: data.to_vec(),
                    pbo_channel,
                }))
            }
            SegmentedWireMessage::CompressedDataSegment {
                transfer_id,
                channel_id,
                segment_offset,
                total_compressed_len,
                data,
                ..
            } => {
                let slot = self
                    .channels
                    .get_mut(channel_id as usize)
                    .ok_or(SegmentedDataError::ChannelOutOfRange)?;
                let start_new = match slot {
                    None => true,
                    Some(active) if transfer_id > active.transfer_id => true,
                    Some(active) if transfer_id < active.transfer_id => {
                        return Err(SegmentedDataError::StaleTransferId);
                    }
                    Some(active) if active.total_compressed_len != total_compressed_len => {
                        return Err(SegmentedDataError::TotalLengthMismatch);
                    }
                    Some(_) => false,
                };
                if start_new {
                    *slot = Some(ActiveSegmentedTransfer::new(
                        transfer_id,
                        total_compressed_len,
                    )?);
                }
                slot.as_mut()
                    .unwrap()
                    .write_segment(segment_offset, data)?;
                Ok(None)
            }
            SegmentedWireMessage::CompressedDataEnd {
                transfer_id,
                channel_id,
                user_arg,
                total_compressed_len,
                uncompressed_len,
                compression_type,
            } => {
                let slot = self
                    .channels
                    .get_mut(channel_id as usize)
                    .ok_or(SegmentedDataError::ChannelOutOfRange)?;
                let Some(active) = slot.as_ref() else {
                    return Err(SegmentedDataError::NoActiveTransfer);
                };
                if active.transfer_id != transfer_id {
                    return Err(SegmentedDataError::StaleTransferId);
                }
                if active.total_compressed_len != total_compressed_len
                    || active.received_bytes != total_compressed_len
                {
                    return Err(SegmentedDataError::IncompleteTransfer);
                }
                let completed = slot.take().unwrap();
                let pbo_channel = if compression_type == CompressionType::Raw {
                    classify_raw_pbo_payload(channel_id, &completed.buf)
                        .map_err(SegmentedDataError::InvalidPboPayload)?
                } else {
                    None
                };
                Ok(Some(CompletedSegmentedTransfer {
                    transfer_id,
                    channel_id,
                    user_arg,
                    uncompressed_len,
                    compression_type,
                    payload: completed.buf,
                    pbo_channel,
                }))
            }
        }
    }
}

/// Channel `0` (`Challenge`) entry: `(u32+name, u32+hash)`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PboChallengeEntry {
    pub name: Vec<u8>,
    pub hash: Vec<u8>,
}

/// Channel `0` (`Challenge`) payload (`0x1408BAA00` / `0x1408BEBB0`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PboChallengeMessage {
    pub entries: Vec<PboChallengeEntry>,
}

impl PboChallengeMessage {
    pub fn decode(bytes: &[u8]) -> Result<Self, PboPayloadError> {
        if bytes.len() < 4 {
            return Err(PboPayloadError::Truncated);
        }
        if bytes.len() > MAX_PBO_DECOMPRESSED_LEN {
            return Err(PboPayloadError::PayloadTooLarge);
        }
        let count = read_u32_le(bytes, 0).unwrap() as usize;
        if count > MAX_PBO_ENTRY_COUNT {
            return Err(PboPayloadError::EntryCountExceeded);
        }
        let mut pos = 4usize;
        let mut entries = Vec::new();
        entries
            .try_reserve_exact(count.min(1024))
            .map_err(|_| PboPayloadError::EntryCountExceeded)?;
        for _ in 0..count {
            let name = read_len_prefixed_bytes(bytes, &mut pos)?;
            let hash = read_len_prefixed_bytes(bytes, &mut pos)?;
            entries.push(PboChallengeEntry { name, hash });
        }
        if pos != bytes.len() {
            return Err(PboPayloadError::TrailingBytes);
        }
        Ok(Self { entries })
    }

    pub fn encode(&self) -> Result<Vec<u8>, PboPayloadError> {
        if self.entries.len() > MAX_PBO_ENTRY_COUNT {
            return Err(PboPayloadError::EntryCountExceeded);
        }
        let mut out = Vec::with_capacity(4 + self.entries.len() * 32);
        out.extend_from_slice(&(self.entries.len() as u32).to_le_bytes());
        for entry in &self.entries {
            write_len_prefixed_bytes(&mut out, &entry.name)?;
            write_len_prefixed_bytes(&mut out, &entry.hash)?;
        }
        Ok(out)
    }

    pub fn encode_segmented_raw(
        &self,
        transfer_id: u32,
        user_arg: u32,
    ) -> Result<Vec<Vec<u8>>, SegmentedDataError> {
        let payload = self
            .encode()
            .map_err(SegmentedDataError::InvalidPboPayload)?;
        let uncompressed_len =
            u32::try_from(payload.len()).map_err(|_| SegmentedDataError::TransferLimitExceeded)?;
        encode_segmented_outbound(
            transfer_id,
            PBO_CHANNEL_CHALLENGE,
            user_arg,
            uncompressed_len,
            CompressionType::Raw,
            &payload,
        )
    }
}

/// Channel `1` Phase A (`SRV -> CLI`) per-mod PBO bank hash bucket (`0x1408BF850` / `0x1408BA7A0`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PboModHashBucket {
    pub mod_id: i64,
    pub pbo_hashes: Vec<u32>,
}

/// Channel `1` Phase A (`SRV -> CLI`) mod-token and `.gproj` hash message (`0x1408BA7A0`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PboChallengeModsMessage {
    pub mods: Vec<PboModHashBucket>,
    pub gproj_hash: u32,
}

impl PboChallengeModsMessage {
    pub fn decode(bytes: &[u8]) -> Result<Self, PboPayloadError> {
        if bytes.len() < 8 {
            return Err(PboPayloadError::Truncated);
        }
        if bytes.len() > MAX_PBO_DECOMPRESSED_LEN {
            return Err(PboPayloadError::PayloadTooLarge);
        }
        let mod_count = read_u32_le(bytes, 0).unwrap() as usize;
        if mod_count > MAX_PBO_ENTRY_COUNT {
            return Err(PboPayloadError::EntryCountExceeded);
        }
        let mut pos = 4usize;
        let mut mods = Vec::new();
        mods.try_reserve_exact(mod_count.min(1024))
            .map_err(|_| PboPayloadError::EntryCountExceeded)?;
        let mut total_hashes = 0usize;
        for _ in 0..mod_count {
            let mod_id = read_u64_le(bytes, pos).ok_or(PboPayloadError::Truncated)? as i64;
            pos += 8;
            let hash_count = read_u32_le(bytes, pos).ok_or(PboPayloadError::Truncated)? as usize;
            pos += 4;
            total_hashes = total_hashes
                .checked_add(hash_count)
                .ok_or(PboPayloadError::EntryCountExceeded)?;
            if hash_count > MAX_PBO_ENTRY_COUNT || total_hashes > MAX_PBO_ENTRY_COUNT {
                return Err(PboPayloadError::EntryCountExceeded);
            }
            let array_bytes = hash_count
                .checked_mul(4)
                .ok_or(PboPayloadError::LengthOverflow)?;
            let array_end = pos
                .checked_add(array_bytes)
                .ok_or(PboPayloadError::LengthOverflow)?;
            if array_end > bytes.len() {
                return Err(PboPayloadError::Truncated);
            }
            let mut pbo_hashes = Vec::with_capacity(hash_count);
            for i in 0..hash_count {
                pbo_hashes.push(read_u32_le(bytes, pos + i * 4).unwrap());
            }
            pos = array_end;
            mods.push(PboModHashBucket { mod_id, pbo_hashes });
        }
        let gproj_hash = read_u32_le(bytes, pos).ok_or(PboPayloadError::Truncated)?;
        pos += 4;
        if pos != bytes.len() {
            return Err(PboPayloadError::TrailingBytes);
        }
        Ok(Self { mods, gproj_hash })
    }

    pub fn encode(&self) -> Result<Vec<u8>, PboPayloadError> {
        if self.mods.len() > MAX_PBO_ENTRY_COUNT {
            return Err(PboPayloadError::EntryCountExceeded);
        }
        let mut total_bytes = 8usize;
        let mut total_hashes = 0usize;
        for bucket in &self.mods {
            total_hashes = total_hashes
                .checked_add(bucket.pbo_hashes.len())
                .ok_or(PboPayloadError::EntryCountExceeded)?;
            if total_hashes > MAX_PBO_ENTRY_COUNT {
                return Err(PboPayloadError::EntryCountExceeded);
            }
            let hash_bytes = bucket
                .pbo_hashes
                .len()
                .checked_mul(4)
                .ok_or(PboPayloadError::LengthOverflow)?;
            total_bytes = total_bytes
                .checked_add(12)
                .and_then(|n| n.checked_add(hash_bytes))
                .ok_or(PboPayloadError::LengthOverflow)?;
        }
        if total_bytes > MAX_PBO_DECOMPRESSED_LEN {
            return Err(PboPayloadError::PayloadTooLarge);
        }
        let mut out = Vec::with_capacity(total_bytes);
        out.extend_from_slice(&(self.mods.len() as u32).to_le_bytes());
        for bucket in &self.mods {
            out.extend_from_slice(&(bucket.mod_id as u64).to_le_bytes());
            out.extend_from_slice(&(bucket.pbo_hashes.len() as u32).to_le_bytes());
            for hash in &bucket.pbo_hashes {
                out.extend_from_slice(&hash.to_le_bytes());
            }
        }
        out.extend_from_slice(&self.gproj_hash.to_le_bytes());
        Ok(out)
    }

    pub fn encode_segmented_raw(
        &self,
        transfer_id: u32,
    ) -> Result<Vec<Vec<u8>>, SegmentedDataError> {
        let payload = self
            .encode()
            .map_err(SegmentedDataError::InvalidPboPayload)?;
        let uncompressed_len =
            u32::try_from(payload.len()).map_err(|_| SegmentedDataError::TransferLimitExceeded)?;
        let user_arg = u32::try_from(self.mods.len()).unwrap_or(u32::MAX);
        encode_segmented_outbound(
            transfer_id,
            PBO_CHANNEL_MANIFEST,
            user_arg,
            uncompressed_len,
            CompressionType::Raw,
            &payload,
        )
    }
}

/// Channel `1` Phase B (`Manifest`) entry (`CLI 0x14096DCE0` / `SRV 0x1408BD650`).
///
/// Retail `.423` wire fields:
/// - `entry_id` (`f0`): `QFBank` signed version / timestamp (`i32 -> i64`, NOT `mod_id`).
/// - `name` (`f1`): `[QFBank+0x38]` `bank_prefix` (`"DZ\\AI\\"`, `"scripts\\"`).
/// - `path` (`f2`): matched `.bisign` `key_name` stem (e.g. `"dayz"`).
/// - `signature` (`f3`): 20-byte `hash3` SHA-1 (`0x140B17C10`).
/// - `hash` (`f4`): client disk `full_path` (or 20B/40B SHA-1 in legacy synthetic manifests).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PboManifestEntry {
    pub entry_id: u64,
    pub name: Vec<u8>,
    pub path: Vec<u8>,
    pub signature: Vec<u8>,
    pub hash: Vec<u8>,
}

impl PboManifestEntry {
    /// Retail `f0`: sign-extended `QFBank` version/timestamp.
    #[inline]
    pub fn version(&self) -> i64 {
        self.entry_id as i64
    }

    /// Retail `f1`: `[QFBank+0x38]` `bank_prefix` (`"DZ\\AI\\"`, `"scripts\\"`).
    #[inline]
    pub fn bank_prefix(&self) -> &[u8] {
        &self.name
    }

    /// Retail `f2`: matched `.bisign` `key_name` stem (e.g. `"dayz"`).
    #[inline]
    pub fn key_name(&self) -> &[u8] {
        &self.path
    }

    /// Retail `f3`: 20-byte `hash3` (`0x140B17C10`) or legacy blob.
    #[inline]
    pub fn hash3_or_blob(&self) -> &[u8] {
        &self.signature
    }

    /// Retail `f4`: client disk full path.
    #[inline]
    pub fn client_full_path(&self) -> &[u8] {
        &self.hash
    }

    /// Legacy alias for `entry_id as i64`.
    #[inline]
    pub fn mod_id(&self) -> i64 {
        self.entry_id as i64
    }

    /// Legacy alias for `&self.path` (carries `key_name` in retail Phase B).
    #[inline]
    pub fn prefix(&self) -> &[u8] {
        &self.path
    }

    /// Legacy alias for `&self.signature` (carries 20B `hash3` in retail Phase B).
    #[inline]
    pub fn sig_or_hash_blob(&self) -> &[u8] {
        &self.signature
    }

    /// Legacy alias for `&self.hash` (carries client `full_path` in retail Phase B).
    #[inline]
    pub fn full_path(&self) -> &[u8] {
        &self.hash
    }
}

/// Channel `1` (`ManifestClientToServer` / `ManifestServerToClient`) payload (`0x1408BAC80`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PboManifestMessage {
    pub entries: Vec<PboManifestEntry>,
    pub gproj_hash: Option<u32>,
}

impl PboManifestMessage {
    pub fn channel_kind(&self) -> PboChannelKind {
        if self.gproj_hash.is_some() {
            PboChannelKind::ManifestClientToServer
        } else {
            PboChannelKind::ManifestServerToClient
        }
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, PboPayloadError> {
        if bytes.len() < 4 {
            return Err(PboPayloadError::Truncated);
        }
        if bytes.len() > MAX_PBO_DECOMPRESSED_LEN {
            return Err(PboPayloadError::PayloadTooLarge);
        }
        let count = read_u32_le(bytes, 0).unwrap() as usize;
        if count > MAX_PBO_ENTRY_COUNT {
            return Err(PboPayloadError::EntryCountExceeded);
        }
        let mut pos = 4usize;
        let mut entries = Vec::new();
        entries
            .try_reserve_exact(count.min(1024))
            .map_err(|_| PboPayloadError::EntryCountExceeded)?;
        for _ in 0..count {
            let entry_id = read_u64_le(bytes, pos).ok_or(PboPayloadError::Truncated)?;
            pos += 8;
            let name = read_len_prefixed_bytes(bytes, &mut pos)?;
            let path = read_len_prefixed_bytes(bytes, &mut pos)?;
            let signature = read_len_prefixed_bytes(bytes, &mut pos)?;
            let hash = read_len_prefixed_bytes(bytes, &mut pos)?;
            entries.push(PboManifestEntry {
                entry_id,
                name,
                path,
                signature,
                hash,
            });
        }
        let gproj_hash = match bytes.len() - pos {
            0 => None,
            4 => Some(read_u32_le(bytes, pos).unwrap()),
            _ => return Err(PboPayloadError::TrailingBytes),
        };
        Ok(Self {
            entries,
            gproj_hash,
        })
    }

    pub fn encode(&self) -> Result<Vec<u8>, PboPayloadError> {
        if self.entries.len() > MAX_PBO_ENTRY_COUNT {
            return Err(PboPayloadError::EntryCountExceeded);
        }
        let mut out = Vec::with_capacity(8 + self.entries.len() * 64);
        out.extend_from_slice(&(self.entries.len() as u32).to_le_bytes());
        for entry in &self.entries {
            if out
                .len()
                .checked_add(8)
                .is_none_or(|total| total > MAX_PBO_DECOMPRESSED_LEN)
            {
                return Err(PboPayloadError::PayloadTooLarge);
            }
            out.extend_from_slice(&entry.entry_id.to_le_bytes());
            write_len_prefixed_bytes(&mut out, &entry.name)?;
            write_len_prefixed_bytes(&mut out, &entry.path)?;
            write_len_prefixed_bytes(&mut out, &entry.signature)?;
            write_len_prefixed_bytes(&mut out, &entry.hash)?;
        }
        if let Some(gproj_hash) = self.gproj_hash {
            if out
                .len()
                .checked_add(4)
                .is_none_or(|total| total > MAX_PBO_DECOMPRESSED_LEN)
            {
                return Err(PboPayloadError::PayloadTooLarge);
            }
            out.extend_from_slice(&gproj_hash.to_le_bytes());
        }
        Ok(out)
    }

    pub fn encode_segmented_raw(
        &self,
        transfer_id: u32,
        user_arg: u32,
    ) -> Result<Vec<Vec<u8>>, SegmentedDataError> {
        let payload = self
            .encode()
            .map_err(SegmentedDataError::InvalidPboPayload)?;
        let uncompressed_len =
            u32::try_from(payload.len()).map_err(|_| SegmentedDataError::TransferLimitExceeded)?;
        encode_segmented_outbound(
            transfer_id,
            PBO_CHANNEL_MANIFEST,
            user_arg,
            uncompressed_len,
            CompressionType::Raw,
            &payload,
        )
    }
}

/// Channel `2` (`Verdict`) payload (`0x1408BAB20` / `0x1408BD3B0` / `CLI 0x14096DB80`).
///
/// Exact binary layout: `u32 count`, `[u32; count]`, `u32 gproj_hash`, `RString detail`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PboVerdictMessage {
    pub values: Vec<u32>,
    pub gproj_hash: u32,
    pub detail: Vec<u8>,
}

impl PboVerdictMessage {
    pub fn decode(bytes: &[u8]) -> Result<Self, PboPayloadError> {
        if bytes.len() < 4 {
            return Err(PboPayloadError::Truncated);
        }
        if bytes.len() > MAX_PBO_DECOMPRESSED_LEN {
            return Err(PboPayloadError::PayloadTooLarge);
        }
        let count = read_u32_le(bytes, 0).unwrap() as usize;
        if count > MAX_PBO_ENTRY_COUNT {
            return Err(PboPayloadError::EntryCountExceeded);
        }
        let array_bytes = count
            .checked_mul(4)
            .ok_or(PboPayloadError::LengthOverflow)?;
        let array_end = 4usize
            .checked_add(array_bytes)
            .ok_or(PboPayloadError::LengthOverflow)?;
        if array_end > bytes.len() {
            return Err(PboPayloadError::Truncated);
        }
        let mut values = Vec::new();
        values
            .try_reserve_exact(count.min(4096))
            .map_err(|_| PboPayloadError::EntryCountExceeded)?;
        for idx in 0..count {
            values.push(read_u32_le(bytes, 4 + idx * 4).unwrap());
        }
        let mut pos = array_end;
        let gproj_hash = read_u32_le(bytes, pos).ok_or(PboPayloadError::Truncated)?;
        pos += 4;
        let detail = read_len_prefixed_bytes(bytes, &mut pos)?;
        if pos != bytes.len() {
            return Err(PboPayloadError::TrailingBytes);
        }
        Ok(Self {
            values,
            gproj_hash,
            detail,
        })
    }

    pub fn encode(&self) -> Result<Vec<u8>, PboPayloadError> {
        if self.values.len() > MAX_PBO_ENTRY_COUNT {
            return Err(PboPayloadError::EntryCountExceeded);
        }
        let array_bytes = self
            .values
            .len()
            .checked_mul(4)
            .ok_or(PboPayloadError::LengthOverflow)?;
        let total = 4usize
            .checked_add(array_bytes)
            .and_then(|n| n.checked_add(8))
            .and_then(|n| n.checked_add(self.detail.len()))
            .ok_or(PboPayloadError::LengthOverflow)?;
        if total > MAX_PBO_DECOMPRESSED_LEN {
            return Err(PboPayloadError::PayloadTooLarge);
        }
        let mut out = Vec::with_capacity(total);
        out.extend_from_slice(&(self.values.len() as u32).to_le_bytes());
        for value in &self.values {
            out.extend_from_slice(&value.to_le_bytes());
        }
        out.extend_from_slice(&self.gproj_hash.to_le_bytes());
        write_len_prefixed_bytes(&mut out, &self.detail)?;
        Ok(out)
    }

    pub fn encode_segmented_raw(
        &self,
        transfer_id: u32,
        user_arg: u32,
    ) -> Result<Vec<Vec<u8>>, SegmentedDataError> {
        let payload = self
            .encode()
            .map_err(SegmentedDataError::InvalidPboPayload)?;
        let uncompressed_len =
            u32::try_from(payload.len()).map_err(|_| SegmentedDataError::TransferLimitExceeded)?;
        encode_segmented_outbound(
            transfer_id,
            PBO_CHANNEL_VERDICT,
            user_arg,
            uncompressed_len,
            CompressionType::Raw,
            &payload,
        )
    }
}

pub fn classify_raw_pbo_payload(
    channel_id: u32,
    bytes: &[u8],
) -> Result<Option<PboChannelKind>, PboPayloadError> {
    match channel_id {
        PBO_CHANNEL_CHALLENGE => {
            PboChallengeMessage::decode(bytes)?;
            Ok(Some(PboChannelKind::Challenge))
        }
        PBO_CHANNEL_MANIFEST => match PboManifestMessage::decode(bytes) {
            Ok(manifest) => Ok(Some(manifest.channel_kind())),
            Err(manifest_err) => {
                if PboChallengeModsMessage::decode(bytes).is_ok() {
                    Ok(Some(PboChannelKind::ChallengeMods))
                } else {
                    Err(manifest_err)
                }
            }
        },
        PBO_CHANNEL_VERDICT => {
            PboVerdictMessage::decode(bytes)?;
            Ok(Some(PboChannelKind::Verdict))
        }
        _ => Ok(None),
    }
}
