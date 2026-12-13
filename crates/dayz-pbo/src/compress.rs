//! Bounded pure-Rust decompression for DayZ `.423` `SegmentedData` payloads.
//!
//! Supports `Raw (0)`, `Lzo1x (1)`, `Lz4 (2)` block format, and `Zlib (3)`
//! (RFC 1950 + RFC 1951 stored/fixed/dynamic Huffman + Adler-32), strictly
//! bounded against `MAX_PBO_DECOMPRESSED_LEN` to prevent memory exhaustion.

use crate::wire::{CompressionType, MAX_PBO_DECOMPRESSED_LEN, SegmentedDataError};

/// Decompresses a completed `SegmentedData` payload up to `MAX_PBO_DECOMPRESSED_LEN`.
pub fn decompress_segmented_payload(
    compression: CompressionType,
    src: &[u8],
    expected_len: usize,
) -> Result<Vec<u8>, SegmentedDataError> {
    if expected_len > MAX_PBO_DECOMPRESSED_LEN {
        return Err(SegmentedDataError::PayloadTooLarge);
    }
    match compression {
        CompressionType::Raw => {
            if src.len() != expected_len {
                return Err(SegmentedDataError::DecompressionFailed);
            }
            Ok(src.to_vec())
        }
        CompressionType::Lzo1x => decompress_lzo1x(src, expected_len),
        CompressionType::Lz4 => decompress_lz4_block(src, expected_len),
        CompressionType::Zlib => decompress_zlib(src, expected_len),
    }
}

#[inline]
fn copy_match(
    out: &mut Vec<u8>,
    dist: usize,
    len: usize,
    max_len: usize,
) -> Result<(), SegmentedDataError> {
    let cur_len = out.len();
    if dist == 0 || dist > cur_len {
        return Err(SegmentedDataError::DecompressionFailed);
    }
    let end = cur_len
        .checked_add(len)
        .ok_or(SegmentedDataError::DecompressionFailed)?;
    if end > max_len {
        return Err(SegmentedDataError::DecompressionFailed);
    }
    if len == 0 {
        return Ok(());
    }
    if dist >= len {
        let start = cur_len - dist;
        out.extend_from_within(start..start + len);
    } else if dist == 1 {
        let byte = out[cur_len - 1];
        out.resize(end, byte);
    } else {
        // Overlapping match (dist < len): power-of-2 doubling copies from fixed base `cur_len - dist`.
        let base = cur_len - dist;
        let mut copied = 0usize;
        let mut avail = dist;
        while copied < len {
            let chunk = (len - copied).min(avail);
            out.extend_from_within(base..base + chunk);
            copied += chunk;
            avail += chunk;
        }
    }
    Ok(())
}

#[inline]
fn copy_literals(
    src: &[u8],
    ip: &mut usize,
    out: &mut Vec<u8>,
    len: usize,
    max_len: usize,
) -> Result<(), SegmentedDataError> {
    let in_end = ip
        .checked_add(len)
        .ok_or(SegmentedDataError::DecompressionFailed)?;
    let slice = src
        .get(*ip..in_end)
        .ok_or(SegmentedDataError::DecompressionFailed)?;
    let out_end = out
        .len()
        .checked_add(len)
        .ok_or(SegmentedDataError::DecompressionFailed)?;
    if out_end > max_len {
        return Err(SegmentedDataError::DecompressionFailed);
    }
    out.extend_from_slice(slice);
    *ip = in_end;
    Ok(())
}

#[inline]
fn read_byte(src: &[u8], ip: &mut usize) -> Result<u8, SegmentedDataError> {
    let b = *src
        .get(*ip)
        .ok_or(SegmentedDataError::DecompressionFailed)?;
    *ip += 1;
    Ok(b)
}

