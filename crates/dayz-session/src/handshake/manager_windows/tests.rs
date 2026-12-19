use super::*;
use crate::{
    handshake::dispatch_windows::tests::{metadata, request, rsa, source},
    outer_association::OuterInsertCause,
};
use dayz_transport::{
    control_event_windows::EventWait,
    local_receive::{LocalReceiveOutcome, LocalReceivePath, local_fallback_payload},
    peer_keys_windows::PeerKeyProvider,
    processed_hash::processed_output_hash,
    receive_crypto_windows::HashMode,
    rsa_public_windows::RsaBindingProvider,
    state_one_windows::WindowsStateOneBackend,
};
use std::sync::Arc;

mod matched;
mod recovery;
mod materializing;

// These consumers record calls only; they are not gameplay or network services.
#[derive(Default)]
struct TestReply {
    calls: Vec<(SocketAddr, Vec<u8>)>,
    next: Option<Result<RawSendOutcome, &'static str>>,
}
impl ReplySink for TestReply {
    type Error = &'static str;
    fn submit(&mut self, peer: SocketAddr, bytes: &[u8]) -> Result<RawSendOutcome, Self::Error> {
        self.calls.push((peer, bytes.to_vec()));
        self.next
            .take()
            .unwrap_or(Ok(RawSendOutcome::Positive { bytes: bytes.len() }))
    }
}
#[derive(Default)]
struct TestServices {
    calls: Vec<(ServiceKind, SocketAddr, Vec<u8>, ServiceContext)>,
    fail: bool,
}
impl ProcessedServices for TestServices {
    type Error = &'static str;
    fn consume(
        &mut self,
        kind: ServiceKind,
        peer: &mut SocketAddr,
        bytes: &mut [u8],
        context: ServiceContext,
    ) -> Result<ServiceDisposition, Self::Error> {
        self.calls.push((kind, *peer, bytes.to_vec(), context));
        if self.fail {
            Err("test service error")
        } else {
            Ok(match kind {
                ServiceKind::Dispatch => ServiceDisposition::Dispatched(OwnerSelection::Matched),
                ServiceKind::Alternate => ServiceDisposition::AlternateInvoked,
            })
        }
    }
}
struct ErrorNotifier {
    calls: usize,
}
impl ControlNotifier for ErrorNotifier {
    type Error = &'static str;
    fn signal(&mut self) -> Result<(), Self::Error> {
        self.calls += 1;
        Err("test notifier error")
    }
}

fn control(state: u32) -> ManagerControl {
    ManagerControl {
        state,
        flag: false,
        timer_bits: 0,
    }
}
fn values() -> ControlValues {
    ControlValues {
        client: 0x1111_2222_3333_4444,
        server: 0xaaaa_bbbb_cccc_dddd,
    }
}
fn owner() -> HandshakeOwner<OwnedPeerKey> {
    HandshakeOwner::new(1, 1).unwrap()
}
fn pending_input(status: u64) -> InputOutcome {
    InputOutcome {
        receive: OwnedReceiveOutcome {
            selected: None,
            local: LocalReceiveOutcome {
                status: 1,
                path: LocalReceivePath::MissingUnmatched,
            },
            transform_status: None,
        },
        continuation: InputContinuation::Pending(PendingDispatchOutcome {
            status,
            session: None,
            created: false,
        }),
    }
}
fn handler(kind: u32) -> Option<HandlerOutput> {
    Some(HandlerOutput {
        kind,
        metadata: metadata(0x1234_0065),
    })
}
fn frame() -> [u8; 24] {
    let mut bytes = [0; 24];
    bytes[0] = 24;
    let hash = processed_output_hash(&bytes, 0);
    bytes[4..8].copy_from_slice(&hash.to_le_bytes());
    bytes
}

fn join_challenge_packet(value: u32) -> PacketBuffer {
    let mut packet = PacketBuffer::try_new(8, 32).unwrap();
    let mut payload = [0; 8];
    payload[..4].copy_from_slice(&0xa5a4_8965_u32.to_le_bytes());
    payload[4..].copy_from_slice(&value.to_le_bytes());
    packet.apply_outbound_flags(u16::MAX, 0x4801);
    packet.set_outbound_payload(&payload).unwrap();
    packet
}

fn bind_challenge_peer(
    owner: &mut HandshakeOwner<OwnedPeerKey>,
    provider: &mut PeerKeyProvider,
    peer: SocketAddr,
    state: u32,
) -> SessionId {
    let mut key = None;
    assert_eq!(provider.generate(&mut key), 0);
    let pending = PendingSelector(4);
    let established = EstablishedAssociation(5);
    let id = owner
        .admit(
            peer,
            pending,
            HandshakeRecord {
                state,
                key,
                metadata: metadata(u32::from(established.0)),
                reset_words: [7, 8],
            },
        )
        .ok()
        .unwrap();
    owner
        .bindings
        .associate(
            Selection {
                id,
                peer: HandshakePeer::from(peer),
                pending,
            },
            established,
        )
        .unwrap();
    id
}

struct DisconnectPolicy(Option<super::super::miss_admission::RetainedAdmission>);

impl MissAdmissionPolicy for DisconnectPolicy {
    fn reserve(&mut self, _: SocketAddr, _: &[u8]) -> Result<MissDecision, MissPolicyError> {
        panic!("disconnect must not reserve")
    }
    fn commit(
        &mut self,
        _: &MissReservation,
        _: super::super::miss_admission::RetainedAdmission,
    ) -> Result<(), MissPolicyError> {
        panic!("disconnect must not commit")
    }
    fn release(&mut self, _: &MissReservation) -> Result<(), MissPolicyError> {
        panic!("disconnect must not release an uncommitted reservation")
    }
}

impl super::super::miss_admission::RetireCommittedAdmission for DisconnectPolicy {
    fn retire_committed(&mut self, session: SessionId) -> bool {
        if !self.0.is_some_and(|entry| entry.session == session) {
            return false;
        }
        self.0 = None;
        true
    }
}

#[test]
fn disconnect_retires_exact_generation_and_old_verdict_cannot_approve_replacement() {
    use super::super::{
        admission_gate::{
            AdmissionOpenError, AdmissionProgress, AdmissionRejectReason, ContentVerdict,
            ContentVerdictEvent, PendingAuthRequest, SteamResultCorrelation, SteamVerdict,
            SteamVerdictEvent,
        },
        miss_admission::RetainedAdmission,
        server_input_windows::ServerInputRuntime,
    };

    let peer = source(1);
    let mut peers = PeerKeyProvider::new(1, HashMode::Ephemeral).unwrap();
    let mut handshake = owner(); // One registry slot, forcing reuse.
    let past = bind_challenge_peer(&mut handshake, &mut peers, peer, 6);
    let mut manager = WindowsInputManager::new(
        handshake,
        OuterAssociations::new(0, 0).unwrap(),
        control(0),
        values(),
        Arc::new(OwnedControlEvent::new(false, false).unwrap()),
    );
    let install = |manager: &mut LiveManager, id, expected_steam_id| {
        let local_key = 7;
        manager.prepare_pending_player(id, local_key, 0).unwrap();
        let entry = manager.owner.sessions.get_mut(id).unwrap();
        let player = entry.pending_player.as_mut().unwrap();
        assert_eq!(player.local_key, local_key);
        // Must be promoted into active auth phase before opening admission request.
        assert_eq!(
            manager.open_auth_request(id, expected_steam_id),
            Err(AdmissionOpenError::NotInAuthPhase)
        );
        let entry = manager.owner.sessions.get_mut(id).unwrap();
        entry.pending_player.as_mut().unwrap().queue_phase = LoginQueuePhase::UpdateSent;
        manager.auth_queue.active = Some(id);
        let request = manager.open_auth_request(id, expected_steam_id).unwrap();
        let entry = manager.owner.sessions.get(id).unwrap();
        let retained = RetainedAdmission {
            source: peer,
            session: id,
            pending: entry.pending,
            metadata: entry.record.metadata,
        };
        manager.cache.target = Some(peer);
        manager.cache.bytes[0] = request.request_id.get().to_le_bytes()[0];
        manager.cache.count = 1;
        (request, retained)
    };
    let (old_request, old_reservation) = install(&mut manager, past, 42);
    let mut sink = TestReply::default();
    let io = FixtureIo {
        source: peer,
        input: &[],
        reply: &mut sink,
        receive_calls: 0,
    };
    let mut runtime = ServerInputRuntime::new(
        io,
        manager,
        DisconnectPolicy(Some(old_reservation)),
        TestServices::default(),
    );
    assert!(runtime.disconnect(past));
    assert!(!runtime.disconnect(past));
    assert!(runtime.admission_policy().0.is_none());
    assert!(runtime.manager().owner.established_for_source(peer).is_none());
    assert!(runtime.manager().auth_queue.active.is_none());
    assert!(runtime.manager().cached_reply().is_none());
    assert!(runtime.manager().admission_gate().has_unclosed_stream_for_steam_id(42));
    assert_eq!(peers.live_records(), 0);

    let (io, mut manager, mut policy, services, _) = runtime.into_parts();
    let current = bind_challenge_peer(&mut manager.owner, &mut peers, peer, 6);
    assert_ne!(past, current);

    // Replacement session for the same SteamID must be blocked until old stream is proven closed.
    manager.prepare_pending_player(current, 7, 0).unwrap();
    manager.owner.sessions.get_mut(current).unwrap().pending_player.as_mut().unwrap().queue_phase = LoginQueuePhase::UpdateSent;
    manager.auth_queue.active = Some(current);
    assert_eq!(
        manager.open_auth_request(current, 42),
        Err(AdmissionOpenError::PriorProviderStreamUnclosed)
    );
    assert!(manager.mark_provider_stream_closed(42, old_request.request_id));
    assert!(!manager.admission_gate().has_unclosed_stream_for_steam_id(42));

    let current_request = manager.open_auth_request(current, 42).unwrap();
    assert_ne!(old_request.request_id, current_request.request_id);
    assert_eq!(old_request.expected_steam_id, current_request.expected_steam_id);
    assert_eq!(old_request.local_key, current_request.local_key);
    let entry = manager.owner.sessions.get(current).unwrap();
    let current_reservation = RetainedAdmission {
        source: peer,
        session: current,
        pending: entry.pending,
        metadata: entry.record.metadata,
    };
    manager.cache.target = Some(peer);
    manager.cache.bytes[0] = current_request.request_id.get().to_le_bytes()[0];
    manager.cache.count = 1;
    assert_eq!(old_reservation.pending, current_reservation.pending);
    policy.0 = Some(current_reservation);
    let mut runtime = ServerInputRuntime::new(io, manager, policy, services);
    assert!(!runtime.disconnect(past));
    assert_eq!(runtime.admission_policy().0, Some(current_reservation));
    assert_eq!(runtime.manager().auth_queue.active, Some(current));
    assert_eq!(
        runtime.manager().cached_reply(),
        Some((peer, &[current_request.request_id.get().to_le_bytes()[0]][..]))
    );

    let (io, mut manager, policy, services, _) = runtime.into_parts();
    let steam_id = current_request.expected_steam_id;
    assert_eq!(
        manager.apply_steam_verdict(SteamVerdictEvent {
            correlation: SteamResultCorrelation::Correlated(old_request),
            reported_steam_id: steam_id,
            verdict: SteamVerdict::Approved,
        }),
        Err(AdmissionRejectReason::UnknownOrStaleSession)
    );
    assert_eq!(
        manager.apply_steam_verdict(SteamVerdictEvent {
            correlation: SteamResultCorrelation::SteamIdOnly { steam_id },
            reported_steam_id: steam_id,
            verdict: SteamVerdict::Approved,
        }),
        Err(AdmissionRejectReason::SteamIdOnlyUnattributed)
    );
    assert_eq!(
        manager.apply_steam_verdict(SteamVerdictEvent {
            correlation: SteamResultCorrelation::Correlated(PendingAuthRequest {
                request_id: old_request.request_id,
                ..current_request
            }),
            reported_steam_id: steam_id,
            verdict: SteamVerdict::Approved,
        }),
        Err(AdmissionRejectReason::RequestIdMismatch)
    );
    // Steam approval alone is insufficient without Content/PBO approval.
    assert_eq!(
        manager.apply_steam_verdict(SteamVerdictEvent {
            correlation: SteamResultCorrelation::Correlated(current_request),
            reported_steam_id: steam_id,
            verdict: SteamVerdict::Approved,
        }),
        Ok(AdmissionProgress::AwaitingContent)
    );
    assert_eq!(
        manager.try_complete_admission(current),
        Err(AdmissionRejectReason::ContentVerdictMissing)
    );
    // Duplicate Steam verdict rejected.
    assert_eq!(
        manager.apply_steam_verdict(SteamVerdictEvent {
            correlation: SteamResultCorrelation::Correlated(current_request),
            reported_steam_id: steam_id,
            verdict: SteamVerdict::Approved,
        }),
        Err(AdmissionRejectReason::DuplicateSteamVerdict)
    );
    // Stale Content verdict rejected; current Content verdict completes readiness.
    assert_eq!(
        manager.apply_content_verdict(ContentVerdictEvent {
            session: current,
            local_key: current_request.local_key,
            expected_steam_id: steam_id,
            request_id: old_request.request_id,
            verdict: ContentVerdict::Approved,
        }),
        Err(AdmissionRejectReason::RequestIdMismatch)
    );
    assert_eq!(
        manager.apply_content_verdict(ContentVerdictEvent {
            session: current,
            local_key: current_request.local_key,
            expected_steam_id: steam_id,
            request_id: current_request.request_id,
            verdict: ContentVerdict::Approved,
        }),
        Ok(AdmissionProgress::ReadyForAdmission(current_request))
    );
    assert_eq!(manager.try_complete_admission(current), Ok(current_request));
    assert!(manager.admission_gate().is_admitted(current));
    assert_eq!(
        manager.try_complete_admission(current),
        Err(AdmissionRejectReason::AlreadyAdmitted)
    );

    let mut runtime = ServerInputRuntime::new(io, manager, policy, services);
    runtime.stop();
    assert!(runtime.disconnect(current));
    assert_eq!(runtime.manager().auth_queue.active, None);
    assert!(runtime.admission_policy().0.is_none());
    assert!(!runtime.manager().admission_gate().is_admitted(current));
    assert!(runtime.manager().admission_gate().has_unclosed_stream_for_steam_id(steam_id));
}

#[test]
fn admission_gate_cancel_revokes_partial_authority_and_live_ticket_remains_unavailable() {
    use super::super::admission_gate::{
        AdmissionOpenError, AdmissionProgress, AdmissionRejectReason, ContentVerdict,
        ContentVerdictEvent, SteamResultCorrelation, SteamVerdict, SteamVerdictEvent,
    };

    let peer_a = source(1);
    let peer_b = source(2);
    let mut peers = PeerKeyProvider::new(2, HashMode::Ephemeral).unwrap();
    let mut handshake = HandshakeOwner::new(2, 2).unwrap();
    let s1 = bind_challenge_peer(&mut handshake, &mut peers, peer_a, 6);
    let s2 = handshake
        .admit(
            peer_b,
            PendingSelector(5),
            HandshakeRecord {
                state: 6,
                key: None,
                metadata: metadata(6),
                reset_words: [0, 0],
            },
        )
        .ok()
        .unwrap();
    handshake
        .bindings
        .associate(
            Selection {
                id: s2,
                peer: HandshakePeer::from(peer_b),
                pending: PendingSelector(5),
            },
            EstablishedAssociation(6),
        )
        .unwrap();

    let mut manager = WindowsInputManager::new(
        handshake,
        OuterAssociations::new(0, 0).unwrap(),
        control(0),
        values(),
        Arc::new(OwnedControlEvent::new(false, false).unwrap()),
    );
    manager.prepare_pending_player(s1, 7, 0).unwrap();
    manager.owner.sessions.get_mut(s1).unwrap().pending_player.as_mut().unwrap().queue_phase =
        LoginQueuePhase::UpdateSent;
    manager.auth_queue.active = Some(s1);
    assert_eq!(manager.open_auth_request(s1, 0), Err(AdmissionOpenError::InvalidSteamId));

    let req = manager.open_auth_request(s1, 777).unwrap();
    assert_eq!(
        manager.apply_steam_verdict(SteamVerdictEvent {
            correlation: SteamResultCorrelation::Correlated(req),
            reported_steam_id: 777,
            verdict: SteamVerdict::Approved,
        }),
        Ok(AdmissionProgress::AwaitingContent)
    );

    // Live ticket fragment path must stay fail-closed even with an open request.
    let mut ticket_frame = [0; 24 + 17];
    ticket_frame[..2].copy_from_slice(&((24 + 17) as u16).to_le_bytes());
    ticket_frame[2] = 1;
    ticket_frame[24..28].copy_from_slice(&0x0e55_b00b_u32.to_le_bytes());
    ticket_frame[32..36].copy_from_slice(&1_u32.to_le_bytes());
    ticket_frame[36..40].copy_from_slice(&1_u32.to_le_bytes());
    let context = ServiceContext {
        input: InputOutcome {
            receive: OwnedReceiveOutcome {
                selected: manager.owner.established_for_source(peer_a),
                local: LocalReceiveOutcome {
                    status: 0,
                    path: LocalReceivePath::KnownTransformed,
                },
                transform_status: Some(0),
            },
            continuation: InputContinuation::Processed { alternate: false },
        },
        handler: None,
        outer_metadata: None,
    };
    assert_eq!(
        manager.reject_pending_ticket(peer_a, &ticket_frame, context),
        Err(JoinRequestError::SteamVerificationUnavailable)
    );

    // Cancel revokes Steam authority before content verdict can complete admission.
    assert!(manager.cancel_auth_request(s1));
    assert!(!manager.admission_gate().is_admitted(s1));
    assert_eq!(
        manager.apply_content_verdict(ContentVerdictEvent {
            session: s1,
            local_key: 7,
            expected_steam_id: 777,
            request_id: req.request_id,
            verdict: ContentVerdict::Approved,
        }),
        Err(AdmissionRejectReason::RequestCancelled)
    );
    assert_eq!(
        manager.try_complete_admission(s1),
        Err(AdmissionRejectReason::RequestCancelled)
    );

    // Replacement session for SteamID 777 is blocked while s1's stream is not proven closed.
    manager.auth_queue.active = None;
    manager.prepare_pending_player(s2, 8, 0).unwrap();
    manager.owner.sessions.get_mut(s2).unwrap().pending_player.as_mut().unwrap().queue_phase =
        LoginQueuePhase::UpdateSent;
    manager.auth_queue.active = Some(s2);
    assert_eq!(
        manager.open_auth_request(s2, 777),
        Err(AdmissionOpenError::PriorProviderStreamUnclosed)
    );
    assert!(manager.mark_provider_stream_closed(777, req.request_id));
    let replacement = manager.open_auth_request(s2, 777).unwrap();
    assert_ne!(replacement.request_id, req.request_id);
}

fn sealed_client_frame(
    client: &mut HandshakeOwner<OwnedPeerKey>,
    client_id: SessionId,
    state_footer: u8,
    flags: u16,
    sequence: u32,
    acknowledgment: u32,
    history_or_split: u64,
    payload: &[u8],
) -> Option<Vec<u8>> {
    let packet_len = 24 + payload.len();
    let mut wire = vec![0u8; packet_len + 2 + 40];
    wire[..2].copy_from_slice(&(packet_len as u16).to_le_bytes());
    wire[2..4].copy_from_slice(&flags.to_le_bytes());
    wire[8..12].copy_from_slice(&sequence.to_le_bytes());
    wire[12..16].copy_from_slice(&acknowledgment.to_le_bytes());
    wire[16..24].copy_from_slice(&history_or_split.to_le_bytes());
    wire[24..packet_len].copy_from_slice(payload);
    let hash = processed_output_hash(&wire[..packet_len], 0);
    wire[4..8].copy_from_slice(&hash.to_le_bytes());
    wire[packet_len..packet_len + 2]
        .copy_from_slice(&[state_footer | (packet_len >> 8) as u8, packet_len as u8]);
    let mut count = (packet_len + 2) as u64;
    let cap = wire.len() as u64;
    assert_eq!(
        client.transform_local_output(client_id, &mut wire, &mut count, cap),
        Ok(0)
    );
    if local_fallback_payload(&wire[..count as usize]).is_some() {
        return None;
    }
    wire.truncate(count as usize);
    Some(wire)
}

struct CompatServices;
impl ProcessedServices for CompatServices {
    type Error = &'static str;
    fn join_compatibility(&self) -> Option<JoinCompatibility> {
        Some(JoinCompatibility {
            minimum_word_e5: 130,
            maximum_word_e9: 130,
            required_build: 164_446,
        })
    }
    fn consume(
        &mut self,
        _: ServiceKind,
        _: &mut SocketAddr,
        _: &mut [u8],
        _: ServiceContext,
    ) -> Result<ServiceDisposition, Self::Error> {
        Err("unexpected app dispatch")
    }
}

