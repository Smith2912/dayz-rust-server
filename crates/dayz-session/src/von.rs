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
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct VonCandidate {
    pub dpnid: u32,
    pub pos: [f32; 3],
    pub radio_freq_khz: Option<u32>,
}

#[derive(Debug, Clone, Copy)]
struct VonPeerEntry {
    dpnid: u32,
    pos: [f32; 3],
    radio_freq_khz: Option<u32>,
    pkt_bucket: TokenBucket,
    byte_bucket: TokenBucket,
}

#[inline]
fn pos_is_finite(pos: [f32; 3]) -> bool {
    pos[0].is_finite() && pos[1].is_finite() && pos[2].is_finite()
}

#[inline]
fn within_range_sq(a: [f32; 3], b: [f32; 3], max_range_sq: f64) -> bool {
    if !pos_is_finite(a) || !pos_is_finite(b) || max_range_sq <= 0.0 {
        return false;
    }
    let dx = f64::from(a[0]) - f64::from(b[0]);
    let dy = f64::from(a[1]) - f64::from(b[1]);
    let dz = f64::from(a[2]) - f64::from(b[2]);
    (dx * dx + dy * dy + dz * dz) <= max_range_sq
}

/// Zero-allocation VoN proximity and radio fanout engine with per-sender rate limiting.
#[derive(Debug, Clone)]
pub struct VonRelayEngine {
    config: VonRelayConfig,
    peers: Vec<VonPeerEntry>,
    index_by_dpnid: HashMap<u32, usize>,
    stats: VonRelayStats,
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
            peers: Vec::with_capacity(capacity),
            index_by_dpnid: HashMap::with_capacity(capacity),
            stats: VonRelayStats::default(),
        }
    }

    pub const fn config(&self) -> VonRelayConfig {
        self.config
    }

    pub fn set_config(&mut self, config: VonRelayConfig) {
        self.config = config;
        for peer in &mut self.peers {
            peer.pkt_bucket.sync_cap(config.packet_limit);
            peer.byte_bucket.sync_cap(config.byte_limit);
        }
    }

    pub const fn stats(&self) -> &VonRelayStats {
        &self.stats
    }

    pub fn peer_count(&self) -> usize {
        self.peers.len()
    }

    pub fn register_peer(&mut self, dpnid: u32, pos: [f32; 3]) {
        if let Some(&idx) = self.index_by_dpnid.get(&dpnid) {
            self.peers[idx].pos = pos;
            return;
        }
        let idx = self.peers.len();
        self.peers.push(VonPeerEntry {
            dpnid,
            pos,
            radio_freq_khz: None,
            pkt_bucket: TokenBucket::new(self.config.packet_limit),
            byte_bucket: TokenBucket::new(self.config.byte_limit),
        });
        self.index_by_dpnid.insert(dpnid, idx);
    }

    pub fn update_peer_position(&mut self, dpnid: u32, pos: [f32; 3]) -> bool {
        if let Some(&idx) = self.index_by_dpnid.get(&dpnid) {
            self.peers[idx].pos = pos;
            true
        } else {
            false
        }
    }

    pub fn set_peer_radio_freq(&mut self, dpnid: u32, radio_freq_khz: Option<u32>) -> bool {
        if let Some(&idx) = self.index_by_dpnid.get(&dpnid) {
            self.peers[idx].radio_freq_khz = radio_freq_khz;
            true
        } else {
            false
        }
    }

    pub fn unregister_peer(&mut self, dpnid: u32) -> bool {
        let Some(idx) = self.index_by_dpnid.remove(&dpnid) else {
            return false;
        };
        let last = self.peers.len() - 1;
        self.peers.swap_remove(idx);
        if idx != last {
            let moved_dpnid = self.peers[idx].dpnid;
            self.index_by_dpnid.insert(moved_dpnid, idx);
        }
        true
    }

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
        let peer = &mut self.peers[sender_idx];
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
        let sender = match self.validate_and_consume_sender_quota(frame, now_us) {
            Ok(idx) => self.peers[idx],
            Err(outcome) => return outcome,
        };
        // Server policy relative to normal speech. The channel header and
        // inputRange in an incoming UDP packet never extend this radius.
        let scale: f64 = if device == VoiceDevice::Megaphone {
            4.0
        } else {
            match level { 0 => 3.0 / 5.0, 2 => 8.0 / 5.0, _ => 1.0 }
        };
        let range_sq = self.config.direct_range_sq_f64() * scale * scale;
        for peer in &self.peers {
            if peer.dpnid == sender.dpnid { continue; }
            let nearby = within_range_sq(sender.pos, peer.pos, range_sq);
            if !nearby && !matches!(device, VoiceDevice::Radio(_)) { continue; }
            if let Some(receiver) = listener(peer.dpnid)
                && (nearby || receiver == device)
            {
                out.push(peer.dpnid);
            }
        }
        self.stats.frames_relayed += 1;
        self.stats.recipients_delivered += out.len() as u64;
        VonRouteOutcome::Relayed { recipient_count: out.len() }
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
        let sender_pos = self.peers[sender_idx].pos;
        let max_range_sq = self.config.direct_range_sq_f64();

        match frame.channel {
            VonChannel::Direct => {
                if pos_is_finite(sender_pos) && max_range_sq > 0.0 {
                    for peer in &self.peers {
                        if peer.dpnid != frame.sender_dpnid
                            && within_range_sq(sender_pos, peer.pos, max_range_sq)
                        {
                            out_recipients.push(peer.dpnid);
                        }
                    }
                }
            }
            VonChannel::Radio { freq_khz } => {
                if freq_khz > 0 {
                    for peer in &self.peers {
                        if peer.dpnid != frame.sender_dpnid
                            && peer.radio_freq_khz == Some(freq_khz)
                        {
                            out_recipients.push(peer.dpnid);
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
        let max_range_sq = self.config.direct_range_sq_f64();
        match frame.channel {
            VonChannel::Direct => {
                if pos_is_finite(sender_pos) && max_range_sq > 0.0 {
                    for cand in candidates {
                        if cand.dpnid != frame.sender_dpnid
                            && within_range_sq(sender_pos, cand.pos, max_range_sq)
                        {
                            out_recipients.push(cand.dpnid);
                        }
                    }
                }
            }
            VonChannel::Radio { freq_khz } => {
                if freq_khz > 0 {
                    for cand in candidates {
                        if cand.dpnid != frame.sender_dpnid
                            && cand.radio_freq_khz == Some(freq_khz)
                        {
                            out_recipients.push(cand.dpnid);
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
}
