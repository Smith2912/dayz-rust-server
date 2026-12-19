//! Zero-allocation VoN (Voice over Network) proximity/radio relay and
//! per-sender packet/byte rate limiting for DayZ `1.30.164446`.

use std::collections::HashMap;

use crate::rate_limiter::{ChannelBucketConfig, TokenBucket};

/// Default proximity voice radius in meters (retail DayZ direct talk).
pub const DEFAULT_VON_DIRECT_RANGE_M: f32 = 40.0;
/// Maximum `vonCodecQuality` accepted by retail DayZ (`0..=30`).
pub const MAX_VON_CODEC_QUALITY: u32 = 30;
/// Default `vonCodecQuality` (`serverDZ.cfg` retail default).
pub const DEFAULT_VON_CODEC_QUALITY: u32 = 20;
/// Default maximum single VoN frame payload bytes (MTU-safe).
pub const DEFAULT_VON_MAX_PAYLOAD_BYTES: usize = 1_400;
/// `NetMessage` flag bit for raw UDP VoN transport (`flags & 0x08 != 0`, `flags & 0x01 == 0`).
pub const FLAG_VON_VOICE: u16 = 0x0008;
/// Magic prefix (`27 A0 C1 C1`) for inner `VoNMessage` packets (`0xC1C1A027`).
pub const VON_MESSAGE_MAGIC: u32 = 0xC1C1_A027;
/// Magic word for `VoNChannel` ACK/feedback frames (`flags & 0x0040`).
pub use crate::handshake::ack::EXTENDED_ACK_CONTROL_ID as VON_CHANNEL_ACK_MAGIC;
/// Fixed length of inner `VoNMessage` header (`magic + dpnid + opcode + inner_len`).
pub const VON_HEADER_LEN: usize = 11;
/// Client -> Server `opcode = 7` header (`20`B channel header + `4`B `f32 inputRange`).
pub const VON_CLIENT_VOICE_PREFIX_LEN: usize = 24;
/// Server -> Client `opcode = 7` header before `has_routing_meta` byte (`20`B).
pub const VON_SERVER_VOICE_HEADER_LEN: usize = 20;

/// Returns `true` when `NetMessage` UDP flags mark an unreliable raw VoN packet (`0x0008` / `0xC008`).
#[inline]
pub const fn is_von_transport_flags(flags: u16) -> bool {
    (flags & 0x0009) == FLAG_VON_VOICE
}

/// Inner `VoNMessage` opcodes (`0xC1C1A027`, `SRV 0x140B12140..0x140B17210`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum VonOpcode {
    StartOrSubscribe = 1,
    AllowOrUnmute = 2,
    DisallowOrMute = 3,
    StopSpeaking = 4,
    VoiceData = 7,
}

impl VonOpcode {
    #[inline]
    pub const fn from_u8(raw: u8) -> Option<Self> {
        match raw {
            1 => Some(Self::StartOrSubscribe),
            2 => Some(Self::AllowOrUnmute),
            3 => Some(Self::DisallowOrMute),
            4 => Some(Self::StopSpeaking),
            7 => Some(Self::VoiceData),
            _ => None,
        }
    }
}

/// Wire decode/encode errors for `0xC1C1A027` VoN frames.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VonWireError {
    Truncated,
    InvalidMagic,
    UnsupportedOpcode(u8),
    LengthMismatch,
    NonFiniteRange,
    PayloadTooLarge,
}

/// Parsed `11`-byte `0xC1C1A027` inner `VoNMessage` header + borrowed body (`inner_len` bytes).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VonWirePacket<'a> {
    pub dpnid: u32,
    pub opcode: VonOpcode,
    pub body: &'a [u8],
}

impl<'a> VonWirePacket<'a> {
    pub fn decode(bytes: &'a [u8]) -> Result<Self, VonWireError> {
        if bytes.len() < VON_HEADER_LEN {
            return Err(VonWireError::Truncated);
        }
        let magic = u32::from_le_bytes(bytes[0..4].try_into().unwrap());
        if magic != VON_MESSAGE_MAGIC {
            return Err(VonWireError::InvalidMagic);
        }
        let dpnid = u32::from_le_bytes(bytes[4..8].try_into().unwrap());
        let opcode = VonOpcode::from_u8(bytes[8])
            .ok_or(VonWireError::UnsupportedOpcode(bytes[8]))?;
        let inner_len = usize::from(u16::from_le_bytes(bytes[9..11].try_into().unwrap()));
        let expected_len = VON_HEADER_LEN + inner_len;
        if bytes.len() != expected_len {
            return Err(VonWireError::LengthMismatch);
        }
        Ok(Self {
            dpnid,
            opcode,
            body: &bytes[VON_HEADER_LEN..],
        })
    }

    pub fn encode_into(&self, out: &mut Vec<u8>) -> Result<(), VonWireError> {
        let inner_len = u16::try_from(self.body.len()).map_err(|_| VonWireError::PayloadTooLarge)?;
        out.clear();
        out.reserve(VON_HEADER_LEN + self.body.len());
        out.extend_from_slice(&VON_MESSAGE_MAGIC.to_le_bytes());
        out.extend_from_slice(&self.dpnid.to_le_bytes());
        out.push(self.opcode as u8);
        out.extend_from_slice(&inner_len.to_le_bytes());
        out.extend_from_slice(self.body);
        Ok(())
    }
}

/// Client -> Server `opcode = 7` (`VoiceData`) unpacked per `SRV 0x140B15580`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct VonClientVoiceData<'a> {
    pub dpnid: u32,
    pub channel_prefix: [u8; 4],
    pub speaker_word: u32,
    pub channel_tail: [u8; 10],
    pub input_range: f32,
    pub opus_payload: &'a [u8],
}

impl<'a> VonClientVoiceData<'a> {
    /// Decodes `0xC1C1A027` `opcode = 7` client->server voice payload (`body.len() > 0x14`, `>= 0x18`).
    pub fn decode(bytes: &'a [u8]) -> Result<Self, VonWireError> {
        let pkt = VonWirePacket::decode(bytes)?;
        if pkt.opcode != VonOpcode::VoiceData {
            return Err(VonWireError::UnsupportedOpcode(pkt.opcode as u8));
        }
        if pkt.body.len() < VON_CLIENT_VOICE_PREFIX_LEN {
            return Err(VonWireError::Truncated);
        }
        let input_range = f32::from_le_bytes(pkt.body[20..24].try_into().unwrap());
        if !input_range.is_finite() {
            return Err(VonWireError::NonFiniteRange);
        }
        Ok(Self {
            dpnid: pkt.dpnid,
            channel_prefix: pkt.body[0..4].try_into().unwrap(),
            speaker_word: u32::from_le_bytes(pkt.body[4..8].try_into().unwrap()),
            channel_tail: pkt.body[8..18].try_into().unwrap(),
            input_range,
            opus_payload: &pkt.body[VON_CLIENT_VOICE_PREFIX_LEN..],
        })
    }

    /// Encodes `opcode = 7` Server -> Client retransmit frame (`SRV 0x140B157D6..0x140B15905`),
    /// stripping client `f32 inputRange` and writing `((speaker_flags as i8 as i32 as u32) << 8) | listener_channel_flags`.
    pub fn encode_server_retransmit_into(
        &self,
        speaker_flags: i8,
        listener_channel_flags: u8,
        routing_meta: Option<&[u8]>,
        out: &mut Vec<u8>,
    ) -> Result<(), VonWireError> {
        let meta = routing_meta.unwrap_or(&[]);
        let has_meta = u8::from(!meta.is_empty());
        let audio_and_meta_len = 1usize
            .checked_add(meta.len())
            .and_then(|n| n.checked_add(self.opus_payload.len()))
            .and_then(|n| u16::try_from(n).ok())
            .ok_or(VonWireError::PayloadTooLarge)?;
        let out_inner_len = VON_SERVER_VOICE_HEADER_LEN
            .checked_add(usize::from(audio_and_meta_len))
            .and_then(|n| u16::try_from(n).ok())
            .ok_or(VonWireError::PayloadTooLarge)?;

        let packed_flags = ((i32::from(speaker_flags) as u32) << 8) | u32::from(listener_channel_flags);
        out.clear();
        out.reserve(VON_HEADER_LEN + usize::from(out_inner_len));
        out.extend_from_slice(&VON_MESSAGE_MAGIC.to_le_bytes());
        out.extend_from_slice(&self.dpnid.to_le_bytes());
        out.push(VonOpcode::VoiceData as u8);
        out.extend_from_slice(&out_inner_len.to_le_bytes());
        // 20-byte channel header block (0x0B..0x1F)
        out.extend_from_slice(&self.channel_prefix);
        out.extend_from_slice(&packed_flags.to_le_bytes());
        out.extend_from_slice(&self.channel_tail);
        out.extend_from_slice(&audio_and_meta_len.to_le_bytes());
        // 0x1F+: has_routing_meta + optional routing meta + Opus payload
        out.push(has_meta);
        out.extend_from_slice(meta);
        out.extend_from_slice(self.opus_payload);
        Ok(())
    }
}