#[test]
fn post_ccca_contract_all_header_control_cases_timer_refresh_retransmit_and_disconnect() {
    // Establish two genuinely paired CNG keys (client + server) via state 1->2->3.
    let rsa = rsa();
    let rsa_provider = RsaBindingProvider::new(1).unwrap();
    let peer = source(1);
    let server_addr = source(29402);

    let paired = (0..16).find_map(|_| {
        let mut server_peers = PeerKeyProvider::new(1, HashMode::Ephemeral).unwrap();
        let mut client_peers = PeerKeyProvider::new(1, HashMode::Ephemeral).unwrap();
        let mut server_crypto = WindowsHandshakeCrypto::new(&rsa, &rsa_provider, &mut server_peers);
        let mut client = owner();
        let mut wire = [0u8; 512];
        let mut size = wire.len() as u64;
        let client_id = client
            .start_state_one(
                NewStateOne {
                    source: server_addr,
                    pending: PendingSelector(0),
                    metadata: metadata(1),
                },
                &mut WindowsStateOneBackend::new(&rsa_provider, &mut client_peers),
                &[],
                &mut wire,
                &mut size,
                &mut None,
            )
            .unwrap()
            .session
            .unwrap();
        let mut manager = WindowsInputManager::new(
            owner(),
            OuterAssociations::new(256, 1).unwrap(),
            control(0),
            values(),
            Arc::new(OwnedControlEvent::new(false, false).unwrap()),
        );
        let mut sink = TestReply::default();
        let mut services = TestServices::default();

        // Step 0: [0,0] -> server pending
        let mut out = [0u8; 512];
        let mut count = out.len() as u64;
        let _ = manager
            .process(
                request(1, true),
                &mut server_crypto,
                &wire[..size as usize],
                &mut out,
                &mut count,
                ManagerConsumers {
                    reply: &mut sink,
                    processed: &mut services,
                },
            )
            .unwrap();
        let (_, reply0) = sink.calls.pop().unwrap();
        size = wire.len() as u64;
        client
            .process_state_one(
                client_id,
                &mut WindowsStateOneBackend::new(&rsa_provider, &mut client_peers),
                &reply0,
                &mut wire,
                &mut size,
                &mut None,
            )
            .unwrap();

        // Step 1: client step1 -> server reply
        if local_fallback_payload(&wire[..size as usize]).is_some() {
            return None;
        }
        count = out.len() as u64;
        let _ = manager
            .process(
                request(1, false),
                &mut server_crypto,
                &wire[..size as usize],
                &mut out,
                &mut count,
                ManagerConsumers {
                    reply: &mut sink,
                    processed: &mut services,
                },
            )
            .unwrap();
        let (_, reply1) = sink.calls.pop().unwrap();
        if local_fallback_payload(&reply1).is_some() {
            return None;
        }
        client
            .process_state_three(client_id, &reply1, &mut [], &mut 0, &mut None)
            .unwrap();

        // Step 2: client sends protected BBBA-like frame to promote server state 4 -> 6.
        let frame = sealed_client_frame(&mut client, client_id, 0x40, 0x0001, 1, 1, 0, &[0u8; 12])?;
        count = out.len() as u64;
        let _ = manager.process(
            request(1, false),
            &mut server_crypto,
            &frame,
            &mut out,
            &mut count,
            ManagerConsumers {
                reply: &mut sink,
                processed: &mut services,
            },
        );
        let (_, server_session) = manager.owner.established_for_source(peer)?;
        if manager.owner.record(server_session)?.state != 6 {
            return None;
        }
        drop(server_crypto);
        Some((manager, server_session, client, client_id, server_peers, client_peers))
    });
    let (mut manager, server_session, mut client, client_id, mut server_peers, _client_peers) =
        paired.expect("paired CNG keys must establish");

    let mut crypto = WindowsHandshakeCrypto::new(&rsa, &rsa_provider, &mut server_peers);
    let mut sink = TestReply::default();
    let mut compat = CompatServices;

    // Attach PendingPlayer at t = 1_000_000 us with AAA51A7E (seq = 1).
    let (mut pkt, payload) = manager
        .prepare_pending_player(server_session, 7, 1_000_000)
        .unwrap();
    assert_eq!(
        manager.submit_protected_join_packet(server_session, peer, &mut pkt, &mut sink),
        Ok(RawSendOutcome::Positive { bytes: 78 })
    );
    manager
        .owner
        .sessions
        .get_mut(server_session)
        .unwrap()
        .pending_player
        .as_mut()
        .unwrap()
        .channel
        .track_reliable_outbound(1, 0xc001, &payload, 1_000_000);
    sink.calls.clear();

    // 1. Retransmit due reliable AAA51A7E after INITIAL_RTO_US (at t = 1_000_000 + INITIAL_RTO_US),
    //    NOT 1 us before.
    let first_due = 1_000_000 + INITIAL_RTO_US;
    assert_eq!(manager.process_channel_timers_at(&mut sink, first_due - 1), Ok(None));
    assert_eq!(
        manager.process_channel_timers_at(&mut sink, first_due),
        Ok(Some(RawSendOutcome::Positive { bytes: 78 }))
    );
    assert_eq!(sink.calls.len(), 1);
    let (_, retx) = sink.calls.pop().unwrap();
    let mut decoded = [0u8; 128];
    let mut used = decoded.len() as u64;
    assert_eq!(
        client
            .receive_local(server_addr, &retx, &mut decoded, &mut used)
            .unwrap()
            .local
            .status,
        0
    );
    assert_eq!(u32::from_le_bytes(decoded[8..12].try_into().unwrap()), 1);
    // RTO doubled to 2 * INITIAL_RTO_US: no retransmit 1 us before the doubled deadline.
    assert_eq!(
        manager.process_channel_timers_at(&mut sink, first_due + INITIAL_RTO_US * 2 - 1),
        Ok(None)
    );

    // 2. Unvalidated datagrams (bad checksum, unknown source, below-floor seq=0)
    //    MUST NOT refresh last_verified_recv_us (1_000_000 us).
    let mut out = [0u8; 512];
    let mut count = out.len() as u64;
    let bad_crc = [0xaa_u8; 26];
    let _ = manager.process_at(
        request(1, false),
        &mut crypto,
        &bad_crc,
        &mut out,
        &mut count,
        ManagerConsumers {
            reply: &mut sink,
            processed: &mut compat,
        },
        5_000_000,
    );
    assert_eq!(manager.last_verified_recv_us(server_session), Some(1_000_000));

    let below_floor = (0..8)
        .find_map(|_| sealed_client_frame(&mut client, client_id, 0x40, 0x0240, 0, 1, 1, &[]))
        .unwrap();
    count = out.len() as u64;
    let res = manager
        .process_at(
            request(1, false),
            &mut crypto,
            &below_floor,
            &mut out,
            &mut count,
            ManagerConsumers {
                reply: &mut sink,
                processed: &mut compat,
            },
            5_100_000,
        )
        .unwrap();
    assert!(matches!(
        res.disposition,
        OutputDisposition::MatchedControl {
            disposition: MatchedControlDisposition::DuplicateOrBelowFloorDropped,
            reply: None,
            ..
        }
    ));
    assert!(sink.calls.is_empty());
    assert_eq!(manager.last_verified_recv_us(server_session), Some(1_000_000));

    // 3. 0x1000 bypass frame (even with 0x0200 set!) MUST NOT refresh timer,
    //    retire acks, or send 0x0400 reply.
    let bypass = (0..8)
        .find_map(|_| sealed_client_frame(&mut client, client_id, 0x40, 0x1240, 1, 1, 1, &[]))
        .unwrap();
    count = out.len() as u64;
    let res = manager
        .process_at(
            request(1, false),
            &mut crypto,
            &bypass,
            &mut out,
            &mut count,
            ManagerConsumers {
                reply: &mut sink,
                processed: &mut compat,
            },
            5_200_000,
        )
        .unwrap();
    assert!(matches!(
        res.disposition,
        OutputDisposition::MatchedControl {
            disposition: MatchedControlDisposition::BypassControlDropped,
            reply: None,
            ..
        }
    ));
    assert!(sink.calls.is_empty());
    assert_eq!(manager.last_verified_recv_us(server_session), Some(1_000_000));

    // 4. Valid 0x0040 header-only frame (seq=1, ack=1, history=1) refreshes timer
    //    to 5_300_000 us, retires AAA51A7E (seq=1), and sends NO immediate reply.
    let ack_only = (0..8)
        .find_map(|_| sealed_client_frame(&mut client, client_id, 0x40, 0x0040, 1, 1, 1, &[]))
        .unwrap();
    count = out.len() as u64;
    let res = manager
        .process_at(
            request(1, false),
            &mut crypto,
            &ack_only,
            &mut out,
            &mut count,
            ManagerConsumers {
                reply: &mut sink,
                processed: &mut compat,
            },
            5_300_000,
        )
        .unwrap();
    assert!(matches!(
        res.disposition,
        OutputDisposition::MatchedControl {
            disposition: MatchedControlDisposition::ChannelStateUpdated,
            reply: None,
            ..
        }
    ));
    assert!(sink.calls.is_empty());
    assert_eq!(manager.last_verified_recv_us(server_session), Some(5_300_000));
    // AAA51A7E was retired, so no retransmit occurs at 6_000_000 us.
    assert_eq!(manager.process_channel_timers_at(&mut sink, 6_000_000), Ok(None));

    // 5. Duplicate seq=1 MUST drop without refreshing timer (stays at 5_300_000 us).
    let dup_ack = (0..8)
        .find_map(|_| sealed_client_frame(&mut client, client_id, 0x40, 0x0240, 1, 1, 1, &[]))
        .unwrap();
    count = out.len() as u64;
    let res = manager
        .process_at(
            request(1, false),
            &mut crypto,
            &dup_ack,
            &mut out,
            &mut count,
            ManagerConsumers {
                reply: &mut sink,
                processed: &mut compat,
            },
            5_400_000,
        )
        .unwrap();
    assert!(matches!(
        res.disposition,
        OutputDisposition::MatchedControl {
            disposition: MatchedControlDisposition::DuplicateOrBelowFloorDropped,
            reply: None,
            ..
        }
    ));
    assert!(sink.calls.is_empty());
    assert_eq!(manager.last_verified_recv_us(server_session), Some(5_300_000));

    // 6. Valid 0x0240 (FLAG_ACK_REQUESTED | FLAG_CHANNEL_CONTROL, seq=2) MUST emit
    //    66-byte protected 0x0400 RTT-echo reply and refresh timer to 5_500_000 us.
    let probe = (0..8)
        .find_map(|_| sealed_client_frame(&mut client, client_id, 0x40, 0x0240, 2, 1, 1, &[]))
        .unwrap();
    count = out.len() as u64;
    let res = manager
        .process_at(
            request(1, false),
            &mut crypto,
            &probe,
            &mut out,
            &mut count,
            ManagerConsumers {
                reply: &mut sink,
                processed: &mut compat,
            },
            5_500_000,
        )
        .unwrap();
    assert!(matches!(
        res.disposition,
        OutputDisposition::MatchedControl {
            disposition: MatchedControlDisposition::RttEchoReplied,
            reply: Some(RawSendOutcome::Positive { bytes: 66 }),
            ..
        }
    ));
    assert_eq!(manager.last_verified_recv_us(server_session), Some(5_500_000));
    let (_, rtt_wire) = sink.calls.pop().unwrap();
    used = decoded.len() as u64;
    assert_eq!(
        client
            .receive_local(server_addr, &rtt_wire, &mut decoded, &mut used)
            .unwrap()
            .local
            .status,
        0
    );
    let rtt_hdr = MatchedControlHeader::decode(&decoded[..used as usize]).unwrap();
    assert_eq!(rtt_hdr.flags, FLAG_RTT_ECHO_ACK);
    assert_eq!(rtt_hdr.acknowledgment, 2);
    assert_eq!(rtt_hdr.history_width(), 32);
    assert_eq!(rtt_hdr.history & 0b11, 0b11); // seqs 2 and 1 received!

    // 7. Reliable 0x8040 frame (seq=3, no 0x0200) -> no immediate reply, then
    //    process_channel_timers emits 24B 0x0040 ACK frame.
    let rel_ctrl = (0..8)
        .find_map(|_| sealed_client_frame(&mut client, client_id, 0x40, 0x8040, 3, 1, 1, &[]))
        .unwrap();
    count = out.len() as u64;
    let res = manager
        .process_at(
            request(1, false),
            &mut crypto,
            &rel_ctrl,
            &mut out,
            &mut count,
            ManagerConsumers {
                reply: &mut sink,
                processed: &mut compat,
            },
            5_600_000,
        )
        .unwrap();
    assert!(matches!(
        res.disposition,
        OutputDisposition::MatchedControl {
            disposition: MatchedControlDisposition::ChannelStateUpdated,
            reply: None,
            ..
        }
    ));
    assert!(sink.calls.is_empty());
    assert_eq!(
        manager.process_channel_timers_at(&mut sink, 5_601_000),
        Ok(Some(RawSendOutcome::Positive { bytes: 66 }))
    );
    let (_, ack_wire) = sink.calls.pop().unwrap();
    used = decoded.len() as u64;
    assert_eq!(
        client
            .receive_local(server_addr, &ack_wire, &mut decoded, &mut used)
            .unwrap()
            .local
            .status,
        0
    );
    let ack_hdr = MatchedControlHeader::decode(&decoded[..used as usize]).unwrap();
    assert_eq!(ack_hdr.flags, FLAG_CHANNEL_CONTROL);
    assert_eq!(ack_hdr.acknowledgment, 3);
    assert_eq!(ack_hdr.history_width(), 64);
    assert_eq!(ack_hdr.history & 0b111, 0b111);

    // 8. 0x0100 sideband frame (W=32) must NOT treat upper sideband bytes as history bits [32..63].
    let split_history = 1_u64 | (0xdead_beef_u64 << 32);
    let rate_frame = (0..8)
        .find_map(|_| {
            sealed_client_frame(&mut client, client_id, 0x40, 0x0140, 4, 1, split_history, &[])
        })
        .unwrap();
    let parsed_rate = MatchedControlHeader {
        flags: 0x0140,
        sequence: 4,
        acknowledgment: 1,
        history: 1,
        sideband: Some(0xdead_beef),
        payload_length: 0,
    };
    assert_eq!(parsed_rate.history_width(), 32);
    count = out.len() as u64;
    let res = manager
        .process_at(
            request(1, false),
            &mut crypto,
            &rate_frame,
            &mut out,
            &mut count,
            ManagerConsumers {
                reply: &mut sink,
                processed: &mut compat,
            },
            5_700_000,
        )
        .unwrap();
    assert!(matches!(
        res.disposition,
        OutputDisposition::MatchedControl {
            disposition: MatchedControlDisposition::ChannelStateUpdated,
            ..
        }
    ));
    assert_eq!(manager.last_verified_recv_us(server_session), Some(5_700_000));

    // 9. A protected extended ACK is consumed as control even with FLAG_APP_PAYLOAD.
    let mut ext_ack_payload = [0u8; 20];
    ext_ack_payload[..4].copy_from_slice(&0xb18a_c212_u32.to_le_bytes());
    let ext_ack = (0..8)
        .find_map(|_| {
            sealed_client_frame(
                &mut client,
                client_id,
                0x40,
                0x0041,
                5,
                1,
                1,
                &ext_ack_payload,
            )
        })
        .unwrap();
    count = out.len() as u64;
    let result = manager
        .process_at(
            request(1, false),
            &mut crypto,
            &ext_ack,
            &mut out,
            &mut count,
            ManagerConsumers {
                reply: &mut sink,
                processed: &mut compat,
            },
            5_800_000,
        )
        .unwrap();
    assert!(matches!(
        result.disposition,
        OutputDisposition::MatchedControl {
            disposition: MatchedControlDisposition::ChannelStateUpdated,
            reply: None,
            ..
        }
    ));

    // 10. 10-second inactivity check & generation-guarded disconnect completion (Contract 4 & 5).
    assert!(!manager.is_pending_session_inactive(server_session, 15_799_999));
    assert!(manager.is_pending_session_inactive(server_session, 15_800_000));
    assert_eq!(
        manager.inactive_pending_sessions(15_800_000),
        vec![server_session]
    );

    // Capture token for old generation, then complete disconnect via outbound sendto.
    sink.next = Some(Err("simulated send failure"));
    let outcome = manager
        .dispatch_server_disconnect(server_session, 4, &mut sink)
        .unwrap();
    let DisconnectCompletionOutcome::Retired { token: old_token, send_result } = outcome else {
        panic!("expected retirement");
    };
    assert_eq!(send_result, DisconnectSendResult::SendFailed);
    assert_eq!(sink.calls.len(), 1);
    let (_, disconnect_wire) = sink.calls.pop().unwrap();
    used = decoded.len() as u64;
    assert_eq!(
        client
            .receive_local(server_addr, &disconnect_wire, &mut decoded, &mut used)
            .unwrap()
            .local
            .status,
        0
    );
    assert_eq!(
        u16::from_le_bytes(decoded[2..4].try_into().unwrap()),
        FLAG_URGENT | FLAG_APP_PAYLOAD
    );
    assert_eq!(
        u32::from_le_bytes(decoded[24..28].try_into().unwrap()),
        0x7778_14a1
    );

    // Rebind the same slot with the same local_key=7 and prove stale completion token
    // CANNOT retire the replacement generation.
    let replacement = bind_challenge_peer(&mut manager.owner, &mut server_peers, peer, 6);
    assert_ne!(replacement, server_session);
    let _ = manager.prepare_pending_player(replacement, 7, 16_000_000).unwrap();
    assert_eq!(
        manager.complete_server_disconnect(
            old_token,
            DisconnectSendResult::Dispatched { bytes: 70 },
        ),
        DisconnectCompletionOutcome::RejectedStaleOrMismatched {
            token: old_token,
            send_result: DisconnectSendResult::Dispatched { bytes: 70 },
        }
    );
    assert!(manager.owner.sessions.get(replacement).is_some());
}

#[test]
fn ccca_gate_requires_a_current_protected_challenge_and_consumes_it_once() {
    use std::num::NonZeroU32;

    let compatibility = JoinCompatibility {
        minimum_word_e5: 130,
        maximum_word_e9: 130,
        required_build: 164_446,
    };
    let destination = source(1);
    let mut peers = PeerKeyProvider::new(1, HashMode::Ephemeral).unwrap();
    let mut handshake = owner();
    let id = bind_challenge_peer(&mut handshake, &mut peers, destination, 6);
    let mut manager = WindowsInputManager::new(
        handshake,
        OuterAssociations::new(0, 0).unwrap(),
        control(0),
        values(),
        OwnedControlEvent::new(false, false).unwrap(),
    );
    let selected = manager.owner.established_for_source(destination);
    let context = ServiceContext {
        input: InputOutcome {
            receive: OwnedReceiveOutcome {
                selected,
                local: LocalReceiveOutcome {
                    status: 0,
                    path: LocalReceivePath::KnownTransformed,
                },
                transform_status: Some(0),
            },
            continuation: InputContinuation::Processed { alternate: false },
        },
        handler: None,
        outer_metadata: None,
    };
    let now = Instant::now();
    let challenge = NonZeroU32::new(13).unwrap();
    let expires = now + Duration::from_secs(8);
    manager.owner.sessions.get_mut(id).unwrap().join_challenge = Some((challenge, expires));
    let mut frame = [0; 24 + 0x105];
    frame[2] = 1;
    frame[24..28].copy_from_slice(&0xccca_5e62_u32.to_le_bytes());
    frame[28..32].copy_from_slice(b"DayZ");
    frame[24 + 0xe5..24 + 0xe9].copy_from_slice(&130_i32.to_le_bytes());
    frame[24 + 0xe9..24 + 0xed].copy_from_slice(&130_i32.to_le_bytes());
    frame[24 + 0xf5..24 + 0xf9].copy_from_slice(&164_446_u32.to_le_bytes());
    frame[24 + 0xfb..24 + 0xff].copy_from_slice(&20_u32.to_le_bytes());

    assert_eq!(
        manager.check_join_request(destination, &frame[..frame.len() - 1], context, compatibility, now),
        Err(JoinRequestError::InvalidPayload)
    );
    assert_eq!(
        manager.check_join_request(destination, &frame, context, compatibility, now),
        Err(JoinRequestError::ChallengeMismatch)
    );
    frame[24 + 0x101..].copy_from_slice(&challenge.get().to_le_bytes());
    let mut plain = context;
    plain.input.receive.local.path = LocalReceivePath::KnownOriginalFallback;
    assert_eq!(
        manager.check_join_request(destination, &frame, plain, compatibility, now),
        Err(JoinRequestError::Unprotected)
    );
    assert_eq!(
        manager.check_join_request(source(2), &frame, context, compatibility, now),
        Err(JoinRequestError::PeerUnavailable)
    );
    assert_eq!(
        manager.check_join_request(destination, &frame, context, compatibility, now),
        Ok(Some((id, 20)))
    );
    assert_eq!(
        manager.check_join_request(destination, &frame, context, compatibility, now),
        Err(JoinRequestError::ChallengeMissing)
    );
    manager.owner.sessions.get_mut(id).unwrap().join_challenge = Some((challenge, now));
    assert_eq!(
        manager.check_join_request(destination, &frame, context, compatibility, now),
        Err(JoinRequestError::ChallengeExpired)
    );

    manager.owner.sessions.get_mut(id).unwrap().join_challenge = Some((challenge, expires));
    frame[24 + 0xfb..24 + 0xff].copy_from_slice(&19_u32.to_le_bytes());
    assert_eq!(
        manager.check_join_request(destination, &frame, context, compatibility, now),
        Err(JoinRequestError::SignGate)
    );
    assert!(manager.owner.sessions.get(id).unwrap().join_challenge.is_none());

    manager.owner.sessions.get_mut(id).unwrap().join_challenge = Some((challenge, expires));
    frame[24 + 0xfb..24 + 0xff].copy_from_slice(&20_u32.to_le_bytes());
    frame[24 + 0xf5..24 + 0xf9].copy_from_slice(&164_200_u32.to_le_bytes());
    assert_eq!(
        manager.check_join_request(destination, &frame, context, compatibility, now),
        Err(JoinRequestError::IncompatibleBuild)
    );
}

#[test]
fn join_challenge_uses_bound_key_and_state_footer() {
    let destination = source(1);
    for (state, footer) in [(5, 0x40), (6, 0x50)] {
        let mut provider = PeerKeyProvider::new(1, HashMode::Ephemeral).unwrap();
        let mut handshake = owner();
        let id = bind_challenge_peer(&mut handshake, &mut provider, destination, state);
        let mut manager = WindowsInputManager::new(
            handshake,
            OuterAssociations::new(0, 0).unwrap(),
            control(0),
            values(),
            (),
        );
        let mut packet = join_challenge_packet(1);
        let mut sink = TestReply::default();
        assert_eq!(
            manager.submit_join_challenge(id, destination, &mut packet, &mut sink),
            Ok(RawSendOutcome::Positive { bytes: 74 }),
        );
        let [(peer, submitted)] = sink.calls.as_mut_slice() else {
            panic!("expected exactly one submission");
        };
        assert_eq!(*peer, destination);
        let record = &mut manager.owner.sessions.get_mut(id).unwrap().record;
        let mut count = submitted.len() as u64;
        assert_eq!(
            record
                .key
                .as_mut()
                .unwrap()
                .transform(submitted, &mut count),
            Ok(0)
        );
        assert_eq!(count, 34);
        assert_eq!(&submitted[..32], packet.bytes());
        assert_eq!(
            validate_processed_output(&mut submitted[..32], 32, false),
            Ok(EnvelopeDecision::Dispatch)
        );
        assert_eq!(submitted[32..34], [footer, 32]);
        assert_eq!(record.reset_words, [0; 2]);
    }
}

#[test]
fn join_challenge_rejects_wrong_peer_and_stale_generation_without_effects() {
    let destination = source(1);
    let mut provider = PeerKeyProvider::new(1, HashMode::Ephemeral).unwrap();
    let mut handshake = owner();
    let stale = bind_challenge_peer(&mut handshake, &mut provider, destination, 5);
    drop(handshake.remove(stale).unwrap());
    let id = bind_challenge_peer(&mut handshake, &mut provider, destination, 5);
    let mut manager = WindowsInputManager::new(
        handshake,
        OuterAssociations::new(0, 0).unwrap(),
        control(0),
        values(),
        (),
    );
    let before = manager
        .owner
        .record(id)
        .unwrap()
        .key
        .as_ref()
        .unwrap()
        .outbound_state();
    let mut packet = join_challenge_packet(1);
    let mut sink = TestReply::default();
    for (session, peer) in [(stale, destination), (id, source(2))] {
        assert_eq!(
            manager.submit_join_challenge(session, peer, &mut packet, &mut sink),
            Err(JoinChallengeOutputError::PeerUnavailable),
        );
    }
    let mut empty_challenge = join_challenge_packet(0);
    assert_eq!(
        manager.submit_join_challenge(id, destination, &mut empty_challenge, &mut sink),
        Err(JoinChallengeOutputError::InvalidPacket),
    );
    assert!(sink.calls.is_empty());
    assert_eq!(packet.bytes()[4..8], [0; 4]);
    let record = manager.owner.record(id).unwrap();
    assert_eq!(record.key.as_ref().unwrap().outbound_state(), before);
    assert_eq!(record.reset_words, [7, 8]);
}

#[test]
fn join_challenge_dispatch_requires_channel_header_and_reuses_issued_value() {
    struct ChannelFixture {
        header: Option<PacketBuffer>,
        calls: usize,
    }
    impl ProcessedServices for ChannelFixture {
        type Error = &'static str;

        fn prepare_join_challenge(
            &mut self,
            _: SocketAddr,
            _: &[u8],
            _: ServiceContext,
            payload: &[u8; 8],
        ) -> Option<&mut PacketBuffer> {
            self.calls += 1;
            let header = self.header.as_mut()?;
            header.reset();
            header.set_outbound_payload(payload).unwrap();
            header.apply_outbound_flags(u16::MAX, 0x4801);
            Some(header)
        }

        fn consume(
            &mut self,
            _: ServiceKind,
            _: &mut SocketAddr,
            _: &mut [u8],
            _: ServiceContext,
        ) -> Result<ServiceDisposition, Self::Error> {
            Err("fixture has no other service")
        }
    }

    let destination = source(1);
    let mut peers = PeerKeyProvider::new(1, HashMode::Ephemeral).unwrap();
    let mut handshake = owner();
    let id = bind_challenge_peer(&mut handshake, &mut peers, destination, 5);
    let mut manager = WindowsInputManager::new(
        handshake,
        OuterAssociations::new(0, 0).unwrap(),
        control(0),
        values(),
        OwnedControlEvent::new(true, false).unwrap(),
    );
    let rsa = rsa();
    let public = RsaBindingProvider::new(1).unwrap();
    let mut crypto = WindowsHandshakeCrypto::new(&rsa, &public, &mut peers);
    let mut services = ChannelFixture {
        header: None,
        calls: 0,
    };
    let mut sink = TestReply::default();

    for attempt in 0..3 {
        let mut wire = [0; 78];
        wire[..2].copy_from_slice(&36_u16.to_le_bytes());
        wire[2] = 1;
        wire[24..28].copy_from_slice(&0xbbba_1564_u32.to_le_bytes());
        wire[28..32].copy_from_slice(b"DayZ");
        let hash = processed_output_hash(&wire[..36], 0);
        wire[4..8].copy_from_slice(&hash.to_le_bytes());
        wire[36..38].copy_from_slice(&[0x50, 36]);
        let mut count = 38;
        let capacity = wire.len() as u64;
        assert_eq!(
            manager
                .owner
                .transform_local_output(id, &mut wire, &mut count, capacity),
            Ok(0)
        );
        let mut output = [0; 128];
        let mut count = output.len() as u64;
        let result = manager.process(
            request(1, false),
            &mut crypto,
            &wire,
            &mut output,
            &mut count,
            ManagerConsumers {
                reply: &mut sink,
                processed: &mut services,
            },
        );
        if attempt == 0 {
            assert!(matches!(
                result.unwrap_err().cause,
                ManagerCause::Service { .. }
            ));
            assert!(
                manager
                    .owner
                    .sessions
                    .get(id)
                    .unwrap()
                    .join_challenge
                    .is_none()
            );
            assert!(sink.calls.is_empty());
            services.header = Some(PacketBuffer::try_new(8, 32).unwrap());
        } else {
            assert_eq!(
                result.unwrap().disposition,
                OutputDisposition::Reply(RawSendOutcome::Positive { bytes: 74 }),
            );
        }
    }
    assert_eq!(services.calls, 3);
    assert_eq!(sink.calls.len(), 2);
    let entry = manager.owner.sessions.get_mut(id).unwrap();
    let (challenge, _) = entry.join_challenge.unwrap();
    let key = entry.record.key.as_mut().unwrap();
    for (peer, mut sent) in sink.calls {
        let mut count = sent.len() as u64;
        assert_eq!(peer, destination);
        assert_eq!(key.transform(&mut sent, &mut count), Ok(0));
        assert_eq!(&sent[24..28], &0xa5a4_8965_u32.to_le_bytes());
        assert_eq!(&sent[28..32], &challenge.get().to_le_bytes());
    }
}

#[test]
fn kind_one_timer_state_cache_bounds_and_low32_status_are_distinct() {
    let event = OwnedControlEvent::new(true, false).unwrap();
    let mut manager = WindowsInputManager::new(
        owner(),
        OuterAssociations::new(256, 1).unwrap(),
        control(1),
        values(),
        event,
    );
    let bytes = [0xaa; 600];
    let effect = manager
        .effects::<TestReply, TestServices>(
            source(1),
            pending_input(0x1234_0000_0000_0000),
            handler(1),
            &bytes,
            512,
        )
        .unwrap();
    assert_eq!(effect.code, 1);
    assert_eq!(manager.cached_reply(), Some((source(1), &bytes[..512])));
    assert_eq!(manager.control().timer_bits, 0x4075_e000_0000_0000);
    assert_eq!(
        manager
            .effects::<TestReply, TestServices>(
                source(2),
                pending_input(0),
                handler(1),
                &bytes,
                600
            )
            .unwrap()
            .code,
        1
    );
    assert_eq!(manager.cached_reply(), Some((source(1), &bytes[..512])));
    manager.control.state = 0;
    manager.control.timer_bits = 0;
    assert_eq!(
        manager
            .effects::<TestReply, TestServices>(
                source(2),
                pending_input(0),
                handler(1),
                &[],
                u64::MAX
            )
            .unwrap()
            .code,
        2
    );
    assert_eq!(manager.control.timer_bits, 0x4075_e000_0000_0000);
    assert_eq!(manager.cached_reply(), Some((source(1), &bytes[..512])));
    manager.control.state = 1;
    let error = manager
        .effects::<TestReply, TestServices>(source(2), pending_input(0), handler(1), &[], 1)
        .err()
        .unwrap();
    assert_eq!(error.phase, ManagerPhase::TimerPublished);
    assert_eq!(error.cause, ManagerCause::InvalidOutputLength);
    assert_eq!(manager.cached_reply(), Some((source(1), &bytes[..512])));
    let effect = manager
        .effects::<TestReply, TestServices>(source(2), pending_input(7), handler(0), &[], 0)
        .unwrap();
    assert_eq!(effect.code, 2);
    assert_eq!(manager.control.state, 1);
    assert!(!manager.control.flag);
    assert_eq!(manager.notifier().wait_millis(0), Ok(EventWait::Timeout));
    assert_eq!(
        manager
            .effects::<TestReply, TestServices>(source(2), pending_input(0), None, &[], 0)
            .err()
            .unwrap()
            .cause,
        ManagerCause::MissingHandlerOutput
    );
    assert_eq!(
        manager
            .effects::<TestReply, TestServices>(source(2), pending_input(0), handler(99), &[], 0)
            .unwrap()
            .code,
        2
    );
}

#[test]
fn genuine_control_miss_continues_and_real_notification_or_error_follows_publication() {
    let event = Arc::new(OwnedControlEvent::new(false, false).unwrap());
    let mut manager = WindowsInputManager::new(
        owner(),
        OuterAssociations::new(256, 1).unwrap(),
        control(1),
        values(),
        event.clone(),
    );
    std::thread::scope(|scope| {
        let waiter = scope.spawn(|| event.wait_millis(1000));
        let effect = manager
            .effects::<TestReply, TestServices>(source(1), pending_input(0), handler(0), &[], 0)
            .unwrap();
        assert_eq!(effect.code, 2);
        assert_eq!(effect.update, Some(ControlUpdate::Missing));
        assert_eq!(waiter.join().unwrap(), Ok(EventWait::Signaled));
    });
    assert_eq!(manager.control.state, 2);
    assert!(manager.control.flag);
    let mut manager = WindowsInputManager::new(
        owner(),
        OuterAssociations::new(256, 1).unwrap(),
        control(1),
        values(),
        ErrorNotifier { calls: 0 },
    );
    let error = manager
        .effects::<TestReply, TestServices>(source(1), pending_input(0), handler(0), &[], 0)
        .err()
        .unwrap();
    assert_eq!(error.phase, ManagerPhase::ManagerControlPublished);
    assert_eq!(error.cause, ManagerCause::Signal("test notifier error"));
    assert_eq!(manager.control.state, 2);
    assert!(manager.control.flag);
    assert_eq!(manager.notifier.calls, 1);
}

type LiveManager = WindowsInputManager<Arc<OwnedControlEvent>>;
use super::super::service_windows::{
    EndpointService, MissingServiceImplementation, OwnedProcessedServices, OwnedServiceError,
    UnavailableAlternateService, UnavailableServiceOwner,
};
use crate::service_owners::ServiceOwners;
type LiveError = ManagerError<
    ControlEventError,
    &'static str,
    OwnedServiceError<MissingServiceImplementation, MissingServiceImplementation>,
>;
struct Step {
    result: Result<ManagerOutcome, LiveError>,
    bytes: [u8; 2048],
    count: u64,
}
use super::super::input_driver_windows::{
    DatagramIo, DatagramPoll, InputBuffers, WindowsInputDriver,
};
use super::super::miss_admission::{
    MissAdmissionPolicy, MissDecision, MissPolicyError, MissReservation,
};