#[inline]
fn read_ext_len(
    src: &[u8],
    ip: &mut usize,
    base: usize,
    max_len: usize,
) -> Result<usize, SegmentedDataError> {
    let mut len = base;
    loop {
        let b = read_byte(src, ip)?;
        if b == 0 {
            len = len
                .checked_add(255)
                .ok_or(SegmentedDataError::DecompressionFailed)?;
            if len > max_len {
                return Err(SegmentedDataError::DecompressionFailed);
            }
        } else {
            len = len
                .checked_add(b as usize)
                .ok_or(SegmentedDataError::DecompressionFailed)?;
            if len > max_len {
                return Err(SegmentedDataError::DecompressionFailed);
            }
            return Ok(len);
        }
    }
}

/// Bounded pure-Rust `LZO1X` decompressor matching `lzo1x_decompress_safe`.
pub fn decompress_lzo1x(src: &[u8], expected_len: usize) -> Result<Vec<u8>, SegmentedDataError> {
    if expected_len > MAX_PBO_DECOMPRESSED_LEN {
        return Err(SegmentedDataError::PayloadTooLarge);
    }
    if src.is_empty() {
        return if expected_len == 0 {
            Ok(Vec::new())
        } else {
            Err(SegmentedDataError::DecompressionFailed)
        };
    }

    let mut ip = 0usize;
    let mut out = Vec::with_capacity(expected_len.min(64 * 1024));
    let mut t = read_byte(src, &mut ip)? as usize;

    #[derive(Clone, Copy)]
    enum Phase {
        Outer,
        FirstLiteralRun,
        MatchLoop(usize),
    }

    let mut phase = if t > 17 {
        let lit = t - 17;
        copy_literals(src, &mut ip, &mut out, lit, expected_len)?;
        if lit < 4 {
            t = read_byte(src, &mut ip)? as usize;
            Phase::MatchLoop(t)
        } else {
            Phase::FirstLiteralRun
        }
    } else {
        // Rewind so Outer handles initial `t <= 17` cleanly.
        ip = 0;
        Phase::Outer
    };

    'main: loop {
        match phase {
            Phase::Outer => {
                t = read_byte(src, &mut ip)? as usize;
                if t >= 16 {
                    phase = Phase::MatchLoop(t);
                    continue;
                }
                let lit = if t == 0 {
                    read_ext_len(src, &mut ip, 15, expected_len)?
                } else {
                    t
                };
                copy_literals(src, &mut ip, &mut out, lit + 3, expected_len)?;
                phase = Phase::FirstLiteralRun;
            }
            Phase::FirstLiteralRun => {
                t = read_byte(src, &mut ip)? as usize;
                if t >= 16 {
                    phase = Phase::MatchLoop(t);
                    continue;
                }
                let b1 = read_byte(src, &mut ip)? as usize;
                let dist = 1 + 0x0800 + (t >> 2) + (b1 << 2);
                copy_match(&mut out, dist, 3, expected_len)?;
                let trail = t & 0x03;
                if trail == 0 {
                    phase = Phase::Outer;
                } else {
                    copy_literals(src, &mut ip, &mut out, trail, expected_len)?;
                    t = read_byte(src, &mut ip)? as usize;
                    phase = Phase::MatchLoop(t);
                }
            }
            Phase::MatchLoop(cur_t) => {
                let (dist, len, trail) = if cur_t >= 64 {
                    let b1 = read_byte(src, &mut ip)? as usize;
                    let dist = 1 + ((cur_t >> 2) & 0x07) + (b1 << 3);
                    let len = (cur_t >> 5) + 1;
                    (dist, len, cur_t & 0x03)
                } else if cur_t >= 32 {
                    let raw_len = cur_t & 31;
                    let len = if raw_len == 0 {
                        read_ext_len(src, &mut ip, 31, expected_len)?
                    } else {
                        raw_len
                    };
                    let b0 = read_byte(src, &mut ip)? as usize;
                    let b1 = read_byte(src, &mut ip)? as usize;
                    let dist = 1 + ((b0 >> 2) | (b1 << 6));
                    (dist, len + 2, b0 & 0x03)
                } else if cur_t >= 16 {
                    let high_bit = (cur_t & 8) << 11;
                    let raw_len = cur_t & 7;
                    let len = if raw_len == 0 {
                        read_ext_len(src, &mut ip, 7, expected_len)?
                    } else {
                        raw_len
                    };
                    let b0 = read_byte(src, &mut ip)? as usize;
                    let b1 = read_byte(src, &mut ip)? as usize;
                    let offset = high_bit | (b0 >> 2) | (b1 << 6);
                    if offset == 0 {
                        break 'main;
                    }
                    let dist = 0x4000 + offset;
                    (dist, len + 2, b0 & 0x03)
                } else {
                    let b1 = read_byte(src, &mut ip)? as usize;
                    let dist = 1 + (cur_t >> 2) + (b1 << 2);
                    (dist, 2, cur_t & 0x03)
                };

                copy_match(&mut out, dist, len, expected_len)?;
                if trail == 0 {
                    phase = Phase::Outer;
                } else {
                    copy_literals(src, &mut ip, &mut out, trail, expected_len)?;
                    let next_t = read_byte(src, &mut ip)? as usize;
                    phase = Phase::MatchLoop(next_t);
                }
            }
        }
    }

    if ip != src.len() || out.len() != expected_len {
        return Err(SegmentedDataError::DecompressionFailed);
    }
    Ok(out)
}