/// Outcome of attempting primary raw-UDP VoN retransmit before falling back to the game channel.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VonDeliveryPath {
    /// Raw UDP `send_to` succeeded; skip `send_unreliable_game_message` to avoid duplicate delivery.
    RawUdpOnly,
    /// Destination address was missing or `send_to` failed; fall back to `send_unreliable_game_message`.
    GameChannelFallback,
}

/// Select single-delivery VoN retransmit path when `tx_socket` is present.
#[inline]
pub fn select_von_delivery_path<A, E>(
    dest_addr: Option<A>,
    mut try_udp_send: impl FnMut(A) -> Result<usize, E>,
) -> VonDeliveryPath {
    if let Some(addr) = dest_addr
        && try_udp_send(addr).is_ok()
    {
        VonDeliveryPath::RawUdpOnly
    } else {
        VonDeliveryPath::GameChannelFallback
    }
}

/// Maps `VoN` quality `0..=10` to retail Opus bitrate (`bps`) per `0x140B52F80` (`-1000` = auto).
#[inline]
pub const fn retail_opus_bitrate_bps(quality: u32) -> i32 {
    match quality {
        0 => -1_000,
        1 => 3_950,
        2 => 5_950,
        3 | 4 => 8_000,
        5 | 6 => 11_000,
        7 | 8 => 15_000,
        9 => 18_200,
        _ => 24_600,
    }
}

/// Voice routing channel requested by a speaking client.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum VonChannel {
    /// Proximity speech routed within `direct_range_m` (`~40.0 m`).
    Direct,
    /// Radio speech routed to peers tuned to `freq_khz`.
    Radio { freq_khz: u32 },
}

/// Snapshot derived from a powered item in the server inventory. Channel
/// indices are opaque and are never interpreted as client-supplied ranges.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub enum VoiceDevice {
    #[default]
    None,
    Radio(u8),
    Megaphone,
}

/// Borrowed inbound VoN voice frame ready for fanout routing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VonVoiceFrame<'a> {
    pub sender_dpnid: u32,
    pub channel: VonChannel,
    pub sequence: u32,
    pub codec_quality: u8,
    pub payload: &'a [u8],
}

impl<'a> VonVoiceFrame<'a> {
    #[inline]
    pub const fn new(
        sender_dpnid: u32,
        channel: VonChannel,
        sequence: u32,
        codec_quality: u8,
        payload: &'a [u8],
    ) -> Self {
        Self {
            sender_dpnid,
            channel,
            sequence,
            codec_quality,
            payload,
        }
    }

    /// Clamps requested quality against server `vonCodecQuality` (`0..=30`).
    #[inline]
    pub fn clamped_quality(&self, server_max_quality: u32) -> u8 {
        let cap = server_max_quality.min(MAX_VON_CODEC_QUALITY) as u8;
        self.codec_quality.min(cap)
    }
}

/// Server-wide VoN relay policy and per-sender token-bucket limits.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct VonRelayConfig {
    pub disable_von: bool,
    pub direct_range_m: f32,
    pub von_codec_quality: u32,
    pub max_payload_bytes: usize,
    pub packet_limit: ChannelBucketConfig,
    pub byte_limit: ChannelBucketConfig,
}

impl Default for VonRelayConfig {
    fn default() -> Self {
        Self {
            disable_von: false,
            direct_range_m: DEFAULT_VON_DIRECT_RANGE_M,
            von_codec_quality: DEFAULT_VON_CODEC_QUALITY,
            max_payload_bytes: DEFAULT_VON_MAX_PAYLOAD_BYTES,
            packet_limit: ChannelBucketConfig::new(75, 30),
            byte_limit: ChannelBucketConfig::new(65_536, 16_384),
        }
    }
}

impl VonRelayConfig {
    #[inline]
    pub fn normalized_codec_quality(&self) -> u32 {
        self.von_codec_quality.min(MAX_VON_CODEC_QUALITY)
    }

    #[inline]
    fn direct_range_sq_f64(&self) -> f64 {
        if self.direct_range_m.is_finite() && self.direct_range_m > 0.0 {
            let r = f64::from(self.direct_range_m);
            r * r
        } else {
            0.0
        }
    }
}

/// Decision returned by [`VonRelayEngine::route_frame`] and [`VonRelayEngine::route_with_candidates`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VonRouteOutcome {
    Relayed { recipient_count: usize },
    Disabled,
    InvalidFrame,
    UnknownSender,
    RateLimited,
}

/// Cumulative counters exported in server telemetry.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct VonRelayStats {
    pub frames_relayed: u64,
    pub recipients_delivered: u64,
    pub dropped_disabled: u64,
    pub dropped_invalid_frame: u64,
    pub dropped_unknown_sender: u64,
    pub dropped_rate_limited: u64,
}

/// External peer snapshot used with [`VonRelayEngine::route_with_candidates`] when
/// positions are stored in an external spatial grid.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct VonCandidate {
    pub dpnid: u32,
    pub pos: [f32; 3],
    pub radio_freq_khz: Option<u32>,
}

const _: () = assert!(core::mem::offset_of!(VonCandidate, dpnid) == 0);
const _: () = assert!(core::mem::offset_of!(VonCandidate, pos) == 4);
const _: () = assert!(core::mem::size_of::<VonCandidate>() >= 16);

#[derive(Default, Clone, Copy)]
struct FxU32Hasher(u64);

impl std::hash::Hasher for FxU32Hasher {
    #[inline]
    fn finish(&self) -> u64 {
        self.0
    }
    #[inline]
    fn write(&mut self, bytes: &[u8]) {
        let mut h = self.0;
        for &b in bytes {
            h = (h.rotate_left(5) ^ u64::from(b)).wrapping_mul(0x517c_c1b7_2722_0a95);
        }
        self.0 = h;
    }
    #[inline]
    fn write_u32(&mut self, i: u32) {
        self.0 = (self.0.rotate_left(5) ^ u64::from(i)).wrapping_mul(0x517c_c1b7_2722_0a95);
    }
}

type FxU32BuildHasher = std::hash::BuildHasherDefault<FxU32Hasher>;

#[derive(Debug, Clone, Copy)]
struct VonPeerBuckets {
    pkt_bucket: TokenBucket,
    byte_bucket: TokenBucket,
}

#[inline]
fn pos_is_finite(pos: [f32; 3]) -> bool {
    pos[0].is_finite() && pos[1].is_finite() && pos[2].is_finite()
}

#[inline]
fn detect_avx() -> bool {
    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    {
        std::arch::is_x86_feature_detected!("avx")
            && std::arch::is_x86_feature_detected!("ssse3")
            && std::arch::is_x86_feature_detected!("sse2")
    }
    #[cfg(not(any(target_arch = "x86", target_arch = "x86_64")))]
    {
        false
    }
}

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
const fn make_compact_4x32_shuf() -> [[u8; 16]; 16] {
    let mut table = [[0x80u8; 16]; 16];
    let mut mask = 0usize;
    while mask < 16 {
        let mut dst = 0usize;
        let mut lane = 0usize;
        while lane < 4 {
            if (mask & (1 << lane)) != 0 {
                let base = (lane * 4) as u8;
                table[mask][dst] = base;
                table[mask][dst + 1] = base + 1;
                table[mask][dst + 2] = base + 2;
                table[mask][dst + 3] = base + 3;
                dst += 4;
            }
            lane += 1;
        }
        mask += 1;
    }
    table
}

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
const COMPACT_4X32_SHUF: [[u8; 16]; 16] = make_compact_4x32_shuf();

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
const POPCNT_4: [usize; 16] = [0, 1, 1, 2, 1, 2, 2, 3, 1, 2, 2, 3, 2, 3, 3, 4];

