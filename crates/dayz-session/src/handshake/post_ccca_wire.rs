//! PE-verified post-CCCA wire decoders, bounded reassemblers, and classifiers
//! for DayZ `1.30.164423.89`:
//! - `0x0E55B00B` (`OnAuthPlayer`) bounded multi-fragment ticket reassembler & record parser
//! - `0xDDD15072` (`MAGIC_DESTROY_PLAYER`) graceful client disconnect decoder
//! - `SegmentedDataManager` (`0x0D0369AA`, `0x0DAA0369`, `0x03690DAA`) & inner PBO channels `0..=2`
//!
//! Raw ticket bytes are never formatted in `Debug` or diagnostic logs.

use core::fmt;

/// Dispatch flag mask required by `NetServer` user-payload handler (`0x1408B7CF7..0x1408B7D05`):
/// `flags & 0x08 == 0 && flags & 0x01 != 0`.
pub const DISPATCH_FLAG_MASK: u16 = 0x0009;
pub const DISPATCH_FLAG_EXPECTED: u16 = 0x0001;

pub const MAGIC_AUTH_PLAYER: u32 = 0x0E55_B00B;
pub const MAGIC_DESTROY_PLAYER: u32 = 0xDDD1_5072;
pub const MAGIC_COMPRESSED_DATA: u32 = 0x0D03_69AA;
pub const MAGIC_COMPRESSED_DATA_SEGMENT: u32 = 0x0DAA_0369;
pub const MAGIC_COMPRESSED_DATA_END: u32 = 0x0369_0DAA;

pub const AUTH_FRAGMENT_HEADER_LEN: usize = 16;
pub const AUTH_FRAGMENT_MAX_OFFSET: usize = 0x4000;
pub const AUTH_FRAGMENT_MAX_DATA_LEN: usize = 0x0400;
pub const AUTH_FRAGMENT_MAX_PAYLOAD_LEN: usize =
    AUTH_FRAGMENT_HEADER_LEN + AUTH_FRAGMENT_MAX_DATA_LEN;
pub const AUTH_TICKET_MAX_BUFFER_LEN: usize =
    AUTH_FRAGMENT_MAX_OFFSET + AUTH_FRAGMENT_MAX_DATA_LEN;
pub const AUTH_MASK_COMPLETE: u32 = 0xFFFF_FFFF;

pub const MAX_SEGMENT_PAYLOAD_LEN: usize = 462;
pub const COMPRESSED_DATA_HEADER_LEN: usize = 28;
pub const COMPRESSED_SEGMENT_HEADER_LEN: usize = 24;
pub const COMPRESSED_END_LEN: usize = 28;
pub const INVALID_TRANSFER_ID: u32 = 0xFFFF_FFFF;

pub const MAX_PBO_DECOMPRESSED_LEN: usize = 0x80_0000;
pub const MAX_PBO_ENTRY_COUNT: usize = 0x8_0000;
pub const MAX_SEGMENTED_TRANSFER_COMPRESSED_LEN: usize = 0x80_0000;
pub const MAX_SEGMENTED_CHANNELS: usize = 4;

/// Checks `flags & 0x08 == 0 && flags & 0x01 != 0` per `0x1408B7CF7..0x1408B7D05`.
#[inline]
pub const fn dispatch_flags_valid(flags: u16) -> bool {
    (flags & DISPATCH_FLAG_MASK) == DISPATCH_FLAG_EXPECTED
}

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

fn read_len_prefixed_bytes<'a>(
    bytes: &'a [u8],
    pos: &mut usize,
) -> Result<&'a [u8], PboPayloadError> {
    let len = read_u32_le(bytes, *pos).ok_or(PboPayloadError::Truncated)? as usize;
    let start = pos.checked_add(4).ok_or(PboPayloadError::LengthOverflow)?;
    let end = start.checked_add(len).ok_or(PboPayloadError::LengthOverflow)?;
    let slice = bytes.get(start..end).ok_or(PboPayloadError::Truncated)?;
    *pos = end;
    Ok(slice)
}

/// Non-secret classification of post-CCCA user-message magics.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PostCccaMagic {
    AuthPlayer,
    DestroyPlayer,
    CompressedData,
    CompressedDataSegment,
    CompressedDataEnd,
}

impl PostCccaMagic {
    pub fn classify(payload: &[u8]) -> Option<Self> {
        match read_u32_le(payload, 0)? {
            MAGIC_AUTH_PLAYER => Some(Self::AuthPlayer),
            MAGIC_DESTROY_PLAYER => Some(Self::DestroyPlayer),
            MAGIC_COMPRESSED_DATA => Some(Self::CompressedData),
            MAGIC_COMPRESSED_DATA_SEGMENT => Some(Self::CompressedDataSegment),
            MAGIC_COMPRESSED_DATA_END => Some(Self::CompressedDataEnd),
            _ => None,
        }
    }

    pub const fn diagnostic_label(self) -> &'static str {
        match self {
            Self::AuthPlayer => "auth_player_ticket_fragment",
            Self::DestroyPlayer => "magic_destroy_player",
            Self::CompressedData => "segmented_data_single",
            Self::CompressedDataSegment => "segmented_data_chunk",
            Self::CompressedDataEnd => "segmented_data_end",
        }
    }
}

// ============================================================================
// 1. 0x0E55B00B (OnAuthPlayer) Ticket Fragmentation & Completed Record Parser
// ============================================================================

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AuthFragmentError {
    InvalidFlags,
    InvalidMagic,
    InvalidPayloadLength,
    OffsetOutOfRange,
    DataLengthOutOfRange,
    LengthMismatch,
    AlreadyCompleted,
    BufferLimitExceeded,
    InvalidCompletedRecord(AuthRecordError),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AuthRecordError {
    TooShort,
    AuxLengthOutOfRange,
    TicketLengthOutOfRange,
    TrailingOrMissingBytes,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub struct AuthTicketFragment<'a> {
    pub frag_offset: u32,
    pub frag_len: u32,
    pub frag_mask: u32,
    data: &'a [u8],
}

// Redacted Debug: never print raw ticket fragment bytes.
impl fmt::Debug for AuthTicketFragment<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AuthTicketFragment")
            .field("frag_offset", &self.frag_offset)
            .field("frag_len", &self.frag_len)
            .field("frag_mask", &format_args!("{:#010x}", self.frag_mask))
            .finish()
    }
}

impl<'a> AuthTicketFragment<'a> {
    pub fn decode(flags: u16, payload: &'a [u8]) -> Result<Self, AuthFragmentError> {
        if !dispatch_flags_valid(flags) {
            return Err(AuthFragmentError::InvalidFlags);
        }
        Self::decode_payload(payload)
    }

    pub fn decode_payload(payload: &'a [u8]) -> Result<Self, AuthFragmentError> {
        let magic = read_u32_le(payload, 0).ok_or(AuthFragmentError::InvalidPayloadLength)?;
        if magic != MAGIC_AUTH_PLAYER {
            return Err(AuthFragmentError::InvalidMagic);
        }
        if !(AUTH_FRAGMENT_HEADER_LEN + 1..=AUTH_FRAGMENT_MAX_PAYLOAD_LEN).contains(&payload.len())
        {
            return Err(AuthFragmentError::InvalidPayloadLength);
        }
        let frag_offset = read_u32_le(payload, 4).ok_or(AuthFragmentError::InvalidPayloadLength)?;
        let frag_len = read_u32_le(payload, 8).ok_or(AuthFragmentError::InvalidPayloadLength)?;
        let frag_mask = read_u32_le(payload, 12).ok_or(AuthFragmentError::InvalidPayloadLength)?;

        if frag_offset as usize > AUTH_FRAGMENT_MAX_OFFSET {
            return Err(AuthFragmentError::OffsetOutOfRange);
        }
        if frag_len == 0 || frag_len as usize > AUTH_FRAGMENT_MAX_DATA_LEN {
            return Err(AuthFragmentError::DataLengthOutOfRange);
        }
        let expected_payload_len = AUTH_FRAGMENT_HEADER_LEN + frag_len as usize;
        if payload.len() != expected_payload_len {
            return Err(AuthFragmentError::LengthMismatch);
        }
        Ok(Self {
            frag_offset,
            frag_len,
            frag_mask,
            data: &payload[AUTH_FRAGMENT_HEADER_LEN..],
        })
    }

    pub fn data(&self) -> &'a [u8] {
        self.data
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub struct CompletedAuthTicket<'a> {
    aux: &'a [u8],
    ticket: &'a [u8],
}

// Redacted Debug: never print raw ticket or aux bytes.
impl fmt::Debug for CompletedAuthTicket<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CompletedAuthTicket")
            .field("aux_len", &self.aux.len())
            .field("ticket_len", &self.ticket.len())
            .finish()
    }
}

impl<'a> CompletedAuthTicket<'a> {
    /// Parses `[aux_len: u32][aux][ticket_len: u32][ticket]` matching `0x1408A8EB6..0x1408A8EED`.
    pub fn parse(bytes: &'a [u8]) -> Result<Self, AuthRecordError> {
        let aux_len = read_u32_le(bytes, 0).ok_or(AuthRecordError::TooShort)? as usize;
        let aux_end = 4usize
            .checked_add(aux_len)
            .filter(|&end| end <= bytes.len())
            .ok_or(AuthRecordError::AuxLengthOutOfRange)?;
        let ticket_len_end = aux_end
            .checked_add(4)
            .filter(|&end| end <= bytes.len())
            .ok_or(AuthRecordError::TicketLengthOutOfRange)?;
        let ticket_len = read_u32_le(bytes, aux_end).ok_or(AuthRecordError::TicketLengthOutOfRange)? as usize;
        let total_end = ticket_len_end
            .checked_add(ticket_len)
            .ok_or(AuthRecordError::TrailingOrMissingBytes)?;
        if total_end != bytes.len() {
            return Err(AuthRecordError::TrailingOrMissingBytes);
        }
        Ok(Self {
            aux: &bytes[4..aux_end],
            ticket: &bytes[ticket_len_end..total_end],
        })
    }

    pub fn aux(&self) -> &'a [u8] {
        self.aux
    }

    pub fn ticket(&self) -> &'a [u8] {
        self.ticket
    }

    pub fn aux_len(&self) -> usize {
        self.aux.len()
    }

    pub fn ticket_len(&self) -> usize {
        self.ticket.len()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TicketAssemblyStatus {
    Pending {
        accumulated_mask: u32,
        len: usize,
    },
    Completed {
        aux_len: usize,
        ticket_len: usize,
        total_len: usize,
    },
    AlreadyComplete {
        total_len: usize,
    },
}

/// Bounded multi-fragment reassembler for `0x0E55B00B` matching `0x1408AF2B0`
/// and `0x1408A8D90`. Zeroes ticket storage on `Drop`.
#[derive(Default)]
pub struct AuthTicketReassembler {
    buf: Vec<u8>,
    mask: u32,
    cleared_after_complete_len: Option<usize>,
}

impl Drop for AuthTicketReassembler {
    fn drop(&mut self) {
        self.buf.fill(0);
    }
}

// Redacted Debug: never print ticket buffer bytes.
impl fmt::Debug for AuthTicketReassembler {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AuthTicketReassembler")
            .field("len", &self.len())
            .field("mask", &format_args!("{:#010x}", self.mask))
            .finish()
    }
}

impl AuthTicketReassembler {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn accumulated_mask(&self) -> u32 {
        self.mask
    }

    pub fn len(&self) -> usize {
        self.cleared_after_complete_len.unwrap_or(self.buf.len())
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn is_complete(&self) -> bool {
        self.mask == AUTH_MASK_COMPLETE
    }

    /// Zeroizes and releases internal ticket storage after extraction while
    /// retaining `is_complete() == true` so late fragments do not reopen assembly.
    pub fn clear_sensitive_bytes(&mut self) {
        if self.mask == AUTH_MASK_COMPLETE && self.cleared_after_complete_len.is_none() {
            self.cleared_after_complete_len = Some(self.buf.len());
        }
        self.buf.fill(0);
        self.buf.clear();
        self.buf.shrink_to_fit();
    }

    /// Inserts one validated `AuthTicketFragment`.
    ///
    /// Once `mask == 0xFFFF_FFFF` is reached, subsequent fragments do not mutate
    /// the completed buffer or mask (hardened against post-completion overwrite).
    pub fn push(&mut self, fragment: AuthTicketFragment<'_>) -> Result<TicketAssemblyStatus, AuthFragmentError> {
        if self.mask == AUTH_MASK_COMPLETE {
            return Ok(TicketAssemblyStatus::AlreadyComplete {
                total_len: self.len(),
            });
        }
        let offset = fragment.frag_offset as usize;
        let end = offset
            .checked_add(fragment.data.len())
            .ok_or(AuthFragmentError::BufferLimitExceeded)?;
        if end > AUTH_TICKET_MAX_BUFFER_LEN {
            return Err(AuthFragmentError::BufferLimitExceeded);
        }
        if end > self.buf.len() {
            self.buf.resize(end, 0);
        }
        self.buf[offset..end].copy_from_slice(fragment.data);
        self.mask |= fragment.frag_mask;
        if self.mask == AUTH_MASK_COMPLETE {
            let parsed = CompletedAuthTicket::parse(&self.buf)
                .map_err(AuthFragmentError::InvalidCompletedRecord)?;
            return Ok(TicketAssemblyStatus::Completed {
                aux_len: parsed.aux_len(),
                ticket_len: parsed.ticket_len(),
                total_len: self.buf.len(),
            });
        }
        Ok(TicketAssemblyStatus::Pending {
            accumulated_mask: self.mask,
            len: self.buf.len(),
        })
    }

    pub fn completed_record(&self) -> Option<Result<CompletedAuthTicket<'_>, AuthRecordError>> {
        (self.mask == AUTH_MASK_COMPLETE && self.cleared_after_complete_len.is_none())
            .then(|| CompletedAuthTicket::parse(&self.buf))
    }
}

/// Owned Steam auth ticket bytes that zeroize on `Drop` and redact `Debug`.
#[derive(Clone, PartialEq, Eq)]
pub struct ZeroizingTicket(Vec<u8>);

impl ZeroizingTicket {
    pub fn new(bytes: Vec<u8>) -> Self {
        Self(bytes)
    }

    pub fn as_slice(&self) -> &[u8] {
        &self.0
    }

    pub fn len(&self) -> usize {
        self.0.len()
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

impl Drop for ZeroizingTicket {
    fn drop(&mut self) {
        self.0.fill(0);
    }
}

impl fmt::Debug for ZeroizingTicket {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ZeroizingTicket")
            .field("len", &self.0.len())
            .finish()
    }
}

/// Parses `aux` per `_strtoui64(aux, NULL, 10)` at `0x140905FBC..0x140906008`:
/// trims trailing `\0` byte(s), requires strict non-empty ASCII base-10 digits,
/// and requires `steam_id > 0`.
pub fn parse_aux_steam_id(mut aux: &[u8]) -> Option<u64> {
    while let Some(0) = aux.last().copied() {
        aux = &aux[..aux.len() - 1];
    }
    if aux.is_empty() || !aux.iter().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let text = core::str::from_utf8(aux).ok()?;
    text.parse::<u64>().ok().filter(|&id| id > 0)
}

// ============================================================================
// 1b. Post-0x0CCC1542(0) Game Messages (PlayerLogin enum=2, Hostname enum=0x59)
// ============================================================================

#[inline]
pub fn encode_uleb128(mut value: u32, out: &mut Vec<u8>) {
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GameMessageDecodeError {
    Truncated,
    VarintOverflow,
    InvalidUtf8,
    TrailingBytes,
    UnexpectedMessageId { expected: u32, actual: u32 },
    InvalidFieldValue,
    TooManyItems,
}

pub const MAX_NETWORK_MESSAGE_BATCH_ITEMS: usize = 256;

/// Decodes an unsigned 32-bit LEB128 varint matching DayZ `ReadInt`.
#[inline]
pub fn decode_uleb128(bytes: &[u8], pos: &mut usize) -> Result<u32, GameMessageDecodeError> {
    let mut result = 0u32;
    let mut shift = 0u32;
    loop {
        let &byte = bytes.get(*pos).ok_or(GameMessageDecodeError::Truncated)?;
        *pos += 1;
        if shift >= 28 && (byte & 0xF0) != 0 {
            return Err(GameMessageDecodeError::VarintOverflow);
        }
        result |= u32::from(byte & 0x7F) << shift;
        if byte & 0x80 == 0 {
            return Ok(result);
        }
        shift += 7;
        if shift > 28 {
            return Err(GameMessageDecodeError::VarintOverflow);
        }
    }
}

/// DayZ `WriteInt` (`0x140897DF0`) zigzag mapping: `v >= 0 ? (v << 1) : ((-v) << 1) | 1`.
#[inline]
pub fn encode_dayz_zigzag(value: i32) -> u32 {
    if value >= 0 {
        (value as u32) << 1
    } else {
        (value.unsigned_abs() << 1) | 1
    }
}

/// Inverse of `encode_dayz_zigzag`.
#[inline]
pub fn decode_dayz_zigzag(raw: u32) -> i32 {
    let mag = (raw >> 1) as i32;
    if raw & 1 != 0 {
        mag.wrapping_neg()
    } else {
        mag
    }
}

pub fn encode_rstring(s: &str, out: &mut Vec<u8>) -> Result<(), GameMessageEncodeError> {
    if s.as_bytes().contains(&0) {
        return Err(GameMessageEncodeError::InteriorNul);
    }
    out.extend_from_slice(s.as_bytes());
    out.push(0);
    Ok(())
}

pub fn decode_rstring<'a>(
    bytes: &'a [u8],
    pos: &mut usize,
) -> Result<&'a str, GameMessageDecodeError> {
    let rest = bytes.get(*pos..).ok_or(GameMessageDecodeError::Truncated)?;
    let nul = rest
        .iter()
        .position(|&b| b == 0)
        .ok_or(GameMessageDecodeError::Truncated)?;
    let slice = &rest[..nul];
    let text = core::str::from_utf8(slice).map_err(|_| GameMessageDecodeError::InvalidUtf8)?;
    *pos += nul + 1;
    Ok(text)
}

/// Decodes a `NetworkMessageBatch` (`eid = 3` = `ULEB128(3)` + `ULEB128(count)` + `items`).
pub fn decode_network_message_batch<T, F>(
    bytes: &[u8],
    mut decode_item: F,
) -> Result<Vec<T>, GameMessageDecodeError>
where
    F: FnMut(&[u8], &mut usize) -> Result<T, GameMessageDecodeError>,
{
    let mut pos = 0usize;
    let eid = decode_uleb128(bytes, &mut pos)?;
    if eid != 3 {
        return Err(GameMessageDecodeError::UnexpectedMessageId {
            expected: 3,
            actual: eid,
        });
    }
    let count = decode_uleb128(bytes, &mut pos)? as usize;
    if count > MAX_NETWORK_MESSAGE_BATCH_ITEMS {
        return Err(GameMessageDecodeError::TooManyItems);
    }
    let mut items = Vec::with_capacity(count.min(32));
    for _ in 0..count {
        items.push(decode_item(bytes, &mut pos)?);
    }
    if pos != bytes.len() {
        return Err(GameMessageDecodeError::TrailingBytes);
    }
    Ok(items)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GameMessageEncodeError {
    InvalidPlayerId,
    InteriorNul,
    NonFiniteFloat,
    TooManyItems,
    LengthExceeded,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PlayerStateMessage {
    pub client_state: u32,
}

pub type ClientStateMessage = PlayerStateMessage;

impl PlayerStateMessage {
    /// Encodes `enum = 5` (`PlayerState` / `ClientState`) matching `.423`
    /// (`0x1408886D0..0x14088874E`, 1 field `clientState(2,1)`, no optional bitmask):
    /// `ULEB128(5)` + `ULEB128(client_state)` (`client_state = 3` -> `[0x05, 0x03]`).
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(6);
        self.encode_into(&mut out);
        out
    }

    pub fn encode_into(&self, out: &mut Vec<u8>) {
        encode_uleb128(5, out);
        encode_uleb128(self.client_state, out);
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, GameMessageDecodeError> {
        let mut pos = 0usize;
        let msg = Self::decode_at(bytes, &mut pos)?;
        if pos != bytes.len() {
            return Err(GameMessageDecodeError::TrailingBytes);
        }
        Ok(msg)
    }

    pub fn decode_at(bytes: &[u8], pos: &mut usize) -> Result<Self, GameMessageDecodeError> {
        let eid = decode_uleb128(bytes, pos)?;
        if eid != 5 {
            return Err(GameMessageDecodeError::UnexpectedMessageId {
                expected: 5,
                actual: eid,
            });
        }
        let client_state = decode_uleb128(bytes, pos)?;
        Ok(Self { client_state })
    }
}

/// `ServerState` (`eid = 4`), `0x14088FB80..0x14088FBFE`, 1 field `serverState(2,1)`, no bitmask.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ServerStateMessage {
    pub server_state: u32,
}

impl ServerStateMessage {
    pub const EID: u32 = 4;

    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(6);
        self.encode_into(&mut out);
        out
    }

    pub fn encode_into(&self, out: &mut Vec<u8>) {
        encode_uleb128(Self::EID, out);
        encode_uleb128(self.server_state, out);
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, GameMessageDecodeError> {
        let mut pos = 0usize;
        let msg = Self::decode_at(bytes, &mut pos)?;
        if pos != bytes.len() {
            return Err(GameMessageDecodeError::TrailingBytes);
        }
        Ok(msg)
    }

    pub fn decode_at(bytes: &[u8], pos: &mut usize) -> Result<Self, GameMessageDecodeError> {
        let eid = decode_uleb128(bytes, pos)?;
        if eid != Self::EID {
            return Err(GameMessageDecodeError::UnexpectedMessageId {
                expected: Self::EID,
                actual: eid,
            });
        }
        let server_state = decode_uleb128(bytes, pos)?;
        Ok(Self { server_state })
    }
}

/// `PlayerClientState` (`eid = 6`): `dpnid(2,0)` (`i32` LE) + `clientState(2,1)` (`ULEB128`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PlayerClientStateMessage {
    pub dpnid: i32,
    pub client_state: u32,
}

impl PlayerClientStateMessage {
    pub const EID: u32 = 6;

    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(10);
        self.encode_into(&mut out);
        out
    }

    pub fn encode_into(&self, out: &mut Vec<u8>) {
        encode_uleb128(Self::EID, out);
        out.extend_from_slice(&self.dpnid.to_le_bytes());
        encode_uleb128(self.client_state, out);
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, GameMessageDecodeError> {
        let mut pos = 0usize;
        let msg = Self::decode_at(bytes, &mut pos)?;
        if pos != bytes.len() {
            return Err(GameMessageDecodeError::TrailingBytes);
        }
        Ok(msg)
    }

    pub fn decode_at(bytes: &[u8], pos: &mut usize) -> Result<Self, GameMessageDecodeError> {
        let eid = decode_uleb128(bytes, pos)?;
        if eid != Self::EID {
            return Err(GameMessageDecodeError::UnexpectedMessageId {
                expected: Self::EID,
                actual: eid,
            });
        }
        let dpnid = decode_i32_le(bytes, pos)?;
        let client_state = decode_uleb128(bytes, pos)?;
        Ok(Self {
            dpnid,
            client_state,
        })
    }
}