/// Bounded pure-Rust `LZ4` block decompressor (`LZ4_decompress_safe`).
pub fn decompress_lz4_block(
    src: &[u8],
    expected_len: usize,
) -> Result<Vec<u8>, SegmentedDataError> {
    if expected_len > MAX_PBO_DECOMPRESSED_LEN {
        return Err(SegmentedDataError::PayloadTooLarge);
    }
    if src.is_empty() {
        return if expected_len == 0 {
            Ok(Vec::new())
        } else {
            Err(SegmentedDataError::DecompressionFailed)
        };
    }

    let mut ip = 0usize;
    let mut out = Vec::with_capacity(expected_len.min(64 * 1024));
    while ip < src.len() {
        let token = read_byte(src, &mut ip)?;
        let mut lit_len = (token >> 4) as usize;
        if lit_len == 15 {
            loop {
                let extra = read_byte(src, &mut ip)? as usize;
                lit_len = lit_len
                    .checked_add(extra)
                    .ok_or(SegmentedDataError::DecompressionFailed)?;
                if lit_len > expected_len {
                    return Err(SegmentedDataError::DecompressionFailed);
                }
                if extra != 255 {
                    break;
                }
            }
        }
        copy_literals(src, &mut ip, &mut out, lit_len, expected_len)?;
        if ip == src.len() {
            break;
        }
        let b0 = read_byte(src, &mut ip)?;
        let b1 = read_byte(src, &mut ip)?;
        let dist = u16::from_le_bytes([b0, b1]) as usize;
        let mut match_len = ((token & 0x0F) as usize) + 4;
        if (token & 0x0F) == 15 {
            loop {
                let extra = read_byte(src, &mut ip)? as usize;
                match_len = match_len
                    .checked_add(extra)
                    .ok_or(SegmentedDataError::DecompressionFailed)?;
                if match_len > expected_len {
                    return Err(SegmentedDataError::DecompressionFailed);
                }
                if extra != 255 {
                    break;
                }
            }
        }
        copy_match(&mut out, dist, match_len, expected_len)?;
    }

    if ip != src.len() || out.len() != expected_len {
        return Err(SegmentedDataError::DecompressionFailed);
    }
    Ok(out)
}