/// 4-wide AVX exact IEEE 754 `f64` proximity filter + PSHUFB single-store branchless compaction
/// over SoA peer arrays.
///
/// Uses `_mm256_mul_pd` + `_mm256_add_pd` (no FMA) and `_CMP_LE_OQ` (ordered quiet `<=`),
/// guaranteeing 100% bit-exact parity with scalar `(dx*dx + dy*dy + dz*dz) <= max_range_sq`
/// including `NaN`, `±inf`, and exact boundary distances.
#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
#[target_feature(enable = "avx,ssse3,sse2")]
unsafe fn filter_direct_soa_avx_branchless(
    dpnids: &[u32],
    xs: &[f64],
    ys: &[f64],
    zs: &[f64],
    sender_dpnid: u32,
    sx: f64,
    sy: f64,
    sz: f64,
    max_range_sq: f64,
    out: &mut Vec<u32>,
) {
    #[cfg(target_arch = "x86")]
    use core::arch::x86::*;
    #[cfg(target_arch = "x86_64")]
    use core::arch::x86_64::*;

    let len = dpnids.len();
    debug_assert_eq!(xs.len(), len);
    debug_assert_eq!(ys.len(), len);
    debug_assert_eq!(zs.len(), len);
    debug_assert!(out.is_empty() && out.capacity() >= len);

    let vsx = _mm256_set1_pd(sx);
    let vsy = _mm256_set1_pd(sy);
    let vsz = _mm256_set1_pd(sz);
    let vmax = _mm256_set1_pd(max_range_sq);
    let vsender = _mm_set1_epi32(sender_dpnid as i32);

    let out_ptr: *mut u32 = out.as_mut_ptr();
    let mut write_idx = 0usize;
    let mut i = 0usize;
    let end4 = len & !3;

    while i < end4 {
        // SAFETY: i + 4 <= len == xs.len() == ys.len() == zs.len() == dpnids.len().
        let (dx, dy, dz, v_id) = unsafe {
            let px = _mm256_loadu_pd(xs.as_ptr().add(i));
            let py = _mm256_loadu_pd(ys.as_ptr().add(i));
            let pz = _mm256_loadu_pd(zs.as_ptr().add(i));
            let id = _mm_loadu_si128(dpnids.as_ptr().add(i).cast());
            (
                _mm256_sub_pd(vsx, px),
                _mm256_sub_pd(vsy, py),
                _mm256_sub_pd(vsz, pz),
                id,
            )
        };
        let d2 = _mm256_add_pd(
            _mm256_add_pd(_mm256_mul_pd(dx, dx), _mm256_mul_pd(dy, dy)),
            _mm256_mul_pd(dz, dz),
        );
        let dist_mask = _mm256_movemask_pd(_mm256_cmp_pd::<_CMP_LE_OQ>(d2, vmax)) as usize;
        let self_mask =
            _mm_movemask_ps(_mm_castsi128_ps(_mm_cmpeq_epi32(v_id, vsender))) as usize;
        let keep_mask = dist_mask & !self_mask;

        // SAFETY: write_idx <= i, so write_idx + 4 <= i + 4 <= len <= out.capacity().
        unsafe {
            let shuf = _mm_loadu_si128(COMPACT_4X32_SHUF.get_unchecked(keep_mask).as_ptr().cast());
            let compacted = _mm_shuffle_epi8(v_id, shuf);
            _mm_storeu_si128(out_ptr.add(write_idx).cast(), compacted);
        }
        write_idx += POPCNT_4[keep_mask];
        i += 4;
    }

    while i < len {
        // SAFETY: i < len and write_idx <= i < len <= out.capacity().
        unsafe {
            let dx = sx - *xs.get_unchecked(i);
            let dy = sy - *ys.get_unchecked(i);
            let dz = sz - *zs.get_unchecked(i);
            let id = *dpnids.get_unchecked(i);
            let keep = ((dx * dx + dy * dy + dz * dz) <= max_range_sq) & (id != sender_dpnid);
            out_ptr.add(write_idx).write(id);
            write_idx += usize::from(keep);
        }
        i += 1;
    }

    // SAFETY: indices 0..write_idx were all initialized with valid u32 values.
    unsafe {
        out.set_len(write_idx);
    }
}

/// 4-wide AVX exact IEEE 754 `f64` proximity filter + 4x4 SSE transpose + PSHUFB single-store
/// branchless compaction over AoS `VonCandidate` slice.
#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
#[target_feature(enable = "avx,ssse3,sse2")]
unsafe fn filter_direct_candidates_avx_branchless(
    candidates: &[VonCandidate],
    sender_dpnid: u32,
    sx: f64,
    sy: f64,
    sz: f64,
    max_range_sq: f64,
    out: &mut Vec<u32>,
) {
    #[cfg(target_arch = "x86")]
    use core::arch::x86::*;
    #[cfg(target_arch = "x86_64")]
    use core::arch::x86_64::*;

    let len = candidates.len();
    debug_assert!(out.is_empty() && out.capacity() >= len);

    let vsx = _mm256_set1_pd(sx);
    let vsy = _mm256_set1_pd(sy);
    let vsz = _mm256_set1_pd(sz);
    let vmax = _mm256_set1_pd(max_range_sq);
    let vsender = _mm_set1_epi32(sender_dpnid as i32);

    let out_ptr: *mut u32 = out.as_mut_ptr();
    let mut write_idx = 0usize;
    let mut i = 0usize;
    let end8 = len & !7;
    let end4 = len & !3;

    // 8-candidate (2x4) unrolled loop hides AVX mul/add/cvt latency across two
    // independent 4-wide streams while preserving exact IEEE 754 f64 arithmetic.
    while i < end8 {
        // SAFETY: `VonCandidate` is `#[repr(C)]` with `dpnid` at offset 0 and `pos: [f32; 3]`
        // at offset 4 (verified by compile-time assertions); i + 8 <= len.
        let (a0, a1, a2, a3, b0, b1, b2, b3) = unsafe {
            let base = candidates.as_ptr().add(i);
            (
                _mm_loadu_ps(base.cast()),
                _mm_loadu_ps(base.add(1).cast()),
                _mm_loadu_ps(base.add(2).cast()),
                _mm_loadu_ps(base.add(3).cast()),
                _mm_loadu_ps(base.add(4).cast()),
                _mm_loadu_ps(base.add(5).cast()),
                _mm_loadu_ps(base.add(6).cast()),
                _mm_loadu_ps(base.add(7).cast()),
            )
        };
        let ta0 = _mm_unpacklo_ps(a0, a1);
        let ta1 = _mm_unpacklo_ps(a2, a3);
        let ta2 = _mm_unpackhi_ps(a0, a1);
        let ta3 = _mm_unpackhi_ps(a2, a3);
        let tb0 = _mm_unpacklo_ps(b0, b1);
        let tb1 = _mm_unpacklo_ps(b2, b3);
        let tb2 = _mm_unpackhi_ps(b0, b1);
        let tb3 = _mm_unpackhi_ps(b2, b3);

        let v_ida = _mm_castps_si128(_mm_movelh_ps(ta0, ta1));
        let dxa = _mm256_sub_pd(vsx, _mm256_cvtps_pd(_mm_movehl_ps(ta1, ta0)));
        let dya = _mm256_sub_pd(vsy, _mm256_cvtps_pd(_mm_movelh_ps(ta2, ta3)));
        let dza = _mm256_sub_pd(vsz, _mm256_cvtps_pd(_mm_movehl_ps(ta3, ta2)));

        let v_idb = _mm_castps_si128(_mm_movelh_ps(tb0, tb1));
        let dxb = _mm256_sub_pd(vsx, _mm256_cvtps_pd(_mm_movehl_ps(tb1, tb0)));
        let dyb = _mm256_sub_pd(vsy, _mm256_cvtps_pd(_mm_movelh_ps(tb2, tb3)));
        let dzb = _mm256_sub_pd(vsz, _mm256_cvtps_pd(_mm_movehl_ps(tb3, tb2)));

        let d2a = _mm256_add_pd(
            _mm256_add_pd(_mm256_mul_pd(dxa, dxa), _mm256_mul_pd(dya, dya)),
            _mm256_mul_pd(dza, dza),
        );
        let d2b = _mm256_add_pd(
            _mm256_add_pd(_mm256_mul_pd(dxb, dxb), _mm256_mul_pd(dyb, dyb)),
            _mm256_mul_pd(dzb, dzb),
        );

        let ma = (_mm256_movemask_pd(_mm256_cmp_pd::<_CMP_LE_OQ>(d2a, vmax)) as usize)
            & !(_mm_movemask_ps(_mm_castsi128_ps(_mm_cmpeq_epi32(v_ida, vsender))) as usize);
        let mb = (_mm256_movemask_pd(_mm256_cmp_pd::<_CMP_LE_OQ>(d2b, vmax)) as usize)
            & !(_mm_movemask_ps(_mm_castsi128_ps(_mm_cmpeq_epi32(v_idb, vsender))) as usize);

        // SAFETY: write_idx <= i, so write_idx + 4 <= i + 4 < len, and after adding POPCNT_4[ma] <= 4,
        // write_idx + 4 <= i + 8 <= len <= out.capacity().
        unsafe {
            let shufa = _mm_loadu_si128(COMPACT_4X32_SHUF.get_unchecked(ma).as_ptr().cast());
            _mm_storeu_si128(out_ptr.add(write_idx).cast(), _mm_shuffle_epi8(v_ida, shufa));
            write_idx += POPCNT_4[ma];

            let shufb = _mm_loadu_si128(COMPACT_4X32_SHUF.get_unchecked(mb).as_ptr().cast());
            _mm_storeu_si128(out_ptr.add(write_idx).cast(), _mm_shuffle_epi8(v_idb, shufb));
            write_idx += POPCNT_4[mb];
        }
        i += 8;
    }

    while i < end4 {
        // SAFETY: i + 4 <= len.
        let (r0, r1, r2, r3) = unsafe {
            let base = candidates.as_ptr().add(i);
            (
                _mm_loadu_ps(base.cast()),
                _mm_loadu_ps(base.add(1).cast()),
                _mm_loadu_ps(base.add(2).cast()),
                _mm_loadu_ps(base.add(3).cast()),
            )
        };
        let t0 = _mm_unpacklo_ps(r0, r1);
        let t1 = _mm_unpacklo_ps(r2, r3);
        let t2 = _mm_unpackhi_ps(r0, r1);
        let t3 = _mm_unpackhi_ps(r2, r3);

        let v_id = _mm_castps_si128(_mm_movelh_ps(t0, t1));
        let px = _mm256_cvtps_pd(_mm_movehl_ps(t1, t0));
        let py = _mm256_cvtps_pd(_mm_movelh_ps(t2, t3));
        let pz = _mm256_cvtps_pd(_mm_movehl_ps(t3, t2));

        let dx = _mm256_sub_pd(vsx, px);
        let dy = _mm256_sub_pd(vsy, py);
        let dz = _mm256_sub_pd(vsz, pz);
        let d2 = _mm256_add_pd(
            _mm256_add_pd(_mm256_mul_pd(dx, dx), _mm256_mul_pd(dy, dy)),
            _mm256_mul_pd(dz, dz),
        );
        let dist_mask = _mm256_movemask_pd(_mm256_cmp_pd::<_CMP_LE_OQ>(d2, vmax)) as usize;
        let self_mask =
            _mm_movemask_ps(_mm_castsi128_ps(_mm_cmpeq_epi32(v_id, vsender))) as usize;
        let keep_mask = dist_mask & !self_mask;

        // SAFETY: write_idx <= i, so write_idx + 4 <= i + 4 <= len <= out.capacity().
        unsafe {
            let shuf = _mm_loadu_si128(COMPACT_4X32_SHUF.get_unchecked(keep_mask).as_ptr().cast());
            let compacted = _mm_shuffle_epi8(v_id, shuf);
            _mm_storeu_si128(out_ptr.add(write_idx).cast(), compacted);
        }
        write_idx += POPCNT_4[keep_mask];
        i += 4;
    }

    while i < len {
        // SAFETY: i < len and write_idx <= i < len <= out.capacity().
        unsafe {
            let cand = candidates.get_unchecked(i);
            let dx = sx - f64::from(cand.pos[0]);
            let dy = sy - f64::from(cand.pos[1]);
            let dz = sz - f64::from(cand.pos[2]);
            let keep = ((dx * dx + dy * dy + dz * dz) <= max_range_sq)
                & (cand.dpnid != sender_dpnid);
            out_ptr.add(write_idx).write(cand.dpnid);
            write_idx += usize::from(keep);
        }
        i += 1;
    }

    // SAFETY: indices 0..write_idx were all initialized with valid u32 values.
    unsafe {
        out.set_len(write_idx);
    }
}