#[inline]
fn decode_bool(bytes: &[u8], pos: &mut usize) -> Result<bool, GameMessageDecodeError> {
    let &b = bytes.get(*pos).ok_or(GameMessageDecodeError::Truncated)?;
    *pos += 1;
    Ok(b != 0)
}

#[inline]
fn decode_u32_le(bytes: &[u8], pos: &mut usize) -> Result<u32, GameMessageDecodeError> {
    let end = pos
        .checked_add(4)
        .ok_or(GameMessageDecodeError::Truncated)?;
    let slice = bytes
        .get(*pos..end)
        .ok_or(GameMessageDecodeError::Truncated)?;
    *pos = end;
    Ok(u32::from_le_bytes(slice.try_into().unwrap()))
}

#[inline]
fn decode_i32_le(bytes: &[u8], pos: &mut usize) -> Result<i32, GameMessageDecodeError> {
    Ok(i32::from_le_bytes(decode_u32_le(bytes, pos)?.to_le_bytes()))
}

#[inline]
fn decode_u64_le(bytes: &[u8], pos: &mut usize) -> Result<u64, GameMessageDecodeError> {
    let end = pos
        .checked_add(8)
        .ok_or(GameMessageDecodeError::Truncated)?;
    let slice = bytes
        .get(*pos..end)
        .ok_or(GameMessageDecodeError::Truncated)?;
    *pos = end;
    Ok(u64::from_le_bytes(slice.try_into().unwrap()))
}

#[inline]
fn decode_f32_le(bytes: &[u8], pos: &mut usize) -> Result<f32, GameMessageDecodeError> {
    Ok(f32::from_le_bytes(decode_u32_le(bytes, pos)?.to_le_bytes()))
}

fn encode_byte_array(
    bytes: &[u8],
    max_len: usize,
    out: &mut Vec<u8>,
) -> Result<(), GameMessageEncodeError> {
    if bytes.len() > max_len {
        return Err(GameMessageEncodeError::LengthExceeded);
    }
    encode_uleb128(bytes.len() as u32, out);
    out.extend_from_slice(bytes);
    Ok(())
}

#[inline]
fn decode_byte_array_ref<'a>(
    bytes: &'a [u8],
    pos: &mut usize,
    max_len: usize,
) -> Result<&'a [u8], GameMessageDecodeError> {
    let len = decode_uleb128(bytes, pos)? as usize;
    if len > max_len {
        return Err(GameMessageDecodeError::TooManyItems);
    }
    let end = pos
        .checked_add(len)
        .ok_or(GameMessageDecodeError::Truncated)?;
    let slice = bytes
        .get(*pos..end)
        .ok_or(GameMessageDecodeError::Truncated)?;
    *pos = end;
    Ok(slice)
}

#[inline]
fn skip_len_prefixed_bytes(bytes: &[u8], pos: &mut usize) -> Result<(), GameMessageDecodeError> {
    let _ = decode_byte_array_ref(bytes, pos, MAX_PBO_DECOMPRESSED_LEN)?;
    Ok(())
}

#[inline]
fn skip_rstring_comp2(bytes: &[u8], pos: &mut usize) -> Result<(), GameMessageDecodeError> {
    if decode_uleb128(bytes, pos)? == 0 {
        skip_cstring(bytes, pos)?;
    }
    Ok(())
}

#[inline]
fn skip_fixed_bytes(
    bytes: &[u8],
    pos: &mut usize,
    len: usize,
) -> Result<(), GameMessageDecodeError> {
    let end = pos
        .checked_add(len)
        .ok_or(GameMessageDecodeError::Truncated)?;
    if end > bytes.len() {
        return Err(GameMessageDecodeError::Truncated);
    }
    *pos = end;
    Ok(())
}

#[inline]
fn skip_uleb128_u64(bytes: &[u8], pos: &mut usize) -> Result<u64, GameMessageDecodeError> {
    let mut result = 0u64;
    let mut shift = 0u32;
    loop {
        let &byte = bytes.get(*pos).ok_or(GameMessageDecodeError::Truncated)?;
        *pos += 1;
        if shift >= 63 && (byte & 0xFE) != 0 {
            return Err(GameMessageDecodeError::VarintOverflow);
        }
        result |= u64::from(byte & 0x7F) << shift;
        if byte & 0x80 == 0 {
            return Ok(result);
        }
        shift += 7;
        if shift > 63 {
            return Err(GameMessageDecodeError::VarintOverflow);
        }
    }
}

#[inline]
fn read_presence_mask_u64(
    bytes: &[u8],
    pos: &mut usize,
    bit_count: usize,
) -> Result<u64, GameMessageDecodeError> {
    if bit_count > 64 {
        return Err(GameMessageDecodeError::InvalidFieldValue);
    }
    if bit_count == 0 { return Ok(0); }
    let max_bytes = bit_count.div_ceil(7);
    let mut mask = 0u64;
    for i in 0..max_bytes {
        let &byte = bytes.get(*pos).ok_or(GameMessageDecodeError::Truncated)?;
        *pos += 1;
        let low = byte & 0x7F;
        if low != 0 {
            let shift = i * 7;
            let valid_bits = bit_count.saturating_sub(shift);
            if valid_bits < 7 && (low >> valid_bits) != 0 {
                return Err(GameMessageDecodeError::InvalidFieldValue);
            }
            mask |= u64::from(low) << shift;
        }
        if (byte & 0x80) == 0 {
            return Ok(mask);
        }
    }
    Err(GameMessageDecodeError::InvalidFieldValue)
}

#[inline]
fn skip_cstring(bytes: &[u8], pos: &mut usize) -> Result<(), GameMessageDecodeError> {
    let rest = bytes.get(*pos..).ok_or(GameMessageDecodeError::Truncated)?;
    let nul = rest
        .iter()
        .position(|&b| b == 0)
        .ok_or(GameMessageDecodeError::Truncated)?;
    let advance = nul
        .checked_add(1)
        .ok_or(GameMessageDecodeError::TooManyItems)?;
    if advance > MAX_PBO_DECOMPRESSED_LEN {
        return Err(GameMessageDecodeError::TooManyItems);
    }
    *pos = pos
        .checked_add(advance)
        .ok_or(GameMessageDecodeError::Truncated)?;
    Ok(())
}

fn decode_byte_array(
    bytes: &[u8],
    pos: &mut usize,
    max_len: usize,
) -> Result<Vec<u8>, GameMessageDecodeError> {
    Ok(decode_byte_array_ref(bytes, pos, max_len)?.to_vec())
}

/// `NMT[30]` (`SizedRString`, `0x140867F90` / cli `0x14091A180`): `ULEB128(size)` + NUL-terminated string.
pub fn encode_nmt30_rstring(
    size: u32,
    text: &str,
    out: &mut Vec<u8>,
) -> Result<(), GameMessageEncodeError> {
    encode_uleb128(size, out);
    encode_rstring(text, out)
}

pub fn decode_nmt30_rstring<'a>(
    bytes: &'a [u8],
    pos: &mut usize,
) -> Result<(u32, &'a str), GameMessageDecodeError> {
    let size = decode_uleb128(bytes, pos)?;
    let text = decode_rstring(bytes, pos)?;
    Ok((size, text))
}

const FMT9_OFFSET: f32 = -core::f32::consts::PI;
const FMT9_SCALE: f32 = 1.0_f32 / (2.0 * core::f32::consts::PI);

/// Quantized angle `WriteFloat(fmt=9)` matching `0x140868390` (`[-PI, PI]` -> DayZ zigzag + ULEB128).
pub fn encode_float_fmt9(value: f32, out: &mut Vec<u8>) -> Result<(), GameMessageEncodeError> {
    if !value.is_finite() {
        return Err(GameMessageEncodeError::NonFiniteFloat);
    }
    let q = ((value - FMT9_OFFSET) * FMT9_SCALE * 254.0 - 127.0)
        .round()
        .clamp(i32::MIN as f32, i32::MAX as f32) as i32;
    encode_uleb128(encode_dayz_zigzag(q), out);
    Ok(())
}

pub fn decode_float_fmt9(bytes: &[u8], pos: &mut usize) -> Result<f32, GameMessageDecodeError> {
    let q = decode_dayz_zigzag(decode_uleb128(bytes, pos)?) as f32;
    Ok(((q + 127.0) / (254.0 * FMT9_SCALE)) + FMT9_OFFSET)
}

/// `CreateIdentity` (`eid = 10`, `0x14088DDC0..0x14088E71D`, 16 fields):
/// `dpnid(2,0), playerid(2,0), steamID(3,0), steamSessionTicket(7,0), id(5,0), plainID(5,0),`
/// `name(5,0), plainName(5,0), face(5,0), speaker(5,0), pitch(4,0), fullname(5,0),`
/// `filesCount(2,1), clientState(2,0), version(2,0), build(2,0)`.
/// Raw `steam_session_ticket` bytes are zeroized on `Drop` and redacted in `Debug`.
#[derive(Clone, PartialEq)]
pub struct CreateIdentityMessage {
    pub dpnid: i32,
    pub playerid: i32,
    pub steam_id: u64,
    pub steam_session_ticket: ZeroizingTicket,
    pub id: String,
    pub plain_id: String,
    pub name: String,
    pub plain_name: String,
    pub face: String,
    pub speaker: String,
    pub pitch: f32,
    pub fullname: String,
    pub files_count: u32,
    pub client_state: u32,
    pub version: u32,
    pub build: u32,
}

impl fmt::Debug for CreateIdentityMessage {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CreateIdentityMessage")
            .field("dpnid", &self.dpnid)
            .field("playerid", &self.playerid)
            .field("steam_id", &self.steam_id)
            .field("steam_session_ticket_len", &self.steam_session_ticket.len())
            .field("id", &self.id)
            .field("plain_id", &self.plain_id)
            .field("name", &self.name)
            .field("plain_name", &self.plain_name)
            .field("face", &self.face)
            .field("speaker", &self.speaker)
            .field("pitch", &self.pitch)
            .field("fullname", &self.fullname)
            .field("files_count", &self.files_count)
            .field("client_state", &self.client_state)
            .field("version", &self.version)
            .field("build", &self.build)
            .finish()
    }
}

impl CreateIdentityMessage {
    pub const EID: u32 = 10;

    pub fn encode(&self) -> Result<Vec<u8>, GameMessageEncodeError> {
        let mut out =
            Vec::with_capacity(96 + self.steam_session_ticket.len() + self.fullname.len());
        self.encode_into(&mut out)?;
        Ok(out)
    }

    pub fn encode_into(&self, out: &mut Vec<u8>) -> Result<(), GameMessageEncodeError> {
        if !self.pitch.is_finite() {
            return Err(GameMessageEncodeError::NonFiniteFloat);
        }
        encode_uleb128(Self::EID, out);
        out.extend_from_slice(&self.dpnid.to_le_bytes());
        out.extend_from_slice(&self.playerid.to_le_bytes());
        out.extend_from_slice(&self.steam_id.to_le_bytes());
        encode_byte_array(
            self.steam_session_ticket.as_slice(),
            AUTH_TICKET_MAX_BUFFER_LEN,
            out,
        )?;
        encode_rstring(&self.id, out)?;
        encode_rstring(&self.plain_id, out)?;
        encode_rstring(&self.name, out)?;
        encode_rstring(&self.plain_name, out)?;
        encode_rstring(&self.face, out)?;
        encode_rstring(&self.speaker, out)?;
        out.extend_from_slice(&self.pitch.to_le_bytes());
        encode_rstring(&self.fullname, out)?;
        encode_uleb128(self.files_count, out);
        out.extend_from_slice(&self.client_state.to_le_bytes());
        out.extend_from_slice(&self.version.to_le_bytes());
        out.extend_from_slice(&self.build.to_le_bytes());
        Ok(())
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, GameMessageDecodeError> {
        let mut pos = 0usize;
        let msg = Self::decode_at(bytes, &mut pos)?;
        if pos != bytes.len() {
            return Err(GameMessageDecodeError::TrailingBytes);
        }
        Ok(msg)
    }

    pub fn decode_at(bytes: &[u8], pos: &mut usize) -> Result<Self, GameMessageDecodeError> {
        Ok(CreateIdentityRef::decode_at(bytes, pos)?.to_owned())
    }
}

/// Borrowed Steam auth ticket slice with redacted `Debug` (never prints ticket bytes).
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct RedactedTicketRef<'a>(&'a [u8]);

impl<'a> RedactedTicketRef<'a> {
    pub fn as_slice(&self) -> &'a [u8] {
        self.0
    }

    pub fn len(&self) -> usize {
        self.0.len()
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

impl fmt::Debug for RedactedTicketRef<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RedactedTicketRef")
            .field("len", &self.0.len())
            .finish()
    }
}

/// Zero-copy borrowed view of `CreateIdentity` (`eid = 10`).
#[derive(Clone, Copy, PartialEq)]
pub struct CreateIdentityRef<'a> {
    pub dpnid: i32,
    pub playerid: i32,
    pub steam_id: u64,
    pub steam_session_ticket: RedactedTicketRef<'a>,
    pub id: &'a str,
    pub plain_id: &'a str,
    pub name: &'a str,
    pub plain_name: &'a str,
    pub face: &'a str,
    pub speaker: &'a str,
    pub pitch: f32,
    pub fullname: &'a str,
    pub files_count: u32,
    pub client_state: u32,
    pub version: u32,
    pub build: u32,
}

impl fmt::Debug for CreateIdentityRef<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CreateIdentityRef")
            .field("dpnid", &self.dpnid)
            .field("playerid", &self.playerid)
            .field("steam_id", &self.steam_id)
            .field("steam_session_ticket_len", &self.steam_session_ticket.len())
            .field("id", &self.id)
            .field("plain_id", &self.plain_id)
            .field("name", &self.name)
            .field("plain_name", &self.plain_name)
            .field("face", &self.face)
            .field("speaker", &self.speaker)
            .field("pitch", &self.pitch)
            .field("fullname", &self.fullname)
            .field("files_count", &self.files_count)
            .field("client_state", &self.client_state)
            .field("version", &self.version)
            .field("build", &self.build)
            .finish()
    }
}

impl<'a> CreateIdentityRef<'a> {
    pub fn decode(bytes: &'a [u8]) -> Result<Self, GameMessageDecodeError> {
        let mut pos = 0usize;
        let msg = Self::decode_at(bytes, &mut pos)?;
        if pos != bytes.len() {
            return Err(GameMessageDecodeError::TrailingBytes);
        }
        Ok(msg)
    }

    pub fn decode_at(bytes: &'a [u8], pos: &mut usize) -> Result<Self, GameMessageDecodeError> {
        let eid = decode_uleb128(bytes, pos)?;
        if eid != CreateIdentityMessage::EID {
            return Err(GameMessageDecodeError::UnexpectedMessageId {
                expected: CreateIdentityMessage::EID,
                actual: eid,
            });
        }
        let dpnid = decode_i32_le(bytes, pos)?;
        let playerid = decode_i32_le(bytes, pos)?;
        let steam_id = decode_u64_le(bytes, pos)?;
        let ticket = RedactedTicketRef(decode_byte_array_ref(
            bytes,
            pos,
            AUTH_TICKET_MAX_BUFFER_LEN,
        )?);
        let id = decode_rstring(bytes, pos)?;
        let plain_id = decode_rstring(bytes, pos)?;
        let name = decode_rstring(bytes, pos)?;
        let plain_name = decode_rstring(bytes, pos)?;
        let face = decode_rstring(bytes, pos)?;
        let speaker = decode_rstring(bytes, pos)?;
        let pitch = decode_f32_le(bytes, pos)?;
        let fullname = decode_rstring(bytes, pos)?;
        let files_count = decode_uleb128(bytes, pos)?;
        let client_state = decode_u32_le(bytes, pos)?;
        let version = decode_u32_le(bytes, pos)?;
        let build = decode_u32_le(bytes, pos)?;
        Ok(Self {
            dpnid,
            playerid,
            steam_id,
            steam_session_ticket: ticket,
            id,
            plain_id,
            name,
            plain_name,
            face,
            speaker,
            pitch,
            fullname,
            files_count,
            client_state,
            version,
            build,
        })
    }

    pub fn to_owned(&self) -> CreateIdentityMessage {
        CreateIdentityMessage {
            dpnid: self.dpnid,
            playerid: self.playerid,
            steam_id: self.steam_id,
            steam_session_ticket: ZeroizingTicket::new(self.steam_session_ticket.as_slice().to_vec()),
            id: self.id.to_owned(),
            plain_id: self.plain_id.to_owned(),
            name: self.name.to_owned(),
            plain_name: self.plain_name.to_owned(),
            face: self.face.to_owned(),
            speaker: self.speaker.to_owned(),
            pitch: self.pitch,
            fullname: self.fullname.to_owned(),
            files_count: self.files_count,
            client_state: self.client_state,
            version: self.version,
            build: self.build,
        }
    }
}

/// `ChatMessage` (`eid = 12`, `0x140888420..0x1408886c9`):
/// `channel(2,2)` ZigZag, `quality(4,0)` f32 LE, `name(5,0)` CStr, `text(5,0)` CStr.
#[derive(Debug, Clone, PartialEq)]
pub struct ChatMessage {
    pub channel: i32,
    pub quality: f32,
    pub sender: String,
    pub text: String,
}

impl ChatMessage {
    pub const EID: u32 = 12;

    pub fn encode(&self) -> Result<Vec<u8>, GameMessageEncodeError> {
        let mut out = Vec::with_capacity(16 + self.sender.len() + self.text.len());
        self.encode_into(&mut out)?;
        Ok(out)
    }

    pub fn encode_into(&self, out: &mut Vec<u8>) -> Result<(), GameMessageEncodeError> {
        if !self.quality.is_finite() {
            return Err(GameMessageEncodeError::NonFiniteFloat);
        }
        encode_uleb128(Self::EID, out);
        encode_uleb128(encode_dayz_zigzag(self.channel), out);
        out.extend_from_slice(&self.quality.to_le_bytes());
        encode_rstring(&self.sender, out)?;
        encode_rstring(&self.text, out)?;
        Ok(())
    }

    pub fn decode_at(bytes: &[u8], pos: &mut usize) -> Result<Self, GameMessageDecodeError> {
        Ok(ChatMessageRef::decode_at(bytes, pos)?.to_owned())
    }
}

/// Zero-copy borrowed view of `ChatMessage` (`eid = 12`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ChatMessageRef<'a> {
    pub channel: i32,
    pub quality: f32,
    pub sender: &'a str,
    pub text: &'a str,
}

impl<'a> ChatMessageRef<'a> {
    pub fn decode(bytes: &'a [u8]) -> Result<Self, GameMessageDecodeError> {
        let mut pos = 0usize;
        let msg = Self::decode_at(bytes, &mut pos)?;
        if pos != bytes.len() {
            return Err(GameMessageDecodeError::TrailingBytes);
        }
        Ok(msg)
    }

    pub fn decode_at(bytes: &'a [u8], pos: &mut usize) -> Result<Self, GameMessageDecodeError> {
        let eid = decode_uleb128(bytes, pos)?;
        if eid != ChatMessage::EID {
            return Err(GameMessageDecodeError::UnexpectedMessageId {
                expected: ChatMessage::EID,
                actual: eid,
            });
        }
        let channel = decode_dayz_zigzag(decode_uleb128(bytes, pos)?);
        let quality = decode_f32_le(bytes, pos)?;
        let sender = decode_rstring(bytes, pos)?;
        let text = decode_rstring(bytes, pos)?;
        Ok(Self {
            channel,
            quality,
            sender,
            text,
        })
    }

    pub fn to_owned(&self) -> ChatMessage {
        ChatMessage {
            channel: self.channel,
            quality: self.quality,
            sender: self.sender.to_owned(),
            text: self.text.to_owned(),
        }
    }
}

/// `MissionHeader` (`eid = 20`, 29 registered fields `[00]..[28]`, `comp = 0`, no bitmask)
/// matching `DayZServer_x64.exe!0x14088CAA0..0x14088D765` and `DayZ_x64.exe!0x140940750..0x140941415`.
#[derive(Debug, Clone, PartialEq)]
pub struct MissionHeaderMessage {
    pub game_type: String,
    pub island: String,
    pub name_size: u32,
    pub name: String,
    pub description_size: u32,
    pub description: String,
    pub file_name: String,
    pub file_dir: String,
    pub file_size_l: u32,
    pub file_size_h: u32,
    pub file_crc: u32,
    pub create_players: bool,
    pub disabled_ai: bool,
    pub update_only: bool,
    pub add_ons: Vec<String>,
    pub estimated_end_time: u32,
    pub force_camera_type: u32,
    pub disable_crosshair: u32,
    pub enabled_mouse_and_keyboard: u32,
    pub environment_time_mul: f32,
    pub environment_night_time_mul: f32,
    pub random_seed: u32,
    pub default_visibility: f32,
    pub default_object_view_distance: f32,
    pub ping_warning: u32,
    pub ping_critical: u32,
    pub server_fps_warning: f32,
    pub maximum_client_inputs: u32,
    pub enable_new_car_networking: bool,
    pub enable_ragdolls: u32,
    pub logout_after_cancel_timeout: u32,
}

impl MissionHeaderMessage {
    pub const EID: u32 = 20;

    /// Minimal ChernarusPlus `MissionHeader` values from `STAGE4_WIRE_ADDENDUM.md` §4.1.
    pub fn minimal_chernarus_plus() -> Self {
        Self {
            game_type: "Coop".to_owned(),
            island: "ChernarusPlus".to_owned(),
            name_size: 0,
            name: "DayZ".to_owned(),
            description_size: 0,
            description: String::new(),
            file_name: "dayzOffline.ChernarusPlus".to_owned(),
            file_dir: "mpmissions".to_owned(),
            file_size_l: 0,
            file_size_h: 0,
            file_crc: 0,
            create_players: true,
            disabled_ai: false,
            update_only: false,
            add_ons: Vec::new(),
            estimated_end_time: 0x8000_0001,
            force_camera_type: 0,
            disable_crosshair: 0,
            enabled_mouse_and_keyboard: 0,
            environment_time_mul: 1.0,
            environment_night_time_mul: 1.0,
            random_seed: 0,
            default_visibility: 1375.0,
            default_object_view_distance: 1375.0,
            ping_warning: 200,
            ping_critical: 250,
            server_fps_warning: 15.0,
            maximum_client_inputs: 0,
            enable_new_car_networking: true,
            enable_ragdolls: 0,
            logout_after_cancel_timeout: 0,
        }
    }