// In-memory I/O fixture only. Actual raw socket lifecycle retains its separate gate.
struct FixtureIo<'a> {
    source: SocketAddr,
    input: &'a [u8],
    reply: &'a mut TestReply,
    receive_calls: usize,
}
impl ReplySink for FixtureIo<'_> {
    type Error = &'static str;
    fn submit(
        &mut self,
        source: SocketAddr,
        bytes: &[u8],
    ) -> Result<RawSendOutcome, Self::Error> {
        self.reply.submit(source, bytes)
    }
}
impl DatagramIo for FixtureIo<'_> {
    type ReceiveError = &'static str;
    fn receive(&mut self, storage: &mut [u8; 2047]) -> Result<DatagramPoll, Self::ReceiveError> {
        self.receive_calls += 1;
        let prefix = storage
            .get_mut(..self.input.len())
            .ok_or("fixture too large")?;
        prefix.copy_from_slice(self.input);
        Ok(DatagramPoll::Received {
            source: self.source,
            length: prefix.len(),
        })
    }
}
struct FixtureAdmission(PendingAdmission);
impl MissAdmissionPolicy for FixtureAdmission {
    fn reserve(&mut self, _: SocketAddr, _: &[u8]) -> Result<MissDecision, MissPolicyError> {
        Ok(match self.0 {
            PendingAdmission::Disabled => MissDecision::Disabled,
            PendingAdmission::Enabled { pending, metadata } => {
                MissDecision::Reserved(MissReservation {
                    token: 1,
                    pending,
                    metadata,
                })
            }
        })
    }
    fn commit(
        &mut self,
        _: &MissReservation,
        _: super::super::miss_admission::RetainedAdmission,
    ) -> Result<(), MissPolicyError> {
        Ok(())
    }
    fn release(&mut self, _: &MissReservation) -> Result<(), MissPolicyError> {
        Ok(())
    }
}

fn step(
    manager: &mut LiveManager,
    crypto: &mut WindowsHandshakeCrypto<'_>,
    req: HandshakeInputRequest,
    bytes: &[u8],
    sink: &mut TestReply,
) -> Step {
    let mut buffers = InputBuffers::new();
    let endpoint = Arc::new(EndpointService::new(req.source, UnavailableServiceOwner));
    let mut processed = OwnedProcessedServices::for_initial_hook(
        ServiceOwners::new(1).unwrap(),
        None,
        Some(UnavailableAlternateService),
    );
    assert!(processed.register_endpoint(Arc::clone(&endpoint)).is_ok());
    let mut driver = WindowsInputDriver::new(FixtureIo {
        source: req.source,
        input: bytes,
        reply: sink,
        receive_calls: 0,
    });
    let result = match driver
        .poll_once(
            manager,
            crypto,
            &mut FixtureAdmission(req.admission),
            &mut processed,
            &mut buffers,
        )
        .unwrap()
        .into_parts()
    {
        (
            DatagramPoll::Received {
                source,
                length: received_bytes,
            },
            Some(result),
        ) => {
            assert_eq!(source, req.source);
            assert_eq!(received_bytes, bytes.len());
            result
        }
        _ => panic!("fixture must enter manager exactly once"),
    };
    assert_eq!(driver.into_io().receive_calls, 1);
    // Explicit fixture teardown, not an inferred native scheduling rule.
    // Established manager keys/maps remain for later exchange steps.
    assert!(processed.unregister_endpoint(&endpoint));
    assert!(processed.owners().is_empty());
    assert_eq!(Arc::strong_count(&endpoint), 1);
    Step {
        result,
        bytes: buffers.output,
        count: buffers.count,
    }
}
fn packet(step: &Step) -> &[u8] {
    &step.bytes[..step.count as usize]
}

// As in N108, at most8 whole exchanges select the intended local branch without
// altering ciphertext or bypassing the original type6 classifier. Not client proof.
fn exchange(mode: HashMode, partial_outer: bool) -> bool {
    let rsa = rsa();
    let public = RsaBindingProvider::new(1).unwrap();
    let mut lp = PeerKeyProvider::new(1, mode).unwrap();
    let mut rp = PeerKeyProvider::new(1, mode).unwrap();
    let mut lo = owner();
    let mut initial = [0xee; 512];
    let mut initial_count = 512;
    let a = lo
        .start_state_one(
            NewStateOne {
                source: source(2),
                pending: PendingSelector(12),
                metadata: metadata(0x5678_0066),
            },
            &mut WindowsStateOneBackend::new(&public, &mut lp),
            &[],
            &mut initial,
            &mut initial_count,
            &mut None,
        )
        .unwrap()
        .session
        .unwrap();
    let le = Arc::new(OwnedControlEvent::new(true, false).unwrap());
    let re = Arc::new(OwnedControlEvent::new(true, false).unwrap());
    let mut left = WindowsInputManager::new(
        lo,
        OuterAssociations::new(256, 1).unwrap(),
        control(1),
        values(),
        le.clone(),
    );
    let mut right = WindowsInputManager::new(
        owner(),
        OuterAssociations::new(256, usize::from(!partial_outer)).unwrap(),
        control(0),
        values(),
        re.clone(),
    );
    let mut lc = WindowsHandshakeCrypto::new(&rsa, &public, &mut lp);
    let mut rc = WindowsHandshakeCrypto::new(&rsa, &public, &mut rp);
    let mut ls = TestReply::default();
    let mut rs = TestReply::default();
    let req = HandshakeInputRequest {
        source: source(1),
        admission: PendingAdmission::Enabled {
            pending: PendingSelector(11),
            metadata: metadata(0x1234_0065),
        },
    };

    let one = step(
        &mut right,
        &mut rc,
        req,
        &initial[..initial_count as usize],
        &mut rs,
    );
    assert_eq!(one.result.as_ref().unwrap().wrapper_code, 1);
    assert_eq!(one.result.as_ref().unwrap().handler.unwrap().kind, 3);
    assert_eq!(rs.calls.len(), 1);
    assert_eq!(rs.calls[0].1, packet(&one));
    let b = right.owner.pending_for_source(source(1)).unwrap().1;
    let two = step(&mut left, &mut lc, request(2, false), packet(&one), &mut ls);
    assert_eq!(two.result.as_ref().unwrap().wrapper_code, 1);
    assert_eq!(two.result.as_ref().unwrap().handler.unwrap().kind, 1);
    assert_eq!(left.cached_reply(), Some((source(2), packet(&two))));
    assert_eq!(left.control.timer_bits, 0x4075_e000_0000_0000);
    assert_eq!(ls.calls[0].1, packet(&two));
    if local_fallback_payload(packet(&two)).is_some() {
        return false;
    }
    let three = step(
        &mut right,
        &mut rc,
        request(1, false),
        packet(&two),
        &mut rs,
    );
    assert_eq!(three.result.as_ref().unwrap().handler.unwrap().kind, 3);
    assert_eq!(rs.calls.len(), 2);
    assert_eq!(rs.calls[1].1, packet(&three));
    if local_fallback_payload(packet(&three)).is_some() {
        return false;
    }
    let outbound_before = left
        .owner
        .record(a)
        .unwrap()
        .key
        .as_ref()
        .unwrap()
        .outbound_state();
    let four = step(
        &mut left,
        &mut lc,
        request(2, false),
        packet(&three),
        &mut ls,
    );
    let completed = four.result.as_ref().unwrap();
    assert_eq!(completed.wrapper_code, 2);
    assert_eq!(completed.disposition, OutputDisposition::NoData);
    assert_eq!(
        completed.control_update,
        Some(ControlUpdate::Updated { session: a })
    );
    assert_eq!(left.owner.record_control(a), Some(values().client));
    assert_eq!(
        left.owner
            .record(a)
            .unwrap()
            .key
            .as_ref()
            .unwrap()
            .outbound_state(),
        outbound_before
    );
    assert_eq!(left.owner.record(a).unwrap().reset_words, [0, 0]);
    assert_eq!(left.control.state, 2);
    assert!(left.control.flag);
    assert_eq!(le.wait_millis(0), Ok(EventWait::Signaled));
    assert_eq!(ls.calls.len(), 1); // kind0 is not a reply

    let frame = frame();
    let mut encrypted = [0; 512];
    encrypted[..24].copy_from_slice(&frame);
    encrypted[24..26].copy_from_slice(&[0x40, 24]);
    let mut n = 26;
    assert_eq!(
        left.owner
            .transform_local_output(a, &mut encrypted, &mut n, 512),
        Ok(0)
    );
    if local_fallback_payload(&encrypted[..n as usize]).is_some() {
        return false;
    }
    let five = step(
        &mut right,
        &mut rc,
        request(1, false),
        &encrypted[..n as usize],
        &mut rs,
    );
    let error = five.result.as_ref().unwrap_err();
    assert_eq!(error.handler.unwrap().kind, 2);
    assert_eq!(right.owner.record(b).unwrap().state, 6);
    assert_eq!(right.owner.record_control(b), Some(values().server));
    assert_eq!(right.control.state, 0); // kind2 does not publish manager state2
    assert!(!right.control.flag);
    assert_eq!(re.wait_millis(0), Ok(EventWait::Timeout));
    assert_eq!(right.outer.indexed(101).unwrap().metadata, 0x1234_0065);
    assert_eq!(right.outer.len(), usize::from(!partial_outer));
    assert_eq!(five.count, 24);
    assert_eq!(packet(&five), frame);
    if partial_outer {
        assert_eq!(error.phase, ManagerPhase::EstablishedControlApplied);
        assert_eq!(
            error.cause,
            ManagerCause::Outer(OuterRegistrationError::AfterSlot(OuterInsertCause::Full))
        );
    } else {
        assert_eq!(error.phase, ManagerPhase::EnvelopeChecked);
        assert_eq!(
            error.cause,
            ManagerCause::Service {
                kind: ServiceKind::Dispatch,
                error: OwnedServiceError::Owner {
                    selection: OwnerSelection::Matched,
                    error: MissingServiceImplementation,
                }
            }
        );
        assert_eq!(
            right.outer.by_peer(HandshakePeer::from(source(1))),
            Some(0x1234_0065)
        );
        let mut plain = [0; 26];
        plain[..24].copy_from_slice(&frame);
        plain[24..].copy_from_slice(&[0x60, 24]);
        let mut output = [0xee; 512];
        let mut count = 512;
        let mut services = TestServices::default();
        let received = right
            .process(
                request(1, false),
                &mut rc,
                &plain,
                &mut output,
                &mut count,
                ManagerConsumers {
                    reply: &mut rs,
                    processed: &mut services,
                },
            )
            .unwrap();
        assert_eq!(received.wrapper_code, 3);
        assert_eq!(
            received.input.receive.local.path,
            LocalReceivePath::KnownOriginalFallback
        );
        assert_eq!(received.input.receive.transform_status, Some(4));
        assert_eq!(received.handler, None);
        assert_eq!(output[2], 2); // flag after matching original hash, no rehash
        assert_eq!(&output[4..8], &frame[4..8]);
        assert_eq!(services.calls.len(), 1);
        let call = &services.calls[0];
        assert_eq!(call.0, ServiceKind::Dispatch);
        assert_eq!(call.1, source(1));
        assert_eq!(call.2, output[..24]);
        assert_eq!(call.3.outer_metadata, Some(0x1234_0065));
        assert_eq!(
            call.3.input.receive.local.path,
            LocalReceivePath::KnownOriginalFallback
        );
    }
    assert_eq!(left.owner.record(a).unwrap().state, 5);
    assert_eq!(right.owner.pending_len(), 0);
    drop(right.remove(b));
    assert_eq!(right.outer.indexed_len(), 0);
    assert_eq!(right.outer.len(), 0);
    assert_eq!(rp.live_records(), 0);
    drop(left.remove(a));
    assert!(left.cached_reply().is_none());
    assert_eq!(lp.live_records(), 0);
    assert_eq!(public.live_records(), 0);
    true
}

#[test]
fn actual_managers_execute_cng_control_event_outer_registration_and_required_service_gate() {
    for mode in [HashMode::Ephemeral, HashMode::Reusable] {
        for partial in [false, true] {
            assert!((0..8).any(|_| exchange(mode, partial)));
        }
    }
}

#[test]
fn actual_reply_path_preserves_partial_wouldblock_and_error_without_entry_rollback() {
    let rsa = rsa();
    let public = RsaBindingProvider::new(1).unwrap();
    for result in [
        Ok(RawSendOutcome::Positive { bytes: 1 }),
        Ok(RawSendOutcome::WouldBlock),
        Err("test OS send error"),
    ] {
        let mut peers = PeerKeyProvider::new(1, HashMode::Reusable).unwrap();
        let mut crypto = WindowsHandshakeCrypto::new(&rsa, &public, &mut peers);
        let event = Arc::new(OwnedControlEvent::new(true, false).unwrap());
        let mut manager = WindowsInputManager::new(
            owner(),
            OuterAssociations::new(256, 1).unwrap(),
            control(0),
            values(),
            event,
        );
        let mut sink = TestReply {
            next: Some(result),
            ..TestReply::default()
        };
        let step = step(
            &mut manager,
            &mut crypto,
            request(1, true),
            &[0, 0],
            &mut sink,
        );
        assert_eq!(sink.calls.len(), 1);
        assert_eq!(sink.calls[0].1, packet(&step));
        assert!(step.count > 24);
        assert_eq!(manager.owner.len(), 1);
        assert_eq!(manager.owner.pending_len(), 1);
        match result {
            Ok(outcome) => assert_eq!(
                step.result.unwrap().disposition,
                OutputDisposition::Reply(outcome)
            ),
            Err(error) => {
                let failed = step.result.unwrap_err();
                assert_eq!(failed.phase, ManagerPhase::WrapperReady);
                assert_eq!(failed.cause, ManagerCause::Reply(error));
            }
        }
    }
}

#[test]
fn actual_processed_hash_discard_alternate_error_and_storage_guard_execute_after_input() {
    let rsa = rsa();
    let public = RsaBindingProvider::new(1).unwrap();
    let mut peers = PeerKeyProvider::new(1, HashMode::Reusable).unwrap();
    let mut crypto = WindowsHandshakeCrypto::new(&rsa, &public, &mut peers);
    let mut manager = WindowsInputManager::new(
        owner(),
        OuterAssociations::new(256, 1).unwrap(),
        control(0),
        values(),
        OwnedControlEvent::new(true, false).unwrap(),
    );
    let mut sink = TestReply::default();
    let mut services = TestServices::default();
    let mut input = [0; 26];
    input[..24].copy_from_slice(&frame());
    input[8] ^= 1;
    input[24..].copy_from_slice(&[0x60, 24]);
    let mut output = [0xee; 512];
    let mut count = 512;
    let discarded = manager
        .process(
            request(1, true),
            &mut crypto,
            &input,
            &mut output,
            &mut count,
            ManagerConsumers {
                reply: &mut sink,
                processed: &mut services,
            },
        )
        .unwrap();
    assert_eq!(
        discarded.disposition,
        OutputDisposition::Processed {
            decision: EnvelopeDecision::Discard,
            service: None,
            source: source(1),
        }
    );
    assert_eq!(&output[4..8], &[0; 4]);
    assert!(services.calls.is_empty());
    assert!(sink.calls.is_empty());
    assert!(manager.owner.is_empty());
    count = 512;
    services.fail = true;
    let error = manager
        .process(
            request(1, true),
            &mut crypto,
            &[b'x', 0x60, 1],
            &mut output,
            &mut count,
            ManagerConsumers {
                reply: &mut sink,
                processed: &mut services,
            },
        )
        .unwrap_err();
    assert_eq!(error.phase, ManagerPhase::EnvelopeChecked);
    assert_eq!(
        error.cause,
        ManagerCause::Service {
            kind: ServiceKind::Alternate,
            error: "test service error"
        }
    );
    assert_eq!(services.calls.len(), 1);
    assert_eq!(services.calls[0].2, b"x");
    assert_eq!(
        services.calls[0].3.input.receive.local.path,
        LocalReceivePath::MissingFallback
    );
    assert_eq!(count, 1);
    assert!(manager.owner.is_empty());
    count = 0;
    let error = manager
        .process(
            request(1, true),
            &mut crypto,
            &[0x60, 0],
            &mut [],
            &mut count,
            ManagerConsumers {
                reply: &mut sink,
                processed: &mut services,
            },
        )
        .unwrap_err();
    assert_eq!(
        error.cause,
        ManagerCause::Envelope(EnvelopeSafetyError::HeaderStorage)
    );
    assert_eq!(count, 0);
    assert_eq!(services.calls.len(), 1);
}

#[test]
fn post_ccca_ticket_reassembly_destroy_player_and_segmented_data_wire_contracts() {
    use crate::handshake::post_ccca_wire::{
        CompressionType, MAGIC_AUTH_PLAYER, MAGIC_DESTROY_PLAYER, PboChannelKind,
        SegmentedMessageKind, encode_segmented_outbound,
    };

    let rsa = rsa();
    let rsa_provider = RsaBindingProvider::new(1).unwrap();
    let peer = source(1);
    let server_addr = source(29402);

    let paired = (0..16).find_map(|_| {
        let mut server_peers = PeerKeyProvider::new(1, HashMode::Ephemeral).unwrap();
        let mut client_peers = PeerKeyProvider::new(1, HashMode::Ephemeral).unwrap();
        let mut server_crypto = WindowsHandshakeCrypto::new(&rsa, &rsa_provider, &mut server_peers);
        let mut client = owner();
        let mut wire = [0u8; 2048];
        let mut size = wire.len() as u64;
        let client_id = client
            .start_state_one(
                NewStateOne {
                    source: server_addr,
                    pending: PendingSelector(0),
                    metadata: metadata(1),
                },
                &mut WindowsStateOneBackend::new(&rsa_provider, &mut client_peers),
                &[],
                &mut wire,
                &mut size,
                &mut None,
            )
            .unwrap()
            .session
            .unwrap();
        let mut manager = WindowsInputManager::new(
            owner(),
            OuterAssociations::new(256, 1).unwrap(),
            control(0),
            values(),
            Arc::new(OwnedControlEvent::new(false, false).unwrap()),
        );
        let mut sink = TestReply::default();
        let mut services = TestServices::default();

        let mut out = [0u8; 2048];
        let mut count = out.len() as u64;
        let _ = manager
            .process(
                request(1, true),
                &mut server_crypto,
                &wire[..size as usize],
                &mut out,
                &mut count,
                ManagerConsumers {
                    reply: &mut sink,
                    processed: &mut services,
                },
            )
            .unwrap();
        let (_, reply0) = sink.calls.pop().unwrap();
        size = wire.len() as u64;
        client
            .process_state_one(
                client_id,
                &mut WindowsStateOneBackend::new(&rsa_provider, &mut client_peers),
                &reply0,
                &mut wire,
                &mut size,
                &mut None,
            )
            .unwrap();
        if local_fallback_payload(&wire[..size as usize]).is_some() {
            return None;
        }
        count = out.len() as u64;
        let _ = manager
            .process(
                request(1, false),
                &mut server_crypto,
                &wire[..size as usize],
                &mut out,
                &mut count,
                ManagerConsumers {
                    reply: &mut sink,
                    processed: &mut services,
                },
            )
            .unwrap();
        let (_, reply1) = sink.calls.pop().unwrap();
        if local_fallback_payload(&reply1).is_some() {
            return None;
        }
        client
            .process_state_three(client_id, &reply1, &mut [], &mut 0, &mut None)
            .unwrap();
        let frame =
            sealed_client_frame(&mut client, client_id, 0x40, 0x0001, 1, 1, 0, &[0u8; 12])?;
        count = out.len() as u64;
        let _ = manager.process(
            request(1, false),
            &mut server_crypto,
            &frame,
            &mut out,
            &mut count,
            ManagerConsumers {
                reply: &mut sink,
                processed: &mut services,
            },
        );
        let (_, server_session) = manager.owner.established_for_source(peer)?;
        if manager.owner.record(server_session)?.state != 6 {
            return None;
        }
        drop(server_crypto);
        Some((manager, server_session, client, client_id, server_peers))
    });
    let (mut manager, server_session, mut client, client_id, mut server_peers) =
        paired.expect("paired CNG keys must establish");

    let mut crypto = WindowsHandshakeCrypto::new(&rsa, &rsa_provider, &mut server_peers);
    let mut sink = TestReply::default();
    let mut compat = CompatServices;
    let _ = manager.prepare_pending_player(server_session, 9, 1_000_000).unwrap();
    let mut seq = 2u32;
    let mut send_payload = |manager: &mut WindowsInputManager<_>,
                            client: &mut HandshakeOwner<OwnedPeerKey>,
                            flags: u16,
                            payload: &[u8]| {
        let s = seq;
        seq += 1;
        let sealed = (0..16)
            .find_map(|_| sealed_client_frame(client, client_id, 0x40, flags, s, 1, 1, payload))
            .expect("sealed frame");
        let mut out = [0u8; 2048];
        let mut count = out.len() as u64;
        manager.process_at(
            request(1, false),
            &mut crypto,
            &sealed,
            &mut out,
            &mut count,
            ManagerConsumers {
                reply: &mut sink,
                processed: &mut compat,
            },
            2_000_000 + u64::from(s) * 1000,
        )
    };

    // 1. Multi-fragment 0x0E55B00B ticket reassembly stays fail-closed at every step.
    let mut record = Vec::new();
    record.extend_from_slice(&3u32.to_le_bytes());
    record.extend_from_slice(b"aux");
    record.extend_from_slice(&5u32.to_le_bytes());
    record.extend_from_slice(b"tkt42");
    assert_eq!(record.len(), 16);

    let mut frag0 = Vec::new();
    frag0.extend_from_slice(&MAGIC_AUTH_PLAYER.to_le_bytes());
    frag0.extend_from_slice(&0u32.to_le_bytes());
    frag0.extend_from_slice(&8u32.to_le_bytes());
    frag0.extend_from_slice(&1u32.to_le_bytes());
    frag0.extend_from_slice(&record[..8]);
    assert_eq!(
        send_payload(&mut manager, &mut client, 0x4001, &frag0)
            .unwrap_err()
            .cause,
        ManagerCause::JoinRequest(JoinRequestError::SteamVerificationUnavailable)
    );
    assert_eq!(
        manager.pending_ticket_status(server_session),
        Some((1, 8, false))
    );

    let mut frag1 = Vec::new();
    frag1.extend_from_slice(&MAGIC_AUTH_PLAYER.to_le_bytes());
    frag1.extend_from_slice(&8u32.to_le_bytes());
    frag1.extend_from_slice(&8u32.to_le_bytes());
    frag1.extend_from_slice(&(!1u32).to_le_bytes());
    frag1.extend_from_slice(&record[8..]);
    assert_eq!(
        send_payload(&mut manager, &mut client, 0x4001, &frag1)
            .unwrap_err()
            .cause,
        ManagerCause::JoinRequest(JoinRequestError::SteamVerificationUnavailable)
    );
    assert_eq!(
        manager.pending_ticket_status(server_session),
        Some((0xFFFF_FFFF, 16, true))
    );

    // 2. Single-packet & multi-segment SegmentedDataManager frames (PBO Ch0 + Ch1).
    let mut ch0 = Vec::new();
    ch0.extend_from_slice(&1u32.to_le_bytes());
    ch0.extend_from_slice(&3u32.to_le_bytes());
    ch0.extend_from_slice(b"bin");
    ch0.extend_from_slice(&2u32.to_le_bytes());
    ch0.extend_from_slice(&[0xAA, 0xBB]);
    let single = encode_segmented_outbound(11, 0, 9, ch0.len() as u32, CompressionType::Raw, &ch0)
        .unwrap();
    let outcome = send_payload(&mut manager, &mut client, 0x4001, &single[0]).unwrap();
    match outcome.disposition {
        OutputDisposition::SegmentedData { session, summary } => {
            assert_eq!(session, server_session);
            assert_eq!(summary.kind, SegmentedMessageKind::SinglePacket);
            assert_eq!(summary.pbo_channel, Some(PboChannelKind::Challenge));
        }
        other => panic!("unexpected disposition: {other:?}"),
    }

    let mut ch1 = Vec::new();
    ch1.extend_from_slice(&1u32.to_le_bytes());
    ch1.extend_from_slice(&7u64.to_le_bytes());
    for s in [b"a.pbo".as_slice(), b"dta\\a.pbo", b"sig", &[0x77; 460]] {
        ch1.extend_from_slice(&(s.len() as u32).to_le_bytes());
        ch1.extend_from_slice(s);
    }
    ch1.extend_from_slice(&0x1122_3344u32.to_le_bytes());
    let multi = encode_segmented_outbound(12, 1, 0, ch1.len() as u32, CompressionType::Raw, &ch1)
        .unwrap();
    assert_eq!(multi.len(), 3);
    for (idx, chunk) in multi.iter().enumerate() {
        let out = send_payload(&mut manager, &mut client, 0x4001, chunk).unwrap();
        let OutputDisposition::SegmentedData { summary, .. } = out.disposition else {
            panic!("expected SegmentedData");
        };
        if idx < 2 {
            assert_eq!(summary.kind, SegmentedMessageKind::SegmentChunk);
        } else {
            assert_eq!(summary.kind, SegmentedMessageKind::TransferEnd);
            assert_eq!(summary.pbo_channel, Some(PboChannelKind::ManifestClientToServer));
        }
    }

    // Malformed segmented payload is rejected with InvalidSegmentedData.
    let mut bad_seg = single[0].clone();
    bad_seg[4..8].copy_from_slice(&0xFFFF_FFFFu32.to_le_bytes());
    assert_eq!(
        send_payload(&mut manager, &mut client, 0x4001, &bad_seg)
            .unwrap_err()
            .cause,
        ManagerCause::JoinRequest(JoinRequestError::InvalidSegmentedData)
    );

    // 3. 0xDDD15072 (MAGIC_DESTROY_PLAYER) retires the pending session cleanly.
    let mut destroy = MAGIC_DESTROY_PLAYER.to_le_bytes().to_vec();
    destroy.push(0);
    let out = send_payload(&mut manager, &mut client, 0x4001, &destroy).unwrap();
    assert_eq!(
        out.disposition,
        OutputDisposition::ClientDisconnect {
            session: server_session,
            local_key: 9,
            close_flag: 0,
        }
    );
    assert!(manager.owner.record(server_session).is_none());
    assert!(manager.owner.established_for_source(peer).is_none());
}