/// 4-wide SSSE3/AVX radio filter + PSHUFB single-store branchless compaction over `VonCandidate` slice.
#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
#[target_feature(enable = "avx,ssse3,sse2")]
unsafe fn filter_radio_candidates_avx_branchless(
    candidates: &[VonCandidate],
    sender_dpnid: u32,
    freq_khz: u32,
    out: &mut Vec<u32>,
) {
    #[cfg(target_arch = "x86")]
    use core::arch::x86::*;
    #[cfg(target_arch = "x86_64")]
    use core::arch::x86_64::*;

    let len = candidates.len();
    debug_assert!(out.is_empty() && out.capacity() >= len);

    let target = Some(freq_khz);
    let out_ptr: *mut u32 = out.as_mut_ptr();
    let mut write_idx = 0usize;
    let mut i = 0usize;
    let end4 = len & !3;

    while i < end4 {
        // SAFETY: i + 4 <= len.
        let (c0, c1, c2, c3) = unsafe {
            (
                candidates.get_unchecked(i),
                candidates.get_unchecked(i + 1),
                candidates.get_unchecked(i + 2),
                candidates.get_unchecked(i + 3),
            )
        };
        let m0 = usize::from((c0.radio_freq_khz == target) & (c0.dpnid != sender_dpnid));
        let m1 = usize::from((c1.radio_freq_khz == target) & (c1.dpnid != sender_dpnid));
        let m2 = usize::from((c2.radio_freq_khz == target) & (c2.dpnid != sender_dpnid));
        let m3 = usize::from((c3.radio_freq_khz == target) & (c3.dpnid != sender_dpnid));
        let keep_mask = m0 | (m1 << 1) | (m2 << 2) | (m3 << 3);
        let v_id = _mm_set_epi32(
            c3.dpnid as i32,
            c2.dpnid as i32,
            c1.dpnid as i32,
            c0.dpnid as i32,
        );
        // SAFETY: write_idx <= i, so write_idx + 4 <= i + 4 <= len <= out.capacity().
        unsafe {
            let shuf = _mm_loadu_si128(COMPACT_4X32_SHUF.get_unchecked(keep_mask).as_ptr().cast());
            let compacted = _mm_shuffle_epi8(v_id, shuf);
            _mm_storeu_si128(out_ptr.add(write_idx).cast(), compacted);
        }
        write_idx += POPCNT_4[keep_mask];
        i += 4;
    }

    while i < len {
        // SAFETY: i < len and write_idx <= i < len <= out.capacity().
        unsafe {
            let cand = candidates.get_unchecked(i);
            let keep = (cand.radio_freq_khz == target) & (cand.dpnid != sender_dpnid);
            out_ptr.add(write_idx).write(cand.dpnid);
            write_idx += usize::from(keep);
        }
        i += 1;
    }

    // SAFETY: 0..write_idx initialized above.
    unsafe {
        out.set_len(write_idx);
    }
}

/// 4-wide SSSE3/AVX radio frequency filter + PSHUFB single-store branchless compaction over SoA arrays.
#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
#[target_feature(enable = "avx,ssse3,sse2")]
unsafe fn filter_radio_soa_avx_branchless(
    dpnids: &[u32],
    freqs: &[u32],
    sender_dpnid: u32,
    freq_khz: u32,
    out: &mut Vec<u32>,
) {
    #[cfg(target_arch = "x86")]
    use core::arch::x86::*;
    #[cfg(target_arch = "x86_64")]
    use core::arch::x86_64::*;

    let len = dpnids.len();
    debug_assert_eq!(freqs.len(), len);
    debug_assert!(out.is_empty() && out.capacity() >= len);

    let vfreq = _mm_set1_epi32(freq_khz as i32);
    let vsender = _mm_set1_epi32(sender_dpnid as i32);
    let out_ptr: *mut u32 = out.as_mut_ptr();
    let mut write_idx = 0usize;
    let mut i = 0usize;
    let end4 = len & !3;

    while i < end4 {
        // SAFETY: i + 4 <= len == freqs.len() == dpnids.len().
        let (vf, v_id) = unsafe {
            (
                _mm_loadu_si128(freqs.as_ptr().add(i).cast()),
                _mm_loadu_si128(dpnids.as_ptr().add(i).cast()),
            )
        };
        let eq_freq = _mm_cmpeq_epi32(vf, vfreq);
        let eq_self = _mm_cmpeq_epi32(v_id, vsender);
        let keep = _mm_andnot_si128(eq_self, eq_freq);
        let keep_mask = _mm_movemask_ps(_mm_castsi128_ps(keep)) as usize;

        // SAFETY: write_idx <= i, so write_idx + 4 <= i + 4 <= len <= out.capacity().
        unsafe {
            let shuf = _mm_loadu_si128(COMPACT_4X32_SHUF.get_unchecked(keep_mask).as_ptr().cast());
            let compacted = _mm_shuffle_epi8(v_id, shuf);
            _mm_storeu_si128(out_ptr.add(write_idx).cast(), compacted);
        }
        write_idx += POPCNT_4[keep_mask];
        i += 4;
    }

    while i < len {
        // SAFETY: i < len and write_idx <= i < len <= out.capacity().
        unsafe {
            let id = *dpnids.get_unchecked(i);
            let keep = (*freqs.get_unchecked(i) == freq_khz) & (id != sender_dpnid);
            out_ptr.add(write_idx).write(id);
            write_idx += usize::from(keep);
        }
        i += 1;
    }

    // SAFETY: 0..write_idx initialized above.
    unsafe {
        out.set_len(write_idx);
    }
}