    pub fn encode(&self) -> Result<Vec<u8>, GameMessageEncodeError> {
        let mut out = Vec::with_capacity(160);
        self.encode_into(&mut out)?;
        Ok(out)
    }

    pub fn encode_into(&self, out: &mut Vec<u8>) -> Result<(), GameMessageEncodeError> {
        for f in [
            self.environment_time_mul,
            self.environment_night_time_mul,
            self.default_visibility,
            self.default_object_view_distance,
            self.server_fps_warning,
        ] {
            if !f.is_finite() {
                return Err(GameMessageEncodeError::NonFiniteFloat);
            }
        }
        if self.add_ons.len() > MAX_NETWORK_MESSAGE_BATCH_ITEMS {
            return Err(GameMessageEncodeError::TooManyItems);
        }
        encode_uleb128(Self::EID, out);
        encode_rstring(&self.game_type, out)?;
        encode_rstring(&self.island, out)?;
        encode_nmt30_rstring(self.name_size, &self.name, out)?;
        encode_nmt30_rstring(self.description_size, &self.description, out)?;
        encode_rstring(&self.file_name, out)?;
        encode_rstring(&self.file_dir, out)?;
        out.extend_from_slice(&self.file_size_l.to_le_bytes());
        out.extend_from_slice(&self.file_size_h.to_le_bytes());
        out.extend_from_slice(&self.file_crc.to_le_bytes());
        out.push(u8::from(self.create_players));
        out.push(u8::from(self.disabled_ai));
        out.push(u8::from(self.update_only));
        encode_uleb128(self.add_ons.len() as u32, out);
        for addon in &self.add_ons {
            encode_rstring(addon, out)?;
        }
        out.extend_from_slice(&self.estimated_end_time.to_le_bytes());
        out.extend_from_slice(&self.force_camera_type.to_le_bytes());
        out.extend_from_slice(&self.disable_crosshair.to_le_bytes());
        out.extend_from_slice(&self.enabled_mouse_and_keyboard.to_le_bytes());
        out.extend_from_slice(&self.environment_time_mul.to_le_bytes());
        out.extend_from_slice(&self.environment_night_time_mul.to_le_bytes());
        out.extend_from_slice(&self.random_seed.to_le_bytes());
        out.extend_from_slice(&self.default_visibility.to_le_bytes());
        out.extend_from_slice(&self.default_object_view_distance.to_le_bytes());
        out.extend_from_slice(&self.ping_warning.to_le_bytes());
        out.extend_from_slice(&self.ping_critical.to_le_bytes());
        out.extend_from_slice(&self.server_fps_warning.to_le_bytes());
        out.extend_from_slice(&self.maximum_client_inputs.to_le_bytes());
        out.push(u8::from(self.enable_new_car_networking));
        out.extend_from_slice(&self.enable_ragdolls.to_le_bytes());
        out.extend_from_slice(&self.logout_after_cancel_timeout.to_le_bytes());
        Ok(())
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, GameMessageDecodeError> {
        let mut pos = 0usize;
        let msg = Self::decode_at(bytes, &mut pos)?;
        if pos != bytes.len() {
            return Err(GameMessageDecodeError::TrailingBytes);
        }
        Ok(msg)
    }

    pub fn decode_at(bytes: &[u8], pos: &mut usize) -> Result<Self, GameMessageDecodeError> {
        let eid = decode_uleb128(bytes, pos)?;
        if eid != Self::EID {
            return Err(GameMessageDecodeError::UnexpectedMessageId {
                expected: Self::EID,
                actual: eid,
            });
        }
        let game_type = decode_rstring(bytes, pos)?.to_owned();
        let island = decode_rstring(bytes, pos)?.to_owned();
        let (name_size, name) = decode_nmt30_rstring(bytes, pos)?;
        let (description_size, description) = decode_nmt30_rstring(bytes, pos)?;
        let file_name = decode_rstring(bytes, pos)?.to_owned();
        let file_dir = decode_rstring(bytes, pos)?.to_owned();
        let file_size_l = decode_u32_le(bytes, pos)?;
        let file_size_h = decode_u32_le(bytes, pos)?;
        let file_crc = decode_u32_le(bytes, pos)?;
        let create_players = decode_bool(bytes, pos)?;
        let disabled_ai = decode_bool(bytes, pos)?;
        let update_only = decode_bool(bytes, pos)?;
        let addon_count = decode_uleb128(bytes, pos)? as usize;
        if addon_count > MAX_NETWORK_MESSAGE_BATCH_ITEMS {
            return Err(GameMessageDecodeError::TooManyItems);
        }
        let mut add_ons = Vec::with_capacity(addon_count.min(32));
        for _ in 0..addon_count {
            add_ons.push(decode_rstring(bytes, pos)?.to_owned());
        }
        let estimated_end_time = decode_u32_le(bytes, pos)?;
        let force_camera_type = decode_u32_le(bytes, pos)?;
        let disable_crosshair = decode_u32_le(bytes, pos)?;
        let enabled_mouse_and_keyboard = decode_u32_le(bytes, pos)?;
        let environment_time_mul = decode_f32_le(bytes, pos)?;
        let environment_night_time_mul = decode_f32_le(bytes, pos)?;
        let random_seed = decode_u32_le(bytes, pos)?;
        let default_visibility = decode_f32_le(bytes, pos)?;
        let default_object_view_distance = decode_f32_le(bytes, pos)?;
        let ping_warning = decode_u32_le(bytes, pos)?;
        let ping_critical = decode_u32_le(bytes, pos)?;
        let server_fps_warning = decode_f32_le(bytes, pos)?;
        let maximum_client_inputs = decode_u32_le(bytes, pos)?;
        let enable_new_car_networking = decode_bool(bytes, pos)?;
        let enable_ragdolls = decode_u32_le(bytes, pos)?;
        let logout_after_cancel_timeout = decode_u32_le(bytes, pos)?;
        Ok(Self {
            game_type,
            island,
            name_size,
            name: name.to_owned(),
            description_size,
            description: description.to_owned(),
            file_name,
            file_dir,
            file_size_l,
            file_size_h,
            file_crc,
            create_players,
            disabled_ai,
            update_only,
            add_ons,
            estimated_end_time,
            force_camera_type,
            disable_crosshair,
            enabled_mouse_and_keyboard,
            environment_time_mul,
            environment_night_time_mul,
            random_seed,
            default_visibility,
            default_object_view_distance,
            ping_warning,
            ping_critical,
            server_fps_warning,
            maximum_client_inputs,
            enable_new_car_networking,
            enable_ragdolls,
            logout_after_cancel_timeout,
        })
    }
}

/// `MissionParams` (`eid = 68`): `param1(4,0), param2(4,0), paramsArray(14,0), updateOnly(0,0)`.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct MissionParamsMessage {
    pub param1: f32,
    pub param2: f32,
    pub params_array: Vec<f32>,
    pub update_only: bool,
}

impl MissionParamsMessage {
    pub const EID: u32 = 68;

    pub fn encode(&self) -> Result<Vec<u8>, GameMessageEncodeError> {
        let mut out = Vec::with_capacity(16 + self.params_array.len() * 4);
        self.encode_into(&mut out)?;
        Ok(out)
    }

    pub fn encode_into(&self, out: &mut Vec<u8>) -> Result<(), GameMessageEncodeError> {
        if !self.param1.is_finite() || !self.param2.is_finite() {
            return Err(GameMessageEncodeError::NonFiniteFloat);
        }
        if self.params_array.len() > MAX_NETWORK_MESSAGE_BATCH_ITEMS {
            return Err(GameMessageEncodeError::TooManyItems);
        }
        for &p in &self.params_array {
            if !p.is_finite() {
                return Err(GameMessageEncodeError::NonFiniteFloat);
            }
        }
        encode_uleb128(Self::EID, out);
        out.extend_from_slice(&self.param1.to_le_bytes());
        out.extend_from_slice(&self.param2.to_le_bytes());
        encode_uleb128(self.params_array.len() as u32, out);
        for &p in &self.params_array {
            out.extend_from_slice(&p.to_le_bytes());
        }
        out.push(u8::from(self.update_only));
        Ok(())
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, GameMessageDecodeError> {
        let mut pos = 0usize;
        let msg = Self::decode_at(bytes, &mut pos)?;
        if pos != bytes.len() {
            return Err(GameMessageDecodeError::TrailingBytes);
        }
        Ok(msg)
    }

    pub fn decode_at(bytes: &[u8], pos: &mut usize) -> Result<Self, GameMessageDecodeError> {
        let eid = decode_uleb128(bytes, pos)?;
        if eid != Self::EID {
            return Err(GameMessageDecodeError::UnexpectedMessageId {
                expected: Self::EID,
                actual: eid,
            });
        }
        let param1 = decode_f32_le(bytes, pos)?;
        let param2 = decode_f32_le(bytes, pos)?;
        let count = decode_uleb128(bytes, pos)? as usize;
        if count > MAX_NETWORK_MESSAGE_BATCH_ITEMS {
            return Err(GameMessageDecodeError::TooManyItems);
        }
        let mut params_array = Vec::with_capacity(count.min(32));
        for _ in 0..count {
            params_array.push(decode_f32_le(bytes, pos)?);
        }
        let update_only = decode_bool(bytes, pos)?;
        Ok(Self {
            param1,
            param2,
            params_array,
            update_only,
        })
    }
}

/// `ServerTime` (`eid = 85`):
/// `time(2,0), endTime(2,0), timeContent(7,0), timeOnServer(8,0), simulationTimestamp(2,0), waterTime(4,0), physicsTimestamp(2,0), initial(0,0)`.
#[derive(Debug, Clone, PartialEq)]
pub struct ServerTimeMessage {
    pub time: i32,
    pub end_time: i32,
    pub time_content: Vec<u8>,
    pub time_on_server: u32,
    pub simulation_timestamp: u32,
    pub water_time: f32,
    pub physics_timestamp: u32,
    pub initial: bool,
}

impl ServerTimeMessage {
    pub const EID: u32 = 85;

    pub fn encode_time_on_server(seconds: f32) -> u32 {
        seconds.to_bits()
    }

    pub fn time_on_server_seconds(&self) -> f32 {
        f32::from_bits(self.time_on_server)
    }

    pub fn encode(&self) -> Result<Vec<u8>, GameMessageEncodeError> {
        let mut out = Vec::with_capacity(32 + self.time_content.len());
        self.encode_into(&mut out)?;
        Ok(out)
    }

    pub fn encode_into(&self, out: &mut Vec<u8>) -> Result<(), GameMessageEncodeError> {
        if !self.water_time.is_finite() {
            return Err(GameMessageEncodeError::NonFiniteFloat);
        }
        encode_uleb128(Self::EID, out);
        out.extend_from_slice(&self.time.to_le_bytes());
        out.extend_from_slice(&self.end_time.to_le_bytes());
        encode_byte_array(&self.time_content, 1024, out)?;
        out.extend_from_slice(&self.time_on_server.to_le_bytes());
        out.extend_from_slice(&self.simulation_timestamp.to_le_bytes());
        out.extend_from_slice(&self.water_time.to_le_bytes());
        out.extend_from_slice(&self.physics_timestamp.to_le_bytes());
        out.push(u8::from(self.initial));
        Ok(())
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, GameMessageDecodeError> {
        let mut pos = 0usize;
        let msg = Self::decode_at(bytes, &mut pos)?;
        if pos != bytes.len() {
            return Err(GameMessageDecodeError::TrailingBytes);
        }
        Ok(msg)
    }

    pub fn decode_at(bytes: &[u8], pos: &mut usize) -> Result<Self, GameMessageDecodeError> {
        let eid = decode_uleb128(bytes, pos)?;
        if eid != Self::EID {
            return Err(GameMessageDecodeError::UnexpectedMessageId {
                expected: Self::EID,
                actual: eid,
            });
        }
        let time = decode_i32_le(bytes, pos)?;
        let end_time = decode_i32_le(bytes, pos)?;
        let time_content = decode_byte_array(bytes, pos, 1024)?;
        let time_on_server = decode_u32_le(bytes, pos)?;
        let simulation_timestamp = decode_u32_le(bytes, pos)?;
        let water_time = decode_f32_le(bytes, pos)?;
        let physics_timestamp = decode_u32_le(bytes, pos)?;
        let initial = decode_bool(bytes, pos)?;
        Ok(Self {
            time,
            end_time,
            time_content,
            time_on_server,
            simulation_timestamp,
            water_time,
            physics_timestamp,
            initial,
        })
    }
}

/// `LoginData` (`eid = 135`): `params(7,0)` (`ULEB128(len) + raw_bytes`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoginDataMessage {
    pub params: Vec<u8>,
}

impl LoginDataMessage {
    pub const EID: u32 = 135;

    pub fn encode(&self) -> Result<Vec<u8>, GameMessageEncodeError> {
        let mut out = Vec::with_capacity(8 + self.params.len());
        self.encode_into(&mut out)?;
        Ok(out)
    }

    pub fn encode_into(&self, out: &mut Vec<u8>) -> Result<(), GameMessageEncodeError> {
        encode_uleb128(Self::EID, out);
        encode_byte_array(&self.params, AUTH_TICKET_MAX_BUFFER_LEN, out)
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, GameMessageDecodeError> {
        let mut pos = 0usize;
        let msg = Self::decode_at(bytes, &mut pos)?;
        if pos != bytes.len() {
            return Err(GameMessageDecodeError::TrailingBytes);
        }
        Ok(msg)
    }

    pub fn decode_at(bytes: &[u8], pos: &mut usize) -> Result<Self, GameMessageDecodeError> {
        Ok(LoginDataRef::decode_at(bytes, pos)?.to_owned())
    }
}

/// Zero-copy borrowed view of `LoginData` (`eid = 135`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LoginDataRef<'a> {
    pub params: &'a [u8],
}

impl<'a> LoginDataRef<'a> {
    pub fn decode(bytes: &'a [u8]) -> Result<Self, GameMessageDecodeError> {
        let mut pos = 0usize;
        let msg = Self::decode_at(bytes, &mut pos)?;
        if pos != bytes.len() {
            return Err(GameMessageDecodeError::TrailingBytes);
        }
        Ok(msg)
    }

    pub fn decode_at(bytes: &'a [u8], pos: &mut usize) -> Result<Self, GameMessageDecodeError> {
        let eid = decode_uleb128(bytes, pos)?;
        if eid != LoginDataMessage::EID {
            return Err(GameMessageDecodeError::UnexpectedMessageId {
                expected: LoginDataMessage::EID,
                actual: eid,
            });
        }
        let params = decode_byte_array_ref(bytes, pos, AUTH_TICKET_MAX_BUFFER_LEN)?;
        Ok(Self { params })
    }

    pub fn to_owned(&self) -> LoginDataMessage {
        LoginDataMessage {
            params: self.params.to_vec(),
        }
    }
}

/// `LoginTime` (`eid = 136`): `dpid(2,0), loginTime(2,0), status(2,0), data(5,0)`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoginTimeMessage {
    pub dpid: i32,
    pub login_time: i32,
    pub status: u32,
    pub data: String,
}

impl LoginTimeMessage {
    pub const EID: u32 = 136;

    pub fn encode(&self) -> Result<Vec<u8>, GameMessageEncodeError> {
        let mut out = Vec::with_capacity(16 + self.data.len());
        self.encode_into(&mut out)?;
        Ok(out)
    }

    pub fn encode_into(&self, out: &mut Vec<u8>) -> Result<(), GameMessageEncodeError> {
        encode_uleb128(Self::EID, out);
        out.extend_from_slice(&self.dpid.to_le_bytes());
        out.extend_from_slice(&self.login_time.to_le_bytes());
        out.extend_from_slice(&self.status.to_le_bytes());
        encode_rstring(&self.data, out)
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, GameMessageDecodeError> {
        let mut pos = 0usize;
        let msg = Self::decode_at(bytes, &mut pos)?;
        if pos != bytes.len() {
            return Err(GameMessageDecodeError::TrailingBytes);
        }
        Ok(msg)
    }

    pub fn decode_at(bytes: &[u8], pos: &mut usize) -> Result<Self, GameMessageDecodeError> {
        let eid = decode_uleb128(bytes, pos)?;
        if eid != Self::EID {
            return Err(GameMessageDecodeError::UnexpectedMessageId {
                expected: Self::EID,
                actual: eid,
            });
        }
        let dpnid = decode_i32_le(bytes, pos)?;
        let login_time = decode_i32_le(bytes, pos)?;
        let status = decode_u32_le(bytes, pos)?;
        let data = decode_rstring(bytes, pos)?.to_owned();
        Ok(Self {
            dpid: dpnid,
            login_time,
            status,
            data,
        })
    }
}

/// `LoginPreload` (`eid = 137`):
/// `dpid(2,0), position(9,0), yaw(4,9), newCharacter(0,0), respawn(0,0), respawnTime(2,0), serverVersion(5,0)`.
#[derive(Debug, Clone, PartialEq)]
pub struct LoginPreloadMessage {
    pub dpid: i32,
    pub position: [f32; 3],
    pub yaw: f32,
    pub new_character: bool,
    pub respawn: bool,
    pub respawn_time: u32,
    pub server_version: String,
}

impl LoginPreloadMessage {
    pub const EID: u32 = 137;

    pub fn encode(&self) -> Result<Vec<u8>, GameMessageEncodeError> {
        let mut out = Vec::with_capacity(32 + self.server_version.len());
        self.encode_into(&mut out)?;
        Ok(out)
    }

    pub fn encode_into(&self, out: &mut Vec<u8>) -> Result<(), GameMessageEncodeError> {
        for &coord in &self.position {
            if !coord.is_finite() {
                return Err(GameMessageEncodeError::NonFiniteFloat);
            }
        }
        encode_uleb128(Self::EID, out);
        out.extend_from_slice(&self.dpid.to_le_bytes());
        for &coord in &self.position {
            out.extend_from_slice(&coord.to_le_bytes());
        }
        encode_float_fmt9(self.yaw, out)?;
        out.push(u8::from(self.new_character));
        out.push(u8::from(self.respawn));
        out.extend_from_slice(&self.respawn_time.to_le_bytes());
        encode_rstring(&self.server_version, out)
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, GameMessageDecodeError> {
        let mut pos = 0usize;
        let msg = Self::decode_at(bytes, &mut pos)?;
        if pos != bytes.len() {
            return Err(GameMessageDecodeError::TrailingBytes);
        }
        Ok(msg)
    }

    pub fn decode_at(bytes: &[u8], pos: &mut usize) -> Result<Self, GameMessageDecodeError> {
        let eid = decode_uleb128(bytes, pos)?;
        if eid != Self::EID {
            return Err(GameMessageDecodeError::UnexpectedMessageId {
                expected: Self::EID,
                actual: eid,
            });
        }
        let dpid = decode_i32_le(bytes, pos)?;
        let position = [
            decode_f32_le(bytes, pos)?,
            decode_f32_le(bytes, pos)?,
            decode_f32_le(bytes, pos)?,
        ];
        let yaw = decode_float_fmt9(bytes, pos)?;
        let new_character = decode_bool(bytes, pos)?;
        let respawn = decode_bool(bytes, pos)?;
        let respawn_time = decode_u32_le(bytes, pos)?;
        let server_version = decode_rstring(bytes, pos)?.to_owned();
        Ok(Self {
            dpid,
            position,
            yaw,
            new_character,
            respawn,
            respawn_time,
            server_version,
        })
    }
}

/// `LoginStatus` (`eid = 138`): `status(2,0), data(5,0)`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoginStatusMessage {
    pub status: u32,
    pub data: String,
}

impl LoginStatusMessage {
    pub const EID: u32 = 138;

    pub fn encode(&self) -> Result<Vec<u8>, GameMessageEncodeError> {
        let mut out = Vec::with_capacity(8 + self.data.len());
        self.encode_into(&mut out)?;
        Ok(out)
    }

    pub fn encode_into(&self, out: &mut Vec<u8>) -> Result<(), GameMessageEncodeError> {
        encode_uleb128(Self::EID, out);
        out.extend_from_slice(&self.status.to_le_bytes());
        encode_rstring(&self.data, out)
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, GameMessageDecodeError> {
        let mut pos = 0usize;
        let msg = Self::decode_at(bytes, &mut pos)?;
        if pos != bytes.len() {
            return Err(GameMessageDecodeError::TrailingBytes);
        }
        Ok(msg)
    }

    pub fn decode_at(bytes: &[u8], pos: &mut usize) -> Result<Self, GameMessageDecodeError> {
        let eid = decode_uleb128(bytes, pos)?;
        if eid != Self::EID {
            return Err(GameMessageDecodeError::UnexpectedMessageId {
                expected: Self::EID,
                actual: eid,
            });
        }
        let status = decode_u32_le(bytes, pos)?;
        let data = decode_rstring(bytes, pos)?.to_owned();
        Ok(Self { status, data })
    }
}

/// `AskForHiveUpdate` (`eid = 7`): `type(2,0)` (`i32` LE).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AskForHiveUpdateMessage {
    pub update_type: i32,
}

impl AskForHiveUpdateMessage {
    pub const EID: u32 = 7;

    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(6);
        self.encode_into(&mut out);
        out
    }

    pub fn encode_into(&self, out: &mut Vec<u8>) {
        encode_uleb128(Self::EID, out);
        out.extend_from_slice(&self.update_type.to_le_bytes());
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, GameMessageDecodeError> {
        let mut pos = 0usize;
        let msg = Self::decode_at(bytes, &mut pos)?;
        if pos != bytes.len() {
            return Err(GameMessageDecodeError::TrailingBytes);
        }
        Ok(msg)
    }

    pub fn decode_at(bytes: &[u8], pos: &mut usize) -> Result<Self, GameMessageDecodeError> {
        let eid = decode_uleb128(bytes, pos)?;
        if eid != Self::EID {
            return Err(GameMessageDecodeError::UnexpectedMessageId {
                expected: Self::EID,
                actual: eid,
            });
        }
        let update_type = decode_i32_le(bytes, pos)?;
        Ok(Self { update_type })
    }
}

/// `AskForHiveUpdateResponse` (`eid = 8`): `binData(7,0)` (`ULEB128(len) + raw_bytes`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AskForHiveUpdateResponseMessage {
    pub bin_data: Vec<u8>,
}

impl AskForHiveUpdateResponseMessage {
    pub const EID: u32 = 8;

    pub fn encode(&self) -> Result<Vec<u8>, GameMessageEncodeError> {
        let mut out = Vec::with_capacity(8 + self.bin_data.len());
        self.encode_into(&mut out)?;
        Ok(out)
    }

