//! Executed owned wrapper effects and explicit output consumers from R42/R43.
//! A service callback is required; local crypto/registration is not admission.
use super::ack::{EXTENDED_ACK_CONTROL_ID, ExtendedAck, HISTORY_BITS, MAX_LOCAL_ACK_LEN, ReceiveHistory};
use super::admission_gate::{
    AdmissionGate, AdmissionOpenError, AdmissionProgress, AdmissionRejectReason,
    ContentVerdictEvent, PendingAuthRequest, PendingRequestId, SteamResultCorrelation,
    SteamVerdict, SteamVerdictEvent,
};
use super::post_ccca_wire::{
    AuthTicketFragment, AuthTicketReassembler, CreateIdentityMessage, DestroyPlayerError,
    DestroyPlayerMessage, LoginPreloadMessage, LoginStatusMessage, LoginTimeMessage,
    MAGIC_AUTH_PLAYER, MAGIC_COMPRESSED_DATA, MAGIC_COMPRESSED_DATA_END,
    MAGIC_COMPRESSED_DATA_SEGMENT, MAGIC_DESTROY_PLAYER, MissionHeaderMessage,
    MissionParamsMessage, PlayerLoginMessage, PlayerStateMessage, PostCccaMagic,
    SegmentedDataError, SegmentedDataReceiver, SegmentedMessageSummary, SegmentedWireMessage,
    ServerHostnameMessage, ServerStateMessage, ServerTimeMessage, TicketAssemblyStatus,
    ZeroizingTicket, parse_aux_steam_id,
};
use super::*;
use crate::outer_association::{OuterAssociations, OuterRegistrationError};
use crate::rate_limiter::{RateLimitDecision, RateLimitPolicy, RateLimitStats, RpcRateLimiter};
use dayz_transport::{
    RawSendError, RawSendOutcome, WindowsReceiver,
    client_control_payload::ClientControlPayload,
    control_event_windows::{ControlEventError, OwnedControlEvent},
    local_receive::LocalReceivePath,
    packet_materialization::PacketBuffer,
    peer_keys_windows::OwnedPeerKey,
    plain_peer_output::{PlainPeerDatagram, PlainPeerPrepareError},
    processed_envelope::{EnvelopeDecision, EnvelopeSafetyError},
    processed_hash::{processed_output_hash, validate_processed_output},
    send_transform::SendTransformError,
};
use std::borrow::Cow;
use std::collections::{BTreeMap, VecDeque};
use std::time::{Duration, Instant};

pub trait ControlNotifier {
    type Error;
    fn signal(&mut self) -> Result<(), Self::Error>;
}
impl ControlNotifier for OwnedControlEvent {
    type Error = ControlEventError;
    fn signal(&mut self) -> Result<(), Self::Error> {
        OwnedControlEvent::signal(self)
    }
}
impl ControlNotifier for std::sync::Arc<OwnedControlEvent> {
    type Error = ControlEventError;
    fn signal(&mut self) -> Result<(), Self::Error> {
        self.as_ref().signal()
    }
}

