use super::journal::{EVENT_LIMIT, Event, Journal, matched_header_json, record};
use dayz_bootstrap::server_runtime_windows::ServerRuntime;
use dayz_session::{
    SessionId,
    handshake::{
        input_driver_windows::{DatagramIo, DatagramPoll},
        manager_windows::{
            JoinCompatibility, MatchedControlHeader, ProcessedServices, ReplySink, ServiceContext,
            ServiceDisposition, ServiceKind,
        },
        miss_admission::{
            MissAdmissionPolicy, MissDecision, MissPolicyError, MissReservation,
            RetireCommittedAdmission, RetainedAdmission,
        },
        post_ccca_wire::PostCccaMagic,
    },
    von::{VON_CHANNEL_ACK_MAGIC, VON_MESSAGE_MAGIC, is_von_transport_flags},
};
use dayz_transport::{
    RawSendError, RawSendOutcome, ReceiveError, ReceiveOutcome, WindowsReceiver,
    client_control_payload::ClientControlPayload,
    handshake_record::{PendingSelector, RecordMetadata},
    packet_materialization::{PacketBuffer, PacketCreateError, QpcClock},
};
use sha2::{Digest, Sha256};
use std::{
    cell::RefCell,
    collections::{HashMap, VecDeque},
    io,
    net::{SocketAddr, UdpSocket},
    rc::Rc,
    time::{Duration, Instant},
};

pub(super) const DIAGNOSTIC_NAME: &str = "Rust pre-admission diagnostic";
pub(super) const GAME_PORT: u16 = 29402;
pub(super) const QUERY_PORT: u16 = 29416;
pub(super) const ENUMERATION_PAYLOAD_BYTES: usize = 0x2d6;
pub(super) const JOIN_COMPATIBILITY: JoinCompatibility = JoinCompatibility {
    minimum_word_e5: 130,
    maximum_word_e9: 130,
    required_build: 164_446,
};
pub(super) const TRANSPORT_PEERS: usize = 8;
// A fixed lifetime for the private pre-admission diagnostic.
pub(super) const TRANSPORT_LEASE: Duration = Duration::from_secs(30);

pub(super) fn is_udp_conn_reset(error: &io::Error) -> bool {
    error.kind() == io::ErrorKind::ConnectionReset || error.raw_os_error() == Some(10054)
}

pub(super) fn is_raw_von_datagram(raw: &[u8]) -> bool {
    raw.len() >= 28
        && is_von_transport_flags(u16::from_le_bytes([raw[2], raw[3]]))
        && matches!(
            u32::from_le_bytes([raw[24], raw[25], raw[26], raw[27]]),
            VON_MESSAGE_MAGIC | VON_CHANNEL_ACK_MAGIC
        )
}

const MAX_VON_RX_QUEUE: usize = 256;
const MAX_VON_DRAIN_PER_POLL: usize = 32;

#[derive(Default)]
pub(super) struct VonBridge {
    pub rx: VecDeque<(SocketAddr, Vec<u8>)>,
    pub tx: VecDeque<(SocketAddr, Vec<u8>)>,
    /// Optional send-only socket clone used to transmit VoN replies once per tick
    /// without borrowing `VonBridge` inside `Io::submit` / `Io::receive`.
    pub tx_socket: Option<UdpSocket>,
}

impl VonBridge {
    #[inline]
    pub(super) fn flush_tx(&mut self) {
        if self.tx.is_empty() {
            return;
        }
        if let Some(sock) = self.tx_socket.as_ref() {
            while let Some((dest, pkt)) = self.tx.pop_front() {
                let _ = sock.send_to(&pkt, dest);
            }
        }
    }
}

pub(super) struct Io {
    pub receiver: WindowsReceiver,
    pub journal: Journal,
    pub log_datagrams: bool,
    pub von_bridge: Option<Rc<RefCell<VonBridge>>>,
}

// Delegate exactly the manager-provided destination and bytes. Journal only
// outcome metadata; a positive local count does not establish delivery.
pub(super) fn submit_game_reply<R: ReplySink>(
    sink: &mut R,
    journal: &Journal,
    destination: SocketAddr,
    bytes: &[u8],
) -> Result<RawSendOutcome, R::Error> {
    let result = sink.submit(destination, bytes);
    let classification = match &result {
        Ok(RawSendOutcome::Positive { .. }) => "local_positive",
        Ok(RawSendOutcome::WouldBlock) => "would_block",
        Err(_) => "send_error",
    };
    record(
        journal,
        Event {
            stage: "game_reply_submission",
            length: bytes.len(),
            source: Some(destination),
            sha256: None,
            classification: Some(classification),
            matched_header: None,
        },
    );
    result
}

