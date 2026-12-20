//! DayZ `.423` wire framing, ULEB128/zigzag integers, LSB-first 7-bit presence
//! bitmasks (`0x1408978D0`), and exact float/vec3/matrix3/quat quantization primitives.

use std::f32::consts::PI;
use std::fmt;

pub mod moves;

const MAX_VARINT_BYTES: usize = 10;
const MAX_ARRAY_LEN: usize = 65_536;

/// Errors returned while encoding or decoding `.423` wire primitives.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WireError {
    Truncated,
    VarintOverflow,
    InvalidUtf8,
    UnsupportedFormat(u8),
    InvalidPresenceMask,
    InvalidMove,
    InvalidCount(usize),
    TrailingNulInString,
    NonFiniteFloat,
    InvalidMessageType(u32),
}

impl fmt::Display for WireError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Truncated => f.write_str("wire buffer truncated"),
            Self::VarintOverflow => f.write_str("ULEB128 varint overflow"),
            Self::InvalidUtf8 => f.write_str("invalid UTF-8 string on wire"),
            Self::UnsupportedFormat(fmt_id) => write!(f, "unsupported wire format {fmt_id}"),
            Self::InvalidMove => f.write_str("invalid move layout, anchor or quantized field"),
            Self::InvalidPresenceMask => f.write_str("malformed presence bitmask"),
            Self::InvalidCount(c) => write!(f, "wire array count {c} exceeds bounds"),
            Self::TrailingNulInString => f.write_str("string contains embedded NUL byte"),
            Self::NonFiniteFloat => f.write_str("non-finite floating-point value"),
            Self::InvalidMessageType(id) => write!(f, "unexpected message enum id {id}"),
        }
    }
}

impl std::error::Error for WireError {}

/// Cursor-based reader over a borrowed byte slice.
#[derive(Debug, Clone)]
pub struct WireReader<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> WireReader<'a> {
    #[inline]
    pub fn new(bytes: &'a [u8]) -> Self {
        Self { bytes, pos: 0 }
    }

    #[inline]
    pub fn position(&self) -> usize {
        self.pos
    }

    #[inline]
    pub fn remaining(&self) -> usize {
        self.bytes.len().saturating_sub(self.pos)
    }

    #[inline]
    pub fn remaining_slice(&self) -> &'a [u8] {
        &self.bytes[self.pos..]
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.pos >= self.bytes.len()
    }

    #[inline]
    pub fn read_u8(&mut self) -> Result<u8, WireError> {
        let b = *self.bytes.get(self.pos).ok_or(WireError::Truncated)?;
        self.pos += 1;
        Ok(b)
    }

    #[inline]
    pub fn read_bool(&mut self) -> Result<bool, WireError> {
        Ok(self.read_u8()? != 0)
    }

    #[inline]
    pub fn read_bytes(&mut self, len: usize) -> Result<&'a [u8], WireError> {
        let end = self.pos.checked_add(len).ok_or(WireError::Truncated)?;
        let slice = self.bytes.get(self.pos..end).ok_or(WireError::Truncated)?;
        self.pos = end;
        Ok(slice)
    }

    #[inline]
    pub fn read_i16_le(&mut self) -> Result<i16, WireError> {
        let b = self.read_bytes(2)?;
        Ok(i16::from_le_bytes([b[0], b[1]]))
    }

    #[inline]
    pub fn read_u16_le(&mut self) -> Result<u16, WireError> {
        let b = self.read_bytes(2)?;
        Ok(u16::from_le_bytes([b[0], b[1]]))
    }

    #[inline]
    pub fn read_u32_le(&mut self) -> Result<u32, WireError> {
        let b = self.read_bytes(4)?;
        Ok(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    }

    #[inline]
    pub fn read_i32_le(&mut self) -> Result<i32, WireError> {
        let b = self.read_bytes(4)?;
        Ok(i32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    }

    #[inline]
    pub fn read_u64_le(&mut self) -> Result<u64, WireError> {
        let b = self.read_bytes(8)?;
        Ok(u64::from_le_bytes([
            b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7],
        ]))
    }

    #[inline]
    pub fn read_i64_le(&mut self) -> Result<i64, WireError> {
        Ok(self.read_u64_le()? as i64)
    }

    #[inline]
    pub fn read_f32_le(&mut self) -> Result<f32, WireError> {
        Ok(f32::from_bits(self.read_u32_le()?))
    }

    #[inline]
    pub fn read_uleb128_u64(&mut self) -> Result<u64, WireError> {
        let mut value = 0u64;
        let mut shift = 0u32;
        for i in 0..MAX_VARINT_BYTES {
            let byte = self.read_u8()?;
            let low = u64::from(byte & 0x7F);
            if i == 9 && byte > 0x01 {
                return Err(WireError::VarintOverflow);
            }
            value |= low << shift;
            if byte & 0x80 == 0 {
                return Ok(value);
            }
            shift += 7;
        }
        Err(WireError::VarintOverflow)
    }

    #[inline]
    pub fn read_uleb128_u32(&mut self) -> Result<u32, WireError> {
        let v = self.read_uleb128_u64()?;
        u32::try_from(v).map_err(|_| WireError::VarintOverflow)
    }

    #[inline]
    pub fn read_uleb128_usize(&mut self) -> Result<usize, WireError> {
        let v = self.read_uleb128_u64()?;
        let n = usize::try_from(v).map_err(|_| WireError::VarintOverflow)?;
        if n > MAX_ARRAY_LEN {
            return Err(WireError::InvalidCount(n));
        }
        Ok(n)
    }

    /// Decode DayZ zigzag ULEB128 (`v >= 0 ? v<<1 : ((-v)<<1)|1`).
    #[inline]
    pub fn read_zigzag_i32(&mut self) -> Result<i32, WireError> {
        let raw = self.read_uleb128_u64()?;
        let mag = raw >> 1;
        if (raw & 1) == 0 {
            i32::try_from(mag).map_err(|_| WireError::VarintOverflow)
        } else if mag == (i32::MAX as u64) + 1 {
            Ok(i32::MIN)
        } else if mag <= i32::MAX as u64 {
            Ok(-(mag as i32))
        } else {
            Err(WireError::VarintOverflow)
        }
    }

    #[inline]
    pub fn read_int(&mut self, fmt: u8) -> Result<i32, WireError> {
        match fmt {
            0 => self.read_i32_le(),
            1 => Ok(self.read_uleb128_u32()? as i32),
            2 => self.read_zigzag_i32(),
            _ => Err(WireError::UnsupportedFormat(fmt)),
        }
    }

    #[inline]
    pub fn read_u64_fmt(&mut self, fmt: u8) -> Result<u64, WireError> {
        match fmt {
            0 => self.read_u64_le(),
            1 | 2 => self.read_uleb128_u64(),
            _ => Err(WireError::UnsupportedFormat(fmt)),
        }
    }

    /// Decode `NetworkId` (`wire_type=21`, `fmt=0` or `2` -> `ULEB128(u64)`).
    #[inline]
    pub fn read_network_id(&mut self, fmt: u8) -> Result<u64, WireError> {
        if (fmt & !2) != 0 {
            return Err(WireError::UnsupportedFormat(fmt));
        }
        self.read_uleb128_u64()
    }

    pub fn read_float(&mut self, fmt: u8) -> Result<f32, WireError> {
        read_float(self, fmt)
    }

    pub fn read_vec3(&mut self, fmt: u8) -> Result<[f32; 3], WireError> {
        read_vec3(self, fmt)
    }

    pub fn read_matrix3(&mut self, fmt: u8) -> Result<[f32; 9], WireError> {
        read_matrix3(self, fmt)
    }

    pub fn read_quat(&mut self, fmt: u8) -> Result<[f32; 4], WireError> {
        read_quat(self, fmt)
    }

    pub fn read_rstring(&mut self, fmt: u8) -> Result<String, WireError> {
        read_rstring(self, fmt)
    }

    pub fn read_sized_rstring(&mut self, fmt: u8) -> Result<String, WireError> {
        read_sized_rstring(self, fmt)
    }

    #[inline]
    pub fn checked_array_len(&self, count: usize, min_elem_bytes: usize) -> Result<usize, WireError> {
        if count > MAX_ARRAY_LEN {
            return Err(WireError::InvalidCount(count));
        }
        let min_bytes = count.saturating_mul(min_elem_bytes);
        if min_bytes > self.remaining() {
            return Err(WireError::Truncated);
        }
        Ok(count)
    }

    pub fn read_byte_array(&mut self) -> Result<Vec<u8>, WireError> {
        let len = self.read_uleb128_usize()?;
        Ok(self.read_bytes(len)?.to_vec())
    }

    pub fn read_f32_array(&mut self, fmt: u8) -> Result<Vec<f32>, WireError> {
        let count = self.read_uleb128_usize()?;
        let min_elem = if fmt == 0 { 4 } else { 1 };
        self.checked_array_len(count, min_elem)?;
        let mut out = Vec::with_capacity(count);
        for _ in 0..count {
            out.push(self.read_float(fmt)?);
        }
        Ok(out)
    }

    pub fn read_i32_i32_pairs(&mut self) -> Result<Vec<(i32, i32)>, WireError> {
        let count = self.read_uleb128_usize()?;
        self.checked_array_len(count, 2)?;
        let mut out = Vec::with_capacity(count);
        for _ in 0..count {
            let b = self.read_zigzag_i32()?;
            let a = self.read_zigzag_i32()?;
            out.push((a, b));
        }
        Ok(out)
    }

    pub fn read_int_array(&mut self, fmt: u8) -> Result<Vec<i32>, WireError> {
        let count = self.read_uleb128_usize()?;
        let min_elem = if fmt == 0 { 4 } else { 1 };
        self.checked_array_len(count, min_elem)?;
        let mut out = Vec::with_capacity(count);
        for _ in 0..count {
            out.push(self.read_int(fmt)?);
        }
        Ok(out)
    }

    pub fn read_network_id_array(&mut self, fmt: u8) -> Result<Vec<u64>, WireError> {
        let count = self.read_uleb128_usize()?;
        self.checked_array_len(count, 1)?;
        let mut out = Vec::with_capacity(count);
        for _ in 0..count {
            out.push(self.read_network_id(fmt)?);
        }
        Ok(out)
    }

    pub fn read_rstring_array(&mut self, fmt: u8) -> Result<Vec<String>, WireError> {
        let count = self.read_uleb128_usize()?;
        self.checked_array_len(count, 1)?;
        let mut out = Vec::with_capacity(count);
        for _ in 0..count {
            out.push(self.read_rstring(fmt)?);
        }
        Ok(out)
    }
}

/// Encode `value` as ULEB128 directly into a caller-provided stack buffer (`dst.len() >= 10`)
/// and return the number of bytes written.
#[inline]
pub(crate) fn write_uleb128_u64_slice(dst: &mut [u8], mut value: u64) -> usize {
    if value < 0x80 {
        dst[0] = value as u8;
        return 1;
    }
    let mut i = 0usize;
    loop {
        let mut byte = (value & 0x7F) as u8;
        value >>= 7;
        if value != 0 {
            byte |= 0x80;
            dst[i] = byte;
            i += 1;
        } else {
            dst[i] = byte;
            return i + 1;
        }
    }
}

#[inline]
pub fn write_uleb128_u64(buf: &mut Vec<u8>, value: u64) {
    if value < 0x80 {
        buf.push(value as u8);
        return;
    }
    let mut tmp = [0u8; MAX_VARINT_BYTES];
    let n = write_uleb128_u64_slice(&mut tmp, value);
    buf.extend_from_slice(&tmp[..n]);
}

#[inline]
pub fn write_uleb128_u32(buf: &mut Vec<u8>, value: u32) {
    write_uleb128_u64(buf, u64::from(value));
}

#[inline]
pub fn uleb128_len(mut value: u64) -> usize {
    let mut len = 1;
    while value >= 0x80 {
        value >>= 7;
        len += 1;
    }
    len
}

/// Encode DayZ zigzag `ULEB128`: `v >= 0 ? v<<1 : ((-v)<<1)|1`.
#[inline]
pub fn encode_zigzag_i32(v: i32) -> u64 {
    if v >= 0 {
        (v as u64) << 1
    } else {
        ((v as i64).unsigned_abs() << 1) | 1
    }
}

#[inline]
pub fn write_zigzag_i32(buf: &mut Vec<u8>, v: i32) {
    write_uleb128_u64(buf, encode_zigzag_i32(v));
}

#[inline]
pub fn write_int(buf: &mut Vec<u8>, v: i32, fmt: u8) -> Result<(), WireError> {
    match fmt {
        0 => {
            buf.extend_from_slice(&v.to_le_bytes());
            Ok(())
        }
        1 => {
            write_uleb128_u32(buf, v as u32);
            Ok(())
        }
        2 => {
            write_zigzag_i32(buf, v);
            Ok(())
        }
        _ => Err(WireError::UnsupportedFormat(fmt)),
    }
}

pub fn write_u64_fmt(buf: &mut Vec<u8>, v: u64, fmt: u8) -> Result<(), WireError> {
    match fmt {
        0 => {
            buf.extend_from_slice(&v.to_le_bytes());
            Ok(())
        }
        1 | 2 => {
            write_uleb128_u64(buf, v);
            Ok(())
        }
        _ => Err(WireError::UnsupportedFormat(fmt)),
    }
}

pub fn write_network_id(buf: &mut Vec<u8>, net_id: u64, fmt: u8) -> Result<(), WireError> {
    if (fmt & !2) != 0 {
        return Err(WireError::UnsupportedFormat(fmt));
    }
    write_uleb128_u64(buf, net_id);
    Ok(())
}

/// Encode an optional-field presence bitmask (`0x1408978D0`):
/// trims trailing zero bits, packs 7 bits per byte LSB-first with `0x80` continuation,
/// emits a single zero for an all-absent nonempty mask, and nothing for width zero.
pub fn write_presence_mask(buf: &mut Vec<u8>, bits: &[bool]) {
    if bits.is_empty() { return; }
    let Some(highest_set) = bits.iter().rposition(|&b| b) else {
        buf.push(0x00);
        return;
    };
    let mut bit_idx = 0usize;
    while bit_idx <= highest_set {
        let mut byte = 0u8;
        for shift in 0..7 {
            if bit_idx + shift <= highest_set && bits[bit_idx + shift] {
                byte |= 1u8 << shift;
            }
        }
        bit_idx += 7;
        if bit_idx <= highest_set {
            byte |= 0x80;
        }
        buf.push(byte);
    }
}

/// Convenience wrapper for encoding up to 64 presence bits from a `u64` bitmask (zero allocation).
#[inline]
pub fn write_presence_mask_u64(buf: &mut Vec<u8>, mask: u64, bit_count: usize) {
    let mut rem = if bit_count >= 64 {
        mask
    } else if bit_count == 0 {
        return;
    } else {
        mask & ((1u64 << bit_count) - 1)
    };
    if rem == 0 {
        buf.push(0x00);
        return;
    }
    loop {
        let mut byte = (rem & 0x7F) as u8;
        rem >>= 7;
        if rem != 0 {
            byte |= 0x80;
        }
        buf.push(byte);
        if rem == 0 {
            break;
        }
    }
}

/// Decode a `.423` LSB-first 7-bit-per-byte presence bitmask (`0x1408978D0`).
pub fn read_presence_mask(rd: &mut WireReader<'_>, max_bits: usize) -> Result<Vec<bool>, WireError> {
    if max_bits == 0 { return Ok(Vec::new()); }
    let max_bytes = max_bits.div_ceil(7);
    let mut bits = Vec::new();
    for _ in 0..max_bytes {
        let byte = rd.read_u8()?;
        for shift in 0..7 {
            bits.push(((byte >> shift) & 1) != 0);
        }
        if (byte & 0x80) == 0 {
            if bits.len() > max_bits && bits[max_bits..].iter().any(|&b| b) {
                return Err(WireError::InvalidPresenceMask);
            }
            bits.resize(max_bits, false);
            return Ok(bits);
        }
    }
    Err(WireError::InvalidPresenceMask)
}

#[inline]
pub fn read_presence_mask_u64(rd: &mut WireReader<'_>, bit_count: usize) -> Result<u64, WireError> {
    if bit_count > 64 {
        return Err(WireError::InvalidPresenceMask);
    }
    if bit_count == 0 { return Ok(0); }
    let max_bytes = bit_count.div_ceil(7);
    let mut mask = 0u64;
    for i in 0..max_bytes {
        let byte = rd.read_u8()?;
        let low = byte & 0x7F;
        if low != 0 {
            let shift = i * 7;
            let valid_bits = bit_count.saturating_sub(shift);
            if valid_bits < 7 && (low >> valid_bits) != 0 {
                return Err(WireError::InvalidPresenceMask);
            }
            mask |= u64::from(low) << shift;
        }
        if (byte & 0x80) == 0 {
            return Ok(mask);
        }
    }
    Err(WireError::InvalidPresenceMask)
}

fn quantize_params_u8(fmt: u8) -> Option<(f32, f32)> {
    match fmt {
        4 => Some((0.0, 1.0)),
        5 => Some((0.0, 0.5)),
        6 => Some((-1.0, 0.5)),
        7 => Some((-PI, 1.0 / (2.0 * PI))),
        _ => None,
    }
}

fn quantize_params_zigzag(fmt: u8) -> Option<(f32, f32)> {
    match fmt {
        8 => Some((0.0, 1.0)),
        9 => Some((-PI, 1.0 / (2.0 * PI))),
        _ => None,
    }
}

#[inline(always)]
fn is_finite_f32(v: f32) -> bool {
    (v.to_bits() & 0x7F80_0000) != 0x7F80_0000
}

#[inline(always)]
fn all_finite_f32<const N: usize>(vals: &[f32; N]) -> bool {
    let mut ok = true;
    for &v in vals {
        ok &= is_finite_f32(v);
    }
    ok
}

/// Fast `WriteFloat` (`fmt=4`, `[0.0, 1.0] -> u8`) stack quantizer used by `UpdatePositionVehicle(37)`
/// (`deltaT`) and helicopter rotor fields.
#[inline]
pub(crate) fn pack_float_fmt4(v: f32) -> Result<u8, WireError> {
    if !is_finite_f32(v) {
        return Err(WireError::NonFiniteFloat);
    }
    Ok((v * 254.0).round().clamp(0.0, 254.0) as u8)
}

/// Encode a single `f32` via `WriteFloat` (`0x140868390`, `fmt=0..=10`).
#[inline]
pub fn write_float(buf: &mut Vec<u8>, v: f32, fmt: u8) -> Result<(), WireError> {
    match fmt {
        0 | 2 => {
            buf.extend_from_slice(&v.to_le_bytes());
            Ok(())
        }
        1 | 3 => Err(WireError::UnsupportedFormat(fmt)),
        4..=7 => {
            if !is_finite_f32(v) {
                return Err(WireError::NonFiniteFloat);
            }
            let (offset, scale) = quantize_params_u8(fmt).expect("4..=7");
            let q = ((v - offset) * scale * 254.0).round().clamp(0.0, 254.0) as u8;
            buf.push(q);
            Ok(())
        }
        8 | 9 => {
            if !is_finite_f32(v) {
                return Err(WireError::NonFiniteFloat);
            }
            let (offset, scale) = quantize_params_zigzag(fmt).expect("8|9");
            let q = ((v - offset) * scale * 254.0 - 127.0)
                .round()
                .clamp(i32::MIN as f32, i32::MAX as f32) as i32;
            write_zigzag_i32(buf, q);
            Ok(())
        }
        10 => {
            if !is_finite_f32(v) {
                return Err(WireError::NonFiniteFloat);
            }
            let q = (v * 256.0)
                .round()
                .clamp(i16::MIN as f32, i16::MAX as f32) as i16;
            buf.extend_from_slice(&q.to_le_bytes());
            Ok(())
        }
        _ => Err(WireError::UnsupportedFormat(fmt)),
    }
}

/// Decode a single `f32` encoded by `WriteFloat` (`fmt=0..=10`).
pub fn read_float(rd: &mut WireReader<'_>, fmt: u8) -> Result<f32, WireError> {
    match fmt {
        0 | 2 => rd.read_f32_le(),
        1 | 3 => Err(WireError::UnsupportedFormat(fmt)),
        4..=7 => {
            let (offset, scale) = quantize_params_u8(fmt).expect("4..=7");
            let q = f32::from(rd.read_u8()?);
            Ok((q / (254.0 * scale)) + offset)
        }
        8 | 9 => {
            let (offset, scale) = quantize_params_zigzag(fmt).expect("8|9");
            let q = rd.read_zigzag_i32()? as f32;
            Ok(((q + 127.0) / (254.0 * scale)) + offset)
        }
        10 => {
            let q = rd.read_i16_le()? as f32;
            Ok(q / 256.0)
        }
        _ => Err(WireError::UnsupportedFormat(fmt)),
    }
}

const WORLD_POS_CENTER: [f32; 3] = [6400.0, 500.0, 6400.0];
const WORLD_POS_SCALE: [f32; 3] = [0.00015625, 0.002, 0.00015625];
const WORLD_POS_TIERS: [f32; 4] = [1.0, 2.0, 8.0, 64.0];
const WORLD_POS_MUL: [f32; 4] = [1.0, 0.5, 0.125, 0.015625];

/// Sign-extend an `N`-bit two's-complement integer stored in the low bits of `raw`.
fn sign_extend(raw: u32, bits: u32) -> i32 {
    let shift = 32 - bits;
    ((raw << shift) as i32) >> shift
}

/// Encode `Vec3` (`[f32; 3]`) via `WriteVec3` (`0x1408681B0`, `fmt=0, 2, 4, 11`).
#[inline]
pub fn write_vec3(buf: &mut Vec<u8>, v: [f32; 3], fmt: u8) -> Result<(), WireError> {
    match fmt {
        0 | 2 => {
            let mut out = [0u8; 12];
            out[0..4].copy_from_slice(&v[0].to_le_bytes());
            out[4..8].copy_from_slice(&v[1].to_le_bytes());
            out[8..12].copy_from_slice(&v[2].to_le_bytes());
            buf.extend_from_slice(&out);
            Ok(())
        }
        4 => {
            if !all_finite_f32(&v) {
                return Err(WireError::NonFiniteFloat);
            }
            let x_q = (v[0] * -1023.0).round().clamp(-1023.0, 1023.0) as i32;
            let y_q = (v[1] * -1023.0).round().clamp(-1023.0, 1023.0) as i32;
            let z_q = (v[2] * -511.0).round().clamp(-511.0, 511.0) as i32;
            let packed = (((y_q as u32 & 0x7FF) | ((z_q as u32 & 0x3FF) << 11)) << 11)
                | (x_q as u32 & 0x7FF);
            buf.extend_from_slice(&packed.to_le_bytes());
            Ok(())
        }
        11 => {
            if v[0].is_nan() {
                buf.extend_from_slice(&0xFFFF_FFFFu32.to_le_bytes());
                return Ok(());
            }
            if !all_finite_f32(&v) {
                return Err(WireError::NonFiniteFloat);
            }
            let dx = (v[0] - WORLD_POS_CENTER[0]) * WORLD_POS_SCALE[0];
            let dy = (v[1] - WORLD_POS_CENTER[1]) * WORLD_POS_SCALE[1];
            let dz = (v[2] - WORLD_POS_CENTER[2]) * WORLD_POS_SCALE[2];
            let max_abs = dx.abs().max(dy.abs()).max(dz.abs());
            let tier = WORLD_POS_TIERS
                .iter()
                .position(|&t| max_abs <= t)
                .unwrap_or(3);
            let mul = WORLD_POS_MUL[tier];
            let x_q = (dx * mul * -1023.0).round().clamp(-1023.0, 1023.0) as i32;
            let y_q = (dy * mul * -127.0).round().clamp(-127.0, 127.0) as i32;
            let z_q = (dz * mul * -1023.0).round().clamp(-1023.0, 1023.0) as i32;
            let packed = ((((((tier as u32) << 11) | (z_q as u32 & 0x7FF)) << 8)
                | (y_q as u32 & 0xFF))
                << 11)
                | (x_q as u32 & 0x7FF);
            buf.extend_from_slice(&packed.to_le_bytes());
            Ok(())
        }
        _ => Err(WireError::UnsupportedFormat(fmt)),
    }
}

/// Decode `Vec3` (`[f32; 3]`) encoded by `WriteVec3` (`fmt=0, 2, 4, 11`).
pub fn read_vec3(rd: &mut WireReader<'_>, fmt: u8) -> Result<[f32; 3], WireError> {
    match fmt {
        0 | 2 => Ok([rd.read_f32_le()?, rd.read_f32_le()?, rd.read_f32_le()?]),
        4 => {
            let packed = rd.read_u32_le()?;
            let x_q = sign_extend(packed & 0x7FF, 11) as f32;
            let y_q = sign_extend((packed >> 11) & 0x7FF, 11) as f32;
            let z_q = sign_extend((packed >> 22) & 0x3FF, 10) as f32;
            Ok([x_q / -1023.0, y_q / -1023.0, z_q / -511.0])
        }
        11 => {
            let packed = rd.read_u32_le()?;
            if packed == 0xFFFF_FFFF {
                return Ok([f32::NAN, f32::NAN, f32::NAN]);
            }
            let x_q = sign_extend(packed & 0x7FF, 11) as f32;
            let y_q = sign_extend((packed >> 11) & 0xFF, 8) as f32;
            let z_q = sign_extend((packed >> 19) & 0x7FF, 11) as f32;
            let tier = ((packed >> 30) & 0x3) as usize;
            let mul = WORLD_POS_MUL[tier];
            let x = (x_q / (-1023.0 * mul * WORLD_POS_SCALE[0])) + WORLD_POS_CENTER[0];
            let y = (y_q / (-127.0 * mul * WORLD_POS_SCALE[1])) + WORLD_POS_CENTER[1];
            let z = (z_q / (-1023.0 * mul * WORLD_POS_SCALE[2])) + WORLD_POS_CENTER[2];
            Ok([x, y, z])
        }
        _ => Err(WireError::UnsupportedFormat(fmt)),
    }
}

/// Pack `Matrix3` (`fmt=12`, 10 bytes) directly into a stack `[u8; 10]` matching `0x140867FF0`.
#[inline]
pub(crate) fn pack_matrix3_fmt12(m: &[f32; 9]) -> Result<[u8; 10], WireError> {
    if !all_finite_f32(m) {
        return Err(WireError::NonFiniteFloat);
    }
    let up_len_sq = m[6] * m[6] + m[7] * m[7] + m[8] * m[8];
    if up_len_sq < 0.25 {
        return Ok([0u8; 10]);
    }
    let q3 = (m[3] * 16384.0).round().clamp(-16384.0, 16384.0) as i16;
    let q4 = (m[4] * 16384.0).round().clamp(-16384.0, 16384.0) as i16;
    let q6 = (m[6] * 16384.0).round().clamp(-16384.0, 16384.0) as i16;
    let q7 = (m[7] * 16384.0).round().clamp(-16384.0, 16384.0) as i16;
    let s5: i8 = if m[5] >= 0.0 { 1 } else { -1 };
    let s8: i8 = if m[8] >= 0.0 { 1 } else { -1 };
    let [b0, b1] = q3.to_le_bytes();
    let [b2, b3] = q4.to_le_bytes();
    let [b4, b5] = q6.to_le_bytes();
    let [b6, b7] = q7.to_le_bytes();
    Ok([b0, b1, b2, b3, b4, b5, b6, b7, s5 as u8, s8 as u8])
}

/// Encode `Matrix3` (`[f32; 9]`) via `WriteMatrix` (`0x140867FF0`, `fmt=0, 2, 12`).
#[inline]
pub fn write_matrix3(buf: &mut Vec<u8>, m: [f32; 9], fmt: u8) -> Result<(), WireError> {
    match fmt {
        0 | 2 => {
            let mut out = [0u8; 36];
            for (i, c) in m.iter().enumerate() {
                out[i * 4..i * 4 + 4].copy_from_slice(&c.to_le_bytes());
            }
            buf.extend_from_slice(&out);
            Ok(())
        }
        12 => {
            let packed = pack_matrix3_fmt12(&m)?;
            buf.extend_from_slice(&packed);
            Ok(())
        }
        _ => Err(WireError::UnsupportedFormat(fmt)),
    }
}