#[test]
fn stage3b_player_login_flags_8000_ticket_steam_auth_and_end_session() {
    use crate::handshake::steam_auth_windows::{SteamTicketValidation, SteamTicketVerifier};

    struct MockVerifier {
        gs_id: u64,
        secure: bool,
        begun: Vec<(u64, usize)>,
        ended: Vec<u64>,
        queued: Vec<SteamTicketValidation>,
    }
    impl SteamTicketVerifier for MockVerifier {
        fn steam_id(&self) -> u64 {
            self.gs_id
        }
        fn is_logged_on(&self) -> bool {
            true
        }
        fn is_secure(&self) -> bool {
            self.secure
        }
        fn begin_auth_session(&mut self, ticket: &[u8], steam_id: u64) -> Result<(), i32> {
            self.begun.push((steam_id, ticket.len()));
            Ok(())
        }
        fn end_auth_session(&mut self, steam_id: u64) {
            self.ended.push(steam_id);
        }
        fn poll_validate_responses(&mut self) -> Vec<SteamTicketValidation> {
            core::mem::take(&mut self.queued)
        }
    }

    let rsa = rsa();
    let rsa_provider = RsaBindingProvider::new(1).unwrap();
    let peer = source(1);
    let server_addr = source(29402);
    let paired = (0..16).find_map(|_| {
        let mut server_peers = PeerKeyProvider::new(1, HashMode::Ephemeral).unwrap();
        let mut client_peers = PeerKeyProvider::new(1, HashMode::Ephemeral).unwrap();
        let mut server_crypto = WindowsHandshakeCrypto::new(&rsa, &rsa_provider, &mut server_peers);
        let mut client = owner();
        let mut wire = [0u8; 2048];
        let mut size = wire.len() as u64;
        let client_id = client
            .start_state_one(
                NewStateOne {
                    source: server_addr,
                    pending: PendingSelector(0),
                    metadata: metadata(1),
                },
                &mut WindowsStateOneBackend::new(&rsa_provider, &mut client_peers),
                &[],
                &mut wire,
                &mut size,
                &mut None,
            )
            .unwrap()
            .session
            .unwrap();
        let mut manager = WindowsInputManager::new(
            owner(),
            OuterAssociations::new(256, 1).unwrap(),
            control(0),
            values(),
            Arc::new(OwnedControlEvent::new(false, false).unwrap()),
        );
        let mut sink = TestReply::default();
        let mut services = TestServices::default();
        let mut out = [0u8; 2048];
        let mut count = out.len() as u64;
        let _ = manager
            .process(
                request(1, true),
                &mut server_crypto,
                &wire[..size as usize],
                &mut out,
                &mut count,
                ManagerConsumers {
                    reply: &mut sink,
                    processed: &mut services,
                },
            )
            .unwrap();
        let (_, reply0) = sink.calls.pop().unwrap();
        size = wire.len() as u64;
        client
            .process_state_one(
                client_id,
                &mut WindowsStateOneBackend::new(&rsa_provider, &mut client_peers),
                &reply0,
                &mut wire,
                &mut size,
                &mut None,
            )
            .unwrap();
        if local_fallback_payload(&wire[..size as usize]).is_some() {
            return None;
        }
        count = out.len() as u64;
        let _ = manager
            .process(
                request(1, false),
                &mut server_crypto,
                &wire[..size as usize],
                &mut out,
                &mut count,
                ManagerConsumers {
                    reply: &mut sink,
                    processed: &mut services,
                },
            )
            .unwrap();
        let (_, reply1) = sink.calls.pop().unwrap();
        if local_fallback_payload(&reply1).is_some() {
            return None;
        }
        client
            .process_state_three(client_id, &reply1, &mut [], &mut 0, &mut None)
            .unwrap();
        let frame =
            sealed_client_frame(&mut client, client_id, 0x40, 0x0001, 1, 1, 0, &[0u8; 12])?;
        count = out.len() as u64;
        let _ = manager.process(
            request(1, false),
            &mut server_crypto,
            &frame,
            &mut out,
            &mut count,
            ManagerConsumers {
                reply: &mut sink,
                processed: &mut services,
            },
        );
        let (_, server_session) = manager.owner.established_for_source(peer)?;
        if manager.owner.record(server_session)?.state != 6 {
            return None;
        }
        drop(server_crypto);
        Some((manager, server_session, client, client_id, server_peers))
    });
    let (mut manager, server_session, mut client, client_id, mut server_peers) =
        paired.expect("paired CNG keys must establish");

    // Default manager stays fail-closed (steam_auth_enabled == false).
    assert!(!manager.steam_auth_enabled());
    manager.set_steam_auth_enabled(true);

    let mut crypto = WindowsHandshakeCrypto::new(&rsa, &rsa_provider, &mut server_peers);
    let mut sink = TestReply::default();
    let mut compat = CompatServices;

    // Promote through auth_queue with local_key = 1 (PlayerLogin must clamp to >= 3).
    let _ = manager.prepare_pending_player(server_session, 1, 1_000_000).unwrap();
    assert_eq!(
        manager.process_auth_queue_at(&mut sink, 1_100_000),
        Ok(Some(RawSendOutcome::Positive { bytes: 74 }))
    );
    sink.calls.clear();

    let mut mock_steam = MockVerifier {
        gs_id: 0x0140_0001_0000_0042,
        secure: false,
        begun: Vec::new(),
        ended: Vec::new(),
        queued: Vec::new(),
    };

    // Send PlayerState(3) (enum=5) -> PlayerLogin (enum=2) -> ServerHostname (enum=0x59)
    // once with flags=0x8000 and ascending sequence numbers.
    let (sent_session, total_bytes) = manager
        .send_pending_player_login(
            &mut sink,
            mock_steam.steam_id(),
            mock_steam.is_secure(),
            1_200_000,
        )
        .unwrap()
        .unwrap();
    assert_eq!(sent_session, server_session);
    assert_eq!(
        total_bytes,
        (24 + 2 + 2 + 40) + (24 + 28 + 2 + 40) + (24 + 3 + 2 + 40)
    );
    assert_eq!(sink.calls.len(), 3);

    // Second call is a no-op (sent once per pending session).
    assert_eq!(
        manager.send_pending_player_login(&mut sink, mock_steam.steam_id(), false, 1_250_000),
        Ok(None)
    );

    let mut decoded = [0u8; 256];
    let mut used = decoded.len() as u64;
    let (_, state_wire) = sink.calls.remove(0);
    assert_eq!(
        client
            .receive_local(server_addr, &state_wire, &mut decoded, &mut used)
            .unwrap()
            .local
            .status,
        0
    );
    assert_eq!(used, 24 + 2);
    assert_eq!(u16::from_le_bytes(decoded[2..4].try_into().unwrap()), FLAG_RELIABLE);
    let seq1 = u32::from_le_bytes(decoded[8..12].try_into().unwrap());
    assert_eq!(&decoded[24..26], &[0x05, 0x03]);

    used = decoded.len() as u64;
    let (_, login_wire) = sink.calls.remove(0);
    assert_eq!(
        client
            .receive_local(server_addr, &login_wire, &mut decoded, &mut used)
            .unwrap()
            .local
            .status,
        0
    );
    assert_eq!(used, 24 + 28);
    assert_eq!(u16::from_le_bytes(decoded[2..4].try_into().unwrap()), FLAG_RELIABLE);
    let seq2 = u32::from_le_bytes(decoded[8..12].try_into().unwrap());
    assert_eq!(seq2, seq1 + 1);
    assert_eq!(decoded[24], 0x02);
    assert_eq!(i32::from_le_bytes(decoded[25..29].try_into().unwrap()), 3);
    assert_eq!(decoded[24 + 13], 0x00); // battlEye = false
    assert_eq!(
        u64::from_le_bytes(decoded[24 + 14..24 + 22].try_into().unwrap()),
        mock_steam.steam_id()
    );
    assert_eq!(decoded[24 + 23], 0x00); // sigVerRequired = 0

    let (_, host_wire) = sink.calls.remove(0);
    used = decoded.len() as u64;
    assert_eq!(
        client
            .receive_local(server_addr, &host_wire, &mut decoded, &mut used)
            .unwrap()
            .local
            .status,
        0
    );
    assert_eq!(used, 24 + 3);
    assert_eq!(u16::from_le_bytes(decoded[2..4].try_into().unwrap()), FLAG_RELIABLE);
    let seq3 = u32::from_le_bytes(decoded[8..12].try_into().unwrap());
    assert_eq!(seq3, seq2 + 1);
    assert_eq!(&decoded[24..27], &[0x59, 0x00, 0x00]);

    // Unacknowledged reliable frames retransmit in a single timer pass after 1s RTO:
    // slot 0 is 0x0CCC1542 (74B), slot 1 is PlayerState(3) (68B),
    // slot 2 is PlayerLogin (94B), slot 3 is ServerHostname (69B).
    assert_eq!(
        manager.process_channel_timers_at(&mut sink, 2_200_000),
        Ok(Some(RawSendOutcome::Positive { bytes: 24 + 3 + 2 + 40 }))
    );
    let retx_lens: Vec<usize> = sink.calls.iter().map(|(_, bytes)| bytes.len()).collect();
    assert_eq!(
        retx_lens,
        vec![74, 24 + 2 + 2 + 40, 24 + 28 + 2 + 40, 24 + 3 + 2 + 40]
    );
    assert_eq!(
        manager.process_channel_timers_at(&mut sink, 2_200_000),
        Ok(None)
    );
    sink.calls.clear();

    // Multi-fragment 0x0E55B00B ticket with aux = "76561198000000009\0".
    let steam_id = 76561198000000009_u64;
    let aux = b"76561198000000009\0";
    let secret_ticket = b"STAGE3B_SECRET_TICKET_BYTES";
    let mut record = Vec::new();
    record.extend_from_slice(&(aux.len() as u32).to_le_bytes());
    record.extend_from_slice(aux);
    record.extend_from_slice(&(secret_ticket.len() as u32).to_le_bytes());
    record.extend_from_slice(secret_ticket);

    let mut send_client_payload = |manager: &mut WindowsInputManager<_>,
                                   client: &mut HandshakeOwner<OwnedPeerKey>,
                                   seq: u32,
                                   payload: &[u8]| {
        let sealed = (0..16)
            .find_map(|_| sealed_client_frame(client, client_id, 0x40, 0x4001, seq, 4, 1, payload))
            .expect("sealed frame");
        let mut out = [0u8; 2048];
        let mut count = out.len() as u64;
        manager.process_at(
            request(1, false),
            &mut crypto,
            &sealed,
            &mut out,
            &mut count,
            ManagerConsumers {
                reply: &mut sink,
                processed: &mut compat,
            },
            3_000_000 + u64::from(seq) * 1000,
        )
    };

    let split = 20usize;
    let mut frag0 = Vec::new();
    frag0.extend_from_slice(&0x0E55_B00B_u32.to_le_bytes());
    frag0.extend_from_slice(&0u32.to_le_bytes());
    frag0.extend_from_slice(&(split as u32).to_le_bytes());
    frag0.extend_from_slice(&1u32.to_le_bytes());
    frag0.extend_from_slice(&record[..split]);
    let out0 = send_client_payload(&mut manager, &mut client, 2, &frag0).unwrap();
    assert_eq!(
        out0.disposition,
        OutputDisposition::AuthTicketFragment {
            offset: 0,
            len: split as u32,
            mask: 1,
            complete: false,
        }
    );

    let mut frag1 = Vec::new();
    frag1.extend_from_slice(&0x0E55_B00B_u32.to_le_bytes());
    frag1.extend_from_slice(&(split as u32).to_le_bytes());
    frag1.extend_from_slice(&((record.len() - split) as u32).to_le_bytes());
    frag1.extend_from_slice(&(!1u32).to_le_bytes());
    frag1.extend_from_slice(&record[split..]);
    let out1 = send_client_payload(&mut manager, &mut client, 3, &frag1).unwrap();
    assert!(!format!("{out1:?}").contains("STAGE3B_SECRET_TICKET_BYTES"));
    let OutputDisposition::AuthTicketComplete {
        session,
        request: auth_req,
        aux_len,
        ticket,
    } = out1.disposition
    else {
        panic!("expected AuthTicketComplete");
    };
    assert_eq!(session, server_session);
    assert_eq!(auth_req.expected_steam_id, steam_id);
    assert_eq!(aux_len, aux.len());
    assert_eq!(ticket.as_slice(), secret_ticket);

    // BeginAuthSession + queued ValidateAuthTicketResponse_t (0 = OK) -> AwaitingContent (NOT admitted!).
    mock_steam
        .begin_auth_session(ticket.as_slice(), auth_req.expected_steam_id)
        .unwrap();
    drop(ticket);
    mock_steam.queued.push(SteamTicketValidation {
        steam_id: 999_999,
        response_code: 0,
        owner_steam_id: 999_999,
    });
    mock_steam.queued.push(SteamTicketValidation {
        steam_id,
        response_code: 0,
        owner_steam_id: steam_id,
    });
    let responses = mock_steam.poll_validate_responses();
    assert_eq!(
        manager.apply_steam_validation(responses[0].steam_id, responses[0].response_code),
        Err(AdmissionRejectReason::SteamIdOnlyUnattributed)
    );
    assert_eq!(
        manager.apply_steam_validation(responses[1].steam_id, responses[1].response_code),
        Ok(AdmissionProgress::AwaitingContent)
    );
    assert!(!manager.admission_gate().is_admitted(server_session));
    assert_eq!(
        manager.try_complete_admission(server_session),
        Err(AdmissionRejectReason::ContentVerdictMissing)
    );

    // Client disconnect (0xDDD15072) captures steam_id closure for EndAuthSession + stream close.
    let out_disc = send_client_payload(&mut manager, &mut client, 4, &0xDDD1_5072_u32.to_le_bytes())
        .unwrap();
    assert!(matches!(
        out_disc.disposition,
        OutputDisposition::ClientDisconnect {
            session,
            close_flag: 1,
            ..
        } if session == server_session
    ));
    let closures = manager.drain_pending_steam_closures();
    assert_eq!(closures, vec![(steam_id, auth_req.request_id)]);
    for (sid, rid) in closures {
        mock_steam.end_auth_session(sid);
        assert!(manager.mark_provider_stream_closed(sid, rid));
    }
    assert_eq!(mock_steam.ended, vec![steam_id]);
    assert!(!manager.admission_gate().has_unclosed_stream_for_steam_id(steam_id));
}

#[test]
fn stage3b_steam_validation_rejects_nonzero_and_post_cancel() {
    let mut manager = WindowsInputManager::new(
        owner(),
        OuterAssociations::new(256, 2).unwrap(),
        control(0),
        values(),
        (),
    );
    let mut peers = PeerKeyProvider::new(2, HashMode::Ephemeral).unwrap();
    let s1 = bind_challenge_peer(&mut manager.owner, &mut peers, source(1), 6);
    manager.prepare_pending_player(s1, 3, 100).unwrap();
    manager.owner.sessions.get_mut(s1).unwrap().pending_player.as_mut().unwrap().queue_phase =
        LoginQueuePhase::UpdateSent;
    manager.auth_queue.active = Some(s1);
    let _req = manager.open_auth_request(s1, 777).unwrap();

    // Post-cancel validation must be rejected as SteamIdOnlyUnattributed.
    assert!(manager.cancel_auth_request(s1));
    assert_eq!(
        manager.apply_steam_validation(777, 0),
        Err(AdmissionRejectReason::SteamIdOnlyUnattributed)
    );
    assert!(manager.remove(s1).is_some());
    let _ = manager.drain_pending_steam_closures();

    // Non-zero ValidateAuthTicketResponse_t response code marks Denied.
    let s2 = bind_challenge_peer(&mut manager.owner, &mut peers, source(2), 6);
    manager.prepare_pending_player(s2, 4, 200).unwrap();
    manager.owner.sessions.get_mut(s2).unwrap().pending_player.as_mut().unwrap().queue_phase =
        LoginQueuePhase::UpdateSent;
    manager.auth_queue.active = Some(s2);
    let req2 = manager.open_auth_request(s2, 888).unwrap();
    assert_eq!(
        manager.apply_steam_validation(888, 6),
        Ok(AdmissionProgress::Denied)
    );
    assert_eq!(
        manager.try_complete_admission(s2),
        Err(AdmissionRejectReason::SteamDenied { code: 6 })
    );
    assert!(manager.remove(s2).is_some());
    assert_eq!(
        manager.drain_pending_steam_closures(),
        vec![(888, req2.request_id)]
    );
}

#[test]
fn ordered_game_payload_updates_channel_and_routes_to_game_message() {
    let rsa = rsa();
    let rsa_provider = RsaBindingProvider::new(1).unwrap();
    let peer = source(1);
    let server_addr = source(29402);
    let paired = (0..16).find_map(|_| {
        let mut server_peers = PeerKeyProvider::new(1, HashMode::Ephemeral).unwrap();
        let mut client_peers = PeerKeyProvider::new(1, HashMode::Ephemeral).unwrap();
        let mut server_crypto = WindowsHandshakeCrypto::new(&rsa, &rsa_provider, &mut server_peers);
        let mut client = owner();
        let mut wire = [0u8; 2048];
        let mut size = wire.len() as u64;
        let client_id = client
            .start_state_one(
                NewStateOne {
                    source: server_addr,
                    pending: PendingSelector(0),
                    metadata: metadata(1),
                },
                &mut WindowsStateOneBackend::new(&rsa_provider, &mut client_peers),
                &[],
                &mut wire,
                &mut size,
                &mut None,
            )
            .unwrap()
            .session
            .unwrap();
        let mut manager = WindowsInputManager::new(
            owner(),
            OuterAssociations::new(256, 1).unwrap(),
            control(0),
            values(),
            Arc::new(OwnedControlEvent::new(false, false).unwrap()),
        );
        let mut sink = TestReply::default();
        let mut services = TestServices::default();
        let mut out = [0u8; 2048];
        let mut count = out.len() as u64;
        let _ = manager
            .process(
                request(1, true),
                &mut server_crypto,
                &wire[..size as usize],
                &mut out,
                &mut count,
                ManagerConsumers {
                    reply: &mut sink,
                    processed: &mut services,
                },
            )
            .unwrap();
        let (_, reply0) = sink.calls.pop().unwrap();
        size = wire.len() as u64;
        client
            .process_state_one(
                client_id,
                &mut WindowsStateOneBackend::new(&rsa_provider, &mut client_peers),
                &reply0,
                &mut wire,
                &mut size,
                &mut None,
            )
            .unwrap();
        if local_fallback_payload(&wire[..size as usize]).is_some() {
            return None;
        }
        count = out.len() as u64;
        let _ = manager
            .process(
                request(1, false),
                &mut server_crypto,
                &wire[..size as usize],
                &mut out,
                &mut count,
                ManagerConsumers {
                    reply: &mut sink,
                    processed: &mut services,
                },
            )
            .unwrap();
        let (_, reply1) = sink.calls.pop().unwrap();
        if local_fallback_payload(&reply1).is_some() {
            return None;
        }
        client
            .process_state_three(client_id, &reply1, &mut [], &mut 0, &mut None)
            .unwrap();
        let frame =
            sealed_client_frame(&mut client, client_id, 0x40, 0x0001, 1, 1, 0, &[0u8; 12])?;
        count = out.len() as u64;
        let _ = manager.process(
            request(1, false),
            &mut server_crypto,
            &frame,
            &mut out,
            &mut count,
            ManagerConsumers {
                reply: &mut sink,
                processed: &mut services,
            },
        );
        let (_, server_session) = manager.owner.established_for_source(peer)?;
        if manager.owner.record(server_session)?.state != 6 {
            return None;
        }
        drop(server_crypto);
        Some((manager, server_session, client, client_id, server_peers))
    });
    let (mut manager, server_session, mut client, client_id, mut server_peers) =
        paired.expect("paired CNG keys must establish");

    let mut crypto = WindowsHandshakeCrypto::new(&rsa, &rsa_provider, &mut server_peers);
    let mut sink = TestReply::default();
    let mut compat = CompatServices;

    let mut send_frame = |manager: &mut WindowsInputManager<_>,
                          client: &mut HandshakeOwner<OwnedPeerKey>,
                          sink: &mut TestReply,
                          flags: u16,
                          seq: u32,
                          ack: u32,
                          history_or_split: u64,
                          payload: &[u8]| {
        let sealed = (0..16)
            .find_map(|_| {
                sealed_client_frame(
                    client,
                    client_id,
                    0x40,
                    flags,
                    seq,
                    ack,
                    history_or_split,
                    payload,
                )
            })
            .expect("sealed frame");
        let mut out = [0u8; 2048];
        let mut count = out.len() as u64;
        manager.process_at(
            request(1, false),
            &mut crypto,
            &sealed,
            &mut out,
            &mut count,
            ManagerConsumers {
                reply: sink,
                processed: &mut compat,
            },
            2_000_000 + u64::from(seq) * 1000,
        )
    };

    // Before prepare_pending_player, ordered frames are not intercepted as GameMessage.
    let pre_err = send_frame(
        &mut manager,
        &mut client,
        &mut sink,
        FLAG_ORDERED | FLAG_RELIABLE,
        2,
        1,
        1_u64 << 32,
        &[0x05, 0x05],
    )
    .unwrap_err();
    assert_eq!(
        pre_err.cause,
        ManagerCause::Service {
            kind: ServiceKind::Dispatch,
            error: "unexpected app dispatch",
        }
    );

    // Attach pending_player and send FLAG_ORDERED | FLAG_RELIABLE with sideband prev_seq = 2.
    let _ = manager.prepare_pending_player(server_session, 3, 1_500_000).unwrap();
    sink.calls.clear();
    let sideband_prev = 2_u64 << 32;
    let game_out = send_frame(
        &mut manager,
        &mut client,
        &mut sink,
        FLAG_ORDERED | FLAG_RELIABLE,
        3,
        1,
        sideband_prev | 0x0000_0003,
        &[0x05, 0x05],
    )
    .unwrap();
    match game_out.disposition {
        OutputDisposition::GameMessage {
            session,
            header,
            payload,
        } => {
            assert_eq!(session, server_session);
            assert_eq!(header.flags, FLAG_ORDERED | FLAG_RELIABLE);
            assert_eq!(header.sequence, 3);
            assert_eq!(header.sideband, Some(2));
            assert_eq!(payload, vec![0x05, 0x05]);
        }
        other => panic!("expected GameMessage, got {other:?}"),
    }
    let rx_max_seq = manager
        .owner
        .sessions
        .get(server_session)
        .unwrap()
        .pending_player
        .as_ref()
        .unwrap()
        .channel
        .rx.newest;
    assert_eq!(rx_max_seq, 3);
    assert!(sink.calls.is_empty());

    // FLAG_ORDERED | FLAG_RELIABLE | FLAG_ACK_REQUESTED (0xA200) replies 0x0400 AND routes GameMessage.
    let ack_game_out = send_frame(
        &mut manager,
        &mut client,
        &mut sink,
        FLAG_ORDERED | FLAG_RELIABLE | FLAG_ACK_REQUESTED,
        4,
        1,
        (3_u64 << 32) | 0x0000_0007,
        &[0x0A, 0x03],
    )
    .unwrap();
    assert!(matches!(
        ack_game_out.disposition,
        OutputDisposition::GameMessage {
            session,
            header,
            ref payload,
        } if session == server_session
            && header.flags == (FLAG_ORDERED | FLAG_RELIABLE | FLAG_ACK_REQUESTED)
            && header.sideband == Some(3)
            && payload == &[0x0A, 0x03]
    ));
    assert_eq!(sink.calls.len(), 1);

    // A truncated control block must not consume sequence 5.
    let mut ext_ack = vec![0u8; 19];
    ext_ack[..4].copy_from_slice(&EXTENDED_ACK_CONTROL_ID.to_le_bytes());
    let ext_err = send_frame(
        &mut manager,
        &mut client,
        &mut sink,
        FLAG_CHANNEL_CONTROL,
        5,
        1,
        0,
        &ext_ack,
    )
    .unwrap_err();
    assert_eq!(
        ext_err.cause,
        ManagerCause::JoinRequest(JoinRequestError::InvalidExtendedAck)
    );
    assert_eq!(
        manager.last_verified_recv_us(server_session),
        Some(2_004_000)
    );
    assert_eq!(manager.peer_bandwidth_bps(server_session), Some(0));
    let mut feedback = [0; 20];
    ReceiveHistory::default()
        .encode_into(64_000, &mut feedback)
        .unwrap();
    let result = send_frame(
        &mut manager,
        &mut client,
        &mut sink,
        FLAG_CHANNEL_CONTROL | FLAG_RELIABLE,
        5,
        1,
        1,
        &feedback,
    )
    .unwrap();
    assert!(matches!(
        result.disposition,
        OutputDisposition::MatchedControl {
            disposition: MatchedControlDisposition::ChannelStateUpdated,
            ..
        }
    ));
    assert_eq!(manager.peer_bandwidth_bps(server_session), Some(64_000));
    sink.calls.clear();
    sink.next = Some(Ok(RawSendOutcome::WouldBlock));
    assert_eq!(
        manager.process_channel_timers_at(&mut sink, 2_006_000),
        Err(JoinChallengeOutputError::IncompleteSubmit(
            RawSendOutcome::WouldBlock
        ))
    );
    for attempt in 0..2 {
        if attempt == 1 {
            // Simulate a lost ACK. A repeated reliable datagram requests
            // another report without extending the session lifetime.
            let duplicate = send_frame(
                &mut manager,
                &mut client,
                &mut sink,
                FLAG_CHANNEL_CONTROL | FLAG_RELIABLE,
                5,
                1,
                1,
                &feedback,
            )
            .unwrap();
            assert!(matches!(
                duplicate.disposition,
                OutputDisposition::MatchedControl {
                    disposition: MatchedControlDisposition::DuplicateOrBelowFloorDropped,
                    ..
                }
            ));
        }
        let now = 2_007_000 + attempt;
        assert_eq!(
            manager.process_channel_timers_at(&mut sink, now),
            Ok(Some(RawSendOutcome::Positive { bytes: 86 }))
        );
        let (_, wire) = sink.calls.pop().unwrap();
        let mut decoded = [0; 256];
        let mut used = 256;
        client
            .receive_local(server_addr, &wire, &mut decoded, &mut used)
            .unwrap();
        let header = MatchedControlHeader::decode(&decoded[..used as usize]).unwrap();
        assert_eq!(header.flags, FLAG_CHANNEL_CONTROL);
        let ack = ExtendedAck::decode(&decoded[24..used as usize]).unwrap();
        assert_eq!((ack.ack_low, ack.ack_high), (1, 32));
        assert_eq!(ack.acknowledged(2), Some(false));
        for seq in 3..=5 {
            assert_eq!(ack.acknowledged(seq), Some(true));
        }
        assert_eq!(manager.process_channel_timers_at(&mut sink, now), Ok(None));
    }
}