impl ReplySink for Io {
    type Error = RawSendError;
    #[inline]
    fn submit(
        &mut self,
        destination: SocketAddr,
        bytes: &[u8],
    ) -> Result<RawSendOutcome, Self::Error> {
        if self.log_datagrams {
            submit_game_reply(&mut self.receiver, &self.journal, destination, bytes)
        } else {
            self.receiver.submit(destination, bytes)
        }
    }
}

impl DatagramIo for Io {
    type ReceiveError = ReceiveError;
    fn receive(&mut self, bytes: &mut [u8; 2047]) -> Result<DatagramPoll, Self::ReceiveError> {
        for _ in 0..MAX_VON_DRAIN_PER_POLL {
            match self.receiver.receive(bytes) {
                Ok(ReceiveOutcome::Received(datagram)) => {
                    let source = datagram.source();
                    let raw = datagram.bytes();
                    let length = raw.len();
                    if is_raw_von_datagram(raw) {
                        if let Some(bridge) = self.von_bridge.as_ref() {
                            let mut guard = bridge.borrow_mut();
                            if guard.rx.len() < MAX_VON_RX_QUEUE {
                                guard.rx.push_back((source, raw.to_vec()));
                            }
                        }
                        continue;
                    }
                    if self.log_datagrams && self.journal.borrow().len() < EVENT_LIMIT {
                        record(
                            &self.journal,
                            Event {
                                stage: "game_datagram",
                                length,
                                source: Some(source),
                                sha256: Some(format!("{:x}", Sha256::digest(raw))),
                                classification: None,
                                matched_header: None,
                            },
                        );
                    }
                    return Ok(DatagramPoll::Received { source, length });
                }
                Ok(ReceiveOutcome::WouldBlock) => return Ok(DatagramPoll::WouldBlock),
                Ok(ReceiveOutcome::ZeroLengthDatagram) => {
                    return Ok(DatagramPoll::ZeroLengthDatagram);
                }
                // Discard an oversized datagram, never parse a truncated prefix.
                Err(ReceiveError::InvalidCount { count, capacity }) if count > capacity as i32 => {
                    continue;
                }
                #[cfg(windows)]
                Err(ReceiveError::Os(error)) if error.raw_os_error() == Some(10040) => continue,
                Err(ReceiveError::Os(error)) if is_udp_conn_reset(&error) => {
                    return Ok(DatagramPoll::WouldBlock);
                }
                Err(error) => return Err(error),
            }
        }
        Ok(DatagramPoll::WouldBlock)
    }
}

#[derive(Clone, Copy)]
pub(super) struct LeasedAdmission {
    pub admission: RetainedAdmission,
    pub expires_at: Instant,
}

pub(super) struct LocalTransportAdmission {
    pub retained: Vec<Option<LeasedAdmission>>,
    session_to_slot: HashMap<SessionId, usize>,
    active_count: usize,
    min_expires_at: Option<Instant>,
    pub outstanding: Option<(u64, PendingSelector, SocketAddr)>,
    pub next_token: u64,
    pub loopback_only: bool,
    pub lease_duration: Duration,
}

impl Default for LocalTransportAdmission {
    fn default() -> Self {
        Self::with_policy(TRANSPORT_PEERS, true, TRANSPORT_LEASE)
    }
}

impl LocalTransportAdmission {
    pub(super) fn with_policy(
        capacity: usize,
        loopback_only: bool,
        lease_duration: Duration,
    ) -> Self {
        let cap = capacity.max(1);
        Self {
            retained: vec![None; cap],
            session_to_slot: HashMap::with_capacity(cap),
            active_count: 0,
            min_expires_at: None,
            outstanding: None,
            next_token: 0,
            loopback_only,
            lease_duration,
        }
    }

    pub(super) fn commit_at(
        &mut self,
        reservation: &MissReservation,
        retained: RetainedAdmission,
        now: Instant,
    ) -> Result<(), MissPolicyError> {
        if self.outstanding != Some((reservation.token, reservation.pending, retained.source))
            || retained.pending != reservation.pending
            || retained.metadata.association != reservation.metadata.association
        {
            return Err(MissPolicyError { code: 1 });
        }
        let expires_at = now
            .checked_add(self.lease_duration)
            .ok_or(MissPolicyError { code: 1 })?;
        let slot_idx = usize::from(retained.pending.0);
        if let Some(prev) = self.retained[slot_idx].replace(LeasedAdmission {
            admission: retained,
            expires_at,
        }) {
            self.session_to_slot.remove(&prev.admission.session);
            if self.min_expires_at == Some(prev.expires_at) {
                self.min_expires_at = None;
            }
        } else {
            self.active_count += 1;
        }
        self.session_to_slot.insert(retained.session, slot_idx);
        if let Some(min_exp) = self.min_expires_at {
            if expires_at < min_exp {
                self.min_expires_at = Some(expires_at);
            }
        } else if self.active_count == 1 {
            self.min_expires_at = Some(expires_at);
        }
        self.outstanding = None;
        Ok(())
    }