    pub fn encode_into(&self, out: &mut Vec<u8>) -> Result<(), GameMessageEncodeError> {
        encode_uleb128(Self::EID, out);
        encode_byte_array(&self.bin_data, AUTH_TICKET_MAX_BUFFER_LEN, out)
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, GameMessageDecodeError> {
        let mut pos = 0usize;
        let msg = Self::decode_at(bytes, &mut pos)?;
        if pos != bytes.len() {
            return Err(GameMessageDecodeError::TrailingBytes);
        }
        Ok(msg)
    }

    pub fn decode_at(bytes: &[u8], pos: &mut usize) -> Result<Self, GameMessageDecodeError> {
        let eid = decode_uleb128(bytes, pos)?;
        if eid != Self::EID {
            return Err(GameMessageDecodeError::UnexpectedMessageId {
                expected: Self::EID,
                actual: eid,
            });
        }
        let bin_data = decode_byte_array(bytes, pos, AUTH_TICKET_MAX_BUFFER_LEN)?;
        Ok(Self { bin_data })
    }
}

/// `LogoutRequest` (`eid = 132`): `type(2,0)` (`i32` LE).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LogoutRequestMessage {
    pub logout_type: i32,
}

impl LogoutRequestMessage {
    pub const EID: u32 = 132;

    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(8);
        self.encode_into(&mut out);
        out
    }

    pub fn encode_into(&self, out: &mut Vec<u8>) {
        encode_uleb128(Self::EID, out);
        out.extend_from_slice(&self.logout_type.to_le_bytes());
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, GameMessageDecodeError> {
        let mut pos = 0usize;
        let msg = Self::decode_at(bytes, &mut pos)?;
        if pos != bytes.len() {
            return Err(GameMessageDecodeError::TrailingBytes);
        }
        Ok(msg)
    }

    pub fn decode_at(bytes: &[u8], pos: &mut usize) -> Result<Self, GameMessageDecodeError> {
        let eid = decode_uleb128(bytes, pos)?;
        if eid != Self::EID {
            return Err(GameMessageDecodeError::UnexpectedMessageId {
                expected: Self::EID,
                actual: eid,
            });
        }
        let logout_type = decode_i32_le(bytes, pos)?;
        Ok(Self { logout_type })
    }
}

/// `LogoutResponse` (`eid = 133`): `time(2,0)` (`i32` LE).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LogoutResponseMessage {
    pub time: i32,
}

impl LogoutResponseMessage {
    pub const EID: u32 = 133;

    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(8);
        self.encode_into(&mut out);
        out
    }

    pub fn encode_into(&self, out: &mut Vec<u8>) {
        encode_uleb128(Self::EID, out);
        out.extend_from_slice(&self.time.to_le_bytes());
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, GameMessageDecodeError> {
        let mut pos = 0usize;
        let msg = Self::decode_at(bytes, &mut pos)?;
        if pos != bytes.len() {
            return Err(GameMessageDecodeError::TrailingBytes);
        }
        Ok(msg)
    }

    pub fn decode_at(bytes: &[u8], pos: &mut usize) -> Result<Self, GameMessageDecodeError> {
        let eid = decode_uleb128(bytes, pos)?;
        if eid != Self::EID {
            return Err(GameMessageDecodeError::UnexpectedMessageId {
                expected: Self::EID,
                actual: eid,
            });
        }
        let time = decode_i32_le(bytes, pos)?;
        Ok(Self { time })
    }
}

/// `RequestRespawn` (`eid = 131`): 0 fields (empty payload: `[0x83, 0x01]`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct RequestRespawnMessage;

impl RequestRespawnMessage {
    pub const EID: u32 = 131;

    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(2);
        self.encode_into(&mut out);
        out
    }

    pub fn encode_into(&self, out: &mut Vec<u8>) {
        encode_uleb128(Self::EID, out);
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, GameMessageDecodeError> {
        let mut pos = 0usize;
        let msg = Self::decode_at(bytes, &mut pos)?;
        if pos != bytes.len() {
            return Err(GameMessageDecodeError::TrailingBytes);
        }
        Ok(msg)
    }

    pub fn decode_at(bytes: &[u8], pos: &mut usize) -> Result<Self, GameMessageDecodeError> {
        let eid = decode_uleb128(bytes, pos)?;
        if eid != Self::EID {
            return Err(GameMessageDecodeError::UnexpectedMessageId {
                expected: Self::EID,
                actual: eid,
            });
        }
        Ok(Self)
    }
}

/// Decoded inbound Stage 4/5 client-to-server message (single or unpacked from `eid = 3` batch).
/// Unmodeled Stage 5 messages (e.g. `9, 21, 32, 74..79, 88, 100, 101, 122`) or multi-item Stage 5
/// `eid = 3` batches are preserved losslessly in `RawGame { eid, payload }`.
#[derive(Debug, Clone, PartialEq)]
pub enum Stage4ClientMessage {
    ClientState(ClientStateMessage),
    CreateIdentity(CreateIdentityMessage),
    Chat(ChatMessage),
    RequestRespawn(RequestRespawnMessage),
    LogoutRequest(LogoutRequestMessage),
    LoginData(LoginDataMessage),
    RawGame { eid: u32, payload: Vec<u8> },
}

/// Zero-copy borrowed view of an inbound Stage 4/5 client-to-server message.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Stage4ClientMessageRef<'a> {
    ClientState(ClientStateMessage),
    CreateIdentity(CreateIdentityRef<'a>),
    Chat(ChatMessageRef<'a>),
    RequestRespawn(RequestRespawnMessage),
    LogoutRequest(LogoutRequestMessage),
    LoginData(LoginDataRef<'a>),
    RawGame { eid: u32, payload: &'a [u8] },
}

impl Stage4ClientMessageRef<'_> {
    pub fn to_owned(&self) -> Stage4ClientMessage {
        match self {
            Self::ClientState(msg) => Stage4ClientMessage::ClientState(*msg),
            Self::CreateIdentity(msg) => Stage4ClientMessage::CreateIdentity(msg.to_owned()),
            Self::Chat(msg) => Stage4ClientMessage::Chat(msg.to_owned()),
            Self::RequestRespawn(msg) => Stage4ClientMessage::RequestRespawn(*msg),
            Self::LogoutRequest(msg) => Stage4ClientMessage::LogoutRequest(*msg),
            Self::LoginData(msg) => Stage4ClientMessage::LoginData(msg.to_owned()),
            Self::RawGame { eid, payload } => Stage4ClientMessage::RawGame {
                eid: *eid,
                payload: (*payload).to_vec(),
            },
        }
    }
}

fn skip_structured_pbo_fields(
    eid: u32,
    bytes: &[u8],
    pos: &mut usize,
) -> Result<(), GameMessageDecodeError> {
    match eid {
        74 => {
            // CompressedDataSegment: id, channel_type, data, offset, tot_size
            let _ = decode_uleb128(bytes, pos)?;
            let _ = decode_uleb128(bytes, pos)?;
            skip_len_prefixed_bytes(bytes, pos)?;
            let _ = decode_uleb128(bytes, pos)?;
            let _ = decode_uleb128(bytes, pos)?;
        }
        75 => {
            // CompressedDataEnd: id, channel_type, count, tot_size, data_size_decompressed, compression
            for _ in 0..6 {
                let _ = decode_uleb128(bytes, pos)?;
            }
        }
        76 => {
            // CompressedData: id, channel_type, count, data, data_size_decompressed, compression
            let _ = decode_uleb128(bytes, pos)?;
            let _ = decode_uleb128(bytes, pos)?;
            let _ = decode_uleb128(bytes, pos)?;
            skip_len_prefixed_bytes(bytes, pos)?;
            let _ = decode_uleb128(bytes, pos)?;
            let _ = decode_uleb128(bytes, pos)?;
        }
        77 => {
            // DataSignatureAsk: index, level
            let _ = decode_uleb128(bytes, pos)?;
            let _ = decode_uleb128(bytes, pos)?;
        }
        78 => {
            // DataSignatureAnswer: index, filename, key_name, key_content, signature, hash, version, level
            let _ = decode_uleb128(bytes, pos)?;
            skip_cstring(bytes, pos)?;
            skip_cstring(bytes, pos)?;
            skip_len_prefixed_bytes(bytes, pos)?;
            skip_len_prefixed_bytes(bytes, pos)?;
            skip_len_prefixed_bytes(bytes, pos)?;
            let _ = decode_uleb128(bytes, pos)?;
            let _ = decode_uleb128(bytes, pos)?;
        }
        79 => {
            // HackedData: hack_type, filename
            let _ = decode_uleb128(bytes, pos)?;
            skip_cstring(bytes, pos)?;
        }
        87 => {
            // FileSignatureAsk: file, level
            skip_cstring(bytes, pos)?;
            let _ = decode_uleb128(bytes, pos)?;
        }
        88 => {
            // FileSignatureAnswer: file_name, key_name, key_content, signature, data_to_hash, version, level, index
            skip_cstring(bytes, pos)?;
            skip_cstring(bytes, pos)?;
            skip_len_prefixed_bytes(bytes, pos)?;
            skip_len_prefixed_bytes(bytes, pos)?;
            skip_len_prefixed_bytes(bytes, pos)?;
            let _ = decode_uleb128(bytes, pos)?;
            let _ = decode_uleb128(bytes, pos)?;
            let _ = decode_uleb128(bytes, pos)?;
        }
        _ => unreachable!(),
    }
    Ok(())
}

const MAX_INPUT_ITEMS_PER_SECTION: usize = 4096;

fn skip_network_input_bit_4000(
    bytes: &[u8],
    pos: &mut usize,
) -> Result<(), GameMessageDecodeError> {
    let &flags = bytes.get(*pos).ok_or(GameMessageDecodeError::Truncated)?;
    *pos += 1;
    if (flags & 0x03) != 0 {
        // scalar: f32 (4B) + 4 * vec3 (48B)
        skip_fixed_bytes(bytes, pos, 4 + 48)?;
        let &obj_mask = bytes.get(*pos).ok_or(GameMessageDecodeError::Truncated)?;
        *pos += 1;
        if (obj_mask & 0x03) != 0 {
            skip_fixed_bytes(bytes, pos, 8)?;
        }
        if (obj_mask & 0x0C) != 0 {
            skip_fixed_bytes(bytes, pos, 8)?;
        }
        if (obj_mask & 0x30) != 0 {
            skip_fixed_bytes(bytes, pos, 8)?;
        }
    }
    Ok(())
}

fn skip_update_network_input_actions(
    bytes: &[u8],
    pos: &mut usize,
) -> Result<(), GameMessageDecodeError> {
    // inputData: frame_or_timestamp(uleb128) + chunk_count(uleb128) + chunks
    let _ = decode_uleb128(bytes, pos)?;
    let chunk_count = decode_uleb128(bytes, pos)? as usize;
    if chunk_count > MAX_NETWORK_MESSAGE_BATCH_ITEMS {
        return Err(GameMessageDecodeError::TooManyItems);
    }
    for _ in 0..chunk_count {
        let _chunk_id = decode_uleb128(bytes, pos)?;
        let mask = decode_uleb128(bytes, pos)?;
        if mask & !0x7fff != 0 { return Err(GameMessageDecodeError::InvalidFieldValue); }
        // Exact .423 wire order: 0x200 precedes 0x100.
        for bit in [0x001u32, 0x002, 0x004, 0x040, 0x080, 0x200, 0x100] {
            if (mask & bit) != 0 {
                let cnt = decode_uleb128(bytes, pos)? as usize;
                if cnt > MAX_INPUT_ITEMS_PER_SECTION {
                    return Err(GameMessageDecodeError::TooManyItems);
                }
                for _ in 0..cnt {
                    let _ = decode_uleb128(bytes, pos)?;
                    skip_fixed_bytes(bytes, pos, 1)?;
                }
            }
        }
        if (mask & 0x008) != 0 {
            let cnt = decode_uleb128(bytes, pos)? as usize;
            if cnt > MAX_INPUT_ITEMS_PER_SECTION {
                return Err(GameMessageDecodeError::TooManyItems);
            }
            for _ in 0..cnt {
                let _ = decode_uleb128(bytes, pos)?;
                skip_fixed_bytes(bytes, pos, 2)?;
            }
        }
        if (mask & 0x010) != 0 {
            let cnt = decode_uleb128(bytes, pos)? as usize;
            if cnt > MAX_INPUT_ITEMS_PER_SECTION {
                return Err(GameMessageDecodeError::TooManyItems);
            }
            for _ in 0..cnt {
                skip_len_prefixed_bytes(bytes, pos)?;
            }
        }
        if (mask & 0x020) != 0 {
            let cnt = decode_uleb128(bytes, pos)? as usize;
            if cnt > MAX_INPUT_ITEMS_PER_SECTION {
                return Err(GameMessageDecodeError::TooManyItems);
            }
            for _ in 0..cnt {
                let _ = decode_uleb128(bytes, pos)?;
                skip_len_prefixed_bytes(bytes, pos)?;
            }
        }
        for bit in [0x400u32, 0x800, 0x1000] {
            if (mask & bit) != 0 {
                skip_fixed_bytes(bytes, pos, 12)?;
            }
        }
        if (mask & 0x2000) != 0 {
            let &flag = bytes.get(*pos).ok_or(GameMessageDecodeError::Truncated)?;
            *pos += 1;
            if flag != 0 {
                let _ = skip_uleb128_u64(bytes, pos)?;
            }
        }
        if (mask & 0x4000) != 0 {
            skip_network_input_bit_4000(bytes, pos)?;
        }
    }
    // latestMove: byte_array(7, 0)
    skip_len_prefixed_bytes(bytes, pos)
}

fn skip_impact_effects_fields(
    eid: u32,
    bytes: &[u8],
    pos: &mut usize,
) -> Result<(), GameMessageDecodeError> {
    if eid == 26 {
        let cnt = decode_uleb128(bytes, pos)? as usize;
        if cnt > MAX_INPUT_ITEMS_PER_SECTION {
            return Err(GameMessageDecodeError::TooManyItems);
        }
        for _ in 0..cnt {
            let _ = skip_uleb128_u64(bytes, pos)?;
        }
    }
    let _ = skip_uleb128_u64(bytes, pos)?; // directHit
    skip_fixed_bytes(bytes, pos, 4)?; // componentIndex (i32_le)
    skip_rstring_comp2(bytes, pos)?; // type
    skip_rstring_comp2(bytes, pos)?; // surface
    skip_fixed_bytes(bytes, pos, 1)?; // isWater
    skip_fixed_bytes(bytes, pos, 12)?; // pos (vec3) — present on 26, 27, and 28
    match eid {
        26 => {
            skip_fixed_bytes(bytes, pos, 12 + 12)?; // surfNormal + inSpeed
            let _ = decode_uleb128(bytes, pos)?; // energyFactor (float comp=8 zigzag)
            skip_fixed_bytes(bytes, pos, 1 + 4)?; // explosionFactor(u8) + surfaceNoiseMultiplier(f32)
        }
        27 => {
            skip_fixed_bytes(bytes, pos, 12 + 12 + 12 + 12 + 1)?; // exitPos, surfNormal, inSpeed, outSpeed, deflected
        }
        _ => {
            skip_fixed_bytes(bytes, pos, 12)?; // surfNormal
        }
    }
    Ok(())
}

fn skip_firearm_damage_fields(bytes: &[u8], pos: &mut usize) -> Result<(), GameMessageDecodeError> {
    let _ = skip_uleb128_u64(bytes, pos)?; // target
    for _ in 0..2 {
        // components, proxies: AutoArray<i32> (comp=1 ULEB128)
        let cnt = decode_uleb128(bytes, pos)? as usize;
        if cnt > MAX_INPUT_ITEMS_PER_SECTION {
            return Err(GameMessageDecodeError::TooManyItems);
        }
        for _ in 0..cnt {
            let _ = decode_uleb128(bytes, pos)?;
        }
    }
    let _ = decode_uleb128(bytes, pos)?; // packedFlags (comp=1)
    // hitObjPos(12B) + hitObjRot(4B quat comp=13) + inPos(12B) + inSpeed(12B) + outPos(12B) + outSpeed(12B) + surfNormal(4B)
    skip_fixed_bytes(bytes, pos, 12 + 4 + 12 + 12 + 12 + 12 + 4)?;
    skip_rstring_comp2(bytes, pos)?; // surface
    let _ = decode_uleb128(bytes, pos)?; // hitSound
    Ok(())
}

fn skip_shot_event_fields(bytes: &[u8], pos: &mut usize) -> Result<(), GameMessageDecodeError> {
    // ShotEvent(110): source, projectileId(6B), terminate(1B), simulationTime, 4*vec3(48B), hits
    let _ = skip_uleb128_u64(bytes, pos)?;
    skip_fixed_bytes(bytes, pos, 6 + 1)?;
    let _ = decode_uleb128(bytes, pos)?;
    skip_fixed_bytes(bytes, pos, 48)?;
    let hit_cnt = decode_uleb128(bytes, pos)? as usize;
    if hit_cnt > MAX_NETWORK_MESSAGE_BATCH_ITEMS {
        return Err(GameMessageDecodeError::TooManyItems);
    }
    for _ in 0..hit_cnt {
        let &hit_present = bytes.get(*pos).ok_or(GameMessageDecodeError::Truncated)?;
        *pos += 1;
        if hit_present == 0 {
            continue;
        }
        let hit_eid = decode_uleb128(bytes, pos)?;
        if hit_eid != 113 {
            return Err(GameMessageDecodeError::UnexpectedMessageId {
                expected: 113,
                actual: hit_eid,
            });
        }
        skip_firearm_damage_fields(bytes, pos)?;
    }
    Ok(())
}

fn skip_shot_event_batch_fields(bytes: &[u8], pos: &mut usize) -> Result<(), GameMessageDecodeError> {
    skip_fixed_bytes(bytes, pos, 1)?; // response (bool)
    let event_cnt = decode_uleb128(bytes, pos)? as usize;
    if event_cnt > MAX_NETWORK_MESSAGE_BATCH_ITEMS {
        return Err(GameMessageDecodeError::TooManyItems);
    }
    for _ in 0..event_cnt {
        let &present = bytes.get(*pos).ok_or(GameMessageDecodeError::Truncated)?;
        *pos += 1;
        if present == 0 {
            continue;
        }
        let sub_eid = decode_uleb128(bytes, pos)?;
        if sub_eid != 110 {
            return Err(GameMessageDecodeError::UnexpectedMessageId {
                expected: 110,
                actual: sub_eid,
            });
        }
        skip_shot_event_fields(bytes, pos)?;
    }
    Ok(())
}

fn skip_stage5_replication_fields(
    eid: u32,
    bytes: &[u8],
    pos: &mut usize,
) -> Result<(), GameMessageDecodeError> {
    match eid {
        9 => skip_update_network_input_actions(bytes, pos)?,
        13 | 95 | 120 => {}
        21 | 32 | 151 => {
            skip_uleb128_u64(bytes, pos)?;
        }
        150 => {
            skip_uleb128_u64(bytes, pos)?;
            skip_uleb128_u64(bytes, pos)?;
            skip_fixed_bytes(bytes, pos, 4 + 12 + 4)?;
        }
        26 | 27 | 28 => skip_impact_effects_fields(eid, bytes, pos)?,
        29 => {
            // FireWeapon(29): weapon, weaponType(RString comp=2), muzzle, mode, pos(12B),
            // weaponSoundExtIndex, shooterInsideBuilding(1B), shooterInsideVehicle(1B),
            // obstruction(4B), occlusion(4B)
            let _ = skip_uleb128_u64(bytes, pos)?;
            skip_rstring_comp2(bytes, pos)?;
            let _ = decode_uleb128(bytes, pos)?;
            let _ = decode_uleb128(bytes, pos)?;
            skip_fixed_bytes(bytes, pos, 12)?;
            let _ = decode_uleb128(bytes, pos)?;
            skip_fixed_bytes(bytes, pos, 1 + 1 + 4 + 4)?;
        }
        30 => {
            // SyncJuncture(30): juncture_id(uleb128), params(7,0)
            let _ = decode_uleb128(bytes, pos)?;
            skip_len_prefixed_bytes(bytes, pos)?;
        }
        37 => {
            // UpdatePositionVehicle(37): 4-bit mask, object_id, delta_t(1B), pos(12B), orient(10B), pos_flags(uleb128)
            let mask = read_presence_mask_u64(bytes, pos, 4)?;
            let _ = skip_uleb128_u64(bytes, pos)?;
            if (mask & (1 << 0)) != 0 {
                skip_fixed_bytes(bytes, pos, 1)?;
            }
            if (mask & (1 << 1)) != 0 {
                skip_fixed_bytes(bytes, pos, 12)?;
            }
            if (mask & (1 << 2)) != 0 {
                skip_fixed_bytes(bytes, pos, 10)?;
            }
            if (mask & (1 << 3)) != 0 {
                let _ = decode_uleb128(bytes, pos)?;
            }
        }
        38 => {
            // BacktrackingStateVehicle(38): object_id, input_timestamp, pos(12B), orient(10B), linvel(12B), angvel(12B)
            let _ = skip_uleb128_u64(bytes, pos)?;
            let _ = decode_uleb128(bytes, pos)?;
            skip_fixed_bytes(bytes, pos, 12 + 10 + 12 + 12)?;
        }
        39 => {
            // CreateShot(39): 6-bit mask, objectId, bit0 type(5,2), bit1 parent(u64), bit2 ttl(4B),
            // bit3 createPos(12B), bit4 createSpeed(12B), bit5 createOrient(10B)
            let mask = read_presence_mask_u64(bytes, pos, 6)?;
            let _ = skip_uleb128_u64(bytes, pos)?;
            if (mask & (1 << 0)) != 0 {
                skip_rstring_comp2(bytes, pos)?;
            }
            if (mask & (1 << 1)) != 0 {
                let _ = skip_uleb128_u64(bytes, pos)?;
            }
            if (mask & (1 << 2)) != 0 {
                skip_fixed_bytes(bytes, pos, 4)?;
            }
            if (mask & (1 << 3)) != 0 {
                skip_fixed_bytes(bytes, pos, 12)?;
            }
            if (mask & (1 << 4)) != 0 {
                skip_fixed_bytes(bytes, pos, 12)?;
            }
            if (mask & (1 << 5)) != 0 {
                skip_fixed_bytes(bytes, pos, 10)?;
            }
        }
        53 => {
            // UpdateDayZPlayer(53): 2-bit mask, object_id, update_state(7,0), input_for_remotes(7,0)
            let mask = read_presence_mask_u64(bytes, pos, 2)?;
            let _ = skip_uleb128_u64(bytes, pos)?;
            if (mask & (1 << 0)) != 0 {
                skip_len_prefixed_bytes(bytes, pos)?;
            }
            if (mask & (1 << 1)) != 0 {
                skip_len_prefixed_bytes(bytes, pos)?;
            }
        }
        54 => {
            // BacktrackingStateDayZPlayer(54): object_id, input_timestamp, pos(12B), orient(10B), heading(4B), stance(zigzag)
            let _ = skip_uleb128_u64(bytes, pos)?;
            let _ = decode_uleb128(bytes, pos)?;
            skip_fixed_bytes(bytes, pos, 12 + 10 + 4)?;
            let _ = decode_uleb128(bytes, pos)?;
        }
        49 | 57 | 58 | 61 => {
            // UpdatePositionPawnIncremental(49)/UpdatePositionTransportIncremental(61): 1 bit;
            // UpdateDayZCreatureIncremental(57): 2 bits; UpdateDayZCreatureAIIncremental(58): 3 bits.
            let bit_count = match eid {
                57 => 2,
                58 => 3,
                _ => 1,
            };
            let mask = read_presence_mask_u64(bytes, pos, bit_count)?;
            let _ = skip_uleb128_u64(bytes, pos)?;
            for bit in 0..bit_count {
                if (mask & (1 << bit)) != 0 {
                    skip_len_prefixed_bytes(bytes, pos)?;
                }
            }
        }
        70 => {
            // VoiceOn(70): dpnid(4B i32_le), voiceOn(1B bool)
            skip_fixed_bytes(bytes, pos, 5)?;
        }
        100 => {
            // InteractBuilding(100): building(u64 uleb128), door(zigzag)
            let _ = skip_uleb128_u64(bytes, pos)?;
            let _ = decode_uleb128(bytes, pos)?;
        }
        101 => {
            // ScriptRPC(101): rpcType(zigzag), rpcTarget(u64 uleb128), rpcParams(7,0)
            let _ = decode_uleb128(bytes, pos)?;
            let _ = skip_uleb128_u64(bytes, pos)?;
            skip_len_prefixed_bytes(bytes, pos)?;
        }
        110 => skip_shot_event_fields(bytes, pos)?,
        111 => skip_shot_event_batch_fields(bytes, pos)?,
        113 => skip_firearm_damage_fields(bytes, pos)?,
        122 => {
            // InventoryCommand(122): object(u64 uleb128), buff(7,0)
            let _ = skip_uleb128_u64(bytes, pos)?;
            skip_len_prefixed_bytes(bytes, pos)?;
        }
        139 | 145 => {
            // VoiceLevel(139): level(4B i32_le); Dpid(145): dpid(4B i32_le)
            skip_fixed_bytes(bytes, pos, 4)?;
        }
        144 => {
            // Mute(144): mute(1B bool)
            skip_fixed_bytes(bytes, pos, 1)?;
        }
        146..=149 => {
            // BlockPlayers / ResetBlockList / MutePlayersPlatform / ResetMuteListPlatform: AutoArray<RString>
            let cnt = decode_uleb128(bytes, pos)? as usize;
            if cnt > MAX_INPUT_ITEMS_PER_SECTION {
                return Err(GameMessageDecodeError::TooManyItems);
            }
            for _ in 0..cnt {
                skip_cstring(bytes, pos)?;
            }
        }
        _ => unreachable!(),
    }
    Ok(())
}

fn decode_single_client_stage4_ref<'a>(
    bytes: &'a [u8],
    pos: &mut usize,
) -> Result<(Stage4ClientMessageRef<'a>, bool), GameMessageDecodeError> {
    let start = *pos;
    if bytes[start..].starts_with(&crate::von::VON_MESSAGE_MAGIC.to_le_bytes()) {
        if bytes.len() - start < crate::von::VON_HEADER_LEN {
            return Err(GameMessageDecodeError::Truncated);
        }
        let inner_len = u16::from_le_bytes([bytes[start + 9], bytes[start + 10]]) as usize;
        let end = start + crate::von::VON_HEADER_LEN + inner_len;
        if end > bytes.len() {
            return Err(GameMessageDecodeError::Truncated);
        }
        *pos = end;
        return Ok((
            Stage4ClientMessageRef::RawGame {
                eid: 39,
                payload: &bytes[start..end],
            },
            true,
        ));
    }
    let eid = decode_uleb128(bytes, pos)?;
    match eid {
        74..=79 | 87 | 88 => {
            skip_structured_pbo_fields(eid, bytes, pos)?;
            return Ok((
                Stage4ClientMessageRef::RawGame {
                    eid,
                    payload: &bytes[start..*pos],
                },
                true,
            ));
        }
        82 => {
            // MSG_BATTL_EYE(82): length-prefixed payload byte array.
            skip_len_prefixed_bytes(bytes, pos)?;
            return Ok((
                Stage4ClientMessageRef::RawGame {
                    eid,
                    payload: &bytes[start..*pos],
                },
                true,
            ));
        }
        9 | 13 | 21 | 26..=30 | 32 | 37..=39 | 49 | 53 | 54 | 57 | 58 | 61 | 70 | 95 | 100 | 101
        | 110 | 111 | 113 | 120 | 122 | 139 | 144..=151 => {
            skip_stage5_replication_fields(eid, bytes, pos)?;
            return Ok((
                Stage4ClientMessageRef::RawGame {
                    eid,
                    payload: &bytes[start..*pos],
                },
                true,
            ));
        }
        _ => *pos = start,
    }
    match eid {
        5 => Ok((
            Stage4ClientMessageRef::ClientState(ClientStateMessage::decode_at(bytes, pos)?),
            true,
        )),
        10 => Ok((
            Stage4ClientMessageRef::CreateIdentity(CreateIdentityRef::decode_at(bytes, pos)?),
            true,
        )),
        12 => Ok((
            Stage4ClientMessageRef::Chat(ChatMessageRef::decode_at(bytes, pos)?),
            true,
        )),
        131 => Ok((
            Stage4ClientMessageRef::RequestRespawn(RequestRespawnMessage::decode_at(bytes, pos)?),
            true,
        )),
        132 => Ok((
            Stage4ClientMessageRef::LogoutRequest(LogoutRequestMessage::decode_at(bytes, pos)?),
            true,
        )),
        135 => Ok((
            Stage4ClientMessageRef::LoginData(LoginDataRef::decode_at(bytes, pos)?),
            true,
        )),
        other => {
            let payload = &bytes[start..];
            *pos = bytes.len();
            Ok((
                Stage4ClientMessageRef::RawGame {
                    eid: other,
                    payload,
                },
                false,
            ))
        }
    }
}

/// The server and client builds have different registry sizes. Unknown
/// in-range records are only safe to preserve at an established boundary.
pub const CLIENT_MESSAGE_COUNT: u32 = 155;
pub const SERVER_MESSAGE_COUNT: u32 = 153;

/// Decode the remaining control records to locate the next message in a
/// mixed batch. Returning a slice never grants a client server-side authority.
fn control_end(eid: u32, bytes: &[u8]) -> Result<Option<usize>, GameMessageDecodeError> {
    let mut pos = 0;
    match eid {
        2 => { PlayerLoginMessage::decode_at(bytes, &mut pos)?; }
        4 => { ServerStateMessage::decode_at(bytes, &mut pos)?; }
        6 => { PlayerClientStateMessage::decode_at(bytes, &mut pos)?; }
        7 => { AskForHiveUpdateMessage::decode_at(bytes, &mut pos)?; }
        8 => { AskForHiveUpdateResponseMessage::decode_at(bytes, &mut pos)?; }
        20 => { MissionHeaderMessage::decode_at(bytes, &mut pos)?; }
        68 => { MissionParamsMessage::decode_at(bytes, &mut pos)?; }
        85 => { ServerTimeMessage::decode_at(bytes, &mut pos)?; }
        89 => { ServerHostnameMessage::decode_at(bytes, &mut pos)?; }
        133 => { LogoutResponseMessage::decode_at(bytes, &mut pos)?; }
        136 => { LoginTimeMessage::decode_at(bytes, &mut pos)?; }
        137 => { LoginPreloadMessage::decode_at(bytes, &mut pos)?; }
        138 => { LoginStatusMessage::decode_at(bytes, &mut pos)?; }
        _ => return Ok(None),
    }
    Ok(Some(pos))
}

/// Allow the world codec to delimit additional replication types without
/// making the transport crate depend on world simulation.
pub fn visit_client_messages<'a>(
    bytes: &'a [u8],
    replication_length: impl Fn(u32, &[u8]) -> Result<Option<usize>, GameMessageDecodeError>,
    mut on_msg: impl FnMut(Stage4ClientMessageRef<'a>),
) -> Result<(), GameMessageDecodeError> {
    let mut pos = 0;
    let first = decode_uleb128(bytes, &mut pos)?;
    let batched = first == 3;
    let count = if batched {
        decode_uleb128(bytes, &mut pos)? as usize
    } else {
        pos = 0;
        1
    };
    if count > MAX_NETWORK_MESSAGE_BATCH_ITEMS {
        return Err(GameMessageDecodeError::TooManyItems);
    }
    // Do not dispatch a valid prefix before discovering an invalid suffix.
    // Single frames stay allocation-free.
    let mut pending = Vec::new();
    for idx in 0..count {
        let start = pos;
        let (mut msg, exact) = decode_single_client_stage4_ref(bytes, &mut pos)?;
        if !exact && let Stage4ClientMessageRef::RawGame { eid, payload } = msg {
            if eid == 3 || eid >= CLIENT_MESSAGE_COUNT {
                return Err(GameMessageDecodeError::InvalidFieldValue);
            }
            let size = match control_end(eid, payload)? {
                Some(n) => Some(n),
                None => replication_length(eid, payload)?,
            };
            if let Some(n) = size {
                if n == 0 || n > payload.len() {
                    return Err(GameMessageDecodeError::Truncated);
                }
                pos = start + n;
                msg = Stage4ClientMessageRef::RawGame { eid, payload: &payload[..n] };
            } else if idx + 1 < count {
                // No per-record lengths. Preserve the complete opaque batch
                // and never scan arbitrary body bytes for a plausible ID.
                on_msg(Stage4ClientMessageRef::RawGame { eid: 3, payload: bytes });
                return Ok(());
            }
        }
        if idx + 1 == count {
            if pos != bytes.len() {
                return Err(GameMessageDecodeError::TrailingBytes);
            }
            for item in pending { on_msg(item); }
            on_msg(msg);
            return Ok(());
        }
        pending.push(msg);
    }
    if pos != bytes.len() { return Err(GameMessageDecodeError::TrailingBytes); }
    Ok(())
}

pub fn for_each_client_stage4_message<'a, F>(
    bytes: &'a [u8],
    on_msg: F,
) -> Result<(), GameMessageDecodeError>
where
    F: FnMut(Stage4ClientMessageRef<'a>),
{
    visit_client_messages(bytes, |_, _| Ok(None), on_msg)
}

/// Zero-copy decode of Stage 4/5 client messages into a caller-reused scratch `Vec`.
pub fn decode_client_stage4_payload_into<'a>(
    bytes: &'a [u8],
    out: &mut Vec<Stage4ClientMessageRef<'a>>,
) -> Result<(), GameMessageDecodeError> {
    out.clear();
    for_each_client_stage4_message(bytes, |msg| out.push(msg))
}