#[test]
fn stage4_identity_mission_header_and_monotonic_client_states() {
    use crate::handshake::admission_gate::{ContentVerdict, ContentVerdictEvent};
    let rsa = rsa();
    let rsa_provider = RsaBindingProvider::new(1).unwrap();
    let peer = source(1);
    let server_addr = source(29402);
    let paired = (0..16).find_map(|_| {
        let mut server_peers = PeerKeyProvider::new(1, HashMode::Ephemeral).unwrap();
        let mut client_peers = PeerKeyProvider::new(1, HashMode::Ephemeral).unwrap();
        let mut server_crypto = WindowsHandshakeCrypto::new(&rsa, &rsa_provider, &mut server_peers);
        let mut client = owner();
        let mut wire = [0u8; 2048];
        let mut size = wire.len() as u64;
        let client_id = client
            .start_state_one(
                NewStateOne {
                    source: server_addr,
                    pending: PendingSelector(0),
                    metadata: metadata(1),
                },
                &mut WindowsStateOneBackend::new(&rsa_provider, &mut client_peers),
                &[],
                &mut wire,
                &mut size,
                &mut None,
            )
            .unwrap()
            .session
            .unwrap();
        let mut manager = WindowsInputManager::new(
            owner(),
            OuterAssociations::new(256, 1).unwrap(),
            control(0),
            values(),
            Arc::new(OwnedControlEvent::new(false, false).unwrap()),
        );
        let mut sink = TestReply::default();
        let mut services = TestServices::default();
        let mut out = [0u8; 2048];
        let mut count = out.len() as u64;
        let _ = manager
            .process(
                request(1, true),
                &mut server_crypto,
                &wire[..size as usize],
                &mut out,
                &mut count,
                ManagerConsumers {
                    reply: &mut sink,
                    processed: &mut services,
                },
            )
            .unwrap();
        let (_, reply0) = sink.calls.pop().unwrap();
        size = wire.len() as u64;
        client
            .process_state_one(
                client_id,
                &mut WindowsStateOneBackend::new(&rsa_provider, &mut client_peers),
                &reply0,
                &mut wire,
                &mut size,
                &mut None,
            )
            .unwrap();
        if local_fallback_payload(&wire[..size as usize]).is_some() {
            return None;
        }
        count = out.len() as u64;
        let _ = manager
            .process(
                request(1, false),
                &mut server_crypto,
                &wire[..size as usize],
                &mut out,
                &mut count,
                ManagerConsumers {
                    reply: &mut sink,
                    processed: &mut services,
                },
            )
            .unwrap();
        let (_, reply1) = sink.calls.pop().unwrap();
        if local_fallback_payload(&reply1).is_some() {
            return None;
        }
        client
            .process_state_three(client_id, &reply1, &mut [], &mut 0, &mut None)
            .unwrap();
        let frame =
            sealed_client_frame(&mut client, client_id, 0x40, 0x0001, 1, 1, 0, &[0u8; 12])?;
        count = out.len() as u64;
        let _ = manager.process(
            request(1, false),
            &mut server_crypto,
            &frame,
            &mut out,
            &mut count,
            ManagerConsumers {
                reply: &mut sink,
                processed: &mut services,
            },
        );
        let (_, server_session) = manager.owner.established_for_source(peer)?;
        if manager.owner.record(server_session)?.state != 6 {
            return None;
        }
        drop(server_crypto);
        Some((manager, server_session, client, client_id, server_peers))
    });
    let (mut manager, server_session, mut client, client_id, mut server_peers) =
        paired.expect("paired CNG keys must establish");

    manager.set_steam_auth_enabled(true);
    let mut crypto = WindowsHandshakeCrypto::new(&rsa, &rsa_provider, &mut server_peers);
    let mut sink = TestReply::default();
    let mut compat = CompatServices;

    let _ = manager
        .prepare_pending_player(server_session, 3, 1_000_000)
        .unwrap();
    assert!(manager.process_auth_queue_at(&mut sink, 1_100_000).is_ok());
    let _ = manager
        .send_pending_player_login(&mut sink, 0x0140_0001_0000_0042, false, 1_200_000)
        .unwrap();
    sink.calls.clear();

    // Send 0x0E55B00B auth ticket for steam_id.
    let steam_id = 76561198000000021_u64;
    let aux = b"76561198000000021\0";
    let secret = b"STAGE4_SECRET_TICKET";
    let mut rec = Vec::new();
    rec.extend_from_slice(&(aux.len() as u32).to_le_bytes());
    rec.extend_from_slice(aux);
    rec.extend_from_slice(&(secret.len() as u32).to_le_bytes());
    rec.extend_from_slice(secret);
    let mut frag = Vec::new();
    frag.extend_from_slice(&0x0E55_B00B_u32.to_le_bytes());
    frag.extend_from_slice(&0u32.to_le_bytes());
    frag.extend_from_slice(&(rec.len() as u32).to_le_bytes());
    frag.extend_from_slice(&0xFFFF_FFFF_u32.to_le_bytes());
    frag.extend_from_slice(&rec);

    let sealed_ticket = (0..16)
        .find_map(|_| sealed_client_frame(&mut client, client_id, 0x40, 0x4001, 2, 1, 0, &frag))
        .unwrap();
    // Missing active auth request fails closed (UnknownOrStaleSession).
    let make_ci = |dpnid: i32, sid: u64| CreateIdentityMessage {
        dpnid,
        playerid: dpnid,
        steam_id: sid,
        steam_session_ticket: ZeroizingTicket::new(vec![1, 2, 3]),
        id: "uid-21".into(),
        plain_id: "uid-21".into(),
        name: "Survivor".into(),
        plain_name: "Survivor".into(),
        face: "Face01".into(),
        speaker: "Male01".into(),
        pitch: 1.0,
        fullname: "Survivor".into(),
        files_count: 10,
        client_state: 3,
        version: 130,
        build: 164446,
    };
    assert_eq!(
        manager.record_create_identity(server_session, make_ci(3, steam_id)),
        Err(AdmissionRejectReason::UnknownOrStaleSession)
    );

    let mut out = [0u8; 2048];
    let mut count = out.len() as u64;
    let ticket_out = manager
        .process_at(
            request(1, false),
            &mut crypto,
            &sealed_ticket,
            &mut out,
            &mut count,
            ManagerConsumers {
                reply: &mut sink,
                processed: &mut compat,
            },
            1_300_000,
        )
        .unwrap();
    let OutputDisposition::AuthTicketComplete { request: auth_req, .. } = ticket_out.disposition
    else {
        panic!("expected AuthTicketComplete");
    };

    // Mismatched CreateIdentity steam_id fails closed.
    assert_eq!(
        manager.record_create_identity(server_session, make_ci(3, steam_id + 1)),
        Err(AdmissionRejectReason::SteamIdMismatch)
    );

    // steam_id == 0 binds to active request's expected_steam_id and dpnid == 0 binds to local_key.
    assert_eq!(
        manager.record_create_identity(server_session, make_ci(0, 0)),
        Ok(steam_id)
    );
    assert_eq!(
        manager.pending_stage4_identity_summary(server_session),
        Some((3, steam_id, "uid-21".into(), "Survivor".into()))
    );

    // Matching nonzero CreateIdentity + Steam validation + ContentVerdict::Approved unlocks Stage 4 sends.
    let mut good_ci = make_ci(3, steam_id);
    good_ci.steam_session_ticket = ZeroizingTicket::new(b"IDENTITY_SECRET_BLOB".to_vec());
    assert_eq!(
        manager.record_create_identity(server_session, good_ci.clone()),
        Ok(steam_id)
    );
    assert_eq!(
        manager.apply_steam_validation(steam_id, 0),
        Ok(AdmissionProgress::AwaitingContent)
    );
    assert_eq!(
        manager.try_send_stage4_identity_and_server_state(&mut sink, server_session, 2, 1_400_000),
        Ok(None)
    );
    assert_eq!(
        manager.apply_content_verdict(ContentVerdictEvent {
            session: auth_req.session,
            local_key: auth_req.local_key,
            expected_steam_id: auth_req.expected_steam_id,
            request_id: auth_req.request_id,
            verdict: ContentVerdict::Approved,
        }),
        Ok(AdmissionProgress::ReadyForAdmission(auth_req))
    );
    assert!(manager.try_complete_admission(server_session).is_ok());

    let (echo_bytes, sent_state) = manager
        .try_send_stage4_identity_and_server_state(&mut sink, server_session, 2, 1_500_000)
        .unwrap()
        .unwrap();
    assert_eq!(sent_state, 2);
    assert!(echo_bytes > 0);
    assert_eq!(sink.calls.len(), 2);

    // Client decrypts CreateIdentity(10) echo + ServerState(2).
    let mut decoded = [0u8; 2048];
    let mut used = decoded.len() as u64;
    let (_, echo_wire) = sink.calls.remove(0);
    assert_eq!(
        client
            .receive_local(server_addr, &echo_wire, &mut decoded, &mut used)
            .unwrap()
            .local
            .status,
        0
    );
    assert_eq!(
        CreateIdentityMessage::decode(&decoded[24..used as usize]),
        Ok(good_ci)
    );
    used = decoded.len() as u64;
    let (_, ss_wire) = sink.calls.remove(0);
    assert_eq!(
        client
            .receive_local(server_addr, &ss_wire, &mut decoded, &mut used)
            .unwrap()
            .local
            .status,
        0
    );
    assert_eq!(&decoded[24..used as usize], &[0x04, 0x02]);

    // ClientState monotonicity guards + MissionHeader(20) > 128B frame sealing.
    assert_eq!(
        manager.record_client_state_transition(server_session, 3),
        Err(ClientStateError::DuplicateState(3))
    );
    assert_eq!(
        manager.record_client_state_transition(server_session, 4),
        Ok((3, 4))
    );
    assert_eq!(
        manager.record_client_state_transition(server_session, 7),
        Ok((4, 7))
    );
    assert_eq!(
        manager.record_client_state_transition(server_session, 6),
        Err(ClientStateError::RollbackRejected {
            current: 7,
            requested: 6,
        })
    );

    let mh = MissionHeaderMessage::minimal_chernarus_plus();
    let mp = MissionParamsMessage::default();
    let mh_bytes = manager
        .send_stage4_mission_header_and_params(&mut sink, server_session, &mh, &mp, 1_600_000)
        .unwrap()
        .unwrap();
    assert!(mh_bytes > 160);
    assert_eq!(sink.calls.len(), 2);

    used = decoded.len() as u64;
    let (_, mh_wire) = sink.calls.remove(0);
    assert_eq!(
        client
            .receive_local(server_addr, &mh_wire, &mut decoded, &mut used)
            .unwrap()
            .local
            .status,
        0
    );
    assert_eq!(MissionHeaderMessage::decode(&decoded[24..used as usize]), Ok(mh));
    used = decoded.len() as u64;
    let (_, mp_wire) = sink.calls.remove(0);
    assert_eq!(
        client
            .receive_local(server_addr, &mp_wire, &mut decoded, &mut used)
            .unwrap()
            .local
            .status,
        0
    );
    assert_eq!(MissionParamsMessage::decode(&decoded[24..used as usize]), Ok(mp));

    // ClientState(10) requires serverState == 4.
    assert_eq!(
        manager.mark_stage4_world_entered(server_session, 2),
        Err(ClientStateError::InvalidServerState {
            expected: 4,
            actual: 2,
        })
    );
    assert_eq!(manager.mark_stage4_world_entered(server_session, 4), Ok(true));
    assert_eq!(manager.mark_stage4_world_entered(server_session, 4), Ok(false));

    // Stage 5 generic reliable + unreliable game message bridges.
    sink.calls.clear();
    let reliable_payload = b"\x34\x01stage5-reliable";
    let rel_len = manager
        .send_reliable_game_message(&mut sink, server_session, reliable_payload, 1_700_000)
        .unwrap();
    assert_eq!(rel_len, 24 + reliable_payload.len() + 2 + 40);
    assert_eq!(sink.calls.len(), 1);
    let (_, rel_wire) = sink.calls.remove(0);
    used = decoded.len() as u64;
    assert_eq!(
        client
            .receive_local(server_addr, &rel_wire, &mut decoded, &mut used)
            .unwrap()
            .local
            .status,
        0
    );
    assert_eq!(u16::from_le_bytes(decoded[2..4].try_into().unwrap()), FLAG_RELIABLE);
    assert_eq!(&decoded[24..used as usize], reliable_payload);
    let rel_seq = u32::from_le_bytes(decoded[8..12].try_into().unwrap());
    assert!(
        manager
            .owner
            .sessions
            .get(server_session)
            .unwrap()
            .pending_player
            .as_ref()
            .unwrap()
            .channel
            .iter_unacked()
            .any(|rec| rec.sequence == rel_seq && rec.payload == reliable_payload)
    );

    let unreliable_payload = b"\x35\x02stage5-unreliable";
    let unrel_len = manager
        .send_unreliable_game_message(&mut sink, server_session, unreliable_payload)
        .unwrap();
    assert_eq!(unrel_len, 24 + unreliable_payload.len() + 2 + 40);
    let (_, unrel_wire) = sink.calls.remove(0);
    used = decoded.len() as u64;
    assert_eq!(
        client
            .receive_local(server_addr, &unrel_wire, &mut decoded, &mut used)
            .unwrap()
            .local
            .status,
        0
    );
    assert_eq!(u16::from_le_bytes(decoded[2..4].try_into().unwrap()), 0);
    assert_eq!(&decoded[24..used as usize], unreliable_payload);
    let unrel_seq = u32::from_le_bytes(decoded[8..12].try_into().unwrap());
    assert_eq!(unrel_seq, rel_seq + 1);
    assert!(
        !manager
            .owner
            .sessions
            .get(server_session)
            .unwrap()
            .pending_player
            .as_ref()
            .unwrap()
            .channel
            .iter_unacked()
            .any(|rec| rec.sequence == unrel_seq)
    );
}

#[test]
fn multi_client_concurrent_pending_auth_and_admission_remain_isolated() {
    use crate::handshake::admission_gate::{ContentVerdict, ContentVerdictEvent};

    let mut peers = PeerKeyProvider::new(4, HashMode::Ephemeral).unwrap();
    let mut handshake = HandshakeOwner::new(4, 4).unwrap();
    let mut admit_peer = |peer: SocketAddr, sel: u16| {
        let mut key = None;
        assert_eq!(peers.generate(&mut key), 0);
        let pending = PendingSelector(sel);
        let established = EstablishedAssociation(sel + 10);
        let id = handshake
            .admit(
                peer,
                pending,
                HandshakeRecord {
                    state: 6,
                    key,
                    metadata: metadata(u32::from(established.0)),
                    reset_words: [7, 8],
                },
            )
            .ok()
            .unwrap();
        handshake
            .bindings
            .associate(
                Selection {
                    id,
                    peer: HandshakePeer::from(peer),
                    pending,
                },
                established,
            )
            .unwrap();
        id
    };
    let s1 = admit_peer(source(1), 1);
    let s2 = admit_peer(source(2), 2);
    let s3 = admit_peer(source(3), 3);

    let mut manager = WindowsInputManager::new(
        handshake,
        OuterAssociations::new(256, 4).unwrap(),
        control(0),
        values(),
        Arc::new(OwnedControlEvent::new(false, false).unwrap()),
    );
    let mut sink = TestReply::default();

    // Concurrent prepare_pending_player must allocate distinct local_keys without AuthQueueFull.
    let (_, p1) = manager.prepare_pending_player(s1, 3, 1_000).unwrap();
    let (_, p2) = manager.prepare_pending_player(s2, 3, 1_100).unwrap();
    let (_, p3) = manager.prepare_pending_player(s3, 3, 1_200).unwrap();
    assert_eq!(u32::from_le_bytes(p1[8..12].try_into().unwrap()), 3);
    assert_eq!(u32::from_le_bytes(p2[8..12].try_into().unwrap()), 4);
    assert_eq!(u32::from_le_bytes(p3[8..12].try_into().unwrap()), 5);

    // Promote and send PlayerLogin for all 3 sessions concurrently.
    for (idx, sess) in [s1, s2, s3].into_iter().enumerate() {
        assert!(
            manager
                .process_auth_queue_at(&mut sink, 2_000 + (idx as u64) * 100)
                .unwrap()
                .is_some()
        );
        assert!(
            manager
                .send_pending_player_login_for_session(
                    &mut sink,
                    sess,
                    0x0140_0001_0000_0042,
                    false,
                    2_500 + (idx as u64) * 100,
                )
                .unwrap()
                .is_some()
        );
    }
    assert_eq!(manager.process_auth_queue_at(&mut sink, 3_000).unwrap(), None);
    let active = manager.active_auth_sessions();
    assert_eq!(active, vec![s1, s2, s3]);

    // Open independent auth requests for all 3 concurrent SteamIDs.
    let sid1 = 76561198000000101_u64;
    let sid2 = 76561198000000102_u64;
    let sid3 = 76561198000000103_u64;
    let r1 = manager.open_auth_request(s1, sid1).unwrap();
    let r2 = manager.open_auth_request(s2, sid2).unwrap();
    let _r3 = manager.open_auth_request(s3, sid3).unwrap();
    assert_eq!(manager.session_for_steam_id(sid1), Some(s1));
    assert_eq!(manager.session_for_steam_id(sid2), Some(s2));
    assert_eq!(manager.session_for_steam_id(sid3), Some(s3));

    // Out-of-order Steam validation for s2 advances ONLY s2, leaving s1/s3 pending.
    assert_eq!(
        manager.apply_steam_validation(sid2, 0),
        Ok(AdmissionProgress::AwaitingContent)
    );
    assert_eq!(
        manager.try_complete_admission(s1),
        Err(AdmissionRejectReason::SteamVerdictMissing)
    );
    assert_eq!(
        manager.apply_content_verdict(ContentVerdictEvent {
            session: s2,
            local_key: r2.local_key,
            expected_steam_id: sid2,
            request_id: r2.request_id,
            verdict: ContentVerdict::Approved,
        }),
        Ok(AdmissionProgress::ReadyForAdmission(r2))
    );
    assert_eq!(manager.try_complete_admission(s2), Ok(r2));
    assert!(manager.is_session_admitted(s2));
    assert!(!manager.is_session_admitted(s1));
    assert!(!manager.is_session_admitted(s3));

    // Disconnecting s2 leaves s1 and s3 intact.
    assert!(manager.remove(s2).is_some());
    assert_eq!(manager.active_auth_sessions(), vec![s1, s3]);
    assert_eq!(manager.apply_steam_validation(sid1, 0), Ok(AdmissionProgress::AwaitingContent));
    assert_eq!(manager.apply_steam_validation(sid3, 5), Ok(AdmissionProgress::Denied));
    assert_eq!(
        manager.try_complete_admission(s3),
        Err(AdmissionRejectReason::SteamDenied { code: 5 })
    );
    assert_eq!(
        manager.apply_content_verdict(ContentVerdictEvent {
            session: s1,
            local_key: r1.local_key,
            expected_steam_id: sid1,
            request_id: r1.request_id,
            verdict: ContentVerdict::Approved,
        }),
        Ok(AdmissionProgress::ReadyForAdmission(r1))
    );
    assert_eq!(manager.try_complete_admission(s1), Ok(r1));
    assert!(manager.is_session_admitted(s1));
}

#[test]
fn process_channel_timers_drains_multiple_sessions_with_retransmits_and_acks() {
    let mut handshake = HandshakeOwner::new(8, 8).unwrap();
    let mut peers = PeerKeyProvider::new(8, HashMode::Ephemeral).unwrap();
    let mut admit_peer = |peer: SocketAddr, sel: u16| -> SessionId {
        let mut key = None;
        assert_eq!(peers.generate(&mut key), 0);
        let pending = PendingSelector(sel);
        let established = EstablishedAssociation(sel + 10);
        let id = handshake
            .admit(
                peer,
                pending,
                HandshakeRecord {
                    state: 6,
                    key,
                    metadata: metadata(u32::from(established.0)),
                    reset_words: [7, 8],
                },
            )
            .ok()
            .unwrap();
        handshake
            .bindings
            .associate(
                Selection {
                    id,
                    peer: HandshakePeer::from(peer),
                    pending,
                },
                established,
            )
            .unwrap();
        id
    };
    let s1 = admit_peer(source(1), 1);
    let s2 = admit_peer(source(2), 2);
    let s3 = admit_peer(source(3), 3);
    let s4 = admit_peer(source(4), 4);

    let mut manager = WindowsInputManager::new(
        handshake,
        OuterAssociations::new(256, 8).unwrap(),
        control(0),
        values(),
        Arc::new(OwnedControlEvent::new(false, false).unwrap()),
    );
    let mut sink = TestReply::default();

    for (idx, s) in [s1, s2, s3, s4].into_iter().enumerate() {
        let _ = manager
            .prepare_pending_player(s, 3 + idx as u32, 1_000_000)
            .unwrap();
    }

    // s1: 2 due reliable outbound frames (at t=1_000_000).
    let ch1 = &mut manager
        .owner
        .sessions
        .get_mut(s1)
        .unwrap()
        .pending_player
        .as_mut()
        .unwrap()
        .channel;
    ch1.track_reliable_outbound(1, FLAG_RELIABLE, &[0xAA; 12], 1_000_000);
    ch1.track_reliable_outbound(2, FLAG_RELIABLE, &[0xBB; 16], 1_000_000);

    // s2: completely idle (rx_reliable_pending == 0, unacked_count == 0).
    // s3: only pending inbound ACK (rx_reliable_pending == 2).
    manager
        .owner
        .sessions
        .get_mut(s3)
        .unwrap()
        .pending_player
        .as_mut()
        .unwrap()
        .channel
        .rx_reliable_pending = 2;

    // s4: 1 unacked frame sent at 1_000_000 + INITIAL_RTO_US/2 (not due at first_due) + pending inbound ACK.
    let first_due = 1_000_000 + INITIAL_RTO_US;
    let s4_sent_at = 1_000_000 + INITIAL_RTO_US / 2;
    let ch4 = &mut manager
        .owner
        .sessions
        .get_mut(s4)
        .unwrap()
        .pending_player
        .as_mut()
        .unwrap()
        .channel;
    ch4.track_reliable_outbound(1, FLAG_RELIABLE, &[0xCC; 20], s4_sent_at);
    ch4.rx_reliable_pending = 1;

    // At t = first_due: ONE call drains s1 (2 retx), s3 (1 ACK), and s4 (1 ACK) = 4 frames; s2 skipped.
    assert!(manager
        .process_channel_timers_at(&mut sink, first_due)
        .unwrap()
        .is_some());
    assert_eq!(sink.calls.len(), 4);
    assert_eq!(sink.calls[0].0, source(1));
    assert_eq!(sink.calls[0].1.len(), 24 + 12 + 2 + 40);
    assert_eq!(sink.calls[1].0, source(1));
    assert_eq!(sink.calls[1].1.len(), 24 + 16 + 2 + 40);
    assert_eq!(sink.calls[2].0, source(3));
    assert_eq!(sink.calls[2].1.len(), CONTROL_HEADER_WIRE_LEN);
    assert_eq!(sink.calls[3].0, source(4));
    assert_eq!(sink.calls[3].1.len(), CONTROL_HEADER_WIRE_LEN);
    sink.calls.clear();

    // Immediately re-polling at t = first_due emits nothing.
    assert_eq!(manager.process_channel_timers_at(&mut sink, first_due), Ok(None));

    // At s4_sent_at + INITIAL_RTO_US: only s4's retransmit becomes due (s1 RTO doubled to 2*INITIAL_RTO_US).
    assert!(manager
        .process_channel_timers_at(&mut sink, s4_sent_at + INITIAL_RTO_US)
        .unwrap()
        .is_some());
    assert_eq!(sink.calls.len(), 1);
    assert_eq!(sink.calls[0].0, source(4));
    assert_eq!(sink.calls[0].1.len(), 24 + 20 + 2 + 40);
}

#[test]
fn ten_concurrent_peers_exchange_stage5_frames_chat_timers_and_disconnect_cleanly() {
    use crate::handshake::admission_gate::{ContentVerdict, ContentVerdictEvent};
    use crate::handshake::post_ccca_wire::{
        ChatMessage, ChatMessageRef, Stage4ClientMessageRef, for_each_client_stage4_message,
    };

    const PEERS: usize = 10;
    let rsa = rsa();
    let rsa_provider = RsaBindingProvider::new(1).unwrap();
    let server_addr = source(29402);

    let paired = (0..8).find_map(|_| {
        let mut server_peers = PeerKeyProvider::new(16, HashMode::Ephemeral).unwrap();
        let mut client_peers = PeerKeyProvider::new(16, HashMode::Ephemeral).unwrap();
        let mut manager = WindowsInputManager::new(
            HandshakeOwner::new(16, 16).unwrap(),
            OuterAssociations::new(256, 16).unwrap(),
            control(0),
            values(),
            Arc::new(OwnedControlEvent::new(false, false).unwrap()),
        );
        let mut sink = TestReply::default();
        let mut services = TestServices::default();
        let mut clients = Vec::with_capacity(PEERS);

        {
            let mut server_crypto =
                WindowsHandshakeCrypto::new(&rsa, &rsa_provider, &mut server_peers);

            for i in 0..PEERS {
                let peer_addr = source((i + 1) as u16);
                let mut client = owner();
                let mut wire = [0u8; 512];
                let mut size = wire.len() as u64;
                let client_id = client
                    .start_state_one(
                        NewStateOne {
                            source: server_addr,
                            pending: PendingSelector(0),
                            metadata: metadata((i + 1) as u32),
                        },
                        &mut WindowsStateOneBackend::new(&rsa_provider, &mut client_peers),
                        &[],
                        &mut wire,
                        &mut size,
                        &mut None,
                    )
                    .unwrap()
                    .session
                    .unwrap();

                let mut out = [0u8; 512];
                let mut count = out.len() as u64;
                let _ = manager
                    .process(
                        HandshakeInputRequest {
                            source: peer_addr,
                            admission: PendingAdmission::Enabled {
                                pending: PendingSelector((i + 1) as u16),
                                metadata: metadata((i + 1) as u32),
                            },
                        },
                        &mut server_crypto,
                        &wire[..size as usize],
                        &mut out,
                        &mut count,
                        ManagerConsumers {
                            reply: &mut sink,
                            processed: &mut services,
                        },
                    )
                    .unwrap();
                let (_, reply0) = sink.calls.pop().unwrap();
                size = wire.len() as u64;
                client
                    .process_state_one(
                        client_id,
                        &mut WindowsStateOneBackend::new(&rsa_provider, &mut client_peers),
                        &reply0,
                        &mut wire,
                        &mut size,
                        &mut None,
                    )
                    .unwrap();

                if local_fallback_payload(&wire[..size as usize]).is_some() {
                    return None;
                }
                count = out.len() as u64;
                let _ = manager
                    .process(
                        HandshakeInputRequest {
                            source: peer_addr,
                            admission: PendingAdmission::Disabled,
                        },
                        &mut server_crypto,
                        &wire[..size as usize],
                        &mut out,
                        &mut count,
                        ManagerConsumers {
                            reply: &mut sink,
                            processed: &mut services,
                        },
                    )
                    .unwrap();
                let (_, reply1) = sink.calls.pop().unwrap();
                if local_fallback_payload(&reply1).is_some() {
                    return None;
                }
                client
                    .process_state_three(client_id, &reply1, &mut [], &mut 0, &mut None)
                    .unwrap();

                let frame = sealed_client_frame(
                    &mut client,
                    client_id,
                    0x40,
                    0x0001,
                    1,
                    1,
                    0,
                    &[0u8; 12],
                )?;
                count = out.len() as u64;
                let _ = manager.process(
                    HandshakeInputRequest {
                        source: peer_addr,
                        admission: PendingAdmission::Disabled,
                    },
                    &mut server_crypto,
                    &frame,
                    &mut out,
                    &mut count,
                    ManagerConsumers {
                        reply: &mut sink,
                        processed: &mut services,
                    },
                );
                let (_, server_sid) = manager.owner.established_for_source(peer_addr)?;
                if manager.owner.record(server_sid)?.state != 6 {
                    return None;
                }
                clients.push((
                    client,
                    client_id,
                    server_sid,
                    peer_addr,
                    76561198000000200_u64 + i as u64,
                ));
            }
        }

        Some((manager, clients, server_peers, client_peers))
    });
    let (mut manager, mut clients, mut server_peers, _client_peers) =
        paired.expect("10 paired CNG handshakes must succeed");
    let mut crypto = WindowsHandshakeCrypto::new(&rsa, &rsa_provider, &mut server_peers);
    let mut sink = TestReply::default();

    // Admit all 10 peers through Stage 3 into Stage 5.
    for (idx, (_, _, server_sid, _, steam_id)) in clients.iter().enumerate() {
        let t0 = 1_000_000 + idx as u64 * 100;
        let _ = manager.prepare_pending_player(*server_sid, 3 + idx as u32, t0).unwrap();
        assert!(manager.process_auth_queue_at(&mut sink, t0 + 10).unwrap().is_some());
        assert!(
            manager
                .send_pending_player_login_for_session(
                    &mut sink,
                    *server_sid,
                    0x0140_0001_0000_0099,
                    true,
                    t0 + 20,
                )
                .unwrap()
                .is_some()
        );
        let req = manager.open_auth_request(*server_sid, *steam_id).unwrap();
        assert_eq!(
            manager.apply_steam_validation(*steam_id, 0),
            Ok(AdmissionProgress::AwaitingContent)
        );
        assert_eq!(
            manager.apply_content_verdict(ContentVerdictEvent {
                session: *server_sid,
                local_key: req.local_key,
                expected_steam_id: *steam_id,
                request_id: req.request_id,
                verdict: ContentVerdict::Approved,
            }),
            Ok(AdmissionProgress::ReadyForAdmission(req))
        );
        assert_eq!(manager.try_complete_admission(*server_sid), Ok(req));
    }

    let mut auth_scratch = Vec::with_capacity(16);
    manager.active_auth_sessions_into(&mut auth_scratch);
    assert_eq!(auth_scratch.len(), PEERS);

    // One timer pass after 1s RTO drains unacked frames across all 10 peers (40 frames total).
    sink.calls.clear();
    assert!(
        manager
            .process_channel_timers_at(&mut sink, 2_500_000)
            .unwrap()
            .is_some()
    );
    assert_eq!(sink.calls.len(), PEERS * 4);
    sink.calls.clear();

    // Every peer sends a reliable ChatMessage(12) + an unreliable UpdateNetworkInputActions(9) raw frame,
    // decoded via the zero-copy borrowed manager path + for_each_client_stage4_message.
    struct NoPolicy;
    impl super::super::miss_admission::MissAdmissionPolicy for NoPolicy {
        fn reserve(
            &mut self,
            _: SocketAddr,
            _: &[u8],
        ) -> Result<super::super::miss_admission::MissDecision, super::super::miss_admission::MissPolicyError>
        {
            Ok(super::super::miss_admission::MissDecision::Disabled)
        }
        fn commit(
            &mut self,
            _: &super::super::miss_admission::MissReservation,
            _: super::super::miss_admission::RetainedAdmission,
        ) -> Result<(), super::super::miss_admission::MissPolicyError> {
            Ok(())
        }
        fn release(
            &mut self,
            _: &super::super::miss_admission::MissReservation,
        ) -> Result<(), super::super::miss_admission::MissPolicyError> {
            Ok(())
        }
    }

    let mut compat = CompatServices;
    let mut policy = NoPolicy;
    let mut out = [0u8; 2048];
    let mut chat_scratch = Vec::with_capacity(128);

    for (idx, (client, client_sid, server_sid, peer_addr, _)) in clients.iter_mut().enumerate() {
        chat_scratch.clear();
        ChatMessage {
            channel: 1,
            quality: 1.0,
            sender: format!("Player{idx}"),
            text: format!("Msg{idx}"),
        }
        .encode_into(&mut chat_scratch)
        .unwrap();

        let wire_chat = (0..16)
            .find_map(|_| {
                sealed_client_frame(
                    client,
                    *client_sid,
                    0x40,
                    FLAG_RELIABLE | FLAG_ORDERED | FLAG_ACK_REQUESTED,
                    1,
                    1,
                    1,
                    &chat_scratch,
                )
            })
            .unwrap();
        let mut count = out.len() as u64;
        let res = manager
            .process_with_policy_borrowed_at(
                *peer_addr,
                &mut policy,
                &mut crypto,
                &wire_chat,
                &mut out,
                &mut count,
                ManagerConsumers {
                    reply: &mut sink,
                    processed: &mut compat,
                },
                2_600_000,
            )
            .unwrap();
        match res.disposition {
            OutputDispositionRef::GameMessage {
                session, payload, ..
            } => {
                assert_eq!(session, *server_sid);
                let mut seen = 0usize;
                for_each_client_stage4_message(payload.as_ref(), |msg| {
                    seen += 1;
                    assert!(matches!(
                        msg,
                        Stage4ClientMessageRef::Chat(ChatMessageRef { channel: 1, .. })
                    ));
                })
                .unwrap();
                assert_eq!(seen, 1);
            }
            other => panic!("expected borrowed GameMessage, got {other:?}"),
        }

        // Unreliable Stage 5 input frame (eid = 9).
        let raw_input = [0x09_u8, 0x10, 0x20, idx as u8];
        let wire_unrel = (0..16)
            .find_map(|_| sealed_client_frame(client, *client_sid, 0x40, 0, 2, 1, 1, &raw_input))
            .unwrap();
        count = out.len() as u64;
        let res2 = manager
            .process_with_policy_borrowed_at(
                *peer_addr,
                &mut policy,
                &mut crypto,
                &wire_unrel,
                &mut out,
                &mut count,
                ManagerConsumers {
                    reply: &mut sink,
                    processed: &mut compat,
                },
                2_605_000,
            )
            .unwrap();
        assert!(matches!(
            res2.disposition,
            OutputDispositionRef::GameMessage {
                session,
                payload,
                ..
            } if session == *server_sid && payload.as_ref() == raw_input
        ));
    }

    // Server broadcasts a reliable chat frame + unreliable frame to every connected peer and each client decrypts it.
    sink.calls.clear();
    let broadcast_chat = ChatMessage {
        channel: 0,
        quality: 1.0,
        sender: "Server".to_owned(),
        text: "Welcome10".to_owned(),
    }
    .encode()
    .unwrap();
    let unrel_state = [0x25_u8, 0x01, 0x02, 0x03];
    for (client, _, server_sid, peer_addr, _) in &mut clients {
        let rel_len = manager
            .send_reliable_game_message(&mut sink, *server_sid, &broadcast_chat, 2_700_000)
            .unwrap();
        let (_, rel_wire) = sink.calls.last().unwrap();
        assert_eq!(rel_wire.len(), rel_len);
        let mut decoded = [0u8; 256];
        let mut used = decoded.len() as u64;
        assert_eq!(
            client
                .receive_local(server_addr, rel_wire, &mut decoded, &mut used)
                .unwrap()
                .local
                .status,
            0
        );
        assert_eq!(&decoded[24..used as usize], broadcast_chat.as_slice());

        let unrel_len = manager
            .send_unreliable_game_message(&mut sink, *server_sid, &unrel_state)
            .unwrap();
        let (dest, unrel_wire) = sink.calls.last().unwrap();
        assert_eq!(*dest, *peer_addr);
        assert_eq!(unrel_wire.len(), unrel_len);
        used = decoded.len() as u64;
        assert_eq!(
            client
                .receive_local(server_addr, unrel_wire, &mut decoded, &mut used)
                .unwrap()
                .local
                .status,
            0
        );
        assert_eq!(&decoded[24..used as usize], &unrel_state);
    }

    // Peers 2, 5, and 8 cleanly disconnect via MAGIC_DESTROY_PLAYER (0xDDD15072).
    let mut destroy_payload = [0u8; 5];
    destroy_payload[..4].copy_from_slice(&MAGIC_DESTROY_PLAYER.to_le_bytes());
    destroy_payload[4] = 1;
    for &idx in &[2usize, 5, 8] {
        let (ref mut client, client_sid, server_sid, peer_addr, _) = clients[idx];
        let wire_bye = (0..16)
            .find_map(|_| {
                sealed_client_frame(
                    client,
                    client_sid,
                    0x40,
                    FLAG_RELIABLE | FLAG_URGENT | FLAG_APP_PAYLOAD,
                    3,
                    1,
                    1,
                    &destroy_payload,
                )
            })
            .unwrap();
        let mut count = out.len() as u64;
        let bye_res = manager
            .process_with_policy_borrowed_at(
                peer_addr,
                &mut policy,
                &mut crypto,
                &wire_bye,
                &mut out,
                &mut count,
                ManagerConsumers {
                    reply: &mut sink,
                    processed: &mut compat,
                },
                2_800_000,
            )
            .unwrap();
        assert!(matches!(
            bye_res.disposition,
            OutputDispositionRef::ClientDisconnect {
                session,
                close_flag: 1,
                ..
            } if session == server_sid
        ));
        assert!(manager.owner.sessions.get(server_sid).is_none());
    }

    manager.active_auth_sessions_into(&mut auth_scratch);
    assert_eq!(auth_scratch.len(), PEERS - 3);
    assert_eq!(manager.drain_pending_steam_closures().len(), 3);
}