    // The original SessionId comes from commit. No incoming data provides
    // or renews the expiration, and this snapshot can safely outlive a slot.
    #[cfg_attr(not(test), allow(dead_code))]
    pub(super) fn expired_sessions(&self, now: Instant) -> Vec<Option<SessionId>> {
        self.retained
            .iter()
            .map(|slot| {
                slot.filter(|lease| now >= lease.expires_at)
                    .map(|lease| lease.admission.session)
            })
            .collect()
    }

    #[inline]
    pub(super) fn refresh_lease(&mut self, session: SessionId, now: Instant) -> bool {
        let Some(&slot_idx) = self.session_to_slot.get(&session) else {
            return false;
        };
        let Some(lease) = self
            .retained
            .get_mut(slot_idx)
            .and_then(Option::as_mut)
            .filter(|lease| lease.admission.session == session)
        else {
            return false;
        };
        let Some(expires_at) = now.checked_add(self.lease_duration) else {
            return false;
        };
        let old_expires = lease.expires_at;
        lease.expires_at = expires_at;
        if self.min_expires_at == Some(old_expires) {
            self.min_expires_at = None;
        }
        true
    }

    #[inline]
    fn has_any_expired(&mut self, now: Instant) -> bool {
        if self.active_count == 0 {
            return false;
        }
        if let Some(earliest) = self.min_expires_at {
            return now >= earliest;
        }
        let mut earliest: Option<Instant> = None;
        for lease in self.retained.iter().flatten() {
            earliest = Some(earliest.map_or(lease.expires_at, |cur| cur.min(lease.expires_at)));
        }
        self.min_expires_at = earliest;
        earliest.is_some_and(|t| now >= t)
    }
}

impl MissAdmissionPolicy for LocalTransportAdmission {
    fn reserve(
        &mut self,
        source: SocketAddr,
        input: &[u8],
    ) -> Result<MissDecision, MissPolicyError> {
        if (self.loopback_only && !source.ip().is_loopback())
            || source.port() == 0
            || input != [0, 0]
        {
            return Ok(MissDecision::Unavailable);
        }
        if self.outstanding.is_some() {
            return Err(MissPolicyError { code: 1 });
        }
        let Some(slot) = self.retained.iter().position(Option::is_none) else {
            return Ok(MissDecision::Exhausted);
        };
        self.next_token = self
            .next_token
            .checked_add(1)
            .ok_or(MissPolicyError { code: 1 })?;
        let pending = PendingSelector(slot as u16);
        self.outstanding = Some((self.next_token, pending, source));
        Ok(MissDecision::Reserved(MissReservation {
            token: self.next_token,
            pending,
            metadata: RecordMetadata {
                association: 0x0001_0000 | u32::from(pending.0),
                route: [0; 8],
                auxiliary: [0; 8],
            },
        }))
    }

    fn commit(
        &mut self,
        reservation: &MissReservation,
        retained: RetainedAdmission,
    ) -> Result<(), MissPolicyError> {
        self.commit_at(reservation, retained, Instant::now())
    }

    fn release(&mut self, reservation: &MissReservation) -> Result<(), MissPolicyError> {
        if !self.outstanding.is_some_and(|(token, pending, _)| {
            token == reservation.token && pending == reservation.pending
        }) {
            return Err(MissPolicyError { code: 1 });
        }
        self.outstanding = None;
        Ok(())
    }
}

impl RetireCommittedAdmission for LocalTransportAdmission {
    fn retire_committed(&mut self, session: SessionId) -> bool {
        let Some(slot_idx) = self.session_to_slot.remove(&session) else {
            return false;
        };
        if let Some(slot) = self.retained.get_mut(slot_idx)
            && let Some(prev) = slot.take()
        {
            self.active_count = self.active_count.saturating_sub(1);
            if self.min_expires_at == Some(prev.expires_at) || self.active_count == 0 {
                self.min_expires_at = None;
            }
            return true;
        }
        false
    }
}