/// Decode `Matrix3` (`[f32; 9]`) encoded by `WriteMatrix` (`fmt=0, 2, 12`).
pub fn read_matrix3(rd: &mut WireReader<'_>, fmt: u8) -> Result<[f32; 9], WireError> {
    match fmt {
        0 | 2 => {
            let mut m = [0.0f32; 9];
            for slot in &mut m {
                *slot = rd.read_f32_le()?;
            }
            Ok(m)
        }
        12 => {
            let m3 = (rd.read_i16_le()? as f32) / 16384.0;
            let m4 = (rd.read_i16_le()? as f32) / 16384.0;
            let m6 = (rd.read_i16_le()? as f32) / 16384.0;
            let m7 = (rd.read_i16_le()? as f32) / 16384.0;
            let s5 = rd.read_u8()? as i8;
            let s8 = rd.read_u8()? as i8;
            if s5 == 0 && s8 == 0 && m3 == 0.0 && m4 == 0.0 && m6 == 0.0 && m7 == 0.0 {
                return Ok([0.0; 9]);
            }
            let sign5 = if s5 >= 0 { 1.0f32 } else { -1.0f32 };
            let sign8 = if s8 >= 0 { 1.0f32 } else { -1.0f32 };
            let m5 = sign5 * (1.0 - m3 * m3 - m4 * m4).max(0.0).sqrt();
            let m8 = sign8 * (1.0 - m6 * m6 - m7 * m7).max(0.0).sqrt();
            // Reconstruct row 0 (`aside x up`):
            let m0 = m4 * m8 - m5 * m7;
            let m1 = m5 * m6 - m3 * m8;
            let m2 = m3 * m7 - m4 * m6;
            Ok([m0, m1, m2, m3, m4, m5, m6, m7, m8])
        }
        _ => Err(WireError::UnsupportedFormat(fmt)),
    }
}

/// Encode `Quaternion` (`[f32; 4]`) via `WriteQuat` (`0x1406F23B0`, `fmt=0, 2, 13`).
pub fn write_quat(buf: &mut Vec<u8>, q: [f32; 4], fmt: u8) -> Result<(), WireError> {
    match fmt {
        0 | 2 => {
            for c in q {
                buf.extend_from_slice(&c.to_le_bytes());
            }
            Ok(())
        }
        13 => {
            if !all_finite_f32(&q) {
                return Err(WireError::NonFiniteFloat);
            }
            let len_sq: f32 = q.iter().map(|c| c * c).sum();
            let qn = if len_sq > 0.0 {
                let inv = 1.0 / len_sq.sqrt();
                [q[0] * inv, q[1] * inv, q[2] * inv, q[3] * inv]
            } else {
                [0.0, 0.0, 0.0, 1.0]
            };
            let mut idx = 0usize;
            for i in 1..4 {
                if qn[i].abs() > qn[idx].abs() {
                    idx = i;
                }
            }
            let sign = if qn[idx] >= 0.0 { 1.0f32 } else { -1.0f32 };
            let mut comps = [0u32; 3];
            let mut k = 0usize;
            for (i, &val) in qn.iter().enumerate() {
                if i == idx {
                    continue;
                }
                let scaled = ((val * sign + 1.0) * 255.0).round().clamp(0.0, 510.0) as u32;
                comps[k] = scaled;
                k += 1;
            }
            // Pack 29 bits MSB-first into a 32-bit LE word:
            // [31:30]=idx (2b), [29:21]=c0 (9b), [20:12]=c1 (9b), [11:3]=c2 (9b), [2:0]=0
            let packed = ((idx as u32) << 30)
                | (comps[0] << 21)
                | (comps[1] << 12)
                | (comps[2] << 3);
            buf.extend_from_slice(&packed.to_le_bytes());
            Ok(())
        }
        _ => Err(WireError::UnsupportedFormat(fmt)),
    }
}

/// Decode `Quaternion` (`[f32; 4]`) encoded by `WriteQuat` (`fmt=0, 2, 13`).
pub fn read_quat(rd: &mut WireReader<'_>, fmt: u8) -> Result<[f32; 4], WireError> {
    match fmt {
        0 | 2 => Ok([
            rd.read_f32_le()?,
            rd.read_f32_le()?,
            rd.read_f32_le()?,
            rd.read_f32_le()?,
        ]),
        13 => {
            let packed = rd.read_u32_le()?;
            let idx = ((packed >> 30) & 0x3) as usize;
            let c = [
                ((packed >> 21) & 0x1FF) as f32 / 255.0 - 1.0,
                ((packed >> 12) & 0x1FF) as f32 / 255.0 - 1.0,
                ((packed >> 3) & 0x1FF) as f32 / 255.0 - 1.0,
            ];
            let mut q = [0.0f32; 4];
            let mut k = 0usize;
            let mut sum_sq = 0.0f32;
            for (i, slot) in q.iter_mut().enumerate() {
                if i != idx {
                    *slot = c[k];
                    sum_sq += c[k] * c[k];
                    k += 1;
                }
            }
            q[idx] = (1.0 - sum_sq).max(0.0).sqrt();
            Ok(q)
        }
        _ => Err(WireError::UnsupportedFormat(fmt)),
    }
}

/// Encode `RString` (`wire_type=5, 6`): `fmt=0` raw + `\0`; `fmt=2|3` `ULEB128(0)` + raw + `\0` (unpooled).
pub fn write_rstring(buf: &mut Vec<u8>, s: &str, fmt: u8) -> Result<(), WireError> {
    if s.as_bytes().contains(&0) {
        return Err(WireError::TrailingNulInString);
    }
    match fmt {
        0 => {
            buf.extend_from_slice(s.as_bytes());
            buf.push(0);
            Ok(())
        }
        2 | 3 => {
            buf.push(0); // ULEB128(0) = unpooled string literal
            buf.extend_from_slice(s.as_bytes());
            buf.push(0);
            Ok(())
        }
        _ => Err(WireError::UnsupportedFormat(fmt)),
    }
}

/// Decode `RString` (`wire_type=5, 6`), tolerating pooled indices (`pool_idx > 0` without inline literal).
pub fn read_rstring(rd: &mut WireReader<'_>, fmt: u8) -> Result<String, WireError> {
    read_rstring_pooled(rd, fmt, &[])
}

/// Decode `RString` with an optional string pool for compressed `fmt = 2 | 3` indices (`pool_idx > 0`).
pub fn read_rstring_pooled(
    rd: &mut WireReader<'_>,
    fmt: u8,
    pool: &[&str],
) -> Result<String, WireError> {
    match fmt {
        0 => read_nul_terminated_utf8(rd),
        2 | 3 => {
            let pool_idx = rd.read_uleb128_u32()?;
            if pool_idx == 0 {
                read_nul_terminated_utf8(rd)
            } else if let Some(entry) = pool.get((pool_idx - 1) as usize) {
                Ok((*entry).to_owned())
            } else {
                Ok(format!("<pool:{pool_idx}>"))
            }
        }
        _ => Err(WireError::UnsupportedFormat(fmt)),
    }
}

/// Encode `SizedRString` (`wire_type=30`, `0x140867F90`): `ULEB128(len)` + `write_rstring`.
pub fn write_sized_rstring(buf: &mut Vec<u8>, s: &str, fmt: u8) -> Result<(), WireError> {
    write_uleb128_u64(buf, s.len() as u64);
    write_rstring(buf, s, fmt)
}

/// Decode `SizedRString` (`wire_type=30`, `0x140867F90`).
pub fn read_sized_rstring(rd: &mut WireReader<'_>, fmt: u8) -> Result<String, WireError> {
    let _declared_len = rd.read_uleb128_usize()?;
    read_rstring(rd, fmt)
}

fn read_nul_terminated_utf8(rd: &mut WireReader<'_>) -> Result<String, WireError> {
    let rest = &rd.bytes[rd.pos..];
    let Some(nul_idx) = rest.iter().position(|&b| b == 0) else {
        if rest.len() >= MAX_ARRAY_LEN {
            return Err(WireError::InvalidCount(MAX_ARRAY_LEN));
        }
        return Err(WireError::Truncated);
    };
    if nul_idx > MAX_ARRAY_LEN {
        return Err(WireError::InvalidCount(MAX_ARRAY_LEN));
    }
    let s = std::str::from_utf8(&rest[..nul_idx]).map_err(|_| WireError::InvalidUtf8)?;
    rd.pos += nul_idx + 1;
    Ok(s.to_owned())
}

pub fn write_byte_array(buf: &mut Vec<u8>, data: &[u8]) {
    write_uleb128_u64(buf, data.len() as u64);
    buf.extend_from_slice(data);
}

pub fn write_f32_array(buf: &mut Vec<u8>, values: &[f32], fmt: u8) -> Result<(), WireError> {
    write_uleb128_u64(buf, values.len() as u64);
    for &v in values {
        write_float(buf, v, fmt)?;
    }
    Ok(())
}

/// Encode `AutoArray<Pair<i32, i32>>` (`wire_type=34`): `ULEB128(count)` × `(zigzag([+4]), zigzag([+0]))`.
pub fn write_i32_i32_pairs(buf: &mut Vec<u8>, pairs: &[(i32, i32)]) {
    write_uleb128_u64(buf, pairs.len() as u64);
    for &(a, b) in pairs {
        write_zigzag_i32(buf, b);
        write_zigzag_i32(buf, a);
    }
}

/// Encode `AutoArray<i32>` (`wire_type=13`): `ULEB128(count)` × `write_int(v, fmt)`.
pub fn write_int_array(buf: &mut Vec<u8>, values: &[i32], fmt: u8) -> Result<(), WireError> {
    write_uleb128_u64(buf, values.len() as u64);
    for &v in values {
        write_int(buf, v, fmt)?;
    }
    Ok(())
}

/// Encode `RefArray<NetworkId>` (`wire_type=22`): `ULEB128(count)` × `write_network_id(id, fmt)`.
pub fn write_network_id_array(buf: &mut Vec<u8>, ids: &[u64], fmt: u8) -> Result<(), WireError> {
    write_uleb128_u64(buf, ids.len() as u64);
    for &id in ids {
        write_network_id(buf, id, fmt)?;
    }
    Ok(())
}

/// Encode `AutoArray<RString>` (`wire_type=17`): `ULEB128(count)` × `write_rstring(s, fmt)`.
pub fn write_rstring_array(buf: &mut Vec<u8>, values: &[String], fmt: u8) -> Result<(), WireError> {
    write_uleb128_u64(buf, values.len() as u64);
    for s in values {
        write_rstring(buf, s, fmt)?;
    }
    Ok(())
}

struct MsbBitReader<'a> {
    bytes: &'a [u8],
    bit_pos: usize,
}

impl<'a> MsbBitReader<'a> {
    fn new(bytes: &'a [u8]) -> Self {
        Self { bytes, bit_pos: 0 }
    }

    fn read_bits_msb(&mut self, count: usize) -> Result<u32, WireError> {
        if self.bit_pos + count > self.bytes.len() * 8 {
            return Err(WireError::Truncated);
        }
        let mut acc = 0u32;
        for _ in 0..count {
            let byte = self.bytes[self.bit_pos / 8];
            let bit_in_byte = 7 - (self.bit_pos % 8);
            acc = (acc << 1) | u32::from((byte >> bit_in_byte) & 1);
            self.bit_pos += 1;
        }
        Ok(acc)
    }

    fn read_f32_le_bytes_msb(&mut self) -> Result<f32, WireError> {
        let mut raw = [0u8; 4];
        for slot in &mut raw {
            *slot = self.read_bits_msb(8)? as u8;
        }
        Ok(f32::from_le_bytes(raw))
    }
}

struct MsbBitWriter {
    bytes: Vec<u8>,
    acc: u64,
    acc_bits: u32,
}

impl MsbBitWriter {
    #[inline]
    fn with_capacity_bytes(cap: usize) -> Self {
        Self {
            bytes: Vec::with_capacity(cap),
            acc: 0,
            acc_bits: 0,
        }
    }

    #[inline]
    fn with_chunk_header_capacity(payload_cap: usize) -> Self {
        let mut bytes = Vec::with_capacity(payload_cap + 2);
        bytes.extend_from_slice(&[0u8, 0u8]);
        Self {
            bytes,
            acc: 0,
            acc_bits: 0,
        }
    }

    #[inline]
    fn write_bits_msb(&mut self, value: u32, count: usize) {
        let count = count as u32;
        if count == 0 {
            return;
        }
        debug_assert!(count <= 32 && self.acc_bits < 8);
        let mask = if count >= 32 {
            u64::from(u32::MAX)
        } else {
            (1u64 << count) - 1
        };
        self.acc = (self.acc << count) | (u64::from(value) & mask);
        self.acc_bits += count;
        if self.acc_bits >= 32 {
            self.acc_bits -= 32;
            let word = (self.acc >> self.acc_bits) as u32;
            self.bytes.extend_from_slice(&word.to_be_bytes());
        }
        while self.acc_bits >= 8 {
            self.acc_bits -= 8;
            self.bytes.push((self.acc >> self.acc_bits) as u8);
        }
    }

    #[inline]
    fn write_f32_le_bytes_msb(&mut self, value: f32) {
        let safe = if value.is_finite() { value } else { 0.0 };
        self.write_bits_msb(u32::from_be_bytes(safe.to_le_bytes()), 32);
    }

    #[inline]
    fn write_i32_le_bytes_msb(&mut self, value: i32) {
        self.write_bits_msb(u32::from_be_bytes(value.to_le_bytes()), 32);
    }

    #[inline]
    fn finish(mut self) -> Vec<u8> {
        if self.acc_bits > 0 {
            self.bytes.push((self.acc << (8 - self.acc_bits)) as u8);
        }
        self.bytes
    }

    #[inline]
    fn finish_chunked(mut self) -> Vec<u8> {
        if self.acc_bits > 0 {
            self.bytes.push((self.acc << (8 - self.acc_bits)) as u8);
        }
        let payload_len = (self.bytes.len().saturating_sub(2)) as u16;
        self.bytes[0..2].copy_from_slice(&payload_len.to_le_bytes());
        self.bytes
    }
}

/// Construct a `[x, y, z, w]` unit quaternion from a yaw rotation around `+Y`.
pub fn quat_from_yaw(yaw_radians: f32) -> [f32; 4] {
    let half = yaw_radians * 0.5;
    [0.0, half.sin(), 0.0, half.cos()]
}

/// Extract a `[x, y, z, w]` unit quaternion from a 3x3 basis-row orientation matrix.
#[inline]
pub fn quat_from_matrix3(m: &[f32; 9]) -> [f32; 4] {
    if !all_finite_f32(m) {
        return [0.0, 0.0, 0.0, 1.0];
    }
    let trace = m[0] + m[4] + m[8];
    let q = if trace > 0.0 {
        let s = (trace + 1.0).sqrt() * 2.0;
        if s < 1e-6 {
            [0.0, 0.0, 0.0, 1.0]
        } else {
            let inv_s = 1.0 / s;
            [
                (m[5] - m[7]) * inv_s,
                (m[6] - m[2]) * inv_s,
                (m[1] - m[3]) * inv_s,
                0.25 * s,
            ]
        }
    } else if m[0] > m[4] && m[0] > m[8] {
        let s = (1.0 + m[0] - m[4] - m[8]).sqrt() * 2.0;
        if s < 1e-6 {
            [0.0, 0.0, 0.0, 1.0]
        } else {
            let inv_s = 1.0 / s;
            [
                0.25 * s,
                (m[1] + m[3]) * inv_s,
                (m[6] + m[2]) * inv_s,
                (m[5] - m[7]) * inv_s,
            ]
        }
    } else if m[4] > m[8] {
        let s = (1.0 + m[4] - m[0] - m[8]).sqrt() * 2.0;
        if s < 1e-6 {
            [0.0, 0.0, 0.0, 1.0]
        } else {
            let inv_s = 1.0 / s;
            [
                (m[1] + m[3]) * inv_s,
                0.25 * s,
                (m[5] + m[7]) * inv_s,
                (m[6] - m[2]) * inv_s,
            ]
        }
    } else {
        let s = (1.0 + m[8] - m[0] - m[4]).sqrt() * 2.0;
        if s < 1e-6 {
            [0.0, 0.0, 0.0, 1.0]
        } else {
            let inv_s = 1.0 / s;
            [
                (m[6] + m[2]) * inv_s,
                (m[5] + m[7]) * inv_s,
                0.25 * s,
                (m[1] - m[3]) * inv_s,
            ]
        }
    };
    let len_sq = q[0] * q[0] + q[1] * q[1] + q[2] * q[2] + q[3] * q[3];
    if len_sq > 1e-12 && is_finite_f32(len_sq) {
        let inv = 1.0 / len_sq.sqrt();
        [q[0] * inv, q[1] * inv, q[2] * inv, q[3] * inv]
    } else {
        [0.0, 0.0, 0.0, 1.0]
    }
}

/// Encode `EntityAI::createLocation` (`GROUND = 1`) matching `DayZ_x64.exe!0x140A63F10..0x140A641F0`
/// + `0x1407ADF50`: 126 bits packed MSB-first into a stack `[u8; 16]` (trailing 2 LSBs zero-padded).
#[inline]
pub fn encode_ground_create_location_array(position: [f32; 3], quat: [f32; 4]) -> [u8; 16] {
    // Bit 0: InventoryLocationType::GROUND = 1 at MSB (bit 127).
    let mut packed: u128 = 1u128 << 127;

    // Next 96 bits: pos.x, pos.y, pos.z little-endian bytes emitted MSB-first.
    let [px, py, pz] = position.map(|coord| {
        let safe = if is_finite_f32(coord) { coord } else { 0.0 };
        u32::from_be_bytes(safe.to_le_bytes())
    });
    packed |= (u128::from(px) << 95) | (u128::from(py) << 63) | (u128::from(pz) << 31);

    // Next 29 bits (0x1407ADF50): normalized smallest-three quaternion.
    let len_sq = quat[0] * quat[0] + quat[1] * quat[1] + quat[2] * quat[2] + quat[3] * quat[3];
    let qn = if all_finite_f32(&quat) && len_sq > 1e-12 && is_finite_f32(len_sq) {
        let inv = 1.0 / len_sq.sqrt();
        [quat[0] * inv, quat[1] * inv, quat[2] * inv, quat[3] * inv]
    } else {
        [0.0, 0.0, 0.0, 1.0]
    };

    let mut largest_idx = 0usize;
    for i in 1..4 {
        if qn[i].abs() > qn[largest_idx].abs() {
            largest_idx = i;
        }
    }
    let sign = if qn[largest_idx] >= 0.0 { 1.0f32 } else { -1.0f32 };
    packed |= (largest_idx as u128) << 29;

    let mut q_shift = 29u32;
    for (i, &comp) in qn.iter().enumerate() {
        if i == largest_idx {
            continue;
        }
        q_shift -= 9;
        let scaled = ((comp * sign * 0.5 + 0.5) * 511.0)
            .round()
            .clamp(0.0, 511.0) as u128;
        packed |= scaled << q_shift;
    }

    packed.to_be_bytes()
}

fn pack_pos_quat_payload(position: [f32; 3], quat: [f32; 4]) -> [u8; 28] {
    let len_sq: f32 = quat.iter().map(|c| c * c).sum();
    let qn = if quat.iter().all(|c| c.is_finite()) && len_sq > 1e-12 && len_sq.is_finite() {
        let inv = 1.0 / len_sq.sqrt();
        [quat[0] * inv, quat[1] * inv, quat[2] * inv, quat[3] * inv]
    } else {
        [0.0, 0.0, 0.0, 1.0]
    };

    let mut payload = [0u8; 28];
    for (idx, coord) in position.iter().enumerate() {
        let safe = if coord.is_finite() { *coord } else { 0.0 };
        payload[idx * 4..idx * 4 + 4].copy_from_slice(&safe.to_le_bytes());
    }
    for (idx, comp) in qn.iter().enumerate() {
        payload[12 + idx * 4..12 + idx * 4 + 4].copy_from_slice(&comp.to_le_bytes());
    }
    payload
}

/// Pre-packed `1108`-bit (`139`-byte) `Human::initialState` prefix for retail `player_main.agr`:
/// `144` zero header bits + `44` `AnimSrcGCTVar*` defaults (`958` bits) + `6` zero tail bits.
const PLAYER_MAIN_INITIAL_STATE_PREFIX: [u8; 139] = {
    let mut prefix = [0u8; 139];
    // RaiseTime = 0.4f (bits 470..502) & LowerTime = 0.4f (bits 502..534)
    prefix[58] = 0x03;
    prefix[59] = 0x37;
    prefix[60] = 0x33;
    prefix[61] = 0x30;
    prefix[62] = 0xFB;
    prefix[63] = 0x37;
    prefix[64] = 0x33;
    prefix[65] = 0x30;
    prefix[66] = 0xF8;
    // LadderMovement = 0 with min = -2 -> enc = 2 (0b010) at bits 662..665
    prefix[82] = 0x01;
    // WeaponType = 1 with min = 0 -> enc = 1 (0b0001) at bits 830..834
    prefix[104] = 0x40;
    // ActionProgressEnd = 1.0f at bits 937..969
    prefix[119] = 0x40;
    prefix[120] = 0x1F;
    prefix[121] = 0x80;
    prefix
};

/// Encode `Human::initialState` (`Man(-1)`, bit 17) matching `DayZ_x64.exe!0x140AE41B0` /
/// `0x140B17610` + `player_main.agr`: `144` header zero bits + `958`-bit `44`-variable table +
/// `6` zero bits + `position` (at bit `1108`) + unit `quat` (at bit `1204`) + `20`-bit Human tail
/// (`16`-bit instance id `0` + `3` zero flags + bit `1351 = 1` for
/// `HumanItemAccessor::EnableAutoAnimInstUpdateOnHandsChange(true)`) (`1352` bits = `169` bytes).
pub fn encode_dayz_player_initial_state_array(position: [f32; 3], quat: [f32; 4]) -> [u8; 169] {
    let payload = pack_pos_quat_payload(position, quat);
    let mut out = [0u8; 169];
    out[..139].copy_from_slice(&PLAYER_MAIN_INITIAL_STATE_PREFIX);
    // Bit 1108 = byte 138 bit 4 -> shift 28-byte pos+quat payload right by 4 bits.
    for (i, &b) in payload.iter().enumerate() {
        out[138 + i] |= b >> 4;
        out[139 + i] |= b << 4;
    }
    // Bit 1351 (MSB-first byte 168 LSB): EnableAutoAnimInstUpdateOnHandsChange = true.
    out[168] |= 0x01;
    out
}

/// Heap wrapper around [`encode_dayz_player_initial_state_array`] returning the `169`-byte
/// (`1352`-bit) `Human::initialState` bitstream.
pub fn encode_dayz_player_initial_state(position: [f32; 3], quat: [f32; 4]) -> Vec<u8> {
    encode_dayz_player_initial_state_array(position, quat).to_vec()
}

fn decode_pos_quat_at_bit(bytes: &[u8], bit_pos: usize) -> Result<([f32; 3], [f32; 4]), WireError> {
    let mut r = MsbBitReader { bytes, bit_pos };
    let mut pos = [0.0f32; 3];
    for slot in &mut pos {
        let mut raw = [0u8; 4];
        for b in &mut raw {
            *b = r.read_bits_msb(8)? as u8;
        }
        *slot = f32::from_le_bytes(raw);
    }
    let mut quat = [0.0f32; 4];
    for slot in &mut quat {
        let mut raw = [0u8; 4];
        for b in &mut raw {
            *b = r.read_bits_msb(8)? as u8;
        }
        *slot = f32::from_le_bytes(raw);
    }
    Ok((pos, quat))
}

/// Decode `position` and `orientation_quat` from a `169`-byte `Human::initialState` bitstream.
pub fn decode_dayz_player_initial_state(bytes: &[u8]) -> Result<([f32; 3], [f32; 4]), WireError> {
    if bytes.len() < 169 {
        return Err(WireError::Truncated);
    }
    decode_pos_quat_at_bit(bytes, 1108)
}

/// Exact `Human::updateState` (`Man(3)`, bit 0 of `UpdateDayZPlayer(53)`) bitstream size when
/// emitting `cmd_count = 0`, `dirty_var_count = 0`, `full_pos`, `yaw_only`, `i8 = -1`, `6` zero
/// tail bits (`138` bits = `18` bytes).
pub const PLAYER_UPDATE_STATE_BYTES: usize = 18;

const MIN_PLAYER_UPDATE_STATE_BYTES: usize = 5;
const PLAYER_MAIN_VAR_BITS: [u8; 44] = [
    32, 32, 2, 32, 1, 32, 32, 32, 32, 1, 1, 1, 32, 32, 32, 32, 32, 32, 32, 32, 32, 3, 4, 32, 32,
    32, 1, 32, 32, 4, 32, 3, 3, 1, 32, 32, 32, 3, 1, 32, 32, 32, 1, 32,
];

#[inline]
fn normalize_quat_or_identity(quat: [f32; 4]) -> [f32; 4] {
    let len_sq: f32 = quat.iter().map(|c| c * c).sum();
    if quat.iter().all(|c| c.is_finite()) && len_sq > 1e-12 && len_sq.is_finite() {
        let inv = 1.0 / len_sq.sqrt();
        [quat[0] * inv, quat[1] * inv, quat[2] * inv, quat[3] * inv]
    } else {
        [0.0, 0.0, 0.0, 1.0]
    }
}

/// Exact inverse of [`quat_from_matrix3`] mapping `[x, y, z, w]` to a 3x3 rotation matrix.
#[inline]
pub fn matrix3_from_quat(quat: [f32; 4]) -> [f32; 9] {
    let len_sq = quat[0] * quat[0] + quat[1] * quat[1] + quat[2] * quat[2] + quat[3] * quat[3];
    let [x, y, z, w] =
        if quat.iter().all(|c| c.is_finite()) && len_sq > 1e-12 && len_sq.is_finite() {
            let inv = 1.0 / len_sq.sqrt();
            [quat[0] * inv, quat[1] * inv, quat[2] * inv, quat[3] * inv]
        } else {
            return [1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0];
        };
    let (xx, yy, zz) = (x * x, y * y, z * z);
    let (xy, xz, yz) = (x * y, x * z, y * z);
    let (wx, wy, wz) = (w * x, w * y, w * z);
    [
        1.0 - 2.0 * (yy + zz),
        2.0 * (xy + wz),
        2.0 * (xz - wy),
        2.0 * (xy - wz),
        1.0 - 2.0 * (xx + zz),
        2.0 * (yz + wx),
        2.0 * (xz + wy),
        2.0 * (yz - wx),
        1.0 - 2.0 * (xx + yy),
    ]
}

#[inline]
fn yaw_from_quat(quat: [f32; 4]) -> f32 {
    let qn = normalize_quat_or_identity(quat);
    let siny_cosp = 2.0 * (qn[3] * qn[1] + qn[0] * qn[2]);
    let cosy_cosp = 1.0 - 2.0 * (qn[1] * qn[1] + qn[2] * qn[2]);
    siny_cosp.atan2(cosy_cosp).rem_euclid(std::f32::consts::TAU)
}

fn write_anim_transform_tail(
    w: &mut MsbBitWriter,
    position: Option<[f32; 3]>,
    yaw_radians: Option<f32>,
) {
    // 1. has_parent_bone = 0 (world-space root object)
    w.write_bits_msb(0, 1);
    // 2. position: full_pos (1 + 96 bits) or omitted (0 + has_delta_pos = 0)
    match position {
        Some(pos) if pos.iter().all(|c| c.is_finite()) => {
            w.write_bits_msb(1, 1);
            w.write_f32_le_bytes_msb(pos[0]);
            w.write_f32_le_bytes_msb(pos[1]);
            w.write_f32_le_bytes_msb(pos[2]);
        }
        _ => {
            w.write_bits_msb(0, 1);
            w.write_bits_msb(0, 1);
        }
    }
    // 3. rotation: has_rot (1 + is_yaw_only=1 + 8-bit yaw_u8) or 0
    match yaw_radians {
        Some(yaw) if yaw.is_finite() => {
            w.write_bits_msb(1, 1);
            w.write_bits_msb(1, 1);
            let mut yaw_deg = (-yaw).to_degrees().rem_euclid(360.0);
            if yaw_deg > 180.0 {
                yaw_deg -= 360.0;
            }
            let yaw_u8 = ((yaw_deg + 180.0) * (255.0 / 360.0))
                .round()
                .clamp(0.0, 255.0) as u32;
            w.write_bits_msb(yaw_u8, 8);
        }
        _ => {
            w.write_bits_msb(0, 1);
        }
    }
    // 4. Two unconditional trailing flag bits (`0x140B0D9B1` & `0x140B0DBF5`)
    w.write_bits_msb(0, 2);
}

fn read_anim_transform_tail(
    r: &mut MsbBitReader<'_>,
) -> Result<(Option<[f32; 3]>, Option<[f32; 4]>), WireError> {
    let has_parent_bone = r.read_bits_msb(1)?;
    if has_parent_bone != 0 {
        return Err(WireError::UnsupportedFormat(1));
    }
    let has_full_pos = r.read_bits_msb(1)?;
    let position = if has_full_pos != 0 {
        let x = r.read_f32_le_bytes_msb()?;
        let y = r.read_f32_le_bytes_msb()?;
        let z = r.read_f32_le_bytes_msb()?;
        Some([x, y, z])
    } else {
        let has_delta_pos = r.read_bits_msb(1)?;
        if has_delta_pos != 0 {
            return Err(WireError::UnsupportedFormat(2));
        }
        None
    };

    let has_rot = r.read_bits_msb(1)?;
    let quat = if has_rot != 0 {
        let is_yaw_only = r.read_bits_msb(1)?;
        if is_yaw_only != 0 {
            let yaw_u8 = r.read_bits_msb(8)?;
            let yaw_deg = (yaw_u8 as f32) * (360.0 / 255.0) - 180.0;
            let yaw_rad = (-yaw_deg).to_radians().rem_euclid(std::f32::consts::TAU);
            Some(quat_from_yaw(yaw_rad))
        } else {
            let largest_idx = r.read_bits_msb(2)? as usize;
            let mut q = [0.0f32; 4];
            let mut sum_sq = 0.0f32;
            for (i, slot) in q.iter_mut().enumerate() {
                if i == largest_idx {
                    continue;
                }
                let q_bits = r.read_bits_msb(9)? as f32;
                let val = (q_bits * (2.0 / 511.0)) - 1.0;
                *slot = val;
                sum_sq += val * val;
            }
            q[largest_idx] = (1.0 - sum_sq).max(0.0).sqrt();
            Some(q)
        }
    } else {
        None
    };
    let _trailing_flags = r.read_bits_msb(2)?;
    Ok((position, quat))
}