#[test]
fn stage4_states_zero_to_ten_and_batched_game_sends() {
    use crate::handshake::admission_gate::{ContentVerdict, ContentVerdictEvent};

    let rsa = rsa();
    let rsa_provider = RsaBindingProvider::new(1).unwrap();
    let peer = source(77);
    let server_addr = source(29402);

    let paired = (0..16).find_map(|_| {
        let mut server_peers = PeerKeyProvider::new(1, HashMode::Ephemeral).unwrap();
        let mut client_peers = PeerKeyProvider::new(1, HashMode::Ephemeral).unwrap();
        let mut manager = WindowsInputManager::new(
            owner(),
            OuterAssociations::new(256, 1).unwrap(),
            control(0),
            values(),
            Arc::new(OwnedControlEvent::new(false, false).unwrap()),
        );
        let mut sink = TestReply::default();
        let mut services = TestServices::default();
        let mut client = owner();
        let mut wire = [0u8; 512];
        let mut size = wire.len() as u64;
        let client_id = client
            .start_state_one(
                NewStateOne {
                    source: server_addr,
                    pending: PendingSelector(0),
                    metadata: metadata(1),
                },
                &mut WindowsStateOneBackend::new(&rsa_provider, &mut client_peers),
                &[],
                &mut wire,
                &mut size,
                &mut None,
            )
            .unwrap()
            .session
            .unwrap();
        let mut out = [0u8; 512];
        let mut count = out.len() as u64;
        {
            let mut server_crypto =
                WindowsHandshakeCrypto::new(&rsa, &rsa_provider, &mut server_peers);
            let _ = manager
                .process(
                    request(77, true),
                    &mut server_crypto,
                    &wire[..size as usize],
                    &mut out,
                    &mut count,
                    ManagerConsumers {
                        reply: &mut sink,
                        processed: &mut services,
                    },
                )
                .unwrap();
            let (_, reply0) = sink.calls.pop().unwrap();
            size = wire.len() as u64;
            client
                .process_state_one(
                    client_id,
                    &mut WindowsStateOneBackend::new(&rsa_provider, &mut client_peers),
                    &reply0,
                    &mut wire,
                    &mut size,
                    &mut None,
                )
                .unwrap();
            if local_fallback_payload(&wire[..size as usize]).is_some() {
                return None;
            }
            count = out.len() as u64;
            let _ = manager
                .process(
                    request(77, false),
                    &mut server_crypto,
                    &wire[..size as usize],
                    &mut out,
                    &mut count,
                    ManagerConsumers {
                        reply: &mut sink,
                        processed: &mut services,
                    },
                )
                .unwrap();
            let (_, reply1) = sink.calls.pop().unwrap();
            if local_fallback_payload(&reply1).is_some() {
                return None;
            }
            client
                .process_state_three(client_id, &reply1, &mut [], &mut 0, &mut None)
                .unwrap();
            let frame =
                sealed_client_frame(&mut client, client_id, 0x40, 0x0001, 1, 1, 0, &[0u8; 12])?;
            count = out.len() as u64;
            let _ = manager.process(
                request(77, false),
                &mut server_crypto,
                &frame,
                &mut out,
                &mut count,
                ManagerConsumers {
                    reply: &mut sink,
                    processed: &mut services,
                },
            );
        }
        let (_, server_session) = manager.owner.established_for_source(peer)?;
        if manager.owner.record(server_session)?.state != 6 {
            return None;
        }
        Some((manager, server_session, client))
    });
    let (mut manager, server_session, mut client) =
        paired.expect("paired CNG session must establish");
    let mut sink = TestReply::default();

    let _ = manager.prepare_pending_player(server_session, 7, 1_000_000).unwrap();
    assert!(manager.process_auth_queue_at(&mut sink, 1_001_000).unwrap().is_some());
    let steam_id = 76561198000000777_u64;
    let req = manager.open_auth_request(server_session, steam_id).unwrap();
    assert!(
        manager
            .send_pending_player_login_for_session(
                &mut sink,
                server_session,
                0x0140_0001_0000_0007,
                false,
                1_002_000,
            )
            .unwrap()
            .is_some()
    );
    assert_eq!(manager.stage4_client_state(server_session), Some(3));
    assert!(!manager.is_stage4_world_entered(server_session));

    assert_eq!(
        manager.apply_steam_validation(steam_id, 0),
        Ok(AdmissionProgress::AwaitingContent)
    );
    assert_eq!(
        manager.apply_content_verdict(ContentVerdictEvent {
            session: server_session,
            local_key: req.local_key,
            expected_steam_id: steam_id,
            request_id: req.request_id,
            verdict: ContentVerdict::Approved,
        }),
        Ok(AdmissionProgress::ReadyForAdmission(req))
    );
    assert_eq!(manager.try_complete_admission(server_session), Ok(req));

    // All retail ClientState transitions 3 -> 4 -> 5 -> 6 -> 7 -> 8 -> 9 -> 10 succeed cleanly.
    for (prev, next) in (3u32..10).zip(4u32..=10) {
        assert_eq!(
            manager.record_client_state_transition(server_session, next),
            Ok((prev, next))
        );
        assert_eq!(manager.stage4_client_state(server_session), Some(next));
    }

    // All ServerState values 0..=10 transmit cleanly.
    sink.calls.clear();
    for sstate in 0u32..=10 {
        let len = manager
            .send_stage4_server_state(&mut sink, server_session, sstate, 1_010_000 + u64::from(sstate))
            .unwrap();
        assert_eq!(len, 24 + 2 + 2 + 40);
    }
    assert_eq!(sink.calls.len(), 11);

    // mark_stage4_world_entered rejects <4 or >10 and accepts 4..=10.
    assert_eq!(
        manager.mark_stage4_world_entered(server_session, 3),
        Err(ClientStateError::InvalidServerState {
            expected: 4,
            actual: 3,
        })
    );
    assert_eq!(
        manager.mark_stage4_world_entered(server_session, 11),
        Err(ClientStateError::InvalidServerState {
            expected: 4,
            actual: 11,
        })
    );
    assert_eq!(manager.mark_stage4_world_entered(server_session, 5), Ok(true));
    assert!(manager.is_stage4_world_entered(server_session));
    assert_eq!(manager.mark_stage4_world_entered(server_session, 10), Ok(false));

    // Batched reliable & unreliable sends resolve custody once and fail atomically on oversized payloads.
    sink.calls.clear();
    assert_eq!(
        manager.send_reliable_game_messages_batch::<_, &[u8]>(&mut sink, server_session, &[], 1_020_000),
        Ok(0)
    );
    let oversized = vec![0xEE_u8; MAX_RELIABLE_PAYLOAD_LEN + 1];
    assert_eq!(
        manager.send_reliable_game_messages_batch(
            &mut sink,
            server_session,
            &[b"ok".as_slice(), oversized.as_slice()],
            1_020_000,
        ),
        Err(JoinChallengeOutputError::InvalidPacket)
    );
    assert!(sink.calls.is_empty());

    let rel_batch = vec![vec![0x34, 0x01, 0x02], vec![0x35, 0xAA, 0xBB, 0xCC]];
    let rel_bytes = manager
        .send_reliable_game_messages_batch(&mut sink, server_session, &rel_batch, 1_030_000)
        .unwrap();
    assert_eq!(sink.calls.len(), 2);
    assert_eq!(rel_bytes, (24 + 3 + 2 + 40) + (24 + 4 + 2 + 40));

    let unrel_batch: [&[u8]; 2] = [b"\x25\x01\x02", b"\x35\x09"];
    let unrel_bytes = manager
        .send_unreliable_game_messages_batch(&mut sink, server_session, &unrel_batch)
        .unwrap();
    assert_eq!(sink.calls.len(), 4);
    assert_eq!(unrel_bytes, (24 + 3 + 2 + 40) + (24 + 2 + 2 + 40));

    let mut decoded = [0u8; 256];
    for (idx, (_, wire)) in sink.calls.drain(..).enumerate() {
        let mut used = decoded.len() as u64;
        assert_eq!(
            client
                .receive_local(server_addr, &wire, &mut decoded, &mut used)
                .unwrap()
                .local
                .status,
            0
        );
        assert_eq!(
            validate_processed_output(&mut decoded[..used as usize], used, false),
            Ok(EnvelopeDecision::Dispatch),
            "batch frame #{idx} must carry a valid CRC-32 checksum"
        );
        let expected: &[u8] = match idx {
            0 => rel_batch[0].as_slice(),
            1 => rel_batch[1].as_slice(),
            2 => unrel_batch[0],
            _ => unrel_batch[1],
        };
        assert_eq!(&decoded[24..used as usize], expected);
    }

    // Multi-packet reliable retransmits reuse the same plaintext scratch buffer; every retransmitted
    // frame must still clear [4..8] before hashing so packets #1+ are not dropped by DayZ_x64.
    assert!(
        manager
            .process_channel_timers_at(&mut sink, 1_030_000 + INITIAL_RTO_US)
            .unwrap()
            .is_some()
    );
    assert!(sink.calls.len() >= 2);
    for (idx, (_, wire)) in sink.calls.drain(..).enumerate() {
        let mut used = decoded.len() as u64;
        assert_eq!(
            client
                .receive_local(server_addr, &wire, &mut decoded, &mut used)
                .unwrap()
                .local
                .status,
            0
        );
        assert_eq!(
            validate_processed_output(&mut decoded[..used as usize], used, false),
            Ok(EnvelopeDecision::Dispatch),
            "retransmit frame #{idx} must carry a valid CRC-32 checksum"
        );
    }
}

#[test]
fn sixty_four_concurrent_peers_full_stage4_to_10_batch_and_disconnect() {
    use crate::handshake::admission_gate::{ContentVerdict, ContentVerdictEvent};
    use crate::handshake::post_ccca_wire::{
        ChatMessage, ChatMessageRef, Stage4ClientMessageRef, for_each_client_stage4_message,
    };

    const PEERS: usize = 64;
    let rsa = rsa();
    let rsa_provider = RsaBindingProvider::new(1).unwrap();
    let server_addr = source(29402);

    let paired = (0..8).find_map(|_| {
        let mut server_peers = PeerKeyProvider::new(PEERS, HashMode::Ephemeral).unwrap();
        let mut client_peers = PeerKeyProvider::new(PEERS, HashMode::Ephemeral).unwrap();
        let mut manager = WindowsInputManager::new(
            HandshakeOwner::new(PEERS, PEERS).unwrap(),
            OuterAssociations::new(256, PEERS).unwrap(),
            control(0),
            values(),
            Arc::new(OwnedControlEvent::new(false, false).unwrap()),
        );
        let mut sink = TestReply::default();
        let mut services = TestServices::default();
        let mut clients = Vec::with_capacity(PEERS);

        {
            let mut server_crypto =
                WindowsHandshakeCrypto::new(&rsa, &rsa_provider, &mut server_peers);

            for i in 0..PEERS {
                let peer_addr = source((i + 1) as u16);
                let mut client = owner();
                let mut wire = [0u8; 512];
                let mut size = wire.len() as u64;
                let client_id = client
                    .start_state_one(
                        NewStateOne {
                            source: server_addr,
                            pending: PendingSelector(0),
                            metadata: metadata((i + 1) as u32),
                        },
                        &mut WindowsStateOneBackend::new(&rsa_provider, &mut client_peers),
                        &[],
                        &mut wire,
                        &mut size,
                        &mut None,
                    )
                    .unwrap()
                    .session
                    .unwrap();

                let mut out = [0u8; 512];
                let mut count = out.len() as u64;
                let _ = manager
                    .process(
                        HandshakeInputRequest {
                            source: peer_addr,
                            admission: PendingAdmission::Enabled {
                                pending: PendingSelector((i + 1) as u16),
                                metadata: metadata((i + 1) as u32),
                            },
                        },
                        &mut server_crypto,
                        &wire[..size as usize],
                        &mut out,
                        &mut count,
                        ManagerConsumers {
                            reply: &mut sink,
                            processed: &mut services,
                        },
                    )
                    .unwrap();
                let (_, reply0) = sink.calls.pop().unwrap();
                size = wire.len() as u64;
                client
                    .process_state_one(
                        client_id,
                        &mut WindowsStateOneBackend::new(&rsa_provider, &mut client_peers),
                        &reply0,
                        &mut wire,
                        &mut size,
                        &mut None,
                    )
                    .unwrap();

                if local_fallback_payload(&wire[..size as usize]).is_some() {
                    return None;
                }
                count = out.len() as u64;
                let _ = manager
                    .process(
                        HandshakeInputRequest {
                            source: peer_addr,
                            admission: PendingAdmission::Disabled,
                        },
                        &mut server_crypto,
                        &wire[..size as usize],
                        &mut out,
                        &mut count,
                        ManagerConsumers {
                            reply: &mut sink,
                            processed: &mut services,
                        },
                    )
                    .unwrap();
                let (_, reply1) = sink.calls.pop().unwrap();
                if local_fallback_payload(&reply1).is_some() {
                    return None;
                }
                client
                    .process_state_three(client_id, &reply1, &mut [], &mut 0, &mut None)
                    .unwrap();

                let frame = sealed_client_frame(
                    &mut client,
                    client_id,
                    0x40,
                    0x0001,
                    1,
                    1,
                    0,
                    &[0u8; 12],
                )?;
                count = out.len() as u64;
                let _ = manager.process(
                    HandshakeInputRequest {
                        source: peer_addr,
                        admission: PendingAdmission::Disabled,
                    },
                    &mut server_crypto,
                    &frame,
                    &mut out,
                    &mut count,
                    ManagerConsumers {
                        reply: &mut sink,
                        processed: &mut services,
                    },
                );
                let (_, server_sid) = manager.owner.established_for_source(peer_addr)?;
                if manager.owner.record(server_sid)?.state != 6 {
                    return None;
                }
                clients.push((
                    client,
                    client_id,
                    server_sid,
                    peer_addr,
                    76561198000001000_u64 + i as u64,
                ));
            }
        }

        Some((manager, clients, server_peers, client_peers))
    });
    let (mut manager, mut clients, mut server_peers, _client_peers) =
        paired.expect("64 paired CNG handshakes must succeed");
    let mut crypto = WindowsHandshakeCrypto::new(&rsa, &rsa_provider, &mut server_peers);
    let mut sink = TestReply::default();

    // Admit all 64 peers concurrently and drive Stage 4 -> 10 progression.
    for (idx, (_, _, server_sid, _, steam_id)) in clients.iter().enumerate() {
        let t0 = 1_000_000 + idx as u64 * 10;
        let _ = manager.prepare_pending_player(*server_sid, 3, t0).unwrap();
        assert!(manager.process_auth_queue_at(&mut sink, t0 + 1).unwrap().is_some());
        assert!(
            manager
                .send_pending_player_login_for_session(
                    &mut sink,
                    *server_sid,
                    0x0140_0001_0000_0064,
                    true,
                    t0 + 2,
                )
                .unwrap()
                .is_some()
        );
        let req = manager.open_auth_request(*server_sid, *steam_id).unwrap();
        assert_eq!(
            manager.apply_steam_validation(*steam_id, 0),
            Ok(AdmissionProgress::AwaitingContent)
        );
        assert_eq!(
            manager.apply_content_verdict(ContentVerdictEvent {
                session: *server_sid,
                local_key: req.local_key,
                expected_steam_id: *steam_id,
                request_id: req.request_id,
                verdict: ContentVerdict::Approved,
            }),
            Ok(AdmissionProgress::ReadyForAdmission(req))
        );
        assert_eq!(manager.try_complete_admission(*server_sid), Ok(req));

        for state in [4u32, 6, 7, 8, 9, 10] {
            let _ = manager.record_client_state_transition(*server_sid, state).unwrap();
        }
        assert!(
            manager
                .send_stage4_server_state(&mut sink, *server_sid, 5, t0 + 5)
                .is_ok()
        );
        assert_eq!(manager.mark_stage4_world_entered(*server_sid, 5), Ok(true));
        assert_eq!(manager.stage4_client_state(*server_sid), Some(10));
    }

    let mut auth_scratch = Vec::with_capacity(PEERS);
    manager.active_auth_sessions_into(&mut auth_scratch);
    assert_eq!(auth_scratch.len(), PEERS);

    // Single timer pass after 1s RTO drains all 64 peers' unacked frames (64 * 5 = 320 frames <= 512 cap).
    sink.calls.clear();
    assert!(
        manager
            .process_channel_timers_at(&mut sink, 2_500_000)
            .unwrap()
            .is_some()
    );
    assert_eq!(sink.calls.len(), PEERS * 5);
    sink.calls.clear();

    struct NoPolicy;
    impl super::super::miss_admission::MissAdmissionPolicy for NoPolicy {
        fn reserve(
            &mut self,
            _: SocketAddr,
            _: &[u8],
        ) -> Result<super::super::miss_admission::MissDecision, super::super::miss_admission::MissPolicyError>
        {
            Ok(super::super::miss_admission::MissDecision::Disabled)
        }
        fn commit(
            &mut self,
            _: &super::super::miss_admission::MissReservation,
            _: super::super::miss_admission::RetainedAdmission,
        ) -> Result<(), super::super::miss_admission::MissPolicyError> {
            Ok(())
        }
        fn release(
            &mut self,
            _: &super::super::miss_admission::MissReservation,
        ) -> Result<(), super::super::miss_admission::MissPolicyError> {
            Ok(())
        }
    }

    let mut compat = CompatServices;
    let mut policy = NoPolicy;
    let mut out = [0u8; 2048];
    let mut chat_scratch = Vec::with_capacity(128);

    // All 64 peers exchange reliable Chat(12) + unreliable Input(9) + batched server responses.
    let batch_rel_payloads = [b"\x03\x01\x05\x0A".as_slice(), b"\x55\x01\x02".as_slice()];
    let batch_unrel_payloads = [b"\x25\x11\x22".as_slice(), b"\x36\x33\x44".as_slice()];

    for (idx, (client, client_sid, server_sid, peer_addr, _)) in clients.iter_mut().enumerate() {
        chat_scratch.clear();
        ChatMessage {
            channel: 1,
            quality: 1.0,
            sender: format!("P{idx}"),
            text: format!("Go{idx}"),
        }
        .encode_into(&mut chat_scratch)
        .unwrap();

        let wire_chat = (0..16)
            .find_map(|_| {
                sealed_client_frame(
                    client,
                    *client_sid,
                    0x40,
                    FLAG_RELIABLE | FLAG_ORDERED | FLAG_ACK_REQUESTED,
                    1,
                    1,
                    1,
                    &chat_scratch,
                )
            })
            .unwrap();
        let mut count = out.len() as u64;
        let res = manager
            .process_with_policy_borrowed_at(
                *peer_addr,
                &mut policy,
                &mut crypto,
                &wire_chat,
                &mut out,
                &mut count,
                ManagerConsumers {
                    reply: &mut sink,
                    processed: &mut compat,
                },
                2_600_000,
            )
            .unwrap();
        assert!(matches!(
            res.disposition,
            OutputDispositionRef::GameMessage { session, .. } if session == *server_sid
        ));
        if let OutputDispositionRef::GameMessage { payload, .. } = res.disposition {
            let mut decoded_cnt = 0usize;
            for_each_client_stage4_message(payload.as_ref(), |msg| {
                decoded_cnt += 1;
                assert!(matches!(
                    msg,
                    Stage4ClientMessageRef::Chat(ChatMessageRef { channel: 1, .. })
                ));
            })
            .unwrap();
            assert_eq!(decoded_cnt, 1);
        }

        let raw_input = [0x09_u8, idx as u8, 0x42];
        let wire_unrel = (0..16)
            .find_map(|_| sealed_client_frame(client, *client_sid, 0x40, 0, 2, 1, 1, &raw_input))
            .unwrap();
        count = out.len() as u64;
        let res2 = manager
            .process_with_policy_borrowed_at(
                *peer_addr,
                &mut policy,
                &mut crypto,
                &wire_unrel,
                &mut out,
                &mut count,
                ManagerConsumers {
                    reply: &mut sink,
                    processed: &mut compat,
                },
                2_605_000,
            )
            .unwrap();
        assert!(matches!(
            res2.disposition,
            OutputDispositionRef::GameMessage {
                session,
                payload,
                ..
            } if session == *server_sid && payload.as_ref() == raw_input
        ));

        sink.calls.clear();
        let rel_b = manager
            .send_reliable_game_messages_batch(&mut sink, *server_sid, &batch_rel_payloads, 2_700_000)
            .unwrap();
        let unrel_b = manager
            .send_unreliable_game_messages_batch(&mut sink, *server_sid, &batch_unrel_payloads)
            .unwrap();
        assert!(rel_b > 0 && unrel_b > 0);
        assert_eq!(sink.calls.len(), 4);
        let mut decoded = [0u8; 256];
        for (pkt_i, (dest, wire)) in sink.calls.drain(..).enumerate() {
            assert_eq!(dest, *peer_addr);
            let mut used = decoded.len() as u64;
            assert_eq!(
                client
                    .receive_local(server_addr, &wire, &mut decoded, &mut used)
                    .unwrap()
                    .local
                    .status,
                0
            );
            let expected = if pkt_i < 2 {
                batch_rel_payloads[pkt_i]
            } else {
                batch_unrel_payloads[pkt_i - 2]
            };
            assert_eq!(&decoded[24..used as usize], expected);
        }
    }

    // Disconnect 16 peers cleanly via MAGIC_DESTROY_PLAYER (0xDDD15072) and verify 48 remain.
    let mut destroy_payload = [0u8; 5];
    destroy_payload[..4].copy_from_slice(&MAGIC_DESTROY_PLAYER.to_le_bytes());
    destroy_payload[4] = 1;
    for idx in (0..PEERS).step_by(4) {
        let (ref mut client, client_sid, server_sid, peer_addr, _) = clients[idx];
        let wire_bye = (0..16)
            .find_map(|_| {
                sealed_client_frame(
                    client,
                    client_sid,
                    0x40,
                    FLAG_RELIABLE | FLAG_URGENT | FLAG_APP_PAYLOAD,
                    3,
                    1,
                    1,
                    &destroy_payload,
                )
            })
            .unwrap();
        let mut count = out.len() as u64;
        let bye_res = manager
            .process_with_policy_borrowed_at(
                peer_addr,
                &mut policy,
                &mut crypto,
                &wire_bye,
                &mut out,
                &mut count,
                ManagerConsumers {
                    reply: &mut sink,
                    processed: &mut compat,
                },
                2_800_000,
            )
            .unwrap();
        assert!(matches!(
            bye_res.disposition,
            OutputDispositionRef::ClientDisconnect {
                session,
                close_flag: 1,
                ..
            } if session == server_sid
        ));
        assert!(manager.owner.sessions.get(server_sid).is_none());
    }

    manager.active_auth_sessions_into(&mut auth_scratch);
    assert_eq!(auth_scratch.len(), PEERS - 16);
    assert_eq!(manager.drain_pending_steam_closures().len(), 16);
}