pub(super) fn expire_diagnostic_transports<I, N, C>(
    server: &mut ServerRuntime<I, N, LocalTransportAdmission, C>,
    now: Instant,
) -> usize {
    const STACK_CAP: usize = 64;
    if !server.admission_policy_mut().has_any_expired(now) {
        return 0;
    }
    let retained = &server.admission_policy().retained;
    if retained.len() <= STACK_CAP {
        let mut due_buf: [Option<SessionId>; STACK_CAP] = [None; STACK_CAP];
        let mut due_count = 0usize;
        for slot in retained {
            if let Some(lease) = slot
                && now >= lease.expires_at
            {
                due_buf[due_count] = Some(lease.admission.session);
                due_count += 1;
            }
        }
        let mut retired = 0;
        for session in due_buf[..due_count].iter().flatten().copied() {
            retired += usize::from(server.disconnect(session));
        }
        return retired;
    }
    let due: Vec<SessionId> = retained
        .iter()
        .flatten()
        .filter(|lease| now >= lease.expires_at)
        .map(|lease| lease.admission.session)
        .collect();
    let mut retired = 0;
    for session in due {
        retired += usize::from(server.disconnect(session));
    }
    retired
}

#[derive(Clone)]
pub(super) struct EnumerationConfig {
    pub server_name: String,
    pub game_port: u16,
    pub query_port: u16,
    pub loopback_only: bool,
}

impl Default for EnumerationConfig {
    fn default() -> Self {
        Self {
            server_name: DIAGNOSTIC_NAME.to_owned(),
            game_port: GAME_PORT,
            query_port: QUERY_PORT,
            loopback_only: true,
        }
    }
}

pub(super) struct DiagnosticServices {
    packet: PacketBuffer,
    clock: QpcClock,
    journal: Journal,
    next_sequence: u32,
    enum_cfg: EnumerationConfig,
}

impl DiagnosticServices {
    pub(super) fn new(journal: Journal) -> Result<Self, PacketCreateError> {
        Self::with_config(journal, EnumerationConfig::default())
    }

    pub(super) fn with_config(
        journal: Journal,
        enum_cfg: EnumerationConfig,
    ) -> Result<Self, PacketCreateError> {
        Ok(Self {
            packet: PacketBuffer::try_new(2048, 2072)?,
            clock: QpcClock::new(),
            journal,
            next_sequence: 1,
            enum_cfg,
        })
    }

    fn prepare_output(&mut self, payload: &[u8]) -> Option<()> {
        self.packet.reset_header();
        self.packet.set_outbound_payload(payload).ok()?;
        self.packet.apply_outbound_flags(u16::MAX, 0x4801);
        // The attached fallback channel starts at acknowledgment 1 with
        // an empty receive history. Its profile skips the history updater.
        self.packet
            .set_outbound_channel_state(self.next_sequence, 1, 0);
        self.next_sequence = self.next_sequence.wrapping_add(1).max(1);
        Some(())
    }
}

impl ProcessedServices for DiagnosticServices {
    type Error = &'static str;

    fn join_compatibility(&self) -> Option<JoinCompatibility> {
        Some(JOIN_COMPATIBILITY)
    }

    fn prepare_enumeration_reply(
        &mut self,
        source: SocketAddr,
        request: &[u8],
    ) -> Option<&mut PacketBuffer> {
        if (self.enum_cfg.loopback_only && !source.ip().is_loopback()) || source.port() == 0 {
            return None;
        }
        let Ok(ClientControlPayload::Ideee191ae(fields)) =
            ClientControlPayload::decode(request.get(24..)?)
        else {
            return None;
        };
        let flags = u16::from_le_bytes([request[2], request[3]]);
        if flags & 3 != 1 || fields.word_at_4() != u32::from_le_bytes(*b"DayZ") {
            return None;
        }

        // The pinned client recognizes this short row. The stock probe
        // supplies the layout and fixed cohort words. The diagnostic
        // writes its own display name, ports, and request correlation.
        // Optional peer/content identifiers and capability fields stay
        // empty for this public diagnostic.
        let mut payload = [0; ENUMERATION_PAYLOAD_BYTES];
        let map = b"chernarusplus";
        let name_bytes = self.enum_cfg.server_name.as_bytes();
        let copy_len = name_bytes.len().min(0x100);
        payload[4..4 + copy_len].copy_from_slice(&name_bytes[..copy_len]);
        payload[0x11c] = b' ';
        payload[0x11d..0x11d + map.len()].copy_from_slice(map);
        for (offset, word) in [
            (0, 0xfff1_e8ac_u32),
            (0x104, JOIN_COMPATIBILITY.maximum_word_e9 as u32),
            (0x108, JOIN_COMPATIBILITY.minimum_word_e5 as u32),
            (0x114, 2),
            (0x244, 4),
            (0x248, 1),
            (0x2aa, 0x0001_0009),
            (0x2ae, JOIN_COMPATIBILITY.required_build),
            (0x2ba, u32::from(self.enum_cfg.query_port)),
            (0x2ce, 1.0_f32.to_bits()),
        ] {
            payload[offset..offset + 4].copy_from_slice(&word.to_le_bytes());
        }
        payload[0x24e..0x250].copy_from_slice(&self.enum_cfg.game_port.to_le_bytes());
        payload[0x254..0x258].copy_from_slice(&request[8..12]);
        self.prepare_output(&payload)?;
        record(
            &self.journal,
            Event {
                stage: "diagnostic_enumeration_prepared",
                length: self.packet.used(),
                source: Some(source),
                sha256: None,
                classification: Some("idfff1e8ac"),
                matched_header: None,
            },
        );
        Some(&mut self.packet)
    }