/// Portable scalar branchless compaction for SoA proximity scan (non-AVX CPUs).
#[inline]
fn filter_direct_soa_scalar_branchless(
    dpnids: &[u32],
    xs: &[f64],
    ys: &[f64],
    zs: &[f64],
    sender_idx: usize,
    sx: f64,
    sy: f64,
    sz: f64,
    max_range_sq: f64,
    out: &mut Vec<u32>,
) {
    let len = dpnids.len();
    debug_assert!(out.is_empty() && out.capacity() >= len);
    let spare = out.spare_capacity_mut();
    let mut write_idx = 0usize;
    for i in 0..len {
        let dx = sx - xs[i];
        let dy = sy - ys[i];
        let dz = sz - zs[i];
        let keep = ((dx * dx + dy * dy + dz * dz) <= max_range_sq) & (i != sender_idx);
        // SAFETY: write_idx <= i < len <= spare.len().
        unsafe {
            spare.get_unchecked_mut(write_idx).write(dpnids[i]);
        }
        write_idx += usize::from(keep);
    }
    // SAFETY: 0..write_idx initialized above.
    unsafe {
        out.set_len(write_idx);
    }
}

/// Portable scalar branchless compaction for `VonCandidate` proximity scan (non-AVX CPUs).
#[inline]
fn filter_direct_candidates_scalar_branchless(
    candidates: &[VonCandidate],
    sender_dpnid: u32,
    sx: f64,
    sy: f64,
    sz: f64,
    max_range_sq: f64,
    out: &mut Vec<u32>,
) {
    let len = candidates.len();
    debug_assert!(out.is_empty() && out.capacity() >= len);
    let spare = out.spare_capacity_mut();
    let mut write_idx = 0usize;
    for cand in candidates {
        let dx = sx - f64::from(cand.pos[0]);
        let dy = sy - f64::from(cand.pos[1]);
        let dz = sz - f64::from(cand.pos[2]);
        let keep =
            ((dx * dx + dy * dy + dz * dz) <= max_range_sq) & (cand.dpnid != sender_dpnid);
        // SAFETY: write_idx < len <= spare.len().
        unsafe {
            spare.get_unchecked_mut(write_idx).write(cand.dpnid);
        }
        write_idx += usize::from(keep);
    }
    // SAFETY: 0..write_idx initialized above.
    unsafe {
        out.set_len(write_idx);
    }
}

/// Zero-allocation VoN proximity and radio fanout engine with per-sender rate limiting.
///
/// Peer coordinates, DPNIDs, and radio frequencies are stored in hot Structure-of-Arrays
/// (SoA) vectors while rate-limiter token buckets live in a separate cold vector, maximizing
/// cache density and SIMD/branchless fanout performance at 240+ players.
#[derive(Debug, Clone)]
pub struct VonRelayEngine {
    config: VonRelayConfig,
    dpnids: Vec<u32>,
    xs: Vec<f64>,
    ys: Vec<f64>,
    zs: Vec<f64>,
    /// `0` denotes no tuned radio frequency (`None` or `Some(0)`, neither of which
    /// matches `freq_khz > 0`).
    radio_freqs: Vec<u32>,
    buckets: Vec<VonPeerBuckets>,
    index_by_dpnid: HashMap<u32, usize, FxU32BuildHasher>,
    stats: VonRelayStats,
    use_avx: bool,
}

impl Default for VonRelayEngine {
    fn default() -> Self {
        Self::new(VonRelayConfig::default())
    }
}

impl VonRelayEngine {
    pub fn new(config: VonRelayConfig) -> Self {
        Self::with_capacity(0, config)
    }

    /// Pre-allocates peer storage up front so steady-state routing performs zero heap allocations.
    pub fn with_capacity(capacity: usize, config: VonRelayConfig) -> Self {
        Self {
            config,
            dpnids: Vec::with_capacity(capacity),
            xs: Vec::with_capacity(capacity),
            ys: Vec::with_capacity(capacity),
            zs: Vec::with_capacity(capacity),
            radio_freqs: Vec::with_capacity(capacity),
            buckets: Vec::with_capacity(capacity),
            index_by_dpnid: HashMap::with_capacity_and_hasher(capacity, FxU32BuildHasher::default()),
            stats: VonRelayStats::default(),
            use_avx: detect_avx(),
        }
    }

    pub const fn config(&self) -> VonRelayConfig {
        self.config
    }

    pub fn set_config(&mut self, config: VonRelayConfig) {
        self.config = config;
        for b in &mut self.buckets {
            b.pkt_bucket.sync_cap(config.packet_limit);
            b.byte_bucket.sync_cap(config.byte_limit);
        }
    }

    pub const fn stats(&self) -> &VonRelayStats {
        &self.stats
    }

    pub fn peer_count(&self) -> usize {
        self.dpnids.len()
    }

    pub fn register_peer(&mut self, dpnid: u32, pos: [f32; 3]) {
        let x = f64::from(pos[0]);
        let y = f64::from(pos[1]);
        let z = f64::from(pos[2]);
        if let Some(&idx) = self.index_by_dpnid.get(&dpnid) {
            self.xs[idx] = x;
            self.ys[idx] = y;
            self.zs[idx] = z;
            return;
        }
        let idx = self.dpnids.len();
        self.dpnids.push(dpnid);
        self.xs.push(x);
        self.ys.push(y);
        self.zs.push(z);
        self.radio_freqs.push(0);
        self.buckets.push(VonPeerBuckets {
            pkt_bucket: TokenBucket::new(self.config.packet_limit),
            byte_bucket: TokenBucket::new(self.config.byte_limit),
        });
        self.index_by_dpnid.insert(dpnid, idx);
    }

    #[inline]
    pub fn update_peer_position(&mut self, dpnid: u32, pos: [f32; 3]) -> bool {
        if let Some(&idx) = self.index_by_dpnid.get(&dpnid) {
            self.xs[idx] = f64::from(pos[0]);
            self.ys[idx] = f64::from(pos[1]);
            self.zs[idx] = f64::from(pos[2]);
            true
        } else {
            false
        }
    }

    #[inline]
    pub fn set_peer_radio_freq(&mut self, dpnid: u32, radio_freq_khz: Option<u32>) -> bool {
        if let Some(&idx) = self.index_by_dpnid.get(&dpnid) {
            self.radio_freqs[idx] = radio_freq_khz.unwrap_or(0);
            true
        } else {
            false
        }
    }

    pub fn unregister_peer(&mut self, dpnid: u32) -> bool {
        let Some(idx) = self.index_by_dpnid.remove(&dpnid) else {
            return false;
        };
        let last = self.dpnids.len() - 1;
        self.dpnids.swap_remove(idx);
        self.xs.swap_remove(idx);
        self.ys.swap_remove(idx);
        self.zs.swap_remove(idx);
        self.radio_freqs.swap_remove(idx);
        self.buckets.swap_remove(idx);
        if idx != last {
            let moved_dpnid = self.dpnids[idx];
            self.index_by_dpnid.insert(moved_dpnid, idx);
        }
        true
    }

    #[inline]
    fn validate_and_consume_sender_quota(
        &mut self,
        frame: &VonVoiceFrame<'_>,
        now_us: u64,
    ) -> Result<usize, VonRouteOutcome> {
        if self.config.disable_von {
            self.stats.dropped_disabled += 1;
            return Err(VonRouteOutcome::Disabled);
        }
        if frame.payload.is_empty() || frame.payload.len() > self.config.max_payload_bytes {
            self.stats.dropped_invalid_frame += 1;
            return Err(VonRouteOutcome::InvalidFrame);
        }
        let Ok(payload_len_u32) = u32::try_from(frame.payload.len()) else {
            self.stats.dropped_invalid_frame += 1;
            return Err(VonRouteOutcome::InvalidFrame);
        };
        let Some(&sender_idx) = self.index_by_dpnid.get(&frame.sender_dpnid) else {
            self.stats.dropped_unknown_sender += 1;
            return Err(VonRouteOutcome::UnknownSender);
        };
        let peer = &mut self.buckets[sender_idx];
        peer.pkt_bucket.refill(self.config.packet_limit, now_us);
        peer.byte_bucket.refill(self.config.byte_limit, now_us);
        if !peer.pkt_bucket.has_units(1) || !peer.byte_bucket.has_units(payload_len_u32) {
            self.stats.dropped_rate_limited += 1;
            return Err(VonRouteOutcome::RateLimited);
        }
        peer.pkt_bucket.deduct_units(1);
        peer.byte_bucket.deduct_units(payload_len_u32);
        Ok(sender_idx)
    }

