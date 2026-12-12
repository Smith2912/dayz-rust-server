//! Bounded candidate OPRW32 prefix and height reader. Input authentication is the caller's duty.
use std::ops::Range;
use std::sync::atomic::{AtomicBool, Ordering};

#[derive(Debug, Clone, Copy)]
pub struct Limits {
    pub max_height_bytes: usize,
    pub max_preheight_bytes: usize,
    pub max_live_bytes: usize,
    pub max_compressed_bytes: usize,
    pub max_scan_bytes: usize,
    pub max_tree_nodes: usize,
    pub max_tree_depth: usize,
    pub max_work: u64,
}
impl Default for Limits {
    fn default() -> Self {
        Self {
            max_height_bytes: 32 << 20,
            max_preheight_bytes: 32 << 20,
            max_live_bytes: 96 << 20,
            max_compressed_bytes: 64 << 20,
            max_scan_bytes: 96 << 20,
            max_tree_nodes: 1_000_000,
            max_tree_depth: 32,
            max_work: 256_000_000,
        }
    }
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DecodeError {
    Cancelled,
    Truncated,
    UnsupportedProfile,
    UnsupportedStream,
    InvalidHeader,
    InvalidTree,
    InvalidCount,
    InvalidStream,
    NonFiniteHeight,
    Arithmetic,
    ResourceLimit,
    Allocation,
}
impl std::fmt::Display for DecodeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{self:?}")
    }
}
impl std::error::Error for DecodeError {}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Header {
    pub application_bytes: [u8; 8],
    pub extension: u8,
    pub land_columns: u32,
    pub land_rows: u32,
    pub terrain_columns: u32,
    pub terrain_rows: u32,
    pub land_cell_bits: u32,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Sections {
    pub header: Range<usize>,
    pub geography: Range<usize>,
    pub sound: Range<usize>,
    pub peaks: Range<usize>,
    pub material_index: Range<usize>,
    pub preheight: Range<usize>,
    pub preheight_encoded: Range<usize>,
    pub height_encoded: Range<usize>,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Counters {
    pub scanned_bytes: usize,
    pub tree_nodes: usize,
    pub work: u64,
    pub peak_live_bytes: usize,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HeightCandidate {
    pub header: Header,
    pub sections: Sections,
    pub consumed_end: usize,
    pub height_words: Vec<u32>,
    pub counters: Counters,
}

struct Reader<'a> {
    input: &'a [u8],
    pos: usize,
    limits: Limits,
    cancelled: &'a AtomicBool,
    nodes: usize,
    work: u64,
    live: usize,
    peak: usize,
}
impl Reader<'_> {
    fn charge(&mut self, n: usize) -> Result<(), DecodeError> {
        if self.cancelled.load(Ordering::Relaxed) {
            return Err(DecodeError::Cancelled);
        }
        self.work = self
            .work
            .checked_add(u64::try_from(n).map_err(|_| DecodeError::Arithmetic)?)
            .ok_or(DecodeError::Arithmetic)?;
        if self.work > self.limits.max_work {
            return Err(DecodeError::ResourceLimit);
        }
        Ok(())
    }
    fn take(&mut self, n: usize) -> Result<&[u8], DecodeError> {
        self.charge(n.max(1))?;
        let end = self.pos.checked_add(n).ok_or(DecodeError::Arithmetic)?;
        if end > self.limits.max_scan_bytes {
            return Err(DecodeError::ResourceLimit);
        }
        let bytes = self
            .input
            .get(self.pos..end)
            .ok_or(DecodeError::Truncated)?;
        self.pos = end;
        Ok(bytes)
    }
    fn byte(&mut self) -> Result<u8, DecodeError> {
        Ok(self.take(1)?[0])
    }
    fn u16(&mut self) -> Result<u16, DecodeError> {
        let b = self.take(2)?;
        Ok(u16::from_le_bytes([b[0], b[1]]))
    }
    fn u32(&mut self) -> Result<u32, DecodeError> {
        let b = self.take(4)?;
        Ok(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    }
    fn reserve_bytes(&mut self, n: usize) -> Result<Vec<u8>, DecodeError> {
        self.charge(1)?;
        if self.live.checked_add(n).ok_or(DecodeError::Arithmetic)? > self.limits.max_live_bytes {
            return Err(DecodeError::ResourceLimit);
        }
        let mut out = Vec::new();
        out.try_reserve_exact(n)
            .map_err(|_| DecodeError::Allocation)?;
        let live = self
            .live
            .checked_add(out.capacity())
            .ok_or(DecodeError::Arithmetic)?;
        if live > self.limits.max_live_bytes {
            return Err(DecodeError::ResourceLimit);
        }
        self.live = live;
        self.peak = self.peak.max(live);
        Ok(out)
    }
    fn tree(&mut self, profile_depth: usize) -> Result<(), DecodeError> {
        match self.byte()? {
            0 => {
                self.take(4)?;
                Ok(())
            }
            1 => self.node(0, profile_depth),
            _ => Err(DecodeError::InvalidTree),
        }
    }
    fn node(&mut self, depth: usize, profile_depth: usize) -> Result<(), DecodeError> {
        self.charge(1)?;
        if depth >= profile_depth {
            return Err(DecodeError::InvalidTree);
        }
        if depth >= self.limits.max_tree_depth {
            return Err(DecodeError::ResourceLimit);
        }
        self.nodes = self.nodes.checked_add(1).ok_or(DecodeError::Arithmetic)?;
        if self.nodes > self.limits.max_tree_nodes {
            return Err(DecodeError::ResourceLimit);
        }
        let mask = self.u16()?;
        for bit in 0..16 {
            if mask & (1 << bit) == 0 {
                self.take(4)?;
            } else {
                self.node(depth + 1, profile_depth)?;
            }
        }
        Ok(())
    }
    fn encoded(&mut self, expected: usize) -> Result<Vec<u8>, DecodeError> {
        let start = self.pos;
        let mut out = self.reserve_bytes(expected)?;
        if expected < 1024 {
            out.extend_from_slice(self.take(expected)?);
            return Ok(out);
        }
        // A version marker is outside this original-v0 profile; empty streams are not valid here.
        let first = self.stream_byte(start)?;
        if first == 17 {
            return Err(DecodeError::UnsupportedStream);
        }
        let mut state = 0usize;
        let mut pending = Some(first);
        if first > 17 {
            let n = usize::from(first - 17);
            self.literals(&mut out, n, expected, start)?;
            state = n.min(4);
            pending = None;
        }
        loop {
            let token = match pending.take() {
                Some(v) => v,
                None => self.stream_byte(start)?,
            };
            if token < 16 && state == 0 {
                let count = 3usize
                    .checked_add(self.extended(usize::from(token & 15), 15, start)?)
                    .ok_or(DecodeError::Arithmetic)?;
                self.literals(&mut out, count, expected, start)?;
                state = 4;
                continue;
            }
            let (length, distance, trailing) = if token < 16 {
                let h = usize::from(self.stream_byte(start)?);
                (
                    if state == 4 { 3 } else { 2 },
                    (h << 2) + usize::from((token >> 2) & 3) + if state == 4 { 2049 } else { 1 },
                    usize::from(token & 3),
                )
            } else if token < 32 {
                let length = 2usize
                    .checked_add(self.extended(usize::from(token & 7), 7, start)?)
                    .ok_or(DecodeError::Arithmetic)?;
                let lo = usize::from(self.stream_byte(start)?);
                let hi = usize::from(self.stream_byte(start)?);
                let pair = lo | (hi << 8);
                let distance = 16384 + (usize::from(token & 8) << 11) + (pair >> 2);
                if distance == 16384 {
                    if token != 17 || pair != 0 || out.len() != expected {
                        return Err(DecodeError::InvalidStream);
                    }
                    return Ok(out);
                }
                (length, distance, pair & 3)
            } else if token < 64 {
                let length = 2usize
                    .checked_add(self.extended(usize::from(token & 31), 31, start)?)
                    .ok_or(DecodeError::Arithmetic)?;
                let lo = usize::from(self.stream_byte(start)?);
                let hi = usize::from(self.stream_byte(start)?);
                let pair = lo | (hi << 8);
                (length, (pair >> 2) + 1, pair & 3)
            } else {
                let h = usize::from(self.stream_byte(start)?);
                (
                    if token < 128 {
                        3 + usize::from((token >> 5) & 1)
                    } else {
                        5 + usize::from((token >> 5) & 3)
                    },
                    (h << 3) + usize::from((token >> 2) & 7) + 1,
                    usize::from(token & 3),
                )
            };
            if distance == 0 || distance > out.len() || length > expected.saturating_sub(out.len())
            {
                return Err(DecodeError::InvalidStream);
            }
            for _ in 0..length {
                self.charge(1)?;
                let v = out[out.len() - distance];
                out.push(v);
            }
            self.literals(&mut out, trailing, expected, start)?;
            state = trailing;
        }
    }
    fn stream_byte(&mut self, start: usize) -> Result<u8, DecodeError> {
        if self.pos.checked_sub(start).ok_or(DecodeError::Arithmetic)?
            >= self.limits.max_compressed_bytes
        {
            return Err(DecodeError::ResourceLimit);
        }
        self.byte()
    }
    fn extended(&mut self, seed: usize, mask: usize, start: usize) -> Result<usize, DecodeError> {
        if seed != 0 {
            return Ok(seed);
        }
        let mut length = mask;
        loop {
            let b = self.stream_byte(start)?;
            length = length
                .checked_add(if b == 0 { 255 } else { usize::from(b) })
                .ok_or(DecodeError::Arithmetic)?;
            if b != 0 {
                return Ok(length);
            }
        }
    }
    fn literals(
        &mut self,
        out: &mut Vec<u8>,
        n: usize,
        expected: usize,
        start: usize,
    ) -> Result<(), DecodeError> {
        if n > expected.saturating_sub(out.len()) {
            return Err(DecodeError::InvalidStream);
        }
        let consumed = self.pos.checked_sub(start).ok_or(DecodeError::Arithmetic)?;
        if consumed.checked_add(n).ok_or(DecodeError::Arithmetic)?
            > self.limits.max_compressed_bytes
        {
            return Err(DecodeError::ResourceLimit);
        }
        out.extend_from_slice(self.take(n)?);
        Ok(())
    }
}

// Dimensions have already been checked as nonzero powers of two. The historical
// profile groups two coordinate bits per recursive tree level.
fn profile_levels(columns: u32, rows: u32, leaf_x: u32, leaf_y: u32) -> usize {
    let levels =
        |dimension: u32, leaf_bits: u32| dimension.ilog2().saturating_sub(leaf_bits).div_ceil(2);
    levels(columns, leaf_x).max(levels(rows, leaf_y)) as usize
}

pub fn decode_candidate(
    input: &[u8],
    limits: Limits,
    cancelled: &AtomicBool,
) -> Result<HeightCandidate, DecodeError> {
    let hard = Limits::default();
    let limits = Limits {
        max_height_bytes: limits.max_height_bytes.min(hard.max_height_bytes),
        max_preheight_bytes: limits.max_preheight_bytes.min(hard.max_preheight_bytes),
        max_live_bytes: limits.max_live_bytes.min(hard.max_live_bytes),
        max_compressed_bytes: limits.max_compressed_bytes.min(hard.max_compressed_bytes),
        max_scan_bytes: limits.max_scan_bytes.min(hard.max_scan_bytes),
        max_tree_nodes: limits.max_tree_nodes.min(hard.max_tree_nodes),
        max_tree_depth: limits.max_tree_depth.min(hard.max_tree_depth),
        max_work: limits.max_work.min(hard.max_work),
    };
    let mut r = Reader {
        input,
        pos: 0,
        limits,
        cancelled,
        nodes: 0,
        work: 0,
        live: 0,
        peak: 0,
    };
    if r.take(4)? != b"OPRW" || r.u32()? != 32 {
        return Err(DecodeError::UnsupportedProfile);
    }
    let mut application_bytes = [0; 8];
    application_bytes.copy_from_slice(r.take(8)?);
    let extension = r.byte()?;
    if extension != 0 {
        return Err(DecodeError::UnsupportedProfile);
    }
    let land_columns = r.u32()?;
    let land_rows = r.u32()?;
    let terrain_columns = r.u32()?;
    let terrain_rows = r.u32()?;
    let land_cell_bits = r.u32()?;
    let dims = [land_columns, land_rows, terrain_columns, terrain_rows];
    if dims
        .iter()
        .any(|d| *d == 0 || *d > 16384 || !d.is_power_of_two())
        || terrain_columns < land_columns
        || terrain_rows < land_rows
        || terrain_columns % land_columns != 0
        || terrain_rows % land_rows != 0
        || terrain_columns / land_columns != terrain_rows / land_rows
        || !f32::from_bits(land_cell_bits).is_finite()
        || f32::from_bits(land_cell_bits) <= 0.0
    {
        return Err(DecodeError::InvalidHeader);
    }
    let samples = usize::try_from(terrain_columns)
        .map_err(|_| DecodeError::Arithmetic)?
        .checked_mul(usize::try_from(terrain_rows).map_err(|_| DecodeError::Arithmetic)?)
        .ok_or(DecodeError::Arithmetic)?;
    let height_bytes = samples.checked_mul(4).ok_or(DecodeError::Arithmetic)?;
    if samples > 50_000_000 || height_bytes > limits.max_height_bytes {
        return Err(DecodeError::ResourceLimit);
    }
    let header = Header {
        application_bytes,
        extension,
        land_columns,
        land_rows,
        terrain_columns,
        terrain_rows,
        land_cell_bits,
    };
    let header_range = 0..r.pos;
    let two_byte_depth = profile_levels(land_columns, land_rows, 1, 0);
    let one_byte_depth = profile_levels(land_columns, land_rows, 1, 1);
    let start = r.pos;
    r.tree(two_byte_depth)?;
    let geography = start..r.pos;
    let start = r.pos;
    r.tree(one_byte_depth)?;
    let sound = start..r.pos;
    let start = r.pos;
    let count = r.u32()?;
    if count > i32::MAX as u32 {
        return Err(DecodeError::InvalidCount);
    }
    let n = usize::try_from(count)
        .map_err(|_| DecodeError::Arithmetic)?
        .checked_mul(3)
        .ok_or(DecodeError::Arithmetic)?;
    for _ in 0..n {
        if !f32::from_bits(r.u32()?).is_finite() {
            return Err(DecodeError::InvalidCount);
        }
    }
    let peaks = start..r.pos;
    let start = r.pos;
    r.tree(two_byte_depth)?;
    let material_index = start..r.pos;
    let start = r.pos;
    let pre_count = r.u32()?;
    if pre_count > i32::MAX as u32 {
        return Err(DecodeError::InvalidCount);
    }
    let pre_count = usize::try_from(pre_count).map_err(|_| DecodeError::Arithmetic)?;
    if pre_count > limits.max_preheight_bytes {
        return Err(DecodeError::ResourceLimit);
    }
    let encoded_start = r.pos;
    let pre = r.encoded(pre_count)?;
    let preheight_encoded = encoded_start..r.pos;
    r.live -= pre.capacity();
    drop(pre);
    let preheight = start..r.pos;
    let start = r.pos;
    let bytes = r.encoded(height_bytes)?;
    let height_encoded = start..r.pos;
    let needed = samples
        .checked_mul(std::mem::size_of::<u32>())
        .ok_or(DecodeError::Arithmetic)?;
    if r.live.checked_add(needed).ok_or(DecodeError::Arithmetic)? > limits.max_live_bytes {
        return Err(DecodeError::ResourceLimit);
    }
    r.charge(1)?;
    let mut height_words = Vec::new();
    height_words
        .try_reserve_exact(samples)
        .map_err(|_| DecodeError::Allocation)?;
    let word_capacity = height_words
        .capacity()
        .checked_mul(4)
        .ok_or(DecodeError::Arithmetic)?;
    r.live = r
        .live
        .checked_add(word_capacity)
        .ok_or(DecodeError::Arithmetic)?;
    if r.live > limits.max_live_bytes {
        return Err(DecodeError::ResourceLimit);
    }
    r.peak = r.peak.max(r.live);
    for word in bytes.chunks_exact(4) {
        r.charge(1)?;
        let bits = u32::from_le_bytes([word[0], word[1], word[2], word[3]]);
        if !f32::from_bits(bits).is_finite() {
            return Err(DecodeError::NonFiniteHeight);
        }
        height_words.push(bits);
    }
    let consumed_end = r.pos;
    Ok(HeightCandidate {
        header,
        sections: Sections {
            header: header_range,
            geography,
            sound,
            peaks,
            material_index,
            preheight,
            preheight_encoded,
            height_encoded,
        },
        consumed_end,
        height_words,
        counters: Counters {
            scanned_bytes: consumed_end,
            tree_nodes: r.nodes,
            work: r.work,
            peak_live_bytes: r.peak,
        },
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tiny() -> Vec<u8> {
        let mut v = b"OPRW".to_vec();
        v.extend_from_slice(&32u32.to_le_bytes());
        v.extend_from_slice(b"opaque!!");
        v.push(0);
        for d in [1u32, 1, 1, 1] {
            v.extend_from_slice(&d.to_le_bytes());
        }
        v.extend_from_slice(&1f32.to_bits().to_le_bytes());
        v.extend_from_slice(&[0, 1, 2, 3, 4]); // geography
        v.extend_from_slice(&[0, 5, 6, 7, 8]); // sound
        v.extend_from_slice(&0u32.to_le_bytes()); // peaks
        v.extend_from_slice(&[0, 9, 10, 11, 12]); // material
        v.extend_from_slice(&0u32.to_le_bytes()); // opaque expanded count
        v.extend_from_slice(&(-0.0f32).to_bits().to_le_bytes());
        v.extend_from_slice(b"unused");
        v
    }
    fn tree_fixture(side: u32, geography: &[u8], sound: &[u8], material: &[u8]) -> Vec<u8> {
        let mut v = b"OPRW".to_vec();
        v.extend_from_slice(&32u32.to_le_bytes());
        v.extend_from_slice(b"opaque!!");
        v.push(0);
        for _ in 0..4 {
            v.extend_from_slice(&side.to_le_bytes());
        }
        v.extend_from_slice(&1f32.to_bits().to_le_bytes());
        v.extend_from_slice(geography);
        v.extend_from_slice(sound);
        v.extend_from_slice(&0u32.to_le_bytes());
        v.extend_from_slice(material);
        v.extend_from_slice(&0u32.to_le_bytes());
        v.resize(v.len() + side as usize * side as usize * 4, 0);
        v
    }
    fn one_level_tree() -> Vec<u8> {
        let mut tree = vec![1, 0, 0];
        tree.resize(tree.len() + 16 * 4, 0);
        tree
    }
    fn mixed_two_level_tree() -> Vec<u8> {
        let mut tree = vec![1, 1, 0, 0, 0]; // root, bit zero set, child mask zero
        tree.resize(tree.len() + 16 * 4 + 15 * 4, 0);
        tree
    }
    fn decode(input: &[u8]) -> Result<HeightCandidate, DecodeError> {
        decode_candidate(input, Limits::default(), &AtomicBool::new(false))
    }
    fn encoded(
        input: &[u8],
        expected: usize,
        limits: Limits,
    ) -> Result<(Vec<u8>, usize), DecodeError> {
        let cancelled = AtomicBool::new(false);
        let mut r = Reader {
            input,
            pos: 0,
            limits,
            cancelled: &cancelled,
            nodes: 0,
            work: 0,
            live: 0,
            peak: 0,
        };
        let out = r.encoded(expected)?;
        Ok((out, r.pos))
    }
    #[test]
    fn sequential_header_sections_and_raw_bits() {
        let v = tiny();
        let got = decode(&v).unwrap();
        assert_eq!(got.sections.header, 0..37);
        assert_eq!(got.sections.geography, 37..42);
        assert_eq!(got.sections.sound, 42..47);
        assert_eq!(got.sections.peaks, 47..51);
        assert_eq!(got.sections.material_index, 51..56);
        assert_eq!(got.sections.preheight, 56..60);
        assert_eq!(got.sections.preheight_encoded, 60..60);
        assert_eq!(got.sections.height_encoded, 60..64);
        assert_eq!(got.consumed_end, 64);
        assert_eq!(got.height_words, vec![0x8000_0000]);
        assert_eq!(&v[got.consumed_end..], b"unused");
    }
    #[test]
    fn malformed_and_truncated_never_publish() {
        let v = tiny();
        for n in 0..64 {
            assert!(decode(&v[..n]).is_err(), "prefix {n}");
        }
        let mut bad = v.clone();
        bad[37] = 2;
        assert_eq!(decode(&bad), Err(DecodeError::InvalidTree));
        let mut bad = v.clone();
        bad[47..51].copy_from_slice(&u32::MAX.to_le_bytes());
        assert_eq!(decode(&bad), Err(DecodeError::InvalidCount));
        let mut bad = v;
        bad[60..64].copy_from_slice(&f32::NAN.to_bits().to_le_bytes());
        assert_eq!(decode(&bad), Err(DecodeError::NonFiniteHeight));
        let mut huge = tiny();
        huge[25..29].copy_from_slice(&16384u32.to_le_bytes());
        huge[29..33].copy_from_slice(&16384u32.to_le_bytes());
        assert_eq!(decode(&huge), Err(DecodeError::ResourceLimit));
    }
    #[test]
    fn tree_limits_cancellation_and_budget() {
        let flat = [0, 0, 0, 0, 0];
        // 16x16 allows two profile levels, so this isolates the caller quota.
        let v = tree_fixture(16, &mixed_two_level_tree(), &flat, &flat);
        assert_eq!(
            decode_candidate(
                &v,
                Limits {
                    max_tree_depth: 1,
                    ..Limits::default()
                },
                &AtomicBool::new(false)
            ),
            Err(DecodeError::ResourceLimit)
        );
        assert_eq!(
            decode_candidate(&tiny(), Limits::default(), &AtomicBool::new(true)),
            Err(DecodeError::Cancelled)
        );
        assert_eq!(
            decode_candidate(
                &tiny(),
                Limits {
                    max_work: 2,
                    ..Limits::default()
                },
                &AtomicBool::new(false)
            ),
            Err(DecodeError::ResourceLimit)
        );
        assert_eq!(
            decode_candidate(
                &tiny(),
                Limits {
                    max_live_bytes: 3,
                    ..Limits::default()
                },
                &AtomicBool::new(false)
            ),
            Err(DecodeError::ResourceLimit)
        );
    }
    #[test]
    fn tree_depth_follows_dimensions_and_leaf_width() {
        let flat = [0, 0, 0, 0, 0];
        let one = one_level_tree();
        let deep = mixed_two_level_tree();
        // 1x1 admits no recursive node for either width.
        assert_eq!(
            decode(&tree_fixture(1, &one, &flat, &flat)),
            Err(DecodeError::InvalidTree)
        );
        assert_eq!(
            decode(&tree_fixture(1, &flat, &one, &flat)),
            Err(DecodeError::InvalidTree)
        );
        assert_eq!(
            decode(&tree_fixture(1, &flat, &flat, &one)),
            Err(DecodeError::InvalidTree)
        );
        // 4x4 admits exactly one level for both width profiles.
        let valid = tree_fixture(4, &one, &one, &one);
        let result = decode(&valid).unwrap();
        assert_eq!(result.counters.tree_nodes, 3);
        assert_eq!(result.height_words.len(), 16);
        for bad in [
            tree_fixture(4, &deep, &flat, &flat),
            tree_fixture(4, &flat, &deep, &flat),
            tree_fixture(4, &flat, &flat, &deep),
        ] {
            assert_eq!(decode(&bad), Err(DecodeError::InvalidTree));
        }
        // The smallest square land dimensions distinguish width-2 and width-1 rules:
        // 2x2 permits a width-2 root, but no width-1 recursive root.
        assert!(decode(&tree_fixture(2, &one, &flat, &one)).is_ok());
        assert_eq!(
            decode(&tree_fixture(2, &flat, &one, &flat)),
            Err(DecodeError::InvalidTree)
        );
    }
    #[test]
    fn raw_threshold_and_independent_overlap_vector() {
        let raw = vec![0x5a; 1023];
        assert_eq!(encoded(&raw, 1023, Limits::default()).unwrap(), (raw, 1023));
        // Original-v0 tokens: one literal A, 127 eight-byte distance-one copies,
        // one seven-byte copy and the three-byte end marker.
        let mut stream = vec![18, b'A'];
        for _ in 0..127 {
            stream.extend_from_slice(&[224, 0]);
        }
        stream.extend_from_slice(&[192, 0, 17, 0, 0]);
        let end = stream.len();
        stream.extend_from_slice(b"next");
        let (out, consumed) = encoded(&stream, 1024, Limits::default()).unwrap();
        assert_eq!(out, vec![b'A'; 1024]);
        assert_eq!(consumed, end);
        let mut literal_stream = vec![0, 0, 0, 0, 241];
        literal_stream.extend((0..1024).map(|i| (i % 251) as u8));
        literal_stream.extend_from_slice(&[17, 0, 0]);
        let (literal_result, literal_end) =
            encoded(&literal_stream, 1024, Limits::default()).unwrap();
        assert_eq!(
            literal_result,
            (0..1024).map(|i| (i % 251) as u8).collect::<Vec<_>>()
        );
        assert_eq!(literal_end, literal_stream.len());
        let mut late = stream[..end].to_vec();
        late.splice(end - 3..end - 3, [64, 0]);
        assert_eq!(
            encoded(&late, 1024, Limits::default()),
            Err(DecodeError::InvalidStream)
        );
        for n in 0..end {
            assert!(encoded(&stream[..n], 1024, Limits::default()).is_err());
        }
        assert_eq!(
            encoded(&[18, b'A', 224, 1, 17, 0, 0], 1024, Limits::default()),
            Err(DecodeError::InvalidStream)
        );
        assert_eq!(
            encoded(&[18, b'A', 17, 0, 0], 1024, Limits::default()),
            Err(DecodeError::InvalidStream)
        );
        assert_eq!(
            encoded(
                &stream,
                1024,
                Limits {
                    max_compressed_bytes: end - 1,
                    ..Limits::default()
                }
            ),
            Err(DecodeError::ResourceLimit)
        );
    }
}

/// ODOL v56 and WRP32 use the same size-triggered LZO array encoding.
pub(crate) fn read_array(input: &[u8], offset: &mut usize, expected: usize) -> Option<Vec<u8>> {
    if expected > 8 << 20 {
        return None;
    }
    let mut reader = Reader {
        input,
        pos: *offset,
        limits: Limits::default(),
        cancelled: &AtomicBool::new(false),
        nodes: 0,
        work: 0,
        live: 0,
        peak: 0,
    };
    let data = reader.encoded(expected).ok()?;
    *offset = reader.pos;
    Some(data)
}