    fn prepare_join_challenge(
        &mut self,
        source: SocketAddr,
        _: &[u8],
        _: ServiceContext,
        payload: &[u8; 8],
    ) -> Option<&mut PacketBuffer> {
        self.prepare_output(payload)?;
        record(
            &self.journal,
            Event {
                stage: "diagnostic_join_challenge_prepared",
                length: self.packet.used(),
                source: Some(source),
                sha256: None,
                classification: Some("idbbba1564"),
                matched_header: None,
            },
        );
        Some(&mut self.packet)
    }

    fn consume(
        &mut self,
        _: ServiceKind,
        source: &mut SocketAddr,
        bytes: &mut [u8],
        context: ServiceContext,
    ) -> Result<ServiceDisposition, Self::Error> {
        let is_matched_protected = context.input.receive.local.path
            == dayz_transport::local_receive::LocalReceivePath::KnownTransformed
            && context.input.receive.transform_status == Some(0);
        let mut matched_header = None;
        let classification = if self.packet.materialize(bytes, &mut self.clock).is_err() {
            if is_matched_protected && bytes.len() == 24 {
                let flags = u16::from_le_bytes(bytes[2..4].try_into().unwrap());
                let sideband = if flags & 0x2500 != 0 {
                    Some(u32::from_le_bytes(bytes[20..24].try_into().unwrap()))
                } else {
                    None
                };
                let history = if sideband.is_some() {
                    u64::from(u32::from_le_bytes(bytes[16..20].try_into().unwrap()))
                } else {
                    u64::from_le_bytes(bytes[16..24].try_into().unwrap())
                };
                matched_header = Some(serde_json::json!({
                    "flags": flags,
                    "sequence": u32::from_le_bytes(bytes[8..12].try_into().unwrap()),
                    "acknowledgment": u32::from_le_bytes(bytes[12..16].try_into().unwrap()),
                    "history": history,
                    "history_width": if sideband.is_some() { 32 } else { 64 },
                    "sideband": sideband,
                    "payload_length": 0_usize,
                }));
            }
            "materialization_unavailable"
        } else {
            let frame = self.packet.bytes();
            if is_matched_protected && let Some(header) = MatchedControlHeader::decode(frame) {
                matched_header = Some(matched_header_json(&header));
            }
            if is_matched_protected && frame.len() == 24 {
                "header_only_control"
            } else {
                match ClientControlPayload::decode(&frame[24..]) {
                    Ok(ClientControlPayload::Id111044ec(_)) => "id111044ec",
                    Ok(ClientControlPayload::Ideee191ae(_)) => "ideee191ae",
                    Ok(ClientControlPayload::Idbbba1564(_)) => "idbbba1564",
                    Ok(ClientControlPayload::Idccca5e62(_)) => "idccca5e62",
                    Err(_) => PostCccaMagic::classify(&frame[24..])
                        .map_or("unclassified_payload", PostCccaMagic::diagnostic_label),
                }
            }
        };
        record(
            &self.journal,
            Event {
                stage: "diagnostic_structural_parser",
                length: bytes.len(),
                source: Some(*source),
                sha256: None,
                classification: Some(classification),
                matched_header,
            },
        );
        if classification == "idccca5e62" {
            return Err("ccca_verification_unavailable");
        }
        Err("admission_and_game_services_unavailable")
    }
}