#[test]
fn sixteen_concurrent_peers_60hz_bursts_and_flood_isolation_with_clean_disconnects() {
    use crate::handshake::admission_gate::{ContentVerdict, ContentVerdictEvent};
    use crate::handshake::post_ccca_wire::{
        ChatMessage, Stage4ClientMessageRef, for_each_client_stage4_message,
    };
    use crate::rate_limiter::{RateLimitDecision, RateLimitPolicy, Stage5Channel};

    const PEERS: usize = 16;
    let rsa = rsa();
    let rsa_provider = RsaBindingProvider::new(1).unwrap();
    let server_addr = source(29402);

    let paired = (0..8).find_map(|_| {
        let mut server_peers = PeerKeyProvider::new(PEERS, HashMode::Ephemeral).unwrap();
        let mut client_peers = PeerKeyProvider::new(PEERS, HashMode::Ephemeral).unwrap();
        let mut manager = WindowsInputManager::new(
            HandshakeOwner::new(PEERS, PEERS).unwrap(),
            OuterAssociations::new(256, PEERS).unwrap(),
            control(0),
            values(),
            Arc::new(OwnedControlEvent::new(false, false).unwrap()),
        );
        let mut sink = TestReply::default();
        let mut services = TestServices::default();
        let mut clients = Vec::with_capacity(PEERS);

        {
            let mut server_crypto =
                WindowsHandshakeCrypto::new(&rsa, &rsa_provider, &mut server_peers);

            for i in 0..PEERS {
                let peer_addr = source((i + 1) as u16);
                let mut client = owner();
                let mut wire = [0u8; 512];
                let mut size = wire.len() as u64;
                let client_id = client
                    .start_state_one(
                        NewStateOne {
                            source: server_addr,
                            pending: PendingSelector(0),
                            metadata: metadata((i + 1) as u32),
                        },
                        &mut WindowsStateOneBackend::new(&rsa_provider, &mut client_peers),
                        &[],
                        &mut wire,
                        &mut size,
                        &mut None,
                    )
                    .unwrap()
                    .session
                    .unwrap();

                let mut out = [0u8; 512];
                let mut count = out.len() as u64;
                let _ = manager
                    .process(
                        HandshakeInputRequest {
                            source: peer_addr,
                            admission: PendingAdmission::Enabled {
                                pending: PendingSelector((i + 1) as u16),
                                metadata: metadata((i + 1) as u32),
                            },
                        },
                        &mut server_crypto,
                        &wire[..size as usize],
                        &mut out,
                        &mut count,
                        ManagerConsumers {
                            reply: &mut sink,
                            processed: &mut services,
                        },
                    )
                    .unwrap();
                let (_, reply0) = sink.calls.pop().unwrap();
                size = wire.len() as u64;
                client
                    .process_state_one(
                        client_id,
                        &mut WindowsStateOneBackend::new(&rsa_provider, &mut client_peers),
                        &reply0,
                        &mut wire,
                        &mut size,
                        &mut None,
                    )
                    .unwrap();

                if local_fallback_payload(&wire[..size as usize]).is_some() {
                    return None;
                }
                count = out.len() as u64;
                let _ = manager
                    .process(
                        HandshakeInputRequest {
                            source: peer_addr,
                            admission: PendingAdmission::Disabled,
                        },
                        &mut server_crypto,
                        &wire[..size as usize],
                        &mut out,
                        &mut count,
                        ManagerConsumers {
                            reply: &mut sink,
                            processed: &mut services,
                        },
                    )
                    .unwrap();
                let (_, reply1) = sink.calls.pop().unwrap();
                if local_fallback_payload(&reply1).is_some() {
                    return None;
                }
                client
                    .process_state_three(client_id, &reply1, &mut [], &mut 0, &mut None)
                    .unwrap();

                let frame = sealed_client_frame(
                    &mut client,
                    client_id,
                    0x40,
                    0x0001,
                    1,
                    1,
                    0,
                    &[0u8; 12],
                )?;
                count = out.len() as u64;
                let _ = manager.process(
                    HandshakeInputRequest {
                        source: peer_addr,
                        admission: PendingAdmission::Disabled,
                    },
                    &mut server_crypto,
                    &frame,
                    &mut out,
                    &mut count,
                    ManagerConsumers {
                        reply: &mut sink,
                        processed: &mut services,
                    },
                );
                let (_, server_sid) = manager.owner.established_for_source(peer_addr)?;
                if manager.owner.record(server_sid)?.state != 6 {
                    return None;
                }
                clients.push((
                    client,
                    client_id,
                    server_sid,
                    peer_addr,
                    76561198000002000_u64 + i as u64,
                ));
            }
        }

        Some((manager, clients, server_peers, client_peers))
    });
    let (mut manager, mut clients, mut server_peers, _client_peers) =
        paired.expect("16 paired CNG handshakes must succeed");
    let mut crypto = WindowsHandshakeCrypto::new(&rsa, &rsa_provider, &mut server_peers);
    let mut sink = TestReply::default();

    manager.set_rate_limit_policy(RateLimitPolicy::default());
    assert_eq!(manager.rate_limit_policy(), RateLimitPolicy::default());

    // Admit all 16 peers concurrently.
    for (idx, (_, _, server_sid, _, steam_id)) in clients.iter().enumerate() {
        let t0 = 1_000_000 + idx as u64 * 10;
        let _ = manager.prepare_pending_player(*server_sid, 3, t0).unwrap();
        assert!(manager.process_auth_queue_at(&mut sink, t0 + 1).unwrap().is_some());
        assert!(
            manager
                .send_pending_player_login_for_session(
                    &mut sink,
                    *server_sid,
                    0x0140_0001_0000_0016,
                    true,
                    t0 + 2,
                )
                .unwrap()
                .is_some()
        );
        let req = manager.open_auth_request(*server_sid, *steam_id).unwrap();
        assert_eq!(
            manager.apply_steam_validation(*steam_id, 0),
            Ok(AdmissionProgress::AwaitingContent)
        );
        assert_eq!(
            manager.apply_content_verdict(ContentVerdictEvent {
                session: *server_sid,
                local_key: req.local_key,
                expected_steam_id: *steam_id,
                request_id: req.request_id,
                verdict: ContentVerdict::Approved,
            }),
            Ok(AdmissionProgress::ReadyForAdmission(req))
        );
        assert_eq!(manager.try_complete_admission(*server_sid), Ok(req));
        let _ = manager.record_client_state_transition(*server_sid, 10).unwrap();
    }

    struct NoPolicy;
    impl super::super::miss_admission::MissAdmissionPolicy for NoPolicy {
        fn reserve(
            &mut self,
            _: SocketAddr,
            _: &[u8],
        ) -> Result<super::super::miss_admission::MissDecision, super::super::miss_admission::MissPolicyError>
        {
            Ok(super::super::miss_admission::MissDecision::Disabled)
        }
        fn commit(
            &mut self,
            _: &super::super::miss_admission::MissReservation,
            _: super::super::miss_admission::RetainedAdmission,
        ) -> Result<(), super::super::miss_admission::MissPolicyError> {
            Ok(())
        }
        fn release(
            &mut self,
            _: &super::super::miss_admission::MissReservation,
        ) -> Result<(), super::super::miss_admission::MissPolicyError> {
            Ok(())
        }
    }

    let mut compat = CompatServices;
    let mut policy = NoPolicy;
    let mut out = [0u8; 2048];
    let mut chat_scratch = Vec::with_capacity(128);
    let mut seqs = [1u32; PEERS];

    // Peers 0..8 send legitimate 60 Hz Input9 (16,667 us spacing) + occasional Interact100/Inventory122/Chat12.
    for tick in 0..12u64 {
        let now_us = 2_000_000 + tick * 16_667;
        for (idx, (client, client_sid, server_sid, peer_addr, _)) in
            clients[..8].iter_mut().enumerate()
        {
            let seq = seqs[idx];
            seqs[idx] += 1;
            let raw_input = [0x09_u8, tick as u8, idx as u8];
            let wire = (0..16)
                .find_map(|_| {
                    sealed_client_frame(client, *client_sid, 0x40, 0, seq, 1, 1, &raw_input)
                })
                .unwrap();
            let mut count = out.len() as u64;
            let res = manager
                .process_with_policy_borrowed_at(
                    *peer_addr,
                    &mut policy,
                    &mut crypto,
                    &wire,
                    &mut out,
                    &mut count,
                    ManagerConsumers {
                        reply: &mut sink,
                        processed: &mut compat,
                    },
                    now_us,
                )
                .unwrap();
            if let OutputDispositionRef::GameMessage {
                session, payload, ..
            } = res.disposition
            {
                assert_eq!(session, *server_sid);
                assert_eq!(
                    manager.check_session_stage5_payload_at(session, payload.as_ref(), now_us),
                    Some(RateLimitDecision::Allowed)
                );
            } else {
                panic!("expected borrowed GameMessage");
            }
        }
    }

    // Legitimate peer burst on Interact100/Inventory122/Chat12 stays allowed.
    for (idx, (_, _, server_sid, _, _)) in clients[..8].iter().enumerate() {
        let now_us = 2_300_000 + idx as u64 * 100;
        assert_eq!(
            manager.check_session_rpc_rate_at(*server_sid, 100, now_us),
            Some(RateLimitDecision::Allowed)
        );
        assert_eq!(
            manager.check_session_rpc_rate_at(*server_sid, 122, now_us),
            Some(RateLimitDecision::Allowed)
        );
        assert_eq!(
            manager.check_session_rpc_rate_at(*server_sid, 12, now_us),
            Some(RateLimitDecision::Allowed)
        );
    }

    // Peers 8..16 execute a malicious flood across Chat12, ScriptRpc101, and Input9 at a single instant.
    let flood_us = 2_400_000_u64;
    for idx in 8..PEERS {
        let (ref mut client, client_sid, server_sid, peer_addr, _) = clients[idx];
        chat_scratch.clear();
        ChatMessage {
            channel: 0,
            quality: 1.0,
            sender: format!("Flood{idx}"),
            text: "SPAM".to_owned(),
        }
        .encode_into(&mut chat_scratch)
        .unwrap();

        for burst_i in 0..40u32 {
            let seq = seqs[idx];
            seqs[idx] += 1;
            let payload: &[u8] = if burst_i < 12 {
                &chat_scratch
            } else {
                &[0x65_u8, 0x02, 0x01, 0x01, burst_i as u8] // valid eid = 101 ScriptRPC
            };
            let wire = (0..16)
                .find_map(|_| {
                    sealed_client_frame(client, client_sid, 0x40, 0, seq, 1, 1, payload)
                })
                .unwrap();
            let mut count = out.len() as u64;
            let res = manager
                .process_with_policy_borrowed_at(
                    peer_addr,
                    &mut policy,
                    &mut crypto,
                    &wire,
                    &mut out,
                    &mut count,
                    ManagerConsumers {
                        reply: &mut sink,
                        processed: &mut compat,
                    },
                    flood_us,
                )
                .unwrap();
            if let OutputDispositionRef::GameMessage {
                session, payload, ..
            } = res.disposition
            {
                assert_eq!(session, server_sid);
                for_each_client_stage4_message(payload.as_ref(), |msg| {
                    let eid = match msg {
                        Stage4ClientMessageRef::Chat(_) => 12,
                        Stage4ClientMessageRef::RawGame { eid, .. } => eid,
                        _ => 0,
                    };
                    let _ = manager.check_session_rpc_rate_at(session, eid, flood_us);
                })
                .unwrap();
            }
        }
        for _ in 0..100 {
            let _ = manager.check_session_rpc_rate_at(server_sid, 9, flood_us);
        }

        let stats = manager.session_rate_limit_stats(server_sid).unwrap();
        assert_eq!(stats.allowed(Stage5Channel::Chat12), 4);
        assert_eq!(stats.dropped(Stage5Channel::Chat12), 8);
        assert_eq!(stats.allowed(Stage5Channel::ScriptRpc101), 8);
        assert_eq!(stats.dropped(Stage5Channel::ScriptRpc101), 20);
        assert_eq!(stats.allowed(Stage5Channel::Input9), 24);
        assert_eq!(stats.dropped(Stage5Channel::Input9), 76);
    }

    // Legitimate peers 0..8 suffered ZERO drops and continue cleanly after flood peers disconnect.
    for (_, _, server_sid, _, _) in &clients[..8] {
        let stats = manager.session_rate_limit_stats(*server_sid).unwrap();
        assert_eq!(stats.total_dropped(), 0);
        assert_eq!(stats.allowed(Stage5Channel::Input9), 12);
    }

    let mut destroy_payload = [0u8; 5];
    destroy_payload[..4].copy_from_slice(&MAGIC_DESTROY_PLAYER.to_le_bytes());
    destroy_payload[4] = 1;
    for idx in 8..PEERS {
        let seq = seqs[idx];
        let (ref mut client, client_sid, server_sid, peer_addr, _) = clients[idx];
        let wire_bye = (0..16)
            .find_map(|_| {
                sealed_client_frame(
                    client,
                    client_sid,
                    0x40,
                    FLAG_RELIABLE | FLAG_URGENT | FLAG_APP_PAYLOAD,
                    seq,
                    1,
                    1,
                    &destroy_payload,
                )
            })
            .unwrap();
        let mut count = out.len() as u64;
        let bye_res = manager
            .process_with_policy_borrowed_at(
                peer_addr,
                &mut policy,
                &mut crypto,
                &wire_bye,
                &mut out,
                &mut count,
                ManagerConsumers {
                    reply: &mut sink,
                    processed: &mut compat,
                },
                2_500_000,
            )
            .unwrap();
        assert!(matches!(
            bye_res.disposition,
            OutputDispositionRef::ClientDisconnect {
                session,
                close_flag: 1,
                ..
            } if session == server_sid
        ));
        assert!(manager.session_rate_limit_stats(server_sid).is_none());
    }

    let mut remaining = Vec::new();
    manager.active_auth_sessions_into(&mut remaining);
    assert_eq!(remaining.len(), 8);
    assert_eq!(manager.drain_pending_steam_closures().len(), 8);
}

#[test]
fn udp_split_packets_reassemble_per_lane_and_reject_oversized() {
    use crate::handshake::admission_gate::{ContentVerdict, ContentVerdictEvent};

    let rsa = rsa();
    let rsa_provider = RsaBindingProvider::new(1).unwrap();
    let server_addr = source(29402);

    let paired = (0..8).find_map(|_| {
        let mut server_peers = PeerKeyProvider::new(16, HashMode::Ephemeral).unwrap();
        let mut client_peers = PeerKeyProvider::new(16, HashMode::Ephemeral).unwrap();
        let mut manager = WindowsInputManager::new(
            HandshakeOwner::new(16, 16).unwrap(),
            OuterAssociations::new(256, 16).unwrap(),
            control(0),
            values(),
            Arc::new(OwnedControlEvent::new(false, false).unwrap()),
        );
        let mut sink = TestReply::default();
        let mut services = TestServices::default();
        let peer_addr = source(1);
        let mut client = owner();
        let mut wire = [0u8; 512];
        let mut size = wire.len() as u64;
        let client_sid = client
            .start_state_one(
                NewStateOne {
                    source: server_addr,
                    pending: PendingSelector(0),
                    metadata: metadata(1),
                },
                &mut WindowsStateOneBackend::new(&rsa_provider, &mut client_peers),
                &[],
                &mut wire,
                &mut size,
                &mut None,
            )
            .unwrap()
            .session
            .unwrap();

        let mut server_crypto =
            WindowsHandshakeCrypto::new(&rsa, &rsa_provider, &mut server_peers);
        let mut out = [0u8; 512];
        let mut count = out.len() as u64;
        let _ = manager
            .process(
                HandshakeInputRequest {
                    source: peer_addr,
                    admission: PendingAdmission::Enabled {
                        pending: PendingSelector(1),
                        metadata: metadata(1),
                    },
                },
                &mut server_crypto,
                &wire[..size as usize],
                &mut out,
                &mut count,
                ManagerConsumers {
                    reply: &mut sink,
                    processed: &mut services,
                },
            )
            .unwrap();
        let (_, reply0) = sink.calls.pop().unwrap();
        size = wire.len() as u64;
        client
            .process_state_one(
                client_sid,
                &mut WindowsStateOneBackend::new(&rsa_provider, &mut client_peers),
                &reply0,
                &mut wire,
                &mut size,
                &mut None,
            )
            .unwrap();
        if local_fallback_payload(&wire[..size as usize]).is_some() {
            return None;
        }
        count = out.len() as u64;
        let _ = manager
            .process(
                HandshakeInputRequest {
                    source: peer_addr,
                    admission: PendingAdmission::Disabled,
                },
                &mut server_crypto,
                &wire[..size as usize],
                &mut out,
                &mut count,
                ManagerConsumers {
                    reply: &mut sink,
                    processed: &mut services,
                },
            )
            .unwrap();
        let (_, reply1) = sink.calls.pop().unwrap();
        if local_fallback_payload(&reply1).is_some() {
            return None;
        }
        client
            .process_state_three(client_sid, &reply1, &mut [], &mut 0, &mut None)
            .unwrap();

        let frame = sealed_client_frame(
            &mut client,
            client_sid,
            0x40,
            0x0001,
            1,
            1,
            0,
            &[0u8; 12],
        )?;
        count = out.len() as u64;
        let _ = manager.process(
            HandshakeInputRequest {
                source: peer_addr,
                admission: PendingAdmission::Disabled,
            },
            &mut server_crypto,
            &frame,
            &mut out,
            &mut count,
            ManagerConsumers {
                reply: &mut sink,
                processed: &mut services,
            },
        );
        let (_, server_sid) = manager.owner.established_for_source(peer_addr)?;
        if manager.owner.record(server_sid)?.state != 6 {
            return None;
        }
        Some((manager, client, client_sid, server_sid, peer_addr, server_peers))
    });
    let (mut manager, mut client, client_sid, server_sid, peer_addr, mut server_peers) =
        paired.expect("paired CNG handshake must succeed");
    let mut crypto = WindowsHandshakeCrypto::new(&rsa, &rsa_provider, &mut server_peers);
    let mut sink = TestReply::default();
    let steam_id = 76561198000000201_u64;
    let _ = manager.prepare_pending_player(server_sid, 3, 1_000_000).unwrap();
    assert!(manager.process_auth_queue_at(&mut sink, 1_000_010).unwrap().is_some());
    assert!(
        manager
            .send_pending_player_login_for_session(
                &mut sink,
                server_sid,
                0x0140_0001_0000_0099,
                true,
                1_000_020,
            )
            .unwrap()
            .is_some()
    );
    let req = manager.open_auth_request(server_sid, steam_id).unwrap();
    assert_eq!(
        manager.apply_steam_validation(steam_id, 0),
        Ok(AdmissionProgress::AwaitingContent)
    );
    assert_eq!(
        manager.apply_content_verdict(ContentVerdictEvent {
            session: server_sid,
            local_key: req.local_key,
            expected_steam_id: steam_id,
            request_id: req.request_id,
            verdict: ContentVerdict::Approved,
        }),
        Ok(AdmissionProgress::ReadyForAdmission(req))
    );
    assert_eq!(manager.try_complete_admission(server_sid), Ok(req));

    struct NoPolicy;
    impl super::super::miss_admission::MissAdmissionPolicy for NoPolicy {
        fn reserve(
            &mut self,
            _: SocketAddr,
            _: &[u8],
        ) -> Result<super::super::miss_admission::MissDecision, super::super::miss_admission::MissPolicyError>
        {
            Ok(super::super::miss_admission::MissDecision::Disabled)
        }
        fn commit(
            &mut self,
            _: &super::super::miss_admission::MissReservation,
            _: super::super::miss_admission::RetainedAdmission,
        ) -> Result<(), super::super::miss_admission::MissPolicyError> {
            Ok(())
        }
        fn release(
            &mut self,
            _: &super::super::miss_admission::MissReservation,
        ) -> Result<(), super::super::miss_admission::MissPolicyError> {
            Ok(())
        }
    }

    let mut compat = CompatServices;
    let mut policy = NoPolicy;
    let mut out = [0u8; 4096];

    // 1. Two-fragment normal reliable split (>1348B total) via process_with_policy_at
    let mut full_normal = vec![0x09_u8, 0xCA, 0x0A];
    full_normal.resize(1600, 0x5A);
    let (part1, part2) = full_normal.split_at(1348);

    let wire1 = (0..16)
        .find_map(|_| {
            sealed_client_frame(
                &mut client,
                client_sid,
                0x40,
                FLAG_RELIABLE | FLAG_PART | FLAG_APP_PAYLOAD,
                2,
                1,
                1,
                part1,
            )
        })
        .unwrap();
    let mut count = out.len() as u64;
    let res1 = manager
        .process_with_policy_at(
            peer_addr,
            &mut policy,
            &mut crypto,
            &wire1,
            &mut out,
            &mut count,
            ManagerConsumers {
                reply: &mut sink,
                processed: &mut compat,
            },
            3_000_000,
        )
        .unwrap();
    assert!(matches!(
        res1.disposition,
        OutputDisposition::MatchedControl {
            disposition: MatchedControlDisposition::ChannelStateUpdated,
            ..
        }
    ));

    let wire2 = (0..16)
        .find_map(|_| {
            sealed_client_frame(
                &mut client,
                client_sid,
                0x40,
                FLAG_RELIABLE | FLAG_PART | FLAG_CLOSING | FLAG_APP_PAYLOAD,
                3,
                1,
                1,
                part2,
            )
        })
        .unwrap();
    count = out.len() as u64;
    let res2 = manager
        .process_with_policy_at(
            peer_addr,
            &mut policy,
            &mut crypto,
            &wire2,
            &mut out,
            &mut count,
            ManagerConsumers {
                reply: &mut sink,
                processed: &mut compat,
            },
            3_010_000,
        )
        .unwrap();
    match res2.disposition {
        OutputDisposition::GameMessage {
            session, payload, ..
        } => {
            assert_eq!(session, server_sid);
            assert_eq!(payload, full_normal);
        }
        other => panic!("expected reassembled normal GameMessage, got {other:?}"),
    }

    // 2. Three-fragment normal split interleaved with 2-fragment urgent split via borrowed path
    let mut three_part = vec![0x09_u8];
    three_part.extend((0..2999u16).map(|i| (i & 0xFF) as u8));
    let mut urgent_msg = vec![0x65_u8];
    urgent_msg.extend((0..1999u16).map(|i| ((i * 3) & 0xFF) as u8));

    let norm_slices = [
        (&three_part[..1100], FLAG_RELIABLE | FLAG_PART | FLAG_APP_PAYLOAD),
        (&three_part[1100..2200], FLAG_RELIABLE | FLAG_PART | FLAG_APP_PAYLOAD),
        (
            &three_part[2200..],
            FLAG_RELIABLE | FLAG_PART | FLAG_CLOSING | FLAG_APP_PAYLOAD,
        ),
    ];
    let urg_slices = [
        (
            &urgent_msg[..1000],
            FLAG_RELIABLE | FLAG_URGENT | FLAG_PART | FLAG_APP_PAYLOAD,
        ),
        (
            &urgent_msg[1000..],
            FLAG_RELIABLE | FLAG_URGENT | FLAG_PART | FLAG_CLOSING | FLAG_APP_PAYLOAD,
        ),
    ];

    let frames: &[(&[u8], u16, u32)] = &[
        (norm_slices[0].0, norm_slices[0].1, 4),
        (urg_slices[0].0, urg_slices[0].1, 5),
        (norm_slices[1].0, norm_slices[1].1, 6),
        (urg_slices[1].0, urg_slices[1].1, 7),
        (norm_slices[2].0, norm_slices[2].1, 8),
    ];

    let mut reassembled_outputs = Vec::new();
    for &(slice, flags, seq) in frames {
        let wire = (0..16)
            .find_map(|_| {
                sealed_client_frame(&mut client, client_sid, 0x40, flags, seq, 1, 1, slice)
            })
            .unwrap();
        count = out.len() as u64;
        let res = manager
            .process_with_policy_borrowed_at(
                peer_addr,
                &mut policy,
                &mut crypto,
                &wire,
                &mut out,
                &mut count,
                ManagerConsumers {
                    reply: &mut sink,
                    processed: &mut compat,
                },
                3_020_000 + u64::from(seq) * 1000,
            )
            .unwrap();
        if let OutputDispositionRef::GameMessage {
            session, payload, ..
        } = res.disposition
        {
            assert_eq!(session, server_sid);
            reassembled_outputs.push(payload.into_owned());
        }
    }
    assert_eq!(reassembled_outputs.len(), 2);
    assert_eq!(reassembled_outputs[0], urgent_msg);
    assert_eq!(reassembled_outputs[1], three_part);

    // 3. Oversized split (> MAX_SPLIT_GAME_MESSAGE_LEN) rejects cleanly and clears buffer
    let full_chunk = [0xAB_u8; 1348];
    let num_chunks = (MAX_SPLIT_GAME_MESSAGE_LEN / full_chunk.len()) + 1;
    let mut seq = 9u32;
    for i in 0..num_chunks {
        let wire = (0..16)
            .find_map(|_| {
                sealed_client_frame(
                    &mut client,
                    client_sid,
                    0x40,
                    FLAG_RELIABLE | FLAG_PART | FLAG_APP_PAYLOAD,
                    seq,
                    1,
                    1,
                    &full_chunk,
                )
            })
            .unwrap();
        seq += 1;
        count = out.len() as u64;
        let res = manager.process_with_policy_at(
            peer_addr,
            &mut policy,
            &mut crypto,
            &wire,
            &mut out,
            &mut count,
            ManagerConsumers {
                reply: &mut sink,
                processed: &mut compat,
            },
            3_100_000 + u64::from(seq) * 1000,
        );
        if i + 1 < num_chunks {
            assert!(res.is_ok());
        } else {
            let err = res.expect_err("oversized split should fail");
            assert_eq!(
                err.cause,
                ManagerCause::JoinRequest(JoinRequestError::InvalidPayload)
            );
        }
    }
    // Subsequent valid single-packet game message still works after oversized clear
    let recovery = [0x09_u8, 0x01, 0x02, 0x03];
    let wire_rec = (0..16)
        .find_map(|_| {
            sealed_client_frame(
                &mut client,
                client_sid,
                0x40,
                FLAG_RELIABLE | FLAG_APP_PAYLOAD,
                seq,
                1,
                1,
                &recovery,
            )
        })
        .unwrap();
    count = out.len() as u64;
    let res_rec = manager
        .process_with_policy_borrowed_at(
            peer_addr,
            &mut policy,
            &mut crypto,
            &wire_rec,
            &mut out,
            &mut count,
            ManagerConsumers {
                reply: &mut sink,
                processed: &mut compat,
            },
            3_200_000,
        )
        .unwrap();
    assert!(matches!(
        res_rec.disposition,
        OutputDispositionRef::GameMessage {
            session,
            payload,
            ..
        } if session == server_sid && payload.as_ref() == recovery
    ));
}