/// Unpacks either a single Stage 4/5 game message or a `NetworkMessageBatch` (`eid = 3`).
pub fn decode_client_stage4_payload(
    bytes: &[u8],
) -> Result<Vec<Stage4ClientMessage>, GameMessageDecodeError> {
    let mut items = Vec::with_capacity(1);
    for_each_client_stage4_message(bytes, |msg| items.push(msg.to_owned()))?;
    Ok(items)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PlayerLoginMessage<'a> {
    pub player: i32,
    pub name: &'a str,
    pub shard_id: &'a str,
    pub server: bool,
    pub von_disabled: bool,
    pub von_codec_quality: i32,
    pub battl_eye: bool,
    pub steam_server_id: u64,
    pub steam_secure: bool,
    pub sig_ver_required: u32,
    pub create_time: u32,
}

impl<'a> PlayerLoginMessage<'a> {
    pub fn decode_at(bytes: &'a [u8], pos: &mut usize) -> Result<Self, GameMessageDecodeError> {
        let actual = decode_uleb128(bytes, pos)?;
        if actual != 2 {
            return Err(GameMessageDecodeError::UnexpectedMessageId { expected: 2, actual });
        }
        Ok(Self {
            player: decode_i32_le(bytes, pos)?,
            name: decode_rstring(bytes, pos)?,
            shard_id: decode_rstring(bytes, pos)?,
            server: decode_bool(bytes, pos)?,
            von_disabled: decode_bool(bytes, pos)?,
            von_codec_quality: decode_i32_le(bytes, pos)?,
            battl_eye: decode_bool(bytes, pos)?,
            steam_server_id: decode_u64_le(bytes, pos)?,
            steam_secure: decode_bool(bytes, pos)?,
            sig_ver_required: decode_uleb128(bytes, pos)?,
            create_time: decode_u32_le(bytes, pos)?,
        })
    }


    /// Encodes `enum = 2` (`PlayerLogin`) matching `.423` (`0x14088EFE0`, `0x1408A3050`, `opt = 0`).
    pub fn encode(&self) -> Result<Vec<u8>, GameMessageEncodeError> {
        let mut out = Vec::with_capacity(28 + self.name.len() + self.shard_id.len());
        self.encode_into(&mut out)?;
        Ok(out)
    }

    pub fn encode_into(&self, out: &mut Vec<u8>) -> Result<(), GameMessageEncodeError> {
        if self.player <= 2 {
            return Err(GameMessageEncodeError::InvalidPlayerId);
        }
        if self.name.as_bytes().contains(&0) || self.shard_id.as_bytes().contains(&0) {
            return Err(GameMessageEncodeError::InteriorNul);
        }
        encode_uleb128(2, out);
        out.extend_from_slice(&self.player.to_le_bytes());
        out.extend_from_slice(self.name.as_bytes());
        out.push(0);
        out.extend_from_slice(self.shard_id.as_bytes());
        out.push(0);
        out.push(u8::from(self.server));
        out.push(u8::from(self.von_disabled));
        out.extend_from_slice(&self.von_codec_quality.to_le_bytes());
        out.push(u8::from(self.battl_eye));
        out.extend_from_slice(&self.steam_server_id.to_le_bytes());
        out.push(u8::from(self.steam_secure));
        encode_uleb128(self.sig_ver_required, out);
        out.extend_from_slice(&self.create_time.to_le_bytes());
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ServerHostnameMessage<'a> {
    pub hostname: &'a str,
    pub flags: u32,
}

impl<'a> ServerHostnameMessage<'a> {
    pub fn decode_at(bytes: &'a [u8], pos: &mut usize) -> Result<Self, GameMessageDecodeError> {
        let actual = decode_uleb128(bytes, pos)?;
        if actual != 89 {
            return Err(GameMessageDecodeError::UnexpectedMessageId { expected: 89, actual });
        }
        Ok(Self {
            hostname: decode_rstring(bytes, pos)?,
            flags: decode_uleb128(bytes, pos)?,
        })
    }


    /// Encodes `enum = 0x59` (`89`) matching `.423` (`0x14088FA30`, `0x1408A3A30`, `opt = 0`).
    pub fn encode(&self) -> Result<Vec<u8>, GameMessageEncodeError> {
        let mut out = Vec::with_capacity(4 + self.hostname.len());
        self.encode_into(&mut out)?;
        Ok(out)
    }