/// Bounded pure-Rust `Zlib` (`RFC 1950` + `RFC 1951` + `Adler-32`) decompressor.
pub fn decompress_zlib(src: &[u8], expected_len: usize) -> Result<Vec<u8>, SegmentedDataError> {
    if expected_len > MAX_PBO_DECOMPRESSED_LEN {
        return Err(SegmentedDataError::PayloadTooLarge);
    }
    if src.len() < 6 {
        return Err(SegmentedDataError::DecompressionFailed);
    }
    let cmf = src[0];
    let flg = src[1];
    if (cmf & 0x0F) != 8 || (cmf >> 4) > 7 || (flg & 0x20) != 0 {
        return Err(SegmentedDataError::DecompressionFailed);
    }
    if ((u16::from(cmf) * 256) + u16::from(flg)) % 31 != 0 {
        return Err(SegmentedDataError::DecompressionFailed);
    }

    let payload_and_adler = &src[2..];
    let mut reader = DeflateBitReader::new(payload_and_adler);
    let mut out = Vec::with_capacity(expected_len.min(64 * 1024));

    loop {
        let bfinal = reader.read_bits(1)?;
        let btype = reader.read_bits(2)?;
        match btype {
            0 => {
                reader.align_byte();
                let len = reader.read_u16_le()? as usize;
                let nlen = reader.read_u16_le()? as usize;
                if (len ^ nlen) != 0xFFFF {
                    return Err(SegmentedDataError::DecompressionFailed);
                }
                let raw = reader.read_bytes(len)?;
                let out_end = out
                    .len()
                    .checked_add(len)
                    .ok_or(SegmentedDataError::DecompressionFailed)?;
                if out_end > expected_len {
                    return Err(SegmentedDataError::DecompressionFailed);
                }
                out.extend_from_slice(raw);
            }
            1 => {
                let (lit_tree, dist_tree) = fixed_huffman_trees();
                decode_huffman_block(&mut reader, lit_tree, dist_tree, &mut out, expected_len)?;
            }
            2 => {
                let (lit_tree, dist_tree) = read_dynamic_huffman_trees(&mut reader)?;
                decode_huffman_block(&mut reader, &lit_tree, &dist_tree, &mut out, expected_len)?;
            }
            _ => return Err(SegmentedDataError::DecompressionFailed),
        }
        if bfinal == 1 {
            break;
        }
    }

    reader.align_byte();
    let trailer = reader.read_bytes(4)?;
    if !reader.is_at_end() || out.len() != expected_len {
        return Err(SegmentedDataError::DecompressionFailed);
    }
    let expected_adler = u32::from_be_bytes(trailer.try_into().unwrap());
    if adler32(&out) != expected_adler {
        return Err(SegmentedDataError::DecompressionFailed);
    }
    Ok(out)
}

fn adler32(data: &[u8]) -> u32 {
    const MOD_ADLER: u32 = 65521;
    // Largest n such that 255*n*(n+1)/2 + (n+1)*(MOD_ADLER-1) <= u32::MAX.
    const NMAX: usize = 5552;
    let mut a = 1u32;
    let mut b = 0u32;
    for chunk in data.chunks(NMAX) {
        for &byte in chunk {
            a += u32::from(byte);
            b += a;
        }
        a %= MOD_ADLER;
        b %= MOD_ADLER;
    }
    (b << 16) | a
}

struct DeflateBitReader<'a> {
    data: &'a [u8],
    byte_pos: usize,
    bit_buf: u64,
    bit_count: u8,
}