    /// Single quota charge and one delivery per eligible peer, including
    /// peers reached through both the direct and radio paths. None from
    /// the listener lookup means blocked or disconnected.
    pub fn route_speech(
        &mut self,
        frame: &VonVoiceFrame<'_>,
        now_us: u64,
        level: i32,
        device: VoiceDevice,
        mut listener: impl FnMut(u32) -> Option<VoiceDevice>,
        out: &mut Vec<u32>,
    ) -> VonRouteOutcome {
        out.clear();
        let sender_idx = match self.validate_and_consume_sender_quota(frame, now_us) {
            Ok(idx) => idx,
            Err(outcome) => return outcome,
        };
        // Server policy relative to normal speech. The channel header and
        // inputRange in an incoming UDP packet never extend this radius.
        let scale: f64 = if device == VoiceDevice::Megaphone {
            4.0
        } else {
            match level {
                0 => 3.0 / 5.0,
                2 => 8.0 / 5.0,
                _ => 1.0,
            }
        };
        let range_sq = self.config.direct_range_sq_f64() * scale * scale;
        let sx = self.xs[sender_idx];
        let sy = self.ys[sender_idx];
        let sz = self.zs[sender_idx];
        let can_direct = sx.is_finite() && sy.is_finite() && sz.is_finite() && range_sq > 0.0;
        let is_radio = matches!(device, VoiceDevice::Radio(_));

        if can_direct || is_radio {
            let len = self.dpnids.len();
            let dpnids = &self.dpnids[..len];
            let xs = &self.xs[..len];
            let ys = &self.ys[..len];
            let zs = &self.zs[..len];
            for i in 0..len {
                if i == sender_idx {
                    continue;
                }
                let nearby = if can_direct {
                    // Since sx/sy/sz and range_sq are finite, any NaN or +/-inf
                    // peer coordinate produces NaN or +inf dist_sq, which evaluates
                    // `<= range_sq` to false without per-peer finite branches.
                    let dx = sx - xs[i];
                    let dy = sy - ys[i];
                    let dz = sz - zs[i];
                    (dx * dx + dy * dy + dz * dz) <= range_sq
                } else {
                    false
                };
                if !nearby && !is_radio {
                    continue;
                }
                let peer_dpnid = dpnids[i];
                if let Some(receiver) = listener(peer_dpnid)
                    && (nearby || receiver == device)
                {
                    out.push(peer_dpnid);
                }
            }
        }
        self.stats.frames_relayed += 1;
        self.stats.recipients_delivered += out.len() as u64;
        VonRouteOutcome::Relayed {
            recipient_count: out.len(),
        }
    }

    /// Populates `out_recipients` with all eligible listeners without heap allocation.
    pub fn route_frame(
        &mut self,
        frame: &VonVoiceFrame<'_>,
        now_us: u64,
        out_recipients: &mut Vec<u32>,
    ) -> VonRouteOutcome {
        out_recipients.clear();
        let sender_idx = match self.validate_and_consume_sender_quota(frame, now_us) {
            Ok(idx) => idx,
            Err(outcome) => return outcome,
        };
        let len = self.dpnids.len();
        let dpnids = &self.dpnids[..len];

        match frame.channel {
            VonChannel::Direct => {
                let max_range_sq = self.config.direct_range_sq_f64();
                let sx = self.xs[sender_idx];
                let sy = self.ys[sender_idx];
                let sz = self.zs[sender_idx];
                if sx.is_finite() && sy.is_finite() && sz.is_finite() && max_range_sq > 0.0 {
                    let xs = &self.xs[..len];
                    let ys = &self.ys[..len];
                    let zs = &self.zs[..len];
                    if out_recipients.capacity() >= len {
                        #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
                        if self.use_avx {
                            // SAFETY: `use_avx` verified runtime AVX+SSSE3+SSE2; capacity >= len.
                            unsafe {
                                filter_direct_soa_avx_branchless(
                                    dpnids,
                                    xs,
                                    ys,
                                    zs,
                                    frame.sender_dpnid,
                                    sx,
                                    sy,
                                    sz,
                                    max_range_sq,
                                    out_recipients,
                                );
                            }
                        } else {
                            filter_direct_soa_scalar_branchless(
                                dpnids,
                                xs,
                                ys,
                                zs,
                                sender_idx,
                                sx,
                                sy,
                                sz,
                                max_range_sq,
                                out_recipients,
                            );
                        }
                        #[cfg(not(any(target_arch = "x86", target_arch = "x86_64")))]
                        filter_direct_soa_scalar_branchless(
                            dpnids,
                            xs,
                            ys,
                            zs,
                            sender_idx,
                            sx,
                            sy,
                            sz,
                            max_range_sq,
                            out_recipients,
                        );
                    } else {
                        for i in 0..len {
                            let dx = sx - xs[i];
                            let dy = sy - ys[i];
                            let dz = sz - zs[i];
                            if (dx * dx + dy * dy + dz * dz) <= max_range_sq && i != sender_idx {
                                out_recipients.push(dpnids[i]);
                            }
                        }
                    }
                }
            }
            VonChannel::Radio { freq_khz } => {
                if freq_khz > 0 {
                    let freqs = &self.radio_freqs[..len];
                    if out_recipients.capacity() >= len {
                        #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
                        if self.use_avx {
                            // SAFETY: `use_avx` verified runtime AVX+SSSE3+SSE2; capacity >= len.
                            unsafe {
                                filter_radio_soa_avx_branchless(
                                    dpnids,
                                    freqs,
                                    frame.sender_dpnid,
                                    freq_khz,
                                    out_recipients,
                                );
                            }
                        } else {
                            let spare = out_recipients.spare_capacity_mut();
                            let mut write_idx = 0usize;
                            for i in 0..len {
                                let keep = (freqs[i] == freq_khz) & (i != sender_idx);
                                // SAFETY: write_idx <= i < len <= spare.len().
                                unsafe {
                                    spare.get_unchecked_mut(write_idx).write(dpnids[i]);
                                }
                                write_idx += usize::from(keep);
                            }
                            // SAFETY: 0..write_idx initialized above.
                            unsafe {
                                out_recipients.set_len(write_idx);
                            }
                        }
                        #[cfg(not(any(target_arch = "x86", target_arch = "x86_64")))]
                        {
                            let spare = out_recipients.spare_capacity_mut();
                            let mut write_idx = 0usize;
                            for i in 0..len {
                                let keep = (freqs[i] == freq_khz) & (i != sender_idx);
                                // SAFETY: write_idx <= i < len <= spare.len().
                                unsafe {
                                    spare.get_unchecked_mut(write_idx).write(dpnids[i]);
                                }
                                write_idx += usize::from(keep);
                            }
                            // SAFETY: 0..write_idx initialized above.
                            unsafe {
                                out_recipients.set_len(write_idx);
                            }
                        }
                    } else {
                        for i in 0..len {
                            if freqs[i] == freq_khz && i != sender_idx {
                                out_recipients.push(dpnids[i]);
                            }
                        }
                    }
                }
            }
        }

        let count = out_recipients.len();
        self.stats.frames_relayed += 1;
        self.stats.recipients_delivered += count as u64;
        VonRouteOutcome::Relayed {
            recipient_count: count,
        }
    }