#[inline]
fn quantize_atan2_yaw_u8(y_rad: f32) -> u8 {
    // `y_rad` is in `[-PI, PI]` from `atan2(sin_y, cos_y)`.
    // Matches `yaw = y.rem_euclid(TAU); yaw_deg = (-yaw).to_degrees().rem_euclid(360); if > 180 -= 360`
    // with zero `fmodf` calls: `-y_rad.to_degrees()` is already in `[-180, 180]`, and `-180` wraps to `+180`.
    let mut yaw_deg = -y_rad.to_degrees();
    if yaw_deg <= -180.0 {
        yaw_deg = 180.0;
    }
    ((yaw_deg + 180.0) * (255.0 / 360.0))
        .round()
        .clamp(0.0, 255.0) as u8
}

#[inline]
fn pack_dayz_player_update_state_finite(position: [f32; 3], yaw_u8: u8) -> [u8; 18] {
    let mut out = [0u8; PLAYER_UPDATE_STATE_BYTES];
    // Bits 0..16: cmd_count(8b=0) + dirty_var_count(6b=0) + has_parent_bone(1b=0) + has_full_pos(1b=1)
    out[1] = 0x01;
    // Bits 16..112: byte-aligned LE f32 position
    out[2..6].copy_from_slice(&position[0].to_le_bytes());
    out[6..10].copy_from_slice(&position[1].to_le_bytes());
    out[10..14].copy_from_slice(&position[2].to_le_bytes());
    // Bits 112..138: has_rot(1) + is_yaw_only(1) + yaw_u8(8) + tail(2=0) + human_i8(8=0xFF) + human_flags(6=0)
    out[14] = 0xC0 | (yaw_u8 >> 2);
    out[15] = ((yaw_u8 & 0x03) << 6) | 0x0F;
    out[16] = 0xF0;
    out
}

/// Encode `Human::updateState` (`Man(3)`, bit 0 of `UpdateDayZPlayer(53)`) matching
/// `DayZ_x64.exe!0x140AE3F00 -> 0x140B19B20 -> 0x14047E0F0(r8b=0, r9b=0, cmds=1, dirty_vars=1)`:
/// `8b cmd_count(0) + 6b dirty_var_count(0) + AnimObject::ReadTransformFromNetBitStream(0x140B0D290)`
/// `+ Human i8(0xFF) + 6b zero flags` (`138` bits = `18` bytes).
#[inline]
pub fn encode_dayz_player_update_state_array(position: [f32; 3], quat: [f32; 4]) -> [u8; 18] {
    if position[0].is_finite() && position[1].is_finite() && position[2].is_finite() {
        let qn = normalize_quat_or_identity(quat);
        let siny_cosp = 2.0 * (qn[3] * qn[1] + qn[0] * qn[2]);
        let cosy_cosp = 1.0 - 2.0 * (qn[1] * qn[1] + qn[2] * qn[2]);
        let yaw_u8 = quantize_atan2_yaw_u8(siny_cosp.atan2(cosy_cosp));
        return pack_dayz_player_update_state_finite(position, yaw_u8);
    }
    encode_dayz_player_update_state_array_cold(position, quat)
}

/// Fast-path `Human::updateState` encoder directly from a 3x3 basis-row orientation matrix.
/// For pure Y-axis yaw matrices `[cos, 0, -sin, 0, 1, 0, sin, 0, cos]`, skips `quat_from_matrix3`
/// and quaternion normalization (`3 sqrt` + divisions), falling back to `quat_from_matrix3` for
/// general 3D pitched/rolled orientations.
#[inline]
pub(crate) fn encode_dayz_player_update_state_from_matrix3(
    position: [f32; 3],
    m: &[f32; 9],
) -> [u8; 18] {
    if position[0].is_finite() && position[1].is_finite() && position[2].is_finite() {
        // Pure yaw basis produced by `spawn_player` / `update_player_state`:
        // `[cos_y, 0.0, -sin_y, 0.0, 1.0, 0.0, sin_y, 0.0, cos_y]`.
        if m[1] == 0.0
            && m[3] == 0.0
            && m[4] == 1.0
            && m[5] == 0.0
            && m[7] == 0.0
            && m[0] == m[8]
            && m[6] == -m[2]
            && m[0].is_finite()
            && m[6].is_finite()
            && (m[0] != 0.0 || m[6] != 0.0)
        {
            let yaw_u8 = quantize_atan2_yaw_u8(m[6].atan2(m[0]));
            return pack_dayz_player_update_state_finite(position, yaw_u8);
        }
        return encode_dayz_player_update_state_array(position, quat_from_matrix3(m));
    }
    encode_dayz_player_update_state_array_cold(position, quat_from_matrix3(m))
}

#[cold]
fn encode_dayz_player_update_state_array_cold(position: [f32; 3], quat: [f32; 4]) -> [u8; 18] {
    let mut w = MsbBitWriter::with_capacity_bytes(PLAYER_UPDATE_STATE_BYTES);
    w.write_bits_msb(0, 8);
    w.write_bits_msb(0, 6);
    write_anim_transform_tail(&mut w, Some(position), Some(yaw_from_quat(quat)));
    w.write_bits_msb(0xFF, 8);
    w.write_bits_msb(0, 6);
    let bytes = w.finish();
    let mut out = [0u8; PLAYER_UPDATE_STATE_BYTES];
    let n = bytes.len().min(PLAYER_UPDATE_STATE_BYTES);
    out[..n].copy_from_slice(&bytes[..n]);
    out
}

/// Heap wrapper around [`encode_dayz_player_update_state_array`].
pub fn encode_dayz_player_update_state(position: [f32; 3], quat: [f32; 4]) -> Vec<u8> {
    encode_dayz_player_update_state_array(position, quat).to_vec()
}

fn decode_player_update_state_chunk(
    chunk: &[u8],
    require_exact_byte_len: bool,
) -> Result<([f32; 3], [f32; 4]), WireError> {
    let mut r = MsbBitReader::new(chunk);
    let cmd_count = r.read_bits_msb(8)? as usize;
    for _ in 0..cmd_count {
        r.read_bits_msb(32)?;
        r.read_bits_msb(32)?;
        r.read_bits_msb(32)?;
    }
    let dirty_var_count = r.read_bits_msb(6)? as usize;
    if dirty_var_count > PLAYER_MAIN_VAR_BITS.len() {
        return Err(WireError::InvalidCount(dirty_var_count));
    }
    for _ in 0..dirty_var_count {
        let var_idx = r.read_bits_msb(6)? as usize;
        let bits = *PLAYER_MAIN_VAR_BITS
            .get(var_idx)
            .ok_or(WireError::UnsupportedFormat(var_idx as u8))?;
        r.read_bits_msb(usize::from(bits))?;
    }
    let (pos_opt, quat_opt) = read_anim_transform_tail(&mut r)?;
    let _human_i8 = r.read_bits_msb(8)?;
    let _human_flags = r.read_bits_msb(6)?;
    if require_exact_byte_len && (chunk.len() * 8).saturating_sub(r.bit_pos) >= 8 {
        return Err(WireError::InvalidPresenceMask);
    }
    let pos = pos_opt.ok_or(WireError::Truncated)?;
    let quat = quat_opt.unwrap_or([0.0, 0.0, 0.0, 1.0]);
    Ok((pos, quat))
}

fn decode_player_update_state_chunked(bytes: &[u8]) -> Result<([f32; 3], [f32; 4]), WireError> {
    let mut offset = 0usize;
    let mut last_chunk: Option<&[u8]> = None;
    let mut parsed_any = None;
    while offset < bytes.len() {
        if offset + 2 > bytes.len() {
            return Err(WireError::Truncated);
        }
        let chunk_len = usize::from(u16::from_le_bytes([bytes[offset], bytes[offset + 1]]));
        offset += 2;
        if chunk_len < MIN_PLAYER_UPDATE_STATE_BYTES {
            return Err(WireError::InvalidCount(chunk_len));
        }
        let end = offset.checked_add(chunk_len).ok_or(WireError::Truncated)?;
        if end > bytes.len() {
            return Err(WireError::Truncated);
        }
        let chunk = &bytes[offset..end];
        last_chunk = Some(chunk);
        if let Ok(pose) = decode_player_update_state_chunk(chunk, false) {
            parsed_any = Some(pose);
        }
        offset = end;
    }
    if let Some(pose) = parsed_any {
        return Ok(pose);
    }
    let chunk = last_chunk.ok_or(WireError::Truncated)?;
    decode_player_update_state_chunk(chunk, false)
}

/// Decode `position` and `orientation_quat` from either a raw `Human::updateState`
/// bitstream or one or more `[u16_le chunk_len][chunk_len bytes]` chunks
/// (`DayZ_x64.exe!0x140AFC06E -> 0x140995EC0 -> 0x140AE3F00`), returning the latest chunk's transform.
pub fn decode_dayz_player_update_state(bytes: &[u8]) -> Result<([f32; 3], [f32; 4]), WireError> {
    if bytes.len() < 2 {
        return Err(WireError::Truncated);
    }
    if bytes.len() == PLAYER_UPDATE_STATE_BYTES {
        let first_chunk_len = usize::from(u16::from_le_bytes([bytes[0], bytes[1]]));
        if first_chunk_len + 2 != bytes.len() {
            return decode_player_update_state_chunk(bytes, false);
        }
    }
    match decode_player_update_state_chunked(bytes) {
        Ok(pose) => Ok(pose),
        Err(chunk_err) => decode_player_update_state_chunk(bytes, true).or(Err(chunk_err)),
    }
}

/// Exact `DayZPlayer::inputForRemotes` (`UpdateDayZPlayer(53)`, bit 1) length (`12` dwords = `48` bytes,
/// verified against `DayZServer_x64.exe!0x140A385A1..0x140A38648`).
pub const DEFAULT_PLAYER_INPUT_FOR_REMOTES_BYTES: usize = 48;

const REMOTE_AIM_CLAMP_RAD: f32 = 18.8496;

#[inline]
fn clamp_finite_aim(v: f32) -> f32 {
    if v.is_finite() {
        v.clamp(-REMOTE_AIM_CLAMP_RAD, REMOTE_AIM_CLAMP_RAD)
    } else {
        0.0
    }
}

/// Encode `DayZPlayer::inputForRemotes` (`48` bytes = `12` dwords matching `SRV 0x140A37F80..0x140A38648`).
pub fn encode_player_input_for_remotes_array(
    aim_x: f32,
    aim_y: f32,
    look_x: f32,
    look_y: f32,
) -> [u8; 48] {
    let mut out = [0u8; 48];
    let vals = [
        clamp_finite_aim(aim_x),
        clamp_finite_aim(aim_y),
        clamp_finite_aim(look_x),
        clamp_finite_aim(look_y),
    ];
    for (idx, val) in vals.iter().enumerate() {
        out[idx * 4..idx * 4 + 4].copy_from_slice(&val.to_le_bytes());
    }
    out
}

/// Heap wrapper around [`encode_player_input_for_remotes_array`] returning `48` bytes.
pub fn encode_player_input_for_remotes(
    aim_x: f32,
    aim_y: f32,
    look_x: f32,
    look_y: f32,
) -> Vec<u8> {
    encode_player_input_for_remotes_array(aim_x, aim_y, look_x, look_y).to_vec()
}

/// Decode the 4 leading aim/look floats from a `48`-byte `DayZPlayer::inputForRemotes` block.
pub fn decode_player_input_for_remotes(bytes: &[u8]) -> Result<[f32; 4], WireError> {
    if bytes.len() < 48 {
        return Err(WireError::Truncated);
    }
    let mut vals = [0.0f32; 4];
    for (idx, slot) in vals.iter_mut().enumerate() {
        let off = idx * 4;
        *slot = f32::from_le_bytes([bytes[off], bytes[off + 1], bytes[off + 2], bytes[off + 3]]);
    }
    Ok(vals)
}

/// Validated `.423` AnimGraph (`.agr`) bitstream family for `DayZCreature::ReadInitialState` (`0x140B708F0`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CreatureAgrKind {
    /// `infected.agr` (`DayZInfected` / `ZombieBase`): `317`-bit (`40`-byte) prefix -> `68` bytes total.
    Infected,
    /// `Wolf_Graph.agr` (`Animal_CanisLupus_*`): `364`-bit (`46`-byte) prefix -> `74` bytes total.
    Wolf,
    /// `Bear_Graph.agr` (`Animal_UrsusArctos`): `364`-bit prefix -> `74` bytes total (`speed` max `9`, `behaviorSlotID` max `17`).
    Bear,
    /// `Herbivores_Graph.agr` (`Deer`/`Boar`/`Cow`/`Goat`/`Pig`/`Sheep`/`Reindeer`/`RoeDeer`): `364`-bit prefix -> `74` bytes total (`speed` max `5`, `behaviorSlotID` max `31`).
    Herbivore,
    /// `AmbientLife_Graph.agr` (`Hare`/`Hen`/`Fox`): `364`-bit prefix -> `74` bytes total.
    AmbientLife,
}

/// Exact `DayZCreature::initialState` (`CreateDayZCreature(55)`, unconditional) length for `infected.agr`.
pub const INFECTED_INITIAL_STATE_BYTES: usize = 68;
/// Exact `DayZCreature::initialState` (`CreateDayZCreature(55)`, unconditional) length for all Stage 8 animals.
pub const ANIMAL_INITIAL_STATE_BYTES: usize = 74;
/// Minimum `DayZCreature::updateState` (`UpdateDayZCreatureAIIncremental(58)`) length for animals (`2B len + 2-var 11B bitstream = 13B`).
pub const ANIMAL_UPDATE_STATE_BYTES: usize = 13;

const WOLF_INITIAL_STATE_PREFIX: [u8; 46] = {
    let mut p = [0u8; 46];
    p[26] = 0x08;
    p[27] = 0x80;
    p
};

const BEAR_HERBIVORE_INITIAL_STATE_PREFIX: [u8; 46] = {
    let mut p = [0u8; 46];
    p[18] = 0x08;
    p[27] = 0x80;
    p
};

/// Stack-allocated `DayZCreature::initialState` encoder returning `(bytes, len)` (`68` for Infected, `74` for animals).
#[inline]
pub fn encode_creature_initial_state_stack(
    agr_kind: CreatureAgrKind,
    position: [f32; 3],
    quat: [f32; 4],
) -> ([u8; ANIMAL_INITIAL_STATE_BYTES], usize) {
    let payload = pack_pos_quat_payload(position, quat);
    let mut out = [0u8; ANIMAL_INITIAL_STATE_BYTES];
    match agr_kind {
        CreatureAgrKind::Infected => {
            // 317 zero prefix bits (byte 39 bit 5) -> shift 28-byte pos+quat payload right by 5 bits.
            for (i, &b) in payload.iter().enumerate() {
                out[39 + i] |= b >> 5;
                out[40 + i] |= b << 3;
            }
            (out, INFECTED_INITIAL_STATE_BYTES)
        }
        CreatureAgrKind::Wolf
        | CreatureAgrKind::Bear
        | CreatureAgrKind::Herbivore
        | CreatureAgrKind::AmbientLife => {
            match agr_kind {
                CreatureAgrKind::Wolf => out[..46].copy_from_slice(&WOLF_INITIAL_STATE_PREFIX),
                CreatureAgrKind::Bear | CreatureAgrKind::Herbivore => {
                    out[..46].copy_from_slice(&BEAR_HERBIVORE_INITIAL_STATE_PREFIX);
                }
                CreatureAgrKind::AmbientLife | CreatureAgrKind::Infected => {}
            }
            // 364 prefix bits (byte 45 bit 4) -> shift 28-byte pos+quat payload right by 4 bits.
            for (i, &b) in payload.iter().enumerate() {
                out[45 + i] |= b >> 4;
                out[46 + i] |= b << 4;
            }
            (out, ANIMAL_INITIAL_STATE_BYTES)
        }
    }
}

/// Encode `DayZCreature::initialState` (`CreateDayZCreature(55)` unconditional field 18) matching
/// `DayZ_x64.exe!0x140B708F0` -> `AnimSrcGraph::ReadInitialState` (`0x140B17610`).
pub fn encode_creature_initial_state(
    agr_kind: CreatureAgrKind,
    position: [f32; 3],
    quat: [f32; 4],
) -> Vec<u8> {
    let (buf, len) = encode_creature_initial_state_stack(agr_kind, position, quat);
    buf[..len].to_vec()
}

/// Decode `position` and `orientation_quat` from a `DayZCreature::initialState` bitstream.
pub fn decode_creature_initial_state(
    agr_kind: CreatureAgrKind,
    bytes: &[u8],
) -> Result<([f32; 3], [f32; 4]), WireError> {
    let (expected_len, bit_pos) = match agr_kind {
        CreatureAgrKind::Infected => (INFECTED_INITIAL_STATE_BYTES, 317),
        CreatureAgrKind::Wolf
        | CreatureAgrKind::Bear
        | CreatureAgrKind::Herbivore
        | CreatureAgrKind::AmbientLife => (ANIMAL_INITIAL_STATE_BYTES, 364),
    };
    if bytes.len() < expected_len {
        return Err(WireError::Truncated);
    }
    decode_pos_quat_at_bit(bytes, bit_pos)
}

/// Exact `DayZCreature::updateState` (`UpdateDayZCreatureAIIncremental(58)` bit 1) length for `infected.agr`:
/// `2`-byte `u16 LE` chunk length (`11`) + `11`-byte `infected.agr` bitstream = `13` bytes (`0x140995ec0`).
pub const INFECTED_UPDATE_STATE_BYTES: usize = 13;

const INFECTED_UPDATE_STATE_BITSTREAM_BYTES: usize = 11;

/// Verified `infected.agr` synchronized command IDs (`addons\anims_workspaces.pbo`).
pub const INFECTED_CMD_HIT_LIGHT: i32 = 0;
pub const INFECTED_CMD_HIT_HEAVY: i32 = 1;
pub const INFECTED_CMD_DEATH: i32 = 2;
pub const INFECTED_CMD_ATTACK: i32 = 3;
pub const INFECTED_CMD_TURN: i32 = 4;
pub const INFECTED_CMD_VAULT: i32 = 5;
pub const INFECTED_CMD_CRAWL: i32 = 6;
pub const INFECTED_CMD_NODEATH: i32 = 7;

/// Synchronized `.agr` graph command encoded inside `DayZCreature::updateState` (`0x14047e5f0`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct InfectedAnimCommand {
    pub command_id: i32,
    pub int_param: i32,
    pub float_param: f32,
}

/// Shared type alias for synchronized animal `.agr` graph commands.
pub type AnimalAnimCommand = InfectedAnimCommand;

/// Full `infected.agr` `DayZCreature::updateState` parameters (commands + all 8 variables).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct InfectedUpdateState {
    /// Optional inline network LOD override (`0..=4`, `DayZ_x64.exe!0x140B70A64 -> 0x140B71850`).
    /// When `Some(lod)`, Bit 0 is `1` followed by 3 MSB-first bits (`lod.min(4)`), updating
    /// `DayZCreature::m_CurrentChunkLOD` (`[rbx+0x90]`) so `AnimNetSync` step dt matches server rate.
    pub lod_override: Option<u8>,
    pub movement_speed: f32,
    pub movement_direction_deg: f32,
    /// `infected.agr` Var 2 (`LookDirY`, Float `-90.0..=90.0`).
    pub look_dir_y_deg: Option<f32>,
    /// `infected.agr` Var 3 (`LookDirX`, Float `-180.0..=180.0`).
    pub look_dir_x_deg: Option<f32>,
    /// `infected.agr` Var 4 (`VariationsStance`, Int `0..=3`).
    pub variations_stance: Option<i32>,
    /// `infected.agr` Var 5 (`Look`, Bool).
    pub look: Option<bool>,
    /// `infected.agr` Var 6 (`IdleState`, Int `0..=2`: `0=calm`, `1=disturbed`, `2=alerted/chase/fight`).
    pub idle_state: Option<i32>,
    /// `infected.agr` Var 7 (`TurnDir`, Float `-180.0..=180.0`).
    pub turn_dir_deg: Option<f32>,
    pub commands: Vec<InfectedAnimCommand>,
}

/// Full animal `.agr` (`Wolf`/`Bear`/`Herbivores`/`AmbientLife`) `DayZCreature::updateState` parameters.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct AnimalUpdateState {
    /// Optional inline network LOD override (`0..=4`, `DayZ_x64.exe!0x140B70A64 -> 0x140B71850`).
    pub lod_override: Option<u8>,
    pub speed: f32,
    pub turn_deg: f32,
    pub behavior_action: Option<i32>,
    pub alert_level: Option<i32>,
    pub look_x_deg: Option<f32>,
    pub look_y_deg: Option<f32>,
    pub slope_angle_x_deg: Option<f32>,
    pub slope_angle_z_deg: Option<f32>,
    pub injury_level: Option<i32>,
    pub behavior_slot_id: Option<i32>,
    pub animal_type: Option<i32>,
    pub commands: Vec<AnimalAnimCommand>,
}

fn clamp_finite_range(v: f32, min: f32, max: f32) -> f32 {
    if v.is_finite() {
        v.clamp(min, max)
    } else {
        0.0f32.clamp(min, max)
    }
}

fn write_creature_header_and_commands(
    w: &mut MsbBitWriter,
    lod_override: Option<u8>,
    commands: &[InfectedAnimCommand],
) {
    let cmd_count = commands.len().min(4);
    // Bit 0: inline LOD override (`DayZ_x64.exe!0x140B70A64 -> 0x140B71850`: 1b flag + 3b `lod` in `0..=4`).
    match lod_override {
        Some(lod) => {
            w.write_bits_msb(1, 1);
            w.write_bits_msb(u32::from(lod.min(4)), 3);
        }
        None => {
            w.write_bits_msb(0, 1);
        }
    }
    // Next bit: `[rbx+0x97] = 0` (`DayZ_x64.exe!0x140B70A82`).
    w.write_bits_msb(0, 1);
    w.write_bits_msb(cmd_count as u32, 8);
    for cmd in commands.iter().take(cmd_count) {
        for b in cmd.command_id.to_le_bytes() {
            w.write_bits_msb(u32::from(b), 8);
        }
        for b in cmd.int_param.to_le_bytes() {
            w.write_bits_msb(u32::from(b), 8);
        }
        w.write_f32_le_bytes_msb(cmd.float_param);
    }
}

fn read_creature_header_and_commands(
    r: &mut MsbBitReader<'_>,
) -> Result<(Option<u8>, Vec<InfectedAnimCommand>), WireError> {
    let lod_override = if r.read_bits_msb(1)? != 0 {
        let lod = r.read_bits_msb(3)? as u8;
        if lod > 4 {
            return Err(WireError::UnsupportedFormat(lod));
        }
        Some(lod)
    } else {
        None
    };
    if r.read_bits_msb(1)? != 0 {
        return Err(WireError::UnsupportedFormat(1));
    }
    let cmd_count = r.read_bits_msb(8)? as usize;
    let mut commands = Vec::with_capacity(cmd_count);
    for _ in 0..cmd_count {
        let mut cmd_raw = [0u8; 4];
        for slot in &mut cmd_raw {
            *slot = r.read_bits_msb(8)? as u8;
        }
        let mut int_raw = [0u8; 4];
        for slot in &mut int_raw {
            *slot = r.read_bits_msb(8)? as u8;
        }
        let float_param = r.read_f32_le_bytes_msb()?;
        commands.push(InfectedAnimCommand {
            command_id: i32::from_le_bytes(cmd_raw),
            int_param: i32::from_le_bytes(int_raw),
            float_param,
        });
    }
    Ok((lod_override, commands))
}

#[inline]
fn finish_chunked_bitstream(w: MsbBitWriter) -> Vec<u8> {
    w.finish_chunked()
}

/// Encode `DayZCreature::updateState` (`UpdateDayZCreatureAIIncremental(58)`, bit 1) with optional
/// synchronized commands (`CMD_ATTACK`, `CMD_HIT_*`, `CMD_DEATH`, `CMD_TURN`) and variables
/// matching `DayZ_x64.exe!0x140b71790 -> 0x140995ec0` (`[chunk_len: u16 LE][bitstream]`) and
/// `0x140b70770 -> 0x140b198b0 -> 0x14047e0f0` for `infected.agr`.
pub fn encode_infected_update_state(state: &InfectedUpdateState) -> Vec<u8> {
    finish_chunked_bitstream(write_infected_update_state_header_and_vars(state))
}

fn write_infected_update_state_header_and_vars(state: &InfectedUpdateState) -> MsbBitWriter {
    let safe_speed = clamp_finite_range(state.movement_speed, 0.0, 3.0);
    let safe_dir = clamp_finite_range(state.movement_direction_deg, -180.0, 180.0);
    let cmd_count = state.commands.len().min(4);
    let var_count = 2usize
        + usize::from(state.look_dir_y_deg.is_some())
        + usize::from(state.look_dir_x_deg.is_some())
        + usize::from(state.variations_stance.is_some())
        + usize::from(state.look.is_some())
        + usize::from(state.idle_state.is_some())
        + usize::from(state.turn_dir_deg.is_some());
    let mut w = MsbBitWriter::with_chunk_header_capacity(
        INFECTED_UPDATE_STATE_BITSTREAM_BYTES + cmd_count * 12 + 32,
    );
    write_creature_header_and_commands(&mut w, state.lod_override, &state.commands);
    // `bit_width(8) = 4` in `0x14047FCBE` / `0x14047EA15`.
    w.write_bits_msb(var_count as u32, 4);
    // Var 0: `MovementSpeed` (4 bits idx, Float `0..3`)
    w.write_bits_msb(0, 4);
    w.write_f32_le_bytes_msb(safe_speed);
    // Var 1: `MovementDirection` (4 bits idx, Float `-180..180`)
    w.write_bits_msb(1, 4);
    w.write_f32_le_bytes_msb(safe_dir);
    if let Some(look_y) = state.look_dir_y_deg {
        w.write_bits_msb(2, 4);
        w.write_f32_le_bytes_msb(clamp_finite_range(look_y, -90.0, 90.0));
    }
    if let Some(look_x) = state.look_dir_x_deg {
        w.write_bits_msb(3, 4);
        w.write_f32_le_bytes_msb(clamp_finite_range(look_x, -180.0, 180.0));
    }
    if let Some(stance) = state.variations_stance {
        w.write_bits_msb(4, 4);
        w.write_bits_msb(stance.clamp(0, 3) as u32, 2);
    }
    if let Some(look) = state.look {
        w.write_bits_msb(5, 4);
        w.write_bits_msb(u32::from(look), 1);
    }
    if let Some(idle_state) = state.idle_state {
        w.write_bits_msb(6, 4);
        w.write_bits_msb(idle_state.clamp(0, 2) as u32, 2);
    }
    if let Some(turn_dir) = state.turn_dir_deg {
        w.write_bits_msb(7, 4);
        w.write_f32_le_bytes_msb(clamp_finite_range(turn_dir, -180.0, 180.0));
    }
    w
}

/// Encode `DayZCreature::updateState` (`UpdateDayZCreatureAIIncremental(58)`, bit 1) with the
/// trailing `AnimObject::ReadTransformFromNetBitStream` MSB-first transform tail.
pub fn encode_infected_update_state_with_transform(
    state: &InfectedUpdateState,
    position: Option<[f32; 3]>,
    yaw_radians: Option<f32>,
) -> Vec<u8> {
    let mut w = write_infected_update_state_header_and_vars(state);
    write_anim_transform_tail(&mut w, position, yaw_radians);
    finish_chunked_bitstream(w)
}

#[derive(Clone, Copy)]
struct AnimalAgrLayout {
    speed_idx: u32,
    speed_max: f32,
    turn_idx: u32,
    behavior_idx: u32,
    behavior_slot_max: i32,
}