impl<'a> DeflateBitReader<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self {
            data,
            byte_pos: 0,
            bit_buf: 0,
            bit_count: 0,
        }
    }

    #[inline]
    fn refill(&mut self) {
        if self.bit_count <= 56 && self.data.len().saturating_sub(self.byte_pos) >= 8 {
            let word = u64::from_le_bytes(
                self.data[self.byte_pos..self.byte_pos + 8]
                    .try_into()
                    .unwrap(),
            );
            let free_bytes = ((64 - self.bit_count) >> 3) as usize;
            let free_bits = (free_bytes << 3) as u32;
            let masked = if free_bits == 64 {
                word
            } else {
                word & ((1u64 << free_bits) - 1)
            };
            self.bit_buf |= masked << self.bit_count;
            self.byte_pos += free_bytes;
            self.bit_count += free_bits as u8;
            return;
        }
        while self.bit_count <= 56 {
            let Some(&b) = self.data.get(self.byte_pos) else {
                break;
            };
            self.byte_pos += 1;
            self.bit_buf |= u64::from(b) << self.bit_count;
            self.bit_count += 8;
        }
    }

    #[inline]
    fn read_bits(&mut self, n: u8) -> Result<u32, SegmentedDataError> {
        if n == 0 {
            return Ok(0);
        }
        if self.bit_count < n {
            self.refill();
            if self.bit_count < n {
                return Err(SegmentedDataError::DecompressionFailed);
            }
        }
        let mask = (1u64 << n) - 1;
        let val = (self.bit_buf & mask) as u32;
        self.bit_buf >>= n;
        self.bit_count -= n;
        Ok(val)
    }

    fn align_byte(&mut self) {
        let discard = self.bit_count & 7;
        if discard > 0 {
            self.bit_buf >>= discard;
            self.bit_count -= discard;
        }
        // Push unused full bytes back into byte_pos so slice reads work cleanly.
        let unused_bytes = (self.bit_count >> 3) as usize;
        self.byte_pos = self.byte_pos.saturating_sub(unused_bytes);
        self.bit_buf = 0;
        self.bit_count = 0;
    }

    fn read_u16_le(&mut self) -> Result<u16, SegmentedDataError> {
        let bytes = self.read_bytes(2)?;
        Ok(u16::from_le_bytes([bytes[0], bytes[1]]))
    }

    fn read_bytes(&mut self, len: usize) -> Result<&'a [u8], SegmentedDataError> {
        let end = self
            .byte_pos
            .checked_add(len)
            .ok_or(SegmentedDataError::DecompressionFailed)?;
        let slice = self
            .data
            .get(self.byte_pos..end)
            .ok_or(SegmentedDataError::DecompressionFailed)?;
        self.byte_pos = end;
        Ok(slice)
    }

    fn is_at_end(&self) -> bool {
        self.byte_pos == self.data.len()
    }
}

const MAX_HUFFMAN_BITS: usize = 15;
const HUFFMAN_FAST_BITS: usize = 9;
const HUFFMAN_FAST_SIZE: usize = 1 << HUFFMAN_FAST_BITS;
const HUFFMAN_FAST_MASK: u64 = (HUFFMAN_FAST_SIZE as u64) - 1;

struct HuffmanTree {
    fast_table: [u32; HUFFMAN_FAST_SIZE],
    counts: [u16; MAX_HUFFMAN_BITS + 1],
    symbols: Vec<u16>,
}