    /// Zero-allocation routing over an external spatial-grid candidate slice.
    pub fn route_with_candidates(
        &mut self,
        frame: &VonVoiceFrame<'_>,
        sender_pos: [f32; 3],
        candidates: &[VonCandidate],
        now_us: u64,
        out_recipients: &mut Vec<u32>,
    ) -> VonRouteOutcome {
        out_recipients.clear();
        if let Err(outcome) = self.validate_and_consume_sender_quota(frame, now_us) {
            return outcome;
        }
        let sender_dpnid = frame.sender_dpnid;
        match frame.channel {
            VonChannel::Direct => {
                let max_range_sq = self.config.direct_range_sq_f64();
                if pos_is_finite(sender_pos) && max_range_sq > 0.0 {
                    let sx = f64::from(sender_pos[0]);
                    let sy = f64::from(sender_pos[1]);
                    let sz = f64::from(sender_pos[2]);
                    if out_recipients.capacity() >= candidates.len() {
                        #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
                        if self.use_avx {
                            // SAFETY: `use_avx` verified runtime AVX support; capacity >= candidates.len().
                            unsafe {
                                filter_direct_candidates_avx_branchless(
                                    candidates,
                                    sender_dpnid,
                                    sx,
                                    sy,
                                    sz,
                                    max_range_sq,
                                    out_recipients,
                                );
                            }
                        } else {
                            filter_direct_candidates_scalar_branchless(
                                candidates,
                                sender_dpnid,
                                sx,
                                sy,
                                sz,
                                max_range_sq,
                                out_recipients,
                            );
                        }
                        #[cfg(not(any(target_arch = "x86", target_arch = "x86_64")))]
                        filter_direct_candidates_scalar_branchless(
                            candidates,
                            sender_dpnid,
                            sx,
                            sy,
                            sz,
                            max_range_sq,
                            out_recipients,
                        );
                    } else {
                        for cand in candidates {
                            let dx = sx - f64::from(cand.pos[0]);
                            let dy = sy - f64::from(cand.pos[1]);
                            let dz = sz - f64::from(cand.pos[2]);
                            if (dx * dx + dy * dy + dz * dz) <= max_range_sq
                                && cand.dpnid != sender_dpnid
                            {
                                out_recipients.push(cand.dpnid);
                            }
                        }
                    }
                }
            }
            VonChannel::Radio { freq_khz } => {
                if freq_khz > 0 {
                    let target = Some(freq_khz);
                    if out_recipients.capacity() >= candidates.len() {
                        #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
                        if self.use_avx {
                            // SAFETY: `use_avx` verified AVX+SSSE3+SSE2; capacity >= candidates.len().
                            unsafe {
                                filter_radio_candidates_avx_branchless(
                                    candidates,
                                    sender_dpnid,
                                    freq_khz,
                                    out_recipients,
                                );
                            }
                        } else {
                            let spare = out_recipients.spare_capacity_mut();
                            let mut write_idx = 0usize;
                            for cand in candidates {
                                let keep =
                                    (cand.radio_freq_khz == target) & (cand.dpnid != sender_dpnid);
                                // SAFETY: write_idx < candidates.len() <= spare.len().
                                unsafe {
                                    spare.get_unchecked_mut(write_idx).write(cand.dpnid);
                                }
                                write_idx += usize::from(keep);
                            }
                            // SAFETY: 0..write_idx initialized above.
                            unsafe {
                                out_recipients.set_len(write_idx);
                            }
                        }
                        #[cfg(not(any(target_arch = "x86", target_arch = "x86_64")))]
                        {
                            let spare = out_recipients.spare_capacity_mut();
                            let mut write_idx = 0usize;
                            for cand in candidates {
                                let keep =
                                    (cand.radio_freq_khz == target) & (cand.dpnid != sender_dpnid);
                                // SAFETY: write_idx < candidates.len() <= spare.len().
                                unsafe {
                                    spare.get_unchecked_mut(write_idx).write(cand.dpnid);
                                }
                                write_idx += usize::from(keep);
                            }
                            // SAFETY: 0..write_idx initialized above.
                            unsafe {
                                out_recipients.set_len(write_idx);
                            }
                        }
                    } else {
                        for cand in candidates {
                            if cand.radio_freq_khz == target && cand.dpnid != sender_dpnid {
                                out_recipients.push(cand.dpnid);
                            }
                        }
                    }
                }
            }
        }
        let count = out_recipients.len();
        self.stats.frames_relayed += 1;
        self.stats.recipients_delivered += count as u64;
        VonRouteOutcome::Relayed {
            recipient_count: count,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn speech_uses_server_level_radio_and_megaphone_with_one_quota_charge() {
        use VoiceDevice::*;
        let mut relay = VonRelayEngine::default();
        for (id, x) in [(1, 0.), (2, 24.), (3, 40.), (4, 64.), (5, 160.), (6, 300.), (7, 300.)] {
            relay.register_peer(id, [x, 0., 0.]);
        }
        let frame = VonVoiceFrame::new(1, VonChannel::Direct, 7, 20, &[1, 2, 3]);
        let mut out = Vec::new();
        let devices = |id| match id {
            2 | 6 => Some(Radio(0)),
            7 => Some(Radio(1)),
            3 => Option::None, // blocked
            _ => Some(None),
        };
        for (level, device, expected) in [
            (0, None, vec![2]),
            (2, None, vec![2, 4]),
            (1, Radio(0), vec![2, 6]),
            (1, Radio(1), vec![2, 7]),
            (1, Megaphone, vec![2, 4, 5]),
        ] {
            relay.route_speech(&frame, 1, level, device, devices, &mut out);
            assert_eq!(out, expected);
        }
        assert_eq!(relay.stats().frames_relayed, 5);
        assert_eq!(relay.stats().recipients_delivered, 10);
        relay.unregister_peer(6);
        relay.route_speech(&frame, 1, 1, Radio(0), devices, &mut out);
        assert_eq!(out, [2]);
        relay.set_config(VonRelayConfig { disable_von: true, ..Default::default() });
        assert_eq!(relay.route_speech(&frame, 1, 1, Radio(0), devices, &mut out), VonRouteOutcome::Disabled);
        assert!(out.is_empty());
    }

    #[test]
    fn direct_proximity_excludes_sender_and_far_peers_and_clamps_quality() {
        let mut engine = VonRelayEngine::with_capacity(8, VonRelayConfig::default());
        engine.register_peer(1, [6500.0, 10.0, 2500.0]);
        engine.register_peer(2, [6539.5, 10.0, 2500.0]); // 39.5m away (in)
        engine.register_peer(3, [6540.5, 10.0, 2500.0]); // 40.5m away (out)
        engine.register_peer(4, [6500.0, 10.0, 2540.0]); // 40.0m exact boundary (in)

        let frame = VonVoiceFrame::new(1, VonChannel::Direct, 1, 30, &[0xAA; 80]);
        assert_eq!(frame.clamped_quality(20), 20);
        assert_eq!(frame.clamped_quality(99), 30);

        let mut recipients = Vec::with_capacity(8);
        let outcome = engine.route_frame(&frame, 1_000_000, &mut recipients);
        assert_eq!(
            outcome,
            VonRouteOutcome::Relayed {
                recipient_count: 2
            }
        );
        assert_eq!(recipients, vec![2, 4]);
        assert_eq!(engine.stats().frames_relayed, 1);
        assert_eq!(engine.stats().recipients_delivered, 2);
    }

    #[test]
    fn radio_channel_ignores_distance_and_matches_frequency() {
        let mut engine = VonRelayEngine::with_capacity(4, VonRelayConfig::default());
        engine.register_peer(10, [100.0, 0.0, 100.0]);
        engine.register_peer(20, [9000.0, 0.0, 9000.0]);
        engine.register_peer(30, [9005.0, 0.0, 9005.0]);
        assert!(engine.set_peer_radio_freq(10, Some(87_800)));
        assert!(engine.set_peer_radio_freq(20, Some(87_800)));
        assert!(engine.set_peer_radio_freq(30, Some(91_500)));

        let frame = VonVoiceFrame::new(10, VonChannel::Radio { freq_khz: 87_800 }, 7, 20, &[1, 2, 3]);
        let mut recipients = Vec::with_capacity(4);
        let outcome = engine.route_frame(&frame, 100, &mut recipients);
        assert_eq!(
            outcome,
            VonRouteOutcome::Relayed {
                recipient_count: 1
            }
        );
        assert_eq!(recipients, vec![20]);
    }

    #[test]
    fn disable_von_kill_switch_and_packet_byte_rate_limiters_drop_cleanly() {
        let cfg = VonRelayConfig {
            disable_von: true,
            ..VonRelayConfig::default()
        };
        let mut engine = VonRelayEngine::with_capacity(4, cfg);
        engine.register_peer(1, [0.0, 0.0, 0.0]);
        engine.register_peer(2, [5.0, 0.0, 0.0]);
        let mut recipients = Vec::with_capacity(4);
        let frame = VonVoiceFrame::new(1, VonChannel::Direct, 1, 20, &[0x11; 64]);
        assert_eq!(
            engine.route_frame(&frame, 0, &mut recipients),
            VonRouteOutcome::Disabled
        );
        assert!(recipients.is_empty());
        assert_eq!(engine.stats().dropped_disabled, 1);

        // Enable VoN with tight byte + packet caps.
        engine.set_config(VonRelayConfig {
            disable_von: false,
            direct_range_m: 40.0,
            von_codec_quality: 20,
            max_payload_bytes: 256,
            packet_limit: ChannelBucketConfig::new(50, 3),
            byte_limit: ChannelBucketConfig::new(1_000, 200),
        });
        // Unregistered sender & invalid oversized frame.
        assert_eq!(
            engine.route_frame(
                &VonVoiceFrame::new(999, VonChannel::Direct, 1, 20, &[1; 10]),
                0,
                &mut recipients
            ),
            VonRouteOutcome::UnknownSender
        );
        assert_eq!(
            engine.route_frame(
                &VonVoiceFrame::new(1, VonChannel::Direct, 2, 20, &[1; 300]),
                0,
                &mut recipients
            ),
            VonRouteOutcome::InvalidFrame
        );

        // Two 100-byte packets succeed within 200B burst; third immediately trips byte limiter.
        let p100 = VonVoiceFrame::new(1, VonChannel::Direct, 3, 20, &[0x22; 100]);
        assert_eq!(
            engine.route_frame(&p100, 0, &mut recipients),
            VonRouteOutcome::Relayed { recipient_count: 1 }
        );
        assert_eq!(
            engine.route_frame(&p100, 0, &mut recipients),
            VonRouteOutcome::Relayed { recipient_count: 1 }
        );
        assert_eq!(
            engine.route_frame(&p100, 0, &mut recipients),
            VonRouteOutcome::RateLimited
        );
        assert!(recipients.is_empty());

        // After 150ms (+150 bytes @ 1000B/s), one more 100B frame succeeds.
        assert_eq!(
            engine.route_frame(&p100, 150_000, &mut recipients),
            VonRouteOutcome::Relayed { recipient_count: 1 }
        );
        assert!(engine.unregister_peer(2));
        assert_eq!(engine.peer_count(), 1);
    }

    #[test]
    fn route_with_candidates_reuses_buffer_with_zero_allocs() {
        let mut engine = VonRelayEngine::with_capacity(4, VonRelayConfig::default());
        engine.register_peer(1, [0.0, 0.0, 0.0]);
        let candidates = [
            VonCandidate {
                dpnid: 1,
                pos: [100.0, 0.0, 100.0],
                radio_freq_khz: None,
            },
            VonCandidate {
                dpnid: 2,
                pos: [110.0, 0.0, 100.0],
                radio_freq_khz: None,
            },
            VonCandidate {
                dpnid: 3,
                pos: [200.0, 0.0, 100.0],
                radio_freq_khz: None,
            },
        ];
        let mut out = Vec::with_capacity(4);
        let initial_cap = out.capacity();
        let frame = VonVoiceFrame::new(1, VonChannel::Direct, 1, 20, &[0x55; 48]);
        assert_eq!(
            engine.route_with_candidates(&frame, [100.0, 0.0, 100.0], &candidates, 50_000, &mut out),
            VonRouteOutcome::Relayed { recipient_count: 1 }
        );
        assert_eq!(out, vec![2]);
        assert_eq!(out.capacity(), initial_cap);
    }

    #[test]
    fn von_wire_packet_0xc1c1a027_roundtrip_and_server_retransmit() {
        assert!(is_von_transport_flags(0x0008));
        assert!(is_von_transport_flags(0xC008));
        assert!(!is_von_transport_flags(0x8001));
        assert_eq!(retail_opus_bitrate_bps(1), 3_950);
        assert_eq!(retail_opus_bitrate_bps(10), 24_600);

        // Client -> Server opcode 7 (11B hdr + 20B channel hdr + 4B f32 input_range + 4B Opus).
        let mut client_raw = Vec::new();
        client_raw.extend_from_slice(&VON_MESSAGE_MAGIC.to_le_bytes());
        client_raw.extend_from_slice(&42u32.to_le_bytes());
        client_raw.push(VonOpcode::VoiceData as u8);
        client_raw.extend_from_slice(&28u16.to_le_bytes());
        client_raw.extend_from_slice(&[1, 2, 3, 4]); // channel_prefix
        client_raw.extend_from_slice(&0x1122_3344u32.to_le_bytes());
        client_raw.extend_from_slice(&[5; 10]); // channel_tail
        client_raw.extend_from_slice(&[0x00, 0x04]); // trailing 2B before input_range
        client_raw.extend_from_slice(&5.0f32.to_le_bytes());
        client_raw.extend_from_slice(&[0xAA, 0xBB, 0xCC, 0xDD]);

        let decoded = VonClientVoiceData::decode(&client_raw).unwrap();
        assert_eq!(decoded.dpnid, 42);
        assert_eq!(decoded.input_range, 5.0);
        assert_eq!(decoded.opus_payload, &[0xAA, 0xBB, 0xCC, 0xDD]);

        let mut retransmit = Vec::new();
        decoded
            .encode_server_retransmit_into(1, 0x04, None, &mut retransmit)
            .unwrap();
        let out_pkt = VonWirePacket::decode(&retransmit).unwrap();
        assert_eq!(out_pkt.dpnid, 42);
        assert_eq!(out_pkt.opcode, VonOpcode::VoiceData);
        // 20B channel header + 1B has_routing_meta(0) + 4B Opus = 25B
        assert_eq!(out_pkt.body.len(), 25);
        assert_eq!(u32::from_le_bytes(out_pkt.body[4..8].try_into().unwrap()), 0x0104);
        assert_eq!(u16::from_le_bytes(out_pkt.body[18..20].try_into().unwrap()), 5);
        assert_eq!(out_pkt.body[20], 0);
        assert_eq!(&out_pkt.body[21..], &[0xAA, 0xBB, 0xCC, 0xDD]);

        // StopSpeaking opcode 4 with empty body.
        let mut stop = Vec::new();
        VonWirePacket {
            dpnid: 42,
            opcode: VonOpcode::StopSpeaking,
            body: &[],
        }
        .encode_into(&mut stop)
        .unwrap();
        let stop_dec = VonWirePacket::decode(&stop).unwrap();
        assert_eq!(stop_dec.opcode, VonOpcode::StopSpeaking);
        assert!(stop_dec.body.is_empty());
    }

    #[test]
    fn avx_and_branchless_filters_match_scalar_oracle_bit_for_bit() {
        let mut cfg = VonRelayConfig::default();
        cfg.packet_limit.burst = 10_000;
        cfg.byte_limit.burst = 10_000_000;

        for &n in &[1usize, 3, 4, 5, 7, 16, 241] {
            let mut engine_fast = VonRelayEngine::with_capacity(n, cfg);
            let mut engine_scalar = VonRelayEngine::with_capacity(n, cfg);
            engine_scalar.use_avx = false;

            let mut candidates = Vec::with_capacity(n);
            for i in 0..n {
                let dpnid = (i as u32) + 1;
                let pos = match i {
                    1 => [f32::NAN, 10.0, 2400.0],
                    2 => [6500.0, f32::INFINITY, 2400.0],
                    3 => [6500.0, 10.0, f32::NEG_INFINITY],
                    4 => [6500.0 + cfg.direct_range_m, 10.0, 2400.0], // exact boundary
                    5 => [6500.0 + cfg.direct_range_m + 0.001, 10.0, 2400.0], // just outside
                    _ => {
                        let angle = (i as f32) * 0.25;
                        let radius = ((i % 10) as f32) * 12.0;
                        [
                            6500.0 + angle.cos() * radius,
                            10.0,
                            2400.0 + angle.sin() * radius,
                        ]
                    }
                };
                let freq = if i % 4 == 0 { Some(87800) } else { None };
                engine_fast.register_peer(dpnid, pos);
                engine_fast.set_peer_radio_freq(dpnid, freq);
                engine_scalar.register_peer(dpnid, pos);
                engine_scalar.set_peer_radio_freq(dpnid, freq);
                candidates.push(VonCandidate {
                    dpnid,
                    pos,
                    radio_freq_khz: freq,
                });
            }

            let sender = 1u32;
            let sender_pos = candidates[0].pos;
            let payload = [0xAAu8; 80];
            for channel in [VonChannel::Direct, VonChannel::Radio { freq_khz: 87800 }] {
                let frame = VonVoiceFrame::new(sender, channel, 1, 20, &payload);

                // Full-capacity branchless/AVX path vs scalar branchless vs small-cap push path
                let mut out_fast = Vec::with_capacity(n);
                let mut out_scalar = Vec::with_capacity(n);
                let mut out_small = Vec::new();
                assert_eq!(
                    engine_fast.route_frame(&frame, 1_000, &mut out_fast),
                    engine_scalar.route_frame(&frame, 1_000, &mut out_scalar)
                );
                assert_eq!(out_fast, out_scalar, "route_frame AVX vs scalar mismatch at n={n}");
                engine_fast.route_frame(&frame, 2_000, &mut out_small);
                assert_eq!(out_fast, out_small, "route_frame branchless vs push mismatch at n={n}");
                assert!(!out_fast.contains(&sender));

                let mut c_fast = Vec::with_capacity(n);
                let mut c_scalar = Vec::with_capacity(n);
                let mut c_small = Vec::new();
                assert_eq!(
                    engine_fast.route_with_candidates(&frame, sender_pos, &candidates, 3_000, &mut c_fast),
                    engine_scalar.route_with_candidates(&frame, sender_pos, &candidates, 3_000, &mut c_scalar)
                );
                assert_eq!(c_fast, c_scalar, "route_with_candidates AVX vs scalar mismatch at n={n}");
                engine_fast.route_with_candidates(&frame, sender_pos, &candidates, 4_000, &mut c_small);
                assert_eq!(c_fast, c_small, "route_with_candidates branchless vs push mismatch at n={n}");
                assert_eq!(c_fast, out_fast, "route_with_candidates vs route_frame mismatch at n={n}");
            }
        }
    }

    #[test]
    fn select_von_delivery_path_avoids_duplicate_send_when_udp_succeeds_and_falls_back_on_missing_or_err() {
        let mut udp_attempts = 0usize;
        let path_ok = select_von_delivery_path(Some("127.0.0.1:2302"), |_addr| -> Result<usize, ()> {
            udp_attempts += 1;
            Ok(48)
        });
        assert_eq!(path_ok, VonDeliveryPath::RawUdpOnly);
        assert_eq!(udp_attempts, 1);

        let mut missing_attempts = 0usize;
        let path_missing =
            select_von_delivery_path(None::<&str>, |_addr| -> Result<usize, ()> {
                missing_attempts += 1;
                Ok(48)
            });
        assert_eq!(path_missing, VonDeliveryPath::GameChannelFallback);
        assert_eq!(missing_attempts, 0);

        let mut err_attempts = 0usize;
        let path_err =
            select_von_delivery_path(Some("127.0.0.1:2302"), |_addr| -> Result<usize, &'static str> {
                err_attempts += 1;
                Err("wouldblock")
            });
        assert_eq!(path_err, VonDeliveryPath::GameChannelFallback);
        assert_eq!(err_attempts, 1);
    }
}