pub trait ReplySink {
    type Error;
    fn submit(&mut self, source: SocketAddr, bytes: &[u8])
    -> Result<RawSendOutcome, Self::Error>;
}
impl ReplySink for WindowsReceiver {
    type Error = RawSendError;
    fn submit(
        &mut self,
        source: SocketAddr,
        bytes: &[u8],
    ) -> Result<RawSendOutcome, Self::Error> {
        self.send_to(source, bytes)
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum JoinChallengeOutputError<E> {
    PeerUnavailable,
    UnsupportedState,
    MissingKey,
    InvalidPacket,
    ChallengeUnavailable,
    Crypto(SendTransformError),
    TransformRejected(u32),
    InvalidTransformedLength,
    IncompleteSubmit(RawSendOutcome),
    Submit(E),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ServiceKind {
    Dispatch,
    Alternate,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OwnerSelection {
    Matched,
    Fallback,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ServiceSkip {
    NoOwner,
    NoAlternate,
}

/// A local invocation outcome, never a gameplay or authentication assertion.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ServiceDisposition {
    Dispatched(OwnerSelection),
    AlternateInvoked,
    Skipped(ServiceSkip),
}

/// Carries local provenance, not an authentication or service acceptance token.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ServiceContext {
    pub input: InputOutcome,
    pub handler: Option<HandlerOutput>,
    pub outer_metadata: Option<u32>,
}

pub trait ProcessedServices {
    type Error;
    /// The live join consumer requires a challenged transport generation.
    /// Controlled callback fixtures can supply their own explicit record table.
    fn join_compatibility(&self) -> Option<JoinCompatibility> {
        None
    }

    /// Prepare a public enumeration reply for an unassociated plain request.
    fn prepare_enumeration_reply(
        &mut self,
        _source: SocketAddr,
        _request: &[u8],
    ) -> Option<&mut PacketBuffer> {
        None
    }

    /// Set the reply payload and 0x4801 flags before preparing the header
    /// from the current request's source-bound channel. Leave the checksum
    /// and sealing to the manager.
    fn prepare_join_challenge(
        &mut self,
        _source: SocketAddr,
        _request: &[u8],
        _context: ServiceContext,
        _payload: &[u8; 8],
    ) -> Option<&mut PacketBuffer> {
        None
    }

    fn consume(
        &mut self,
        kind: ServiceKind,
        source: &mut SocketAddr,
        bytes: &mut [u8],
        context: ServiceContext,
    ) -> Result<ServiceDisposition, Self::Error>;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ServiceUnavailable {
    pub kind: ServiceKind,
}

/// The currently missing gameplay/control consumers fail explicitly.
pub struct UnavailableProcessedServices;
impl ProcessedServices for UnavailableProcessedServices {
    type Error = ServiceUnavailable;
    fn consume(
        &mut self,
        kind: ServiceKind,
        _: &mut SocketAddr,
        _: &mut [u8],
        _: ServiceContext,
    ) -> Result<ServiceDisposition, Self::Error> {
        Err(ServiceUnavailable { kind })
    }
}

pub struct ManagerConsumers<'a, R, C> {
    pub reply: &'a mut R,
    pub processed: &'a mut C,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ManagerControl {
    pub state: u32,
    pub flag: bool,
    pub timer_bits: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ControlValues {
    pub client: u64,
    pub server: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ManagerPhase {
    InputAttempt,
    InputReturned,
    EstablishedControlApplied,
    ManagerControlPublished,
    TimerPublished,
    WrapperReady,
    EnvelopeChecked,
}

#[derive(Debug, PartialEq, Eq)]
pub enum ManagerCause<N, R, C> {
    JoinChallenge(JoinChallengeOutputError<R>),
    JoinRequest(JoinRequestError),
    JoinReply(JoinChallengeOutputError<R>),
    Enumeration(PlainPeerPrepareError),
    Input(InputError),
    MissingHandlerOutput,
    Control(ControlUpdateError),
    Outer(OuterRegistrationError),
    Signal(N),
    InvalidOutputLength,
    Envelope(EnvelopeSafetyError),
    Reply(R),
    Service { kind: ServiceKind, error: C },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JoinRequestError {
    InvalidPayload,
    Unprotected,
    InvalidFlags,
    PeerUnavailable,
    ChallengeMissing,
    ChallengeExpired,
    ChallengeMismatch,
    TagMismatch,
    SignGate,
    IncompatibleBuild,
    AlreadyPending,
    AuthQueueFull,
    LocalKeyUnavailable,
    ReplyPacketUnavailable,
    InvalidTicketFragment,
    SteamVerificationUnavailable,
    InvalidExtendedAck,
    UnsupportedOrderedPayload,
    InvalidSegmentedData,
    WrongPassword,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct JoinCompatibility {
    pub minimum_word_e5: i32,
    pub maximum_word_e9: i32,
    pub required_build: u32,
}

pub const FLAG_APP_PAYLOAD: u16 = 0x0001;
pub const FLAG_CLOSING: u16 = 0x0010;
pub const FLAG_PART: u16 = 0x0020;
pub const FLAG_CHANNEL_CONTROL: u16 = 0x0040;
pub const FLAG_PACKET_PAIR: u16 = 0x0080;
pub const FLAG_RATE_FEEDBACK: u16 = 0x0100;
pub const FLAG_ACK_REQUESTED: u16 = 0x0200;
pub const FLAG_RTT_ECHO_ACK: u16 = 0x0400;
pub const FLAG_BYPASS_CONTROL: u16 = 0x1000;
pub const FLAG_ORDERED: u16 = 0x2000;
pub const FLAG_URGENT: u16 = 0x4000;
pub const FLAG_RELIABLE: u16 = 0x8000;
pub const MASK_SIDEBAND_32BIT_HISTORY: u16 = 0x2500;
pub const INACTIVITY_TIMEOUT_US: u64 = 10_000_000;
pub const MAX_GAME_MESSAGE_PAYLOAD_LEN: usize = 2048;
pub const MAX_SPLIT_GAME_MESSAGE_LEN: usize = 65_536;
const SPLIT_REASSEMBLY_STALE_US: u64 = 2_000_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MatchedControlHeader {
    pub flags: u16,
    pub sequence: u32,
    pub acknowledgment: u32,
    pub history: u64,
    pub sideband: Option<u32>,
    pub payload_length: usize,
}

impl MatchedControlHeader {
    pub fn decode(frame: &[u8]) -> Option<Self> {
        if frame.len() < 24 {
            return None;
        }
        let declared = usize::from(u16::from_le_bytes([frame[0], frame[1]]));
        if declared < 24 || declared != frame.len() {
            return None;
        }
        let flags = u16::from_le_bytes(frame[2..4].try_into().unwrap());
        let sequence = u32::from_le_bytes(frame[8..12].try_into().unwrap());
        let acknowledgment = u32::from_le_bytes(frame[12..16].try_into().unwrap());
        let (history, sideband) = if flags & MASK_SIDEBAND_32BIT_HISTORY != 0 {
            let history32 = u32::from_le_bytes(frame[16..20].try_into().unwrap());
            let sideband = u32::from_le_bytes(frame[20..24].try_into().unwrap());
            (u64::from(history32), Some(sideband))
        } else {
            (u64::from_le_bytes(frame[16..24].try_into().unwrap()), None)
        };
        Some(Self {
            flags,
            sequence,
            acknowledgment,
            history,
            sideband,
            payload_length: frame.len() - 24,
        })
    }

    pub fn history_width(self) -> u32 {
        if self.sideband.is_some() { 32 } else { 64 }
    }

    pub fn requests_control_ack(self) -> bool {
        self.flags & FLAG_ACK_REQUESTED != 0
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MatchedControlDisposition {
    DuplicateOrBelowFloorDropped,
    BypassControlDropped,
    ChannelStateUpdated,
    RttEchoReplied,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DisconnectCompletionToken {
    pub session: SessionId,
    pub local_key: u32,
    pub reason: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DisconnectSendResult {
    Dispatched { bytes: usize },
    WouldBlock,
    SendFailed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DisconnectCompletionOutcome {
    Retired {
        token: DisconnectCompletionToken,
        send_result: DisconnectSendResult,
    },
    RejectedStaleOrMismatched {
        token: DisconnectCompletionToken,
        send_result: DisconnectSendResult,
    },
}

const JOIN_REPLY_WIRE_LEN: usize = 24 + 12 + 2 + 40;
const MAX_CHANNEL_FRAME_LEN: usize = 1536;
const MAX_SEALED_FRAME_WIRE_LEN: usize = MAX_CHANNEL_FRAME_LEN + 2 + 40;
const MAX_RELIABLE_PAYLOAD_LEN: usize = MAX_CHANNEL_FRAME_LEN - 24;
const CONTROL_HEADER_WIRE_LEN: usize = 24 + 2 + 40;
const MAX_TRACKED_RELIABLE: usize = 256;
const FULL_ACK_HISTORY_WIDTH: u32 = 64;
const FAST_RETRANSMIT_GAP: u32 = 3;
const MAX_RELIABLE_RETRIES: u8 = 16;
const MAX_BUFFERED_RAW_SEGMENTED_FRAMES: usize = 64;
pub const MAX_CHANNEL_TIMER_FRAMES_PER_TICK: usize = 512;
const INITIAL_RTO_US: u64 = 250_000;
const MAX_RTO_US: u64 = 2_000_000;
const KEEPALIVE_INTERVAL_US: u64 = 400_000;
const DISCONNECT_CONTROL_ID: u32 = 0x7778_14a1;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClientStateError {
    UnknownOrStaleSession,
    DuplicateState(u32),
    RollbackRejected { current: u32, requested: u32 },
    NotAdmitted,
    InvalidServerState { expected: u32, actual: u32 },
}

struct ReliableOutboundRecord {
    sequence: u32,
    flags: u16,
    payload: Vec<u8>,
    sent_at_us: u64,
    rto_us: u64,
    retries: u8,
    nack_observed: bool,
    fast_retransmit_due: bool,
    fast_retransmitted: bool,
}

impl ReliableOutboundRecord {
    const EMPTY: Self = Self {
        sequence: 0,
        flags: 0,
        payload: Vec::new(),
        sent_at_us: 0,
        rto_us: 0,
        retries: 0,
        nack_observed: false,
        fast_retransmit_due: false,
        fast_retransmitted: false,
    };

    #[inline]
    fn due_us(&self) -> u64 {
        self.sent_at_us.saturating_add(self.rto_us)
    }

    /// Reuse existing heap capacity up to `MAX_RELIABLE_PAYLOAD_LEN` for steady-state
    /// zero-allocation reliable tracking.
    #[inline]
    fn copy_payload_reused(&mut self, src: &[u8]) {
        self.payload.clear();
        if self.payload.capacity() < src.len() {
            let target = src
                .len()
                .next_power_of_two()
                .min(MAX_RELIABLE_PAYLOAD_LEN)
                .max(src.len());
            self.payload.reserve_exact(target);
        }
        self.payload.extend_from_slice(src);
    }
}

#[derive(Default)]
struct PendingPlayerStage4 {
    create_identity: Option<CreateIdentityMessage>,
    client_state: u32,
    identity_echo_sent: bool,
    mission_header_sent: bool,
    server_time_sent: bool,
    login_data_received: bool,
    login_preload_sent: bool,
    world_entered: bool,
}

#[derive(Default)]
struct SplitReassemblyBuffer {
    fragments: BTreeMap<u32, Vec<u8>>,
    total_bytes: usize,
    closing_seq: Option<u32>,
    started_at_us: u64,
    reliable: bool,
}

impl SplitReassemblyBuffer {
    fn is_empty(&self) -> bool {
        self.fragments.is_empty()
    }

    fn clear(&mut self) {
        self.fragments.clear();
        self.total_bytes = 0;
        self.closing_seq = None;
        self.started_at_us = 0;
        self.reliable = false;
    }
}

// Held by the exact transport session generation. Neither this player key
// nor the matched channel confers identity or permission to enter the world.
pub(super) struct PendingPlayer {
    local_key: u32,
    channel: MatchedJoinChannel,
    queue_phase: LoginQueuePhase,
    reported_position: Option<u32>,
    login_progress: LoginProgress,
    pending_disconnect: Option<DisconnectCompletionToken>,
    ticket_reassembler: AuthTicketReassembler,
    segmented_rx: SegmentedDataReceiver,
    pending_raw_segmented_frames: VecDeque<Vec<u8>>,
    split_rx_normal: SplitReassemblyBuffer,
    split_rx_urgent: SplitReassemblyBuffer,
    stage4: PendingPlayerStage4,
    rate_limiter: RpcRateLimiter,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum LoginQueuePhase {
    Waiting,
    UpdateSent,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum LoginProgress {
    State,
    Login,
    Hostname,
    Complete,
}

/// Arrival order is the order of successful join replies, independent of
/// association order and registry slot reuse. IDs include the generation.
struct AuthQueue {
    waiting: VecDeque<SessionId>,
    active: Option<SessionId>,
    concurrent: usize,
    max_waiting: usize,
}

const QUEUE_UPDATE_MAGIC: u32 = 0x0ccc_1542;

const RELIABLE_MASK_WORDS: usize = MAX_TRACKED_RELIABLE / 64;
const _: () = assert!(MAX_TRACKED_RELIABLE == 256);
const _: () = assert!(RELIABLE_MASK_WORDS == 4);

struct MatchedJoinChannel {
    next_sequence: u32,
    rx: ReceiveHistory,
    extended_ack: bool,
    peer_bandwidth_bps: u32,
    rx_sample_start_us: u64,
    rx_sample_bytes: u64,
    rx_bandwidth_bps: u32,
    extended_ack_pending: bool,
    rx_reliable_pending: u32,
    last_verified_recv_us: u64,
    last_tx_us: u64,
    last_rtt_ack_us: Option<u64>,
    last_rtt_sample_us: Option<u64>,
    unacked_count: u16,
    reliable_packets_acked: u64,
    reliable_overflow_drops: u64,
    reliable_retry_exhausted_drops: u64,
    occupied_mask: [u64; RELIABLE_MASK_WORDS],
    fast_retransmit_mask: [u64; RELIABLE_MASK_WORDS],
    /// Lower bound on `sent_at_us.saturating_add(rto_us)` across all occupied slots (`u64::MAX` when empty).
    earliest_due_us: u64,
    /// Set when the slot holding `earliest_due_us` is cleared or postponed; recomputed lazily.
    earliest_due_dirty: bool,
    unacked_reliable: [ReliableOutboundRecord; MAX_TRACKED_RELIABLE],
}

impl MatchedJoinChannel {
    fn new(now_us: u64) -> Self {
        Self {
            next_sequence: 1,
            rx: ReceiveHistory::default(),
            extended_ack: false,
            peer_bandwidth_bps: 0,
            rx_sample_start_us: now_us,
            rx_sample_bytes: 0,
            rx_bandwidth_bps: 0,
            extended_ack_pending: false,
            rx_reliable_pending: 0,
            last_verified_recv_us: now_us,
            last_tx_us: now_us,
            last_rtt_ack_us: None,
            last_rtt_sample_us: None,
            unacked_count: 0,
            reliable_packets_acked: 0,
            reliable_overflow_drops: 0,
            reliable_retry_exhausted_drops: 0,
            occupied_mask: [0; RELIABLE_MASK_WORDS],
            fast_retransmit_mask: [0; RELIABLE_MASK_WORDS],
            earliest_due_us: u64::MAX,
            earliest_due_dirty: false,
            unacked_reliable: [const { ReliableOutboundRecord::EMPTY }; MAX_TRACKED_RELIABLE],
        }
    }

    #[inline]
    fn is_slot_occupied(&self, idx: usize) -> bool {
        (self.occupied_mask[idx >> 6] & (1u64 << (idx & 63))) != 0
    }

    #[inline]
    fn set_slot_occupied(&mut self, idx: usize) {
        self.occupied_mask[idx >> 6] |= 1u64 << (idx & 63);
    }

    #[inline]
    fn clear_slot_occupied(&mut self, idx: usize) {
        self.occupied_mask[idx >> 6] &= !(1u64 << (idx & 63));
    }

    #[inline]
    fn set_slot_fast(&mut self, idx: usize) {
        self.fast_retransmit_mask[idx >> 6] |= 1u64 << (idx & 63);
    }

    #[inline]
    fn clear_slot_fast(&mut self, idx: usize) {
        self.fast_retransmit_mask[idx >> 6] &= !(1u64 << (idx & 63));
    }

    #[inline]
    fn has_fast_retransmit(&self) -> bool {
        (self.fast_retransmit_mask[0]
            | self.fast_retransmit_mask[1]
            | self.fast_retransmit_mask[2]
            | self.fast_retransmit_mask[3])
            != 0
    }

    #[inline]
    fn clear_slot(&mut self, idx: usize) {
        self.clear_slot_occupied(idx);
        self.clear_slot_fast(idx);
        let rec = &mut self.unacked_reliable[idx];
        let old_due = rec.due_us();
        rec.payload.clear();
        if rec.payload.capacity() > MAX_RELIABLE_PAYLOAD_LEN {
            rec.payload.shrink_to(MAX_RELIABLE_PAYLOAD_LEN);
        }
        rec.fast_retransmit_due = false;
        self.unacked_count = self.unacked_count.saturating_sub(1);
        if self.unacked_count == 0 {
            self.earliest_due_us = u64::MAX;
            self.earliest_due_dirty = false;
        } else if old_due <= self.earliest_due_us {
            self.earliest_due_dirty = true;
        }
    }

    #[cfg(test)]
    fn clear_all_unacked(&mut self) {
        for w in 0..RELIABLE_MASK_WORDS {
            let mut bits = self.occupied_mask[w];
            while bits != 0 {
                let tz = bits.trailing_zeros() as usize;
                bits &= bits - 1;
                let idx = (w << 6) | tz;
                self.unacked_reliable[idx].payload.clear();
                self.unacked_reliable[idx].fast_retransmit_due = false;
            }
        }
        self.occupied_mask = [0; RELIABLE_MASK_WORDS];
        self.fast_retransmit_mask = [0; RELIABLE_MASK_WORDS];
        self.unacked_count = 0;
        self.earliest_due_us = u64::MAX;
        self.earliest_due_dirty = false;
    }

    #[cfg(test)]
    fn iter_unacked(&self) -> impl Iterator<Item = &ReliableOutboundRecord> {
        (0..MAX_TRACKED_RELIABLE)
            .filter(|&idx| self.is_slot_occupied(idx))
            .map(|idx| &self.unacked_reliable[idx])
    }

    #[inline]
    fn find_slot_by_seq(&self, sequence: u32) -> Option<usize> {
        let hint = (sequence as usize) & (MAX_TRACKED_RELIABLE - 1);
        if self.is_slot_occupied(hint) && self.unacked_reliable[hint].sequence == sequence {
            return Some(hint);
        }
        for w in 0..RELIABLE_MASK_WORDS {
            let mut bits = self.occupied_mask[w];
            while bits != 0 {
                let tz = bits.trailing_zeros() as usize;
                bits &= bits - 1;
                let idx = (w << 6) | tz;
                if self.unacked_reliable[idx].sequence == sequence {
                    return Some(idx);
                }
            }
        }
        None
    }

    #[inline]
    fn alloc_free_slot(&self, sequence: u32) -> Option<usize> {
        let hint = (sequence as usize) & (MAX_TRACKED_RELIABLE - 1);
        if !self.is_slot_occupied(hint) {
            return Some(hint);
        }
        for w in 0..RELIABLE_MASK_WORDS {
            let inv = !self.occupied_mask[w];
            if inv != 0 {
                return Some((w << 6) | (inv.trailing_zeros() as usize));
            }
        }
        None
    }

    #[inline]
    fn has_due_retransmit_readonly(&self, now_us: u64) -> bool {
        if self.unacked_count == 0 {
            return false;
        }
        if self.has_fast_retransmit() {
            return true;
        }
        if now_us < self.earliest_due_us {
            return false;
        }
        if !self.earliest_due_dirty {
            return true;
        }
        for w in 0..RELIABLE_MASK_WORDS {
            let mut bits = self.occupied_mask[w];
            while bits != 0 {
                let tz = bits.trailing_zeros() as usize;
                bits &= bits - 1;
                let rec = &self.unacked_reliable[(w << 6) | tz];
                if now_us.saturating_sub(rec.sent_at_us) >= rec.rto_us {
                    return true;
                }
            }
        }
        false
    }

    fn recompute_earliest_due(&mut self) {
        if self.unacked_count == 0 {
            self.earliest_due_us = u64::MAX;
            self.earliest_due_dirty = false;
            return;
        }
        let mut min_due = u64::MAX;
        for w in 0..RELIABLE_MASK_WORDS {
            let mut bits = self.occupied_mask[w];
            while bits != 0 {
                let tz = bits.trailing_zeros() as usize;
                bits &= bits - 1;
                let due = self.unacked_reliable[(w << 6) | tz].due_us();
                if due < min_due {
                    min_due = due;
                }
            }
        }
        self.earliest_due_us = min_due;
        self.earliest_due_dirty = false;
    }

    fn supersede_queue_updates(&mut self) {
        let magic = QUEUE_UPDATE_MAGIC.to_le_bytes();
        for w in 0..RELIABLE_MASK_WORDS {
            let mut bits = self.occupied_mask[w];
            while bits != 0 {
                let tz = bits.trailing_zeros() as usize;
                bits &= bits - 1;
                let idx = (w << 6) | tz;
                let rec = &self.unacked_reliable[idx];
                if rec.flags == 0x8001 && rec.payload.starts_with(&magic) {
                    self.clear_slot(idx);
                }
            }
        }
    }

    fn receive_width(&self) -> u32 {
        if self.extended_ack {
            HISTORY_BITS
        } else {
            FULL_ACK_HISTORY_WIDTH
        }
    }

    fn is_duplicate_or_below_floor(&self, seq: u32) -> bool {
        seq == 0
            || self
                .rx
                .offset(seq)
                .is_some_and(|k| k >= self.receive_width() || self.rx.contains(seq))
    }

    fn schedule_ack(&mut self) {
        self.rx_reliable_pending = self.rx_reliable_pending.saturating_add(1);
        // Piggybacked ACKs carry only the header. Keep an extended ACK due
        // until the channel timer actually submits the entire block.
        self.extended_ack_pending |= self.extended_ack;
    }

    fn record_rx(&mut self, seq: u32, flags: u16, now_us: u64) {
        self.last_verified_recv_us = now_us;
        self.rx.record(seq);
        if flags & FLAG_RELIABLE != 0 {
            self.schedule_ack();
        }
    }

    fn has_received_seq(&self, seq: u32) -> bool {
        self.rx.contains(seq)
    }

    fn rx_history32_ending_at(&self, seq: u32) -> u32 {
        self.rx.offset(seq).map_or(0, |k| self.rx.bits_at(k) as u32)
    }

    fn outbound_ack_and_history(&self, flags: u16) -> (u32, u64) {
        let history = self.rx.bits_at(0);
        let history = if flags & MASK_SIDEBAND_32BIT_HISTORY != 0 {
            u64::from(history as u32)
        } else {
            history
        };
        (self.rx.newest.max(1), history)
    }

    fn sample_receive_rate(&mut self, bytes: usize, now_us: u64) {
        self.rx_sample_bytes = self.rx_sample_bytes.saturating_add(bytes as u64);
        let elapsed = now_us.saturating_sub(self.rx_sample_start_us);
        if elapsed >= 1_000_000 {
            let rate = u128::from(self.rx_sample_bytes) * 1_000_000 / u128::from(elapsed);
            self.rx_bandwidth_bps = u32::try_from(rate).unwrap_or(u32::MAX);
            self.rx_sample_bytes = 0;
            self.rx_sample_start_us = now_us;
        }
    }

    /// Retires acknowledged reliable packets and marks fast-retransmit candidates.
    /// Returns the number of reliable packets retired by this inbound ACK.
    fn process_inbound_acks(
        &mut self,
        header: MatchedControlHeader,
        extension: Option<ExtendedAck<'_>>,
        now_us: u64,
    ) -> u64 {
        if let Some(ack) = extension {
            let sample = ack.rx_bandwidth_bps;
            if sample != 0 {
                self.peer_bandwidth_bps = match self.peer_bandwidth_bps {
                    0 => sample,
                    prev => ((3 * u64::from(prev) + u64::from(sample)) / 4) as u32,
                };
            }
        }
        let n = header.acknowledgment;
        let is_rtt_echo = header.flags & FLAG_RTT_ECHO_ACK != 0;
        if is_rtt_echo {
            self.last_rtt_ack_us = Some(now_us);
        }
        if self.unacked_count == 0 {
            return 0;
        }
        if is_rtt_echo && let Some(rtt_idx) = self.find_slot_by_seq(n) {
            let raw_rtt = now_us.saturating_sub(self.unacked_reliable[rtt_idx].sent_at_us);
            self.last_rtt_sample_us =
                Some(raw_rtt.saturating_sub(u64::from(header.sideband.unwrap_or(0))));
        }

        let width = header.history_width();
        let bitmap = header.history;
        let allow_cumulative =
            !self.extended_ack && extension.is_none() && width == FULL_ACK_HISTORY_WIDTH;
        let mut acked = 0u64;

        for w in 0..RELIABLE_MASK_WORDS {
            let mut bits = self.occupied_mask[w];
            while bits != 0 {
                let tz = bits.trailing_zeros() as usize;
                bits &= bits - 1;
                let idx = (w << 6) | tz;
                let rec = &self.unacked_reliable[idx];
                // Resolve the explicit range first. The ordinary header can
                // overlap it or point at an entirely different sequence range.
                let distance = n.wrapping_sub(rec.sequence);
                let (acknowledged, gap) = if let Some((received, high)) =
                    extension.and_then(|ack| {
                        ack.acknowledged(rec.sequence)
                            .map(|bit| (bit, ack.ack_high))
                    }) {
                    (received, high - rec.sequence)
                } else if distance < width {
                    ((bitmap >> distance) & 1 != 0, distance)
                } else if allow_cumulative && distance < 1 << 31 && !rec.nack_observed {
                    // Only legacy full headers imply cumulative retirement.
                    (true, distance)
                } else {
                    continue;
                };
                if acknowledged {
                    self.clear_slot(idx);
                    acked += 1;
                } else {
                    let rec = &mut self.unacked_reliable[idx];
                    rec.nack_observed = true;
                    if gap >= FAST_RETRANSMIT_GAP && !rec.fast_retransmitted {
                        rec.fast_retransmit_due = true;
                        self.set_slot_fast(idx);
                    }
                }
            }
        }
        if acked > 0 {
            self.reliable_packets_acked = self.reliable_packets_acked.saturating_add(acked);
        }
        acked
    }

    /// Track an outbound reliable packet in the 256-slot bitset pool.
    /// Returns `true` if the pool was full and an overflow drop occurred.
    fn track_reliable_outbound(
        &mut self,
        sequence: u32,
        flags: u16,
        payload: &[u8],
        now_us: u64,
    ) -> bool {
        if flags & FLAG_RELIABLE == 0 || payload.len() > MAX_RELIABLE_PAYLOAD_LEN {
            return false;
        }
        let due = now_us.saturating_add(INITIAL_RTO_US);
        if let Some(idx) = self.find_slot_by_seq(sequence) {
            let rec = &mut self.unacked_reliable[idx];
            let old_due = rec.due_us();
            rec.sequence = sequence;
            rec.flags = flags;
            rec.copy_payload_reused(payload);
            rec.sent_at_us = now_us;
            rec.rto_us = INITIAL_RTO_US;
            rec.retries = 0;
            rec.nack_observed = false;
            rec.fast_retransmit_due = false;
            rec.fast_retransmitted = false;
            self.clear_slot_fast(idx);
            if due < self.earliest_due_us {
                self.earliest_due_us = due;
            } else if old_due <= self.earliest_due_us && due > old_due {
                self.earliest_due_dirty = true;
            }
            return false;
        }
        if let Some(idx) = self.alloc_free_slot(sequence) {
            let rec = &mut self.unacked_reliable[idx];
            rec.sequence = sequence;
            rec.flags = flags;
            rec.copy_payload_reused(payload);
            rec.sent_at_us = now_us;
            rec.rto_us = INITIAL_RTO_US;
            rec.retries = 0;
            rec.nack_observed = false;
            rec.fast_retransmit_due = false;
            rec.fast_retransmitted = false;
            self.set_slot_occupied(idx);
            self.clear_slot_fast(idx);
            self.unacked_count = self.unacked_count.saturating_add(1);
            if due < self.earliest_due_us {
                self.earliest_due_us = due;
            }
            false
        } else {
            self.reliable_overflow_drops = self.reliable_overflow_drops.saturating_add(1);
            true
        }
    }

    fn advance_next_sequence(&mut self) -> u32 {
        let seq = self.next_sequence;
        self.next_sequence = self.next_sequence.wrapping_add(1).max(1);
        seq
    }
}

#[derive(Debug, PartialEq, Eq)]
pub struct ManagerError<N, R, C> {
    /// Last boundary reached; individual operations can retain earlier partial effects.
    pub phase: ManagerPhase,
    pub cause: ManagerCause<N, R, C>,
    pub handler: Option<HandlerOutput>,
    /// Original source until a processed consumer changes it, including on error.
    pub source: SocketAddr,
}

pub type ManagerResult<N, R, C, T = ManagerOutcome> = Result<
    T,
    ManagerError<
        <N as ControlNotifier>::Error,
        <R as ReplySink>::Error,
        <C as ProcessedServices>::Error,
    >,
>;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OutputDisposition {
    NoData,
    Reply(RawSendOutcome),
    MatchedControl {
        header: MatchedControlHeader,
        disposition: MatchedControlDisposition,
        reply: Option<RawSendOutcome>,
    },
    ClientDisconnect {
        session: SessionId,
        local_key: u32,
        close_flag: u8,
    },
    SegmentedData {
        session: SessionId,
        summary: SegmentedMessageSummary,
    },
    GameMessage {
        session: SessionId,
        header: MatchedControlHeader,
        payload: Vec<u8>,
    },
    AuthTicketFragment {
        offset: u32,
        len: u32,
        mask: u32,
        complete: bool,
    },
    AuthTicketComplete {
        session: SessionId,
        request: PendingAuthRequest,
        aux_len: usize,
        ticket: ZeroizingTicket,
    },
    Processed {
        decision: EnvelopeDecision,
        service: Option<ServiceDisposition>,
        source: SocketAddr,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ManagerOutcome {
    pub input: InputOutcome,
    pub handler: Option<HandlerOutput>,
    pub wrapper_code: u32,
    pub control_update: Option<ControlUpdate>,
    pub disposition: OutputDisposition,
}

/// Zero-copy borrowed equivalent of `OutputDisposition` where `GameMessage`
/// references the decrypted frame storage directly without copying into a `Vec<u8>`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OutputDispositionRef<'a> {
    NoData,
    Reply(RawSendOutcome),
    MatchedControl {
        header: MatchedControlHeader,
        disposition: MatchedControlDisposition,
        reply: Option<RawSendOutcome>,
    },
    ClientDisconnect {
        session: SessionId,
        local_key: u32,
        close_flag: u8,
    },
    SegmentedData {
        session: SessionId,
        summary: SegmentedMessageSummary,
    },
    GameMessage {
        session: SessionId,
        header: MatchedControlHeader,
        payload: Cow<'a, [u8]>,
    },
    AuthTicketFragment {
        offset: u32,
        len: u32,
        mask: u32,
        complete: bool,
    },
    AuthTicketComplete {
        session: SessionId,
        request: PendingAuthRequest,
        aux_len: usize,
        ticket: ZeroizingTicket,
    },
    Processed {
        decision: EnvelopeDecision,
        service: Option<ServiceDisposition>,
        source: SocketAddr,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ManagerOutcomeRef<'a> {
    pub input: InputOutcome,
    pub handler: Option<HandlerOutput>,
    pub wrapper_code: u32,
    pub control_update: Option<ControlUpdate>,
    pub disposition: OutputDispositionRef<'a>,
}

pub type ManagerResultRef<'a, N, R, C, T = ManagerOutcomeRef<'a>> = Result<
    T,
    ManagerError<
        <N as ControlNotifier>::Error,
        <R as ReplySink>::Error,
        <C as ProcessedServices>::Error,
    >,
>;

enum InternalDisposition {
    Owned(OutputDisposition),
    GameMessageSpan {
        session: SessionId,
        header: MatchedControlHeader,
        offset: usize,
        len: usize,
    },
}

enum PendingGameMessage {
    SingleSpan {
        session: SessionId,
        header: MatchedControlHeader,
        len: usize,
    },
    BufferedFragment {
        header: MatchedControlHeader,
    },
    Reassembled {
        session: SessionId,
        header: MatchedControlHeader,
        payload: Vec<u8>,
    },
}

struct InternalOutcome {
    input: InputOutcome,
    handler: Option<HandlerOutput>,
    wrapper_code: u32,
    control_update: Option<ControlUpdate>,
    disposition: InternalDisposition,
}

impl InternalOutcome {
    fn into_owned(self, output: &[u8]) -> ManagerOutcome {
        let disposition = match self.disposition {
            InternalDisposition::Owned(disp) => disp,
            InternalDisposition::GameMessageSpan {
                session,
                header,
                offset,
                len,
            } => OutputDisposition::GameMessage {
                session,
                header,
                payload: output[offset..offset + len].to_vec(),
            },
        };
        ManagerOutcome {
            input: self.input,
            handler: self.handler,
            wrapper_code: self.wrapper_code,
            control_update: self.control_update,
            disposition,
        }
    }

    fn into_borrowed(self, output: &[u8]) -> ManagerOutcomeRef<'_> {
        let disposition = match self.disposition {
            InternalDisposition::Owned(disp) => match disp {
                OutputDisposition::NoData => OutputDispositionRef::NoData,
                OutputDisposition::Reply(r) => OutputDispositionRef::Reply(r),
                OutputDisposition::MatchedControl {
                    header,
                    disposition,
                    reply,
                } => OutputDispositionRef::MatchedControl {
                    header,
                    disposition,
                    reply,
                },
                OutputDisposition::ClientDisconnect {
                    session,
                    local_key,
                    close_flag,
                } => OutputDispositionRef::ClientDisconnect {
                    session,
                    local_key,
                    close_flag,
                },
                OutputDisposition::SegmentedData { session, summary } => {
                    OutputDispositionRef::SegmentedData { session, summary }
                }
                OutputDisposition::GameMessage {
                    session,
                    header,
                    payload,
                } => OutputDispositionRef::GameMessage {
                    session,
                    header,
                    payload: Cow::Owned(payload),
                },
                OutputDisposition::AuthTicketFragment {
                    offset,
                    len,
                    mask,
                    complete,
                } => OutputDispositionRef::AuthTicketFragment {
                    offset,
                    len,
                    mask,
                    complete,
                },
                OutputDisposition::AuthTicketComplete {
                    session,
                    request,
                    aux_len,
                    ticket,
                } => OutputDispositionRef::AuthTicketComplete {
                    session,
                    request,
                    aux_len,
                    ticket,
                },
                OutputDisposition::Processed {
                    decision,
                    service,
                    source,
                } => OutputDispositionRef::Processed {
                    decision,
                    service,
                    source,
                },
            },
            InternalDisposition::GameMessageSpan {
                session,
                header,
                offset,
                len,
            } => OutputDispositionRef::GameMessage {
                session,
                header,
                payload: Cow::Borrowed(&output[offset..offset + len]),
            },
        };
        ManagerOutcomeRef {
            input: self.input,
            handler: self.handler,
            wrapper_code: self.wrapper_code,
            control_update: self.control_update,
            disposition,
        }
    }
}

struct ReplyCache {
    bytes: [u8; 512],
    count: usize,
    target: Option<SocketAddr>,
}
struct Effects {
    code: u32,
    update: Option<ControlUpdate>,
}

/// Runtime server metadata carried inside `PlayerLogin(2)` and `ServerHostname(0x59)`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlayerLoginServerMeta {
    pub hostname: String,
    pub shard_id: String,
    pub von_disabled: bool,
    pub von_codec_quality: i32,
    pub battl_eye: bool,
    pub sig_ver_required: u32,
    pub populate_player_name: bool,
}

impl Default for PlayerLoginServerMeta {
    fn default() -> Self {
        Self {
            hostname: String::new(),
            shard_id: String::new(),
            von_disabled: true,
            von_codec_quality: 10,
            battl_eye: false,
            sig_ver_required: 0,
            populate_player_name: false,
        }
    }
}

/// Lightweight cumulative transport sealing and reliable-delivery telemetry.
///
/// Timing accumulators (`transport_encrypt_ns`, `transport_udp_send_ns`) only
/// sample `Instant::now()` when `timing_enabled` is explicitly enabled via
/// `WindowsInputManager::set_transport_timing_enabled(true)`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct TransportTelemetrySnapshot {
    pub timing_enabled: bool,
    pub transport_encrypt_ns: u64,
    pub transport_encrypt_count: u64,
    pub transport_encrypt_max_ns: u64,
    pub transport_udp_send_ns: u64,
    pub transport_udp_send_count: u64,
    pub transport_udp_send_max_ns: u64,
    pub reliable_packets_acked: u64,
    pub reliable_unacked_inflight: u64,
    pub reliable_overflow_drops: u64,
    pub reliable_retry_exhausted_drops: u64,
}

impl TransportTelemetrySnapshot {
    #[inline]
    fn record_encrypt_ns(&mut self, ns: u64) {
        self.transport_encrypt_ns = self.transport_encrypt_ns.saturating_add(ns);
        if ns > self.transport_encrypt_max_ns {
            self.transport_encrypt_max_ns = ns;
        }
    }

    #[inline]
    fn record_udp_send_ns(&mut self, ns: u64) {
        self.transport_udp_send_ns = self.transport_udp_send_ns.saturating_add(ns);
        if ns > self.transport_udp_send_max_ns {
            self.transport_udp_send_max_ns = ns;
        }
    }
}

/// One actual serialized owner. Initial control/opaque values and cache-target
/// correspondence are explicit standalone Rust policies, not native constructors.
pub struct WindowsInputManager<N> {
    owner: HandshakeOwner<OwnedPeerKey>,
    outer: OuterAssociations,
    control: ManagerControl,
    values: ControlValues,
    notifier: N,
    cache: ReplyCache,
    auth_queue: AuthQueue,
    admission_gate: AdmissionGate,
    steam_auth_enabled: bool,
    pending_steam_closures: Vec<(u64, PendingRequestId)>,
    timer_candidates_scratch: Vec<(SessionId, SocketAddr)>,
    encode_scratch: Vec<u8>,
    send_wire_scratch: [u8; MAX_SEALED_FRAME_WIRE_LEN],
    telemetry: TransportTelemetrySnapshot,
    rate_limit_policy: RateLimitPolicy,
    player_login_meta: PlayerLoginServerMeta,
    server_password: String,
    epoch: Instant,
}

impl<N> WindowsInputManager<N> {
    pub fn new(
        owner: HandshakeOwner<OwnedPeerKey>,
        outer: OuterAssociations,
        control: ManagerControl,
        values: ControlValues,
        notifier: N,
    ) -> Self {
        let capacity = owner.sessions.capacity();
        let unclosed_capacity = capacity.saturating_mul(4).max(64);
        Self {
            owner,
            outer,
            control,
            values,
            notifier,
            cache: ReplyCache {
                bytes: [0; 512],
                count: 0,
                target: None,
            },
            auth_queue: AuthQueue {
                waiting: VecDeque::with_capacity(capacity),
                active: None,
                concurrent: capacity,
                max_waiting: capacity,
            },
            admission_gate: AdmissionGate::new(capacity, unclosed_capacity),
            steam_auth_enabled: false,
            pending_steam_closures: Vec::new(),
            timer_candidates_scratch: Vec::with_capacity(capacity.min(256)),
            encode_scratch: Vec::with_capacity(256),
            send_wire_scratch: [0u8; MAX_SEALED_FRAME_WIRE_LEN],
            telemetry: TransportTelemetrySnapshot::default(),
            rate_limit_policy: RateLimitPolicy::default(),
            player_login_meta: PlayerLoginServerMeta::default(),
            server_password: String::new(),
            epoch: Instant::now(),
        }
    }
    pub fn set_transport_timing_enabled(&mut self, enabled: bool) {
        self.telemetry.timing_enabled = enabled;
    }
    pub fn transport_timing_enabled(&self) -> bool {
        self.telemetry.timing_enabled
    }
    pub fn reliable_unacked_inflight(&self) -> u64 {
        let mut total = 0u64;
        for binding in &self.owner.bindings.established {
            if let Some(player) = self
                .owner
                .sessions
                .get(binding.id)
                .and_then(|entry| entry.pending_player.as_ref())
            {
                total = total.saturating_add(u64::from(player.channel.unacked_count));
            }
        }
        total
    }
    pub fn reliable_packets_acked(&self) -> u64 {
        self.telemetry.reliable_packets_acked
    }
    pub fn transport_telemetry(&self) -> TransportTelemetrySnapshot {
        let mut snap = self.telemetry;
        snap.reliable_unacked_inflight = self.reliable_unacked_inflight();
        snap
    }
    pub fn reset_transport_telemetry(&mut self) {
        let timing_enabled = self.telemetry.timing_enabled;
        self.telemetry = TransportTelemetrySnapshot {
            timing_enabled,
            ..TransportTelemetrySnapshot::default()
        };
    }
    pub fn player_login_meta(&self) -> &PlayerLoginServerMeta {
        &self.player_login_meta
    }
    pub fn set_player_login_meta(&mut self, meta: PlayerLoginServerMeta) {
        self.player_login_meta = meta;
    }
    pub fn server_password(&self) -> &str {
        &self.server_password
    }
    pub fn set_server_password(&mut self, password: impl Into<String>) {
        self.server_password = password.into();
    }
    pub fn session_rtt_ms(&self, session: SessionId) -> Option<u32> {
        self.owner
            .sessions
            .get(session)
            .and_then(|entry| entry.pending_player.as_ref())
            .and_then(|player| player.channel.last_rtt_sample_us)
            .map(|us| (us / 1000).min(u64::from(u32::MAX)) as u32)
    }
    pub fn rate_limit_policy(&self) -> RateLimitPolicy {
        self.rate_limit_policy
    }
    pub fn set_rate_limit_policy(&mut self, policy: RateLimitPolicy) {
        self.rate_limit_policy = policy;
        for binding in &self.owner.bindings.established {
            if let Some(player) = self
                .owner
                .sessions
                .get_mut(binding.id)
                .and_then(|entry| entry.pending_player.as_mut())
            {
                player.rate_limiter.set_policy(policy);
            }
        }
    }
    pub fn check_session_rpc_rate(
        &mut self,
        session: SessionId,
        eid: u32,
    ) -> Option<RateLimitDecision> {
        let now_us = self.elapsed_us();
        self.check_session_rpc_rate_at(session, eid, now_us)
    }
    pub fn check_session_rpc_rate_at(
        &mut self,
        session: SessionId,
        eid: u32,
        now_us: u64,
    ) -> Option<RateLimitDecision> {
        self.owner
            .sessions
            .get_mut(session)
            .and_then(|entry| entry.pending_player.as_mut())
            .map(|player| player.rate_limiter.check_eid(eid, now_us))
    }
    pub fn check_session_stage5_payload_at(
        &mut self,
        session: SessionId,
        payload: &[u8],
        now_us: u64,
    ) -> Option<RateLimitDecision> {
        self.owner
            .sessions
            .get_mut(session)
            .and_then(|entry| entry.pending_player.as_mut())
            .map(|player| player.rate_limiter.check_raw_stage5_payload(payload, now_us))
    }
    pub fn session_rate_limit_stats(&self, session: SessionId) -> Option<RateLimitStats> {
        self.owner
            .sessions
            .get(session)
            .and_then(|entry| entry.pending_player.as_ref())
            .map(|player| *player.rate_limiter.stats())
    }
    pub fn set_steam_auth_enabled(&mut self, enabled: bool) {
        self.steam_auth_enabled = enabled;
    }
    pub fn steam_auth_enabled(&self) -> bool {
        self.steam_auth_enabled
    }
    pub fn drain_pending_steam_closures(&mut self) -> Vec<(u64, PendingRequestId)> {
        core::mem::take(&mut self.pending_steam_closures)
    }
    pub fn elapsed_us(&self) -> u64 {
        u64::try_from(self.epoch.elapsed().as_micros()).unwrap_or(u64::MAX)
    }
    pub fn last_verified_recv_us(&self, session: SessionId) -> Option<u64> {
        self.owner
            .sessions
            .get(session)
            .and_then(|entry| entry.pending_player.as_ref())
            .map(|player| player.channel.last_verified_recv_us)
    }
    /// Peer-reported receive rate in bytes per second. Zero means no sample.
    pub fn peer_bandwidth_bps(&self, session: SessionId) -> Option<u32> {
        self.owner
            .sessions
            .get(session)?
            .pending_player
            .as_ref()
            .map(|player| player.channel.peer_bandwidth_bps)
    }

    pub fn is_pending_session_inactive(&self, session: SessionId, now_us: u64) -> bool {
        self.last_verified_recv_us(session)
            .is_some_and(|last_us| now_us.saturating_sub(last_us) >= INACTIVITY_TIMEOUT_US)
    }
    pub fn has_inactive_pending_sessions(&self, now_us: u64) -> bool {
        self.owner
            .bindings
            .established
            .iter()
            .any(|binding| self.is_pending_session_inactive(binding.id, now_us))
    }

    pub fn inactive_pending_sessions_into(&self, now_us: u64, out: &mut Vec<SessionId>) {
        out.clear();
        for binding in &self.owner.bindings.established {
            if self.is_pending_session_inactive(binding.id, now_us) {
                out.push(binding.id);
            }
        }
    }

    pub fn inactive_pending_sessions(&self, now_us: u64) -> Vec<SessionId> {
        let mut out = Vec::new();
        self.inactive_pending_sessions_into(now_us, &mut out);
        out
    }
    pub fn admission_gate(&self) -> &AdmissionGate {
        &self.admission_gate
    }
    pub fn pending_ticket_status(&self, session: SessionId) -> Option<(u32, usize, bool)> {
        self.owner
            .sessions
            .get(session)
            .and_then(|entry| entry.pending_player.as_ref())
            .map(|player| {
                (
                    player.ticket_reassembler.accumulated_mask(),
                    player.ticket_reassembler.len(),
                    player.ticket_reassembler.is_complete(),
                )
            })
    }
    pub fn open_auth_request(
        &mut self,
        session: SessionId,
        expected_steam_id: u64,
    ) -> Result<PendingAuthRequest, AdmissionOpenError> {
        let Some(peer) = self.owner.sessions.peer(session) else {
            return Err(AdmissionOpenError::SessionNotPending);
        };
        if self.owner.established_for_source(peer).map(|(_, id)| id) != Some(session) {
            return Err(AdmissionOpenError::SessionNotPending);
        }
        let Some(player) = self
            .owner
            .sessions
            .get(session)
            .and_then(|entry| entry.pending_player.as_ref())
        else {
            return Err(AdmissionOpenError::SessionNotPending);
        };
        if player.queue_phase != LoginQueuePhase::UpdateSent {
            return Err(AdmissionOpenError::NotInAuthPhase);
        }
        self.admission_gate
            .open_request(session, player.local_key, expected_steam_id)
    }
    pub fn cancel_auth_request(&mut self, session: SessionId) -> bool {
        self.admission_gate.cancel_request(session)
    }
    pub fn mark_provider_stream_closed(
        &mut self,
        steam_id: u64,
        request_id: PendingRequestId,
    ) -> bool {
        self.admission_gate
            .mark_provider_stream_closed(steam_id, request_id)
    }
    pub fn apply_steam_verdict(
        &mut self,
        event: SteamVerdictEvent,
    ) -> Result<AdmissionProgress, AdmissionRejectReason> {
        if let SteamResultCorrelation::Correlated(origin) = event.correlation {
            let Some(player) = self
                .owner
                .sessions
                .get(origin.session)
                .and_then(|entry| entry.pending_player.as_ref())
            else {
                return Err(AdmissionRejectReason::UnknownOrStaleSession);
            };
            if player.queue_phase != LoginQueuePhase::UpdateSent {
                return Err(AdmissionRejectReason::UnknownOrStaleSession);
            }
            if player.local_key != origin.local_key {
                return Err(AdmissionRejectReason::LocalKeyMismatch);
            }
        }
        self.admission_gate.apply_steam_verdict(event)
    }
    pub fn apply_content_verdict(
        &mut self,
        event: ContentVerdictEvent,
    ) -> Result<AdmissionProgress, AdmissionRejectReason> {
        let Some(player) = self
            .owner
            .sessions
            .get(event.session)
            .and_then(|entry| entry.pending_player.as_ref())
        else {
            return Err(AdmissionRejectReason::UnknownOrStaleSession);
        };
        if player.queue_phase != LoginQueuePhase::UpdateSent {
            return Err(AdmissionRejectReason::UnknownOrStaleSession);
        }
        if player.local_key != event.local_key {
            return Err(AdmissionRejectReason::LocalKeyMismatch);
        }
        self.admission_gate.apply_content_verdict(event)
    }
    pub fn try_complete_admission(
        &mut self,
        session: SessionId,
    ) -> Result<PendingAuthRequest, AdmissionRejectReason> {
        let Some(player) = self
            .owner
            .sessions
            .get(session)
            .and_then(|entry| entry.pending_player.as_ref())
        else {
            return Err(AdmissionRejectReason::UnknownOrStaleSession);
        };
        if player.queue_phase != LoginQueuePhase::UpdateSent {
            return Err(AdmissionRejectReason::UnknownOrStaleSession);
        }
        self.admission_gate.try_admit(session, player.local_key)
    }
    /// Correlates a `ValidateAuthTicketResponse_t` callback result by `steam_id`
    /// through `AdmissionGate` across all concurrent pending sessions. Rejects
    /// unattributed `SteamIdOnly` if no active non-cancelled request matches `steam_id`.
    pub fn apply_steam_validation(
        &mut self,
        steam_id: u64,
        response_code: i32,
    ) -> Result<AdmissionProgress, AdmissionRejectReason> {
        let verdict = if response_code == 0 {
            SteamVerdict::Approved
        } else {
            SteamVerdict::Rejected {
                code: response_code as u32,
            }
        };
        let correlation = match self
            .admission_gate
            .active_request_for_steam_id(steam_id)
            .filter(|req| {
                self.owner
                    .sessions
                    .get(req.session)
                    .and_then(|entry| entry.pending_player.as_ref())
                    .is_some_and(|player| player.queue_phase == LoginQueuePhase::UpdateSent)
            }) {
            Some(req) => SteamResultCorrelation::Correlated(req),
            None => SteamResultCorrelation::SteamIdOnly { steam_id },
        };
        self.apply_steam_verdict(SteamVerdictEvent {
            correlation,
            reported_steam_id: steam_id,
            verdict,
        })
    }
    pub fn owner(&self) -> &HandshakeOwner<OwnedPeerKey> {
        &self.owner
    }
    pub fn outer(&self) -> &OuterAssociations {
        &self.outer
    }
    pub fn control(&self) -> ManagerControl {
        self.control
    }
    pub fn notifier(&self) -> &N {
        &self.notifier
    }
    pub fn cached_reply(&self) -> Option<(SocketAddr, &[u8])> {
        self.cache
            .target
            .map(|peer| (peer, &self.cache.bytes[..self.cache.count]))
    }

    /// Submit a prepared BBBA reply for the transport generation that owns its
    /// destination. The caller supplies the channel's header and issued challenge.
    /// Steam and content verification are separate admission steps.
    pub fn submit_join_challenge<S: ReplySink>(
        &mut self,
        session: SessionId,
        destination: SocketAddr,
        packet: &mut PacketBuffer,
        sink: &mut S,
    ) -> Result<RawSendOutcome, JoinChallengeOutputError<S::Error>> {
        use JoinChallengeOutputError as Error;

        const PACKET_LEN: usize = 24 + 8;
        let bytes = packet.bytes();
        if bytes.len() != PACKET_LEN
            || u16::from_le_bytes([bytes[2], bytes[3]]) & 0x4801 != 0x4801
            || bytes[24..28] != 0xa5a4_8965_u32.to_le_bytes()
            || bytes[28..32] == [0; 4]
        {
            return Err(Error::InvalidPacket);
        }
        self.submit_protected_join_packet(session, destination, packet, sink)
    }

    fn submit_protected_join_packet<S: ReplySink>(
        &mut self,
        session: SessionId,
        destination: SocketAddr,
        packet: &mut PacketBuffer,
        sink: &mut S,
    ) -> Result<RawSendOutcome, JoinChallengeOutputError<S::Error>> {
        use JoinChallengeOutputError as Error;

        if self
            .owner
            .established_for_source(destination)
            .map(|(_, id)| id)
            != Some(session)
            || self.owner.sessions.peer(session) != Some(destination)
        {
            return Err(Error::PeerUnavailable);
        }
        packet
            .prepare_peer_checksum()
            .map_err(|_| Error::InvalidPacket)?;
        self.seal_and_submit_protected_bytes(session, destination, packet.bytes(), sink)
    }

    fn seal_record_and_submit<S: ReplySink>(
        record: &mut super::HandshakeRecord<OwnedPeerKey>,
        storage: &mut [u8; MAX_SEALED_FRAME_WIRE_LEN],
        destination: SocketAddr,
        plaintext: &[u8],
        sink: &mut S,
        telemetry: &mut TransportTelemetrySnapshot,
    ) -> Result<RawSendOutcome, JoinChallengeOutputError<S::Error>> {
        use JoinChallengeOutputError as Error;

        let footer = match record.state {
            5 => 0x40,
            6 => 0x50,
            _ => return Err(Error::UnsupportedState),
        };
        let key = record.key.as_mut().ok_or(Error::MissingKey)?;
        let packet_len = plaintext.len();
        if !(24..=MAX_CHANNEL_FRAME_LEN).contains(&packet_len) {
            return Err(Error::InvalidPacket);
        }
        let framed_len = packet_len + 2;
        let sealed_len = framed_len + 40;
        let output = storage.get_mut(..sealed_len).ok_or(Error::InvalidPacket)?;
        let timing = telemetry.timing_enabled;
        let t0 = timing.then(Instant::now);

        output[..packet_len].copy_from_slice(plaintext);
        output[packet_len..framed_len].copy_from_slice(&[
            footer | ((packet_len >> 8) as u8 & 0x0f),
            packet_len as u8,
        ]);
        let mut count = framed_len as u64;
        let status = key
            .transform_send(output, &mut count, sealed_len as u64)
            .map_err(Error::Crypto)?;
        if status != 0 {
            return Err(Error::TransformRejected(status));
        }
        if count != sealed_len as u64 {
            return Err(Error::InvalidTransformedLength);
        }
        record.reset_words = [0; 2];

        telemetry.transport_encrypt_count = telemetry.transport_encrypt_count.saturating_add(1);
        let t1 = if let Some(start) = t0 {
            let mid = Instant::now();
            telemetry.record_encrypt_ns(u64::try_from((mid - start).as_nanos()).unwrap_or(u64::MAX));
            Some(mid)
        } else {
            None
        };

        let submitted = sink.submit(destination, output).map_err(Error::Submit);
        telemetry.transport_udp_send_count = telemetry.transport_udp_send_count.saturating_add(1);
        if let Some(mid) = t1 {
            telemetry.record_udp_send_ns(
                u64::try_from(mid.elapsed().as_nanos()).unwrap_or(u64::MAX),
            );
        }
        submitted
    }

    fn seal_and_submit_protected_bytes<S: ReplySink>(
        &mut self,
        session: SessionId,
        destination: SocketAddr,
        plaintext: &[u8],
        sink: &mut S,
    ) -> Result<RawSendOutcome, JoinChallengeOutputError<S::Error>> {
        use JoinChallengeOutputError as Error;

        if self
            .owner
            .established_for_source(destination)
            .map(|(_, id)| id)
            != Some(session)
            || self.owner.sessions.peer(session) != Some(destination)
        {
            return Err(Error::PeerUnavailable);
        }
        let entry = self
            .owner
            .sessions
            .get_mut(session)
            .ok_or(Error::PeerUnavailable)?;
        Self::seal_record_and_submit(
            &mut entry.record,
            &mut self.send_wire_scratch,
            destination,
            plaintext,
            sink,
            &mut self.telemetry,
        )
    }

    /// Fused single-buffer in-place channel framing, checksum, footer, AES-CTR/HMAC
    /// sealing, and sink submission (zero intermediate plaintext buffer or memcpy).
    #[allow(clippy::too_many_arguments)]
    fn seal_channel_frame_in_place<S: ReplySink>(
        record: &mut super::HandshakeRecord<OwnedPeerKey>,
        storage: &mut [u8; MAX_SEALED_FRAME_WIRE_LEN],
        destination: SocketAddr,
        flags: u16,
        sequence: u32,
        acknowledgment: u32,
        history_or_split: u64,
        payload: &[u8],
        sink: &mut S,
        telemetry: &mut TransportTelemetrySnapshot,
    ) -> Result<RawSendOutcome, JoinChallengeOutputError<S::Error>> {
        use JoinChallengeOutputError as Error;

        let packet_len = 24 + payload.len();
        if packet_len > MAX_CHANNEL_FRAME_LEN {
            return Err(Error::InvalidPacket);
        }
        let footer = match record.state {
            5 => 0x40,
            6 => 0x50,
            _ => return Err(Error::UnsupportedState),
        };
        let key = record.key.as_mut().ok_or(Error::MissingKey)?;
        let framed_len = packet_len + 2;
        let sealed_len = framed_len + 40;
        let output = &mut storage[..sealed_len];

        let timing = telemetry.timing_enabled;
        let t0 = timing.then(Instant::now);

        {
            let frame = &mut output[..packet_len];
            frame[0..2].copy_from_slice(&(packet_len as u16).to_le_bytes());
            frame[2..4].copy_from_slice(&flags.to_le_bytes());
            frame[4..8].copy_from_slice(&[0u8; 4]);
            frame[8..12].copy_from_slice(&sequence.to_le_bytes());
            frame[12..16].copy_from_slice(&acknowledgment.to_le_bytes());
            frame[16..24].copy_from_slice(&history_or_split.to_le_bytes());
            frame[24..packet_len].copy_from_slice(payload);
            let checksum = processed_output_hash(frame, 0);
            frame[4..8].copy_from_slice(&checksum.to_le_bytes());
        }
        output[packet_len] = footer | ((packet_len >> 8) as u8 & 0x0f);
        output[packet_len + 1] = packet_len as u8;

        let mut count = framed_len as u64;
        let status = key
            .transform_send(output, &mut count, sealed_len as u64)
            .map_err(Error::Crypto)?;
        if status != 0 {
            return Err(Error::TransformRejected(status));
        }
        if count != sealed_len as u64 {
            return Err(Error::InvalidTransformedLength);
        }
        record.reset_words = [0; 2];

        telemetry.transport_encrypt_count = telemetry.transport_encrypt_count.saturating_add(1);
        let t1 = if let Some(start) = t0 {
            let mid = Instant::now();
            telemetry.record_encrypt_ns(u64::try_from((mid - start).as_nanos()).unwrap_or(u64::MAX));
            Some(mid)
        } else {
            None
        };

        let submitted = sink.submit(destination, output).map_err(Error::Submit);
        telemetry.transport_udp_send_count = telemetry.transport_udp_send_count.saturating_add(1);
        if let Some(mid) = t1 {
            telemetry.record_udp_send_ns(
                u64::try_from(mid.elapsed().as_nanos()).unwrap_or(u64::MAX),
            );
        }
        submitted
    }

    #[allow(clippy::too_many_arguments)]
    fn submit_protected_channel_frame<S: ReplySink>(
        &mut self,
        session: SessionId,
        destination: SocketAddr,
        flags: u16,
        sequence: u32,
        acknowledgment: u32,
        history_or_split: u64,
        payload: &[u8],
        sink: &mut S,
    ) -> Result<RawSendOutcome, JoinChallengeOutputError<S::Error>> {
        use JoinChallengeOutputError as Error;
        if 24 + payload.len() > MAX_CHANNEL_FRAME_LEN {
            return Err(Error::InvalidPacket);
        }
        if self
            .owner
            .established_for_source(destination)
            .map(|(_, id)| id)
            != Some(session)
            || self.owner.sessions.peer(session) != Some(destination)
        {
            return Err(Error::PeerUnavailable);
        }
        let entry = self
            .owner
            .sessions
            .get_mut(session)
            .ok_or(Error::PeerUnavailable)?;
        Self::seal_channel_frame_in_place(
            &mut entry.record,
            &mut self.send_wire_scratch,
            destination,
            flags,
            sequence,
            acknowledgment,
            history_or_split,
            payload,
            sink,
            &mut self.telemetry,
        )
    }

    /// Limits apply within the transport's fixed session capacity. A completed
    /// admission releases its authentication slot without losing its session.
    pub fn set_login_queue_limits(&mut self, concurrent: u32, max_waiting: u32) {
        let capacity = self.owner.sessions.capacity();
        self.auth_queue.concurrent = (concurrent as usize).max(1).min(capacity);
        self.auth_queue.max_waiting = (max_waiting as usize).min(capacity);
    }

    fn available_auth_slots(&self) -> usize {
        let processing = self
            .owner
            .bindings
            .established
            .iter()
            .filter(|row| {
                self.owner
                    .sessions
                    .get(row.id)
                    .and_then(|entry| entry.pending_player.as_ref())
                    .is_some_and(|p| p.queue_phase == LoginQueuePhase::UpdateSent)
                    && !self.admission_gate.is_admitted(row.id)
            })
            .count();
        self.auth_queue.concurrent.saturating_sub(processing)
    }

    /// Submit at most one changed position. Zero permits ticket processing,
    /// while a positive position keeps the peer in the waiting queue.
    pub fn process_auth_queue<S: ReplySink>(
        &mut self,
        sink: &mut S,
    ) -> Result<Option<RawSendOutcome>, JoinChallengeOutputError<S::Error>> {
        let now_us = self.elapsed_us();
        self.process_auth_queue_at(sink, now_us)
    }

    pub fn process_auth_queue_at<S: ReplySink>(
        &mut self,
        sink: &mut S,
        now_us: u64,
    ) -> Result<Option<RawSendOutcome>, JoinChallengeOutputError<S::Error>> {
        use JoinChallengeOutputError as Error;
        if self.owner.miss_poison().is_some() {
            return Err(Error::UnsupportedState);
        }
        if self.auth_queue.waiting.is_empty() {
            return Ok(None);
        }
        let promote = self.available_auth_slots() > 0;
        let Some((session, queue_pos)) =
            self.auth_queue
                .waiting
                .iter()
                .enumerate()
                .find_map(|(index, &id)| {
                    let player = self.owner.sessions.get(id)?.pending_player.as_ref()?;
                    let position = if promote { 0 } else { index as u32 + 1 };
                    (player.reported_position != Some(position)).then_some((id, position))
                })
        else {
            return Ok(None);
        };
        let destination = self
            .owner
            .sessions
            .peer(session)
            .ok_or(Error::PeerUnavailable)?;
        if self
            .owner
            .established_for_source(destination)
            .map(|(_, id)| id)
            != Some(session)
        {
            return Err(Error::PeerUnavailable);
        }
        let player = self
            .owner
            .sessions
            .get(session)
            .and_then(|entry| entry.pending_player.as_ref())
            .ok_or(Error::PeerUnavailable)?;
        if player.queue_phase != LoginQueuePhase::Waiting {
            return Err(Error::UnsupportedState);
        }
        let seq = player.channel.next_sequence;
        let (ack, history) = player.channel.outbound_ack_and_history(0x8001);
        let mut payload = [0; 8];
        payload[..4].copy_from_slice(&QUEUE_UPDATE_MAGIC.to_le_bytes());
        payload[4..8].copy_from_slice(&queue_pos.to_le_bytes());
        let mut packet = PacketBuffer::try_new(payload.len(), 24 + payload.len())
            .map_err(|_| Error::InvalidPacket)?;
        packet
            .set_outbound_payload(&payload)
            .map_err(|_| Error::InvalidPacket)?;
        packet.apply_outbound_flags(u16::MAX, 0x8001);
        packet.set_outbound_channel_state(seq, ack, history);
        let outcome = self.submit_protected_join_packet(session, destination, &mut packet, sink)?;
        if outcome != (RawSendOutcome::Positive { bytes: 74 }) {
            return Err(Error::IncompleteSubmit(outcome));
        }
        let player = self
            .owner
            .sessions
            .get_mut(session)
            .and_then(|entry| entry.pending_player.as_mut())
            .ok_or(Error::PeerUnavailable)?;
        // A retry of an older position must never put a promoted client back
        // into the queue. Only supersede it after the new send succeeds.
        if player.reported_position.is_some() {
            player.channel.supersede_queue_updates();
        }
        let sent_seq = player.channel.advance_next_sequence();
        let overflowed = player
            .channel
            .track_reliable_outbound(sent_seq, 0x8001, &payload, now_us);
        player.channel.rx_reliable_pending = 0;
        player.channel.last_tx_us = now_us;
        player.reported_position = Some(queue_pos);
        if promote {
            player.queue_phase = LoginQueuePhase::UpdateSent;
            self.auth_queue.waiting.pop_front();
            self.auth_queue.active = Some(session);
        }
        if overflowed {
            self.telemetry.reliable_overflow_drops =
                self.telemetry.reliable_overflow_drops.saturating_add(1);
        }
        Ok(Some(outcome))
    }

    pub fn login_queue_position_for(&self, session: SessionId) -> Option<u32> {
        let player = self.owner.sessions.get(session)?.pending_player.as_ref()?;
        if player.queue_phase == LoginQueuePhase::UpdateSent {
            return Some(0);
        }
        self.auth_queue
            .waiting
            .iter()
            .position(|&id| id == session)
            .map(|index| index as u32 + 1)
    }

    fn submit_reliable_game_message<S: ReplySink>(
        &mut self,
        session: SessionId,
        destination: SocketAddr,
        payload: &[u8],
        now_us: u64,
        sink: &mut S,
    ) -> Result<usize, JoinChallengeOutputError<S::Error>> {
        use JoinChallengeOutputError as Error;
        if 24 + payload.len() > MAX_CHANNEL_FRAME_LEN {
            return Err(Error::InvalidPacket);
        }
        if self
            .owner
            .established_for_source(destination)
            .map(|(_, id)| id)
            != Some(session)
            || self.owner.sessions.peer(session) != Some(destination)
        {
            return Err(Error::PeerUnavailable);
        }
        let entry = self
            .owner
            .sessions
            .get_mut(session)
            .ok_or(Error::PeerUnavailable)?;
        let Some(player) = entry.pending_player.as_mut() else {
            return Err(Error::PeerUnavailable);
        };
        let (ack, history) = player.channel.outbound_ack_and_history(FLAG_RELIABLE);
        let seq = player.channel.next_sequence;
        let wire_len = 24 + payload.len() + 2 + 40;
        let outcome = Self::seal_channel_frame_in_place(
            &mut entry.record,
            &mut self.send_wire_scratch,
            destination,
            FLAG_RELIABLE,
            seq,
            ack,
            history,
            payload,
            sink,
            &mut self.telemetry,
        )?;
        if outcome != (RawSendOutcome::Positive { bytes: wire_len }) {
            return Err(Error::IncompleteSubmit(outcome));
        }
        let sent_seq = player.channel.advance_next_sequence();
        if player
            .channel
            .track_reliable_outbound(sent_seq, FLAG_RELIABLE, payload, now_us)
        {
            self.telemetry.reliable_overflow_drops =
                self.telemetry.reliable_overflow_drops.saturating_add(1);
        }
        player.channel.rx_reliable_pending = 0;
        player.channel.last_tx_us = now_us;
        Ok(wire_len)
    }

    /// Sends `PlayerState(3)` (`enum = 5`), `PlayerLogin` (`enum = 2`), and
    /// `ServerHostname` (`enum = 0x59`) in ascending sequence order once per active
    /// `UpdateSent` session using `flags = 0x8000` (`FLAG_RELIABLE`), all tracked
    /// via `track_reliable_outbound`.
    pub fn send_pending_player_login<S: ReplySink>(
        &mut self,
        sink: &mut S,
        steam_server_id: u64,
        steam_secure: bool,
        now_us: u64,
    ) -> Result<Option<(SessionId, usize)>, JoinChallengeOutputError<S::Error>> {
        use JoinChallengeOutputError as Error;
        if self.owner.miss_poison().is_some() {
            return Err(Error::UnsupportedState);
        }
        let target = self
            .auth_queue
            .active
            .filter(|&id| {
                self.owner
                    .sessions
                    .get(id)
                    .and_then(|entry| entry.pending_player.as_ref())
                    .is_some_and(|p| {
                        p.queue_phase == LoginQueuePhase::UpdateSent
                            && p.login_progress != LoginProgress::Complete
                    })
            })
            .or_else(|| {
                self.owner.bindings.established.iter().find_map(|binding| {
                    self.owner
                        .sessions
                        .get(binding.id)
                        .and_then(|entry| entry.pending_player.as_ref())
                        .is_some_and(|p| {
                            p.queue_phase == LoginQueuePhase::UpdateSent
                                && p.login_progress != LoginProgress::Complete
                        })
                        .then_some(binding.id)
                })
            });
        let Some(session) = target else {
            return Ok(None);
        };
        self.send_pending_player_login_for_session(
            sink,
            session,
            steam_server_id,
            steam_secure,
            now_us,
        )
        .map(|opt| opt.map(|bytes| (session, bytes)))
    }

    fn submit_reliable_from_scratch<S: ReplySink, F>(
        &mut self,
        session: SessionId,
        destination: SocketAddr,
        now_us: u64,
        sink: &mut S,
        encode: F,
    ) -> Result<usize, JoinChallengeOutputError<S::Error>>
    where
        F: FnOnce(&mut Vec<u8>) -> Result<(), JoinChallengeOutputError<S::Error>>,
    {
        let mut buf = core::mem::take(&mut self.encode_scratch);
        buf.clear();
        let res = match encode(&mut buf) {
            Ok(()) => self.submit_reliable_game_message(session, destination, &buf, now_us, sink),
            Err(err) => Err(err),
        };
        buf.clear();
        self.encode_scratch = buf;
        res
    }

    pub fn send_pending_player_login_for_session<S: ReplySink>(
        &mut self,
        sink: &mut S,
        session: SessionId,
        steam_server_id: u64,
        steam_secure: bool,
        now_us: u64,
    ) -> Result<Option<usize>, JoinChallengeOutputError<S::Error>> {
        use JoinChallengeOutputError as Error;
        if self.owner.miss_poison().is_some() {
            return Err(Error::UnsupportedState);
        }
        let Some(destination) = self.owner.sessions.peer(session) else {
            return Err(Error::PeerUnavailable);
        };
        let mut total = 0;
        loop {
            let player = self
                .owner
                .sessions
                .get(session)
                .and_then(|entry| entry.pending_player.as_ref())
                .ok_or(Error::PeerUnavailable)?;
            if player.queue_phase != LoginQueuePhase::UpdateSent {
                return Ok(None);
            }
            // Advance each step only after a full submission. Retrying a
            // blocked hostname must not replay PlayerState or PlayerLogin.
            let next = match player.login_progress {
                LoginProgress::State => {
                    total += self.submit_reliable_from_scratch(
                        session,
                        destination,
                        now_us,
                        sink,
                        |buf| {
                            PlayerStateMessage { client_state: 3 }.encode_into(buf);
                            Ok(())
                        },
                    )?;
                    LoginProgress::Login
                }
                LoginProgress::Login => {
                    let player_id =
                        i32::try_from(player.local_key.max(3)).map_err(|_| Error::InvalidPacket)?;
                    let meta = self.player_login_meta.clone();
                    let name = if meta.populate_player_name {
                        format!("Survivor_{player_id}")
                    } else {
                        String::new()
                    };
                    total += self.submit_reliable_from_scratch(
                        session,
                        destination,
                        now_us,
                        sink,
                        |buf| {
                            PlayerLoginMessage {
                                player: player_id,
                                name: &name,
                                shard_id: &meta.shard_id,
                                server: false,
                                von_disabled: meta.von_disabled,
                                von_codec_quality: meta.von_codec_quality,
                                battl_eye: meta.battl_eye,
                                steam_server_id,
                                steam_secure,
                                sig_ver_required: meta.sig_ver_required,
                                create_time: 0,
                            }
                            .encode_into(buf)
                            .map_err(|_| Error::InvalidPacket)
                        },
                    )?;
                    LoginProgress::Hostname
                }
                LoginProgress::Hostname => {
                    let hostname = self.player_login_meta.hostname.clone();
                    total += self.submit_reliable_from_scratch(
                        session,
                        destination,
                        now_us,
                        sink,
                        |buf| {
                            ServerHostnameMessage {
                                hostname: &hostname,
                                flags: 0,
                            }
                            .encode_into(buf)
                            .map_err(|_| Error::InvalidPacket)
                        },
                    )?;
                    LoginProgress::Complete
                }
                LoginProgress::Complete => return Ok((total != 0).then_some(total)),
            };
            let player = self
                .owner
                .sessions
                .get_mut(session)
                .and_then(|entry| entry.pending_player.as_mut())
                .ok_or(Error::PeerUnavailable)?;
            player.login_progress = next;
            if next == LoginProgress::Hostname {
                player.stage4.client_state = 3;
            }
        }
    }

    fn send_game_messages_batch_inner<S: ReplySink, P: AsRef<[u8]>>(
        &mut self,
        sink: &mut S,
        session: SessionId,
        flags: u16,
        payloads: &[P],
        now_us: u64,
    ) -> Result<usize, JoinChallengeOutputError<S::Error>> {
        use JoinChallengeOutputError as Error;
        if self.owner.miss_poison().is_some() {
            return Err(Error::UnsupportedState);
        }
        for payload in payloads {
            if payload.as_ref().len() > MAX_RELIABLE_PAYLOAD_LEN {
                return Err(Error::InvalidPacket);
            }
        }
        let Some(destination) = self.owner.sessions.peer(session) else {
            return Err(Error::PeerUnavailable);
        };
        if self
            .owner
            .established_for_source(destination)
            .map(|(_, id)| id)
            != Some(session)
        {
            return Err(Error::PeerUnavailable);
        }
        if payloads.is_empty() {
            return if self
                .owner
                .sessions
                .get(session)
                .is_some_and(|e| e.pending_player.is_some())
            {
                Ok(0)
            } else {
                Err(Error::PeerUnavailable)
            };
        }
        let tx_us = if now_us > 0 {
            now_us
        } else {
            self.elapsed_us()
        };
        let entry = self
            .owner
            .sessions
            .get_mut(session)
            .ok_or(Error::PeerUnavailable)?;
        let Some(player) = entry.pending_player.as_mut() else {
            return Err(Error::PeerUnavailable);
        };

        let mut total_bytes = 0usize;
        let reliable = (flags & FLAG_RELIABLE) != 0;
        let record = &mut entry.record;
        let wire_scratch = &mut self.send_wire_scratch;
        let telemetry = &mut self.telemetry;

        for payload in payloads {
            let bytes = payload.as_ref();
            let (ack, history) = player.channel.outbound_ack_and_history(flags);
            let seq = player.channel.next_sequence;
            let wire_len = 24 + bytes.len() + 2 + 40;
            let outcome = Self::seal_channel_frame_in_place(
                record,
                wire_scratch,
                destination,
                flags,
                seq,
                ack,
                history,
                bytes,
                sink,
                telemetry,
            )?;
            if outcome != (RawSendOutcome::Positive { bytes: wire_len }) {
                return Err(Error::IncompleteSubmit(outcome));
            }
            let sent_seq = player.channel.advance_next_sequence();
            if reliable
                && player
                    .channel
                    .track_reliable_outbound(sent_seq, flags, bytes, now_us)
            {
                telemetry.reliable_overflow_drops =
                    telemetry.reliable_overflow_drops.saturating_add(1);
            }
            player.channel.rx_reliable_pending = 0;
            player.channel.last_tx_us = tx_us;
            total_bytes += wire_len;
        }
        Ok(total_bytes)
    }

    /// Batched Stage 5 reliable game-payload transmission (`flags = FLAG_RELIABLE`),
    /// resolving peer/session custody once for all coalesced slices in `payloads`.
    pub fn send_reliable_game_messages_batch<S: ReplySink, P: AsRef<[u8]>>(
        &mut self,
        sink: &mut S,
        session: SessionId,
        payloads: &[P],
        now_us: u64,
    ) -> Result<usize, JoinChallengeOutputError<S::Error>> {
        self.send_game_messages_batch_inner(sink, session, FLAG_RELIABLE, payloads, now_us)
    }

    /// Batched Stage 5 unreliable game-payload transmission (`flags = 0`),
    /// resolving peer/session custody once for all coalesced slices in `payloads`.
    pub fn send_unreliable_game_messages_batch<S: ReplySink, P: AsRef<[u8]>>(
        &mut self,
        sink: &mut S,
        session: SessionId,
        payloads: &[P],
    ) -> Result<usize, JoinChallengeOutputError<S::Error>> {
        self.send_game_messages_batch_inner(sink, session, 0, payloads, 0)
    }

    /// Generic Stage 5 reliable game-payload transmission (`flags = FLAG_RELIABLE`,
    /// tracked for retransmission up to `MAX_RELIABLE_PAYLOAD_LEN`).
    pub fn send_reliable_game_message<S: ReplySink>(
        &mut self,
        sink: &mut S,
        session: SessionId,
        payload: &[u8],
        now_us: u64,
    ) -> Result<usize, JoinChallengeOutputError<S::Error>> {
        use JoinChallengeOutputError as Error;
        if self.owner.miss_poison().is_some() {
            return Err(Error::UnsupportedState);
        }
        if payload.len() > MAX_RELIABLE_PAYLOAD_LEN {
            return Err(Error::InvalidPacket);
        }
        let Some(destination) = self.owner.sessions.peer(session) else {
            return Err(Error::PeerUnavailable);
        };
        self.submit_reliable_game_message(session, destination, payload, now_us, sink)
    }

    /// Generic Stage 5 unreliable game-payload transmission (`flags = 0`,
    /// no retransmission tracking, up to `MAX_RELIABLE_PAYLOAD_LEN`).
    pub fn send_unreliable_game_message<S: ReplySink>(
        &mut self,
        sink: &mut S,
        session: SessionId,
        payload: &[u8],
    ) -> Result<usize, JoinChallengeOutputError<S::Error>> {
        use JoinChallengeOutputError as Error;
        if self.owner.miss_poison().is_some() {
            return Err(Error::UnsupportedState);
        }
        if payload.len() > MAX_RELIABLE_PAYLOAD_LEN {
            return Err(Error::InvalidPacket);
        }
        let Some(destination) = self.owner.sessions.peer(session) else {
            return Err(Error::PeerUnavailable);
        };
        if self
            .owner
            .established_for_source(destination)
            .map(|(_, id)| id)
            != Some(session)
        {
            return Err(Error::PeerUnavailable);
        }
        let tx_us = self.elapsed_us();
        let entry = self
            .owner
            .sessions
            .get_mut(session)
            .ok_or(Error::PeerUnavailable)?;
        let Some(player) = entry.pending_player.as_mut() else {
            return Err(Error::PeerUnavailable);
        };
        let (ack, history) = player.channel.outbound_ack_and_history(0);
        let seq = player.channel.next_sequence;
        let wire_len = 24 + payload.len() + 2 + 40;
        let outcome = Self::seal_channel_frame_in_place(
            &mut entry.record,
            &mut self.send_wire_scratch,
            destination,
            0,
            seq,
            ack,
            history,
            payload,
            sink,
            &mut self.telemetry,
        )?;
        if outcome != (RawSendOutcome::Positive { bytes: wire_len }) {
            return Err(Error::IncompleteSubmit(outcome));
        }
        player.channel.advance_next_sequence();
        player.channel.rx_reliable_pending = 0;
        player.channel.last_tx_us = tx_us;
        Ok(wire_len)
    }

    pub fn active_auth_session(&self) -> Option<SessionId> {
        self.auth_queue
            .active
            .filter(|&id| {
                self.owner
                    .sessions
                    .get(id)
                    .and_then(|entry| entry.pending_player.as_ref())
                    .is_some_and(|p| p.queue_phase == LoginQueuePhase::UpdateSent)
            })
            .or_else(|| {
                self.owner.bindings.established.iter().find_map(|binding| {
                    self.owner
                        .sessions
                        .get(binding.id)
                        .and_then(|entry| entry.pending_player.as_ref())
                        .is_some_and(|p| p.queue_phase == LoginQueuePhase::UpdateSent)
                        .then_some(binding.id)
                })
            })
    }

    pub fn active_auth_sessions_into(&self, out: &mut Vec<SessionId>) {
        out.clear();
        for binding in &self.owner.bindings.established {
            if self
                .owner
                .sessions
                .get(binding.id)
                .and_then(|entry| entry.pending_player.as_ref())
                .is_some_and(|p| p.queue_phase == LoginQueuePhase::UpdateSent)
            {
                out.push(binding.id);
            }
        }
    }

    pub fn active_auth_sessions(&self) -> Vec<SessionId> {
        let mut out = Vec::new();
        self.active_auth_sessions_into(&mut out);
        out
    }

    pub fn session_for_steam_id(&self, steam_id: u64) -> Option<SessionId> {
        self.admission_gate
            .active_request_for_steam_id(steam_id)
            .map(|req| req.session)
    }

    pub fn active_auth_request_details(&self, session: SessionId) -> Option<PendingAuthRequest> {
        self.admission_gate.active_request(session)
    }

    pub fn session_peer(&self, session: SessionId) -> Option<SocketAddr> {
        self.owner.sessions.peer(session)
    }

    pub fn is_session_admitted(&self, session: SessionId) -> bool {
        self.admission_gate.is_admitted(session)
    }

    pub fn pending_stage4_identity_summary(
        &self,
        session: SessionId,
    ) -> Option<(i32, u64, String, String)> {
        let player = self
            .owner
            .sessions
            .get(session)?
            .pending_player
            .as_ref()?;
        let ci = player.stage4.create_identity.as_ref()?;
        Some((ci.dpnid, ci.steam_id, ci.id.clone(), ci.name.clone()))
    }

    pub fn record_create_identity(
        &mut self,
        session: SessionId,
        mut msg: CreateIdentityMessage,
    ) -> Result<u64, AdmissionRejectReason> {
        let Some(req) = self.admission_gate.active_request(session) else {
            return Err(AdmissionRejectReason::UnknownOrStaleSession);
        };
        if msg.steam_id == 0 {
            msg.steam_id = req.expected_steam_id;
        } else if msg.steam_id != req.expected_steam_id {
            return Err(AdmissionRejectReason::SteamIdMismatch);
        }
        let Some(player) = self
            .owner
            .sessions
            .get_mut(session)
            .and_then(|entry| entry.pending_player.as_mut())
        else {
            return Err(AdmissionRejectReason::UnknownOrStaleSession);
        };
        if msg.dpnid == 0 {
            msg.dpnid = player.local_key as i32;
        }
        let steam_id = msg.steam_id;
        player.stage4.create_identity = Some(msg);
        Ok(steam_id)
    }

    pub fn record_client_state_transition(
        &mut self,
        session: SessionId,
        new_state: u32,
    ) -> Result<(u32, u32), ClientStateError> {
        let Some(player) = self
            .owner
            .sessions
            .get_mut(session)
            .and_then(|entry| entry.pending_player.as_mut())
        else {
            return Err(ClientStateError::UnknownOrStaleSession);
        };
        let old_state = player.stage4.client_state;
        if new_state == old_state {
            return Err(ClientStateError::DuplicateState(new_state));
        }
        if (new_state == 6 && old_state > 6) || (new_state >= 3 && new_state < old_state) {
            return Err(ClientStateError::RollbackRejected {
                current: old_state,
                requested: new_state,
            });
        }
        player.stage4.client_state = new_state;
        Ok((old_state, new_state))
    }

    pub fn try_send_stage4_identity_and_server_state<S: ReplySink>(
        &mut self,
        sink: &mut S,
        session: SessionId,
        server_state: u32,
        now_us: u64,
    ) -> Result<Option<(usize, u32)>, JoinChallengeOutputError<S::Error>> {
        use JoinChallengeOutputError as Error;
        if !self.admission_gate.is_admitted(session) {
            return Ok(None);
        }
        let Some(destination) = self.owner.sessions.peer(session) else {
            return Err(Error::PeerUnavailable);
        };
        let mut scratch = core::mem::take(&mut self.encode_scratch);
        scratch.clear();
        let encoded_res = {
            let Some(player) = self
                .owner
                .sessions
                .get(session)
                .and_then(|entry| entry.pending_player.as_ref())
            else {
                self.encode_scratch = scratch;
                return Err(Error::PeerUnavailable);
            };
            if player.stage4.identity_echo_sent {
                self.encode_scratch = scratch;
                return Ok(None);
            }
            let Some(ci) = player.stage4.create_identity.as_ref() else {
                self.encode_scratch = scratch;
                return Ok(None);
            };
            ci.encode_into(&mut scratch).map_err(|_| Error::InvalidPacket)
        };
        let ci_res = match encoded_res {
            Ok(()) => self.submit_reliable_game_message(session, destination, &scratch, now_us, sink),
            Err(err) => Err(err),
        };
        scratch.clear();
        self.encode_scratch = scratch;
        let ci_bytes = ci_res?;
        let ss_bytes =
            self.submit_reliable_from_scratch(session, destination, now_us, sink, |buf| {
                ServerStateMessage { server_state }.encode_into(buf);
                Ok(())
            })?;
        if let Some(player) = self
            .owner
            .sessions
            .get_mut(session)
            .and_then(|entry| entry.pending_player.as_mut())
        {
            player.stage4.identity_echo_sent = true;
        }
        Ok(Some((ci_bytes + ss_bytes, server_state)))
    }

    pub fn send_stage4_server_state<S: ReplySink>(
        &mut self,
        sink: &mut S,
        session: SessionId,
        server_state: u32,
        now_us: u64,
    ) -> Result<usize, JoinChallengeOutputError<S::Error>> {
        use JoinChallengeOutputError as Error;
        if !self.admission_gate.is_admitted(session) {
            return Err(Error::UnsupportedState);
        }
        let Some(destination) = self.owner.sessions.peer(session) else {
            return Err(Error::PeerUnavailable);
        };
        self.submit_reliable_from_scratch(session, destination, now_us, sink, |buf| {
            ServerStateMessage { server_state }.encode_into(buf);
            Ok(())
        })
    }

    pub fn send_stage4_mission_header_and_params<S: ReplySink>(
        &mut self,
        sink: &mut S,
        session: SessionId,
        header: &MissionHeaderMessage,
        params: &MissionParamsMessage,
        now_us: u64,
    ) -> Result<Option<usize>, JoinChallengeOutputError<S::Error>> {
        use JoinChallengeOutputError as Error;
        if !self.admission_gate.is_admitted(session) {
            return Err(Error::UnsupportedState);
        }
        let Some(destination) = self.owner.sessions.peer(session) else {
            return Err(Error::PeerUnavailable);
        };
        {
            let Some(player) = self
                .owner
                .sessions
                .get(session)
                .and_then(|entry| entry.pending_player.as_ref())
            else {
                return Err(Error::PeerUnavailable);
            };
            if player.stage4.mission_header_sent {
                return Ok(None);
            }
        }
        let h_bytes =
            self.submit_reliable_from_scratch(session, destination, now_us, sink, |buf| {
                header.encode_into(buf).map_err(|_| Error::InvalidPacket)
            })?;
        let p_bytes =
            self.submit_reliable_from_scratch(session, destination, now_us, sink, |buf| {
                params.encode_into(buf).map_err(|_| Error::InvalidPacket)
            })?;
        if let Some(player) = self
            .owner
            .sessions
            .get_mut(session)
            .and_then(|entry| entry.pending_player.as_mut())
        {
            player.stage4.mission_header_sent = true;
        }
        Ok(Some(h_bytes + p_bytes))
    }

    pub fn send_stage4_server_time<S: ReplySink>(
        &mut self,
        sink: &mut S,
        session: SessionId,
        server_time: &ServerTimeMessage,
        now_us: u64,
    ) -> Result<Option<usize>, JoinChallengeOutputError<S::Error>> {
        use JoinChallengeOutputError as Error;
        if !self.admission_gate.is_admitted(session) {
            return Err(Error::UnsupportedState);
        }
        let Some(destination) = self.owner.sessions.peer(session) else {
            return Err(Error::PeerUnavailable);
        };
        {
            let Some(player) = self
                .owner
                .sessions
                .get(session)
                .and_then(|entry| entry.pending_player.as_ref())
            else {
                return Err(Error::PeerUnavailable);
            };
            if player.stage4.server_time_sent {
                return Ok(None);
            }
        }
        let bytes =
            self.submit_reliable_from_scratch(session, destination, now_us, sink, |buf| {
                server_time.encode_into(buf).map_err(|_| Error::InvalidPacket)
            })?;
        if let Some(player) = self
            .owner
            .sessions
            .get_mut(session)
            .and_then(|entry| entry.pending_player.as_mut())
        {
            player.stage4.server_time_sent = true;
        }
        Ok(Some(bytes))
    }

    pub fn send_stage4_login_sequence<S: ReplySink>(
        &mut self,
        sink: &mut S,
        session: SessionId,
        status: &LoginStatusMessage,
        login_time: &LoginTimeMessage,
        preload: &LoginPreloadMessage,
        now_us: u64,
    ) -> Result<Option<usize>, JoinChallengeOutputError<S::Error>> {
        use JoinChallengeOutputError as Error;
        if !self.admission_gate.is_admitted(session) {
            return Err(Error::UnsupportedState);
        }
        let Some(destination) = self.owner.sessions.peer(session) else {
            return Err(Error::PeerUnavailable);
        };
        {
            let Some(player) = self
                .owner
                .sessions
                .get(session)
                .and_then(|entry| entry.pending_player.as_ref())
            else {
                return Err(Error::PeerUnavailable);
            };
            if player.stage4.login_preload_sent {
                return Ok(None);
            }
        }
        let b1 = self.submit_reliable_from_scratch(session, destination, now_us, sink, |buf| {
            status.encode_into(buf).map_err(|_| Error::InvalidPacket)
        })?;
        let b2 = self.submit_reliable_from_scratch(session, destination, now_us, sink, |buf| {
            login_time.encode_into(buf).map_err(|_| Error::InvalidPacket)
        })?;
        let b3 = self.submit_reliable_from_scratch(session, destination, now_us, sink, |buf| {
            preload.encode_into(buf).map_err(|_| Error::InvalidPacket)
        })?;
        if let Some(player) = self
            .owner
            .sessions
            .get_mut(session)
            .and_then(|entry| entry.pending_player.as_mut())
        {
            player.stage4.login_data_received = true;
            player.stage4.login_preload_sent = true;
        }
        Ok(Some(b1 + b2 + b3))
    }

    pub fn stage4_client_state(&self, session: SessionId) -> Option<u32> {
        self.owner
            .sessions
            .get(session)
            .and_then(|entry| entry.pending_player.as_ref())
            .map(|player| player.stage4.client_state)
    }

    pub fn is_stage4_world_entered(&self, session: SessionId) -> bool {
        self.owner
            .sessions
            .get(session)
            .and_then(|entry| entry.pending_player.as_ref())
            .is_some_and(|player| player.stage4.world_entered)
    }

    pub fn mark_stage4_world_entered(
        &mut self,
        session: SessionId,
        server_state: u32,
    ) -> Result<bool, ClientStateError> {
        if !self.admission_gate.is_admitted(session) {
            return Err(ClientStateError::NotAdmitted);
        }
        if !(4..=10).contains(&server_state) {
            return Err(ClientStateError::InvalidServerState {
                expected: 4,
                actual: server_state,
            });
        }
        let Some(player) = self
            .owner
            .sessions
            .get_mut(session)
            .and_then(|entry| entry.pending_player.as_mut())
        else {
            return Err(ClientStateError::UnknownOrStaleSession);
        };
        let first = !player.stage4.world_entered;
        player.stage4.world_entered = true;
        Ok(first)
    }

    /// Drain any raw `SegmentedData` payloads captured for this session.
    pub fn drain_raw_segmented_frames(&mut self, session: SessionId) -> Vec<Vec<u8>> {
        let Some(player) = self
            .owner
            .sessions
            .get_mut(session)
            .and_then(|entry| entry.pending_player.as_mut())
        else {
            return Vec::new();
        };
        player.pending_raw_segmented_frames.drain(..).collect()
    }

    /// Returns `(overflow_drops, retry_exhausted_drops)` for a session's reliable queue.
    pub fn reliable_drop_counters(&self, session: SessionId) -> Option<(u64, u64)> {
        self.owner
            .sessions
            .get(session)
            .and_then(|entry| entry.pending_player.as_ref())
            .map(|player| {
                (
                    player.channel.reliable_overflow_drops,
                    player.channel.reliable_retry_exhausted_drops,
                )
            })
    }

    /// Retransmit due unacknowledged reliable frames (`0x8000`) or emit a `0x0040`
    /// channel-control ACK for unacknowledged inbound reliable frames.
    pub fn process_channel_timers<S: ReplySink>(
        &mut self,
        sink: &mut S,
    ) -> Result<Option<RawSendOutcome>, JoinChallengeOutputError<S::Error>> {
        let now_us = self.elapsed_us();
        self.process_channel_timers_at(sink, now_us)
    }

    pub fn process_channel_timers_at<S: ReplySink>(
        &mut self,
        sink: &mut S,
        now_us: u64,
    ) -> Result<Option<RawSendOutcome>, JoinChallengeOutputError<S::Error>> {
        use JoinChallengeOutputError as Error;
        if self.owner.miss_poison().is_some() {
            return Err(Error::UnsupportedState);
        }
        let mut candidates = core::mem::take(&mut self.timer_candidates_scratch);
        let res = self.process_channel_timers_inner(&mut candidates, sink, now_us);
        candidates.clear();
        self.timer_candidates_scratch = candidates;
        res
    }

    fn process_channel_timers_inner<S: ReplySink>(
        &mut self,
        candidates: &mut Vec<(SessionId, SocketAddr)>,
        sink: &mut S,
        now_us: u64,
    ) -> Result<Option<RawSendOutcome>, JoinChallengeOutputError<S::Error>> {
        use JoinChallengeOutputError as Error;
        candidates.clear();
        for binding in &self.owner.bindings.established {
            let Some(peer) = self.owner.sessions.peer(binding.id) else {
                continue;
            };
            let Some(player) = self
                .owner
                .sessions
                .get(binding.id)
                .and_then(|entry| entry.pending_player.as_ref())
            else {
                continue;
            };
            let ch = &player.channel;
            let needs_keepalive = player.stage4.client_state >= 6
                && now_us.saturating_sub(ch.last_tx_us) >= KEEPALIVE_INTERVAL_US;
            if !ch.extended_ack_pending
                && ch.rx_reliable_pending == 0
                && !needs_keepalive
                && !ch.has_due_retransmit_readonly(now_us)
            {
                continue;
            }
            candidates.push((binding.id, peer));
        }

        if candidates.is_empty() {
            return Ok(None);
        }

        let mut sent_count = 0usize;
        let mut last_outcome = None;

        'sessions: for &(session, destination) in candidates.iter() {
            let mut custody_verified = false;
            let occupied_snapshot = {
                let Some(player) = self
                    .owner
                    .sessions
                    .get(session)
                    .and_then(|entry| entry.pending_player.as_ref())
                else {
                    continue 'sessions;
                };
                if player.channel.unacked_count == 0 {
                    [0u64; RELIABLE_MASK_WORDS]
                } else {
                    player.channel.occupied_mask
                }
            };

            let mut touched_unacked = false;
            for w in 0..RELIABLE_MASK_WORDS {
                let mut bits = occupied_snapshot[w];
                while bits != 0 {
                    if sent_count >= MAX_CHANNEL_TIMER_FRAMES_PER_TICK {
                        break 'sessions;
                    }
                    let tz = bits.trailing_zeros() as usize;
                    bits &= bits - 1;
                    let slot_idx = (w << 6) | tz;

                    let due_check = {
                        let Some(player) = self
                            .owner
                            .sessions
                            .get_mut(session)
                            .and_then(|entry| entry.pending_player.as_mut())
                        else {
                            continue 'sessions;
                        };
                        if player.channel.unacked_count == 0
                            || !player.channel.is_slot_occupied(slot_idx)
                        {
                            continue;
                        }
                        let rec = &player.channel.unacked_reliable[slot_idx];
                        let is_due = rec.fast_retransmit_due
                            || now_us.saturating_sub(rec.sent_at_us) >= rec.rto_us;
                        if !is_due {
                            continue;
                        }
                        if rec.retries >= MAX_RELIABLE_RETRIES {
                            player.channel.clear_slot(slot_idx);
                            player.channel.reliable_retry_exhausted_drops = player
                                .channel
                                .reliable_retry_exhausted_drops
                                .saturating_add(1);
                            self.telemetry.reliable_retry_exhausted_drops = self
                                .telemetry
                                .reliable_retry_exhausted_drops
                                .saturating_add(1);
                            touched_unacked = true;
                            continue;
                        }
                        (rec.fast_retransmit_due, 24 + rec.payload.len() + 2 + 40)
                    };
                    let (was_fast, expected_wire_len) = due_check;

                    if !custody_verified {
                        if self
                            .owner
                            .established_for_source(destination)
                            .map(|(_, id)| id)
                            != Some(session)
                            || self.owner.sessions.peer(session) != Some(destination)
                        {
                            return Err(Error::PeerUnavailable);
                        }
                        custody_verified = true;
                    }

                    let outcome = {
                        let entry = self
                            .owner
                            .sessions
                            .get_mut(session)
                            .ok_or(Error::PeerUnavailable)?;
                        let record = &mut entry.record;
                        let player = entry.pending_player.as_mut().ok_or(Error::PeerUnavailable)?;
                        let rec = &player.channel.unacked_reliable[slot_idx];
                        let (ack, history) = player.channel.outbound_ack_and_history(rec.flags);
                        Self::seal_channel_frame_in_place(
                            record,
                            &mut self.send_wire_scratch,
                            destination,
                            rec.flags,
                            rec.sequence,
                            ack,
                            history,
                            &rec.payload,
                            sink,
                            &mut self.telemetry,
                        )?
                    };
                    if outcome
                        != (RawSendOutcome::Positive {
                            bytes: expected_wire_len,
                        })
                    {
                        return Err(Error::IncompleteSubmit(outcome));
                    }
                    if let Some(player) = self
                        .owner
                        .sessions
                        .get_mut(session)
                        .and_then(|entry| entry.pending_player.as_mut())
                    {
                        if player.channel.is_slot_occupied(slot_idx) {
                            let rec = &mut player.channel.unacked_reliable[slot_idx];
                            let old_due = rec.due_us();
                            rec.retries = rec.retries.saturating_add(1);
                            rec.sent_at_us = now_us;
                            if was_fast {
                                rec.fast_retransmit_due = false;
                                rec.fast_retransmitted = true;
                                player.channel.clear_slot_fast(slot_idx);
                            } else {
                                rec.rto_us = rec.rto_us.saturating_mul(2).min(MAX_RTO_US);
                            }
                            let new_due = player.channel.unacked_reliable[slot_idx].due_us();
                            if new_due < player.channel.earliest_due_us {
                                player.channel.earliest_due_us = new_due;
                            } else if old_due <= player.channel.earliest_due_us {
                                player.channel.earliest_due_dirty = true;
                            }
                            touched_unacked = true;
                        }
                        player.channel.rx_reliable_pending = 0;
                        player.channel.last_tx_us = now_us;
                    }
                    last_outcome = Some(outcome);
                    sent_count += 1;
                }
            }

            if touched_unacked
                && let Some(player) = self
                    .owner
                    .sessions
                    .get_mut(session)
                    .and_then(|entry| entry.pending_player.as_mut())
                && player.channel.earliest_due_dirty
            {
                player.channel.recompute_earliest_due();
            }

            if sent_count >= MAX_CHANNEL_TIMER_FRAMES_PER_TICK {
                break;
            }

            let mut feedback = [0; MAX_LOCAL_ACK_LEN];
            let pending_ack = {
                let Some(player) = self
                    .owner
                    .sessions
                    .get(session)
                    .and_then(|entry| entry.pending_player.as_ref())
                else {
                    continue;
                };
                let needs_keepalive = player.stage4.client_state >= 6
                    && now_us.saturating_sub(player.channel.last_tx_us) >= KEEPALIVE_INTERVAL_US;
                (player.channel.rx_reliable_pending > 0
                    || player.channel.extended_ack_pending
                    || needs_keepalive)
                    .then(|| {
                        (
                            player.channel.next_sequence,
                            player
                                .channel
                                .outbound_ack_and_history(FLAG_CHANNEL_CONTROL),
                            if player.channel.extended_ack {
                                player
                                    .channel
                                    .rx
                                    .encode_into(player.channel.rx_bandwidth_bps, &mut feedback)
                                    .expect("fixed feedback buffer has room for all history words")
                            } else {
                                0
                            },
                        )
                    })
            };
            if let Some((seq, (ack, history), length)) = pending_ack {
                let payload = &feedback[..length];
                let outcome = self.submit_protected_channel_frame(
                    session,
                    destination,
                    FLAG_CHANNEL_CONTROL,
                    seq,
                    ack,
                    history,
                    payload,
                    sink,
                )?;
                if outcome
                    != (RawSendOutcome::Positive {
                        bytes: CONTROL_HEADER_WIRE_LEN + payload.len(),
                    })
                {
                    return Err(Error::IncompleteSubmit(outcome));
                }
                if let Some(player) = self
                    .owner
                    .sessions
                    .get_mut(session)
                    .and_then(|entry| entry.pending_player.as_mut())
                {
                    player.channel.advance_next_sequence();
                    player.channel.rx_reliable_pending = 0;
                    player.channel.extended_ack_pending = false;
                    player.channel.last_tx_us = now_us;
                }
                last_outcome = Some(outcome);
                sent_count += 1;
            }
        }
        Ok(last_outcome)
    }

    /// Server-initiated disconnect preparation (`0x777814a1`, urgent `0x4001`),
    /// binding a completion token to `(local_key, SessionId)`. Inbound client
    /// datagrams must never invoke disconnect completion directly.
    pub fn enqueue_server_disconnect(
        &mut self,
        session: SessionId,
        reason: u32,
    ) -> Result<DisconnectCompletionToken, JoinChallengeOutputError<()>> {
        use JoinChallengeOutputError as Error;

        let Some(peer) = self.owner.sessions.peer(session) else {
            return Err(Error::PeerUnavailable);
        };
        if self.owner.established_for_source(peer).map(|(_, id)| id) != Some(session) {
            return Err(Error::PeerUnavailable);
        }
        let player = self
            .owner
            .sessions
            .get_mut(session)
            .and_then(|entry| entry.pending_player.as_mut())
            .ok_or(Error::PeerUnavailable)?;
        let token = DisconnectCompletionToken {
            session,
            local_key: player.local_key,
            reason,
        };
        player.pending_disconnect = Some(token);
        Ok(token)
    }

    /// Complete a server-initiated disconnect only when `(local_key, session_id)`
    /// still matches the active generation and pending disconnect token.
    pub fn complete_server_disconnect(
        &mut self,
        token: DisconnectCompletionToken,
        send_result: DisconnectSendResult,
    ) -> DisconnectCompletionOutcome {
        let matches_current = self
            .owner
            .sessions
            .get(token.session)
            .and_then(|entry| entry.pending_player.as_ref())
            .is_some_and(|player| {
                player.local_key == token.local_key && player.pending_disconnect == Some(token)
            });
        if !matches_current {
            return DisconnectCompletionOutcome::RejectedStaleOrMismatched { token, send_result };
        }
        let _ = self.remove(token.session);
        DisconnectCompletionOutcome::Retired { token, send_result }
    }

    /// Enqueue `0x777814a1` (`0x4001`), attempt outbound `sendto`, and execute
    /// generation-checked disconnect completion afterward.
    pub fn dispatch_server_disconnect<S: ReplySink>(
        &mut self,
        session: SessionId,
        reason: u32,
        sink: &mut S,
    ) -> Result<DisconnectCompletionOutcome, JoinChallengeOutputError<()>> {
        let token = self.enqueue_server_disconnect(session, reason)?;
        let Some(destination) = self.owner.sessions.peer(session) else {
            return Err(JoinChallengeOutputError::PeerUnavailable);
        };
        let Some((seq, ack, history)) = self
            .owner
            .sessions
            .get(session)
            .and_then(|entry| entry.pending_player.as_ref())
            .map(|player| {
                let (ack, history) = player
                    .channel
                    .outbound_ack_and_history(FLAG_URGENT | FLAG_APP_PAYLOAD);
                (player.channel.next_sequence, ack, history)
            })
        else {
            return Err(JoinChallengeOutputError::PeerUnavailable);
        };
        let payload = DISCONNECT_CONTROL_ID.to_le_bytes();
        let send_result = match self.submit_protected_channel_frame(
            session,
            destination,
            FLAG_URGENT | FLAG_APP_PAYLOAD,
            seq,
            ack,
            history,
            &payload,
            sink,
        ) {
            Ok(RawSendOutcome::Positive { bytes }) => {
                if let Some(player) = self
                    .owner
                    .sessions
                    .get_mut(session)
                    .and_then(|entry| entry.pending_player.as_mut())
                {
                    player.channel.advance_next_sequence();
                    player.channel.rx_reliable_pending = 0;
                }
                DisconnectSendResult::Dispatched { bytes }
            }
            Ok(RawSendOutcome::WouldBlock) => DisconnectSendResult::WouldBlock,
            Err(_) => DisconnectSendResult::SendFailed,
        };
        Ok(self.complete_server_disconnect(token, send_result))
    }

    fn reply_to_join_challenge<R: ReplySink, C: ProcessedServices>(
        &mut self,
        source: SocketAddr,
        request: &[u8],
        context: ServiceContext,
        crypto: &mut WindowsHandshakeCrypto<'_>,
        services: &mut C,
        sink: &mut R,
    ) -> Result<Option<RawSendOutcome>, JoinChallengeOutputError<R::Error>> {
        use JoinChallengeOutputError as Error;

        let receive = context.input.receive;
        let selected = if receive.local.path == LocalReceivePath::KnownTransformed
            && receive.transform_status == Some(0)
        {
            receive.selected
        } else if let InputContinuation::Pending(PendingDispatchOutcome {
            status: 0,
            session: Some(session),
            created: false,
        }) = context.input.continuation
            && let Some(handler) = context.handler.filter(|handler| handler.kind == 2)
        {
            // State four only publishes kind 2 after successful protected
            // decoding and promotion. Its plaintext can be the first BBBA.
            Some((
                EstablishedAssociation(handler.metadata.association as u16),
                session,
            ))
        } else {
            None
        };
        let Some((_, session)) = selected else {
            return Ok(None);
        };
        let Some(payload) = request.get(24..) else {
            return Ok(None);
        };
        let Ok(ClientControlPayload::Idbbba1564(fields)) = ClientControlPayload::decode(payload)
        else {
            return Ok(None);
        };
        let flags = u16::from_le_bytes([request[2], request[3]]);
        if flags & 3 != 1 || fields.word_at_4() != u32::from_le_bytes(*b"DayZ") {
            return Ok(None);
        }
        if self.owner.established_for_source(source) != selected
            || self.owner.sessions.peer(session) != Some(source)
        {
            return Err(Error::PeerUnavailable);
        }
        let entry = self
            .owner
            .sessions
            .get_mut(session)
            .ok_or(Error::PeerUnavailable)?;
        if !matches!(entry.record.state, 5 | 6) {
            return Err(Error::UnsupportedState);
        }
        if entry.record.key.is_none() {
            return Err(Error::MissingKey);
        }
        let now = Instant::now();
        let (challenge, expires) = match entry.join_challenge {
            Some((value, expiry)) if now < expiry => (value, expiry),
            _ => {
                let value = crypto
                    .new_join_challenge()
                    .ok_or(Error::ChallengeUnavailable)?;
                (value, now + Duration::from_secs(8))
            }
        };
        let mut payload = [0; 8];
        payload[..4].copy_from_slice(&0xa5a4_8965_u32.to_le_bytes());
        payload[4..].copy_from_slice(&challenge.get().to_le_bytes());
        let Some(packet) = services.prepare_join_challenge(source, request, context, &payload)
        else {
            return Ok(None);
        };
        let bytes = packet.bytes();
        if bytes.get(24..) != Some(payload.as_slice())
            || u16::from_le_bytes([bytes[2], bytes[3]]) & 0x4801 != 0x4801
        {
            return Err(Error::InvalidPacket);
        }
        entry.join_challenge = Some((challenge, expires));
        self.submit_join_challenge(session, source, packet, sink)
            .map(Some)
    }

    #[cfg(test)]
    fn check_join_request(
        &mut self,
        source: SocketAddr,
        frame: &[u8],
        context: ServiceContext,
        compatibility: JoinCompatibility,
        now: Instant,
    ) -> Result<Option<(SessionId, u32)>, JoinRequestError> {
        self.check_join_request_opt(source, frame, context, compatibility, Some(now))
    }

    fn check_join_request_opt(
        &mut self,
        source: SocketAddr,
        frame: &[u8],
        context: ServiceContext,
        compatibility: JoinCompatibility,
        now: Option<Instant>,
    ) -> Result<Option<(SessionId, u32)>, JoinRequestError> {
        let Some(payload) = frame.get(24..) else {
            return Ok(None);
        };
        if !payload.starts_with(&0xccca_5e62_u32.to_le_bytes()) {
            return Ok(None);
        }
        let Ok(ClientControlPayload::Idccca5e62(fields)) = ClientControlPayload::decode(payload)
        else {
            return Err(JoinRequestError::InvalidPayload);
        };
        let receive = context.input.receive;
        if receive.local.path != LocalReceivePath::KnownTransformed
            || receive.transform_status != Some(0)
        {
            return Err(JoinRequestError::Unprotected);
        }
        let flags = u16::from_le_bytes([frame[2], frame[3]]);
        if flags & 3 != 1 {
            return Err(JoinRequestError::InvalidFlags);
        }
        let Some((_, session)) = receive.selected else {
            return Err(JoinRequestError::PeerUnavailable);
        };
        if self.owner.established_for_source(source) != receive.selected
            || self.owner.sessions.peer(session) != Some(source)
        {
            return Err(JoinRequestError::PeerUnavailable);
        }
        let entry = self
            .owner
            .sessions
            .get_mut(session)
            .ok_or(JoinRequestError::PeerUnavailable)?;
        let (challenge, expires) = match entry.join_challenge {
            Some(pair) => pair,
            None => {
                // Idempotent UDP retry: if `pending_player` is already created and the
                // client retransmits the previously accepted challenge, allow re-sending 0xaaa51a7e.
                if entry.pending_player.is_some()
                    && entry
                        .last_accepted_join_challenge
                        .is_some_and(|(ch, w)| {
                            ch.get() == fields.word_at_101() && w == fields.word_at_fb()
                        })
                {
                    return Ok(Some((session, fields.word_at_fb())));
                }
                return Err(JoinRequestError::ChallengeMissing);
            }
        };
        if now.unwrap_or_else(Instant::now) >= expires {
            entry.join_challenge = None;
            return Err(JoinRequestError::ChallengeExpired);
        }
        if fields.word_at_101() != challenge.get() {
            return Err(JoinRequestError::ChallengeMismatch);
        }
        // R90 removes the matching record before the comparison and sign gates.
        entry.join_challenge = None;
        entry.last_accepted_join_challenge = Some((challenge, fields.word_at_fb()));
        if fields.word_at_4() != u32::from_le_bytes(*b"DayZ") {
            return Err(JoinRequestError::TagMismatch);
        }
        if fields.word_at_fb().wrapping_sub(20) & 0x8000_0000 != 0 {
            return Err(JoinRequestError::SignGate);
        }
        // The captured stock configuration enforces the build comparison.
        let word = |offset| {
            u32::from_le_bytes(fields.raw()[offset..offset + 4].try_into().unwrap())
        };
        if word(0xf5) != compatibility.required_build
            || (word(0xe5) as i32) < compatibility.minimum_word_e5
            || (word(0xe9) as i32) > compatibility.maximum_word_e9
        {
            return Err(JoinRequestError::IncompatibleBuild);
        }
        if !self.server_password.is_empty() {
            let expected = self.server_password.as_bytes();
            if expected.len() > 40 {
                return Err(JoinRequestError::WrongPassword);
            }
            let raw_pw = fields.password_bytes();
            let nul_pos = raw_pw.iter().position(|&b| b == 0).unwrap_or(raw_pw.len());
            let supplied = &raw_pw[..nul_pos];
            let mut diff = supplied.len() ^ expected.len();
            for i in 0..expected.len() {
                let b = supplied.get(i).copied().unwrap_or(0);
                diff |= usize::from(b ^ expected[i]);
            }
            if diff != 0 {
                return Err(JoinRequestError::WrongPassword);
            }
        }
        Ok(Some((session, fields.word_at_fb())))
    }

    fn prepare_idempotent_join_reply(
        &mut self,
        session: SessionId,
    ) -> Result<(PacketBuffer, [u8; 12]), JoinRequestError> {
        let player = self
            .owner
            .sessions
            .get_mut(session)
            .and_then(|entry| entry.pending_player.as_mut())
            .ok_or(JoinRequestError::PeerUnavailable)?;
        let mut payload = [0; 12];
        payload[..4].copy_from_slice(&0xaaa5_1a7e_u32.to_le_bytes());
        payload[8..].copy_from_slice(&player.local_key.to_le_bytes());
        let mut packet = PacketBuffer::try_new(payload.len(), 24 + payload.len())
            .map_err(|_| JoinRequestError::ReplyPacketUnavailable)?;
        packet
            .set_outbound_payload(&payload)
            .map_err(|_| JoinRequestError::ReplyPacketUnavailable)?;
        packet.apply_outbound_flags(u16::MAX, 0xc001);
        let (ack, history) = player.channel.outbound_ack_and_history(0xc001);
        packet.set_outbound_channel_state(player.channel.next_sequence, ack, history);
        player.channel.advance_next_sequence();
        Ok((packet, payload))
    }

    fn prepare_pending_player(
        &mut self,
        session: SessionId,
        preferred_key: u32,
        now_us: u64,
    ) -> Result<(PacketBuffer, [u8; 12]), JoinRequestError> {
        if self.auth_queue.waiting.len()
            >= self
                .auth_queue
                .max_waiting
                .saturating_add(self.available_auth_slots())
        {
            return Err(JoinRequestError::AuthQueueFull);
        }
        if self
            .owner
            .sessions
            .get(session)
            .ok_or(JoinRequestError::PeerUnavailable)?
            .pending_player
            .is_some()
        {
            return Err(JoinRequestError::AlreadyPending);
        }
        let key_span = u32::try_from(self.owner.sessions.capacity().max(12)).unwrap_or(12);
        let local_key = (0..key_span)
            .filter_map(|offset| preferred_key.checked_add(offset))
            .take_while(|key| i32::try_from(*key).is_ok())
            .find(|candidate| {
                !self.owner.bindings.established.iter().any(|binding| {
                    self.owner
                        .sessions
                        .get(binding.id)
                        .and_then(|entry| entry.pending_player.as_ref())
                        .is_some_and(|player| player.local_key == *candidate)
                })
            })
            .ok_or(JoinRequestError::LocalKeyUnavailable)?;

        let mut player = PendingPlayer {
            local_key,
            // Fresh Basic Attach state from the server's matched path.
            channel: MatchedJoinChannel::new(now_us),
            queue_phase: LoginQueuePhase::Waiting,
            reported_position: None,
            login_progress: LoginProgress::State,
            pending_disconnect: None,
            ticket_reassembler: AuthTicketReassembler::new(),
            segmented_rx: SegmentedDataReceiver::new(),
            pending_raw_segmented_frames: VecDeque::new(),
            split_rx_normal: SplitReassemblyBuffer::default(),
            split_rx_urgent: SplitReassemblyBuffer::default(),
            stage4: PendingPlayerStage4::default(),
            rate_limiter: RpcRateLimiter::new(self.rate_limit_policy),
        };
        let mut payload = [0; 12];
        payload[..4].copy_from_slice(&0xaaa5_1a7e_u32.to_le_bytes());
        payload[8..].copy_from_slice(&local_key.to_le_bytes());
        let mut packet = PacketBuffer::try_new(payload.len(), 24 + payload.len())
            .map_err(|_| JoinRequestError::ReplyPacketUnavailable)?;
        packet
            .set_outbound_payload(&payload)
            .map_err(|_| JoinRequestError::ReplyPacketUnavailable)?;
        packet.apply_outbound_flags(u16::MAX, 0xc001);
        let (ack, history) = player.channel.outbound_ack_and_history(0xc001);
        packet.set_outbound_channel_state(player.channel.next_sequence, ack, history);
        player.channel.advance_next_sequence();
        self.owner
            .sessions
            .get_mut(session)
            .ok_or(JoinRequestError::PeerUnavailable)?
            .pending_player = Some(player);
        self.auth_queue.waiting.push_back(session);
        Ok((packet, payload))
    }

    fn handle_pending_channel_frame<R: ReplySink>(
        &mut self,
        source: SocketAddr,
        frame: &[u8],
        context: ServiceContext,
        now_us: u64,
        fixed_delay_us: Option<u32>,
        sink: &mut R,
    ) -> Result<
        Option<(
            MatchedControlHeader,
            MatchedControlDisposition,
            Option<RawSendOutcome>,
        )>,
        PendingChannelFailure<R::Error>,
    > {
        let Some(header) = MatchedControlHeader::decode(frame) else {
            return Ok(None);
        };
        let receive = context.input.receive;
        if receive.local.path != LocalReceivePath::KnownTransformed
            || receive.transform_status != Some(0)
        {
            return Ok(None);
        }
        let Some((_, session)) = receive.selected else {
            return Ok(None);
        };
        if self.owner.established_for_source(source) != receive.selected
            || self.owner.sessions.peer(session) != Some(source)
        {
            return Ok(None);
        }
        let Some(player) = self
            .owner
            .sessions
            .get_mut(session)
            .and_then(|entry| entry.pending_player.as_mut())
        else {
            return Ok(None);
        };

        // Reject malformed control blocks before they can acknowledge data,
        // advance the receive window, or refresh the inactivity clock.
        let payload = &frame[24..];
        let extension = if header.flags & (FLAG_CHANNEL_CONTROL | FLAG_BYPASS_CONTROL)
            == FLAG_CHANNEL_CONTROL
            && !payload.is_empty()
            && (payload.starts_with(&EXTENDED_ACK_CONTROL_ID.to_le_bytes())
                || EXTENDED_ACK_CONTROL_ID.to_le_bytes().starts_with(payload))
        {
            Some(
                ExtendedAck::decode(payload).ok_or(PendingChannelFailure::Request(
                    JoinRequestError::InvalidExtendedAck,
                ))?,
            )
        } else {
            None
        };

        // 1. Duplicate / below-floor sequence gate: drop without refreshing
        //    last_verified_recv_us, updating ack/RTT state, or replying 0x0400.
        if player.channel.is_duplicate_or_below_floor(header.sequence) {
            // The prior ACK may have been lost. Repeat feedback only for a
            // known reliable sequence, without delivering its payload twice.
            if header.flags & (FLAG_RELIABLE | FLAG_BYPASS_CONTROL) == FLAG_RELIABLE
                && player.channel.rx.contains(header.sequence)
                && player
                    .channel
                    .rx
                    .offset(header.sequence)
                    .is_some_and(|k| k < player.channel.receive_width())
            {
                player.channel.schedule_ack();
            }
            return Ok(Some((
                header,
                MatchedControlDisposition::DuplicateOrBelowFloorDropped,
                None,
            )));
        }

        // 2. 0x1000 control bypass: skip +0x1eb0, ACK/history, 0x0200, and 0x0040.
        if header.flags & FLAG_BYPASS_CONTROL != 0 {
            if header.payload_length == 0 {
                return Ok(Some((
                    header,
                    MatchedControlDisposition::BypassControlDropped,
                    None,
                )));
            }
            return Ok(None);
        }

        // Opt in only on this verified session generation. Ordinary peers
        // continue to receive the original 24-byte control header.
        player.channel.extended_ack |= extension.is_some();
        // Include the encrypted datagram footer and authentication overhead.
        player
            .channel
            .sample_receive_rate(frame.len() + 2 + 40, now_us);
        player
            .channel
            .record_rx(header.sequence, header.flags, now_us);
        let acked = player
            .channel
            .process_inbound_acks(header, extension, now_us);
        if acked > 0 {
            self.telemetry.reliable_packets_acked =
                self.telemetry.reliable_packets_acked.saturating_add(acked);
        }

        // 4. Reply-required (0x0200 -> 0x0400) vs channel-state-only update.
        if header.requests_control_ack() {
            let reply_seq = player.channel.next_sequence;
            let history32 = player.channel.rx_history32_ending_at(header.sequence);
            let delay_us = fixed_delay_us.unwrap_or_else(|| {
                u32::try_from(self.elapsed_us().saturating_sub(now_us)).unwrap_or(u32::MAX)
            });
            let split_history = u64::from(history32) | (u64::from(delay_us) << 32);
            let outcome = self
                .submit_protected_channel_frame(
                    session,
                    source,
                    FLAG_RTT_ECHO_ACK,
                    reply_seq,
                    header.sequence,
                    split_history,
                    &[],
                    sink,
                )
                .map_err(PendingChannelFailure::Reply)?;
            if outcome
                != (RawSendOutcome::Positive {
                    bytes: CONTROL_HEADER_WIRE_LEN,
                })
            {
                return Err(PendingChannelFailure::Reply(
                    JoinChallengeOutputError::IncompleteSubmit(outcome),
                ));
            }
            if let Some(player) = self
                .owner
                .sessions
                .get_mut(session)
                .and_then(|entry| entry.pending_player.as_mut())
            {
                player.channel.advance_next_sequence();
                player.channel.rx_reliable_pending = 0;
                player.channel.last_tx_us = now_us;
            }
            if header.payload_length == 0 || extension.is_some() {
                return Ok(Some((
                    header,
                    MatchedControlDisposition::RttEchoReplied,
                    Some(outcome),
                )));
            }
            return Ok(None);
        }

        if header.payload_length == 0 || (header.flags & FLAG_CHANNEL_CONTROL) != 0 {
            return Ok(Some((
                header,
                MatchedControlDisposition::ChannelStateUpdated,
                None,
            )));
        }

        Ok(None)
    }

    fn verified_pending_session(
        &self,
        source: SocketAddr,
        context: ServiceContext,
    ) -> Result<SessionId, JoinRequestError> {
        let receive = context.input.receive;
        if receive.local.path != LocalReceivePath::KnownTransformed
            || receive.transform_status != Some(0)
        {
            return Err(JoinRequestError::Unprotected);
        }
        let Some((_, session)) = receive.selected else {
            return Err(JoinRequestError::PeerUnavailable);
        };
        if self.owner.established_for_source(source) != receive.selected
            || self.owner.sessions.peer(session) != Some(source)
            || !self
                .owner
                .sessions
                .get(session)
                .is_some_and(|entry| entry.pending_player.is_some())
        {
            return Err(JoinRequestError::PeerUnavailable);
        }
        Ok(session)
    }

    fn push_pending_ticket_fragment<'a>(
        &mut self,
        source: SocketAddr,
        frame: &'a [u8],
        context: ServiceContext,
    ) -> Result<Option<(SessionId, AuthTicketFragment<'a>, TicketAssemblyStatus)>, JoinRequestError>
    {
        let Some(payload) = frame.get(24..) else {
            return Ok(None);
        };
        if !payload.starts_with(&MAGIC_AUTH_PLAYER.to_le_bytes()) {
            return Ok(None);
        }
        let session = self.verified_pending_session(source, context)?;
        let flags = u16::from_le_bytes([frame[2], frame[3]]);
        let fragment = AuthTicketFragment::decode(flags, payload)
            .map_err(|_| JoinRequestError::InvalidTicketFragment)?;
        let player = self
            .owner
            .sessions
            .get_mut(session)
            .and_then(|entry| entry.pending_player.as_mut())
            .ok_or(JoinRequestError::PeerUnavailable)?;
        let status = player
            .ticket_reassembler
            .push(fragment)
            .map_err(|_| JoinRequestError::InvalidTicketFragment)?;
        Ok(Some((session, fragment, status)))
    }

    fn reject_pending_ticket(
        &mut self,
        source: SocketAddr,
        frame: &[u8],
        context: ServiceContext,
    ) -> Result<(), JoinRequestError> {
        if self
            .push_pending_ticket_fragment(source, frame, context)?
            .is_some()
        {
            // Ticket bytes stay sealed inside PendingPlayer. Only a verified Steam
            // identity followed by content checks may advance this player.
            return Err(JoinRequestError::SteamVerificationUnavailable);
        }
        Ok(())
    }

    fn handle_pending_ticket_auth(
        &mut self,
        source: SocketAddr,
        frame: &[u8],
        context: ServiceContext,
    ) -> Result<Option<OutputDisposition>, JoinRequestError> {
        let Some((session, fragment, status)) =
            self.push_pending_ticket_fragment(source, frame, context)?
        else {
            return Ok(None);
        };
        match status {
            TicketAssemblyStatus::Pending { .. } => Ok(Some(OutputDisposition::AuthTicketFragment {
                offset: fragment.frag_offset,
                len: fragment.frag_len,
                mask: fragment.frag_mask,
                complete: false,
            })),
            TicketAssemblyStatus::AlreadyComplete { .. } => {
                Ok(Some(OutputDisposition::AuthTicketFragment {
                    offset: fragment.frag_offset,
                    len: fragment.frag_len,
                    mask: fragment.frag_mask,
                    complete: true,
                }))
            }
            TicketAssemblyStatus::Completed { aux_len, .. } => {
                let (expected_steam_id, ticket) = {
                    let player = self
                        .owner
                        .sessions
                        .get_mut(session)
                        .and_then(|entry| entry.pending_player.as_mut())
                        .ok_or(JoinRequestError::PeerUnavailable)?;
                    let parsed = player
                        .ticket_reassembler
                        .completed_record()
                        .ok_or(JoinRequestError::InvalidTicketFragment)?
                        .map_err(|_| JoinRequestError::InvalidTicketFragment)?;
                    let steam_id = parse_aux_steam_id(parsed.aux())
                        .ok_or(JoinRequestError::InvalidTicketFragment)?;
                    let ticket = ZeroizingTicket::new(parsed.ticket().to_vec());
                    player.ticket_reassembler.clear_sensitive_bytes();
                    (steam_id, ticket)
                };
                let request = self.open_auth_request(session, expected_steam_id).map_err(
                    |err| match err {
                        AdmissionOpenError::InvalidSteamId => {
                            JoinRequestError::InvalidTicketFragment
                        }
                        AdmissionOpenError::SessionNotPending
                        | AdmissionOpenError::NotInAuthPhase => JoinRequestError::PeerUnavailable,
                        AdmissionOpenError::RequestAlreadyPending
                        | AdmissionOpenError::SteamIdVerificationInFlight
                        | AdmissionOpenError::PriorProviderStreamUnclosed => {
                            JoinRequestError::AlreadyPending
                        }
                        AdmissionOpenError::CapacityExhausted
                        | AdmissionOpenError::RequestIdExhausted => JoinRequestError::AuthQueueFull,
                    },
                )?;
                Ok(Some(OutputDisposition::AuthTicketComplete {
                    session,
                    request,
                    aux_len,
                    ticket,
                }))
            }
        }
    }

    fn handle_pending_disconnect_message(
        &mut self,
        source: SocketAddr,
        frame: &[u8],
        context: ServiceContext,
    ) -> Result<Option<(SessionId, u32, u8)>, JoinRequestError> {
        let Some(payload) = frame.get(24..) else {
            return Ok(None);
        };
        if !payload.starts_with(&MAGIC_DESTROY_PLAYER.to_le_bytes()) {
            return Ok(None);
        }
        let session = self.verified_pending_session(source, context)?;
        let flags = u16::from_le_bytes([frame[2], frame[3]]);
        let msg = DestroyPlayerMessage::decode(flags, payload).map_err(|err| match err {
            DestroyPlayerError::InvalidFlags => JoinRequestError::InvalidFlags,
            DestroyPlayerError::InvalidMagic | DestroyPlayerError::InvalidPayloadLength => {
                JoinRequestError::InvalidPayload
            }
        })?;
        let local_key = self
            .owner
            .sessions
            .get(session)
            .and_then(|entry| entry.pending_player.as_ref())
            .map(|player| player.local_key)
            .ok_or(JoinRequestError::PeerUnavailable)?;
        let _ = self.remove(session);
        Ok(Some((session, local_key, msg.close_flag)))
    }

    fn handle_pending_segmented_data(
        &mut self,
        source: SocketAddr,
        frame: &[u8],
        context: ServiceContext,
    ) -> Result<Option<(SessionId, SegmentedMessageSummary)>, JoinRequestError> {
        let Some(payload) = frame.get(24..) else {
            return Ok(None);
        };
        let is_segmented = payload.starts_with(&MAGIC_COMPRESSED_DATA.to_le_bytes())
            || payload.starts_with(&MAGIC_COMPRESSED_DATA_SEGMENT.to_le_bytes())
            || payload.starts_with(&MAGIC_COMPRESSED_DATA_END.to_le_bytes());
        if !is_segmented {
            return Ok(None);
        }
        let session = self.verified_pending_session(source, context)?;
        let flags = u16::from_le_bytes([frame[2], frame[3]]);
        let msg = SegmentedWireMessage::decode(flags, payload).map_err(|err| match err {
            SegmentedDataError::InvalidFlags => JoinRequestError::InvalidFlags,
            _ => JoinRequestError::InvalidSegmentedData,
        })?;
        let player = self
            .owner
            .sessions
            .get_mut(session)
            .and_then(|entry| entry.pending_player.as_mut())
            .ok_or(JoinRequestError::PeerUnavailable)?;
        let summary = player
            .segmented_rx
            .feed(msg)
            .map_err(|_| JoinRequestError::InvalidSegmentedData)?;
        if player.pending_raw_segmented_frames.len() < MAX_BUFFERED_RAW_SEGMENTED_FRAMES {
            player.pending_raw_segmented_frames.push_back(payload.to_vec());
        }
        Ok(Some((session, summary)))
    }

    /// Extract an inbound Stage 4/5 game payload, reassembling UDP `FLAG_PART` / `FLAG_CLOSING`
    /// fragments on independent `normal` vs `FLAG_URGENT` lanes (`DayZServer_x64.exe!0x1408B8870`).
    fn extract_pending_game_message(
        &mut self,
        source: SocketAddr,
        frame: &[u8],
        context: ServiceContext,
        now_us: u64,
    ) -> Result<Option<PendingGameMessage>, JoinRequestError> {
        let Some(header) = MatchedControlHeader::decode(frame) else {
            return Ok(None);
        };
        if header.payload_length == 0 || (header.flags & FLAG_CHANNEL_CONTROL) != 0 {
            return Ok(None);
        }
        let receive = context.input.receive;
        if receive.local.path != LocalReceivePath::KnownTransformed
            || receive.transform_status != Some(0)
        {
            return Ok(None);
        }
        let Some((_, session)) = receive.selected else {
            return Ok(None);
        };
        if self.owner.established_for_source(source) != receive.selected
            || self.owner.sessions.peer(session) != Some(source)
        {
            return Ok(None);
        }
        let Some(payload) = frame.get(24..) else {
            return Ok(None);
        };
        if payload.len() > MAX_GAME_MESSAGE_PAYLOAD_LEN {
            return Err(JoinRequestError::InvalidPayload);
        }
        let Some(player) = self
            .owner
            .sessions
            .get_mut(session)
            .and_then(|entry| entry.pending_player.as_mut())
        else {
            return Ok(None);
        };

        let is_part = (header.flags & FLAG_PART) != 0;
        let is_closing = (header.flags & FLAG_CLOSING) != 0;
        let is_urgent = (header.flags & FLAG_URGENT) != 0;
        let is_reliable = (header.flags & FLAG_RELIABLE) != 0;
        let channel = &player.channel;
        let lane = if is_urgent {
            &mut player.split_rx_urgent
        } else {
            &mut player.split_rx_normal
        };

        if !is_part {
            if PostCccaMagic::classify(payload).is_some() {
                return Ok(None);
            }
            if !is_reliable && !lane.is_empty() && !lane.reliable {
                lane.clear();
            }
            return Ok(Some(PendingGameMessage::SingleSpan {
                session,
                header,
                len: payload.len(),
            }));
        }

        if !lane.is_empty()
            && now_us.saturating_sub(lane.started_at_us) > SPLIT_REASSEMBLY_STALE_US
        {
            lane.clear();
        }
        if lane.is_empty() {
            lane.started_at_us = now_us;
            lane.reliable = is_reliable;
        }
        if !lane.fragments.contains_key(&header.sequence) {
            if lane.total_bytes.saturating_add(payload.len()) > MAX_SPLIT_GAME_MESSAGE_LEN {
                lane.clear();
                return Err(JoinRequestError::InvalidPayload);
            }
            lane.total_bytes += payload.len();
            lane.fragments.insert(header.sequence, payload.to_vec());
        }
        if is_closing {
            lane.closing_seq = Some(header.sequence);
        }

        let Some(end_seq) = lane.closing_seq else {
            return Ok(Some(PendingGameMessage::BufferedFragment { header }));
        };
        let Some(&start_seq) = lane.fragments.keys().next() else {
            return Ok(Some(PendingGameMessage::BufferedFragment { header }));
        };
        if start_seq > end_seq {
            return Ok(Some(PendingGameMessage::BufferedFragment { header }));
        }
        let all_contiguous_seen = (start_seq..=end_seq)
            .all(|s| lane.fragments.contains_key(&s) || channel.has_received_seq(s));
        if !all_contiguous_seen {
            return Ok(Some(PendingGameMessage::BufferedFragment { header }));
        }

        let mut reassembled = Vec::with_capacity(lane.total_bytes);
        for frag in lane.fragments.values() {
            reassembled.extend_from_slice(frag);
        }
        lane.clear();
        if PostCccaMagic::classify(&reassembled).is_some() {
            return Ok(None);
        }
        Ok(Some(PendingGameMessage::Reassembled {
            session,
            header,
            payload: reassembled,
        }))
    }

    /// Explicit owned cleanup policy, including partial outer publication.
    /// Only the same full metadata/peer's rows are purged; key custody is returned.
    pub fn remove(&mut self, id: SessionId) -> Option<HandshakeRecord<OwnedPeerKey>> {
        let entry = self.owner.sessions.get(id)?;
        let peer = entry.peer;
        let metadata = entry.record.metadata.association;
        // Revoke any pending admission request and authority before releasing the session.
        if let Some(req) = self.admission_gate.unclosed_request_for_session(id) {
            self.pending_steam_closures
                .push((req.expected_steam_id, req.request_id));
        }
        self.admission_gate.retire_session(id);
        self.auth_queue.waiting.retain(|&queued| queued != id);
        if self.auth_queue.active == Some(id) {
            self.auth_queue.active = self.owner.bindings.established.iter().find_map(|binding| {
                if binding.id == id {
                    return None;
                }
                self.owner
                    .sessions
                    .get(binding.id)
                    .and_then(|entry| entry.pending_player.as_ref())
                    .is_some_and(|p| p.queue_phase == LoginQueuePhase::UpdateSent)
                    .then_some(binding.id)
            });
        }
        self.outer.remove_matches(peer, metadata);
        if self
            .cache
            .target
            .is_some_and(|source| HandshakePeer::from(source).same_identity(peer))
        {
            self.cache.target = None;
            self.cache.count = 0;
        }
        // The owner detaches its routes and revokes pending state before the slot is reusable.
        self.owner.remove(id)
    }
}

enum PendingChannelFailure<E> {
    Request(JoinRequestError),
    Reply(JoinChallengeOutputError<E>),
}

impl<N: ControlNotifier> WindowsInputManager<N> {
    fn effects<R: ReplySink, C: ProcessedServices>(
        &mut self,
        source: SocketAddr,
        input: InputOutcome,
        handler: Option<HandlerOutput>,
        output: &[u8],
        count: u64,
    ) -> ManagerResult<N, R, C, Effects> {
        let fail = |phase, cause| ManagerError {
            phase,
            cause,
            handler,
            source,
        };
        match input.continuation {
            InputContinuation::Processed { alternate } => {
                return Ok(Effects {
                    code: if alternate { 3 } else { 0 },
                    update: None,
                });
            }
            InputContinuation::Stopped { .. } => {
                return Ok(Effects {
                    code: 2,
                    update: None,
                });
            }
            InputContinuation::Pending(result) if result.status as u32 != 0 => {
                return Ok(Effects {
                    code: 2,
                    update: None,
                });
            }
            InputContinuation::Pending(_) => {}
        }
        let result = handler.ok_or_else(|| {
            fail(
                ManagerPhase::InputReturned,
                ManagerCause::MissingHandlerOutput,
            )
        })?;
        match result.kind {
            0 => {
                let update = self
                    .owner
                    .set_established_control(source, self.values.client)
                    .map_err(|error| {
                        fail(ManagerPhase::InputReturned, ManagerCause::Control(error))
                    })?;
                // Both actual helper hit0 and genuine miss1 continue here.
                self.control.state = 2;
                self.control.flag = true;
                self.notifier.signal().map_err(|error| {
                    fail(
                        ManagerPhase::ManagerControlPublished,
                        ManagerCause::Signal(error),
                    )
                })?;
                Ok(Effects {
                    code: 2,
                    update: Some(update),
                })
            }
            1 => {
                self.control.timer_bits = 0x4075_e000_0000_0000;
                if self.control.state != 1 {
                    return Ok(Effects {
                        code: 2,
                        update: None,
                    });
                }
                if count <= 512 {
                    let prefix = output.get(..count as usize).ok_or_else(|| {
                        fail(
                            ManagerPhase::TimerPublished,
                            ManagerCause::InvalidOutputLength,
                        )
                    })?;
                    self.cache.count = prefix.len();
                    // Rust-owned source correspondence, not a native M+158 store.
                    self.cache.target = Some(source);
                    self.cache.bytes[..prefix.len()].copy_from_slice(prefix);
                }
                Ok(Effects {
                    code: 1,
                    update: None,
                })
            }
            2 => {
                let update = self
                    .owner
                    .set_established_control(source, self.values.server)
                    .map_err(|error| {
                        fail(ManagerPhase::InputReturned, ManagerCause::Control(error))
                    })?;
                self.outer
                    .register(
                        HandshakePeer::from(source),
                        result.metadata.association,
                    )
                    .map_err(|error| {
                        fail(
                            ManagerPhase::EstablishedControlApplied,
                            ManagerCause::Outer(error),
                        )
                    })?;
                Ok(Effects {
                    code: 0,
                    update: Some(update),
                })
            }
            3 => Ok(Effects {
                code: 1,
                update: None,
            }),
            _ => Ok(Effects {
                code: 2,
                update: None,
            }),
        }
    }

    pub fn process<R: ReplySink, C: ProcessedServices>(
        &mut self,
        request: HandshakeInputRequest,
        crypto: &mut WindowsHandshakeCrypto<'_>,
        input: &[u8],
        output: &mut [u8],
        count: &mut u64,
        consumers: ManagerConsumers<'_, R, C>,
    ) -> ManagerResult<N, R, C> {
        let now_us = self.elapsed_us();
        self.process_inner(request, crypto, input, output, count, consumers, None, now_us, None)
            .map(|raw| raw.into_owned(output))
    }

    pub fn process_at<R: ReplySink, C: ProcessedServices>(
        &mut self,
        request: HandshakeInputRequest,
        crypto: &mut WindowsHandshakeCrypto<'_>,
        input: &[u8],
        output: &mut [u8],
        count: &mut u64,
        consumers: ManagerConsumers<'_, R, C>,
        now_us: u64,
    ) -> ManagerResult<N, R, C> {
        self.process_inner(
            request,
            crypto,
            input,
            output,
            count,
            consumers,
            None,
            now_us,
            Some(0),
        )
        .map(|raw| raw.into_owned(output))
    }

    pub fn process_with_policy<R: ReplySink, C: ProcessedServices>(
        &mut self,
        source: SocketAddr,
        policy: &mut dyn super::miss_admission::MissAdmissionPolicy,
        crypto: &mut WindowsHandshakeCrypto<'_>,
        input: &[u8],
        output: &mut [u8],
        count: &mut u64,
        consumers: ManagerConsumers<'_, R, C>,
    ) -> ManagerResult<N, R, C> {
        let now_us = self.elapsed_us();
        self.process_inner(
            HandshakeInputRequest {
                source,
                admission: PendingAdmission::Disabled,
            },
            crypto,
            input,
            output,
            count,
            consumers,
            Some(policy),
            now_us,
            None,
        )
        .map(|raw| raw.into_owned(output))
    }

    pub fn process_with_policy_at<R: ReplySink, C: ProcessedServices>(
        &mut self,
        source: SocketAddr,
        policy: &mut dyn super::miss_admission::MissAdmissionPolicy,
        crypto: &mut WindowsHandshakeCrypto<'_>,
        input: &[u8],
        output: &mut [u8],
        count: &mut u64,
        consumers: ManagerConsumers<'_, R, C>,
        now_us: u64,
    ) -> ManagerResult<N, R, C> {
        self.process_inner(
            HandshakeInputRequest {
                source,
                admission: PendingAdmission::Disabled,
            },
            crypto,
            input,
            output,
            count,
            consumers,
            Some(policy),
            now_us,
            Some(0),
        )
        .map(|raw| raw.into_owned(output))
    }

    /// Zero-copy equivalent of `process_with_policy`: inbound `GameMessage`
    /// payloads borrow directly from `output` without allocating a `Vec<u8>`.
    #[allow(clippy::too_many_arguments)]
    pub fn process_with_policy_borrowed<'a, R: ReplySink, C: ProcessedServices>(
        &mut self,
        source: SocketAddr,
        policy: &mut dyn super::miss_admission::MissAdmissionPolicy,
        crypto: &mut WindowsHandshakeCrypto<'_>,
        input: &[u8],
        output: &'a mut [u8],
        count: &mut u64,
        consumers: ManagerConsumers<'_, R, C>,
    ) -> ManagerResultRef<'a, N, R, C> {
        let now_us = self.elapsed_us();
        self.process_inner(
            HandshakeInputRequest {
                source,
                admission: PendingAdmission::Disabled,
            },
            crypto,
            input,
            output,
            count,
            consumers,
            Some(policy),
            now_us,
            None,
        )
        .map(|raw| raw.into_borrowed(output))
    }

    /// Zero-copy equivalent of `process_with_policy_at`.
    #[allow(clippy::too_many_arguments)]
    pub fn process_with_policy_borrowed_at<'a, R: ReplySink, C: ProcessedServices>(
        &mut self,
        source: SocketAddr,
        policy: &mut dyn super::miss_admission::MissAdmissionPolicy,
        crypto: &mut WindowsHandshakeCrypto<'_>,
        input: &[u8],
        output: &'a mut [u8],
        count: &mut u64,
        consumers: ManagerConsumers<'_, R, C>,
        now_us: u64,
    ) -> ManagerResultRef<'a, N, R, C> {
        self.process_inner(
            HandshakeInputRequest {
                source,
                admission: PendingAdmission::Disabled,
            },
            crypto,
            input,
            output,
            count,
            consumers,
            Some(policy),
            now_us,
            Some(0),
        )
        .map(|raw| raw.into_borrowed(output))
    }

    fn process_inner<R: ReplySink, C: ProcessedServices>(
        &mut self,
        request: HandshakeInputRequest,
        crypto: &mut WindowsHandshakeCrypto<'_>,
        input: &[u8],
        output: &mut [u8],
        count: &mut u64,
        consumers: ManagerConsumers<'_, R, C>,
        policy: Option<&mut dyn super::miss_admission::MissAdmissionPolicy>,
        now_us: u64,
        fixed_delay_us: Option<u32>,
    ) -> ManagerResult<N, R, C, InternalOutcome> {
        // Full initialized optional result is additional Rust safety policy.
        let mut handler = None;
        let attempted = match policy {
            Some(policy) => self.owner.process_input_with_policy(
                request.source,
                policy,
                crypto,
                input,
                output,
                count,
                &mut handler,
            ),
            None => self
                .owner
                .process_input(request, crypto, input, output, count, &mut handler),
        };
        let input = attempted.map_err(|error| ManagerError {
            phase: ManagerPhase::InputAttempt,
            cause: ManagerCause::Input(error),
            handler,
            source: request.source,
        })?;
        let effects = self.effects::<R, C>(request.source, input, handler, output, *count)?;
        let fail = |phase, cause| ManagerError {
            phase,
            cause,
            handler,
            source: request.source,
        };
        let disposition = match effects.code {
            1 => {
                let length = usize::try_from(*count).map_err(|_| {
                    fail(
                        ManagerPhase::WrapperReady,
                        ManagerCause::InvalidOutputLength,
                    )
                })?;
                let prefix = output.get(..length).ok_or_else(|| {
                    fail(
                        ManagerPhase::WrapperReady,
                        ManagerCause::InvalidOutputLength,
                    )
                })?;
                let submitted =
                    consumers
                        .reply
                        .submit(request.source, prefix)
                        .map_err(|error| {
                            fail(ManagerPhase::WrapperReady, ManagerCause::Reply(error))
                        })?;
                OutputDisposition::Reply(submitted)
            }
            0 | 3 => {
                let decision = validate_processed_output(output, *count, effects.code == 3)
                    .map_err(|error| {
                        fail(ManagerPhase::WrapperReady, ManagerCause::Envelope(error))
                    })?;
                let mut source = request.source;
                let service = if decision != EnvelopeDecision::Discard {
                    let kind = if decision == EnvelopeDecision::Dispatch {
                        ServiceKind::Dispatch
                    } else {
                        ServiceKind::Alternate
                    };
                    let context = ServiceContext {
                        input,
                        handler,
                        outer_metadata: self
                            .outer
                            .by_peer(HandshakePeer::from(request.source)),
                    };
                    // The validator already proved this readable logical extent.
                    let request_bytes = &mut output[..*count as usize];
                    let mut pending_reply = None;
                    if let Some(compatibility) = consumers.processed.join_compatibility() {
                        let rejected = |error| {
                            fail(ManagerPhase::EnvelopeChecked, ManagerCause::JoinRequest(error))
                        };
                        pending_reply = match self.check_join_request_opt(
                            source,
                            request_bytes,
                            context,
                            compatibility,
                            None,
                        ) {
                            Ok(reply) => reply,
                            Err(JoinRequestError::WrongPassword) => {
                                if let Some((_, session)) = context.input.receive.selected {
                                    let mut payload = [0u8; 12];
                                    payload[..4].copy_from_slice(&0xaaa5_1a7e_u32.to_le_bytes());
                                    payload[4..8].copy_from_slice(&1u32.to_le_bytes());
                                    payload[8..12].copy_from_slice(&u32::MAX.to_le_bytes());
                                    let _ = self.submit_protected_channel_frame(
                                        session,
                                        source,
                                        0xc001,
                                        0,
                                        0,
                                        0,
                                        &payload,
                                        consumers.reply,
                                    );
                                }
                                return Err(rejected(JoinRequestError::WrongPassword));
                            }
                            Err(err) => return Err(rejected(err)),
                        };
                        if let Some((header, control_disp, reply)) = self
                            .handle_pending_channel_frame(
                                source,
                                request_bytes,
                                context,
                                now_us,
                                fixed_delay_us,
                                consumers.reply,
                            )
                            .map_err(|err| match err {
                                PendingChannelFailure::Request(error) => {
                                    fail(ManagerPhase::EnvelopeChecked, ManagerCause::JoinRequest(error))
                                }
                                PendingChannelFailure::Reply(error) => {
                                    fail(ManagerPhase::EnvelopeChecked, ManagerCause::JoinReply(error))
                                }
                            })?
                        {
                            return Ok(InternalOutcome {
                                input,
                                handler,
                                wrapper_code: effects.code,
                                control_update: effects.update,
                                disposition: InternalDisposition::Owned(
                                    OutputDisposition::MatchedControl {
                                        header,
                                        disposition: control_disp,
                                        reply,
                                    },
                                ),
                            });
                        }
                        if self.steam_auth_enabled {
                            if let Some(ticket_disposition) = self
                                .handle_pending_ticket_auth(source, request_bytes, context)
                                .map_err(rejected)?
                            {
                                return Ok(InternalOutcome {
                                    input,
                                    handler,
                                    wrapper_code: effects.code,
                                    control_update: effects.update,
                                    disposition: InternalDisposition::Owned(ticket_disposition),
                                });
                            }
                        } else {
                            self.reject_pending_ticket(source, request_bytes, context)
                                .map_err(rejected)?;
                        }
                        if let Some((session, local_key, close_flag)) = self
                            .handle_pending_disconnect_message(source, request_bytes, context)
                            .map_err(rejected)?
                        {
                            return Ok(InternalOutcome {
                                input,
                                handler,
                                wrapper_code: effects.code,
                                control_update: effects.update,
                                disposition: InternalDisposition::Owned(
                                    OutputDisposition::ClientDisconnect {
                                        session,
                                        local_key,
                                        close_flag,
                                    },
                                ),
                            });
                        }
                        if let Some((session, summary)) = self
                            .handle_pending_segmented_data(source, request_bytes, context)
                            .map_err(rejected)?
                        {
                            return Ok(InternalOutcome {
                                input,
                                handler,
                                wrapper_code: effects.code,
                                control_update: effects.update,
                                disposition: InternalDisposition::Owned(
                                    OutputDisposition::SegmentedData { session, summary },
                                ),
                            });
                        }
                        if let Some(game_msg) = self
                            .extract_pending_game_message(source, request_bytes, context, now_us)
                            .map_err(rejected)?
                        {
                            let disposition = match game_msg {
                                PendingGameMessage::SingleSpan {
                                    session,
                                    header,
                                    len,
                                } => InternalDisposition::GameMessageSpan {
                                    session,
                                    header,
                                    offset: 24,
                                    len,
                                },
                                PendingGameMessage::BufferedFragment { header } => {
                                    InternalDisposition::Owned(OutputDisposition::MatchedControl {
                                        header,
                                        disposition: MatchedControlDisposition::ChannelStateUpdated,
                                        reply: None,
                                    })
                                }
                                PendingGameMessage::Reassembled {
                                    session,
                                    header,
                                    payload,
                                } => InternalDisposition::Owned(OutputDisposition::GameMessage {
                                    session,
                                    header,
                                    payload,
                                }),
                            };
                            return Ok(InternalOutcome {
                                input,
                                handler,
                                wrapper_code: effects.code,
                                control_update: effects.update,
                                disposition,
                            });
                        }
                    }
                    if kind == ServiceKind::Dispatch {
                        let submitted = if let Some((session, preferred_key)) = pending_reply {
                            let is_retry = self
                                .owner
                                .sessions
                                .get(session)
                                .is_some_and(|e| e.pending_player.is_some());
                            if is_retry {
                                let (mut packet, _payload) = self
                                    .prepare_idempotent_join_reply(session)
                                    .map_err(|error| {
                                        fail(
                                            ManagerPhase::EnvelopeChecked,
                                            ManagerCause::JoinRequest(error),
                                        )
                                    })?;
                                let result = self.submit_protected_join_packet(
                                    session, source, &mut packet, consumers.reply,
                                );
                                Some(result.map_err(|error| {
                                    fail(ManagerPhase::EnvelopeChecked, ManagerCause::JoinReply(error))
                                })?)
                            } else {
                                let (mut packet, payload) = self
                                    .prepare_pending_player(session, preferred_key, now_us)
                                    .map_err(|error| {
                                        fail(
                                            ManagerPhase::EnvelopeChecked,
                                            ManagerCause::JoinRequest(error),
                                        )
                                    })?;
                                let result = self.submit_protected_join_packet(
                                    session, source, &mut packet, consumers.reply,
                                );
                                if result.as_ref().ok()
                                    != Some(&RawSendOutcome::Positive {
                                        bytes: JOIN_REPLY_WIRE_LEN,
                                    })
                                {
                                    // A failed local send cannot leave an active pending owner.
                                    // The consumed challenge still requires a fresh BBBA.
                                    if let Some(entry) = self.owner.sessions.get_mut(session) {
                                        entry.pending_player = None;
                                        self.auth_queue.waiting.retain(|&id| id != session);
                                    }
                                } else {
                                    if let Some(player) = self
                                        .owner
                                        .sessions
                                        .get_mut(session)
                                        .and_then(|entry| entry.pending_player.as_mut())
                                    {
                                        let overflowed = player
                                            .channel
                                            .track_reliable_outbound(1, 0xc001, &payload, now_us);
                                        player.channel.rx_reliable_pending = 0;
                                        if overflowed {
                                            self.telemetry.reliable_overflow_drops = self
                                                .telemetry
                                                .reliable_overflow_drops
                                                .saturating_add(1);
                                        }
                                    }
                                }
                                Some(result.map_err(|error| {
                                    fail(ManagerPhase::EnvelopeChecked, ManagerCause::JoinReply(error))
                                })?)
                            }
                        } else if input.receive.local.path == LocalReceivePath::MissingFallback {
                            consumers
                                .processed
                                .prepare_enumeration_reply(source, request_bytes)
                                .map(|packet| {
                                    let phase = ManagerPhase::EnvelopeChecked;
                                    let frame = PlainPeerDatagram::prepare(packet).map_err(|error| {
                                        fail(phase, ManagerCause::Enumeration(error))
                                    })?;
                                    consumers
                                        .reply
                                        .submit(source, frame.bytes())
                                        .map_err(|error| fail(phase, ManagerCause::Reply(error)))
                                })
                                .transpose()?
                        } else {
                            self.reply_to_join_challenge(
                                source,
                                request_bytes,
                                context,
                                crypto,
                                consumers.processed,
                                consumers.reply,
                            )
                            .map_err(|error| {
                                fail(ManagerPhase::EnvelopeChecked, ManagerCause::JoinChallenge(error))
                            })?
                        };
                        if let Some(submitted) = submitted {
                            return Ok(InternalOutcome {
                                input,
                                handler,
                                wrapper_code: effects.code,
                                control_update: effects.update,
                                disposition: InternalDisposition::Owned(
                                    OutputDisposition::Reply(submitted),
                                ),
                            });
                        }
                    }
                    Some(
                        consumers
                            .processed
                            .consume(kind, &mut source, request_bytes, context)
                            .map_err(|error| ManagerError {
                                phase: ManagerPhase::EnvelopeChecked,
                                cause: ManagerCause::Service { kind, error },
                                handler,
                                source,
                            })?,
                    )
                } else {
                    None
                };
                OutputDisposition::Processed {
                    decision,
                    service,
                    source,
                }
            }
            _ => OutputDisposition::NoData,
        };
        Ok(InternalOutcome {
            input,
            handler,
            wrapper_code: effects.code,
            control_update: effects.update,
            disposition: InternalDisposition::Owned(disposition),
        })
    }
}

#[cfg(test)]
mod tests;