fn animal_agr_layout(agr_kind: CreatureAgrKind) -> Option<AnimalAgrLayout> {
    match agr_kind {
        CreatureAgrKind::Wolf => Some(AnimalAgrLayout {
            speed_idx: 0,
            speed_max: 5.0,
            turn_idx: 1,
            behavior_idx: 2,
            behavior_slot_max: 31,
        }),
        CreatureAgrKind::Bear => Some(AnimalAgrLayout {
            speed_idx: 1,
            speed_max: 9.0,
            turn_idx: 2,
            behavior_idx: 0,
            behavior_slot_max: 17,
        }),
        CreatureAgrKind::Herbivore => Some(AnimalAgrLayout {
            speed_idx: 1,
            speed_max: 5.0,
            turn_idx: 2,
            behavior_idx: 0,
            behavior_slot_max: 31,
        }),
        CreatureAgrKind::AmbientLife => Some(AnimalAgrLayout {
            speed_idx: 0,
            speed_max: 5.0,
            turn_idx: 2,
            behavior_idx: 1,
            behavior_slot_max: 31,
        }),
        CreatureAgrKind::Infected => None,
    }
}

fn write_animal_update_state_header_and_vars(
    agr_kind: CreatureAgrKind,
    state: &AnimalUpdateState,
) -> Result<MsbBitWriter, WireError> {
    let layout = animal_agr_layout(agr_kind).ok_or(WireError::UnsupportedFormat(agr_kind as u8))?;
    let cmd_count = state.commands.len().min(4);
    let var_count = 2usize
        + usize::from(state.behavior_action.is_some())
        + usize::from(state.alert_level.is_some())
        + usize::from(state.look_x_deg.is_some())
        + usize::from(state.look_y_deg.is_some())
        + usize::from(state.slope_angle_x_deg.is_some())
        + usize::from(state.slope_angle_z_deg.is_some())
        + usize::from(state.injury_level.is_some())
        + usize::from(state.behavior_slot_id.is_some())
        + usize::from(state.animal_type.is_some());
    let mut w = MsbBitWriter::with_chunk_header_capacity(16 + cmd_count * 12 + var_count * 5);
    write_creature_header_and_commands(&mut w, state.lod_override, &state.commands);
    // 11 vars -> `bit_width(11) = 4`.
    w.write_bits_msb(var_count as u32, 4);
    w.write_bits_msb(layout.speed_idx, 4);
    w.write_f32_le_bytes_msb(clamp_finite_range(state.speed, 0.0, layout.speed_max));
    w.write_bits_msb(layout.turn_idx, 4);
    w.write_f32_le_bytes_msb(clamp_finite_range(state.turn_deg, -180.0, 180.0));
    if let Some(beh) = state.behavior_action {
        w.write_bits_msb(layout.behavior_idx, 4);
        w.write_bits_msb(beh.clamp(0, 14) as u32, 4);
    }
    if let Some(alert) = state.alert_level {
        w.write_bits_msb(3, 4);
        w.write_bits_msb(alert.clamp(0, 4) as u32, 3);
    }
    if let Some(lx) = state.look_x_deg {
        w.write_bits_msb(4, 4);
        w.write_f32_le_bytes_msb(clamp_finite_range(lx, -180.0, 180.0));
    }
    if let Some(ly) = state.look_y_deg {
        w.write_bits_msb(5, 4);
        w.write_f32_le_bytes_msb(clamp_finite_range(ly, -90.0, 90.0));
    }
    if let Some(sx) = state.slope_angle_x_deg {
        w.write_bits_msb(6, 4);
        w.write_f32_le_bytes_msb(clamp_finite_range(sx, -90.0, 90.0));
    }
    if let Some(sz) = state.slope_angle_z_deg {
        w.write_bits_msb(7, 4);
        w.write_f32_le_bytes_msb(clamp_finite_range(sz, -90.0, 90.0));
    }
    if let Some(inj) = state.injury_level {
        w.write_bits_msb(8, 4);
        w.write_bits_msb(inj.clamp(0, 2) as u32, 2);
    }
    if let Some(slot_id) = state.behavior_slot_id {
        w.write_bits_msb(9, 4);
        w.write_bits_msb(slot_id.clamp(0, layout.behavior_slot_max) as u32, 5);
    }
    if let Some(animal_type) = state.animal_type {
        w.write_bits_msb(10, 4);
        w.write_bits_msb((animal_type.clamp(1, 34) - 1) as u32, 6);
    }
    Ok(w)
}

/// Encode an animal `.agr` `DayZCreature::updateState` (`Wolf`, `Bear`, `Herbivore`, `AmbientLife`).
pub fn encode_animal_update_state(
    agr_kind: CreatureAgrKind,
    state: &AnimalUpdateState,
) -> Result<Vec<u8>, WireError> {
    let w = write_animal_update_state_header_and_vars(agr_kind, state)?;
    Ok(finish_chunked_bitstream(w))
}

/// Encode an animal `.agr` `DayZCreature::updateState` together with `AnimObject::ReadTransformFromNetBitStream` tail.
pub fn encode_animal_update_state_with_transform(
    agr_kind: CreatureAgrKind,
    state: &AnimalUpdateState,
    position: Option<[f32; 3]>,
    yaw_radians: Option<f32>,
) -> Result<Vec<u8>, WireError> {
    let mut w = write_animal_update_state_header_and_vars(agr_kind, state)?;
    write_anim_transform_tail(&mut w, position, yaw_radians);
    Ok(finish_chunked_bitstream(w))
}

fn read_animal_update_state_from_reader(
    agr_kind: CreatureAgrKind,
    r: &mut MsbBitReader<'_>,
) -> Result<AnimalUpdateState, WireError> {
    let layout = animal_agr_layout(agr_kind).ok_or(WireError::UnsupportedFormat(agr_kind as u8))?;
    let (lod_override, commands) = read_creature_header_and_commands(r)?;
    let var_count = r.read_bits_msb(4)? as usize;
    let mut state = AnimalUpdateState {
        lod_override,
        commands,
        ..Default::default()
    };
    for _ in 0..var_count {
        let var_idx = r.read_bits_msb(4)?;
        if var_idx == layout.speed_idx {
            state.speed = r.read_f32_le_bytes_msb()?;
        } else if var_idx == layout.turn_idx {
            state.turn_deg = r.read_f32_le_bytes_msb()?;
        } else if var_idx == layout.behavior_idx {
            state.behavior_action = Some(r.read_bits_msb(4)? as i32);
        } else {
            match var_idx {
                3 => state.alert_level = Some(r.read_bits_msb(3)? as i32),
                4 => state.look_x_deg = Some(r.read_f32_le_bytes_msb()?),
                5 => state.look_y_deg = Some(r.read_f32_le_bytes_msb()?),
                6 => state.slope_angle_x_deg = Some(r.read_f32_le_bytes_msb()?),
                7 => state.slope_angle_z_deg = Some(r.read_f32_le_bytes_msb()?),
                8 => state.injury_level = Some(r.read_bits_msb(2)? as i32),
                9 => state.behavior_slot_id = Some(r.read_bits_msb(5)? as i32),
                10 => state.animal_type = Some(r.read_bits_msb(6)? as i32 + 1),
                other => return Err(WireError::UnsupportedFormat(other as u8)),
            }
        }
    }
    Ok(state)
}

/// Decode an animal `.agr` `DayZCreature::updateState` chunked buffer.
pub fn decode_animal_update_state(
    agr_kind: CreatureAgrKind,
    bytes: &[u8],
) -> Result<AnimalUpdateState, WireError> {
    if bytes.len() < ANIMAL_UPDATE_STATE_BYTES {
        return Err(WireError::Truncated);
    }
    let chunk_len = usize::from(u16::from_le_bytes([bytes[0], bytes[1]]));
    if chunk_len < INFECTED_UPDATE_STATE_BITSTREAM_BYTES || bytes.len() < 2 + chunk_len {
        return Err(WireError::Truncated);
    }
    let mut r = MsbBitReader::new(&bytes[2..2 + chunk_len]);
    read_animal_update_state_from_reader(agr_kind, &mut r)
}

/// Decode an animal `.agr` `DayZCreature::updateState` together with its trailing transform tail.
pub fn decode_animal_update_state_with_transform(
    agr_kind: CreatureAgrKind,
    bytes: &[u8],
) -> Result<(AnimalUpdateState, Option<[f32; 3]>, Option<f32>), WireError> {
    if bytes.len() < ANIMAL_UPDATE_STATE_BYTES {
        return Err(WireError::Truncated);
    }
    let chunk_len = usize::from(u16::from_le_bytes([bytes[0], bytes[1]]));
    if chunk_len < INFECTED_UPDATE_STATE_BITSTREAM_BYTES || bytes.len() < 2 + chunk_len {
        return Err(WireError::Truncated);
    }
    let mut r = MsbBitReader::new(&bytes[2..2 + chunk_len]);
    let state = read_animal_update_state_from_reader(agr_kind, &mut r)?;
    let (position, quat_opt) = read_anim_transform_tail(&mut r)?;
    let yaw_radians = quat_opt.map(yaw_from_quat);
    Ok((state, position, yaw_radians))
}

/// Encode `DayZCreature::updateState` (`UpdateDayZCreatureAIIncremental(58)`, bit 1) for both
/// `infected.agr` and animal `.agr` graphs (`Wolf`, `Bear`, `Herbivore`, `AmbientLife`).
pub fn encode_creature_update_state(
    agr_kind: CreatureAgrKind,
    movement_speed: f32,
    movement_direction_deg: f32,
) -> Option<Vec<u8>> {
    match agr_kind {
        CreatureAgrKind::Infected => Some(encode_infected_update_state(&InfectedUpdateState {
            movement_speed,
            movement_direction_deg,
            ..Default::default()
        })),
        _ => encode_animal_update_state(
            agr_kind,
            &AnimalUpdateState {
                speed: movement_speed,
                turn_deg: movement_direction_deg,
                ..Default::default()
            },
        )
        .ok(),
    }
}

fn read_infected_update_state_from_reader(
    r: &mut MsbBitReader<'_>,
) -> Result<InfectedUpdateState, WireError> {
    let (lod_override, commands) = read_creature_header_and_commands(r)?;
    let var_count = r.read_bits_msb(4)? as usize;
    let mut state = InfectedUpdateState {
        lod_override,
        commands,
        ..Default::default()
    };
    for _ in 0..var_count {
        let var_idx = r.read_bits_msb(4)?;
        match var_idx {
            0 => state.movement_speed = r.read_f32_le_bytes_msb()?,
            1 => state.movement_direction_deg = r.read_f32_le_bytes_msb()?,
            2 => state.look_dir_y_deg = Some(r.read_f32_le_bytes_msb()?),
            3 => state.look_dir_x_deg = Some(r.read_f32_le_bytes_msb()?),
            4 => state.variations_stance = Some(r.read_bits_msb(2)? as i32),
            5 => state.look = Some(r.read_bits_msb(1)? != 0),
            6 => state.idle_state = Some(r.read_bits_msb(2)? as i32),
            7 => state.turn_dir_deg = Some(r.read_f32_le_bytes_msb()?),
            other => return Err(WireError::UnsupportedFormat(other as u8)),
        }
    }
    Ok(state)
}

/// Decode full `infected.agr` `DayZCreature::updateState` chunked buffer (commands + variables).
pub fn decode_infected_update_state(bytes: &[u8]) -> Result<InfectedUpdateState, WireError> {
    if bytes.len() < INFECTED_UPDATE_STATE_BYTES {
        return Err(WireError::Truncated);
    }
    let chunk_len = usize::from(u16::from_le_bytes([bytes[0], bytes[1]]));
    if chunk_len < INFECTED_UPDATE_STATE_BITSTREAM_BYTES || bytes.len() < 2 + chunk_len {
        return Err(WireError::Truncated);
    }
    let mut r = MsbBitReader::new(&bytes[2..2 + chunk_len]);
    read_infected_update_state_from_reader(&mut r)
}

/// Decode `infected.agr` `DayZCreature::updateState` together with its trailing
/// `AnimObject::ReadTransformFromNetBitStream` transform tail (`pos`, `yaw_radians`, 2 trailing bits).
pub fn decode_infected_update_state_with_transform(
    bytes: &[u8],
) -> Result<(InfectedUpdateState, Option<[f32; 3]>, Option<f32>), WireError> {
    if bytes.len() < INFECTED_UPDATE_STATE_BYTES {
        return Err(WireError::Truncated);
    }
    let chunk_len = usize::from(u16::from_le_bytes([bytes[0], bytes[1]]));
    if chunk_len < INFECTED_UPDATE_STATE_BITSTREAM_BYTES || bytes.len() < 2 + chunk_len {
        return Err(WireError::Truncated);
    }
    let mut r = MsbBitReader::new(&bytes[2..2 + chunk_len]);
    let state = read_infected_update_state_from_reader(&mut r)?;
    let (position, quat_opt) = read_anim_transform_tail(&mut r)?;
    let yaw_radians = quat_opt.map(yaw_from_quat);
    Ok((state, position, yaw_radians))
}

/// Decode `UpdateNetworkInputActionsMsg::latest_move` (`DayZServer_x64.exe!0x1408EA800`
/// `MoveBuffer::WriteLatestMove`):
/// Retail 1.30 prepends a 9-byte header before Move 0 (`[8B NetworkId LE][1B move_count]`),
/// followed by Move 0 in one of two formats:
/// - **On-foot `DayZPlayerMove` (`0x140A392C0` -> `PawnMove` `0x1409B0640`):** byte-aligned
///   `[4B timestamp LE][12B pos[0..3] LE]` per move (`9 + 16 * move_count` bytes, `25` bytes for 1 move).
/// - **Bit-packed `TransportMove`:** `[1b flag][32b ts][1b has_base_pos][96b base_pos][46b delta][29b quat]`.
/// Falls back to headerless payloads (`5..=26+` bytes) for backward compatibility with synthetic tests.
pub fn decode_latest_move_pose(bytes: &[u8]) -> Result<Option<([f32; 3], Option<f32>)>, WireError> {
    if matches!(bytes.len(), 0..=5 | 17 | 22 | 26) {
        return decode_latest_move_body(bytes);
    }
    if bytes.len() < 9 || !(1..=64).contains(&bytes[8]) {
        return Ok(None);
    }
    if bytes.len() == 9 + 16 * usize::from(bytes[8]) {
        let batch = moves::MoveBatch::decode_player(bytes)?;
        let moves::MoveRecords::Player(player) = batch.records else { unreachable!() };
        let pos = player.iter().reduce(|prev, next| {
            if next.timestamp.wrapping_sub(prev.timestamp) as i32 > 0 { next } else { prev }
        }).expect("nonempty batch").position;
        return Ok(moves::valid_position(pos).then_some((pos, None)));
    }
    // This convenience API also accepts a single Move 0 with a history
    // count or script tail. Use MoveBatch to require an exact record count.
    decode_latest_move_body(&bytes[9..])
}

fn decode_latest_move_body(bytes: &[u8]) -> Result<Option<([f32; 3], Option<f32>)>, WireError> {
    if bytes.len() < 5 {
        return Ok(None);
    }
    // Older synthetic captures can contain only the base, without deltas.
    let (position, yaw) = if bytes.len() == 17 {
        let mut r = MsbBitReader::new(bytes);
        r.read_bits_msb(1)?;
        r.read_bits_msb(32)?;
        if r.read_bits_msb(1)? == 0 {
            return Ok(None);
        }
        let base = [
            r.read_f32_le_bytes_msb()?,
            r.read_f32_le_bytes_msb()?,
            r.read_f32_le_bytes_msb()?,
        ];
        if !base.iter().all(|v| v.is_finite()) {
            return Err(WireError::NonFiniteFloat);
        }
        (base, None)
    } else {
        let record = moves::TransportMove::decode(&bytes[..bytes.len().min(26)])?;
        let Some(position) = record.position() else { return Ok(None) };
        (position, record.yaw())
    };
    Ok(moves::valid_position(position).then_some((position, yaw)))
}

/// Decode `UpdateNetworkInputActionsMsg::latest_move` world position (`DayZ_x64.exe!0x1407AD4F0`).
pub fn decode_latest_move_pos(bytes: &[u8]) -> Result<Option<[f32; 3]>, WireError> {
    Ok(decode_latest_move_pose(bytes)?.map(|(pos, _)| pos))
}

/// Encode retail 1.30 `latest_move` payload (`base_pos` + 46-bit quantized delta + optional 29-bit quaternion yaw)
/// matching [`decode_latest_move_pose`] (`22` bytes without yaw, `26` bytes with yaw).
pub fn encode_latest_move_pose(
    base_pos: [f32; 3],
    actual_pos: [f32; 3],
    yaw_radians: Option<f32>,
) -> Vec<u8> {
    let cap = if yaw_radians.is_some_and(f32::is_finite) {
        26
    } else {
        22
    };
    let mut w = MsbBitWriter::with_capacity_bytes(cap);
    w.write_bits_msb(0, 1);
    for _ in 0..4 {
        w.write_bits_msb(0, 8);
    }
    w.write_bits_msb(1, 1);
    w.write_f32_le_bytes_msb(base_pos[0]);
    w.write_f32_le_bytes_msb(base_pos[1]);
    w.write_f32_le_bytes_msb(base_pos[2]);

    let dx_q = (((actual_pos[0] - base_pos[0]) + 50.0) * 650.0)
        .round()
        .clamp(0.0, 65_535.0) as u32;
    let dy_q = (((actual_pos[1] - base_pos[1]) + 10.0) * 650.0)
        .round()
        .clamp(0.0, 16_383.0) as u32;
    let dz_q = (((actual_pos[2] - base_pos[2]) + 50.0) * 650.0)
        .round()
        .clamp(0.0, 65_535.0) as u32;
    w.write_bits_msb(dx_q, 16);
    w.write_bits_msb(dy_q, 14);
    w.write_bits_msb(dz_q, 16);

    if let Some(yaw) = yaw_radians.filter(|y| y.is_finite()) {
        w.write_bits_msb(moves::pack_yaw(yaw), 29);
    }

    w.finish()
}

/// Encode a retail 1.30 `UpdateNetworkInputActionsMsg::latest_move` payload with the 9-byte
/// `[network_id: u64 LE][move_count: u8]` header preceding Move 0 (`31` bytes without yaw, `35` bytes with yaw).
pub fn encode_retail_latest_move_pose(
    network_id: u64,
    move_count: u8,
    base_pos: [f32; 3],
    actual_pos: [f32; 3],
    yaw_radians: Option<f32>,
) -> Vec<u8> {
    let body = encode_latest_move_pose(base_pos, actual_pos, yaw_radians);
    let mut out = Vec::with_capacity(9 + body.len());
    out.extend_from_slice(&network_id.to_le_bytes());
    out.push(move_count.max(1));
    out.extend_from_slice(&body);
    out
}

/// Encode a retail 1.30 on-foot `DayZPlayerMove` `latest_move` payload (`25` bytes for 1 move):
/// `[network_id: u64 LE][move_count: u8][timestamp: u32 LE][pos[0..3]: f32 LE]`.
pub fn encode_retail_dayz_player_latest_move(
    network_id: u64,
    move_count: u8,
    timestamp: u32,
    pos: [f32; 3],
) -> Vec<u8> {
    let mut out = Vec::with_capacity(25);
    out.extend_from_slice(&network_id.to_le_bytes());
    out.push(move_count.max(1));
    out.extend_from_slice(&timestamp.to_le_bytes());
    for c in pos {
        out.extend_from_slice(&c.to_le_bytes());
    }
    out
}

/// Encode `latest_move` position payload matching [`decode_latest_move_pos`]
/// (`1-bit flag` + `32-bit timestamp` + `has_pos` bit + `base_pos` + neutral 46-bit delta = `22` bytes when `Some`).
pub fn encode_latest_move_pos(pos: Option<[f32; 3]>) -> Vec<u8> {
    match pos {
        Some(p) if p.iter().all(|c| c.is_finite()) => encode_latest_move_pose(p, p, None),
        _ => {
            let mut w = MsbBitWriter::with_capacity_bytes(5);
            w.write_bits_msb(0, 1);
            for _ in 0..4 {
                w.write_bits_msb(0, 8);
            }
            w.write_bits_msb(0, 1);
            w.finish()
        }
    }
}

/// Net-sync variable layout for `EntityAI::scriptSynchronization` (`DayZ_x64.exe!0x1408CB4E0` +
/// `scripts.pbo` `EntityAI.c` / `ItemBase.c` / `Edible_Base.c` / `Bottle_Base.c`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ItemNetSyncLayout {
    /// Fruit / FoodStages (`Apple`, `Pear`, `Plum`, meats, veggies, mushrooms): `22` bits, `m_VarQuantity` at bit `18`.
    EdibleFoodStage,
    /// Opened cans & sodas (`*_Opened`, `SodaCan_*`): `18` bits, `m_VarQuantity` at bit `15`.
    EdibleNoFoodStage,
    /// `Bottle_Base` (`WaterBottle`, `Canteen`, `Pot`): `22` bits, `m_VarQuantity` at bit `19`.
    BottleBase,
    /// Non-temperature `Inventory_Base` (`BandageDressing`, `Rag`): `16` bits, `m_VarQuantity` at bit `13`.
    InventoryBase,
}

impl ItemNetSyncLayout {
    #[inline]
    pub const fn total_vars_and_qty_bit(self) -> (usize, usize) {
        match self {
            Self::EdibleFoodStage => (
                EDIBLE_FOOD_STAGE_NET_SYNC_VAR_COUNT,
                EDIBLE_FOOD_STAGE_VAR_QUANTITY_BIT,
            ),
            Self::EdibleNoFoodStage => (
                EDIBLE_NO_FOOD_STAGE_NET_SYNC_VAR_COUNT,
                EDIBLE_NO_FOOD_STAGE_VAR_QUANTITY_BIT,
            ),
            Self::BottleBase => (BOTTLE_BASE_NET_SYNC_VAR_COUNT, BOTTLE_BASE_VAR_QUANTITY_BIT),
            Self::InventoryBase => (ITEM_BASE_NET_SYNC_VAR_COUNT, ITEM_BASE_VAR_QUANTITY_BIT),
        }
    }
}

/// Total registered net-sync variables for `Edible_Base` with `FoodStages` (`Apple`, `Pear`, etc.).
pub const EDIBLE_FOOD_STAGE_NET_SYNC_VAR_COUNT: usize = 22;
/// 0-indexed MSB-first dirty-mask bit for `Edible_Base::m_VarQuantity` with `FoodStages`.
pub const EDIBLE_FOOD_STAGE_VAR_QUANTITY_BIT: usize = 18;
/// Total registered net-sync variables for `Edible_Base` without `FoodStages` (opened cans / sodas).
pub const EDIBLE_NO_FOOD_STAGE_NET_SYNC_VAR_COUNT: usize = 18;
/// 0-indexed MSB-first dirty-mask bit for `Edible_Base::m_VarQuantity` without `FoodStages`.
pub const EDIBLE_NO_FOOD_STAGE_VAR_QUANTITY_BIT: usize = 15;
/// Total registered net-sync variables for `Bottle_Base` (`WaterBottle`, `Canteen`, `Pot`).
pub const BOTTLE_BASE_NET_SYNC_VAR_COUNT: usize = 22;
/// 0-indexed MSB-first dirty-mask bit for `Bottle_Base::m_VarQuantity`.
pub const BOTTLE_BASE_VAR_QUANTITY_BIT: usize = 19;
/// Total registered net-sync variables for non-temperature `Inventory_Base` (`BandageDressing`, `Rag`).
pub const ITEM_BASE_NET_SYNC_VAR_COUNT: usize = 16;
/// 0-indexed MSB-first dirty-mask bit for `Inventory_Base::m_VarQuantity`.
pub const ITEM_BASE_VAR_QUANTITY_BIT: usize = 13;

#[inline]
fn var_quantity_quant_params(min: f32, max: f32) -> (i64, u64, usize) {
    let scale = 10.0f32;
    let safe_min = if min.is_finite() { min } else { 0.0 };
    let safe_max = if max.is_finite() && max >= safe_min {
        max
    } else {
        safe_min
    };
    let q_min = (safe_min * scale).trunc() as i64;
    let q_max = (safe_max * scale).trunc() as i64;
    let span = (q_max - q_min).max(0) as u64;
    let bit_width = if span == 0 {
        0
    } else {
        (64 - span.leading_zeros()) as usize
    };
    (q_min, span, bit_width)
}

#[inline]
fn quantize_var_quantity(quantity: f32, min: f32, max: f32) -> (u32, usize) {
    let safe_min = if min.is_finite() { min } else { 0.0 };
    let safe_max = if max.is_finite() && max >= safe_min {
        max
    } else {
        safe_min
    };
    let safe_val = if quantity.is_finite() {
        quantity.clamp(safe_min, safe_max)
    } else {
        safe_min
    };
    let (q_min, span, bit_width) = var_quantity_quant_params(safe_min, safe_max);
    let q_val = (safe_val * 10.0f32).trunc() as i64;
    let delta = (q_val - q_min).clamp(0, span as i64) as u32;
    (delta, bit_width)
}

/// Zero-allocation stack encoder for `EntityAI::scriptSynchronization` updating `m_VarQuantity`.
#[inline]
pub fn encode_var_quantity_script_sync_for_layout_stack(
    quantity: f32,
    min: f32,
    max: f32,
    layout: ItemNetSyncLayout,
) -> ([u8; 8], usize) {
    let (total_vars, qty_bit) = layout.total_vars_and_qty_bit();
    let (delta, bit_width) = quantize_var_quantity(quantity, min, max);
    let total_bits = total_vars + bit_width;
    let byte_len = total_bits.div_ceil(8);
    // total_vars <= 22 and delta is u32 (bit_width <= 32), so total_bits <= 54 <= 64.
    let mut packed = 1u64 << (63 - qty_bit);
    if bit_width > 0 {
        let mask = if bit_width >= 32 {
            u64::from(u32::MAX)
        } else {
            (1u64 << bit_width) - 1
        };
        packed |= (u64::from(delta) & mask) << (64 - total_bits);
    }
    (packed.to_be_bytes(), byte_len)
}

/// Encode `EntityAI::scriptSynchronization` (`AutoArray<u8>` bytes) updating `m_VarQuantity`
/// (`precision = 1`, `scale = 10.0`) for an explicit [`ItemNetSyncLayout`].
pub fn encode_var_quantity_script_sync_for_layout(
    quantity: f32,
    min: f32,
    max: f32,
    layout: ItemNetSyncLayout,
) -> Vec<u8> {
    let (buf, len) = encode_var_quantity_script_sync_for_layout_stack(quantity, min, max, layout);
    buf[..len].to_vec()
}

/// Encode `EntityAI::scriptSynchronization` (`AutoArray<u8>` bytes) updating `m_VarQuantity`
/// (`precision = 1`, `scale = 10.0`) matching `DayZ_x64.exe!0x1408CB4E0`:
/// - `has_food_stage == true` (`Apple`, `Pear`, `Plum`, meats): `22`-bit mask with `m_VarQuantity` at bit `18`.
/// - `has_food_stage == false` (opened cans / sodas): `18`-bit mask with `m_VarQuantity` at bit `15`.
pub fn encode_var_quantity_script_sync(
    quantity: f32,
    min: f32,
    max: f32,
    has_food_stage: bool,
) -> Vec<u8> {
    let layout = if has_food_stage {
        ItemNetSyncLayout::EdibleFoodStage
    } else {
        ItemNetSyncLayout::EdibleNoFoodStage
    };
    encode_var_quantity_script_sync_for_layout(quantity, min, max, layout)
}

/// Decode `m_VarQuantity` from a `scriptSynchronization` payload for an explicit [`ItemNetSyncLayout`].
pub fn decode_var_quantity_script_sync_for_layout(
    bytes: &[u8],
    min: f32,
    max: f32,
    layout: ItemNetSyncLayout,
) -> Result<Option<f32>, WireError> {
    let (total_vars, qty_bit) = layout.total_vars_and_qty_bit();
    let mut r = MsbBitReader::new(bytes);
    let mut qty_dirty = false;
    for bit_idx in 0..total_vars {
        let bit = r.read_bits_msb(1)?;
        if bit != 0 {
            if bit_idx == qty_bit {
                qty_dirty = true;
            } else {
                return Err(WireError::UnsupportedFormat(bit_idx as u8));
            }
        }
    }
    if !qty_dirty {
        return Ok(None);
    }
    let (q_min, _span, bit_width) = var_quantity_quant_params(min, max);
    let delta = if bit_width > 0 {
        i64::from(r.read_bits_msb(bit_width)?)
    } else {
        0
    };
    Ok(Some(((q_min + delta) as f32) / 10.0))
}

/// Decode `m_VarQuantity` from a `scriptSynchronization` payload produced by [`encode_var_quantity_script_sync`].
pub fn decode_var_quantity_script_sync(
    bytes: &[u8],
    min: f32,
    max: f32,
    has_food_stage: bool,
) -> Result<Option<f32>, WireError> {
    let layout = if has_food_stage {
        ItemNetSyncLayout::EdibleFoodStage
    } else {
        ItemNetSyncLayout::EdibleNoFoodStage
    };
    decode_var_quantity_script_sync_for_layout(bytes, min, max, layout)
}