    pub fn encode_into(&self, out: &mut Vec<u8>) -> Result<(), GameMessageEncodeError> {
        if self.hostname.as_bytes().contains(&0) {
            return Err(GameMessageEncodeError::InteriorNul);
        }
        encode_uleb128(0x59, out);
        out.extend_from_slice(self.hostname.as_bytes());
        out.push(0);
        encode_uleb128(self.flags, out);
        Ok(())
    }
}

// ============================================================================
// 2. 0xDDD15072 (MAGIC_DESTROY_PLAYER) Graceful Disconnect Decoder
// ============================================================================

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DestroyPlayerError {
    InvalidFlags,
    InvalidMagic,
    InvalidPayloadLength,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DestroyPlayerMessage {
    pub close_flag: u8,
    pub payload_len: usize,
}

impl DestroyPlayerMessage {
    /// Decodes `0xDDD15072` matching `0x1408B7D54..0x1408B7E1A`:
    /// - `flags & 0x08 == 0 && flags & 0x01 != 0`
    /// - `payload_len >= 4`
    /// - `payload_len == 5` -> `close_flag = u8[4]`
    /// - `payload_len == 4` or `payload_len > 5` -> `close_flag = 1`
    pub fn decode(flags: u16, payload: &[u8]) -> Result<Self, DestroyPlayerError> {
        if !dispatch_flags_valid(flags) {
            return Err(DestroyPlayerError::InvalidFlags);
        }
        Self::decode_payload(payload)
    }

    pub fn decode_payload(payload: &[u8]) -> Result<Self, DestroyPlayerError> {
        let magic = read_u32_le(payload, 0).ok_or(DestroyPlayerError::InvalidPayloadLength)?;
        if magic != MAGIC_DESTROY_PLAYER {
            return Err(DestroyPlayerError::InvalidMagic);
        }
        let close_flag = if payload.len() == 5 { payload[4] } else { 1 };
        Ok(Self {
            close_flag,
            payload_len: payload.len(),
        })
    }
}

// ============================================================================
// 3. SegmentedDataManager (0x0D0369AA, 0x0DAA0369, 0x03690DAA) & PBO Channels
// ============================================================================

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
pub enum SegmentedDataError {
    InvalidFlags,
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
    InvalidPboPayload(PboPayloadError),
}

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
    pub fn decode(flags: u16, payload: &'a [u8]) -> Result<Self, SegmentedDataError> {
        if !dispatch_flags_valid(flags) {
            return Err(SegmentedDataError::InvalidFlags);
        }
        Self::decode_payload(payload)
    }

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

/// Outbound `SegmentedDataManager` frame encoder matching `0x1408D5330` / `0x1408D55E0`.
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
    let total_compressed_len =
        u32::try_from(compressed_data.len()).map_err(|_| SegmentedDataError::TransferLimitExceeded)?;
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
    let mut frames = Vec::with_capacity(compressed_data.len().div_ceil(MAX_SEGMENT_PAYLOAD_LEN) + 1);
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SegmentedMessageKind {
    SinglePacket,
    SegmentChunk,
    TransferEnd,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PboChannelKind {
    Challenge,
    ManifestClientToServer,
    ManifestServerToClient,
    Verdict,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SegmentedMessageSummary {
    pub kind: SegmentedMessageKind,
    pub transfer_id: u32,
    pub channel_id: u32,
    pub compression_type: Option<CompressionType>,
    pub completed_compressed_len: Option<u32>,
    pub pbo_channel: Option<PboChannelKind>,
}

impl SegmentedMessageSummary {
    pub const fn diagnostic_classification(self) -> &'static str {
        match (self.kind, self.pbo_channel) {
            (_, Some(PboChannelKind::Challenge)) => "segmented_pbo_ch0_challenge",
            (_, Some(PboChannelKind::ManifestClientToServer)) => "segmented_pbo_ch1_manifest_c2s",
            (_, Some(PboChannelKind::ManifestServerToClient)) => "segmented_pbo_ch1_manifest_s2c",
            (_, Some(PboChannelKind::Verdict)) => "segmented_pbo_ch2_verdict",
            (SegmentedMessageKind::SinglePacket, None) => "segmented_data_single",
            (SegmentedMessageKind::SegmentChunk, None) => "segmented_data_chunk",
            (SegmentedMessageKind::TransferEnd, None) => "segmented_data_end",
        }
    }
}

#[derive(Debug)]
struct ActiveSegmentedTransfer {
    transfer_id: u32,
    total_compressed_len: u32,
    received_bytes: u32,
    fragments: Vec<(usize, Vec<u8>)>,
    covered_ranges: Vec<(usize, usize)>,
}

impl ActiveSegmentedTransfer {
    fn new(transfer_id: u32, total_compressed_len: u32) -> Result<Self, SegmentedDataError> {
        let len = total_compressed_len as usize;
        if len > MAX_SEGMENTED_TRANSFER_COMPRESSED_LEN {
            return Err(SegmentedDataError::TransferLimitExceeded);
        }
        Ok(Self {
            transfer_id,
            total_compressed_len,
            received_bytes: 0,
            fragments: Vec::new(),
            covered_ranges: Vec::new(),
        })
    }

    fn write_segment(&mut self, offset: u32, data: &[u8]) -> Result<(), SegmentedDataError> {
        let start = offset as usize;
        let end = start
            .checked_add(data.len())
            .filter(|&e| e <= self.total_compressed_len as usize)
            .ok_or(SegmentedDataError::TotalLengthMismatch)?;
        if start == end {
            return Ok(());
        }
        let insert_idx = self
            .covered_ranges
            .partition_point(|&(r_start, _)| r_start < start);
        if insert_idx > 0 && self.covered_ranges[insert_idx - 1].1 > start {
            return Err(SegmentedDataError::OverlappingSegment);
        }
        if insert_idx < self.covered_ranges.len() && self.covered_ranges[insert_idx].0 < end {
            return Err(SegmentedDataError::OverlappingSegment);
        }
        self.covered_ranges.insert(insert_idx, (start, end));
        if insert_idx + 1 < self.covered_ranges.len()
            && self.covered_ranges[insert_idx].1 == self.covered_ranges[insert_idx + 1].0
        {
            self.covered_ranges[insert_idx].1 = self.covered_ranges[insert_idx + 1].1;
            self.covered_ranges.remove(insert_idx + 1);
        }
        if insert_idx > 0 && self.covered_ranges[insert_idx - 1].1 == self.covered_ranges[insert_idx].0
        {
            self.covered_ranges[insert_idx - 1].1 = self.covered_ranges[insert_idx].1;
            self.covered_ranges.remove(insert_idx);
        }
        self.fragments.push((start, data.to_vec()));
        self.received_bytes = self
            .received_bytes
            .checked_add(data.len() as u32)
            .filter(|&sum| sum <= self.total_compressed_len)
            .ok_or(SegmentedDataError::TotalLengthMismatch)?;
        Ok(())
    }

    fn assemble(self) -> Result<Vec<u8>, SegmentedDataError> {
        let total = self.total_compressed_len as usize;
        if self.received_bytes != self.total_compressed_len
            || self.covered_ranges != [(0, total)]
        {
            return Err(SegmentedDataError::IncompleteTransfer);
        }
        let mut buf = vec![0u8; total];
        for (start, chunk) in self.fragments {
            buf[start..start + chunk.len()].copy_from_slice(&chunk);
        }
        Ok(buf)
    }
}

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
    ) -> Result<SegmentedMessageSummary, SegmentedDataError> {
        match msg {
            SegmentedWireMessage::CompressedData {
                transfer_id,
                channel_id,
                compressed_len,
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
                Ok(SegmentedMessageSummary {
                    kind: SegmentedMessageKind::SinglePacket,
                    transfer_id,
                    channel_id,
                    compression_type: Some(compression_type),
                    completed_compressed_len: Some(compressed_len),
                    pbo_channel,
                })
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
                Ok(SegmentedMessageSummary {
                    kind: SegmentedMessageKind::SegmentChunk,
                    transfer_id,
                    channel_id,
                    compression_type: None,
                    completed_compressed_len: None,
                    pbo_channel: None,
                })
            }
            SegmentedWireMessage::CompressedDataEnd {
                transfer_id,
                channel_id,
                total_compressed_len,
                compression_type,
                ..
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
                let completed = slot.take().unwrap().assemble()?;
                let pbo_channel = if compression_type == CompressionType::Raw {
                    classify_raw_pbo_payload(channel_id, &completed)
                        .map_err(SegmentedDataError::InvalidPboPayload)?
                } else {
                    None
                };
                Ok(SegmentedMessageSummary {
                    kind: SegmentedMessageKind::TransferEnd,
                    transfer_id,
                    channel_id,
                    compression_type: Some(compression_type),
                    completed_compressed_len: Some(total_compressed_len),
                    pbo_channel,
                })
            }
        }
    }
}

// ============================================================================
// 4. Inner PBO Verification Channel Decoders (Channels 0, 1, 2)
// ============================================================================

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PboPayloadError {
    Truncated,
    LengthOverflow,
    PayloadTooLarge,
    EntryCountExceeded,
    TrailingBytes,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PboChallengeEntry<'a> {
    pub name: &'a [u8],
    pub hash: &'a [u8],
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PboChallengeMessage<'a> {
    pub entries: Vec<PboChallengeEntry<'a>>,
}

impl<'a> PboChallengeMessage<'a> {
    /// Channel 0 C->S (`0x1408BAA00` / `0x1408BEBB0`):
    /// `4 <= len <= 8 MiB`, `count <= 0x80000`, `count * (u32+name, u32+hash)`.
    pub fn decode(bytes: &'a [u8]) -> Result<Self, PboPayloadError> {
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
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PboManifestEntry<'a> {
    pub entry_id: u64,
    pub name: &'a [u8],
    pub path: &'a [u8],
    pub signature: &'a [u8],
    pub hash: &'a [u8],
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PboManifestMessage<'a> {
    pub entries: Vec<PboManifestEntry<'a>>,
    pub gproj_hash: Option<u32>,
}

impl<'a> PboManifestMessage<'a> {
    /// Channel 1 C<->S (`0x1408BAC80` / `0x1408BD200` / `0x1408BD650`):
    /// `count <= 0x80000`, `count * (u64 id, name, path, sig, hash)` + optional trailing `u32` (C->S).
    pub fn decode(bytes: &'a [u8]) -> Result<Self, PboPayloadError> {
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
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PboVerdictMessage<'a> {
    pub values: Vec<u32>,
    pub status: u32,
    pub detail: &'a [u8],
    pub trailing_word: Option<u32>,
}

impl<'a> PboVerdictMessage<'a> {
    /// Channel 2 S->C (`0x1408BAB20` / `0x1408BD3B0`):
    /// `count <= 0x80000`, `[u32; count]`, `status: u32`, `detail: u32+bytes`, optional trailing `u32`.
    pub fn decode(bytes: &'a [u8]) -> Result<Self, PboPayloadError> {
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
        let status = read_u32_le(bytes, pos).ok_or(PboPayloadError::Truncated)?;
        pos += 4;
        let detail = read_len_prefixed_bytes(bytes, &mut pos)?;
        let trailing_word = match bytes.len() - pos {
            0 => None,
            4 => Some(read_u32_le(bytes, pos).unwrap()),
            _ => return Err(PboPayloadError::TrailingBytes),
        };
        Ok(Self {
            values,
            status,
            detail,
            trailing_word,
        })
    }
}

pub fn classify_raw_pbo_payload(
    channel_id: u32,
    bytes: &[u8],
) -> Result<Option<PboChannelKind>, PboPayloadError> {
    match channel_id {
        0 => {
            PboChallengeMessage::decode(bytes)?;
            Ok(Some(PboChannelKind::Challenge))
        }
        1 => {
            let manifest = PboManifestMessage::decode(bytes)?;
            Ok(Some(if manifest.gproj_hash.is_some() {
                PboChannelKind::ManifestClientToServer
            } else {
                PboChannelKind::ManifestServerToClient
            }))
        }
        2 => {
            PboVerdictMessage::decode(bytes)?;
            Ok(Some(PboChannelKind::Verdict))
        }
        _ => Ok(None),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ticket_fragment_wire(offset: u32, mask: u32, data: &[u8]) -> Vec<u8> {
        let mut out = Vec::with_capacity(AUTH_FRAGMENT_HEADER_LEN + data.len());
        out.extend_from_slice(&MAGIC_AUTH_PLAYER.to_le_bytes());
        out.extend_from_slice(&offset.to_le_bytes());
        out.extend_from_slice(&(data.len() as u32).to_le_bytes());
        out.extend_from_slice(&mask.to_le_bytes());
        out.extend_from_slice(data);
        out
    }

    fn completed_record_bytes(aux: &[u8], ticket: &[u8]) -> Vec<u8> {
        let mut out = Vec::with_capacity(8 + aux.len() + ticket.len());
        out.extend_from_slice(&(aux.len() as u32).to_le_bytes());
        out.extend_from_slice(aux);
        out.extend_from_slice(&(ticket.len() as u32).to_le_bytes());
        out.extend_from_slice(ticket);
        out
    }

    #[test]
    fn attachments_and_empty_messages_preserve_next_frame() {
        let mut bytes = vec![3, 6, 13, 95, 120, 150, 1, 128, 1, 42];
        bytes.extend([0; 20]);
        bytes.extend([151, 1, 128, 1, 131, 1]);
        let events = decode_client_stage4_payload(&bytes).unwrap();
        assert_eq!(events.len(), 6);
        assert!(matches!(events[5], Stage4ClientMessage::RequestRespawn(_)));
        assert!(decode_client_stage4_payload(&bytes[..29]).is_err());
    }

    #[test]
    fn mixed_batches_validate_boundaries_before_dispatch() {
        let mut events = Vec::new();
        let mut visit = |bytes: &[u8]| {
            visit_client_messages(
                bytes,
                |eid, _| Ok((eid == 152).then_some(4)),
                |msg| events.push(msg.to_owned()),
            )
        };
        // A truncated control suffix must not partially advance client state.
        assert!(visit(&[3, 2, 5, 9, 4, 128]).is_err());
        assert!(visit(&[3, 2, 5, 9, 3, 0]).is_err());
        assert!(visit(&[155, 1]).is_err());
        visit(&[3, 4, 5, 9, 152, 1, 0, 42, 7, 0, 0, 0, 0, 131, 1]).unwrap();
        assert_eq!(events.len(), 4);
        assert_eq!(events[1], Stage4ClientMessage::RawGame {eid: 152, payload: vec![152, 1, 0, 42]});
        assert!(matches!(events[3], Stage4ClientMessage::RequestRespawn(_)));

        let opaque = [3, 3, 5, 9, 33, 1, 131, 1];
        assert_eq!(decode_client_stage4_payload(&opaque).unwrap(),
            [Stage4ClientMessage::RawGame {eid: 3, payload: opaque.to_vec()}]);
    }

    #[test]
    fn auth_ticket_single_and_multi_fragment_reassembly_matches_pe_rules() {
        // Single-fragment exact completion with mask = 0xFFFF_FFFF (neg(1 << 0)).
        let record = completed_record_bytes(b"aux!", b"SECRET_STEAM_TICKET_BYTES");
        let wire = ticket_fragment_wire(0, 0xFFFF_FFFF, &record);
        let frag = AuthTicketFragment::decode(0x4001, &wire).unwrap();
        assert!(!format!("{frag:?}").contains("SECRET_STEAM_TICKET_BYTES"));

        let mut reassembler = AuthTicketReassembler::new();
        assert_eq!(
            reassembler.push(frag).unwrap(),
            TicketAssemblyStatus::Completed {
                aux_len: 4,
                ticket_len: 25,
                total_len: record.len(),
            }
        );
        assert!(reassembler.is_complete());
        assert!(!format!("{reassembler:?}").contains("SECRET_STEAM_TICKET_BYTES"));
        let parsed = reassembler.completed_record().unwrap().unwrap();
        assert_eq!(parsed.aux(), b"aux!");
        assert_eq!(parsed.ticket(), b"SECRET_STEAM_TICKET_BYTES");
        assert!(!format!("{parsed:?}").contains("SECRET_STEAM_TICKET_BYTES"));

        // Duplicate/late fragment after completion does not overwrite validated bytes.
        let mut tamper = record.clone();
        tamper[10] ^= 0xFF;
        let late_wire = ticket_fragment_wire(0, 0xFFFF_FFFF, &tamper);
        let late = AuthTicketFragment::decode(0x4001, &late_wire).unwrap();
        assert_eq!(
            reassembler.push(late).unwrap(),
            TicketAssemblyStatus::AlreadyComplete {
                total_len: record.len(),
            }
        );
        assert_eq!(
            reassembler.completed_record().unwrap().unwrap().ticket(),
            b"SECRET_STEAM_TICKET_BYTES"
        );

        // Multi-fragment out-of-order reassembly: 1024-byte chunk 0 (mask 1<<0) + tail chunk 1 (mask neg(1<<1)).
        let big_ticket = vec![0x5Au8; 1200];
        let big_record = completed_record_bytes(b"meta", &big_ticket);
        assert_eq!(big_record.len(), 1212);
        let mut multi = AuthTicketReassembler::new();
        let frag1_wire = ticket_fragment_wire(0x0400, (!0u32) << 1, &big_record[0x0400..]);
        let frag1 = AuthTicketFragment::decode(0x4001, &frag1_wire).unwrap();
        assert_eq!(
            multi.push(frag1).unwrap(),
            TicketAssemblyStatus::Pending {
                accumulated_mask: 0xFFFF_FFFE,
                len: 1212,
            }
        );
        let frag0_wire = ticket_fragment_wire(0, 1 << 0, &big_record[..0x0400]);
        let frag0 = AuthTicketFragment::decode(0x4001, &frag0_wire).unwrap();
        assert_eq!(
            multi.push(frag0).unwrap(),
            TicketAssemblyStatus::Completed {
                aux_len: 4,
                ticket_len: 1200,
                total_len: 1212,
            }
        );
        assert_eq!(
            multi.completed_record().unwrap().unwrap().ticket(),
            big_ticket.as_slice()
        );
    }

    #[test]
    fn auth_ticket_rejects_malformed_flags_bounds_and_completed_record_lengths() {
        // Bad dispatch flags (bit 0x08 set, or bit 0x01 missing).
        let wire = ticket_fragment_wire(0, 1, b"abc");
        assert_eq!(
            AuthTicketFragment::decode(0x0009, &wire),
            Err(AuthFragmentError::InvalidFlags)
        );
        assert_eq!(
            AuthTicketFragment::decode(0x0000, &wire),
            Err(AuthFragmentError::InvalidFlags)
        );

        // Offset > 0x4000, len == 0, len > 0x400, mismatch between header len and payload len.
        assert_eq!(
            AuthTicketFragment::decode(0x0001, &ticket_fragment_wire(0x4001, 1, b"a")),
            Err(AuthFragmentError::OffsetOutOfRange)
        );
        assert_eq!(
            AuthTicketFragment::decode(0x0001, &ticket_fragment_wire(0, 1, b"")),
            Err(AuthFragmentError::InvalidPayloadLength)
        );
        assert_eq!(
            AuthTicketFragment::decode(0x0001, &ticket_fragment_wire(0, 1, &[0u8; 0x401])),
            Err(AuthFragmentError::InvalidPayloadLength)
        );
        let mut mismatched = ticket_fragment_wire(0, 1, b"abcd");
        mismatched[8..12].copy_from_slice(&3u32.to_le_bytes());
        assert_eq!(
            AuthTicketFragment::decode(0x0001, &mismatched),
            Err(AuthFragmentError::LengthMismatch)
        );

        // Boundary: offset == 0x4000 with len == 0x400 -> end == 0x4400 succeeds.
        let mut boundary = AuthTicketReassembler::new();
        let max_wire = ticket_fragment_wire(0x4000, 1, &[0x11; 0x400]);
        let max_frag = AuthTicketFragment::decode(0x4001, &max_wire).unwrap();
        assert_eq!(
            boundary.push(max_frag).unwrap(),
            TicketAssemblyStatus::Pending {
                accumulated_mask: 1,
                len: AUTH_TICKET_MAX_BUFFER_LEN,
            }
        );

        // Completed record with trailing byte or short ticket_len must fail exact length check.
        let mut trailing = completed_record_bytes(b"a", b"bc");
        trailing.push(0);
        let mut reassembler = AuthTicketReassembler::new();
        let bad_wire = ticket_fragment_wire(0, 0xFFFF_FFFF, &trailing);
        let bad_frag = AuthTicketFragment::decode(0x0001, &bad_wire).unwrap();
        assert_eq!(
            reassembler.push(bad_frag),
            Err(AuthFragmentError::InvalidCompletedRecord(
                AuthRecordError::TrailingOrMissingBytes
            ))
        );
        assert_eq!(CompletedAuthTicket::parse(&[0, 0, 0]), Err(AuthRecordError::TooShort));
        assert_eq!(
            CompletedAuthTicket::parse(&[1, 0, 0, 0]),
            Err(AuthRecordError::AuxLengthOutOfRange)
        );
        assert_eq!(
            CompletedAuthTicket::parse(&[0, 0, 0, 0, 1, 0]),
            Err(AuthRecordError::TicketLengthOutOfRange)
        );
    }

    #[test]
    fn destroy_player_decoder_matches_pe_length_and_flag_rules() {
        let mut len4 = MAGIC_DESTROY_PLAYER.to_le_bytes().to_vec();
        assert_eq!(
            DestroyPlayerMessage::decode(0x4001, &len4),
            Ok(DestroyPlayerMessage {
                close_flag: 1,
                payload_len: 4
            })
        );
        len4.push(0);
        assert_eq!(
            DestroyPlayerMessage::decode(0x0001, &len4),
            Ok(DestroyPlayerMessage {
                close_flag: 0,
                payload_len: 5
            })
        );
        len4[4] = 0x2A;
        assert_eq!(
            DestroyPlayerMessage::decode(0x0001, &len4),
            Ok(DestroyPlayerMessage {
                close_flag: 0x2A,
                payload_len: 5
            })
        );
        // Any len > 5 keeps close_flag = 1 even when byte 4 is 0.
        len4[4] = 0;
        len4.push(99);
        assert_eq!(
            DestroyPlayerMessage::decode(0x0001, &len4),
            Ok(DestroyPlayerMessage {
                close_flag: 1,
                payload_len: 6
            })
        );
        assert_eq!(
            DestroyPlayerMessage::decode(0x0008, &len4[..4]),
            Err(DestroyPlayerError::InvalidFlags)
        );
        assert_eq!(
            DestroyPlayerMessage::decode(0x0001, &len4[..3]),
            Err(DestroyPlayerError::InvalidPayloadLength)
        );
    }

    #[test]
    fn segmented_data_roundtrip_boundaries_and_pbo_channels() {
        // Build Channel 0 (PBO challenge) raw payload <= 462B (single packet 0x0D0369AA).
        let mut ch0 = Vec::new();
        ch0.extend_from_slice(&1u32.to_le_bytes());
        ch0.extend_from_slice(&7u32.to_le_bytes());
        ch0.extend_from_slice(b"bin.pbo");
        ch0.extend_from_slice(&4u32.to_le_bytes());
        ch0.extend_from_slice(&[1, 2, 3, 4]);

        let single_frames =
            encode_segmented_outbound(77, 0, 42, ch0.len() as u32, CompressionType::Raw, &ch0)
                .unwrap();
        assert_eq!(single_frames.len(), 1);
        let msg = SegmentedWireMessage::decode(0x0001, &single_frames[0]).unwrap();
        let mut rx = SegmentedDataReceiver::new();
        let summary = rx.feed(msg).unwrap();
        assert_eq!(summary.kind, SegmentedMessageKind::SinglePacket);
        assert_eq!(summary.pbo_channel, Some(PboChannelKind::Challenge));
        assert_eq!(summary.diagnostic_classification(), "segmented_pbo_ch0_challenge");

        // Exact 462B boundary stays single-packet; 463B splits into 2 chunks + end (3 frames).
        let at_462 = vec![0xAB; MAX_SEGMENT_PAYLOAD_LEN];
        assert_eq!(
            encode_segmented_outbound(1, 0, 0, 462, CompressionType::Lz4, &at_462)
                .unwrap()
                .len(),
            1
        );
        assert_eq!(
            encode_segmented_outbound(1, 0, 0, 462, CompressionType::Raw, &[])
                .unwrap()
                .len(),
            0
        );

        // Channel 1 C->S manifest > 462B (with trailing gproj_hash).
        let mut ch1 = Vec::new();
        ch1.extend_from_slice(&1u32.to_le_bytes());
        ch1.extend_from_slice(&99u64.to_le_bytes());
        for s in [b"scripts.pbo".as_slice(), b"dta\\scripts.pbo", b"sigbytes", &[0xEE; 460]] {
            ch1.extend_from_slice(&(s.len() as u32).to_le_bytes());
            ch1.extend_from_slice(s);
        }
        ch1.extend_from_slice(&0x1234_5678u32.to_le_bytes());
        assert!(ch1.len() > MAX_SEGMENT_PAYLOAD_LEN);

        let multi_frames = encode_segmented_outbound(
            88,
            1,
            0,
            ch1.len() as u32,
            CompressionType::Raw,
            &ch1,
        )
        .unwrap();
        assert_eq!(multi_frames.len(), 3);
        for (idx, frame) in multi_frames.iter().enumerate() {
            let decoded = SegmentedWireMessage::decode(0x4001, frame).unwrap();
            let res = rx.feed(decoded).unwrap();
            if idx < 2 {
                assert_eq!(res.kind, SegmentedMessageKind::SegmentChunk);
                assert_eq!(res.pbo_channel, None);
            } else {
                assert_eq!(res.kind, SegmentedMessageKind::TransferEnd);
                assert_eq!(res.pbo_channel, Some(PboChannelKind::ManifestClientToServer));
            }
        }

        // Channel 2 verdict decoder (S->C) with optional trailing u32.
        let mut ch2 = Vec::new();
        ch2.extend_from_slice(&2u32.to_le_bytes());
        ch2.extend_from_slice(&10u32.to_le_bytes());
        ch2.extend_from_slice(&20u32.to_le_bytes());
        ch2.extend_from_slice(&0u32.to_le_bytes());
        ch2.extend_from_slice(&2u32.to_le_bytes());
        ch2.extend_from_slice(b"ok");
        assert_eq!(
            classify_raw_pbo_payload(2, &ch2),
            Ok(Some(PboChannelKind::Verdict))
        );
        ch2.extend_from_slice(&5u32.to_le_bytes());
        assert_eq!(
            classify_raw_pbo_payload(2, &ch2),
            Ok(Some(PboChannelKind::Verdict))
        );
        ch2.push(0);
        assert_eq!(
            classify_raw_pbo_payload(2, &ch2),
            Err(PboPayloadError::TrailingBytes)
        );
    }

    #[test]
    fn segmented_data_rejects_invalid_ids_lengths_overlaps_and_incomplete_ends() {
        assert_eq!(
            encode_segmented_outbound(INVALID_TRANSFER_ID, 0, 0, 10, CompressionType::Raw, b"abc"),
            Err(SegmentedDataError::InvalidTransferId)
        );

        let mut bad_single = encode_segmented_outbound(5, 0, 0, 4, CompressionType::Raw, b"abcd")
            .unwrap()
            .pop()
            .unwrap();
        bad_single.push(0);
        assert_eq!(
            SegmentedWireMessage::decode(0x0001, &bad_single),
            Err(SegmentedDataError::InvalidPayloadLength)
        );

        let mut bad_codec = encode_segmented_outbound(5, 0, 0, 4, CompressionType::Raw, b"abcd")
            .unwrap()
            .pop()
            .unwrap();
        bad_codec[24..28].copy_from_slice(&4u32.to_le_bytes());
        assert_eq!(
            SegmentedWireMessage::decode(0x0001, &bad_codec),
            Err(SegmentedDataError::UnsupportedCompressionType)
        );

        // Overlapping segments must be rejected and incomplete end rejected.
        let mut rx = SegmentedDataReceiver::new();
        let data = vec![0x33; 500];
        let frames =
            encode_segmented_outbound(10, 0, 0, 500, CompressionType::Zlib, &data).unwrap();
        let seg0 = SegmentedWireMessage::decode(0x0001, &frames[0]).unwrap();
        rx.feed(seg0).unwrap();
        assert_eq!(rx.feed(seg0), Err(SegmentedDataError::OverlappingSegment));
        let end = SegmentedWireMessage::decode(0x0001, &frames[2]).unwrap();
        assert_eq!(rx.feed(end), Err(SegmentedDataError::IncompleteTransfer));

        // Claiming an 8 MiB total_compressed_len in a 1-chunk header must not pre-allocate 8 MiB.
        let transfer = ActiveSegmentedTransfer::new(77, MAX_SEGMENTED_TRANSFER_COMPRESSED_LEN as u32).unwrap();
        assert!(transfer.fragments.is_empty());
        assert_eq!(transfer.covered_ranges.capacity(), 0);
    }

    #[test]
    fn uleb128_player_login_server_hostname_and_aux_steam_id_match_pe_schema() {
        let mut buf = Vec::new();
        encode_uleb128(0, &mut buf);
        encode_uleb128(2, &mut buf);
        encode_uleb128(0x59, &mut buf);
        encode_uleb128(128, &mut buf);
        encode_uleb128(0x4000, &mut buf);
        assert_eq!(buf, [0x00, 0x02, 0x59, 0x80, 0x01, 0x80, 0x80, 0x01]);

        let hostname = ServerHostnameMessage {
            hostname: "",
            flags: 0,
        }
        .encode()
        .unwrap();
        assert_eq!(hostname, [0x59, 0x00, 0x00]);
        assert_eq!(PlayerStateMessage { client_state: 3 }.encode(), [0x05, 0x03]);
        assert_eq!(
            PlayerStateMessage { client_state: 128 }.encode(),
            [0x05, 0x80, 0x01]
        );
        assert_eq!(
            PlayerStateMessage { client_state: 0x4000 }.encode(),
            [0x05, 0x80, 0x80, 0x01]
        );
        assert_eq!(
            ServerHostnameMessage {
                hostname: "bad\0name",
                flags: 0,
            }
            .encode(),
            Err(GameMessageEncodeError::InteriorNul)
        );

        let login = PlayerLoginMessage {
            player: 3,
            name: "",
            shard_id: "",
            server: false,
            von_disabled: true,
            von_codec_quality: 10,
            battl_eye: false,
            steam_server_id: 0x0140_0001_0000_0007,
            steam_secure: true,
            sig_ver_required: 0,
            create_time: 0x1234_5678,
        }
        .encode()
        .unwrap();
        assert_eq!(login.len(), 28);
        assert_eq!(login[0], 0x02);
        assert_eq!(&login[1..5], &3_i32.to_le_bytes());
        assert_eq!(&login[5..7], &[0x00, 0x00]);
        assert_eq!(login[7], 0x00); // server = false
        assert_eq!(login[8], 0x01); // von_disabled = true
        assert_eq!(&login[9..13], &10_i32.to_le_bytes());
        assert_eq!(login[13], 0x00); // battl_eye = false
        assert_eq!(&login[14..22], &0x0140_0001_0000_0007_u64.to_le_bytes());
        assert_eq!(login[22], 0x01); // steam_secure = true
        assert_eq!(login[23], 0x00); // sig_ver_required = 0
        assert_eq!(&login[24..28], &0x1234_5678_u32.to_le_bytes());

        for bad_id in [-1, 0, 1, 2] {
            assert_eq!(
                PlayerLoginMessage {
                    player: bad_id,
                    name: "",
                    shard_id: "",
                    server: false,
                    von_disabled: true,
                    von_codec_quality: 10,
                    battl_eye: false,
                    steam_server_id: 0,
                    steam_secure: false,
                    sig_ver_required: 0,
                    create_time: 0,
                }
                .encode(),
                Err(GameMessageEncodeError::InvalidPlayerId)
            );
        }
        assert_eq!(
            PlayerLoginMessage {
                player: 3,
                name: "a\0b",
                shard_id: "",
                server: false,
                von_disabled: true,
                von_codec_quality: 10,
                battl_eye: false,
                steam_server_id: 0,
                steam_secure: false,
                sig_ver_required: 0,
                create_time: 0,
            }
            .encode(),
            Err(GameMessageEncodeError::InteriorNul)
        );

        assert_eq!(parse_aux_steam_id(b"76561198000000001\0"), Some(76561198000000001));
        assert_eq!(parse_aux_steam_id(b"76561198000000001\0\0"), Some(76561198000000001));
        assert_eq!(parse_aux_steam_id(b"76561198000000001"), Some(76561198000000001));
        assert_eq!(parse_aux_steam_id(b"0\0"), None);
        assert_eq!(parse_aux_steam_id(b""), None);
        assert_eq!(parse_aux_steam_id(b"\0"), None);
        assert_eq!(parse_aux_steam_id(b" 123\0"), None);
        assert_eq!(parse_aux_steam_id(b"+123\0"), None);
        assert_eq!(parse_aux_steam_id(b"123\0extra"), None);
        assert_eq!(parse_aux_steam_id(b"123abc\0"), None);
        assert_eq!(parse_aux_steam_id(b"99999999999999999999999999"), None);

        let ticket = ZeroizingTicket::new(b"RAW_SECRET_BYTES".to_vec());
        assert!(!format!("{ticket:?}").contains("RAW_SECRET_BYTES"));
    }

    #[test]
    fn uleb128_zigzag_rstring_and_batch_roundtrip() {
        for v in [0u32, 1, 127, 128, 16_384, u32::MAX] {
            let mut buf = Vec::new();
            encode_uleb128(v, &mut buf);
            let mut pos = 0;
            assert_eq!(decode_uleb128(&buf, &mut pos), Ok(v));
            assert_eq!(pos, buf.len());
        }
        let mut pos = 0;
        assert_eq!(
            decode_uleb128(&[0x80, 0x80, 0x80, 0x80, 0x10], &mut pos),
            Err(GameMessageDecodeError::VarintOverflow)
        );

        for (signed, expected_zz) in [(0, 0), (1, 2), (-1, 3), (2, 4), (-127, 255)] {
            assert_eq!(encode_dayz_zigzag(signed), expected_zz);
            assert_eq!(decode_dayz_zigzag(expected_zz), signed);
        }

        let mut sbuf = Vec::new();
        encode_rstring("ChernarusPlus", &mut sbuf).unwrap();
        encode_rstring("", &mut sbuf).unwrap();
        let mut spos = 0;
        assert_eq!(decode_rstring(&sbuf, &mut spos), Ok("ChernarusPlus"));
        assert_eq!(decode_rstring(&sbuf, &mut spos), Ok(""));
        assert_eq!(spos, sbuf.len());

        let mut batch = Vec::new();
        encode_uleb128(3, &mut batch);
        encode_uleb128(2, &mut batch);
        batch.extend_from_slice(&PlayerStateMessage { client_state: 4 }.encode());
        batch.extend_from_slice(&PlayerStateMessage { client_state: 5 }.encode());
        let decoded = decode_network_message_batch(&batch, |bytes, pos| {
            let eid = decode_uleb128(bytes, pos)?;
            assert_eq!(eid, 5);
            decode_uleb128(bytes, pos)
        })
        .unwrap();
        assert_eq!(decoded, vec![4, 5]);
    }

    #[test]
    fn stage4_wire_codecs_roundtrip_and_redact_ticket_secrets() {
        let ss = ServerStateMessage { server_state: 2 };
        assert_eq!(ss.encode(), vec![0x04, 0x02]);
        assert_eq!(ServerStateMessage::decode(&[0x04, 0x02]), Ok(ss));
        assert_eq!(
            ServerStateMessage::decode(&[0x05, 0x02]),
            Err(GameMessageDecodeError::UnexpectedMessageId {
                expected: 4,
                actual: 5
            })
        );

        let cs = ClientStateMessage { client_state: 4 };
        assert_eq!(cs.encode(), vec![0x05, 0x04]);
        assert_eq!(ClientStateMessage::decode(&[0x05, 0x04]), Ok(cs));

        let pcs = PlayerClientStateMessage {
            dpnid: 3,
            client_state: 6,
        };
        let pcs_bytes = pcs.encode();
        assert_eq!(PlayerClientStateMessage::decode(&pcs_bytes), Ok(pcs));

        let ci = CreateIdentityMessage {
            dpnid: 3,
            playerid: 3,
            steam_id: 76561198000000011,
            steam_session_ticket: ZeroizingTicket::new(b"SECRET_IDENTITY_TICKET".to_vec()),
            id: "uid-abc".to_owned(),
            plain_id: "uid-abc".to_owned(),
            name: "Survivor".to_owned(),
            plain_name: "Survivor".to_owned(),
            face: "Face01".to_owned(),
            speaker: "Male01".to_owned(),
            pitch: 1.0,
            fullname: "Survivor Full".to_owned(),
            files_count: 12,
            client_state: 3,
            version: 130,
            build: 164446,
        };
        assert!(!format!("{ci:?}").contains("SECRET_IDENTITY_TICKET"));
        let ci_bytes = ci.encode().unwrap();
        assert_eq!(CreateIdentityMessage::decode(&ci_bytes), Ok(ci.clone()));

        // Verify live 16B ChatMessage wire byte layout: eid=12, channel=4(0x08), quality=1.0f, sender, text.
        let chat_live_bytes = [
            0x0C, 0x08, 0x00, 0x00, 0x80, 0x3F, b'S', b'u', b'r', b'v', b'i', b'v', b'o', b'r',
            0x00, 0x00,
        ];
        assert_eq!(
            decode_client_stage4_payload(&chat_live_bytes),
            Ok(vec![Stage4ClientMessage::Chat(ChatMessage {
                channel: 4,
                quality: 1.0,
                sender: "Survivor".to_owned(),
                text: String::new(),
            })])
        );

        let mh = MissionHeaderMessage::minimal_chernarus_plus();
        let mh_bytes = mh.encode().unwrap();
        assert_eq!(mh_bytes[0], 20);
        assert_eq!(MissionHeaderMessage::decode(&mh_bytes), Ok(mh.clone()));
        assert!(!mh.update_only);
        assert!(mh.add_ons.is_empty());

        let mp = MissionParamsMessage {
            param1: 1.5,
            param2: 2.5,
            params_array: vec![10.0, 20.0],
            update_only: false,
        };
        let mp_bytes = mp.encode().unwrap();
        assert_eq!(MissionParamsMessage::decode(&mp_bytes), Ok(mp));

        let st = ServerTimeMessage {
            time: 100,
            end_time: 200,
            time_content: vec![1, 2, 3],
            time_on_server: 300,
            simulation_timestamp: 400,
            water_time: 5.5,
            physics_timestamp: 500,
            initial: true,
        };
        let st_bytes = st.encode().unwrap();
        assert_eq!(ServerTimeMessage::decode(&st_bytes), Ok(st));

        let ld = LoginDataMessage {
            params: vec![0xDE, 0xAD, 0xBE, 0xEF],
        };
        let ld_bytes = ld.encode().unwrap();
        assert_eq!(LoginDataMessage::decode(&ld_bytes), Ok(ld.clone()));

        let lt = LoginTimeMessage {
            dpid: 3,
            login_time: 15,
            status: 1,
            data: "queued".to_owned(),
        };
        let lt_bytes = lt.encode().unwrap();
        assert_eq!(LoginTimeMessage::decode(&lt_bytes), Ok(lt));

        let lp = LoginPreloadMessage {
            dpid: 3,
            position: [6500.0, 12.5, 2500.0],
            yaw: 1.25,
            new_character: true,
            respawn: false,
            respawn_time: 0,
            server_version: "1.30.164446.90".to_owned(),
        };
        let lp_bytes = lp.encode().unwrap();
        let lp_dec = LoginPreloadMessage::decode(&lp_bytes).unwrap();
        assert_eq!(lp_dec.dpid, 3);
        assert_eq!(lp_dec.position, [6500.0, 12.5, 2500.0]);
        assert!((lp_dec.yaw - 1.25).abs() < 0.03);
        assert!(lp_dec.new_character);
        assert!(!lp_dec.respawn);
        assert_eq!(lp_dec.server_version, "1.30.164446.90");

        let ls = LoginStatusMessage {
            status: 0,
            data: String::new(),
        };
        let ls_bytes = ls.encode().unwrap();
        assert_eq!(LoginStatusMessage::decode(&ls_bytes), Ok(ls));

        let hive_req = AskForHiveUpdateMessage { update_type: 2 };
        let hive_req_bytes = hive_req.encode();
        assert_eq!(AskForHiveUpdateMessage::decode(&hive_req_bytes), Ok(hive_req));

        let hive_resp = AskForHiveUpdateResponseMessage {
            bin_data: vec![0xAA, 0xBB, 0xCC],
        };
        let hive_resp_bytes = hive_resp.encode().unwrap();
        assert_eq!(
            AskForHiveUpdateResponseMessage::decode(&hive_resp_bytes),
            Ok(hive_resp)
        );

        let respawn = RequestRespawnMessage;
        let respawn_bytes = respawn.encode();
        assert_eq!(respawn_bytes, vec![0x83, 0x01]);
        assert_eq!(RequestRespawnMessage::decode(&respawn_bytes), Ok(respawn));

        let lreq = LogoutRequestMessage { logout_type: 1 };
        let lreq_bytes = lreq.encode();
        assert_eq!(LogoutRequestMessage::decode(&lreq_bytes), Ok(lreq));

        let lresp = LogoutResponseMessage { time: 15 };
        let lresp_bytes = lresp.encode();
        assert_eq!(LogoutResponseMessage::decode(&lresp_bytes), Ok(lresp));

        // Batch unpack of mixed client Stage 4 messages including eid=12 ChatMessage,
        // eid=131 RequestRespawn, eid=132 LogoutRequest, and eid=135 LoginData.
        let chat = ChatMessage {
            channel: 4,
            quality: 1.0,
            sender: "Survivor".to_owned(),
            text: "init".to_owned(),
        };
        let mut batch = Vec::new();
        encode_uleb128(3, &mut batch);
        encode_uleb128(5, &mut batch);
        batch.extend_from_slice(&ClientStateMessage { client_state: 4 }.encode());
        batch.extend_from_slice(&chat.encode().unwrap());
        batch.extend_from_slice(&respawn_bytes);
        batch.extend_from_slice(&lreq_bytes);
        batch.extend_from_slice(&ld_bytes);
        let unpacked = decode_client_stage4_payload(&batch).unwrap();
        assert_eq!(
            unpacked,
            vec![
                Stage4ClientMessage::ClientState(ClientStateMessage { client_state: 4 }),
                Stage4ClientMessage::Chat(chat),
                Stage4ClientMessage::RequestRespawn(RequestRespawnMessage),
                Stage4ClientMessage::LogoutRequest(lreq),
                Stage4ClientMessage::LoginData(ld),
            ]
        );

        // Lossless RawGame preservation for unmodeled Stage 5 single and multi-item batches.
        let single_raw = [0x5A, 0x01, 0x02, 0x03];
        assert_eq!(
            decode_client_stage4_payload(&single_raw),
            Ok(vec![Stage4ClientMessage::RawGame {
                eid: 90,
                payload: single_raw.to_vec(),
            }])
        );
        let batch_raw = [0x03, 0x02, 0x5A, 0x01, 0x5B, 0x02];
        assert_eq!(
            decode_client_stage4_payload(&batch_raw),
            Ok(vec![Stage4ClientMessage::RawGame {
                eid: 3,
                payload: batch_raw.to_vec(),
            }])
        );
    }

    #[test]
    fn zero_copy_stage4_and_encode_into_scratch_buffers() {
        let mut scratch = Vec::with_capacity(256);

        let chat = ChatMessage {
            channel: 2,
            quality: 0.75,
            sender: "Alice".to_owned(),
            text: "HelloChernarus".to_owned(),
        };
        chat.encode_into(&mut scratch).unwrap();
        assert_eq!(scratch, chat.encode().unwrap());

        let login = PlayerLoginMessage {
            player: 4,
            name: "Alice",
            shard_id: "001",
            server: true,
            von_disabled: false,
            von_codec_quality: 2,
            battl_eye: false,
            steam_server_id: 9001,
            steam_secure: true,
            sig_ver_required: 2,
            create_time: 123,
        };
        scratch.clear();
        login.encode_into(&mut scratch).unwrap();
        assert_eq!(scratch, login.encode().unwrap());

        let host = ServerHostnameMessage {
            hostname: "DayZ Test",
            flags: 0,
        };
        scratch.clear();
        host.encode_into(&mut scratch).unwrap();
        assert_eq!(scratch, host.encode().unwrap());

        // Borrowed zero-copy decode of mixed batch + CreateIdentityRef ticket secrecy.
        let secret_marker = "SECRET_TICKET_DO_NOT_LOG";
        let ci = CreateIdentityMessage {
            dpnid: 11,
            playerid: 11,
            steam_id: 76561198000000011,
            steam_session_ticket: ZeroizingTicket::new(secret_marker.as_bytes().to_vec()),
            id: "uid11".to_owned(),
            plain_id: "uid11".to_owned(),
            name: "Alice".to_owned(),
            plain_name: "Alice".to_owned(),
            face: "Face01".to_owned(),
            speaker: "Male01".to_owned(),
            pitch: 1.0,
            fullname: "Alice".to_owned(),
            files_count: 0,
            client_state: 3,
            version: 130,
            build: 164446,
        };
        let mut batch = Vec::new();
        encode_uleb128(3, &mut batch);
        encode_uleb128(4, &mut batch);
        batch.extend_from_slice(&ci.encode().unwrap());
        chat.encode_into(&mut batch).unwrap();
        batch.extend_from_slice(&RequestRespawnMessage.encode());
        batch.extend_from_slice(&[0x5A, 0xAA, 0xBB]);

        let mut out_refs = Vec::new();
        decode_client_stage4_payload_into(&batch, &mut out_refs).unwrap();
        assert_eq!(out_refs.len(), 4);
        match out_refs[0] {
            Stage4ClientMessageRef::CreateIdentity(ci_ref) => {
                let dbg = format!("{ci_ref:?}");
                assert!(!dbg.contains(secret_marker));
                assert!(dbg.contains("steam_session_ticket_len"));
                assert_eq!(ci_ref.name, "Alice");
                assert_eq!(ci_ref.to_owned(), ci);
            }
            other => panic!("expected CreateIdentityRef, got {other:?}"),
        }
        assert!(matches!(
            out_refs[1],
            Stage4ClientMessageRef::Chat(ChatMessageRef {
                sender: "Alice",
                text: "HelloChernarus",
                ..
            })
        ));
        assert_eq!(
            out_refs[2],
            Stage4ClientMessageRef::RequestRespawn(RequestRespawnMessage)
        );
        assert_eq!(
            out_refs[3],
            Stage4ClientMessageRef::RawGame {
                eid: 90,
                payload: &[0x5A, 0xAA, 0xBB],
            }
        );

        let mut visited = 0usize;
        for_each_client_stage4_message(&[0x03, 0x02, 0x5A, 0x01, 0x5B, 0x02], |msg| {
            visited += 1;
            assert_eq!(
                msg,
                Stage4ClientMessageRef::RawGame {
                    eid: 3,
                    payload: &[0x03, 0x02, 0x5A, 0x01, 0x5B, 0x02],
                }
            );
        })
        .unwrap();
        assert_eq!(visited, 1);
    }

    #[test]
    fn batched_structured_pbo_eids_split_without_trailing_bytes() {
        fn encode_pbo_74(id: u32, channel: u32, data: &[u8], offset: u32, tot_size: u32) -> Vec<u8> {
            let mut out = Vec::new();
            encode_uleb128(74, &mut out);
            encode_uleb128(id, &mut out);
            encode_uleb128(channel, &mut out);
            encode_byte_array(data, MAX_PBO_DECOMPRESSED_LEN, &mut out).unwrap();
            encode_uleb128(offset, &mut out);
            encode_uleb128(tot_size, &mut out);
            out
        }
        fn encode_pbo_75(
            id: u32,
            channel: u32,
            count: u32,
            tot_size: u32,
            decompressed: u32,
            compression: i32,
        ) -> Vec<u8> {
            let mut out = Vec::new();
            encode_uleb128(75, &mut out);
            encode_uleb128(id, &mut out);
            encode_uleb128(channel, &mut out);
            encode_uleb128(count, &mut out);
            encode_uleb128(tot_size, &mut out);
            encode_uleb128(decompressed, &mut out);
            encode_uleb128(((compression << 1) ^ (compression >> 31)) as u32, &mut out);
            out
        }
        fn encode_pbo_76(
            id: u32,
            channel: u32,
            count: u32,
            data: &[u8],
            decompressed: u32,
            compression: i32,
        ) -> Vec<u8> {
            let mut out = Vec::new();
            encode_uleb128(76, &mut out);
            encode_uleb128(id, &mut out);
            encode_uleb128(channel, &mut out);
            encode_uleb128(count, &mut out);
            encode_byte_array(data, MAX_PBO_DECOMPRESSED_LEN, &mut out).unwrap();
            encode_uleb128(decompressed, &mut out);
            encode_uleb128(((compression << 1) ^ (compression >> 31)) as u32, &mut out);
            out
        }

        let seg1 = encode_pbo_74(7, 1, &[0xAA; 462], 0, 900);
        let seg2 = encode_pbo_74(7, 1, &[0xBB; 438], 462, 900);
        let end = encode_pbo_75(7, 1, 0, 900, 1200, 2);

        // Batch 1: [ClientState(4), CompressedDataSegment(74), CompressedDataSegment(74), CompressedDataEnd(75)]
        let mut batch1 = Vec::new();
        encode_uleb128(3, &mut batch1);
        encode_uleb128(4, &mut batch1);
        batch1.extend_from_slice(&ClientStateMessage { client_state: 4 }.encode());
        batch1.extend_from_slice(&seg1);
        batch1.extend_from_slice(&seg2);
        batch1.extend_from_slice(&end);

        let mut seen1 = Vec::new();
        for_each_client_stage4_message(&batch1, |msg| seen1.push(msg)).unwrap();
        assert_eq!(seen1.len(), 4);
        assert_eq!(
            seen1[0],
            Stage4ClientMessageRef::ClientState(ClientStateMessage { client_state: 4 })
        );
        assert_eq!(
            seen1[1],
            Stage4ClientMessageRef::RawGame {
                eid: 74,
                payload: &seg1,
            }
        );
        assert_eq!(
            seen1[2],
            Stage4ClientMessageRef::RawGame {
                eid: 74,
                payload: &seg2,
            }
        );
        assert_eq!(
            seen1[3],
            Stage4ClientMessageRef::RawGame {
                eid: 75,
                payload: &end,
            }
        );

        // Batch 2: [CompressedDataSegment(74), CompressedDataEnd(75)]
        let mut batch2 = Vec::new();
        encode_uleb128(3, &mut batch2);
        encode_uleb128(2, &mut batch2);
        batch2.extend_from_slice(&seg1);
        batch2.extend_from_slice(&end);

        let mut seen2 = Vec::new();
        for_each_client_stage4_message(&batch2, |msg| seen2.push(msg)).unwrap();
        assert_eq!(
            seen2,
            vec![
                Stage4ClientMessageRef::RawGame {
                    eid: 74,
                    payload: &seg1,
                },
                Stage4ClientMessageRef::RawGame {
                    eid: 75,
                    payload: &end,
                },
            ]
        );

        // Batch 3: all 8 structured PBO eids (74..=79, 87, 88) in one batch.
        let single = encode_pbo_76(8, 2, 1, &[0x11, 0x22, 0x33], 3, 0);
        let mut ask_data = Vec::new();
        encode_uleb128(77, &mut ask_data);
        encode_uleb128(2, &mut ask_data);
        encode_uleb128(1, &mut ask_data);

        let mut ans_data = Vec::new();
        encode_uleb128(78, &mut ans_data);
        encode_uleb128(2, &mut ans_data);
        encode_rstring("dz\\data\\test.rvmat", &mut ans_data).unwrap();
        encode_rstring("dayz", &mut ans_data).unwrap();
        encode_byte_array(&[1, 2, 3], MAX_PBO_DECOMPRESSED_LEN, &mut ans_data).unwrap();
        encode_byte_array(&[4, 5, 6, 7], MAX_PBO_DECOMPRESSED_LEN, &mut ans_data).unwrap();
        encode_byte_array(&[8, 9], MAX_PBO_DECOMPRESSED_LEN, &mut ans_data).unwrap();
        encode_uleb128(3, &mut ans_data);
        encode_uleb128(1, &mut ans_data);

        let mut hacked = Vec::new();
        encode_uleb128(79, &mut hacked);
        encode_uleb128(1, &mut hacked);
        encode_rstring("bad.pbo", &mut hacked).unwrap();

        let mut ask_file = Vec::new();
        encode_uleb128(87, &mut ask_file);
        encode_rstring("addons\\ai.pbo", &mut ask_file).unwrap();
        encode_uleb128(2, &mut ask_file);

        let mut ans_file = Vec::new();
        encode_uleb128(88, &mut ans_file);
        encode_rstring("addons\\ai.pbo", &mut ans_file).unwrap();
        encode_rstring("dayz", &mut ans_file).unwrap();
        encode_byte_array(&[0x06, 0x02], MAX_PBO_DECOMPRESSED_LEN, &mut ans_file).unwrap();
        encode_byte_array(&[0xAA, 0xBB], MAX_PBO_DECOMPRESSED_LEN, &mut ans_file).unwrap();
        encode_byte_array(&[0xCC, 0xDD], MAX_PBO_DECOMPRESSED_LEN, &mut ans_file).unwrap();
        encode_uleb128(3, &mut ans_file);
        encode_uleb128(2, &mut ans_file);
        encode_uleb128(0, &mut ans_file);

        let expected: Vec<(u32, &[u8])> = vec![
            (74, &seg1),
            (75, &end),
            (76, &single),
            (77, &ask_data),
            (78, &ans_data),
            (79, &hacked),
            (87, &ask_file),
            (88, &ans_file),
        ];
        let mut batch3 = Vec::new();
        encode_uleb128(3, &mut batch3);
        encode_uleb128(expected.len() as u32, &mut batch3);
        for (_, frame) in &expected {
            batch3.extend_from_slice(frame);
        }
        let mut seen3 = Vec::new();
        for_each_client_stage4_message(&batch3, |msg| seen3.push(msg)).unwrap();
        assert_eq!(seen3.len(), expected.len());
        for (actual, (eid, payload)) in seen3.into_iter().zip(expected) {
            assert_eq!(actual, Stage4ClientMessageRef::RawGame { eid, payload });
        }

        // Malformed bounds: truncated cstring & oversized data length fail closed.
        let mut truncated_79 = Vec::new();
        encode_uleb128(79, &mut truncated_79);
        encode_uleb128(1, &mut truncated_79);
        truncated_79.extend_from_slice(b"unterminated");
        assert_eq!(
            for_each_client_stage4_message(&truncated_79, |_| {}),
            Err(GameMessageDecodeError::Truncated)
        );

        let mut oversized_74 = Vec::new();
        encode_uleb128(74, &mut oversized_74);
        encode_uleb128(1, &mut oversized_74);
        encode_uleb128(0, &mut oversized_74);
        encode_uleb128((MAX_PBO_DECOMPRESSED_LEN as u32) + 1, &mut oversized_74);
        assert_eq!(
            for_each_client_stage4_message(&oversized_74, |_| {}),
            Err(GameMessageDecodeError::TooManyItems)
        );
    }

    #[test]
    fn batched_wave10_stage5_and_von_eids_split_without_trailing_bytes() {
        fn encode_uleb128_u64(mut value: u64, out: &mut Vec<u8>) {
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

        // eid=9 UpdateNetworkInputActions with 0x001, 0x010 (ScriptInputUserData), 0x020 (SyncJuncture), 0x2000, 0x4000
        let mut msg_9 = Vec::new();
        encode_uleb128(9, &mut msg_9);
        encode_uleb128(42, &mut msg_9); // frame_or_timestamp
        encode_uleb128(1, &mut msg_9); // chunk_count
        encode_uleb128(1, &mut msg_9); // chunk_id
        encode_uleb128(0x001 | 0x010 | 0x020 | 0x2000 | 0x4000, &mut msg_9); // section_mask
        encode_uleb128(1, &mut msg_9); // bit_001 count
        encode_uleb128(3, &mut msg_9); // input id
        msg_9.push(0x80); // u8 sample
        encode_uleb128(1, &mut msg_9); // bit_010 count
        encode_byte_array(&[8, 1, 0xD3, 1, 2, 3, 4, 5, 6, 7, 8], 1024, &mut msg_9).unwrap();
        encode_uleb128(1, &mut msg_9); // bit_020 count
        encode_uleb128(5, &mut msg_9); // juncture id
        encode_byte_array(&[0xAA, 0xBB], 1024, &mut msg_9).unwrap();
        msg_9.push(1); // bit_2000 present flag
        encode_uleb128_u64(0x1_0000_0005, &mut msg_9);
        // bit_4000: flags=0x05, f32 scalar(4B) + 4*vec3(48B), obj_mask=0x15, 3*u64(24B)
        msg_9.push(0x05);
        msg_9.extend_from_slice(&0.25f32.to_le_bytes());
        msg_9.extend_from_slice(&[0u8; 48]);
        msg_9.push(0x15);
        msg_9.extend_from_slice(&0x1111u64.to_le_bytes());
        msg_9.extend_from_slice(&0x2222u64.to_le_bytes());
        msg_9.extend_from_slice(&0x3333u64.to_le_bytes());
        encode_byte_array(&[0xDD, 0xEE], 1024, &mut msg_9).unwrap(); // latestMove

        // eid=30 SyncJuncture(5, params)
        let mut msg_30 = Vec::new();
        encode_uleb128(30, &mut msg_30);
        encode_uleb128(5, &mut msg_30);
        encode_byte_array(&[1, 2, 3, 4], 1024, &mut msg_30).unwrap();

        // eid=37 UpdatePositionVehicle (mask bits 0|1|3)
        let mut msg_37 = Vec::new();
        encode_uleb128(37, &mut msg_37);
        msg_37.push(0x0B); // bits 0, 1, 3
        encode_uleb128_u64(777, &mut msg_37);
        msg_37.push(8); // delta_t
        msg_37.extend_from_slice(&[0u8; 12]); // pos
        encode_uleb128(1, &mut msg_37); // pos_flags

        // eid=38 BacktrackingStateVehicle
        let mut msg_38 = Vec::new();
        encode_uleb128(38, &mut msg_38);
        encode_uleb128_u64(777, &mut msg_38);
        encode_uleb128(100, &mut msg_38);
        msg_38.extend_from_slice(&[0u8; 12 + 10 + 12 + 12]);

        // eid=53 UpdateDayZPlayer (both bit 0 and bit 1)
        let mut msg_53 = Vec::new();
        encode_uleb128(53, &mut msg_53);
        msg_53.push(0x03);
        encode_uleb128_u64(99, &mut msg_53);
        encode_byte_array(&[0x11; 49], 1024, &mut msg_53).unwrap();
        encode_byte_array(&[0x22; 48], 1024, &mut msg_53).unwrap();

        // eid=54 BacktrackingStateDayZPlayer
        let mut msg_54 = Vec::new();
        encode_uleb128(54, &mut msg_54);
        encode_uleb128_u64(99, &mut msg_54);
        encode_uleb128(200, &mut msg_54);
        msg_54.extend_from_slice(&[0u8; 12 + 10 + 4]);
        encode_uleb128(encode_dayz_zigzag(2), &mut msg_54);

        // eid=70 VoiceOn
        let mut msg_70 = Vec::new();
        encode_uleb128(70, &mut msg_70);
        msg_70.extend_from_slice(&42i32.to_le_bytes());
        msg_70.push(1);

        // eid=100 InteractBuilding
        let mut msg_100 = Vec::new();
        encode_uleb128(100, &mut msg_100);
        encode_uleb128_u64(0x1_0000_0042, &mut msg_100);
        encode_uleb128(encode_dayz_zigzag(3), &mut msg_100);

        // eid=101 ScriptRPC
        let mut msg_101 = Vec::new();
        encode_uleb128(101, &mut msg_101);
        encode_uleb128(encode_dayz_zigzag(-5), &mut msg_101);
        encode_uleb128_u64(99, &mut msg_101);
        encode_byte_array(&[0x55, 0x66], 1024, &mut msg_101).unwrap();

        // eid=122 InventoryCommand
        let mut msg_122 = Vec::new();
        encode_uleb128(122, &mut msg_122);
        encode_uleb128_u64(555, &mut msg_122);
        encode_byte_array(&[0x77, 0x88, 0x99], 1024, &mut msg_122).unwrap();

        // eid=139 VoiceLevel, eid=144 Mute, eid=145 Dpid, eid=146 BlockPlayers
        let mut msg_139 = Vec::new();
        encode_uleb128(139, &mut msg_139);
        msg_139.extend_from_slice(&2i32.to_le_bytes());

        let mut msg_144 = Vec::new();
        encode_uleb128(144, &mut msg_144);
        msg_144.push(1);

        let mut msg_145 = Vec::new();
        encode_uleb128(145, &mut msg_145);
        msg_145.extend_from_slice(&42i32.to_le_bytes());

        let mut msg_146 = Vec::new();
        encode_uleb128(146, &mut msg_146);
        encode_uleb128(2, &mut msg_146);
        encode_rstring("76561198000000001", &mut msg_146).unwrap();
        encode_rstring("76561198000000002", &mut msg_146).unwrap();

        let expected: Vec<(u32, &[u8])> = vec![
            (9, &msg_9),
            (30, &msg_30),
            (37, &msg_37),
            (38, &msg_38),
            (53, &msg_53),
            (54, &msg_54),
            (70, &msg_70),
            (100, &msg_100),
            (101, &msg_101),
            (122, &msg_122),
            (139, &msg_139),
            (144, &msg_144),
            (145, &msg_145),
            (146, &msg_146),
        ];
        let mut batch = Vec::new();
        encode_uleb128(3, &mut batch);
        encode_uleb128(expected.len() as u32, &mut batch);
        for (_, frame) in &expected {
            batch.extend_from_slice(frame);
        }

        let mut seen = Vec::new();
        for_each_client_stage4_message(&batch, |msg| seen.push(msg)).unwrap();
        assert_eq!(seen.len(), expected.len());
        for (actual, (eid, payload)) in seen.into_iter().zip(expected) {
            assert_eq!(actual, Stage4ClientMessageRef::RawGame { eid, payload });
        }
    }

    #[test]
    fn batched_wave11_combat_firearm_creature_and_respawn_split_cleanly() {
        fn encode_uleb128_u64(mut value: u64, out: &mut Vec<u8>) {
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

        // eid=26 ExplosionEffects (unpooled type + pooled surface)
        let mut msg_26 = Vec::new();
        encode_uleb128(26, &mut msg_26);
        encode_uleb128(2, &mut msg_26); // 2 sources
        encode_uleb128_u64(101, &mut msg_26);
        encode_uleb128_u64(102, &mut msg_26);
        encode_uleb128_u64(200, &mut msg_26); // directHit
        msg_26.extend_from_slice(&3i32.to_le_bytes()); // componentIndex
        msg_26.push(0);
        encode_rstring("Grenade_ChemGas", &mut msg_26).unwrap(); // comp=2 unpooled
        encode_uleb128(12, &mut msg_26); // comp=2 pooled index
        msg_26.push(0); // isWater
        msg_26.extend_from_slice(&[0u8; 12 + 12 + 12]); // pos, surfNormal, inSpeed
        msg_26.push(0); // energyFactor
        msg_26.push(0); // explosionFactor
        msg_26.extend_from_slice(&[0u8; 4]); // surfaceNoiseMultiplier

        // eid=27 FirearmEffects & eid=28 CloseCombatEffects
        let mut msg_27 = Vec::new();
        encode_uleb128(27, &mut msg_27);
        encode_uleb128_u64(300, &mut msg_27);
        msg_27.extend_from_slice(&1i32.to_le_bytes());
        encode_uleb128(5, &mut msg_27); // pooled type
        msg_27.push(0);
        encode_rstring("cp_concrete", &mut msg_27).unwrap();
        msg_27.push(0);
        msg_27.extend_from_slice(&[0u8; 12]); // pos

        let mut msg_28 = msg_27.clone();
        msg_28[0] = 28;
        msg_28.extend_from_slice(&[0u8; 12]); // surfNormal

        msg_27.extend_from_slice(&[0u8; 12 + 12 + 12 + 12 + 1]); // exitPos, surfNormal, inSpeed, outSpeed, deflected

        // eid=29 FireWeapon
        let mut msg_29 = Vec::new();
        encode_uleb128(29, &mut msg_29);
        encode_uleb128_u64(0x1_0000_0055, &mut msg_29);
        msg_29.push(0);
        encode_rstring("AKM", &mut msg_29).unwrap();
        encode_uleb128(encode_dayz_zigzag(0), &mut msg_29);
        encode_uleb128(encode_dayz_zigzag(1), &mut msg_29);
        msg_29.extend_from_slice(&[0u8; 12]);
        encode_uleb128(encode_dayz_zigzag(-1), &mut msg_29);
        msg_29.extend_from_slice(&[0u8; 1 + 1 + 4 + 4]);

        // eid=111 ShotEventBatch containing ShotEvent(110) with FirearmDamage(113)
        let mut msg_111 = Vec::new();
        encode_uleb128(111, &mut msg_111);
        msg_111.push(0); // response
        encode_uleb128(1, &mut msg_111); // 1 ShotEvent
        msg_111.push(1); // present
        encode_uleb128(110, &mut msg_111);
        encode_uleb128_u64(0x1_0000_0055, &mut msg_111); // source
        msg_111.extend_from_slice(&[1, 0, 0, 0, 2, 3]); // projectileId 6B
        msg_111.push(1); // terminate
        encode_uleb128(450, &mut msg_111); // simulationTime
        msg_111.extend_from_slice(&[0u8; 48]); // inPos/inSpeed/outPos/outSpeed
        encode_uleb128(1, &mut msg_111); // 1 hit
        msg_111.push(1); // hit present
        encode_uleb128(113, &mut msg_111);
        encode_uleb128_u64(0x1_0000_0099, &mut msg_111); // target
        encode_uleb128(2, &mut msg_111); // 2 components
        encode_uleb128(1, &mut msg_111);
        encode_uleb128(4, &mut msg_111);
        encode_uleb128(0, &mut msg_111); // 0 proxies
        encode_uleb128(3, &mut msg_111); // packedFlags
        msg_111.extend_from_slice(&[0u8; 12 + 4 + 12 + 12 + 12 + 12 + 4]); // hitObjPos/Rot + in/inSpd/out/outSpd + surfNormal
        encode_uleb128(5, &mut msg_111); // pooled surface
        encode_uleb128(1, &mut msg_111); // hitSound

        // eid=57 UpdateDayZCreatureIncremental & eid=58 UpdateDayZCreatureAIIncremental
        let mut msg_57 = Vec::new();
        encode_uleb128(57, &mut msg_57);
        msg_57.push(0x02);
        encode_uleb128_u64(808, &mut msg_57);
        encode_byte_array(&[0x10; 16], 1024, &mut msg_57).unwrap();

        let mut msg_58 = Vec::new();
        encode_uleb128(58, &mut msg_58);
        msg_58.push(0x05);
        encode_uleb128_u64(809, &mut msg_58);
        encode_byte_array(&[0x01, 0x02], 1024, &mut msg_58).unwrap();
        encode_byte_array(&[0x03, 0x04, 0x05], 1024, &mut msg_58).unwrap();

        let respawn = RequestRespawnMessage.encode();
        let expected_raw: Vec<(u32, &[u8])> = vec![
            (26, &msg_26),
            (27, &msg_27),
            (28, &msg_28),
            (29, &msg_29),
            (111, &msg_111),
            (57, &msg_57),
            (58, &msg_58),
        ];

        let mut batch = Vec::new();
        encode_uleb128(3, &mut batch);
        encode_uleb128((expected_raw.len() + 1) as u32, &mut batch);
        batch.extend_from_slice(&respawn);
        for (_, frame) in &expected_raw {
            batch.extend_from_slice(frame);
        }

        let mut seen = Vec::new();
        for_each_client_stage4_message(&batch, |msg| seen.push(msg)).unwrap();
        assert_eq!(seen.len(), expected_raw.len() + 1);
        assert_eq!(
            seen[0],
            Stage4ClientMessageRef::RequestRespawn(RequestRespawnMessage)
        );
        for (actual, (eid, payload)) in seen.into_iter().skip(1).zip(expected_raw) {
            assert_eq!(actual, Stage4ClientMessageRef::RawGame { eid, payload });
        }

        // Malformed nested eid inside ShotEventBatch(111) fails closed.
        let bad_111 = [111, 0, 1, 1, 99];
        assert_eq!(
            for_each_client_stage4_message(&bad_111, |_| {}),
            Err(GameMessageDecodeError::UnexpectedMessageId {
                expected: 110,
                actual: 99,
            })
        );
    }

    #[test]
    fn update_network_input_actions_bit_4000_variants_split_cleanly() {
        fn build_msg_9(bit_010_entry: Option<&[u8]>, bit_4000_bytes: &[u8]) -> Vec<u8> {
            let mut msg = Vec::new();
            encode_uleb128(9, &mut msg);
            encode_uleb128(100, &mut msg); // frame_or_timestamp
            encode_uleb128(1, &mut msg); // chunk_count
            encode_uleb128(0, &mut msg); // chunk_id
            let mask = 0x4000 | if bit_010_entry.is_some() { 0x010 } else { 0 };
            encode_uleb128(mask, &mut msg);
            if let Some(udt) = bit_010_entry {
                encode_uleb128(1, &mut msg);
                encode_byte_array(udt, 1024, &mut msg).unwrap();
            }
            msg.extend_from_slice(bit_4000_bytes);
            encode_byte_array(&[], 1024, &mut msg).unwrap(); // empty latestMove
            msg
        }

        // 1. Minimal bit_4000 (flags & 0x03 == 0 -> 1 byte only: 0x00 and 0x04)
        for flags in [0x00u8, 0x04u8, 0x08u8] {
            let msg_9 = build_msg_9(Some(&[1, 187]), &[flags]);
            let mut seen = Vec::new();
            for_each_client_stage4_message(&msg_9, |m| seen.push(m)).unwrap();
            assert_eq!(
                seen,
                vec![Stage4ClientMessageRef::RawGame {
                    eid: 9,
                    payload: &msg_9,
                }]
            );
        }

        // 2. Full bit_4000 with 0, 1, 2, 3 objects in obj_mask inside an eid=3 batch with trailing msg
        for (obj_mask, obj_count) in [(0x00u8, 0usize), (0x01, 1), (0x05, 2), (0x15, 3), (0x2A, 3)] {
            let mut b4000 = vec![0x01u8]; // flags
            b4000.extend_from_slice(&1.5f32.to_le_bytes()); // scalar
            b4000.extend_from_slice(&[0x11u8; 48]); // 4 * vec3
            b4000.push(obj_mask);
            for i in 0..obj_count {
                b4000.extend_from_slice(&(0x8000_0000_0000_0001u64 + i as u64).to_le_bytes());
            }
            let msg_9 = build_msg_9(Some(&[1, 187, 0x42]), &b4000);
            let respawn = RequestRespawnMessage.encode();
            let mut batch = Vec::new();
            encode_uleb128(3, &mut batch);
            encode_uleb128(2, &mut batch);
            batch.extend_from_slice(&msg_9);
            batch.extend_from_slice(&respawn);

            let mut seen = Vec::new();
            for_each_client_stage4_message(&batch, |m| seen.push(m)).unwrap();
            assert_eq!(
                seen,
                vec![
                    Stage4ClientMessageRef::RawGame {
                        eid: 9,
                        payload: &msg_9,
                    },
                    Stage4ClientMessageRef::RequestRespawn(RequestRespawnMessage),
                ]
            );
        }
    }

    #[test]
    fn p1_wave1_batch_skips_shot_event_firearm_damage_and_transport_incremental() {
        // Standalone ShotEvent(110) inside MessagesBatch(3) followed by trailing RequestRespawn(131).
        let mut msg_110 = Vec::new();
        encode_uleb128(110, &mut msg_110);
        encode_uleb128(7, &mut msg_110); // source_oid
        msg_110.extend_from_slice(&[1, 2, 3, 4, 5, 6]); // projectileId
        msg_110.push(1); // terminate
        encode_uleb128(120, &mut msg_110); // simulationTime
        msg_110.extend_from_slice(&[0u8; 48]); // 4 * vec3
        encode_uleb128(0, &mut msg_110); // 0 hits

        // Standalone FirearmDamage(113): target=9, empty components/proxies, flags=0, 68B transform/vectors + surface + hitSound.
        let mut msg_113 = Vec::new();
        encode_uleb128(113, &mut msg_113);
        encode_uleb128(9, &mut msg_113); // target
        encode_uleb128(0, &mut msg_113); // components
        encode_uleb128(0, &mut msg_113); // proxies
        encode_uleb128(0, &mut msg_113); // packedFlags
        msg_113.extend_from_slice(&[0u8; 12 + 4 + 12 + 12 + 12 + 12 + 4]);
        encode_uleb128(2, &mut msg_113); // surface (pooled)
        encode_uleb128(0, &mut msg_113); // hitSound

        // UpdatePositionTransportIncremental(61): mask=1, oid=11, 2B array.
        let mut msg_61 = Vec::new();
        encode_uleb128(61, &mut msg_61);
        msg_61.push(0x01); // 1-bit mask -> bit 0 set
        encode_uleb128(11, &mut msg_61);
        encode_byte_array(&[0xAA, 0xBB], 1024, &mut msg_61).unwrap();

        let respawn = RequestRespawnMessage.encode();
        let mut batch = Vec::new();
        encode_uleb128(3, &mut batch);
        encode_uleb128(4, &mut batch);
        batch.extend_from_slice(&msg_110);
        batch.extend_from_slice(&msg_113);
        batch.extend_from_slice(&msg_61);
        batch.extend_from_slice(&respawn);

        let mut seen = Vec::new();
        for_each_client_stage4_message(&batch, |m| seen.push(m)).unwrap();
        assert_eq!(
            seen,
            vec![
                Stage4ClientMessageRef::RawGame {
                    eid: 110,
                    payload: &msg_110,
                },
                Stage4ClientMessageRef::RawGame {
                    eid: 113,
                    payload: &msg_113,
                },
                Stage4ClientMessageRef::RawGame {
                    eid: 61,
                    payload: &msg_61,
                },
                Stage4ClientMessageRef::RequestRespawn(RequestRespawnMessage),
            ]
        );
    }

    #[test]
    fn batched_battleye_82_messages_are_delimited_individually() {
        let be1 = [82, 3, 0xAA, 0xBB, 0xCC];
        let be2 = [82, 2, 0xDD, 0xEE];
        let mut batch = vec![3, 2]; // MSG_MESSAGES_BATCH(3), count = 2
        batch.extend_from_slice(&be1);
        batch.extend_from_slice(&be2);

        let mut seen = Vec::new();
        for_each_client_stage4_message(&batch, |m| seen.push(m)).unwrap();
        assert_eq!(
            seen,
            vec![
                Stage4ClientMessageRef::RawGame {
                    eid: 82,
                    payload: &be1,
                },
                Stage4ClientMessageRef::RawGame {
                    eid: 82,
                    payload: &be2,
                },
            ]
        );
    }
}