impl HuffmanTree {
    fn from_lengths(lengths: &[u8]) -> Result<Self, SegmentedDataError> {
        let mut counts = [0u16; MAX_HUFFMAN_BITS + 1];
        for &len in lengths {
            let l = len as usize;
            if l > MAX_HUFFMAN_BITS {
                return Err(SegmentedDataError::DecompressionFailed);
            }
            counts[l] += 1;
        }
        counts[0] = 0;

        let mut left = 1i32;
        for &count in &counts[1..] {
            left <<= 1;
            left -= i32::from(count);
            if left < 0 {
                return Err(SegmentedDataError::DecompressionFailed);
            }
        }

        let mut offsets = [0u16; MAX_HUFFMAN_BITS + 1];
        let mut next_code = [0u32; MAX_HUFFMAN_BITS + 1];
        let mut total = 0u16;
        let mut code = 0u32;
        for bits in 1..=MAX_HUFFMAN_BITS {
            offsets[bits] = total;
            total += counts[bits];
            code = (code + u32::from(counts[bits - 1])) << 1;
            next_code[bits] = code;
        }

        let mut fast_table = [0u32; HUFFMAN_FAST_SIZE];
        let mut symbols = vec![0u16; total as usize];
        for (sym, &len) in lengths.iter().enumerate() {
            if len != 0 {
                let l = len as usize;
                let dst = &mut offsets[l];
                symbols[*dst as usize] = sym as u16;
                *dst += 1;

                let c = next_code[l];
                next_code[l] = c + 1;
                if l <= HUFFMAN_FAST_BITS {
                    let rev = ((c as u16).reverse_bits() >> (16 - l)) as usize;
                    let step = 1usize << l;
                    let entry = ((sym as u32) << 8) | u32::from(len);
                    let mut idx = rev;
                    while idx < HUFFMAN_FAST_SIZE {
                        fast_table[idx] = entry;
                        idx += step;
                    }
                }
            }
        }
        Ok(Self {
            fast_table,
            counts,
            symbols,
        })
    }

    #[inline]
    fn decode(&self, reader: &mut DeflateBitReader<'_>) -> Result<u16, SegmentedDataError> {
        if reader.bit_count < MAX_HUFFMAN_BITS as u8 {
            reader.refill();
        }
        let entry = self.fast_table[(reader.bit_buf & HUFFMAN_FAST_MASK) as usize];
        let bits = (entry & 0xFF) as u8;
        if bits != 0 && reader.bit_count >= bits {
            reader.bit_buf >>= bits;
            reader.bit_count -= bits;
            return Ok((entry >> 8) as u16);
        }
        self.decode_slow(reader)
    }

    #[cold]
    fn decode_slow(&self, reader: &mut DeflateBitReader<'_>) -> Result<u16, SegmentedDataError> {
        let mut code = 0i32;
        let mut first = 0i32;
        let mut index = 0i32;
        for len in 1..=MAX_HUFFMAN_BITS {
            code |= reader.read_bits(1)? as i32;
            let count = i32::from(self.counts[len]);
            if code - count < first {
                let sym_idx = (index + (code - first)) as usize;
                return self
                    .symbols
                    .get(sym_idx)
                    .copied()
                    .ok_or(SegmentedDataError::DecompressionFailed);
            }
            index += count;
            first += count;
            first <<= 1;
            code <<= 1;
        }
        Err(SegmentedDataError::DecompressionFailed)
    }
}

fn fixed_huffman_trees() -> &'static (HuffmanTree, HuffmanTree) {
    static FIXED: std::sync::OnceLock<(HuffmanTree, HuffmanTree)> = std::sync::OnceLock::new();
    FIXED.get_or_init(|| {
        let mut lit_lens = [0u8; 288];
        lit_lens[0..144].fill(8);
        lit_lens[144..256].fill(9);
        lit_lens[256..280].fill(7);
        lit_lens[280..288].fill(8);
        let dist_lens = [5u8; 32];
        (
            HuffmanTree::from_lengths(&lit_lens).unwrap(),
            HuffmanTree::from_lengths(&dist_lens).unwrap(),
        )
    })
}