/// Total registered NetSync variables for `FireplaceBase (Fireplace)` (`CanHaveTemperature = true`, `HasQuantity = true [0..100]`).
pub const FIREPLACE_NET_SYNC_VAR_COUNT: usize = 25;
/// Total registered NetSync variables for `BaseBuildingBase` (`Watchtower`, etc.).
pub const BASE_BUILDING_NET_SYNC_VAR_COUNT: usize = 24;
/// Total registered NetSync variables for `Fence` (`BaseBuildingBase` + `m_IsOpened` + `m_GateState`).
pub const FENCE_NET_SYNC_VAR_COUNT: usize = 26;
/// Total registered NetSync variables for `CarScript` (`EntityAI(2)` + `Transport(1)` + `CarScript(6)`).
pub const CAR_SCRIPT_NET_SYNC_VAR_COUNT: usize = 9;
/// Total registered NetSync variables for `BoatScript` (`EntityAI(2)` + `Transport(1)` + `BoatScript(4)`).
pub const BOAT_SCRIPT_NET_SYNC_VAR_COUNT: usize = 7;
/// Total registered NetSync variables for `Roadflare` (`EnergyManager=true`, `HasQuantity=true`, `m_BurningState`).
pub const ROADFLARE_NET_SYNC_VAR_COUNT: usize = 23;
/// Total registered NetSync variables for `Chemlight_ColorBase` (`EnergyManager=true`, `HasQuantity=true`, `m_Efficiency0To10`).
pub const CHEMLIGHT_NET_SYNC_VAR_COUNT: usize = 23;
/// Total registered NetSync variables for `Heatpack` (`EnergyManager=true`, `CanHaveTemperature=true`, `HasQuantity=false`).
pub const HEATPACK_NET_SYNC_VAR_COUNT: usize = 23;
/// Total registered NetSync variables for `Barrel_ColorBase` (`Container_Base` + `m_IsTakeable` bit `4`, `m_Openable.m_IsOpened` bit `6`).
pub const BARREL_NET_SYNC_VAR_COUNT: usize = 22;
/// Total registered NetSync variables for `BarrelHoles_ColorBase` (`FireplaceBase` + `m_IsTakeable` bit `4`, `m_Openable.m_IsOpened` bit `12`).
pub const BARREL_HOLES_NET_SYNC_VAR_COUNT: usize = 29;
/// Total registered NetSync variables for no-quantity `EnergyManager` items (`Flashlight`, `PersonalRadio`, `Headtorch`).
pub const ENERGY_ITEM_NO_QTY_NET_SYNC_VAR_COUNT: usize = 21;

/// Total registered NetSync variables for `ZombieBase` (`CanHaveTemperature = true [-100..1000]`):
/// - Bools (`0..=2`): `0 = m_RefresherViable`, `1 = m_IsFrozen`, `2 = m_IsCrawling`
/// - Ints (`3..=5`): `3 = m_ViewIndex (0..99, 7b)`, `4 = m_MindState (-1..5, 3b)`, `5 = m_OrientationSynced (0..359, 9b)`
/// - Floats (`6..=7`): `6 = m_VarTemperature (-100..1000, 14b)`, `7 = m_MovementSpeed (-1..3, 6b)`
/// Total `RegisterNetSyncVariable*` count on retail DayZ `1.30` `PlayerBase`
/// (`EntityAI` 10 + `DayZPlayerImplement` 1 + `PlayerBase` 26 = 37: 12 Bools, 22 Ints, 3 Floats).
/// In `[Bools | Ints | Floats]` wire order, `m_BleedingBits` is at slot `20` (`12 + 8`).
pub const PLAYER_NET_SYNC_VAR_COUNT: usize = 37;
pub const PLAYER_BLEEDING_BITS_SYNC_SLOT: usize = 20;

/// Encode `PlayerBase::m_BleedingBits` into `EntityAI::scriptSynchronization` (`AutoArray<u8>` bytes).
pub fn encode_player_bleeding_bits_script_sync(bleeding_bits: i32) -> Vec<u8> {
    let mut w = MsbBitWriter::with_capacity_bytes(10);
    for bit_idx in 0..PLAYER_NET_SYNC_VAR_COUNT {
        w.write_bits_msb(u32::from(bit_idx == PLAYER_BLEEDING_BITS_SYNC_SLOT), 1);
    }
    w.write_bits_msb(bleeding_bits as u32, 32);
    w.finish()
}

/// Decode `PlayerBase::m_BleedingBits` from a `scriptSynchronization` payload when only bit `20` is set.
pub fn decode_player_bleeding_bits_script_sync(bytes: &[u8]) -> Result<Option<i32>, WireError> {
    let mut r = MsbBitReader::new(bytes);
    let mut dirty = [false; PLAYER_NET_SYNC_VAR_COUNT];
    for slot in &mut dirty {
        *slot = r.read_bits_msb(1)? != 0;
    }
    if !dirty[PLAYER_BLEEDING_BITS_SYNC_SLOT] {
        return Ok(None);
    }
    for (idx, &flag) in dirty.iter().enumerate() {
        if flag && idx != PLAYER_BLEEDING_BITS_SYNC_SLOT {
            return Err(WireError::InvalidPresenceMask);
        }
    }
    Ok(Some(r.read_bits_msb(32)? as i32))
}

pub const ZOMBIE_NET_SYNC_VAR_COUNT: usize = 8;
pub const ZOMBIE_MIND_STATE_DEAD: i32 = -1;
pub const ZOMBIE_MIND_STATE_CALM: i32 = 0;
pub const ZOMBIE_MIND_STATE_DISTURBED: i32 = 1;
pub const ZOMBIE_MIND_STATE_ALERTED: i32 = 2;
pub const ZOMBIE_MIND_STATE_CHASE: i32 = 3;
pub const ZOMBIE_MIND_STATE_FIGHT: i32 = 4;

/// Encode `ZombieBase::scriptSynchronization` (`[Bools | Ints | Floats]` per `DayZ_x64.exe!0x1408CB4E0..0x1408CC040`),
/// optionally including bit 7 (`m_MovementSpeed`, Float `-1..3`, precision `1`, `6` bits per `ZombieBase.c:56`).
pub fn encode_zombie_script_sync_with_speed(
    mind_state: i32,
    orientation_deg: Option<i32>,
    is_crawling: Option<bool>,
    movement_speed: Option<f32>,
) -> Vec<u8> {
    let mut w = MsbBitWriter::with_capacity_bytes(4);
    for bit_idx in 0..ZOMBIE_NET_SYNC_VAR_COUNT {
        let dirty = (bit_idx == 2 && is_crawling.is_some())
            || bit_idx == 4
            || (bit_idx == 5 && orientation_deg.is_some())
            || (bit_idx == 7 && movement_speed.is_some());
        w.write_bits_msb(u32::from(dirty), 1);
    }
    if let Some(crawling) = is_crawling {
        w.write_bits_msb(u32::from(crawling), 1);
    }
    w.write_bits_msb((mind_state.clamp(-1, 5) + 1) as u32, 3);
    if let Some(deg) = orientation_deg {
        w.write_bits_msb(deg.rem_euclid(360).min(359) as u32, 9);
    }
    if let Some(speed) = movement_speed {
        let (delta, bit_width) = quantize_var_quantity(speed, -1.0, 3.0);
        w.write_bits_msb(delta, bit_width);
    }
    w.finish()
}

/// Encode `ZombieBase::scriptSynchronization` (`[Bools | Ints | Floats]` per `DayZ_x64.exe!0x1408CB4E0..0x1408CC040`).
pub fn encode_zombie_script_sync(
    mind_state: i32,
    orientation_deg: Option<i32>,
    is_crawling: Option<bool>,
) -> Vec<u8> {
    encode_zombie_script_sync_with_speed(mind_state, orientation_deg, is_crawling, None)
}

/// Decode `ZombieBase::scriptSynchronization` into `(m_IsCrawling, m_MindState, m_OrientationSynced, m_MovementSpeed)`.
pub fn decode_zombie_script_sync_with_speed(
    bytes: &[u8],
) -> Result<(Option<bool>, Option<i32>, Option<i32>, Option<f32>), WireError> {
    let mut r = MsbBitReader::new(bytes);
    let mut dirty = [false; ZOMBIE_NET_SYNC_VAR_COUNT];
    for slot in &mut dirty {
        *slot = r.read_bits_msb(1)? != 0;
    }
    if dirty[0] {
        let _refresher_viable = r.read_bits_msb(1)?;
    }
    if dirty[1] {
        let _is_frozen = r.read_bits_msb(1)?;
    }
    let is_crawling = if dirty[2] {
        Some(r.read_bits_msb(1)? != 0)
    } else {
        None
    };
    if dirty[3] {
        let _view_idx = r.read_bits_msb(7)?;
    }
    let mind_state = if dirty[4] {
        Some(r.read_bits_msb(3)? as i32 - 1)
    } else {
        None
    };
    let orientation_deg = if dirty[5] {
        Some(r.read_bits_msb(9)? as i32)
    } else {
        None
    };
    if dirty[6] {
        let _var_temperature = r.read_bits_msb(14)?;
    }
    let movement_speed = if dirty[7] {
        let (q_min, _, bit_width) = var_quantity_quant_params(-1.0, 3.0);
        let delta = r.read_bits_msb(bit_width)? as i64;
        Some(((q_min + delta) as f32) / 10.0)
    } else {
        None
    };
    Ok((is_crawling, mind_state, orientation_deg, movement_speed))
}

/// Decode `ZombieBase::scriptSynchronization` into `(m_IsCrawling, m_MindState, m_OrientationSynced)`.
pub fn decode_zombie_script_sync(
    bytes: &[u8],
) -> Result<(Option<bool>, Option<i32>, Option<i32>), WireError> {
    let (is_crawling, mind_state, orientation_deg, _) =
        decode_zombie_script_sync_with_speed(bytes)?;
    Ok((is_crawling, mind_state, orientation_deg))
}

/// Stack-allocated counterpart to [`encode_car_script_sync`] packing the exact 20-bit MSB layout
/// (`9b` dirty mask `0b0_1111_0111` + `4b` bools + `2b` horn + `3b` engine sound + `2b` car horn)
/// in 3 bytes with zero loops or `MsbBitWriter` overhead.
#[inline]
pub fn encode_car_script_sync_array(
    horn_mode: i32,
    engine_sound_state: i32,
    car_horn_state: i32,
    brakes_pressed: bool,
    crash_light: bool,
    crash_heavy: bool,
    engine_zone_hit: bool,
) -> [u8; 3] {
    let hm = horn_mode.clamp(0, 3) as u8;
    let ess = engine_sound_state.clamp(0, 7) as u8;
    let chs = car_horn_state.clamp(0, 2) as u8;
    // Dirty mask bits 0..9 = [0, 1, 1, 1, 1, 0, 1, 1, 1] -> byte0 = 0b0111_1011 (0x7B), byte1 bit7 = 1.
    let b0: u8 = 0x7B;
    let b1: u8 = 0x80
        | (u8::from(engine_zone_hit) << 6)
        | (u8::from(brakes_pressed) << 5)
        | (u8::from(crash_light) << 4)
        | (u8::from(crash_heavy) << 3)
        | (hm << 1)
        | (ess >> 2);
    let b2: u8 = ((ess & 0x03) << 6) | (chs << 4);
    [b0, b1, b2]
}

/// Encode `CarScript::scriptSynchronization` (`[Bools | Ints | Floats]` per `0x1408CB4E0..0x1408CC040`):
/// - Bools (`1..=4`): `m_EngineZoneReceivedHit`, `m_BrakesArePressed`, `m_PlayCrashSoundLight`, `m_PlayCrashSoundHeavy`.
/// - Ints (`6..=8`): `m_HornComponent.m_Mode` (`0..=3`, 2b), `m_CarEngineSoundState` (`0..=7`, 3b), `m_CarHornState` (`0..=2`, 2b).
#[inline]
pub fn encode_car_script_sync(
    horn_mode: i32,
    engine_sound_state: i32,
    car_horn_state: i32,
    brakes_pressed: bool,
    crash_light: bool,
    crash_heavy: bool,
    engine_zone_hit: bool,
) -> Vec<u8> {
    encode_car_script_sync_array(
        horn_mode,
        engine_sound_state,
        car_horn_state,
        brakes_pressed,
        crash_light,
        crash_heavy,
        engine_zone_hit,
    )
    .to_vec()
}

/// Stack-allocated counterpart to [`encode_boat_script_sync`] packing the exact 12-bit MSB layout
/// (`7b` dirty mask `0b0111_110` + `5b` bools) in 2 bytes with zero loops or `MsbBitWriter` overhead.
#[inline]
pub fn encode_boat_script_sync_array(
    stop_no_fuel: bool,
    push_boat: bool,
    impact_light: bool,
    impact_heavy: bool,
    engine_zone_hit: bool,
) -> [u8; 2] {
    // Dirty mask bits 0..7 = [0, 1, 1, 1, 1, 1, 0] -> byte0 bits 7..=1 = 0x7C.
    let b0: u8 = 0x7C | u8::from(engine_zone_hit);
    let b1: u8 = (u8::from(stop_no_fuel) << 7)
        | (u8::from(push_boat) << 6)
        | (u8::from(impact_light) << 5)
        | (u8::from(impact_heavy) << 4);
    [b0, b1]
}

/// Encode `BoatScript::scriptSynchronization` (`[Bools | Ints | Floats]` per `0x1408CB4E0..0x1408CC040`):
/// - Bools (`1..=5`): `m_EngineZoneReceivedHit`, `m_PlaySoundEngineStopNoFuel`, `m_PlaySoundPushBoat`,
///   `m_PlaySoundImpactLight`, `m_PlaySoundImpactHeavy`.
#[inline]
pub fn encode_boat_script_sync(
    stop_no_fuel: bool,
    push_boat: bool,
    impact_light: bool,
    impact_heavy: bool,
    engine_zone_hit: bool,
) -> Vec<u8> {
    encode_boat_script_sync_array(
        stop_no_fuel,
        push_boat,
        impact_light,
        impact_heavy,
        engine_zone_hit,
    )
    .to_vec()
}

/// Encode `FireplaceBase::scriptSynchronization` updating the 6 fireplace bools (`bits 6..=11`)
/// followed by `m_FireState` (`bit 20`) per retail `[Bools | Ints | Floats]` layout (`25` vars).
pub fn encode_fireplace_script_sync(
    fire_state: i32,
    is_burning: bool,
    has_ashes: bool,
    is_oven: bool,
    has_stone_circle: bool,
    roof_above: bool,
    no_ignite: bool,
) -> Vec<u8> {
    let mut w = MsbBitWriter::with_capacity_bytes(5);
    for bit_idx in 0..FIREPLACE_NET_SYNC_VAR_COUNT {
        let dirty = (6..=11).contains(&bit_idx) || bit_idx == 20;
        w.write_bits_msb(u32::from(dirty), 1);
    }
    for b in [
        is_burning,
        has_ashes,
        is_oven,
        has_stone_circle,
        roof_above,
        no_ignite,
    ] {
        w.write_bits_msb(u32::from(b), 1);
    }
    // `m_FireState` is `RegisterNetSyncVariableInt("m_FireState", 1, 9)` -> span 8 -> 4 MSB bits.
    let q_state = (fire_state.clamp(1, 9) - 1) as u32;
    w.write_bits_msb(q_state, 4);
    w.finish()
}

/// Encode `BaseBuildingBase::scriptSynchronization` (`m_HasBase` at bit `5`, then little-endian
/// `m_SyncParts01..03`, `m_InteractedPartId`, `m_PerformedActionId` at bits `17..=21`) in `[Bools | Ints | Floats]`.
pub fn encode_base_building_script_sync(
    sync_parts_01: i32,
    sync_parts_02: i32,
    sync_parts_03: i32,
    interacted_part_id: i32,
    performed_action_id: i32,
    has_base: bool,
) -> Vec<u8> {
    let mut w = MsbBitWriter::with_capacity_bytes(24);
    for bit_idx in 0..BASE_BUILDING_NET_SYNC_VAR_COUNT {
        let dirty = bit_idx == 5 || (17..=21).contains(&bit_idx);
        w.write_bits_msb(u32::from(dirty), 1);
    }
    w.write_bits_msb(u32::from(has_base), 1);
    for v in [
        sync_parts_01,
        sync_parts_02,
        sync_parts_03,
        interacted_part_id,
        performed_action_id,
    ] {
        w.write_i32_le_bytes_msb(v);
    }
    w.finish()
}

/// Encode `Fence::scriptSynchronization` (`m_HasBase` bit `5`, `m_IsOpened` bit `6`, then little-endian
/// `m_SyncParts01..03`, `m_InteractedPartId`, `m_PerformedActionId`, `m_GateState` at bits `18..=23`)
/// in `[Bools | Ints | Floats]`.
pub fn encode_fence_script_sync(
    sync_parts_01: i32,
    sync_parts_02: i32,
    sync_parts_03: i32,
    interacted_part_id: i32,
    performed_action_id: i32,
    gate_state: i32,
    has_base: bool,
    is_opened: bool,
) -> Vec<u8> {
    let mut w = MsbBitWriter::with_capacity_bytes(28);
    for bit_idx in 0..FENCE_NET_SYNC_VAR_COUNT {
        let dirty = (5..=6).contains(&bit_idx) || (18..=23).contains(&bit_idx);
        w.write_bits_msb(u32::from(dirty), 1);
    }
    w.write_bits_msb(u32::from(has_base), 1);
    w.write_bits_msb(u32::from(is_opened), 1);
    for v in [
        sync_parts_01,
        sync_parts_02,
        sync_parts_03,
        interacted_part_id,
        performed_action_id,
        gate_state,
    ] {
        w.write_i32_le_bytes_msb(v);
    }
    w.finish()
}

fn encode_openable_container_sync(
    var_count: usize,
    takeable_bit: usize,
    opened_bit: usize,
    is_opened: bool,
    is_takeable: bool,
) -> Vec<u8> {
    let mut w = MsbBitWriter::with_capacity_bytes(6);
    for bit_idx in 0..var_count {
        let dirty = bit_idx == takeable_bit || bit_idx == opened_bit;
        w.write_bits_msb(u32::from(dirty), 1);
    }
    w.write_bits_msb(u32::from(is_takeable), 1);
    w.write_bits_msb(u32::from(is_opened), 1);
    w.finish()
}

/// Encode `Barrel_ColorBase` `[Bools]` (`m_IsTakeable` bit `4`, `m_Openable.m_IsOpened` bit `6` of `22`).
pub fn encode_barrel_script_sync(is_opened: bool, is_takeable: bool) -> Vec<u8> {
    encode_openable_container_sync(BARREL_NET_SYNC_VAR_COUNT, 4, 6, is_opened, is_takeable)
}

/// Encode `BarrelHoles_ColorBase` `[Bools]` (`m_IsTakeable` bit `4`, `m_Openable.m_IsOpened` bit `12` of `29`).
pub fn encode_barrel_holes_script_sync(is_opened: bool, is_takeable: bool) -> Vec<u8> {
    encode_openable_container_sync(
        BARREL_HOLES_NET_SYNC_VAR_COUNT,
        4,
        12,
        is_opened,
        is_takeable,
    )
}
/// `m_EM.m_CanWork` (1), 1 int state (18), `m_EM.m_Energy` (19), and `m_VarQuantity` (20).
fn encode_quantized_energy_item_sync(
    total_vars: usize,
    int_val: i32,
    switched_on: bool,
    can_work: bool,
    energy: f32,
    quantity: f32,
    qty_max: f32,
) -> Vec<u8> {
    let (qty_delta, qty_bits) = quantize_var_quantity(quantity, 0.0, qty_max);
    let mut w = MsbBitWriter::with_capacity_bytes((total_vars + 2 + 32 + 32 + qty_bits).div_ceil(8));
    for bit_idx in 0..total_vars {
        let dirty = matches!(bit_idx, 0 | 1 | 18 | 19 | 20);
        w.write_bits_msb(u32::from(dirty), 1);
    }
    w.write_bits_msb(u32::from(switched_on), 1);
    w.write_bits_msb(u32::from(can_work), 1);
    w.write_i32_le_bytes_msb(int_val);
    w.write_f32_le_bytes_msb(energy.max(0.0));
    if qty_bits > 0 {
        w.write_bits_msb(qty_delta, qty_bits);
    }
    w.finish()
}

/// Encode `Roadflare::scriptSynchronization` (`m_EM.m_IsSwichedOn` bit 0, `m_EM.m_CanWork` bit 1,
/// `m_BurningState` bit 18, `m_EM.m_Energy` bit 19, `m_VarQuantity [0..20]` bit 20).
pub fn encode_roadflare_script_sync(
    burning_state: i32,
    switched_on: bool,
    can_work: bool,
    energy: f32,
    quantity: f32,
) -> Vec<u8> {
    encode_quantized_energy_item_sync(
        ROADFLARE_NET_SYNC_VAR_COUNT,
        burning_state.clamp(0, 4),
        switched_on,
        can_work,
        energy,
        quantity,
        20.0,
    )
}

/// Encode `Chemlight_ColorBase::scriptSynchronization` (`m_EM.m_IsSwichedOn` bit 0, `m_EM.m_CanWork` bit 1,
/// `m_Efficiency0To10` bit 18, `m_EM.m_Energy` bit 19, `m_VarQuantity [0..100]` bit 20).
pub fn encode_chemlight_script_sync(
    efficiency_0_to_10: i32,
    switched_on: bool,
    can_work: bool,
    energy: f32,
    quantity: f32,
) -> Vec<u8> {
    encode_quantized_energy_item_sync(
        CHEMLIGHT_NET_SYNC_VAR_COUNT,
        efficiency_0_to_10.clamp(0, 10),
        switched_on,
        can_work,
        energy,
        quantity,
        100.0,
    )
}

/// Shared `[Bools | Floats]` encoder for `EnergyManager` items without `m_VarQuantity`.
fn encode_simple_energy_sync(
    total_vars: usize,
    energy_bit: usize,
    switched_on: bool,
    can_work: bool,
    energy: f32,
) -> Vec<u8> {
    let mut w = MsbBitWriter::with_capacity_bytes((total_vars + 2 + 32).div_ceil(8));
    for bit_idx in 0..total_vars {
        let dirty = bit_idx == 0 || bit_idx == 1 || bit_idx == energy_bit;
        w.write_bits_msb(u32::from(dirty), 1);
    }
    w.write_bits_msb(u32::from(switched_on), 1);
    w.write_bits_msb(u32::from(can_work), 1);
    w.write_f32_le_bytes_msb(energy.max(0.0));
    w.finish()
}

/// Encode `Heatpack::scriptSynchronization` (`m_EM.m_IsSwichedOn` bit 0, `m_EM.m_CanWork` bit 1, `m_EM.m_Energy` bit 19).
pub fn encode_heatpack_script_sync(switched_on: bool, can_work: bool, energy: f32) -> Vec<u8> {
    encode_simple_energy_sync(HEATPACK_NET_SYNC_VAR_COUNT, 19, switched_on, can_work, energy)
}

/// Encode generic no-quantity `EnergyManager` item (`Flashlight`, `PersonalRadio`, `Headtorch`) `scriptSynchronization`
/// (`m_EM.m_IsSwichedOn` bit 0, `m_EM.m_CanWork` bit 1, `m_EM.m_Energy` bit 18).
pub fn encode_energy_manager_script_sync(
    switched_on: bool,
    can_work: bool,
    energy: f32,
) -> Vec<u8> {
    encode_simple_energy_sync(
        ENERGY_ITEM_NO_QTY_NET_SYNC_VAR_COUNT,
        18,
        switched_on,
        can_work,
        energy,
    )
}

/// Decode `MovementSpeed` / `speed` and `MovementDirection` / `turn` from a `DayZCreature::updateState` buffer.
pub fn decode_creature_update_state(
    agr_kind: CreatureAgrKind,
    bytes: &[u8],
) -> Result<(f32, f32), WireError> {
    match agr_kind {
        CreatureAgrKind::Infected => {
            let decoded = decode_infected_update_state(bytes)?;
            Ok((decoded.movement_speed, decoded.movement_direction_deg))
        }
        _ => {
            let decoded = decode_animal_update_state(agr_kind, bytes)?;
            Ok((decoded.speed, decoded.turn_deg))
        }
    }
}

/// Typed representation of `EntityAI::createLocation` (`wire=21`, MSB-first bitstream).
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum CreateLocation {
    Ground {
        position: [f32; 3],
        quat: [f32; 4],
    },
    Attachment {
        parent_net_id: u64,
        slot_id: i32,
    },
    Cargo {
        parent_net_id: u64,
        cargo_idx: u8,
        row: u8,
        col: u8,
        flip: bool,
    },
    Hands {
        parent_net_id: u64,
    },
    ProxyCargo {
        parent_net_id: u64,
        cargo_idx: u8,
        row: u8,
        col: u8,
        flip: bool,
    },
}

/// Encode `EntityAI::createLocation` (`ATTACHMENT = 2`): `100` bits packed MSB-first into `13` bytes.
#[inline]
pub fn encode_attachment_create_location_array(parent_net_id: u64, slot_id: i32) -> [u8; 13] {
    // bit 0 = 0 (non-ground), bits 1..4 = 0b000 (loc_code 2 - 2 = 0)
    let parent_wire = u64::from_be_bytes(parent_net_id.to_le_bytes());
    let slot_wire = u32::from_be_bytes(slot_id.to_le_bytes());
    let packed: u128 = (u128::from(parent_wire) << 60) | (u128::from(slot_wire) << 28);
    let be = packed.to_be_bytes();
    let mut out = [0u8; 13];
    out.copy_from_slice(&be[..13]);
    out
}

pub fn encode_attachment_create_location(parent_net_id: u64, slot_id: i32) -> Vec<u8> {
    encode_attachment_create_location_array(parent_net_id, slot_id).to_vec()
}

/// Encode `EntityAI::createLocation` (`CARGO = 3`): `86` bits packed MSB-first into `11` bytes.
#[inline]
pub fn encode_cargo_create_location_array(
    parent_net_id: u64,
    cargo_idx: u8,
    row: u8,
    col: u8,
    flip: bool,
) -> [u8; 11] {
    // bit 0 = 0, bits 1..4 = 0b001 (loc_code 3 - 2 = 1)
    let parent_wire = u64::from_be_bytes(parent_net_id.to_le_bytes());
    let packed: u128 = (1u128 << 124)
        | (u128::from(parent_wire) << 60)
        | (u128::from(cargo_idx.min(1)) << 59)
        | (u128::from(row.min(128)) << 51)
        | (u128::from(col.min(128)) << 43)
        | (u128::from(flip) << 42);
    let be = packed.to_be_bytes();
    let mut out = [0u8; 11];
    out.copy_from_slice(&be[..11]);
    out
}

pub fn encode_cargo_create_location(
    parent_net_id: u64,
    cargo_idx: u8,
    row: u8,
    col: u8,
    flip: bool,
) -> Vec<u8> {
    encode_cargo_create_location_array(parent_net_id, cargo_idx, row, col, flip).to_vec()
}

/// Encode `EntityAI::createLocation` (`HANDS = 4`): `68` bits packed MSB-first into `9` bytes.
#[inline]
pub fn encode_hands_create_location_array(parent_net_id: u64) -> [u8; 9] {
    // bit 0 = 0, bits 1..4 = 0b010 (loc_code 4 - 2 = 2)
    let parent_wire = u64::from_be_bytes(parent_net_id.to_le_bytes());
    let packed: u128 = (2u128 << 124) | (u128::from(parent_wire) << 60);
    let be = packed.to_be_bytes();
    let mut out = [0u8; 9];
    out.copy_from_slice(&be[..9]);
    out
}

pub fn encode_hands_create_location(parent_net_id: u64) -> Vec<u8> {
    encode_hands_create_location_array(parent_net_id).to_vec()
}

/// Encode `EntityAI::createLocation` (`PROXYCARGO = 5`): `92` bits packed MSB-first into `12` bytes.
#[inline]
pub fn encode_proxy_cargo_create_location_array(
    parent_net_id: u64,
    cargo_idx: u8,
    row: u8,
    col: u8,
    flip: bool,
) -> [u8; 12] {
    // bit 0 = 0, bits 1..4 = 0b011 (loc_code 5 - 2 = 3)
    let parent_wire = u64::from_be_bytes(parent_net_id.to_le_bytes());
    let packed: u128 = (3u128 << 124)
        | (u128::from(parent_wire) << 60)
        | (u128::from(cargo_idx.min(64)) << 53)
        | (u128::from(row.min(128)) << 45)
        | (u128::from(col.min(128)) << 37)
        | (u128::from(flip) << 36);
    let be = packed.to_be_bytes();
    let mut out = [0u8; 12];
    out.copy_from_slice(&be[..12]);
    out
}

pub fn encode_proxy_cargo_create_location(
    parent_net_id: u64,
    cargo_idx: u8,
    row: u8,
    col: u8,
    flip: bool,
) -> Vec<u8> {
    encode_proxy_cargo_create_location_array(parent_net_id, cargo_idx, row, col, flip).to_vec()
}