#[test]
fn matched_channel_retires_old_reliable_records_beyond_ack_history_window() {
    assert!(MAX_TRACKED_RELIABLE >= 256);
    let mut ch = MatchedJoinChannel::new(1_000_000);
    for seq in 1..=80u32 {
        ch.track_reliable_outbound(seq, FLAG_RELIABLE, &[0x34, seq as u8], 1_000_000 + u64::from(seq));
    }
    assert_eq!(ch.unacked_count, 80);

    // Peer cumulative ACK jumps >= 64 packets past all tracked records (k >= width == 64).
    ch.process_inbound_acks(
        MatchedControlHeader {
            flags: FLAG_RELIABLE,
            sequence: 10,
            acknowledgment: 80 + 64,
            history: 1,
            sideband: None,
            payload_length: 24,
        },
        None,
        1_200_000,
    );
    assert_eq!(
        ch.unacked_count, 0,
        "all reliable records older than the 64-bit ACK history window must be retired"
    );
    assert!(ch.iter_unacked().next().is_none());

    // Subsequent reliable packets are still tracked without table exhaustion.
    ch.track_reliable_outbound(145, FLAG_RELIABLE, &[0x1E, 0x06], 1_250_000);
    assert_eq!(ch.unacked_count, 1);
    assert!(ch.iter_unacked().any(|rec| rec.sequence == 145));
}

#[test]
fn sideband_32bit_ack_does_not_retire_packets_in_32_to_63_range() {
    let mut ch = MatchedJoinChannel::new(1_000_000);
    ch.track_reliable_outbound(1, FLAG_RELIABLE, &[0x1E, 0x01], 1_000_000);
    ch.track_reliable_outbound(40, FLAG_RELIABLE, &[0x1E, 0x02], 1_000_010);
    assert_eq!(ch.unacked_count, 2);

    // 32-bit sideband header (width == 32): seq 1 has k = 40 (32 <= k < 64) and must NOT retire.
    ch.process_inbound_acks(
        MatchedControlHeader {
            flags: FLAG_RTT_ECHO_ACK,
            sequence: 10,
            acknowledgment: 41,
            history: 0b10,
            sideband: Some(0),
            payload_length: 0,
        },
        None,
        1_100_000,
    );
    assert_eq!(ch.unacked_count, 1);
    assert!(ch.iter_unacked().any(|rec| rec.sequence == 1));
}

#[test]
fn nack_observed_triggers_fast_retransmit_and_is_not_falsely_retired() {
    let mut ch = MatchedJoinChannel::new(1_000_000);
    ch.track_reliable_outbound(10, FLAG_RELIABLE, &[0x1E, 0x0A], 1_000_000);
    // Acknowledge seq 14 without setting bit k=4 for seq 10 (k >= 3 -> fast retransmit!).
    ch.process_inbound_acks(
        MatchedControlHeader {
            flags: FLAG_RELIABLE,
            sequence: 11,
            acknowledgment: 14,
            history: 1,
            sideband: None,
            payload_length: 0,
        },
        None,
        1_020_000,
    );
    let rec = ch
        .iter_unacked()
        .find(|r| r.sequence == 10)
        .expect("nacked packet must stay tracked");
    assert!(rec.nack_observed);
    assert!(rec.fast_retransmit_due);

    // Even when seq moves >= 64 past nacked seq 10, it must NOT be retired as falsely ACKed.
    ch.process_inbound_acks(
        MatchedControlHeader {
            flags: FLAG_RELIABLE,
            sequence: 12,
            acknowledgment: 100,
            history: 1,
            sideband: None,
            payload_length: 0,
        },
        None,
        1_050_000,
    );
    assert_eq!(ch.unacked_count, 1);
}

#[test]
fn reliable_retransmit_tracks_overflow_and_max_retries() {
    let mut ch = MatchedJoinChannel::new(1_000_000);
    for seq in 1..=(MAX_TRACKED_RELIABLE as u32 + 5) {
        ch.track_reliable_outbound(seq, FLAG_RELIABLE, &[0x34, 0x01], 1_000_000);
    }
    assert_eq!(ch.unacked_count as usize, MAX_TRACKED_RELIABLE);
    assert_eq!(ch.reliable_overflow_drops, 5);

    // Verify retry exhaustion retires a stuck packet cleanly.
    let rsa = rsa();
    let rsa_provider = RsaBindingProvider::new(1).unwrap();
    let peer = source(1);
    let server_addr = source(29403);
    let paired = (0..8).find_map(|_| {
        let mut server_peers = PeerKeyProvider::new(1, HashMode::Ephemeral).unwrap();
        let mut client_peers = PeerKeyProvider::new(1, HashMode::Ephemeral).unwrap();
        let mut server_crypto = WindowsHandshakeCrypto::new(&rsa, &rsa_provider, &mut server_peers);
        let mut client = owner();
        let mut wire = [0u8; 512];
        let mut size = wire.len() as u64;
        let client_id = client
            .start_state_one(
                NewStateOne {
                    source: server_addr,
                    pending: PendingSelector(0),
                    metadata: metadata(1),
                },
                &mut WindowsStateOneBackend::new(&rsa_provider, &mut client_peers),
                &[],
                &mut wire,
                &mut size,
                &mut None,
            )
            .unwrap()
            .session
            .unwrap();
        let mut manager = WindowsInputManager::new(
            owner(),
            OuterAssociations::new(256, 1).unwrap(),
            control(0),
            values(),
            Arc::new(OwnedControlEvent::new(false, false).unwrap()),
        );
        let mut sink = TestReply::default();
        let mut services = TestServices::default();
        let mut out = [0u8; 512];
        let mut count = out.len() as u64;
        let _ = manager
            .process(
                request(1, true),
                &mut server_crypto,
                &wire[..size as usize],
                &mut out,
                &mut count,
                ManagerConsumers {
                    reply: &mut sink,
                    processed: &mut services,
                },
            )
            .unwrap();
        let (_, reply0) = sink.calls.pop().unwrap();
        size = wire.len() as u64;
        client
            .process_state_one(
                client_id,
                &mut WindowsStateOneBackend::new(&rsa_provider, &mut client_peers),
                &reply0,
                &mut wire,
                &mut size,
                &mut None,
            )
            .unwrap();
        if local_fallback_payload(&wire[..size as usize]).is_some() {
            return None;
        }
        count = out.len() as u64;
        let _ = manager
            .process(
                request(1, false),
                &mut server_crypto,
                &wire[..size as usize],
                &mut out,
                &mut count,
                ManagerConsumers {
                    reply: &mut sink,
                    processed: &mut services,
                },
            )
            .unwrap();
        let (_, reply1) = sink.calls.pop().unwrap();
        if local_fallback_payload(&reply1).is_some() {
            return None;
        }
        client
            .process_state_three(client_id, &reply1, &mut [], &mut 0, &mut None)
            .unwrap();
        let frame = sealed_client_frame(&mut client, client_id, 0x40, 0x0001, 1, 1, 0, &[0u8; 12])?;
        count = out.len() as u64;
        let _ = manager.process(
            request(1, false),
            &mut server_crypto,
            &frame,
            &mut out,
            &mut count,
            ManagerConsumers {
                reply: &mut sink,
                processed: &mut services,
            },
        );
        let (_, server_sid) = manager.owner.established_for_source(peer)?;
        if manager.owner.record(server_sid)?.state != 6 {
            return None;
        }
        drop(server_crypto);
        Some((manager, server_sid))
    });
    let (mut manager, server_sid) = paired.expect("paired CNG keys must establish");
    let _ = manager.prepare_pending_player(server_sid, 9, 1_000_000).unwrap();
    let mut sink = TestReply::default();
    {
        let player = manager
            .owner
            .sessions
            .get_mut(server_sid)
            .and_then(|e| e.pending_player.as_mut())
            .unwrap();
        player.channel.clear_all_unacked();
        player
            .channel
            .track_reliable_outbound(7, FLAG_RELIABLE, &[0x1E, 0x07], 1_000_000);
    }
    let mut now = 1_000_000u64;
    for _ in 0..(MAX_RELIABLE_RETRIES as usize + 2) {
        now += MAX_RTO_US + 1;
        let _ = manager.process_channel_timers_at(&mut sink, now);
    }
    assert_eq!(manager.reliable_drop_counters(server_sid), Some((0, 1)));
}

#[test]
fn p1_wave1_player_login_server_meta_populates_login_and_hostname() {
    use super::super::post_ccca_wire::{PlayerLoginMessage, ServerHostnameMessage};
    let rsa = rsa();
    let rsa_provider = RsaBindingProvider::new(1).unwrap();
    let peer = source(1);
    let server_addr = source(29404);
    let paired = (0..8).find_map(|_| {
        let mut server_peers = PeerKeyProvider::new(1, HashMode::Ephemeral).unwrap();
        let mut client_peers = PeerKeyProvider::new(1, HashMode::Ephemeral).unwrap();
        let mut server_crypto = WindowsHandshakeCrypto::new(&rsa, &rsa_provider, &mut server_peers);
        let mut client = owner();
        let mut wire = [0u8; 512];
        let mut size = wire.len() as u64;
        let client_id = client
            .start_state_one(
                NewStateOne {
                    source: server_addr,
                    pending: PendingSelector(0),
                    metadata: metadata(1),
                },
                &mut WindowsStateOneBackend::new(&rsa_provider, &mut client_peers),
                &[],
                &mut wire,
                &mut size,
                &mut None,
            )
            .unwrap()
            .session
            .unwrap();
        let mut manager = WindowsInputManager::new(
            owner(),
            OuterAssociations::new(256, 1).unwrap(),
            control(0),
            values(),
            Arc::new(OwnedControlEvent::new(false, false).unwrap()),
        );
        let mut sink = TestReply::default();
        let mut services = TestServices::default();
        let mut out = [0u8; 512];
        let mut count = out.len() as u64;
        let _ = manager
            .process(
                request(1, true),
                &mut server_crypto,
                &wire[..size as usize],
                &mut out,
                &mut count,
                ManagerConsumers {
                    reply: &mut sink,
                    processed: &mut services,
                },
            )
            .unwrap();
        let (_, reply0) = sink.calls.pop().unwrap();
        size = wire.len() as u64;
        client
            .process_state_one(
                client_id,
                &mut WindowsStateOneBackend::new(&rsa_provider, &mut client_peers),
                &reply0,
                &mut wire,
                &mut size,
                &mut None,
            )
            .unwrap();
        if local_fallback_payload(&wire[..size as usize]).is_some() {
            return None;
        }
        count = out.len() as u64;
        let _ = manager
            .process(
                request(1, false),
                &mut server_crypto,
                &wire[..size as usize],
                &mut out,
                &mut count,
                ManagerConsumers {
                    reply: &mut sink,
                    processed: &mut services,
                },
            )
            .unwrap();
        let (_, reply1) = sink.calls.pop().unwrap();
        if local_fallback_payload(&reply1).is_some() {
            return None;
        }
        client
            .process_state_three(client_id, &reply1, &mut [], &mut 0, &mut None)
            .unwrap();
        let frame = sealed_client_frame(&mut client, client_id, 0x40, 0x0001, 1, 1, 0, &[0u8; 12])?;
        count = out.len() as u64;
        let _ = manager.process(
            request(1, false),
            &mut server_crypto,
            &frame,
            &mut out,
            &mut count,
            ManagerConsumers {
                reply: &mut sink,
                processed: &mut services,
            },
        );
        let (_, server_sid) = manager.owner.established_for_source(peer)?;
        if manager.owner.record(server_sid)?.state != 6 {
            return None;
        }
        drop(server_crypto);
        Some((manager, server_sid))
    });
    let (mut manager, server_sid) = paired.expect("paired CNG keys must establish");

    manager.set_player_login_meta(PlayerLoginServerMeta {
        hostname: "ChernarusLive".to_owned(),
        shard_id: "PrivateShard01".to_owned(),
        von_disabled: false,
        von_codec_quality: 24,
        battl_eye: true,
        sig_ver_required: 2,
        populate_player_name: true,
    });
    assert_eq!(manager.player_login_meta().hostname, "ChernarusLive");
    assert_eq!(manager.player_login_meta().shard_id, "PrivateShard01");
    assert!(!manager.player_login_meta().von_disabled);
    assert_eq!(manager.player_login_meta().von_codec_quality, 24);
    assert!(manager.player_login_meta().battl_eye);
    assert_eq!(manager.player_login_meta().sig_ver_required, 2);

    let mut sink = TestReply::default();
    let _ = manager.prepare_pending_player(server_sid, 9, 1_000_000).unwrap();
    assert!(manager.process_auth_queue_at(&mut sink, 1_000_010).unwrap().is_some());
    let calls_before = sink.calls.len();
    let configured_len = manager
        .send_pending_player_login_for_session(
            &mut sink,
            server_sid,
            0x0140_0001_0000_0077,
            true,
            1_000_020,
        )
        .unwrap()
        .expect("must send PlayerState + PlayerLogin + ServerHostname");
    assert_eq!(sink.calls.len() - calls_before, 3);

    let mut login_empty = Vec::new();
    PlayerLoginMessage {
        player: 9,
        name: "",
        shard_id: "",
        server: false,
        von_disabled: true,
        von_codec_quality: 10,
        battl_eye: false,
        steam_server_id: 0x0140_0001_0000_0077,
        steam_secure: true,
        sig_ver_required: 0,
        create_time: 0,
    }
    .encode_into(&mut login_empty)
    .unwrap();
    let mut host_empty = Vec::new();
    ServerHostnameMessage {
        hostname: "",
        flags: 0,
    }
    .encode_into(&mut host_empty)
    .unwrap();

    let mut login_full = Vec::new();
    PlayerLoginMessage {
        player: 9,
        name: "Survivor_9",
        shard_id: "PrivateShard01",
        server: false,
        von_disabled: false,
        von_codec_quality: 24,
        battl_eye: true,
        steam_server_id: 0x0140_0001_0000_0077,
        steam_secure: true,
        sig_ver_required: 2,
        create_time: 0,
    }
    .encode_into(&mut login_full)
    .unwrap();
    let mut host_full = Vec::new();
    ServerHostnameMessage {
        hostname: "ChernarusLive",
        flags: 0,
    }
    .encode_into(&mut host_full)
    .unwrap();
    assert!(configured_len > login_empty.len() + host_empty.len());
    assert_eq!(
        (login_full.len() + host_full.len()) - (login_empty.len() + host_empty.len()),
        "Survivor_9".len() + "PrivateShard01".len() + "ChernarusLive".len()
    );
}

#[test]
fn p3_out_of_order_flag_part_reassembly_queue_pos_and_join_retry() {
    use std::num::NonZeroU32;

    let mut peers = PeerKeyProvider::new(2, HashMode::Ephemeral).unwrap();
    let mut handshake = HandshakeOwner::new(2, 2).unwrap();
    let sid1 = bind_challenge_peer(&mut handshake, &mut peers, source(1), 6);
    let mut key2 = None;
    assert_eq!(peers.generate(&mut key2), 0);
    let sid2 = handshake
        .admit(
            source(2),
            PendingSelector(14),
            HandshakeRecord {
                state: 6,
                key: key2,
                metadata: metadata(15),
                reset_words: [7, 8],
            },
        )
        .ok()
        .unwrap();
    handshake
        .bindings
        .associate(
            Selection {
                id: sid2,
                peer: HandshakePeer::from(source(2)),
                pending: PendingSelector(14),
            },
            EstablishedAssociation(15),
        )
        .unwrap();
    let mut manager = WindowsInputManager::new(
        handshake,
        OuterAssociations::new(0, 0).unwrap(),
        control(0),
        values(),
        OwnedControlEvent::new(false, false).unwrap(),
    );

    // 1. Prepare two PendingPlayers: sid1 becomes active via queue, sid2 stays waiting at pos 1
    let _ = manager.prepare_pending_player(sid1, 10, 1_000_000).unwrap();
    let _ = manager.prepare_pending_player(sid2, 11, 1_000_000).unwrap();
    assert_eq!(manager.login_queue_position_for(sid1), Some(1));
    assert_eq!(manager.login_queue_position_for(sid2), Some(2));
    let mut sink = TestReply::default();
    assert!(manager.process_auth_queue_at(&mut sink, 1_000_010).unwrap().is_some());
    assert_eq!(manager.login_queue_position_for(sid1), Some(0));
    assert_eq!(manager.login_queue_position_for(sid2), Some(1));

    // 2. Idempotent join challenge retry when pending_player already exists
    let ch = NonZeroU32::new(0x1122_3344).unwrap();
    let now = Instant::now();
    manager.owner.sessions.get_mut(sid1).unwrap().join_challenge =
        Some((ch, now + Duration::from_secs(8)));
    let mut join_frame = [0u8; 24 + 0x105];
    join_frame[2..4].copy_from_slice(&0x4801_u16.to_le_bytes());
    join_frame[24..28].copy_from_slice(&0xccca_5e62_u32.to_le_bytes());
    join_frame[28..32].copy_from_slice(b"DayZ");
    join_frame[24 + 0xe5..24 + 0xe9].copy_from_slice(&130_i32.to_le_bytes());
    join_frame[24 + 0xe9..24 + 0xed].copy_from_slice(&130_i32.to_le_bytes());
    join_frame[24 + 0xf5..24 + 0xf9].copy_from_slice(&164_446_u32.to_le_bytes());
    join_frame[24 + 0xfb..24 + 0xff].copy_from_slice(&20_u32.to_le_bytes());
    join_frame[24 + 0x101..].copy_from_slice(&ch.get().to_le_bytes());

    let selected1 = manager.owner.established_for_source(source(1));
    let ctx1 = ServiceContext {
        input: InputOutcome {
            receive: OwnedReceiveOutcome {
                selected: selected1,
                local: LocalReceiveOutcome {
                    status: 0,
                    path: LocalReceivePath::KnownTransformed,
                },
                transform_status: Some(0),
            },
            continuation: InputContinuation::Processed { alternate: false },
        },
        handler: None,
        outer_metadata: None,
    };
    let compat_rules = JoinCompatibility {
        required_build: 164_446,
        minimum_word_e5: 130,
        maximum_word_e9: 130,
    };
    assert_eq!(
        manager.check_join_request(source(1), &join_frame, ctx1, compat_rules, now),
        Ok(Some((sid1, 20)))
    );
    // Retransmit with pending_player already populated succeeds idempotently.
    assert_eq!(
        manager.check_join_request(source(1), &join_frame, ctx1, compat_rules, now),
        Ok(Some((sid1, 20)))
    );

    // 3. Out-of-order FLAG_PART fragment reassembly (seq 2, then seq 4|CLOSING, then seq 3)
    let mut full_payload = vec![0x09_u8, 0xAA, 0xBB];
    full_payload.resize(2400, 0x3C);
    let (p1, rest) = full_payload.split_at(800);
    let (p2, p3) = rest.split_at(800);
    let ooo_parts: &[(&[u8], u16, u32, bool)] = &[
        (p1, FLAG_RELIABLE | FLAG_PART | FLAG_APP_PAYLOAD, 2, false),
        (
            p3,
            FLAG_RELIABLE | FLAG_PART | FLAG_CLOSING | FLAG_APP_PAYLOAD,
            4,
            false,
        ),
        (p2, FLAG_RELIABLE | FLAG_PART | FLAG_APP_PAYLOAD, 3, true),
    ];
    for &(slice, flags, seq, expect_complete) in ooo_parts {
        manager
            .owner
            .sessions
            .get_mut(sid1)
            .unwrap()
            .pending_player
            .as_mut()
            .unwrap()
            .channel
            .record_rx(seq, flags, 3_000_000 + u64::from(seq) * 100);
        let mut pkt = PacketBuffer::try_new(slice.len(), 24 + slice.len()).unwrap();
        pkt.set_outbound_payload(slice).unwrap();
        pkt.apply_outbound_flags(u16::MAX, flags);
        pkt.set_outbound_channel_state(seq, 1, 0);
        let msg = manager
            .extract_pending_game_message(source(1), pkt.bytes(), ctx1, 3_000_000 + u64::from(seq) * 100)
            .unwrap()
            .unwrap();
        match msg {
            PendingGameMessage::BufferedFragment { .. } => {
                assert!(!expect_complete, "unexpected buffered at seq {seq}");
            }
            PendingGameMessage::Reassembled { session, payload, .. } => {
                assert!(expect_complete, "premature reassembly at seq {seq}");
                assert_eq!(session, sid1);
                assert_eq!(payload, full_payload);
            }
            _ => panic!("unexpected PendingGameMessage variant at seq {seq}"),
        }
    }
}

#[test]
fn reliable_bitset_pool_reuses_buffers_zero_alloc_and_telemetry_tracks_lifecycle() {
    let mut ch = MatchedJoinChannel::new(1_000_000);
    let payload = [0xABu8; 512];

    // Warm up slots 1..=32.
    for seq in 1..=32u32 {
        assert!(!ch.track_reliable_outbound(
            seq,
            FLAG_RELIABLE,
            &payload,
            1_000_000 + u64::from(seq) * 10
        ));
    }
    assert_eq!(ch.unacked_count, 32);
    assert!(!ch.has_due_retransmit_readonly(1_000_000 + INITIAL_RTO_US / 2));
    assert!(ch.has_due_retransmit_readonly(1_000_010 + INITIAL_RTO_US));

    let ptrs_before: Vec<(*const u8, usize)> = (1..=32usize)
        .map(|slot| {
            let v = &ch.unacked_reliable[slot].payload;
            assert!(v.capacity() <= MAX_RELIABLE_PAYLOAD_LEN);
            (v.as_ptr(), v.capacity())
        })
        .collect();

    // Retire 1..=32 via cumulative 64-bit ACK.
    let acked = ch.process_inbound_acks(
        MatchedControlHeader {
            flags: FLAG_RELIABLE,
            sequence: 1,
            acknowledgment: 32,
            history: u64::MAX,
            sideband: None,
            payload_length: 0,
        },
        None,
        1_050_000,
    );
    assert_eq!(acked, 32);
    assert_eq!(ch.unacked_count, 0);
    assert_eq!(ch.reliable_packets_acked, 32);
    assert_eq!(ch.earliest_due_us, u64::MAX);

    // Next wave at seq = 257..=288 maps to the exact same slots (seq & 255 = 1..=32)
    // and must reuse the retained Vec buffers with zero reallocation!
    for wave in 1..=4u32 {
        let base = wave * 256;
        for off in 1..=32u32 {
            let seq = base + off;
            assert!(!ch.track_reliable_outbound(
                seq,
                FLAG_RELIABLE,
                &payload,
                2_000_000 + u64::from(seq)
            ));
        }
        for off in 1..=32usize {
            let v = &ch.unacked_reliable[off].payload;
            assert_eq!((v.as_ptr(), v.capacity()), ptrs_before[off - 1]);
        }
        let acked = ch.process_inbound_acks(
            MatchedControlHeader {
                flags: FLAG_RELIABLE,
                sequence: wave + 1,
                acknowledgment: base + 32,
                history: u64::MAX,
                sideband: None,
                payload_length: 0,
            },
            None,
            2_050_000 + u64::from(wave),
        );
        assert_eq!(acked, 32);
        assert_eq!(ch.unacked_count, 0);
    }
    assert_eq!(ch.reliable_packets_acked, 160);

    // Verify TransportTelemetrySnapshot default (timing OFF) vs timing ON.
    let mut peers = PeerKeyProvider::new(1, HashMode::Reusable).unwrap();
    let mut handshake = owner();
    let sid = bind_challenge_peer(&mut handshake, &mut peers, source(1), 6);
    let mut manager = WindowsInputManager::new(
        handshake,
        OuterAssociations::new(256, 1).unwrap(),
        control(0),
        values(),
        Arc::new(OwnedControlEvent::new(false, false).unwrap()),
    );
    let _ = manager.prepare_pending_player(sid, 1, 1_000_000).unwrap();
    let mut sink = TestReply::default();

    assert!(!manager.transport_timing_enabled());
    let batch: [&[u8]; 2] = [&[0x11; 64], &[0x22; 128]];
    let _ = manager
        .send_reliable_game_messages_batch(&mut sink, sid, &batch, 1_100_000)
        .unwrap();
    let snap = manager.transport_telemetry();
    assert!(!snap.timing_enabled);
    assert_eq!(snap.transport_encrypt_ns, 0);
    assert_eq!(snap.transport_udp_send_ns, 0);
    assert_eq!(snap.transport_encrypt_count, 2);
    assert_eq!(snap.transport_udp_send_count, 2);
    assert_eq!(snap.reliable_unacked_inflight, 2);

    manager.set_transport_timing_enabled(true);
    let _ = manager
        .send_unreliable_game_messages_batch(&mut sink, sid, &batch)
        .unwrap();
    let snap2 = manager.transport_telemetry();
    assert!(snap2.timing_enabled);
    assert_eq!(snap2.transport_encrypt_count, 4);
    assert_eq!(snap2.transport_udp_send_count, 4);
    assert!(snap2.transport_encrypt_ns > 0);
    assert_eq!(snap2.reliable_unacked_inflight, 2);
}

#[test]
fn ccca_password_match_and_wrong_password_rejected() {
    use std::num::NonZeroU32;

    let compatibility = JoinCompatibility {
        minimum_word_e5: 130,
        maximum_word_e9: 130,
        required_build: 164_446,
    };
    let destination = source(1);
    let mut peers = PeerKeyProvider::new(1, HashMode::Ephemeral).unwrap();
    let mut handshake = owner();
    let id = bind_challenge_peer(&mut handshake, &mut peers, destination, 6);
    let mut manager = WindowsInputManager::new(
        handshake,
        OuterAssociations::new(0, 0).unwrap(),
        control(0),
        values(),
        (),
    );
    manager.set_server_password("s3cr3t");

    let selected = manager.owner.established_for_source(destination);
    let context = ServiceContext {
        input: InputOutcome {
            receive: OwnedReceiveOutcome {
                selected,
                local: LocalReceiveOutcome {
                    status: 0,
                    path: LocalReceivePath::KnownTransformed,
                },
                transform_status: Some(0),
            },
            continuation: InputContinuation::Processed { alternate: false },
        },
        handler: None,
        outer_metadata: None,
    };
    let now = Instant::now();
    let challenge = NonZeroU32::new(77).unwrap();
    let expires = now + Duration::from_secs(8);
    let mut frame = [0u8; 24 + 0x105];
    frame[2] = 1;
    frame[24..28].copy_from_slice(&0xccca_5e62_u32.to_le_bytes());
    frame[28..32].copy_from_slice(b"DayZ");
    frame[24 + 0xe5..24 + 0xe9].copy_from_slice(&130_i32.to_le_bytes());
    frame[24 + 0xe9..24 + 0xed].copy_from_slice(&130_i32.to_le_bytes());
    frame[24 + 0xf5..24 + 0xf9].copy_from_slice(&164_446_u32.to_le_bytes());
    frame[24 + 0xfb..24 + 0xff].copy_from_slice(&20_u32.to_le_bytes());
    frame[24 + 0x101..].copy_from_slice(&challenge.get().to_le_bytes());

    // Wrong password at Ccca offset 0x6d..0x95 -> WrongPassword.
    manager.owner.sessions.get_mut(id).unwrap().join_challenge = Some((challenge, expires));
    frame[24 + 0x6d..24 + 0x6d + 5].copy_from_slice(b"wrong");
    assert_eq!(
        manager.check_join_request(destination, &frame, context, compatibility, now),
        Err(JoinRequestError::WrongPassword)
    );

    // Matching password at Ccca offset 0x6d..0x95 -> admitted.
    manager.owner.sessions.get_mut(id).unwrap().join_challenge = Some((challenge, expires));
    frame[24 + 0x6d..24 + 0x95].fill(0);
    frame[24 + 0x6d..24 + 0x6d + 6].copy_from_slice(b"s3cr3t");
    assert_eq!(
        manager.check_join_request(destination, &frame, context, compatibility, now),
        Ok(Some((id, 20)))
    );
}