fn read_dynamic_huffman_trees(
    reader: &mut DeflateBitReader<'_>,
) -> Result<(HuffmanTree, HuffmanTree), SegmentedDataError> {
    const ORDER: [usize; 19] = [
        16, 17, 18, 0, 8, 7, 9, 6, 10, 5, 11, 4, 12, 3, 13, 2, 14, 1, 15,
    ];
    let hlit = reader.read_bits(5)? as usize + 257;
    let hdist = reader.read_bits(5)? as usize + 1;
    let hclen = reader.read_bits(4)? as usize + 4;
    if hlit > 286 || hdist > 30 {
        return Err(SegmentedDataError::DecompressionFailed);
    }

    let mut cl_lens = [0u8; 19];
    for &idx in &ORDER[..hclen] {
        cl_lens[idx] = reader.read_bits(3)? as u8;
    }
    let cl_tree = HuffmanTree::from_lengths(&cl_lens)?;

    let total = hlit + hdist;
    let mut lengths = Vec::with_capacity(total);
    while lengths.len() < total {
        let sym = cl_tree.decode(reader)?;
        match sym {
            0..=15 => lengths.push(sym as u8),
            16 => {
                let prev = *lengths
                    .last()
                    .ok_or(SegmentedDataError::DecompressionFailed)?;
                let repeat = reader.read_bits(2)? as usize + 3;
                if lengths.len() + repeat > total {
                    return Err(SegmentedDataError::DecompressionFailed);
                }
                lengths.resize(lengths.len() + repeat, prev);
            }
            17 => {
                let repeat = reader.read_bits(3)? as usize + 3;
                if lengths.len() + repeat > total {
                    return Err(SegmentedDataError::DecompressionFailed);
                }
                lengths.resize(lengths.len() + repeat, 0);
            }
            18 => {
                let repeat = reader.read_bits(7)? as usize + 11;
                if lengths.len() + repeat > total {
                    return Err(SegmentedDataError::DecompressionFailed);
                }
                lengths.resize(lengths.len() + repeat, 0);
            }
            _ => return Err(SegmentedDataError::DecompressionFailed),
        }
    }

    Ok((
        HuffmanTree::from_lengths(&lengths[..hlit])?,
        HuffmanTree::from_lengths(&lengths[hlit..])?,
    ))
}

fn decode_huffman_block(
    reader: &mut DeflateBitReader<'_>,
    lit_tree: &HuffmanTree,
    dist_tree: &HuffmanTree,
    out: &mut Vec<u8>,
    expected_len: usize,
) -> Result<(), SegmentedDataError> {
    const LEN_BASE: [u16; 29] = [
        3, 4, 5, 6, 7, 8, 9, 10, 11, 13, 15, 17, 19, 23, 27, 31, 35, 43, 51, 59, 67, 83, 99, 115,
        131, 163, 195, 227, 258,
    ];
    const LEN_EXTRA: [u8; 29] = [
        0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 2, 2, 2, 2, 3, 3, 3, 3, 4, 4, 4, 4, 5, 5, 5, 5, 0,
    ];
    const DIST_BASE: [u16; 30] = [
        1, 2, 3, 4, 5, 7, 9, 13, 17, 25, 33, 49, 65, 97, 129, 193, 257, 385, 513, 769, 1025, 1537,
        2049, 3073, 4097, 6145, 8193, 12289, 16385, 24577,
    ];
    const DIST_EXTRA: [u8; 30] = [
        0, 0, 0, 0, 1, 1, 2, 2, 3, 3, 4, 4, 5, 5, 6, 6, 7, 7, 8, 8, 9, 9, 10, 10, 11, 11, 12, 12,
        13, 13,
    ];

    loop {
        let sym = lit_tree.decode(reader)?;
        match sym {
            0..=255 => {
                if out.len() >= expected_len {
                    return Err(SegmentedDataError::DecompressionFailed);
                }
                out.push(sym as u8);
            }
            256 => return Ok(()),
            257..=285 => {
                let l_idx = (sym - 257) as usize;
                let len = usize::from(LEN_BASE[l_idx])
                    + reader.read_bits(LEN_EXTRA[l_idx])? as usize;
                let d_sym = dist_tree.decode(reader)? as usize;
                if d_sym >= 30 {
                    return Err(SegmentedDataError::DecompressionFailed);
                }
                let dist = usize::from(DIST_BASE[d_sym])
                    + reader.read_bits(DIST_EXTRA[d_sym])? as usize;
                copy_match(out, dist, len, expected_len)?;
            }
            _ => return Err(SegmentedDataError::DecompressionFailed),
        }
    }
}