/// Zero-allocation stack encoder for any [`CreateLocation`] variant, returning `(bytes, len)`.
#[inline]
pub fn encode_create_location_stack(loc: &CreateLocation) -> ([u8; 16], usize) {
    let mut out = [0u8; 16];
    match *loc {
        CreateLocation::Ground { position, quat } => {
            out = encode_ground_create_location_array(position, quat);
            (out, 16)
        }
        CreateLocation::Attachment {
            parent_net_id,
            slot_id,
        } => {
            let a = encode_attachment_create_location_array(parent_net_id, slot_id);
            out[..13].copy_from_slice(&a);
            (out, 13)
        }
        CreateLocation::Cargo {
            parent_net_id,
            cargo_idx,
            row,
            col,
            flip,
        } => {
            let a = encode_cargo_create_location_array(parent_net_id, cargo_idx, row, col, flip);
            out[..11].copy_from_slice(&a);
            (out, 11)
        }
        CreateLocation::Hands { parent_net_id } => {
            let a = encode_hands_create_location_array(parent_net_id);
            out[..9].copy_from_slice(&a);
            (out, 9)
        }
        CreateLocation::ProxyCargo {
            parent_net_id,
            cargo_idx,
            row,
            col,
            flip,
        } => {
            let a =
                encode_proxy_cargo_create_location_array(parent_net_id, cargo_idx, row, col, flip);
            out[..12].copy_from_slice(&a);
            (out, 12)
        }
    }
}

pub fn encode_create_location(loc: &CreateLocation) -> Vec<u8> {
    let (buf, len) = encode_create_location_stack(loc);
    buf[..len].to_vec()
}

fn read_le_u64_msb(r: &mut MsbBitReader<'_>) -> Result<u64, WireError> {
    let mut raw = [0u8; 8];
    for b in &mut raw {
        *b = r.read_bits_msb(8)? as u8;
    }
    Ok(u64::from_le_bytes(raw))
}

fn read_le_i32_msb(r: &mut MsbBitReader<'_>) -> Result<i32, WireError> {
    let mut raw = [0u8; 4];
    for b in &mut raw {
        *b = r.read_bits_msb(8)? as u8;
    }
    Ok(i32::from_le_bytes(raw))
}

/// Decode any `EntityAI::createLocation` (`GROUND`, `ATTACHMENT`, `CARGO`, `HANDS`, `PROXYCARGO`).
pub fn decode_create_location(bytes: &[u8]) -> Result<CreateLocation, WireError> {
    let mut r = MsbBitReader::new(bytes);
    let is_ground = r.read_bits_msb(1)?;
    if is_ground == 1 {
        let (position, quat) = decode_ground_create_location(bytes)?;
        return Ok(CreateLocation::Ground { position, quat });
    }
    let loc_code = r.read_bits_msb(3)? + 2;
    match loc_code {
        2 => {
            if bytes.len() < 13 {
                return Err(WireError::Truncated);
            }
            let parent_net_id = read_le_u64_msb(&mut r)?;
            let slot_id = read_le_i32_msb(&mut r)?;
            Ok(CreateLocation::Attachment {
                parent_net_id,
                slot_id,
            })
        }
        3 => {
            if bytes.len() < 11 {
                return Err(WireError::Truncated);
            }
            let parent_net_id = read_le_u64_msb(&mut r)?;
            let cargo_idx = r.read_bits_msb(1)? as u8;
            let row = r.read_bits_msb(8)? as u8;
            let col = r.read_bits_msb(8)? as u8;
            let flip = r.read_bits_msb(1)? != 0;
            Ok(CreateLocation::Cargo {
                parent_net_id,
                cargo_idx,
                row,
                col,
                flip,
            })
        }
        4 => {
            if bytes.len() < 9 {
                return Err(WireError::Truncated);
            }
            let parent_net_id = read_le_u64_msb(&mut r)?;
            Ok(CreateLocation::Hands { parent_net_id })
        }
        5 => {
            if bytes.len() < 12 {
                return Err(WireError::Truncated);
            }
            let parent_net_id = read_le_u64_msb(&mut r)?;
            let cargo_idx = r.read_bits_msb(7)? as u8;
            let row = r.read_bits_msb(8)? as u8;
            let col = r.read_bits_msb(8)? as u8;
            let flip = r.read_bits_msb(1)? != 0;
            Ok(CreateLocation::ProxyCargo {
                parent_net_id,
                cargo_idx,
                row,
                col,
                flip,
            })
        }
        other => Err(WireError::UnsupportedFormat(other as u8)),
    }
}

/// DayZ lowercased `hash * 37 + (i8)lc` action hash (`DayZ_x64.exe!0x140AC4690`).
pub const fn hash37_lower(name: &str) -> u32 {
    let bytes = name.as_bytes();
    let mut h: u32 = 0;
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        let lc = if b >= b'A' && b <= b'Z' { b + 0x20 } else { b };
        h = h.wrapping_mul(37).wrapping_add(lc as i8 as i32 as u32);
        i += 1;
    }
    h
}

pub const UA_MOVE_FORWARD: u32 = hash37_lower("UAMoveForward");
pub const UA_MOVE_BACK: u32 = hash37_lower("UAMoveBack");
pub const UA_MOVE_LEFT: u32 = hash37_lower("UAMoveLeft");
pub const UA_MOVE_RIGHT: u32 = hash37_lower("UAMoveRight");
pub const UA_MOVE_UP: u32 = hash37_lower("UAMoveUp");
pub const UA_MOVE_DOWN: u32 = hash37_lower("UAMoveDown");
pub const UA_TOGGLE_TURBO: u32 = hash37_lower("UAToggleTurbo");
pub const UA_TURBO: u32 = hash37_lower("UATurbo");
pub const UA_WALK_RUN_TOGGLE: u32 = hash37_lower("UAWalkRunToggle");
pub const UA_WALK_RUN_TEMP: u32 = hash37_lower("UAWalkRunTemp");
pub const UA_WALK_RUN_FORCED: u32 = hash37_lower("UAWalkRunForced");
pub const UA_AIM_UP: u32 = hash37_lower("UAAimUp");
pub const UA_AIM_DOWN: u32 = hash37_lower("UAAimDown");
pub const UA_AIM_LEFT: u32 = hash37_lower("UAAimLeft");
pub const UA_AIM_RIGHT: u32 = hash37_lower("UAAimRight");
pub const UA_GET_OVER: u32 = hash37_lower("UAGetOver");
pub const UA_STANCE: u32 = hash37_lower("UAStance");
pub const UA_STAND: u32 = hash37_lower("UAStand");
pub const UA_CROUCH: u32 = hash37_lower("UACrouch");
pub const UA_PRONE: u32 = hash37_lower("UAProne");
pub const UA_PERSON_VIEW: u32 = hash37_lower("UAPersonView");
pub const UA_LOOK_AROUND: u32 = hash37_lower("UALookAround");

/// Enforce `ParamsWriteContext` / `Serializer` binary encoder (`SRV 0x1408D1130..0x1408D1900`).
#[derive(Debug, Default, Clone)]
pub struct ParamsWriter {
    buf: Vec<u8>,
}

impl ParamsWriter {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_capacity(cap: usize) -> Self {
        Self {
            buf: Vec::with_capacity(cap),
        }
    }

    pub fn into_bytes(self) -> Vec<u8> {
        self.buf
    }

    pub fn as_bytes(&self) -> &[u8] {
        &self.buf
    }

    pub fn write_uint(&mut self, v: u32) {
        if v <= 15 {
            self.buf.push(0x80 | (v as u8));
        } else if v <= 255 {
            self.buf.push(0xD7);
            self.buf.push(v as u8);
        } else if v <= 65535 {
            self.buf.push(0xD8);
            self.buf.extend_from_slice(&(v as u16).to_le_bytes());
        } else {
            self.buf.push(0xD9);
            self.buf.extend_from_slice(&v.to_le_bytes());
        }
    }

    /// Encode an Enforce Script `bool` via `Serializer::Write` -> `WriteInt` (`DayZ_x64.exe!0x1402634e0` / `0x140b428f0` -> `0x140981c40`, fixint `0x00`/`0x01`).
    pub fn write_bool(&mut self, v: bool) {
        self.buf.push(u8::from(v));
    }

    pub fn write_float(&mut self, v: f32) -> Result<(), WireError> {
        if !v.is_finite() {
            return Err(WireError::NonFiniteFloat);
        }
        if v == 0.0 {
            self.buf.push(0xC7);
        } else if (0.0..=1.0).contains(&v) {
            self.buf.push(0xC9);
            let q = (v * 65535.0).trunc().clamp(0.0, 65535.0) as u16;
            self.buf.extend_from_slice(&q.to_le_bytes());
        } else if (-1.0..=1.0).contains(&v) {
            self.buf.push(0xC8);
            let q = ((v + 1.0) * 65535.0 * 0.5).trunc().clamp(0.0, 65535.0) as u16;
            self.buf.extend_from_slice(&q.to_le_bytes());
        } else {
            self.buf.push(0xCA);
            self.buf.extend_from_slice(&v.to_le_bytes());
        }
        Ok(())
    }

    pub fn write_u16(&mut self, v: u16) {
        self.buf.push(0xDF);
        self.buf.extend_from_slice(&v.to_le_bytes());
    }

    pub fn write_int(&mut self, v: i32) {
        if (-32..=127).contains(&v) {
            self.buf.push((v as i8) as u8);
        } else if (-128..=127).contains(&v) {
            self.buf.push(0xD0);
            self.buf.push((v as i8) as u8);
        } else if (-32768..=32767).contains(&v) {
            self.buf.push(0xD1);
            self.buf.extend_from_slice(&(v as i16).to_le_bytes());
        } else {
            self.buf.push(0xD2);
            self.buf.extend_from_slice(&v.to_le_bytes());
        }
    }

    /// Write an `Object` / 64-bit `NetworkId` (`[0xD3, u64_le]`, `CLI!0x140B42460 -> 0x140981DC0`).
    pub fn write_network_id(&mut self, net_id: u64) {
        self.buf.push(0xD3);
        self.buf.extend_from_slice(&net_id.to_le_bytes());
    }

    /// Write a signed 64-bit integer using compact `i32` tags when in range, else `[0xD3, i64_le]`.
    pub fn write_i64(&mut self, v: i64) {
        if let Ok(small) = i32::try_from(v) {
            self.write_int(small);
        } else {
            self.buf.push(0xD3);
            self.buf.extend_from_slice(&v.to_le_bytes());
        }
    }

    pub fn write_count(&mut self, n: u32) {
        if n < 16 {
            self.buf.push(0x90 | (n as u8));
        } else if n < 256 {
            self.buf.push(0xDB);
            self.buf.push(n as u8);
        } else if n < 65536 {
            self.buf.push(0xDC);
            self.buf.extend_from_slice(&(n as u16).to_le_bytes());
        } else {
            self.buf.push(0xDD);
            self.buf.extend_from_slice(&n.to_le_bytes());
        }
    }

    pub fn write_bytes(&mut self, data: &[u8]) {
        let len = data.len();
        if len < 32 {
            self.buf.push(0xA0 | (len as u8));
        } else if len < 256 {
            self.buf.push(0xD4);
            self.buf.push(len as u8);
        } else if len < 65536 {
            self.buf.push(0xD5);
            self.buf.extend_from_slice(&(len as u16).to_le_bytes());
        } else {
            self.buf.push(0xD6);
            self.buf.extend_from_slice(&(len as u32).to_le_bytes());
        }
        self.buf.extend_from_slice(data);
    }

    pub fn write_string(&mut self, s: &str) {
        self.write_bytes(s.as_bytes());
    }

    pub fn write_vec3(&mut self, v: [f32; 3]) -> Result<(), WireError> {
        if !v.iter().all(|c| c.is_finite()) {
            return Err(WireError::NonFiniteFloat);
        }
        self.buf.push(0xDA);
        let len_sq = v[0] * v[0] + v[1] * v[1] + v[2] * v[2];
        let is_unit = (1.0 - len_sq).abs() < 1e-4;
        let mut hdr = if is_unit { 0x40u8 } else { 0u8 };
        for (i, &c) in v.iter().enumerate() {
            if c != 0.0 {
                hdr |= 1u8 << i;
                if c < 0.0 {
                    hdr |= 1u8 << (i + 3);
                }
            }
        }
        self.buf.push(hdr);
        let last_present = if is_unit {
            (0..3).rfind(|&i| (hdr & (1u8 << i)) != 0)
        } else {
            None
        };
        for (i, &c) in v.iter().enumerate() {
            if (hdr & (1u8 << i)) == 0 || Some(i) == last_present {
                continue;
            }
            if is_unit {
                let q = (c.abs() * 65535.0).round().clamp(0.0, 65535.0) as u16;
                self.buf.extend_from_slice(&q.to_le_bytes());
            } else {
                self.buf.extend_from_slice(&c.to_le_bytes());
            }
        }
        Ok(())
    }

    /// Write an Enforce Script `vector` (`float[3]`) with its retail `WriteStaticArray`
    /// length prefix (`0x83`) before `0xDA` (`DayZ_x64.exe!0x140263290`).
    pub fn write_script_vec3(&mut self, v: [f32; 3]) -> Result<(), WireError> {
        self.write_uint(3);
        self.write_vec3(v)
    }

    /// Write an Enforce Script static `float[4]` array with its retail `WriteStaticArray`
    /// length prefix (`0x84`) before the 4 scalar floats (`DayZ_x64.exe!0x140263290`).
    pub fn write_script_float4(&mut self, v: [f32; 4]) -> Result<(), WireError> {
        self.write_uint(4);
        for c in v {
            self.write_float(c)?;
        }
        Ok(())
    }
}

/// Enforce `ParamsReadContext` / `Serializer` binary decoder (`SRV 0x1408D1130..0x1408D1900`).
#[derive(Debug, Clone)]
pub struct ParamsReader<'a> {
    rd: WireReader<'a>,
}

impl<'a> ParamsReader<'a> {
    pub fn new(bytes: &'a [u8]) -> Self {
        Self {
            rd: WireReader::new(bytes),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.rd.is_empty()
    }

    pub fn position(&self) -> usize {
        self.rd.position()
    }

    pub fn remaining(&self) -> usize {
        self.rd.remaining()
    }

    pub fn remaining_slice(&self) -> &'a [u8] {
        &self.rd.bytes[self.rd.pos..]
    }

    pub fn peek_u8(&self) -> Option<u8> {
        self.rd.bytes.get(self.rd.pos).copied()
    }

    pub fn skip_bytes(&mut self, len: usize) -> Option<()> {
        self.rd.read_bytes(len).ok().map(|_| ())
    }

    pub fn read_uint(&mut self) -> Result<u32, WireError> {
        let tag = self.rd.read_u8()?;
        if (0x80..=0x8F).contains(&tag) {
            Ok(u32::from(tag & 0x0F))
        } else if tag == 0xD7 {
            Ok(u32::from(self.rd.read_u8()?))
        } else if tag == 0xD8 {
            Ok(u32::from(self.rd.read_u16_le()?))
        } else if tag == 0xD9 {
            self.rd.read_u32_le()
        } else {
            Err(WireError::UnsupportedFormat(tag))
        }
    }

    /// Decode an Enforce Script `bool` via `Serializer::Read` -> `ReadInt` (`DayZ_x64.exe!0x14025f060` / `0x140b42360`),
    /// accepting retail fixint `0x00`/`0x01`, signed integer tags, and legacy MsgPack `0xC2`/`0xC3`.
    pub fn read_bool(&mut self) -> Result<bool, WireError> {
        match self.rd.read_u8()? {
            0x00 | 0xC2 => Ok(false),
            0x01 | 0xC3 => Ok(true),
            tag @ (0x02..=0x7F | 0xE0..=0xFF | 0xD0..=0xD2) => {
                self.read_signed_by_tag(tag).map(|v| v != 0)
            }
            other => Err(WireError::UnsupportedFormat(other)),
        }
    }

    pub fn read_float(&mut self) -> Result<f32, WireError> {
        match self.rd.read_u8()? {
            0xC7 => Ok(0.0),
            0xC8 => {
                let q = f32::from(self.rd.read_u16_le()?);
                Ok((q / (65535.0 * 0.5)) - 1.0)
            }
            0xC9 => {
                let q = f32::from(self.rd.read_u16_le()?);
                Ok(q / 65535.0)
            }
            0xCA => self.rd.read_f32_le(),
            other => Err(WireError::UnsupportedFormat(other)),
        }
    }

    pub fn read_u16(&mut self) -> Result<u16, WireError> {
        match self.rd.read_u8()? {
            0xDF => self.rd.read_u16_le(),
            other => Err(WireError::UnsupportedFormat(other)),
        }
    }

    fn read_signed_by_tag(&mut self, tag: u8) -> Result<i64, WireError> {
        let signed = tag as i8;
        if (-32..=127).contains(&signed) {
            Ok(i64::from(signed))
        } else if (0x80..=0x8F).contains(&tag) {
            Ok(i64::from(tag & 0x0F))
        } else if tag == 0xD0 {
            Ok(i64::from(self.rd.read_u8()? as i8))
        } else if tag == 0xD1 {
            Ok(i64::from(self.rd.read_i16_le()?))
        } else if tag == 0xD2 {
            Ok(i64::from(self.rd.read_i32_le()?))
        } else if tag == 0xD3 {
            self.rd.read_i64_le()
        } else if tag == 0xD7 {
            Ok(i64::from(self.rd.read_u8()?))
        } else if tag == 0xD8 {
            Ok(i64::from(self.rd.read_u16_le()?))
        } else if tag == 0xD9 {
            Ok(i64::from(self.rd.read_u32_le()?))
        } else {
            Err(WireError::UnsupportedFormat(tag))
        }
    }

    pub fn read_int(&mut self) -> Result<i32, WireError> {
        let tag = self.rd.read_u8()?;
        let v = self.read_signed_by_tag(tag)?;
        i32::try_from(v).map_err(|_| WireError::VarintOverflow)
    }

    /// Read a signed 64-bit integer (`-32..=127`, `0xD0..=0xD2`, or `0xD3 + i64_le`).
    pub fn read_i64(&mut self) -> Result<i64, WireError> {
        let tag = self.rd.read_u8()?;
        self.read_signed_by_tag(tag)
    }

    /// Read an `Object` / 64-bit `NetworkId` (`0xC0` nil -> `0`, `[0xD3, u64_le]`, or sign-extended compact int tag matching `DayZServer_x64.exe!0x1408D4790`).
    pub fn read_network_id(&mut self) -> Result<u64, WireError> {
        let tag = self.rd.read_u8()?;
        if tag == 0xC0 {
            Ok(0)
        } else if tag == 0xD3 {
            self.rd.read_u64_le()
        } else {
            let v = self.read_signed_by_tag(tag)?;
            Ok(v as u64)
        }
    }

    pub fn read_count(&mut self) -> Result<u32, WireError> {
        let tag = self.rd.read_u8()?;
        if (0x90..=0x9F).contains(&tag) {
            Ok(u32::from(tag & 0x0F))
        } else if tag == 0xDB {
            Ok(u32::from(self.rd.read_u8()?))
        } else if tag == 0xDC {
            Ok(u32::from(self.rd.read_u16_le()?))
        } else if tag == 0xDD {
            self.rd.read_u32_le()
        } else {
            Err(WireError::UnsupportedFormat(tag))
        }
    }

    pub fn read_bytes(&mut self) -> Result<&'a [u8], WireError> {
        let tag = self.rd.read_u8()?;
        let len = if (0xA0..=0xBF).contains(&tag) {
            usize::from(tag & 0x1F)
        } else if tag == 0xD4 {
            usize::from(self.rd.read_u8()?)
        } else if tag == 0xD5 {
            usize::from(self.rd.read_u16_le()?)
        } else if tag == 0xD6 {
            let n = self.rd.read_u32_le()? as usize;
            if n > MAX_ARRAY_LEN {
                return Err(WireError::InvalidCount(n));
            }
            n
        } else {
            return Err(WireError::UnsupportedFormat(tag));
        };
        self.rd.read_bytes(len)
    }

    pub fn read_string(&mut self) -> Result<String, WireError> {
        let bytes = self.read_bytes()?;
        let s = std::str::from_utf8(bytes).map_err(|_| WireError::InvalidUtf8)?;
        Ok(s.to_owned())
    }

    pub fn read_vec3(&mut self) -> Result<[f32; 3], WireError> {
        let mut tag = self.rd.read_u8()?;
        if tag == 0x83 {
            tag = self.rd.read_u8()?;
        }
        if tag != 0xDA {
            return Err(WireError::UnsupportedFormat(tag));
        }
        let hdr = self.rd.read_u8()?;
        let is_unit = (hdr & 0x40) != 0;
        let last_present = if is_unit {
            (0..3).rfind(|&i| (hdr & (1u8 << i)) != 0)
        } else {
            None
        };
        let mut out = [0.0f32; 3];
        let mut sum_sq = 0.0f32;
        for (i, slot) in out.iter_mut().enumerate() {
            if (hdr & (1u8 << i)) == 0 {
                continue;
            }
            let mag = if is_unit {
                if Some(i) == last_present {
                    (1.0 - sum_sq).max(0.0).sqrt()
                } else {
                    let c = f32::from(self.rd.read_u16_le()?) / 65535.0;
                    sum_sq += c * c;
                    c
                }
            } else {
                self.rd.read_f32_le()?
            };
            *slot = if (hdr & (1u8 << (i + 3))) != 0 && is_unit {
                -mag
            } else {
                mag
            };
        }
        Ok(out)
    }

    /// Read an Enforce Script static `float[4]` array (`DayZ_x64.exe!0x14025ed80`),
    /// consuming the retail `0x84` element-count prefix when present while remaining
    /// compatible with legacy headerless fixtures.
    pub fn read_script_float4(&mut self) -> Result<[f32; 4], WireError> {
        if matches!(self.peek_u8(), Some(0x80..=0x8F | 0xD7..=0xD9)) {
            let count = self.read_uint()?;
            if count != 4 {
                return Err(WireError::InvalidCount(count as usize));
            }
        }
        Ok([
            self.read_float()?,
            self.read_float()?,
            self.read_float()?,
            self.read_float()?,
        ])
    }
}

/// Append the 16-byte MSB-first `GROUND` `createLocation` directly into `out`.
#[inline]
pub fn encode_ground_create_location_into(position: [f32; 3], quat: [f32; 4], out: &mut Vec<u8>) {
    out.extend_from_slice(&encode_ground_create_location_array(position, quat));
}

/// Encode `EntityAI::createLocation` (`GROUND = 1`) matching `DayZ_x64.exe!0x140A63F10..0x140A641F0`
/// + `0x1407ADF50`: 126 bits packed MSB-first into 16 bytes (trailing 2 LSBs zero-padded).
pub fn encode_ground_create_location(position: [f32; 3], quat: [f32; 4]) -> Vec<u8> {
    encode_ground_create_location_array(position, quat).to_vec()
}

/// Decode a 16-byte MSB-first `GROUND` `createLocation` bitstream (`0x140A63F10`).
pub fn decode_ground_create_location(bytes: &[u8]) -> Result<([f32; 3], [f32; 4]), WireError> {
    if bytes.len() < 16 {
        return Err(WireError::Truncated);
    }
    let mut r = MsbBitReader::new(bytes);
    let loc_type = r.read_bits_msb(1)?;
    if loc_type != 1 {
        return Err(WireError::UnsupportedFormat(loc_type as u8));
    }

    let mut pos = [0.0f32; 3];
    for slot in &mut pos {
        let mut raw = [0u8; 4];
        for b in &mut raw {
            *b = r.read_bits_msb(8)? as u8;
        }
        *slot = f32::from_le_bytes(raw);
    }

    let largest_idx = r.read_bits_msb(2)? as usize;
    let mut q = [0.0f32; 4];
    let mut sum_sq = 0.0f32;
    for (i, slot) in q.iter_mut().enumerate() {
        if i == largest_idx {
            continue;
        }
        let q_bits = r.read_bits_msb(9)? as f32;
        let val = (q_bits * (2.0 / 511.0)) - 1.0;
        *slot = val;
        sum_sq += val * val;
    }
    q[largest_idx] = (1.0 - sum_sq).max(0.0).sqrt();
    let len_sq: f32 = q.iter().map(|c| c * c).sum();
    if len_sq > 1e-12 && len_sq.is_finite() {
        let inv = 1.0 / len_sq.sqrt();
        for c in &mut q {
            *c *= inv;
        }
    } else {
        q = [0.0, 0.0, 0.0, 1.0];
    }

    Ok((pos, q))
}

/// Raw little-endian `ParamsWriteContextQStream` encoder used inside `ScriptRPC(101).rpcParams`
/// (`DayZServer_x64.exe` vtable `0x141223300`, NO type tags).
#[derive(Debug, Default, Clone)]
pub struct QStreamWriter {
    buf: Vec<u8>,
}

impl QStreamWriter {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_capacity(cap: usize) -> Self {
        Self {
            buf: Vec::with_capacity(cap),
        }
    }

    pub fn as_bytes(&self) -> &[u8] {
        &self.buf
    }

    pub fn into_bytes(self) -> Vec<u8> {
        self.buf
    }

    #[inline]
    pub fn write_i32(&mut self, v: i32) {
        self.buf.extend_from_slice(&v.to_le_bytes());
    }

    #[inline]
    pub fn write_u32(&mut self, v: u32) {
        self.buf.extend_from_slice(&v.to_le_bytes());
    }

    #[inline]
    pub fn write_bool(&mut self, v: bool) {
        self.write_i32(i32::from(v));
    }

    #[inline]
    pub fn write_f32(&mut self, v: f32) {
        self.buf.extend_from_slice(&v.to_le_bytes());
    }

    #[inline]
    pub fn write_vec3(&mut self, v: [f32; 3]) {
        self.write_f32(v[0]);
        self.write_f32(v[1]);
        self.write_f32(v[2]);
    }

    #[inline]
    pub fn write_string(&mut self, s: &str) {
        let bytes = s.as_bytes();
        self.write_u32(bytes.len() as u32);
        self.buf.extend_from_slice(bytes);
    }

    #[inline]
    pub fn write_object(&mut self, network_id: u64) {
        self.buf.extend_from_slice(&network_id.to_le_bytes());
    }

    #[inline]
    pub fn write_player_identity(&mut self, dpnid: u32) {
        self.write_u32(dpnid);
    }

    pub fn write_i32_array(&mut self, values: &[i32]) {
        self.write_i32(values.len() as i32);
        for &v in values {
            self.write_i32(v);
        }
    }
}

/// Raw little-endian `ParamsReadContextQStream` decoder used inside `ScriptRPC(101).rpcParams`
/// (`DayZServer_x64.exe` vtable `0x141223000`).
#[derive(Debug, Clone)]
pub struct QStreamReader<'a> {
    rd: WireReader<'a>,
}

impl<'a> QStreamReader<'a> {
    pub fn new(bytes: &'a [u8]) -> Self {
        Self {
            rd: WireReader::new(bytes),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.rd.is_empty()
    }

    pub fn position(&self) -> usize {
        self.rd.position()
    }

    pub fn remaining(&self) -> usize {
        self.rd.remaining()
    }

    pub fn remaining_slice(&self) -> &'a [u8] {
        &self.rd.bytes[self.rd.pos..]
    }

    pub fn peek_u8(&self) -> Option<u8> {
        self.rd.bytes.get(self.rd.pos).copied()
    }

    pub fn skip_bytes(&mut self, len: usize) -> Option<()> {
        self.rd.read_bytes(len).ok().map(|_| ())
    }

    #[inline]
    pub fn read_i32(&mut self) -> Result<i32, WireError> {
        self.rd.read_i32_le()
    }

    #[inline]
    pub fn read_u32(&mut self) -> Result<u32, WireError> {
        self.rd.read_u32_le()
    }

    #[inline]
    pub fn read_bool(&mut self) -> Result<bool, WireError> {
        Ok(self.rd.read_i32_le()? != 0)
    }

    #[inline]
    pub fn read_f32(&mut self) -> Result<f32, WireError> {
        self.rd.read_f32_le()
    }

    #[inline]
    pub fn read_vec3(&mut self) -> Result<[f32; 3], WireError> {
        Ok([self.read_f32()?, self.read_f32()?, self.read_f32()?])
    }

    pub fn read_string(&mut self) -> Result<String, WireError> {
        let len = self.read_u32()? as usize;
        if len > MAX_ARRAY_LEN {
            return Err(WireError::InvalidCount(len));
        }
        let slice = self.rd.read_bytes(len)?;
        let s = std::str::from_utf8(slice).map_err(|_| WireError::InvalidUtf8)?;
        Ok(s.to_owned())
    }

    #[inline]
    pub fn read_object(&mut self) -> Result<u64, WireError> {
        self.rd.read_u64_le()
    }

    #[inline]
    pub fn read_player_identity(&mut self) -> Result<u32, WireError> {
        self.read_u32()
    }

    pub fn read_i32_array(&mut self) -> Result<Vec<i32>, WireError> {
        let count_i32 = self.read_i32()?;
        let count = usize::try_from(count_i32).map_err(|_| WireError::InvalidCount(0))?;
        if count > MAX_ARRAY_LEN {
            return Err(WireError::InvalidCount(count));
        }
        let mut out = Vec::with_capacity(count);
        for _ in 0..count {
            out.push(self.read_i32()?);
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn creature_update_state_round_trips_and_clamps() {
        for (speed, dir) in [(0.0, 0.0), (1.0, 0.0), (2.0, 15.0), (3.0, -45.0)] {
            let bytes = encode_creature_update_state(CreatureAgrKind::Infected, speed, dir)
                .expect("infected state");
            assert_eq!(bytes.len(), INFECTED_UPDATE_STATE_BYTES);
            assert_eq!(&bytes[0..2], &[11, 0]);
            let (dec_speed, dec_dir) =
                decode_creature_update_state(CreatureAgrKind::Infected, &bytes)
                    .expect("decode infected state");
            assert!((dec_speed - speed).abs() < 1e-6);
            assert!((dec_dir - dir).abs() < 1e-6);
        }

        let clamped = encode_creature_update_state(CreatureAgrKind::Infected, 99.0, f32::NAN)
            .expect("clamped infected state");
        let (s, d) = decode_creature_update_state(CreatureAgrKind::Infected, &clamped)
            .expect("decode clamped");
        assert!((s - 3.0).abs() < 1e-6);
        assert!((d - 0.0).abs() < 1e-6);

        for (kind, max_spd) in [
            (CreatureAgrKind::Wolf, 5.0f32),
            (CreatureAgrKind::Bear, 9.0),
            (CreatureAgrKind::Herbivore, 5.0),
            (CreatureAgrKind::AmbientLife, 5.0),
        ] {
            let enc = encode_creature_update_state(kind, max_spd + 5.0, -45.0).expect("animal state");
            let (ds, dd) = decode_creature_update_state(kind, &enc).expect("decode animal state");
            assert!((ds - max_spd).abs() < 1e-6);
            assert!((dd + 45.0).abs() < 1e-6);
        }
    }

    #[test]
    fn infected_update_state_with_commands_and_all_vars_round_trips() {
        let state = InfectedUpdateState {
            lod_override: None,
            movement_speed: 2.5,
            movement_direction_deg: -35.0,
            look_dir_y_deg: Some(18.5),
            look_dir_x_deg: Some(-110.0),
            variations_stance: Some(2),
            look: Some(true),
            idle_state: Some(2),
            turn_dir_deg: Some(72.5),
            commands: vec![
                InfectedAnimCommand {
                    command_id: INFECTED_CMD_ATTACK,
                    int_param: 1,
                    float_param: 0.25,
                },
                InfectedAnimCommand {
                    command_id: INFECTED_CMD_HIT_LIGHT,
                    int_param: -2,
                    float_param: 1.5,
                },
            ],
        };
        let encoded = encode_infected_update_state(&state);
        let decoded = decode_infected_update_state(&encoded).expect("decode full state");
        assert!((decoded.movement_speed - 2.5).abs() < 1e-6);
        assert!((decoded.movement_direction_deg + 35.0).abs() < 1e-6);
        assert!((decoded.look_dir_y_deg.unwrap() - 18.5).abs() < 1e-6);
        assert!((decoded.look_dir_x_deg.unwrap() + 110.0).abs() < 1e-6);
        assert_eq!(decoded.variations_stance, Some(2));
        assert_eq!(decoded.look, Some(true));
        assert_eq!(decoded.idle_state, Some(2));
        assert!((decoded.turn_dir_deg.unwrap() - 72.5).abs() < 1e-6);
        assert_eq!(decoded.commands.len(), 2);
        assert_eq!(decoded.commands[0].command_id, INFECTED_CMD_ATTACK);
        assert_eq!(decoded.commands[0].int_param, 1);
        assert!((decoded.commands[0].float_param - 0.25).abs() < 1e-6);
        assert_eq!(decoded.commands[1].command_id, INFECTED_CMD_HIT_LIGHT);
        assert_eq!(decoded.commands[1].int_param, -2);
        assert!((decoded.commands[1].float_param - 1.5).abs() < 1e-6);
    }

    #[test]
    fn animal_update_state_with_transform_round_trips_all_graphs() {
        let pos = [6500.25f32, 12.5, 2400.75];
        for (kind, max_spd, slot) in [
            (CreatureAgrKind::Wolf, 5.0f32, 31),
            (CreatureAgrKind::Bear, 9.0, 17),
            (CreatureAgrKind::Herbivore, 5.0, 31),
            (CreatureAgrKind::AmbientLife, 5.0, 31),
        ] {
            let st = AnimalUpdateState {
                lod_override: None,
                speed: max_spd,
                turn_deg: 25.0,
                behavior_action: Some(4),
                alert_level: Some(3),
                look_x_deg: Some(-40.0),
                look_y_deg: Some(12.0),
                slope_angle_x_deg: Some(5.0),
                slope_angle_z_deg: Some(-3.0),
                injury_level: Some(1),
                behavior_slot_id: Some(slot + 10),
                animal_type: Some(7),
                commands: vec![AnimalAnimCommand {
                    command_id: 2,
                    int_param: 0,
                    float_param: 1.0,
                }],
            };
            let enc = encode_animal_update_state_with_transform(kind, &st, Some(pos), Some(1.1))
                .expect("encode animal");
            let (dec, dec_pos, dec_yaw) =
                decode_animal_update_state_with_transform(kind, &enc).expect("decode animal");
            assert!((dec.speed - max_spd).abs() < 1e-6);
            assert!((dec.turn_deg - 25.0).abs() < 1e-6);
            assert_eq!(dec.behavior_action, Some(4));
            assert_eq!(dec.alert_level, Some(3));
            assert_eq!(dec.injury_level, Some(1));
            assert_eq!(dec.behavior_slot_id, Some(slot));
            assert_eq!(dec.animal_type, Some(7));
            assert_eq!(dec.commands.len(), 1);
            assert_eq!(dec_pos, Some(pos));
            assert!(dec_yaw.is_some());
        }
    }

    #[test]
    fn params_reader_handles_unsigned_tags_nil_object_and_negative_vecs() {
        let mut pw = ParamsWriter::new();
        pw.write_uint(7); // 0x87 fixuint
        pw.write_uint(191); // 0xD7 u8
        pw.write_uint(512); // 0xD8 u16
        pw.write_uint(70_000); // 0xD9 u32
        pw.write_network_id((1u64 << 63) | 0x1234);
        pw.write_vec3([-12.5, 4.25, -0.75]).expect("non-unit vec3");
        pw.write_vec3([-1.0, 0.0, 0.0]).expect("unit vec3");

        let mut bytes = pw.into_bytes();
        bytes.push(0xC0); // nil Object*
        bytes.extend_from_slice(&[0xD1, 0x4A, 0x1F]); // 8010
        bytes.push(0xFF); // negative compact int -> u64::MAX

        let mut rd = ParamsReader::new(&bytes);
        assert_eq!(rd.read_int().unwrap(), 7);
        assert_eq!(rd.read_int().unwrap(), 191);
        assert_eq!(rd.read_int().unwrap(), 512);
        assert_eq!(rd.read_int().unwrap(), 70_000);
        assert_eq!(rd.read_network_id().unwrap(), (1u64 << 63) | 0x1234);
        let non_unit = rd.read_vec3().unwrap();
        assert!((non_unit[0] + 12.5).abs() < 1e-5);
        assert!((non_unit[1] - 4.25).abs() < 1e-5);
        assert!((non_unit[2] + 0.75).abs() < 1e-5);
        let unit = rd.read_vec3().unwrap();
        assert!((unit[0] + 1.0).abs() < 1e-4);
        assert_eq!(rd.read_network_id().unwrap(), 0);
        assert_eq!(rd.read_network_id().unwrap(), 8010);
        assert_eq!(rd.read_network_id().unwrap(), u64::MAX);
        assert!(rd.is_empty());
    }

    #[test]
    fn params_reader_decodes_task_7247_action_vec3_with_0x83_prefix_and_unit_vecs() {
        // Captured retail 1.30.164423 payloads from task-7247.log (lines 45, 51, 52).
        let open_doors: &[u8] = &[
            0x01, 0xd1, 0x07, 0x01, 0xd3, 0xd3, 0x9e, 0x81, 0x67, 0x00, 0xf0, 0x04, 0x80, 0x00,
            0x23, 0x83, 0xda, 0x07, 0xe4, 0xf3, 0x42, 0x46, 0xca, 0x3e, 0x10, 0x41, 0xe9, 0x87,
            0x14, 0x46, 0x02,
        ];
        let mut rd = ParamsReader::new(open_doors);
        assert_eq!(rd.read_int().unwrap(), 1);
        assert_eq!(rd.read_int().unwrap(), 263);
        assert_eq!(rd.read_network_id().unwrap(), 0x8004_f000_6781_9ed3);
        assert_eq!(rd.read_network_id().unwrap(), 0);
        assert_eq!(rd.read_int().unwrap(), 35);
        let hit = rd.read_vec3().unwrap();
        assert!((hit[0] - 12476.973).abs() < 1e-3);
        assert!((hit[1] - 9.015_329).abs() < 1e-4);
        assert!((hit[2] - 9505.978).abs() < 1e-3);
        assert_eq!(rd.read_int().unwrap(), 2);
        assert!(rd.is_empty());

        let drink_well: &[u8] = &[
            0x01, 0xd1, 0xa8, 0x00, 0x00, 0xd3, 0xa7, 0x4f, 0x80, 0x67, 0x00, 0xf8, 0x04, 0x80,
            0x00, 0x01, 0x83, 0xda, 0x07, 0x47, 0x6b, 0x42, 0x46, 0xff, 0x95, 0xdf, 0x40, 0xca,
            0x6b, 0x15, 0x46, 0x05,
        ];
        let mut rd_drink = ParamsReader::new(drink_well);
        assert_eq!(rd_drink.read_int().unwrap(), 1);
        assert_eq!(rd_drink.read_int().unwrap(), 168);
        assert_eq!(rd_drink.read_network_id().unwrap(), 0);
        assert_eq!(rd_drink.read_network_id().unwrap(), 0x8004_f800_6780_4fa7);
        assert_eq!(rd_drink.read_network_id().unwrap(), 0);
        assert_eq!(rd_drink.read_int().unwrap(), 1);
        let drink_hit = rd_drink.read_vec3().unwrap();
        assert!((drink_hit[0] - 12442.819).abs() < 1e-2);
        assert!((drink_hit[1] - 6.987_06).abs() < 1e-3);
        assert!((drink_hit[2] - 9562.947).abs() < 1e-2);
        assert_eq!(rd_drink.read_int().unwrap(), 5);
        assert!(rd_drink.is_empty());

        let wash_head: &[u8] = &[
            0x01, 0xd1, 0xb2, 0x00, 0x00, 0xd3, 0xa7, 0x4f, 0x80, 0x67, 0x00, 0xf8, 0x04, 0x80,
            0x00, 0x01, 0x83, 0xda, 0x07, 0x4a, 0x6b, 0x42, 0x46, 0x57, 0x88, 0xdc, 0x40, 0xca,
            0x6b, 0x15, 0x46, 0x06,
        ];
        let mut rd_wash = ParamsReader::new(wash_head);
        assert_eq!(rd_wash.read_int().unwrap(), 1);
        assert_eq!(rd_wash.read_int().unwrap(), 178);
        assert_eq!(rd_wash.read_network_id().unwrap(), 0);
        assert_eq!(rd_wash.read_network_id().unwrap(), 0x8004_f800_6780_4fa7);
        assert_eq!(rd_wash.read_network_id().unwrap(), 0);
        assert_eq!(rd_wash.read_int().unwrap(), 1);
        let wash_hit = rd_wash.read_vec3().unwrap();
        assert!((wash_hit[0] - 12442.822).abs() < 1e-2);
        assert!((wash_hit[1] - 6.891_643).abs() < 1e-3);
        assert!((wash_hit[2] - 9562.947).abs() < 1e-2);
        assert_eq!(rd_wash.read_int().unwrap(), 6);
        assert!(rd_wash.is_empty());

        // Unit vector with leading 0x83 + zero vector (hdr = 0x00)
        let mut pw = ParamsWriter::new();
        pw.write_vec3([0.0, 0.0, -1.0]).unwrap();
        assert_eq!(pw.as_bytes(), &[0xDA, 0x64]);
        let mut prefixed = vec![0x83];
        prefixed.extend_from_slice(pw.as_bytes());
        prefixed.extend_from_slice(&[0x83, 0xDA, 0x00]);
        let mut rd_u = ParamsReader::new(&prefixed);
        let u = rd_u.read_vec3().unwrap();
        assert!(u[0].abs() < 1e-6 && u[1].abs() < 1e-6 && (u[2] + 1.0).abs() < 1e-4);
        assert_eq!(rd_u.read_vec3().unwrap(), [0.0, 0.0, 0.0]);
        assert!(rd_u.is_empty());

        // Retail unit-vector omission (`DayZ_x64.exe!0x140983220`):
        // single-axis unit vectors have 0 payload bytes, 3-axis diagonal has 4 payload bytes (2 x u16).
        for (vec, expected_bytes) in [
            ([0.0f32, 1.0, 0.0], &[0xDAu8, 0x42][..]),
            ([1.0f32, 0.0, 0.0], &[0xDAu8, 0x41][..]),
            ([0.0f32, 0.0, -1.0], &[0xDAu8, 0x64][..]),
        ] {
            let mut pw_axis = ParamsWriter::new();
            pw_axis.write_vec3(vec).unwrap();
            assert_eq!(pw_axis.as_bytes(), expected_bytes);
            let mut rd_axis = ParamsReader::new(pw_axis.as_bytes());
            assert_eq!(rd_axis.read_vec3().unwrap(), vec);
            assert!(rd_axis.is_empty());
        }
        let diag = [0.57735f32, -0.57735, 0.57735];
        let mut pw_diag = ParamsWriter::new();
        pw_diag.write_vec3(diag).unwrap();
        assert_eq!(pw_diag.as_bytes().len(), 6); // 0xDA, 0x57, 2 x u16 LE
        assert_eq!(&pw_diag.as_bytes()[..2], &[0xDA, 0x57]);
        let mut rd_diag = ParamsReader::new(pw_diag.as_bytes());
        let got_diag = rd_diag.read_vec3().unwrap();
        assert!((got_diag[0] - diag[0]).abs() < 1e-4);
        assert!((got_diag[1] - diag[1]).abs() < 1e-4);
        assert!((got_diag[2] - diag[2]).abs() < 1e-4);
        assert!(rd_diag.is_empty());

        // 0x83 followed by non-0xDA tag rejects cleanly
        let mut bad = ParamsReader::new(&[0x83, 0xC7]);
        assert_eq!(bad.read_vec3(), Err(WireError::UnsupportedFormat(0xC7)));

        // Retail static-array script vec3 (0x83 + 0xDA) and float[4] (0x84 + 4 floats)
        let mut script_pw = ParamsWriter::new();
        script_pw.write_script_vec3([123.5, 4.25, 456.75]).unwrap();
        script_pw.write_script_float4([0.0, 0.5, 0.0, 0.8660254]).unwrap();
        let script_bytes = script_pw.into_bytes();
        assert_eq!(script_bytes[0], 0x83);
        assert_eq!(script_bytes[1], 0xDA);
        assert!(script_bytes.contains(&0x84));

        let mut script_rd = ParamsReader::new(&script_bytes);
        let sv = script_rd.read_vec3().unwrap();
        assert!((sv[0] - 123.5).abs() < 1e-4);
        assert!((sv[1] - 4.25).abs() < 1e-4);
        assert!((sv[2] - 456.75).abs() < 1e-4);
        let sq = script_rd.read_script_float4().unwrap();
        assert!((sq[1] - 0.5).abs() < 1e-4);
        assert!((sq[3] - 0.8660254).abs() < 1e-4);
        assert!(script_rd.is_empty());

        // Legacy headerless float[4] fixture still decodes cleanly
        let mut legacy_pw = ParamsWriter::new();
        for c in [0.0f32, 0.0, 0.0, 1.0] {
            legacy_pw.write_float(c).unwrap();
        }
        let legacy_bytes = legacy_pw.into_bytes();
        let mut legacy_rd = ParamsReader::new(&legacy_bytes);
        assert_eq!(legacy_rd.read_script_float4().unwrap(), [0.0, 0.0, 0.0, 1.0]);
        assert!(legacy_rd.is_empty());
    }

    #[test]
    fn infected_update_state_transform_tail_round_trips_and_matches_yaw_sign() {
        let state = InfectedUpdateState {
            movement_speed: 3.0,
            movement_direction_deg: 0.0,
            ..Default::default()
        };
        let pos = [6512.75, 12.5, 2401.25];
        for yaw in [0.0f32, 0.5, 1.25, std::f32::consts::FRAC_PI_2, 2.75, 5.1] {
            let encoded = encode_infected_update_state_with_transform(&state, Some(pos), Some(yaw));
            let (dec_state, dec_pos, dec_yaw) =
                decode_infected_update_state_with_transform(&encoded).expect("decode transform");
            assert_eq!(dec_state, state);
            assert_eq!(dec_pos, Some(pos));
            let got_yaw = dec_yaw.expect("yaw");
            // Verify quaternion alignment against quat_from_yaw / encode_ground_create_location_array
            let q_expected = quat_from_yaw(yaw);
            let q_decoded = quat_from_yaw(got_yaw);
            let dot = (q_expected[0] * q_decoded[0]
                + q_expected[1] * q_decoded[1]
                + q_expected[2] * q_decoded[2]
                + q_expected[3] * q_decoded[3])
                .abs();
            assert!(
                dot > 0.999,
                "yaw={yaw} got_yaw={got_yaw} dot={dot} q_exp={q_expected:?} q_dec={q_decoded:?}"
            );
            let loc = encode_ground_create_location_array(pos, q_expected);
            let (loc_pos, loc_q) = decode_ground_create_location(&loc).unwrap();
            assert_eq!(loc_pos, pos);
            let loc_dot = (loc_q[0] * q_decoded[0]
                + loc_q[1] * q_decoded[1]
                + loc_q[2] * q_decoded[2]
                + loc_q[3] * q_decoded[3])
                .abs();
            assert!(loc_dot > 0.998, "loc_dot={loc_dot}");
        }

        // Omitted pos & yaw still includes 2 trailing bits and decodes cleanly
        let no_xf = encode_infected_update_state_with_transform(&state, None, None);
        let (ds, dp, dy) = decode_infected_update_state_with_transform(&no_xf).unwrap();
        assert_eq!(ds, state);
        assert_eq!(dp, None);
        assert_eq!(dy, None);
    }

    #[test]
    fn latest_move_pos_decodes_msb_first_and_validates_bounds() {
        assert_eq!(decode_latest_move_pos(&[]).unwrap(), None);
        assert_eq!(decode_latest_move_pos(&[0x00]).unwrap(), None);
        assert_eq!(decode_latest_move_pos(&[0x00; 5]).unwrap(), None);

        let pos = [12476.5, 13.75, 9505.25];
        let encoded = encode_latest_move_pos(Some(pos));
        assert_eq!(encoded.len(), 22);
        assert_eq!(decode_latest_move_pos(&encoded).unwrap(), Some(pos));

        let none_encoded = encode_latest_move_pos(None);
        assert_eq!(none_encoded.len(), 5);
        assert_eq!(decode_latest_move_pos(&none_encoded).unwrap(), None);

        // Legacy 17-byte synthetic payload (flag=1, ts=0x12345678, has_base_pos=1, base_pos only)
        let nonzero_hdr = {
            let mut w = MsbBitWriter::with_capacity_bytes(17);
            w.write_bits_msb(1, 1);
            for b in [0x12u8, 0x34, 0x56, 0x78] {
                w.write_bits_msb(u32::from(b), 8);
            }
            w.write_bits_msb(1, 1);
            w.write_f32_le_bytes_msb(pos[0]);
            w.write_f32_le_bytes_msb(pos[1]);
            w.write_f32_le_bytes_msb(pos[2]);
            w.finish()
        };
        assert_eq!(nonzero_hdr.len(), 17);
        assert_eq!(decode_latest_move_pos(&nonzero_hdr).unwrap(), Some(pos));

        let oob = encode_latest_move_pos(Some([-10.0, 10.0, 5000.0]));
        assert_eq!(decode_latest_move_pos(&oob).unwrap(), None);

        let nan_pos = {
            let mut w = MsbBitWriter::with_capacity_bytes(17);
            w.write_bits_msb(0, 1);
            for _ in 0..4 {
                w.write_bits_msb(0, 8);
            }
            w.write_bits_msb(1, 1);
            for b in f32::NAN.to_le_bytes() {
                w.write_bits_msb(u32::from(b), 8);
            }
            w.write_f32_le_bytes_msb(10.0);
            w.write_f32_le_bytes_msb(10.0);
            w.finish()
        };
        assert_eq!(decode_latest_move_pos(&nan_pos), Err(WireError::NonFiniteFloat));
    }

    #[test]
    fn infected_update_state_uses_retail_4bit_var_indices_and_aligned_transform_tail() {
        let pos = [12480.25f32, 10.5, 9390.75];
        for speed in [1.0f32, 3.0] {
            let state = InfectedUpdateState {
                movement_speed: speed,
                movement_direction_deg: 0.0,
                ..Default::default()
            };
            let encoded = encode_infected_update_state_with_transform(&state, Some(pos), Some(1.25));
            let chunk_len = u16::from_le_bytes([encoded[0], encoded[1]]) as usize;
            assert_eq!(chunk_len, 25);
            assert_eq!(encoded.len(), 27);

            // Walk exact bit offsets expected by DayZ_x64.exe!0x14047E0F0 + 0x140B0D290
            let mut r = MsbBitReader::new(&encoded[2..2 + chunk_len]);
            assert_eq!(r.read_bits_msb(1).unwrap(), 0);
            assert_eq!(r.read_bits_msb(1).unwrap(), 0);
            assert_eq!(r.read_bits_msb(8).unwrap(), 0); // cmd_count = 0
            assert_eq!(r.read_bits_msb(4).unwrap(), 2); // var_count = 2 (`bit_width(8) = 4`)
            assert_eq!(r.read_bits_msb(4).unwrap(), 0); // MovementSpeed (`4` bits)
            assert!((r.read_f32_le_bytes_msb().unwrap() - speed).abs() < 1e-6);
            assert_eq!(r.read_bits_msb(4).unwrap(), 1); // MovementDirection (`4` bits)
            assert!((r.read_f32_le_bytes_msb().unwrap() - 0.0).abs() < 1e-6);

            // Immediately at bit offset 86: AnimObject::ReadTransformFromNetBitStream
            assert_eq!(r.read_bits_msb(1).unwrap(), 0); // has_parent_bone = 0
            assert_eq!(r.read_bits_msb(1).unwrap(), 1); // has_full_pos = 1
            assert_eq!(r.read_f32_le_bytes_msb().unwrap(), pos[0]);
            assert_eq!(r.read_f32_le_bytes_msb().unwrap(), pos[1]);
            assert_eq!(r.read_f32_le_bytes_msb().unwrap(), pos[2]);
            assert_eq!(r.read_bits_msb(1).unwrap(), 1); // has_rot = 1
            assert_eq!(r.read_bits_msb(1).unwrap(), 1); // is_yaw_only = 1
            let _yaw_u8 = r.read_bits_msb(8).unwrap();
            assert_eq!(r.read_bits_msb(2).unwrap(), 0); // trailing bits
        }
    }

    #[test]
    fn latest_move_pose_decodes_quantized_delta_and_quaternion_yaw() {
        let base_pos = [12481.5f32, 11.9, 9372.4];
        let actual_pos = [12451.4f32, 9.7, 9417.7];
        for yaw in [0.0f32, 0.5, 1.57, 2.75, 4.2, 5.9] {
            let encoded = encode_latest_move_pose(base_pos, actual_pos, Some(yaw));
            assert_eq!(encoded.len(), 26);

            let (dec_pos, dec_yaw) = decode_latest_move_pose(&encoded)
                .unwrap()
                .expect("decoded pose");
            for axis in 0..3 {
                assert!(
                    (dec_pos[axis] - actual_pos[axis]).abs() < 0.002,
                    "axis={axis} dec={} actual={}",
                    dec_pos[axis],
                    actual_pos[axis]
                );
            }
            let got_yaw = dec_yaw.expect("quaternion yaw");
            let q_exp = quat_from_yaw(yaw);
            let q_got = quat_from_yaw(got_yaw);
            let dot = (q_exp[0] * q_got[0]
                + q_exp[1] * q_got[1]
                + q_exp[2] * q_got[2]
                + q_exp[3] * q_got[3])
                .abs();
            assert!(
                dot > 0.999 && (q_exp[0] - q_got[0]).abs() < 0.05,
                "yaw={yaw} got_yaw={got_yaw} dot={dot}"
            );
            assert_eq!(decode_latest_move_pos(&encoded).unwrap(), Some(dec_pos));
        }
    }

    #[test]
    fn latest_move_pose_decodes_retail_9byte_network_id_and_count_header() {
        let base_pos = [12481.5f32, 11.9, 9372.4];
        let actual_pos = [12451.4f32, 9.7, 9417.7];
        let yaw = 1.75f32;
        let encoded = encode_retail_latest_move_pose(
            0x0000_0001_0000_0004,
            3,
            base_pos,
            actual_pos,
            Some(yaw),
        );
        assert_eq!(encoded.len(), 35);

        let (dec_pos, dec_yaw) = decode_latest_move_pose(&encoded)
            .unwrap()
            .expect("decoded retail 9-byte prefixed pose");
        for axis in 0..3 {
            assert!(
                (dec_pos[axis] - actual_pos[axis]).abs() < 0.002,
                "axis={axis} dec={} actual={}",
                dec_pos[axis],
                actual_pos[axis]
            );
        }
        let got_yaw = dec_yaw.expect("retail yaw");
        let q_exp = quat_from_yaw(yaw);
        let q_got = quat_from_yaw(got_yaw);
        let dot = (q_exp[0] * q_got[0]
            + q_exp[1] * q_got[1]
            + q_exp[2] * q_got[2]
            + q_exp[3] * q_got[3])
            .abs();
        assert!(dot > 0.999 && (got_yaw - yaw).abs() < 0.02, "got={got_yaw} exp={yaw}");

        // Extra trailing bytes from older moves / script tail do not break Move 0 decoding.
        let mut extended = encoded.clone();
        extended.extend_from_slice(&[0xAA, 0xBB, 0xCC, 0x11, 0x22, 0x33, 0x44, 0x55, 0x66, 0x77, 0x88, 0x99]);
        assert_eq!(extended.len(), 47);
        let (ext_pos, ext_yaw) = decode_latest_move_pose(&extended).unwrap().unwrap();
        assert_eq!(ext_pos, dec_pos);
        assert_eq!(ext_yaw, dec_yaw);

        // Zero move_count or out-of-bounds coordinates return Ok(None) cleanly.
        let mut zero_count = encoded.clone();
        zero_count[8] = 0;
        assert_eq!(decode_latest_move_pose(&zero_count).unwrap(), None);

        let oob = encode_retail_latest_move_pose(1, 1, [-100.0, 10.0, 5000.0], [-100.0, 10.0, 5000.0], Some(0.5));
        assert_eq!(decode_latest_move_pose(&oob).unwrap(), None);
    }

    #[test]
    fn latest_move_pose_decodes_retail_25byte_dayz_player_move() {
        let pos = [12478.25f32, 11.4, 9395.6];
        let p1 = encode_retail_dayz_player_latest_move(0x0000_0001_0000_0004, 1, 142, pos);
        assert_eq!(p1.len(), 25);
        assert_eq!(decode_latest_move_pose(&p1).unwrap(), Some((pos, None)));
        assert_eq!(decode_latest_move_pos(&p1).unwrap(), Some(pos));

        // 2-move buffer: 9 + 16 * 2 = 41 bytes, Move 0 is still decoded cleanly.
        let mut p2 = encode_retail_dayz_player_latest_move(0x0000_0001_0000_0004, 2, 142, pos);
        p2.extend_from_slice(&[0u8; 16]);
        assert_eq!(p2.len(), 41);
        assert_eq!(decode_latest_move_pose(&p2).unwrap(), Some((pos, None)));

        // Bounds check rejects out-of-world coordinates cleanly.
        let oob = encode_retail_dayz_player_latest_move(1, 1, 1, [-10.0, 10.0, 9000.0]);
        assert_eq!(decode_latest_move_pose(&oob).unwrap(), None);
    }

    #[test]
    fn var_quantity_script_sync_matches_retail_per_class_layouts() {
        // Apple (Edible_Base + FoodStages): 22-bit mask, bit 18 set, 11-bit delta -> 33 bits -> 5 bytes.
        let apple_sync = encode_var_quantity_script_sync(62.5, 0.0, 125.0, true);
        assert_eq!(apple_sync.len(), 5);
        assert_eq!(apple_sync[0], 0x00);
        assert_eq!(apple_sync[1], 0x00);
        assert_eq!(apple_sync[2] & 0xFC, 0x20); // bit 18 = byte 2 bit 5 (0x20)
        let dec = decode_var_quantity_script_sync(&apple_sync, 0.0, 125.0, true).unwrap();
        assert_eq!(dec, Some(62.5));

        let zero_apple = encode_var_quantity_script_sync(0.0, 0.0, 125.0, true);
        assert_eq!(
            decode_var_quantity_script_sync(&zero_apple, 0.0, 125.0, true).unwrap(),
            Some(0.0)
        );

        // Opened can / SodaCan (Edible_Base without FoodStages): 18-bit mask, bit 15 set -> 30 bits -> 4 bytes.
        let soda_sync = encode_var_quantity_script_sync_for_layout(
            165.0,
            0.0,
            330.0,
            ItemNetSyncLayout::EdibleNoFoodStage,
        );
        assert_eq!(soda_sync.len(), 4);
        assert_eq!(soda_sync[1] & 0x01, 0x01); // bit 15 = byte 1 LSB (0x01)
        assert_eq!(
            decode_var_quantity_script_sync_for_layout(
                &soda_sync,
                0.0,
                330.0,
                ItemNetSyncLayout::EdibleNoFoodStage
            )
            .unwrap(),
            Some(165.0)
        );

        // Bottle_Base (WaterBottle / Canteen / Pot): 22-bit mask, bit 19 set, 14-bit delta -> 36 bits -> 5 bytes.
        let bottle_sync = encode_var_quantity_script_sync_for_layout(
            500.0,
            0.0,
            1000.0,
            ItemNetSyncLayout::BottleBase,
        );
        assert_eq!(bottle_sync.len(), 5);
        assert_eq!(bottle_sync[2] & 0xF0, 0x10); // bit 19 = byte 2 bit 4 (0x10)
        assert_eq!(
            decode_var_quantity_script_sync_for_layout(
                &bottle_sync,
                0.0,
                1000.0,
                ItemNetSyncLayout::BottleBase
            )
            .unwrap(),
            Some(500.0)
        );

        // Inventory_Base (BandageDressing 0..=4): 16-bit mask, bit 13 set, 6-bit delta -> 22 bits -> 3 bytes.
        let bandage_sync = encode_var_quantity_script_sync_for_layout(
            2.0,
            0.0,
            4.0,
            ItemNetSyncLayout::InventoryBase,
        );
        assert_eq!(bandage_sync.len(), 3);
        assert_eq!(bandage_sync[1] & 0x04, 0x04); // bit 13 = byte 1 bit 2 (0x04)
        assert_eq!(
            decode_var_quantity_script_sync_for_layout(
                &bandage_sync,
                0.0,
                4.0,
                ItemNetSyncLayout::InventoryBase
            )
            .unwrap(),
            Some(2.0)
        );
    }

    #[test]
    fn dayz_player_update_state_decodes_both_chunked_20_and_raw_18_bytes() {
        let pos = [6510.25, 12.5, 2405.75];
        let quat = quat_from_yaw(1.25);
        let raw = encode_dayz_player_update_state_array(pos, quat);
        assert_eq!(raw.len(), PLAYER_UPDATE_STATE_BYTES);
        let (dec_raw_pos, dec_raw_q) = decode_dayz_player_update_state(&raw).unwrap();
        assert_eq!(dec_raw_pos, pos);
        for (a, b) in dec_raw_q.iter().zip(quat.iter()) {
            assert!((a - b).abs() < 0.02);
        }

        let mut chunked = [0u8; 2 + PLAYER_UPDATE_STATE_BYTES];
        chunked[..2].copy_from_slice(&(PLAYER_UPDATE_STATE_BYTES as u16).to_le_bytes());
        chunked[2..].copy_from_slice(&raw);
        let (dec_chk_pos, dec_chk_q) = decode_dayz_player_update_state(&chunked).unwrap();
        assert_eq!(dec_chk_pos, pos);
        assert_eq!(dec_chk_q, dec_raw_q);

        // Multi-chunk 40B (`chunk0` + `chunk1`) must decode the latest chunk (`chunk1`).
        let pos2 = [7200.5, 45.25, 3100.75];
        let quat2 = quat_from_yaw(2.4);
        let raw2 = encode_dayz_player_update_state_array(pos2, quat2);
        let mut multi = Vec::with_capacity(40);
        multi.extend_from_slice(&chunked);
        multi.extend_from_slice(&(PLAYER_UPDATE_STATE_BYTES as u16).to_le_bytes());
        multi.extend_from_slice(&raw2);
        assert_eq!(multi.len(), 40);
        let (dec_multi_pos, dec_multi_q) = decode_dayz_player_update_state(&multi).unwrap();
        assert_eq!(dec_multi_pos, pos2);
        for (a, b) in dec_multi_q.iter().zip(quat2.iter()) {
            assert!((a - b).abs() < 0.02);
        }

        // Player bitstream with non-zero commands & dirty player_main.agr vars must decode pos cleanly.
        let mut w = MsbBitWriter::with_capacity_bytes(48);
        w.write_bits_msb(1, 8); // 1 cmd
        w.write_i32_le_bytes_msb(53);
        w.write_i32_le_bytes_msb(0);
        w.write_f32_le_bytes_msb(1.0);
        w.write_bits_msb(2, 6); // 2 dirty vars
        w.write_bits_msb(0, 6); // var 0 MovementSpeed (32b)
        w.write_f32_le_bytes_msb(2.5);
        w.write_bits_msb(9, 6); // var 9 Raised (1b)
        w.write_bits_msb(1, 1);
        write_anim_transform_tail(&mut w, Some(pos2), Some(2.4));
        w.write_bits_msb(0xFF, 8);
        w.write_bits_msb(0, 6);
        let dirty_bs = w.finish();
        let (dirty_pos, _) = decode_dayz_player_update_state(&dirty_bs).unwrap();
        assert_eq!(dirty_pos, pos2);

        // Malformed header (`chunk_len = 4 < 5`) must fail cleanly rather than falling through.
        let mut malformed = [0u8; 2 + PLAYER_UPDATE_STATE_BYTES];
        malformed[..2].copy_from_slice(&4u16.to_le_bytes());
        malformed[2..].copy_from_slice(&raw);
        assert_eq!(
            decode_dayz_player_update_state(&malformed),
            Err(WireError::InvalidCount(4))
        );

        // Truncated / oversized chunk length must fail cleanly.
        let mut oversized = [0u8; 2 + PLAYER_UPDATE_STATE_BYTES];
        oversized[..2].copy_from_slice(&50u16.to_le_bytes());
        oversized[2..].copy_from_slice(&raw);
        assert_eq!(
            decode_dayz_player_update_state(&oversized),
            Err(WireError::Truncated)
        );
    }

    #[test]
    fn fireplace_and_base_building_script_sync_pack_msb_dirty_masks() {
        // Retail `[Bools | Ints | Floats]` FireplaceBase (25 vars): bools 6..=11 first, then m_FireState 20 (4b).
        let fp_bytes = encode_fireplace_script_sync(4, true, true, false, true, false, false);
        let mut fp_r = MsbBitReader::new(&fp_bytes);
        let mut fp_bits = Vec::with_capacity(FIREPLACE_NET_SYNC_VAR_COUNT);
        for _ in 0..FIREPLACE_NET_SYNC_VAR_COUNT {
            fp_bits.push(fp_r.read_bits_msb(1).unwrap());
        }
        assert_eq!(&fp_bits[6..=11], &[1, 1, 1, 1, 1, 1]);
        assert_eq!(fp_bits[20], 1);
        assert_eq!(fp_r.read_bits_msb(1).unwrap(), 1); // m_IsBurning
        assert_eq!(fp_r.read_bits_msb(1).unwrap(), 1); // m_HasAshes
        assert_eq!(fp_r.read_bits_msb(1).unwrap(), 0); // m_IsOven
        assert_eq!(fp_r.read_bits_msb(1).unwrap(), 1); // m_HasStoneCircle
        assert_eq!(fp_r.read_bits_msb(1).unwrap(), 0); // m_RoofAbove
        assert_eq!(fp_r.read_bits_msb(1).unwrap(), 0); // m_NoIgnite
        assert_eq!(fp_r.read_bits_msb(4).unwrap(), 3); // fire_state 4 -> 4-1 = 3

        // Retail Fence (26 vars): bools 5..=6 (m_HasBase, m_IsOpened) FIRST, then LE ints 18..=23.
        let fence_bytes = encode_fence_script_sync(0x89, 0, 0, 7, 1, 2, true, true);
        let mut fn_r = MsbBitReader::new(&fence_bytes);
        let mut fn_bits = Vec::with_capacity(FENCE_NET_SYNC_VAR_COUNT);
        for _ in 0..FENCE_NET_SYNC_VAR_COUNT {
            fn_bits.push(fn_r.read_bits_msb(1).unwrap());
        }
        assert_eq!(&fn_bits[5..=6], &[1, 1]);
        assert_eq!(&fn_bits[18..=23], &[1, 1, 1, 1, 1, 1]);
        assert_eq!(fn_r.read_bits_msb(1).unwrap(), 1); // m_HasBase
        assert_eq!(fn_r.read_bits_msb(1).unwrap(), 1); // m_IsOpened
        let read_le = |rd: &mut MsbBitReader<'_>| -> i32 {
            let b = [
                rd.read_bits_msb(8).unwrap() as u8,
                rd.read_bits_msb(8).unwrap() as u8,
                rd.read_bits_msb(8).unwrap() as u8,
                rd.read_bits_msb(8).unwrap() as u8,
            ];
            i32::from_le_bytes(b)
        };
        assert_eq!(read_le(&mut fn_r), 0x89);
        assert_eq!(read_le(&mut fn_r), 0);
        assert_eq!(read_le(&mut fn_r), 0);
        assert_eq!(read_le(&mut fn_r), 7);
        assert_eq!(read_le(&mut fn_r), 1);
        assert_eq!(read_le(&mut fn_r), 2);
    }

    #[test]
    fn car_and_boat_script_netsync_bit_layout() {
        // Retail CarScript (9 vars): Bools 1..=4 FIRST, Ints 6..=8 SECOND.
        let car_bytes = encode_car_script_sync(2, 5, 1, true, false, true, false);
        assert_eq!(car_bytes.len(), 3);
        let mut cr = MsbBitReader::new(&car_bytes);
        let mut car_bits = Vec::with_capacity(CAR_SCRIPT_NET_SYNC_VAR_COUNT);
        for _ in 0..CAR_SCRIPT_NET_SYNC_VAR_COUNT {
            car_bits.push(cr.read_bits_msb(1).unwrap());
        }
        assert_eq!(&car_bits[1..=4], &[1, 1, 1, 1]);
        assert_eq!(&car_bits[6..=8], &[1, 1, 1]);
        assert_eq!(cr.read_bits_msb(1).unwrap(), 0); // engine_zone_hit
        assert_eq!(cr.read_bits_msb(1).unwrap(), 1); // brakes_pressed
        assert_eq!(cr.read_bits_msb(1).unwrap(), 0); // crash_light
        assert_eq!(cr.read_bits_msb(1).unwrap(), 1); // crash_heavy
        assert_eq!(cr.read_bits_msb(2).unwrap(), 2); // horn_mode
        assert_eq!(cr.read_bits_msb(3).unwrap(), 5); // engine_sound_state
        assert_eq!(cr.read_bits_msb(2).unwrap(), 1); // car_horn_state

        // Retail BoatScript (7 vars): Bools 1..=5.
        let boat_bytes = encode_boat_script_sync(true, true, false, true, false);
        assert_eq!(boat_bytes.len(), 2);
        let mut br = MsbBitReader::new(&boat_bytes);
        let mut boat_bits = Vec::with_capacity(BOAT_SCRIPT_NET_SYNC_VAR_COUNT);
        for _ in 0..BOAT_SCRIPT_NET_SYNC_VAR_COUNT {
            boat_bits.push(br.read_bits_msb(1).unwrap());
        }
        assert_eq!(&boat_bits[1..=5], &[1, 1, 1, 1, 1]);
        assert_eq!(br.read_bits_msb(1).unwrap(), 0); // engine_zone_hit
        assert_eq!(br.read_bits_msb(1).unwrap(), 1); // stop_no_fuel
        assert_eq!(br.read_bits_msb(1).unwrap(), 1); // push_boat
        assert_eq!(br.read_bits_msb(1).unwrap(), 0); // impact_light
        assert_eq!(br.read_bits_msb(1).unwrap(), 1); // impact_heavy
    }

    #[test]
    fn energy_manager_script_netsync_bit_layouts() {
        // Retail `[Bools | Ints | Floats]`: Bools 0..=1 FIRST, then LE int 18, then floats 19, 20.
        let rf = encode_roadflare_script_sync(2, true, true, 1200.0, 15.5);
        let mut r = MsbBitReader::new(&rf);
        let mut bits = Vec::with_capacity(ROADFLARE_NET_SYNC_VAR_COUNT);
        for _ in 0..ROADFLARE_NET_SYNC_VAR_COUNT {
            bits.push(r.read_bits_msb(1).unwrap());
        }
        assert_eq!(bits[0], 1);
        assert_eq!(bits[1], 1);
        assert_eq!(bits[18], 1);
        assert_eq!(bits[19], 1);
        assert_eq!(bits[20], 1);
        assert_eq!(r.read_bits_msb(1).unwrap(), 1);
        assert_eq!(r.read_bits_msb(1).unwrap(), 1);
        let int_le = [
            r.read_bits_msb(8).unwrap() as u8,
            r.read_bits_msb(8).unwrap() as u8,
            r.read_bits_msb(8).unwrap() as u8,
            r.read_bits_msb(8).unwrap() as u8,
        ];
        assert_eq!(i32::from_le_bytes(int_le), 2);
        let flt_le = [
            r.read_bits_msb(8).unwrap() as u8,
            r.read_bits_msb(8).unwrap() as u8,
            r.read_bits_msb(8).unwrap() as u8,
            r.read_bits_msb(8).unwrap() as u8,
        ];
        assert!((f32::from_le_bytes(flt_le) - 1200.0).abs() < 1e-4);
        assert_eq!(r.read_bits_msb(8).unwrap(), 155);

        let cl = encode_chemlight_script_sync(10, true, true, 10800.0, 99.5);
        let mut cr = MsbBitReader::new(&cl);
        for i in 0..CHEMLIGHT_NET_SYNC_VAR_COUNT {
            let b = cr.read_bits_msb(1).unwrap();
            assert_eq!(b, u32::from(matches!(i, 0 | 1 | 18 | 19 | 20)));
        }
        assert_eq!(cr.read_bits_msb(1).unwrap(), 1);
        assert_eq!(cr.read_bits_msb(1).unwrap(), 1);
        let eff_le = [
            cr.read_bits_msb(8).unwrap() as u8,
            cr.read_bits_msb(8).unwrap() as u8,
            cr.read_bits_msb(8).unwrap() as u8,
            cr.read_bits_msb(8).unwrap() as u8,
        ];
        assert_eq!(i32::from_le_bytes(eff_le), 10);
        let _ = (
            cr.read_bits_msb(8).unwrap(),
            cr.read_bits_msb(8).unwrap(),
            cr.read_bits_msb(8).unwrap(),
            cr.read_bits_msb(8).unwrap(),
        );
        assert_eq!(cr.read_bits_msb(10).unwrap(), 995);

        let hp = encode_heatpack_script_sync(true, true, 1200.0);
        let mut hr = MsbBitReader::new(&hp);
        for i in 0..HEATPACK_NET_SYNC_VAR_COUNT {
            assert_eq!(hr.read_bits_msb(1).unwrap(), u32::from(i == 0 || i == 1 || i == 19));
        }

        let em = encode_energy_manager_script_sync(false, true, 50.0);
        let mut er = MsbBitReader::new(&em);
        for i in 0..ENERGY_ITEM_NO_QTY_NET_SYNC_VAR_COUNT {
            assert_eq!(er.read_bits_msb(1).unwrap(), u32::from(i == 0 || i == 1 || i == 18));
        }
    }

    #[test]
    fn array_decoders_reject_oversized_counts_without_preallocation() {
        // Malformed varint claiming count=65_000 when only 2 bytes remain must fail immediately.
        let payload = [0xE8, 0xFB, 0x03, 0x01, 0x02];
        let mut rd = WireReader::new(&payload);
        assert_eq!(rd.read_int_array(0), Err(WireError::Truncated));

        let mut rd2 = WireReader::new(&payload);
        assert_eq!(rd2.read_network_id_array(0), Err(WireError::Truncated));

        // Varint > MAX_ARRAY_LEN (65_536) is rejected as InvalidCount.
        let too_many = [0x81, 0x80, 0x04, 0x00];
        let mut rd3 = WireReader::new(&too_many);
        assert_eq!(rd3.read_uleb128_usize(), Err(WireError::InvalidCount(65_537)));
    }

    #[test]
    fn zombie_script_netsync_bit_layout_and_round_trip() {
        let sync = encode_zombie_script_sync(ZOMBIE_MIND_STATE_CHASE, Some(275), Some(false));
        assert_eq!(decode_zombie_script_sync(&sync).unwrap(), (Some(false), Some(3), Some(275)));

        let dead = encode_zombie_script_sync(ZOMBIE_MIND_STATE_DEAD, None, None);
        assert_eq!(decode_zombie_script_sync(&dead).unwrap(), (None, Some(-1), None));

        // Exact dirty mask `[0, 0, 0, 0, 1, 1, 0, 0]` (bits 4=m_MindState, 5=m_OrientationSynced) + 3b + 9b = 20 bits = 3 bytes
        let calm = encode_zombie_script_sync(ZOMBIE_MIND_STATE_CALM, Some(90), None);
        assert_eq!(calm.len(), 3);
        let mut r = MsbBitReader::new(&calm);
        let mask: Vec<u32> = (0..ZOMBIE_NET_SYNC_VAR_COUNT)
            .map(|_| r.read_bits_msb(1).unwrap())
            .collect();
        assert_eq!(mask, vec![0, 0, 0, 0, 1, 1, 0, 0]);
        assert_eq!(r.read_bits_msb(3).unwrap(), 1); // CALM(0) + 1 = 1
        assert_eq!(r.read_bits_msb(9).unwrap(), 90);
    }

    #[test]
    fn creature_update_state_inline_lod_override_matches_retail_0x140b71850() {
        for lod in 0u8..=4u8 {
            let state = InfectedUpdateState {
                lod_override: Some(lod),
                movement_speed: 3.0,
                movement_direction_deg: 0.0,
                ..Default::default()
            };
            let pos = [13000.5f32, 6.04, 8212.25];
            let enc = encode_infected_update_state_with_transform(&state, Some(pos), Some(1.2));
            // Verify leading 5 bits of chunk payload: [bit0=1][3b lod MSB][bit4=0].
            let mut r = MsbBitReader::new(&enc[2..]);
            assert_eq!(r.read_bits_msb(1).unwrap(), 1);
            assert_eq!(r.read_bits_msb(3).unwrap(), u32::from(lod));
            assert_eq!(r.read_bits_msb(1).unwrap(), 0);

            let (dec, dec_pos, dec_yaw) =
                decode_infected_update_state_with_transform(&enc).expect("decode lod override");
            assert_eq!(dec.lod_override, Some(lod));
            assert!((dec.movement_speed - 3.0).abs() < 1e-6);
            assert_eq!(dec_pos, Some(pos));
            assert!(dec_yaw.is_some());
        }
    }

    #[test]
    fn zombie_script_netsync_with_movement_speed_bit7_round_trips() {
        let enc = encode_zombie_script_sync_with_speed(
            ZOMBIE_MIND_STATE_CHASE,
            Some(180),
            None,
            Some(3.0),
        );
        let (crawl, mind, ori, spd) = decode_zombie_script_sync_with_speed(&enc).unwrap();
        assert_eq!(crawl, None);
        assert_eq!(mind, Some(ZOMBIE_MIND_STATE_CHASE));
        assert_eq!(ori, Some(180));
        assert!((spd.unwrap() - 3.0).abs() < 1e-5);
    }

    #[test]
    fn car_boat_script_sync_and_matrix3_stack_packers_match_reference_bit_for_bit() {
        // Exhaustively verify all 1,536 valid + out-of-range clamped car script sync combinations.
        for hm in [-1, 0, 1, 2, 3, 5] {
            for ess in [-1, 0, 1, 3, 4, 7, 9] {
                for chs in [-1, 0, 1, 2, 4] {
                    for flags in 0..16u8 {
                        let engine_zone_hit = (flags & 1) != 0;
                        let brakes_pressed = (flags & 2) != 0;
                        let crash_light = (flags & 4) != 0;
                        let crash_heavy = (flags & 8) != 0;

                        let mut w = MsbBitWriter::with_capacity_bytes(3);
                        for bit_idx in 0..CAR_SCRIPT_NET_SYNC_VAR_COUNT {
                            let dirty = (1..=4).contains(&bit_idx) || (6..=8).contains(&bit_idx);
                            w.write_bits_msb(u32::from(dirty), 1);
                        }
                        w.write_bits_msb(u32::from(engine_zone_hit), 1);
                        w.write_bits_msb(u32::from(brakes_pressed), 1);
                        w.write_bits_msb(u32::from(crash_light), 1);
                        w.write_bits_msb(u32::from(crash_heavy), 1);
                        w.write_bits_msb(hm.clamp(0, 3) as u32, 2);
                        w.write_bits_msb(ess.clamp(0, 7) as u32, 3);
                        w.write_bits_msb(chs.clamp(0, 2) as u32, 2);
                        let expected = w.finish();
                        let actual = encode_car_script_sync(
                            hm,
                            ess,
                            chs,
                            brakes_pressed,
                            crash_light,
                            crash_heavy,
                            engine_zone_hit,
                        );
                        assert_eq!(actual, expected);
                    }
                }
            }
        }

        // Exhaustively verify all 32 boat script sync combinations.
        for flags in 0..32u8 {
            let engine_zone_hit = (flags & 1) != 0;
            let stop_no_fuel = (flags & 2) != 0;
            let push_boat = (flags & 4) != 0;
            let impact_light = (flags & 8) != 0;
            let impact_heavy = (flags & 16) != 0;

            let mut w = MsbBitWriter::with_capacity_bytes(2);
            for bit_idx in 0..BOAT_SCRIPT_NET_SYNC_VAR_COUNT {
                let dirty = (1..=5).contains(&bit_idx);
                w.write_bits_msb(u32::from(dirty), 1);
            }
            for b in [
                engine_zone_hit,
                stop_no_fuel,
                push_boat,
                impact_light,
                impact_heavy,
            ] {
                w.write_bits_msb(u32::from(b), 1);
            }
            let expected = w.finish();
            let actual = encode_boat_script_sync(
                stop_no_fuel,
                push_boat,
                impact_light,
                impact_heavy,
                engine_zone_hit,
            );
            assert_eq!(actual, expected);
        }

        // Verify pack_float_fmt4 and pack_matrix3_fmt12 match write_float / write_matrix3 exactly.
        for v in [0.0f32, 0.05, 0.25, 0.5, 0.999, 1.0, -0.5, 2.5] {
            let mut ref_buf = Vec::new();
            write_float(&mut ref_buf, v, 4).unwrap();
            assert_eq!(vec![pack_float_fmt4(v).unwrap()], ref_buf);
        }
        assert!(pack_float_fmt4(f32::NAN).is_err());
        assert!(pack_float_fmt4(f32::INFINITY).is_err());

        for deg in (-180..=180).step_by(15) {
            let yaw = (deg as f32).to_radians();
            let (s, c) = yaw.sin_cos();
            let mat = [c, 0.0, -s, 0.0, 1.0, 0.0, s, 0.0, c];
            let mut ref_buf = Vec::new();
            write_matrix3(&mut ref_buf, mat, 12).unwrap();
            assert_eq!(pack_matrix3_fmt12(&mat).unwrap().as_slice(), ref_buf.as_slice());
        }
        assert_eq!(pack_matrix3_fmt12(&[0.0; 9]).unwrap(), [0u8; 10]);
        assert!(pack_matrix3_fmt12(&[f32::NAN; 9]).is_err());
    }

    #[test]
    fn params_writer_bool_uses_retail_fixint_and_reader_accepts_legacy_and_int() {
        let mut pw = ParamsWriter::new();
        pw.write_bool(false);
        pw.write_bool(true);
        assert_eq!(pw.as_bytes(), &[0x00, 0x01]);

        let mut pr = ParamsReader::new(pw.as_bytes());
        assert!(!pr.read_bool().unwrap());
        assert!(pr.read_bool().unwrap());
        assert!(pr.is_empty());

        let mut legacy = ParamsReader::new(&[0xC2, 0xC3, 0x05, 0xD0, 0xFF]);
        assert!(!legacy.read_bool().unwrap());
        assert!(legacy.read_bool().unwrap());
        assert!(legacy.read_bool().unwrap());
        assert!(legacy.read_bool().unwrap());
        assert!(legacy.is_empty());

        let mut bad = ParamsReader::new(&[0xC7]);
        assert_eq!(bad.read_bool(), Err(WireError::UnsupportedFormat(0xC7)));
    }

    #[test]
    fn barrel_script_sync_sets_takeable_and_opened_bits() {
        // 22-bit mask (4 and 6 set) + 2 bool values = 24 bits = 3 bytes exact.
        // Bits: 0..22 -> byte 0: 00001010 (0x0A), byte 1: 0, byte 2: 000000 | takeable(0), opened(1) -> 0x01.
        let open_bytes = encode_barrel_script_sync(true, false);
        assert_eq!(open_bytes, vec![0x0A, 0x00, 0x01]);
        let closed_bytes = encode_barrel_script_sync(false, true);
        assert_eq!(closed_bytes, vec![0x0A, 0x00, 0x02]);

        // 29-bit mask (4 and 12 set) + 2 bool values = 31 bits = 4 bytes.
        // Byte 0: 0x08 (bit 4), Byte 1: 0x08 (bit 12), Byte 2: 0x00, Byte 3 top bits: 00000 + takeable, opened << 1.
        let holes_open = encode_barrel_holes_script_sync(true, false);
        assert_eq!(holes_open, vec![0x08, 0x08, 0x00, 0x02]);
        let holes_closed = encode_barrel_holes_script_sync(false, true);
        assert_eq!(holes_closed, vec![0x08, 0x08, 0x00, 0x04]);
    }

    #[test]
    fn pooled_rstring_fmt2_and_fmt3_decode_from_pool_and_inline() {
        let mut rd_inline = WireReader::new(b"\x00inline\x00");
        assert_eq!(read_rstring(&mut rd_inline, 2).unwrap(), "inline");

        let mut rd_pool = WireReader::new(b"\x02");
        assert_eq!(
            read_rstring_pooled(&mut rd_pool, 3, &["alpha", "beta"]).unwrap(),
            "beta"
        );

        let mut rd_fallback = WireReader::new(b"\x04");
        assert_eq!(read_rstring(&mut rd_fallback, 2).unwrap(), "<pool:4>");
    }

    #[test]
    fn matrix3_from_quat_round_trips_unit_quaternions() {
        let cases = [
            [0.0f32, 0.0, 0.0, 1.0],
            quat_from_yaw(std::f32::consts::FRAC_PI_2),
            quat_from_yaw(-2.1),
            [0.18257418, -0.36514837, 0.5477226, 0.73029673],
        ];
        for q in cases {
            let m = matrix3_from_quat(q);
            let q2 = quat_from_matrix3(&m);
            let dot = (q[0] * q2[0] + q[1] * q2[1] + q[2] * q2[2] + q[3] * q2[3]).abs();
            assert!((dot - 1.0).abs() < 1e-5, "q={q:?} m={m:?} q2={q2:?} dot={dot}");
        }
        assert_eq!(
            matrix3_from_quat([0.0, 0.0, 0.0, 0.0]),
            [1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0]
        );
    }

    #[test]
    fn dayz_player_initial_state_enables_auto_anim_inst_update_bit() {
        let pos = [8706.16f32, 6.91, 2411.05];
        let quat = quat_from_yaw(0.75);
        let init = encode_dayz_player_initial_state_array(pos, quat);
        assert_eq!(init[168], 0x01);
        let (dec_pos, dec_quat) = decode_dayz_player_initial_state(&init).unwrap();
        assert_eq!(dec_pos, pos);
        for (i, (&got, &want)) in dec_quat.iter().zip(quat.iter()).enumerate() {
            assert!((got - want).abs() < 1e-6, "quat[{i}]={got} vs {want}");
        }
    }

    #[test]
    fn player_bleeding_bits_script_sync_roundtrip() {
        for bits in [0i32, 0x08, 0x18, 0x07F8] {
            let encoded = encode_player_bleeding_bits_script_sync(bits);
            assert_eq!(
                decode_player_bleeding_bits_script_sync(&encoded).unwrap(),
                Some(bits)
            );
        }
    }
}
