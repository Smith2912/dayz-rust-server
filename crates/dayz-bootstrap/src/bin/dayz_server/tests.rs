use super::{
    cli::{Mode, RunCliArgs, parse},
    current_base_build,
    journal::{
        EVENT_LIMIT, Event, MAX_REPORT, client_disconnect_event, diagnostic_record,
        manager_failure_event, matched_control_event, open_report, record, segmented_data_event,
        write_report,
    },
    mission,
    stage4::{
        FALLBACK_CHERNARUS_SPAWN_XML, Stage4Coordinator, apply_steam_validation_and_advance,
    },
    transport::{
        DIAGNOSTIC_NAME, DiagnosticServices, GAME_PORT, JOIN_COMPATIBILITY,
        LocalTransportAdmission, TRANSPORT_LEASE, TRANSPORT_PEERS, expire_diagnostic_transports,
        is_udp_conn_reset, submit_game_reply,
    },
};
use dayz_bootstrap::server_runtime_windows::ServerRuntime;
use dayz_config::spawn_points::PlayerSpawnPointsConfig;
use dayz_session::{
    handshake::{
        HandshakeOwner, InputError, PendingDispatchError, WindowsHandshakeCrypto,
        admission_gate::ContentVerdict,
        input_driver_windows::{DatagramIo, DatagramPoll},
        manager_windows::{
            ControlValues, JoinRequestError, ManagerCause, ManagerControl, ManagerError,
            ManagerPhase, MatchedControlDisposition, MatchedControlHeader, OutputDisposition,
            ProcessedServices, ReplySink, ServiceContext, ServiceKind, WindowsInputManager,
        },
        miss_admission::{
            MissAdmissionPolicy, MissDecision, RetireCommittedAdmission, RetainedAdmission,
        },
        server_input_windows::ServerInputRuntime,
    },
    outer_association::OuterAssociations,
};
use dayz_transport::{
    RawSendOutcome,
    control_event_windows::OwnedControlEvent,
    handshake_record::{PendingSelector, RecordMetadata},
    peer_keys_windows::PeerKeyProvider,
    receive_crypto_windows::HashMode,
    rsa_public_windows::RsaBindingProvider,
};
use dayz_world::TerrainHeightfield;
use std::{
    cell::RefCell,
    ffi::OsString,
    io,
    net::{Ipv4Addr, SocketAddr},
    path::{Path, PathBuf},
    rc::Rc,
    time::{Duration, Instant},
};

#[test]
fn diagnostic_transport_expiry_retires_only_the_committed_generation() {
    let peer = SocketAddr::new(Ipv4Addr::LOCALHOST.into(), 1234);
    let mut sessions = dayz_session::SessionRegistry::new(1).unwrap();
    let mut policy = LocalTransportAdmission::default();
    let start = Instant::now();
    let deadline = start + TRANSPORT_LEASE;
    let commit = |policy: &mut LocalTransportAdmission, session, now| {
        let MissDecision::Reserved(reservation) = policy.reserve(peer, &[0, 0]).unwrap() else {
            panic!("transport slot must be available");
        };
        let entry = RetainedAdmission {
            source: peer,
            session,
            pending: reservation.pending,
            metadata: reservation.metadata,
        };
        policy.commit_at(&reservation, entry, now).unwrap();
        entry
    };
    let past = sessions.admit(peer.into(), ()).unwrap();
    let old = commit(&mut policy, past, start);
    assert!(
        policy
            .expired_sessions(deadline - Duration::from_millis(1))
            .into_iter()
            .all(|session| session.is_none())
    );
    let mut due = policy.expired_sessions(deadline).into_iter().flatten();
    let expired = due.next().expect("one committed transport should expire");
    assert_eq!(expired, past);
    assert_eq!(due.next(), None);
    assert_eq!(sessions.remove(past), Some(()));
    assert!(policy.retire_committed(expired));
    assert!(!policy.retire_committed(expired));

    let current = sessions.admit(peer.into(), ()).unwrap();
    let replacement = commit(&mut policy, current, deadline);
    assert_eq!(old.pending, replacement.pending);
    let MissDecision::Reserved(outstanding) = policy.reserve(peer, &[0, 0]).unwrap() else {
        panic!("second transport slot must be available");
    };
    assert!(!policy.retire_committed(expired));
    assert_eq!(
        policy.retained[usize::from(replacement.pending.0)].map(|lease| lease.admission),
        Some(replacement)
    );
    assert!(
        policy
            .expired_sessions(deadline)
            .into_iter()
            .all(|session| session.is_none())
    );
    assert!(
        policy
            .expired_sessions(deadline + TRANSPORT_LEASE)
            .into_iter()
            .flatten()
            .eq([current])
    );
    assert!(policy.retire_committed(current));
    policy.release(&outstanding).unwrap();
}

#[test]
fn blocked_queue_retries_do_not_exhaust_diagnostic_events() {
    let journal = Rc::new(RefCell::new(Vec::new()));
    let source = SocketAddr::new(Ipv4Addr::LOCALHOST.into(), GAME_PORT);
    for _ in 0..EVENT_LIMIT {
        record(
            &journal,
            Event {
                stage: "game_reply_submission",
                length: 74,
                source: Some(source),
                sha256: None,
                classification: Some("would_block"),
                matched_header: None,
            },
        );
    }
    assert_eq!(journal.borrow().len(), 1);
    record(
        &journal,
        Event {
            stage: "game_reply_submission",
            length: 74,
            source: Some(source),
            sha256: None,
            classification: Some("local_positive"),
            matched_header: None,
        },
    );
    assert_eq!(journal.borrow().len(), 2);
}

#[test]
fn diagnostic_manager_failure_separates_service_from_last_envelope_phase() {
    let source = SocketAddr::new([127, 0, 0, 1].into(), 29402);
    let unavailable: ManagerError<(), (), &'static str> = ManagerError {
        phase: ManagerPhase::EnvelopeChecked,
        cause: ManagerCause::Service {
            kind: ServiceKind::Dispatch,
            error: "admission_and_game_services_unavailable",
        },
        handler: None,
        source,
    };
    let event = manager_failure_event(&unavailable);
    assert_eq!(event.stage, "processed_service_failed");
    assert_eq!(
        event.classification,
        Some("admission_and_game_services_unavailable")
    );
    assert_eq!(event.source, Some(source));
    assert!(event.sha256.is_none());
    let journal = Rc::new(RefCell::new(Vec::new()));
    record(&journal, event);
    assert_eq!(journal.borrow().len(), 1);
    let envelope: ManagerError<(), (), &'static str> = ManagerError {
        cause: ManagerCause::InvalidOutputLength,
        ..unavailable
    };
    assert_eq!(
        manager_failure_event(&envelope).stage,
        "manager_unavailable"
    );
    assert_eq!(
        manager_failure_event(&envelope).classification,
        Some("envelope_checked_failed")
    );
}

#[test]
fn diagnostic_manager_failure_separates_fresh_peer_admission_from_service() {
    let source = SocketAddr::new([127, 0, 0, 1].into(), 29402);
    let admission: ManagerError<(), (), &'static str> = ManagerError {
        phase: ManagerPhase::InputAttempt,
        cause: ManagerCause::Input(InputError::Pending(PendingDispatchError::Miss(
            dayz_session::handshake::miss_admission::MissFailure::Unavailable,
        ))),
        handler: None,
        source,
    };
    let event = manager_failure_event(&admission);
    assert_eq!(event.stage, "fresh_peer_admission_failed");
    assert_eq!(event.classification, Some("admission_unavailable"));
    assert_eq!(event.source, Some(source));
    assert_eq!(event.length, 0);
    assert!(event.sha256.is_none());

    let service = ManagerError {
        phase: ManagerPhase::EnvelopeChecked,
        cause: ManagerCause::Service {
            kind: ServiceKind::Dispatch,
            error: "admission_and_game_services_unavailable",
        },
        ..admission
    };
    let event = manager_failure_event(&service);
    assert_eq!(event.stage, "processed_service_failed");
    assert_eq!(
        event.classification,
        Some("admission_and_game_services_unavailable")
    );
}

#[test]
fn diagnostic_manager_failure_redacts_arbitrary_service_error_contents() {
    for (kind, expected) in [
        (ServiceKind::Dispatch, "dispatch_service_failed"),
        (ServiceKind::Alternate, "alternate_service_failed"),
    ] {
        let error: ManagerError<(), (), &'static str> = ManagerError {
            phase: ManagerPhase::EnvelopeChecked,
            cause: ManagerCause::Service {
                kind,
                error: "private-error-content",
            },
            handler: None,
            source: SocketAddr::new([127, 0, 0, 1].into(), 1),
        };
        let event = manager_failure_event(&error);
        assert_eq!(event.classification, Some(expected));
        let serialized = serde_json::to_string(&event).unwrap();
        assert!(!serialized.contains("private-error-content"));
        assert!(!serialized.contains("envelope_checked_failed"));
    }
}

fn diagnostic_report_case() -> PathBuf {
    static NEXT_TEST_CASE_SEQ: std::sync::atomic::AtomicU64 =
        std::sync::atomic::AtomicU64::new(1);
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let seq = NEXT_TEST_CASE_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../local/n198-report-tests");
    std::fs::create_dir_all(&root).unwrap();
    let path = root.join(format!("{}-{nonce}-{seq}", std::process::id()));
    std::fs::create_dir(&path).unwrap();
    path
}

#[test]
fn diagnostic_report_reserves_new_file_and_keeps_complete_records_bounded() {
    let path = diagnostic_report_case().join("report.jsonl");
    let mut file = open_report(Some(&path)).unwrap().unwrap();
    assert!(open_report(Some(&path)).is_err());
    let ready = diagnostic_record(&serde_json::json!({"mode":"diagnostic_observe", "diagnostic_input_ready":true,"admission_ready":false})).unwrap();
    write_report(&ready, &mut file).unwrap();
    let stopped = diagnostic_record(
        &serde_json::json!({"mode":"diagnostic_stopped", "admission_ready":false}),
    )
    .unwrap();
    write_report(&stopped, &mut file).unwrap();
    let bytes = std::fs::read(&path).unwrap();
    let records = String::from_utf8(bytes.clone())
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str::<serde_json::Value>(line).unwrap())
        .collect::<Vec<_>>();
    assert_eq!(records, [ready.clone(), stopped]);
    assert!(
        records
            .iter()
            .all(|r| r["process_id"] == std::process::id())
    );
    assert_eq!(bytes.last(), Some(&b'\n'));
    file.set_len(MAX_REPORT).unwrap();
    assert!(write_report(&ready, &mut file).is_err());
    assert_eq!(file.metadata().unwrap().len(), MAX_REPORT);
}

#[test]
fn diagnostic_report_cli_keeps_legacy_and_accepts_one_report_only() {
    let os = |a: &[&str]| a.iter().map(OsString::from).collect::<Vec<_>>();
    assert!(matches!(
        parse(&os(&["observe", "root", "120", "query.bin"])),
        Ok(Mode::Observe(_, 120, _, None, false))
    ));
    assert!(matches!(
        parse(&os(&[
            "observe",
            "root",
            "120",
            "query.bin",
            "report.jsonl"
        ])),
        Ok(Mode::Observe(_, 120, _, Some(_), false))
    ));
    assert!(
        parse(&os(&[
            "observe",
            "root",
            "120",
            "query.bin",
            "report.jsonl",
            "extra"
        ]))
        .is_err()
    );
}

struct FakeSink {
    calls: Vec<(SocketAddr, Vec<u8>)>,
    result: Result<RawSendOutcome, &'static str>,
}

impl ReplySink for FakeSink {
    type Error = &'static str;
    fn submit(
        &mut self,
        destination: SocketAddr,
        bytes: &[u8],
    ) -> Result<RawSendOutcome, Self::Error> {
        self.calls.push((destination, bytes.to_vec()));
        self.result
    }
}

#[test]
fn n195_reply_forwards_exact_bytes_and_preserves_outcomes_and_journal_limit() {
    let journal = Rc::new(RefCell::new(Vec::new()));
    let destination = SocketAddr::new([127, 0, 0, 1].into(), 1234);
    let bytes = [0, 7, 0xff, 3];
    let mut sink = FakeSink {
        calls: Vec::new(),
        result: Ok(RawSendOutcome::Positive { bytes: 3 }),
    };
    assert_eq!(
        submit_game_reply(&mut sink, &journal, destination, &bytes),
        Ok(RawSendOutcome::Positive { bytes: 3 })
    );
    sink.result = Ok(RawSendOutcome::WouldBlock);
    assert_eq!(
        submit_game_reply(&mut sink, &journal, destination, &bytes),
        Ok(RawSendOutcome::WouldBlock)
    );
    sink.result = Err("fixture");
    assert_eq!(
        submit_game_reply(&mut sink, &journal, destination, &bytes),
        Err("fixture")
    );
    assert!(
        sink.calls
            .iter()
            .all(|(peer, b)| *peer == destination && b == &bytes)
    );
    assert_eq!(
        journal
            .borrow()
            .iter()
            .map(|x| x.classification)
            .collect::<Vec<_>>(),
        [
            Some("local_positive"),
            Some("would_block"),
            Some("send_error")
        ]
    );
    assert!(
        journal
            .borrow()
            .iter()
            .all(|x| x.sha256.is_none() && x.length == bytes.len())
    );
    for _ in 0..EVENT_LIMIT {
        let _ = submit_game_reply(&mut sink, &journal, destination, &bytes);
    }
    assert_eq!(journal.borrow().len(), EVENT_LIMIT);
}

#[test]
fn local_transport_rejects_other_initial_packets_and_sources() {
    let mut policy = LocalTransportAdmission::default();
    let local = SocketAddr::new([127, 0, 0, 1].into(), 1234);
    let remote = SocketAddr::new([192, 0, 2, 1].into(), 1234);
    for (peer, packet) in [(local, [1, 2]), (remote, [0, 0])] {
        assert!(matches!(
            policy.reserve(peer, &packet),
            Ok(MissDecision::Unavailable)
        ));
    }
}

#[test]
fn public_enumeration_replies_to_the_requesting_game_peer() {
    use dayz_session::handshake::manager_windows::{ManagerConsumers, OutputDisposition};
    use dayz_transport::{
        local_receive::local_fallback_payload,
        processed_envelope::EnvelopeDecision,
        processed_hash::{processed_output_hash, validate_processed_output},
    };

    let source = SocketAddr::new([127, 0, 0, 1].into(), 29404);
    let provider = RsaBindingProvider::new(1).unwrap();
    let (mut left, mut right) = (None, None);
    assert_eq!(provider.provision(&mut left, &mut right), 0);
    let rsa = right.unwrap();
    let mut peers = PeerKeyProvider::new(1, HashMode::Ephemeral).unwrap();
    let mut crypto = WindowsHandshakeCrypto::new(&rsa, &provider, &mut peers);
    let mut manager = WindowsInputManager::new(
        HandshakeOwner::new(1, 1).unwrap(),
        OuterAssociations::new(256, 1).unwrap(),
        ManagerControl {
            state: 0,
            flag: false,
            timer_bits: 0,
        },
        ControlValues {
            client: 0,
            server: 0,
        },
        OwnedControlEvent::new(false, false).unwrap(),
    );
    let mut services = DiagnosticServices::new(Default::default()).unwrap();
    let mut policy = LocalTransportAdmission::default();
    let sent = RawSendOutcome::Positive { bytes: 752 };
    let mut sink = FakeSink {
        calls: Vec::new(),
        result: Ok(sent),
    };

    for (sequence, tag, reply_sequence) in [
        (1_u32, b"xxxx", None),
        (1, b"DayZ", Some(1_u32)),
        (4, b"DayZ", Some(2)),
    ] {
        let mut request = [0; 34];
        request[..2].copy_from_slice(&32_u16.to_le_bytes());
        request[2..4].copy_from_slice(&0x0801_u16.to_le_bytes());
        request[8..12].copy_from_slice(&sequence.to_le_bytes());
        request[12..16].copy_from_slice(&1_u32.to_le_bytes());
        request[24..28].copy_from_slice(&0xeee1_91ae_u32.to_le_bytes());
        request[28..32].copy_from_slice(tag);
        let checksum = processed_output_hash(&request[..32], 0);
        request[4..8].copy_from_slice(&checksum.to_le_bytes());
        request[32..].copy_from_slice(&[0x60, 32]);
        let mut output = [0; 2048];
        let mut count = output.len() as u64;
        let result = manager.process_with_policy(
            source,
            &mut policy,
            &mut crypto,
            &request,
            &mut output,
            &mut count,
            ManagerConsumers {
                reply: &mut sink,
                processed: &mut services,
            },
        );
        let Some(reply_sequence) = reply_sequence else {
            assert!(matches!(
                result.unwrap_err().cause,
                ManagerCause::Service { .. }
            ));
            assert!(sink.calls.is_empty());
            continue;
        };
        assert_eq!(result.unwrap().disposition, OutputDisposition::Reply(sent));
        assert_eq!(sink.calls.len(), 1);
        let (destination, frame) = sink.calls.pop().unwrap();
        assert_eq!(destination, source);
        assert_eq!(frame.len(), 752);
        let mut packet = local_fallback_payload(&frame).unwrap().to_vec();
        assert_eq!(
            validate_processed_output(&mut packet, 750, false),
            Ok(EnvelopeDecision::Dispatch)
        );
        assert_eq!(&packet[2..4], &0x4801_u16.to_le_bytes());
        assert_eq!(&packet[8..12], &reply_sequence.to_le_bytes());
        assert_eq!(&packet[12..16], &1_u32.to_le_bytes());
        assert_eq!(&packet[16..24], &[0; 8]);
        let payload = &packet[24..];
        assert_eq!(&payload[..4], &0xfff1_e8ac_u32.to_le_bytes());
        assert_eq!(&payload[0x254..0x258], &sequence.to_le_bytes());
        assert_eq!(
            &payload[4..4 + DIAGNOSTIC_NAME.len()],
            DIAGNOSTIC_NAME.as_bytes()
        );
        assert!(payload[0x258..0x2aa].iter().all(|&byte| byte == 0));
        assert!(manager.owner().established_for_source(source).is_none());
        assert!(manager.owner().pending_for_source(source).is_none());
    }
}

#[test]
fn local_transport_reaches_pending_player_and_keeps_steam_required() {
    let rsa_provider = RsaBindingProvider::new(1).unwrap();
    let (mut left, mut right) = (None, None);
    assert_eq!(rsa_provider.provision(&mut left, &mut right), 0);
    let rsa = right.unwrap();
    // The paired-manager fixture also retries when random ciphertext
    // lands on the received original-buffer classifier's branch.
    assert!((0..8).any(|_| check_local_transport_exchange(&rsa, &rsa_provider, |_| {})));
}

struct LocalTransportFixture {
    source: SocketAddr,
    manager: WindowsInputManager<OwnedControlEvent>,
    policy: LocalTransportAdmission,
    services: DiagnosticServices,
    sink: FakeSink,
    peers: PeerKeyProvider,
}

struct RetirementIo {
    source: SocketAddr,
    reads: usize,
    sink: FakeSink,
}

impl ReplySink for RetirementIo {
    type Error = &'static str;
    fn submit(
        &mut self,
        peer: SocketAddr,
        bytes: &[u8],
    ) -> Result<RawSendOutcome, Self::Error> {
        self.sink.submit(peer, bytes)
    }
}

impl DatagramIo for RetirementIo {
    type ReceiveError = &'static str;
    fn receive(
        &mut self,
        buffer: &mut [u8; 2047],
    ) -> Result<DatagramPoll, Self::ReceiveError> {
        self.reads += 1;
        if self.reads == 2 {
            buffer[..2].fill(0);
            Ok(DatagramPoll::Received {
                source: self.source,
                length: 2,
            })
        } else {
            Ok(DatagramPoll::WouldBlock)
        }
    }
}

#[test]
#[ignore = "reads pinned assets from DAYZ_ALPHA_SERVER_ROOT with fake datagram I/O"]
fn midrun_expiry_retires_queue_and_allows_same_endpoint_replacement() {
    let root = PathBuf::from(
        std::env::var_os("DAYZ_ALPHA_SERVER_ROOT").expect("current cohort root"),
    );
    let rsa_provider = RsaBindingProvider::new(1).unwrap();
    let (mut left, mut right) = (None, None);
    assert_eq!(rsa_provider.provision(&mut left, &mut right), 0);
    let rsa = right.unwrap();
    assert!((0..8).any(|_| check_local_transport_exchange(
        &rsa,
        &rsa_provider,
        |fixture| {
            let LocalTransportFixture {
                source,
                manager,
                policy,
                services,
                mut sink,
                mut peers,
            } = fixture;
            let (_, past) = manager.owner().established_for_source(source).unwrap();
            let old_lease = policy.retained[0].expect("fixture committed transport");
            assert_eq!(old_lease.admission.session, past);
            let deadline = old_lease.expires_at;
            let captured = policy.expired_sessions(deadline)[0].unwrap();
            assert_eq!(captured, past);

            sink.result = Ok(RawSendOutcome::Positive { bytes: 1 });
            let io = RetirementIo {
                source,
                reads: 0,
                sink,
            };
            let input = ServerInputRuntime::new(io, manager, policy, services);
            let mut server = match ServerRuntime::attach(mission(&root).unwrap(), input) {
                Ok(server) => server,
                Err(_) => panic!("controlled mission must attach"),
            };
            let mut crypto = WindowsHandshakeCrypto::new(&rsa, &rsa_provider, &mut peers);
            assert_eq!(
                expire_diagnostic_transports(&mut server, deadline - Duration::from_millis(1)),
                0
            );
            assert_eq!(expire_diagnostic_transports(&mut server, deadline), 1);
            assert!(server.admission_policy().retained[0].is_none());
            let quiet = server.step(10, &mut crypto).unwrap();
            assert_eq!(quiet.auth_queue, Ok(None));
            assert_eq!(
                quiet.input.unwrap().unwrap().receipt(),
                DatagramPoll::WouldBlock
            );

            let step = server.step(10, &mut crypto).unwrap();
            let (_, result) = step.input.unwrap().unwrap().into_parts();
            let result = result.expect("replacement datagram reached manager").unwrap();
            assert_eq!(
                result.disposition,
                dayz_session::handshake::manager_windows::OutputDisposition::Reply(
                    RawSendOutcome::Positive { bytes: 1 },
                )
            );
            let replacement = server.admission_policy().retained[0].unwrap().admission;
            assert_eq!(replacement.source, source);
            assert_eq!(replacement.pending, old_lease.admission.pending);
            assert_ne!(replacement.session, past);
            assert!(!server.disconnect(captured));
            let after = server.step(10, &mut crypto).unwrap();
            assert_eq!(after.auth_queue, Ok(None));
            assert_eq!(
                after.input.unwrap().unwrap().receipt(),
                DatagramPoll::WouldBlock
            );

            let mut stopped = server.shutdown();
            let owner = stopped.input.manager().owner();
            assert!(owner.record(past).is_none());
            assert!(owner.established_for_source(source).is_none());
            assert_eq!(
                owner.pending_for_source(source),
                Some((replacement.pending, replacement.session))
            );
            assert_eq!(
                stopped.input.admission_policy().retained[0]
                    .unwrap()
                    .admission,
                replacement
            );
            assert!(stopped.input.disconnect(replacement.session));
        }
    )));
}

fn check_local_transport_exchange(
    rsa: &dayz_transport::rsa_public_windows::OwnedRsaKeyPair,
    rsa_provider: &RsaBindingProvider,
    after_exchange: impl FnOnce(LocalTransportFixture),
) -> bool {
    use dayz_session::handshake::{
        NewStateOne,
        manager_windows::{ManagerConsumers, OutputDisposition},
    };
    use dayz_transport::{
        local_receive::local_fallback_payload, processed_hash::processed_output_hash,
        state_one_windows::WindowsStateOneBackend,
    };

    let source = SocketAddr::new([127, 0, 0, 1].into(), 1234);
    let destination = SocketAddr::new(source.ip(), 29402);
    let mut peers = PeerKeyProvider::new(TRANSPORT_PEERS, HashMode::Ephemeral).unwrap();
    let mut crypto = WindowsHandshakeCrypto::new(rsa, rsa_provider, &mut peers);
    let public = RsaBindingProvider::new(1).unwrap();
    let mut client_keys = PeerKeyProvider::new(1, HashMode::Ephemeral).unwrap();
    let mut client = HandshakeOwner::new(1, 1).unwrap();
    let mut wire = [0; 512];
    let mut size = wire.len() as u64;
    let client_id = client
        .start_state_one(
            NewStateOne {
                source: destination,
                pending: PendingSelector(0),
                metadata: RecordMetadata {
                    association: 1,
                    route: [0; 8],
                    auxiliary: [0; 8],
                },
            },
            &mut WindowsStateOneBackend::new(&public, &mut client_keys),
            &[],
            &mut wire,
            &mut size,
            &mut None,
        )
        .unwrap()
        .session
        .unwrap();
    assert_eq!(&wire[..size as usize], &[0, 0]);

    let mut manager = WindowsInputManager::new(
        HandshakeOwner::new(TRANSPORT_PEERS, TRANSPORT_PEERS).unwrap(),
        OuterAssociations::new(256, TRANSPORT_PEERS).unwrap(),
        ManagerControl {
            state: 0,
            flag: false,
            timer_bits: 0,
        },
        ControlValues {
            client: 0,
            server: 0,
        },
        OwnedControlEvent::new(false, false).unwrap(),
    );
    let mut policy = LocalTransportAdmission::default();
    let mut sink = FakeSink {
        calls: Vec::new(),
        result: Ok(RawSendOutcome::Positive { bytes: 1 }),
    };
    let mut services = DiagnosticServices::new(Default::default()).unwrap();
    let mut issued = None;
    for step in 0..4 {
        if step != 0 && local_fallback_payload(&wire[..size as usize]).is_some() {
            return false;
        }
        let mut output = [0; 512];
        let mut count = output.len() as u64;
        let result = manager
            .process_with_policy(
                source,
                &mut policy,
                &mut crypto,
                &wire[..size as usize],
                &mut output,
                &mut count,
                ManagerConsumers {
                    reply: &mut sink,
                    processed: &mut services,
                },
            )
            .unwrap();
        assert_eq!(
            result.disposition,
            OutputDisposition::Reply(sink.result.unwrap())
        );
        assert_eq!(sink.calls.len(), 1);
        let (peer, reply) = sink.calls.pop().unwrap();
        assert_eq!(peer, source);

        if step == 0 {
            let (pending, session) = manager.owner().pending_for_source(source).unwrap();
            assert_eq!(
                policy.retained[usize::from(pending.0)].unwrap().admission.session,
                session
            );
            assert!(policy.outstanding.is_none());
            assert!(manager.owner().established_for_source(source).is_none());
            size = wire.len() as u64;
            assert_eq!(
                client.process_state_one(
                    client_id,
                    &mut WindowsStateOneBackend::new(&public, &mut client_keys),
                    &reply,
                    &mut wire,
                    &mut size,
                    &mut None,
                ),
                Ok(0)
            );
            continue;
        }
        if local_fallback_payload(&reply).is_some() {
            return false;
        }
        if step == 1 {
            assert_eq!(
                client.process_state_three(client_id, &reply, &mut [], &mut 0, &mut None),
                Ok(0)
            );
        } else {
            if step == 2 {
                assert_eq!(result.handler.unwrap().kind, 2);
                assert!(manager.owner().pending_for_source(source).is_none());
                assert!(manager.owner().established_for_source(source).is_some());
            }
            let mut used = output.len() as u64;
            let received = client
                .receive_local(destination, &reply, &mut output, &mut used)
                .unwrap();
            assert_eq!(received.local.status, 0);
            assert_eq!((reply.len(), used), (74, 32));
            assert_eq!(&output[2..4], &0x4801_u16.to_le_bytes());
            assert_eq!(&output[8..12], &((step - 1) as u32).to_le_bytes());
            assert_eq!(&output[12..16], &1_u32.to_le_bytes());
            assert_eq!(&output[16..24], &[0; 8]);
            assert_eq!(&output[24..28], &0xa5a4_8965_u32.to_le_bytes());
            let challenge = u32::from_le_bytes(output[28..32].try_into().unwrap());
            assert_ne!(challenge, 0);
            assert_eq!(*issued.get_or_insert(challenge), challenge);
        }

        if step == 3 {
            break;
        }
        wire[..38].fill(0);
        wire[..2].copy_from_slice(&36_u16.to_le_bytes());
        wire[2] = 1;
        wire[24..28].copy_from_slice(&0xbbba_1564_u32.to_le_bytes());
        wire[28..32].copy_from_slice(b"DayZ");
        let hash = processed_output_hash(&wire[..36], 0);
        wire[4..8].copy_from_slice(&hash.to_le_bytes());
        wire[36..38].copy_from_slice(&[0x40, 36]);
        size = 38;
        let capacity = wire.len() as u64;
        assert_eq!(
            client.transform_local_output(client_id, &mut wire, &mut size, capacity),
            Ok(0)
        );
    }
    const CCCA_FRAME: usize = 24 + 0x105;
    wire[..CCCA_FRAME].fill(0);
    wire[..2].copy_from_slice(&(CCCA_FRAME as u16).to_le_bytes());
    wire[2] = 1;
    wire[24..28].copy_from_slice(&0xccca_5e62_u32.to_le_bytes());
    wire[28..32].copy_from_slice(b"DayZ");
    wire[24 + 0xe5..24 + 0xe9]
        .copy_from_slice(&JOIN_COMPATIBILITY.minimum_word_e5.to_le_bytes());
    wire[24 + 0xe9..24 + 0xed]
        .copy_from_slice(&JOIN_COMPATIBILITY.maximum_word_e9.to_le_bytes());
    wire[24 + 0xf5..24 + 0xf9]
        .copy_from_slice(&JOIN_COMPATIBILITY.required_build.to_le_bytes());
    wire[24 + 0xfb..24 + 0xff].copy_from_slice(&20_u32.to_le_bytes());
    wire[24 + 0x101..CCCA_FRAME].copy_from_slice(&issued.unwrap().to_le_bytes());
    let hash = processed_output_hash(&wire[..CCCA_FRAME], 0);
    wire[4..8].copy_from_slice(&hash.to_le_bytes());
    wire[CCCA_FRAME..CCCA_FRAME + 2]
        .copy_from_slice(&[0x40 | (CCCA_FRAME >> 8) as u8, CCCA_FRAME as u8]);
    size = (CCCA_FRAME + 2) as u64;
    let capacity = wire.len() as u64;
    assert_eq!(
        client.transform_local_output(client_id, &mut wire, &mut size, capacity),
        Ok(0)
    );
    if local_fallback_payload(&wire[..size as usize]).is_some() {
        return false;
    }
    let mut output = [0; 512];
    let mut count = output.len() as u64;
    let sent = RawSendOutcome::Positive { bytes: 78 };
    sink.result = Ok(sent);
    let result = manager
        .process_with_policy(
            source,
            &mut policy,
            &mut crypto,
            &wire[..size as usize],
            &mut output,
            &mut count,
            ManagerConsumers {
                reply: &mut sink,
                processed: &mut services,
            },
        )
        .unwrap();
    assert_eq!(result.disposition, OutputDisposition::Reply(sent));
    assert_eq!(sink.calls.len(), 1);
    let (peer, reply) = sink.calls.pop().unwrap();
    assert_eq!(peer, source);
    count = output.len() as u64;
    let received = client
        .receive_local(destination, &reply, &mut output, &mut count)
        .unwrap();
    assert_eq!(received.local.status, 0);
    assert_eq!((reply.len(), count), (78, 36));
    assert_eq!(&output[2..4], &0xc001_u16.to_le_bytes());
    assert_eq!(&output[8..12], &1_u32.to_le_bytes());
    assert_eq!(&output[12..16], &1_u32.to_le_bytes());
    assert_eq!(&output[16..24], &[0; 8]);
    assert_eq!(&output[24..28], &0xaaa5_1a7e_u32.to_le_bytes());
    assert_eq!(&output[28..32], &[0; 4]);
    assert_eq!(&output[32..36], &20_u32.to_le_bytes());

    // The owned one-peer queue promotes its head into authentication
    // processing. This does not establish a Steam or content verdict.
    sink.result = Ok(RawSendOutcome::WouldBlock);
    assert_eq!(
        manager.process_auth_queue(&mut sink),
        Err(dayz_session::handshake::manager_windows::JoinChallengeOutputError::IncompleteSubmit(
            RawSendOutcome::WouldBlock
        ))
    );
    assert_eq!(sink.calls.len(), 1);
    assert_eq!(sink.calls.pop().unwrap().1.len(), 74);
    sink.result = Ok(RawSendOutcome::Positive { bytes: 74 });
    assert_eq!(
        manager.process_auth_queue(&mut sink),
        Ok(Some(RawSendOutcome::Positive { bytes: 74 }))
    );
    assert_eq!(manager.process_auth_queue(&mut sink), Ok(None));
    assert_eq!(sink.calls.len(), 1);
    let (peer, reply) = sink.calls.pop().unwrap();
    assert_eq!(peer, source);
    let mut decoded = [0; 512];
    let mut used = decoded.len() as u64;
    let received = client
        .receive_local(destination, &reply, &mut decoded, &mut used)
        .unwrap();
    assert_eq!(received.local.status, 0);
    assert_eq!((reply.len(), used), (74, 32));
    assert_eq!(&decoded[2..4], &0x8001_u16.to_le_bytes());
    assert_eq!(&decoded[8..12], &2_u32.to_le_bytes());
    assert_eq!(&decoded[24..28], &0x0ccc_1542_u32.to_le_bytes());
    assert_eq!(&decoded[28..32], &[0; 4]);
    assert!(sink.calls.is_empty());

    let established = manager.owner().established_for_source(source).unwrap();
    let original_lease = policy
        .retained
        .iter()
        .flatten()
        .find(|lease| lease.admission.session == established.1)
        .copied()
        .unwrap();
    sink.result = Ok(RawSendOutcome::Positive { bytes: 66 });
    for (flags, seq, ack, history, expected_disp, expects_reply) in [
        (
            0_u16,
            2_u32,
            1_u32,
            1_u64,
            MatchedControlDisposition::ChannelStateUpdated,
            false,
        ),
        (
            0x0200,
            3,
            2,
            0x0102_0304_0506_0708,
            MatchedControlDisposition::RttEchoReplied,
            true,
        ),
        (
            0x0040,
            2,
            2,
            1,
            MatchedControlDisposition::DuplicateOrBelowFloorDropped,
            false,
        ),
    ] {
        wire[..26].fill(0);
        wire[..2].copy_from_slice(&24_u16.to_le_bytes());
        wire[2..4].copy_from_slice(&flags.to_le_bytes());
        wire[8..12].copy_from_slice(&seq.to_le_bytes());
        wire[12..16].copy_from_slice(&ack.to_le_bytes());
        wire[16..24].copy_from_slice(&history.to_le_bytes());
        let hash = processed_output_hash(&wire[..24], 0);
        wire[4..8].copy_from_slice(&hash.to_le_bytes());
        wire[24..26].copy_from_slice(&[0x40, 24]);
        size = 26;
        assert_eq!(
            client.transform_local_output(client_id, &mut wire, &mut size, capacity),
            Ok(0)
        );
        if local_fallback_payload(&wire[..size as usize]).is_some() {
            return false;
        }
        count = output.len() as u64;
        let outcome = manager
            .process_with_policy(
                source,
                &mut policy,
                &mut crypto,
                &wire[..size as usize],
                &mut output,
                &mut count,
                ManagerConsumers {
                    reply: &mut sink,
                    processed: &mut services,
                },
            )
            .unwrap();
        let OutputDisposition::MatchedControl {
            header,
            disposition,
            reply,
        } = outcome.disposition
        else {
            panic!("expected MatchedControl disposition");
        };
        assert_eq!(disposition, expected_disp);
        let event = matched_control_event(source, header, disposition, reply);
        assert_eq!(event.stage, "pending_join_matched_control");
        assert_eq!(event.length, 24);
        assert_eq!(
            event.matched_header.unwrap(),
            serde_json::json!({
                "flags": flags,
                "sequence": seq,
                "acknowledgment": ack,
                "history": history,
                "history_width": 64,
                "sideband": serde_json::Value::Null,
                "payload_length": 0
            })
        );
        assert_eq!(
            manager.owner().established_for_source(source),
            Some(established)
        );
        let lease = policy.retained[usize::from(original_lease.admission.pending.0)].unwrap();
        assert_eq!(lease.admission, original_lease.admission);
        assert_eq!(lease.expires_at, original_lease.expires_at);
        if expects_reply {
            assert_eq!(reply, Some(RawSendOutcome::Positive { bytes: 66 }));
            assert_eq!(sink.calls.len(), 1);
            let (peer, rtt_reply) = sink.calls.pop().unwrap();
            assert_eq!(peer, source);
            assert_eq!(rtt_reply.len(), 66);
            used = decoded.len() as u64;
            let recv = client
                .receive_local(destination, &rtt_reply, &mut decoded, &mut used)
                .unwrap();
            assert_eq!(recv.local.status, 0);
            assert_eq!(used, 24);
            let decoded_reply = MatchedControlHeader::decode(&decoded[..24]).unwrap();
            assert_eq!(decoded_reply.flags, 0x0400);
            assert_eq!(decoded_reply.sequence, 3);
            assert_eq!(decoded_reply.acknowledgment, seq);
            assert_eq!(decoded_reply.history_width(), 32);
            assert!(decoded_reply.sideband.is_some());
        } else {
            assert_eq!(reply, None);
            assert!(sink.calls.is_empty());
        }
    }

    // A ticket-shaped synthetic message must reach the same pending
    // owner and fail until there is a real verifier.
    const TICKET_FRAME: usize = 24 + 17;
    wire[..TICKET_FRAME].fill(0);
    wire[..2].copy_from_slice(&(TICKET_FRAME as u16).to_le_bytes());
    wire[2] = 1;
    wire[8..12].copy_from_slice(&4_u32.to_le_bytes());
    wire[24..28].copy_from_slice(&0x0e55_b00b_u32.to_le_bytes());
    wire[32..36].copy_from_slice(&1_u32.to_le_bytes());
    wire[36..40].copy_from_slice(&1_u32.to_le_bytes());
    let hash = processed_output_hash(&wire[..TICKET_FRAME], 0);
    wire[4..8].copy_from_slice(&hash.to_le_bytes());
    wire[TICKET_FRAME..TICKET_FRAME + 2].copy_from_slice(&[0x40, TICKET_FRAME as u8]);
    size = (TICKET_FRAME + 2) as u64;
    assert_eq!(
        client.transform_local_output(client_id, &mut wire, &mut size, capacity),
        Ok(0)
    );
    if local_fallback_payload(&wire[..size as usize]).is_some() {
        return false;
    }
    count = output.len() as u64;
    let error = manager
        .process_with_policy(
            source,
            &mut policy,
            &mut crypto,
            &wire[..size as usize],
            &mut output,
            &mut count,
            ManagerConsumers {
                reply: &mut sink,
                processed: &mut services,
            },
        )
        .unwrap_err();
    assert_eq!(
        error.cause,
        ManagerCause::JoinRequest(JoinRequestError::SteamVerificationUnavailable)
    );
    assert!(sink.calls.is_empty());
    after_exchange(LocalTransportFixture {
        source,
        manager,
        policy,
        services,
        sink,
        peers,
    });
    true
}

#[test]
fn invalid_modes_and_bounds_reject_before_startup() {
    let os = |a: &[&str]| a.iter().map(OsString::from).collect::<Vec<_>>();
    for args in [
        vec![],
        vec!["observe", "root"],
        vec!["observe", "root", "0", "query.bin"],
        vec!["observe", "root", "301", "query.bin"],
        vec!["observe", "root", "garbage", "query.bin"],
        vec!["observe", "root", "10", "query.bin", "--unknown"],
        vec!["observe", "root", "10", "query.bin", "r.jsonl", "--unknown"],
        vec![
            "observe",
            "root",
            "10",
            "query.bin",
            "r.jsonl",
            "--steam-auth",
            "extra",
        ],
        vec!["serve", "root"],
    ] {
        assert!(parse(&os(&args)).is_err());
    }
    assert!(matches!(parse(&os(&["check", "root"])), Ok(Mode::Check(_))));
    assert!(matches!(
        parse(&os(&["observe", "root", "300", "query.bin"])),
        Ok(Mode::Observe(_, 300, _, None, false))
    ));
    assert!(matches!(
        parse(&os(&["observe", "root", "300", "query.bin", "--steam-auth"])),
        Ok(Mode::Observe(_, 300, _, None, true))
    ));
    assert!(matches!(
        parse(&os(&[
            "observe",
            "root",
            "300",
            "query.bin",
            "out.jsonl",
            "--steam-auth"
        ])),
        Ok(Mode::Observe(_, 300, _, Some(_), true))
    ));
}

#[test]
fn run_cli_parses_bohemia_and_beta_flags_and_rejects_invalid_bounds() {
    let os = |a: &[&str]| a.iter().map(OsString::from).collect::<Vec<_>>();
    let Mode::Run(v6) = parse(&os(&["run", "-config=serverDZ.cfg", "--bind-ip=::1"])).unwrap() else {
        panic!("expected Run mode");
    };
    assert_eq!(v6.bind_ip, std::net::Ipv6Addr::LOCALHOST);
    let Mode::Run(parsed) = parse(&os(&[
        "run",
        "-config=serverDZ.cfg",
        "-port=29402",
        "-profiles=profiles",
        "-dologs",
        "-adminlog",
        "-netlog",
        "-freezecheck",
        "-noFilePatching",
        "-limitFPS=60",
        "-mod=@CF;@CommunityOnlineTools",
        "-serverMod=@AdminPack",
        "--bind-ip=127.0.0.1",
        "--query-port=29416",
        "--steam-auth",
        "--verify-signatures=2",
        "--max-players=40",
        "--persistence-dir=storage_1",
        "--duration-seconds=110",
    ]))
    .unwrap() else {
        panic!("expected Run mode");
    };
    assert_eq!(
        parsed,
        RunCliArgs {
            server_root: None,
            config: Some(PathBuf::from("serverDZ.cfg")),
            port: Some(29402),
            query_port: Some(29416),
            rcon_port: None,
            rcon_password: None,
            profiles: Some(PathBuf::from("profiles")),
            bind_ip: Ipv4Addr::LOCALHOST.into(),
            steam_auth: true,
            steam_public: false,
            battleye_adapter: None,
            verify_signatures: Some(2),
            max_players: Some(40),
            synthetic_peers: 0,
            persistence_dir: Some(PathBuf::from("storage_1")),
            persistence_backups: None,
            metrics_bind: None,
            metrics_port: None,
            world_size: None,
            duration_seconds: Some(110),
            dologs: true,
            adminlog: true,
            netlog: true,
            freezecheck: true,
            no_file_patching: true,
            limit_fps: Some(60),
            mods: vec!["@CF".into(), "@CommunityOnlineTools".into()],
            server_mods: vec!["@AdminPack".into()],
        }
    );

    let Mode::Run(long_parsed) = parse(&os(&[
        "run",
        "--server-root=.",
        "--mod=@ModA;@ModB",
        "--server-mod=@ServerOnly",
        "--rcon-port=29417",
        "--rcon-password=SecretRcon9",
        "--metrics-bind=127.0.0.1",
        "--metrics-port=29488",
        "--persistence-backups=7",
        "--synthetic-peers=1",
    ]))
    .unwrap() else {
        panic!("expected Run mode");
    };
    assert_eq!(long_parsed.mods, vec!["@ModA", "@ModB"]);
    assert_eq!(long_parsed.server_mods, vec!["@ServerOnly"]);
    assert_eq!(long_parsed.rcon_port, Some(29417));
    assert_eq!(long_parsed.rcon_password.as_deref(), Some("SecretRcon9"));
    assert_eq!(long_parsed.metrics_bind, Some(Ipv4Addr::LOCALHOST));
    assert_eq!(long_parsed.metrics_port, Some(29488));
    assert_eq!(long_parsed.persistence_backups, Some(7));
    assert_eq!(long_parsed.synthetic_peers, 1);
    assert!(parse(&os(&["run", "--server-root=.", "--synthetic-peers=121"])).is_err());

    assert_eq!(
        parse(&os(&["export-json", "storage_1", "out/bundle.json"])).unwrap(),
        Mode::ExportJson(PathBuf::from("storage_1"), PathBuf::from("out/bundle.json"))
    );
    assert_eq!(
        parse(&os(&["import-json", "out/bundle.json", "storage_2"])).unwrap(),
        Mode::ImportJson(PathBuf::from("out/bundle.json"), PathBuf::from("storage_2"))
    );
    assert!(parse(&os(&["export-json", "", "out.json"])).is_err());
    assert!(parse(&os(&["import-json", "in.json", ""])).is_err());
    assert_eq!(
        parse(&os(&["import-vanilla", "vanilla_storage", "rust_storage"])).unwrap(),
        Mode::ImportVanilla(
            PathBuf::from("vanilla_storage"),
            PathBuf::from("rust_storage")
        )
    );
    assert_eq!(
        parse(&os(&["export-vanilla", "rust_storage", "vanilla_storage"])).unwrap(),
        Mode::ExportVanilla(
            PathBuf::from("rust_storage"),
            PathBuf::from("vanilla_storage")
        )
    );
    assert!(parse(&os(&["import-vanilla", "", "rust_storage"])).is_err());
    assert!(parse(&os(&["import-vanilla", "vanilla_storage", ""])).is_err());
    assert!(parse(&os(&["export-vanilla", "", "vanilla_storage"])).is_err());
    assert!(parse(&os(&["export-vanilla", "rust_storage", ""])).is_err());
    assert!(parse(&os(&["import-vanilla", "only_one_arg"])).is_err());
    assert!(parse(&os(&["export-vanilla", "only_one_arg"])).is_err());

    for invalid in [
        vec!["run"],
        vec!["run", "-config="],
        vec!["run", "-config=serverDZ.cfg", "-port=0"],
        vec!["run", "-config=serverDZ.cfg", "--rcon-port=0"],
        vec!["run", "-config=serverDZ.cfg", "--rcon-password=   "],
        vec!["run", "-config=serverDZ.cfg", "--metrics-port=0"],
        vec!["run", "-config=serverDZ.cfg", "--metrics-bind=not-an-ip"],
        vec!["run", "-config=serverDZ.cfg", "--persistence-backups=33"],
        vec!["run", "-config=serverDZ.cfg", "--bind-ip=not-an-ip"],
        vec!["run", "-config=serverDZ.cfg", "--verify-signatures=3"],
        vec!["run", "-config=serverDZ.cfg", "--max-players=0"],
        vec!["run", "-config=serverDZ.cfg", "--max-players=121"],
        vec!["run", "-config=serverDZ.cfg", "--duration-seconds=0"],
        vec!["run", "-config=serverDZ.cfg", "-limitFPS=0"],
        vec!["run", "-config=serverDZ.cfg", "--unknown"],
    ] {
        assert!(parse(&os(&invalid)).is_err(), "expected err for {invalid:?}");
    }
}

#[test]
fn lease_refresh_extends_only_matching_committed_session() {
    let peer = SocketAddr::new(Ipv4Addr::LOCALHOST.into(), 1234);
    let mut sessions = dayz_session::SessionRegistry::new(2).unwrap();
    let mut policy = LocalTransportAdmission::default();
    let s1 = sessions.admit(peer.into(), ()).unwrap();
    let s2 = sessions
        .admit(SocketAddr::new(Ipv4Addr::LOCALHOST.into(), 1235).into(), ())
        .unwrap();
    let MissDecision::Reserved(reservation) = policy.reserve(peer, &[0, 0]).unwrap() else {
        panic!("slot available");
    };
    let t0 = Instant::now();
    policy
        .commit_at(
            &reservation,
            RetainedAdmission {
                source: peer,
                session: s1,
                pending: reservation.pending,
                metadata: reservation.metadata,
            },
            t0,
        )
        .unwrap();
    assert!(!policy.refresh_lease(s2, t0 + Duration::from_secs(20)));
    assert!(policy.refresh_lease(s1, t0 + Duration::from_secs(20)));
    assert!(
        policy
            .expired_sessions(t0 + TRANSPORT_LEASE)
            .into_iter()
            .all(|x| x.is_none())
    );
    assert_eq!(
        policy.expired_sessions(t0 + Duration::from_secs(20) + TRANSPORT_LEASE)[0],
        Some(s1)
    );
}

#[test]
fn historical_query_build_cannot_be_advertised_as_current() {
    assert!(!current_base_build("1.30.164200"));
    assert!(!current_base_build("1.30.164289"));
    assert!(!current_base_build("1.30.164423"));
    assert!(!current_base_build("1.30.164446"));
    assert!(!current_base_build("1.30.164484wrong"));
    assert!(!current_base_build("1.30"));
    assert!(current_base_build("1.30.164484"));
    assert!(current_base_build("1.30.164484.93"));
}

#[test]
fn matched_channel_header_only_consume_logs_decoded_header_fields() {
    use dayz_session::handshake::{InputContinuation, InputOutcome, OwnedReceiveOutcome};
    use dayz_transport::local_receive::{LocalReceiveOutcome, LocalReceivePath};

    let journal = Rc::new(RefCell::new(Vec::new()));
    let mut services = DiagnosticServices::new(journal.clone()).unwrap();
    let mut peer = SocketAddr::new([127, 0, 0, 1].into(), 29404);
    let mut frame = [0u8; 24];
    frame[..2].copy_from_slice(&24_u16.to_le_bytes());
    frame[2..4].copy_from_slice(&0x0201_u16.to_le_bytes());
    frame[8..12].copy_from_slice(&17_u32.to_le_bytes());
    frame[12..16].copy_from_slice(&9_u32.to_le_bytes());
    frame[16..24].copy_from_slice(&0xfedc_ba98_7654_3210_u64.to_le_bytes());
    let context = ServiceContext {
        input: InputOutcome {
            receive: OwnedReceiveOutcome {
                selected: None,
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
        services.consume(ServiceKind::Dispatch, &mut peer, &mut frame, context),
        Err("admission_and_game_services_unavailable")
    );
    let entries = journal.borrow();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].stage, "diagnostic_structural_parser");
    assert_eq!(entries[0].classification, Some("header_only_control"));
    assert_eq!(entries[0].length, 24);
    assert_eq!(
        entries[0].matched_header.as_ref().unwrap(),
        &serde_json::json!({
            "flags": 0x0201,
            "sequence": 17,
            "acknowledgment": 9,
            "history": 0xfedc_ba98_7654_3210_u64,
            "history_width": 64,
            "sideband": serde_json::Value::Null,
            "payload_length": 0
        })
    );
}

#[test]
fn post_ccca_diagnostic_classifications_are_non_secret_and_exact() {
    use dayz_session::handshake::post_ccca_wire::{
        CompressionType, MAGIC_AUTH_PLAYER, MAGIC_COMPRESSED_DATA, MAGIC_COMPRESSED_DATA_END,
        MAGIC_COMPRESSED_DATA_SEGMENT, MAGIC_DESTROY_PLAYER, PboChannelKind, SegmentedMessageKind,
        SegmentedMessageSummary,
    };
    use dayz_session::handshake::{InputContinuation, InputOutcome, OwnedReceiveOutcome};
    use dayz_transport::local_receive::{LocalReceiveOutcome, LocalReceivePath};

    let journal = Rc::new(RefCell::new(Vec::new()));
    let mut services = DiagnosticServices::new(journal.clone()).unwrap();
    let mut peer = SocketAddr::new([127, 0, 0, 1].into(), 29405);
    let context = ServiceContext {
        input: InputOutcome {
            receive: OwnedReceiveOutcome {
                selected: None,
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

    let mut send_magic = |services: &mut DiagnosticServices, magic: u32, extra: &[u8]| {
        let mut frame = vec![0u8; 24 + 4 + extra.len()];
        let len = frame.len() as u16;
        frame[..2].copy_from_slice(&len.to_le_bytes());
        frame[2..4].copy_from_slice(&0x4001_u16.to_le_bytes());
        frame[24..28].copy_from_slice(&magic.to_le_bytes());
        frame[28..].copy_from_slice(extra);
        assert_eq!(
            services.consume(ServiceKind::Dispatch, &mut peer, &mut frame, context),
            Err("admission_and_game_services_unavailable")
        );
    };

    send_magic(&mut services, MAGIC_AUTH_PLAYER, b"SECRET_TICKET_DATA");
    send_magic(&mut services, MAGIC_DESTROY_PLAYER, &[0]);
    send_magic(&mut services, MAGIC_COMPRESSED_DATA, &[0; 24]);
    send_magic(&mut services, MAGIC_COMPRESSED_DATA_SEGMENT, &[0; 20]);
    send_magic(&mut services, MAGIC_COMPRESSED_DATA_END, &[0; 24]);

    let entries = journal.borrow();
    assert_eq!(entries.len(), 5);
    assert_eq!(
        entries
            .iter()
            .map(|e| e.classification.unwrap())
            .collect::<Vec<_>>(),
        [
            "auth_player_ticket_fragment",
            "magic_destroy_player",
            "segmented_data_single",
            "segmented_data_chunk",
            "segmented_data_end",
        ]
    );
    let serialized = serde_json::to_string(&*entries).unwrap();
    assert!(!serialized.contains("SECRET_TICKET_DATA"));

    let seg_evt = segmented_data_event(
        peer,
        SegmentedMessageSummary {
            kind: SegmentedMessageKind::TransferEnd,
            transfer_id: 1,
            channel_id: 0,
            compression_type: Some(CompressionType::Raw),
            completed_compressed_len: Some(64),
            pbo_channel: Some(PboChannelKind::Challenge),
        },
    );
    assert_eq!(seg_evt.stage, "pending_join_segmented_data");
    assert_eq!(seg_evt.classification, Some("segmented_pbo_ch0_challenge"));
    assert_eq!(seg_evt.length, 64);

    assert_eq!(
        client_disconnect_event(peer, 0).classification,
        Some("destroy_player_no_close")
    );
    assert_eq!(
        client_disconnect_event(peer, 1).classification,
        Some("destroy_player_close")
    );
}

#[test]
fn udp_conn_reset_treats_connection_reset_and_10054_as_non_fatal() {
    assert!(is_udp_conn_reset(&io::Error::from(
        io::ErrorKind::ConnectionReset
    )));
    assert!(is_udp_conn_reset(&io::Error::from_raw_os_error(10054)));
    assert!(!is_udp_conn_reset(&io::Error::from(
        io::ErrorKind::WouldBlock
    )));
    assert!(!is_udp_conn_reset(&io::Error::from(
        io::ErrorKind::BrokenPipe
    )));
}

#[test]
fn stage4_coordinator_drives_catalog_mission_spawn_and_fails_closed() {
    use dayz_session::handshake::post_ccca_wire::{
        ChatMessage, ClientStateMessage, CreateIdentityMessage, LoginDataMessage,
        LoginPreloadMessage, LoginStatusMessage, LoginTimeMessage, MissionHeaderMessage,
        MissionParamsMessage, ServerStateMessage, ServerTimeMessage, ZeroizingTicket,
    };
    use dayz_transport::{
        local_receive::local_fallback_payload, processed_hash::processed_output_hash,
    };
    use std::collections::VecDeque;

    let root = diagnostic_report_case();
    std::fs::create_dir_all(root.join("dta")).unwrap();
    std::fs::create_dir_all(root.join("addons")).unwrap();
    let mut fake_pbo = vec![b'P', b'B', b'O', 0x00];
    fake_pbo.extend_from_slice(&[0x22; 20]);
    std::fs::write(root.join("dta/bin.pbo"), &fake_pbo).unwrap();
    std::fs::write(root.join("addons/worlds_chernarusplus.pbo"), &fake_pbo).unwrap();

    // Fail-closed test: missing/empty PBO catalog denies admission and blocks Stage 4.
    let empty_spawn = PlayerSpawnPointsConfig::parse(FALLBACK_CHERNARUS_SPAWN_XML).unwrap();
    let deny_coord = Stage4Coordinator::new(None, empty_spawn, None);
    assert!(matches!(
        deny_coord.evaluate_content_verdict(None),
        (
            ContentVerdict::Rejected { code: 0x70 },
            "catalog_unavailable_denied",
            0
        )
    ));

    // Real catalog + TerrainHeightfield + ServerInputRuntime end-to-end progression
    // tested under both arrival orders: Steam-before-CreateIdentity and CreateIdentity-before-Steam.
    for steam_first in [true, false] {
        let mut coord = Stage4Coordinator::from_server_root(&root);
        assert!(coord.pbo_engine.is_some());
        coord.terrain = Some(
            TerrainHeightfield::from_heights(4, 4, 5000.0, vec![18.25; 16]).unwrap(),
        );

        let rsa_provider = RsaBindingProvider::new(1).unwrap();
        let client_rsa_provider = RsaBindingProvider::new(1).unwrap();
        let (mut left, mut right) = (None, None);
        assert_eq!(rsa_provider.provision(&mut left, &mut right), 0);
        let rsa = right.unwrap();

        struct AutoPositiveSink {
            calls: Vec<(SocketAddr, Vec<u8>)>,
        }
        impl ReplySink for AutoPositiveSink {
            type Error = &'static str;
            fn submit(
                &mut self,
                peer: SocketAddr,
                bytes: &[u8],
            ) -> Result<RawSendOutcome, Self::Error> {
                self.calls.push((peer, bytes.to_vec()));
                Ok(RawSendOutcome::Positive { bytes: bytes.len() })
            }
        }

        let (source, server_addr, manager, policy, services, mut client, client_id, mut peers) =
            (0..32)
                .find_map(|_| {
                    let peer = SocketAddr::new(Ipv4Addr::LOCALHOST.into(), 29405);
                    let server_addr = SocketAddr::new(Ipv4Addr::LOCALHOST.into(), 29402);
                    let mut server_peers = PeerKeyProvider::new(2, HashMode::Ephemeral).unwrap();
                    let mut client_peers = PeerKeyProvider::new(1, HashMode::Ephemeral).unwrap();
                    let mut crypto =
                        WindowsHandshakeCrypto::new(&rsa, &rsa_provider, &mut server_peers);
                    let mut client = HandshakeOwner::new(1, 1).unwrap();
                    let mut wire = [0u8; 2048];
                    let mut size = wire.len() as u64;
                    let cid = client
                        .start_state_one(
                            dayz_session::handshake::NewStateOne {
                                source: server_addr,
                                pending: PendingSelector(0),
                                metadata: RecordMetadata {
                                    association: 1,
                                    route: [0; 8],
                                    auxiliary: [0; 8],
                                },
                            },
                            &mut dayz_transport::state_one_windows::WindowsStateOneBackend::new(
                                &client_rsa_provider,
                                &mut client_peers,
                            ),
                            &[],
                            &mut wire,
                            &mut size,
                            &mut None,
                        )
                        .unwrap()
                        .session
                        .unwrap();
                    let mut manager = WindowsInputManager::new(
                        HandshakeOwner::new(2, 2).unwrap(),
                        OuterAssociations::new(256, 2).unwrap(),
                        ManagerControl {
                            state: 0,
                            flag: false,
                            timer_bits: 0,
                        },
                        ControlValues {
                            client: 0,
                            server: 0,
                        },
                        OwnedControlEvent::new(false, false).unwrap(),
                    );
                    manager.set_steam_auth_enabled(true);
                    let mut policy = LocalTransportAdmission::default();
                    let journal = Rc::new(RefCell::new(Vec::new()));
                    let mut services = DiagnosticServices::new(journal).unwrap();
                    let mut sink = AutoPositiveSink { calls: Vec::new() };
                    let mut out = [0u8; 2048];
                    let mut count = out.len() as u64;
                    let _ = manager
                        .process_with_policy(
                            peer,
                            &mut policy,
                            &mut crypto,
                            &wire[..size as usize],
                            &mut out,
                            &mut count,
                            dayz_session::handshake::manager_windows::ManagerConsumers {
                                reply: &mut sink,
                                processed: &mut services,
                            },
                        )
                        .unwrap();
                    let (_, reply0) = sink.calls.pop().unwrap();
                    size = wire.len() as u64;
                    client
                        .process_state_one(
                            cid,
                            &mut dayz_transport::state_one_windows::WindowsStateOneBackend::new(
                                &client_rsa_provider,
                                &mut client_peers,
                            ),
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
                    let r1 = manager
                        .process_with_policy(
                            peer,
                            &mut policy,
                            &mut crypto,
                            &wire[..size as usize],
                            &mut out,
                            &mut count,
                            dayz_session::handshake::manager_windows::ManagerConsumers {
                                reply: &mut sink,
                                processed: &mut services,
                            },
                        )
                        .unwrap();
                    let (_, reply1) = sink
                        .calls
                        .pop()
                        .unwrap_or_else(|| panic!("no reply1: {r1:?}"));
                    if local_fallback_payload(&reply1).is_some() {
                        return None;
                    }
                    client
                        .process_state_three(cid, &reply1, &mut [], &mut 0, &mut None)
                        .unwrap();

                    // Enumeration/join probe (0xbbba1564) -> challenge token.
                    wire[..38].fill(0);
                    wire[..2].copy_from_slice(&36_u16.to_le_bytes());
                    wire[2] = 1;
                    wire[24..28].copy_from_slice(&0xbbba_1564_u32.to_le_bytes());
                    wire[28..32].copy_from_slice(b"DayZ");
                    let h0 = processed_output_hash(&wire[..36], 0);
                    wire[4..8].copy_from_slice(&h0.to_le_bytes());
                    wire[36..38].copy_from_slice(&[0x40, 36]);
                    let mut c0 = 38u64;
                    let wcap0 = wire.len() as u64;
                    client
                        .transform_local_output(cid, &mut wire, &mut c0, wcap0)
                        .unwrap();
                    if local_fallback_payload(&wire[..c0 as usize]).is_some() {
                        return None;
                    }
                    count = out.len() as u64;
                    let _ = manager
                        .process_with_policy(
                            peer,
                            &mut policy,
                            &mut crypto,
                            &wire[..c0 as usize],
                            &mut out,
                            &mut count,
                            dayz_session::handshake::manager_windows::ManagerConsumers {
                                reply: &mut sink,
                                processed: &mut services,
                            },
                        )
                        .unwrap();
                    let (_, chal_wire) = sink.calls.pop().unwrap();
                    let mut dec = [0u8; 256];
                    let mut used = dec.len() as u64;
                    client
                        .receive_local(server_addr, &chal_wire, &mut dec, &mut used)
                        .unwrap();
                    let challenge = u32::from_le_bytes(dec[28..32].try_into().unwrap());

                    // CCCA join request (0xccca5e62) -> PendingPlayer + auth_queue.waiting.
                    const CCCA_FRAME: usize = 24 + 0x105;
                    wire[..CCCA_FRAME].fill(0);
                    wire[..2].copy_from_slice(&(CCCA_FRAME as u16).to_le_bytes());
                    wire[2] = 1;
                    wire[24..28].copy_from_slice(&0xccca_5e62_u32.to_le_bytes());
                    wire[28..32].copy_from_slice(b"DayZ");
                    wire[24 + 0xe5..24 + 0xe9]
                        .copy_from_slice(&JOIN_COMPATIBILITY.minimum_word_e5.to_le_bytes());
                    wire[24 + 0xe9..24 + 0xed]
                        .copy_from_slice(&JOIN_COMPATIBILITY.maximum_word_e9.to_le_bytes());
                    wire[24 + 0xf5..24 + 0xf9]
                        .copy_from_slice(&JOIN_COMPATIBILITY.required_build.to_le_bytes());
                    wire[24 + 0xfb..24 + 0xff].copy_from_slice(&20_u32.to_le_bytes());
                    wire[24 + 0x101..CCCA_FRAME].copy_from_slice(&challenge.to_le_bytes());
                    let h1 = processed_output_hash(&wire[..CCCA_FRAME], 0);
                    wire[4..8].copy_from_slice(&h1.to_le_bytes());
                    wire[CCCA_FRAME..CCCA_FRAME + 2]
                        .copy_from_slice(&[0x40 | (CCCA_FRAME >> 8) as u8, CCCA_FRAME as u8]);
                    let mut c1 = (CCCA_FRAME + 2) as u64;
                    let wcap1 = wire.len() as u64;
                    client
                        .transform_local_output(cid, &mut wire, &mut c1, wcap1)
                        .unwrap();
                    if local_fallback_payload(&wire[..c1 as usize]).is_some() {
                        return None;
                    }
                    count = out.len() as u64;
                    let _ = manager
                        .process_with_policy(
                            peer,
                            &mut policy,
                            &mut crypto,
                            &wire[..c1 as usize],
                            &mut out,
                            &mut count,
                            dayz_session::handshake::manager_windows::ManagerConsumers {
                                reply: &mut sink,
                                processed: &mut services,
                            },
                        )
                        .unwrap();
                    let _ = sink.calls.pop().unwrap();
                    let _ = crypto;
                    Some((
                        peer,
                        server_addr,
                        manager,
                        policy,
                        services,
                        client,
                        cid,
                        server_peers,
                    ))
                })
                .expect("paired stage4 fixture");

        struct Stage4TestIo {
            rx: VecDeque<(SocketAddr, Vec<u8>)>,
            tx: Vec<(SocketAddr, Vec<u8>)>,
        }
        impl ReplySink for Stage4TestIo {
            type Error = &'static str;
            fn submit(
                &mut self,
                peer: SocketAddr,
                bytes: &[u8],
            ) -> Result<RawSendOutcome, Self::Error> {
                self.tx.push((peer, bytes.to_vec()));
                Ok(RawSendOutcome::Positive { bytes: bytes.len() })
            }
        }
        impl DatagramIo for Stage4TestIo {
            type ReceiveError = &'static str;
            fn receive(
                &mut self,
                buffer: &mut [u8; 2047],
            ) -> Result<DatagramPoll, Self::ReceiveError> {
                if let Some((peer, pkt)) = self.rx.pop_front() {
                    buffer[..pkt.len()].copy_from_slice(&pkt);
                    Ok(DatagramPoll::Received {
                        source: peer,
                        length: pkt.len(),
                    })
                } else {
                    Ok(DatagramPoll::WouldBlock)
                }
            }
        }

        let steam_id = 76561198000000033_u64;
        let aux = b"76561198000000033\0";
        let secret = b"STAGE4_RAW_TICKET_SECRET";
        let mut rec = Vec::new();
        rec.extend_from_slice(&(aux.len() as u32).to_le_bytes());
        rec.extend_from_slice(aux);
        rec.extend_from_slice(&(secret.len() as u32).to_le_bytes());
        rec.extend_from_slice(secret);
        let mut ticket_frag = Vec::new();
        ticket_frag.extend_from_slice(&0x0E55_B00B_u32.to_le_bytes());
        ticket_frag.extend_from_slice(&0u32.to_le_bytes());
        ticket_frag.extend_from_slice(&(rec.len() as u32).to_le_bytes());
        ticket_frag.extend_from_slice(&0xFFFF_FFFF_u32.to_le_bytes());
        ticket_frag.extend_from_slice(&rec);

        let mut sealed_ticket = vec![0u8; 24 + ticket_frag.len() + 2 + 40];
        let plen = 24 + ticket_frag.len();
        sealed_ticket[..2].copy_from_slice(&(plen as u16).to_le_bytes());
        sealed_ticket[2..4].copy_from_slice(&0x4001u16.to_le_bytes());
        sealed_ticket[8..12].copy_from_slice(&2u32.to_le_bytes());
        sealed_ticket[12..16].copy_from_slice(&1u32.to_le_bytes());
        sealed_ticket[24..plen].copy_from_slice(&ticket_frag);
        let h = processed_output_hash(&sealed_ticket[..plen], 0);
        sealed_ticket[4..8].copy_from_slice(&h.to_le_bytes());
        sealed_ticket[plen..plen + 2].copy_from_slice(&[0x40 | (plen >> 8) as u8, plen as u8]);
        let mut sc = (plen + 2) as u64;
        let scap = sealed_ticket.len() as u64;
        assert_eq!(
            client.transform_local_output(client_id, &mut sealed_ticket, &mut sc, scap),
            Ok(0)
        );
        sealed_ticket.truncate(sc as usize);

        let mut io = Stage4TestIo {
            rx: VecDeque::new(),
            tx: Vec::new(),
        };
        io.rx.push_back((source, sealed_ticket));

        let mut input = ServerInputRuntime::new(io, manager, policy, services);
        assert!(input.process_auth_queue().unwrap().is_some());
        let (session, _) = input
            .send_pending_player_login(0x0140_0001_0000_0042, false)
            .unwrap()
            .unwrap();
        let mut crypto = WindowsHandshakeCrypto::new(&rsa, &rsa_provider, &mut peers);
        let poll_res = input.poll(&mut crypto).unwrap();
        let (_, Some(Ok(outcome))) = poll_res.unwrap().into_parts() else {
            panic!("expected AuthTicketComplete outcome");
        };
        assert!(matches!(
            outcome.disposition,
            OutputDisposition::AuthTicketComplete { .. }
        ));

        let journal = Rc::new(RefCell::new(Vec::new()));
        let mut ci = CreateIdentityMessage {
            dpnid: 3,
            playerid: 3,
            steam_id: if steam_first { steam_id } else { 0 },
            steam_session_ticket: ZeroizingTicket::new(secret.to_vec()),
            id: "uid-33".into(),
            plain_id: "uid-33".into(),
            name: "Survivor33".into(),
            plain_name: "Survivor33".into(),
            face: "Face01".into(),
            speaker: "Male01".into(),
            pitch: 1.0,
            fullname: "Survivor33".into(),
            files_count: 10,
            client_state: 3,
            version: 130,
            build: 164484,
        };
        if steam_first {
            // Steam validation approves -> AwaitingContent; CreateIdentity hasn't arrived yet.
            apply_steam_validation_and_advance(steam_id, 0, &mut input, &mut coord, &journal);
            assert!(!input.is_session_admitted(session));
            coord.handle_game_message(
                &mut input,
                session,
                source,
                &ci.encode().unwrap(),
                &journal,
            );
        } else {
            // CreateIdentity arrives BEFORE Steam callback (live DayZ_x64 order).
            coord.handle_game_message(
                &mut input,
                session,
                source,
                &ci.encode().unwrap(),
                &journal,
            );
            assert!(!input.is_session_admitted(session));
            apply_steam_validation_and_advance(steam_id, 0, &mut input, &mut coord, &journal);
            ci.steam_id = steam_id;
        }
        assert!(
            input.is_session_admitted(session),
            "session {session:?} not admitted; journal={}",
            serde_json::to_string(&*journal.borrow()).unwrap()
        );
        assert!(
            journal
                .borrow()
                .iter()
                .any(|e| e.stage == "stage4_identity_echo_sent"),
            "expected stage4_identity_echo_sent (steam_first={steam_first})"
        );

        // Malformed payload logs only first_eid + error variant without leaking raw bytes.
        coord.handle_game_message(&mut input, session, source, &[0x0A, 0x01], &journal);

        // ChatMessage(12) noise is ignored without blocking.
        let chat = ChatMessage {
            channel: 4,
            quality: 1.0,
            sender: "Survivor33".into(),
            text: "noise".into(),
        };
        coord.handle_game_message(
            &mut input,
            session,
            source,
            &chat.encode().unwrap(),
            &journal,
        );

        // ClientState(4..=6) -> MissionHeader(20) + MissionParams(68) + ServerState(3)
        // + ClientState(7) + ServerTime(85) + LoginStatus(138) + LoginTime(136) + LoginPreload(137).
        for s in [4, 5, 6] {
            coord.handle_game_message(
                &mut input,
                session,
                source,
                &ClientStateMessage { client_state: s }.encode(),
                &journal,
            );
        }
        assert_eq!(coord.server_state, 3);

        // Client receives ClientState(7) + LoginPreload(137) -> sends ClientState(7) + LoginData(135).
        coord.handle_game_message(
            &mut input,
            session,
            source,
            &ClientStateMessage { client_state: 7 }.encode(),
            &journal,
        );
        coord.handle_game_message(
            &mut input,
            session,
            source,
            &LoginDataMessage {
                params: vec![1, 2, 3],
            }
            .encode()
            .unwrap(),
            &journal,
        );
        assert_eq!(coord.server_state, 4);

        // ClientState(9) -> PlayerClientState(6, 9) + ServerTime(85) + ServerState(4) + stage5_in_game.
        // ClientState(10) -> backward-compatible PlayerClientState(6, 10) while keeping ServerState(4).
        for s in [9, 10] {
            coord.handle_game_message(
                &mut input,
                session,
                source,
                &ClientStateMessage { client_state: s }.encode(),
                &journal,
            );
        }
        assert_eq!(coord.server_state, 4);

        let stages: Vec<&str> = journal.borrow().iter().map(|e| e.stage).collect();
        for expected in [
            "create_identity_received",
            "content_verdict_evaluated",
            "stage4_identity_echo_sent",
            "game_message_ignored",
            "client_state_changed",
            "mission_header_sent",
            "server_time_sent",
            "login_preload_sent",
            "login_data_received",
            "stage5_player_spawned",
            "client_entered_world",
        ] {
            assert!(
                stages.contains(&expected),
                "missing stage {expected} in {stages:?}"
            );
        }
        let serialized = serde_json::to_string(&*journal.borrow()).unwrap();
        assert!(!serialized.contains("STAGE4_RAW_TICKET_SECRET"));

        // Verify client decrypts all outbound Stage 4/5 packets in exact wire order:
        // [0..3] CreateIdentity(10) echo, ServerState(2), MissionHeader(20), MissionParams(68),
        // [4..9] ServerState(3), ClientState(7), ServerTime(85), LoginStatus(138), LoginTime(136), LoginPreload(137),
        // [10..14] ServerState(4), ClientState(8), CreateDayZPlayer(52), UpdatePerson(51, remotePlayer=3), SelectPlayer(21),
        // [15..17] PlayerClientState(6, 9), ServerTime(85), ServerState(4),
        // [18] Coalesced starting gear CreateEntityAi(44) flushed immediately on world entry,
        // [19] PlayerClientState(6, 10).
        let gear_count = dayz_enforce::mission_server::default_alpha_starting_descriptors().len();
        let player_net_id = coord.sessions.get(&session).unwrap().world_net_id.unwrap();
        let direct_children = coord.world_runtime.registry().children_of(player_net_id);
        let descendant_count: usize = direct_children.len()
            + direct_children
                .iter()
                .map(|c| coord.world_runtime.registry().children_of(*c).len())
                .sum::<usize>();
        assert_eq!(descendant_count, gear_count);
        let (io, _, _, _, _) = input.into_parts();
        assert_eq!(io.tx.len(), 4 + 20);
        let mut dec = [0u8; 2048];
        let mut decrypt_stage4 = |idx: usize| -> Vec<u8> {
            let (_, wire) = &io.tx[4 + idx];
            let mut used = dec.len() as u64;
            assert_eq!(
                client
                    .receive_local(server_addr, wire, &mut dec, &mut used)
                    .unwrap()
                    .local
                    .status,
                0
            );
            dec[24..used as usize].to_vec()
        };
        assert_eq!(CreateIdentityMessage::decode(&decrypt_stage4(0)), Ok(ci));
        assert_eq!(
            ServerStateMessage::decode(&decrypt_stage4(1)),
            Ok(ServerStateMessage { server_state: 2 })
        );
        assert_eq!(
            MissionHeaderMessage::decode(&decrypt_stage4(2)),
            Ok(MissionHeaderMessage::minimal_chernarus_plus())
        );
        assert_eq!(
            MissionParamsMessage::decode(&decrypt_stage4(3)),
            Ok(MissionParamsMessage::default())
        );
        assert_eq!(
            ServerStateMessage::decode(&decrypt_stage4(4)),
            Ok(ServerStateMessage { server_state: 3 })
        );
        assert_eq!(
            ClientStateMessage::decode(&decrypt_stage4(5)),
            Ok(ClientStateMessage { client_state: 7 })
        );
        assert!(ServerTimeMessage::decode(&decrypt_stage4(6)).unwrap().initial);
        assert_eq!(
            LoginStatusMessage::decode(&decrypt_stage4(7)),
            Ok(LoginStatusMessage {
                status: 0,
                data: String::new(),
            })
        );
        assert_eq!(
            LoginTimeMessage::decode(&decrypt_stage4(8)),
            Ok(LoginTimeMessage {
                dpid: 3,
                login_time: 0,
                status: 0,
                data: String::new(),
            })
        );
        let preload = LoginPreloadMessage::decode(&decrypt_stage4(9)).unwrap();
        assert_eq!(preload.dpid, 3);
        assert!((preload.position[1] - 18.25).abs() < 1e-4);
        assert_eq!(preload.server_version, "1.30.164484.93");
        assert_eq!(
            ServerStateMessage::decode(&decrypt_stage4(10)),
            Ok(ServerStateMessage { server_state: 4 })
        );
        assert_eq!(
            ClientStateMessage::decode(&decrypt_stage4(11)),
            Ok(ClientStateMessage { client_state: 8 })
        );
        let create_player_pkt = decrypt_stage4(12);
        let decoded_owner_update =
            dayz_world::replication_wire::ReplicationMessage::decode_framed(&decrypt_stage4(13))
                .unwrap();
        let select_player_pkt = decrypt_stage4(14);
        let decoded_create =
            dayz_world::replication_wire::ReplicationMessage::decode_framed(&create_player_pkt)
                .unwrap();
        let dayz_world::replication_wire::ReplicationMessage::CreateDayZPlayer(cp) = decoded_create
        else {
            panic!("expected CreateDayZPlayer(52)");
        };
        assert!(cp.vehicle.object_id >= 2);
        assert_eq!(cp.vehicle.entity_type.as_deref(), Some("SurvivorM_Mirek"));
        assert!((cp.vehicle.creation_position.unwrap()[1] - 18.25).abs() < 1e-4);
        let dayz_world::replication_wire::ReplicationMessage::UpdatePerson(owner_up) =
            decoded_owner_update
        else {
            panic!("expected UpdatePerson(51)");
        };
        assert_eq!(owner_up.vehicle.object_id, cp.vehicle.object_id);
        assert_eq!(owner_up.remote_player, Some(3));
        let decoded_select =
            dayz_world::replication_wire::ReplicationMessage::decode_framed(&select_player_pkt)
                .unwrap();
        assert_eq!(
            decoded_select,
            dayz_world::replication_wire::ReplicationMessage::SelectPlayer(
                dayz_world::replication_wire::SelectPlayerMsg {
                    id: cp.vehicle.object_id,
                }
            )
        );
        assert_eq!(
            dayz_session::handshake::post_ccca_wire::PlayerClientStateMessage::decode(
                &decrypt_stage4(15)
            ),
            Ok(dayz_session::handshake::post_ccca_wire::PlayerClientStateMessage {
                dpnid: 3,
                client_state: 9,
            })
        );
        assert!(ServerTimeMessage::decode(&decrypt_stage4(16)).unwrap().initial);
        assert_eq!(
            ServerStateMessage::decode(&decrypt_stage4(17)),
            Ok(ServerStateMessage { server_state: 4 })
        );
        let entry_gear_msgs =
            dayz_world::replication_wire::decode_message_packet(&decrypt_stage4(18)).unwrap();
        let entry_gear_creates = entry_gear_msgs
            .iter()
            .filter(|m| matches!(m, dayz_world::replication_wire::ReplicationMessage::CreateEntityAi(_)))
            .count();
        assert_eq!(entry_gear_creates, gear_count);
        assert_eq!(
            dayz_session::handshake::post_ccca_wire::PlayerClientStateMessage::decode(
                &decrypt_stage4(19)
            ),
            Ok(dayz_session::handshake::post_ccca_wire::PlayerClientStateMessage {
                dpnid: 3,
                client_state: 10,
            })
        );
    }
}

#[test]
fn stage5_world_rpcs_persistence_and_sigver_fail_closed() {
    use super::dedicated::build_a2s_info_bytes;
    use dayz_config::{beta_config::DedicatedServerConfig, cli_compat::DedicatedCliArgs};
    use dayz_enforce::{
        gameplay_rpc::{BuildingState, DoorState},
        mission_server::Vec3,
        storage_file::FilePlayersDb,
    };
    use dayz_pbo::wire_structured::{HackedDataMessage, StructuredPboMessage};
    use dayz_session::handshake::post_ccca_wire::{
        ClientStateMessage, CreateIdentityMessage, LoginDataMessage, LogoutRequestMessage,
        LogoutResponseMessage, ZeroizingTicket,
    };
    use dayz_transport::{
        local_receive::local_fallback_payload, processed_hash::processed_output_hash,
    };
    use dayz_world::replication_wire::{
        InputU8Sample, InteractBuildingMsg, NetworkInputChunk, NetworkInputData,
        ReplicationMessage, ScriptRpcMsg, UpdateNetworkInputActionsMsg,
    };
    use std::collections::VecDeque;

    let root = diagnostic_report_case();
    std::fs::create_dir_all(root.join("dta")).unwrap();
    std::fs::create_dir_all(root.join("addons")).unwrap();
    std::fs::create_dir_all(root.join("mpmissions/dayzOffline.chernarusplus")).unwrap();
    let persistence_dir = root.join("storage_1");
    let mut fake_pbo = vec![b'P', b'B', b'O', 0x00];
    fake_pbo.extend_from_slice(&[0x33; 20]);
    std::fs::write(root.join("dta/bin.pbo"), &fake_pbo).unwrap();
    std::fs::write(root.join("addons/worlds_chernarusplus.pbo"), &fake_pbo).unwrap();

    let server_cfg = r#"
hostname = "Wave5 Beta Unit";
maxPlayers = 16;
verifySignatures = 0;
instanceId = 1;
class Missions {
    class DayZ {
        template = "dayzOffline.chernarusplus";
    };
};
"#;
    let types_xml = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<types>
  <type name="Apple">
    <nominal>10</nominal>
    <lifetime>1800</lifetime>
    <restock>0</restock>
    <min>5</min>
    <quantmin>-1</quantmin>
    <quantmax>-1</quantmax>
    <cost>100</cost>
    <flags count_in_cargo="0" count_in_hoarder="0" count_in_map="1" count_in_player="0" crafted="0" deloot="0"/>
    <category name="food"/>
    <usage name="Town"/>
    <usage name="Coast"/>
  </type>
</types>"#;
    let cli = DedicatedCliArgs {
        port: Some(29402),
        persistence_dir: Some(persistence_dir.clone()),
        steam_auth: true,
        verify_signatures: Some(0),
        ..Default::default()
    };
    let cfg = DedicatedServerConfig::from_raw_texts(
        server_cfg,
        cli,
        root.join("mpmissions"),
        types_xml,
        FALLBACK_CHERNARUS_SPAWN_XML,
    )
    .unwrap();

    // Verify dynamic A2S_INFO serialization.
    let info_wire = build_a2s_info_bytes(&cfg, 3, Some(9007199254740993), true, super::dedicated::listing_tags(&cfg, (12, 0), false)).unwrap();
    let dayz_query::Reply::Info(decoded_info) = dayz_query::decode_reply(&info_wire).unwrap() else {
        panic!("expected INFO");
    };
    assert_eq!(decoded_info.name, "Wave5 Beta Unit");
    assert_eq!(decoded_info.game, "");
    assert_eq!(decoded_info.version, "1.30.164484");
    assert_eq!(decoded_info.players, 3);
    assert_eq!(decoded_info.max_players, 16);
    assert!(decoded_info.secure);
    let extra = decoded_info.extra.unwrap();
    assert_eq!(extra.game_port, Some(29402));
    let kw = extra.keywords.as_deref().unwrap();
    assert!(!kw.contains("battleye"), "unexpected 'battleye' tag in '{kw}'");
    for expected in [
        "external",
        "privHive",
        "allowedFilePatching",
        "shard000001",
        "lqs0",
        "etm",
        "entm",
        ":",
    ] {
        assert!(kw.contains(expected), "missing '{expected}' in '{kw}'");
    }

    let db = FilePlayersDb::open(&persistence_dir).unwrap();
    let mut coord = Stage4Coordinator::from_dedicated_config(&cfg, Some(&root), db);
    assert!(coord.world_runtime.registry().active_count() > 0);

    // Fail-closed check when sig_ver_required == 2 without manifest.
    let mut strict_coord = Stage4Coordinator::new(
        coord.pbo_engine.clone(),
        PlayerSpawnPointsConfig::parse(FALLBACK_CHERNARUS_SPAWN_XML).unwrap(),
        None,
    );
    strict_coord.sig_ver_required = 2;
    assert_eq!(
        strict_coord.evaluate_content_verdict(None).0,
        ContentVerdict::Rejected { code: 0x71 }
    );

    // Build paired transport fixture to drive Stage 4->5 into real FilePlayersDb + GameplayRpcHandler.
    let rsa_provider = RsaBindingProvider::new(1).unwrap();
    let client_rsa_provider = RsaBindingProvider::new(1).unwrap();
    let (mut left, mut right) = (None, None);
    assert_eq!(rsa_provider.provision(&mut left, &mut right), 0);
    let rsa = right.unwrap();

    struct AutoSink {
        calls: Vec<(SocketAddr, Vec<u8>)>,
    }
    impl ReplySink for AutoSink {
        type Error = &'static str;
        fn submit(&mut self, peer: SocketAddr, bytes: &[u8]) -> Result<RawSendOutcome, Self::Error> {
            self.calls.push((peer, bytes.to_vec()));
            Ok(RawSendOutcome::Positive { bytes: bytes.len() })
        }
    }

    let (source, server_addr, manager, policy, services, mut client, client_id, mut peers) = (0..32)
        .find_map(|_| {
            let peer = SocketAddr::new(Ipv4Addr::LOCALHOST.into(), 29405);
            let server_addr = SocketAddr::new(Ipv4Addr::LOCALHOST.into(), 29402);
            let mut server_peers = PeerKeyProvider::new(2, HashMode::Ephemeral).unwrap();
            let mut client_peers = PeerKeyProvider::new(1, HashMode::Ephemeral).unwrap();
            let mut crypto = WindowsHandshakeCrypto::new(&rsa, &rsa_provider, &mut server_peers);
            let mut client = HandshakeOwner::new(1, 1).unwrap();
            let mut wire = [0u8; 2048];
            let mut size = wire.len() as u64;
            let cid = client
                .start_state_one(
                    dayz_session::handshake::NewStateOne {
                        source: server_addr,
                        pending: PendingSelector(0),
                        metadata: RecordMetadata {
                            association: 1,
                            route: [0; 8],
                            auxiliary: [0; 8],
                        },
                    },
                    &mut dayz_transport::state_one_windows::WindowsStateOneBackend::new(
                        &client_rsa_provider,
                        &mut client_peers,
                    ),
                    &[],
                    &mut wire,
                    &mut size,
                    &mut None,
                )
                .unwrap()
                .session
                .unwrap();
            let mut manager = WindowsInputManager::new(
                HandshakeOwner::new(2, 2).unwrap(),
                OuterAssociations::new(256, 2).unwrap(),
                ManagerControl {
                    state: 0,
                    flag: false,
                    timer_bits: 0,
                },
                ControlValues {
                    client: 0,
                    server: 0,
                },
                OwnedControlEvent::new(false, false).unwrap(),
            );
            manager.set_steam_auth_enabled(true);
            let mut policy = LocalTransportAdmission::default();
            let mut services = DiagnosticServices::new(Rc::new(RefCell::new(Vec::new()))).unwrap();
            let mut sink = AutoSink { calls: Vec::new() };
            let mut out = [0u8; 2048];
            let mut count = out.len() as u64;
            let _ = manager
                .process_with_policy(
                    peer,
                    &mut policy,
                    &mut crypto,
                    &wire[..size as usize],
                    &mut out,
                    &mut count,
                    dayz_session::handshake::manager_windows::ManagerConsumers {
                        reply: &mut sink,
                        processed: &mut services,
                    },
                )
                .unwrap();
            let (_, reply0) = sink.calls.pop().unwrap();
            size = wire.len() as u64;
            client
                .process_state_one(
                    cid,
                    &mut dayz_transport::state_one_windows::WindowsStateOneBackend::new(
                        &client_rsa_provider,
                        &mut client_peers,
                    ),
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
                .process_with_policy(
                    peer,
                    &mut policy,
                    &mut crypto,
                    &wire[..size as usize],
                    &mut out,
                    &mut count,
                    dayz_session::handshake::manager_windows::ManagerConsumers {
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
                .process_state_three(cid, &reply1, &mut [], &mut 0, &mut None)
                .unwrap();

            wire[..38].fill(0);
            wire[..2].copy_from_slice(&36_u16.to_le_bytes());
            wire[2] = 1;
            wire[24..28].copy_from_slice(&0xbbba_1564_u32.to_le_bytes());
            wire[28..32].copy_from_slice(b"DayZ");
            let h0 = processed_output_hash(&wire[..36], 0);
            wire[4..8].copy_from_slice(&h0.to_le_bytes());
            wire[36..38].copy_from_slice(&[0x40, 36]);
            let mut c0 = 38u64;
            let wcap0 = wire.len() as u64;
            client
                .transform_local_output(cid, &mut wire, &mut c0, wcap0)
                .unwrap();
            if local_fallback_payload(&wire[..c0 as usize]).is_some() {
                return None;
            }
            count = out.len() as u64;
            let _ = manager
                .process_with_policy(
                    peer,
                    &mut policy,
                    &mut crypto,
                    &wire[..c0 as usize],
                    &mut out,
                    &mut count,
                    dayz_session::handshake::manager_windows::ManagerConsumers {
                        reply: &mut sink,
                        processed: &mut services,
                    },
                )
                .unwrap();
            let (_, chal_wire) = sink.calls.pop().unwrap();
            let mut dec = [0u8; 256];
            let mut used = dec.len() as u64;
            client
                .receive_local(server_addr, &chal_wire, &mut dec, &mut used)
                .unwrap();
            let challenge = u32::from_le_bytes(dec[28..32].try_into().unwrap());

            const CCCA_FRAME: usize = 24 + 0x105;
            wire[..CCCA_FRAME].fill(0);
            wire[..2].copy_from_slice(&(CCCA_FRAME as u16).to_le_bytes());
            wire[2] = 1;
            wire[24..28].copy_from_slice(&0xccca_5e62_u32.to_le_bytes());
            wire[28..32].copy_from_slice(b"DayZ");
            wire[24 + 0xe5..24 + 0xe9]
                .copy_from_slice(&JOIN_COMPATIBILITY.minimum_word_e5.to_le_bytes());
            wire[24 + 0xe9..24 + 0xed]
                .copy_from_slice(&JOIN_COMPATIBILITY.maximum_word_e9.to_le_bytes());
            wire[24 + 0xf5..24 + 0xf9]
                .copy_from_slice(&JOIN_COMPATIBILITY.required_build.to_le_bytes());
            wire[24 + 0xfb..24 + 0xff].copy_from_slice(&20_u32.to_le_bytes());
            wire[24 + 0x101..CCCA_FRAME].copy_from_slice(&challenge.to_le_bytes());
            let h1 = processed_output_hash(&wire[..CCCA_FRAME], 0);
            wire[4..8].copy_from_slice(&h1.to_le_bytes());
            wire[CCCA_FRAME..CCCA_FRAME + 2]
                .copy_from_slice(&[0x40 | (CCCA_FRAME >> 8) as u8, CCCA_FRAME as u8]);
            let mut c1 = (CCCA_FRAME + 2) as u64;
            let wcap1 = wire.len() as u64;
            client
                .transform_local_output(cid, &mut wire, &mut c1, wcap1)
                .unwrap();
            if local_fallback_payload(&wire[..c1 as usize]).is_some() {
                return None;
            }
            count = out.len() as u64;
            let _ = manager
                .process_with_policy(
                    peer,
                    &mut policy,
                    &mut crypto,
                    &wire[..c1 as usize],
                    &mut out,
                    &mut count,
                    dayz_session::handshake::manager_windows::ManagerConsumers {
                        reply: &mut sink,
                        processed: &mut services,
                    },
                )
                .unwrap();
            let _ = sink.calls.pop().unwrap();
            Some((peer, server_addr, manager, policy, services, client, cid, server_peers))
        })
        .expect("stage5 fixture");

    struct TestIo {
        rx: VecDeque<(SocketAddr, Vec<u8>)>,
        tx: Vec<(SocketAddr, Vec<u8>)>,
    }
    impl ReplySink for TestIo {
        type Error = &'static str;
        fn submit(&mut self, peer: SocketAddr, bytes: &[u8]) -> Result<RawSendOutcome, Self::Error> {
            self.tx.push((peer, bytes.to_vec()));
            Ok(RawSendOutcome::Positive { bytes: bytes.len() })
        }
    }
    impl DatagramIo for TestIo {
        type ReceiveError = &'static str;
        fn receive(&mut self, buf: &mut [u8; 2047]) -> Result<DatagramPoll, Self::ReceiveError> {
            if let Some((peer, pkt)) = self.rx.pop_front() {
                buf[..pkt.len()].copy_from_slice(&pkt);
                Ok(DatagramPoll::Received {
                    source: peer,
                    length: pkt.len(),
                })
            } else {
                Ok(DatagramPoll::WouldBlock)
            }
        }
    }

    let steam_id = 76561198000000099_u64;
    let aux = b"76561198000000099\0";
    let secret = b"STAGE5_TICKET_SECRET";
    let mut rec = Vec::new();
    rec.extend_from_slice(&(aux.len() as u32).to_le_bytes());
    rec.extend_from_slice(aux);
    rec.extend_from_slice(&(secret.len() as u32).to_le_bytes());
    rec.extend_from_slice(secret);
    let mut ticket_frag = Vec::new();
    ticket_frag.extend_from_slice(&0x0E55_B00B_u32.to_le_bytes());
    ticket_frag.extend_from_slice(&0u32.to_le_bytes());
    ticket_frag.extend_from_slice(&(rec.len() as u32).to_le_bytes());
    ticket_frag.extend_from_slice(&0xFFFF_FFFF_u32.to_le_bytes());
    ticket_frag.extend_from_slice(&rec);

    let mut sealed_ticket = vec![0u8; 24 + ticket_frag.len() + 2 + 40];
    let plen = 24 + ticket_frag.len();
    sealed_ticket[..2].copy_from_slice(&(plen as u16).to_le_bytes());
    sealed_ticket[2..4].copy_from_slice(&0x4001u16.to_le_bytes());
    sealed_ticket[8..12].copy_from_slice(&2u32.to_le_bytes());
    sealed_ticket[12..16].copy_from_slice(&1u32.to_le_bytes());
    sealed_ticket[24..plen].copy_from_slice(&ticket_frag);
    let h = processed_output_hash(&sealed_ticket[..plen], 0);
    sealed_ticket[4..8].copy_from_slice(&h.to_le_bytes());
    sealed_ticket[plen..plen + 2].copy_from_slice(&[0x40 | (plen >> 8) as u8, plen as u8]);
    let mut sc = (plen + 2) as u64;
    let scap = sealed_ticket.len() as u64;
    client
        .transform_local_output(client_id, &mut sealed_ticket, &mut sc, scap)
        .unwrap();
    sealed_ticket.truncate(sc as usize);

    let mut io = TestIo {
        rx: VecDeque::new(),
        tx: Vec::new(),
    };
    io.rx.push_back((source, sealed_ticket));

    let mut input = ServerInputRuntime::new(io, manager, policy, services);
    assert!(input.process_auth_queue().unwrap().is_some());
    let (session, _) = input
        .send_pending_player_login(0x0140_0001_0000_0042, true)
        .unwrap()
        .unwrap();
    let mut crypto = WindowsHandshakeCrypto::new(&rsa, &rsa_provider, &mut peers);
    let _ = input.poll(&mut crypto).unwrap();

    let journal = Rc::new(RefCell::new(Vec::new()));
    let ci = CreateIdentityMessage {
        dpnid: 3,
        playerid: 3,
        steam_id: 0,
        steam_session_ticket: ZeroizingTicket::new(secret.to_vec()),
        id: "uid-99".into(),
        plain_id: "uid-99".into(),
        name: "Survivor99".into(),
        plain_name: "Survivor99".into(),
        face: "Face01".into(),
        speaker: "Male01".into(),
        pitch: 1.0,
        fullname: "Survivor99".into(),
        files_count: 10,
        client_state: 3,
        version: 130,
        build: 164484,
    };
    coord.handle_game_message(&mut input, session, source, &ci.encode().unwrap(), &journal);
    apply_steam_validation_and_advance(steam_id, 0, &mut input, &mut coord, &journal);
    assert!(input.is_session_admitted(session));

    for s in [4, 5, 6] {
        coord.handle_game_message(
            &mut input,
            session,
            source,
            &ClientStateMessage { client_state: s }.encode(),
            &journal,
        );
    }
    coord.handle_game_message(
        &mut input,
        session,
        source,
        &LoginDataMessage { params: vec![1] }.encode().unwrap(),
        &journal,
    );
    for s in [9, 10] {
        coord.handle_game_message(
            &mut input,
            session,
            source,
            &ClientStateMessage { client_state: s }.encode(),
            &journal,
        );
    }

    let before_pos = coord.enforce_mission.player_sim("uid-99").unwrap().position;
    let move_msg = ReplicationMessage::UpdateNetworkInputActions(UpdateNetworkInputActionsMsg {
        input_data: NetworkInputData {
            frame_or_timestamp: 1,
            chunks: vec![NetworkInputChunk {
                chunk_id: 1,
                bit_001: Some(vec![InputU8Sample::from_unit_f32(0, 1.0)]),
                ..Default::default()
            }],
        },
        latest_move: Vec::new(),
    })
    .encode_framed()
    .unwrap();
    coord.handle_game_message(&mut input, session, source, &move_msg, &journal);
    let after_pos = coord.enforce_mission.player_sim("uid-99").unwrap().position;
    assert_ne!(before_pos, after_pos);

    // Register building at player's current position and toggle door 0 via InteractBuilding(100).
    coord.gameplay_rpc.register_building(BuildingState::new(
        500,
        Vec3::new(after_pos.x, after_pos.y, after_pos.z),
        2,
    ));
    let interact = ReplicationMessage::InteractBuilding(InteractBuildingMsg {
        building: 500,
        door: 0,
    })
    .encode_framed()
    .unwrap();
    coord.handle_game_message(&mut input, session, source, &interact, &journal);
    assert_eq!(
        coord.gameplay_rpc.building(500).unwrap().door_state(0),
        DoorState::Open
    );

    // Allowlisted ScriptRPC(101) vs unknown ScriptRPC(101).
    let rpc_ok = ReplicationMessage::ScriptRPC(ScriptRpcMsg {
        rpc_type: 1,
        rpc_target: 0,
        rpc_params: vec![1, 2, 3],
    })
    .encode_framed()
    .unwrap();
    let rpc_drop = ReplicationMessage::ScriptRPC(ScriptRpcMsg {
        rpc_type: 9999,
        rpc_target: 0,
        rpc_params: vec![1, 2, 3],
    })
    .encode_framed()
    .unwrap();
    coord.handle_game_message(&mut input, session, source, &rpc_ok, &journal);
    coord.handle_game_message(&mut input, session, source, &rpc_drop, &journal);
    let telem = coord.gameplay_rpc.telemetry();
    assert_eq!(telem.script_rpc_dispatched, 1);
    assert_eq!(telem.script_rpc_dropped_unknown, 1);

    // LogoutRequest(132) initiate (1) -> LogoutResponse(133, 15), then cancel (0) -> LogoutResponse(133, -1).
    let tx_before_logout = input.into_parts();
    let mut input = ServerInputRuntime::new(tx_before_logout.0, tx_before_logout.1, tx_before_logout.2, tx_before_logout.3);
    coord.handle_game_message(
        &mut input,
        session,
        source,
        &LogoutRequestMessage { logout_type: 1 }.encode(),
        &journal,
    );
    coord.handle_game_message(
        &mut input,
        session,
        source,
        &LogoutRequestMessage { logout_type: 0 }.encode(),
        &journal,
    );
    let (io, _, _, _, _) = input.into_parts();
    let mut dec = [0u8; 2048];
    let n = io.tx.len();
    let mut decode_last = |offset: usize| -> LogoutResponseMessage {
        let mut used = dec.len() as u64;
        client
            .receive_local(server_addr, &io.tx[n - offset].1, &mut dec, &mut used)
            .unwrap();
        LogoutResponseMessage::decode(&dec[24..used as usize]).unwrap()
    };
    assert_eq!(decode_last(2), LogoutResponseMessage { time: 15 });
    assert_eq!(decode_last(1), LogoutResponseMessage { time: -1 });

    // Flush persistence to storage_1/players.bin and verify reload from disk.
    coord.flush_persistence_on_shutdown();
    let bin_path = persistence_dir.join("players.bin");
    assert!(bin_path.is_file());
    let reopened = FilePlayersDb::open(&persistence_dir).unwrap();
    let row = reopened.row_by_uid("uid-99").unwrap().expect("persisted uid-99");
    assert!(row.alive);
    assert!(row.data.is_some());

    // HackedData(79) revokes session fail-closed even when sig_ver_required == 0.
    let hacked = StructuredPboMessage::HackedData(HackedDataMessage {
        hack_type: 1,
        filename: "cheat.pbo".to_owned(),
    })
    .encode()
    .unwrap();
    let mut input2 = ServerInputRuntime::new(
        TestIo {
            rx: VecDeque::new(),
            tx: Vec::new(),
        },
        WindowsInputManager::new(
            HandshakeOwner::new(2, 2).unwrap(),
            OuterAssociations::new(256, 2).unwrap(),
            ManagerControl {
                state: 0,
                flag: false,
                timer_bits: 0,
            },
            ControlValues {
                client: 0,
                server: 0,
            },
            OwnedControlEvent::new(false, false).unwrap(),
        ),
        LocalTransportAdmission::default(),
        DiagnosticServices::new(Rc::new(RefCell::new(Vec::new()))).unwrap(),
    );
    coord.handle_game_message(&mut input2, session, source, &hacked, &journal);
    assert!(
        journal
            .borrow()
            .iter()
            .any(|e| e.stage == "pbo_session_rejected")
    );
}

type TxLog = Rc<RefCell<Vec<(SocketAddr, Vec<u8>)>>>;
type MultiRuntime = ServerInputRuntime<
    MultiTestIo,
    OwnedControlEvent,
    LocalTransportAdmission,
    DiagnosticServices,
>;

struct MultiTestIo {
    rx: std::collections::VecDeque<(SocketAddr, Vec<u8>)>,
    tx: TxLog,
}

impl ReplySink for MultiTestIo {
    type Error = &'static str;
    fn submit(&mut self, peer: SocketAddr, bytes: &[u8]) -> Result<RawSendOutcome, Self::Error> {
        self.tx.borrow_mut().push((peer, bytes.to_vec()));
        Ok(RawSendOutcome::Positive { bytes: bytes.len() })
    }
}

impl DatagramIo for MultiTestIo {
    type ReceiveError = &'static str;
    fn receive(&mut self, buf: &mut [u8; 2047]) -> Result<DatagramPoll, Self::ReceiveError> {
        if let Some((peer, pkt)) = self.rx.pop_front() {
            buf[..pkt.len()].copy_from_slice(&pkt);
            Ok(DatagramPoll::Received {
                source: peer,
                length: pkt.len(),
            })
        } else {
            Ok(DatagramPoll::WouldBlock)
        }
    }
}

struct PairedMultiPeer {
    source: SocketAddr,
    client: HandshakeOwner<dayz_transport::peer_keys_windows::OwnedPeerKey>,
    client_sid: dayz_session::SessionId,
    session: dayz_session::SessionId,
    steam_id: u64,
    dpnid: i32,
    uid: String,
    name: String,
}

struct PairedMultiPeersHarness {
    server_addr: SocketAddr,
    input: MultiRuntime,
    server_peers: PeerKeyProvider,
    rsa_provider: RsaBindingProvider,
    rsa: Rc<dayz_transport::rsa_public_windows::OwnedRsaKeyPair>,
    tx_log: TxLog,
    paired: Vec<PairedMultiPeer>,
}

fn spawn_paired_multi_peers(
    count: usize,
    base_port: u16,
    coord: &mut super::stage4::Stage4Coordinator,
    journal: &super::journal::Journal,
) -> (
    SocketAddr,
    MultiRuntime,
    PeerKeyProvider,
    TxLog,
    Vec<PairedMultiPeer>,
) {
    let h = spawn_paired_multi_peers_with_options_full(count, base_port, coord, journal, false);
    (h.server_addr, h.input, h.server_peers, h.tx_log, h.paired)
}

fn spawn_paired_multi_peers_with_options(
    count: usize,
    base_port: u16,
    coord: &mut super::stage4::Stage4Coordinator,
    journal: &super::journal::Journal,
    tick_before_state10: bool,
) -> (
    SocketAddr,
    MultiRuntime,
    PeerKeyProvider,
    TxLog,
    Vec<PairedMultiPeer>,
) {
    let h = spawn_paired_multi_peers_with_options_full(
        count,
        base_port,
        coord,
        journal,
        tick_before_state10,
    );
    (h.server_addr, h.input, h.server_peers, h.tx_log, h.paired)
}

fn spawn_paired_multi_peers_with_options_full(
    count: usize,
    base_port: u16,
    coord: &mut super::stage4::Stage4Coordinator,
    journal: &super::journal::Journal,
    tick_before_state10: bool,
) -> PairedMultiPeersHarness {
    use dayz_session::handshake::post_ccca_wire::{
        ClientStateMessage, CreateIdentityMessage, LoginDataMessage, ZeroizingTicket,
    };
    use dayz_transport::{
        control_event_windows::OwnedControlEvent, local_receive::local_fallback_payload,
        peer_keys_windows::PeerKeyProvider, processed_hash::processed_output_hash,
        receive_crypto_windows::HashMode, rsa_public_windows::RsaBindingProvider,
        state_one_windows::WindowsStateOneBackend,
    };

    let cap = count.max(8) * 4;
    let client_rsa_provider = RsaBindingProvider::new(1).unwrap();
    let rsa_provider = RsaBindingProvider::new(1).unwrap();
    let (mut left, mut right) = (None, None);
    assert_eq!(rsa_provider.provision(&mut left, &mut right), 0);
    let rsa = right.unwrap();

    struct AutoSink {
        calls: Vec<(SocketAddr, Vec<u8>)>,
    }
    impl ReplySink for AutoSink {
        type Error = &'static str;
        fn submit(&mut self, peer: SocketAddr, bytes: &[u8]) -> Result<RawSendOutcome, Self::Error> {
            self.calls.push((peer, bytes.to_vec()));
            Ok(RawSendOutcome::Positive { bytes: bytes.len() })
        }
    }

    let server_addr = SocketAddr::new(Ipv4Addr::LOCALHOST.into(), 29402);
    let mut server_peers = PeerKeyProvider::new(cap, HashMode::Ephemeral).unwrap();
    let mut manager = WindowsInputManager::new(
        HandshakeOwner::new(cap, cap).unwrap(),
        OuterAssociations::new(256, cap).unwrap(),
        ManagerControl {
            state: 0,
            flag: false,
            timer_bits: 0,
        },
        ControlValues {
            client: 0,
            server: 0,
        },
        OwnedControlEvent::new(false, false).unwrap(),
    );
    manager.set_steam_auth_enabled(true);
    let mut policy = LocalTransportAdmission::with_policy(
        count.max(8) * 4,
        true,
        Duration::from_secs(120),
    );
    let mut services = DiagnosticServices::new(Rc::new(RefCell::new(Vec::new()))).unwrap();

    let mut connected = Vec::with_capacity(count);
    for idx in 0..count {
        let peer_built = (0..32)
            .find_map(|attempt| {
                let peer = SocketAddr::new(
                    Ipv4Addr::LOCALHOST.into(),
                    base_port + (idx as u16) * 32 + attempt,
                );
                let mut client_peers = PeerKeyProvider::new(1, HashMode::Ephemeral).unwrap();
                let mut crypto = WindowsHandshakeCrypto::new(&rsa, &rsa_provider, &mut server_peers);
                let mut client = HandshakeOwner::new(1, 1).unwrap();
                let mut wire = [0u8; 2048];
                let mut size = wire.len() as u64;
                let cid = client
                    .start_state_one(
                        dayz_session::handshake::NewStateOne {
                            source: server_addr,
                            pending: PendingSelector(0),
                            metadata: RecordMetadata {
                                association: 1,
                                route: [0; 8],
                                auxiliary: [0; 8],
                            },
                        },
                        &mut WindowsStateOneBackend::new(&client_rsa_provider, &mut client_peers),
                        &[],
                        &mut wire,
                        &mut size,
                        &mut None,
                    )
                    .unwrap()
                    .session
                    .unwrap();
                let mut sink = AutoSink { calls: Vec::new() };
                let mut out = [0u8; 2048];
                let mut count_bytes = out.len() as u64;
                let _ = manager
                    .process_with_policy(
                        peer,
                        &mut policy,
                        &mut crypto,
                        &wire[..size as usize],
                        &mut out,
                        &mut count_bytes,
                        dayz_session::handshake::manager_windows::ManagerConsumers {
                            reply: &mut sink,
                            processed: &mut services,
                        },
                    )
                    .unwrap();
                let (_, reply0) = sink.calls.pop()?;
                size = wire.len() as u64;
                client
                    .process_state_one(
                        cid,
                        &mut WindowsStateOneBackend::new(&client_rsa_provider, &mut client_peers),
                        &reply0,
                        &mut wire,
                        &mut size,
                        &mut None,
                    )
                    .unwrap();
                if local_fallback_payload(&wire[..size as usize]).is_some() {
                    return None;
                }
                count_bytes = out.len() as u64;
                let _ = manager
                    .process_with_policy(
                        peer,
                        &mut policy,
                        &mut crypto,
                        &wire[..size as usize],
                        &mut out,
                        &mut count_bytes,
                        dayz_session::handshake::manager_windows::ManagerConsumers {
                            reply: &mut sink,
                            processed: &mut services,
                        },
                    )
                    .unwrap();
                let (_, reply1) = sink.calls.pop()?;
                if local_fallback_payload(&reply1).is_some() {
                    return None;
                }
                client
                    .process_state_three(cid, &reply1, &mut [], &mut 0, &mut None)
                    .unwrap();

                wire[..38].fill(0);
                wire[..2].copy_from_slice(&36_u16.to_le_bytes());
                wire[2] = 1;
                wire[24..28].copy_from_slice(&0xbbba_1564_u32.to_le_bytes());
                wire[28..32].copy_from_slice(b"DayZ");
                let h0 = processed_output_hash(&wire[..36], 0);
                wire[4..8].copy_from_slice(&h0.to_le_bytes());
                wire[36..38].copy_from_slice(&[0x40, 36]);
                let mut c0 = 38u64;
                let wcap0 = wire.len() as u64;
                client
                    .transform_local_output(cid, &mut wire, &mut c0, wcap0)
                    .unwrap();
                if local_fallback_payload(&wire[..c0 as usize]).is_some() {
                    return None;
                }
                count_bytes = out.len() as u64;
                let _ = manager
                    .process_with_policy(
                        peer,
                        &mut policy,
                        &mut crypto,
                        &wire[..c0 as usize],
                        &mut out,
                        &mut count_bytes,
                        dayz_session::handshake::manager_windows::ManagerConsumers {
                            reply: &mut sink,
                            processed: &mut services,
                        },
                    )
                    .unwrap();
                let (_, chal_wire) = sink.calls.pop()?;
                let mut dec = [0u8; 256];
                let mut used = dec.len() as u64;
                client
                    .receive_local(server_addr, &chal_wire, &mut dec, &mut used)
                    .unwrap();
                let challenge = u32::from_le_bytes(dec[28..32].try_into().unwrap());

                const CCCA_FRAME: usize = 24 + 0x105;
                wire[..CCCA_FRAME].fill(0);
                wire[..2].copy_from_slice(&(CCCA_FRAME as u16).to_le_bytes());
                wire[2] = 1;
                wire[24..28].copy_from_slice(&0xccca_5e62_u32.to_le_bytes());
                wire[28..32].copy_from_slice(b"DayZ");
                wire[24 + 0xe5..24 + 0xe9]
                    .copy_from_slice(&JOIN_COMPATIBILITY.minimum_word_e5.to_le_bytes());
                wire[24 + 0xe9..24 + 0xed]
                    .copy_from_slice(&JOIN_COMPATIBILITY.maximum_word_e9.to_le_bytes());
                wire[24 + 0xf5..24 + 0xf9]
                    .copy_from_slice(&JOIN_COMPATIBILITY.required_build.to_le_bytes());
                wire[24 + 0xfb..24 + 0xff].copy_from_slice(&20_u32.to_le_bytes());
                wire[24 + 0x101..CCCA_FRAME].copy_from_slice(&challenge.to_le_bytes());
                let h1 = processed_output_hash(&wire[..CCCA_FRAME], 0);
                wire[4..8].copy_from_slice(&h1.to_le_bytes());
                wire[CCCA_FRAME..CCCA_FRAME + 2]
                    .copy_from_slice(&[0x40 | (CCCA_FRAME >> 8) as u8, CCCA_FRAME as u8]);
                let mut c1 = (CCCA_FRAME + 2) as u64;
                let wcap1 = wire.len() as u64;
                client
                    .transform_local_output(cid, &mut wire, &mut c1, wcap1)
                    .unwrap();
                if local_fallback_payload(&wire[..c1 as usize]).is_some() {
                    return None;
                }
                count_bytes = out.len() as u64;
                let _ = manager
                    .process_with_policy(
                        peer,
                        &mut policy,
                        &mut crypto,
                        &wire[..c1 as usize],
                        &mut out,
                        &mut count_bytes,
                        dayz_session::handshake::manager_windows::ManagerConsumers {
                            reply: &mut sink,
                            processed: &mut services,
                        },
                    )
                    .unwrap();
                let _ = sink.calls.pop()?;
                Some((peer, client, cid))
            })
            .expect("multi-client handshake peer");
        connected.push((idx, peer_built.0, peer_built.1, peer_built.2));
    }

    let tx_log = Rc::new(RefCell::new(Vec::new()));
    let io = MultiTestIo {
        rx: std::collections::VecDeque::new(),
        tx: tx_log.clone(),
    };
    let mut input = ServerInputRuntime::new(io, manager, policy, services);
    let mut crypto = WindowsHandshakeCrypto::new(&rsa, &rsa_provider, &mut server_peers);

    let mut paired = Vec::with_capacity(count);
    for (idx, source, mut client, cid) in connected {
        let steam_id = 76561198000001000_u64 + idx as u64;
        let dpnid = 10 + idx as i32;
        let uid = format!("uid-mc-{idx}");
        let name = format!("SurvivorMC{idx}");
        let aux_str = format!("{steam_id}\0");
        let aux = aux_str.as_bytes();
        let secret = b"MULTI_STAGE5_SECRET";
        let mut rec = Vec::new();
        rec.extend_from_slice(&(aux.len() as u32).to_le_bytes());
        rec.extend_from_slice(aux);
        rec.extend_from_slice(&(secret.len() as u32).to_le_bytes());
        rec.extend_from_slice(secret);
        let mut ticket_frag = Vec::new();
        ticket_frag.extend_from_slice(&0x0E55_B00B_u32.to_le_bytes());
        ticket_frag.extend_from_slice(&0u32.to_le_bytes());
        ticket_frag.extend_from_slice(&(rec.len() as u32).to_le_bytes());
        ticket_frag.extend_from_slice(&0xFFFF_FFFF_u32.to_le_bytes());
        ticket_frag.extend_from_slice(&rec);

        let mut sealed_ticket = vec![0u8; 24 + ticket_frag.len() + 2 + 40];
        let plen = 24 + ticket_frag.len();
        sealed_ticket[..2].copy_from_slice(&(plen as u16).to_le_bytes());
        sealed_ticket[2..4].copy_from_slice(&0x4001u16.to_le_bytes());
        sealed_ticket[8..12].copy_from_slice(&2u32.to_le_bytes());
        sealed_ticket[12..16].copy_from_slice(&1u32.to_le_bytes());
        sealed_ticket[24..plen].copy_from_slice(&ticket_frag);
        let h = processed_output_hash(&sealed_ticket[..plen], 0);
        sealed_ticket[4..8].copy_from_slice(&h.to_le_bytes());
        sealed_ticket[plen..plen + 2].copy_from_slice(&[0x40 | (plen >> 8) as u8, plen as u8]);
        let mut sc = (plen + 2) as u64;
        let scap = sealed_ticket.len() as u64;
        client
            .transform_local_output(cid, &mut sealed_ticket, &mut sc, scap)
            .unwrap();
        sealed_ticket.truncate(sc as usize);

        assert!(input.process_auth_queue().unwrap().is_some());
        let active = input.active_auth_sessions();
        let mut session = None;
        for s in active {
            if !paired.iter().any(|p: &PairedMultiPeer| p.session == s)
                && input
                    .send_pending_player_login_for_session(s, 0x0140_0001_0000_0042, true)
                    .ok()
                    .flatten()
                    .is_some()
            {
                session = Some(s);
                break;
            }
        }
        let session = session.expect("session login slot");
        let _ = crypto;
        let (mut io_owned, mgr, pol, svc, _) = input.into_parts();
        io_owned.rx.push_back((source, sealed_ticket));
        input = ServerInputRuntime::new(io_owned, mgr, pol, svc);
        crypto = WindowsHandshakeCrypto::new(&rsa, &rsa_provider, &mut server_peers);
        let _ = input.poll(&mut crypto).unwrap();

        let ci = CreateIdentityMessage {
            dpnid,
            playerid: dpnid,
            steam_id,
            steam_session_ticket: ZeroizingTicket::new(secret.to_vec()),
            id: uid.clone(),
            plain_id: uid.clone(),
            name: name.clone(),
            plain_name: name.clone(),
            face: "SurvivorM_Mirek".into(),
            speaker: "Male01".into(),
            pitch: 1.0,
            fullname: name.clone(),
            files_count: 10,
            client_state: 3,
            version: 130,
            build: 164484,
        };
        coord.handle_game_message(&mut input, session, source, &ci.encode().unwrap(), journal);
        super::stage4::apply_steam_validation_and_advance(steam_id, 0, &mut input, coord, journal);
        assert!(
            input.is_session_admitted(session),
            "session {session:?} not admitted; journal={}",
            serde_json::to_string(&*journal.borrow()).unwrap()
        );

        for s in [4, 5, 6] {
            coord.handle_game_message(
                &mut input,
                session,
                source,
                &ClientStateMessage { client_state: s }.encode(),
                journal,
            );
        }
        coord.handle_game_message(
            &mut input,
            session,
            source,
            &LoginDataMessage { params: vec![1] }.encode().unwrap(),
            journal,
        );
        if tick_before_state10 {
            coord.tick_world(&mut input, 50, journal);
            coord.tick_world(&mut input, 50, journal);
        }
        for s in [9, 10] {
            coord.handle_game_message(
                &mut input,
                session,
                source,
                &ClientStateMessage { client_state: s }.encode(),
                journal,
            );
        }
        paired.push(PairedMultiPeer {
            source,
            client,
            client_sid: cid,
            session,
            steam_id,
            dpnid,
            uid,
            name,
        });
    }

    PairedMultiPeersHarness {
        server_addr,
        input,
        server_peers,
        rsa_provider,
        rsa,
        tx_log,
        paired,
    }
}

#[test]
fn multiclient_concurrent_join_movement_doors_inventory_chat_and_rejoin_persistence() {
    use dayz_config::{beta_config::DedicatedServerConfig, cli_compat::DedicatedCliArgs};
    use dayz_enforce::{
        gameplay_rpc::{BuildingState, DoorState},
        mission_server::Vec3,
        storage_file::FilePlayersDb,
    };
    use dayz_session::handshake::post_ccca_wire::{ChatMessage, LogoutRequestMessage};
    use dayz_world::{
        TerrainHeightfield,
        replication_wire::{
            InputU8Sample, InteractBuildingMsg, InventoryCommandMsg, NetworkInputChunk,
            NetworkInputData, ReplicationMessage, UpdateNetworkInputActionsMsg,
            decode_message_packet,
        },
        wire_codec::{
            UA_MOVE_FORWARD, decode_dayz_player_initial_state, decode_dayz_player_update_state,
        },
    };

    let root = diagnostic_report_case();
    std::fs::create_dir_all(root.join("dta")).unwrap();
    std::fs::create_dir_all(root.join("addons")).unwrap();
    let mut fake_pbo = vec![b'P', b'B', b'O', 0x00];
    fake_pbo.extend_from_slice(&[0x33; 20]);
    std::fs::write(root.join("dta/bin.pbo"), &fake_pbo).unwrap();
    std::fs::write(root.join("addons/worlds_chernarusplus.pbo"), &fake_pbo).unwrap();
    let persistence_dir = root.join("storage_1");
    let db = FilePlayersDb::open(&persistence_dir).unwrap();
    let spawn_xml = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<playerspawnpoints>
  <fresh>
    <spawn_params>
      <min_dist_infected>30.0</min_dist_infected>
      <max_dist_infected>70.0</max_dist_infected>
      <min_dist_player>25.0</min_dist_player>
      <max_dist_player>70.0</max_dist_player>
      <min_dist_static>0.5</min_dist_static>
      <max_dist_static>2.0</max_dist_static>
    </spawn_params>
    <generator_params>
      <grid_density>4</grid_density>
      <grid_width>40.0</grid_width>
      <grid_height>40.0</grid_height>
      <min_dist_static>0.5</min_dist_static>
      <max_dist_static>2.0</max_dist_static>
      <min_steepness>-45.0</min_steepness>
      <max_steepness>45.0</max_steepness>
    </generator_params>
    <group_params>
      <enablegroups>true</enablegroups>
      <groups_as_regular>false</groups_as_regular>
      <lifetime>360.0</lifetime>
      <counter>-1</counter>
    </group_params>
    <generator_posbubbles>
      <group name="MultiBubble">
        <pos x="6500.0" y="0.0" z="2400.0" />
      </group>
    </generator_posbubbles>
  </fresh>
</playerspawnpoints>"#;
    let cols = 256usize;
    let rows = 256usize;
    let cell_size = 64.0f32;
    let mut heights = Vec::with_capacity(cols * rows);
    for r in 0..rows {
        for c in 0..cols {
            heights.push(14.25 + (c as f32) * 0.01 + (r as f32) * 0.005);
        }
    }
    let terrain = TerrainHeightfield::from_heights(cols, rows, cell_size, heights).unwrap();

    let mpmissions = root.join("mpmissions");
    std::fs::create_dir_all(mpmissions.join("dayzOffline.chernarusplus")).unwrap();
    let ded_cfg = DedicatedServerConfig::from_raw_texts(
        "hostname=\"MC Soak\"; maxPlayers=16; verifySignatures=0; class Missions { class DayZ { template=\"dayzOffline.chernarusplus\"; }; };",
        DedicatedCliArgs {
            persistence_dir: Some(persistence_dir.clone()),
            ..Default::default()
        },
        &mpmissions,
        "<types/>",
        spawn_xml,
    )
    .unwrap();
    let mut coord = super::stage4::Stage4Coordinator::from_dedicated_config(&ded_cfg, Some(&root), db);
    coord.terrain = Some(terrain.clone());
    coord.world_runtime = coord.world_runtime.clone().with_terrain(terrain.clone());

    let journal = Rc::new(RefCell::new(Vec::new()));
    let (server_addr, mut input, _server_peers, tx_log, mut peers) =
        spawn_paired_multi_peers(2, 31000, &mut coord, &journal);
    assert_eq!(coord.active_player_count(), 2);

    // Pump world ticks so deferred bubble sync delivers each peer's remote DayZPlayer + ATTACHMENT gear.
    for _ in 0..16 {
        coord.tick_world(&mut input, 50, &journal);
    }

    // Verify Peer 0 moved via real .423 UA_MOVE_FORWARD hash and terrain height snapped cleanly.
    let sim0_spawn_pos = coord.enforce_mission.player_sim(&peers[0].uid).unwrap().position;
    let expected_ground_y = terrain.height_at(sim0_spawn_pos.x, sim0_spawn_pos.z).unwrap();
    assert!((sim0_spawn_pos.y - expected_ground_y).abs() < 1e-3);

    let tx_idx_before_move = tx_log.borrow().len();
    // Wait past the 100ms reconciliation throttle so the input emits BacktrackingStateDayZPlayer(54).
    std::thread::sleep(Duration::from_millis(110));
    let move_pkt = ReplicationMessage::UpdateNetworkInputActions(UpdateNetworkInputActionsMsg {
        input_data: NetworkInputData {
            frame_or_timestamp: 10,
            chunks: vec![NetworkInputChunk {
                chunk_id: 1,
                bit_001: Some(vec![InputU8Sample::from_unit_f32(UA_MOVE_FORWARD as i32, 1.0)]),
                ..Default::default()
            }],
        },
        latest_move: Vec::new(),
    })
    .encode_framed()
    .unwrap();
    for _ in 0..4 {
        coord.handle_game_message(
            &mut input,
            peers[0].session,
            peers[0].source,
            &move_pkt,
            &journal,
        );
        coord.tick_world(&mut input, 50, &journal);
    }
    let sim0_moved_pos = coord.enforce_mission.player_sim(&peers[0].uid).unwrap().position;
    assert_ne!(sim0_spawn_pos, sim0_moved_pos);
    let expected_moved_y = terrain.height_at(sim0_moved_pos.x, sim0_moved_pos.z).unwrap();
    assert!((sim0_moved_pos.y - expected_moved_y).abs() < 1e-3);

    // Normal client movement must NOT emit unsolicited BacktrackingStateDayZPlayer(54) corrections;
    // an anti-cheat speed clamp after the 100ms throttle DOES emit BacktrackingStateDayZPlayer(54).
    let tx_idx_after_normal_move = tx_log.borrow().len();
    for (dest, wire) in &tx_log.borrow()[tx_idx_before_move..tx_idx_after_normal_move] {
        if *dest != peers[0].source {
            continue;
        }
        let mut dec = [0u8; 2048];
        let mut used = dec.len() as u64;
        if peers[0]
            .client
            .receive_local(server_addr, wire, &mut dec, &mut used)
            .is_ok()
            && let Ok(msgs) = decode_message_packet(&dec[24..used as usize])
        {
            assert!(
                !msgs
                    .iter()
                    .any(|m| matches!(m, ReplicationMessage::BacktrackingStateDayZPlayer(_))),
                "unexpected BacktrackingStateDayZPlayer(54) during valid normal movement"
            );
        }
    }
    std::thread::sleep(Duration::from_millis(110));
    // Tick 9 (10 - 1) was already processed. Use tick 10 (11 - 1) and
    // exceed the simulation's one-step reconciliation tolerance.
    let overspeed_ts = 11;
    let overspeed_pkt =
        ReplicationMessage::UpdateNetworkInputActions(UpdateNetworkInputActionsMsg {
            input_data: NetworkInputData {
                frame_or_timestamp: overspeed_ts,
                chunks: vec![NetworkInputChunk {
                    chunk_id: 1,
                    bit_400: Some([
                        sim0_moved_pos.x + 4.0,
                        sim0_moved_pos.y,
                        sim0_moved_pos.z,
                    ]),
                    ..Default::default()
                }],
            },
            latest_move: Vec::new(),
        })
        .encode_framed()
        .unwrap();
    coord.handle_game_message(
        &mut input,
        peers[0].session,
        peers[0].source,
        &overspeed_pkt,
        &journal,
    );
    let sim0_final_pos = coord.enforce_mission.player_sim(&peers[0].uid).unwrap().position;

    // Register door near Peer 0 & Peer 1, trigger InteractBuilding(100), InventoryCommand(122), and Chat(12).
    coord.gameplay_rpc.register_building(BuildingState::new(
        777,
        Vec3::new(sim0_moved_pos.x, sim0_moved_pos.y, sim0_moved_pos.z),
        2,
    ));
    let door_pkt = ReplicationMessage::InteractBuilding(InteractBuildingMsg {
        building: 777,
        door: 0,
    })
    .encode_framed()
    .unwrap();
    coord.handle_game_message(
        &mut input,
        peers[0].session,
        peers[0].source,
        &door_pkt,
        &journal,
    );
    assert_eq!(
        coord.gameplay_rpc.building(777).unwrap().door_state(0),
        DoorState::Open
    );

    let inv_pkt = ReplicationMessage::InventoryCommand(InventoryCommandMsg {
        object: coord.sessions.get(&peers[0].session).unwrap().world_object_id.unwrap(),
        buff: vec![1, 2, 3],
    })
    .encode_framed()
    .unwrap();
    coord.handle_game_message(
        &mut input,
        peers[0].session,
        peers[0].source,
        &inv_pkt,
        &journal,
    );

    let chat_pkt = ChatMessage {
        channel: 4,
        quality: 1.0,
        sender: peers[0].name.clone(),
        text: "hello team".into(),
    }
    .encode()
    .unwrap();
    coord.handle_game_message(
        &mut input,
        peers[0].session,
        peers[0].source,
        &chat_pkt,
        &journal,
    );

    // Decrypt all outbound packets for Peer 1 and verify CreateDayZPlayer(169B), ATTACHMENT CreateVehicle,
    // UpdateDayZPlayer(53) (18B updateState), InteractBuilding(100), InventoryCommand(122), and Chat(12)!
    let mut own_p1_oid: Option<u64> = None;
    let mut own_owner_updates: Vec<(u64, i32)> = Vec::new();
    let mut saw_remote_player = false;
    let mut saw_initial_169b = false;
    let mut saw_attachment_gear = false;
    let mut saw_update_player_53 = false;
    let mut saw_door_relay = false;
    let mut saw_inv_relay = false;
    let mut saw_chat_relay = false;
    let mut saw_weather_init = false;
    let mut dec = [0u8; 2048];
    for (idx, (dest, wire)) in tx_log.borrow().iter().enumerate() {
        if *dest != peers[1].source {
            continue;
        }
        let mut used = dec.len() as u64;
        if peers[1]
            .client
            .receive_local(server_addr, wire, &mut dec, &mut used)
            .is_err()
        {
            continue;
        }
        let body = &dec[24..used as usize];
        if let Ok(c) = ChatMessage::decode_at(body, &mut 0)
            && c.text == "hello team"
        {
            saw_chat_relay = true;
            continue;
        }
        if let Ok(msgs) = decode_message_packet(body) {
            for msg in msgs {
                match msg {
                    ReplicationMessage::SelectPlayer(sp) => {
                        own_p1_oid = Some(sp.id);
                    }
                    ReplicationMessage::UpdatePerson(up)
                        if up.remote_player == Some(peers[1].dpnid) =>
                    {
                        own_owner_updates.push((up.vehicle.object_id, peers[1].dpnid));
                    }
                    ReplicationMessage::CreateDayZPlayer(cp) => {
                        saw_remote_player = true;
                        if cp.initial_state.as_ref().is_some_and(|s| {
                            s.len()
                                == dayz_world::replication_wire::DEFAULT_DAYZ_PLAYER_INITIAL_STATE_BYTES
                                && s.len() == 169
                                && decode_dayz_player_initial_state(s).is_ok()
                        }) {
                            saw_initial_169b = true;
                        }
                    }
                    ReplicationMessage::CreateEntityAi(ce) if ce.vehicle.create_location.is_some() => {
                        if ce
                            .vehicle
                            .entity_type
                            .as_deref()
                            .is_some_and(|t| t == "TShirt_Beige" || t == "Jeans_Blue")
                        {
                            saw_attachment_gear = true;
                        }
                    }
                    ReplicationMessage::UpdateDayZPlayer(up) if idx >= tx_idx_before_move => {
                        if up.update_state.as_ref().is_some_and(|s| {
                            s.len() == 2 + dayz_world::wire_codec::PLAYER_UPDATE_STATE_BYTES
                                && s.starts_with(&[
                                    dayz_world::wire_codec::PLAYER_UPDATE_STATE_BYTES as u8,
                                    0x00,
                                ])
                                && decode_dayz_player_update_state(s).is_ok()
                        }) {
                            saw_update_player_53 = true;
                        }
                    }
                    ReplicationMessage::InteractBuilding(ib) if ib.building == 777 => {
                        saw_door_relay = true;
                    }
                    ReplicationMessage::InventoryCommand(_) => {
                        saw_inv_relay = true;
                    }
                    ReplicationMessage::WeatherInit(_) => {
                        saw_weather_init = true;
                    }
                    _ => {}
                }
            }
        }
    }
    // Check Peer 0 received anti-cheat clamped BacktrackingStateDayZPlayer(54) + WeatherInit(123).
    let mut saw_backtracking_54 = false;
    for (idx, (dest, wire)) in tx_log.borrow().iter().enumerate() {
        if idx < tx_idx_after_normal_move || *dest != peers[0].source {
            continue;
        }
        let mut used = dec.len() as u64;
        if peers[0]
            .client
            .receive_local(server_addr, wire, &mut dec, &mut used)
            .is_err()
        {
            continue;
        }
        if let Ok(msgs) = decode_message_packet(&dec[24..used as usize]) {
            for msg in msgs {
                if let ReplicationMessage::BacktrackingStateDayZPlayer(correction) = msg {
                    assert_eq!(correction.input_timestamp, overspeed_ts);
                    assert_eq!(
                        Some(correction.object_id),
                        coord.sessions[&peers[0].session].world_object_id
                    );
                    saw_backtracking_54 = true;
                }
            }
        }
    }
    let saw_own_owner_dpnid =
        own_p1_oid.is_some_and(|oid| own_owner_updates.contains(&(oid, peers[1].dpnid)));
    assert!(
        saw_own_owner_dpnid,
        "Peer 1 missed UpdatePerson(51, remotePlayer=own dpnid) on spawn"
    );
    assert!(saw_remote_player, "Peer 1 missed CreateDayZPlayer");
    assert!(
        saw_initial_169b,
        "CreateDayZPlayer did not use valid 169B initialState"
    );
    assert!(saw_attachment_gear, "Peer 1 missed ATTACHMENT starting gear CreateVehicle");
    assert!(saw_update_player_53, "Peer 1 missed 18B UpdateDayZPlayer(53) movement update");
    assert!(saw_backtracking_54, "Peer 0 missed BacktrackingStateDayZPlayer(54) reconciliation");
    assert!(saw_door_relay, "Peer 1 missed InteractBuilding(100) door relay");
    assert!(saw_inv_relay, "Peer 1 missed InventoryCommand(122) relay");
    assert!(saw_chat_relay, "Peer 1 missed ChatMessage(12) broadcast");
    assert!(saw_weather_init, "Peer 1 missed WeatherInit(123)");
    assert_eq!(coord.max_client_state_reached, 10);
    assert_eq!(coord.players_spawned, 2);
    assert_eq!(coord.inputs_received, 5);

    // Persist Peer 0 via LogoutRequest(132) + tick_world (16s), reopen players.bin, and verify rejoin restores moved pose!
    let logout_pkt = LogoutRequestMessage { logout_type: 1 }.encode();
    coord.handle_game_message(
        &mut input,
        peers[0].session,
        peers[0].source,
        &logout_pkt,
        &journal,
    );
    for _ in 0..16 {
        coord.tick_world(&mut input, 1_100, &journal);
    }
    coord.flush_persistence_on_shutdown();
    let uid0 = peers[0].uid.clone();
    let dpnid0 = peers[0].dpnid;
    let steam0 = peers[0].steam_id;

    let reopened_db = FilePlayersDb::open(&persistence_dir).unwrap();
    let row = reopened_db.row_by_uid(&uid0).unwrap().expect("persisted uid0");
    assert!(row.alive);

    let mut coord2 = super::stage4::Stage4Coordinator::from_dedicated_config(&ded_cfg, Some(&root), reopened_db);
    coord2.terrain = Some(terrain.clone());
    coord2.world_runtime = coord2.world_runtime.clone().with_terrain(terrain);
    let journal2 = Rc::new(RefCell::new(Vec::new()));
    let (srv2, mut input2, _sp2, _tx2, mut peers2) =
        spawn_paired_multi_peers(1, 32500, &mut coord2, &journal2);
    // Rejoin under the original uid0 via prepare_character + LoginPreload check.
    let (rejoin_pos, _rejoin_yaw, is_new) = coord2.prepare_character_for_session(
        peers2[0].session,
        dpnid0,
        steam0,
        &uid0,
        "SurvivorMC0",
    );
    assert!(!is_new, "rejoined player must load persisted character instead of fresh spawn");
    assert!(
        (rejoin_pos[0] - sim0_final_pos.x).abs() < 0.05
            && (rejoin_pos[2] - sim0_final_pos.z).abs() < 0.05,
        "rejoin position {rejoin_pos:?} must restore pre-logout moved pose {sim0_final_pos:?}"
    );
    let _ = (&srv2, &mut input2, &mut peers2[0]);
}

#[test]
fn multiclient_eight_concurrent_peers_bubble_replication_and_clean_disconnect() {
    use dayz_config::{beta_config::DedicatedServerConfig, cli_compat::DedicatedCliArgs};
    use dayz_enforce::storage_file::FilePlayersDb;
    use dayz_session::handshake::post_ccca_wire::{ChatMessage, LogoutRequestMessage};
    use dayz_world::replication_wire::{
        InputU8Sample, NetworkInputChunk, NetworkInputData, ReplicationMessage,
        UpdateNetworkInputActionsMsg, decode_message_packet,
    };
    use dayz_world::wire_codec::{UA_MOVE_FORWARD, UA_TURBO};

    let root = diagnostic_report_case();
    std::fs::create_dir_all(root.join("dta")).unwrap();
    std::fs::create_dir_all(root.join("addons")).unwrap();
    let mut fake_pbo = vec![b'P', b'B', b'O', 0x00];
    fake_pbo.extend_from_slice(&[0x33; 20]);
    std::fs::write(root.join("dta/bin.pbo"), &fake_pbo).unwrap();
    std::fs::write(root.join("addons/worlds_chernarusplus.pbo"), &fake_pbo).unwrap();
    let persistence_dir = root.join("storage_8p");
    let db = FilePlayersDb::open(&persistence_dir).unwrap();
    let spawn_xml = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<playerspawnpoints><fresh>
  <spawn_params><min_dist_infected>30.0</min_dist_infected><max_dist_infected>70.0</max_dist_infected>
  <min_dist_player>25.0</min_dist_player><max_dist_player>70.0</max_dist_player>
  <min_dist_static>0.5</min_dist_static><max_dist_static>2.0</max_dist_static></spawn_params>
  <generator_params><grid_density>4</grid_density><grid_width>40.0</grid_width><grid_height>40.0</grid_height>
  <min_dist_static>0.5</min_dist_static><max_dist_static>2.0</max_dist_static>
  <min_steepness>-45.0</min_steepness><max_steepness>45.0</max_steepness></generator_params>
  <group_params><enablegroups>true</enablegroups><groups_as_regular>false</groups_as_regular>
  <lifetime>360.0</lifetime><counter>-1</counter></group_params>
  <generator_posbubbles><group name="EightBubble"><pos x="6500.0" y="15.0" z="2400.0" /></group></generator_posbubbles>
</fresh></playerspawnpoints>"#;
    let mpmissions = root.join("mpmissions");
    std::fs::create_dir_all(mpmissions.join("dayzOffline.chernarusplus")).unwrap();
    let ded_cfg = DedicatedServerConfig::from_raw_texts(
        "hostname=\"8P Soak\"; maxPlayers=16; verifySignatures=0; class Missions { class DayZ { template=\"dayzOffline.chernarusplus\"; }; };",
        DedicatedCliArgs {
            persistence_dir: Some(persistence_dir.clone()),
            ..Default::default()
        },
        &mpmissions,
        "<types/>",
        spawn_xml,
    )
    .unwrap();
    let mut coord = super::stage4::Stage4Coordinator::from_dedicated_config(&ded_cfg, Some(&root), db);
    let journal = Rc::new(RefCell::new(Vec::new()));

    let (server_addr, mut input, _server_peers, tx_log, mut peers) =
        spawn_paired_multi_peers(8, 34000, &mut coord, &journal);
    assert_eq!(peers.len(), 8);
    assert_eq!(coord.active_player_count(), 8);

    // Pump enough ticks for 1/5 deferred sync queue across 8 players + their gear.
    for _ in 0..40 {
        coord.tick_world(&mut input, 50, &journal);
    }

    // Drive .423 sprint movement from 4 peers and chat from peer 0.
    let sprint_pkt = ReplicationMessage::UpdateNetworkInputActions(UpdateNetworkInputActionsMsg {
        input_data: NetworkInputData {
            frame_or_timestamp: 25,
            chunks: vec![NetworkInputChunk {
                chunk_id: 1,
                bit_001: Some(vec![
                    InputU8Sample::from_unit_f32(UA_MOVE_FORWARD as i32, 1.0),
                    InputU8Sample::from_unit_f32(UA_TURBO as i32, 1.0),
                ]),
                ..Default::default()
            }],
        },
        latest_move: Vec::new(),
    })
    .encode_framed()
    .unwrap();
    for p in peers.iter().take(4) {
        coord.handle_game_message(&mut input, p.session, p.source, &sprint_pkt, &journal);
    }
    let chat_pkt = ChatMessage {
        channel: 4,
        quality: 1.0,
        sender: peers[0].name.clone(),
        text: "eight-player sync".into(),
    }
    .encode()
    .unwrap();
    coord.handle_game_message(
        &mut input,
        peers[0].session,
        peers[0].source,
        &chat_pkt,
        &journal,
    );
    coord.tick_world(&mut input, 50, &journal);

    // Verify Peer 7 decrypted cross-peer CreateDayZPlayer, UpdateDayZPlayer(53), MessagesBatch(3), WeatherInit(123), and Chat(12).
    let mut dec = [0u8; 2048];
    let mut peer7_remote_players = 0usize;
    let mut peer7_remote_updates = 0usize;
    let mut peer7_saw_chat = false;
    let mut peer7_saw_weather_init = false;
    let mut peer7_saw_messages_batch = false;
    for (dest, wire) in tx_log.borrow().iter() {
        if *dest != peers[7].source {
            continue;
        }
        let mut used = dec.len() as u64;
        if peers[7]
            .client
            .receive_local(server_addr, wire, &mut dec, &mut used)
            .is_err()
        {
            continue;
        }
        let body = &dec[24..used as usize];
        if let Ok(c) = ChatMessage::decode_at(body, &mut 0)
            && c.text == "eight-player sync"
        {
            peer7_saw_chat = true;
            continue;
        }
        if matches!(
            ReplicationMessage::decode_framed(body),
            Ok(ReplicationMessage::MessagesBatch(_))
        ) {
            peer7_saw_messages_batch = true;
        }
        if let Ok(msgs) = decode_message_packet(body) {
            for msg in msgs {
                match msg {
                    ReplicationMessage::CreateDayZPlayer(_) => peer7_remote_players += 1,
                    ReplicationMessage::UpdateDayZPlayer(_) => peer7_remote_updates += 1,
                    ReplicationMessage::WeatherInit(_) => peer7_saw_weather_init = true,
                    _ => {}
                }
            }
        }
    }
    assert!(
        peer7_remote_players >= 7,
        "peer 7 saw only {peer7_remote_players} remote players"
    );
    assert!(peer7_remote_updates >= 1, "peer 7 missed UpdateDayZPlayer broadcasts");
    assert!(peer7_saw_chat, "peer 7 missed Global ChatMessage broadcast");
    assert!(peer7_saw_weather_init, "peer 7 missed WeatherInit(123)");
    assert!(peer7_saw_messages_batch && coord.batches_coalesced > 0, "expected MessagesBatch(3) coalescing");
    assert_eq!(coord.max_client_state_reached, 10);
    assert_eq!(coord.players_spawned, 8);
    assert_eq!(coord.inputs_received, 4);

    // Cleanly log out all 8 peers and verify persisted players.bin contains all 8 UIDs.
    let logout = LogoutRequestMessage { logout_type: 1 }.encode();
    for p in &peers {
        coord.handle_game_message(&mut input, p.session, p.source, &logout, &journal);
    }
    for _ in 0..16 {
        coord.tick_world(&mut input, 1_100, &journal);
    }
    coord.flush_persistence_on_shutdown();
    let reopened = FilePlayersDb::open(&persistence_dir).unwrap();
    for p in &peers {
        let row = reopened
            .row_by_uid(&p.uid)
            .unwrap()
            .expect("persisted multi-client player");
        assert!(row.alive);
    }
}

#[test]
fn multiclient_wave7_async_db_weather_delta_and_parallel_coalescing() {
    use dayz_config::{beta_config::DedicatedServerConfig, cli_compat::DedicatedCliArgs};
    use dayz_enforce::storage_file::{AsyncFilePlayersDb, FilePlayersDb};
    use dayz_world::replication_wire::{ReplicationMessage, decode_message_packet};

    let root = diagnostic_report_case();
    std::fs::create_dir_all(root.join("dta")).unwrap();
    std::fs::create_dir_all(root.join("addons")).unwrap();
    let mut fake_pbo = vec![b'P', b'B', b'O', 0x00];
    fake_pbo.extend_from_slice(&[0x33; 20]);
    std::fs::write(root.join("dta/bin.pbo"), &fake_pbo).unwrap();
    std::fs::write(root.join("addons/worlds_chernarusplus.pbo"), &fake_pbo).unwrap();
    let persistence_dir = root.join("storage_async_w7");
    let mpmissions = root.join("mpmissions");
    std::fs::create_dir_all(mpmissions.join("dayzOffline.chernarusplus")).unwrap();

    let cfg = DedicatedServerConfig::from_raw_texts(
        "hostname=\"Wave7 Async\"; maxPlayers=16; verifySignatures=0; serverTime=\"2026/10/25/12/00\"; serverTimeAcceleration=2.0; serverTimeNightAcceleration=4.0; class Missions { class DayZ { template=\"dayzOffline.chernarusplus\"; }; };",
        DedicatedCliArgs {
            persistence_dir: Some(persistence_dir.clone()),
            ..Default::default()
        },
        &mpmissions,
        "<types/>",
        FALLBACK_CHERNARUS_SPAWN_XML,
    )
    .unwrap();
    let async_db = AsyncFilePlayersDb::open(&persistence_dir).unwrap();
    let mut coord =
        super::stage4::Stage4Coordinator::from_dedicated_config_async(&cfg, Some(&root), async_db);
    let journal = Rc::new(RefCell::new(Vec::new()));

    let (server_addr, mut input, _sp, tx_log, mut peers) =
        spawn_paired_multi_peers(2, 36000, &mut coord, &journal);
    assert_eq!(coord.environment.date_time().hour, 12);

    // Trigger weather target change so WorldEnvironment emits a coalesced WeatherUpdate/WeatherStorm delta batch.
    coord.environment.set_rain_target(0.75, 5.0);
    let tx_before_weather = tx_log.borrow().len();
    coord.tick_world(&mut input, 50, &journal);

    let mut dec = [0u8; 2048];
    let mut saw_weather_batch = false;
    let mut saw_weather_update = false;
    let mut saw_weather_storm = false;
    for (idx, (dest, wire)) in tx_log.borrow().iter().enumerate() {
        if idx < tx_before_weather || *dest != peers[0].source {
            continue;
        }
        let mut used = dec.len() as u64;
        if peers[0]
            .client
            .receive_local(server_addr, wire, &mut dec, &mut used)
            .is_err()
        {
            continue;
        }
        let body = &dec[24..used as usize];
        if matches!(
            ReplicationMessage::decode_framed(body),
            Ok(ReplicationMessage::MessagesBatch(_))
        ) {
            saw_weather_batch = true;
        }
        if let Ok(msgs) = decode_message_packet(body) {
            for m in msgs {
                match m {
                    ReplicationMessage::WeatherUpdate(_) => saw_weather_update = true,
                    ReplicationMessage::WeatherStorm(_) => saw_weather_storm = true,
                    _ => {}
                }
            }
        }
    }
    assert!(saw_weather_batch, "expected coalesced MessagesBatch(3) for weather delta");
    assert!(saw_weather_update && saw_weather_storm, "expected WeatherUpdate(124) and WeatherStorm(126)");

    // Shutdown AsyncFilePlayersDb cleanly and verify background writer flushed all active players to players.bin.
    coord.shutdown_persistence();
    let reopened = FilePlayersDb::open(&persistence_dir).unwrap();
    for p in &peers {
        let row = reopened.row_by_uid(&p.uid).unwrap().expect("async persisted uid");
        assert!(row.alive);
    }
}

#[test]
fn wave8_survival_combat_ai_creature_wire_and_rate_limiter() {
    use dayz_config::{
        beta_config::DedicatedServerConfig, cli_compat::DedicatedCliArgs, events_xml::EventsConfig,
        territories_xml::TerritoriesConfig,
    };
    use dayz_enforce::{
        combat::{BallisticProfile, MeleeProfile},
        storage_file::AsyncFilePlayersDb,
        survival::ConsumableEffect,
        world_storage::{AsyncWorldObjectStore, WORLD_OBJECTS_FILENAME},
    };
    use dayz_world::{
        CreatureKind, TerrainHeightfield,
        replication_wire::{
            CreateDayZCreatureMsg, DEFAULT_INFECTED_INITIAL_STATE_BYTES, ERPC_DAMAGE_VALUE_SYNC,
            ERPC_SHOCK, ERPC_SYNC_THERMOMETER, ReplicationMessage, decode_message_packet,
        },
    };

    let root = diagnostic_report_case();
    std::fs::create_dir_all(root.join("dta")).unwrap();
    std::fs::create_dir_all(root.join("addons")).unwrap();
    let mut fake_pbo = vec![b'P', b'B', b'O', 0x00];
    fake_pbo.extend_from_slice(&[0x33; 20]);
    std::fs::write(root.join("dta/bin.pbo"), &fake_pbo).unwrap();
    std::fs::write(root.join("addons/worlds_chernarusplus.pbo"), &fake_pbo).unwrap();
    let mpmissions = root.join("mpmissions");
    let mission_dir = mpmissions.join("dayzOffline.chernarusplus");
    let persistence_dir = root.join("storage_1");
    std::fs::create_dir_all(&mission_dir).unwrap();
    std::fs::create_dir_all(&persistence_dir).unwrap();

    let events_cfg = EventsConfig::parse(
        r#"<events><event name="InfectedCity"><nominal>12</nominal><min>4</min><max>16</max><lifetime>300</lifetime><restock>0</restock><saferadius>50</saferadius><distanceradius>80</distanceradius><cleanupradius>100</cleanupradius><flags deletable="0" init_random="0" remove_damaged="1"/><position>fixed</position><limit>child</limit><active>1</active></event></events>"#,
    )
    .unwrap();
    let zmb_terr = TerritoriesConfig::parse(
        r#"<territory-type><territory color="4294967295"><zone name="Kamy" smin="0" smax="6" dmin="2" dmax="6" x="6505.0" z="2405.0" r="25"/></territory></territory-type>"#,
    )
    .unwrap();
    let wolf_terr = TerritoriesConfig::parse(
        r#"<territory-type><territory color="4294901760"><zone name="WolfPack" smin="0" smax="3" dmin="1" dmax="3" x="6530.0" z="2430.0" r="20"/></territory></territory-type>"#,
    )
    .unwrap();
    let spawn_xml = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<playerspawnpoints><fresh><spawn_params><min_dist_infected>30.0</min_dist_infected><max_dist_infected>70.0</max_dist_infected><min_dist_player>25.0</min_dist_player><max_dist_player>70.0</max_dist_player><min_dist_static>0.5</min_dist_static><max_dist_static>2.0</max_dist_static></spawn_params><generator_params><grid_density>4</grid_density><grid_width>40.0</grid_width><grid_height>40.0</grid_height><min_dist_static>0.5</min_dist_static><max_dist_static>2.0</max_dist_static><min_steepness>-45.0</min_steepness><max_steepness>45.0</max_steepness></generator_params><group_params><enablegroups>true</enablegroups><groups_as_regular>false</groups_as_regular><lifetime>360.0</lifetime><counter>-1</counter></group_params><generator_posbubbles><group name="Wave8Bubble"><pos x="6500.0" y="0.0" z="2400.0" /></group></generator_posbubbles></fresh></playerspawnpoints>"#;
    let types_xml = r#"<types><type name="TacticalBaconCan"><nominal>10</nominal><lifetime>14400</lifetime><restock>0</restock><min>5</min><quantmin>-1</quantmin><quantmax>-1</quantmax><cost>100</cost><flags count_in_cargo="0" count_in_hoarder="0" count_in_map="1" count_in_player="0" crafted="0" deloot="0"/><category name="food"/></type></types>"#;

    let cfg = DedicatedServerConfig::from_raw_texts(
        "hostname=\"Wave8 Integration\"; maxPlayers=16; verifySignatures=0; class Missions { class DayZ { template=\"dayzOffline.chernarusplus\"; }; };",
        DedicatedCliArgs {
            persistence_dir: Some(persistence_dir.clone()),
            ..Default::default()
        },
        &mpmissions,
        types_xml,
        spawn_xml,
    )
    .unwrap()
    .with_events_and_territories(
        events_cfg,
        zmb_terr,
        vec![("wolf_territories".to_owned(), wolf_terr)],
    )
    .unwrap();

    let async_db = AsyncFilePlayersDb::open(&persistence_dir).unwrap();
    let world_store = AsyncWorldObjectStore::open(&persistence_dir).unwrap();
    let mut coord = super::stage4::Stage4Coordinator::from_dedicated_config_async_with_world_store(
        &cfg,
        Some(&root),
        async_db,
        world_store,
    );
    let tf = TerrainHeightfield::from_heights(256, 256, 64.0, vec![12.0; 256 * 256]).unwrap();
    coord.terrain = Some(tf.clone());
    coord.world_runtime = coord.world_runtime.clone().with_terrain(tf.clone());
    // Isolate this synthetic flat-12m test from any real ChernarusPlus navmesh on the host.
    coord.creature_ai.clear_navmesh();
    coord.navmesh_loaded = false;
    coord.navmesh_tiles = 0;

    assert!(coord.creatures_spawned >= 2, "expected infected & wildlife seeded");
    assert!(coord.world_objects_persisted >= 1, "expected CE/door world objects persisted");

    // Verify CreateDayZCreature(55) rewrite produces safe 68B initialState (zero null BitStream).
    let infected_agent = coord
        .creature_ai
        .agents()
        .iter()
        .find(|a| a.kind == CreatureKind::Infected)
        .expect("seeded infected")
        .clone();
    let (inf_net_id, inf_oid) = coord.creature_bindings[&infected_agent.id];
    let cv_pkt = ReplicationMessage::CreateVehicle(dayz_world::replication_wire::CreateVehicleMsg {
        object_id: inf_oid,
        creation_position: Some(infected_agent.position),
        creation_orientation: Some([1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0]),
        entity_type: Some(infected_agent.class_name.clone()),
        ..Default::default()
    })
    .encode_framed()
    .unwrap();
    let mut pkt_vec = vec![cv_pkt];
    super::stage5::rewrite_creature_create_packets(
        &mut pkt_vec,
        &coord.creature_by_object_id,
        &coord.creature_ai,
    );
    match ReplicationMessage::decode_framed(&pkt_vec[0]).unwrap() {
        ReplicationMessage::CreateDayZCreature(msg) => {
            assert!(msg.has_safe_initial_state());
            assert_eq!(
                msg.initial_state.as_ref().unwrap().len(),
                DEFAULT_INFECTED_INITIAL_STATE_BYTES
            );
            let _: CreateDayZCreatureMsg = msg;
        }
        other => panic!("expected rewritten CreateDayZCreature(55), got {other:?}"),
    }

    // Spawn 2 live peers cleanly into Stage 5.
    let journal = Rc::new(RefCell::new(Vec::new()));
    let (server_addr, mut input, _sp, tx_log, mut peers) =
        spawn_paired_multi_peers(2, 37000, &mut coord, &journal);

    // Move Peer 0 right into attack range of a spawned infected & step AI + Survival.
    let p0_pos = coord
        .enforce_mission
        .player_sim(&peers[0].uid)
        .unwrap()
        .position;
    let close_zmb_id = coord
        .creature_ai
        .spawn_agent(
            CreatureKind::Infected,
            "ZmbM_PatrolNormal_Autumn",
            [p0_pos.x + 1.0, p0_pos.y, p0_pos.z],
            10.0,
            Some(&tf),
        )
        .unwrap();
    let close_net_id = coord
        .world_runtime
        .spawn_world_object(
            dayz_world::entity::NetworkObjectSpec {
                kind: dayz_world::entity::EntityKind::DayZCreature,
                shape: "ZmbM_PatrolNormal_Autumn".to_owned(),
                position: [p0_pos.x + 1.0, p0_pos.y, p0_pos.z],
                ..Default::default()
            },
            coord.elapsed_ms(),
        )
        .unwrap();
    let close_oid = coord.world_runtime.registry().get(close_net_id).unwrap().object_id;
    coord.creature_ai.bind_net_id(close_zmb_id, close_net_id);
    coord.creature_by_net_id.insert(close_net_id, close_zmb_id);
    coord.creature_by_object_id.insert(close_oid, close_zmb_id);
    coord.creature_bindings.insert(close_zmb_id, (close_net_id, close_oid));
    // Prime infected aggro to isolate melee/wire/rate-limiter behavior under vanilla alertness.
    coord.creature_ai.alert_noise(
        [p0_pos.x, p0_pos.y, p0_pos.z],
        5.0,
        Some(peers[0].dpnid.max(1) as u64),
    );
    coord.force_replication_refresh = true;

    let tx_before_combat = tx_log.borrow().len();
    coord.last_ai_tick_ms = 0;
    coord.last_survival_tick_ms = 0;
    for sess in coord.sessions.values_mut() {
        sess.spawn_protected_until_ms = 0;
    }
    for _ in 0..20 {
        coord.started_at -= std::time::Duration::from_millis(50);
        coord.tick_world(&mut input, 250, &journal);
    }
    assert!(coord.ai_ticks >= 1, "expected AI ticks to advance");
    assert!(coord.combat_events >= 1, "expected infected melee hit on nearby player");

    let victim_idx = if coord
        .enforce_mission
        .player_sim(&peers[0].uid)
        .unwrap()
        .vitals
        .health
        < 100.0
    {
        0
    } else {
        1
    };

    // Apply food, bandage, and campfire consumables -> verify bleeding cleared & ERPC vitals sync emitted.
    let eat = coord
        .apply_player_consumable(
            &mut input,
            peers[victim_idx].session,
            ConsumableEffect::canned_food(),
        )
        .unwrap();
    assert!(eat.applied);
    let _ = coord
        .apply_player_consumable(
            &mut input,
            peers[victim_idx].session,
            ConsumableEffect::rag_bandage(),
        )
        .unwrap();
    let fire = coord
        .apply_player_consumable(
            &mut input,
            peers[victim_idx].session,
            ConsumableEffect::campfire(),
        )
        .unwrap();
    assert!(fire.heat_source_ignited);
    assert_eq!(
        coord
            .enforce_mission
            .player_sim(&peers[victim_idx].uid)
            .unwrap()
            .vitals
            .bleeding_sources,
        0
    );

    // Resolve ballistic rifle shot & melee slash from Peer 0 toward the nearby infected.
    let target_pos = coord.creature_ai.agent(close_zmb_id).unwrap().position;
    let dx = target_pos[0] - p0_pos.x;
    let dy = (target_pos[1] + 1.1) - (p0_pos.y + 1.1);
    let dz = target_pos[2] - p0_pos.z;
    let len = (dx * dx + dy * dy + dz * dz).sqrt().max(0.001);
    let dir = [dx / len, dy / len, dz / len];

    let shot = coord
        .resolve_player_raycast_or_melee(
            &mut input,
            peers[0].session,
            [p0_pos.x, p0_pos.y + 1.1, p0_pos.z],
            dir,
            Some(BallisticProfile::rifle_556()),
            None,
            50.0,
            &journal,
        )
        .expect("ballistic raycast should hit infected");
    assert!(shot.health_damage_applied > 0.0);

    // Finish creature with knife slash if still alive -> verify kill + UpdateDayZCreature(56) + drop.
    if !shot.killed {
        let _ = coord.resolve_player_raycast_or_melee(
            &mut input,
            peers[0].session,
            [p0_pos.x, p0_pos.y + 1.1, p0_pos.z],
            dir,
            None,
            Some(MeleeProfile::knife_slash()),
            5.0,
            &journal,
        );
    }

    // Verify wire packets emitted to victim include ERPC damage/shock/thermometer or UpdateVehicle/UpdateDayZCreature.
    let mut dec = [0u8; 4096];
    let mut saw_erpc_damage = false;
    let mut saw_erpc_shock_or_temp = false;
    let mut saw_health_update = false;
    for (idx, (dest, wire)) in tx_log.borrow().iter().enumerate() {
        if idx < tx_before_combat || *dest != peers[victim_idx].source {
            continue;
        }
        let mut used = dec.len() as u64;
        if peers[victim_idx]
            .client
            .receive_local(server_addr, wire, &mut dec, &mut used)
            .is_err()
        {
            continue;
        }
        if let Ok(msgs) = decode_message_packet(&dec[24..used as usize]) {
            for m in msgs {
                match m {
                    ReplicationMessage::ScriptRPC(rpc) => {
                        if rpc.rpc_type == ERPC_DAMAGE_VALUE_SYNC {
                            saw_erpc_damage = true;
                        }
                        if rpc.rpc_type == ERPC_SHOCK || rpc.rpc_type == ERPC_SYNC_THERMOMETER {
                            saw_erpc_shock_or_temp = true;
                        }
                    }
                    ReplicationMessage::UpdatePerson(_)
                    | ReplicationMessage::UpdateInventoryItem(_)
                    | ReplicationMessage::UpdateWeapon(_)
                    | ReplicationMessage::UpdateMagazine(_)
                    | ReplicationMessage::UpdateItemRadio(_)
                    | ReplicationMessage::UpdateItemTransmitter(_)
                    | ReplicationMessage::UpdateEntityAi(_)
                    | ReplicationMessage::UpdateBuilding(_)
                    | ReplicationMessage::UpdateVehicle(_)
                    | ReplicationMessage::UpdateCar(_)
                    | ReplicationMessage::UpdateTransport(_)
                    | ReplicationMessage::UpdateDayZCreature(_) => {
                        saw_health_update = true;
                    }
                    _ => {}
                }
            }
        }
    }
    assert!(saw_erpc_damage, "expected ERPC_DAMAGE_VALUE_SYNC");
    assert!(saw_erpc_shock_or_temp, "expected ERPC_SHOCK or ERPC_SYNC_THERMOMETER");
    assert!(saw_health_update, "expected UpdateVehicle(36) or UpdateDayZCreature(56) health sync");
    let _ = inf_net_id;

    // Exercise RpcRateLimiter against instant ChatMessage(12) & Input9 floods from Peer 1.
    let mut chat_buf = Vec::new();
    dayz_session::handshake::post_ccca_wire::ChatMessage {
        channel: 0,
        quality: 0.0,
        sender: peers[1].uid.clone(),
        text: "flood".to_owned(),
    }
    .encode_into(&mut chat_buf)
    .unwrap();
    for _ in 0..24 {
        coord.handle_game_message(&mut input, peers[1].session, peers[1].source, &chat_buf, &journal);
    }
    assert!(
        coord.rate_limited_packets > 0,
        "expected RpcRateLimiter to drop excess burst packets cleanly"
    );

    // Shut down persistence cleanly and verify storage_1/world_objects.bin survives reload.
    coord.shutdown_persistence();
    let wo_path = persistence_dir.join(WORLD_OBJECTS_FILENAME);
    assert!(wo_path.is_file(), "world_objects.bin should exist on disk");
    assert!(std::fs::metadata(&wo_path).unwrap().len() > 20);
    let reopened_store = AsyncWorldObjectStore::open(&persistence_dir).unwrap();
    assert!(!reopened_store.is_empty(), "reopened AsyncWorldObjectStore should retain objects");
    let _ = reopened_store.shutdown_and_flush();
}

#[test]
fn multiclient_wave8_ai_combat_survival_and_world_persistence_soak() {
    use dayz_config::{beta_config::DedicatedServerConfig, cli_compat::DedicatedCliArgs};
    use dayz_enforce::{
        combat::{ArmorProfile, BallisticProfile},
        storage_file::{AsyncFilePlayersDb, FilePlayersDb},
        world_storage::{AsyncWorldObjectStore, WORLD_OBJECTS_FILENAME},
    };
    use dayz_world::{
        TerrainHeightfield,
        replication_wire::{
            CreateDayZCreatureMsg, DEFAULT_ANIMAL_INITIAL_STATE_BYTES,
            DEFAULT_INFECTED_INITIAL_STATE_BYTES, InteractBuildingMsg, InventoryCommandMsg,
            ReplicationMessage, decode_message_packet,
        },
    };

    let root = diagnostic_report_case();
    std::fs::create_dir_all(root.join("dta")).unwrap();
    std::fs::create_dir_all(root.join("addons")).unwrap();
    let mut fake_pbo = vec![b'P', b'B', b'O', 0x00];
    fake_pbo.extend_from_slice(&[0x33; 20]);
    std::fs::write(root.join("dta/bin.pbo"), &fake_pbo).unwrap();
    std::fs::write(root.join("addons/worlds_chernarusplus.pbo"), &fake_pbo).unwrap();
    let mpmissions = root.join("mpmissions");
    let mission_dir = mpmissions.join("dayzOffline.chernarusplus");
    let persistence_dir = root.join("storage_1");
    std::fs::create_dir_all(&mission_dir).unwrap();
    std::fs::create_dir_all(&persistence_dir).unwrap();

    let spawn_xml = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<playerspawnpoints><fresh><spawn_params><min_dist_infected>30.0</min_dist_infected><max_dist_infected>70.0</max_dist_infected><min_dist_player>25.0</min_dist_player><max_dist_player>70.0</max_dist_player><min_dist_static>0.5</min_dist_static><max_dist_static>2.0</max_dist_static></spawn_params><generator_params><grid_density>4</grid_density><grid_width>40.0</grid_width><grid_height>40.0</grid_height><min_dist_static>0.5</min_dist_static><max_dist_static>2.0</max_dist_static><min_steepness>-45.0</min_steepness><max_steepness>45.0</max_steepness></generator_params><group_params><enablegroups>true</enablegroups><groups_as_regular>false</groups_as_regular><lifetime>360.0</lifetime><counter>-1</counter></group_params><generator_posbubbles><group name="MC8Bubble"><pos x="12030.0" y="0.0" z="3530.0" /></group></generator_posbubbles></fresh></playerspawnpoints>"#;
    let cfg = DedicatedServerConfig::from_raw_texts(
        "hostname=\"Wave8 MC Soak\"; maxPlayers=16; verifySignatures=0; class Missions { class DayZ { template=\"dayzOffline.chernarusplus\"; }; };",
        DedicatedCliArgs {
            persistence_dir: Some(persistence_dir.clone()),
            ..Default::default()
        },
        &mpmissions,
        "<types/>",
        spawn_xml,
    )
    .unwrap();

    let async_db = AsyncFilePlayersDb::open(&persistence_dir).unwrap();
    let world_store = AsyncWorldObjectStore::open(&persistence_dir).unwrap();
    let mut coord = super::stage4::Stage4Coordinator::from_dedicated_config_async_with_world_store(
        &cfg,
        Some(&root),
        async_db,
        world_store,
    );
    let tf = TerrainHeightfield::from_heights(256, 256, 64.0, vec![10.0; 256 * 256]).unwrap();
    coord.terrain = Some(tf.clone());
    coord.world_runtime = coord.world_runtime.clone().with_terrain(tf);

    let journal = Rc::new(RefCell::new(Vec::new()));
    let (server_addr, mut input, _sp, tx_log, mut peers) =
        spawn_paired_multi_peers(4, 37200, &mut coord, &journal);
    assert!(coord.creatures_spawned > 0);

    // Verify Bubble replication emits safe CreateDayZCreature(55) (68B infected / 74B animal).
    let tx_before = tx_log.borrow().len();
    for _ in 0..8 {
        coord.tick_world(&mut input, 60, &journal);
    }
    let mut dec = [0u8; 4096];
    let mut creature_creates = 0usize;
    for (_idx, (dest, wire)) in tx_log.borrow().iter().enumerate() {
        if *dest != peers[0].source {
            continue;
        }
        let mut used = dec.len() as u64;
        if peers[0]
            .client
            .receive_local(server_addr, wire, &mut dec, &mut used)
            .is_err()
        {
            continue;
        }
        if let Ok(msgs) = decode_message_packet(&dec[24..used as usize]) {
            for m in msgs {
                if let ReplicationMessage::CreateDayZCreature(cdc) = m {
                    let _: CreateDayZCreatureMsg = cdc.clone();
                    assert!(cdc.has_safe_initial_state());
                    let init_len = cdc.initial_state.as_ref().unwrap().len();
                    assert!(
                        init_len == DEFAULT_INFECTED_INITIAL_STATE_BYTES
                            || init_len == DEFAULT_ANIMAL_INITIAL_STATE_BYTES
                    );
                    creature_creates += 1;
                }
            }
        }
    }
    let _ = tx_before;
    assert!(creature_creates > 0, "expected CreateDayZCreature(55) replication in bubble");

    // Equip armor on Peer 1 and resolve ballistic shot from Peer 0 -> Peer 1.
    coord.sessions.get_mut(&peers[1].session).unwrap().armor =
        ArmorProfile::plate_carrier_and_helmet();
    let p0_pos = coord.enforce_mission.player_sim(&peers[0].uid).unwrap().position;
    let p1_pos = coord.enforce_mission.player_sim(&peers[1].uid).unwrap().position;
    let dx = p1_pos.x - p0_pos.x;
    let dy = (p1_pos.y + 1.0) - (p0_pos.y + 1.0);
    let dz = p1_pos.z - p0_pos.z;
    let len = (dx * dx + dy * dy + dz * dz).sqrt().max(0.001);
    if len < 200.0 {
        let hit = coord.resolve_player_raycast_or_melee(
            &mut input,
            peers[0].session,
            [p0_pos.x, p0_pos.y + 1.0, p0_pos.z],
            [dx / len, dy / len, dz / len],
            Some(BallisticProfile::rifle_556()),
            None,
            250.0,
            &journal,
        );
        if let Some(h) = hit {
            assert!(h.armor_mitigation >= 0.0);
        }
    }

    // Toggle a door (InteractBuilding 100) and drop an item (InventoryCommand 122) -> world_objects.bin.
    let p2_pos = coord.enforce_mission.player_sim(&peers[2].uid).unwrap().position;
    coord
        .gameplay_rpc
        .register_building(dayz_enforce::gameplay_rpc::BuildingState::new(
            0x000B_0001,
            p2_pos,
            4,
        ));
    let door_pkt = ReplicationMessage::InteractBuilding(InteractBuildingMsg {
        building: 0x000B_0001,
        door: 2,
    })
    .encode_framed()
    .unwrap();
    coord.handle_game_message(&mut input, peers[2].session, peers[2].source, &door_pkt, &journal);
    let drop_pkt = ReplicationMessage::InventoryCommand(InventoryCommandMsg {
        object: 0x000C_0009,
        buff: vec![1, 2, 3],
    })
    .encode_framed()
    .unwrap();
    coord.handle_game_message(&mut input, peers[3].session, peers[3].source, &drop_pkt, &journal);

    coord.shutdown_persistence();
    assert!(persistence_dir.join(WORLD_OBJECTS_FILENAME).is_file());
    let reopened_db = FilePlayersDb::open(&persistence_dir).unwrap();
    for p in &peers {
        assert!(reopened_db.row_by_uid(&p.uid).unwrap().is_some());
    }
    let reopened_wo = AsyncWorldObjectStore::open(&persistence_dir).unwrap();
    assert!(reopened_wo.get((0x000B_0001u64 << 16) | 2).is_some());
    assert!(reopened_wo.get(0x000C_0009u64).is_some());
    let _ = reopened_wo.shutdown_and_flush();
}

#[test]
fn wave9_production_ops_rcon_acl_scheduler_mods_and_sigver2() {
    use dayz_config::{
        admin_lists::{AccessControlLists, BeServerConfig},
        beta_config::DedicatedServerConfig,
        cli_compat::DedicatedCliArgs,
        messages_xml::MessagesConfig,
    };
    use dayz_enforce::{
        scheduler::{ScheduledMessageRule, ServerMessageScheduler},
        storage_file::AsyncFilePlayersDb,
        world_storage::AsyncWorldObjectStore,
    };
    use dayz_session::rcon::{
        BeRconClientCodec, BeRconConfig, BeRconServerPacket, BeRconUdpEndpoint,
    };
    use dayz_world::replication_wire::{MissionHeaderMsg, merge_addon_lists};
    use std::net::{SocketAddr, UdpSocket};

    let root = diagnostic_report_case();
    std::fs::create_dir_all(root.join("dta")).unwrap();
    std::fs::create_dir_all(root.join("addons")).unwrap();
    std::fs::create_dir_all(root.join("keys")).unwrap();
    {
        let mut bikey = Vec::new();
        bikey.extend_from_slice(b"dayz\0");
        let mut blob = Vec::with_capacity(148);
        blob.extend_from_slice(&0x0000_0006u32.to_le_bytes());
        blob.extend_from_slice(&0x0000_2400u32.to_le_bytes());
        blob.extend_from_slice(b"RSA1");
        blob.extend_from_slice(&1024u32.to_le_bytes());
        blob.extend_from_slice(&65537u32.to_le_bytes());
        blob.extend(std::iter::repeat_n(0x11u8, 128));
        bikey.extend_from_slice(&(blob.len() as u32).to_le_bytes());
        bikey.extend_from_slice(&blob);
        std::fs::write(root.join("keys/dayz.bikey"), &bikey).unwrap();
    }
    let mut fake_pbo = vec![b'P', b'B', b'O', 0x00];
    fake_pbo.extend_from_slice(&[0x33; 20]);
    std::fs::write(root.join("dta/bin.pbo"), &fake_pbo).unwrap();
    std::fs::write(root.join("addons/worlds_chernarusplus.pbo"), &fake_pbo).unwrap();

    // Mod directories (@ClientModA, @ServerModOnly)
    std::fs::create_dir_all(root.join("@ClientModA/addons")).unwrap();
    std::fs::write(root.join("@ClientModA/addons/cf_core.pbo"), &fake_pbo).unwrap();
    std::fs::create_dir_all(root.join("@ServerModOnly/addons")).unwrap();
    std::fs::write(root.join("@ServerModOnly/addons/admin_tools.pbo"), &fake_pbo).unwrap();

    let persistence_dir = root.join("storage_1");
    let mpmissions = root.join("mpmissions");
    let profiles_dir = root.join("profiles");
    std::fs::create_dir_all(&persistence_dir).unwrap();
    std::fs::create_dir_all(mpmissions.join("dayzOffline.chernarusplus")).unwrap();
    std::fs::create_dir_all(&profiles_dir).unwrap();

    let ban_path = profiles_dir.join("ban.txt");
    let whitelist_path = profiles_dir.join("whitelist.txt");
    let banned_steam = "76561198000000999";
    let allowed_steam = "76561198000001000";
    std::fs::write(&ban_path, format!("{banned_steam}\n")).unwrap();
    std::fs::write(&whitelist_path, format!("{allowed_steam}\n")).unwrap();
    let acl = AccessControlLists::from_files(Some(ban_path.clone()), Some(whitelist_path.clone()))
        .unwrap();

    let msgs_cfg = MessagesConfig::parse_str(
        "<messages><message><delay>0</delay><onconnect>1</onconnect><text>Welcome to #name</text></message></messages>",
    )
    .unwrap();
    let be_cfg = BeServerConfig::parse_str("RConPassword Wave9RconPass\nRConPort 29499\nRConIP 127.0.0.1\n").unwrap();
    assert!(be_cfg.is_rcon_enabled());
    assert!(!BeServerConfig::default().is_rcon_enabled());

    let cfg = DedicatedServerConfig::from_raw_texts(
        "hostname=\"Wave9 Prod\"; maxPlayers=16; verifySignatures=2; enableWhitelist=1; class Missions { class DayZ { template=\"dayzOffline.chernarusplus\"; }; };",
        DedicatedCliArgs {
            persistence_dir: Some(persistence_dir.clone()),
            profiles_dir: Some(profiles_dir),
            mods: vec!["@ClientModA".to_owned()],
            server_mods: vec!["@ServerModOnly".to_owned()],
            verify_signatures: Some(2),
            ..Default::default()
        },
        &mpmissions,
        "<types/>",
        FALLBACK_CHERNARUS_SPAWN_XML,
    )
    .unwrap()
    .with_ops_configs(
        msgs_cfg,
        None,
        be_cfg,
        None,
        acl,
        Some(ban_path.clone()),
        Some(whitelist_path),
    )
    .unwrap();

    let async_db = AsyncFilePlayersDb::open(&persistence_dir).unwrap();
    let world_store = AsyncWorldObjectStore::open(&persistence_dir).unwrap();
    let mut coord = super::stage4::Stage4Coordinator::from_dedicated_config_async_with_world_store(
        &cfg,
        Some(&root),
        async_db,
        world_store,
    );

    assert_eq!(coord.sig_ver_required, 2);
    assert!(coord.mods_loaded.len() >= 2, "expected client and server mods tracked");
    assert!(coord.pbo_engine.is_some());
    assert!(!coord.is_identity_whitelisted(76561198000000002, "RandomUid"));
    assert!(coord.is_identity_whitelisted(76561198000001000, "AllowedUid"));
    assert!(coord.is_identity_banned(76561198000000999, "AnyUid"));

    // Fail-closed verifySignatures=2 rejects missing/invalid manifest & tracks pbo_verifications_rejected.
    let (verdict, _, _) = coord.evaluate_content_verdict(None);
    assert_eq!(verdict, ContentVerdict::Rejected { code: 0x71 });

    // MissionHeader(20).addOns merges client mods without server-only mods and deduplicates case-insensitively.
    let merged = merge_addon_lists(&["DZ_Data".to_owned()], &coord.client_mods);
    assert_eq!(merged, vec!["DZ_Data", "@ClientModA"]);
    let mh = MissionHeaderMsg::default().with_extra_addons(&coord.client_mods);
    assert!(mh.add_ons.iter().any(|a| a == "@ClientModA"));
    assert!(!mh.add_ons.iter().any(|a| a == "@ServerModOnly"));

    // Allow synthetic spawn_paired_multi_peers (no Channel 1 PBO manifest) while keeping whitelist enabled.
    coord.sig_ver_required = 0;

    // Spawn 1 admitted peer and verify onconnect welcome message increments scheduled_messages_sent.
    let journal = Rc::new(RefCell::new(Vec::new()));
    let (_server_addr, mut input, _sp, _tx_log, peers) =
        spawn_paired_multi_peers(1, 37500, &mut coord, &journal);
    assert!(coord.scheduled_messages_sent >= 1, "expected onconnect welcome broadcast");

    // Scheduled deadline rule expands #name/#tmin and triggers shutdown_requested_reason when due.
    coord.message_scheduler = ServerMessageScheduler::with_start_ms(
        0,
        vec![ScheduledMessageRule::new(0, 0, 1, false, true, "Restarting #name in #tmin min")],
    );
    coord.tick_world(&mut input, 25, &journal);
    let later_ms = coord.elapsed_ms().saturating_add(65_000);
    coord.scheduled_buf.clear();
    coord
        .message_scheduler
        .tick(later_ms, &coord.server_name, &mut coord.scheduled_buf);
    assert!(coord.message_scheduler.is_shutdown_due());

    // Live non-blocking BERCon v2 UDP round-trip: deny bad password, accept good password, run commands.
    let rcon_addr: SocketAddr = "127.0.0.1:0".parse().unwrap();
    let mut rcon =
        BeRconUdpEndpoint::bind(rcon_addr, BeRconConfig::new("Wave9RconPass")).unwrap();
    let bound_rcon = rcon.local_addr().unwrap();
    let bad_client = UdpSocket::bind("127.0.0.1:0").unwrap();
    bad_client
        .set_read_timeout(Some(std::time::Duration::from_millis(500)))
        .unwrap();
    let bad_login = BeRconClientCodec::encode_login("WrongPass").unwrap();
    bad_client.send_to(&bad_login, bound_rcon).unwrap();
    let _ = rcon.poll(16, 10, |admin, _seq, cmd| {
        coord.handle_rcon_command(&mut input, admin, cmd, &journal)
    });
    let mut rx = [0u8; 2048];
    let (n, _) = bad_client.recv_from(&mut rx).unwrap();
    assert_eq!(
        BeRconClientCodec::decode_server_packet(&rx[..n]).unwrap(),
        BeRconServerPacket::LoginResult { accepted: false }
    );

    let admin_client = UdpSocket::bind("127.0.0.1:0").unwrap();
    admin_client
        .set_read_timeout(Some(std::time::Duration::from_millis(500)))
        .unwrap();
    let good_login = BeRconClientCodec::encode_login("Wave9RconPass").unwrap();
    admin_client.send_to(&good_login, bound_rcon).unwrap();
    let _ = rcon.poll(16, 4_000, |admin, _seq, cmd| {
        coord.handle_rcon_command(&mut input, admin, cmd, &journal)
    });
    let (n, _) = admin_client.recv_from(&mut rx).unwrap();
    assert_eq!(
        BeRconClientCodec::decode_server_packet(&rx[..n]).unwrap(),
        BeRconServerPacket::LoginResult { accepted: true }
    );

    let cmds = [
        "players",
        "say -1 RconHello",
        "missions",
        &format!("addBan 76561198000000888 0 cheat"),
        "bans",
        "removeBan 1",
        "reloadbans",
        "#shutdown",
    ];
    for (seq_idx, cmd_text) in cmds.iter().enumerate() {
        let pkt = BeRconClientCodec::encode_command(seq_idx as u8, cmd_text).unwrap();
        admin_client.send_to(&pkt, bound_rcon).unwrap();
        let _ = rcon.poll(16, 4_030 + (seq_idx as u64) * 10, |admin, _seq, cmd| {
            coord.handle_rcon_command(&mut input, admin, cmd, &journal)
        });
        let (n, _) = admin_client.recv_from(&mut rx).unwrap();
        match BeRconClientCodec::decode_server_packet(&rx[..n]).unwrap() {
            BeRconServerPacket::CommandResponse { seq, .. }
            | BeRconServerPacket::KeepaliveAck { seq } => assert_eq!(seq, seq_idx as u8),
            other => panic!("expected CommandResponse/KeepaliveAck for '{cmd_text}', got {other:?}"),
        }
    }
    assert_eq!(coord.rcon_commands_handled, cmds.len() as u64);
    assert_eq!(
        coord.shutdown_requested_reason.as_deref(),
        Some("rcon_shutdown")
    );
    assert!(coord.admin_audit.len() >= 5);

    // Trigger RCON kick on connected peer.
    let kick_pkt = BeRconClientCodec::encode_command(
        cmds.len() as u8,
        &format!("kick {} testkick", peers[0].dpnid),
    )
    .unwrap();
    admin_client.send_to(&kick_pkt, bound_rcon).unwrap();
    let _ = rcon.poll(16, 200, |admin, _seq, cmd| {
        coord.handle_rcon_command(&mut input, admin, cmd, &journal)
    });
    assert!(!coord.sessions.contains_key(&peers[0].session));
    assert_eq!(coord.world_runtime.client_count(), 0);

    coord.shutdown_persistence();
}

#[test]
fn multiclient_wave9_rcon_acl_scheduler_and_long_churn() {
    use dayz_config::{
        admin_lists::{AccessControlLists, BeServerConfig},
        beta_config::DedicatedServerConfig,
        cli_compat::DedicatedCliArgs,
        messages_xml::MessagesConfig,
    };
    use dayz_enforce::{
        storage_file::AsyncFilePlayersDb,
        world_storage::AsyncWorldObjectStore,
    };
    use dayz_session::rcon::BeRconCommand;
    use dayz_world::replication_wire::{LogoutRequestMsg, ReplicationMessage};

    let root = diagnostic_report_case();
    std::fs::create_dir_all(root.join("dta")).unwrap();
    std::fs::create_dir_all(root.join("addons")).unwrap();
    let mut fake_pbo = vec![b'P', b'B', b'O', 0x00];
    fake_pbo.extend_from_slice(&[0x33; 20]);
    std::fs::write(root.join("dta/bin.pbo"), &fake_pbo).unwrap();
    std::fs::write(root.join("addons/worlds_chernarusplus.pbo"), &fake_pbo).unwrap();

    let persistence_dir = root.join("storage_1");
    let mpmissions = root.join("mpmissions");
    let profiles_dir = root.join("profiles");
    std::fs::create_dir_all(&persistence_dir).unwrap();
    std::fs::create_dir_all(mpmissions.join("dayzOffline.chernarusplus")).unwrap();
    std::fs::create_dir_all(&profiles_dir).unwrap();
    let ban_path = profiles_dir.join("ban.txt");
    std::fs::write(&ban_path, "").unwrap();

    let cfg = DedicatedServerConfig::from_raw_texts(
        "hostname=\"Wave9 MC\"; maxPlayers=16; verifySignatures=0; class Missions { class DayZ { template=\"dayzOffline.chernarusplus\"; }; };",
        DedicatedCliArgs {
            persistence_dir: Some(persistence_dir.clone()),
            profiles_dir: Some(profiles_dir),
            ..Default::default()
        },
        &mpmissions,
        "<types/>",
        FALLBACK_CHERNARUS_SPAWN_XML,
    )
    .unwrap()
    .with_ops_configs(
        MessagesConfig::default(),
        None,
        BeServerConfig::default(),
        None,
        AccessControlLists::from_files(Some(ban_path.clone()), None).unwrap(),
        Some(ban_path),
        None,
    )
    .unwrap();

    let async_db = AsyncFilePlayersDb::open(&persistence_dir).unwrap();
    let world_store = AsyncWorldObjectStore::open(&persistence_dir).unwrap();
    let mut coord = super::stage4::Stage4Coordinator::from_dedicated_config_async_with_world_store(
        &cfg,
        Some(&root),
        async_db,
        world_store,
    );
    let journal = Rc::new(RefCell::new(Vec::new()));
    let (_server_addr, mut input, _sp, _tx_log, peers) =
        spawn_paired_multi_peers(3, 37600, &mut coord, &journal);
    assert_eq!(coord.world_runtime.client_count(), 3);

    // RCON players & ban peer 0 cleanly.
    let admin_addr = "127.0.0.1:45000".parse().unwrap();
    let players_txt = coord
        .handle_rcon_command(&mut input, admin_addr, BeRconCommand::Players, &journal)
        .unwrap();
    assert!(players_txt.contains("3 players in total"));
    let _ = coord.handle_rcon_command(
        &mut input,
        admin_addr,
        BeRconCommand::Ban {
            player_id: peers[0].dpnid.max(0) as u32,
            minutes: 0,
            reason: "rule".to_owned(),
        },
        &journal,
    );
    assert_eq!(coord.bans_enforced, 1);
    assert_eq!(coord.world_runtime.client_count(), 2);

    // Logout countdown expiry on Peer 1 must also unregister_client cleanly (zero ClientBubble leak).
    let logout_pkt = ReplicationMessage::LogoutRequest(LogoutRequestMsg { logout_type: 1 })
        .encode_framed()
        .unwrap();
    coord.handle_game_message(
        &mut input,
        peers[1].session,
        peers[1].source,
        &logout_pkt,
        &journal,
    );
    for _ in 0..40 {
        coord.tick_world(&mut input, 500, &journal);
    }
    assert!(!coord.sessions.contains_key(&peers[1].session));
    assert_eq!(coord.world_runtime.client_count(), 1);

    coord.shutdown_persistence();
}

#[test]
#[ignore]
fn long_soak_120_peers_1000_ticks() {
    use dayz_enforce::{
        environment::WorldEnvironment,
        storage_file::AsyncFilePlayersDb,
        survival::{ActivityLevel, SurvivalEngine},
        world_storage::{AsyncWorldObjectStore, PersistedWorldObject, WorldObjectKind},
    };
    use dayz_world::{
        AiPlayerTarget, CreatureAiWorld, CreatureKind, NetId, PlayerSpawnRequest, TerrainHeightfield,
        WorldReplicationRuntime,
        entity::{EntityKind, MIN_SERVER_STATE_FOR_CREATE, NetworkObjectSpec},
    };

    let root = diagnostic_report_case();
    let persistence_dir = root.join("storage_long_soak");
    std::fs::create_dir_all(&persistence_dir).unwrap();

    let mut players_db = AsyncFilePlayersDb::open(&persistence_dir).unwrap();
    let mut world_store = AsyncWorldObjectStore::open(&persistence_dir).unwrap();
    let tf = TerrainHeightfield::from_heights(256, 256, 64.0, vec![12.0; 256 * 256]).unwrap();
    let mut world = WorldReplicationRuntime::new(MIN_SERVER_STATE_FOR_CREATE, 1000.0)
        .unwrap()
        .with_terrain(tf.clone());
    let mut ai = CreatureAiWorld::new(512);
    for i in 0..500u64 {
        let pos = [
            2000.0 + ((i % 25) as f32) * 80.0,
            12.0,
            2000.0 + ((i / 25) as f32) * 80.0,
        ];
        if let Some(cid) = ai.spawn_agent(CreatureKind::Infected, "ZmbM_PatrolNormal_Autumn", pos, 30.0, Some(&tf))
            && let Ok(nid) = world.spawn_world_object(
                NetworkObjectSpec {
                    kind: EntityKind::DayZCreature,
                    shape: "ZmbM_PatrolNormal_Autumn".to_owned(),
                    position: pos,
                    ..Default::default()
                },
                0,
            )
        {
            ai.bind_net_id(cid, nid);
        }
    }
    for i in 0..2000u64 {
        let pos = [
            1500.0 + ((i % 50) as f32) * 60.0,
            12.0,
            1500.0 + ((i / 50) as f32) * 60.0,
        ];
        let _ = world.spawn_world_object(
            NetworkObjectSpec {
                kind: EntityKind::Item,
                shape: "TacticalBaconCan".to_owned(),
                position: pos,
                ..Default::default()
            },
            0,
        );
        let _ = world_store.upsert(PersistedWorldObject {
            object_id: i + 1,
            kind: WorldObjectKind::DynamicLoot,
            classname: "TacticalBaconCan".to_owned(),
            position: pos,
            yaw: 0.0,
            health01: 1.0,
            state_flags: 0,
            payload: Vec::new(),
        });
    }
    let _ = world_store.flush_blocking();

    const PEERS: usize = 120;
    const TICKS: usize = 1000;
    let mut vitals = vec![dayz_enforce::player_sim::PlayerVitals::default(); PEERS];
    let mut staminas = vec![100.0f32; PEERS];
    let mut positions = vec![[0.0f32; 3]; PEERS];
    for i in 0..PEERS {
        let dpnid = (i + 1) as u32;
        world.register_client(dpnid).unwrap();
        let pos = [
            2200.0 + ((i % 12) as f32) * 140.0,
            12.0,
            2200.0 + ((i / 12) as f32) * 140.0,
        ];
        positions[i] = pos;
        let _ = world
            .spawn_player(
                dpnid,
                PlayerSpawnRequest {
                    full_name: format!("Soak_{dpnid}"),
                    face: "SurvivorM_Mirek".to_owned(),
                    position: pos,
                    yaw_radians: 0.0,
                    stance: 0,
                    snap_to_terrain: true,
                },
                0,
            )
            .unwrap();
    }

    let env = WorldEnvironment::chernarus_plus();
    let survival = SurvivalEngine::default();
    let mut targets_buf = Vec::with_capacity(PEERS);
    let mut tick_us = Vec::with_capacity(TICKS);
    let mut churned_entities: Vec<NetId> = Vec::with_capacity(16);

    for tick in 0..TICKS {
        let t0 = std::time::Instant::now();
        let now_ms = (tick as u64) * 33;
        let now_secs = (now_ms as f64) / 1000.0;

        // Exercise periodic player & world-object churn cleanly without unbounded leaks.
        if tick % 25 == 0 {
            let churn_dpnid = ((tick / 25) % PEERS + 1) as u32;
            let idx = (churn_dpnid - 1) as usize;
            let _ = world.unregister_client(churn_dpnid);
            world.register_client(churn_dpnid).unwrap();
            let _ = world
                .spawn_player(
                    churn_dpnid,
                    PlayerSpawnRequest {
                        full_name: format!("Soak_{churn_dpnid}"),
                        face: "SurvivorM_Mirek".to_owned(),
                        position: positions[idx],
                        yaw_radians: 0.0,
                        stance: 0,
                        snap_to_terrain: true,
                    },
                    now_ms,
                )
                .unwrap();

            for nid in churned_entities.drain(..) {
                let _ = world.despawn_world_object(nid);
            }
            for k in 0..4 {
                if let Ok(nid) = world.spawn_world_object(
                    NetworkObjectSpec {
                        kind: EntityKind::Item,
                        shape: "BandageDressing".to_owned(),
                        position: [positions[idx][0] + k as f32, 12.0, positions[idx][2]],
                        ..Default::default()
                    },
                    now_ms,
                ) {
                    churned_entities.push(nid);
                }
            }
        }

        targets_buf.clear();
        for i in 0..PEERS {
            let dpnid = (i + 1) as u32;
            positions[i][0] += ((tick as f32 * 0.05 + i as f32).cos()) * 0.12;
            positions[i][2] += ((tick as f32 * 0.05 + i as f32).sin()) * 0.12;
            let _ = world.update_player_state(dpnid, positions[i], 0.0, 0, now_ms);
            let _ = survival.step_player(
                &mut vitals[i],
                &mut staminas[i],
                &env,
                ActivityLevel::Walk,
                false,
                0.033,
            );
            targets_buf.push(AiPlayerTarget {
                player_id: u64::from(dpnid),
                position: positions[i],
                noise_radius: 12.0,
            });
        }
        let _ = ai.tick_ai_parallel(0.033, &targets_buf, Some(&tf), None);
        let _ = world.tick_replication_parallel(now_secs, false).unwrap();
        if tick % 20 == 0 {
            let _ = world_store.upsert(PersistedWorldObject {
                object_id: ((tick as u64) % 200) + 1,
                kind: WorldObjectKind::DynamicLoot,
                classname: "TacticalBaconCan".to_owned(),
                position: positions[0],
                yaw: 0.0,
                health01: 1.0,
                state_flags: (tick & 1) as u32,
                payload: Vec::new(),
            });
            let _ = world_store.submit_if_dirty();
            let _ = players_db.submit_if_dirty();
        }
        tick_us.push(t0.elapsed().as_micros().min(u64::MAX as u128) as u64);
    }

    for i in 0..PEERS {
        let _ = world.unregister_client((i + 1) as u32);
    }
    for nid in churned_entities.drain(..) {
        let _ = world.despawn_world_object(nid);
    }
    let _ = world.tick_replication_parallel(100.0, false).unwrap();
    let _ = world_store.shutdown_and_flush();
    let _ = players_db.shutdown_and_flush();

    let mut early = tick_us[50..250].to_vec();
    let mut late = tick_us[750..1000].to_vec();
    early.sort_unstable();
    late.sort_unstable();
    let pct = |v: &[u64], p: usize| v[((v.len() - 1) * p) / 100];
    let early_p99 = pct(&early, 99);
    let late_p50 = pct(&late, 50);
    let late_p95 = pct(&late, 95);
    let late_p99 = pct(&late, 99);
    let max_tick_us = *tick_us.iter().max().unwrap();

    println!(
        "{}",
        serde_json::json!({
            "mode": "long_soak_120_peers_1000_ticks",
            "peers": PEERS,
            "ticks": TICKS,
            "early_p99_us": early_p99,
            "late_p50_us": late_p50,
            "late_p95_us": late_p95,
            "late_p99_us": late_p99,
            "max_tick_us": max_tick_us,
            "final_client_count": world.client_count(),
            "final_registry_total": world.registry().total_count(),
            "final_registry_active": world.registry().active_count(),
            "final_spatial_grid_len": world.spatial_grid().len(),
            "final_pending_purge": world.pending_purge_count(),
        })
    );

    assert_eq!(world.client_count(), 0);
    assert_eq!(world.registry().total_count(), world.registry().active_count());
    assert_eq!(world.spatial_grid().len(), world.registry().active_count());
    assert!(late_p99 <= 15_000, "late_p99={late_p99} exceeded 15ms");
    assert!(max_tick_us < 33_333, "max_tick_us={max_tick_us} exceeded 33.33ms");
    assert!(
        late_p99 <= (early_p99 * 5 / 4).max(early_p99 + 500),
        "late_p99={late_p99} regressed vs early_p99={early_p99}"
    );
}

#[test]
fn wave9_live_fix_nonblocking_admission_clientstate3_and_spawn_gate() {
    exercise_spawn_gate(false);
}

#[test]
fn protected_login_needs_both_approvals_and_honors_steam_revocation() {
    exercise_spawn_gate(true);
}

fn exercise_spawn_gate(protected: bool) {
    use dayz_session::battleye::{Event as ProviderEvent, Protection, Provider};

    // Synthetic provider, scoped to this test. Release a fresh approval only
    // when the test explicitly queues one after PBO completion.
    struct TestProvider(Rc<RefCell<Option<ProviderEvent>>>);
    impl Provider for TestProvider {
        fn tick(&mut self) -> std::io::Result<()> {
            Ok(())
        }
        fn add(&mut self, _: u64, _: u64, _: std::net::SocketAddrV4, _: &str) -> bool {
            true
        }
        fn remove(&mut self, _: u64) {}
        fn receive(&mut self, _: u64, frame: &[u8]) -> bool {
            frame == [42, 1]
        }
        fn poll(&mut self) -> std::io::Result<Option<ProviderEvent>> {
            Ok(self.0.borrow_mut().take())
        }
    }
    use dayz_config::{
        admin_lists::{AccessControlLists, BeServerConfig},
        beta_config::DedicatedServerConfig,
        cli_compat::DedicatedCliArgs,
        messages_xml::MessagesConfig,
    };
    use dayz_enforce::{
        storage_file::AsyncFilePlayersDb,
        world_storage::AsyncWorldObjectStore,
    };
    use dayz_pbo::{
        catalog::bohemia_crc32,
        wire::{
            CompressionType, PBO_CHANNEL_CHALLENGE, PBO_CHANNEL_MANIFEST, PBO_CHANNEL_VERDICT,
            PboChallengeMessage, PboChallengeModsMessage, PboManifestMessage, PboVerdictMessage,
            SegmentedDataReceiver,
        },
        wire_structured::{StructuredPboMessage, encode_structured_segmented_outbound},
    };
    use dayz_session::handshake::post_ccca_wire::{
        ClientStateMessage, CreateIdentityMessage, LoginDataMessage, ZeroizingTicket,
    };
    use dayz_transport::{
        control_event_windows::OwnedControlEvent, local_receive::local_fallback_payload,
        peer_keys_windows::PeerKeyProvider, processed_hash::processed_output_hash,
        receive_crypto_windows::HashMode, rsa_public_windows::RsaBindingProvider,
        state_one_windows::WindowsStateOneBackend,
    };

    let root = diagnostic_report_case();
    std::fs::create_dir_all(root.join("dta")).unwrap();
    std::fs::create_dir_all(root.join("addons")).unwrap();
    std::fs::create_dir_all(root.join("keys")).unwrap();
    {
        let mut bikey = Vec::new();
        bikey.extend_from_slice(b"dayz\0");
        let mut blob = Vec::with_capacity(148);
        blob.extend_from_slice(&0x0000_0006u32.to_le_bytes());
        blob.extend_from_slice(&0x0000_2400u32.to_le_bytes());
        blob.extend_from_slice(b"RSA1");
        blob.extend_from_slice(&1024u32.to_le_bytes());
        blob.extend_from_slice(&65537u32.to_le_bytes());
        blob.extend(std::iter::repeat_n(0x11u8, 128));
        bikey.extend_from_slice(&(blob.len() as u32).to_le_bytes());
        bikey.extend_from_slice(&blob);
        std::fs::write(root.join("keys/dayz.bikey"), &bikey).unwrap();
    }
    let gproj_bytes = b"GameProject { ID=\"DayZ\"; }\n";
    std::fs::write(root.join("dayz.gproj"), gproj_bytes).unwrap();
    let expected_gproj = bohemia_crc32(gproj_bytes);

    let mut fake_pbo = vec![b'P', b'B', b'O', 0x00];
    fake_pbo.extend_from_slice(&[0x33; 20]);
    std::fs::write(root.join("dta/bin.pbo"), &fake_pbo).unwrap();
    std::fs::write(root.join("addons/worlds_chernarusplus.pbo"), &fake_pbo).unwrap();
    std::fs::create_dir_all(root.join("@ClientModA/addons")).unwrap();
    std::fs::write(root.join("@ClientModA/addons/cf_core.pbo"), &fake_pbo).unwrap();

    let persistence_dir = root.join("storage_1");
    let mpmissions = root.join("mpmissions");
    std::fs::create_dir_all(&persistence_dir).unwrap();
    std::fs::create_dir_all(mpmissions.join("dayzOffline.chernarusplus")).unwrap();

    let cfg = DedicatedServerConfig::from_raw_texts(
        "hostname=\"Wave9 LiveFix\"; maxPlayers=16; verifySignatures=2; class Missions { class DayZ { template=\"dayzOffline.chernarusplus\"; }; };",
        DedicatedCliArgs {
            persistence_dir: Some(persistence_dir.clone()),
            mods: vec!["@ClientModA".to_owned()],
            verify_signatures: Some(2),
            ..Default::default()
        },
        &mpmissions,
        "<types/>",
        FALLBACK_CHERNARUS_SPAWN_XML,
    )
    .unwrap()
    .with_ops_configs(
        MessagesConfig::default(),
        None,
        BeServerConfig::default(),
        None,
        AccessControlLists::default(),
        None,
        None,
    )
    .unwrap();

    let async_db = AsyncFilePlayersDb::open(&persistence_dir).unwrap();
    let world_store = AsyncWorldObjectStore::open(&persistence_dir).unwrap();
    let mut coord = super::stage4::Stage4Coordinator::from_dedicated_config_async_with_world_store(
        &cfg,
        Some(&root),
        async_db,
        world_store,
    );
    assert_eq!(coord.pbo_config.expected_gproj_hash, Some(expected_gproj));
    assert!(coord.pbo_config.enforce_transfer_id);
    assert_eq!(
        coord.pbo_engine.as_ref().unwrap().policy().expected_gproj_hash,
        Some(expected_gproj)
    );

    let event = Rc::new(RefCell::new(None));
    if protected {
        coord.battleye = Some(Protection::start(TestProvider(event.clone()), 42).unwrap());
    }
    // Create one paired client at AuthTicketComplete.
    let setup_peer = |port: u16, steam_id: u64| {
        let client_rsa_provider = RsaBindingProvider::new(1).unwrap();
        let rsa_provider = RsaBindingProvider::new(1).unwrap();
        let (mut left, mut right) = (None, None);
        assert_eq!(rsa_provider.provision(&mut left, &mut right), 0);
        let rsa = right.unwrap();
        let server_addr = SocketAddr::new(Ipv4Addr::LOCALHOST.into(), 29402);
        let mut server_peers = PeerKeyProvider::new(4, HashMode::Ephemeral).unwrap();
        let mut manager = WindowsInputManager::new(
            HandshakeOwner::new(4, 4).unwrap(),
            OuterAssociations::new(256, 4).unwrap(),
            ManagerControl {
                state: 0,
                flag: false,
                timer_bits: 0,
            },
            ControlValues {
                client: 0,
                server: 0,
            },
            OwnedControlEvent::new(false, false).unwrap(),
        );
        manager.set_steam_auth_enabled(true);
        let mut policy = LocalTransportAdmission::with_policy(4, true, Duration::from_secs(120));
        let mut services = DiagnosticServices::new(Rc::new(RefCell::new(Vec::new()))).unwrap();

        struct AutoSink {
            calls: Vec<(SocketAddr, Vec<u8>)>,
        }
        impl ReplySink for AutoSink {
            type Error = &'static str;
            fn submit(
                &mut self,
                peer: SocketAddr,
                bytes: &[u8],
            ) -> Result<RawSendOutcome, Self::Error> {
                self.calls.push((peer, bytes.to_vec()));
                Ok(RawSendOutcome::Positive { bytes: bytes.len() })
            }
        }

        let (peer, mut client, cid) = (0..32)
            .find_map(|attempt| {
                let peer = SocketAddr::new(Ipv4Addr::LOCALHOST.into(), port + attempt);
                let mut client_peers = PeerKeyProvider::new(1, HashMode::Ephemeral).unwrap();
                let mut crypto = WindowsHandshakeCrypto::new(&rsa, &rsa_provider, &mut server_peers);
                let mut client = HandshakeOwner::new(1, 1).unwrap();
                let mut wire = [0u8; 2048];
                let mut size = wire.len() as u64;
                let cid = client
                    .start_state_one(
                        dayz_session::handshake::NewStateOne {
                            source: server_addr,
                            pending: PendingSelector(0),
                            metadata: RecordMetadata {
                                association: 1,
                                route: [0; 8],
                                auxiliary: [0; 8],
                            },
                        },
                        &mut WindowsStateOneBackend::new(&client_rsa_provider, &mut client_peers),
                        &[],
                        &mut wire,
                        &mut size,
                        &mut None,
                    )
                    .unwrap()
                    .session
                    .unwrap();
                let mut sink = AutoSink { calls: Vec::new() };
                let mut out = [0u8; 2048];
                let mut count_bytes = out.len() as u64;
                let _ = manager
                    .process_with_policy(
                        peer,
                        &mut policy,
                        &mut crypto,
                        &wire[..size as usize],
                        &mut out,
                        &mut count_bytes,
                        dayz_session::handshake::manager_windows::ManagerConsumers {
                            reply: &mut sink,
                            processed: &mut services,
                        },
                    )
                    .unwrap();
                let (_, reply0) = sink.calls.pop()?;
                size = wire.len() as u64;
                client
                    .process_state_one(
                        cid,
                        &mut WindowsStateOneBackend::new(&client_rsa_provider, &mut client_peers),
                        &reply0,
                        &mut wire,
                        &mut size,
                        &mut None,
                    )
                    .unwrap();
                if local_fallback_payload(&wire[..size as usize]).is_some() {
                    return None;
                }
                count_bytes = out.len() as u64;
                let _ = manager
                    .process_with_policy(
                        peer,
                        &mut policy,
                        &mut crypto,
                        &wire[..size as usize],
                        &mut out,
                        &mut count_bytes,
                        dayz_session::handshake::manager_windows::ManagerConsumers {
                            reply: &mut sink,
                            processed: &mut services,
                        },
                    )
                    .unwrap();
                let (_, reply1) = sink.calls.pop()?;
                if local_fallback_payload(&reply1).is_some() {
                    return None;
                }
                client
                    .process_state_three(cid, &reply1, &mut [], &mut 0, &mut None)
                    .unwrap();
                wire[..38].fill(0);
                wire[..2].copy_from_slice(&36_u16.to_le_bytes());
                wire[2] = 1;
                wire[24..28].copy_from_slice(&0xbbba_1564_u32.to_le_bytes());
                wire[28..32].copy_from_slice(b"DayZ");
                let h0 = processed_output_hash(&wire[..36], 0);
                wire[4..8].copy_from_slice(&h0.to_le_bytes());
                wire[36..38].copy_from_slice(&[0x40, 36]);
                let mut c0 = 38u64;
                let wcap0 = wire.len() as u64;
                client
                    .transform_local_output(cid, &mut wire, &mut c0, wcap0)
                    .unwrap();
                if local_fallback_payload(&wire[..c0 as usize]).is_some() {
                    return None;
                }
                count_bytes = out.len() as u64;
                let _ = manager
                    .process_with_policy(
                        peer,
                        &mut policy,
                        &mut crypto,
                        &wire[..c0 as usize],
                        &mut out,
                        &mut count_bytes,
                        dayz_session::handshake::manager_windows::ManagerConsumers {
                            reply: &mut sink,
                            processed: &mut services,
                        },
                    )
                    .unwrap();
                let (_, chal_wire) = sink.calls.pop()?;
                let mut dec = [0u8; 256];
                let mut used = dec.len() as u64;
                client
                    .receive_local(server_addr, &chal_wire, &mut dec, &mut used)
                    .unwrap();
                let challenge = u32::from_le_bytes(dec[28..32].try_into().unwrap());
                const CCCA_FRAME: usize = 24 + 0x105;
                wire[..CCCA_FRAME].fill(0);
                wire[..2].copy_from_slice(&(CCCA_FRAME as u16).to_le_bytes());
                wire[2] = 1;
                wire[24..28].copy_from_slice(&0xccca_5e62_u32.to_le_bytes());
                wire[28..32].copy_from_slice(b"DayZ");
                wire[24 + 0xe5..24 + 0xe9]
                    .copy_from_slice(&JOIN_COMPATIBILITY.minimum_word_e5.to_le_bytes());
                wire[24 + 0xe9..24 + 0xed]
                    .copy_from_slice(&JOIN_COMPATIBILITY.maximum_word_e9.to_le_bytes());
                wire[24 + 0xf5..24 + 0xf9]
                    .copy_from_slice(&JOIN_COMPATIBILITY.required_build.to_le_bytes());
                wire[24 + 0xfb..24 + 0xff].copy_from_slice(&20_u32.to_le_bytes());
                wire[24 + 0x101..CCCA_FRAME].copy_from_slice(&challenge.to_le_bytes());
                let h1 = processed_output_hash(&wire[..CCCA_FRAME], 0);
                wire[4..8].copy_from_slice(&h1.to_le_bytes());
                wire[CCCA_FRAME..CCCA_FRAME + 2]
                    .copy_from_slice(&[0x40 | (CCCA_FRAME >> 8) as u8, CCCA_FRAME as u8]);
                let mut c1 = (CCCA_FRAME + 2) as u64;
                let wcap1 = wire.len() as u64;
                client
                    .transform_local_output(cid, &mut wire, &mut c1, wcap1)
                    .unwrap();
                if local_fallback_payload(&wire[..c1 as usize]).is_some() {
                    return None;
                }
                count_bytes = out.len() as u64;
                let _ = manager
                    .process_with_policy(
                        peer,
                        &mut policy,
                        &mut crypto,
                        &wire[..c1 as usize],
                        &mut out,
                        &mut count_bytes,
                        dayz_session::handshake::manager_windows::ManagerConsumers {
                            reply: &mut sink,
                            processed: &mut services,
                        },
                    )
                    .unwrap();
                let _ = sink.calls.pop()?;
                Some((peer, client, cid))
            })
            .expect("peer handshake");

        let aux_str = format!("{steam_id}\0");
        let aux = aux_str.as_bytes();
        let secret = b"WAVE9_LIVEFIX_SECRET";
        let mut rec = Vec::new();
        rec.extend_from_slice(&(aux.len() as u32).to_le_bytes());
        rec.extend_from_slice(aux);
        rec.extend_from_slice(&(secret.len() as u32).to_le_bytes());
        rec.extend_from_slice(secret);
        let mut ticket_frag = Vec::new();
        ticket_frag.extend_from_slice(&0x0E55_B00B_u32.to_le_bytes());
        ticket_frag.extend_from_slice(&0u32.to_le_bytes());
        ticket_frag.extend_from_slice(&(rec.len() as u32).to_le_bytes());
        ticket_frag.extend_from_slice(&0xFFFF_FFFF_u32.to_le_bytes());
        ticket_frag.extend_from_slice(&rec);
        let mut sealed_ticket = vec![0u8; 24 + ticket_frag.len() + 2 + 40];
        let plen = 24 + ticket_frag.len();
        sealed_ticket[..2].copy_from_slice(&(plen as u16).to_le_bytes());
        sealed_ticket[2..4].copy_from_slice(&0x4001u16.to_le_bytes());
        sealed_ticket[8..12].copy_from_slice(&2u32.to_le_bytes());
        sealed_ticket[12..16].copy_from_slice(&1u32.to_le_bytes());
        sealed_ticket[24..plen].copy_from_slice(&ticket_frag);
        let h = processed_output_hash(&sealed_ticket[..plen], 0);
        sealed_ticket[4..8].copy_from_slice(&h.to_le_bytes());
        sealed_ticket[plen..plen + 2].copy_from_slice(&[0x40 | (plen >> 8) as u8, plen as u8]);
        let mut sc = (plen + 2) as u64;
        let scap = sealed_ticket.len() as u64;
        client
            .transform_local_output(cid, &mut sealed_ticket, &mut sc, scap)
            .unwrap();
        sealed_ticket.truncate(sc as usize);

        let tx_log = Rc::new(RefCell::new(Vec::new()));
        let mut io = MultiTestIo {
            rx: std::collections::VecDeque::new(),
            tx: tx_log.clone(),
        };
        io.rx.push_back((peer, sealed_ticket));
        let mut input = ServerInputRuntime::new(io, manager, policy, services);
        assert!(input.process_auth_queue().unwrap().is_some());
        let (session, _) = input
            .send_pending_player_login(0x0140_0001_0000_0042, true)
            .unwrap()
            .unwrap();
        let mut crypto = WindowsHandshakeCrypto::new(&rsa, &rsa_provider, &mut server_peers);
        let _ = input.poll(&mut crypto).unwrap();
        (server_addr, peer, client, session, input, tx_log)
    };

    // Case 1: Happy path under verifySignatures=2 — immediate admission, Ch0+Ch1 Phase A sent,
    // ClientState 4..=6 advances async, LoginData defers spawn until Ch1 Phase B approves!
    let journal = Rc::new(RefCell::new(Vec::new()));
    let steam1 = 76561198000002001_u64;
    let (server_addr, source1, mut client1, sess1, mut input1, tx1) = setup_peer(37900, steam1);
    let ci1 = CreateIdentityMessage {
        dpnid: 11,
        playerid: 11,
        steam_id: steam1,
        steam_session_ticket: ZeroizingTicket::new(b"WAVE9_LIVEFIX_SECRET".to_vec()),
        id: "uid-live-1".into(),
        plain_id: "uid-live-1".into(),
        name: "LiveFixOne".into(),
        plain_name: "LiveFixOne".into(),
        face: "SurvivorM_Mirek".into(),
        speaker: "Male01".into(),
        pitch: 1.0,
        fullname: "LiveFixOne".into(),
        files_count: 10,
        client_state: 3,
        version: 130,
        build: 164484,
    };
    coord.handle_game_message(&mut input1, sess1, source1, &ci1.encode().unwrap(), &journal);
    super::stage4::apply_steam_validation_and_advance(steam1, 0, &mut input1, &mut coord, &journal);
    // Must admit immediately without waiting for PBO manifest.
    assert!(input1.is_session_admitted(sess1));
    assert!(coord.pbo_verifiers.contains_key(&sess1));

    // Verify BOTH Ch0 (PboChallengeMessage) and Ch1 Phase A (PboChallengeModsMessage) were sent!
    let mut rx_seg = SegmentedDataReceiver::new();
    let mut saw_ch0 = false;
    let mut phase_a_tid = None;
    let mut dec_buf = [0u8; 4096];
    for (_, wire_pkt) in tx1.borrow().iter() {
        let mut used = dec_buf.len() as u64;
        if client1
            .receive_local(server_addr, wire_pkt, &mut dec_buf, &mut used)
            .is_ok()
        {
            let body = &dec_buf[24..used as usize];
            if let Ok(spkt) = StructuredPboMessage::decode(body)
                && let Ok(Some(seg)) = spkt.to_segmented_wire_message()
                && let Ok(Some(done)) = rx_seg
                    .feed(seg)
                    .and_then(|o| o.map(|c| c.into_decompressed()).transpose())
            {
                if done.channel_id == PBO_CHANNEL_CHALLENGE {
                    let ch0 = PboChallengeMessage::decode(&done.payload).unwrap();
                    assert!(!ch0.entries.is_empty());
                    saw_ch0 = true;
                } else if done.channel_id == PBO_CHANNEL_MANIFEST {
                    let ch1a = PboChallengeModsMessage::decode(&done.payload).unwrap();
                    assert_eq!(ch1a.gproj_hash, expected_gproj);
                    phase_a_tid = Some(done.transfer_id);
                }
            }
        }
    }
    assert!(saw_ch0, "expected outbound Channel 0 challenge frame");
    let expected_tid = phase_a_tid.expect("expected outbound Channel 1 Phase A frame");

    // ClientState 4..=6 advance asynchronously before Ch1 Phase B returns.
    for s in [4, 5, 6] {
        coord.handle_game_message(
            &mut input1,
            sess1,
            source1,
            &ClientStateMessage { client_state: s }.encode(),
            &journal,
        );
    }
    assert_eq!(coord.max_client_state_reached, 6);

    // LoginData(135) before Ch1 Phase B must defer spawn (players_spawned stays 0).
    coord.handle_game_message(
        &mut input1,
        sess1,
        source1,
        &LoginDataMessage { params: vec![1] }.encode().unwrap(),
        &journal,
    );
    assert_eq!(coord.players_spawned, 0);
    assert!(coord.pending_pbo_spawn.contains_key(&sess1));

    // Send retail clean-pass Ch1 Phase B (count = 0, user_arg = 0, matching gproj_hash + transfer_id).
    let tx_before_pass = tx1.borrow().len();
    let phase_b_payload = PboManifestMessage {
        entries: Vec::new(),
        gproj_hash: Some(expected_gproj),
    }
    .encode()
    .unwrap();
    let phase_b_frames = encode_structured_segmented_outbound(
        expected_tid,
        PBO_CHANNEL_MANIFEST,
        0,
        phase_b_payload.len() as u32,
        CompressionType::Raw,
        &phase_b_payload,
    )
    .unwrap();
    for frame in &phase_b_frames {
        coord.handle_game_message(&mut input1, sess1, source1, frame, &journal);
    }
    assert_eq!(coord.pbo_verifications_passed, 1);
    if protected {
        assert_eq!(coord.players_spawned, 0);
        coord.handle_game_message(&mut input1, sess1, source1, &[42, 1], &journal);
        coord.pump_protection(&mut input1, &journal).unwrap();
        assert_eq!(coord.players_spawned, 0);
        let id = input1
            .active_auth_request_details(sess1)
            .unwrap()
            .request_id
            .get();
        *event.borrow_mut() = Some(ProviderEvent::Verified(id));
        coord.pump_protection(&mut input1, &journal).unwrap();
        assert!(!coord.pending_pbo_spawn.contains_key(&sess1));
    }
    assert_eq!(coord.players_spawned, 1);
    assert!(coord.pbo_verifiers.get(&sess1).unwrap().is_approved());

    // Ensure NO Channel 2 verdict frame was emitted on approval.
    let mut rx_after = SegmentedDataReceiver::new();
    for (_, wire_pkt) in &tx1.borrow()[tx_before_pass..] {
        let mut used = dec_buf.len() as u64;
        if client1
            .receive_local(server_addr, wire_pkt, &mut dec_buf, &mut used)
            .is_ok()
            && let Ok(spkt) = StructuredPboMessage::decode(&dec_buf[24..used as usize])
            && let Ok(Some(seg)) = spkt.to_segmented_wire_message()
            && let Ok(Some(done)) = rx_after
                .feed(seg)
                .and_then(|o| o.map(|c| c.into_decompressed()).transpose())
        {
            assert_ne!(
                done.channel_id, PBO_CHANNEL_VERDICT,
                "must NEVER send Channel 2 Verdict on Approved"
            );
        }
    }

    if protected {
        super::stage4::apply_steam_validation_and_advance(
            steam1,
            6,
            &mut input1,
            &mut coord,
            &journal,
        );
        assert!(!input1.is_session_admitted(sess1));
        assert!(!coord.sessions.contains_key(&sess1));
        assert!(!coord.pbo_verifiers.contains_key(&sess1));
        assert!(
            !coord
                .battleye
                .as_ref()
                .unwrap()
                .verified(sess1, coord.elapsed_ms())
        );
    }

    // Case 2: Client sends Channel 2 hard-fail verdict -> rejected with 0x86, no spawn.
    let steam2 = 76561198000002002_u64;
    let (_sa2, source2, _client2, sess2, mut input2, _tx2) = setup_peer(38000, steam2);
    let ci2 = CreateIdentityMessage {
        dpnid: 12,
        playerid: 12,
        steam_id: steam2,
        steam_session_ticket: ZeroizingTicket::new(b"WAVE9_LIVEFIX_SECRET".to_vec()),
        id: "uid-live-2".into(),
        plain_id: "uid-live-2".into(),
        name: "LiveFixFail".into(),
        plain_name: "LiveFixFail".into(),
        face: "SurvivorM_Mirek".into(),
        speaker: "Male01".into(),
        pitch: 1.0,
        fullname: "LiveFixFail".into(),
        files_count: 10,
        client_state: 3,
        version: 130,
        build: 164484,
    };
    coord.handle_game_message(&mut input2, sess2, source2, &ci2.encode().unwrap(), &journal);
    super::stage4::apply_steam_validation_and_advance(steam2, 0, &mut input2, &mut coord, &journal);
    let verdict_payload = PboVerdictMessage {
        values: vec![],
        gproj_hash: expected_gproj ^ 0x1111,
        detail: b"gproj mismatch".to_vec(),
    }
    .encode()
    .unwrap();
    let bad_user_arg = !((0x000B_u32 << 16) | 0);
    let ch2_frames = encode_structured_segmented_outbound(
        99,
        PBO_CHANNEL_VERDICT,
        bad_user_arg,
        verdict_payload.len() as u32,
        CompressionType::Raw,
        &verdict_payload,
    )
    .unwrap();
    for frame in &ch2_frames {
        coord.handle_game_message(&mut input2, sess2, source2, frame, &journal);
    }
    assert_eq!(coord.pbo_verifications_rejected, 1);
    assert_eq!(coord.last_pbo_reject_code, Some(0x86));
    assert!(coord.last_pbo_reject_reason.is_some());
    assert!(!coord.pbo_verifiers.contains_key(&sess2));
    assert_eq!(coord.players_spawned, 1);

    coord.shutdown_persistence();
}

#[test]
fn multiclient_wave10_remote_players_doors_inventory_anticheat_von_and_synthetic() {
    use super::transport::VonBridge;
    use dayz_config::{
        admin_lists::{AccessControlLists, BeServerConfig},
        beta_config::DedicatedServerConfig,
        cli_compat::DedicatedCliArgs,
        messages_xml::MessagesConfig,
    };
    use dayz_enforce::{
        gameplay_rpc::{InventoryCommandAction, InventoryCommandRequest},
        mission_server::{ItemSlot, Vec3},
        storage_file::AsyncFilePlayersDb,
        world_storage::AsyncWorldObjectStore,
    };
    use dayz_session::von::{
        FLAG_VON_VOICE, VON_MESSAGE_MAGIC, VonOpcode, VonRelayConfig,
    };
    use dayz_world::{
        replication_wire::{
            DOOR_STATE_OPEN, DEFAULT_DAYZ_PLAYER_INITIAL_STATE_BYTES, InputU8Sample,
            InteractBuildingMsg, InventoryCommandMsg, NetworkInputChunk, NetworkInputData,
            ReplicationMessage, UpdateDayZPlayerMsg, VoiceOnMsg, decode_door_states,
            decode_message_packet,
        },
        wire_codec::encode_dayz_player_update_state_array,
    };

    let root = diagnostic_report_case();
    let persistence_dir = root.join("storage_1");
    let mpmissions = root.join("mpmissions");
    std::fs::create_dir_all(&persistence_dir).unwrap();
    std::fs::create_dir_all(mpmissions.join("dayzOffline.chernarusplus")).unwrap();

    let cfg = DedicatedServerConfig::from_raw_texts(
        "hostname=\"Wave10 MP\"; maxPlayers=16; verifySignatures=0; disableVoN=0; vonCodecQuality=20; class Missions { class DayZ { template=\"dayzOffline.chernarusplus\"; }; };",
        DedicatedCliArgs {
            persistence_dir: Some(persistence_dir.clone()),
            ..Default::default()
        },
        &mpmissions,
        "<types/>",
        FALLBACK_CHERNARUS_SPAWN_XML,
    )
    .unwrap()
    .with_ops_configs(
        MessagesConfig::default(),
        None,
        BeServerConfig::default(),
        None,
        AccessControlLists::default(),
        None,
        None,
    )
    .unwrap();
    assert!(!cfg.disable_von());
    assert_eq!(cfg.von_codec_quality(), 20);

    let async_db = AsyncFilePlayersDb::open(&persistence_dir).unwrap();
    let world_store = AsyncWorldObjectStore::open(&persistence_dir).unwrap();
    let mut coord = super::stage4::Stage4Coordinator::from_dedicated_config_async_with_world_store(
        &cfg,
        Some(&root),
        async_db,
        world_store,
    );
    coord.set_synthetic_peers(1);

    let journal = Rc::new(RefCell::new(Vec::new()));
    let (server_addr, mut input, _sp, tx_log, mut peers) =
        spawn_paired_multi_peers_with_options(2, 38100, &mut coord, &journal, true);
    assert_eq!(coord.players_spawned, 2);
    assert!(coord.remote_players_replicated >= 1);
    assert!(coord.sample_building.is_some());
    assert!(coord.sample_loot.is_some());

    // Step ticks so companion walks, toggles door, picks up & drops item, and emits VoN.
    for _ in 0..4 {
        coord.synthetic_last_action_ms = 0;
        coord.synthetic_last_von_ms = 0;
        coord.tick_world(&mut input, 50, &journal);
    }
    if coord.synthetic_peers[0].holding_loot {
        coord.synthetic_last_action_ms = 0;
        coord.tick_world(&mut input, 50, &journal);
    }
    assert!(coord.door_events_broadcast >= 1);
    assert!(coord.inventory_ops_applied >= 1);
    assert!(coord.von_relay.stats().frames_relayed >= 1);

    // Move peer 0 via UpdateNetworkInputActions(9) and verify UpdateDayZPlayer(53) reaches peer 1 without self-echo.
    let tx_before_move = tx_log.borrow().len();
    let move_pkt = ReplicationMessage::UpdateNetworkInputActions(
        dayz_world::replication_wire::UpdateNetworkInputActionsMsg {
            input_data: NetworkInputData {
                frame_or_timestamp: 42,
                chunks: vec![NetworkInputChunk {
                    chunk_id: 1,
                    bit_001: Some(vec![InputU8Sample::from_unit_f32(0, 1.0)]),
                    ..Default::default()
                }],
            },
            latest_move: Vec::new(),
        },
    )
    .encode_framed()
    .unwrap();
    coord.handle_game_message(&mut input, peers[0].session, peers[0].source, &move_pkt, &journal);
    coord.tick_world(&mut input, 50, &journal);
    assert!(coord.movement_updates_broadcast >= 1);

    let p0_oid = coord.sessions.get(&peers[0].session).unwrap().world_object_id.unwrap();
    let p1_oid = coord.sessions.get(&peers[1].session).unwrap().world_object_id.unwrap();
    let mut dec = [0u8; 4096];
    let mut p0_saw_remote_create = false;
    let mut p0_saw_remote_person = false;
    let mut p1_saw_remote_create = false;
    let mut p1_saw_remote_person = false;
    let mut p1_saw_p0_update = false;
    for (dest, wire_pkt) in tx_log.borrow().iter() {
        let target = if *dest == peers[0].source {
            0
        } else if *dest == peers[1].source {
            1
        } else {
            continue;
        };
        let mut used = dec.len() as u64;
        if peers[target]
            .client
            .receive_local(server_addr, wire_pkt, &mut dec, &mut used)
            .is_ok()
            && let Ok(msgs) = decode_message_packet(&dec[24..used as usize])
        {
            for msg in msgs {
                match msg {
                    ReplicationMessage::SelectPlayer(sp) => {
                        let expected_oid = if target == 0 { p0_oid } else { p1_oid };
                        assert_eq!(
                            sp.id, expected_oid,
                            "SelectPlayer(21) must NEVER fire for a remote player"
                        );
                    }
                    ReplicationMessage::CreateDayZPlayer(cp) => {
                        assert_eq!(
                            cp.initial_state.as_ref().map(Vec::len),
                            Some(DEFAULT_DAYZ_PLAYER_INITIAL_STATE_BYTES)
                        );
                        if target == 0 && cp.vehicle.object_id != p0_oid {
                            p0_saw_remote_create = true;
                        } else if target == 1 && cp.vehicle.object_id != p1_oid {
                            p1_saw_remote_create = true;
                        }
                    }
                    ReplicationMessage::UpdatePerson(up) => {
                        if target == 0
                            && up.vehicle.object_id != p0_oid
                            && up.remote_player.is_some_and(|id| id >= 2)
                        {
                            p0_saw_remote_person = true;
                        } else if target == 1
                            && up.vehicle.object_id != p1_oid
                            && up.remote_player.is_some_and(|id| id >= 2)
                        {
                            p1_saw_remote_person = true;
                        }
                    }
                    ReplicationMessage::UpdateDayZPlayer(upd) => {
                        if target == 0 {
                            assert_ne!(upd.object_id, p0_oid, "owner must not self-echo UpdateDayZPlayer");
                        } else if upd.object_id == p0_oid && upd.input_for_remotes.is_some() {
                            p1_saw_p0_update = true;
                        }
                    }
                    _ => {}
                }
            }
        }
    }
    assert!(p0_saw_remote_create, "peer 0 must see remote CreateDayZPlayer(52)");
    assert!(p0_saw_remote_person, "peer 0 must see UpdatePerson(51, remotePlayer>=2)");
    assert!(p1_saw_remote_create, "peer 1 must see remote CreateDayZPlayer(52) after State 8->10 gate");
    assert!(p1_saw_remote_person, "peer 1 must see UpdatePerson(51, remotePlayer>=2) after State 8->10 gate");
    assert!(p1_saw_p0_update, "peer 1 must see peer 0 UpdateDayZPlayer(53) with inputForRemotes");
    assert!(tx_log.borrow().len() > tx_before_move);

    // Interactive door toggle from peer 1 produces UpdateBuilding(99) with updated doorStates.
    let (bldg_net_id, _, bldg_pos) = coord.sample_building.unwrap();
    if let Some(sim) = coord.enforce_mission.player_sim_mut(&peers[1].uid) {
        sim.position = Vec3::new(bldg_pos[0] + 1.0, bldg_pos[1], bldg_pos[2] + 1.0);
    }
    let door_before = coord.door_events_broadcast;
    let interact_pkt = ReplicationMessage::InteractBuilding(InteractBuildingMsg {
        building: bldg_net_id.raw(),
        door: 1,
    })
    .encode_framed()
    .unwrap();
    coord.handle_game_message(
        &mut input,
        peers[1].session,
        peers[1].source,
        &interact_pkt,
        &journal,
    );
    assert_eq!(coord.door_events_broadcast, door_before + 1);
    let door1_state = coord.world_runtime.building_doors(bldg_net_id).unwrap()[1];
    assert_eq!(door1_state.state, DOOR_STATE_OPEN);
    let _ = decode_door_states;

    // Anti-cheat speed check clamps invalid client UpdateDayZPlayer(53) jump without disconnect.
    let p0_pos = coord.sessions.get(&peers[0].session).unwrap().spawn_pos;
    let ac_before = coord.total_anticheat_violations();
    let bad_state = encode_dayz_player_update_state_array(
        [p0_pos[0] + 15.0, p0_pos[1], p0_pos[2]],
        [0.0, 0.0, 0.0, 1.0],
    );
    let bad_upd = ReplicationMessage::UpdateDayZPlayer(UpdateDayZPlayerMsg {
        object_id: p0_oid,
        update_state: Some(bad_state.to_vec()),
        input_for_remotes: None,
    })
    .encode_framed()
    .unwrap();
    coord.handle_game_message(&mut input, peers[0].session, peers[0].source, &bad_upd, &journal);
    assert!(coord.total_anticheat_violations() > ac_before);

    // Anti-cheat inventory > 4.5m reach denial & anti-dupe custody check.
    let ac_inv_before = coord.total_anticheat_violations();
    let (loot_net_id, _, _) = coord.sample_loot.unwrap();
    let far_req = InventoryCommandRequest {
        sender_uid: peers[1].uid.clone(),
        object_net_id: loot_net_id.raw(),
        xuid: 0,
        xuid_flags: 0,
        signed_to_live: true,
        bubble_radius_m: 40.0,
        action: InventoryCommandAction::PickupFromGround {
            ground_net_id: loot_net_id.raw(),
            to_slot: ItemSlot::Bandage,
            quickbar_slot: None,
            max_pickup_radius_m: 4.5,
        },
        raw_buff: Vec::new(),
    };
    // Place peer 1 > 4.5m away from loot so reach check rejects.
    if let Some(sim) = coord.enforce_mission.player_sim_mut(&peers[1].uid) {
        sim.position = Vec3::new(100.0, 10.0, 100.0);
    }
    if let Some(rec) = coord.enforce_mission.player_mut(&peers[1].uid) {
        rec.position = Vec3::new(100.0, 10.0, 100.0);
    }
    assert!(
        coord
            .gameplay_rpc
            .handle_inventory_command(&mut coord.enforce_mission, far_req)
            .is_err()
    );
    assert!(coord.total_anticheat_violations() > ac_inv_before);

    // Restore peer 1 position and verify raw UDP VoN 0xC1C1A027 relay + VoiceOn(70) + disableVoN.
    if let Some(sim) = coord.enforce_mission.player_sim_mut(&peers[1].uid) {
        sim.position = Vec3::new(p0_pos[0] + 5.0, p0_pos[1], p0_pos[2]);
    }
    if let Some(rec) = coord.enforce_mission.player_mut(&peers[1].uid) {
        rec.position = Vec3::new(p0_pos[0] + 5.0, p0_pos[1], p0_pos[2]);
    }
    let _ = coord
        .world_runtime
        .update_player_state(peers[1].dpnid.max(1) as u32, [p0_pos[0] + 5.0, p0_pos[1], p0_pos[2]], 0.0, 0, 500);
    coord
        .von_relay
        .update_peer_position(peers[1].dpnid.max(1) as u32, [p0_pos[0] + 5.0, p0_pos[1], p0_pos[2]]);

    let von_bridge = Rc::new(RefCell::new(VonBridge::default()));
    let p0_dpnid = peers[0].dpnid.max(1) as u32;
    let mut von_inner = Vec::new();
    let opus_sample = [0xAAu8; 40];
    let inner_len = (24 + opus_sample.len()) as u16;
    von_inner.extend_from_slice(&VON_MESSAGE_MAGIC.to_le_bytes());
    von_inner.extend_from_slice(&p0_dpnid.to_le_bytes());
    von_inner.push(VonOpcode::VoiceData as u8);
    von_inner.extend_from_slice(&inner_len.to_le_bytes());
    von_inner.extend_from_slice(&[0u8; 20]); // 20B channel hdr
    von_inner.extend_from_slice(&5.0_f32.to_le_bytes()); // f32 inputRange
    von_inner.extend_from_slice(&opus_sample);
    let total_len = (24 + von_inner.len()) as u16;
    let mut raw_udp = Vec::with_capacity(usize::from(total_len));
    raw_udp.extend_from_slice(&total_len.to_le_bytes());
    raw_udp.extend_from_slice(&FLAG_VON_VOICE.to_le_bytes());
    raw_udp.extend_from_slice(&[0u8; 20]);
    raw_udp.extend_from_slice(&von_inner);
    let raw_udp_len = raw_udp.len();
    von_bridge.borrow_mut().rx.push_back((peers[0].source, raw_udp));

    let relayed_before = coord.von_relay.stats().frames_relayed;
    coord.process_von_udp_queue(&mut input, &von_bridge, &journal);
    assert_eq!(coord.von_relay.stats().frames_relayed, relayed_before + 1);
    let tx_item = von_bridge.borrow_mut().tx.pop_front().expect("relayed UDP VoN packet");
    assert_eq!(tx_item.0, peers[1].source);
    assert_ne!(
        u32::from_le_bytes(tx_item.1[4..8].try_into().unwrap()),
        0,
        "relayed UDP VoN packet must carry valid Bohemia CRC32"
    );
    assert_eq!(
        tx_item.1.len(),
        raw_udp_len - 3 + 2,
        "server retransmit strips f32 inputRange, writes 1B has_meta, and appends 2B PlainPeerDatagram footer"
    );
    let re_pkt =
        dayz_session::von::VonWirePacket::decode(&tx_item.1[24..tx_item.1.len() - 2]).unwrap();
    assert_eq!(re_pkt.dpnid, p0_dpnid);
    assert_eq!(re_pkt.opcode, VonOpcode::VoiceData);
    assert_eq!(re_pkt.body.len(), 21 + opus_sample.len());
    assert_eq!(&re_pkt.body[21..], &opus_sample);

    // VoiceOn(70) relays cleanly.
    let von_on_pkt = ReplicationMessage::VoiceOn(VoiceOnMsg {
        dpnid: p0_dpnid,
        voice_on: true,
    })
    .encode_framed()
    .unwrap();
    coord.handle_game_message(
        &mut input,
        peers[0].session,
        peers[0].source,
        &von_on_pkt,
        &journal,
    );

    // disableVoN = true blocks VoN relay cleanly.
    coord.von_relay.set_config(VonRelayConfig {
        disable_von: true,
        ..Default::default()
    });
    let frames_when_disabled = coord.von_relay.stats().frames_relayed;
    coord.handle_game_message(
        &mut input,
        peers[0].session,
        peers[0].source,
        &von_on_pkt,
        &journal,
    );
    assert_eq!(coord.von_relay.stats().frames_relayed, frames_when_disabled);

    // InventoryCommand(122) executes cleanly and increments inventory_ops_applied.
    let inv_before = coord.inventory_ops_applied;
    let inv_pkt = ReplicationMessage::InventoryCommand(InventoryCommandMsg {
        object: 777,
        buff: vec![1, 2, 3],
    })
    .encode_framed()
    .unwrap();
    coord.handle_game_message(&mut input, peers[0].session, peers[0].source, &inv_pkt, &journal);
    assert_eq!(coord.inventory_ops_applied, inv_before + 1);

    // Anti-cheat large teleport (> 25m) disconnects offending peer 0; peer 1 disconnects cleanly -> DeleteObject(32).
    let tp_state = encode_dayz_player_update_state_array([9000.0, 10.0, 9000.0], [0.0, 0.0, 0.0, 1.0]);
    let tp_upd = ReplicationMessage::UpdateDayZPlayer(UpdateDayZPlayerMsg {
        object_id: p0_oid,
        update_state: Some(tp_state.to_vec()),
        input_for_remotes: None,
    })
    .encode_framed()
    .unwrap();
    coord.handle_game_message(&mut input, peers[0].session, peers[0].source, &tp_upd, &journal);
    assert!(coord.sessions.get(&peers[0].session).is_none());
    coord.tick_world(&mut input, 50, &journal);
    coord.on_session_disconnected(peers[1].session);
    coord.shutdown_persistence();
}

#[test]
fn raw_von_datagram_requires_von_magic_and_allows_handshake_msg_magic_flag() {
    use super::transport::is_raw_von_datagram;
    use dayz_session::von::{VON_CHANNEL_ACK_MAGIC, VON_MESSAGE_MAGIC};

    let make_pkt = |len: usize, flags: u16, magic_word: [u8; 4]| -> Vec<u8> {
        let mut pkt = vec![0u8; len];
        pkt[0..2].copy_from_slice(&(len as u16).to_le_bytes());
        pkt[2..4].copy_from_slice(&flags.to_le_bytes());
        if len >= 28 {
            pkt[24..28].copy_from_slice(&magic_word);
        }
        pkt
    };

    // Short (< 28B) packets must not be treated as raw VoN datagrams.
    assert!(!is_raw_von_datagram(&make_pkt(24, 0x0008, [0u8; 4])));
    assert!(!is_raw_von_datagram(&make_pkt(27, 0x0008, [0u8; 4])));

    // Handshake/control datagrams carrying MSG_MAGIC_FLAG (0x0008) with non-VoN magic must pass through.
    assert!(!is_raw_von_datagram(&make_pkt(40, 0x0008, [0x77, 0x77, 0x00, 0x00])));
    assert!(!is_raw_von_datagram(&make_pkt(40, 0x0008, [0xCA, 0xCC, 0x00, 0x00])));
    assert!(!is_raw_von_datagram(&make_pkt(40, 0x0008, [0x02, 0xAA, 0x00, 0x00])));
    assert!(!is_raw_von_datagram(&make_pkt(40, 0x0008, [0x00, 0x00, 0x00, 0x00])));

    // True VoN datagrams (>= 28B, flags 0x0008 / 0xC008, VoN magic at 24..28) must be intercepted.
    assert!(is_raw_von_datagram(&make_pkt(
        28,
        0x0008,
        VON_MESSAGE_MAGIC.to_le_bytes()
    )));
    assert!(is_raw_von_datagram(&make_pkt(
        64,
        0xC008,
        VON_MESSAGE_MAGIC.to_le_bytes()
    )));
    assert!(is_raw_von_datagram(&make_pkt(
        28,
        0x0008,
        VON_CHANNEL_ACK_MAGIC.to_le_bytes()
    )));
    assert!(is_raw_von_datagram(&make_pkt(
        48,
        0xC008,
        VON_CHANNEL_ACK_MAGIC.to_le_bytes()
    )));

    // Reliable/invalid flag bits must not match even with VoN magic.
    assert!(!is_raw_von_datagram(&make_pkt(
        40,
        0x0009,
        VON_MESSAGE_MAGIC.to_le_bytes()
    )));
}

#[test]
fn multiclient_wave11_creatures_combat_los_anticheat_kill_and_respawn() {
    use dayz_config::{
        admin_lists::{AccessControlLists, BeServerConfig},
        beta_config::DedicatedServerConfig,
        cli_compat::DedicatedCliArgs,
        messages_xml::MessagesConfig,
    };
    use dayz_enforce::{
        combat::{BallisticProfile, DamageType, HitDamageRequest, HitZone, MeleeProfile},
        storage_file::{AsyncFilePlayersDb, FilePlayersDb},
        world_storage::AsyncWorldObjectStore,
    };
    use dayz_world::replication_wire::{ReplicationMessage, decode_message_packet};

    let root = diagnostic_report_case();
    let persistence_dir = root.join("storage_1");
    let mpmissions = root.join("mpmissions");
    std::fs::create_dir_all(&persistence_dir).unwrap();
    std::fs::create_dir_all(mpmissions.join("dayzOffline.chernarusplus")).unwrap();

    let cfg = DedicatedServerConfig::from_raw_texts(
        "hostname=\"Wave11 Combat\"; maxPlayers=16; verifySignatures=0; class Missions { class DayZ { template=\"dayzOffline.chernarusplus\"; }; };",
        DedicatedCliArgs {
            persistence_dir: Some(persistence_dir.clone()),
            ..Default::default()
        },
        &mpmissions,
        "<types/>",
        FALLBACK_CHERNARUS_SPAWN_XML,
    )
    .unwrap()
    .with_ops_configs(
        MessagesConfig::default(),
        None,
        BeServerConfig::default(),
        None,
        AccessControlLists::default(),
        None,
        None,
    )
    .unwrap();

    let async_db = AsyncFilePlayersDb::open(&persistence_dir).unwrap();
    let world_store = AsyncWorldObjectStore::open(&persistence_dir).unwrap();
    let mut coord = super::stage4::Stage4Coordinator::from_dedicated_config_async_with_world_store(
        &cfg,
        Some(&root),
        async_db,
        world_store,
    );

    let journal = Rc::new(RefCell::new(Vec::new()));
    let (server_addr, mut input, _sp, tx_log, mut peers) =
        spawn_paired_multi_peers(2, 38300, &mut coord, &journal);
    assert!(coord.creatures_spawned >= 2);

    for _ in 0..10 {
        coord.tick_world(&mut input, 50, &journal);
    }
    assert!(
        coord.creatures_replicated >= 1,
        "expected nearby grounded infected CreateDayZCreature(55) replication"
    );

    let p0_oid = coord.sessions.get(&peers[0].session).unwrap().world_object_id.unwrap();
    let p0_net = coord.sessions.get(&peers[0].session).unwrap().world_net_id.unwrap();
    let p0_dpnid = peers[0].dpnid.max(1) as u32;
    let mut p0_saw_safe_creature = false;
    let mut dec = [0u8; 4096];
    for (dest, wire_pkt) in tx_log.borrow().iter() {
        if *dest != peers[0].source {
            continue;
        }
        let mut used = dec.len() as u64;
        if peers[0]
            .client
            .receive_local(server_addr, wire_pkt, &mut dec, &mut used)
            .is_ok()
            && let Ok(msgs) = decode_message_packet(&dec[24..used as usize])
        {
            for msg in msgs {
                if let ReplicationMessage::CreateDayZCreature(creature) = msg {
                    assert!(creature.has_safe_initial_state());
                    p0_saw_safe_creature = true;
                }
            }
        }
    }
    assert!(p0_saw_safe_creature, "peer 0 must receive safe CreateDayZCreature(55)");

    // Locate a grounded infected near Peer 0's anchor and test valid melee + valid firearm kill.
    let (_, bldg_oid_unused, bldg_pos) = coord.sample_building.unwrap();
    let _ = bldg_oid_unused;
    let target_agent = coord
        .creature_ai
        .agents()
        .iter()
        .find(|a| {
            a.alive
                && a.net_id.is_some()
                && ((a.position[0] - bldg_pos[0]).powi(2) + (a.position[2] - bldg_pos[2]).powi(2))
                    <= 900.0
        })
        .expect("nearby grounded infected")
        .clone();
    let z_net = target_agent.net_id.unwrap();
    let z_oid = coord.world_runtime.registry().get(z_net).unwrap().object_id;
    let z_pos = target_agent.position;

    // Move Peer 0 right beside the infected (1.5m away) for valid melee hit, then valid firearm kill.
    let close_pos = [z_pos[0] + 1.5, z_pos[1], z_pos[2]];
    let _ = coord
        .world_runtime
        .update_player_state(p0_dpnid, close_pos, 0.0, 0, coord.elapsed_ms());
    if let Some(s) = coord.sessions.get_mut(&peers[0].session) {
        s.spawn_pos = close_pos;
    }
    let melee_req = HitDamageRequest::from_melee(
        Some(p0_dpnid),
        z_net.raw() as u32,
        HitZone::Torso,
        DamageType::Melee,
        MeleeProfile::knife_slash(),
        1,
    );
    let melee_out = coord
        .validate_and_apply_combat_hit(
            &mut input,
            u64::from(p0_dpnid),
            Some(&peers[0].uid),
            true,
            Some(p0_net),
            p0_oid,
            close_pos,
            z_net,
            z_oid,
            z_pos,
            None,
            HitZone::Torso,
            &melee_req,
            Some(peers[0].source),
            &journal,
        )
        .expect("valid close melee hit must succeed");
    assert!(melee_out.health_damage_applied > 0.0);

    // Finish the infected with a valid firearm headshot (clears min_shot_interval_ms on first shot).
    let rifle_req = HitDamageRequest::from_ballistic(
        Some(p0_dpnid),
        z_net.raw() as u32,
        HitZone::Head,
        BallisticProfile::rifle_556(),
        1.5,
        2,
    );
    let firearm_out = coord
        .validate_and_apply_combat_hit(
            &mut input,
            u64::from(p0_dpnid),
            Some(&peers[0].uid),
            true,
            Some(p0_net),
            p0_oid,
            close_pos,
            z_net,
            z_oid,
            z_pos,
            None,
            HitZone::Head,
            &rifle_req,
            Some(peers[0].source),
            &journal,
        )
        .expect("valid clear-LOS firearm shot must succeed");
    assert!(firearm_out.killed);
    assert!(coord.combat_hits_validated >= 2);
    assert!(coord.kills_recorded >= 1);

    // 1) Fire-rate spam rejection (< 45ms immediately after previous firearm shot).
    let denials_before = coord.combat_anticheat_denials;
    assert!(
        coord
            .validate_and_apply_combat_hit(
                &mut input,
                u64::from(p0_dpnid),
                Some(&peers[0].uid),
                true,
                Some(p0_net),
                p0_oid,
                close_pos,
                z_net,
                z_oid,
                z_pos,
                None,
                HitZone::Torso,
                &rifle_req,
                Some(peers[0].source),
                &journal,
            )
            .is_none()
    );
    assert_eq!(coord.combat_anticheat_denials, denials_before + 1);

    // 2) Out-of-range melee rejection (> max_melee_range_m).
    let far_pos = [z_pos[0] + 15.0, z_pos[1], z_pos[2]];
    assert!(
        coord
            .validate_and_apply_combat_hit(
                &mut input,
                u64::from(p0_dpnid),
                Some(&peers[0].uid),
                true,
                Some(p0_net),
                p0_oid,
                far_pos,
                z_net,
                z_oid,
                z_pos,
                None,
                HitZone::Torso,
                &melee_req,
                Some(peers[0].source),
                &journal,
            )
            .is_none()
    );
    assert_eq!(coord.combat_anticheat_denials, denials_before + 2);

    // 3) Building-occluded LOS rejection (Peer 1 shoots Peer 0 through sample_building).
    let p1_dpnid = peers[1].dpnid.max(1) as u32;
    let p1_net = coord.sessions.get(&peers[1].session).unwrap().world_net_id.unwrap();
    let p1_oid = coord.sessions.get(&peers[1].session).unwrap().world_object_id.unwrap();
    let west_of_bldg = [bldg_pos[0] - 5.0, bldg_pos[1], bldg_pos[2]];
    let east_of_bldg = [bldg_pos[0] + 5.0, bldg_pos[1], bldg_pos[2]];
    let _ = coord
        .world_runtime
        .update_player_state(p0_dpnid, east_of_bldg, 0.0, 0, coord.elapsed_ms());
    let _ = coord
        .world_runtime
        .update_player_state(p1_dpnid, west_of_bldg, 0.0, 0, coord.elapsed_ms());
    let pvp_req = HitDamageRequest::from_ballistic(
        Some(p1_dpnid),
        p0_net.raw() as u32,
        HitZone::Head,
        BallisticProfile::rifle_556(),
        10.0,
        3,
    );
    assert!(
        coord
            .validate_and_apply_combat_hit(
                &mut input,
                u64::from(p1_dpnid),
                Some(&peers[1].uid),
                true,
                Some(p1_net),
                p1_oid,
                west_of_bldg,
                p0_net,
                p0_oid,
                east_of_bldg,
                None,
                HitZone::Head,
                &pvp_req,
                Some(peers[1].source),
                &journal,
            )
            .is_none()
    );
    assert!(coord.combat_anticheat_denials >= 3);
    assert!(coord.total_anticheat_violations() >= 3);

    // Wait past min_shot_interval_ms, place Peer 0 and Peer 1 in clear LOS, kill Peer 1 via PvP, then RequestRespawn(131).
    std::thread::sleep(Duration::from_millis(60));
    let clear_p0 = [bldg_pos[0] + 10.0, bldg_pos[1], bldg_pos[2]];
    let clear_p1 = [bldg_pos[0] + 14.0, bldg_pos[1], bldg_pos[2]];
    let _ = coord
        .world_runtime
        .update_player_state(p0_dpnid, clear_p0, 0.0, 0, coord.elapsed_ms());
    let _ = coord
        .world_runtime
        .update_player_state(p1_dpnid, clear_p1, 0.0, 0, coord.elapsed_ms());
    let pvp_kill_req = HitDamageRequest::from_ballistic(
        Some(p0_dpnid),
        p1_net.raw() as u32,
        HitZone::Head,
        BallisticProfile::rifle_556(),
        4.0,
        4,
    );
    let pvp_kill = coord
        .validate_and_apply_combat_hit(
            &mut input,
            u64::from(p0_dpnid),
            Some(&peers[0].uid),
            true,
            Some(p0_net),
            p0_oid,
            clear_p0,
            p1_net,
            p1_oid,
            clear_p1,
            None,
            HitZone::Head,
            &pvp_kill_req,
            Some(peers[0].source),
            &journal,
        )
        .expect("clear-LOS PvP headshot must land");
    assert!(pvp_kill.killed);
    assert!(!coord.enforce_mission.player_sim(&peers[1].uid).unwrap().is_alive());
    assert!(coord.kills_recorded >= 2);

    let respawn_pkt = ReplicationMessage::RequestRespawn.encode_framed().unwrap();
    coord.handle_game_message(
        &mut input,
        peers[1].session,
        peers[1].source,
        &respawn_pkt,
        &journal,
    );
    assert!(coord.respawns_completed >= 1);
    let p1_after = coord.enforce_mission.player_sim(&peers[1].uid).unwrap();
    assert!(p1_after.is_alive());
    assert!((p1_after.vitals.health - 100.0).abs() < 0.01);
    let p1_new_oid = coord.sessions.get(&peers[1].session).unwrap().world_object_id.unwrap();
    assert_ne!(p1_new_oid, p1_oid, "respawned player must allocate a fresh entity object_id");

    // Disconnect cleanup clears CombatValidator cooldown tables and flushes alive survivor to players.bin.
    let uid1 = peers[1].uid.clone();
    coord.on_session_disconnected(peers[0].session);
    coord.on_session_disconnected(peers[1].session);
    assert_eq!(coord.combat_validator.tracked_attackers_len(), 0);
    coord.shutdown_persistence();

    let reopened = FilePlayersDb::open(&persistence_dir).unwrap();
    let row = reopened.row_by_uid(&uid1).unwrap().expect("respawned peer 1 in players.bin");
    assert!(row.alive);
}

#[test]
fn multiclient_wave12_modded_cf_vpp_enforce_vm_and_sigver2() {
    use dayz_config::{
        beta_config::DedicatedServerConfig,
        cli_compat::DedicatedCliArgs,
    };
    use dayz_enforce::{
        script_vm::ModParamValue,
        storage_file::AsyncFilePlayersDb,
        world_storage::AsyncWorldObjectStore,
    };
    use dayz_world::replication_wire::{
        MissionHeaderMsg, ReplicationMessage, ScriptRpcMsg, merge_mission_addons,
    };

    fn make_synthetic_pbo(entries: &[(&str, &[u8])]) -> Vec<u8> {
        let mut data = Vec::new();
        for &(name, payload) in entries {
            data.extend_from_slice(name.as_bytes());
            data.push(0);
            for field in [0u32, 0, 0, 0, payload.len() as u32] {
                data.extend_from_slice(&field.to_le_bytes());
            }
        }
        data.extend_from_slice(&[0u8; 21]);
        for &(_, payload) in entries {
            data.extend_from_slice(payload);
        }
        data.extend_from_slice(&[0u8; 21]);
        data
    }

    let root = diagnostic_report_case();
    std::fs::create_dir_all(root.join("dta")).unwrap();
    std::fs::create_dir_all(root.join("addons")).unwrap();
    std::fs::create_dir_all(root.join("keys")).unwrap();
    std::fs::write(root.join("dayz.gproj"), b"GameProject {}").unwrap();
    {
        let mut bikey = Vec::new();
        bikey.extend_from_slice(b"dayz\0");
        let mut blob = Vec::with_capacity(148);
        blob.extend_from_slice(&0x0000_0006u32.to_le_bytes());
        blob.extend_from_slice(&0x0000_2400u32.to_le_bytes());
        blob.extend_from_slice(b"RSA1");
        blob.extend_from_slice(&1024u32.to_le_bytes());
        blob.extend_from_slice(&65537u32.to_le_bytes());
        blob.extend(std::iter::repeat_n(0x11u8, 128));
        bikey.extend_from_slice(&(blob.len() as u32).to_le_bytes());
        bikey.extend_from_slice(&blob);
        std::fs::write(root.join("keys/dayz.bikey"), &bikey).unwrap();
    }
    let empty_pbo = make_synthetic_pbo(&[("dummy.txt", b"ok")]);
    std::fs::write(root.join("dta/bin.pbo"), &empty_pbo).unwrap();
    std::fs::write(root.join("addons/worlds_chernarusplus.pbo"), &empty_pbo).unwrap();

    // Create @CF (publishedid = 1559212036) & @VPPAdminTools (publishedid = 1828439124) with CfgPatches.
    std::fs::create_dir_all(root.join("@CF/addons")).unwrap();
    std::fs::write(root.join("@CF/meta.cpp"), "publishedid = 1559212036;\n").unwrap();
    std::fs::write(
        root.join("@CF/addons/scripts.pbo"),
        make_synthetic_pbo(&[
            ("$PBOPREFIX$", b"JM\\CF\\Scripts\n"),
            ("config.cpp", b"class CfgPatches { class JM_CF_Scripts {}; };"),
        ]),
    )
    .unwrap();

    std::fs::create_dir_all(root.join("@VPPAdminTools/addons")).unwrap();
    std::fs::write(root.join("@VPPAdminTools/meta.cpp"), "publishedid = 1828439124;\n").unwrap();
    std::fs::write(
        root.join("@VPPAdminTools/addons/VPPAdminTools.pbo"),
        make_synthetic_pbo(&[
            ("$PBOPREFIX$", b"VPPAdminTools\n"),
            ("config.cpp", b"class CfgPatches { class VPPAdminTools {}; };"),
        ]),
    )
    .unwrap();

    // Persistence, mpmissions (init.c + cfgeconomycore.xml + custom_types.xml), and VPP SuperAdmins.txt.
    let persistence_dir = root.join("storage_1");
    let mission_dir = root.join("mpmissions/dayzOffline.chernarusplus");
    let ce_dir = mission_dir.join("ce_override");
    let vpp_super_dir = root.join("profiles/VPPAdminTools/Permissions/SuperAdmins");
    std::fs::create_dir_all(&persistence_dir).unwrap();
    std::fs::create_dir_all(&ce_dir).unwrap();
    std::fs::create_dir_all(&vpp_super_dir).unwrap();
    std::fs::write(
        mission_dir.join("init.c"),
        r#"
        class CustomMission : MissionServer {
            override void OnInit() {
                super.OnInit();
                GetGame().GetWorld().SetDate(2026, 10, 25, 11, 15);
            }
            override void StartingEquipSetup(PlayerBase player, bool clothesChosen) {
                super.StartingEquipSetup(player, clothesChosen);
                player.GetInventory().CreateInInventory("Apple");
            }
            override void OnClientReady(PlayerIdentity identity, PlayerBase player) {
                super.OnClientReady(identity, player);
            }
            override void OnClientDisconnected(PlayerIdentity identity, PlayerBase player) {
                super.OnClientDisconnected(identity, player);
            }
        }
        "#,
    )
    .unwrap();
    std::fs::write(
        mission_dir.join("cfgeconomycore.xml"),
        r#"<economycore><ce folder="ce_override"><file name="custom_types.xml" type="types"/></ce></economycore>"#,
    )
    .unwrap();
    std::fs::write(
        ce_dir.join("custom_types.xml"),
        r#"<types><type name="Wave12CustomRifle"><nominal>5</nominal><lifetime>1800</lifetime><restock>0</restock><min>2</min><quantmin>-1</quantmin><quantmax>-1</quantmax><cost>100</cost><flags count_in_cargo="0" count_in_hoarder="0" count_in_map="1" count_in_player="0" crafted="0" deloot="0"/></type></types>"#,
    )
    .unwrap();
    std::fs::write(
        mission_dir.join("cfgplayerspawnpoints.xml"),
        FALLBACK_CHERNARUS_SPAWN_XML,
    )
    .unwrap();
    std::fs::write(
        mission_dir.join("types.xml"),
        r#"<types><type name="Apple"><nominal>4</nominal><lifetime>1800</lifetime><restock>0</restock><min>2</min><quantmin>-1</quantmin><quantmax>-1</quantmax><cost>100</cost><flags count_in_cargo="0" count_in_hoarder="0" count_in_map="1" count_in_player="0" crafted="0" deloot="0"/></type></types>"#,
    )
    .unwrap();
    std::fs::write(
        mission_dir.join("types.xml"),
        r#"<types><type name="Apple"><nominal>10</nominal><lifetime>1800</lifetime><restock>0</restock><min>5</min><quantmin>-1</quantmin><quantmax>-1</quantmax><cost>100</cost><flags count_in_cargo="0" count_in_hoarder="0" count_in_map="1" count_in_player="0" crafted="0" deloot="0"/></type></types>"#,
    )
    .unwrap();
    std::fs::write(root.join("serverDZ.cfg"), "hostname=\"Wave12 Modded\"; maxPlayers=16; verifySignatures=2; class Missions { class DayZ { template=\"dayzOffline.chernarusplus\"; }; };").unwrap();
    // Peer 0 steam_id (76561198000001000) is SuperAdmin; Peer 1 (76561198000001001) is NOT.
    std::fs::write(vpp_super_dir.join("SuperAdmins.txt"), "76561198000001000\n").unwrap();

    let cfg = DedicatedServerConfig::load_from_server_root(
        &root,
        DedicatedCliArgs {
            config_path: Some(root.join("serverDZ.cfg")),
            persistence_dir: Some(persistence_dir.clone()),
            profiles_dir: Some(root.join("profiles")),
            mods: vec!["@CF".to_owned(), "@VPPAdminTools".to_owned()],
            verify_signatures: Some(2),
            ..Default::default()
        },
    )
    .unwrap();
    assert!(cfg.is_vpp_superadmin("76561198000001000"));
    assert!(!cfg.is_vpp_superadmin("76561198000001001"));
    assert!(cfg.types_db().get("Wave12CustomRifle").is_some());

    let async_db = AsyncFilePlayersDb::open(&persistence_dir).unwrap();
    let world_store = AsyncWorldObjectStore::open(&persistence_dir).unwrap();
    let mut coord = super::stage4::Stage4Coordinator::from_dedicated_config_async_with_world_store(
        &cfg,
        Some(&root),
        async_db,
        world_store,
    );
    assert_eq!(coord.sig_ver_required, 2);
    assert!(coord.economy_overrides_loaded >= 1);
    assert!(coord.enforce_hooks_executed >= 1);
    assert!(coord.mod_cfg_patches_addons.iter().any(|a| a == "JM_CF_Scripts"));
    assert!(coord.mod_cfg_patches_addons.iter().any(|a| a == "VPPAdminTools"));
    let ch1 = coord.pbo_engine.as_ref().unwrap().build_challenge_mods().unwrap();
    assert!(ch1.mods.iter().any(|m| m.mod_id == 1_559_212_036));
    assert!(ch1.mods.iter().any(|m| m.mod_id == 1_828_439_124));
    let mh_addons = merge_mission_addons(
        &MissionHeaderMsg::default().add_ons,
        &coord.mod_cfg_patches_addons,
    );
    assert!(!mh_addons.iter().any(|a| a.starts_with('@')));
    assert!(mh_addons.iter().any(|a| a == "JM_CF_Scripts"));

    // Verify fail-closed verifySignatures=2 before spawning synthetic peers.
    let (verdict, _, _) = coord.evaluate_content_verdict(None);
    assert_eq!(verdict, ContentVerdict::Rejected { code: 0x71 });
    coord.sig_ver_required = 0;

    let journal = Rc::new(RefCell::new(Vec::new()));
    let (_server_addr, mut input, _sp, _tx_log, peers) =
        spawn_paired_multi_peers(2, 38500, &mut coord, &journal);
    assert!(
        coord.enforce_hooks_executed >= 3,
        "OnInit + StartingEquipSetup + OnClientReady should increment enforce_hooks_executed >= 3"
    );

    // Peer 0 (SuperAdmin) sends authorized VPP HealPlayer RPC(10420) targeting Peer 1.
    if let Some(sim1) = coord.enforce_mission.player_sim_mut(&peers[1].uid) {
        sim1.vitals.health = 25.0;
    }
    let vpp_heal_pkt = ReplicationMessage::ScriptRPC(ScriptRpcMsg {
        rpc_type: 10_420,
        rpc_target: 0,
        rpc_params: super::stage4::encode_vpp_script_rpc(
            "secret",
            "VPPAdminTools",
            "HealPlayer",
            &[ModParamValue::Str(peers[1].uid.clone())],
        ),
    })
    .encode_framed()
    .unwrap();
    coord.handle_game_message(
        &mut input,
        peers[0].session,
        peers[0].source,
        &vpp_heal_pkt,
        &journal,
    );
    assert!(coord.mod_rpcs_handled >= 1);
    assert!(
        (coord.enforce_mission.player_sim(&peers[1].uid).unwrap().vitals.health - 100.0).abs()
            < 0.01
    );

    // Peer 1 (NON-SuperAdmin) tries VPP SetTime RPC(10420) -> MUST fail closed (mod_rpcs_denied >= 1)!
    let vpp_unauth_pkt = ReplicationMessage::ScriptRPC(ScriptRpcMsg {
        rpc_type: 10_420,
        rpc_target: 0,
        rpc_params: super::stage4::encode_vpp_script_rpc(
            "guess",
            "VPPAdminTools",
            "SetTime",
            &[
                ModParamValue::Int(2026),
                ModParamValue::Int(12),
                ModParamValue::Int(25),
                ModParamValue::Int(3),
                ModParamValue::Int(0),
            ],
        ),
    })
    .encode_framed()
    .unwrap();
    coord.handle_game_message(
        &mut input,
        peers[1].session,
        peers[1].source,
        &vpp_unauth_pkt,
        &journal,
    );
    assert!(coord.mod_rpcs_denied >= 1);

    // Legitimate @CF framework RPC(10042) works cleanly.
    let cf_rpc_pkt = ReplicationMessage::ScriptRPC(ScriptRpcMsg {
        rpc_type: 10_042,
        rpc_target: 0,
        rpc_params: super::stage4::encode_cf_script_rpc(
            "CF",
            "RecieveModList",
            &[ModParamValue::Int(2)],
        ),
    })
    .encode_framed()
    .unwrap();
    let handled_before_cf = coord.mod_rpcs_handled;
    coord.handle_game_message(
        &mut input,
        peers[1].session,
        peers[1].source,
        &cf_rpc_pkt,
        &journal,
    );
    assert_eq!(coord.mod_rpcs_handled, handled_before_cf + 1);

    let hooks_before_dc = coord.enforce_hooks_executed;
    coord.on_session_disconnected(peers[0].session);
    coord.on_session_disconnected(peers[1].session);
    assert!(coord.enforce_hooks_executed > hooks_before_dc);
    coord.shutdown_persistence();
}

#[test]
fn multiclient_stage12_pbo_enforce_vm_add_rpc_and_call_queue() {
    use dayz_bootstrap::synthetic_pbo::{
        SyntheticPboBuilder, TEST_KEYPAIR_CF, TEST_KEYPAIR_DAYZ,
    };
    use dayz_config::{beta_config::DedicatedServerConfig, cli_compat::DedicatedCliArgs};
    use dayz_enforce::{
        script_vm::ModParamValue,
        storage_file::AsyncFilePlayersDb,
        world_storage::AsyncWorldObjectStore,
    };
    use dayz_world::replication_wire::{ReplicationMessage, ScriptRpcMsg};

    let root = diagnostic_report_case();
    let persistence_dir = root.join("storage_1");
    let mission_dir = root.join("mpmissions/dayzOffline.chernarusplus");
    for d in [
        root.join("dta"),
        root.join("keys"),
        root.join("@CF/addons"),
        root.join("@CF/keys"),
        persistence_dir.clone(),
        mission_dir.clone(),
    ] {
        std::fs::create_dir_all(d).unwrap();
    }
    std::fs::write(root.join("dayz.gproj"), b"GameProject {}").unwrap();

    let bin_pbo = SyntheticPboBuilder::new()
        .with_prefix("bin")
        .add_file("config.cpp", b"class CfgPatches { class DZ_Data {}; };")
        .build();
    let bin_sig = bin_pbo.sign_bisign(&TEST_KEYPAIR_DAYZ, "dayz", 3);
    std::fs::write(root.join("dta/bin.pbo"), &bin_pbo.pbo_bytes).unwrap();
    std::fs::write(
        root.join("dta/bin.pbo.dayz.bisign"),
        &bin_sig.bisign_bytes,
    )
    .unwrap();
    std::fs::write(root.join("keys/dayz.bikey"), &bin_sig.bikey_bytes).unwrap();

    let cf_pbo = SyntheticPboBuilder::new()
        .with_prefix("JM\\CF\\Scripts")
        .add_file("config.cpp", b"class CfgPatches { class JM_CF_Scripts {}; };")
        .add_file("3_Game\\cf_tag.h", b"#define CF_STAGE12_TAG \"STAGE12_OK\"\n")
        .add_file(
            "5_Mission\\cf_stage12.c",
            br#"
#include "JM/CF/Scripts/3_Game/cf_tag.h"
modded class MissionServer {
    int m_TimerHits = 0;
    override void OnInit() {
        super.OnInit();
        GetRPCManager().AddRPC("Stage12Mod", "EchoNote", this);
        GetGame().GetCallQueue().CallLater(this.OnPulse, 100, false);
        Print(CF_STAGE12_TAG);
    }
    void OnPulse() {
        m_TimerHits++;
        Print("STAGE12_PULSE_OK");
    }
    void EchoNote(CallType type, ParamsReadContext ctx, PlayerIdentity sender, Object target) {
        Param1<string> msg;
        if (ctx.Read(msg)) {
            PrintFormat("STAGE12_RPC:%1", msg.param1);
        }
    }
}
"#,
        )
        .build();
    let cf_sig = cf_pbo.sign_bisign(&TEST_KEYPAIR_CF, "cf_test", 3);
    std::fs::write(root.join("@CF/meta.cpp"), "publishedid = 1559212036;\n").unwrap();
    std::fs::write(root.join("@CF/addons/scripts.pbo"), &cf_pbo.pbo_bytes).unwrap();
    std::fs::write(
        root.join("@CF/addons/scripts.pbo.cf_test.bisign"),
        &cf_sig.bisign_bytes,
    )
    .unwrap();
    std::fs::write(root.join("@CF/keys/cf_test.bikey"), &cf_sig.bikey_bytes).unwrap();

    std::fs::write(
        mission_dir.join("cfgplayerspawnpoints.xml"),
        FALLBACK_CHERNARUS_SPAWN_XML,
    )
    .unwrap();
    std::fs::write(
        mission_dir.join("types.xml"),
        r#"<types><type name="Apple"><nominal>4</nominal><lifetime>1800</lifetime><restock>0</restock><min>2</min><quantmin>-1</quantmin><quantmax>-1</quantmax><cost>100</cost><flags count_in_cargo="0" count_in_hoarder="0" count_in_map="1" count_in_player="0" crafted="0" deloot="0"/></type></types>"#,
    )
    .unwrap();
    std::fs::write(
        root.join("serverDZ.cfg"),
        "hostname=\"Stage12 PBO VM\"; maxPlayers=8; verifySignatures=2; class Missions { class DayZ { template=\"dayzOffline.chernarusplus\"; }; };",
    )
    .unwrap();

    let cfg = DedicatedServerConfig::load_from_server_root(
        &root,
        DedicatedCliArgs {
            config_path: Some(root.join("serverDZ.cfg")),
            persistence_dir: Some(persistence_dir.clone()),
            mods: vec!["@CF".to_owned()],
            verify_signatures: Some(2),
            no_file_patching: true,
            ..Default::default()
        },
    )
    .unwrap();

    let async_db = AsyncFilePlayersDb::open(&persistence_dir).unwrap();
    let world_store = AsyncWorldObjectStore::open(&persistence_dir).unwrap();
    let mut coord = super::stage4::Stage4Coordinator::from_dedicated_config_async_with_world_store(
        &cfg,
        Some(&root),
        async_db,
        world_store,
    );
    assert!(coord.enforce_ctx.print_log.iter().any(|l| l == "STAGE12_OK"));
    assert_eq!(coord.enforce_vm.pending_call_queue_len(), 1);
    coord.sig_ver_required = 0;

    let journal = Rc::new(RefCell::new(Vec::new()));
    let (_addr, mut input, _sp, _tx, peers) =
        spawn_paired_multi_peers(1, 38600, &mut coord, &journal);

    // Script-registered `Stage12Mod::EchoNote` executes via CF ScriptRPC(10042).
    let rpc_pkt = ReplicationMessage::ScriptRPC(ScriptRpcMsg {
        rpc_type: 10_042,
        rpc_target: 0,
        rpc_params: super::stage4::encode_cf_script_rpc(
            "Stage12Mod",
            "EchoNote",
            &[ModParamValue::Str("hello-vm".into())],
        ),
    })
    .encode_framed()
    .unwrap();
    coord.handle_game_message(
        &mut input,
        peers[0].session,
        peers[0].source,
        &rpc_pkt,
        &journal,
    );
    assert!(
        coord
            .enforce_ctx
            .print_log
            .iter()
            .any(|l| l == "STAGE12_RPC:hello-vm")
    );

    // `tick_world` advances the Enforce VM CallQueue and fires `OnPulse`.
    coord.tick_world(&mut input, 150, &journal);
    assert!(
        coord
            .enforce_ctx
            .print_log
            .iter()
            .any(|l| l == "STAGE12_PULSE_OK")
    );
    coord.shutdown_persistence();
}

#[test]
fn multiclient_wave13_metrics_http_bercon_backup_rotation_and_json_roundtrip() {
    use super::dedicated::{STORAGE_BUNDLE_SCHEMA, run_export_json, run_import_json};
    use super::metrics_http::{LiveMetricsSnapshot, MetricsHttpServer};
    use dayz_config::{beta_config::DedicatedServerConfig, cli_compat::DedicatedCliArgs};
    use dayz_enforce::{
        players_db::{LoadBlobOutcome, LookupOutcome, PlayersDbBackend},
        storage_file::{AsyncFilePlayersDb, FilePlayersDb},
        world_storage::{AsyncWorldObjectStore, PersistedWorldObject, WorldObjectKind, WorldObjectStore},
    };
    use dayz_session::rcon::{
        BeRconClientCodec, BeRconCommand, BeRconConfig, BeRconServerPacket, BeRconUdpEndpoint,
    };
    use std::io::{Read as _, Write as _};
    use std::net::{SocketAddr, TcpStream, UdpSocket};
    use std::time::Duration;

    fn http_exchange(addr: SocketAddr, req: &str) -> (String, String) {
        let mut stream = TcpStream::connect(addr).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_millis(1000)))
            .unwrap();
        stream.write_all(req.as_bytes()).unwrap();
        let mut resp = Vec::new();
        stream.read_to_end(&mut resp).unwrap();
        let text = String::from_utf8(resp).unwrap();
        let (headers, body) = text.split_once("\r\n\r\n").unwrap();
        (headers.to_owned(), body.to_owned())
    }

    // 1. Live zero-dep HTTP metrics server (`/healthz`, `/metrics.json`, 404, 405, secret-free).
    let mut http = MetricsHttpServer::start(
        "127.0.0.1:0".parse().unwrap(),
        LiveMetricsSnapshot {
            uptime_secs: 42,
            ticks: 1337,
            p50_tick_us: 180,
            p95_tick_us: 420,
            p99_tick_us: 640,
            max_tick_us: 950,
            synthetic_peers: 7,
            players_online: 2,
            players_spawned: 2,
            remote_players_replicated: 1,
            creatures_spawned: 5,
            world_objects_persisted: 4,
            ce_active_loot: 1,
            ce_expired_total: 2,
            ce_restocked_total: 3,
            ce_active_events: 4,
            ce_events_expired_total: 5,
            verify_signatures: 2,
            pbo_verifications_passed: 2,
            pbo_verifications_rejected: 0,
            rcon_commands_handled: 3,
            anticheat_violations: 0,
            mods_loaded: std::sync::Arc::from(["@CF".to_owned()]),
            enforce_hooks_executed: 5,
            mod_rpcs_handled: 2,
            persistence_backups_enabled: 3,
            server_locked: false,
            server_ready: true,
            ..Default::default()
        },
    )
    .unwrap();
    let http_addr = http.local_addr();

    let (h_hdr, h_body) = http_exchange(http_addr, "GET /healthz HTTP/1.1\r\nHost: localhost\r\n\r\n");
    assert!(h_hdr.starts_with("HTTP/1.1 200 OK"), "{h_hdr}");
    let h_json: serde_json::Value = serde_json::from_str(&h_body).unwrap();
    assert_eq!(h_json["status"], "ok");
    assert_eq!(h_json["server_ready"], true);
    assert_eq!(h_json["uptime_secs"], 42);

    http.update_nonblocking(|snap| {
        snap.ticks = 2000;
        snap.server_locked = true;
    });

    let (m_hdr, m_body) =
        http_exchange(http_addr, "GET /metrics.json HTTP/1.1\r\nHost: localhost\r\n\r\n");
    assert!(m_hdr.starts_with("HTTP/1.1 200 OK"), "{m_hdr}");
    assert!(!m_body.contains("rcon_password"));
    assert!(!m_body.contains("steam_ticket"));
    let m_json: serde_json::Value = serde_json::from_str(&m_body).unwrap();
    assert_eq!(m_json["ticks"], 2000);
    assert_eq!(m_json["ce_active_loot"], 1);
    assert_eq!(m_json["p95_tick_us"], 420);
    assert_eq!(m_json["p99_tick_us"], 640);
    assert_eq!(m_json["persistence_backups_enabled"], 3);
    assert_eq!(m_json["server_locked"], true);
    assert_eq!(m_json["mods_loaded"][0], "@CF");

    let (nf_hdr, _) = http_exchange(http_addr, "GET /nope HTTP/1.1\r\nHost: localhost\r\n\r\n");
    assert!(nf_hdr.starts_with("HTTP/1.1 404 Not Found"), "{nf_hdr}");

    let (ma_hdr, _) = http_exchange(
        http_addr,
        "POST /metrics.json HTTP/1.1\r\nHost: localhost\r\n\r\n",
    );
    assert!(
        ma_hdr.starts_with("HTTP/1.1 405 Method Not Allowed"),
        "{ma_hdr}"
    );
    assert_eq!(http.requests_served(), 4);

    let (p_hdr, p_body) = http_exchange(
        http_addr,
        "GET /metrics/prometheus HTTP/1.1\r\nHost: localhost\r\n\r\n",
    );
    assert!(p_hdr.starts_with("HTTP/1.1 200 OK"), "{p_hdr}");
    assert!(p_body.contains("dayz_ticks_total 2000"), "{p_body}");
    assert!(p_body.contains("dayz_ce_restocked_total 3"));
    assert!(p_body.contains("dayz_ce_events_expired_total 5"));
    assert_eq!(http.requests_served(), 5);
    http.stop();

    // 2. BERCon commands (`admins`, `missions`, `reloadbans`, `maxping`, `#lock`, `#unlock`, `#restart`)
    //    plus persistence backup rotation (`.bak.1`), corruption recovery, and `export-json`/`import-json`.
    let root = diagnostic_report_case();
    let mission_dir = root.join("mpmissions/dayzOffline.chernarusplus");
    let storage_dir = root.join("storage_1");
    let imported_dir = root.join("storage_imported");
    std::fs::create_dir_all(&mission_dir).unwrap();
    std::fs::create_dir_all(&storage_dir).unwrap();
    std::fs::write(
        mission_dir.join("cfgplayerspawnpoints.xml"),
        FALLBACK_CHERNARUS_SPAWN_XML,
    )
    .unwrap();
    std::fs::write(
        mission_dir.join("types.xml"),
        r#"<types><type name="Apple"><nominal>4</nominal><lifetime>1800</lifetime><restock>0</restock><min>2</min><quantmin>-1</quantmin><quantmax>-1</quantmax><cost>100</cost><flags count_in_cargo="0" count_in_hoarder="0" count_in_map="1" count_in_player="0" crafted="0" deloot="0"/></type></types>"#,
    )
    .unwrap();
    std::fs::write(
        mission_dir.join("types.xml"),
        r#"<types><type name="Apple"><nominal>4</nominal><lifetime>1800</lifetime><restock>0</restock><min>2</min><quantmin>-1</quantmin><quantmax>-1</quantmax><cost>100</cost><flags count_in_cargo="0" count_in_hoarder="0" count_in_map="1" count_in_player="0" crafted="0" deloot="0"/></type></types>"#,
    )
    .unwrap();
    std::fs::write(
        root.join("serverDZ.cfg"),
        "hostname=\"Wave13 Ops\"; maxPlayers=16; verifySignatures=0; class Missions { class DayZ { template=\"dayzOffline.chernarusplus\"; }; };",
    )
    .unwrap();

    let cfg = DedicatedServerConfig::load_from_server_root(
        &root,
        DedicatedCliArgs {
            config_path: Some(root.join("serverDZ.cfg")),
            persistence_dir: Some(storage_dir.clone()),
            ..Default::default()
        },
    )
    .unwrap();

    let mut async_db = AsyncFilePlayersDb::open(&storage_dir).unwrap();
    async_db.set_max_backups(3);
    let mut async_world = AsyncWorldObjectStore::open(&storage_dir).unwrap();
    async_world.set_max_backups(3);
    let mut coord = super::stage4::Stage4Coordinator::from_dedicated_config_async_with_world_store(
        &cfg,
        Some(&root),
        async_db,
        async_world,
    );
    let journal = Rc::new(RefCell::new(Vec::new()));
    let (_server_addr, mut input, _sp, _tx_log, peers) =
        spawn_paired_multi_peers(1, 38600, &mut coord, &journal);
    assert_eq!(coord.active_player_count(), 1);

    let mut rcon =
        BeRconUdpEndpoint::bind("127.0.0.1:0".parse().unwrap(), BeRconConfig::new("Wave13Rcon"))
            .unwrap();
    let rcon_addr = rcon.local_addr().unwrap();
    let admin = UdpSocket::bind("127.0.0.1:0").unwrap();
    admin
        .set_read_timeout(Some(Duration::from_millis(500)))
        .unwrap();
    admin
        .send_to(&BeRconClientCodec::encode_login("Wave13Rcon").unwrap(), rcon_addr)
        .unwrap();
    let _ = rcon.poll(8, 10, |a, _s, cmd| {
        coord.handle_rcon_command(&mut input, a, cmd, &journal)
    });
    let mut rx = [0u8; 2048];
    let (n, _) = admin.recv_from(&mut rx).unwrap();
    assert_eq!(
        BeRconClientCodec::decode_server_packet(&rx[..n]).unwrap(),
        BeRconServerPacket::LoginResult { accepted: true }
    );

    let send_rcon = |seq: u8, text: &str, coord: &mut super::stage4::Stage4Coordinator, input: &mut MultiRuntime, rcon: &mut BeRconUdpEndpoint| -> String {
        let mut buf = [0u8; 2048];
        admin
            .send_to(&BeRconClientCodec::encode_command(seq, text).unwrap(), rcon_addr)
            .unwrap();
        let _ = rcon.poll(8, 20 + u64::from(seq) * 10, |a, _s, cmd| {
            coord.handle_rcon_command(input, a, cmd, &journal)
        });
        let (n, _) = admin.recv_from(&mut buf).unwrap();
        match BeRconClientCodec::decode_server_packet(&buf[..n]).unwrap() {
            BeRconServerPacket::CommandResponse { body, .. } => String::from_utf8(body).unwrap(),
            other => panic!("unexpected RCON packet for '{text}': {other:?}"),
        }
    };

    let admins_resp = send_rcon(0, "admins", &mut coord, &mut input, &mut rcon);
    assert!(admins_resp.contains("Connected RCon admins:"), "{admins_resp}");
    let missions_resp = send_rcon(1, "missions", &mut coord, &mut input, &mut rcon);
    assert!(missions_resp.contains("dayzOffline.chernarusplus"), "{missions_resp}");
    let reload_resp = send_rcon(2, "reloadbans", &mut coord, &mut input, &mut rcon);
    assert!(reload_resp.contains("Reloaded"), "{reload_resp}");
    let maxping_resp = send_rcon(3, "maxping 175", &mut coord, &mut input, &mut rcon);
    assert!(maxping_resp.contains("175"), "{maxping_resp}");
    assert_eq!(coord.max_ping_ms, 175);

    let lock_resp = send_rcon(4, "#lock", &mut coord, &mut input, &mut rcon);
    assert!(lock_resp.contains("locked"), "{lock_resp}");
    assert!(coord.server_locked);

    // Direct BeRconCommand::Unlock + Restart verification.
    let unlock_resp = coord
        .handle_rcon_command(&mut input, rcon_addr, BeRconCommand::Unlock, &journal)
        .unwrap();
    assert!(unlock_resp.contains("unlocked"), "{unlock_resp}");
    assert!(!coord.server_locked);
    let restart_resp = coord
        .handle_rcon_command(&mut input, rcon_addr, BeRconCommand::Restart, &journal)
        .unwrap();
    assert!(restart_resp.contains("Restarting"), "{restart_resp}");
    assert_eq!(
        coord.shutdown_requested_reason.as_deref(),
        Some("rcon_restart")
    );

    // Save state cleanly so backup rotation & export/import roundtrip have real data.
    coord.on_session_disconnected(peers[0].session);
    coord.flush_persistence_on_shutdown();
    coord.shutdown_persistence();

    // Rotate persistence backups >= 2 flushes & verify `.bak.1` + corruption auto-recovery.
    let expected_pid = {
        let mut p_db = FilePlayersDb::open(&storage_dir).unwrap();
        p_db.set_max_backups(3);
        let id = p_db
            .lookup_or_create_by_uid("76561198000009999")
            .unwrap()
            .id();
        p_db.save_player(id, b"wave13-blob-v1").unwrap();
        p_db.save_player(id, b"wave13-blob-v2").unwrap();
        assert!(storage_dir.join("players.bin.bak.1").is_file());

        let mut w_db = WorldObjectStore::open(&storage_dir).unwrap();
        w_db.set_max_backups(3);
        w_db.upsert(PersistedWorldObject {
            object_id: 90_013,
            kind: WorldObjectKind::StashContainer,
            classname: "SeaChest".to_owned(),
            position: [5000.0, 12.0, 5000.0],
            yaw: 0.5,
            health01: 0.9,
            state_flags: 1,
            payload: b"loot".to_vec(),
        })
        .unwrap();
        w_db.upsert(PersistedWorldObject {
            object_id: 90_013,
            kind: WorldObjectKind::StashContainer,
            classname: "SeaChest".to_owned(),
            position: [5005.0, 12.0, 5005.0],
            yaw: 1.0,
            health01: 1.0,
            state_flags: 3,
            payload: b"loot-v2".to_vec(),
        })
        .unwrap();
        assert!(storage_dir.join("world_objects.bin.bak.1").is_file());
        id
    };

    // Corrupt primary `players.bin` and verify `FilePlayersDb::open` auto-recovers from `.bak.1`.
    std::fs::write(storage_dir.join("players.bin"), b"CORRUPT").unwrap();
    let mut recovered = FilePlayersDb::open(&storage_dir).unwrap();
    let LookupOutcome::AliveExisting { id: recovered_id } =
        recovered.lookup_or_create_by_uid("76561198000009999").unwrap()
    else {
        panic!("expected recovered existing alive row");
    };
    assert_eq!(recovered_id, expected_pid);
    assert_eq!(
        recovered.load_blob(recovered_id).unwrap(),
        LoadBlobOutcome::Loaded {
            data: b"wave13-blob-v1".to_vec()
        }
    );
    drop(recovered);

    // Export combined JSON bundle and import into a fresh storage dir.
    let bundle_path = root.join("exports/wave13-bundle.json");
    run_export_json(&storage_dir, &bundle_path).unwrap();
    let bundle_json: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&bundle_path).unwrap()).unwrap();
    assert_eq!(bundle_json["schema"], STORAGE_BUNDLE_SCHEMA);
    assert!(bundle_json["players"].is_object());
    assert!(bundle_json["world_objects"].is_object());

    run_import_json(&bundle_path, &imported_dir).unwrap();
    let mut imp_players = FilePlayersDb::open(&imported_dir).unwrap();
    let imp_world = WorldObjectStore::open(&imported_dir).unwrap();
    let LookupOutcome::AliveExisting { id: imp_id } =
        imp_players.lookup_or_create_by_uid("76561198000009999").unwrap()
    else {
        panic!("expected imported existing alive row");
    };
    assert_eq!(
        imp_players.load_blob(imp_id).unwrap(),
        LoadBlobOutcome::Loaded {
            data: b"wave13-blob-v1".to_vec()
        }
    );
    assert_eq!(imp_world.get(90_013).unwrap().state_flags, 3);

    // Wrong bundle schema MUST fail closed.
    let bad_bundle = root.join("exports/bad.json");
    std::fs::write(&bad_bundle, r#"{"schema":"wrong","players":{},"world_objects":{}}"#).unwrap();
    assert!(run_import_json(&bad_bundle, &imported_dir).is_err());

    // Bidirectional Vanilla SQLite/CE migration CLI handlers (`export-vanilla` <-> `import-vanilla`).
    let vanilla_dir = root.join("vanilla_export");
    let reimported_vanilla_dir = root.join("reimported_from_vanilla");
    super::dedicated::run_export_vanilla(&storage_dir, &vanilla_dir).unwrap();
    assert!(vanilla_dir.join("players.db").is_file());
    super::dedicated::run_import_vanilla(&vanilla_dir, &reimported_vanilla_dir).unwrap();
    let mut van_players = FilePlayersDb::open(&reimported_vanilla_dir).unwrap();
    let van_world = WorldObjectStore::open(&reimported_vanilla_dir).unwrap();
    let LookupOutcome::AliveExisting { id: van_pid } = van_players
        .lookup_or_create_by_uid("76561198000009999")
        .unwrap()
    else {
        panic!("expected vanilla-roundtripped existing alive row");
    };
    assert_eq!(
        van_players.load_blob(van_pid).unwrap(),
        LoadBlobOutcome::Loaded {
            data: b"wave13-blob-v1".to_vec()
        }
    );
    assert!(van_world.get(90_013).is_some());
}

#[test]
fn a2s_rules_and_player_roundtrip_match_dayz_launcher_v2() {
    use super::dedicated::{
        build_a2s_player_bytes, build_a2s_rules_bytes,
    };
    use dayz_config::{beta_config::DedicatedServerConfig, cli_compat::DedicatedCliArgs};
    use std::net::SocketAddr;

    // Source ports may change on retry.
    let challenges = dayz_query::responder::Challenges::default();
    let challenge = |addr: SocketAddr| {
        let dayz_query::responder::Request::Challenge(cookie) =
            challenges.classify(addr.ip(), 1, true, dayz_query::INFO_REQUEST)
        else {
            panic!("expected challenge")
        };
        cookie
    };
    let src_a: SocketAddr = "127.0.0.1:41001".parse().unwrap();
    let src_a2: SocketAddr = "127.0.0.1:41002".parse().unwrap();
    let src_b: SocketAddr = "10.0.0.5:41001".parse().unwrap();
    let ch_a = challenge(src_a);
    assert_eq!(ch_a, challenge(src_a2));
    assert_ne!(ch_a, [0xFF, 0xFF, 0xFF, 0xFF]);
    assert_ne!(ch_a, [0, 0, 0, 0]);
    assert_ne!(ch_a, challenge(src_b));

    let ch_reply = dayz_query::encode_reply(&dayz_query::Reply::Challenge(ch_a)).unwrap();
    assert_eq!(&ch_reply[..5], &[0xFF, 0xFF, 0xFF, 0xFF, 0x41]);
    assert_eq!(&ch_reply[5..9], &ch_a);

    // 2. Vanilla A2S_RULES (verifySignatures=0 -> 0 mods, 0 signatures) round-trips cleanly.
    let root = diagnostic_report_case();
    let mission_dir = root.join("mpmissions/dayzOffline.chernarusplus");
    std::fs::create_dir_all(&mission_dir).unwrap();
    std::fs::write(
        mission_dir.join("cfgplayerspawnpoints.xml"),
        FALLBACK_CHERNARUS_SPAWN_XML,
    )
    .unwrap();
    std::fs::write(
        mission_dir.join("types.xml"),
        r#"<types><type name="Apple"><nominal>4</nominal><lifetime>1800</lifetime><restock>0</restock><min>2</min><quantmin>-1</quantmin><quantmax>-1</quantmax><cost>100</cost><flags count_in_cargo="0" count_in_hoarder="0" count_in_map="1" count_in_player="0" crafted="0" deloot="0"/></type></types>"#,
    )
    .unwrap();
    std::fs::write(
        root.join("serverDZ.cfg"),
        "hostname=\"Vanilla Query\"; maxPlayers=16; verifySignatures=0; class Missions { class DayZ { template=\"dayzOffline.chernarusplus\"; }; };",
    )
    .unwrap();
    let vanilla_cfg = DedicatedServerConfig::load_from_server_root(
        &root,
        DedicatedCliArgs {
            config_path: Some(root.join("serverDZ.cfg")),
            ..Default::default()
        },
    )
    .unwrap();

    let vanilla_wire = build_a2s_rules_bytes(&vanilla_cfg, &[], &[]).unwrap();
    let vanilla_rules = dayz_query::rules::decode_rules(&vanilla_wire).unwrap();
    let vanilla_meta = dayz_query::rules::decode_dayz_v2(&vanilla_rules).unwrap();
    assert_eq!(vanilla_meta.version, 2);
    assert_eq!(vanilla_meta.flags, 0);
    assert_eq!(vanilla_meta.dlc_mask, 0);
    assert!(vanilla_meta.mods.is_empty());
    assert!(vanilla_meta.signatures.is_empty());
    assert_eq!(vanilla_meta.description, Some(String::new()));
    let vanilla_outer: std::collections::BTreeMap<&[u8], &[u8]> = vanilla_rules
        .entries
        .iter()
        .filter(|e| e.key.len() != 2)
        .map(|e| (e.key.as_slice(), e.value.as_slice()))
        .collect();
    for (k, v) in [
        ("allowedBuild", "0"),
        ("clientPort", "0"),
        ("dedicated", "1"),
        ("island", "chernarusplus"),
        ("language", "65545"),
        ("platform", "win"),
        ("requiredBuild", "0"),
        ("requiredVersion", "130"),
        ("timeLeft", "15"),
    ] {
        assert_eq!(
            vanilla_outer.get(k.as_bytes()).copied(),
            Some(v.as_bytes()),
            "missing or mismatched stock rule '{k}'"
        );
    }

    // 3. Modded A2S_RULES with verifySignatures=2 default fallback (`["dayz"]`) and multi-page list.
    std::fs::write(
        root.join("serverDZ.cfg"),
        "hostname=\"Modded Query\"; maxPlayers=16; verifySignatures=2; class Missions { class DayZ { template=\"dayzOffline.chernarusplus\"; }; };",
    )
    .unwrap();
    let sig_cfg = DedicatedServerConfig::load_from_server_root(
        &root,
        DedicatedCliArgs {
            config_path: Some(root.join("serverDZ.cfg")),
            ..Default::default()
        },
    )
    .unwrap();
    let fallback_wire = build_a2s_rules_bytes(&sig_cfg, &[], &[]).unwrap();
    let fallback_rules = dayz_query::rules::decode_rules(&fallback_wire).unwrap();
    let fallback_meta = dayz_query::rules::decode_dayz_v2(&fallback_rules).unwrap();
    assert_eq!(fallback_meta.signatures, vec!["dayz".to_owned()]);

    let mods = vec![
        "@CF".to_owned(),
        "@VPPAdminTools".to_owned(),
        "@Community-Online-Tools".to_owned(),
        "@BaseBuildingPlus".to_owned(),
        "@DayZ-Expansion-Core".to_owned(),
    ];
    let sigs = vec![
        "dayz".to_owned(),
        "cf".to_owned(),
        "vpp".to_owned(),
        "bbp".to_owned(),
        "expansion".to_owned(),
    ];
    let modded_wire = build_a2s_rules_bytes(&sig_cfg, &mods, &sigs).unwrap();
    let modded_rules = dayz_query::rules::decode_rules(&modded_wire).unwrap();
    let carrier_pages: Vec<_> = modded_rules
        .entries
        .iter()
        .filter(|e| e.key.len() == 2)
        .collect();
    assert!(carrier_pages.len() >= 2, "expected multi-page carrier chunks");
    for (idx, entry) in carrier_pages.iter().enumerate() {
        assert_eq!(entry.key, vec![(idx + 1) as u8, carrier_pages.len() as u8]);
        assert!(entry.value.len() <= 127);
    }
    let modded_meta = dayz_query::rules::decode_dayz_v2(&modded_rules).unwrap();
    assert_eq!(
        modded_meta
            .mods
            .iter()
            .map(|m| m.name.as_str())
            .collect::<Vec<_>>(),
        vec![
            "@CF",
            "@VPPAdminTools",
            "@Community-Online-Tools",
            "@BaseBuildingPlus",
            "@DayZ-Expansion-Core",
        ]
    );
    assert_eq!(modded_meta.signatures, sigs);

    // Massive signature list forces A2S_RULES overflow flag within <= 64 SteamLayerWrap slots.
    let many_sigs: Vec<String> = (0..220)
        .map(|i| format!("very_long_signature_key_entry_number_{i:04}"))
        .collect();
    let capped_wire = build_a2s_rules_bytes(&sig_cfg, &mods, &many_sigs).unwrap();
    let capped_rules = dayz_query::rules::decode_rules(&capped_wire).unwrap();
    let capped_pages: Vec<_> = capped_rules.entries.iter().filter(|e| e.key.len() == 2).collect();
    assert!(capped_pages.len() <= usize::from(dayz_query::rules::MAX_RULES_PAGES));
    let capped_meta = dayz_query::rules::decode_dayz_v2(&capped_rules).unwrap();
    assert_ne!(
        capped_meta.flags & dayz_query::rules::FLAG_SIGNATURE_LIST_OVERFLOWED,
        0
    );

    // SyncJuncture 1:1 retail parameter verification for SJ_BROKEN_LEGS(21) & SJ_DAMAGE_HIT(0).
    let sj_legs = dayz_world::replication_wire::SyncJunctureMsg::broken_legs(2);
    let mut rd_legs = dayz_world::wire_codec::ParamsReader::new(&sj_legs.params);
    assert_eq!(rd_legs.read_int().unwrap(), 2);
    assert!(rd_legs.is_empty());

    let sj_hit = dayz_world::replication_wire::SyncJunctureMsg::damage_hit(1, 90.0, 12.5, true, true)
        .unwrap();
    let mut rd_hit = dayz_world::wire_codec::ParamsReader::new(&sj_hit.params);
    assert_eq!(rd_hit.read_int().unwrap(), 1);
    assert!((rd_hit.read_float().unwrap() - 90.0).abs() < 1e-4);
    assert!((rd_hit.read_float().unwrap() - 12.5).abs() < 1e-4);
    assert!(rd_hit.read_bool().unwrap());
    assert!(rd_hit.read_bool().unwrap());
    assert!(rd_hit.is_empty());

    // 4. A2S_PLAYER (0x44) encoding for empty and active player sets.
    assert_eq!(
        build_a2s_player_bytes(&[]),
        vec![0xFF, 0xFF, 0xFF, 0xFF, 0x44, 0x00]
    );
    let players_pkt = build_a2s_player_bytes(&[("Survivor1", 12.5), ("Survivor2", 42.0)]);
    assert_eq!(&players_pkt[..6], &[0xFF, 0xFF, 0xFF, 0xFF, 0x44, 0x02]);
    let mut off = 6usize;
    assert_eq!(players_pkt[off], 0);
    off += 1;
    assert_eq!(&players_pkt[off..off + 10], b"Survivor1\0");
    off += 10;
    assert_eq!(i32::from_le_bytes(players_pkt[off..off + 4].try_into().unwrap()), 0);
    off += 4;
    assert_eq!(f32::from_le_bytes(players_pkt[off..off + 4].try_into().unwrap()), 12.5);
    off += 4;
    assert_eq!(players_pkt[off], 1);
    off += 1;
    assert_eq!(&players_pkt[off..off + 10], b"Survivor2\0");
    off += 10;
    assert_eq!(i32::from_le_bytes(players_pkt[off..off + 4].try_into().unwrap()), 0);
    off += 4;
    assert_eq!(f32::from_le_bytes(players_pkt[off..off + 4].try_into().unwrap()), 42.0);
    assert_eq!(off + 4, players_pkt.len());
}

#[test]
fn live_mode_omits_synthetic_props_and_respawn_cleans_attached_children() {
    use dayz_config::{
        admin_lists::{AccessControlLists, BeServerConfig},
        beta_config::DedicatedServerConfig,
        cli_compat::DedicatedCliArgs,
        messages_xml::MessagesConfig,
    };
    use dayz_enforce::{
        storage_file::AsyncFilePlayersDb,
        survival::ActivityLevel,
        world_storage::AsyncWorldObjectStore,
    };
    use dayz_world::{
        CreatureKind,
        entity::{EntityKind, EntityLifecycle, NetworkObjectSpec},
        replication_wire::{
            ERPC_SYNC_DISPLAY_STATUS, ReplicationMessage, SJ_STAMINA, decode_message_packet,
        },
        wire_codec::{
            CreateLocation, decode_create_location, hash37_lower,
        },
    };

    let root = diagnostic_report_case();
    let persistence_dir = root.join("storage_1");
    let mpmissions = root.join("mpmissions");
    std::fs::create_dir_all(&persistence_dir).unwrap();
    std::fs::create_dir_all(mpmissions.join("dayzOffline.chernarusplus")).unwrap();

    let cfg = DedicatedServerConfig::from_raw_texts(
        "hostname=\"Live Mode Regression\"; maxPlayers=8; verifySignatures=0; class Missions { class DayZ { template=\"dayzOffline.chernarusplus\"; }; };",
        DedicatedCliArgs {
            persistence_dir: Some(persistence_dir.clone()),
            ..Default::default()
        },
        &mpmissions,
        "<types/>",
        FALLBACK_CHERNARUS_SPAWN_XML,
    )
    .unwrap()
    .with_ops_configs(
        MessagesConfig::default(),
        None,
        BeServerConfig::default(),
        None,
        AccessControlLists::default(),
        None,
        None,
    )
    .unwrap();

    let async_db = AsyncFilePlayersDb::open(&persistence_dir).unwrap();
    let world_store = AsyncWorldObjectStore::open(&persistence_dir).unwrap();
    let mut coord = super::stage4::Stage4Coordinator::from_dedicated_config_live(
        &cfg,
        Some(&root),
        async_db,
        world_store,
        false,
    );
    assert!(coord.sample_building.is_none());
    assert!(coord.sample_loot.is_none());

    let journal = Rc::new(RefCell::new(Vec::new()));
    let (server_addr, mut input, _sp, tx_log, mut peers) =
        spawn_paired_multi_peers(1, 38900, &mut coord, &journal);
    assert!(coord.sample_building.is_none());
    assert!(coord.sample_loot.is_none());

    for _ in 0..8 {
        coord.tick_world(&mut input, 50, &journal);
    }
    let mut attached_slots = Vec::new();
    let mut cargo_count = 0usize;
    let mut dec = [0u8; 4096];
    for (dest, wire) in &tx_log.borrow()[..] {
        if *dest != peers[0].source {
            continue;
        }
        let mut used = dec.len() as u64;
        if peers[0]
            .client
            .receive_local(server_addr, wire, &mut dec, &mut used)
            .is_ok()
            && let Ok(msgs) = decode_message_packet(&dec[24..used as usize])
        {
            for msg in msgs {
                if let ReplicationMessage::CreateEntityAi(ce) = msg
                    && let Some(loc_bytes) = ce.vehicle.create_location
                    && let Ok(loc) = decode_create_location(&loc_bytes)
                {
                    match loc {
                        CreateLocation::Attachment { slot_id, .. } => {
                            attached_slots.push(slot_id);
                        }
                        CreateLocation::Cargo { .. } => {
                            cargo_count += 1;
                        }
                        _ => {}
                    }
                }
            }
        }
    }
    assert!(
        attached_slots.contains(&(hash37_lower("Body") as i32))
            && attached_slots.contains(&(hash37_lower("Legs") as i32))
            && attached_slots.contains(&(hash37_lower("Feet") as i32)),
        "expected Body/Legs/Feet hash37 slot attachments, got {attached_slots:?}"
    );
    assert!(cargo_count >= 3, "expected 3 pocket cargo items, got {cargo_count}");

    let p0_pos = coord
        .enforce_mission
        .player_sim(&peers[0].uid)
        .unwrap()
        .position;
    let zmb_id = coord
        .creature_ai
        .spawn_agent(
            CreatureKind::Infected,
            "ZmbM_CitizenASkinny_Blue",
            [p0_pos.x + 1.0, p0_pos.y, p0_pos.z],
            10.0,
            coord.terrain.as_ref(),
        )
        .unwrap();
    let zmb_net = coord
        .world_runtime
        .spawn_world_object(
            NetworkObjectSpec {
                kind: EntityKind::DayZCreature,
                shape: "ZmbM_CitizenASkinny_Blue".to_owned(),
                position: [p0_pos.x + 1.0, p0_pos.y, p0_pos.z],
                ..Default::default()
            },
            coord.elapsed_ms(),
        )
        .unwrap();
    let zmb_oid = coord.world_runtime.registry().get(zmb_net).unwrap().object_id;
    coord.creature_ai.bind_net_id(zmb_id, zmb_net);
    coord.creature_by_net_id.insert(zmb_net, zmb_id);
    coord.creature_by_object_id.insert(zmb_oid, zmb_id);
    coord.creature_bindings.insert(zmb_id, (zmb_net, zmb_oid));

    coord.last_ai_tick_ms = 0;
    coord.last_survival_tick_ms = 0;
    let now_ms = coord.elapsed_ms();
    for sess in coord.sessions.values_mut() {
        sess.spawn_protected_until_ms = now_ms + 30_000;
        sess.activity = ActivityLevel::Sprint;
        sess.last_input_ms = now_ms;
    }
    let tx_before_survival = tx_log.borrow().len();
    for _ in 0..3 {
        coord.started_at -= std::time::Duration::from_millis(60);
        coord.last_ai_tick_ms = 0;
        coord.tick_world(&mut input, 250, &journal);
    }
    assert_eq!(
        coord.combat_events, 0,
        "live mode must respect player spawn protection window"
    );
    let mut saw_stamina_sj = false;
    let mut saw_display_status_rpc = false;
    for (dest, wire) in &tx_log.borrow()[tx_before_survival..] {
        if *dest != peers[0].source {
            continue;
        }
        let mut used = dec.len() as u64;
        if peers[0]
            .client
            .receive_local(server_addr, wire, &mut dec, &mut used)
            .is_ok()
            && let Ok(msgs) = decode_message_packet(&dec[24..used as usize])
        {
            for msg in msgs {
                match msg {
                    ReplicationMessage::SyncJuncture(sj) if sj.juncture_id == SJ_STAMINA => {
                        saw_stamina_sj = true;
                    }
                    ReplicationMessage::ScriptRPC(rpc)
                        if rpc.rpc_type == ERPC_SYNC_DISPLAY_STATUS =>
                    {
                        saw_display_status_rpc = true;
                    }
                    _ => {}
                }
            }
        }
    }
    assert!(saw_stamina_sj, "expected SJ_STAMINA sync on survival tick");
    assert!(
        saw_display_status_rpc,
        "expected ERPC_SYNC_DISPLAY_STATUS sync on survival tick"
    );

    let p0_net = coord
        .sessions
        .get(&peers[0].session)
        .unwrap()
        .world_net_id
        .unwrap();
    let clothing_children = coord.world_runtime.registry().children_of(p0_net).to_vec();
    let mut all_descendants = clothing_children.clone();
    for &c in &clothing_children {
        all_descendants.extend_from_slice(coord.world_runtime.registry().children_of(c));
    }
    assert_eq!(
        all_descendants.len(),
        dayz_enforce::mission_server::default_alpha_starting_descriptors().len(),
        "expected clothing attachments + cargo pocket descendants before despawn"
    );
    let despawned = coord
        .world_runtime
        .despawn_player(peers[0].dpnid.max(1) as u32)
        .unwrap();
    assert!(despawned.is_some());
    for child in all_descendants {
        assert!(
            coord
                .world_runtime
                .registry()
                .get(child)
                .is_none_or(|o| o.lifecycle == EntityLifecycle::Deleted && !o.is_active()),
            "descendant {child:?} remained active after despawn_player"
        );
    }
}

#[test]
fn virtual_hud_thresholds_and_no_unsolicited_thermometer_sync() {
    use dayz_enforce::{player_sim::PlayerVitals, survival::ActivityLevel};
    use dayz_world::{
        ERPC_SYNC_THERMOMETER,
        replication_wire::{ReplicationMessage, decode_message_packet},
    };

    let mut vitals = PlayerVitals::default();
    let default_masks = super::stage5::encode_virtual_hud_masks(&vitals, ActivityLevel::Idle);
    assert_eq!((default_masks[1] >> 3) & 7, 0, "default energy must be white");
    assert_eq!((default_masks[1] >> 9) & 7, 0, "default water must be white");

    vitals.energy = 250.0;
    vitals.water = 250.0;
    let warn_masks = super::stage5::encode_virtual_hud_masks(&vitals, ActivityLevel::Walk);
    assert_eq!((warn_masks[1] >> 3) & 7, 1, "energy < 300 must be yellow");
    assert_eq!((warn_masks[1] >> 9) & 7, 1, "water < 300 must be yellow");

    vitals.energy = 120.0;
    vitals.water = 120.0;
    let crit_masks = super::stage5::encode_virtual_hud_masks(&vitals, ActivityLevel::Walk);
    assert_eq!((crit_masks[1] >> 3) & 7, 2, "energy < 150 must be red");
    assert_eq!((crit_masks[1] >> 9) & 7, 2, "water < 150 must be red");

    vitals.energy = 25.0;
    vitals.water = 25.0;
    let blink_masks = super::stage5::encode_virtual_hud_masks(&vitals, ActivityLevel::Sprint);
    assert_eq!((blink_masks[1] >> 3) & 7, 3, "energy < 50 must blink red");
    assert_eq!((blink_masks[1] >> 9) & 7, 3, "water < 50 must blink red");

    vitals.temperature_c = 35.0;
    let mut last_health = vitals.health;
    let mut last_blood = vitals.blood;
    let mut last_shock = vitals.shock;
    let mut last_temp_c = 36.2;
    let mut out = Vec::new();
    super::stage5::build_vitals_sync_packets(
        42,
        3,
        &vitals,
        &mut last_health,
        &mut last_blood,
        &mut last_shock,
        &mut last_temp_c,
        &mut out,
    );
    assert!((last_temp_c - 35.0).abs() < 1e-4);
    for pkt in out {
        for msg in decode_message_packet(&pkt).unwrap() {
            if let ReplicationMessage::ScriptRPC(rpc) = msg {
                assert_ne!(
                    rpc.rpc_type, ERPC_SYNC_THERMOMETER,
                    "vitals sync must not emit unsolicited ERPC_SYNC_THERMOMETER popups"
                );
            }
        }
    }
}

#[test]
fn retail_virtual_hud_masks_stat_levels_and_digestion_tendencies() {
    use dayz_enforce::{
        player_sim::PlayerVitals,
        survival::{
            ActivityLevel, STAT_LEVEL_CRITICAL, STAT_LEVEL_GREAT, STAT_LEVEL_HIGH, STAT_LEVEL_LOW,
            STAT_LEVEL_MEDIUM, StomachDigestion,
        },
    };

    let mut vitals = PlayerVitals {
        health: 100.0,
        blood: 5000.0,
        energy: 4000.0,
        water: 4000.0,
        ..Default::default()
    };
    let great = super::stage5::encode_virtual_hud_masks_retail(&vitals, None, ActivityLevel::Idle);
    assert_eq!((great[0] >> 14) & 7, STAT_LEVEL_GREAT);
    assert_eq!((great[0] >> 20) & 7, STAT_LEVEL_GREAT);
    assert_eq!((great[1] >> 3) & 7, STAT_LEVEL_GREAT);
    assert_eq!((great[1] >> 9) & 7, STAT_LEVEL_GREAT);
    assert!(
        (4..=6).contains(&(great[1] & 7)),
        "Idle burn must emit downward energy tendency 4..=6"
    );
    assert!(
        (4..=6).contains(&((great[1] >> 6) & 7)),
        "Idle burn must emit downward water tendency 4..=6"
    );

    // Exact <= PlayerConstants boundary checks:
    // Health: <=15->4, <=30->3, <=50->2, <=80->1, >80->0
    // Blood:  <=3000->4, <=3500->3, <=4000->2, <=4500->1, >4500->0
    // Energy: <=0->4, <=300->3, <=800->2, <=3500->1, >3500->0
    // Water:  <=0->4, <=300->3, <=1000->2, <=3500->1, >3500->0
    let cases = [
        (15.0, 3000.0, 0.0, 0.0, STAT_LEVEL_CRITICAL),
        (30.0, 3500.0, 300.0, 300.0, STAT_LEVEL_LOW),
        (50.0, 4000.0, 800.0, 1000.0, STAT_LEVEL_MEDIUM),
        (80.0, 4500.0, 3500.0, 3500.0, STAT_LEVEL_HIGH),
        (80.1, 4500.1, 3500.1, 3500.1, STAT_LEVEL_GREAT),
    ];
    for (h, b, e, w, expected_lvl) in cases {
        vitals.health = h;
        vitals.blood = b;
        vitals.energy = e;
        vitals.water = w;
        let m = super::stage5::encode_virtual_hud_masks_retail(&vitals, None, ActivityLevel::Idle);
        assert_eq!((m[0] >> 14) & 7, expected_lvl, "health={h}");
        assert_eq!((m[0] >> 20) & 7, expected_lvl, "blood={b}");
        assert_eq!((m[1] >> 3) & 7, expected_lvl, "energy={e}");
        assert_eq!((m[1] >> 9) & 7, expected_lvl, "water={w}");
    }

    // Digestion emits upward tendency arrows (1..=3).
    let mut stomach = StomachDigestion::new();
    stomach.feed(150.0, 125.0, 125.0);
    vitals.energy = 600.0;
    vitals.water = 250.0;
    let digesting = super::stage5::encode_virtual_hud_masks_retail(
        &vitals,
        Some(&stomach),
        ActivityLevel::Idle,
    );
    let e_up = digesting[1] & 7;
    let w_up = (digesting[1] >> 6) & 7;
    assert!((1..=3).contains(&e_up), "digesting energy tendency={e_up}");
    assert!((1..=3).contains(&w_up), "digesting water tendency={w_up}");

    // Sprint and severe drain emit downward tendency arrows (4..=6).
    let sprint =
        super::stage5::encode_virtual_hud_masks_retail(&vitals, None, ActivityLevel::Sprint);
    assert!((4..=6).contains(&(sprint[1] & 7)));
    assert!((4..=6).contains(&((sprint[1] >> 6) & 7)));
    let severe = super::stage5::encode_virtual_hud_masks_with_rates(
        &vitals,
        None,
        ActivityLevel::Sprint,
        8.0,
        10.0,
    );
    assert_eq!(severe[1] & 7, 6);
    assert_eq!((severe[1] >> 6) & 7, 6);
}

#[test]
fn input_actions_decode_bit_002_turbo_and_loot_pool_has_no_firearms() {
    use dayz_world::{
        is_firearm_weapon_class,
        replication_wire::{
            InputU8Sample, NetworkInputChunk, NetworkInputData, UpdateNetworkInputActionsMsg,
        },
        wire_codec::{UA_MOVE_FORWARD, UA_TURBO},
    };

    let msg = UpdateNetworkInputActionsMsg {
        input_data: NetworkInputData {
            frame_or_timestamp: 7,
            chunks: vec![NetworkInputChunk {
                chunk_id: 1,
                bit_001: Some(vec![InputU8Sample::from_unit_f32(UA_MOVE_FORWARD as i32, 1.0)]),
                bit_002: Some(vec![InputU8Sample::from_unit_f32(UA_TURBO as i32, 1.0)]),
                ..Default::default()
            }],
        },
        latest_move: Vec::new(),
    };
    let frame = super::stage5::input_actions_to_frame(&msg);
    assert!(frame.forward > 0.9);
    assert!(frame.sprint, "UA_TURBO in bit_002 must activate sprint");

    for classname in super::stage5::VANILLA_MAPGROUP_LOOT {
        assert!(
            !is_firearm_weapon_class(classname),
            "VANILLA_MAPGROUP_LOOT must not contain firearm {classname}"
        );
    }
}

#[test]
fn static_wrp_door_action_and_live_infected_locomotion() {
    use dayz_config::{
        admin_lists::{AccessControlLists, BeServerConfig},
        beta_config::DedicatedServerConfig,
        cli_compat::DedicatedCliArgs,
        messages_xml::MessagesConfig,
    };
    use dayz_enforce::{
        storage_file::AsyncFilePlayersDb,
        survival::ActivityLevel,
        world_storage::AsyncWorldObjectStore,
    };
    use dayz_world::{
        CreatureKind, StaticBuildingDoorIndex, StaticBuildingInstance, StaticBuildingModel,
        entity::{EntityKind, NetworkObjectSpec},
        replication_wire::{
            INPUT_UDT_STANDARD_ACTION_START, NetworkInputChunk, NetworkInputData,
            ReplicationMessage, SJ_ACTION_ACK_ACCEPT, UpdateNetworkInputActionsMsg,
            decode_door_states_2bit, decode_message_packet,
        },
        wire_codec::{
            ParamsReader, ParamsWriter, decode_infected_update_state_with_transform,
        },
    };
    use std::collections::HashMap;

    let root = diagnostic_report_case();
    let persistence_dir = root.join("storage_1");
    let mpmissions = root.join("mpmissions");
    std::fs::create_dir_all(&persistence_dir).unwrap();
    std::fs::create_dir_all(mpmissions.join("dayzOffline.chernarusplus")).unwrap();

    let cfg = DedicatedServerConfig::from_raw_texts(
        "hostname=\"Static Door & Live Zmb Test\"; maxPlayers=8; verifySignatures=0; class Missions { class DayZ { template=\"dayzOffline.chernarusplus\"; }; };",
        DedicatedCliArgs {
            persistence_dir: Some(persistence_dir.clone()),
            ..Default::default()
        },
        &mpmissions,
        "<types/>",
        FALLBACK_CHERNARUS_SPAWN_XML,
    )
    .unwrap()
    .with_ops_configs(
        MessagesConfig::default(),
        None,
        BeServerConfig::default(),
        None,
        AccessControlLists::default(),
        None,
        None,
    )
    .unwrap();

    let players_db = AsyncFilePlayersDb::open(&persistence_dir).unwrap();
    let world_store = AsyncWorldObjectStore::open(&persistence_dir).unwrap();
    let mut coord = super::stage4::Stage4Coordinator::from_dedicated_config_live(
        &cfg,
        Some(&root),
        players_db,
        world_store,
        false,
    );

    let journal = Rc::new(RefCell::new(Vec::new()));
    let (server_addr, mut input, _sp, tx_log, mut peers) =
        spawn_paired_multi_peers(1, 38910, &mut coord, &journal);
    let mut dec = vec![0u8; 4096];

    let p0_pos = coord
        .enforce_mission
        .player_sim(&peers[0].uid)
        .unwrap()
        .position;

    // Seed a static WRP building within 10m with two doors (door 0 -> comp 56, door 1 -> comp 58).
    let static_oid = 0x8004_6000_6A81_AB3Fu64;
    let mut comp_to_door = HashMap::new();
    comp_to_door.insert(56, 0);
    comp_to_door.insert(58, 1);
    coord.static_building_doors = StaticBuildingDoorIndex::from_parts(
        vec![StaticBuildingModel {
            class_name: "land_house_2w03".to_owned(),
            door_count: 2,
            anim_count: 2,
            door_to_anim: vec![0, 1],
            component_to_door: comp_to_door,
        }],
        vec![StaticBuildingInstance {
            object_id: static_oid,
            position: [p0_pos.x + 3.0, p0_pos.y, p0_pos.z + 2.0],
            model_idx: 0,
        }],
    );

    let make_door_pkt = |action_id: i32, component_idx: i32, ack_id: i32, frame_ts: u32| {
        let mut pw = ParamsWriter::with_capacity(32);
        pw.write_int(INPUT_UDT_STANDARD_ACTION_START);
        pw.write_int(action_id);
        pw.write_network_id(static_oid);
        pw.write_int(0); // null targetParent
        pw.write_int(component_idx);
        pw.write_vec3([1.0, 2.0, 3.0]).unwrap();
        pw.write_int(ack_id);
        ReplicationMessage::UpdateNetworkInputActions(UpdateNetworkInputActionsMsg {
            input_data: NetworkInputData {
                frame_or_timestamp: frame_ts,
                chunks: vec![NetworkInputChunk {
                    chunk_id: 0,
                    bit_010: Some(vec![pw.into_bytes()]),
                    ..Default::default()
                }],
            },
            latest_move: Vec::new(),
        })
        .encode_framed()
        .unwrap()
    };

    // Open door 1 via ActionOpenDoors (263)
    let open_pkt = make_door_pkt(263, 58, 77, 10);
    let tx_before_door = tx_log.borrow().len();
    coord.handle_game_message(
        &mut input,
        peers[0].session,
        peers[0].source,
        &open_pkt,
        &journal,
    );
    assert_eq!(coord.door_events_broadcast, 1);

    let mut saw_ack = false;
    let mut saw_open_update_bldg = false;
    for (dest, wire) in &tx_log.borrow()[tx_before_door..] {
        if *dest != peers[0].source {
            continue;
        }
        let mut used = dec.len() as u64;
        if peers[0]
            .client
            .receive_local(server_addr, wire, &mut dec, &mut used)
            .is_ok()
            && let Ok(msgs) = decode_message_packet(&dec[24..used as usize])
        {
            for msg in msgs {
                match msg {
                    ReplicationMessage::SyncJuncture(sj)
                        if sj.juncture_id == SJ_ACTION_ACK_ACCEPT =>
                    {
                        let mut pr = ParamsReader::new(&sj.params);
                        assert_eq!(pr.read_int().unwrap(), 77);
                        saw_ack = true;
                    }
                    ReplicationMessage::UpdateBuilding(ub)
                        if ub.vehicle.object_id == static_oid =>
                    {
                        assert_eq!(
                            ub.vehicle.animations.as_deref(),
                            Some(&[0.0, 1.0][..]),
                            "door 1 anim phase must open to 1.0"
                        );
                        let locks = decode_door_states_2bit(
                            ub.door_states.as_deref().expect("2-bit doorStates"),
                            2,
                        )
                        .unwrap();
                        assert_eq!(locks, vec![false, false]);
                        saw_open_update_bldg = true;
                    }
                    _ => {}
                }
            }
        }
    }
    assert!(saw_ack, "expected SJ_ACTION_ACK_ACCEPT");
    assert!(
        saw_open_update_bldg,
        "expected UpdateBuilding(99) with static WRP door phase 1.0"
    );

    // Close door 1 via ActionCloseDoors (264)
    let close_pkt = make_door_pkt(264, 58, 78, 11);
    let tx_before_close = tx_log.borrow().len();
    coord.handle_game_message(
        &mut input,
        peers[0].session,
        peers[0].source,
        &close_pkt,
        &journal,
    );
    assert_eq!(coord.door_events_broadcast, 2);
    let mut saw_close_update_bldg = false;
    for (dest, wire) in &tx_log.borrow()[tx_before_close..] {
        if *dest != peers[0].source {
            continue;
        }
        let mut used = dec.len() as u64;
        if peers[0]
            .client
            .receive_local(server_addr, wire, &mut dec, &mut used)
            .is_ok()
            && let Ok(msgs) = decode_message_packet(&dec[24..used as usize])
        {
            for msg in msgs {
                if let ReplicationMessage::UpdateBuilding(ub) = msg
                    && ub.vehicle.object_id == static_oid
                {
                    assert_eq!(
                        ub.vehicle.animations.as_deref(),
                        Some(&[0.0, 0.0][..]),
                        "door 1 anim phase must return to 0.0 on close"
                    );
                    saw_close_update_bldg = true;
                }
            }
        }
    }
    assert!(
        saw_close_update_bldg,
        "expected UpdateBuilding(99) with static WRP door phase 0.0 on close"
    );

    // Message 100 addresses logical doors directly. It must never use
    // ViewGeometry component 56 as a fallback for an invalid door index.
    for (door, expected) in [(0, true), (56, true), (-1, true), (0, false)] {
        let pkt = ReplicationMessage::InteractBuilding(
            dayz_world::replication_wire::InteractBuildingMsg { building: static_oid, door },
        ).encode_framed().unwrap();
        coord.handle_game_message(&mut input, peers[0].session, peers[0].source, &pkt, &journal);
        assert_eq!(coord.static_door_states[&static_oid], [expected, false]);
    }
    assert_eq!(coord.door_events_broadcast, 4);

    // Spawn a nearby infected, let bubble replicate it, clear spawn protection, and verify animated chase!
    let zmb_id = coord
        .creature_ai
        .spawn_agent(
            CreatureKind::Infected,
            "ZmbM_CitizenASkinny_Blue",
            [p0_pos.x + 6.0, p0_pos.y, p0_pos.z],
            12.0,
            coord.terrain.as_ref(),
        )
        .unwrap();
    let zmb_net = coord
        .world_runtime
        .spawn_world_object(
            NetworkObjectSpec {
                kind: EntityKind::DayZCreature,
                shape: "ZmbM_CitizenASkinny_Blue".to_owned(),
                position: [p0_pos.x + 6.0, p0_pos.y, p0_pos.z],
                ..Default::default()
            },
            coord.elapsed_ms(),
        )
        .unwrap();
    let zmb_oid = coord.world_runtime.registry().get(zmb_net).unwrap().object_id;
    coord.creature_ai.bind_net_id(zmb_id, zmb_net);
    coord.creature_by_net_id.insert(zmb_net, zmb_id);
    coord.creature_by_object_id.insert(zmb_oid, zmb_id);
    coord.creature_bindings.insert(zmb_id, (zmb_net, zmb_oid));

    coord.force_replication_refresh = true;
    let ai_now_ms = coord.elapsed_ms();
    for sess in coord.sessions.values_mut() {
        sess.spawn_protected_until_ms = 0;
        sess.activity = ActivityLevel::Sprint;
        sess.last_input_ms = ai_now_ms;
    }
    coord.tick_world(&mut input, 100, &journal); // replicate creature into client bubble

    let tx_before_zmb_anim = tx_log.borrow().len();
    coord.started_at -= std::time::Duration::from_millis(200);
    coord.last_ai_tick_ms = 0;
    coord.tick_world(&mut input, 100, &journal); // advance AI -> Chase -> emit UpdateDayZCreatureAIIncremental(58)

    let mut saw_zmb_locomotion = false;
    for (dest, wire) in &tx_log.borrow()[tx_before_zmb_anim..] {
        if *dest != peers[0].source {
            continue;
        }
        let mut used = dec.len() as u64;
        if peers[0]
            .client
            .receive_local(server_addr, wire, &mut dec, &mut used)
            .is_ok()
            && let Ok(msgs) = decode_message_packet(&dec[24..used as usize])
        {
            for msg in msgs {
                if let ReplicationMessage::UpdateDayZCreatureAIIncremental(inc) = msg
                    && inc.object_id == zmb_oid
                    && let Some(ref st) = inc.update_state
                {
                    assert!(inc.update_state_ai.is_none());
                    let chunk_len = u16::from_le_bytes([st[0], st[1]]);
                    assert!(
                        (25..=32).contains(&chunk_len),
                        "updateState with transform must have 2B chunk length prefix in 25..=32 (got {chunk_len})"
                    );
                    let (decoded, pos_opt, yaw_opt) =
                        decode_infected_update_state_with_transform(st).unwrap();
                    if decoded.movement_speed >= 1.0
                        && let Some(pos) = pos_opt
                        && let Some(yaw) = yaw_opt
                    {
                        assert!(pos.iter().all(|c| c.is_finite()));
                        assert!(yaw.is_finite());
                        saw_zmb_locomotion = true;
                    }
                }
            }
        }
    }
    assert!(
        saw_zmb_locomotion,
        "expected UpdateDayZCreatureAIIncremental(58) with MovementSpeed >= 1.0 for active live infected"
    );
}

#[test]
fn sj_stamina_uses_params_writer_messagepack_encoding() {
    use dayz_enforce::player_sim::PlayerVitals;
    use dayz_enforce::survival::{ActivityLevel, MAX_STAMINA};
    use dayz_world::replication_wire::{ReplicationMessage, SJ_STAMINA, decode_message_packet};
    use dayz_world::wire_codec::ParamsReader;

    let mut out = Vec::new();
    let mut last_stamina = -1.0;
    let mut last_masks = [-1, -1];
    super::stage5::build_hud_and_stamina_sync_packets(
        100,
        &PlayerVitals::default(),
        42.5,
        ActivityLevel::Sprint,
        &mut last_stamina,
        &mut last_masks,
        &mut out,
    );
    let sj = out
        .iter()
        .find_map(|pkt| {
            decode_message_packet(pkt)
                .ok()?
                .into_iter()
                .find_map(|m| match m {
                    ReplicationMessage::SyncJuncture(sj) if sj.juncture_id == SJ_STAMINA => {
                        Some(sj)
                    }
                    _ => None,
                })
        })
        .expect("SJ_STAMINA packet");
    let mut pr = ParamsReader::new(&sj.params);
    assert!((pr.read_float().unwrap() - 42.5).abs() < 1e-4);
    assert!((pr.read_float().unwrap() - MAX_STAMINA).abs() < 1e-4);
    assert!(!pr.read_bool().unwrap());
    assert!(pr.is_empty());
}

#[test]
fn stage4_update_network_input_actions_with_bit_4000_triggers_static_door_and_inventory_sync() {
    use dayz_config::{
        admin_lists::{AccessControlLists, BeServerConfig},
        beta_config::DedicatedServerConfig,
        cli_compat::DedicatedCliArgs,
        messages_xml::MessagesConfig,
    };
    use dayz_enforce::{storage_file::AsyncFilePlayersDb, world_storage::AsyncWorldObjectStore};
    use dayz_world::{
        StaticBuildingDoorIndex, StaticBuildingInstance, StaticBuildingModel,
        decode_door_states_2bit,
        replication_wire::{
            INPUT_UDT_INVENTORY, INPUT_UDT_STANDARD_ACTION_START, InputBit4000,
            InputBit4000Payload, NetworkInputChunk, NetworkInputData, ReplicationMessage,
            SJ_ACTION_ACK_ACCEPT, SJ_INVENTORY, UpdateNetworkInputActionsMsg,
            decode_message_packet,
        },
        wire_codec::{ParamsReader, ParamsWriter},
    };
    use std::collections::HashMap;

    let root = diagnostic_report_case();
    let persistence_dir = root.join("storage_1");
    let mpmissions = root.join("mpmissions");
    std::fs::create_dir_all(&persistence_dir).unwrap();
    std::fs::create_dir_all(mpmissions.join("dayzOffline.chernarusplus")).unwrap();

    let cfg = DedicatedServerConfig::from_raw_texts(
        "hostname=\"Bit4000 & SJ_INVENTORY Test\"; maxPlayers=8; verifySignatures=0; class Missions { class DayZ { template=\"dayzOffline.chernarusplus\"; }; };",
        DedicatedCliArgs {
            persistence_dir: Some(persistence_dir.clone()),
            ..Default::default()
        },
        &mpmissions,
        "<types/>",
        FALLBACK_CHERNARUS_SPAWN_XML,
    )
    .unwrap()
    .with_ops_configs(
        MessagesConfig::default(),
        None,
        BeServerConfig::default(),
        None,
        AccessControlLists::default(),
        None,
        None,
    )
    .unwrap();

    let players_db = AsyncFilePlayersDb::open(&persistence_dir).unwrap();
    let world_store = AsyncWorldObjectStore::open(&persistence_dir).unwrap();
    let mut coord = super::stage4::Stage4Coordinator::from_dedicated_config_live(
        &cfg,
        Some(&root),
        players_db,
        world_store,
        false,
    );

    let journal = Rc::new(RefCell::new(Vec::new()));
    let (server_addr, mut input, _sp, tx_log, mut peers) =
        spawn_paired_multi_peers(1, 37200, &mut coord, &journal);
    let mut dec = vec![0u8; 4096];

    let p0_pos = coord
        .enforce_mission
        .player_sim(&peers[0].uid)
        .unwrap()
        .position;

    let static_oid = 0x8004_6000_6A81_BEEFu64;
    let mut comp_to_door = HashMap::new();
    comp_to_door.insert(56, 0);
    comp_to_door.insert(58, 1);
    coord.static_building_doors = StaticBuildingDoorIndex::from_parts(
        vec![StaticBuildingModel {
            class_name: "land_house_2w03".to_owned(),
            door_count: 2,
            anim_count: 2,
            door_to_anim: vec![0, 1],
            component_to_door: comp_to_door,
        }],
        vec![StaticBuildingInstance {
            object_id: static_oid,
            position: [p0_pos.x + 3.0, p0_pos.y, p0_pos.z + 2.0],
            model_idx: 0,
        }],
    );

    // Build ActionOpenDoors(263) UDT paired with populated bit_4000 (flags=0x05, obj_mask=0x15, 3*u64).
    let mut pw = ParamsWriter::with_capacity(32);
    pw.write_int(INPUT_UDT_STANDARD_ACTION_START);
    pw.write_int(263);
    pw.write_network_id(static_oid);
    pw.write_int(0);
    pw.write_int(58);
    pw.write_vec3([1.0, 2.0, 3.0]).unwrap();
    pw.write_int(88);

    let pkt_door = ReplicationMessage::UpdateNetworkInputActions(UpdateNetworkInputActionsMsg {
        input_data: NetworkInputData {
            frame_or_timestamp: 25,
            chunks: vec![NetworkInputChunk {
                chunk_id: 0,
                bit_010: Some(vec![pw.into_bytes()]),
                bit_4000: Some(InputBit4000 {
                    flags: 0x05,
                    payload: Some(InputBit4000Payload {
                        scalar: 0.5,
                        vec0: [0.0; 3],
                        vec1: [1.0, 0.0, 0.0],
                        vec2: [0.0, 1.0, 0.0],
                        vec3: [p0_pos.x, p0_pos.y, p0_pos.z],
                        obj_mask: 0x15,
                        obj0: Some(static_oid),
                        obj1: Some(1234),
                        obj2: Some(5678),
                    }),
                }),
                ..Default::default()
            }],
        },
        latest_move: Vec::new(),
    })
    .encode_framed()
    .unwrap();

    let tx_before_door = tx_log.borrow().len();
    coord.handle_game_message(
        &mut input,
        peers[0].session,
        peers[0].source,
        &pkt_door,
        &journal,
    );
    assert_eq!(coord.inputs_received, 1);
    assert_eq!(coord.door_events_broadcast, 1);
    assert!(!journal.borrow().iter().any(|ev| {
        ev.stage == "stage4_game_message_malformed" || ev.stage == "game_message_ignored"
    }));

    let mut saw_ack = false;
    let mut saw_update_bldg = false;
    for (dest, wire) in &tx_log.borrow()[tx_before_door..] {
        if *dest != peers[0].source {
            continue;
        }
        let mut used = dec.len() as u64;
        if peers[0]
            .client
            .receive_local(server_addr, wire, &mut dec, &mut used)
            .is_ok()
            && let Ok(msgs) = decode_message_packet(&dec[24..used as usize])
        {
            for msg in msgs {
                match msg {
                    ReplicationMessage::SyncJuncture(sj)
                        if sj.juncture_id == SJ_ACTION_ACK_ACCEPT =>
                    {
                        let mut pr = ParamsReader::new(&sj.params);
                        assert_eq!(pr.read_int().unwrap(), 88);
                        saw_ack = true;
                    }
                    ReplicationMessage::UpdateBuilding(ub)
                        if ub.vehicle.object_id == static_oid =>
                    {
                        assert_eq!(
                            ub.vehicle.animations.as_deref(),
                            Some(&[0.0, 1.0][..])
                        );
                        let locks = decode_door_states_2bit(
                            ub.door_states.as_deref().expect("doorStates"),
                            2,
                        )
                        .unwrap();
                        assert_eq!(locks, vec![false, false]);
                        saw_update_bldg = true;
                    }
                    _ => {}
                }
            }
        }
    }
    assert!(saw_ack, "expected SJ_ACTION_ACK_ACCEPT after bit_4000 chunk");
    assert!(saw_update_bldg, "expected UpdateBuilding(99) after bit_4000 chunk");

    // Verify valid retail INPUT_UDT_INVENTORY(8) SYNC_MOVE(1) echoes SJ_INVENTORY(5) with the leading UDT tag preserved intact.
    let inv_item_net = coord
        .world_runtime
        .spawn_world_object(
            dayz_world::entity::NetworkObjectSpec {
                kind: dayz_world::entity::EntityKind::Item,
                shape: "Rag".to_owned(),
                position: [p0_pos.x, p0_pos.y, p0_pos.z],
                ..Default::default()
            },
            coord.elapsed_ms(),
        )
        .unwrap();
    let inv_item_oid = coord.world_runtime.registry().get(inv_item_net).unwrap().object_id;
    let p0_oid = coord.sessions[&peers[0].session].world_object_id.unwrap();
    let mut inv_pw = ParamsWriter::with_capacity(64);
    inv_pw.write_int(INPUT_UDT_INVENTORY);
    inv_pw.write_int(1); // InventoryCommandType::SYNC_MOVE
    // src = Ground(1)
    inv_pw.write_int(1);
    inv_pw.write_network_id(inv_item_oid);
    inv_pw.write_vec3([p0_pos.x, p0_pos.y, p0_pos.z]).unwrap();
    inv_pw.write_float(0.0).unwrap();
    inv_pw.write_float(0.0).unwrap();
    inv_pw.write_float(0.0).unwrap();
    inv_pw.write_float(1.0).unwrap();
    // dst = Hands(4)
    inv_pw.write_int(4);
    inv_pw.write_network_id(p0_oid);
    inv_pw.write_network_id(inv_item_oid);
    let inv_bytes = inv_pw.into_bytes();

    let pkt_inv = ReplicationMessage::UpdateNetworkInputActions(UpdateNetworkInputActionsMsg {
        input_data: NetworkInputData {
            frame_or_timestamp: 26,
            chunks: vec![NetworkInputChunk {
                chunk_id: 0,
                bit_010: Some(vec![inv_bytes.clone()]),
                bit_4000: Some(InputBit4000 {
                    flags: 0x04,
                    payload: None,
                }),
                ..Default::default()
            }],
        },
        latest_move: Vec::new(),
    })
    .encode_framed()
    .unwrap();

    let tx_before_inv = tx_log.borrow().len();
    coord.handle_game_message(
        &mut input,
        peers[0].session,
        peers[0].source,
        &pkt_inv,
        &journal,
    );
    assert_eq!(coord.inputs_received, 2);

    let mut saw_sj_inventory = false;
    for (dest, wire) in &tx_log.borrow()[tx_before_inv..] {
        if *dest != peers[0].source {
            continue;
        }
        let mut used = dec.len() as u64;
        if peers[0]
            .client
            .receive_local(server_addr, wire, &mut dec, &mut used)
            .is_ok()
            && let Ok(msgs) = decode_message_packet(&dec[24..used as usize])
        {
            for msg in msgs {
                if let ReplicationMessage::SyncJuncture(sj) = msg
                    && sj.juncture_id == SJ_INVENTORY
                {
                    assert_eq!(
                        sj.params, inv_bytes,
                        "SJ_INVENTORY must preserve leading INPUT_UDT_INVENTORY(8) byte"
                    );
                    let mut pr = ParamsReader::new(&sj.params);
                    assert_eq!(pr.read_int().unwrap(), INPUT_UDT_INVENTORY);
                    assert_eq!(pr.read_int().unwrap(), 1);
                    saw_sj_inventory = true;
                }
            }
        }
    }
    assert!(saw_sj_inventory, "expected SJ_INVENTORY(5) echo with intact tag");
}

#[test]
fn stage4_retransmitted_chunks_deduplicate_bit_020_never_echoes_and_split_udp_delivers() {
    use dayz_config::{
        admin_lists::{AccessControlLists, BeServerConfig},
        beta_config::DedicatedServerConfig,
        cli_compat::DedicatedCliArgs,
        messages_xml::MessagesConfig,
    };
    use dayz_enforce::{storage_file::AsyncFilePlayersDb, world_storage::AsyncWorldObjectStore};
    use dayz_session::handshake::{
        WindowsHandshakeCrypto,
        manager_windows::{
            FLAG_APP_PAYLOAD, FLAG_CLOSING, FLAG_PART, FLAG_RELIABLE, ManagerConsumers,
            OutputDispositionRef,
        },
    };
    use dayz_session::handshake::miss_admission::{
        MissAdmissionPolicy, MissDecision, MissPolicyError, MissReservation, RetainedAdmission,
    };
    use dayz_transport::processed_hash::processed_output_hash;
    use dayz_world::{
        StaticBuildingDoorIndex, StaticBuildingInstance, StaticBuildingModel,
        replication_wire::{
            INPUT_UDT_INVENTORY, INPUT_UDT_STANDARD_ACTION_START, InputU8Sample, NetworkInputChunk,
            NetworkInputData, ReplicationMessage, SJ_ACTION_ACK_ACCEPT, SJ_STAMINA,
            UpdateNetworkInputActionsMsg, decode_message_packet,
        },
        wire_codec::{ParamsWriter, UA_MOVE_FORWARD},
    };
    use std::collections::HashMap;

    let root = diagnostic_report_case();
    let persistence_dir = root.join("storage_1");
    let mpmissions = root.join("mpmissions");
    std::fs::create_dir_all(&persistence_dir).unwrap();
    std::fs::create_dir_all(mpmissions.join("dayzOffline.chernarusplus")).unwrap();

    let cfg = DedicatedServerConfig::from_raw_texts(
        "hostname=\"Dedup & Bit020 & Split Test\"; maxPlayers=8; verifySignatures=0; class Missions { class DayZ { template=\"dayzOffline.chernarusplus\"; }; };",
        DedicatedCliArgs {
            persistence_dir: Some(persistence_dir.clone()),
            ..Default::default()
        },
        &mpmissions,
        "<types/>",
        FALLBACK_CHERNARUS_SPAWN_XML,
    )
    .unwrap()
    .with_ops_configs(
        MessagesConfig::default(),
        None,
        BeServerConfig::default(),
        None,
        AccessControlLists::default(),
        None,
        None,
    )
    .unwrap();

    let players_db = AsyncFilePlayersDb::open(&persistence_dir).unwrap();
    let world_store = AsyncWorldObjectStore::open(&persistence_dir).unwrap();
    let mut coord = super::stage4::Stage4Coordinator::from_dedicated_config_live(
        &cfg,
        Some(&root),
        players_db,
        world_store,
        false,
    );

    let journal = Rc::new(RefCell::new(Vec::new()));
    let h = spawn_paired_multi_peers_with_options_full(1, 37350, &mut coord, &journal, false);
    let server_addr = h.server_addr;
    let mut input = h.input;
    let mut sp = h.server_peers;
    let rsa_provider = h.rsa_provider;
    let rsa = h.rsa;
    let tx_log = h.tx_log;
    let mut peers = h.paired;
    let mut dec = vec![0u8; 4096];

    let p0_pos = coord
        .enforce_mission
        .player_sim(&peers[0].uid)
        .unwrap()
        .position;

    let static_oid = 0x8004_6000_6A81_CAFEu64;
    let mut comp_to_door = HashMap::new();
    comp_to_door.insert(56, 0);
    comp_to_door.insert(58, 1);
    coord.static_building_doors = StaticBuildingDoorIndex::from_parts(
        vec![StaticBuildingModel {
            class_name: "land_house_2w03".to_owned(),
            door_count: 2,
            anim_count: 2,
            door_to_anim: vec![0, 1],
            component_to_door: comp_to_door,
        }],
        vec![StaticBuildingInstance {
            object_id: static_oid,
            position: [p0_pos.x + 3.0, p0_pos.y, p0_pos.z + 2.0],
            model_idx: 0,
        }],
    );

    // 1. bit_020 SyncJuncture echoes (SJ_STAMINA + SJ_INVENTORY) must NEVER dispatch UDTs or echo SyncJuncture back.
    let mut inv_pw = ParamsWriter::with_capacity(24);
    inv_pw.write_int(INPUT_UDT_INVENTORY);
    inv_pw.write_int(4);
    inv_pw.write_network_id(0xDEAD_BEEF);
    let inv_bytes = inv_pw.into_bytes();

    let bit020_pkt = ReplicationMessage::UpdateNetworkInputActions(UpdateNetworkInputActionsMsg {
        input_data: NetworkInputData {
            frame_or_timestamp: 50,
            chunks: vec![NetworkInputChunk {
                chunk_id: 0,
                bit_020: Some(vec![
                    (SJ_STAMINA as i32, vec![0xCA, 0x00, 0x00, 0xC8, 0x42]),
                    (5, inv_bytes),
                ]),
                ..Default::default()
            }],
        },
        latest_move: Vec::new(),
    })
    .encode_framed()
    .unwrap();
    let tx_before_bit020 = tx_log.borrow().len();
    coord.handle_game_message(
        &mut input,
        peers[0].session,
        peers[0].source,
        &bit020_pkt,
        &journal,
    );
    assert_eq!(coord.inventory_ops_applied, 0);
    assert_eq!(coord.udt_log_count, 0);
    for (dest, wire) in &tx_log.borrow()[tx_before_bit020..] {
        if *dest != peers[0].source {
            continue;
        }
        let mut used = dec.len() as u64;
        if peers[0]
            .client
            .receive_local(server_addr, wire, &mut dec, &mut used)
            .is_ok()
            && let Ok(msgs) = decode_message_packet(&dec[24..used as usize])
        {
            assert!(
                !msgs
                    .iter()
                    .any(|m| matches!(m, ReplicationMessage::SyncJuncture(_))),
                "bit_020 echo must not emit SyncJuncture replies"
            );
        }
    }

    // 2. Retransmitted door action across 3 consecutive UpdateNetworkInputActions(9) packets deduplicates to 1 toggle.
    let mut pw = ParamsWriter::with_capacity(32);
    pw.write_int(INPUT_UDT_STANDARD_ACTION_START);
    pw.write_int(263);
    pw.write_network_id(static_oid);
    pw.write_int(0);
    pw.write_int(58);
    pw.write_vec3([1.0, 2.0, 3.0]).unwrap();
    pw.write_int(99);
    let door_udt = pw.into_bytes();

    let tx_before_dedup = tx_log.borrow().len();
    for age in 0..3u32 {
        let retrans_pkt =
            ReplicationMessage::UpdateNetworkInputActions(UpdateNetworkInputActionsMsg {
                input_data: NetworkInputData {
                    frame_or_timestamp: 100 + age,
                    chunks: vec![NetworkInputChunk {
                        chunk_id: age,
                        bit_010: Some(vec![door_udt.clone()]),
                        ..Default::default()
                    }],
                },
                latest_move: Vec::new(),
            })
            .encode_framed()
            .unwrap();
        coord.handle_game_message(
            &mut input,
            peers[0].session,
            peers[0].source,
            &retrans_pkt,
            &journal,
        );
    }
    assert_eq!(coord.door_events_broadcast, 1);

    let mut ack_count = 0usize;
    let mut update_bldg_count = 0usize;
    for (dest, wire) in &tx_log.borrow()[tx_before_dedup..] {
        if *dest != peers[0].source {
            continue;
        }
        let mut used = dec.len() as u64;
        if peers[0]
            .client
            .receive_local(server_addr, wire, &mut dec, &mut used)
            .is_ok()
            && let Ok(msgs) = decode_message_packet(&dec[24..used as usize])
        {
            for msg in msgs {
                match msg {
                    ReplicationMessage::SyncJuncture(sj)
                        if sj.juncture_id == SJ_ACTION_ACK_ACCEPT =>
                    {
                        ack_count += 1;
                    }
                    ReplicationMessage::UpdateBuilding(ub)
                        if ub.vehicle.object_id == static_oid =>
                    {
                        update_bldg_count += 1;
                    }
                    _ => {}
                }
            }
        }
    }
    assert_eq!(ack_count, 1);
    assert_eq!(update_bldg_count, 1);

    // 3. End-to-end >1348B UpdateNetworkInputActions(9) sent over 2 UDP FLAG_PART / FLAG_CLOSING fragments
    //    reassembles in dayz-session and toggles the door a second time cleanly.
    let mut pw2 = ParamsWriter::with_capacity(32);
    pw2.write_int(INPUT_UDT_STANDARD_ACTION_START);
    pw2.write_int(264); // ActionCloseDoors
    pw2.write_network_id(static_oid);
    pw2.write_int(0);
    pw2.write_int(58);
    pw2.write_vec3([1.0, 2.0, 3.0]).unwrap();
    pw2.write_int(101);
    let close_udt = pw2.into_bytes();

    let mut chunks = Vec::with_capacity(55);
    for age in (1..55u32).rev() {
        chunks.push(NetworkInputChunk {
            chunk_id: age,
            bit_001: Some(vec![InputU8Sample::from_unit_f32(
                UA_MOVE_FORWARD as i32,
                0.5,
            )]),
            bit_020: Some(vec![(5, [0x08, 0x02, 0x01, 0xCA, 0x01].repeat(4))]),
            ..Default::default()
        });
    }
    chunks.push(NetworkInputChunk {
        chunk_id: 0,
        bit_010: Some(vec![close_udt]),
        ..Default::default()
    });
    let large_input_payload =
        ReplicationMessage::UpdateNetworkInputActions(UpdateNetworkInputActionsMsg {
            input_data: NetworkInputData {
                frame_or_timestamp: 200,
                chunks,
            },
            latest_move: Vec::new(),
        })
        .encode_framed()
        .unwrap();
    assert!(
        large_input_payload.len() > 1348,
        "expected >1348B payload for split test, got {}",
        large_input_payload.len()
    );

    let (frag1, frag2) = large_input_payload.split_at(1348);
    struct NoPolicy;
    impl MissAdmissionPolicy for NoPolicy {
        fn reserve(
            &mut self,
            _: SocketAddr,
            _: &[u8],
        ) -> Result<MissDecision, MissPolicyError> {
            Ok(MissDecision::Disabled)
        }
        fn commit(&mut self, _: &MissReservation, _: RetainedAdmission) -> Result<(), MissPolicyError> {
            Ok(())
        }
        fn release(&mut self, _: &MissReservation) -> Result<(), MissPolicyError> {
            Ok(())
        }
    }
    let mut policy = NoPolicy;
    let mut crypto = WindowsHandshakeCrypto::new(&rsa, &rsa_provider, &mut sp);
    let client_cid = peers[0].client_sid;
    let seal_fragment = |client: &mut dayz_session::handshake::HandshakeOwner<
                             dayz_transport::peer_keys_windows::OwnedPeerKey,
                         >,
                         seq: u32,
                         flags: u16,
                         slice: &[u8]|
     -> Vec<u8> {
        for _attempt in 0..16 {
            let plen = 24 + slice.len();
            let mut pkt = vec![0u8; plen + 2 + 40];
            pkt[..2].copy_from_slice(&(plen as u16).to_le_bytes());
            pkt[2..4].copy_from_slice(&flags.to_le_bytes());
            pkt[8..12].copy_from_slice(&seq.to_le_bytes());
            pkt[12..16].copy_from_slice(&1u32.to_le_bytes());
            pkt[16..24].copy_from_slice(&1u64.to_le_bytes());
            pkt[24..plen].copy_from_slice(slice);
            let h = processed_output_hash(&pkt[..plen], 0);
            pkt[4..8].copy_from_slice(&h.to_le_bytes());
            pkt[plen..plen + 2].copy_from_slice(&[0x40 | (plen >> 8) as u8, plen as u8]);
            let mut used = (plen + 2) as u64;
            let cap = pkt.len() as u64;
            client
                .transform_local_output(client_cid, &mut pkt, &mut used, cap)
                .unwrap();
            pkt.truncate(used as usize);
            if pkt.len() >= plen {
                return pkt;
            }
        }
        panic!("failed to seal test split fragment");
    };

    let wire_f1 = seal_fragment(
        &mut peers[0].client,
        50,
        FLAG_RELIABLE | FLAG_PART | FLAG_APP_PAYLOAD,
        frag1,
    );
    let wire_f2 = seal_fragment(
        &mut peers[0].client,
        51,
        FLAG_RELIABLE | FLAG_PART | FLAG_CLOSING | FLAG_APP_PAYLOAD,
        frag2,
    );

    let (mut io_owned, mut mgr, pol, mut svc, _) = input.into_parts();
    let mut out = vec![0u8; 2048];
    let mut out_cnt = out.len() as u64;
    let d1 = mgr
        .process_with_policy_borrowed_at(
            peers[0].source,
            &mut policy,
            &mut crypto,
            &wire_f1,
            &mut out,
            &mut out_cnt,
            ManagerConsumers {
                reply: &mut io_owned,
                processed: &mut svc,
            },
            4_000_000,
        )
        .unwrap();
    assert!(!matches!(
        d1.disposition,
        OutputDispositionRef::GameMessage { .. }
    ));

    out_cnt = out.len() as u64;
    let d2 = mgr
        .process_with_policy_borrowed_at(
            peers[0].source,
            &mut policy,
            &mut crypto,
            &wire_f2,
            &mut out,
            &mut out_cnt,
            ManagerConsumers {
                reply: &mut io_owned,
                processed: &mut svc,
            },
            4_005_000,
        )
        .unwrap();
    let reassembled_payload = match d2.disposition {
        OutputDispositionRef::GameMessage { payload, .. } => payload.into_owned(),
        other => panic!("expected reassembled GameMessage, got {other:?}"),
    };
    let mut input = ServerInputRuntime::new(io_owned, mgr, pol, svc);
    coord.handle_game_message(
        &mut input,
        peers[0].session,
        peers[0].source,
        &reassembled_payload,
        &journal,
    );
    assert_eq!(coord.door_events_broadcast, 2);
}

#[test]
fn unclamped_input_actions_ack_via_network_movement_and_never_emit_backtracking_state() {
    use dayz_config::{
        admin_lists::{AccessControlLists, BeServerConfig},
        beta_config::DedicatedServerConfig,
        cli_compat::DedicatedCliArgs,
        messages_xml::MessagesConfig,
    };
    use dayz_enforce::{storage_file::AsyncFilePlayersDb, world_storage::AsyncWorldObjectStore};
    use dayz_world::replication_wire::{
        NetworkInputChunk, NetworkInputData, ReplicationMessage, UpdateNetworkInputActionsMsg,
        decode_message_packet,
    };

    let root = diagnostic_report_case();
    let persistence_dir = root.join("storage_1");
    let mpmissions = root.join("mpmissions");
    std::fs::create_dir_all(&persistence_dir).unwrap();
    std::fs::create_dir_all(mpmissions.join("dayzOffline.chernarusplus")).unwrap();

    let cfg = DedicatedServerConfig::from_raw_texts(
        "hostname=\"NetworkMovementAckTest\"; maxPlayers=4; verifySignatures=0; class Missions { class DayZ { template=\"dayzOffline.chernarusplus\"; }; };",
        DedicatedCliArgs {
            persistence_dir: Some(persistence_dir.clone()),
            ..Default::default()
        },
        &mpmissions,
        "<types/>",
        FALLBACK_CHERNARUS_SPAWN_XML,
    )
    .unwrap()
    .with_ops_configs(
        MessagesConfig::default(),
        None,
        BeServerConfig::default(),
        None,
        AccessControlLists::default(),
        None,
        None,
    )
    .unwrap();

    let players_db = AsyncFilePlayersDb::open(&persistence_dir).unwrap();
    let world_store = AsyncWorldObjectStore::open(&persistence_dir).unwrap();
    let mut coord = super::stage4::Stage4Coordinator::from_dedicated_config_live(
        &cfg,
        Some(&root),
        players_db,
        world_store,
        false,
    );
    let journal = Rc::new(RefCell::new(Vec::new()));
    let (server_addr, mut input, _sp, tx_log, mut peers) =
        spawn_paired_multi_peers(1, 37400, &mut coord, &journal);
    let mut dec = vec![0u8; 4096];

    let world_oid = coord.sessions[&peers[0].session]
        .world_object_id
        .expect("player world_object_id");

    // 1. Multi-chunk UpdateNetworkInputActions(9) at ts=500 triggers immediate NetworkMovement(31) APPROVAL at ts=501.
    let multi_chunk = ReplicationMessage::UpdateNetworkInputActions(UpdateNetworkInputActionsMsg {
        input_data: NetworkInputData {
            frame_or_timestamp: 500,
            chunks: vec![
                NetworkInputChunk {
                    chunk_id: 1,
                    ..Default::default()
                },
                NetworkInputChunk {
                    chunk_id: 0,
                    ..Default::default()
                },
            ],
        },
        latest_move: Vec::new(),
    })
    .encode_framed()
    .unwrap();

    let tx_before = tx_log.borrow().len();
    coord.handle_game_message(
        &mut input,
        peers[0].session,
        peers[0].source,
        &multi_chunk,
        &journal,
    );

    let mut approvals = Vec::new();
    for (dest, wire) in &tx_log.borrow()[tx_before..] {
        if *dest != peers[0].source {
            continue;
        }
        let mut used = dec.len() as u64;
        if peers[0]
            .client
            .receive_local(server_addr, wire, &mut dec, &mut used)
            .is_ok()
            && let Ok(msgs) = decode_message_packet(&dec[24..used as usize])
        {
            for msg in msgs {
                assert!(
                    !matches!(msg, ReplicationMessage::BacktrackingStateDayZPlayer(_)),
                    "unclamped input ACK must not emit BacktrackingStateDayZPlayer(54)"
                );
                if let ReplicationMessage::NetworkMovement(nm) = msg {
                    approvals.push(nm.decode_approval().expect("APPROVAL payload"));
                }
            }
        }
    }
    assert_eq!(approvals, vec![(0, 501, world_oid, 501)]);

    // 2. Immediate single-chunk packet (<50ms later) must not emit redundant NetworkMovement(31) ACK.
    let single_chunk =
        ReplicationMessage::UpdateNetworkInputActions(UpdateNetworkInputActionsMsg {
            input_data: NetworkInputData {
                frame_or_timestamp: 501,
                chunks: vec![NetworkInputChunk {
                    chunk_id: 0,
                    ..Default::default()
                }],
            },
            latest_move: Vec::new(),
        })
        .encode_framed()
        .unwrap();

    let tx_before_single = tx_log.borrow().len();
    coord.handle_game_message(
        &mut input,
        peers[0].session,
        peers[0].source,
        &single_chunk,
        &journal,
    );

    let mut single_acks = 0usize;
    for (dest, wire) in &tx_log.borrow()[tx_before_single..] {
        if *dest != peers[0].source {
            continue;
        }
        let mut used = dec.len() as u64;
        if peers[0]
            .client
            .receive_local(server_addr, wire, &mut dec, &mut used)
            .is_ok()
            && let Ok(msgs) = decode_message_packet(&dec[24..used as usize])
        {
            for msg in msgs {
                assert!(
                    !matches!(msg, ReplicationMessage::BacktrackingStateDayZPlayer(_)),
                    "single-chunk unclamped input must not emit BacktrackingStateDayZPlayer(54)"
                );
                if matches!(msg, ReplicationMessage::NetworkMovement(_)) {
                    single_acks += 1;
                }
            }
        }
    }
    assert_eq!(single_acks, 0);
}

#[test]
fn static_door_action_with_zero_target_oid_resolves_via_cursor_hit_pos_and_broadcasts_update_building()
{
    use dayz_config::{
        admin_lists::{AccessControlLists, BeServerConfig},
        beta_config::DedicatedServerConfig,
        cli_compat::DedicatedCliArgs,
        messages_xml::MessagesConfig,
    };
    use dayz_enforce::{storage_file::AsyncFilePlayersDb, world_storage::AsyncWorldObjectStore};
    use dayz_world::{
        StaticBuildingDoorIndex, StaticBuildingInstance, StaticBuildingModel,
        replication_wire::{
            INPUT_UDT_STANDARD_ACTION_START, NetworkInputChunk, NetworkInputData,
            ReplicationMessage, UpdateNetworkInputActionsMsg, decode_message_packet,
        },
        wire_codec::ParamsWriter,
    };

    let root = diagnostic_report_case();
    let persistence_dir = root.join("storage_1");
    let mpmissions = root.join("mpmissions");
    std::fs::create_dir_all(&persistence_dir).unwrap();
    std::fs::create_dir_all(mpmissions.join("dayzOffline.chernarusplus")).unwrap();

    let cfg = DedicatedServerConfig::from_raw_texts(
        "hostname=\"SpatialStaticDoorTest\"; maxPlayers=4; verifySignatures=0; class Missions { class DayZ { template=\"dayzOffline.chernarusplus\"; }; };",
        DedicatedCliArgs {
            persistence_dir: Some(persistence_dir.clone()),
            ..Default::default()
        },
        &mpmissions,
        "<types/>",
        FALLBACK_CHERNARUS_SPAWN_XML,
    )
    .unwrap()
    .with_ops_configs(
        MessagesConfig::default(),
        None,
        BeServerConfig::default(),
        None,
        AccessControlLists::default(),
        None,
        None,
    )
    .unwrap();

    let players_db = AsyncFilePlayersDb::open(&persistence_dir).unwrap();
    let world_store = AsyncWorldObjectStore::open(&persistence_dir).unwrap();
    let mut coord = super::stage4::Stage4Coordinator::from_dedicated_config_live(
        &cfg,
        Some(&root),
        players_db,
        world_store,
        false,
    );
    let journal = Rc::new(RefCell::new(Vec::new()));
    let (server_addr, mut input, _sp, tx_log, mut peers) =
        spawn_paired_multi_peers(1, 37500, &mut coord, &journal);
    let mut dec = vec![0u8; 4096];

    // Place the building >160m away from player's initial spawn_pos to verify drift resilience
    // when cursor_hit_pos lands directly on the building's door.
    let static_oid = 0x8004_F000_6701_AA82u64;
    let mut comp_to_door = std::collections::HashMap::new();
    comp_to_door.insert(3, 0);
    coord.static_building_doors = StaticBuildingDoorIndex::from_parts(
        vec![StaticBuildingModel {
            class_name: "land_house_1w09".to_owned(),
            door_count: 1,
            anim_count: 1,
            door_to_anim: vec![0],
            component_to_door: comp_to_door,
        }],
        vec![StaticBuildingInstance {
            object_id: static_oid,
            position: [12414.2, 10.9, 9492.3],
            model_idx: 0,
        }],
    );

    let mut pw = ParamsWriter::with_capacity(32);
    pw.write_int(INPUT_UDT_STANDARD_ACTION_START);
    pw.write_int(263); // ActionOpenDoors
    pw.write_network_id(0); // target_oid == 0 (observed on live 1.30.164423 client)
    pw.write_network_id(0); // target_parent_oid == 0
    pw.write_int(3); // component_idx == 3
    pw.write_vec3([12415.0, 11.5, 9493.0]).unwrap();
    pw.write_int(1); // ack_id
    let door_udt = pw.into_bytes();

    let pkt = ReplicationMessage::UpdateNetworkInputActions(UpdateNetworkInputActionsMsg {
        input_data: NetworkInputData {
            frame_or_timestamp: 200,
            chunks: vec![NetworkInputChunk {
                chunk_id: 0,
                bit_010: Some(vec![door_udt]),
                ..Default::default()
            }],
        },
        latest_move: Vec::new(),
    })
    .encode_framed()
    .unwrap();

    let tx_before = tx_log.borrow().len();
    coord.handle_game_message(
        &mut input,
        peers[0].session,
        peers[0].source,
        &pkt,
        &journal,
    );

    assert_eq!(
        coord.static_door_states.get(&static_oid),
        Some(&vec![true]),
        "static_door_states must record the resolved bit-63 WRP object_id as open"
    );
    assert_eq!(coord.door_events_broadcast, 1);

    let mut saw_update_building = false;
    for (dest, wire) in &tx_log.borrow()[tx_before..] {
        if *dest != peers[0].source {
            continue;
        }
        let mut used = dec.len() as u64;
        if peers[0]
            .client
            .receive_local(server_addr, wire, &mut dec, &mut used)
            .is_ok()
            && let Ok(msgs) = decode_message_packet(&dec[24..used as usize])
        {
            for msg in msgs {
                if let ReplicationMessage::UpdateBuilding(ub) = msg
                    && ub.vehicle.object_id == static_oid
                {
                    assert_eq!(ub.vehicle.animations.as_deref(), Some(&[1.0f32][..]));
                    saw_update_building = true;
                }
            }
        }
    }
    assert!(
        saw_update_building,
        "expected UpdateBuilding(99) carrying resolved bit-63 WRP object_id"
    );
}

#[test]
fn task7247_vec3_unit_roundtrip_and_door_well_actions() {
    use dayz_config::{
        admin_lists::{AccessControlLists, BeServerConfig},
        beta_config::DedicatedServerConfig,
        cli_compat::DedicatedCliArgs,
        messages_xml::MessagesConfig,
    };
    use dayz_enforce::{storage_file::AsyncFilePlayersDb, world_storage::AsyncWorldObjectStore};
    use dayz_world::{
        StaticBuildingDoorIndex, StaticBuildingInstance, StaticBuildingModel,
        replication_wire::{
            NetworkInputChunk, NetworkInputData, ReplicationMessage, SJ_ACTION_ACK_ACCEPT,
            UpdateNetworkInputActionsMsg, decode_message_packet,
        },
        wire_codec::{ParamsReader, ParamsWriter},
    };
    use std::collections::HashMap;

    // 1. Decode exact task-7247.log hex payloads for lines 45, 49, 51, 52, 53, 56.
    let line45 = [
        0x01u8, 0xd1, 0x07, 0x01, 0xd3, 0xd3, 0x9e, 0x81, 0x67, 0x00, 0xf0, 0x04, 0x80, 0x00, 0x23,
        0x83, 0xda, 0x07, 0xe4, 0xf3, 0x42, 0x46, 0xca, 0x3e, 0x10, 0x41, 0xe9, 0x87, 0x14, 0x46,
        0x02,
    ];
    let super::action_manager::DecodedUdt::StandardActionStart(d45) =
        super::action_manager::decode_udt(&line45)
    else {
        panic!("line 45 must decode as StandardActionStart");
    };
    assert_eq!(d45.action_id, 263);
    assert_eq!(d45.main_item_oid, None);
    assert_eq!(d45.target_oid, Some(0x8004_f000_6781_9ed3));
    assert_eq!(d45.target_parent_oid, Some(0));
    assert_eq!(d45.component_idx, Some(0x23));
    assert_eq!(d45.ack_id, Some(2));
    let hit45 = d45.cursor_hit_pos.expect("line 45 hit_pos");
    assert!((hit45[0] - f32::from_le_bytes([0xe4, 0xf3, 0x42, 0x46])).abs() < 1e-4);
    assert!((hit45[1] - f32::from_le_bytes([0xca, 0x3e, 0x10, 0x41])).abs() < 1e-4);
    assert!((hit45[2] - f32::from_le_bytes([0xe9, 0x87, 0x14, 0x46])).abs() < 1e-4);

    let line49 = [
        0x01u8, 0xd1, 0x07, 0x01, 0xd3, 0xdd, 0x5c, 0x80, 0x67, 0x00, 0xf0, 0x04, 0x80, 0x00, 0x00,
        0x83, 0xda, 0x07, 0x7d, 0x5f, 0x42, 0x46, 0x32, 0xe3, 0x1a, 0x41, 0x10, 0x77, 0x14, 0x46,
        0x04,
    ];
    let super::action_manager::DecodedUdt::StandardActionStart(d49) =
        super::action_manager::decode_udt(&line49)
    else {
        panic!("line 49 must decode as StandardActionStart");
    };
    assert_eq!(d49.action_id, 263);
    assert_eq!(d49.target_oid, Some(0x8004_f000_6780_5cdd));
    assert_eq!(d49.target_parent_oid, Some(0));
    assert_eq!(d49.component_idx, Some(0));
    assert_eq!(d49.ack_id, Some(4));

    let line53 = [
        0x01u8, 0xd1, 0x07, 0x01, 0xd3, 0x75, 0x44, 0x00, 0x67, 0x00, 0xf8, 0x04, 0x80, 0x00, 0x12,
        0x83, 0xda, 0x07, 0x42, 0xc6, 0x41, 0x46, 0x10, 0xb5, 0x23, 0x41, 0x47, 0x4f, 0x15, 0x46,
        0x07,
    ];
    let super::action_manager::DecodedUdt::StandardActionStart(d53) =
        super::action_manager::decode_udt(&line53)
    else {
        panic!("line 53 must decode as StandardActionStart");
    };
    assert_eq!(d53.action_id, 263);
    assert_eq!(d53.target_oid, Some(0x8004_f800_6700_4475));
    assert_eq!(d53.target_parent_oid, Some(0));
    assert_eq!(d53.component_idx, Some(0x12));
    assert_eq!(d53.ack_id, Some(7));

    let line51 = [
        0x01u8, 0xd1, 0xa8, 0x00, 0x00, 0xd3, 0xa7, 0x4f, 0x80, 0x67, 0x00, 0xf8, 0x04, 0x80, 0x00,
        0x01, 0x83, 0xda, 0x07, 0x47, 0x6b, 0x42, 0x46, 0xff, 0x95, 0xdf, 0x40, 0xca, 0x6b, 0x15,
        0x46, 0x05,
    ];
    let super::action_manager::DecodedUdt::StandardActionStart(d51) =
        super::action_manager::decode_udt(&line51)
    else {
        panic!("line 51 must decode as StandardActionStart");
    };
    assert_eq!(d51.action_id, 168);
    assert_eq!(d51.main_item_oid, Some(0));
    assert_eq!(d51.target_oid, Some(0x8004_f800_6780_4fa7));
    assert_eq!(d51.target_parent_oid, Some(0));
    assert_eq!(d51.component_idx, Some(1));
    assert_eq!(d51.ack_id, Some(5));

    let line52 = [
        0x01u8, 0xd1, 0xb2, 0x00, 0x00, 0xd3, 0xa7, 0x4f, 0x80, 0x67, 0x00, 0xf8, 0x04, 0x80, 0x00,
        0x01, 0x83, 0xda, 0x07, 0x4a, 0x6b, 0x42, 0x46, 0x57, 0x88, 0xdc, 0x40, 0xca, 0x6b, 0x15,
        0x46, 0x06,
    ];
    let super::action_manager::DecodedUdt::StandardActionStart(d52) =
        super::action_manager::decode_udt(&line52)
    else {
        panic!("line 52 must decode as StandardActionStart");
    };
    assert_eq!(d52.action_id, 178);
    assert_eq!(d52.main_item_oid, Some(0));
    assert_eq!(d52.target_oid, Some(0x8004_f800_6780_4fa7));
    assert_eq!(d52.target_parent_oid, Some(0));
    assert_eq!(d52.component_idx, Some(1));
    assert_eq!(d52.ack_id, Some(6));

    let line56 = [0x01u8, 0x73, 0xd1, 0x7c, 0x1f, 0x08];
    let super::action_manager::DecodedUdt::StandardActionStart(d56) =
        super::action_manager::decode_udt(&line56)
    else {
        panic!("line 56 must decode as StandardActionStart");
    };
    assert_eq!(d56.action_id, 115);
    assert_eq!(d56.main_item_oid, Some(0x1f7c));
    assert_eq!(d56.target_oid, None);
    assert_eq!(d56.ack_id, Some(8));

    // 2. Unit-vector (hdr & 0x40) round-trip for both bare 0xDA and 0x83 0xDA, plus zero-vector hdr=0x00.
    let unit = [0.6f32, -0.8f32, 0.0f32];
    let mut pw = ParamsWriter::with_capacity(16);
    pw.write_vec3(unit).unwrap();
    pw.write_int(91);
    let bare = pw.into_bytes();
    let mut pr_bare = ParamsReader::new(&bare);
    let u_bare = pr_bare.read_vec3().unwrap();
    assert!((u_bare[0] - unit[0]).abs() < 1e-4);
    assert!((u_bare[1] - unit[1]).abs() < 1e-4);
    assert!((u_bare[2] - unit[2]).abs() < 1e-4);
    assert_eq!(pr_bare.read_int().unwrap(), 91);

    let mut prefixed = Vec::with_capacity(bare.len() + 1);
    prefixed.push(0x83);
    prefixed.extend_from_slice(&bare);
    let mut pr_pref = ParamsReader::new(&prefixed);
    let u_pref = pr_pref.read_vec3().unwrap();
    assert!((u_pref[0] - unit[0]).abs() < 1e-4);
    assert!((u_pref[1] - unit[1]).abs() < 1e-4);
    assert!((u_pref[2] - unit[2]).abs() < 1e-4);
    assert_eq!(pr_pref.read_int().unwrap(), 91);

    let mut pr_zero = ParamsReader::new(&[0x83, 0xDA, 0x00, 0x09]);
    assert_eq!(pr_zero.read_vec3().unwrap(), [0.0, 0.0, 0.0]);
    assert_eq!(pr_zero.read_int().unwrap(), 9);

    // 2b. Verify all hdr & 0x40 unit-vector payload byte lengths (0, 2, and 4 payload bytes).
    let mut pw0 = ParamsWriter::with_capacity(8);
    pw0.write_vec3([0.0, -1.0, 0.0]).unwrap();
    let b0 = pw0.into_bytes();
    assert_eq!(b0.len(), 2, "1-axis unit vec3 must encode 0 payload bytes");
    let mut pr0 = ParamsReader::new(&b0);
    assert_eq!(pr0.read_vec3().unwrap(), [0.0, -1.0, 0.0]);

    assert_eq!(bare.len(), 5, "2-axis unit vec3 + int(91) -> 4 vec bytes (2 payload) + 1 compact int");

    let mut pw4 = ParamsWriter::with_capacity(16);
    let unit3 = [1.0f32 / 3.0, -2.0f32 / 3.0, 2.0f32 / 3.0];
    pw4.write_vec3(unit3).unwrap();
    let b4 = pw4.into_bytes();
    assert_eq!(b4.len(), 6, "3-axis unit vec3 must encode 4 payload bytes");
    let mut pr4 = ParamsReader::new(&b4);
    let u3 = pr4.read_vec3().unwrap();
    assert!((u3[0] - unit3[0]).abs() < 1e-4);
    assert!((u3[1] - unit3[1]).abs() < 1e-4);
    assert!((u3[2] - unit3[2]).abs() < 1e-4);

    // 3. Drive captured door open/close and well drink/wash through Stage4Coordinator.
    let root = diagnostic_report_case();
    let persistence_dir = root.join("storage_1");
    let mpmissions = root.join("mpmissions");
    std::fs::create_dir_all(&persistence_dir).unwrap();
    std::fs::create_dir_all(mpmissions.join("dayzOffline.chernarusplus")).unwrap();
    let cfg = DedicatedServerConfig::from_raw_texts(
        "hostname=\"Task7247Actions\"; maxPlayers=4; verifySignatures=0; class Missions { class DayZ { template=\"dayzOffline.chernarusplus\"; }; };",
        DedicatedCliArgs {
            persistence_dir: Some(persistence_dir.clone()),
            ..Default::default()
        },
        &mpmissions,
        "<types/>",
        FALLBACK_CHERNARUS_SPAWN_XML,
    )
    .unwrap()
    .with_ops_configs(
        MessagesConfig::default(),
        None,
        BeServerConfig::default(),
        None,
        AccessControlLists::default(),
        None,
        None,
    )
    .unwrap();
    let players_db = AsyncFilePlayersDb::open(&persistence_dir).unwrap();
    let world_store = AsyncWorldObjectStore::open(&persistence_dir).unwrap();
    let mut coord = super::stage4::Stage4Coordinator::from_dedicated_config_live(
        &cfg,
        Some(&root),
        players_db,
        world_store,
        false,
    );
    let journal = Rc::new(RefCell::new(Vec::new()));
    let (server_addr, mut input, _sp, tx_log, mut peers) =
        spawn_paired_multi_peers(1, 37600, &mut coord, &journal);
    let mut dec = vec![0u8; 4096];

    let mut comp_to_door = HashMap::new();
    comp_to_door.insert(0x23, 0);
    coord.static_building_doors = StaticBuildingDoorIndex::from_parts(
        vec![StaticBuildingModel {
            class_name: "land_house_2w03".to_owned(),
            door_count: 1,
            anim_count: 1,
            door_to_anim: vec![0],
            component_to_door: comp_to_door,
        }],
        vec![StaticBuildingInstance {
            object_id: 0x8004_f000_6781_9ed3,
            position: hit45,
            model_idx: 0,
        }],
    );

    if let Some(sim) = coord.enforce_mission.player_sim_mut(&peers[0].uid) {
        sim.vitals.water = 1000.0;
    }

    let send_udt = |coord: &mut super::stage4::Stage4Coordinator,
                    input: &mut ServerInputRuntime<_, _, _, _>,
                    ts: u32,
                    udt: Vec<u8>| {
        let pkt = ReplicationMessage::UpdateNetworkInputActions(UpdateNetworkInputActionsMsg {
            input_data: NetworkInputData {
                frame_or_timestamp: ts,
                chunks: vec![NetworkInputChunk {
                    chunk_id: 0,
                    bit_010: Some(vec![udt]),
                    ..Default::default()
                }],
            },
            latest_move: Vec::new(),
        })
        .encode_framed()
        .unwrap();
        coord.handle_game_message(input, peers[0].session, peers[0].source, &pkt, &journal);
    };

    let tx_start = tx_log.borrow().len();
    send_udt(&mut coord, &mut input, 10, line45.to_vec());
    assert_eq!(coord.door_events_broadcast, 1);

    let mut close_door = line45.to_vec();
    close_door[1] = 0xd1;
    close_door[2] = 0x08; // 264 = ActionCloseDoors
    close_door[3] = 0x01;
    *close_door.last_mut().unwrap() = 0x03; // ack_id = 3
    send_udt(&mut coord, &mut input, 20, close_door);
    assert_eq!(coord.door_events_broadcast, 2);

    // The captured well is at a different location from the door. Supply the
    // map placement normally loaded from the WRP and walk into reach.
    let [x, y, z] = d51.cursor_hit_pos.expect("line 51 well position");
    coord.static_building_colliders.features.insert(
        dayz_world::traversal::Feature::Pump,
        dayz_world::StaticBuildingCollider {
            building_oid: d51.target_oid.unwrap(),
            min: [x - 0.3, y - 1.0, z - 0.3],
            max: [x + 0.3, y + 0.5, z + 0.3],
        },
    );
    coord.apply_vpp_admin_action(
        &mut input,
        dayz_enforce::script_vm::VppAction::TeleportTo {
            target_uid: peers[0].uid.clone(),
            position: [x + 1.0, y - 0.8, z],
        },
        &journal,
    );

    // Well drink (line51, ack=5) + continuous tick + wash head (line52, ack=6)
    send_udt(&mut coord, &mut input, 30, line51.to_vec());
    coord.started_at -= std::time::Duration::from_millis(500);
    coord.tick_world(&mut input, 50, &journal);
    send_udt(&mut coord, &mut input, 40, line52.to_vec());

    let mut acks = Vec::new();
    let mut bldg_phases = Vec::new();
    for (dest, wire) in &tx_log.borrow()[tx_start..] {
        if *dest != peers[0].source {
            continue;
        }
        let mut used = dec.len() as u64;
        if peers[0]
            .client
            .receive_local(server_addr, wire, &mut dec, &mut used)
            .is_ok()
            && let Ok(msgs) = decode_message_packet(&dec[24..used as usize])
        {
            for msg in msgs {
                match msg {
                    ReplicationMessage::SyncJuncture(sj)
                        if sj.juncture_id == SJ_ACTION_ACK_ACCEPT =>
                    {
                        let mut pr = ParamsReader::new(&sj.params);
                        acks.push(pr.read_int().unwrap());
                    }
                    ReplicationMessage::UpdateBuilding(ub)
                        if ub.vehicle.object_id == 0x8004_f000_6781_9ed3 =>
                    {
                        bldg_phases.push(ub.vehicle.animations.unwrap());
                    }
                    _ => {}
                }
            }
        }
    }
    assert_eq!(acks, vec![2, 3, 5, 6]);
    assert_eq!(bldg_phases, vec![vec![1.0], vec![0.0]]);
    assert!(
        coord.session_stomach[&peers[0].session].stomach_water > 0.0
            || coord.enforce_mission.player_sim(&peers[0].uid).unwrap().vitals.water > 1000.0,
        "well drink must hydrate stomach/water"
    );
}

#[test]
fn infected_multi_tick_patrol_chase_attack_and_death_transform_sync() {
    use dayz_config::{
        admin_lists::{AccessControlLists, BeServerConfig},
        beta_config::DedicatedServerConfig,
        cli_compat::DedicatedCliArgs,
        messages_xml::MessagesConfig,
    };
    use dayz_enforce::{storage_file::AsyncFilePlayersDb, world_storage::AsyncWorldObjectStore};
    use dayz_world::{
        AiBrainState, CreatureKind,
        entity::{EntityKind, NetworkObjectSpec},
        replication_wire::{
            INPUT_UDT_MELEE_TARGET, NetworkInputChunk, NetworkInputData, ReplicationMessage,
            UpdateNetworkInputActionsMsg, decode_message_packet,
        },
        wire_codec::{
            INFECTED_CMD_DEATH, ParamsWriter, decode_infected_update_state_with_transform,
        },
    };

    let root = diagnostic_report_case();
    let persistence_dir = root.join("storage_1");
    let mpmissions = root.join("mpmissions");
    std::fs::create_dir_all(&persistence_dir).unwrap();
    std::fs::create_dir_all(mpmissions.join("dayzOffline.chernarusplus")).unwrap();
    let cfg = DedicatedServerConfig::from_raw_texts(
        "hostname=\"InfectedTransformSync\"; maxPlayers=4; verifySignatures=0; class Missions { class DayZ { template=\"dayzOffline.chernarusplus\"; }; };",
        DedicatedCliArgs {
            persistence_dir: Some(persistence_dir.clone()),
            ..Default::default()
        },
        &mpmissions,
        "<types/>",
        FALLBACK_CHERNARUS_SPAWN_XML,
    )
    .unwrap()
    .with_ops_configs(
        MessagesConfig::default(),
        None,
        BeServerConfig::default(),
        None,
        AccessControlLists::default(),
        None,
        None,
    )
    .unwrap();
    let players_db = AsyncFilePlayersDb::open(&persistence_dir).unwrap();
    let world_store = AsyncWorldObjectStore::open(&persistence_dir).unwrap();
    let mut coord = super::stage4::Stage4Coordinator::from_dedicated_config_live(
        &cfg,
        Some(&root),
        players_db,
        world_store,
        false,
    );
    let journal = Rc::new(RefCell::new(Vec::new()));
    let (server_addr, mut input, _sp, tx_log, mut peers) =
        spawn_paired_multi_peers(1, 37650, &mut coord, &journal);
    let mut dec = vec![0u8; 4096];

    let p0_pos = coord.enforce_mission.player_sim(&peers[0].uid).unwrap().position;
    let spawn_zmb = [p0_pos.x + 8.0, p0_pos.y, p0_pos.z];
    let zmb_id = coord
        .creature_ai
        .spawn_agent(
            CreatureKind::Infected,
            "ZmbM_CitizenASkinny_Blue",
            spawn_zmb,
            12.0,
            coord.terrain.as_ref(),
        )
        .unwrap();
    let zmb_net = coord
        .world_runtime
        .spawn_world_object(
            NetworkObjectSpec {
                kind: EntityKind::DayZCreature,
                shape: "ZmbM_CitizenASkinny_Blue".to_owned(),
                position: spawn_zmb,
                ..Default::default()
            },
            coord.elapsed_ms(),
        )
        .unwrap();
    let zmb_oid = coord.world_runtime.registry().get(zmb_net).unwrap().object_id;
    coord.creature_ai.bind_net_id(zmb_id, zmb_net);
    coord.creature_by_net_id.insert(zmb_net, zmb_id);
    coord.creature_by_object_id.insert(zmb_oid, zmb_id);
    coord.creature_bindings.insert(zmb_id, (zmb_net, zmb_oid));

    coord.force_replication_refresh = true;
    coord.tick_world(&mut input, 100, &journal);

    // Clear spawn protection and make player noisy/sprinting so infected aggros & chases.
    let now_ms = coord.elapsed_ms();
    for sess in coord.sessions.values_mut() {
        sess.spawn_protected_until_ms = 0;
        sess.activity = dayz_enforce::survival::ActivityLevel::Sprint;
        sess.last_input_ms = now_ms + 5_000;
    }

    let mut decoded_positions = Vec::new();
    let mut saw_attack_or_damage = false;
    let initial_health = coord.enforce_mission.player_sim(&peers[0].uid).unwrap().vitals.health;

    for _ in 0..25 {
        let tx_idx = tx_log.borrow().len();
        coord.started_at -= std::time::Duration::from_millis(200);
        coord.last_ai_tick_ms = 0;
        coord.tick_world(&mut input, 100, &journal);
        for (dest, wire) in &tx_log.borrow()[tx_idx..] {
            if *dest != peers[0].source {
                continue;
            }
            let mut used = dec.len() as u64;
            if peers[0]
                .client
                .receive_local(server_addr, wire, &mut dec, &mut used)
                .is_ok()
                && let Ok(msgs) = decode_message_packet(&dec[24..used as usize])
            {
                for msg in msgs {
                    if let ReplicationMessage::UpdateDayZCreatureAIIncremental(inc) = msg
                        && inc.object_id == zmb_oid
                        && let Some(ref st) = inc.update_state
                    {
                        let (state, pos_opt, yaw_opt) =
                            decode_infected_update_state_with_transform(st).unwrap();
                        assert!(
                            (0.0..=3.0).contains(&state.movement_speed),
                            "Speed out of bounds: {}",
                            state.movement_speed
                        );
                        if state.commands.iter().any(|c| c.command_id == dayz_world::wire_codec::INFECTED_CMD_ATTACK) {
                            saw_attack_or_damage = true;
                        }
                        if let (Some(pos), Some(yaw)) = (pos_opt, yaw_opt) {
                            assert!(yaw.is_finite());
                            decoded_positions.push(pos);
                        }
                    }
                }
            }
        }
        if coord.enforce_mission.player_sim(&peers[0].uid).unwrap().vitals.health < initial_health {
            saw_attack_or_damage = true;
        }
    }

    assert!(
        decoded_positions.len() >= 3,
        "expected multi-tick transform updates, got {}",
        decoded_positions.len()
    );
    let first_dist = (decoded_positions[0][0] - p0_pos.x).hypot(decoded_positions[0][2] - p0_pos.z);
    let last_pos = *decoded_positions.last().unwrap();
    let last_dist = (last_pos[0] - p0_pos.x).hypot(last_pos[2] - p0_pos.z);
    assert!(
        last_dist < first_dist - 2.0,
        "infected must advance toward player across ticks: first_dist={first_dist} last_dist={last_dist}"
    );
    assert!(saw_attack_or_damage, "expected infected to enter attack range and attack/damage player");

    // Kill the infected via melee finisher (hit_zone_idx = 1 Head => 2.5x, finisher_type = 2 => Finisher)
    let mut pw = ParamsWriter::with_capacity(32);
    pw.write_int(INPUT_UDT_MELEE_TARGET);
    pw.write_network_id(zmb_oid);
    pw.write_vec3([last_pos[0], last_pos[1] + 1.55, last_pos[2]]).unwrap();
    pw.write_int(1); // Head
    pw.write_int(2); // Finisher
    let kill_pkt = ReplicationMessage::UpdateNetworkInputActions(UpdateNetworkInputActionsMsg {
        input_data: NetworkInputData {
            frame_or_timestamp: 100,
            chunks: vec![NetworkInputChunk {
                chunk_id: 0,
                bit_010: Some(vec![pw.into_bytes()]),
                ..Default::default()
            }],
        },
        latest_move: Vec::new(),
    })
    .encode_framed()
    .unwrap();
    let facing = (last_pos[0] - p0_pos.x).atan2(last_pos[2] - p0_pos.z);
    coord.sessions.get_mut(&peers[0].session).unwrap().spawn_yaw = facing;
    coord
        .enforce_mission
        .player_sim_mut(&peers[0].uid)
        .unwrap()
        .yaw = facing;
    let tx_before_kill = tx_log.borrow().len();
    coord.handle_game_message(&mut input, peers[0].session, peers[0].source, &kill_pkt, &journal);
    assert_eq!(coord.kills_recorded, 1);
    assert_eq!(coord.creature_ai.agent(zmb_id).unwrap().brain, AiBrainState::Dead);

    let mut saw_death_cmd = false;
    for (dest, wire) in &tx_log.borrow()[tx_before_kill..] {
        if *dest != peers[0].source {
            continue;
        }
        let mut used = dec.len() as u64;
        if peers[0]
            .client
            .receive_local(server_addr, wire, &mut dec, &mut used)
            .is_ok()
            && let Ok(msgs) = decode_message_packet(&dec[24..used as usize])
        {
            for msg in msgs {
                if let ReplicationMessage::UpdateDayZCreatureAIIncremental(inc) = msg
                    && inc.object_id == zmb_oid
                    && let Some(ref st) = inc.update_state
                    && let Ok((state, pos_opt, yaw_opt)) =
                        decode_infected_update_state_with_transform(st)
                    && state.commands.iter().any(|c| c.command_id == INFECTED_CMD_DEATH)
                {
                    assert!(pos_opt.is_some() && yaw_opt.is_some());
                    saw_death_cmd = true;
                }
            }
        }
    }
    assert!(saw_death_cmd, "expected INFECTED_CMD_DEATH with transform tail");
}

#[test]
fn player_movement_overlapping_chunks_dedup_and_no_drift() {
    use dayz_config::{
        admin_lists::{AccessControlLists, BeServerConfig},
        beta_config::DedicatedServerConfig,
        cli_compat::DedicatedCliArgs,
        messages_xml::MessagesConfig,
    };
    use dayz_enforce::{storage_file::AsyncFilePlayersDb, world_storage::AsyncWorldObjectStore};
    use dayz_world::{
        StaticBuildingDoorIndex, StaticBuildingInstance, StaticBuildingModel,
        replication_wire::{
            INPUT_UDT_STANDARD_ACTION_START, InputU8Sample, NetworkInputChunk, NetworkInputData,
            ReplicationMessage, UpdateNetworkInputActionsMsg, decode_message_packet,
        },
        wire_codec::{ParamsWriter, UA_MOVE_FORWARD, UA_TURBO, encode_latest_move_pos},
    };
    use std::collections::HashMap;

    let root = diagnostic_report_case();
    let persistence_dir = root.join("storage_1");
    let mpmissions = root.join("mpmissions");
    std::fs::create_dir_all(&persistence_dir).unwrap();
    std::fs::create_dir_all(mpmissions.join("dayzOffline.chernarusplus")).unwrap();
    let cfg = DedicatedServerConfig::from_raw_texts(
        "hostname=\"MovementDriftDedup\"; maxPlayers=4; verifySignatures=0; class Missions { class DayZ { template=\"dayzOffline.chernarusplus\"; }; };",
        DedicatedCliArgs {
            persistence_dir: Some(persistence_dir.clone()),
            ..Default::default()
        },
        &mpmissions,
        "<types/>",
        FALLBACK_CHERNARUS_SPAWN_XML,
    )
    .unwrap()
    .with_ops_configs(
        MessagesConfig::default(),
        None,
        BeServerConfig::default(),
        None,
        AccessControlLists::default(),
        None,
        None,
    )
    .unwrap();
    let players_db = AsyncFilePlayersDb::open(&persistence_dir).unwrap();
    let world_store = AsyncWorldObjectStore::open(&persistence_dir).unwrap();
    let mut coord = super::stage4::Stage4Coordinator::from_dedicated_config_live(
        &cfg,
        Some(&root),
        players_db,
        world_store,
        false,
    );
    let journal = Rc::new(RefCell::new(Vec::new()));
    let (server_addr, mut input, _sp, tx_log, mut peers) =
        spawn_paired_multi_peers(1, 37700, &mut coord, &journal);
    let mut dec = vec![0u8; 4096];

    let start_pos = coord.sessions[&peers[0].session].spawn_pos;
    let start_yaw = coord.sessions[&peers[0].session].spawn_yaw;
    let (sin_y, cos_y) = start_yaw.sin_cos();
    let fwd = [-sin_y, cos_y];

    let mut client_pos = start_pos;
    let mut ts_cursor = 1000u32;
    let mut prev_dt_ms = 25u32;
    let dts = [16u32, 20, 33, 50];

    let tx_before_move = tx_log.borrow().len();
    for tick in 0..60usize {
        let dt_ms = dts[tick % dts.len()];
        let dt_secs = dt_ms as f32 / 1000.0;
        let step_m = 5.5 * dt_secs;
        client_pos[0] += fwd[0] * step_m;
        client_pos[2] += fwd[1] * step_m;

        let new_ts = ts_cursor + dt_ms;
        // Overlapping 2-chunk window: chunk_id = dt_ms carries ts_cursor (already processed on previous tick!).
        let prev_chunk = NetworkInputChunk {
            chunk_id: dt_ms,
            bit_001: Some(vec![InputU8Sample::from_unit_f32(UA_MOVE_FORWARD as i32, 1.0)]),
            bit_002: Some(vec![InputU8Sample::from_unit_f32(UA_TURBO as i32, 1.0)]),
            bit_400: Some([
                client_pos[0] - fwd[0] * step_m,
                client_pos[1],
                client_pos[2] - fwd[1] * step_m,
            ]),
            ..Default::default()
        };
        let older_chunk = NetworkInputChunk {
            chunk_id: dt_ms + prev_dt_ms,
            bit_001: Some(vec![InputU8Sample::from_unit_f32(UA_MOVE_FORWARD as i32, 1.0)]),
            ..Default::default()
        };
        let cur_chunk = NetworkInputChunk {
            chunk_id: 0,
            bit_001: Some(vec![InputU8Sample::from_unit_f32(UA_MOVE_FORWARD as i32, 1.0)]),
            bit_002: Some(vec![InputU8Sample::from_unit_f32(UA_TURBO as i32, 1.0)]),
            bit_400: if tick % 2 == 0 { Some(client_pos) } else { None },
            ..Default::default()
        };
        let latest_move = if tick % 2 == 1 {
            encode_latest_move_pos(Some(client_pos))
        } else {
            Vec::new()
        };

        let pkt = ReplicationMessage::UpdateNetworkInputActions(UpdateNetworkInputActionsMsg {
            input_data: NetworkInputData {
                frame_or_timestamp: new_ts,
                chunks: vec![older_chunk, prev_chunk, cur_chunk],
            },
            latest_move,
        })
        .encode_framed()
        .unwrap();
        coord.started_at -= std::time::Duration::from_millis(u64::from(dt_ms));
        coord.handle_game_message(&mut input, peers[0].session, peers[0].source, &pkt, &journal);
        assert_eq!(coord.sessions[&peers[0].session].last_processed_input_ts, Some(new_ts));
        prev_dt_ms = dt_ms;
        ts_cursor = new_ts;
    }

    // Verify zero BacktrackingStateDayZPlayer rubberbanding over the 60-tick run.
    for (dest, wire) in &tx_log.borrow()[tx_before_move..] {
        if *dest != peers[0].source {
            continue;
        }
        let mut used = dec.len() as u64;
        if peers[0]
            .client
            .receive_local(server_addr, wire, &mut dec, &mut used)
            .is_ok()
            && let Ok(msgs) = decode_message_packet(&dec[24..used as usize])
        {
            for msg in msgs {
                assert!(
                    !matches!(msg, ReplicationMessage::BacktrackingStateDayZPlayer(_)),
                    "smooth overlapping movement must not trigger BacktrackingStateDayZPlayer"
                );
            }
        }
    }

    let srv_pos = coord.sessions[&peers[0].session].spawn_pos;
    let drift = (srv_pos[0] - client_pos[0]).hypot(srv_pos[2] - client_pos[2]);
    assert!(
        drift < 0.5,
        "server pos {srv_pos:?} drifted {drift:.3}m from client_pos {client_pos:?}"
    );

    // Place a static door right next to client_pos and confirm it is in reach.
    let door_oid = 0x8004_1234_5678_9012u64;
    let mut comp_to_door = HashMap::new();
    comp_to_door.insert(12, 0);
    coord.static_building_doors = StaticBuildingDoorIndex::from_parts(
        vec![StaticBuildingModel {
            class_name: "land_house_1w01".to_owned(),
            door_count: 1,
            anim_count: 1,
            door_to_anim: vec![0],
            component_to_door: comp_to_door,
        }],
        vec![StaticBuildingInstance {
            object_id: door_oid,
            position: [client_pos[0] + 1.5, client_pos[1], client_pos[2] + 1.5],
            model_idx: 0,
        }],
    );
    let mut pw = ParamsWriter::with_capacity(32);
    pw.write_int(INPUT_UDT_STANDARD_ACTION_START);
    pw.write_int(263);
    pw.write_network_id(door_oid);
    pw.write_network_id(0);
    pw.write_int(12);
    pw.write_vec3([client_pos[0] + 1.5, client_pos[1] + 1.0, client_pos[2] + 1.5]).unwrap();
    pw.write_int(55);
    let door_pkt = ReplicationMessage::UpdateNetworkInputActions(UpdateNetworkInputActionsMsg {
        input_data: NetworkInputData {
            frame_or_timestamp: ts_cursor + 20,
            chunks: vec![NetworkInputChunk {
                chunk_id: 0,
                bit_010: Some(vec![pw.into_bytes()]),
                ..Default::default()
            }],
        },
        latest_move: Vec::new(),
    })
    .encode_framed()
    .unwrap();
    coord.handle_game_message(&mut input, peers[0].session, peers[0].source, &door_pkt, &journal);
    assert_eq!(coord.door_events_broadcast, 1);
}

#[test]
fn melee_target_udt_unarmed_punch_and_weapon_against_infected_and_player() {
    use dayz_config::{
        admin_lists::{AccessControlLists, BeServerConfig},
        beta_config::DedicatedServerConfig,
        cli_compat::DedicatedCliArgs,
        messages_xml::MessagesConfig,
    };
    use dayz_enforce::{storage_file::AsyncFilePlayersDb, world_storage::AsyncWorldObjectStore};
    use dayz_world::{
        CreatureKind,
        entity::{EntityKind, NetworkObjectSpec},
        replication_wire::{
            INPUT_UDT_INVENTORY, INPUT_UDT_MELEE_TARGET, NetworkInputChunk, NetworkInputData,
            ReplicationMessage, SJ_STAMINA, UpdateNetworkInputActionsMsg, decode_message_packet,
        },
        wire_codec::{ParamsReader, ParamsWriter},
    };

    let root = diagnostic_report_case();
    let persistence_dir = root.join("storage_1");
    let mpmissions = root.join("mpmissions");
    std::fs::create_dir_all(&persistence_dir).unwrap();
    std::fs::create_dir_all(mpmissions.join("dayzOffline.chernarusplus")).unwrap();
    let cfg = DedicatedServerConfig::from_raw_texts(
        "hostname=\"MeleePunchWeapon\"; maxPlayers=4; verifySignatures=0; class Missions { class DayZ { template=\"dayzOffline.chernarusplus\"; }; };",
        DedicatedCliArgs {
            persistence_dir: Some(persistence_dir.clone()),
            ..Default::default()
        },
        &mpmissions,
        "<types/>",
        FALLBACK_CHERNARUS_SPAWN_XML,
    )
    .unwrap()
    .with_ops_configs(
        MessagesConfig::default(),
        None,
        BeServerConfig::default(),
        None,
        AccessControlLists::default(),
        None,
        None,
    )
    .unwrap();
    let players_db = AsyncFilePlayersDb::open(&persistence_dir).unwrap();
    let world_store = AsyncWorldObjectStore::open(&persistence_dir).unwrap();
    let mut coord = super::stage4::Stage4Coordinator::from_dedicated_config_live(
        &cfg,
        Some(&root),
        players_db,
        world_store,
        false,
    );
    let journal = Rc::new(RefCell::new(Vec::new()));
    let (server_addr, mut input, _sp, tx_log, mut peers) =
        spawn_paired_multi_peers(2, 37750, &mut coord, &journal);
    let mut dec = vec![0u8; 4096];

    for sess in coord.sessions.values_mut() {
        sess.spawn_protected_until_ms = 0;
    }

    let p0_pos = coord.sessions[&peers[0].session].spawn_pos;
    let p0_oid = coord.sessions[&peers[0].session].world_object_id.unwrap();
    let p1_oid = coord.sessions[&peers[1].session].world_object_id.unwrap();
    let p1_net = coord.sessions[&peers[1].session].world_net_id.unwrap();
    let p1_pos = [p0_pos[0] + 1.2, p0_pos[1], p0_pos[2]];
    if let Some(s1) = coord.sessions.get_mut(&peers[1].session) {
        s1.spawn_pos = p1_pos;
    }
    if let Some(sim1) = coord.enforce_mission.player_sim_mut(&peers[1].uid) {
        sim1.position = dayz_enforce::mission_server::Vec3::new(p1_pos[0], p1_pos[1], p1_pos[2]);
    }
    let _ = coord
        .world_runtime
        .update_player_state(peers[1].dpnid as u32, p1_pos, 0.0, 0, coord.elapsed_ms());
    let _ = p1_net;

    let zmb_pos = [p0_pos[0], p0_pos[1], p0_pos[2] + 1.3];
    let zmb_id = coord
        .creature_ai
        .spawn_agent(
            CreatureKind::Infected,
            "ZmbM_CitizenASkinny_Blue",
            zmb_pos,
            10.0,
            coord.terrain.as_ref(),
        )
        .unwrap();
    let zmb_net = coord
        .world_runtime
        .spawn_world_object(
            NetworkObjectSpec {
                kind: EntityKind::DayZCreature,
                shape: "ZmbM_CitizenASkinny_Blue".to_owned(),
                position: zmb_pos,
                ..Default::default()
            },
            coord.elapsed_ms(),
        )
        .unwrap();
    let zmb_oid = coord.world_runtime.registry().get(zmb_net).unwrap().object_id;
    coord.creature_ai.bind_net_id(zmb_id, zmb_net);
    coord.creature_by_net_id.insert(zmb_net, zmb_id);
    coord.creature_by_object_id.insert(zmb_oid, zmb_id);
    coord.creature_bindings.insert(zmb_id, (zmb_net, zmb_oid));

    let send_melee = |coord: &mut super::stage4::Stage4Coordinator,
                      input: &mut ServerInputRuntime<_, _, _, _>,
                      ts: u32,
                      target_oid: u64,
                      hit_pos: [f32; 3],
                      zone: i32,
                      finisher: i32| {
        let mut pw = ParamsWriter::with_capacity(32);
        pw.write_int(INPUT_UDT_MELEE_TARGET);
        pw.write_network_id(target_oid);
        // Inject 0x83 before 0xDA to match retail ParamsWriteContext::Write(vector)
        let mut vec_pw = ParamsWriter::with_capacity(16);
        vec_pw.write_vec3(hit_pos).unwrap();
        let mut raw = pw.into_bytes();
        raw.push(0x83);
        raw.extend_from_slice(&vec_pw.into_bytes());
        let mut tail = ParamsWriter::with_capacity(8);
        tail.write_int(zone);
        tail.write_int(finisher);
        raw.extend_from_slice(&tail.into_bytes());

        let pkt = ReplicationMessage::UpdateNetworkInputActions(UpdateNetworkInputActionsMsg {
            input_data: NetworkInputData {
                frame_or_timestamp: ts,
                chunks: vec![NetworkInputChunk {
                    chunk_id: 0,
                    bit_010: Some(vec![raw]),
                    ..Default::default()
                }],
            },
            latest_move: Vec::new(),
        })
        .encode_framed()
        .unwrap();
        coord.handle_game_message(input, peers[0].session, peers[0].source, &pkt, &journal);
    };

    // 1. Unarmed punch against infected
    let zmb_hp0 = coord.creature_ai.agent(zmb_id).unwrap().health;
    // The two targets are east and north of the attacker.
    coord
        .enforce_mission
        .player_sim_mut(&peers[0].uid)
        .unwrap()
        .yaw = std::f32::consts::FRAC_PI_4;
    coord.sessions.get_mut(&peers[0].session).unwrap().spawn_yaw = std::f32::consts::FRAC_PI_4;
    let tx_before_punch = tx_log.borrow().len();
    send_melee(&mut coord, &mut input, 10, zmb_oid, zmb_pos, 0, 0);
    assert_eq!(coord.combat_hits_validated, 1);
    assert_eq!(coord.combat_anticheat_denials, 0);
    assert!(coord.creature_ai.agent(zmb_id).unwrap().health < zmb_hp0);
    assert!(coord.sessions[&peers[0].session].stamina < 100.0);

    // 2. Unarmed punch against player 1
    let p1_hp0 = coord.enforce_mission.player_sim(&peers[1].uid).unwrap().vitals.health;
    let p1_shock0 = coord.enforce_mission.player_sim(&peers[1].uid).unwrap().vitals.shock;
    send_melee(&mut coord, &mut input, 20, p1_oid, p1_pos, 1, 0);
    assert_eq!(coord.combat_hits_validated, 2);
    assert_eq!(coord.combat_anticheat_denials, 0);
    let p1_v = &coord.enforce_mission.player_sim(&peers[1].uid).unwrap().vitals;
    assert!(p1_v.health < p1_hp0 && p1_v.shock > p1_shock0);

    // 3. Equip KitchenKnife in hands via INPUT_UDT_INVENTORY(8) and strike player 1 + finish infected
    let knife_net = coord
        .world_runtime
        .spawn_world_object(
            NetworkObjectSpec {
                kind: EntityKind::Item,
                shape: "KitchenKnife".to_owned(),
                position: p0_pos,
                ..Default::default()
            },
            coord.elapsed_ms(),
        )
        .unwrap();
    let knife_oid = coord.world_runtime.registry().get(knife_net).unwrap().object_id;
    let mut inv_pw = ParamsWriter::with_capacity(48);
    inv_pw.write_int(INPUT_UDT_INVENTORY);
    inv_pw.write_int(2); // HAND_EVENT
    inv_pw.write_int(1); // TAKE
    inv_pw.write_network_id(p0_oid);
    inv_pw.write_bool(true);
    inv_pw.write_int(1); // Ground
    inv_pw.write_network_id(knife_oid);
    inv_pw.write_vec3(p0_pos).unwrap();
    inv_pw.write_float(0.0).unwrap();
    inv_pw.write_float(0.0).unwrap();
    inv_pw.write_float(0.0).unwrap();
    inv_pw.write_float(1.0).unwrap();
    inv_pw.write_int(0);
    let equip_pkt = ReplicationMessage::UpdateNetworkInputActions(UpdateNetworkInputActionsMsg {
        input_data: NetworkInputData {
            frame_or_timestamp: 25,
            chunks: vec![NetworkInputChunk {
                chunk_id: 0,
                bit_010: Some(vec![inv_pw.into_bytes()]),
                ..Default::default()
            }],
        },
        latest_move: Vec::new(),
    })
    .encode_framed()
    .unwrap();
    coord.handle_game_message(&mut input, peers[0].session, peers[0].source, &equip_pkt, &journal);
    assert_eq!(coord.session_hands_item.get(&peers[0].session), Some(&knife_oid));

    let p1_hp1 = coord.enforce_mission.player_sim(&peers[1].uid).unwrap().vitals.health;
    send_melee(&mut coord, &mut input, 30, p1_oid, p1_pos, 1, 0);
    assert_eq!(coord.combat_hits_validated, 3);
    assert!(coord.enforce_mission.player_sim(&peers[1].uid).unwrap().vitals.health < p1_hp1);

    send_melee(
        &mut coord,
        &mut input,
        40,
        zmb_oid,
        [zmb_pos[0], zmb_pos[1] + 1.55, zmb_pos[2]],
        1,
        2,
    );
    assert_eq!(coord.combat_hits_validated, 4);
    assert_eq!(coord.combat_anticheat_denials, 0);
    assert_eq!(coord.kills_recorded, 1);

    let mut saw_stamina_sync = false;
    for (dest, wire) in &tx_log.borrow()[tx_before_punch..] {
        if *dest != peers[0].source {
            continue;
        }
        let mut used = dec.len() as u64;
        if peers[0]
            .client
            .receive_local(server_addr, wire, &mut dec, &mut used)
            .is_ok()
            && let Ok(msgs) = decode_message_packet(&dec[24..used as usize])
        {
            for msg in msgs {
                if let ReplicationMessage::SyncJuncture(sj) = msg
                    && sj.juncture_id == SJ_STAMINA
                {
                    let mut pr = ParamsReader::new(&sj.params);
                    let st = pr.read_float().unwrap();
                    assert!(st < 100.0);
                    saw_stamina_sync = true;
                }
            }
        }
    }
    assert!(saw_stamina_sync, "expected SJ_STAMINA sync after melee strikes");
}

#[test]
fn eating_apple_depletes_quantity_deletes_cleanly_and_updates_virtual_hud() {
    use dayz_config::{
        admin_lists::{AccessControlLists, BeServerConfig},
        beta_config::DedicatedServerConfig,
        cli_compat::DedicatedCliArgs,
        messages_xml::MessagesConfig,
    };
    use dayz_enforce::{storage_file::AsyncFilePlayersDb, world_storage::AsyncWorldObjectStore};
    use dayz_world::{
        ERPC_SYNC_DISPLAY_STATUS,
        entity::{EntityKind, NetworkObjectSpec},
        replication_wire::{
            INPUT_UDT_INVENTORY, INPUT_UDT_STANDARD_ACTION_START, NetworkInputChunk,
            NetworkInputData, ReplicationMessage, SJ_ACTION_ACK_ACCEPT, SJ_ACTION_INTERRUPT,
            SJ_DELETE_ITEM, SJ_INVENTORY, UpdateNetworkInputActionsMsg, decode_message_packet,
        },
        wire_codec::{
            ParamsReader, ParamsWriter, QStreamReader, decode_var_quantity_script_sync,
        },
    };

    let root = diagnostic_report_case();
    let persistence_dir = root.join("storage_1");
    let mpmissions = root.join("mpmissions");
    std::fs::create_dir_all(&persistence_dir).unwrap();
    std::fs::create_dir_all(mpmissions.join("dayzOffline.chernarusplus")).unwrap();
    let cfg = DedicatedServerConfig::from_raw_texts(
        "hostname=\"EatAppleHudTest\"; maxPlayers=4; verifySignatures=0; class Missions { class DayZ { template=\"dayzOffline.chernarusplus\"; }; };",
        DedicatedCliArgs {
            persistence_dir: Some(persistence_dir.clone()),
            ..Default::default()
        },
        &mpmissions,
        "<types/>",
        FALLBACK_CHERNARUS_SPAWN_XML,
    )
    .unwrap()
    .with_ops_configs(
        MessagesConfig::default(),
        None,
        BeServerConfig::default(),
        None,
        AccessControlLists::default(),
        None,
        None,
    )
    .unwrap();
    let players_db = AsyncFilePlayersDb::open(&persistence_dir).unwrap();
    let world_store = AsyncWorldObjectStore::open(&persistence_dir).unwrap();
    let mut coord = super::stage4::Stage4Coordinator::from_dedicated_config_live(
        &cfg,
        Some(&root),
        players_db,
        world_store,
        false,
    );
    let journal = Rc::new(RefCell::new(Vec::new()));
    let (server_addr, mut input, _sp, tx_log, mut peers) =
        spawn_paired_multi_peers(1, 37800, &mut coord, &journal);
    let mut dec = vec![0u8; 4096];

    let p0_pos = coord.sessions[&peers[0].session].spawn_pos;
    let p0_oid = coord.sessions[&peers[0].session].world_object_id.unwrap();
    if let Some(sim) = coord.enforce_mission.player_sim_mut(&peers[0].uid) {
        sim.vitals.energy = 600.0;
        sim.vitals.water = 250.0;
    }

    let apple_net = coord
        .world_runtime
        .spawn_world_object(
            NetworkObjectSpec {
                kind: EntityKind::Item,
                shape: "Apple".to_owned(),
                position: p0_pos,
                ..Default::default()
            },
            coord.elapsed_ms(),
        )
        .unwrap();
    let apple_oid = coord.world_runtime.registry().get(apple_net).unwrap().object_id;
    assert_eq!(coord.world_runtime.item_quantity(apple_net).unwrap().quantity, 125.0);

    coord.force_replication_refresh = true;
    coord.tick_world(&mut input, 100, &journal);

    // 1. Move Apple to hands via INPUT_UDT_INVENTORY(8) HAND_EVENT(2) TAKE(1)
    let mut inv_pw = ParamsWriter::with_capacity(48);
    inv_pw.write_int(INPUT_UDT_INVENTORY);
    inv_pw.write_int(2); // HAND_EVENT
    inv_pw.write_int(1); // TAKE
    inv_pw.write_network_id(p0_oid);
    inv_pw.write_bool(true);
    inv_pw.write_int(1); // Ground
    inv_pw.write_network_id(apple_oid);
    inv_pw.write_vec3(p0_pos).unwrap();
    inv_pw.write_float(0.0).unwrap();
    inv_pw.write_float(0.0).unwrap();
    inv_pw.write_float(0.0).unwrap();
    inv_pw.write_float(1.0).unwrap();
    inv_pw.write_int(0);
    let inv_pkt = ReplicationMessage::UpdateNetworkInputActions(UpdateNetworkInputActionsMsg {
        input_data: NetworkInputData {
            frame_or_timestamp: 10,
            chunks: vec![NetworkInputChunk {
                chunk_id: 0,
                bit_010: Some(vec![inv_pw.into_bytes()]),
                ..Default::default()
            }],
        },
        latest_move: Vec::new(),
    })
    .encode_framed()
    .unwrap();
    let tx_start = tx_log.borrow().len();
    coord.handle_game_message(&mut input, peers[0].session, peers[0].source, &inv_pkt, &journal);
    assert_eq!(coord.session_hands_item.get(&peers[0].session), Some(&apple_oid));
    assert_eq!(
        coord.world_runtime.registry().get(apple_net).unwrap().parent_net_id,
        coord.sessions[&peers[0].session].world_net_id
    );

    // 2. Start ActionEatFruit(115)
    let mut eat_pw = ParamsWriter::with_capacity(16);
    eat_pw.write_int(INPUT_UDT_STANDARD_ACTION_START);
    eat_pw.write_int(115);
    eat_pw.write_network_id(apple_oid);
    eat_pw.write_int(8);
    let eat_pkt = ReplicationMessage::UpdateNetworkInputActions(UpdateNetworkInputActionsMsg {
        input_data: NetworkInputData {
            frame_or_timestamp: 20,
            chunks: vec![NetworkInputChunk {
                chunk_id: 0,
                bit_010: Some(vec![eat_pw.into_bytes()]),
                ..Default::default()
            }],
        },
        latest_move: Vec::new(),
    })
    .encode_framed()
    .unwrap();
    coord.handle_game_message(&mut input, peers[0].session, peers[0].source, &eat_pkt, &journal);

    // 3. Step continuous ticks until Apple finishes eating (~5-6s)
    for _ in 0..14 {
        coord.started_at -= std::time::Duration::from_millis(500);
        coord.tick_world(&mut input, 100, &journal);
    }

    let mut saw_sj_inventory = false;
    let mut saw_ack8 = false;
    let mut synced_quantities = Vec::new();
    let mut saw_delete_obj = false;
    let mut saw_sj_delete_item = false;
    let mut saw_interrupt = false;
    let mut saw_digestion_up_arrows = false;

    for (dest, wire) in &tx_log.borrow()[tx_start..] {
        if *dest != peers[0].source {
            continue;
        }
        let mut used = dec.len() as u64;
        if peers[0]
            .client
            .receive_local(server_addr, wire, &mut dec, &mut used)
            .is_ok()
            && let Ok(msgs) = decode_message_packet(&dec[24..used as usize])
        {
            for msg in msgs {
                match msg {
                    ReplicationMessage::SyncJuncture(sj) => match sj.juncture_id {
                        SJ_INVENTORY => saw_sj_inventory = true,
                        SJ_ACTION_ACK_ACCEPT => {
                            let mut pr = ParamsReader::new(&sj.params);
                            if pr.read_int().unwrap() == 8 {
                                saw_ack8 = true;
                            }
                        }
                        SJ_DELETE_ITEM => {
                            let mut pr = ParamsReader::new(&sj.params);
                            assert_eq!(pr.read_network_id().unwrap(), apple_oid);
                            saw_sj_delete_item = true;
                        }
                        SJ_ACTION_INTERRUPT => saw_interrupt = true,
                        _ => {}
                    },
                    ReplicationMessage::UpdateEntityAiIncremental(inc)
                        if inc.object_id == apple_oid =>
                    {
                        let sync_bytes = inc
                            .script_synchronization
                            .as_deref()
                            .expect("scriptSynchronization bytes");
                        // 22-bit FoodStage mask + 11-bit m_VarQuantity = 33 bits -> 5 bytes
                        assert_eq!(sync_bytes.len(), 5);
                        let q = decode_var_quantity_script_sync(sync_bytes, 0.0, 125.0, true)
                            .unwrap()
                            .expect("dirty m_VarQuantity");
                        synced_quantities.push(q);
                    }
                    ReplicationMessage::DeleteObject(del) if del.id == apple_oid => {
                        saw_delete_obj = true;
                    }
                    ReplicationMessage::ScriptRPC(rpc)
                        if rpc.rpc_type == ERPC_SYNC_DISPLAY_STATUS =>
                    {
                        let mut qr = QStreamReader::new(&rpc.rpc_params);
                        if let Ok(masks) = qr.read_i32_array()
                            && masks.len() >= 2
                        {
                            let e_tend = masks[1] & 7;
                            let w_tend = (masks[1] >> 6) & 7;
                            if (1..=3).contains(&e_tend) && (1..=3).contains(&w_tend) {
                                saw_digestion_up_arrows = true;
                            }
                        }
                    }
                    _ => {}
                }
            }
        }
    }

    assert!(saw_sj_inventory);
    assert!(saw_ack8);
    assert!(!synced_quantities.is_empty(), "expected UpdateEntityAIIncremental(46) updates");
    assert!(
        synced_quantities.windows(2).all(|w| w[1] <= w[0]),
        "Apple m_VarQuantity must decrease monotonically: {synced_quantities:?}"
    );
    assert!(synced_quantities[0] < 125.0);
    assert!(saw_delete_obj, "expected DeleteObject(32) on Apple depletion");
    assert!(saw_sj_delete_item, "expected SJ_DELETE_ITEM(20) on Apple depletion");
    assert!(!saw_interrupt, "clean eat completion must not send SJ_ACTION_INTERRUPT");
    assert!(saw_digestion_up_arrows, "expected upward tendency arrows 1..=3 while digesting Apple");
    assert!(!coord.session_hands_item.contains_key(&peers[0].session));
    assert!(matches!(
        coord.sessions[&peers[0].session].action_state,
        super::action_manager::PlayerActionState::Idle
    ));
}

#[test]
fn action_end_input_vs_interrupt_juncture_contract() {
    use dayz_config::{
        admin_lists::{AccessControlLists, BeServerConfig},
        beta_config::DedicatedServerConfig,
        cli_compat::DedicatedCliArgs,
        messages_xml::MessagesConfig,
    };
    use dayz_enforce::{storage_file::AsyncFilePlayersDb, world_storage::AsyncWorldObjectStore};
    use dayz_world::{
        entity::{EntityKind, NetworkObjectSpec},
        replication_wire::{
            INPUT_UDT_STANDARD_ACTION_END_REQUEST, INPUT_UDT_STANDARD_ACTION_INPUT_END,
            INPUT_UDT_STANDARD_ACTION_START, NetworkInputChunk, NetworkInputData,
            ReplicationMessage, SJ_ACTION_INTERRUPT, UpdateNetworkInputActionsMsg,
            decode_message_packet,
        },
        wire_codec::ParamsWriter,
    };

    let root = diagnostic_report_case();
    let persistence_dir = root.join("storage_1");
    let mpmissions = root.join("mpmissions");
    std::fs::create_dir_all(&persistence_dir).unwrap();
    std::fs::create_dir_all(mpmissions.join("dayzOffline.chernarusplus")).unwrap();
    let cfg = DedicatedServerConfig::from_raw_texts(
        "hostname=\"ActionEndInterruptTest\"; maxPlayers=4; verifySignatures=0; class Missions { class DayZ { template=\"dayzOffline.chernarusplus\"; }; };",
        DedicatedCliArgs {
            persistence_dir: Some(persistence_dir.clone()),
            ..Default::default()
        },
        &mpmissions,
        "<types/>",
        FALLBACK_CHERNARUS_SPAWN_XML,
    )
    .unwrap()
    .with_ops_configs(
        MessagesConfig::default(),
        None,
        BeServerConfig::default(),
        None,
        AccessControlLists::default(),
        None,
        None,
    )
    .unwrap();
    let players_db = AsyncFilePlayersDb::open(&persistence_dir).unwrap();
    let world_store = AsyncWorldObjectStore::open(&persistence_dir).unwrap();
    let mut coord = super::stage4::Stage4Coordinator::from_dedicated_config_live(
        &cfg,
        Some(&root),
        players_db,
        world_store,
        false,
    );
    let journal = Rc::new(RefCell::new(Vec::new()));
    let (server_addr, mut input, _sp, tx_log, mut peers) =
        spawn_paired_multi_peers(1, 37850, &mut coord, &journal);
    let mut dec = vec![0u8; 4096];

    let p0_pos = coord.sessions[&peers[0].session].spawn_pos;
    let apple_net = coord
        .world_runtime
        .spawn_world_object(
            NetworkObjectSpec {
                kind: EntityKind::Item,
                shape: "Apple".to_owned(),
                position: p0_pos,
                ..Default::default()
            },
            coord.elapsed_ms(),
        )
        .unwrap();
    let apple_oid = coord.world_runtime.registry().get(apple_net).unwrap().object_id;

    let send_udt = |coord: &mut super::stage4::Stage4Coordinator,
                    input: &mut ServerInputRuntime<_, _, _, _>,
                    session: dayz_session::SessionId,
                    source: SocketAddr,
                    ts: u32,
                    udt: Vec<u8>| {
        let pkt = ReplicationMessage::UpdateNetworkInputActions(UpdateNetworkInputActionsMsg {
            input_data: NetworkInputData {
                frame_or_timestamp: ts,
                chunks: vec![NetworkInputChunk {
                    chunk_id: 0,
                    bit_010: Some(vec![udt]),
                    ..Default::default()
                }],
            },
            latest_move: Vec::new(),
        })
        .encode_framed()
        .unwrap();
        coord.handle_game_message(input, session, source, &pkt, &journal);
    };
    let p0_session = peers[0].session;
    let p0_source = peers[0].source;

    let start_eat = |ack: i32| {
        let mut pw = ParamsWriter::with_capacity(16);
        pw.write_int(INPUT_UDT_STANDARD_ACTION_START);
        pw.write_int(115);
        pw.write_network_id(apple_oid);
        pw.write_int(ack);
        pw.into_bytes()
    };

    let mut count_interrupts = |peers: &mut [PairedMultiPeer], from_idx: usize| -> Vec<Vec<u8>> {
        let mut out = Vec::new();
        for (dest, wire) in &tx_log.borrow()[from_idx..] {
            if *dest != peers[0].source {
                continue;
            }
            let mut used = dec.len() as u64;
            if peers[0]
                .client
                .receive_local(server_addr, wire, &mut dec, &mut used)
                .is_ok()
                && let Ok(msgs) = decode_message_packet(&dec[24..used as usize])
            {
                for msg in msgs {
                    if let ReplicationMessage::SyncJuncture(sj) = msg
                        && sj.juncture_id == SJ_ACTION_INTERRUPT
                    {
                        out.push(sj.params);
                    }
                }
            }
        }
        out
    };

    // Case 1: StandardActionInputEnd(3) -> ends cleanly, ZERO SJ_ACTION_INTERRUPT
    let tx1 = tx_log.borrow().len();
    send_udt(&mut coord, &mut input, p0_session, p0_source, 10, start_eat(1));
    let mut pw_in_end = ParamsWriter::new();
    pw_in_end.write_int(INPUT_UDT_STANDARD_ACTION_INPUT_END);
    send_udt(&mut coord, &mut input, p0_session, p0_source, 11, pw_in_end.into_bytes());
    assert!(count_interrupts(&mut peers, tx1).is_empty());
    assert!(matches!(
        coord.sessions[&p0_session].action_state,
        super::action_manager::PlayerActionState::Idle
    ));

    // Case 2: StandardActionEndRequest(2) with CMD_ACTIONINT_END(0) -> ZERO SJ_ACTION_INTERRUPT
    let tx2 = tx_log.borrow().len();
    send_udt(&mut coord, &mut input, p0_session, p0_source, 20, start_eat(2));
    let mut pw_end0 = ParamsWriter::new();
    pw_end0.write_int(INPUT_UDT_STANDARD_ACTION_END_REQUEST);
    pw_end0.write_int(0);
    send_udt(&mut coord, &mut input, p0_session, p0_source, 21, pw_end0.into_bytes());
    assert!(count_interrupts(&mut peers, tx2).is_empty());

    // Case 3: StandardActionEndRequest(2) with CMD_ACTIONINT_INTERRUPT(-2) -> empty params SJ_ACTION_INTERRUPT
    let tx3 = tx_log.borrow().len();
    send_udt(&mut coord, &mut input, p0_session, p0_source, 30, start_eat(3));
    let mut pw_int = ParamsWriter::new();
    pw_int.write_int(INPUT_UDT_STANDARD_ACTION_END_REQUEST);
    pw_int.write_int(-2);
    send_udt(&mut coord, &mut input, p0_session, p0_source, 31, pw_int.into_bytes());
    let ints = count_interrupts(&mut peers, tx3);
    assert_eq!(ints.len(), 1);
    assert!(ints[0].is_empty(), "SJ_ACTION_INTERRUPT params must be empty, got {:?}", ints[0]);
}

#[test]
fn hands_up_surrender_gesture_and_stamina_junctures() {
    use dayz_config::{
        admin_lists::{AccessControlLists, BeServerConfig},
        beta_config::DedicatedServerConfig,
        cli_compat::DedicatedCliArgs,
        messages_xml::MessagesConfig,
    };
    use dayz_enforce::{
        player_sim::ID_EMOTE_SURRENDER, storage_file::AsyncFilePlayersDb,
        world_storage::AsyncWorldObjectStore,
    };
    use dayz_world::{
        replication_wire::{
            INPUT_UDT_GESTURE, INPUT_UDT_MELEE_TARGET, InputU8Sample, NetworkInputChunk,
            NetworkInputData, ReplicationMessage, SJ_GESTURE_REQUEST, SJ_STAMINA,
            SJ_STAMINA_MISC, UpdateNetworkInputActionsMsg, decode_message_packet,
        },
        wire_codec::{ParamsReader, ParamsWriter, UA_MOVE_FORWARD, UA_TURBO},
    };

    let root = diagnostic_report_case();
    let persistence_dir = root.join("storage_1");
    let mpmissions = root.join("mpmissions");
    std::fs::create_dir_all(&persistence_dir).unwrap();
    std::fs::create_dir_all(mpmissions.join("dayzOffline.chernarusplus")).unwrap();
    let cfg = DedicatedServerConfig::from_raw_texts(
        "hostname=\"SurrenderAndStamina\"; maxPlayers=4; verifySignatures=0; class Missions { class DayZ { template=\"dayzOffline.chernarusplus\"; }; };",
        DedicatedCliArgs {
            persistence_dir: Some(persistence_dir.clone()),
            ..Default::default()
        },
        &mpmissions,
        "<types/>",
        FALLBACK_CHERNARUS_SPAWN_XML,
    )
    .unwrap()
    .with_ops_configs(
        MessagesConfig::default(),
        None,
        BeServerConfig::default(),
        None,
        AccessControlLists::default(),
        None,
        None,
    )
    .unwrap();
    let players_db = AsyncFilePlayersDb::open(&persistence_dir).unwrap();
    let world_store = AsyncWorldObjectStore::open(&persistence_dir).unwrap();
    let mut coord = super::stage4::Stage4Coordinator::from_dedicated_config_live(
        &cfg,
        Some(&root),
        players_db,
        world_store,
        false,
    );
    let journal = Rc::new(RefCell::new(Vec::new()));
    let (server_addr, mut input, _sp, tx_log, mut peers) =
        spawn_paired_multi_peers(1, 37900, &mut coord, &journal);
    let mut dec = vec![0u8; 4096];

    // 1. INPUT_UDT_GESTURE(15) ID_EMOTE_SURRENDER (61)
    let mut pw_surr = ParamsWriter::with_capacity(16);
    pw_surr.write_int(INPUT_UDT_GESTURE);
    pw_surr.write_int(ID_EMOTE_SURRENDER);
    pw_surr.write_int(0);
    pw_surr.write_bool(true);
    let pkt_surr = ReplicationMessage::UpdateNetworkInputActions(UpdateNetworkInputActionsMsg {
        input_data: NetworkInputData {
            frame_or_timestamp: 10,
            chunks: vec![NetworkInputChunk {
                chunk_id: 0,
                bit_010: Some(vec![pw_surr.into_bytes()]),
                ..Default::default()
            }],
        },
        latest_move: Vec::new(),
    })
    .encode_framed()
    .unwrap();
    let tx_g = tx_log.borrow().len();
    coord.handle_game_message(&mut input, peers[0].session, peers[0].source, &pkt_surr, &journal);
    assert!(coord.enforce_mission.player_sim(&peers[0].uid).unwrap().is_surrendered);

    // 2. Cancel gesture clears surrender
    let mut pw_cancel = ParamsWriter::with_capacity(16);
    pw_cancel.write_int(INPUT_UDT_GESTURE);
    pw_cancel.write_int(-1);
    pw_cancel.write_int(0);
    pw_cancel.write_bool(true);
    let pkt_cancel =
        ReplicationMessage::UpdateNetworkInputActions(UpdateNetworkInputActionsMsg {
            input_data: NetworkInputData {
                frame_or_timestamp: 20,
                chunks: vec![NetworkInputChunk {
                    chunk_id: 0,
                    bit_010: Some(vec![pw_cancel.into_bytes()]),
                    ..Default::default()
                }],
            },
            latest_move: Vec::new(),
        })
        .encode_framed()
        .unwrap();
    coord.handle_game_message(&mut input, peers[0].session, peers[0].source, &pkt_cancel, &journal);
    assert!(!coord.enforce_mission.player_sim(&peers[0].uid).unwrap().is_surrendered);

    // 3. Sprint + unarmed punch drain stamina, then standing regen restores it; check SJ_STAMINA & SJ_STAMINA_MISC.
    let mut ts = 100u32;
    for _ in 0..8 {
        ts += 200;
        let sprint_pkt =
            ReplicationMessage::UpdateNetworkInputActions(UpdateNetworkInputActionsMsg {
                input_data: NetworkInputData {
                    frame_or_timestamp: ts,
                    chunks: vec![NetworkInputChunk {
                        chunk_id: 0,
                        bit_001: Some(vec![InputU8Sample::from_unit_f32(
                            UA_MOVE_FORWARD as i32,
                            1.0,
                        )]),
                        bit_002: Some(vec![InputU8Sample::from_unit_f32(UA_TURBO as i32, 1.0)]),
                        ..Default::default()
                    }],
                },
                latest_move: Vec::new(),
            })
            .encode_framed()
            .unwrap();
        coord.started_at -= std::time::Duration::from_millis(200);
        coord.handle_game_message(&mut input, peers[0].session, peers[0].source, &sprint_pkt, &journal);
        coord.tick_world(&mut input, 100, &journal);
    }
    let after_sprint = coord.sessions[&peers[0].session].stamina;
    assert!(after_sprint < 100.0, "sprint must drain stamina (got {after_sprint})");

    let mut pw_punch = ParamsWriter::with_capacity(24);
    pw_punch.write_int(INPUT_UDT_MELEE_TARGET);
    pw_punch.write_network_id(0);
    pw_punch.write_vec3([0.0, 0.0, 0.0]).unwrap();
    pw_punch.write_int(-1);
    pw_punch.write_int(0);
    let punch_pkt = ReplicationMessage::UpdateNetworkInputActions(UpdateNetworkInputActionsMsg {
        input_data: NetworkInputData {
            frame_or_timestamp: ts + 50,
            chunks: vec![NetworkInputChunk {
                chunk_id: 0,
                bit_010: Some(vec![pw_punch.into_bytes()]),
                ..Default::default()
            }],
        },
        latest_move: Vec::new(),
    })
    .encode_framed()
    .unwrap();
    coord.handle_game_message(&mut input, peers[0].session, peers[0].source, &punch_pkt, &journal);
    let after_punch = coord.sessions[&peers[0].session].stamina;
    assert!(after_punch < after_sprint, "punch must drain stamina");

    // Standing idle after punching regenerates stamina without a manual combat_ready reset.
    for _ in 0..8 {
        coord.started_at -= std::time::Duration::from_millis(500);
        coord.tick_world(&mut input, 100, &journal);
    }
    let after_regen = coord.sessions[&peers[0].session].stamina;
    assert!(
        after_regen > after_punch,
        "standing idle must regen stamina without manual combat_ready reset"
    );

    let mut gestures = Vec::new();
    let mut saw_stamina = false;
    let mut saw_stamina_misc = false;
    for (dest, wire) in &tx_log.borrow()[tx_g..] {
        if *dest != peers[0].source {
            continue;
        }
        let mut used = dec.len() as u64;
        if peers[0]
            .client
            .receive_local(server_addr, wire, &mut dec, &mut used)
            .is_ok()
            && let Ok(msgs) = decode_message_packet(&dec[24..used as usize])
        {
            for msg in msgs {
                if let ReplicationMessage::SyncJuncture(sj) = msg {
                    match sj.juncture_id {
                        SJ_GESTURE_REQUEST => {
                            let mut pr = ParamsReader::new(&sj.params);
                            let gid = pr.read_int().unwrap();
                            let cid = pr.read_int().unwrap();
                            let forced = pr.read_int().unwrap();
                            let guar = pr.read_bool().unwrap();
                            assert!(pr.is_empty());
                            gestures.push((gid, cid, forced, guar));
                        }
                        SJ_STAMINA => {
                            let mut pr = ParamsReader::new(&sj.params);
                            let st = pr.read_float().unwrap();
                            let cap = pr.read_float().unwrap();
                            let _cd = pr.read_bool().unwrap();
                            assert!(pr.is_empty());
                            assert!(st <= cap && cap <= 100.0);
                            saw_stamina = true;
                        }
                        SJ_STAMINA_MISC => {
                            let mut pr = ParamsReader::new(&sj.params);
                            assert!(pr.read_float().unwrap() > 0.0);
                            assert!(pr.read_float().unwrap() > 0.0);
                            assert!(pr.is_empty());
                            saw_stamina_misc = true;
                        }
                        _ => {}
                    }
                }
            }
        }
    }
    assert_eq!(gestures, vec![(ID_EMOTE_SURRENDER, 0, 0, true), (-1, -1, 0, true)]);
    assert!(saw_stamina);
    assert!(saw_stamina_misc);
}

#[test]
fn ce_mapgroups_loot_matrices_shelves_floors_and_no_double_spawn_on_restart() {
    use dayz_config::{
        admin_lists::{AccessControlLists, BeServerConfig},
        beta_config::DedicatedServerConfig,
        cli_compat::DedicatedCliArgs,
        messages_xml::MessagesConfig,
        types_xml::TypesDatabase,
    };
    use dayz_enforce::{
        storage_file::AsyncFilePlayersDb,
        world_storage::{AsyncWorldObjectStore, PersistedWorldObject, WorldObjectKind},
    };
    use dayz_world::{
        LootFlags, LootTypeSpec, TerrainHeightfield, WorldReplicationRuntime,
        ce_mapgroups::{
            CeLootSpawner, MapGroupInstance, instance_orientation_matrix,
            parse_mapgrouppos_xml, parse_mapgroupproto_xml,
        },
    };

    // 1. Non-NaN orthonormal 3D orientation matrices for tilted/pitched/rolled instances
    let wreck = MapGroupInstance {
        name: "Land_Wreck_Uaz".to_owned(),
        pos: [4500.0, 120.0, 6200.0],
        rpy_deg: [17.5, -11.0, 132.0],
        angle_deg: 0.0,
    };
    let m = instance_orientation_matrix(&wreck);
    assert!(m.iter().all(|v| v.is_finite()));
    let aside = [m[0], m[1], m[2]];
    let up = [m[3], m[4], m[5]];
    let dir = [m[6], m[7], m[8]];
    let det = aside[0] * (up[1] * dir[2] - up[2] * dir[1])
        - aside[1] * (up[0] * dir[2] - up[2] * dir[0])
        + aside[2] * (up[0] * dir[1] - up[1] * dir[0]);
    assert!((det - 1.0).abs() < 1e-4, "matrix must be orthonormal (det={det})");

    // 2. Shelf filtering & interior/floor height preservation (no underground snaps below -2m)
    let proto_xml = r#"
<prototype>
  <group name="Land_House_1W01" lootmax="6">
    <usage name="Town" />
    <container name="lootshelves" lootmax="3">
      <tag name="shelves" />
      <category name="containers" />
      <category name="tools" />
      <point pos="1.0 -1.0 1.0" range="0.30" height="0.45" />
    </container>
    <container name="lootFloorUpper" lootmax="3">
      <tag name="floor" />
      <category name="containers" />
      <category name="food" />
      <point pos="2.0 3.5 2.0" range="1.20" height="1.80" />
    </container>
  </group>
</prototype>"#;
    let pos_xml = r#"
<map>
  <group name="Land_House_1W01" pos="12000.0 20.0 3000.0" rpy="0.0 0.0 0.0" a="0.0" />
</map>"#;
    let terrain = TerrainHeightfield::from_heights(64, 64, 256.0, vec![20.0; 64 * 64]).unwrap();
    let protos = parse_mapgroupproto_xml(proto_xml);
    let instances = parse_mapgrouppos_xml(pos_xml);
    let specs = vec![
        LootTypeSpec {
            name: "LargeTent".to_owned(),
            nominal: 4,
            min: 1,
            lifetime: 600,
            restock: 0,
            quantmin: -1,
            quantmax: -1,
            cost: 100,
            flags: LootFlags::default(),
            category: Some("containers".to_owned()),
            usages: vec!["Town".to_owned()],
            values: vec![],
        },
        LootTypeSpec {
            name: "Pliers".to_owned(),
            nominal: 4,
            min: 1,
            lifetime: 600,
            restock: 0,
            quantmin: -1,
            quantmax: -1,
            cost: 100,
            flags: LootFlags::default(),
            category: Some("tools".to_owned()),
            usages: vec!["Town".to_owned()],
            values: vec![],
        },
        LootTypeSpec {
            name: "Apple".to_owned(),
            nominal: 4,
            min: 1,
            lifetime: 600,
            restock: 0,
            quantmin: -1,
            quantmax: -1,
            cost: 100,
            flags: LootFlags::default(),
            category: Some("food".to_owned()),
            usages: vec!["Town".to_owned()],
            values: vec![],
        },
    ];
    let mut spawner = CeLootSpawner::build(&protos, &instances, &specs, Some(&terrain), 32, 11);
    let mut rt = WorldReplicationRuntime::new(7, 200.0).unwrap();
    let spawned = spawner.spawn_initial(&mut rt, 100);
    assert_eq!(spawned, 2);
    for obj in rt.registry().iter_active() {
        assert!(obj.position[1] >= 18.0, "no underground snap below -2m: {:?}", obj.position);
        if (obj.position[0] - 12001.0).abs() < 0.05 {
            assert_ne!(obj.shape, "LargeTent", "oversized container on small shelf");
            assert!((obj.position[1] - 19.0).abs() < 1e-4);
        }
        if (obj.position[0] - 12002.0).abs() < 0.05 {
            assert!((obj.position[1] - 23.5).abs() < 1e-4, "upper floor Y must be preserved");
        }
    }

    // 3. No double-spawn on restart when world_objects.bin has DoorState + DynamicLoot,
    //    and DoorState-only world_objects.bin still spawns initial loot cleanly.
    let root = diagnostic_report_case();
    let persistence_dir = root.join("storage_1");
    let mpmissions = root.join("mpmissions");
    std::fs::create_dir_all(&persistence_dir).unwrap();
    std::fs::create_dir_all(mpmissions.join("dayzOffline.chernarusplus")).unwrap();

    let types_xml = r#"<types><type name="Apple"><nominal>10</nominal><lifetime>3600</lifetime><restock>0</restock><min>5</min><quantmin>-1</quantmin><quantmax>-1</quantmax><cost>100</cost><flags count_in_cargo="0" count_in_hoarder="0" count_in_map="1" count_in_player="0" crafted="0" deloot="0"/><category name="food"/></type></types>"#;
    let types_db = TypesDatabase::parse(types_xml).unwrap();

    {
        let mut store = AsyncWorldObjectStore::open(&persistence_dir).unwrap();
        store
            .upsert(PersistedWorldObject {
                object_id: 5001,
                kind: WorldObjectKind::DoorState,
                classname: "Land_House_1W01".to_owned(),
                position: [12030.0, 20.0, 3530.0],
                yaw: 0.0,
                health01: 1.0,
                state_flags: 1,
                payload: Vec::new(),
            })
            .unwrap();
        store
            .upsert(PersistedWorldObject {
                object_id: 5002,
                kind: WorldObjectKind::DynamicLoot,
                classname: "Apple".to_owned(),
                position: [12031.0, 20.5, 3531.0],
                yaw: 0.0,
                health01: 1.0,
                state_flags: 0,
                payload: Vec::new(),
            })
            .unwrap();
        store.flush_blocking().unwrap();
    }

    let cfg = DedicatedServerConfig::from_raw_texts(
        "hostname=\"NoDoubleSpawn\"; maxPlayers=4; verifySignatures=0; class Missions { class DayZ { template=\"dayzOffline.chernarusplus\"; }; };",
        DedicatedCliArgs {
            persistence_dir: Some(persistence_dir.clone()),
            ..Default::default()
        },
        &mpmissions,
        types_xml,
        FALLBACK_CHERNARUS_SPAWN_XML,
    )
    .unwrap()
    .with_ops_configs(
        MessagesConfig::default(),
        None,
        BeServerConfig::default(),
        None,
        AccessControlLists::default(),
        None,
        None,
    )
    .unwrap();
    let players_db = AsyncFilePlayersDb::open(&persistence_dir).unwrap();
    let world_store = AsyncWorldObjectStore::open(&persistence_dir).unwrap();
    let coord = super::stage4::Stage4Coordinator::from_dedicated_config_live(
        &cfg,
        Some(&root),
        players_db,
        world_store,
        false,
    );
    assert_eq!(coord.world_objects_persisted, 2);
    let apple_count = coord
        .world_runtime
        .registry()
        .iter_active()
        .filter(|o| o.shape == "Apple")
        .count();
    assert_eq!(apple_count, 1, "existing DynamicLoot must not double-spawn on restart");
    let door_count = coord
        .world_runtime
        .registry()
        .iter_active()
        .filter(|o| o.shape == "Land_House_1W01")
        .count();
    assert_eq!(door_count, 1);

    // DoorState-only store must still trigger initial loot spawn (not suppress it).
    let dir_doors_only = root.join("storage_doors_only");
    std::fs::create_dir_all(&dir_doors_only).unwrap();
    let mut store_doors_only = AsyncWorldObjectStore::open(&dir_doors_only).unwrap();
    store_doors_only
        .upsert(PersistedWorldObject {
            object_id: 6001,
            kind: WorldObjectKind::DoorState,
            classname: "Land_House_1W01".to_owned(),
            position: [12030.0, 20.0, 3530.0],
            yaw: 0.0,
            health01: 1.0,
            state_flags: 1,
            payload: Vec::new(),
        })
        .unwrap();
    let mut rt_doors_only = WorldReplicationRuntime::new(7, 200.0).unwrap();
    let (spawned_doors_only, _) = super::stage5::spawn_ce_world_objects(
        &types_db,
        None,
        &mut rt_doors_only,
        Some(&mut store_doors_only),
        None,
        false,
        false,
        100,
    );
    assert!(
        spawned_doors_only > 1,
        "DoorState-only world_objects.bin must still seed initial loot (got {spawned_doors_only})"
    );
}

#[test]
fn stage4_melee_dpnid_equals_target_oid_succeeds_and_untargeted_cone_hits_forward() {
    use dayz_config::{
        admin_lists::{AccessControlLists, BeServerConfig},
        beta_config::DedicatedServerConfig,
        cli_compat::DedicatedCliArgs,
        messages_xml::MessagesConfig,
    };
    use dayz_enforce::{storage_file::AsyncFilePlayersDb, world_storage::AsyncWorldObjectStore};
    use dayz_world::{
        CreatureKind,
        entity::{EntityKind, NetworkObjectSpec},
        replication_wire::{
            INPUT_UDT_MELEE_TARGET, NetworkInputChunk, NetworkInputData, ReplicationMessage,
            UpdateNetworkInputActionsMsg,
        },
        wire_codec::ParamsWriter,
    };

    let root = diagnostic_report_case();
    let persistence_dir = root.join("storage_1");
    let mpmissions = root.join("mpmissions");
    std::fs::create_dir_all(&persistence_dir).unwrap();
    std::fs::create_dir_all(mpmissions.join("dayzOffline.chernarusplus")).unwrap();
    let cfg = DedicatedServerConfig::from_raw_texts(
        "hostname=\"MeleeDpnidRegression\"; maxPlayers=4; verifySignatures=0; class Missions { class DayZ { template=\"dayzOffline.chernarusplus\"; }; };",
        DedicatedCliArgs {
            persistence_dir: Some(persistence_dir.clone()),
            ..Default::default()
        },
        &mpmissions,
        "<types/>",
        FALLBACK_CHERNARUS_SPAWN_XML,
    )
    .unwrap()
    .with_ops_configs(
        MessagesConfig::default(),
        None,
        BeServerConfig::default(),
        None,
        AccessControlLists::default(),
        None,
        None,
    )
    .unwrap();
    let players_db = AsyncFilePlayersDb::open(&persistence_dir).unwrap();
    let world_store = AsyncWorldObjectStore::open(&persistence_dir).unwrap();
    let mut coord = super::stage4::Stage4Coordinator::from_dedicated_config_live(
        &cfg,
        Some(&root),
        players_db,
        world_store,
        false,
    );
    let zmb2_pos = [6500.0f32, 10.0, 6500.0];
    let _pad_net = coord
        .world_runtime
        .spawn_world_object(
            NetworkObjectSpec {
                kind: EntityKind::Item,
                shape: "Apple".to_owned(),
                position: [0.0, 0.0, 0.0],
                ..Default::default()
            },
            coord.elapsed_ms(),
        )
        .unwrap();
    let zmb2_id = coord
        .creature_ai
        .spawn_agent(
            CreatureKind::Infected,
            "ZmbM_CitizenASkinny_Blue",
            zmb2_pos,
            10.0,
            coord.terrain.as_ref(),
        )
        .unwrap();
    let zmb2_net = coord
        .world_runtime
        .spawn_world_object(
            NetworkObjectSpec {
                kind: EntityKind::DayZCreature,
                shape: "ZmbM_CitizenASkinny_Blue".to_owned(),
                position: zmb2_pos,
                ..Default::default()
            },
            coord.elapsed_ms(),
        )
        .unwrap();
    let zmb2_oid = coord.world_runtime.registry().get(zmb2_net).unwrap().object_id;
    coord.creature_ai.bind_net_id(zmb2_id, zmb2_net);
    coord.creature_by_net_id.insert(zmb2_net, zmb2_id);
    coord.creature_by_object_id.insert(zmb2_oid, zmb2_id);
    coord.creature_bindings.insert(zmb2_id, (zmb2_net, zmb2_oid));

    let journal = Rc::new(RefCell::new(Vec::new()));
    let (_server_addr, mut input, _sp, _tx_log, peers) =
        spawn_paired_multi_peers(2, 37810, &mut coord, &journal);

    for sess in coord.sessions.values_mut() {
        sess.spawn_protected_until_ms = 0;
    }

    let p0_dpnid = zmb2_oid as i32;
    coord.sessions.get_mut(&peers[0].session).unwrap().dpnid = p0_dpnid;
    let p0_oid = coord.sessions[&peers[0].session].world_object_id.unwrap();
    assert_eq!(u64::from(p0_dpnid as u32), zmb2_oid);
    assert_ne!(p0_oid, zmb2_oid);

    let p0_pos = [zmb2_pos[0] - 1.1, zmb2_pos[1], zmb2_pos[2]];
    if let Some(s0) = coord.sessions.get_mut(&peers[0].session) {
        s0.spawn_pos = p0_pos;
        s0.spawn_yaw = std::f32::consts::FRAC_PI_2;
    }
    if let Some(sim0) = coord.enforce_mission.player_sim_mut(&peers[0].uid) {
        sim0.position = dayz_enforce::mission_server::Vec3::new(p0_pos[0], p0_pos[1], p0_pos[2]);
        sim0.yaw = std::f32::consts::FRAC_PI_2;
    }
    let _ = coord.world_runtime.update_player_state(
        peers[0].dpnid as u32,
        p0_pos,
        std::f32::consts::FRAC_PI_2,
        0,
        coord.elapsed_ms(),
    );

    let send_melee = |coord: &mut super::stage4::Stage4Coordinator,
                      input: &mut ServerInputRuntime<_, _, _, _>,
                      ts: u32,
                      target_oid: u64,
                      hit_pos: [f32; 3]| {
        let mut pw = ParamsWriter::with_capacity(32);
        pw.write_int(INPUT_UDT_MELEE_TARGET);
        pw.write_network_id(target_oid);
        let mut vec_pw = ParamsWriter::with_capacity(16);
        vec_pw.write_vec3(hit_pos).unwrap();
        let mut raw = pw.into_bytes();
        raw.push(0x83);
        raw.extend_from_slice(&vec_pw.into_bytes());
        let mut tail = ParamsWriter::with_capacity(8);
        tail.write_int(0);
        tail.write_int(0);
        raw.extend_from_slice(&tail.into_bytes());
        let pkt = ReplicationMessage::UpdateNetworkInputActions(UpdateNetworkInputActionsMsg {
            input_data: NetworkInputData {
                frame_or_timestamp: ts,
                chunks: vec![NetworkInputChunk {
                    chunk_id: 0,
                    bit_010: Some(vec![raw]),
                    ..Default::default()
                }],
            },
            latest_move: Vec::new(),
        })
        .encode_framed()
        .unwrap();
        coord.handle_game_message(input, peers[0].session, peers[0].source, &pkt, &journal);
    };

    // Regression 1a: dpnid == 2 hitting target_oid == 2 must succeed (not false SelfHit).
    let zmb2_hp0 = coord.creature_ai.agent(zmb2_id).unwrap().health;
    send_melee(&mut coord, &mut input, 10, zmb2_oid, zmb2_pos);
    assert_eq!(coord.combat_hits_validated, 1);
    assert_eq!(coord.combat_anticheat_denials, 0);
    assert!(
        coord.creature_ai.agent(zmb2_id).unwrap().health < zmb2_hp0,
        "melee hit with dpnid==target_oid==2 must apply damage instead of false SelfHit"
    );

    // Move peer 1 and zmb2 out of melee range before testing untargeted cone directionality.
    let far_pos = [p0_pos[0], p0_pos[1], p0_pos[2] + 20.0];
    if let Some(s1) = coord.sessions.get_mut(&peers[1].session) {
        s1.spawn_pos = far_pos;
    }
    let _ = coord
        .world_runtime
        .update_player_state(peers[1].dpnid as u32, far_pos, 0.0, 0, coord.elapsed_ms());
    let _ = coord.creature_ai.apply_damage(zmb2_id, 9999.0);

    // Move player 0 to a clear coordinate (100m away from zmb2) before testing untargeted cone directionality.
    let cone_origin = [p0_pos[0] + 100.0, p0_pos[1], p0_pos[2]];
    if let Some(s0) = coord.sessions.get_mut(&peers[0].session) {
        s0.spawn_pos = cone_origin;
        s0.spawn_yaw = std::f32::consts::FRAC_PI_2;
    }
    if let Some(sim0) = coord.enforce_mission.player_sim_mut(&peers[0].uid) {
        sim0.position =
            dayz_enforce::mission_server::Vec3::new(cone_origin[0], cone_origin[1], cone_origin[2]);
        sim0.yaw = std::f32::consts::FRAC_PI_2;
    }
    let _ = coord.world_runtime.update_player_state(
        u32::try_from(p0_dpnid).unwrap_or(1),
        cone_origin,
        std::f32::consts::FRAC_PI_2,
        0,
        coord.elapsed_ms(),
    );
    let front_pos = [cone_origin[0] + 1.1, cone_origin[1], cone_origin[2]];
    let back_pos = [cone_origin[0] - 1.1, cone_origin[1], cone_origin[2]];
    let front_zmb = coord
        .creature_ai
        .spawn_agent(
            CreatureKind::Infected,
            "ZmbM_CitizenASkinny_Blue",
            front_pos,
            10.0,
            coord.terrain.as_ref(),
        )
        .unwrap();
    let front_net = coord
        .world_runtime
        .spawn_world_object(
            NetworkObjectSpec {
                kind: EntityKind::DayZCreature,
                shape: "ZmbM_CitizenASkinny_Blue".to_owned(),
                position: front_pos,
                ..Default::default()
            },
            coord.elapsed_ms(),
        )
        .unwrap();
    let front_oid = coord.world_runtime.registry().get(front_net).unwrap().object_id;
    coord.creature_ai.bind_net_id(front_zmb, front_net);
    coord.creature_by_net_id.insert(front_net, front_zmb);
    coord.creature_by_object_id.insert(front_oid, front_zmb);
    coord.creature_bindings.insert(front_zmb, (front_net, front_oid));

    let back_zmb = coord
        .creature_ai
        .spawn_agent(
            CreatureKind::Infected,
            "ZmbM_CitizenASkinny_Blue",
            back_pos,
            10.0,
            coord.terrain.as_ref(),
        )
        .unwrap();
    let back_net = coord
        .world_runtime
        .spawn_world_object(
            NetworkObjectSpec {
                kind: EntityKind::DayZCreature,
                shape: "ZmbM_CitizenASkinny_Blue".to_owned(),
                position: back_pos,
                ..Default::default()
            },
            coord.elapsed_ms(),
        )
        .unwrap();
    let back_oid = coord.world_runtime.registry().get(back_net).unwrap().object_id;
    coord.creature_ai.bind_net_id(back_zmb, back_net);
    coord.creature_by_net_id.insert(back_net, back_zmb);
    coord.creature_by_object_id.insert(back_oid, back_zmb);
    coord.creature_bindings.insert(back_zmb, (back_net, back_oid));

    let front_hp0 = coord.creature_ai.agent(front_zmb).unwrap().health;
    let back_hp0 = coord.creature_ai.agent(back_zmb).unwrap().health;
    send_melee(&mut coord, &mut input, 20, 0, [0.0, 0.0, 0.0]);
    assert_eq!(coord.combat_hits_validated, 2);
    assert!(
        coord.creature_ai.agent(front_zmb).unwrap().health < front_hp0,
        "untargeted melee must hit forward along [+sin_y, 0, cos_y]"
    );
    assert_eq!(
        coord.creature_ai.agent(back_zmb).unwrap().health,
        back_hp0,
        "creature behind player along [-sin_y, 0, cos_y] must not be hit"
    );
}

#[test]
fn stage4_building_floor_standing_turning_without_latest_move_pos_preserves_height() {
    use dayz_config::{
        admin_lists::{AccessControlLists, BeServerConfig},
        beta_config::DedicatedServerConfig,
        cli_compat::DedicatedCliArgs,
        messages_xml::MessagesConfig,
    };
    use dayz_enforce::{storage_file::AsyncFilePlayersDb, world_storage::AsyncWorldObjectStore};
    use dayz_world::{
        replication_wire::{
            InputU8Sample, NetworkInputChunk, NetworkInputData, ReplicationMessage,
            UpdateNetworkInputActionsMsg, decode_message_packet,
        },
        wire_codec::UA_AIM_LEFT,
    };

    let root = diagnostic_report_case();
    let persistence_dir = root.join("storage_1");
    let mpmissions = root.join("mpmissions");
    std::fs::create_dir_all(&persistence_dir).unwrap();
    std::fs::create_dir_all(mpmissions.join("dayzOffline.chernarusplus")).unwrap();
    let cfg = DedicatedServerConfig::from_raw_texts(
        "hostname=\"BuildingFloorRegression\"; maxPlayers=4; verifySignatures=0; class Missions { class DayZ { template=\"dayzOffline.chernarusplus\"; }; };",
        DedicatedCliArgs {
            persistence_dir: Some(persistence_dir.clone()),
            ..Default::default()
        },
        &mpmissions,
        "<types/>",
        FALLBACK_CHERNARUS_SPAWN_XML,
    )
    .unwrap()
    .with_ops_configs(
        MessagesConfig::default(),
        None,
        BeServerConfig::default(),
        None,
        AccessControlLists::default(),
        None,
        None,
    )
    .unwrap();
    let players_db = AsyncFilePlayersDb::open(&persistence_dir).unwrap();
    let world_store = AsyncWorldObjectStore::open(&persistence_dir).unwrap();
    let mut coord = super::stage4::Stage4Coordinator::from_dedicated_config_live(
        &cfg,
        Some(&root),
        players_db,
        world_store,
        true,
    );
    let journal = Rc::new(RefCell::new(Vec::new()));
    let (server_addr, mut input, _sp, tx_log, mut peers) =
        spawn_paired_multi_peers(1, 37820, &mut coord, &journal);
    let mut dec = vec![0u8; 4096];

    let ground_pos = coord.sessions[&peers[0].session].spawn_pos;
    let upper_pos = [ground_pos[0], ground_pos[1] + 6.5, ground_pos[2]];
    let dpnid_u64 = u64::from(peers[0].dpnid.max(1) as u32);
    coord.movement_validator.register_player(dpnid_u64, upper_pos);
    if let Some(sess) = coord.sessions.get_mut(&peers[0].session) {
        sess.spawn_pos = upper_pos;
    }
    if let Some(sim) = coord.enforce_mission.player_sim_mut(&peers[0].uid) {
        sim.position = dayz_enforce::mission_server::Vec3::new(upper_pos[0], upper_pos[1], upper_pos[2]);
    }
    let _ = coord
        .world_runtime
        .update_player_state(peers[0].dpnid.max(1) as u32, upper_pos, 0.0, 0, coord.elapsed_ms());

    let tx_before = tx_log.borrow().len();
    let journal_before = journal.borrow().len();
    for tick in 0..20u32 {
        let pkt = ReplicationMessage::UpdateNetworkInputActions(UpdateNetworkInputActionsMsg {
            input_data: NetworkInputData {
                frame_or_timestamp: 500 + tick * 50,
                chunks: vec![NetworkInputChunk {
                    chunk_id: 0,
                    bit_001: Some(vec![InputU8Sample::from_unit_f32(UA_AIM_LEFT as i32, 0.25)]),
                    bit_400: None,
                    ..Default::default()
                }],
            },
            latest_move: Vec::new(),
        })
        .encode_framed()
        .unwrap();
        coord.started_at -= std::time::Duration::from_millis(50);
        coord.handle_game_message(&mut input, peers[0].session, peers[0].source, &pkt, &journal);
    }

    assert!(
        coord.sessions[&peers[0].session].spawn_pos[1] >= upper_pos[1] - 0.1,
        "upper-floor spawn_pos.y {} snapped down from {}",
        coord.sessions[&peers[0].session].spawn_pos[1],
        upper_pos[1]
    );
    assert!(
        coord.enforce_mission.player_sim(&peers[0].uid).unwrap().position.y >= upper_pos[1] - 0.1,
        "upper-floor sim.position.y dropped"
    );
    for ev in &journal.borrow()[journal_before..] {
        assert_ne!(ev.stage, "anticheat_movement_clamped");
    }
    for (dest, wire) in &tx_log.borrow()[tx_before..] {
        if *dest != peers[0].source {
            continue;
        }
        let mut used = dec.len() as u64;
        if peers[0]
            .client
            .receive_local(server_addr, wire, &mut dec, &mut used)
            .is_ok()
            && let Ok(msgs) = decode_message_packet(&dec[24..used as usize])
        {
            for msg in msgs {
                assert!(
                    !matches!(msg, ReplicationMessage::BacktrackingStateDayZPlayer(_)),
                    "building-floor standing/turning must not trigger BacktrackingStateDayZPlayer"
                );
            }
        }
    }
}

#[test]
fn stage4_remote_update_dayz_player_empty_remotes_and_create_weapon_fsm_state() {
    use dayz_config::{
        admin_lists::{AccessControlLists, BeServerConfig},
        beta_config::DedicatedServerConfig,
        cli_compat::DedicatedCliArgs,
        messages_xml::MessagesConfig,
    };
    use dayz_enforce::{storage_file::AsyncFilePlayersDb, world_storage::AsyncWorldObjectStore};
    use dayz_world::{
        entity::{EntityKind, NetworkObjectSpec},
        replication_wire::{ReplicationMessage, decode_message_packet},
    };

    let root = diagnostic_report_case();
    let persistence_dir = root.join("storage_1");
    let mpmissions = root.join("mpmissions");
    std::fs::create_dir_all(&persistence_dir).unwrap();
    std::fs::create_dir_all(mpmissions.join("dayzOffline.chernarusplus")).unwrap();
    let cfg = DedicatedServerConfig::from_raw_texts(
        "hostname=\"RemotePlayerWeaponRegression\"; maxPlayers=4; verifySignatures=0; class Missions { class DayZ { template=\"dayzOffline.chernarusplus\"; }; };",
        DedicatedCliArgs {
            persistence_dir: Some(persistence_dir.clone()),
            ..Default::default()
        },
        &mpmissions,
        "<types/>",
        FALLBACK_CHERNARUS_SPAWN_XML,
    )
    .unwrap()
    .with_ops_configs(
        MessagesConfig::default(),
        None,
        BeServerConfig::default(),
        None,
        AccessControlLists::default(),
        None,
        None,
    )
    .unwrap();
    let players_db = AsyncFilePlayersDb::open(&persistence_dir).unwrap();
    let world_store = AsyncWorldObjectStore::open(&persistence_dir).unwrap();
    let mut coord = super::stage4::Stage4Coordinator::from_dedicated_config_live(
        &cfg,
        Some(&root),
        players_db,
        world_store,
        false,
    );
    let journal = Rc::new(RefCell::new(Vec::new()));
    let (server_addr, mut input, _sp, tx_log, mut peers) =
        spawn_paired_multi_peers(2, 37830, &mut coord, &journal);
    let mut dec = vec![0u8; 4096];

    let p0_pos = coord.sessions[&peers[0].session].spawn_pos;
    let p1_oid = coord.sessions[&peers[1].session].world_object_id.unwrap();
    let akm_net = coord
        .world_runtime
        .spawn_world_object(
            NetworkObjectSpec {
                kind: EntityKind::Item,
                shape: "AKM".to_owned(),
                position: [p0_pos[0] + 1.0, p0_pos[1], p0_pos[2]],
                ..Default::default()
            },
            coord.elapsed_ms(),
        )
        .unwrap();
    let akm_oid = coord.world_runtime.registry().get(akm_net).unwrap().object_id;

    // Flush deferred BubbleEnter creations (1/5 per tick), then mark peer 1 dirty for UpdateDayZPlayer(53).
    let tx_before = tx_log.borrow().len();
    for _ in 0..10 {
        coord.started_at -= std::time::Duration::from_millis(100);
        coord.force_replication_refresh = true;
        coord.tick_world(&mut input, 100, &journal);
    }
    let p1_next = [p0_pos[0] + 0.5, p0_pos[1], p0_pos[2] + 0.5];
    let _ = coord.world_runtime.update_player_state(
        peers[1].dpnid.max(1) as u32,
        p1_next,
        0.2,
        0,
        coord.elapsed_ms() + 10,
    );
    coord.started_at -= std::time::Duration::from_millis(100);
    coord.tick_world(&mut input, 100, &journal);

    let mut saw_create_akm = false;
    let mut saw_update_p1 = false;
    let mut diag = Vec::new();
    for (dest, wire) in &tx_log.borrow()[tx_before..] {
        if *dest != peers[0].source {
            continue;
        }
        let mut used = dec.len() as u64;
        match peers[0]
            .client
            .receive_local(server_addr, wire, &mut dec, &mut used)
        {
            Ok(_) => match decode_message_packet(&dec[24..used as usize]) {
                Ok(msgs) => {
                    for msg in msgs {
                        match msg {
                            ReplicationMessage::CreateWeapon(cw) => {
                                diag.push(format!("CreateWeapon({})", cw.vehicle.object_id));
                                if cw.vehicle.object_id == akm_oid {
                                    saw_create_akm = true;
                                    assert_eq!(
                                        cw.fsm_state.as_deref(),
                                        Some(&[0x00u8][..]),
                                        "CreateWeapon must include default WeaponFSM state [0x00]"
                                    );
                                    assert_eq!(cw.current_muzzle, Some(0));
                                    assert_eq!(
                                        cw.muzzles.as_deref(),
                                        Some(&[vec![0x00u8, 0x00u8]][..]),
                                        "CreateWeapon default_empty_muzzle must be 2 bytes [0x00, 0x00]"
                                    );
                                }
                            }
                            ReplicationMessage::UpdateDayZPlayer(upd) => {
                                diag.push(format!("UpdateDayZPlayer({})", upd.object_id));
                                if upd.object_id == p1_oid {
                                    saw_update_p1 = true;
                                    let state = upd
                                        .update_state
                                        .as_deref()
                                        .expect("remote UpdateDayZPlayer must carry update_state");
                                    assert_eq!(
                                        state.len(),
                                        2 + dayz_world::wire_codec::PLAYER_UPDATE_STATE_BYTES,
                                        "UpdateDayZPlayer update_state must be 20 bytes ([0x12, 0x00] + 18B)"
                                    );
                                    assert!(state.starts_with(&[
                                        dayz_world::wire_codec::PLAYER_UPDATE_STATE_BYTES as u8,
                                        0x00,
                                    ]));
                                    assert!(dayz_world::wire_codec::decode_dayz_player_update_state(state).is_ok());
                                    assert_eq!(
                                        upd.input_for_remotes.as_deref(),
                                        Some(&[][..]),
                                        "remote UpdateDayZPlayer must send empty input_for_remotes"
                                    );
                                }
                            }
                            other => diag.push(format!("Other({:?})", core::mem::discriminant(&other))),
                        }
                    }
                }
                Err(e) => diag.push(format!("decode_err={e:?} len={used}")),
            },
            Err(e) => diag.push(format!("rx_err={e:?} wire_len={}", wire.len())),
        }
    }
    assert!(saw_create_akm, "peer 0 must receive CreateWeapon(43) for AKM (akm_oid={akm_oid}, diag={diag:?})");
    assert!(saw_update_p1, "peer 0 must receive UpdateDayZPlayer(53) for peer 1 (p1_oid={p1_oid}, diag={diag:?})");
}

#[test]
fn stage4_pre_playing_suppresses_backtracking_and_network_movement_until_playing() {
    use dayz_config::{
        admin_lists::{AccessControlLists, BeServerConfig},
        beta_config::DedicatedServerConfig,
        cli_compat::DedicatedCliArgs,
        messages_xml::MessagesConfig,
    };
    use dayz_enforce::{storage_file::AsyncFilePlayersDb, world_storage::AsyncWorldObjectStore};
    use dayz_world::{
        replication_wire::{
            InputU8Sample, NetworkInputChunk, NetworkInputData, ReplicationMessage,
            UpdateDayZPlayerMsg, UpdateNetworkInputActionsMsg, decode_message_packet,
        },
        wire_codec::{UA_AIM_LEFT, encode_dayz_player_update_state_array, encode_latest_move_pos},
    };

    let root = diagnostic_report_case();
    let persistence_dir = root.join("storage_1");
    let mpmissions = root.join("mpmissions");
    std::fs::create_dir_all(&persistence_dir).unwrap();
    std::fs::create_dir_all(mpmissions.join("dayzOffline.chernarusplus")).unwrap();
    let cfg = DedicatedServerConfig::from_raw_texts(
        "hostname=\"PrePlayingGate\"; maxPlayers=4; verifySignatures=0; class Missions { class DayZ { template=\"dayzOffline.chernarusplus\"; }; };",
        DedicatedCliArgs {
            persistence_dir: Some(persistence_dir.clone()),
            ..Default::default()
        },
        &mpmissions,
        "<types/>",
        FALLBACK_CHERNARUS_SPAWN_XML,
    )
    .unwrap()
    .with_ops_configs(
        MessagesConfig::default(),
        None,
        BeServerConfig::default(),
        None,
        AccessControlLists::default(),
        None,
        None,
    )
    .unwrap();
    let players_db = AsyncFilePlayersDb::open(&persistence_dir).unwrap();
    let world_store = AsyncWorldObjectStore::open(&persistence_dir).unwrap();
    let mut coord = super::stage4::Stage4Coordinator::from_dedicated_config_live(
        &cfg,
        Some(&root),
        players_db,
        world_store,
        true,
    );
    let journal = Rc::new(RefCell::new(Vec::new()));
    let (server_addr, mut input, _sp, tx_log, mut peers) =
        spawn_paired_multi_peers(2, 37840, &mut coord, &journal);
    let mut dec = vec![0u8; 4096];

    let p0_oid = coord.sessions[&peers[0].session].world_object_id.unwrap();
    let p0_pos = coord.sessions[&peers[0].session].spawn_pos;

    let drain_assert_no_reconcile =
        |tx_from: usize,
         peer: &mut PairedMultiPeer,
         dec_buf: &mut [u8],
         forbid_network_movement: bool,
         ctx: &str| {
            for (dest, wire) in &tx_log.borrow()[tx_from..] {
                if *dest != peer.source {
                    continue;
                }
                let mut used = dec_buf.len() as u64;
                if peer
                    .client
                    .receive_local(server_addr, wire, dec_buf, &mut used)
                    .is_ok()
                    && let Ok(msgs) = decode_message_packet(&dec_buf[24..used as usize])
                {
                    for msg in msgs {
                        assert!(
                            !matches!(msg, ReplicationMessage::BacktrackingStateDayZPlayer(_)),
                            "{ctx}: must suppress BacktrackingStateDayZPlayer(54), saw {msg:?}"
                        );
                        if forbid_network_movement {
                            assert!(
                                !matches!(msg, ReplicationMessage::NetworkMovement(_)),
                                "{ctx}: must suppress NetworkMovement(31), saw {msg:?}"
                            );
                        }
                    }
                }
            }
        };

    // 1. While client_state == 8 (< NCS_PLAYING = 9), unclamped/clamped UpdateNetworkInputActions(9)
    //    and clamped UpdateDayZPlayer(53) must suppress both NetworkMovement(31) and BacktrackingStateDayZPlayer(54).
    coord.sessions.get_mut(&peers[0].session).unwrap().client_state = 8;
    let tx_pre9 = tx_log.borrow().len();
    let unclamped_pkt =
        ReplicationMessage::UpdateNetworkInputActions(UpdateNetworkInputActionsMsg {
            input_data: NetworkInputData {
                frame_or_timestamp: 100,
                chunks: vec![NetworkInputChunk {
                    chunk_id: 0,
                    bit_001: Some(vec![InputU8Sample::from_unit_f32(UA_AIM_LEFT as i32, 0.1)]),
                    ..Default::default()
                }],
            },
            latest_move: Vec::new(),
        })
        .encode_framed()
        .unwrap();
    coord.started_at -= std::time::Duration::from_millis(60);
    coord.handle_game_message(&mut input, peers[0].session, peers[0].source, &unclamped_pkt, &journal);

    let clamped_input_pkt =
        ReplicationMessage::UpdateNetworkInputActions(UpdateNetworkInputActionsMsg {
            input_data: NetworkInputData {
                frame_or_timestamp: 200,
                chunks: vec![NetworkInputChunk {
                    chunk_id: 0,
                    bit_001: Some(vec![InputU8Sample::from_unit_f32(UA_AIM_LEFT as i32, 0.1)]),
                    ..Default::default()
                }],
            },
            latest_move: encode_latest_move_pos(Some([p0_pos[0] + 10.0, p0_pos[1], p0_pos[2]])),
        })
        .encode_framed()
        .unwrap();
    coord.started_at -= std::time::Duration::from_millis(600);
    coord.handle_game_message(
        &mut input,
        peers[0].session,
        peers[0].source,
        &clamped_input_pkt,
        &journal,
    );

    let cur_pos = coord.sessions[&peers[0].session].spawn_pos;
    let clamped_upd_state = encode_dayz_player_update_state_array(
        [cur_pos[0] + 6.0, cur_pos[1], cur_pos[2]],
        [0.0, 0.0, 0.0, 1.0],
    );
    let clamped_upd_pkt = ReplicationMessage::UpdateDayZPlayer(UpdateDayZPlayerMsg {
        object_id: p0_oid,
        update_state: Some(clamped_upd_state.to_vec()),
        input_for_remotes: None,
    })
    .encode_framed()
    .unwrap();
    coord.started_at -= std::time::Duration::from_millis(50);
    coord.handle_game_message(
        &mut input,
        peers[0].session,
        peers[0].source,
        &clamped_upd_pkt,
        &journal,
    );
    drain_assert_no_reconcile(tx_pre9, &mut peers[0], &mut dec, true, "client_state == 8");

    // 2. At client_state == 9 (NCS_PLAYING):
    //    - with per-session sess.inputs_received < 2 (0 -> 1 on this message), BacktrackingStateDayZPlayer(54) is suppressed
    //    - with !on_connect_sent (even when sess.inputs_received >= 2), BacktrackingStateDayZPlayer(54) is suppressed
    {
        let sess0 = coord.sessions.get_mut(&peers[0].session).unwrap();
        sess0.client_state = 9;
        sess0.on_connect_sent = true;
        sess0.inputs_received = 0;
    }
    let tx_pre_inputs = tx_log.borrow().len();
    let cur_pos_a = coord.sessions[&peers[0].session].spawn_pos;
    let clamped_first_pkt =
        ReplicationMessage::UpdateNetworkInputActions(UpdateNetworkInputActionsMsg {
            input_data: NetworkInputData {
                frame_or_timestamp: 250,
                chunks: vec![NetworkInputChunk {
                    chunk_id: 0,
                    bit_001: Some(vec![InputU8Sample::from_unit_f32(UA_AIM_LEFT as i32, 0.1)]),
                    ..Default::default()
                }],
            },
            latest_move: encode_latest_move_pos(Some([cur_pos_a[0] + 10.0, cur_pos_a[1], cur_pos_a[2]])),
        })
        .encode_framed()
        .unwrap();
    coord.started_at -= std::time::Duration::from_millis(600);
    coord.handle_game_message(
        &mut input,
        peers[0].session,
        peers[0].source,
        &clamped_first_pkt,
        &journal,
    );
    assert_eq!(coord.sessions[&peers[0].session].inputs_received, 1);
    drain_assert_no_reconcile(tx_pre_inputs, &mut peers[0], &mut dec, false, "sess.inputs_received < 2");

    {
        let sess0 = coord.sessions.get_mut(&peers[0].session).unwrap();
        sess0.on_connect_sent = false;
        sess0.inputs_received = 2;
    }
    let tx_no_onconnect = tx_log.borrow().len();
    let cur_pos_b = coord.sessions[&peers[0].session].spawn_pos;
    let clamped_no_oc_pkt =
        ReplicationMessage::UpdateNetworkInputActions(UpdateNetworkInputActionsMsg {
            input_data: NetworkInputData {
                frame_or_timestamp: 280,
                chunks: vec![NetworkInputChunk {
                    chunk_id: 0,
                    bit_001: Some(vec![InputU8Sample::from_unit_f32(UA_AIM_LEFT as i32, 0.1)]),
                    ..Default::default()
                }],
            },
            latest_move: encode_latest_move_pos(Some([cur_pos_b[0] + 10.0, cur_pos_b[1], cur_pos_b[2]])),
        })
        .encode_framed()
        .unwrap();
    coord.started_at -= std::time::Duration::from_millis(600);
    coord.handle_game_message(
        &mut input,
        peers[0].session,
        peers[0].source,
        &clamped_no_oc_pkt,
        &journal,
    );
    drain_assert_no_reconcile(tx_no_onconnect, &mut peers[0], &mut dec, false, "!on_connect_sent");

    // 3. Once client_state == 9, on_connect_sent == true, and sess.inputs_received >= 2,
    //    NetworkMovement(31) (unclamped) and BacktrackingStateDayZPlayer(54) (clamped) emit normally.
    coord.sessions.get_mut(&peers[0].session).unwrap().on_connect_sent = true;
    let tx_playing = tx_log.borrow().len();

    let ack_pkt = ReplicationMessage::UpdateNetworkInputActions(UpdateNetworkInputActionsMsg {
        input_data: NetworkInputData {
            frame_or_timestamp: 300,
            chunks: vec![NetworkInputChunk {
                chunk_id: 0,
                bit_001: Some(vec![InputU8Sample::from_unit_f32(UA_AIM_LEFT as i32, 0.1)]),
                ..Default::default()
            }],
        },
        latest_move: Vec::new(),
    })
    .encode_framed()
    .unwrap();
    coord.started_at -= std::time::Duration::from_millis(100);
    coord.handle_game_message(&mut input, peers[0].session, peers[0].source, &ack_pkt, &journal);

    let cur_pos2 = coord.sessions[&peers[0].session].spawn_pos;
    let bt_pkt = ReplicationMessage::UpdateNetworkInputActions(UpdateNetworkInputActionsMsg {
        input_data: NetworkInputData {
            frame_or_timestamp: 400,
            chunks: vec![NetworkInputChunk {
                chunk_id: 0,
                bit_001: Some(vec![InputU8Sample::from_unit_f32(UA_AIM_LEFT as i32, 0.1)]),
                ..Default::default()
            }],
        },
        latest_move: encode_latest_move_pos(Some([cur_pos2[0] + 10.0, cur_pos2[1], cur_pos2[2]])),
    })
    .encode_framed()
    .unwrap();
    coord.started_at -= std::time::Duration::from_millis(600);
    coord.handle_game_message(&mut input, peers[0].session, peers[0].source, &bt_pkt, &journal);

    let mut saw_network_movement = false;
    let mut saw_backtracking = false;
    for (dest, wire) in &tx_log.borrow()[tx_playing..] {
        if *dest != peers[0].source {
            continue;
        }
        let mut used = dec.len() as u64;
        if peers[0]
            .client
            .receive_local(server_addr, wire, &mut dec, &mut used)
            .is_ok()
            && let Ok(msgs) = decode_message_packet(&dec[24..used as usize])
        {
            for msg in msgs {
                match msg {
                    ReplicationMessage::NetworkMovement(_) => saw_network_movement = true,
                    ReplicationMessage::BacktrackingStateDayZPlayer(_) => saw_backtracking = true,
                    _ => {}
                }
            }
        }
    }
    assert!(saw_network_movement, "client_state == 9 must emit NetworkMovement(31) on unclamped input");
    assert!(saw_backtracking, "client_state == 9 + on_connect_sent + sess.inputs_received >= 2 must emit BacktrackingStateDayZPlayer(54) on clamped input");

    // 4. Multi-session isolation: Peer 1 joining after Peer 0 already has coord.inputs_received >= 2
    //    must STILL suppress BacktrackingStateDayZPlayer(54) until Peer 1's own sess.inputs_received >= 2.
    assert!(coord.inputs_received >= 2);
    {
        let sess1 = coord.sessions.get_mut(&peers[1].session).unwrap();
        sess1.client_state = 9;
        sess1.on_connect_sent = true;
        sess1.inputs_received = 0;
    }
    let tx_p1_first = tx_log.borrow().len();
    let p1_pos0 = coord.sessions[&peers[1].session].spawn_pos;
    let p1_pkt1 = ReplicationMessage::UpdateNetworkInputActions(UpdateNetworkInputActionsMsg {
        input_data: NetworkInputData {
            frame_or_timestamp: 100,
            chunks: vec![NetworkInputChunk {
                chunk_id: 0,
                bit_001: Some(vec![InputU8Sample::from_unit_f32(UA_AIM_LEFT as i32, 0.1)]),
                ..Default::default()
            }],
        },
        latest_move: encode_latest_move_pos(Some([p1_pos0[0] + 10.0, p1_pos0[1], p1_pos0[2]])),
    })
    .encode_framed()
    .unwrap();
    coord.started_at -= std::time::Duration::from_millis(600);
    coord.handle_game_message(&mut input, peers[1].session, peers[1].source, &p1_pkt1, &journal);
    assert_eq!(coord.sessions[&peers[1].session].inputs_received, 1);
    drain_assert_no_reconcile(tx_p1_first, &mut peers[1], &mut dec, false, "peer1 first input (sess.inputs_received=1)");

    let tx_p1_second = tx_log.borrow().len();
    let p1_pos1 = coord.sessions[&peers[1].session].spawn_pos;
    let p1_pkt2 = ReplicationMessage::UpdateNetworkInputActions(UpdateNetworkInputActionsMsg {
        input_data: NetworkInputData {
            frame_or_timestamp: 200,
            chunks: vec![NetworkInputChunk {
                chunk_id: 0,
                bit_001: Some(vec![InputU8Sample::from_unit_f32(UA_AIM_LEFT as i32, 0.1)]),
                ..Default::default()
            }],
        },
        latest_move: encode_latest_move_pos(Some([p1_pos1[0] + 10.0, p1_pos1[1], p1_pos1[2]])),
    })
    .encode_framed()
    .unwrap();
    coord.started_at -= std::time::Duration::from_millis(600);
    coord.handle_game_message(&mut input, peers[1].session, peers[1].source, &p1_pkt2, &journal);
    assert_eq!(coord.sessions[&peers[1].session].inputs_received, 2);

    let mut p1_saw_backtracking = false;
    for (dest, wire) in &tx_log.borrow()[tx_p1_second..] {
        if *dest != peers[1].source {
            continue;
        }
        let mut used = dec.len() as u64;
        if peers[1]
            .client
            .receive_local(server_addr, wire, &mut dec, &mut used)
            .is_ok()
            && let Ok(msgs) = decode_message_packet(&dec[24..used as usize])
        {
            for msg in msgs {
                if matches!(msg, ReplicationMessage::BacktrackingStateDayZPlayer(_)) {
                    p1_saw_backtracking = true;
                }
            }
        }
    }
    assert!(p1_saw_backtracking, "peer1 second clamped input (sess.inputs_received == 2) must emit BacktrackingStateDayZPlayer(54)");
}

#[test]
fn stage4_pre_sim_ready_base_ts_zero_burst_and_origin_pos_do_not_poison_or_backtrack() {
    use dayz_config::{
        admin_lists::{AccessControlLists, BeServerConfig},
        beta_config::DedicatedServerConfig,
        cli_compat::DedicatedCliArgs,
        messages_xml::MessagesConfig,
    };
    use dayz_enforce::{storage_file::AsyncFilePlayersDb, world_storage::AsyncWorldObjectStore};
    use dayz_world::{
        replication_wire::{
            InputU8Sample, NetworkInputChunk, NetworkInputData, ReplicationMessage,
            UpdateNetworkInputActionsMsg, decode_message_packet,
        },
        wire_codec::{UA_AIM_LEFT, encode_latest_move_pos},
    };

    let root = diagnostic_report_case();
    let persistence_dir = root.join("storage_1");
    let mpmissions = root.join("mpmissions");
    std::fs::create_dir_all(&persistence_dir).unwrap();
    std::fs::create_dir_all(mpmissions.join("dayzOffline.chernarusplus")).unwrap();
    let cfg = DedicatedServerConfig::from_raw_texts(
        "hostname=\"PreSimReadyGate\"; maxPlayers=4; verifySignatures=0; class Missions { class DayZ { template=\"dayzOffline.chernarusplus\"; }; };",
        DedicatedCliArgs {
            persistence_dir: Some(persistence_dir.clone()),
            ..Default::default()
        },
        &mpmissions,
        "<types/>",
        FALLBACK_CHERNARUS_SPAWN_XML,
    )
    .unwrap()
    .with_ops_configs(
        MessagesConfig::default(),
        None,
        BeServerConfig::default(),
        None,
        AccessControlLists::default(),
        None,
        None,
    )
    .unwrap();
    let players_db = AsyncFilePlayersDb::open(&persistence_dir).unwrap();
    let world_store = AsyncWorldObjectStore::open(&persistence_dir).unwrap();
    let mut coord = super::stage4::Stage4Coordinator::from_dedicated_config_live(
        &cfg,
        Some(&root),
        players_db,
        world_store,
        true,
    );
    let journal = Rc::new(RefCell::new(Vec::new()));
    let (server_addr, mut input, _sp, tx_log, mut peers) =
        spawn_paired_multi_peers(2, 37850, &mut coord, &journal);
    let mut dec = vec![0u8; 4096];

    for (idx, p) in peers.iter().enumerate() {
        let base = [6500.0 + idx as f32 * 50.0, 18.25, 6500.0];
        let dpnid_u64 = u64::from(p.dpnid.max(1) as u32);
        coord.movement_validator.register_player(dpnid_u64, base);
        if let Some(sess) = coord.sessions.get_mut(&p.session) {
            sess.spawn_pos = base;
            sess.client_state = 9;
            sess.on_connect_sent = true;
            sess.inputs_received = 0;
            sess.client_sim_ready = false;
            sess.first_playing_input_ms = None;
            sess.first_playing_input_base_ts = None;
        }
        if let Some(sim) = coord.enforce_mission.player_sim_mut(&p.uid) {
            sim.position = dayz_enforce::mission_server::Vec3::new(base[0], base[1], base[2]);
        }
    }

    let p0_start_y = coord.sessions[&peers[0].session].spawn_pos[1];
    let p0_x = coord.sessions[&peers[0].session].spawn_pos[0];
    let p0_z = coord.sessions[&peers[0].session].spawn_pos[2];
    assert!((p0_start_y - 18.25).abs() < 1e-4);

    // 1. Pre-client_sim_ready base_ts=0..=9 burst carrying near-origin [0,0,0] / [0.2,0,0.2]
    //    and distant (> 50m) latest_move / bit_400 must NOT poison spawn_pos[1] and must NOT emit BacktrackingStateDayZPlayer(54).
    let tx_burst = tx_log.borrow().len();
    for ts in 0..=9u32 {
        let (b400, lmove) = if ts % 2 == 0 {
            (
                Some([0.0f32, 0.0, 0.0]),
                encode_latest_move_pos(Some([0.2, 0.0, 0.2])),
            )
        } else {
            (
                Some([p0_x + 120.0, 0.0, p0_z + 120.0]),
                encode_latest_move_pos(Some([p0_x + 120.0, 0.0, p0_z + 120.0])),
            )
        };
        let pkt = ReplicationMessage::UpdateNetworkInputActions(UpdateNetworkInputActionsMsg {
            input_data: NetworkInputData {
                frame_or_timestamp: ts,
                chunks: vec![NetworkInputChunk {
                    chunk_id: 0,
                    bit_001: Some(vec![InputU8Sample::from_unit_f32(UA_AIM_LEFT as i32, 0.05)]),
                    bit_400: b400,
                    ..Default::default()
                }],
            },
            latest_move: lmove,
        })
        .encode_framed()
        .unwrap();
        coord.started_at -= std::time::Duration::from_millis(10);
        coord.handle_game_message(&mut input, peers[0].session, peers[0].source, &pkt, &journal);
    }

    assert!(!coord.sessions[&peers[0].session].client_sim_ready);
    assert_eq!(coord.sessions[&peers[0].session].first_playing_input_base_ts, Some(0));
    assert!(
        (coord.sessions[&peers[0].session].spawn_pos[1] - p0_start_y).abs() < 0.25,
        "pre-sim-ready origin/distant coords poisoned spawn_pos.y: {} vs {}",
        coord.sessions[&peers[0].session].spawn_pos[1],
        p0_start_y
    );
    for (dest, wire) in &tx_log.borrow()[tx_burst..] {
        if *dest != peers[0].source {
            continue;
        }
        let mut used = dec.len() as u64;
        if peers[0]
            .client
            .receive_local(server_addr, wire, &mut dec, &mut used)
            .is_ok()
            && let Ok(msgs) = decode_message_packet(&dec[24..used as usize])
        {
            for msg in msgs {
                assert!(
                    !matches!(msg, ReplicationMessage::BacktrackingStateDayZPlayer(_)),
                    "pre-sim-ready base_ts=0..=9 burst must not emit BacktrackingStateDayZPlayer(54)"
                );
            }
        }
    }

    // 2. Once client_sim_ready is set by inbound bit_020 SyncJuncture echo while client_state >= 9 && on_connect_sent,
    //    genuine speed-clamped movement (+10m) emits BacktrackingStateDayZPlayer(54).
    let sj_pkt = ReplicationMessage::UpdateNetworkInputActions(UpdateNetworkInputActionsMsg {
        input_data: NetworkInputData {
            frame_or_timestamp: 10,
            chunks: vec![NetworkInputChunk {
                chunk_id: 0,
                bit_020: Some(vec![(23, vec![0x01])]),
                ..Default::default()
            }],
        },
        latest_move: Vec::new(),
    })
    .encode_framed()
    .unwrap();
    coord.started_at -= std::time::Duration::from_millis(20);
    coord.handle_game_message(&mut input, peers[0].session, peers[0].source, &sj_pkt, &journal);
    assert!(
        coord.sessions[&peers[0].session].client_sim_ready,
        "bit_020 SyncJuncture echo must mark client_sim_ready"
    );

    let tx_p0_ready = tx_log.borrow().len();
    let p0_cur = coord.sessions[&peers[0].session].spawn_pos;
    let p0_clamped = ReplicationMessage::UpdateNetworkInputActions(UpdateNetworkInputActionsMsg {
        input_data: NetworkInputData {
            frame_or_timestamp: 20,
            chunks: vec![NetworkInputChunk {
                chunk_id: 0,
                bit_001: Some(vec![InputU8Sample::from_unit_f32(UA_AIM_LEFT as i32, 0.05)]),
                ..Default::default()
            }],
        },
        latest_move: encode_latest_move_pos(Some([p0_cur[0] + 10.0, p0_cur[1], p0_cur[2]])),
    })
    .encode_framed()
    .unwrap();
    coord.started_at -= std::time::Duration::from_millis(600);
    coord.handle_game_message(&mut input, peers[0].session, peers[0].source, &p0_clamped, &journal);

    let mut p0_saw_bt = false;
    for (dest, wire) in &tx_log.borrow()[tx_p0_ready..] {
        if *dest != peers[0].source {
            continue;
        }
        let mut used = dec.len() as u64;
        if peers[0]
            .client
            .receive_local(server_addr, wire, &mut dec, &mut used)
            .is_ok()
            && let Ok(msgs) = decode_message_packet(&dec[24..used as usize])
        {
            for msg in msgs {
                if matches!(msg, ReplicationMessage::BacktrackingStateDayZPlayer(_)) {
                    p0_saw_bt = true;
                }
            }
        }
    }
    assert!(p0_saw_bt, "client_sim_ready == true must emit BacktrackingStateDayZPlayer(54) on speed-clamped move");

    // 3. Peer 1 without bit_020: base_ts=0 input keeps BacktrackingStateDayZPlayer suppressed before 1000ms,
    //    and once >= 1000ms elapses after base_ts=0, genuine speed-clamped movement emits BacktrackingStateDayZPlayer(54).
    let p1_start = coord.sessions[&peers[1].session].spawn_pos;
    let p1_init_pkt = ReplicationMessage::UpdateNetworkInputActions(UpdateNetworkInputActionsMsg {
        input_data: NetworkInputData {
            frame_or_timestamp: 0,
            chunks: vec![NetworkInputChunk {
                chunk_id: 0,
                bit_001: Some(vec![InputU8Sample::from_unit_f32(UA_AIM_LEFT as i32, 0.05)]),
                ..Default::default()
            }],
        },
        latest_move: Vec::new(),
    })
    .encode_framed()
    .unwrap();
    coord.started_at -= std::time::Duration::from_millis(20);
    coord.handle_game_message(&mut input, peers[1].session, peers[1].source, &p1_init_pkt, &journal);

    let tx_p1_after_1s = tx_log.borrow().len();
    let p1_clamped_pkt = ReplicationMessage::UpdateNetworkInputActions(UpdateNetworkInputActionsMsg {
        input_data: NetworkInputData {
            frame_or_timestamp: 50,
            chunks: vec![NetworkInputChunk {
                chunk_id: 0,
                bit_001: Some(vec![InputU8Sample::from_unit_f32(UA_AIM_LEFT as i32, 0.05)]),
                ..Default::default()
            }],
        },
        latest_move: encode_latest_move_pos(Some([p1_start[0] + 10.0, p1_start[1], p1_start[2]])),
    })
    .encode_framed()
    .unwrap();
    coord.started_at -= std::time::Duration::from_millis(1050);
    coord.handle_game_message(&mut input, peers[1].session, peers[1].source, &p1_clamped_pkt, &journal);

    let mut p1_saw_bt = false;
    for (dest, wire) in &tx_log.borrow()[tx_p1_after_1s..] {
        if *dest != peers[1].source {
            continue;
        }
        let mut used = dec.len() as u64;
        if peers[1]
            .client
            .receive_local(server_addr, wire, &mut dec, &mut used)
            .is_ok()
            && let Ok(msgs) = decode_message_packet(&dec[24..used as usize])
        {
            for msg in msgs {
                if matches!(msg, ReplicationMessage::BacktrackingStateDayZPlayer(_)) {
                    p1_saw_bt = true;
                }
            }
        }
    }
    assert!(p1_saw_bt, ">= 1000ms after base_ts=0 must allow BacktrackingStateDayZPlayer(54) on speed-clamped move");
}

#[test]
fn stage4_respawn_resets_client_sim_ready_and_gates_backtracking_until_ready() {
    use dayz_config::{
        admin_lists::{AccessControlLists, BeServerConfig},
        beta_config::DedicatedServerConfig,
        cli_compat::DedicatedCliArgs,
        messages_xml::MessagesConfig,
    };
    use dayz_enforce::{storage_file::AsyncFilePlayersDb, world_storage::AsyncWorldObjectStore};
    use dayz_world::{
        replication_wire::{
            InputU8Sample, NetworkInputChunk, NetworkInputData, ReplicationMessage,
            UpdateNetworkInputActionsMsg, decode_message_packet,
        },
        wire_codec::{UA_AIM_LEFT, encode_latest_move_pos},
    };

    let root = diagnostic_report_case();
    let persistence_dir = root.join("storage_1");
    let mpmissions = root.join("mpmissions");
    std::fs::create_dir_all(&persistence_dir).unwrap();
    std::fs::create_dir_all(mpmissions.join("dayzOffline.chernarusplus")).unwrap();
    let cfg = DedicatedServerConfig::from_raw_texts(
        "hostname=\"RespawnSimReadyGate\"; maxPlayers=4; verifySignatures=0; class Missions { class DayZ { template=\"dayzOffline.chernarusplus\"; }; };",
        DedicatedCliArgs {
            persistence_dir: Some(persistence_dir.clone()),
            ..Default::default()
        },
        &mpmissions,
        "<types/>",
        FALLBACK_CHERNARUS_SPAWN_XML,
    )
    .unwrap()
    .with_ops_configs(
        MessagesConfig::default(),
        None,
        BeServerConfig::default(),
        None,
        AccessControlLists::default(),
        None,
        None,
    )
    .unwrap();
    let players_db = AsyncFilePlayersDb::open(&persistence_dir).unwrap();
    let world_store = AsyncWorldObjectStore::open(&persistence_dir).unwrap();
    let mut coord = super::stage4::Stage4Coordinator::from_dedicated_config_live(
        &cfg,
        Some(&root),
        players_db,
        world_store,
        true,
    );
    let journal = Rc::new(RefCell::new(Vec::new()));
    let (server_addr, mut input, _sp, tx_log, mut peers) =
        spawn_paired_multi_peers(1, 37860, &mut coord, &journal);
    let mut dec = vec![0u8; 4096];

    {
        let uid = coord.sessions[&peers[0].session].uid.clone();
        if let Some(sim) = coord.enforce_mission.player_sim_mut(&uid) {
            sim.vitals.health = 0.0;
        }
        let sess = coord.sessions.get_mut(&peers[0].session).unwrap();
        sess.client_state = 9;
        sess.on_connect_sent = true;
        sess.client_sim_ready = true;
        sess.inputs_received = 7;
        sess.first_playing_input_ms = Some(123);
        sess.first_playing_input_base_ts = Some(0);
    }

    // Trigger RequestRespawn -> must reset client_sim_ready, inputs_received, and first_playing_input_*.
    let respawn_pkt = ReplicationMessage::RequestRespawn.encode_framed().unwrap();
    coord.handle_game_message(&mut input, peers[0].session, peers[0].source, &respawn_pkt, &journal);

    let sess_after = &coord.sessions[&peers[0].session];
    assert!(!sess_after.client_sim_ready, "handle_request_respawn must reset client_sim_ready");
    assert_eq!(sess_after.inputs_received, 0, "handle_request_respawn must reset inputs_received");
    assert_eq!(sess_after.first_playing_input_ms, None);
    assert_eq!(sess_after.first_playing_input_base_ts, None);

    // Stale pre-Human::Simulate base_ts=0..=4 burst after respawn must NOT emit BacktrackingStateDayZPlayer(54).
    let tx_post_respawn = tx_log.borrow().len();
    let cur_pos = coord.sessions[&peers[0].session].spawn_pos;
    for ts in 0..=4u32 {
        let stale_pkt = ReplicationMessage::UpdateNetworkInputActions(UpdateNetworkInputActionsMsg {
            input_data: NetworkInputData {
                frame_or_timestamp: ts,
                chunks: vec![NetworkInputChunk {
                    chunk_id: 0,
                    bit_001: Some(vec![InputU8Sample::from_unit_f32(UA_AIM_LEFT as i32, 0.05)]),
                    ..Default::default()
                }],
            },
            latest_move: encode_latest_move_pos(Some([cur_pos[0] + 10.0, cur_pos[1], cur_pos[2]])),
        })
        .encode_framed()
        .unwrap();
        coord.started_at -= std::time::Duration::from_millis(15);
        coord.handle_game_message(&mut input, peers[0].session, peers[0].source, &stale_pkt, &journal);
    }

    for (dest, wire) in &tx_log.borrow()[tx_post_respawn..] {
        if *dest != peers[0].source {
            continue;
        }
        let mut used = dec.len() as u64;
        if peers[0]
            .client
            .receive_local(server_addr, wire, &mut dec, &mut used)
            .is_ok()
            && let Ok(msgs) = decode_message_packet(&dec[24..used as usize])
        {
            for msg in msgs {
                assert!(
                    !matches!(msg, ReplicationMessage::BacktrackingStateDayZPlayer(_)),
                    "post-respawn pre-sim-ready burst must suppress BacktrackingStateDayZPlayer(54)"
                );
            }
        }
    }

    // Once respawned DayZPlayer becomes sim-ready (via bit_020 SyncJuncture echo), speed-clamped move emits BacktrackingStateDayZPlayer(54).
    let ready_pkt = ReplicationMessage::UpdateNetworkInputActions(UpdateNetworkInputActionsMsg {
        input_data: NetworkInputData {
            frame_or_timestamp: 5,
            chunks: vec![NetworkInputChunk {
                chunk_id: 0,
                bit_020: Some(vec![(23, vec![0x01])]),
                ..Default::default()
            }],
        },
        latest_move: Vec::new(),
    })
    .encode_framed()
    .unwrap();
    coord.started_at -= std::time::Duration::from_millis(20);
    coord.handle_game_message(&mut input, peers[0].session, peers[0].source, &ready_pkt, &journal);
    assert!(coord.sessions[&peers[0].session].client_sim_ready);

    let tx_ready = tx_log.borrow().len();
    let cur_pos2 = coord.sessions[&peers[0].session].spawn_pos;
    let clamped_pkt = ReplicationMessage::UpdateNetworkInputActions(UpdateNetworkInputActionsMsg {
        input_data: NetworkInputData {
            frame_or_timestamp: 15,
            chunks: vec![NetworkInputChunk {
                chunk_id: 0,
                bit_001: Some(vec![InputU8Sample::from_unit_f32(UA_AIM_LEFT as i32, 0.05)]),
                ..Default::default()
            }],
        },
        latest_move: encode_latest_move_pos(Some([cur_pos2[0] + 10.0, cur_pos2[1], cur_pos2[2]])),
    })
    .encode_framed()
    .unwrap();
    coord.started_at -= std::time::Duration::from_millis(600);
    coord.handle_game_message(&mut input, peers[0].session, peers[0].source, &clamped_pkt, &journal);

    let mut saw_bt = false;
    for (dest, wire) in &tx_log.borrow()[tx_ready..] {
        if *dest != peers[0].source {
            continue;
        }
        let mut used = dec.len() as u64;
        if peers[0]
            .client
            .receive_local(server_addr, wire, &mut dec, &mut used)
            .is_ok()
            && let Ok(msgs) = decode_message_packet(&dec[24..used as usize])
        {
            for msg in msgs {
                if matches!(msg, ReplicationMessage::BacktrackingStateDayZPlayer(_)) {
                    saw_bt = true;
                }
            }
        }
    }
    assert!(saw_bt, "post-respawn once client_sim_ready == true must emit BacktrackingStateDayZPlayer(54)");
}

#[test]
fn stage4_ensure_nearby_creatures_scatters_and_step_creature_ai_emits_finite_no_turn_dir() {
    use dayz_config::{
        admin_lists::{AccessControlLists, BeServerConfig},
        beta_config::DedicatedServerConfig,
        cli_compat::DedicatedCliArgs,
        messages_xml::MessagesConfig,
    };
    use dayz_enforce::{storage_file::AsyncFilePlayersDb, world_storage::AsyncWorldObjectStore};
    use dayz_world::{
        replication_wire::{ReplicationMessage, decode_message_packet},
        wire_codec::decode_infected_update_state_with_transform,
    };

    let root = diagnostic_report_case();
    let persistence_dir = root.join("storage_1");
    let mpmissions = root.join("mpmissions");
    std::fs::create_dir_all(&persistence_dir).unwrap();
    std::fs::create_dir_all(mpmissions.join("dayzOffline.chernarusplus")).unwrap();
    let cfg = DedicatedServerConfig::from_raw_texts(
        "hostname=\"CreatureScatterNoTurnDir\"; maxPlayers=4; verifySignatures=0; class Missions { class DayZ { template=\"dayzOffline.chernarusplus\"; }; };",
        DedicatedCliArgs {
            persistence_dir: Some(persistence_dir.clone()),
            ..Default::default()
        },
        &mpmissions,
        "<types/>",
        FALLBACK_CHERNARUS_SPAWN_XML,
    )
    .unwrap()
    .with_ops_configs(
        MessagesConfig::default(),
        None,
        BeServerConfig::default(),
        None,
        AccessControlLists::default(),
        None,
        None,
    )
    .unwrap();
    let players_db = AsyncFilePlayersDb::open(&persistence_dir).unwrap();
    let world_store = AsyncWorldObjectStore::open(&persistence_dir).unwrap();
    let mut coord = super::stage4::Stage4Coordinator::from_dedicated_config_live(
        &cfg,
        Some(&root),
        players_db,
        world_store,
        false,
    );
    coord.set_synthetic_peers(1);
    let journal = Rc::new(RefCell::new(Vec::new()));
    let (server_addr, mut input, _sp, tx_log, mut peers) =
        spawn_paired_multi_peers(1, 37870, &mut coord, &journal);
    let mut dec = vec![0u8; 4096];

    // Move peer 0 near synthetic peer 0's anchor so peer 0 receives UpdateDayZCreatureAIIncremental(58)
    // and synthetic peer combat kills & respawns creatures via ensure_nearby_creatures_near.
    let anchor = coord.synthetic_peers[0].anchor_pos;
    if let Some(s0) = coord.sessions.get_mut(&peers[0].session) {
        s0.spawn_pos = anchor;
    }
    let _ = coord
        .world_runtime
        .update_player_state(peers[0].dpnid.max(1) as u32, anchor, 0.0, 0, coord.elapsed_ms());
    coord.force_replication_refresh = true;
    coord.tick_world(&mut input, 100, &journal);

    let tx_start = tx_log.borrow().len();
    for _ in 0..45 {
        coord.started_at -= std::time::Duration::from_millis(500);
        for _ in 0..3 {
        coord.started_at -= std::time::Duration::from_millis(60);
        coord.last_ai_tick_ms = 0;
        coord.tick_world(&mut input, 250, &journal);
    }
    }

    // 1. Verify creature spawn/respawn positions are finite and scattered across distinct (x, z) coordinates.
    let mut distinct_xz: Vec<[f32; 2]> = Vec::new();
    for agent in coord.creature_ai.agents() {
        assert!(
            agent.position.iter().all(|v| v.is_finite()) && agent.yaw_radians.is_finite(),
            "creature agent {:?} has non-finite transform",
            agent.id
        );
        if !distinct_xz
            .iter()
            .any(|p| (p[0] - agent.position[0]).hypot(p[1] - agent.position[2]) < 1.0)
        {
            distinct_xz.push([agent.position[0], agent.position[2]]);
        }
    }
    assert!(
        distinct_xz.len() >= 3,
        "ensure_nearby_creatures_near must scatter respawns across distinct coordinates, got {distinct_xz:?}"
    );

    // 2. Verify emitted UpdateDayZCreatureAIIncremental(58) transforms are finite and omit turn_dir_deg (Var 7).
    let mut saw_creature_inc = 0usize;
    for (dest, wire) in &tx_log.borrow()[tx_start..] {
        if *dest != peers[0].source {
            continue;
        }
        let mut used = dec.len() as u64;
        if peers[0]
            .client
            .receive_local(server_addr, wire, &mut dec, &mut used)
            .is_ok()
            && let Ok(msgs) = decode_message_packet(&dec[24..used as usize])
        {
            for msg in msgs {
                if let ReplicationMessage::UpdateDayZCreatureAIIncremental(inc) = msg
                    && let Some(ref st) = inc.update_state
                {
                    let (state, pos_opt, yaw_opt) = decode_infected_update_state_with_transform(st)
                        .expect("valid UpdateDayZCreatureAIIncremental state");
                    assert_eq!(state.turn_dir_deg, None, "step_creature_ai must omit unexercised Var 7 turn_dir_deg");
                    assert!(state.movement_speed.is_finite());
                    if let Some(pos) = pos_opt {
                        assert!(pos.iter().all(|v| v.is_finite()));
                    }
                    if let Some(yaw) = yaw_opt {
                        assert!(yaw.is_finite());
                    }
                    saw_creature_inc += 1;
                }
            }
        }
    }
    assert!(saw_creature_inc >= 1, "expected at least 1 UpdateDayZCreatureAIIncremental(58) broadcast");
}

#[test]
fn firearm_weapon_action_fire_weapon_noise_alert_and_shot_event_batch_hit_validation() {
    use dayz_config::{
        admin_lists::{AccessControlLists, BeServerConfig},
        beta_config::DedicatedServerConfig,
        cli_compat::DedicatedCliArgs,
        messages_xml::MessagesConfig,
    };
    use dayz_enforce::{
        AT_WPN_ATTACH_MAGAZINE,
        storage_file::AsyncFilePlayersDb,
        world_storage::AsyncWorldObjectStore,
    };
    use dayz_world::{
        CreatureKind,
        entity::{EntityKind, NetworkObjectSpec},
        replication_wire::{
            FireWeaponMsg, FirearmDamageMsg, MSG_FIRE_WEAPON, MSG_SHOT_EVENT_BATCH,
            ReplicationMessage, ShotEventBatchMsg, ShotEventMsg,
        },
        wire_codec::ParamsWriter,
    };

    let root = diagnostic_report_case();
    let persistence_dir = root.join("storage_1");
    let mpmissions = root.join("mpmissions");
    std::fs::create_dir_all(&persistence_dir).unwrap();
    std::fs::create_dir_all(mpmissions.join("dayzOffline.chernarusplus")).unwrap();
    let cfg = DedicatedServerConfig::from_raw_texts(
        "hostname=\"FirearmFsm\"; maxPlayers=4; verifySignatures=0; class Missions { class DayZ { template=\"dayzOffline.chernarusplus\"; }; };",
        DedicatedCliArgs {
            persistence_dir: Some(persistence_dir.clone()),
            ..Default::default()
        },
        &mpmissions,
        "<types/>",
        FALLBACK_CHERNARUS_SPAWN_XML,
    )
    .unwrap()
    .with_ops_configs(
        MessagesConfig::default(),
        None,
        BeServerConfig::default(),
        None,
        AccessControlLists::default(),
        None,
        None,
    )
    .unwrap();
    let players_db = AsyncFilePlayersDb::open(&persistence_dir).unwrap();
    let world_store = AsyncWorldObjectStore::open(&persistence_dir).unwrap();
    let mut coord = super::stage4::Stage4Coordinator::from_dedicated_config_live(
        &cfg,
        Some(&root),
        players_db,
        world_store,
        false,
    );
    let journal = Rc::new(RefCell::new(Vec::new()));
    let (_server_addr, mut input, _sp, _tx_log, peers) =
        spawn_paired_multi_peers(1, 37890, &mut coord, &journal);
    let p0 = &peers[0];
    let sess = p0.session;
    let shooter_pos = coord.sessions.get(&sess).expect("s0").spawn_pos;

    let now_ms = coord.elapsed_ms();
    let gun_net_id = coord
        .world_runtime
        .spawn_world_object(
            NetworkObjectSpec {
                kind: EntityKind::Item,
                shape: "M4A1".to_owned(),
                position: shooter_pos,
                orientation: [1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0],
                scale: 1.0,
                parent_net_id: None,
                local: false,
                initial_flags: 0,
            },
            now_ms,
        )
        .expect("spawn M4A1");
    let mag_net_id = coord
        .world_runtime
        .spawn_world_object(
            NetworkObjectSpec {
                kind: EntityKind::Item,
                shape: "Mag_STANAG_30Rnd".to_owned(),
                position: shooter_pos,
                orientation: [1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0],
                scale: 1.0,
                parent_net_id: None,
                local: false,
                initial_flags: 0,
            },
            now_ms,
        )
        .expect("spawn STANAG mag");
    let gun_oid = coord.world_runtime.registry().get(gun_net_id).unwrap().object_id;
    let mag_oid = coord.world_runtime.registry().get(mag_net_id).unwrap().object_id;
    coord.session_hands_item.insert(sess, gun_oid);

    let target_pos = [shooter_pos[0], shooter_pos[1], shooter_pos[2] + 18.0];
    let creature_id = coord
        .creature_ai
        .spawn_agent(
            CreatureKind::Infected,
            "ZmbM_CitizenASkinny_Brown",
            target_pos,
            10.0,
            coord.terrain.as_ref(),
        )
        .expect("spawn target agent");
    let creature_net_id = coord
        .world_runtime
        .spawn_world_object(
            NetworkObjectSpec {
                kind: EntityKind::DayZCreature,
                shape: "ZmbM_CitizenASkinny_Brown".to_owned(),
                position: target_pos,
                ..Default::default()
            },
            now_ms,
        )
        .expect("spawn creature net obj");
    let creature_oid = coord.world_runtime.registry().get(creature_net_id).unwrap().object_id;
    coord.creature_ai.bind_net_id(creature_id, creature_net_id);
    coord.creature_by_net_id.insert(creature_net_id, creature_id);
    coord.creature_by_object_id.insert(creature_oid, creature_id);
    coord.creature_bindings.insert(creature_id, (creature_net_id, creature_oid));
    let hp_before = coord.creature_ai.agent(creature_id).unwrap().health;

    // Missing IDs and non-ammo items must not create counters or weapon state.
    for invalid_id in [gun_oid, creature_oid, u64::MAX] {
        let mut bad = ParamsWriter::new();
        bad.write_int(6);
        bad.write_int(AT_WPN_ATTACH_MAGAZINE);
        bad.write_int(8);
        bad.write_network_id(invalid_id);
        coord.dispatch_client_udt_entry(&mut input, sess, &bad.into_bytes(), p0.source, &journal);
        assert!(!coord.weapon_states.contains_key(&gun_net_id));
        assert!(!coord.magazine_ammo.contains_key(&gun_net_id));
    }

    // 1. Send WeaponAction(AT_WPN_ATTACH_MAGAZINE=1501) -> loads mag & chambers first round.
    let mut pw_attach = ParamsWriter::new();
    pw_attach.write_int(6); // INPUT_UDT_WEAPON_ACTION
    pw_attach.write_int(AT_WPN_ATTACH_MAGAZINE);
    pw_attach.write_int(9); // ack_id
    pw_attach.write_network_id(mag_oid);
    coord.dispatch_client_udt_entry(
        &mut input,
        sess,
        &pw_attach.into_bytes(),
        p0.source,
        &journal,
    );
    assert_eq!(coord.magazine_ammo.get(&mag_net_id).copied(), Some(29));
    assert!(
        coord
            .weapon_states
            .get(&gun_net_id)
            .expect("weapon state")
            .chambered
    );

    assert_eq!(
        coord
            .world_runtime
            .registry()
            .get(mag_net_id)
            .unwrap()
            .parent_net_id,
        Some(gun_net_id)
    );

    // 2. Send live FireWeapon(29) -> consumes 1 round, cycles chamber from mag, alerts zombie.
    let fw_pkt = ReplicationMessage::FireWeapon(FireWeaponMsg {
        weapon_oid: gun_oid,
        weapon_type: "Saiga".to_owned(), // client hints cannot change the authoritative profile
        muzzle: 0,
        mode: 0,
        pos: [shooter_pos[0] + 900.0, shooter_pos[1], shooter_pos[2]],
        weapon_sound_ext_index: 0,
        shooter_inside_building: false,
        shooter_inside_vehicle: false,
        obstruction: 0.0,
        occlusion: 0.0,
    })
    .encode_framed()
    .expect("encode FireWeapon");
    coord.handle_raw_game_message(&mut input, sess, p0.source, MSG_FIRE_WEAPON, &fw_pkt, &journal);
    assert_eq!(coord.magazine_ammo.get(&mag_net_id).copied(), Some(28));

    let shot = coord.recent_firearm_shots[&sess].front().unwrap();
    assert_eq!(shot.origin, shooter_pos);
    assert_eq!(shot.remaining_hits, 1);
    assert_eq!(shot.spec, coord.weapon_states[&gun_net_id].spec());

    // 3. Send ShotEventBatch(111) targeting the infected -> validates ballistics & applies damage.
    let batch_pkt = ReplicationMessage::ShotEventBatch(ShotEventBatchMsg {
        response: false,
        events: vec![Some(ShotEventMsg {
            source_oid: gun_oid,
            projectile_id: [1, 2, 3, 4, 5, 6],
            terminate: true,
            simulation_time: 100,
            in_pos: [shooter_pos[0], shooter_pos[1] + 1.4, shooter_pos[2]],
            in_speed: [0.0, 0.0, 880.0],
            out_pos: target_pos,
            out_speed: [0.0, 0.0, 860.0],
            hits: vec![Some(FirearmDamageMsg {
                target_oid: creature_oid,
                components: vec![0],
                proxies: vec![],
                packed_flags: 0,
                hit_obj_pos: target_pos,
                hit_obj_rot_raw: 0,
                in_pos: [target_pos[0], target_pos[1] + 1.2, target_pos[2]],
                in_speed: [0.0, 0.0, 860.0],
                out_pos: [target_pos[0], target_pos[1] + 1.2, target_pos[2] + 0.2],
                ..Default::default()
            })],
        })],
    })
    .encode_framed()
    .expect("encode ShotEventBatch");
    coord.handle_raw_game_message(
        &mut input,
        sess,
        p0.source,
        MSG_SHOT_EVENT_BATCH,
        &batch_pkt,
        &journal,
    );
    let hp_after = coord.creature_ai.agent(creature_id).unwrap().health;
    assert!(
        hp_after < hp_before,
        "expected ShotEventBatch hit to damage infected: before={hp_before}, after={hp_after}"
    );
    assert!(
        coord.creature_ai.agent(creature_id).unwrap().brain != dayz_world::AiBrainState::Idle,
        "expected loud gunfire or hit to alert zombie AI"
    );

    // 4. Mark weapon jammed and verify FireWeapon(29) rejects firing & stops draining ammo.
    coord.weapon_states.get_mut(&gun_net_id).unwrap().is_jammed = true;
    coord.handle_raw_game_message(&mut input, sess, p0.source, MSG_FIRE_WEAPON, &fw_pkt, &journal);
    assert_eq!(
        coord.magazine_ammo.get(&mag_net_id).copied(),
        Some(28),
        "jammed weapon must not consume magazine ammo on FireWeapon"
    );

    // Detach supplies only a destination. Move the previous item or reject
    // the action without splitting the registry from the weapon state.
    for (distance, attached) in [(100.0, true), (1.0, false)] {
        let mut detach = ParamsWriter::new();
        detach.write_int(6);
        detach.write_int(dayz_enforce::AT_WPN_DETACH_MAGAZINE);
        detach.write_int(10);
        detach.write_int(1);
        detach.write_network_id(mag_oid);
        detach
            .write_vec3([shooter_pos[0] + distance, shooter_pos[1], shooter_pos[2]])
            .unwrap();
        for component in [0.0, 0.0, 0.0, 1.0] {
            detach.write_float(component).unwrap();
        }
        coord.dispatch_client_udt_entry(
            &mut input,
            sess,
            &detach.into_bytes(),
            p0.source,
            &journal,
        );
        assert_eq!(
            coord.weapon_states[&gun_net_id].attached_mag_oid,
            attached.then_some(mag_oid)
        );
        assert_eq!(
            coord
                .world_runtime
                .registry()
                .get(mag_net_id)
                .unwrap()
                .parent_net_id,
            attached.then_some(gun_net_id)
        );
        assert_eq!(coord.magazine_ammo[&mag_net_id], 28);
    }
}

fn funded_fence(oid: u64, pos: [f32; 3]) -> dayz_enforce::BaseStructureState {
    let mut st = dayz_enforce::BaseStructureState::new(oid, "Fence", pos, 0.);
    st.deposit("woodenlog", 2);
    st.deposit("woodenplank", 8);
    st.deposit("nail", 16);
    st.deposit("metalwire", 1);
    st.construct("base", "shovel", false).unwrap();
    st.construct("wall_base_down", "hammer", false).unwrap();
    st.construct("wall_base_up", "hammer", false).unwrap();
    st
}

#[test]
fn crafting_fireplace_cooking_and_base_building_with_combo_lock() {
    use dayz_config::{
        admin_lists::{AccessControlLists, BeServerConfig},
        beta_config::DedicatedServerConfig,
        cli_compat::DedicatedCliArgs,
        messages_xml::MessagesConfig,
    };
    use dayz_enforce::{
        FoodStageType,
        storage_file::AsyncFilePlayersDb,
        world_storage::AsyncWorldObjectStore,
    };
    use dayz_world::{
        entity::{EntityKind, NetworkObjectSpec},
        wire_codec::ParamsWriter,
    };

    let root = diagnostic_report_case();
    let persistence_dir = root.join("storage_1");
    let mpmissions = root.join("mpmissions");
    std::fs::create_dir_all(&persistence_dir).unwrap();
    std::fs::create_dir_all(mpmissions.join("dayzOffline.chernarusplus")).unwrap();
    let cfg = DedicatedServerConfig::from_raw_texts(
        "hostname=\"CraftFireBase\"; maxPlayers=4; verifySignatures=0; class Missions { class DayZ { template=\"dayzOffline.chernarusplus\"; }; };",
        DedicatedCliArgs {
            persistence_dir: Some(persistence_dir.clone()),
            ..Default::default()
        },
        &mpmissions,
        "<types/>",
        FALLBACK_CHERNARUS_SPAWN_XML,
    )
    .unwrap()
    .with_ops_configs(
        MessagesConfig::default(),
        None,
        BeServerConfig::default(),
        None,
        AccessControlLists::default(),
        None,
        None,
    )
    .unwrap();
    let players_db = AsyncFilePlayersDb::open(&persistence_dir).unwrap();
    let world_store = AsyncWorldObjectStore::open(&persistence_dir).unwrap();
    let mut coord = super::stage4::Stage4Coordinator::from_dedicated_config_live(
        &cfg,
        Some(&root),
        players_db,
        world_store,
        false,
    );
    let journal = Rc::new(RefCell::new(Vec::new()));
    let (_server_addr, mut input, _sp, _tx_log, peers) =
        spawn_paired_multi_peers(1, 37910, &mut coord, &journal);
    let p0 = &peers[0];
    let sess = p0.session;
    let pos = coord.sessions.get(&sess).expect("s0").spawn_pos;
    let now_ms = coord.elapsed_ms();

    let spawn_item = |coord: &mut super::stage4::Stage4Coordinator, shape: &str| {
        let nid = coord
            .world_runtime
            .spawn_world_object(
                NetworkObjectSpec {
                    kind: EntityKind::Item,
                    shape: shape.to_owned(),
                    position: pos,
                    ..Default::default()
                },
                now_ms,
            )
            .unwrap();
        let oid = coord.world_runtime.registry().get(nid).unwrap().object_id;
        (nid, oid)
    };

    let advance_and_tick = |coord: &mut super::stage4::Stage4Coordinator,
                            input: &mut ServerInputRuntime<_, _, _, _>,
                            ms: u64| {
        coord.started_at -= std::time::Duration::from_millis(ms);
        coord.tick_world(input, 50, &journal);
    };

    // 1. Real Crafting: KitchenKnife + TShirt_Black with CraftRag (recipe_id=109).
    let (knife_nid, knife_oid) = spawn_item(&mut coord, "KitchenKnife");
    let (shirt_nid, shirt_oid) = spawn_item(&mut coord, "TShirt_Black");
    let mut pw_craft = ParamsWriter::new();
    pw_craft.write_int(1); // INPUT_UDT_STANDARD_ACTION_START
    pw_craft.write_int(64); // ActionWorldCraft
    pw_craft.write_network_id(knife_oid);
    pw_craft.write_network_id(shirt_oid);
    pw_craft.write_network_id(0);
    pw_craft.write_int(0);
    pw_craft.write_vec3(pos).unwrap();
    pw_craft.write_int(109); // m_RecipeID = CraftRag (retail order)
    pw_craft.write_int(1); // ack_id
    coord.dispatch_client_udt_entry(&mut input, sess, &pw_craft.into_bytes(), p0.source, &journal);
    advance_and_tick(&mut coord, &mut input, 3_000);
    assert!(
        coord.world_runtime.registry().get(shirt_nid).is_none(),
        "CraftRag must consume input shirt"
    );
    assert!(
        coord.item_health.get(&knife_nid).copied().unwrap_or(100.0) < 100.0,
        "CraftRag must degrade knife durability"
    );
    let has_rag_qty4 = coord.world_store.as_ref().is_some_and(|st| {
        st.snapshot_sorted()
            .iter()
            .any(|o| o.classname == "Rag")
    });
    assert!(has_rag_qty4, "CraftRag must spawn Rag output");

    // 2. Fireplace ignite -> burn -> cook meat on stick -> extinguish.
    let (fp_nid, fp_oid) = spawn_item(&mut coord, "Fireplace");
    let (_, matches_oid) = spawn_item(&mut coord, "Matchbox");
    let mut pw_ign = ParamsWriter::new();
    pw_ign.write_int(1);
    pw_ign.write_int(133); // ActionLightItemOnFire
    pw_ign.write_network_id(matches_oid);
    pw_ign.write_network_id(fp_oid);
    pw_ign.write_network_id(0);
    pw_ign.write_int(0);
    pw_ign.write_vec3(pos).unwrap();
    pw_ign.write_int(2);
    coord.dispatch_client_udt_entry(&mut input, sess, &pw_ign.into_bytes(), p0.source, &journal);
    advance_and_tick(&mut coord, &mut input, 3_000);
    assert!(coord.fireplaces.get(&fp_nid).unwrap().is_burning);

    let (_meat_nid, meat_oid) = spawn_item(&mut coord, "ChickenBreastMeat");
    let mut pw_cook = ParamsWriter::new();
    pw_cook.write_int(1);
    pw_cook.write_int(140); // ActionCookOnStick
    pw_cook.write_network_id(meat_oid);
    pw_cook.write_network_id(fp_oid);
    pw_cook.write_network_id(0);
    pw_cook.write_int(0);
    pw_cook.write_vec3(pos).unwrap();
    pw_cook.write_int(3);
    coord.dispatch_client_udt_entry(&mut input, sess, &pw_cook.into_bytes(), p0.source, &journal);
    advance_and_tick(&mut coord, &mut input, 3_000);
    assert_eq!(coord.fireplaces.get(&fp_nid).unwrap().cooking_slots.len(), 1);
    for _ in 0..30 {
        coord.step_survival(&mut input, coord.elapsed_ms(), 1.0, &journal);
    }
    assert_eq!(
        coord.fireplaces.get(&fp_nid).unwrap().cooking_slots[0].stage,
        FoodStageType::Baked
    );

    let (bottle, water) = spawn_item(&mut coord, "WaterBottle");
    let mut extinguish = ParamsWriter::new();
    extinguish.write_int(1);
    extinguish.write_int(135);
    extinguish.write_network_id(water);
    extinguish.write_network_id(fp_oid);
    extinguish.write_network_id(0);
    extinguish.write_int(0);
    extinguish.write_vec3(pos).unwrap();
    extinguish.write_int(4);
    coord.dispatch_client_udt_entry(&mut input, sess, &extinguish.into_bytes(), p0.source, &journal);
    advance_and_tick(&mut coord, &mut input, 3_000);
    assert!(!coord.fireplaces[&fp_nid].is_burning);
    assert_eq!(coord.world_runtime.item_quantity(bottle).unwrap().quantity, 900.);

    // 3. Base Building: build Fence + gate -> lock with 4-digit ComboLock -> block OpenFence -> dial unlock -> OpenFence succeeds.
    let (fence_nid, fence_oid) = spawn_item(&mut coord, "Fence");
    let (hammer_nid, hammer_oid) = spawn_item(&mut coord, "Hammer");
    let (_, shovel) = spawn_item(&mut coord, "Shovel");
    let (_, pliers) = spawn_item(&mut coord, "Pliers");
    for (material, quantity) in [("WoodenLog", 1.), ("WoodenLog", 1.), ("WoodenPlank", 13.), ("Nail", 26.), ("MetalWire", 1.)] {
        let (nid, oid) = spawn_item(&mut coord, material);
        if quantity > 1. {
            coord.world_runtime.set_item_quantity(nid, quantity, now_ms).unwrap();
        }
        let mut attach = ParamsWriter::new();
        attach.write_int(1);
        attach.write_int(40);
        attach.write_network_id(oid);
        attach.write_network_id(fence_oid);
        attach.write_network_id(0);
        attach.write_int(0);
        attach.write_vec3(pos).unwrap();
        attach.write_int(4);
        coord.dispatch_client_udt_entry(&mut input, sess, &attach.into_bytes(), p0.source, &journal);
        assert!(coord.world_runtime.registry().get(nid).is_none());
    }
    for (part, tool) in [("base", shovel), ("wall_base_down", hammer_oid), ("wall_base_up", hammer_oid), ("wall_gate", pliers), ("wall_wood_down", hammer_oid)] {
        let mut pw_bld = ParamsWriter::new();
        pw_bld.write_int(1);
        pw_bld.write_int(154); // ActionBuildPart
        pw_bld.write_network_id(tool);
        pw_bld.write_network_id(fence_oid);
        pw_bld.write_network_id(0);
        pw_bld.write_int(0);
        pw_bld.write_vec3(pos).unwrap();
        pw_bld.write_int(4);
        pw_bld.write_string(part);
        coord.dispatch_client_udt_entry(&mut input, sess, &pw_bld.into_bytes(), p0.source, &journal);
        advance_and_tick(&mut coord, &mut input, 3_000);
    }
    assert_eq!(coord.base_structures[&fence_nid].attached_materials["nail"], 0);
    assert!(coord.item_health.get(&hammer_nid).copied().unwrap_or(100.0) < 100.0);
    coord
        .base_structures
        .get_mut(&fence_nid)
        .unwrap()
        .attach_combo_lock(fence_oid + 999, 4, 1234);

    // Locked OpenFence(282) is blocked!
    let mut pw_open = ParamsWriter::new();
    pw_open.write_int(1);
    pw_open.write_int(282); // ActionOpenFence
    pw_open.write_network_id(fence_oid);
    pw_open.write_network_id(0);
    pw_open.write_int(0);
    pw_open.write_vec3(pos).unwrap();
    pw_open.write_int(5);
    let open_bytes = pw_open.into_bytes();
    coord.dispatch_client_udt_entry(&mut input, sess, &open_bytes, p0.source, &journal);
    assert!(!coord.base_structures.get(&fence_nid).unwrap().is_opened);

    // Dial 9 times on digit 0 (starts at 1235 -> returns to 1234 -> unlocked).
    for _ in 0..9 {
        let mut pw_dial = ParamsWriter::new();
        pw_dial.write_int(1);
        pw_dial.write_int(203); // ActionDialCombinationLockOnTarget
        pw_dial.write_network_id(0);
        pw_dial.write_network_id(fence_oid);
        pw_dial.write_network_id(0);
        pw_dial.write_int(0);
        pw_dial.write_vec3(pos).unwrap();
        pw_dial.write_int(6);
        coord.dispatch_client_udt_entry(&mut input, sess, &pw_dial.into_bytes(), p0.source, &journal);
        advance_and_tick(&mut coord, &mut input, 1_500);
    }
    assert!(!coord.base_structures.get(&fence_nid).unwrap().is_locked());

    coord.dispatch_client_udt_entry(&mut input, sess, &open_bytes, p0.source, &journal);
    assert!(coord.base_structures.get(&fence_nid).unwrap().is_opened);

    // Leave the returned lock on the ground and reload both sides of the transfer.
    coord.shutdown_persistence();
    let restored = super::stage4::Stage4Coordinator::from_dedicated_config_live(
        &cfg,
        Some(&root),
        AsyncFilePlayersDb::open(&persistence_dir).unwrap(),
        AsyncWorldObjectStore::open(&persistence_dir).unwrap(),
        false,
    );
    let gate = restored
        .base_structures
        .values()
        .find(|st| st.classname == "Fence" && st.position == pos)
        .unwrap();
    assert!(gate.combo_lock.is_none());
    let mut locks = restored
        .world_runtime
        .registry()
        .iter_active()
        .filter(|obj| obj.shape == "CombinationLock4");
    let loose = locks.next().expect("the returned lock must survive restart");
    assert_eq!(loose.position, gate.position);
    assert!(loose.parent_net_id.is_none());
    assert!(locks.next().is_none(), "duplicate lock after restart");
}

#[test]
fn medical_diseases_splint_restraint_and_extended_persistence_restart() {
    use dayz_config::{
        admin_lists::{AccessControlLists, BeServerConfig},
        beta_config::DedicatedServerConfig,
        cli_compat::DedicatedCliArgs,
        messages_xml::MessagesConfig,
    };
    use dayz_enforce::{
        AT_WPN_ATTACH_MAGAZINE,
        storage_file::AsyncFilePlayersDb,
        world_storage::AsyncWorldObjectStore,
    };
    use dayz_world::{
        entity::{EntityKind, NetworkObjectSpec},
        wire_codec::ParamsWriter,
    };

    let root = diagnostic_report_case();
    let persistence_dir = root.join("storage_1");
    let mpmissions = root.join("mpmissions");
    std::fs::create_dir_all(&persistence_dir).unwrap();
    std::fs::create_dir_all(mpmissions.join("dayzOffline.chernarusplus")).unwrap();
    let cfg = DedicatedServerConfig::from_raw_texts(
        "hostname=\"MedicalPersistence\"; maxPlayers=4; verifySignatures=0; class Missions { class DayZ { template=\"dayzOffline.chernarusplus\"; }; };",
        DedicatedCliArgs {
            persistence_dir: Some(persistence_dir.clone()),
            ..Default::default()
        },
        &mpmissions,
        "<types/>",
        FALLBACK_CHERNARUS_SPAWN_XML,
    )
    .unwrap()
    .with_ops_configs(
        MessagesConfig::default(),
        None,
        BeServerConfig::default(),
        None,
        AccessControlLists::default(),
        None,
        None,
    )
    .unwrap();

    let (fence_pos, fp_pos, gun_pos, uid0);
    {
        let players_db = AsyncFilePlayersDb::open(&persistence_dir).unwrap();
        let world_store = AsyncWorldObjectStore::open(&persistence_dir).unwrap();
        let mut coord = super::stage4::Stage4Coordinator::from_dedicated_config_live(
            &cfg,
            Some(&root),
            players_db,
            world_store,
            false,
        );
        let journal = Rc::new(RefCell::new(Vec::new()));
        let (_server_addr, mut input, _sp, _tx_log, peers) =
            spawn_paired_multi_peers(1, 37930, &mut coord, &journal);
        let p0 = &peers[0];
        let sess = p0.session;
        uid0 = p0.uid.clone();
        let pos = coord.sessions.get(&sess).expect("s0").spawn_pos;
        fence_pos = [pos[0] + 2.0, pos[1], pos[2]];
        fp_pos = pos;
        gun_pos = [pos[0] - 2.0, pos[1], pos[2]];
        let now_ms = coord.elapsed_ms();

        let spawn_item = |coord: &mut super::stage4::Stage4Coordinator, shape: &str, p: [f32; 3]| {
            let nid = coord
                .world_runtime
                .spawn_world_object(
                    NetworkObjectSpec {
                        kind: EntityKind::Item,
                        shape: shape.to_owned(),
                        position: p,
                        ..Default::default()
                    },
                    now_ms,
                )
                .unwrap();
            let oid = coord.world_runtime.registry().get(nid).unwrap().object_id;
            (nid, oid)
        };
        let advance_and_tick = |coord: &mut super::stage4::Stage4Coordinator,
                                input: &mut ServerInputRuntime<_, _, _, _>,
                                ms: u64| {
            coord.started_at -= std::time::Duration::from_millis(ms);
            coord.tick_world(input, 50, &journal);
        };

        // 1. Leg fracture + ActionSplintSelf(108).
        {
            let sim = coord.enforce_mission.player_sim_mut(&uid0).unwrap();
            sim.vitals.blood = 4100.0;
            sim.medical.inflict_leg_fracture();
        }
        let (_splint_nid, splint_oid) = spawn_item(&mut coord, "Splint", pos);
        let mut pw_splint = ParamsWriter::new();
        pw_splint.write_int(1);
        pw_splint.write_int(108); // ActionSplintSelf
        pw_splint.write_network_id(splint_oid);
        pw_splint.write_int(1);
        coord.dispatch_client_udt_entry(&mut input, sess, &pw_splint.into_bytes(), p0.source, &journal);
        advance_and_tick(&mut coord, &mut input, 3_000);
        assert_eq!(
            coord.enforce_mission.player_sim(&uid0).unwrap().medical.broken_legs_state,
            2
        );

        // 2. Bandage with dirty Rag -> triggers WoundInfection -> cure with DisinfectantAlcohol.
        let (_rag_nid, rag_oid) = spawn_item(&mut coord, "Rag", pos);
        let mut pw_rag = ParamsWriter::new();
        pw_rag.write_int(1);
        pw_rag.write_int(118); // ActionBandageSelf
        pw_rag.write_network_id(rag_oid);
        pw_rag.write_int(2);
        coord.dispatch_client_udt_entry(&mut input, sess, &pw_rag.into_bytes(), p0.source, &journal);
        advance_and_tick(&mut coord, &mut input, 16_000);
        assert_eq!(
            coord.enforce_mission.player_sim(&uid0).unwrap().medical.wound_infection_stage,
            1
        );

        let (_alc_nid, alc_oid) = spawn_item(&mut coord, "DisinfectantAlcohol", pos);
        let mut pw_alc = ParamsWriter::new();
        pw_alc.write_int(1);
        pw_alc.write_int(6); // ActionDisinfectSelf
        pw_alc.write_network_id(alc_oid);
        pw_alc.write_int(3);
        coord.dispatch_client_udt_entry(&mut input, sess, &pw_alc.into_bytes(), p0.source, &journal);
        advance_and_tick(&mut coord, &mut input, 9_000);
        assert_eq!(
            coord.enforce_mission.player_sim(&uid0).unwrap().medical.wound_infection_stage,
            0
        );

        // 3. ActionGiveSalineSelf(98) restores blood & water.
        let (_sal_nid, sal_oid) = spawn_item(&mut coord, "SalineBagIV", pos);
        let mut pw_sal = ParamsWriter::new();
        pw_sal.write_int(1);
        pw_sal.write_int(98); // ActionGiveSalineSelf
        pw_sal.write_network_id(sal_oid);
        pw_sal.write_int(4);
        coord.dispatch_client_udt_entry(&mut input, sess, &pw_sal.into_bytes(), p0.source, &journal);
        advance_and_tick(&mut coord, &mut input, 3_000);
        assert!(coord.enforce_mission.player_sim(&uid0).unwrap().vitals.blood > 4200.0);

        // 4. Create Fireplace, Fence, and loaded M4A1 + flush to players.bin & world_objects.bin.
        let (_fp_nid, fp_oid) = spawn_item(&mut coord, "Fireplace", fp_pos);
        let (_, matches_oid) = spawn_item(&mut coord, "Matchbox", fp_pos);
        let mut pw_ign = ParamsWriter::new();
        pw_ign.write_int(1);
        pw_ign.write_int(133);
        pw_ign.write_network_id(matches_oid);
        pw_ign.write_network_id(fp_oid);
        pw_ign.write_network_id(0);
        pw_ign.write_int(0);
        pw_ign.write_vec3(fp_pos).unwrap();
        pw_ign.write_int(5);
        coord.dispatch_client_udt_entry(&mut input, sess, &pw_ign.into_bytes(), p0.source, &journal);
        advance_and_tick(&mut coord, &mut input, 3_000);

        let (fn_nid, fn_oid) = spawn_item(&mut coord, "Fence", fence_pos);
        let (_, pliers) = spawn_item(&mut coord, "Pliers", pos);
        coord.base_structures.insert(fn_nid, funded_fence(fn_oid, fence_pos));
        let mut pw_bld = ParamsWriter::new();
        pw_bld.write_int(1);
        pw_bld.write_int(154);
        pw_bld.write_network_id(pliers);
        pw_bld.write_network_id(fn_oid);
        pw_bld.write_network_id(0);
        pw_bld.write_int(0);
        pw_bld.write_vec3(fence_pos).unwrap();
        pw_bld.write_int(6);
        pw_bld.write_string("wall_gate");
        coord.dispatch_client_udt_entry(&mut input, sess, &pw_bld.into_bytes(), p0.source, &journal);
        advance_and_tick(&mut coord, &mut input, 3_000);

        let (gun_nid, gun_oid) = spawn_item(&mut coord, "M4A1", gun_pos);
        coord.world_runtime.set_item_wetness(gun_nid, 0.5);
        let (_mag_nid, mag_oid) = spawn_item(&mut coord, "Mag_STANAG_30Rnd", gun_pos);
        coord.session_hands_item.insert(sess, gun_oid);
        let mut pw_wa = ParamsWriter::new();
        pw_wa.write_int(6);
        pw_wa.write_int(AT_WPN_ATTACH_MAGAZINE);
        pw_wa.write_int(7);
        pw_wa.write_network_id(mag_oid);
        coord.dispatch_client_udt_entry(&mut input, sess, &pw_wa.into_bytes(), p0.source, &journal);

        if let Some(ws) = coord.world_store.as_mut() {
            ws.flush_blocking().expect("flush world_objects.bin");
        }
        coord.flush_persistence_on_shutdown();
    }

    // Reopen fresh coordinator from persisted storage and verify state restoration!
    let players_db2 = AsyncFilePlayersDb::open(&persistence_dir).unwrap();
    let world_store2 = AsyncWorldObjectStore::open(&persistence_dir).unwrap();
    let coord2 = super::stage4::Stage4Coordinator::from_dedicated_config_live(
        &cfg,
        Some(&root),
        players_db2,
        world_store2,
        false,
    );
    assert!(
        coord2.fireplaces.values().any(|fp| fp.is_burning),
        "reloaded world_objects.bin must restore burning FireplaceState"
    );
    assert!(
        coord2
            .base_structures
            .values()
            .any(|bs| bs.gate_state >= 1 && (bs.position[0] - fence_pos[0]).abs() < 0.1),
        "reloaded world_objects.bin must restore BaseStructureState gate"
    );
    assert!(
        coord2.weapon_states.values().any(|w| w.chambered),
        "reloaded world_objects.bin must restore chambered WeaponRuntimeState"
    );
    let (&weapon_nid, weapon) = coord2
        .weapon_states
        .iter()
        .find(|(_, w)| w.chambered)
        .unwrap();
    let magazine = coord2
        .world_runtime
        .registry()
        .get_by_object_id(weapon.attached_mag_oid.expect("restored attachment"))
        .unwrap();
    assert_eq!(coord2.world_runtime.item_wetness(weapon_nid), 0.5);
    assert_eq!(magazine.parent_net_id, Some(weapon_nid));
    assert_eq!(coord2.magazine_ammo[&magazine.net_id], 29);
}

#[test]
fn vehicle_lifecycle_seating_driving_parts_fluids_and_persistence_restart() {
    use dayz_config::{
        admin_lists::{AccessControlLists, BeServerConfig},
        beta_config::DedicatedServerConfig,
        cli_compat::DedicatedCliArgs,
        messages_xml::MessagesConfig,
    };
    use dayz_enforce::{
        storage_file::AsyncFilePlayersDb,
        world_storage::AsyncWorldObjectStore,
    };
    use dayz_world::{
        entity::{EntityKind, NetworkObjectSpec},
        replication_wire::{
            InputU8Sample, NetworkInputChunk, NetworkInputData, ReplicationMessage,
            UpdateNetworkInputActionsMsg, decode_message_packet,
        },
        wire_codec::{ParamsWriter, UA_MOVE_FORWARD},
    };

    let root = diagnostic_report_case();
    let persistence_dir = root.join("storage_1");
    let mpmissions = root.join("mpmissions");
    std::fs::create_dir_all(&persistence_dir).unwrap();
    std::fs::create_dir_all(mpmissions.join("dayzOffline.chernarusplus")).unwrap();
    let cfg = DedicatedServerConfig::from_raw_texts(
        "hostname=\"VehiclePersistence\"; maxPlayers=4; verifySignatures=0; class Missions { class DayZ { template=\"dayzOffline.chernarusplus\"; }; };",
        DedicatedCliArgs {
            persistence_dir: Some(persistence_dir.clone()),
            ..Default::default()
        },
        &mpmissions,
        "<types/>",
        FALLBACK_CHERNARUS_SPAWN_XML,
    )
    .unwrap()
    .with_ops_configs(
        MessagesConfig::default(),
        None,
        BeServerConfig::default(),
        None,
        AccessControlLists::default(),
        None,
        None,
    )
    .unwrap();

    let advance_and_tick =
        |coord: &mut super::stage4::Stage4Coordinator,
         input: &mut ServerInputRuntime<_, _, _, _>,
         ms: u64| {
            let steps = (ms / 50).max(1);
            for _ in 0..steps {
                coord.started_at -= Duration::from_millis(50);
                coord.tick_world(input, 50, &Rc::new(RefCell::new(Vec::new())));
            }
        };

    let (car_oid, boat_oid, car_start_pos, uid0);
    {
        let players_db = AsyncFilePlayersDb::open(&persistence_dir).unwrap();
        let world_store = AsyncWorldObjectStore::open(&persistence_dir).unwrap();
        let mut coord = super::stage4::Stage4Coordinator::from_dedicated_config_live(
            &cfg,
            Some(&root),
            players_db,
            world_store,
            false,
        );
        let journal = Rc::new(RefCell::new(Vec::new()));
        let (server_addr, mut input, _sp, tx_log, mut peers) =
            spawn_paired_multi_peers(1, 37950, &mut coord, &journal);
        uid0 = peers[0].uid.clone();
        let sess = peers[0].session;
        let peer_src = peers[0].source;
        let ppos = coord.sessions.get(&sess).expect("s0").spawn_pos;
        let now_ms = coord.elapsed_ms();

        // 1. Spawn OffroadHatchback and Boat_01_Orange -> verify CreateCar(62) and CreateBoat(64) replication.
        let car_nid = coord
            .world_runtime
            .spawn_world_object(
                NetworkObjectSpec {
                    kind: EntityKind::Vehicle,
                    shape: "OffroadHatchback".to_owned(),
                    position: [ppos[0] + 2.0, ppos[1], ppos[2]],
                    ..Default::default()
                },
                now_ms,
            )
            .unwrap();
        car_oid = coord.world_runtime.registry().get(car_nid).unwrap().object_id;
        car_start_pos = coord.world_runtime.registry().get(car_nid).unwrap().position;

        let boat_nid = coord
            .world_runtime
            .spawn_world_object(
                NetworkObjectSpec {
                    kind: EntityKind::Vehicle,
                    shape: "Boat_01_Orange".to_owned(),
                    position: [ppos[0] + 8.0, 0.0, ppos[2] + 8.0],
                    ..Default::default()
                },
                now_ms,
            )
            .unwrap();
        boat_oid = coord.world_runtime.registry().get(boat_nid).unwrap().object_id;

        let plug_nid = coord
            .world_runtime
            .spawn_world_object(
                NetworkObjectSpec {
                    kind: EntityKind::Item,
                    shape: "SparkPlug".to_owned(),
                    position: ppos,
                    parent_net_id: Some(car_nid),
                    ..Default::default()
                },
                now_ms,
            )
            .unwrap();
        let plug_oid = coord.world_runtime.registry().get(plug_nid).unwrap().object_id;

        coord.world_runtime.set_item_location(plug_nid, dayz_world::wire_codec::CreateLocation::Attachment {
            parent_net_id: car_oid, slot_id: 0,
        });
        for (slot, name) in ["CarBattery", "CarRadiator", "HatchbackWheel", "HatchbackWheel",
            "HatchbackWheel", "HatchbackWheel", "HeadlightH7"].into_iter().enumerate()
        {
            let id = coord.world_runtime.spawn_world_object(NetworkObjectSpec {
                kind: EntityKind::Item,
                shape: name.to_owned(),
                position: car_start_pos,
                parent_net_id: Some(car_nid),
                ..Default::default()
            }, now_ms).unwrap();
            coord.world_runtime.set_item_location(id, dayz_world::wire_codec::CreateLocation::Attachment {
                parent_net_id: car_oid, slot_id: slot as i32 + 1,
            });
        }
        let tx_before_create = tx_log.borrow().len();
        coord.force_replication_refresh = true;
        advance_and_tick(&mut coord, &mut input, 1_500);
        let mut saw_create_car = false;
        let mut saw_create_boat = false;
        for (dest, wire) in &tx_log.borrow()[tx_before_create..] {
            if *dest != peer_src {
                continue;
            }
            let mut dec = [0u8; 4096];
            let mut used = dec.len() as u64;
            if peers[0]
                .client
                .receive_local(server_addr, wire, &mut dec, &mut used)
                .is_ok()
                && used > 24
                && let Ok(msgs) = decode_message_packet(&dec[24..used as usize])
            {
                for m in msgs {
                    match m {
                        ReplicationMessage::CreateCar(c) if c.vehicle.object_id == car_oid => {
                            saw_create_car = true;
                        }
                        ReplicationMessage::CreateBoat(b) if b.vehicle.object_id == boat_oid => {
                            saw_create_boat = true;
                        }
                        ReplicationMessage::MessagesBatch(items) => {
                            for sub in &items {
                                if let ReplicationMessage::CreateCar(c) = sub
                                    && c.vehicle.object_id == car_oid
                                {
                                    saw_create_car = true;
                                } else if let ReplicationMessage::CreateBoat(b) = sub
                                    && b.vehicle.object_id == boat_oid
                                {
                                    saw_create_boat = true;
                                }
                            }
                        }
                        _ => {}
                    }
                }
            }
        }
        assert!(saw_create_car, "expected CreateCar(62) for OffroadHatchback");
        assert!(saw_create_boat, "expected CreateBoat(64) for Boat_01_Orange");

        // 2. Get into OffroadHatchback -> verify UpdateCar(63) crew contains player OID.
        let p_oid = coord.sessions.get(&sess).unwrap().world_object_id.unwrap();
        let mut pw_get_in = ParamsWriter::new();
        pw_get_in.write_int(1); // INPUT_UDT_STANDARD_ACTION_START
        pw_get_in.write_int(268); // ActionGetInTransport
        pw_get_in.write_network_id(0);
        pw_get_in.write_network_id(car_oid);
        pw_get_in.write_network_id(0);
        pw_get_in.write_int(0);
        pw_get_in.write_vec3(car_start_pos).unwrap();
        pw_get_in.write_int(1);
        let tx_before_crew = tx_log.borrow().len();
        coord.dispatch_client_udt_entry(&mut input, sess, &pw_get_in.into_bytes(), peer_src, &journal);
        assert_eq!(coord.sessions.get(&sess).unwrap().seated_vehicle_oid, Some(car_oid));
        let mut saw_crew = false;
        for (dest, wire) in &tx_log.borrow()[tx_before_crew..] {
            if *dest != peer_src {
                continue;
            }
            let mut dec = [0u8; 4096];
            let mut used = dec.len() as u64;
            if peers[0]
                .client
                .receive_local(server_addr, wire, &mut dec, &mut used)
                .is_ok()
                && used > 24
                && let Ok(msgs) = decode_message_packet(&dec[24..used as usize])
                && msgs.iter().any(|m| {
                    matches!(m, ReplicationMessage::UpdateCar(uc) if uc.vehicle.object_id == car_oid && uc.crew.as_ref().is_some_and(|c| c.contains(&p_oid)))
                })
            {
                saw_crew = true;
            }
        }
        assert!(saw_crew, "expected UpdateCar(63) crew containing player OID");

        // 3. Detach SparkPlug -> engine start fails -> reattach -> engine starts.
        let mut pw_detach = ParamsWriter::new();
        pw_detach.write_int(8); // INPUT_UDT_INVENTORY
        pw_detach.write_int(0); // MOVE
        pw_detach.write_int(2); // src ATTACHMENT
        pw_detach.write_network_id(car_oid);
        pw_detach.write_network_id(plug_oid);
        pw_detach.write_int(0);
        pw_detach.write_int(4); // dst HANDS
        pw_detach.write_network_id(p_oid);
        pw_detach.write_network_id(plug_oid);
        coord.dispatch_client_udt_entry(&mut input, sess, &pw_detach.into_bytes(), peer_src, &journal);
        assert!(!coord.vehicles.get(&car_nid).unwrap().parts.has_ignition_plug);

        let mut pw_start = ParamsWriter::new();
        pw_start.write_int(1);
        pw_start.write_int(189); // ActionStartEngine
        pw_start.write_int(2);
        let start_bytes = pw_start.into_bytes();
        coord.dispatch_client_udt_entry(&mut input, sess, &start_bytes, peer_src, &journal);
        advance_and_tick(&mut coord, &mut input, 1_100);
        assert!(!coord.vehicles.get(&car_nid).unwrap().engine_on);

        let mut pw_reattach = ParamsWriter::new();
        pw_reattach.write_int(8); // INPUT_UDT_INVENTORY
        pw_reattach.write_int(0); // MOVE
        pw_reattach.write_int(4); // src HANDS
        pw_reattach.write_network_id(p_oid);
        pw_reattach.write_network_id(plug_oid);
        pw_reattach.write_int(2); // dst ATTACHMENT
        pw_reattach.write_network_id(car_oid);
        pw_reattach.write_network_id(plug_oid);
        pw_reattach.write_int(0);
        coord.dispatch_client_udt_entry(&mut input, sess, &pw_reattach.into_bytes(), peer_src, &journal);
        assert!(coord.vehicles.get(&car_nid).unwrap().parts.has_ignition_plug);

        coord.dispatch_client_udt_entry(&mut input, sess, &start_bytes, peer_src, &journal);
        advance_and_tick(&mut coord, &mut input, 1_100);
        assert!(coord.vehicles.get(&car_nid).unwrap().engine_on);

        // 4. Drive forward via UpdateNetworkInputActions(9) -> moves vehicle + player + emits UpdatePositionVehicle(37) + burns fuel.
        let fuel_before = coord.vehicles.get(&car_nid).unwrap().fluids.fuel_l;
        let drive_pkt = |ts| ReplicationMessage::UpdateNetworkInputActions(UpdateNetworkInputActionsMsg {
            input_data: NetworkInputData {
                frame_or_timestamp: ts,
                chunks: vec![NetworkInputChunk {
                    chunk_id: 1,
                    bit_001: Some(vec![InputU8Sample::from_unit_f32(UA_MOVE_FORWARD as i32, 1.0)]),
                    ..Default::default()
                }],
            },
            latest_move: Vec::new(),
        })
        .encode_framed()
        .unwrap();
        let tx_before_drive = tx_log.borrow().len();
        for ts in 42..50 {
            coord.handle_game_message(&mut input, sess, peer_src, &drive_pkt(ts), &journal);
            advance_and_tick(&mut coord, &mut input, 100);
        }
        let car_moved_pos = coord.vehicles.get(&car_nid).unwrap().position;
        assert!(
            (car_moved_pos[2] - car_start_pos[2]).abs() > 0.5,
            "vehicle must advance along forward axis when driven"
        );
        assert!(coord.vehicles.get(&car_nid).unwrap().fluids.fuel_l < fuel_before);
        let player_sim_pos = coord.enforce_mission.player_sim(&uid0).unwrap().position;
        assert!((player_sim_pos.z - car_moved_pos[2]).abs() < 2.0);
        let mut saw_upd_pos = false;
        for (dest, wire) in &tx_log.borrow()[tx_before_drive..] {
            if *dest != peer_src {
                continue;
            }
            let mut dec = [0u8; 4096];
            let mut used = dec.len() as u64;
            if peers[0]
                .client
                .receive_local(server_addr, wire, &mut dec, &mut used)
                .is_ok()
                && used > 24
                && let Ok(msgs) = decode_message_packet(&dec[24..used as usize])
                && msgs.iter().any(|m| matches!(m, ReplicationMessage::UpdatePositionVehicle(u) if u.object_id == car_oid))
            {
                saw_upd_pos = true;
            }
        }
        assert!(saw_upd_pos, "expected UpdatePositionVehicle(37) while driving");

        // 5. Fill fuel, toggle lights, toggle door, switch seat, exit vehicle.
        let can = coord.world_runtime.spawn_world_object(NetworkObjectSpec {
            kind: EntityKind::Item,
            shape: "CanisterGasoline".to_owned(),
            position: car_moved_pos,
            parent_net_id: coord.sessions[&sess].world_net_id,
            ..Default::default()
        }, now_ms).unwrap();
        let can_oid = coord.world_runtime.registry().get(can).unwrap().object_id;
        coord.world_runtime.set_item_location(can, dayz_world::wire_codec::CreateLocation::Hands {
            parent_net_id: p_oid,
        });
        let mut pw_fill = ParamsWriter::new();
        pw_fill.write_int(1);
        pw_fill.write_int(186); // ActionFillFuel
        pw_fill.write_network_id(can_oid);
        pw_fill.write_network_id(car_oid);
        pw_fill.write_network_id(0);
        pw_fill.write_int(0);
        pw_fill.write_vec3(car_moved_pos).unwrap();
        pw_fill.write_int(3);
        coord.dispatch_client_udt_entry(&mut input, sess, &pw_fill.into_bytes(), peer_src, &journal);
        advance_and_tick(&mut coord, &mut input, 2_600);
        let filled_fuel = coord.vehicles.get(&car_nid).unwrap().fluids.fuel_l;
        assert!(filled_fuel > fuel_before);
        assert!((coord.world_runtime.item_quantity(can).unwrap().quantity - 10_000.).abs() < 0.01);

        // Move the partly used can into vehicle cargo, never into a crew seat.
        let mut cargo = ParamsWriter::new();
        cargo.write_int(8);
        cargo.write_int(0);
        cargo.write_int(4);
        cargo.write_network_id(p_oid);
        cargo.write_network_id(can_oid);
        cargo.write_int(6);
        cargo.write_network_id(car_oid);
        cargo.write_network_id(can_oid);
        cargo.write_int(0);
        coord.dispatch_client_udt_entry(&mut input, sess, &cargo.into_bytes(), peer_src, &journal);
        assert_eq!(coord.world_runtime.registry().get(can).unwrap().parent_net_id, Some(car_nid));
        assert_eq!(coord.vehicles[&car_nid].driver_oid(), Some(p_oid));
        let mut pw_lights = ParamsWriter::new();
        pw_lights.write_int(1);
        pw_lights.write_int(303); // ActionSwitchLights
        pw_lights.write_int(4);
        coord.dispatch_client_udt_entry(&mut input, sess, &pw_lights.into_bytes(), peer_src, &journal);
        assert!(coord.vehicles.get(&car_nid).unwrap().headlights_on);

        let mut pw_door = ParamsWriter::new();
        pw_door.write_int(1);
        pw_door.write_int(275); // ActionOpenCarDoorsOutside
        pw_door.write_network_id(car_oid);
        pw_door.write_network_id(0);
        pw_door.write_int(0);
        pw_door.write_vec3(car_moved_pos).unwrap();
        pw_door.write_int(5);
        coord.dispatch_client_udt_entry(&mut input, sess, &pw_door.into_bytes(), peer_src, &journal);
        assert_ne!(coord.vehicles.get(&car_nid).unwrap().parts.doors_open_mask, 0);

        let mut pw_switch = ParamsWriter::new();
        pw_switch.write_int(1);
        pw_switch.write_int(51); // ActionSwitchSeats
        pw_switch.write_network_id(0);
        pw_switch.write_network_id(car_oid);
        pw_switch.write_network_id(0);
        pw_switch.write_int(1);
        pw_switch.write_vec3(car_moved_pos).unwrap();
        pw_switch.write_int(6);
        coord.dispatch_client_udt_entry(&mut input, sess, &pw_switch.into_bytes(), peer_src, &journal);
        assert_eq!(coord.sessions.get(&sess).unwrap().seated_seat_index, Some(1));

        let mut pw_out = ParamsWriter::new();
        pw_out.write_int(1);
        pw_out.write_int(277); // ActionGetOutTransport
        pw_out.write_network_id(0);
        pw_out.write_int(7);
        pw_out.write_bool(false);
        coord.dispatch_client_udt_entry(&mut input, sess, &pw_out.into_bytes(), peer_src, &journal);
        assert_eq!(coord.sessions.get(&sess).unwrap().seated_vehicle_oid, None);

        // Re-enter at rest and strike a thin wall. Both seat indices, the
        // session and driver input must clear even if the first substep hits.
        advance_and_tick(&mut coord, &mut input, 1_000);
        let [x,y,z] = coord.vehicles[&car_nid].position;
        let mut enter = ParamsWriter::new();
        enter.write_int(1);
        enter.write_int(268);
        enter.write_network_id(0);
        enter.write_network_id(car_oid);
        enter.write_network_id(0);
        enter.write_int(0);
        enter.write_vec3([x,y,z]).unwrap();
        enter.write_int(8);
        coord.dispatch_client_udt_entry(&mut input, sess, &enter.into_bytes(), peer_src, &journal);
        assert_eq!(coord.vehicles[&car_nid].driver_oid(), Some(p_oid));
        coord.vehicles.get_mut(&car_nid).unwrap().speed_ms = 18.;
        coord.static_building_colliders = dayz_world::StaticBuildingColliderIndex::from_colliders(vec![
            dayz_world::StaticBuildingCollider {
                building_oid: 900, min:[x-4.,y,z+2.2], max:[x+4.,y+4.,z+2.25]
            }
        ]);
        let before = coord.enforce_mission.player_sim(&uid0).unwrap().vitals.health;
        coord.handle_game_message(&mut input, sess, peer_src, &drive_pkt(51), &journal);
        advance_and_tick(&mut coord, &mut input, 100);
        assert!(coord.enforce_mission.player_sim(&uid0).unwrap().vitals.health < before);
        assert!(!coord.vehicles[&car_nid].has_any_occupant());
        assert!(!coord.player_vehicle_seat.contains_key(&p_oid));
        assert!(!coord.vehicle_driver_inputs.contains_key(&car_nid));
        assert_eq!(coord.sessions[&sess].seated_vehicle_oid, None);
        assert_eq!(coord.sessions[&sess].seated_seat_index, None);

        // Flush VH01 state for car + boat before restart.
        coord.persist_vehicle_state(car_nid);
        coord.persist_vehicle_state(boat_nid);
        coord.flush_persistence_on_shutdown();
    }

    // 6. Restart server from persistence and verify VehicleRuntimeState VH01 fields restore cleanly.
    let players_db2 = AsyncFilePlayersDb::open(&persistence_dir).unwrap();
    let world_store2 = AsyncWorldObjectStore::open(&persistence_dir).unwrap();
    let coord2 = super::stage4::Stage4Coordinator::from_dedicated_config_live(
        &cfg,
        Some(&root),
        players_db2,
        world_store2,
        false,
    );
    let restored_car = coord2
        .vehicles
        .values()
        .find(|v| v.classname == "OffroadHatchback")
        .expect("reloaded OffroadHatchback");
    let root = coord2.vehicle_by_object_id[&restored_car.object_id];
    assert!(coord2.world_runtime.registry().children_of(root).iter().any(|&id| {
        coord2.world_runtime.registry().get(id).unwrap().shape == "CanisterGasoline"
            && coord2.world_runtime.item_quantity(id).unwrap().quantity == 10_000.
    }));
    assert!(restored_car.chassis_health01 < 1.);
    assert!(!restored_car.has_any_occupant());
    assert!(restored_car.headlights_on);
    assert_ne!(restored_car.parts.doors_open_mask, 0);
    assert!(
        (restored_car.position[2] - car_start_pos[2]).abs() > 0.5,
        "driven car position must persist across restart"
    );
    assert!(coord2.vehicles.values().any(|v| v.classname == "Boat_01_Orange"));
    let _ = (car_oid, boat_oid);
}

#[test]
fn p0_wave_b_combat_anticheat_armor_and_phase_c_sigver() {
    use super::action_manager::{InventoryUdtMove, WireInventoryLocation};
    use dayz_config::{
        admin_lists::{AccessControlLists, BeServerConfig},
        beta_config::DedicatedServerConfig,
        cli_compat::DedicatedCliArgs,
        messages_xml::MessagesConfig,
    };
    use dayz_enforce::{
        combat::{BallisticProfile, HitZone},
        storage_file::AsyncFilePlayersDb,
        world_storage::AsyncWorldObjectStore,
    };
    use dayz_world::{
        CreatureKind,
        entity::{EntityKind, NetworkObjectSpec},
        replication_wire::{FireWeaponMsg, FirearmDamageMsg, ReplicationMessage, ShotEventBatchMsg, ShotEventMsg},
    };

    let root = diagnostic_report_case();
    let persistence_dir = root.join("storage_p0_b");
    let mpmissions = root.join("mpmissions");
    std::fs::create_dir_all(&persistence_dir).unwrap();
    std::fs::create_dir_all(mpmissions.join("dayzOffline.chernarusplus")).unwrap();
    let cfg = DedicatedServerConfig::from_raw_texts(
        "hostname=\"WaveB\"; maxPlayers=4; verifySignatures=0; class Missions { class DayZ { template=\"dayzOffline.chernarusplus\"; }; };",
        DedicatedCliArgs {
            persistence_dir: Some(persistence_dir.clone()),
            ..Default::default()
        },
        &mpmissions,
        "<types/>",
        FALLBACK_CHERNARUS_SPAWN_XML,
    )
    .unwrap()
    .with_ops_configs(
        MessagesConfig::default(),
        None,
        BeServerConfig::default(),
        None,
        AccessControlLists::default(),
        None,
        None,
    )
    .unwrap();

    let players_db = AsyncFilePlayersDb::open(&persistence_dir).unwrap();
    let world_store = AsyncWorldObjectStore::open(&persistence_dir).unwrap();
    let mut coord = super::stage4::Stage4Coordinator::from_dedicated_config_live(
        &cfg,
        Some(&root),
        players_db,
        world_store,
        false,
    );
    let journal = Rc::new(RefCell::new(Vec::new()));
    let (_server_addr, mut input, _sp, _tx_log, peers) =
        spawn_paired_multi_peers(2, 38110, &mut coord, &journal);
    let sess0 = peers[0].session;
    let src0 = peers[0].source;
    let uid0 = peers[0].uid.clone();
    let sess1 = peers[1].session;
    let uid1 = peers[1].uid.clone();
    let p0_pos = coord.sessions.get(&sess0).unwrap().spawn_pos;
    let p0_nid = coord.sessions.get(&sess0).unwrap().world_net_id.unwrap();
    let p0_oid = coord.sessions.get(&sess0).unwrap().world_object_id.unwrap();
    let p1_nid = coord.sessions.get(&sess1).unwrap().world_net_id.unwrap();
    let p1_oid = coord.sessions.get(&sess1).unwrap().world_object_id.unwrap();
    let now_ms = coord.elapsed_ms();

    // Place a zombie directly in front of player 0 and player 1 nearby.
    let zed_pos = [p0_pos[0], p0_pos[1], p0_pos[2] + 1.5];
    let zed_cid = coord
        .creature_ai
        .spawn_agent(
            CreatureKind::Infected,
            "ZmbM_HermitSkinny_Base",
            zed_pos,
            0.0,
            coord.terrain.as_ref(),
        )
        .unwrap();
    let zed_nid = coord
        .world_runtime
        .spawn_world_object(
            NetworkObjectSpec {
                kind: EntityKind::DayZCreature,
                shape: "ZmbM_HermitSkinny_Base".to_owned(),
                position: zed_pos,
                ..Default::default()
            },
            now_ms,
        )
        .unwrap();
    let zed_oid = coord.world_runtime.registry().get(zed_nid).unwrap().object_id;
    coord.creature_ai.bind_net_id(zed_cid, zed_nid);
    coord.creature_bindings.insert(zed_cid, (zed_nid, zed_oid));
    coord.creature_by_net_id.insert(zed_nid, zed_cid);
    coord.creature_by_object_id.insert(zed_oid, zed_cid);

    // 1. Malformed combat packets (MSG_IMPACT_EFFECTS_28 = 28, MSG_SHOT_EVENT_BATCH = 111) deal ZERO damage.
    let zed_hp_before = coord.creature_ai.agent(zed_cid).unwrap().health;
    coord.handle_raw_game_message(&mut input, sess0, src0, 28, &[28, 0xFF, 0xFE, 0xFD], &journal);
    coord.handle_raw_game_message(&mut input, sess0, src0, 111, &[111, 0xFF, 0xFE, 0xFD], &journal);
    assert_eq!(coord.creature_ai.agent(zed_cid).unwrap().health, zed_hp_before);
    assert!(coord.combat_anticheat_denials >= 2);

    // 2. Spoofed ShotEventBatch(111) without valid FireWeapon(29) deals ZERO damage.
    let spoof_batch = ReplicationMessage::ShotEventBatch(ShotEventBatchMsg {
        response: false,
        events: vec![Some(ShotEventMsg {
            source_oid: 999_999,
            projectile_id: [1; 6],
            terminate: true,
            simulation_time: 100,
            in_pos: p0_pos,
            in_speed: [0.0, 0.0, 680.0],
            out_pos: [p0_pos[0], p0_pos[1], p0_pos[2] + 1.5],
            out_speed: [0.0, 0.0, 680.0],
            hits: vec![Some(FirearmDamageMsg {
                target_oid: zed_oid,
                components: vec![0],
                proxies: Vec::new(),
                packed_flags: 0,
                hit_obj_pos: [p0_pos[0], p0_pos[1], p0_pos[2] + 1.5],
                hit_obj_rot_raw: 0,
                in_pos: [p0_pos[0], p0_pos[1], p0_pos[2] + 1.5],
                in_speed: [0.0, 0.0, 680.0],
                out_pos: [p0_pos[0], p0_pos[1], p0_pos[2] + 1.5],
                ..Default::default()
            })],
        })],
    })
    .encode_framed()
    .unwrap();
    coord.handle_game_message(&mut input, sess0, src0, &spoof_batch, &journal);
    assert_eq!(coord.creature_ai.agent(zed_cid).unwrap().health, zed_hp_before);

    // 3. Valid FireWeapon(29) on owned chambered weapon + ShotEventBatch(111) deals damage once.
    let rifle_nid = coord
        .world_runtime
        .spawn_world_object(
            NetworkObjectSpec {
                kind: EntityKind::Item,
                shape: "AKM".to_owned(),
                position: p0_pos,
                parent_net_id: Some(p0_nid),
                ..Default::default()
            },
            now_ms,
        )
        .unwrap();
    let rifle_oid = coord.world_runtime.registry().get(rifle_nid).unwrap().object_id;
    coord.session_hands_item.insert(sess0, rifle_oid);
    {
        let w = coord.ensure_weapon_state_mut(rifle_nid, "AKM");
        w.chambered = true;
        w.chamber_fired_out = false;
    }
    let fire_pkt = ReplicationMessage::FireWeapon(FireWeaponMsg {
        weapon_oid: rifle_oid,
        weapon_type: "AKM".to_owned(),
        muzzle: 0,
        mode: 0,
        pos: p0_pos,
        weapon_sound_ext_index: 0,
        shooter_inside_building: false,
        shooter_inside_vehicle: false,
        obstruction: 0.0,
        occlusion: 0.0,
    })
    .encode_framed()
    .unwrap();
    coord.handle_game_message(&mut input, sess0, src0, &fire_pkt, &journal);
    assert!(coord.recent_firearm_shots.get(&sess0).is_some_and(|q| !q.is_empty()));
    // A different source cannot spend the pending shot from the held item.
    coord.handle_game_message(&mut input, sess0, src0, &spoof_batch, &journal);
    assert_eq!(
        coord.creature_ai.agent(zed_cid).unwrap().health,
        zed_hp_before
    );
    assert_eq!(coord.recent_firearm_shots[&sess0].len(), 1);
    let valid_batch = ReplicationMessage::ShotEventBatch(ShotEventBatchMsg {
        response: false,
        events: vec![Some(ShotEventMsg {
            source_oid: rifle_oid,
            projectile_id: [2; 6],
            terminate: true,
            simulation_time: 120,
            in_pos: [p0_pos[0], p0_pos[1] + 1.2, p0_pos[2]],
            in_speed: [0.0, 0.0, 680.0],
            out_pos: [p0_pos[0], p0_pos[1] + 1.2, p0_pos[2] + 1.5],
            out_speed: [0.0, 0.0, 680.0],
            hits: vec![Some(FirearmDamageMsg {
                target_oid: zed_oid,
                components: vec![0],
                proxies: Vec::new(),
                packed_flags: 0,
                hit_obj_pos: [p0_pos[0], p0_pos[1] + 1.2, p0_pos[2] + 1.5],
                hit_obj_rot_raw: 0,
                in_pos: [p0_pos[0], p0_pos[1] + 1.2, p0_pos[2] + 1.5],
                in_speed: [0.0, 0.0, 680.0],
                out_pos: [p0_pos[0], p0_pos[1] + 1.2, p0_pos[2] + 1.5],
                ..Default::default()
            })],
        })],
    })
    .encode_framed()
    .unwrap();
    coord.handle_game_message(&mut input, sess0, src0, &valid_batch, &journal);
    assert!(coord.creature_ai.agent(zed_cid).unwrap().health < zed_hp_before);
    assert!(coord.recent_firearm_shots.get(&sess0).is_none_or(|q| q.is_empty()));

    // 4. Live ArmorProfile from equipped PlateCarrierVest + BallisticHelmet reduces damage vs none.
    let vest_nid = coord
        .world_runtime
        .spawn_world_object(
            NetworkObjectSpec {
                kind: EntityKind::Item,
                shape: "PlateCarrierVest".to_owned(),
                position: p0_pos,
                parent_net_id: Some(p0_nid),
                ..Default::default()
            },
            now_ms,
        )
        .unwrap();
    let helm_nid = coord
        .world_runtime
        .spawn_world_object(
            NetworkObjectSpec {
                kind: EntityKind::Item,
                shape: "BallisticHelmet_Black".to_owned(),
                position: p0_pos,
                parent_net_id: Some(p0_nid),
                ..Default::default()
            },
            now_ms,
        )
        .unwrap();
    coord.item_health.insert(vest_nid, 100.0);
    coord.item_health.insert(helm_nid, 100.0);
    coord.recompute_session_armor(sess0);
    let sess0_armor = coord.sessions.get(&sess0).unwrap().armor;
    assert!(sess0_armor.torso_mitigation > 0.5 && sess0_armor.head_mitigation > 0.5);
    let (h_mit, _) = sess0_armor.effective_mitigation(HitZone::Torso);
    assert!(h_mit > 0.5);
    coord.item_health.insert(vest_nid, 50.0);
    let damaged = coord.compute_armor_profile_for_player(p0_nid);
    assert_eq!(damaged.torso_mitigation, sess0_armor.torso_mitigation * 0.5);
    assert_eq!(damaged.head_mitigation, sess0_armor.head_mitigation);

    // 5. Inventory UDT anti-cheat: far ground item (>4.5m), theft from living player, & cycle rejected; near ground pickup allowed.
    let far_item_nid = coord
        .world_runtime
        .spawn_world_object(
            NetworkObjectSpec {
                kind: EntityKind::Item,
                shape: "Apple".to_owned(),
                position: [p0_pos[0] + 25.0, p0_pos[1], p0_pos[2]],
                ..Default::default()
            },
            now_ms,
        )
        .unwrap();
    let far_oid = coord.world_runtime.registry().get(far_item_nid).unwrap().object_id;
    let far_mv = InventoryUdtMove {
        item_oid: far_oid,
        src: None,
        dst: WireInventoryLocation::Hands {
            parent_oid: p0_oid,
            item_oid: far_oid,
        },
    };
    assert!(coord.validate_inventory_udt_move(&uid0, Some(p0_nid), p0_oid, p0_pos, &far_mv).is_err());

    let p1_item_nid = coord
        .world_runtime
        .spawn_world_object(
            NetworkObjectSpec {
                kind: EntityKind::Item,
                shape: "Rag".to_owned(),
                position: p0_pos,
                parent_net_id: Some(p1_nid),
                ..Default::default()
            },
            now_ms,
        )
        .unwrap();
    let p1_item_oid = coord.world_runtime.registry().get(p1_item_nid).unwrap().object_id;
    let steal_mv = InventoryUdtMove {
        item_oid: p1_item_oid,
        src: None,
        dst: WireInventoryLocation::Hands {
            parent_oid: p0_oid,
            item_oid: p1_item_oid,
        },
    };
    assert!(coord.validate_inventory_udt_move(&uid0, Some(p0_nid), p0_oid, p0_pos, &steal_mv).is_err());

    let bag_nid = coord
        .world_runtime
        .spawn_world_object(
            NetworkObjectSpec {
                kind: EntityKind::Item,
                shape: "MountainBag_Green".to_owned(),
                position: p0_pos,
                parent_net_id: Some(p0_nid),
                ..Default::default()
            },
            now_ms,
        )
        .unwrap();
    let bag_oid = coord.world_runtime.registry().get(bag_nid).unwrap().object_id;
    let cycle_mv = InventoryUdtMove {
        item_oid: bag_oid,
        src: None,
        dst: WireInventoryLocation::Cargo {
            parent_oid: bag_oid,
            item_oid: bag_oid,
            idx: 0,
            row: 0,
            col: 0,
            flip: false,
        },
    };
    assert!(coord.validate_inventory_udt_move(&uid0, Some(p0_nid), p0_oid, p0_pos, &cycle_mv).is_err());

    let near_item_nid = coord
        .world_runtime
        .spawn_world_object(
            NetworkObjectSpec {
                kind: EntityKind::Item,
                shape: "Pear".to_owned(),
                position: [p0_pos[0] + 1.0, p0_pos[1], p0_pos[2]],
                ..Default::default()
            },
            now_ms,
        )
        .unwrap();
    let near_oid = coord.world_runtime.registry().get(near_item_nid).unwrap().object_id;
    let near_mv = InventoryUdtMove {
        item_oid: near_oid,
        src: None,
        dst: WireInventoryLocation::Hands {
            parent_oid: p0_oid,
            item_oid: near_oid,
        },
    };
    assert!(coord.validate_inventory_udt_move(&uid0, Some(p0_nid), p0_oid, p0_pos, &near_mv).is_ok());

    // Thrown ground item within physical throw envelope reconciles client PhysX roll/bounce offset,
    // while far-away pickups (both non-thrown and outside throw envelope) remain rejected.
    let thrown_start = [p0_pos[0], p0_pos[1] + 1.35, p0_pos[2]];
    let thrown_apple_nid = coord
        .world_runtime
        .spawn_world_object(
            NetworkObjectSpec {
                kind: EntityKind::Item,
                shape: "Apple".to_owned(),
                position: [p0_pos[0] + 25.0, p0_pos[1], p0_pos[2]],
                ..Default::default()
            },
            now_ms,
        )
        .unwrap();
    let thrown_apple_oid = coord
        .world_runtime
        .registry()
        .get(thrown_apple_nid)
        .unwrap()
        .object_id;
    coord.recently_thrown_items.insert(
        thrown_apple_nid,
        super::stage4::ThrownItemEnvelope {
            start_pos: thrown_start,
            max_radius_m: 50.0,
            thrown_at_ms: now_ms,
        },
    );
    let client_rolled_pos = [p0_pos[0] + 15.0, p0_pos[1], p0_pos[2]];
    let player_at_apple = [client_rolled_pos[0] + 1.2, p0_pos[1], p0_pos[2]];
    let rolled_take_mv = InventoryUdtMove {
        item_oid: thrown_apple_oid,
        src: Some(WireInventoryLocation::Ground {
            item_oid: thrown_apple_oid,
            position: client_rolled_pos,
            dir: [0.0, 0.0, 0.0, 1.0],
        }),
        dst: WireInventoryLocation::Hands {
            parent_oid: p0_oid,
            item_oid: thrown_apple_oid,
        },
    };
    // Player 10 m away from client ground pos (and 20 m from server pos) must still be rejected.
    assert!(
        coord
            .validate_inventory_udt_move(
                &uid0,
                Some(p0_nid),
                p0_oid,
                [client_rolled_pos[0] - 10.0, p0_pos[1], p0_pos[2]],
                &rolled_take_mv,
            )
            .is_err()
    );
    // Player 80 m away (outside throw envelope) must still be rejected.
    assert!(
        coord
            .validate_inventory_udt_move(
                &uid0,
                Some(p0_nid),
                p0_oid,
                [thrown_start[0] + 80.0, p0_pos[1], p0_pos[2]],
                &InventoryUdtMove {
                    item_oid: thrown_apple_oid,
                    src: None,
                    dst: WireInventoryLocation::Hands {
                        parent_oid: p0_oid,
                        item_oid: thrown_apple_oid,
                    },
                },
            )
            .is_err()
    );
    // Player standing next to the rolled Apple within the throw envelope succeeds & reconciles transform.
    assert!(
        coord
            .validate_inventory_udt_move(&uid0, Some(p0_nid), p0_oid, player_at_apple, &rolled_take_mv)
            .is_ok()
    );
    assert_eq!(
        coord.world_runtime.registry().get(thrown_apple_nid).unwrap().position,
        client_rolled_pos
    );
    // Normal (non-thrown) ground loot 10 m away remains rejected.
    let unthrown_far_nid = coord
        .world_runtime
        .spawn_world_object(
            NetworkObjectSpec {
                kind: EntityKind::Item,
                shape: "Pear".to_owned(),
                position: [p0_pos[0] + 25.0, p0_pos[1], p0_pos[2]],
                ..Default::default()
            },
            now_ms,
        )
        .unwrap();
    let unthrown_far_oid = coord
        .world_runtime
        .registry()
        .get(unthrown_far_nid)
        .unwrap()
        .object_id;
    assert!(
        coord
            .validate_inventory_udt_move(
                &uid0,
                Some(p0_nid),
                p0_oid,
                player_at_apple,
                &InventoryUdtMove {
                    item_oid: unthrown_far_oid,
                    src: Some(WireInventoryLocation::Ground {
                        item_oid: unthrown_far_oid,
                        position: client_rolled_pos,
                        dir: [0.0, 0.0, 0.0, 1.0],
                    }),
                    dst: WireInventoryLocation::Hands {
                        parent_oid: p0_oid,
                        item_oid: unthrown_far_oid,
                    },
                },
            )
            .is_err()
    );

    // 6. Phase C FileSignatureAsk(87) and raw SegmentedData rejection paths work fail-closed.
    {
        use dayz_pbo::{
            bisign::{BikeyAllowlist, BikeyMetadata},
            catalog::{PboCatalog, PboScanConfig},
            session_verifier::{PboSessionVerifier, PboSessionVerifierConfig, SigVerMode},
            verify::{PboVerificationEngine, PboVerificationPolicy, SignatureVerificationLevel},
            wire::{CompressionType, PBO_CHANNEL_MANIFEST, encode_segmented_outbound},
            wire_structured::FileSignatureAnswerMessage,
        };

        // Write minimal valid `scripts.pbo` + `.bikey` into temp dir and scan via PboCatalog.
        let pbo_dir = root.join("pbo_test_dta");
        std::fs::create_dir_all(&pbo_dir).unwrap();
        let mut pbo_raw = Vec::new();
        pbo_raw.push(0);
        pbo_raw.extend_from_slice(&0x5665_7273u32.to_le_bytes());
        pbo_raw.extend_from_slice(&[0u8; 16]);
        pbo_raw.extend_from_slice(b"prefix\0scripts\\\0\0");
        pbo_raw.extend_from_slice(b"init.c\0");
        pbo_raw.extend_from_slice(&0u32.to_le_bytes());
        pbo_raw.extend_from_slice(&4u32.to_le_bytes());
        pbo_raw.extend_from_slice(&0u32.to_le_bytes());
        pbo_raw.extend_from_slice(&0u32.to_le_bytes());
        pbo_raw.extend_from_slice(&4u32.to_le_bytes());
        pbo_raw.extend_from_slice(&[0u8; 21]);
        pbo_raw.extend_from_slice(b"void");
        let pbo_sha = [0xAAu8; 20];
        pbo_raw.push(0);
        pbo_raw.extend_from_slice(&pbo_sha);
        std::fs::write(pbo_dir.join("scripts.pbo"), &pbo_raw).unwrap();

        let mut bikey_blob = Vec::with_capacity(148);
        bikey_blob.extend_from_slice(&0x0000_0006u32.to_le_bytes());
        bikey_blob.extend_from_slice(&0x0000_2400u32.to_le_bytes());
        bikey_blob.extend_from_slice(b"RSA1");
        bikey_blob.extend_from_slice(&1024u32.to_le_bytes());
        bikey_blob.extend_from_slice(&65537u32.to_le_bytes());
        bikey_blob.extend(std::iter::repeat_n(0x11u8, 128));
        let mut bikey_bytes = Vec::new();
        bikey_bytes.extend_from_slice(b"sigkey\0");
        bikey_bytes.extend_from_slice(&(bikey_blob.len() as u32).to_le_bytes());
        bikey_bytes.extend_from_slice(&bikey_blob);

        let catalog = PboCatalog::scan_directory(&pbo_dir, &PboScanConfig::default()).unwrap();
        let mut allowlist = BikeyAllowlist::new();
        allowlist.insert(BikeyMetadata::parse(&bikey_bytes).unwrap());
        let engine = PboVerificationEngine::new(
            catalog.clone(),
            PboVerificationPolicy {
                signature_level: SignatureVerificationLevel::Strict,
                require_client_gproj_hash: false,
                allowed_bikeys: allowlist,
                ..PboVerificationPolicy::default()
            },
        );
        let mut verifier = PboSessionVerifier::new(
            engine.clone(),
            PboSessionVerifierConfig {
                mode: SigVerMode::Strict,
                require_client_gproj_hash: false,
                ..PboSessionVerifierConfig::default()
            },
        );
        let _ = verifier.start(1, 1000).unwrap();
        coord.pbo_verifiers.insert(sess0, verifier);

        // Tampered raw SegmentedData frame carrying an unauthorized PBO must fail closed and reject.
        let bad_manifest = dayz_pbo::wire::PboManifestMessage {
            entries: vec![dayz_pbo::wire::PboManifestEntry {
                entry_id: 1,
                name: b"evil_cheat\\".to_vec(),
                path: Vec::new(),
                signature: vec![0x99; 20],
                hash: b"cheat.pbo".to_vec(),
            }],
            gproj_hash: None,
        }
        .encode()
        .unwrap();
        let raw_frames = encode_segmented_outbound(
            2,
            PBO_CHANNEL_MANIFEST,
            1,
            bad_manifest.len() as u32,
            CompressionType::Raw,
            &bad_manifest,
        )
        .unwrap();
        let rej_before = coord.pbo_verifications_rejected;
        coord.handle_raw_segmented_frame(&mut input, sess0, src0, &raw_frames[0], &journal);
        assert_eq!(coord.pbo_verifications_rejected, rej_before + 1);
        assert!(coord.sessions.get(&sess0).is_none());

        // Also test FileSignatureAnswer(88) tamper rejection on sess1.
        let mut verifier1 = PboSessionVerifier::new(
            engine,
            PboSessionVerifierConfig {
                mode: SigVerMode::Strict,
                require_client_gproj_hash: false,
                ..PboSessionVerifierConfig::default()
            },
        );
        let _ = verifier1.start(2, 1000).unwrap();
        coord.pbo_verifiers.insert(sess1, verifier1);
        assert!(coord.trigger_session_file_ask(&mut input, sess1, "scripts.pbo", 2));
        let bad_ans = FileSignatureAnswerMessage {
            file_name: "scripts.pbo".to_owned(),
            key_name: "sigkey".to_owned(),
            key_content: bikey_bytes,
            signature: vec![0x42; 128],
            data_to_hash: vec![0xBB; 20],
            version: 3,
            level: 2,
            index: 0,
        }
        .encode()
        .unwrap();
        let rej_before1 = coord.pbo_verifications_rejected;
        coord.handle_raw_game_message(&mut input, sess1, peers[1].source, 88, &bad_ans, &journal);
        assert_eq!(coord.pbo_verifications_rejected, rej_before1 + 1);
    }

    let _ = (uid1, p1_oid, BallisticProfile::rifle_556());
}

#[test]
fn p0_wave_c_persistence_inv3_doors_ce_and_static_los() {
    use dayz_config::{
        admin_lists::{AccessControlLists, BeServerConfig},
        beta_config::DedicatedServerConfig,
        cli_compat::DedicatedCliArgs,
        messages_xml::MessagesConfig,
    };
    use dayz_enforce::{
        combat::{ArmorProfile, HitZone},
        storage_file::AsyncFilePlayersDb,
        world_storage::{AsyncWorldObjectStore, PersistedWorldObject, WorldObjectKind},
    };
    use dayz_world::{
        StaticBuildingCollider, StaticBuildingColliderIndex, has_line_of_sight_with_static,
        entity::{EntityKind, NetworkObjectSpec},
        wire_codec::{CreateLocation, hash37_lower},
    };

    let root = diagnostic_report_case();
    let persistence_dir = root.join("storage_p0_c");
    let mpmissions = root.join("mpmissions");
    std::fs::create_dir_all(&persistence_dir).unwrap();
    std::fs::create_dir_all(mpmissions.join("dayzOffline.chernarusplus")).unwrap();

    let cfg = DedicatedServerConfig::from_raw_texts(
        "hostname=\"WaveC\"; maxPlayers=4; verifySignatures=0; class Missions { class DayZ { template=\"dayzOffline.chernarusplus\"; }; };",
        DedicatedCliArgs {
            persistence_dir: Some(persistence_dir.clone()),
            ..Default::default()
        },
        &mpmissions,
        "<types/>",
        FALLBACK_CHERNARUS_SPAWN_XML,
    )
    .unwrap()
    .with_ops_configs(
        MessagesConfig::default(),
        None,
        BeServerConfig::default(),
        None,
        AccessControlLists::default(),
        None,
        None,
    )
    .unwrap();

    // Pre-seed a DR01 static building door state & a persisted weapon/fireplace in world_store.
    let static_bldg_oid = 0x8004_0000_0000_0777u64;
    {
        let mut ws = AsyncWorldObjectStore::open(&persistence_dir).unwrap();
        ws.upsert(PersistedWorldObject {
            object_id: (0xD002_0000_0000_0000u64 ^ static_bldg_oid).max(1),
            kind: WorldObjectKind::DoorState,
            classname: "land_house_1w01".to_owned(),
            position: [5000.0, 100.0, 5000.0],
            yaw: 0.0,
            health01: 1.0,
            state_flags: 1,
            payload: super::stage5::encode_static_door_dr01_payload(
                static_bldg_oid,
                &[false, true],
            ),
        })
        .unwrap();
        let _ = ws.flush_blocking();
    }

    let persisted_uid;
    {
        let players_db = AsyncFilePlayersDb::open(&persistence_dir).unwrap();
        let world_store = AsyncWorldObjectStore::open(&persistence_dir).unwrap();
        let mut coord = super::stage4::Stage4Coordinator::from_dedicated_config_live(
            &cfg,
            Some(&root),
            players_db,
            world_store,
            false,
        );
        // Verify DR01 static door restored cleanly without spawning a duplicate Building entity.
        assert_eq!(
            coord.static_door_states.get(&static_bldg_oid),
            Some(&vec![false, true])
        );
        assert_eq!(
            coord
                .world_runtime
                .registry()
                .iter_active()
                .filter(|o| o.kind == EntityKind::Building)
                .count(),
            0
        );

        let journal = Rc::new(RefCell::new(Vec::new()));
        let (_srv1, mut input, _sp1, _tx1, peers) =
            spawn_paired_multi_peers(1, 38120, &mut coord, &journal);
        let sess0 = peers[0].session;
        let p0_nid = coord.sessions.get(&sess0).unwrap().world_net_id.unwrap();
        let p0_oid = coord.sessions.get(&sess0).unwrap().world_object_id.unwrap();
        let p0_pos = coord.sessions.get(&sess0).unwrap().spawn_pos;
        persisted_uid = coord.sessions.get(&sess0).unwrap().uid.clone();

        // Equip Vest (Attachment) -> Rifle in Vest Cargo -> Mag in Rifle Attachment, plus Lit Roadflare in Hands.
        let vest_nid = coord
            .world_runtime
            .spawn_world_object(
                NetworkObjectSpec {
                    kind: EntityKind::Item,
                    shape: "PlateCarrierVest".to_owned(),
                    position: p0_pos,
                    parent_net_id: Some(p0_nid),
                    ..Default::default()
                },
                1000,
            )
            .unwrap();
        let vest_oid = coord.world_runtime.registry().get(vest_nid).unwrap().object_id;
        coord.world_runtime.set_item_location(
            vest_nid,
            CreateLocation::Attachment {
                parent_net_id: p0_oid,
                slot_id: hash37_lower("Vest") as i32,
            },
        );
        coord.item_health.insert(vest_nid, 80.0);

        let m4_nid = coord
            .world_runtime
            .spawn_world_object(
                NetworkObjectSpec {
                    kind: EntityKind::Item,
                    shape: "M4A1".to_owned(),
                    position: p0_pos,
                    parent_net_id: Some(vest_nid),
                    ..Default::default()
                },
                1000,
            )
            .unwrap();
        let m4_oid = coord.world_runtime.registry().get(m4_nid).unwrap().object_id;
        coord.world_runtime.set_item_location(
            m4_nid,
            CreateLocation::Cargo {
                parent_net_id: vest_oid,
                cargo_idx: 0,
                row: 0,
                col: 0,
                flip: false,
            },
        );
        {
            let ws = coord.ensure_weapon_state_mut(m4_nid, "M4A1");
            ws.chambered = true;
            ws.internal_ammo_count = 1;
        }

        let mag_nid = coord
            .world_runtime
            .spawn_world_object(
                NetworkObjectSpec {
                    kind: EntityKind::Item,
                    shape: "Mag_STANAG_30Rnd".to_owned(),
                    position: p0_pos,
                    parent_net_id: Some(m4_nid),
                    ..Default::default()
                },
                1000,
            )
            .unwrap();
        coord.world_runtime.set_item_location(
            mag_nid,
            CreateLocation::Attachment {
                parent_net_id: m4_oid,
                slot_id: hash37_lower("magazine") as i32,
            },
        );
        coord.magazine_ammo.insert(mag_nid, 22);

        // Finish baking one of two identical pieces of meat, then remove the
        // fireplace. Only the carried item's saved stage can protect it on rejoin.
        let mut meat = Vec::new();
        for row in 1..=2 {
            let nid = coord
                .world_runtime
                .spawn_world_object(
                    NetworkObjectSpec {
                        kind: EntityKind::Item,
                        shape: "ChickenBreastMeat".into(),
                        position: p0_pos,
                        parent_net_id: Some(vest_nid),
                        ..Default::default()
                    },
                    1000,
                )
                .unwrap();
            coord.world_runtime.set_item_location(
                nid,
                CreateLocation::Cargo {
                    parent_net_id: vest_oid,
                    cargo_idx: 0,
                    row,
                    col: 0,
                    flip: false,
                },
            );
            meat.push(coord.world_runtime.registry().get(nid).unwrap().object_id);
        }
        let fire = coord
            .world_runtime
            .spawn_world_object(
                NetworkObjectSpec {
                    kind: EntityKind::Item,
                    shape: "Fireplace".into(),
                    position: p0_pos,
                    ..Default::default()
                },
                1000,
            )
            .unwrap();
        let fire_oid = coord.world_runtime.registry().get(fire).unwrap().object_id;
        let mut fp = dayz_enforce::FireplaceState::new(fire_oid, p0_pos);
        fp.roof_above = true;
        fp.try_ignite(true, 0.0, 0.0).unwrap();
        fp.attach_food_on_stick(meat[0], "ChickenBreastMeat");
        fp.cooking_slots[0].temperature_c = 120.0;
        fp.cooking_slots[0].cooking_time_s = 14.5;
        coord.fireplaces.insert(fire, fp);
        coord.step_survival(&mut input, 2000, 1.0, &journal);
        assert_eq!(
            coord.fireplaces.remove(&fire).unwrap().cooking_slots[0].stage,
            dayz_enforce::FoodStageType::Baked,
        );

        let flare_nid = coord
            .world_runtime
            .spawn_world_object(
                NetworkObjectSpec {
                    kind: EntityKind::Item,
                    shape: "Roadflare".to_owned(),
                    position: p0_pos,
                    parent_net_id: Some(p0_nid),
                    ..Default::default()
                },
                1000,
            )
            .unwrap();
        let flare_oid = coord.world_runtime.registry().get(flare_nid).unwrap().object_id;
        coord.world_runtime.set_item_location(
            flare_nid,
            CreateLocation::Hands {
                parent_net_id: p0_oid,
            },
        );
        coord.session_hands_item.insert(sess0, flare_oid);
        coord.active_energy_items.insert(
            flare_nid,
            super::stage4::ActiveEnergyItemState {
                object_id: flare_oid,
                kind: super::stage4::ActiveEnergyItemKind::Roadflare,
                owner_session: Some(sess0),
                switched_on: true,
                energy_remaining: 750.0,
                energy_max: 1200.0,
                qty_max: 20.0,
                burn_elapsed_secs: 10.0,
                radio_channel: 0,
                burning_state: 1,
                last_sync_ms: 1000,
            },
        );

        coord.on_session_disconnected(sess0);
        coord.flush_persistence_on_shutdown();
    }

    // Reopen fresh server from same persistence_dir and reconnect same UID.
    let players_db2 = AsyncFilePlayersDb::open(&persistence_dir).unwrap();
    let world_store2 = AsyncWorldObjectStore::open(&persistence_dir).unwrap();
    let mut coord2 = super::stage4::Stage4Coordinator::from_dedicated_config_live(
        &cfg,
        Some(&root),
        players_db2,
        world_store2,
        false,
    );
    assert_eq!(
        coord2.static_door_states.get(&static_bldg_oid),
        Some(&vec![false, true])
    );

    let journal2 = Rc::new(RefCell::new(Vec::new()));
    let (_srv2, _input2, _sp2, _tx2, peers2) =
        spawn_paired_multi_peers(1, 38130, &mut coord2, &journal2);
    let sess2 = peers2[0].session;
    let sess2_info = coord2.sessions.get(&sess2).unwrap();
    assert_eq!(sess2_info.uid, persisted_uid);
    let p2_nid = sess2_info.world_net_id.unwrap();
    // Vest mitigated armor recomputed on restore!
    assert!(sess2_info.armor.torso_mitigation > 0.5);
    assert_ne!(sess2_info.armor, ArmorProfile::none());
    let _ = HitZone::Torso;

    let restored_children = coord2.world_runtime.collect_children_bfs(p2_nid, 128);
    let find_cls = |name: &str| {
        restored_children
            .iter()
            .copied()
            .find(|&nid| {
                coord2
                    .world_runtime
                    .registry()
                    .get(nid)
                    .is_some_and(|o| o.shape == name)
            })
    };
    let r_vest = find_cls("PlateCarrierVest").expect("restored PlateCarrierVest");
    let r_m4 = find_cls("M4A1").expect("restored M4A1");
    let r_mag = find_cls("Mag_STANAG_30Rnd").expect("restored Mag_STANAG_30Rnd");
    let r_flare = find_cls("Roadflare").expect("restored Roadflare");

    assert_eq!(
        coord2.world_runtime.registry().get(r_m4).unwrap().parent_net_id,
        Some(r_vest)
    );
    assert_eq!(
        coord2.world_runtime.registry().get(r_mag).unwrap().parent_net_id,
        Some(r_m4)
    );
    assert!((coord2.item_health.get(&r_vest).copied().unwrap() - 80.0).abs() < 0.2);
    assert!(coord2.weapon_states.get(&r_m4).is_some_and(|ws| ws.chambered));
    assert_eq!(coord2.magazine_ammo.get(&r_mag).copied(), Some(22));
    assert_eq!(
        coord2.session_hands_item.get(&sess2).copied(),
        Some(coord2.world_runtime.registry().get(r_flare).unwrap().object_id)
    );
    assert!(
        coord2
            .active_energy_items
            .get(&r_flare)
            .is_some_and(|en| en.switched_on && (en.energy_remaining - 750.0).abs() < 1.0)
    );

    let meat_in_row = |row| {
        restored_children
            .iter()
            .find_map(|&id| {
                let item = coord2.world_runtime.registry().get(id)?;
                (item.shape == "ChickenBreastMeat"
                    && matches!(
                        coord2.world_runtime.item_location(id),
                        Some(CreateLocation::Cargo { row: r, .. }) if *r == row
                    ))
                .then_some(item.object_id)
            })
            .expect("restored meat")
    };
    let (baked, raw) = (meat_in_row(1), meat_in_row(2));
    coord2.apply_consumed_item_medical_effects(sess2, baked, false, 1.0);
    assert_eq!(
        coord2
            .enforce_mission
            .player_sim(&persisted_uid)
            .unwrap()
            .medical
            .salmonella_level,
        0.0
    );
    coord2.apply_consumed_item_medical_effects(sess2, raw, false, 1.0);
    assert!(
        coord2
            .enforce_mission
            .player_sim(&persisted_uid)
            .unwrap()
            .medical
            .salmonella_level
            > 0.0
    );

    // StaticBuildingColliderIndex blocks exterior shots while allowing indoor same-room shots.
    coord2.static_building_colliders =
        StaticBuildingColliderIndex::from_colliders(vec![StaticBuildingCollider {
            building_oid: static_bldg_oid,
            min: [4995.0, 98.0, 4995.0],
            max: [5005.0, 105.0, 5005.0],
        }]);
    let mut los_buf = Vec::new();
    assert!(!has_line_of_sight_with_static(
        coord2.world_runtime.spatial_grid(),
        coord2.world_runtime.registry(),
        None,
        Some(&coord2.static_building_colliders),
        [4980.0, 101.5, 5000.0],
        [5020.0, 101.5, 5000.0],
        None,
        None,
        &mut los_buf,
    ));
    assert!(has_line_of_sight_with_static(
        coord2.world_runtime.spatial_grid(),
        coord2.world_runtime.registry(),
        None,
        Some(&coord2.static_building_colliders),
        [4997.0, 101.5, 5000.0],
        [5003.0, 101.5, 5000.0],
        None,
        None,
        &mut los_buf,
    ));
}

#[test]
fn p0_wave_d_dynamic_mission_world_bounds_and_custom_init_c() {
    use dayz_config::{
        admin_lists::{AccessControlLists, BeServerConfig},
        beta_config::DedicatedServerConfig,
        cli_compat::DedicatedCliArgs,
        messages_xml::MessagesConfig,
    };
    use dayz_enforce::{
        storage_file::AsyncFilePlayersDb,
        world_storage::AsyncWorldObjectStore,
    };

    let root = diagnostic_report_case();
    let persistence_dir = root.join("storage_p0_d");
    let mpmissions = root.join("mpmissions");
    let enoch_dir = mpmissions.join("dayzOffline.enoch");
    std::fs::create_dir_all(&persistence_dir).unwrap();
    std::fs::create_dir_all(&enoch_dir).unwrap();

    // Custom init.c on Enoch with custom StartingEquipSetup loadout (not 2788 bytes!).
    let custom_init_c = r#"
void main() {
    Print("CustomEnochMain");
}
class CustomMission : MissionServer {
    override void OnInit() {
        super.OnInit();
        Print("CustomEnochInit");
    }
    override void StartingEquipSetup(PlayerBase player, bool clothesChosen) {
        player.GetInventory().CreateInInventory("TacticalShirt_Black");
        player.GetInventory().CreateInInventory("HuntingKnife");
        player.GetInventory().CreateInInventory("Canteen");
    }
}
Mission CreateCustomMission(string path) {
    return new CustomMission();
}
"#;
    std::fs::write(enoch_dir.join("init.c"), custom_init_c).unwrap();

    let cfg = DedicatedServerConfig::from_raw_texts(
        "hostname=\"WaveD\"; maxPlayers=4; verifySignatures=0; class Missions { class DayZ { template=\"dayzOffline.enoch\"; }; };",
        DedicatedCliArgs {
            persistence_dir: Some(persistence_dir.clone()),
            ..Default::default()
        },
        &mpmissions,
        "<types/>",
        FALLBACK_CHERNARUS_SPAWN_XML,
    )
    .unwrap()
    .with_ops_configs(
        MessagesConfig::default(),
        None,
        BeServerConfig::default(),
        None,
        AccessControlLists::default(),
        None,
        None,
    )
    .unwrap();

    // 1. OwnedMissionLifecycle::new_dynamic opens unpinned Enoch mission cleanly.
    let mut lifecycle = super::dedicated::open_controlled_mission(Some(&root), &cfg)
        .expect("dynamic Enoch mission opens without pinned ChernarusPlus files");
    assert_eq!(lifecycle.snapshot().mission.world_name, "enoch");
    assert!(lifecycle.snapshot().mission.server_ready);
    assert_eq!(lifecycle.tick(100).unwrap().tick_count, 1);
    let stopped = lifecycle.shutdown();
    assert!(!stopped.mission.mission_lifecycle_running);

    // 2. A2S INFO and RULES dynamically report active map "enoch".
    let info_bytes = super::dedicated::build_a2s_info_bytes(
        &cfg,
        0,
        None,
        false,
        super::dedicated::listing_tags(&cfg, (12, 0), false),
    )
    .unwrap();
    let dayz_query::Reply::Info(info) = dayz_query::decode_reply(&info_bytes).unwrap() else {
        panic!("expected A2S_INFO reply");
    };
    assert_eq!(info.map, "enoch");

    let rules_bytes = super::dedicated::build_a2s_rules_bytes(&cfg, &[], &[]).unwrap();
    let rules = dayz_query::rules::decode_rules(&rules_bytes).unwrap();
    assert!(
        rules
            .entries
            .iter()
            .any(|e| e.key == b"island" && e.value == b"enoch")
    );

    // 3. Stage4Coordinator sets Enoch world bounds and spawns custom StartingEquipSetup items.
    let players_db = AsyncFilePlayersDb::open(&persistence_dir).unwrap();
    let world_store = AsyncWorldObjectStore::open(&persistence_dir).unwrap();
    let mut coord = super::stage4::Stage4Coordinator::from_dedicated_config_live(
        &cfg,
        Some(&root),
        players_db,
        world_store,
        false,
    );
    assert_eq!(coord.world_name, "Enoch");
    assert_eq!(
        (coord.bounds.width(), coord.bounds.depth()),
        (12_800.0, 12_800.0)
    );

    let journal = Rc::new(RefCell::new(Vec::new()));
    let (_srv, _input, _sp, _tx, peers) = spawn_paired_multi_peers(1, 38140, &mut coord, &journal);
    let p0_nid = coord.sessions.get(&peers[0].session).unwrap().world_net_id.unwrap();
    let spawned_names: Vec<String> = coord
        .world_runtime
        .collect_children_bfs(p0_nid, 128)
        .into_iter()
        .filter_map(|nid| coord.world_runtime.registry().get(nid).map(|o| o.shape.clone()))
        .collect();
    assert!(
        spawned_names.iter().any(|n| n == "TacticalShirt_Black"),
        "expected custom shirt in {spawned_names:?}"
    );
    assert!(
        spawned_names.iter().any(|n| n == "HuntingKnife"),
        "expected custom knife in {spawned_names:?}"
    );
    assert!(
        spawned_names.iter().any(|n| n == "Canteen"),
        "expected custom canteen in {spawned_names:?}"
    );
    // Clothing guard still provides Legs & Feet when custom init.c only sets Body + pocket items.
    assert!(
        spawned_names.iter().any(|n| n.starts_with("Jeans")),
        "expected default Legs in {spawned_names:?}"
    );
    assert!(
        spawned_names.iter().any(|n| n.contains("Shoes")),
        "expected default Feet in {spawned_names:?}"
    );
}

#[test]
fn p1_wave1_ladder_ac_stack_ops_wildlife_and_death_lifecycle() {
    use dayz_config::{
        admin_lists::{AccessControlLists, BeServerConfig},
        beta_config::DedicatedServerConfig,
        cli_compat::DedicatedCliArgs,
        messages_xml::MessagesConfig,
    };
    use dayz_enforce::{
        storage_file::AsyncFilePlayersDb,
        world_storage::AsyncWorldObjectStore,
    };
    use dayz_world::{
        CreatureKind, StaticBuildingCollider, StaticBuildingColliderIndex,
        entity::{EntityKind, NetworkObjectSpec},
        wire_codec::ParamsWriter,
    };

    let root = diagnostic_report_case();
    let persistence_dir = root.join("storage_p1_w1");
    let mpmissions = root.join("mpmissions");
    std::fs::create_dir_all(&persistence_dir).unwrap();
    std::fs::create_dir_all(mpmissions.join("dayzOffline.chernarusplus")).unwrap();
    let cfg = DedicatedServerConfig::from_raw_texts(
        "hostname=\"P1W1\"; maxPlayers=4; verifySignatures=0; class Missions { class DayZ { template=\"dayzOffline.chernarusplus\"; }; };",
        DedicatedCliArgs {
            persistence_dir: Some(persistence_dir.clone()),
            ..Default::default()
        },
        &mpmissions,
        "<types/>",
        FALLBACK_CHERNARUS_SPAWN_XML,
    )
    .unwrap()
    .with_ops_configs(
        MessagesConfig::default(),
        None,
        BeServerConfig::default(),
        None,
        AccessControlLists::default(),
        None,
        None,
    )
    .unwrap();

    let players_db = AsyncFilePlayersDb::open(&persistence_dir).unwrap();
    let world_store = AsyncWorldObjectStore::open(&persistence_dir).unwrap();
    let mut coord = super::stage4::Stage4Coordinator::from_dedicated_config_live(
        &cfg,
        Some(&root),
        players_db,
        world_store,
        false,
    );
    let journal = Rc::new(RefCell::new(Vec::new()));
    let (_addr, mut input, _sp, _tx, peers) =
        spawn_paired_multi_peers(2, 38150, &mut coord, &journal);
    let sess0 = peers[0].session;
    let src0 = peers[0].source;
    let uid0 = peers[0].uid.clone();
    let p0_pos = coord.sessions.get(&sess0).unwrap().spawn_pos;
    let p0_nid = coord.sessions.get(&sess0).unwrap().world_net_id.unwrap();
    let now_ms = coord.elapsed_ms();

    // 1. Ladder AC (#15): Require a classified ladder even when an unrelated building is nearby.
    let mut pw_ladder = ParamsWriter::new();
    pw_ladder.write_int(1); // INPUT_UDT_STANDARD_ACTION_START
    pw_ladder.write_int(266); // ActionEnterLadder
    pw_ladder.write_network_id(0);
    pw_ladder.write_network_id(0);
    pw_ladder.write_network_id(0);
    pw_ladder.write_int(-1);
    pw_ladder.write_vec3(p0_pos).unwrap();
    pw_ladder.write_int(1);
    let enter_ladder_bytes = pw_ladder.into_bytes();
    coord.dispatch_client_udt_entry(&mut input, sess0, &enter_ladder_bytes, src0, &journal);
    assert!(
        !coord.sessions.get(&sess0).unwrap().climbing_ladder,
        "EnterLadder in open field must not bypass AC"
    );

    coord.static_building_colliders = StaticBuildingColliderIndex::from_colliders(vec![
        StaticBuildingCollider {
            building_oid: 990_001,
            min: [p0_pos[0] - 4.0, p0_pos[1] - 2.0, p0_pos[2] - 4.0],
            max: [p0_pos[0] + 4.0, p0_pos[1] + 12.0, p0_pos[2] + 4.0],
        },
    ]);
    coord.dispatch_client_udt_entry(&mut input, sess0, &enter_ladder_bytes, src0, &journal);
    assert!(!coord.sessions[&sess0].climbing_ladder);
    coord.static_building_colliders.features.insert(
        dayz_world::traversal::Feature::Ladder,
        StaticBuildingCollider {
            building_oid: 990_002,
            min: p0_pos,
            max: [p0_pos[0] + 0.5, p0_pos[1] + 12.0, p0_pos[2] + 0.5],
        },
    );
    coord.dispatch_client_udt_entry(&mut input, sess0, &enter_ladder_bytes, src0, &journal);
    assert!(coord.sessions.get(&sess0).unwrap().climbing_ladder);
    assert!(coord.sessions.get(&sess0).unwrap().ladder_anchor_pos.is_some());

    // ActionInputEnd clears climbing_ladder reliably.
    let mut pw_end = ParamsWriter::new();
    pw_end.write_int(3); // INPUT_UDT_STANDARD_ACTION_INPUT_END
    coord.dispatch_client_udt_entry(&mut input, sess0, &pw_end.into_bytes(), src0, &journal);
    assert!(!coord.sessions.get(&sess0).unwrap().climbing_ladder);
    assert!(coord.sessions.get(&sess0).unwrap().ladder_anchor_pos.is_none());

    // 2. WashHands vs EatSnow (#14): WashHands must not hydrate; EatSnow hydrates & lowers temperature.
    if let Some(sim) = coord.enforce_mission.player_sim_mut(&uid0) {
        sim.vitals.water = 200.0;
        sim.vitals.temperature_c = 36.8;
    }
    coord.execute_wash_hands(&mut input, sess0);
    let after_wash = coord.enforce_mission.player_sim(&uid0).unwrap().vitals.water;
    assert!((after_wash - 200.0).abs() < 0.01, "WashHands must not hydrate");

    coord.execute_eat_snow(&mut input, sess0, 25.0, 0.25);
    let sim_after_snow = coord.enforce_mission.player_sim(&uid0).unwrap();
    assert!(sim_after_snow.vitals.water >= 200.0);
    assert!(sim_after_snow.vitals.temperature_c < 36.8);

    // 3. ItemManipulation (#16): combines matching stack quantities and deletes empty source.
    let src_nid = coord
        .world_runtime
        .spawn_world_object(
            NetworkObjectSpec {
                kind: EntityKind::Item,
                shape: "Rag".to_owned(),
                position: p0_pos,
                orientation: [1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0],
                scale: 1.0,
                parent_net_id: None,
                local: false,
                initial_flags: 0,
            },
            now_ms,
        )
        .unwrap();
    let dst_nid = coord
        .world_runtime
        .spawn_world_object(
            NetworkObjectSpec {
                kind: EntityKind::Item,
                shape: "Rag".to_owned(),
                position: p0_pos,
                orientation: [1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0],
                scale: 1.0,
                parent_net_id: None,
                local: false,
                initial_flags: 0,
            },
            now_ms,
        )
        .unwrap();
    let src_oid = coord.world_runtime.registry().get(src_nid).unwrap().object_id;
    let dst_oid = coord.world_runtime.registry().get(dst_nid).unwrap().object_id;
    let _ = coord.world_runtime.set_item_quantity(src_nid, 2.0, now_ms);
    let _ = coord.world_runtime.set_item_quantity(dst_nid, 3.0, now_ms);

    let mut pw_stack = ParamsWriter::new();
    pw_stack.write_int(7); // INPUT_UDT_ITEM_MANIPULATION
    pw_stack.write_network_id(src_oid);
    pw_stack.write_network_id(dst_oid);
    coord.dispatch_client_udt_entry(&mut input, sess0, &pw_stack.into_bytes(), src0, &journal);
    assert!(
        coord.world_runtime.registry().get(src_nid).is_none(),
        "merged empty source stack must be deleted"
    );
    let dst_qty = coord.world_runtime.item_quantity(dst_nid).unwrap().quantity;
    assert!((dst_qty - 5.0).abs() < 0.01, "expected combined quantity 5.0, got {dst_qty}");

    // 4. Animal AI replication (#23): Deer spawns and moves cleanly without emitting infected.agr packets.
    let deer_cid = coord
        .creature_ai
        .spawn_agent(CreatureKind::Deer, "Animal_CervusElaphus", [p0_pos[0] + 15.0, p0_pos[1], p0_pos[2]], 0.0, coord.terrain.as_ref())
        .unwrap();
    let deer_nid = coord
        .world_runtime
        .spawn_world_object(
            NetworkObjectSpec {
                kind: EntityKind::DayZCreature,
                shape: "Animal_CervusElaphus".to_owned(),
                position: [p0_pos[0] + 15.0, p0_pos[1], p0_pos[2]],
                orientation: [1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0],
                scale: 1.0,
                parent_net_id: None,
                local: false,
                initial_flags: 0,
            },
            now_ms,
        )
        .unwrap();
    let deer_oid = coord.world_runtime.registry().get(deer_nid).unwrap().object_id;
    coord.creature_ai.bind_net_id(deer_cid, deer_nid);
    coord.creature_bindings.insert(deer_cid, (deer_nid, deer_oid));
    coord.creature_by_net_id.insert(deer_nid, deer_cid);
    coord.creature_by_object_id.insert(deer_oid, deer_cid);
    coord.step_creature_ai(&mut input, now_ms + 500, 0.25, &journal);
    assert!(coord.creature_ai.agent(deer_cid).is_some());

    // 5. finalize_player_death (#18): clears ladder state, marks player entity destroyed, increments kills_recorded.
    if let Some(s) = coord.sessions.get_mut(&sess0) {
        s.climbing_ladder = true;
        s.ladder_anchor_pos = Some(p0_pos);
    }
    let kills_before = coord.kills_recorded;
    coord.finalize_player_death(&mut input, sess0, 0, 0, false, now_ms + 1000);
    assert!(!coord.sessions.get(&sess0).unwrap().climbing_ladder);
    assert_eq!(coord.kills_recorded, kills_before + 1);
    assert!(coord.world_runtime.registry().get(p0_nid).unwrap().is_destroyed);
}

#[test]
fn p2_wave2_explosives_crafting_locks_cargo_and_autosave() {
    use super::action_manager::{InventoryUdtMove, WireInventoryLocation};
    use dayz_config::{
        admin_lists::{AccessControlLists, BeServerConfig},
        beta_config::DedicatedServerConfig,
        cli_compat::DedicatedCliArgs,
        messages_xml::MessagesConfig,
    };
    use dayz_enforce::{
        mission_server::loadout::{ItemSlot, attachment_slots},
        players_db::DbBatchCommand,
        storage_file::AsyncFilePlayersDb,
        world_storage::AsyncWorldObjectStore,
    };
    use dayz_world::{
        StaticBuildingCollider, StaticBuildingColliderIndex,
        entity::{EntityKind, NetworkObjectSpec},
        wire_codec::{CreateLocation, ParamsWriter},
    };

    // 1. Expanded ItemSlot & vehicle cargo mapping (#20)
    assert_eq!(ItemSlot::Vest.attachment_slot_id(), Some(attachment_slots::VEST));
    assert_eq!(ItemSlot::Back.attachment_slot_id(), Some(attachment_slots::BACK));
    assert_eq!(ItemSlot::Headgear.attachment_slot_id(), Some(attachment_slots::HEADGEAR));
    let veh_loc = super::stage4::Stage4Coordinator::wire_location_to_create_location(
        &WireInventoryLocation::Vehicle {
            parent_oid: 777,
            item_oid: 888,
            idx: 2,
        },
        [0.0; 3],
        dayz_world::wire_codec::quat_from_yaw(0.0),
    );
    assert_eq!(
        veh_loc,
        Some(CreateLocation::Cargo {
            parent_net_id: 777,
            cargo_idx: 2,
            row: 0,
            col: 0,
            flip: false,
        })
    );

    let root = diagnostic_report_case();
    let persistence_dir = root.join("storage_p2_w2");
    let mpmissions = root.join("mpmissions");
    std::fs::create_dir_all(&persistence_dir).unwrap();
    std::fs::create_dir_all(mpmissions.join("dayzOffline.chernarusplus")).unwrap();
    let cfg = DedicatedServerConfig::from_raw_texts(
        "hostname=\"P2W2\"; maxPlayers=4; verifySignatures=0; class Missions { class DayZ { template=\"dayzOffline.chernarusplus\"; }; };",
        DedicatedCliArgs {
            persistence_dir: Some(persistence_dir.clone()),
            ..Default::default()
        },
        &mpmissions,
        "<types/>",
        FALLBACK_CHERNARUS_SPAWN_XML,
    )
    .unwrap()
    .with_ops_configs(
        MessagesConfig::default(),
        None,
        BeServerConfig::default(),
        None,
        AccessControlLists::default(),
        None,
        None,
    )
    .unwrap();

    let players_db = AsyncFilePlayersDb::open(&persistence_dir).unwrap();
    let world_store = AsyncWorldObjectStore::open(&persistence_dir).unwrap();
    let mut coord = super::stage4::Stage4Coordinator::from_dedicated_config_live(
        &cfg,
        Some(&root),
        players_db,
        world_store,
        false,
    );
    let journal = Rc::new(RefCell::new(Vec::new()));
    let (_addr, mut input, _sp, _tx, peers) =
        spawn_paired_multi_peers(2, 38160, &mut coord, &journal);
    let sess0 = peers[0].session;
    let src0 = peers[0].source;
    let uid0 = peers[0].uid.clone();
    let sess1 = peers[1].session;
    let uid1 = peers[1].uid.clone();
    let p0_pos = coord.sessions.get(&sess0).unwrap().spawn_pos;
    if let Some(s1) = coord.sessions.get_mut(&sess1) {
        s1.spawn_pos = [p0_pos[0] + 150.0, p0_pos[1], p0_pos[2]];
    }
    let now_ms = coord.elapsed_ms();

    // 2. Autosave preserves unconscious alive players (#20)
    if let Some(sim1) = coord.enforce_mission.player_sim_mut(&uid1) {
        sim1.is_unconscious = true;
    }
    assert!(matches!(
        coord.enforce_mission.build_db_autosave_for_player(&uid1, 0x6A),
        Ok(DbBatchCommand::Save { .. })
    ));

    // 3. Unknown craft recipe does NOT mint free "Rag" (#19)
    let world_items_before = coord.world_runtime.registry().active_count();
    let mut pw_bad_craft = ParamsWriter::new();
    pw_bad_craft.write_int(1); // StandardActionStart
    pw_bad_craft.write_int(64); // ActionWorldCraft
    pw_bad_craft.write_network_id(0);
    pw_bad_craft.write_network_id(0);
    pw_bad_craft.write_network_id(0);
    pw_bad_craft.write_int(0);
    pw_bad_craft.write_vec3(p0_pos).unwrap();
    pw_bad_craft.write_int(1);
    pw_bad_craft.write_int(999_999);
    coord.dispatch_client_udt_entry(&mut input, sess0, &pw_bad_craft.into_bytes(), src0, &journal);
    coord.tick_continuous_actions(&mut input, coord.elapsed_ms() + 3_000);
    assert_eq!(coord.world_runtime.registry().active_count(), world_items_before);

    // 4. CombinationLock4 attaches cleanly to Fence via ActionBuildPart (#19)
    let spawn_at = |coord: &mut super::stage4::Stage4Coordinator, cls: &str, pos: [f32; 3]| -> (dayz_world::NetId, u64) {
        let nid = coord
            .world_runtime
            .spawn_world_object(
                NetworkObjectSpec {
                    kind: EntityKind::Item,
                    shape: cls.to_owned(),
                    position: pos,
                    orientation: [1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0],
                    scale: 1.0,
                    parent_net_id: None,
                    local: false,
                    initial_flags: 0,
                },
                now_ms,
            )
            .unwrap();
        let oid = coord.world_runtime.registry().get(nid).unwrap().object_id;
        (nid, oid)
    };
    let (fence_nid, fence_oid) = spawn_at(&mut coord, "Fence", p0_pos);
    let mut st = funded_fence(fence_oid, p0_pos);
    st.construct("wall_gate", "pliers", false).unwrap();
    coord.base_structures.insert(fence_nid, st);
    let (lock_nid, lock_oid) = spawn_at(&mut coord, "CombinationLock4", p0_pos);
    let mut pw_lock = ParamsWriter::new();
    pw_lock.write_int(1);
    pw_lock.write_int(154); // ActionBuildPart
    pw_lock.write_network_id(lock_oid);
    pw_lock.write_network_id(fence_oid);
    pw_lock.write_network_id(0);
    pw_lock.write_int(0);
    pw_lock.write_vec3(p0_pos).unwrap();
    pw_lock.write_int(2);
    coord.dispatch_client_udt_entry(&mut input, sess0, &pw_lock.into_bytes(), src0, &journal);
    coord.tick_continuous_actions(&mut input, coord.elapsed_ms() + 3_000);
    assert!(coord.base_structures.get(&fence_nid).unwrap().is_locked());
    assert!(coord.world_runtime.registry().get(lock_nid).is_none());

    // 5. Armed Grenade (#17): damages exposed player at blast center; blocked by wall behind collider.
    let (_, distant_oid) = spawn_at(
        &mut coord,
        "M67Grenade",
        [p0_pos[0] + 80.0, p0_pos[1], p0_pos[2]],
    );
    let (removed_nid, removed_oid) = spawn_at(&mut coord, "M67Grenade", p0_pos);
    for oid in [fence_oid, distant_oid, removed_oid] {
        let mut request = ParamsWriter::new();
        request.write_int(1);
        request.write_int(286);
        request.write_network_id(oid);
        request.write_network_id(0);
        request.write_network_id(0);
        request.write_int(-1);
        request.write_vec3(p0_pos).unwrap();
        request.write_int(3);
        coord.dispatch_client_udt_entry(&mut input, sess0, &request.into_bytes(), src0, &journal);
        assert_eq!(
            coord.armed_explosives.contains_key(&oid),
            oid == removed_oid
        );
    }
    coord
        .world_runtime
        .despawn_world_object(removed_nid)
        .unwrap();
    let (_nade_nid, nade_oid) = spawn_at(
        &mut coord,
        "M67Grenade",
        [p0_pos[0] + 2.0, p0_pos[1], p0_pos[2]],
    );
    let mut pw_unpin = ParamsWriter::new();
    pw_unpin.write_int(1);
    pw_unpin.write_int(286); // ActionUnpin
    pw_unpin.write_network_id(nade_oid);
    pw_unpin.write_network_id(0);
    pw_unpin.write_network_id(0);
    pw_unpin.write_int(-1);
    pw_unpin.write_vec3(p0_pos).unwrap();
    pw_unpin.write_int(3);
    coord.dispatch_client_udt_entry(&mut input, sess0, &pw_unpin.into_bytes(), src0, &journal);
    assert!(coord.armed_explosives.contains_key(&nade_oid));
    coord.static_building_colliders = StaticBuildingColliderIndex::from_colliders(vec![
        StaticBuildingCollider {
            building_oid: 990_010,
            min: [p0_pos[0] + 0.8, p0_pos[1] - 2.0, p0_pos[2] - 2.0],
            max: [p0_pos[0] + 1.2, p0_pos[1] + 5.0, p0_pos[2] + 2.0],
        },
    ]);
    // A wounded creature can die from a hit that would spare a fresh spawn.
    let pos = [p0_pos[0] + 9.0, p0_pos[1], p0_pos[2]];
    let cid = coord.creature_ai.spawn_agent(
        dayz_world::CreatureKind::Infected, "ZmbM_HermitSkinny_Base", pos, 0.0, None,
    ).unwrap();
    let nid = coord.world_runtime.spawn_world_object(
        NetworkObjectSpec {
            kind: EntityKind::DayZCreature,
            shape: "ZmbM_HermitSkinny_Base".to_owned(),
            position: pos,
            ..Default::default()
        },
        now_ms,
    ).unwrap();
    let oid = coord.world_runtime.registry().get(nid).unwrap().object_id;
    coord.creature_ai.bind_net_id(cid, nid);
    coord.creature_bindings.insert(cid, (nid, oid));
    coord.creature_by_net_id.insert(nid, cid);
    coord.creature_by_object_id.insert(oid, cid);
    let health = coord.creature_ai.agent(cid).unwrap().health;
    coord.creature_ai.apply_damage(cid, health - 1.0);
    assert!(coord.creature_ai.agent(cid).unwrap().alive);
    let hp_before_shielded = coord.enforce_mission.player_sim(&uid0).unwrap().vitals.health;
    coord.tick_armed_explosives(&mut input, now_ms + 5_000, &journal);
    assert!(!coord.creature_ai.agent(cid).unwrap().alive);
    assert!(coord.world_runtime.registry().get(nid).unwrap().is_destroyed);
    assert!(coord.armed_explosives.is_empty());
    assert!(
        (coord.enforce_mission.player_sim(&uid0).unwrap().vitals.health - hp_before_shielded).abs() < 0.01,
        "wall collider must shield blast"
    );

    let (_nade2_nid, nade2_oid) = spawn_at(&mut coord, "M67Grenade", p0_pos);
    let mut pw_unpin2 = ParamsWriter::new();
    pw_unpin2.write_int(1);
    pw_unpin2.write_int(286);
    pw_unpin2.write_network_id(nade2_oid);
    pw_unpin2.write_network_id(0);
    pw_unpin2.write_network_id(0);
    pw_unpin2.write_int(-1);
    pw_unpin2.write_vec3(p0_pos).unwrap();
    pw_unpin2.write_int(4);
    coord.dispatch_client_udt_entry(&mut input, sess0, &pw_unpin2.into_bytes(), src0, &journal);
    let now2 = coord.elapsed_ms() + 10_000;
    coord.tick_armed_explosives(&mut input, now2, &journal);
    assert!(!coord.enforce_mission.player_sim(&uid0).unwrap().vitals.is_alive());
    let _ = InventoryUdtMove { item_oid: 0, src: None, dst: WireInventoryLocation::Unknown };
}

#[test]
fn p3_wave3_dynamic_events_gas_zone_godmode_settime_and_family_share_ban() {
    use dayz_config::{
        admin_lists::{AccessControlLists, BeServerConfig},
        beta_config::DedicatedServerConfig,
        cli_compat::DedicatedCliArgs,
        events_xml::EventsConfig,
        messages_xml::MessagesConfig,
    };
    use dayz_enforce::{
        mission_server::ItemSlot,
        player_sim::InventoryItemState,
        script_vm::VppAction,
        storage_file::AsyncFilePlayersDb,
        world_storage::AsyncWorldObjectStore,
    };

    let root = diagnostic_report_case();
    let persistence_dir = root.join("storage_p3_w3");
    let mpmissions = root.join("mpmissions");
    std::fs::create_dir_all(&persistence_dir).unwrap();
    std::fs::create_dir_all(mpmissions.join("dayzOffline.chernarusplus")).unwrap();

    let events = EventsConfig::parse_and_validate(
        r#"<events>
            <event name="StaticHeliCrash">
                <nominal>1</nominal><min>1</min><max>1</max>
                <lifetime>60</lifetime><restock>0</restock>
                <saferadius>500</saferadius><distanceradius>500</distanceradius><cleanupradius>500</cleanupradius>
                <flags deletable="1" init_random="0" remove_damaged="0"/>
                <position>fixed</position><limit>child</limit><active>1</active>
                <children>
                    <child lootmax="4" lootmin="2" max="1" min="1" type="Wreck_UH1Y"/>
                </children>
            </event>
            <event name="StaticContaminatedArea">
                <nominal>1</nominal><min>1</min><max>1</max>
                <lifetime>120</lifetime><restock>0</restock>
                <saferadius>50</saferadius><distanceradius>50</distanceradius><cleanupradius>40</cleanupradius>
                <flags deletable="0" init_random="0" remove_damaged="0"/>
                <position>fixed</position><limit>child</limit><active>1</active>
                <children>
                    <child lootmax="0" lootmin="0" max="1" min="1" type="ContaminatedArea_Static"/>
                </children>
            </event>
        </events>"#,
    )
    .unwrap();

    let mut acl = AccessControlLists::default();
    acl.add_ban_and_persist("76561198000099999").unwrap();

    let cfg = DedicatedServerConfig::from_raw_texts(
        "hostname=\"P3W3\"; maxPlayers=4; verifySignatures=0; class Missions { class DayZ { template=\"dayzOffline.chernarusplus\"; }; };",
        DedicatedCliArgs {
            persistence_dir: Some(persistence_dir.clone()),
            ..Default::default()
        },
        &mpmissions,
        r#"<types>
            <type name="M4A1">
                <nominal>4</nominal><lifetime>14400</lifetime><restock>0</restock>
                <min>1</min><quantmin>-1</quantmin><quantmax>-1</quantmax><cost>100</cost>
                <flags count_in_cargo="0" count_in_hoarder="0" count_in_map="1" count_in_player="0" crafted="0" deloot="1"/>
            </type>
        </types>"#,
        FALLBACK_CHERNARUS_SPAWN_XML,
    )
    .unwrap()
    .with_events_and_territories(events, Default::default(), Vec::new())
    .unwrap()
    .with_ops_configs(
        MessagesConfig::default(),
        None,
        BeServerConfig::default(),
        None,
        acl,
        None,
        None,
    )
    .unwrap();

    let players_db = AsyncFilePlayersDb::open(&persistence_dir).unwrap();
    let world_store = AsyncWorldObjectStore::open(&persistence_dir).unwrap();
    let mut coord = super::stage4::Stage4Coordinator::from_dedicated_config_live(
        &cfg,
        Some(&root),
        players_db,
        world_store,
        false,
    );
    let journal = Rc::new(RefCell::new(Vec::new()));
    let (_addr, mut input, _sp, _tx, peers) =
        spawn_paired_multi_peers(2, 38180, &mut coord, &journal);
    let sess0 = peers[0].session;
    let uid0 = peers[0].uid.clone();

    // 1. Dynamic events (#22): heli crash + contaminated zone seeded & expired/rotated
    assert_eq!(coord.dynamic_events.len(), 2);
    let heli_id = coord
        .dynamic_events
        .iter()
        .find(|e| e.kind == super::stage4::DynamicEventKind::HeliCrash)
        .expect("heli event seeded")
        .id;
    let heli_loot_count = coord
        .dynamic_events
        .iter()
        .find(|e| e.id == heli_id)
        .unwrap()
        .entity_net_ids
        .len();
    assert!(heli_loot_count >= 2, "heli wreck + deloot items expected");
    coord.tick_dynamic_events(65_000);
    assert!(
        coord.dynamic_events.iter().any(|e| e.kind == super::stage4::DynamicEventKind::HeliCrash && e.id != heli_id),
        "expired heli crash should rotate to a fresh instance"
    );

    // 2. Contaminated gas zone chemical damage + gas mask protection + VppAction::GodMode
    let gas_pos = coord
        .dynamic_events
        .iter()
        .find(|e| e.kind == super::stage4::DynamicEventKind::ContaminatedZone)
        .expect("gas zone")
        .position;
    if let Some(s0) = coord.sessions.get_mut(&sess0) {
        s0.spawn_pos = gas_pos;
    }
    let hp_before = coord.enforce_mission.player_sim(&uid0).unwrap().vitals.health;
    coord.step_survival(&mut input, 1_000, 1.0, &journal);
    let hp_after_gas = coord.enforce_mission.player_sim(&uid0).unwrap().vitals.health;
    assert!(hp_after_gas < hp_before, "unprotected player in gas zone must take chemical damage");

    // Equip GasMask in sim Mask slot -> stops new chemical exposure (cure existing level to isolate mask check)
    {
        let sim = coord.enforce_mission.player_sim_mut(&uid0).unwrap();
        sim.medical.chemical_poisoning_level = 0.0;
        sim.inventory
            .push(InventoryItemState::basic(ItemSlot::Mask, "GasMask".to_owned(), 1.0, None));
    }
    let hp_masked = coord.enforce_mission.player_sim(&uid0).unwrap().vitals.health;
    coord.step_survival(&mut input, 2_000, 1.0, &journal);
    let hp_after_masked = coord.enforce_mission.player_sim(&uid0).unwrap().vitals.health;
    assert!(
        hp_after_masked >= hp_masked,
        "GasMask must protect against gas zone damage (before={hp_masked}, after={hp_after_masked})"
    );
    coord
        .enforce_mission
        .player_sim_mut(&uid0)
        .unwrap()
        .inventory
        .retain(|i| i.slot != ItemSlot::Mask);

    // Enable VppAction::GodMode -> restores health & blocks subsequent chemical damage (#30)
    coord.apply_vpp_admin_action(
        &mut input,
        VppAction::GodMode {
            target_uid: uid0.clone(),
            enabled: true,
        },
        &journal,
    );
    assert!(coord.sessions.get(&sess0).unwrap().god_mode);
    assert!((coord.enforce_mission.player_sim(&uid0).unwrap().vitals.health - 100.0).abs() < 0.01);
    coord.step_survival(&mut input, 3_000, 1.0, &journal);
    assert!((coord.enforce_mission.player_sim(&uid0).unwrap().vitals.health - 100.0).abs() < 0.01);

    // 3. VppAction::SetTime updates server date-time cleanly (#30)
    coord.apply_vpp_admin_action(
        &mut input,
        VppAction::SetTime {
            year: 2026,
            month: 11,
            day: 12,
            hour: 18,
            minute: 30,
        },
        &journal,
    );
    assert_eq!(coord.environment.date_time().hour, 18);
    assert_eq!(coord.environment.date_time().minute, 30);

    // 4. Family-sharing owner SteamID ban check (#27)
    let borrower_steam_id = 76561198000011111_u64;
    let banned_owner_steam_id = 76561198000099999_u64;
    let bans_before = coord.bans_enforced;
    super::stage4::apply_steam_validation_and_advance_with_owner(
        borrower_steam_id,
        banned_owner_steam_id,
        0,
        &mut input,
        &mut coord,
        &journal,
    );
    assert_eq!(coord.bans_enforced, bans_before + 1);
    assert!(journal.borrow().iter().any(|ev| {
        ev.stage == "steam_auth_verdict"
            && ev.classification == Some("steam_family_share_owner_banned")
    }));
}

#[test]
fn p4_container_persistence_wildlife_drops_diseases_cli_mod_and_prometheus() {
    use dayz_config::{
        admin_lists::{AccessControlLists, BeServerConfig},
        beta_config::DedicatedServerConfig,
        cli_compat::DedicatedCliArgs,
        events_xml::EventsConfig,
        messages_xml::MessagesConfig,
    };
    use dayz_enforce::{
        combat::{BallisticProfile, HitDamageRequest, HitZone},
        storage_file::AsyncFilePlayersDb,
        world_storage::AsyncWorldObjectStore,
    };
    use dayz_world::{
        CreatureKind,
        entity::{EntityKind, NetworkObjectSpec},
    };
    use std::ffi::OsString;

    let root = diagnostic_report_case();
    let persistence_dir = root.join("storage_p4");
    let mpmissions = root.join("mpmissions");
    std::fs::create_dir_all(&persistence_dir).unwrap();
    std::fs::create_dir_all(mpmissions.join("dayzOffline.chernarusplus")).unwrap();

    let events = EventsConfig::parse_and_validate(
        r#"<events>
            <event name="StaticContaminatedArea">
                <nominal>1</nominal><min>1</min><max>1</max>
                <lifetime>120</lifetime><restock>0</restock>
                <saferadius>50</saferadius><distanceradius>50</distanceradius><cleanupradius>40</cleanupradius>
                <flags deletable="0" init_random="0" remove_damaged="0"/>
                <position>fixed</position><limit>child</limit><active>1</active>
                <children>
                    <child lootmax="0" lootmin="0" max="1" min="1" type="ContaminatedArea_Static"/>
                </children>
            </event>
        </events>"#,
    )
    .unwrap();

    let cfg = DedicatedServerConfig::from_raw_texts(
        "hostname=\"P4\"; maxPlayers=4; verifySignatures=0; class Missions { class DayZ { template=\"dayzOffline.chernarusplus\"; }; };",
        DedicatedCliArgs {
            persistence_dir: Some(persistence_dir.clone()),
            ..Default::default()
        },
        &mpmissions,
        r#"<types>
            <type name="SeaChest">
                <nominal>2</nominal><lifetime>3888000</lifetime><restock>0</restock>
                <min>1</min><quantmin>-1</quantmin><quantmax>-1</quantmax><cost>100</cost>
                <flags count_in_cargo="0" count_in_hoarder="1" count_in_map="1" count_in_player="0" crafted="0" deloot="0"/>
            </type>
        </types>"#,
        FALLBACK_CHERNARUS_SPAWN_XML,
    )
    .unwrap()
    .with_events_and_territories(events, Default::default(), Vec::new())
    .unwrap()
    .with_ops_configs(
        MessagesConfig::default(),
        None,
        BeServerConfig::default(),
        None,
        AccessControlLists::default(),
        None,
        None,
    )
    .unwrap();

    let pos = [3200.0, 12.0, 3200.0];
    let now_ms = 1_000_u64;
    let chest_oid = {
        let players_db = AsyncFilePlayersDb::open(&persistence_dir).unwrap();
        let world_store = AsyncWorldObjectStore::open(&persistence_dir).unwrap();
        let mut coord = super::stage4::Stage4Coordinator::from_dedicated_config_live(
            &cfg,
            Some(&root),
            players_db,
            world_store,
            false,
        );
        let chest_nid = coord
            .world_runtime
            .spawn_world_object(
                NetworkObjectSpec {
                    kind: EntityKind::Item,
                    shape: "SeaChest".to_owned(),
                    position: pos,
                    orientation: [1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0],
                    scale: 1.0,
                    parent_net_id: None,
                    local: false,
                    initial_flags: 0,
                },
                now_ms,
            )
            .unwrap();
        let rag_nid = coord
            .world_runtime
            .spawn_world_object(
                NetworkObjectSpec {
                    kind: EntityKind::Item,
                    shape: "Rag".to_owned(),
                    position: pos,
                    orientation: [1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0],
                    scale: 1.0,
                    parent_net_id: Some(chest_nid),
                    local: false,
                    initial_flags: 0,
                },
                now_ms,
            )
            .unwrap();
        let _ = coord.world_runtime.set_item_quantity(rag_nid, 4.0, now_ms);
        coord.persist_container_object(chest_nid);
        coord.world_store.as_mut().unwrap().flush_blocking().unwrap();
        coord.world_runtime.registry().get(chest_nid).unwrap().object_id
    };

    // 1. Restart coordinator & verify CT01 container cargo item & quantity restored (#25)
    let players_db2 = AsyncFilePlayersDb::open(&persistence_dir).unwrap();
    let world_store2 = AsyncWorldObjectStore::open(&persistence_dir).unwrap();
    let mut coord = super::stage4::Stage4Coordinator::from_dedicated_config_live(
        &cfg,
        Some(&root),
        players_db2,
        world_store2,
        false,
    );
    let restored_chest = coord
        .world_runtime
        .registry()
        .iter_active()
        .find(|obj| {
            obj.shape == "SeaChest"
                && (obj.position[0] - pos[0]).abs() < 0.05
                && (obj.position[2] - pos[2]).abs() < 0.05
        })
        .expect("persisted SeaChest must restore across restart")
        .net_id;
    let _ = chest_oid;
    let restored_rag = coord
        .world_runtime
        .registry()
        .iter_active()
        .find(|obj| obj.parent_net_id == Some(restored_chest) && obj.shape == "Rag")
        .expect("persisted child Rag must restore inside SeaChest")
        .net_id;
    assert!(
        (coord.world_runtime.item_quantity(restored_rag).unwrap().quantity - 4.0).abs() < 0.01
    );

    // 2. Wildlife kill drops animal steak (#34)
    let journal = Rc::new(RefCell::new(Vec::new()));
    let (_addr, mut input, _sp, _tx, peers) =
        spawn_paired_multi_peers(1, 38190, &mut coord, &journal);
    let sess0 = peers[0].session;
    let uid0 = peers[0].uid.clone();
    let p0_pos = coord.sessions.get(&sess0).unwrap().spawn_pos;
    let p0_dpnid = peers[0].dpnid.max(1) as u32;
    let p0_nid = coord
        .sessions
        .get(&sess0)
        .unwrap()
        .world_net_id
        .expect("player net id");
    let p0_oid = coord.world_runtime.registry().get(p0_nid).unwrap().object_id;

    let deer_pos = [p0_pos[0] + 3.0, p0_pos[1], p0_pos[2]];
    let deer_aid = coord
        .creature_ai
        .spawn_agent(CreatureKind::Deer, "Animal_CervusElaphus", deer_pos, 5.0, None)
        .expect("deer AI agent");
    let deer_nid = coord
        .world_runtime
        .spawn_world_object(
            NetworkObjectSpec {
                kind: EntityKind::DayZCreature,
                shape: "Animal_CervusElaphus".to_owned(),
                position: deer_pos,
                orientation: [1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0],
                scale: 1.0,
                parent_net_id: None,
                local: false,
                initial_flags: 0,
            },
            coord.elapsed_ms(),
        )
        .unwrap();
    let deer_oid = coord.world_runtime.registry().get(deer_nid).unwrap().object_id;
    coord.creature_ai.bind_net_id(deer_aid, deer_nid);
    coord.creature_by_net_id.insert(deer_nid, deer_aid);
    coord.creature_by_object_id.insert(deer_oid, deer_aid);
    coord.creature_bindings.insert(deer_aid, (deer_nid, deer_oid));

    let mut killed_deer = false;
    for seq in 1..=3_u64 {
        if seq > 1 {
            std::thread::sleep(Duration::from_millis(60));
        }
        let deer_kill_req = HitDamageRequest::from_ballistic(
            Some(p0_dpnid),
            deer_nid.raw() as u32,
            HitZone::Head,
            BallisticProfile::rifle_556(),
            3.0,
            seq,
        );
        let deer_hit = coord
            .validate_and_apply_combat_hit(
                &mut input,
                u64::from(p0_dpnid),
                Some(&uid0),
                true,
                Some(p0_nid),
                p0_oid,
                p0_pos,
                deer_nid,
                deer_oid,
                deer_pos,
                None,
                HitZone::Head,
                &deer_kill_req,
                Some(peers[0].source),
                &journal,
            )
            .expect("clear-LOS headshot on deer must land");
        if deer_hit.killed {
            killed_deer = true;
            break;
        }
    }
    assert!(killed_deer, "deer must die within 3 headshots");
    assert!(
        coord
            .world_runtime
            .registry()
            .iter_active()
            .any(|obj| obj.shape == "DeerSteakMeat"),
        "killing a deer should drop DeerSteakMeat"
    );

    // 3. Gas zone chemical poisoning + shock unconsciousness threshold (75.0) (#35)
    let gas_pos = coord
        .dynamic_events
        .iter()
        .find(|e| e.kind == super::stage4::DynamicEventKind::ContaminatedZone)
        .expect("gas zone")
        .position;
    if let Some(s0) = coord.sessions.get_mut(&sess0) {
        s0.spawn_pos = gas_pos;
    }
    coord.step_survival(&mut input, 1_000, 1.0, &journal);
    assert!(
        coord
            .enforce_mission
            .player_sim(&uid0)
            .unwrap()
            .medical
            .chemical_poisoning_level
            > 0.05
    );
    if let Some(s0) = coord.sessions.get_mut(&sess0) {
        s0.spawn_pos = p0_pos;
    }
    coord.enforce_mission.player_sim_mut(&uid0).unwrap().vitals.shock = 40.0;
    coord.step_survival(&mut input, 2_000, 1.0, &journal);
    assert!(!coord.enforce_mission.player_sim(&uid0).unwrap().is_unconscious);
    coord.enforce_mission.player_sim_mut(&uid0).unwrap().vitals.shock = 82.0;
    coord.step_survival(&mut input, 3_000, 1.0, &journal);
    assert!(coord.enforce_mission.player_sim(&uid0).unwrap().is_unconscious);

    // 4. Space-separated -mod / -serverMod CLI flags & A2S clock/rules meta (#47, #48)
    let cli_args: Vec<OsString> = vec![
        "run".into(),
        "-config=serverDZ.cfg".into(),
        "-mod".into(),
        "@CF;@VPP".into(),
        "-serverMod".into(),
        "@Admin".into(),
    ];
    let super::cli::Mode::Run(parsed_run) = super::cli::parse(&cli_args).unwrap() else {
        panic!("expected Mode::Run");
    };
    assert_eq!(parsed_run.mods, vec!["@CF", "@VPP"]);
    assert_eq!(parsed_run.server_mods, vec!["@Admin"]);

    let info_pkt =
        super::dedicated::build_a2s_info_bytes(&cfg, 0, None, false, super::dedicated::listing_tags(&cfg, (18, 45), true)).unwrap();
    let info_str = String::from_utf8_lossy(&info_pkt);
    assert!(info_str.contains("battleye,"));
    let dayz_query::Reply::Info(info) = dayz_query::decode_reply(&info_pkt).unwrap() else {
        panic!("expected INFO");
    };
    assert!(!info.secure);
    assert!(info_str.contains("18:45"));
    assert!(info_str.contains("shard"));
    let rules_pkt = super::dedicated::build_a2s_rules_bytes_with_meta(
        &cfg,
        &[("@CF".to_owned(), Some(1_559_212_036))],
        &[],
    )
    .unwrap();
    assert!(String::from_utf8_lossy(&rules_pkt).contains("@CF"));
}

#[test]
fn tick_world_does_not_auto_fire_file_signature_ask_on_retail_spawn() {
    use dayz_config::{
        admin_lists::{AccessControlLists, BeServerConfig},
        beta_config::DedicatedServerConfig,
        cli_compat::DedicatedCliArgs,
        messages_xml::MessagesConfig,
    };
    use dayz_enforce::{storage_file::AsyncFilePlayersDb, world_storage::AsyncWorldObjectStore};
    use dayz_pbo::{
        catalog::{PboCatalog, PboScanConfig},
        session_verifier::{PboSessionVerifier, PboSessionVerifierConfig, SigVerMode},
        verify::{PboVerificationEngine, PboVerificationPolicy, SignatureVerificationLevel},
    };

    let root = diagnostic_report_case();
    let persistence_dir = root.join("storage_no_phase_c_autofire");
    let mpmissions = root.join("mpmissions");
    std::fs::create_dir_all(&persistence_dir).unwrap();
    std::fs::create_dir_all(mpmissions.join("dayzOffline.chernarusplus")).unwrap();
    let cfg = DedicatedServerConfig::from_raw_texts(
        "hostname=\"NoAutoPhaseC\"; maxPlayers=4; verifySignatures=0; class Missions { class DayZ { template=\"dayzOffline.chernarusplus\"; }; };",
        DedicatedCliArgs {
            persistence_dir: Some(persistence_dir.clone()),
            ..Default::default()
        },
        &mpmissions,
        "<types/>",
        FALLBACK_CHERNARUS_SPAWN_XML,
    )
    .unwrap()
    .with_ops_configs(
        MessagesConfig::default(),
        None,
        BeServerConfig::default(),
        None,
        AccessControlLists::default(),
        None,
        None,
    )
    .unwrap();

    let players_db = AsyncFilePlayersDb::open(&persistence_dir).unwrap();
    let world_store = AsyncWorldObjectStore::open(&persistence_dir).unwrap();
    let mut coord = super::stage4::Stage4Coordinator::from_dedicated_config_live(
        &cfg,
        Some(&root),
        players_db,
        world_store,
        false,
    );
    let journal = Rc::new(RefCell::new(Vec::new()));
    let (_server_addr, mut input, _sp, _tx_log, peers) =
        spawn_paired_multi_peers(1, 38190, &mut coord, &journal);
    let sess0 = peers[0].session;

    // Configure verifySignatures=2 with an approved verifier and a catalog containing scripts.pbo.
    let pbo_dir = root.join("dta_no_autofire");
    std::fs::create_dir_all(&pbo_dir).unwrap();
    let mut pbo_raw = Vec::new();
    pbo_raw.push(0);
    pbo_raw.extend_from_slice(&0x5665_7273u32.to_le_bytes());
    pbo_raw.extend_from_slice(&[0u8; 16]);
    pbo_raw.extend_from_slice(b"prefix\0scripts\\\0\0");
    pbo_raw.extend_from_slice(b"init.c\0");
    pbo_raw.extend_from_slice(&0u32.to_le_bytes());
    pbo_raw.extend_from_slice(&4u32.to_le_bytes());
    pbo_raw.extend_from_slice(&0u32.to_le_bytes());
    pbo_raw.extend_from_slice(&0u32.to_le_bytes());
    pbo_raw.extend_from_slice(&4u32.to_le_bytes());
    pbo_raw.extend_from_slice(&[0u8; 21]);
    pbo_raw.extend_from_slice(b"void");
    pbo_raw.push(0);
    pbo_raw.extend_from_slice(&[0xAAu8; 20]);
    std::fs::write(pbo_dir.join("scripts.pbo"), &pbo_raw).unwrap();

    let catalog = PboCatalog::scan_directory(&pbo_dir, &PboScanConfig::default()).unwrap();
    let engine = PboVerificationEngine::new(
        catalog,
        PboVerificationPolicy {
            signature_level: SignatureVerificationLevel::Strict,
            require_client_gproj_hash: false,
            ..PboVerificationPolicy::default()
        },
    );
    let mut verifier = PboSessionVerifier::new(
        engine.clone(),
        PboSessionVerifierConfig {
            mode: SigVerMode::Disabled,
            require_client_gproj_hash: false,
            ..PboSessionVerifierConfig::default()
        },
    );
    let _ = verifier.start(1, 1000).unwrap();
    assert!(verifier.is_approved());

    coord.sig_ver_required = 2;
    coord.pbo_engine = Some(engine);
    coord.pbo_verifiers.insert(sess0, verifier);
    {
        let sess = coord.sessions.get_mut(&sess0).unwrap();
        sess.client_state = 9;
        sess.on_connect_sent = true;
        assert!(sess.world_object_id.is_some());
        assert!(!sess.phase_c_ask_sent);
    }

    coord.tick_world(&mut input, 16, &journal);

    let sess = coord.sessions.get(&sess0).expect("session must stay connected");
    assert!(!sess.phase_c_ask_sent, "tick_world must not auto-fire FileSignatureAsk(87)");
}

#[test]
fn handle_raw_game_message_ignores_eid_39_without_noise_or_anticheat() {
    use dayz_config::{
        admin_lists::{AccessControlLists, BeServerConfig},
        beta_config::DedicatedServerConfig,
        cli_compat::DedicatedCliArgs,
        messages_xml::MessagesConfig,
    };
    use dayz_enforce::{storage_file::AsyncFilePlayersDb, world_storage::AsyncWorldObjectStore};

    let root = diagnostic_report_case();
    let persistence_dir = root.join("storage_ignore_eid39");
    let mpmissions = root.join("mpmissions");
    std::fs::create_dir_all(&persistence_dir).unwrap();
    std::fs::create_dir_all(mpmissions.join("dayzOffline.chernarusplus")).unwrap();
    let cfg = DedicatedServerConfig::from_raw_texts(
        "hostname=\"IgnoreEid39\"; maxPlayers=4; verifySignatures=0; class Missions { class DayZ { template=\"dayzOffline.chernarusplus\"; }; };",
        DedicatedCliArgs {
            persistence_dir: Some(persistence_dir.clone()),
            ..Default::default()
        },
        &mpmissions,
        "<types/>",
        FALLBACK_CHERNARUS_SPAWN_XML,
    )
    .unwrap()
    .with_ops_configs(
        MessagesConfig::default(),
        None,
        BeServerConfig::default(),
        None,
        AccessControlLists::default(),
        None,
        None,
    )
    .unwrap();

    let players_db = AsyncFilePlayersDb::open(&persistence_dir).unwrap();
    let world_store = AsyncWorldObjectStore::open(&persistence_dir).unwrap();
    let mut coord = super::stage4::Stage4Coordinator::from_dedicated_config_live(
        &cfg,
        Some(&root),
        players_db,
        world_store,
        false,
    );
    let journal = Rc::new(RefCell::new(Vec::new()));
    let (_server_addr, mut input, _sp, _tx_log, peers) =
        spawn_paired_multi_peers(1, 38195, &mut coord, &journal);
    let sess0 = peers[0].session;
    let src0 = peers[0].source;

    let before_ignored = coord.ignored_log_count;
    let before_anticheat = coord.combat_anticheat_denials;
    let payload: [u8; 14] = [
        0x27, 0xa0, 0xc1, 0xc1, 0x89, 0x27, 0x89, 0x00, 0x01, 0x03, 0x00, 0x04, 0x80, 0x3e,
    ];
    coord.handle_raw_game_message(&mut input, sess0, src0, 39, &payload, &journal);

    assert_eq!(coord.ignored_log_count, before_ignored);
    assert_eq!(coord.combat_anticheat_denials, before_anticheat);
}

#[test]
fn milestone_b_open_can_roadflare_single_batch_fall_and_spawnable_locations() {
    use dayz_config::{
        admin_lists::{AccessControlLists, BeServerConfig},
        beta_config::DedicatedServerConfig,
        cli_compat::DedicatedCliArgs,
        messages_xml::MessagesConfig,
        spawnable_types::SpawnableTypesConfig,
    };
    use dayz_enforce::{storage_file::AsyncFilePlayersDb, world_storage::AsyncWorldObjectStore};
    use dayz_world::{
        entity::{EntityKind, NetworkObjectSpec},
        wire_codec::{CreateLocation, ParamsWriter, hash37_lower},
    };

    let root = diagnostic_report_case();
    let persistence_dir = root.join("storage_milestone_b");
    let mpmissions = root.join("mpmissions");
    std::fs::create_dir_all(&persistence_dir).unwrap();
    std::fs::create_dir_all(mpmissions.join("dayzOffline.chernarusplus")).unwrap();
    let cfg = DedicatedServerConfig::from_raw_texts(
        "hostname=\"MilestoneB\"; maxPlayers=4; verifySignatures=0; class Missions { class DayZ { template=\"dayzOffline.chernarusplus\"; }; };",
        DedicatedCliArgs {
            persistence_dir: Some(persistence_dir.clone()),
            ..Default::default()
        },
        &mpmissions,
        "<types/>",
        FALLBACK_CHERNARUS_SPAWN_XML,
    )
    .unwrap()
    .with_ops_configs(
        MessagesConfig::default(),
        None,
        BeServerConfig::default(),
        None,
        AccessControlLists::default(),
        None,
        None,
    )
    .unwrap();

    let players_db = AsyncFilePlayersDb::open(&persistence_dir).unwrap();
    let world_store = AsyncWorldObjectStore::open(&persistence_dir).unwrap();
    let mut coord = super::stage4::Stage4Coordinator::from_dedicated_config_live(
        &cfg,
        Some(&root),
        players_db,
        world_store,
        false,
    );
    let journal = Rc::new(RefCell::new(Vec::new()));
    let (_server_addr, mut input, _sp, _tx_log, peers) =
        spawn_paired_multi_peers(1, 38210, &mut coord, &journal);
    let sess0 = peers[0].session;
    let src0 = peers[0].source;
    let uid0 = peers[0].uid.clone();
    let p0_nid = coord.sessions.get(&sess0).unwrap().world_net_id.unwrap();
    let p0_oid = coord.sessions.get(&sess0).unwrap().world_object_id.unwrap();
    let p0_pos = coord.sessions.get(&sess0).unwrap().spawn_pos;

    // 1. ActionOpen(0) on BrisketSpread -> BrisketSpread_Opened in hands with quantity.
    let can_nid = coord
        .world_runtime
        .spawn_world_object(
            NetworkObjectSpec {
                kind: EntityKind::Item,
                shape: "BrisketSpread".to_owned(),
                position: p0_pos,
                parent_net_id: Some(p0_nid),
                ..Default::default()
            },
            1000,
        )
        .unwrap();
    let can_oid = coord.world_runtime.registry().get(can_nid).unwrap().object_id;
    coord.world_runtime.set_item_location(
        can_nid,
        CreateLocation::Hands { parent_net_id: p0_oid },
    );
    coord.session_hands_item.insert(sess0, can_oid);

    let mut pw_open = ParamsWriter::new();
    pw_open.write_int(1); // INPUT_UDT_STANDARD_ACTION_START
    pw_open.write_uint(0); // ActionOpen(0)
    pw_open.write_network_id(can_oid);
    pw_open.write_network_id(0);
    pw_open.write_int(0);
    pw_open.write_vec3(p0_pos).unwrap();
    pw_open.write_int(10);
    coord.dispatch_client_udt_entry(&mut input, sess0, &pw_open.into_bytes(), src0, &journal);

    let hands_oid = coord.session_hands_item.get(&sess0).copied().unwrap();
    assert_ne!(hands_oid, can_oid);
    let opened = coord.world_runtime.registry().get_by_object_id(hands_oid).unwrap();
    assert_eq!(opened.shape, "BrisketSpread_Opened");
    assert!(coord.world_runtime.item_quantity(opened.net_id).is_some());

    // 2. ActionTurnOnWhileInHands(11) on Roadflare activates burning_state=1.
    let flare_nid = coord
        .world_runtime
        .spawn_world_object(
            NetworkObjectSpec {
                kind: EntityKind::Item,
                shape: "Roadflare".to_owned(),
                position: p0_pos,
                parent_net_id: Some(p0_nid),
                ..Default::default()
            },
            1100,
        )
        .unwrap();
    let flare_oid = coord.world_runtime.registry().get(flare_nid).unwrap().object_id;
    coord.session_hands_item.insert(sess0, flare_oid);
    let mut pw_flare = ParamsWriter::new();
    pw_flare.write_int(1);
    pw_flare.write_uint(11); // ActionTurnOnWhileInHands
    pw_flare.write_network_id(flare_oid);
    pw_flare.write_network_id(0);
    pw_flare.write_int(0);
    pw_flare.write_vec3(p0_pos).unwrap();
    pw_flare.write_int(11);
    coord.dispatch_client_udt_entry(&mut input, sess0, &pw_flare.into_bytes(), src0, &journal);
    let flare_state = coord.active_energy_items.get(&flare_nid).expect("roadflare tracked");
    assert!(flare_state.switched_on);
    assert_eq!(flare_state.burning_state, 1);

    // 3. Single-batch vertical drop (>= 6m) applies fall damage and leg fracture.
    {
        let sess = coord.sessions.get_mut(&sess0).unwrap();
        sess.client_sim_ready = true;
        sess.climbing_ladder = false;
        sess.seated_vehicle_oid = None;
        sess.fall_peak_y = None;
        sess.fall_descending_ticks = 0;
    }
    let hp_before = coord.enforce_mission.player_sim(&uid0).unwrap().vitals.health;
    coord.apply_player_fall_check(&mut input, sess0, [p0_pos[0], p0_pos[1] + 6.5, p0_pos[2]], p0_pos, 1200, &journal);
    coord.apply_player_fall_check(&mut input, sess0, p0_pos, p0_pos, 1250, &journal);
    let sim_after = coord.enforce_mission.player_sim(&uid0).unwrap();
    assert!(sim_after.vitals.health < hp_before, "single-batch 6.5m fall must damage health");
    assert!(sim_after.medical.broken_legs_state > 0, "single-batch 6.5m fall must fracture legs");

    // 4. attach_spawnable_children_for_object assigns Attachment/Cargo locations & quantity.
    let spawnable_xml = r#"
<spawnabletypes>
  <type name="AKM">
    <attachments chance="1.0"><item name="Mag_AKM_30Rnd" chance="1.0" /></attachments>
    <cargo chance="1.0"><item name="BandageDressing" chance="1.0" /></cargo>
  </type>
</spawnabletypes>"#;
    let st_cfg = SpawnableTypesConfig::parse_str(spawnable_xml).unwrap();
    let akm_nid = coord
        .world_runtime
        .spawn_world_object(
            NetworkObjectSpec {
                kind: EntityKind::Item,
                shape: "AKM".to_owned(),
                position: p0_pos,
                ..Default::default()
            },
            1300,
        )
        .unwrap();
    let akm_oid = coord.world_runtime.registry().get(akm_nid).unwrap().object_id;
    let cnt = super::stage5::attach_spawnable_children_for_object(
        &mut coord.world_runtime,
        akm_nid,
        "AKM",
        p0_pos,
        &st_cfg,
        42,
        1300,
    );
    assert_eq!(cnt, 2);
    let children = coord.world_runtime.registry().children_of(akm_nid);
    assert_eq!(children.len(), 2);
    let mut saw_mag_att = false;
    let mut saw_cargo = false;
    for &cnid in children {
        let obj = coord.world_runtime.registry().get(cnid).unwrap();
        let loc = *coord.world_runtime.item_location(cnid).unwrap();
        if obj.shape == "Mag_AKM_30Rnd" {
            assert_eq!(
                loc,
                CreateLocation::Attachment {
                    parent_net_id: akm_oid,
                    slot_id: hash37_lower("magazine") as i32,
                }
            );
            saw_mag_att = true;
        } else if obj.shape == "BandageDressing" {
            assert!(matches!(loc, CreateLocation::Cargo { parent_net_id, .. } if parent_net_id == akm_oid));
            assert!(coord.world_runtime.item_quantity(cnid).is_some());
            saw_cargo = true;
        }
    }
    assert!(saw_mag_att && saw_cargo);
}

#[test]
fn milestone_c_spawnable_vehicle_parts_and_firearm_aggro_kill_loot() {
    use dayz_config::{
        admin_lists::{AccessControlLists, BeServerConfig},
        beta_config::DedicatedServerConfig,
        cli_compat::DedicatedCliArgs,
        messages_xml::MessagesConfig,
        spawnable_types::SpawnableTypesConfig,
    };
    use dayz_enforce::{storage_file::AsyncFilePlayersDb, world_storage::AsyncWorldObjectStore};
    use dayz_world::{
        CreatureKind,
        entity::{EntityKind, NetworkObjectSpec},
        replication_wire::{FireWeaponMsg, FirearmDamageMsg, ReplicationMessage, ShotEventBatchMsg, ShotEventMsg},
        wire_codec::CreateLocation,
    };

    let root = diagnostic_report_case();
    let persistence_dir = root.join("storage_milestone_c");
    let mpmissions = root.join("mpmissions");
    std::fs::create_dir_all(&persistence_dir).unwrap();
    std::fs::create_dir_all(mpmissions.join("dayzOffline.chernarusplus")).unwrap();
    let cfg = DedicatedServerConfig::from_raw_texts(
        "hostname=\"MilestoneC\"; maxPlayers=4; verifySignatures=0; class Missions { class DayZ { template=\"dayzOffline.chernarusplus\"; }; };",
        DedicatedCliArgs {
            persistence_dir: Some(persistence_dir.clone()),
            ..Default::default()
        },
        &mpmissions,
        "<types/>",
        FALLBACK_CHERNARUS_SPAWN_XML,
    )
    .unwrap()
    .with_ops_configs(
        MessagesConfig::default(),
        None,
        BeServerConfig::default(),
        None,
        AccessControlLists::default(),
        None,
        None,
    )
    .unwrap();

    let players_db = AsyncFilePlayersDb::open(&persistence_dir).unwrap();
    let world_store = AsyncWorldObjectStore::open(&persistence_dir).unwrap();
    let mut coord = super::stage4::Stage4Coordinator::from_dedicated_config_live(
        &cfg,
        Some(&root),
        players_db,
        world_store,
        false,
    );
    let journal = Rc::new(RefCell::new(Vec::new()));
    let (_server_addr, mut input, _sp, _tx_log, peers) =
        spawn_paired_multi_peers(1, 38220, &mut coord, &journal);
    let sess0 = peers[0].session;
    let src0 = peers[0].source;
    let p0_nid = coord.sessions.get(&sess0).unwrap().world_net_id.unwrap();
    let p0_pos = coord.sessions.get(&sess0).unwrap().spawn_pos;

    // 1. Vehicle spawned with cfgspawnabletypes omitting SparkPlug creates physical attachments & blocks engine start.
    let veh_xml = r#"
<spawnabletypes>
  <type name="OffroadHatchback">
    <attachments chance="1.0"><item name="CarBattery" chance="1.0" /></attachments>
    <attachments chance="1.0"><item name="CarRadiator" chance="1.0" /></attachments>
    <attachments chance="1.0"><item name="NivaWheel" chance="1.0" /></attachments>
    <attachments chance="1.0"><item name="NivaWheel" chance="1.0" /></attachments>
    <attachments chance="1.0"><item name="NivaWheel" chance="1.0" /></attachments>
    <attachments chance="1.0"><item name="NivaWheel" chance="1.0" /></attachments>
  </type>
</spawnabletypes>"#;
    let st_veh = SpawnableTypesConfig::parse_str(veh_xml).unwrap();
    let veh_nid = coord
        .world_runtime
        .spawn_world_object(
            NetworkObjectSpec {
                kind: EntityKind::Vehicle,
                shape: "OffroadHatchback".to_owned(),
                position: [p0_pos[0] + 6.0, p0_pos[1], p0_pos[2]],
                ..Default::default()
            },
            1000,
        )
        .unwrap();
    let mut veh_state = super::stage5::equip_vehicle_from_spawnable_types(
        &mut coord.world_runtime,
        None,
        veh_nid,
        &st_veh,
        1000,
    )
    .expect("vehicle must equip from cfgspawnabletypes");
    assert!(veh_state.parts.has_battery);
    assert!(veh_state.parts.has_radiator);
    assert!(!veh_state.parts.has_ignition_plug);
    assert_eq!(coord.world_runtime.registry().children_of(veh_nid).len(), 6);
    assert!(
        coord
            .world_runtime
            .registry()
            .children_of(veh_nid)
            .iter()
            .all(|&cid| matches!(
                coord.world_runtime.item_location(cid),
                Some(CreateLocation::Attachment { .. })
            ))
    );
    assert!(veh_state.try_start_engine().is_err(), "missing SparkPlug must prevent engine start");
    veh_state.parts.attach_part(&veh_state.spec, 9_999_001, "SparkPlug", 1.0);
    assert!(veh_state.try_start_engine().is_ok(), "attaching SparkPlug enables engine start");

    // 2. Firearm fire -> gunshot noise aggros nearby infected -> ShotEventBatch kill preserves infected cargo loot.
    let zed_pos = [p0_pos[0], p0_pos[1], p0_pos[2] + 35.0];
    let zed_cid = coord
        .creature_ai
        .spawn_agent(CreatureKind::Infected, "ZmbM_HermitSkinny_Base", zed_pos, 10.0, None)
        .unwrap();
    let zed_nid = coord
        .world_runtime
        .spawn_world_object(
            NetworkObjectSpec {
                kind: EntityKind::DayZCreature,
                shape: "ZmbM_HermitSkinny_Base".to_owned(),
                position: zed_pos,
                ..Default::default()
            },
            1100,
        )
        .unwrap();
    let zed_oid = coord.world_runtime.registry().get(zed_nid).unwrap().object_id;
    coord.creature_ai.bind_net_id(zed_cid, zed_nid);
    coord.creature_by_object_id.insert(zed_oid, zed_cid);
    coord.creature_by_net_id.insert(zed_nid, zed_cid);
    coord.creature_bindings.insert(zed_cid, (zed_nid, zed_oid));

    let zed_st = SpawnableTypesConfig::parse_str(
        r#"<spawnabletypes><type name="ZmbM_HermitSkinny_Base"><cargo chance="1.0"><item name="BandageDressing" chance="1.0" /></cargo></type></spawnabletypes>"#,
    )
    .unwrap();
    assert_eq!(
        super::stage5::attach_spawnable_children_for_object(
            &mut coord.world_runtime,
            zed_nid,
            "ZmbM_HermitSkinny_Base",
            zed_pos,
            &zed_st,
            77,
            1100,
        ),
        1
    );

    let akm_nid = coord
        .world_runtime
        .spawn_world_object(
            NetworkObjectSpec {
                kind: EntityKind::Item,
                shape: "AKM".to_owned(),
                position: p0_pos,
                parent_net_id: Some(p0_nid),
                ..Default::default()
            },
            1150,
        )
        .unwrap();
    let akm_oid = coord.world_runtime.registry().get(akm_nid).unwrap().object_id;
    coord.session_hands_item.insert(sess0, akm_oid);
    {
        let w = coord.ensure_weapon_state_mut(akm_nid, "AKM");
        w.chambered = true;
        w.chamber_fired_out = false;
    }
    let fire_pkt = ReplicationMessage::FireWeapon(FireWeaponMsg {
        weapon_oid: akm_oid,
        weapon_type: "AKM".to_owned(),
        muzzle: 0,
        mode: 0,
        pos: p0_pos,
        weapon_sound_ext_index: 0,
        shooter_inside_building: false,
        shooter_inside_vehicle: false,
        obstruction: 0.0,
        occlusion: 0.0,
    })
    .encode_framed()
    .unwrap();
    coord.handle_game_message(&mut input, sess0, src0, &fire_pkt, &journal);
    assert!(
        coord.creature_ai.agent(zed_cid).unwrap().target_player_id.is_some(),
        "gunshot alert_noise must aggro nearby infected at 35m"
    );

    let kill_batch = ReplicationMessage::ShotEventBatch(ShotEventBatchMsg {
        response: false,
        events: vec![Some(ShotEventMsg {
            source_oid: akm_oid,
            projectile_id: [9; 6],
            terminate: true,
            simulation_time: 120,
            in_pos: [p0_pos[0], p0_pos[1] + 1.4, p0_pos[2]],
            in_speed: [0.0, 0.0, 715.0],
            out_pos: [zed_pos[0], zed_pos[1] + 1.6, zed_pos[2]],
            out_speed: [0.0, 0.0, 715.0],
            hits: vec![Some(FirearmDamageMsg {
                target_oid: zed_oid,
                components: vec![0],
                proxies: Vec::new(),
                packed_flags: 0,
                hit_obj_pos: [zed_pos[0], zed_pos[1] + 1.6, zed_pos[2]],
                hit_obj_rot_raw: 0,
                in_pos: [zed_pos[0], zed_pos[1] + 1.6, zed_pos[2]],
                in_speed: [0.0, 0.0, 715.0],
                out_pos: [zed_pos[0], zed_pos[1] + 1.6, zed_pos[2]],
                ..Default::default()
            })],
        })],
    })
    .encode_framed()
    .unwrap();
    coord.handle_game_message(&mut input, sess0, src0, &kill_batch, &journal);
    assert!(!coord.creature_ai.agent(zed_cid).unwrap().alive, "shot should kill infected");
    assert_eq!(
        coord.world_runtime.registry().children_of(zed_nid).len(),
        1,
        "killed infected cargo item must remain attached for looting"
    );
}

#[test]
fn latest_move_pose_tracks_quantized_delta_reanchor_and_yaw() {
    use dayz_config::{
        admin_lists::{AccessControlLists, BeServerConfig},
        beta_config::DedicatedServerConfig,
        cli_compat::DedicatedCliArgs,
        messages_xml::MessagesConfig,
    };
    use dayz_enforce::{
        storage_file::AsyncFilePlayersDb, world_storage::AsyncWorldObjectStore,
    };
    use dayz_world::{
        replication_wire::{
            InputU8Sample, NetworkInputChunk, NetworkInputData, ReplicationMessage,
            UpdateNetworkInputActionsMsg,
        },
        wire_codec::{UA_MOVE_FORWARD, UA_TURBO, encode_latest_move_pose},
    };

    let root = diagnostic_report_case();
    let persistence_dir = root.join("storage_1");
    let mpmissions = root.join("mpmissions");
    std::fs::create_dir_all(&persistence_dir).unwrap();
    std::fs::create_dir_all(mpmissions.join("dayzOffline.chernarusplus")).unwrap();

    let cfg = DedicatedServerConfig::from_raw_texts(
        "hostname=\"LatestMove Reanchor Test\"; maxPlayers=8; verifySignatures=0; class Missions { class DayZ { template=\"dayzOffline.chernarusplus\"; }; };",
        DedicatedCliArgs {
            persistence_dir: Some(persistence_dir.clone()),
            ..Default::default()
        },
        &mpmissions,
        "<types/>",
        FALLBACK_CHERNARUS_SPAWN_XML,
    )
    .unwrap()
    .with_ops_configs(
        MessagesConfig::default(),
        None,
        BeServerConfig::default(),
        None,
        AccessControlLists::default(),
        None,
        None,
    )
    .unwrap();

    let players_db = AsyncFilePlayersDb::open(&persistence_dir).unwrap();
    let world_store = AsyncWorldObjectStore::open(&persistence_dir).unwrap();
    let mut coord = super::stage4::Stage4Coordinator::from_dedicated_config_live(
        &cfg,
        Some(&root),
        players_db,
        world_store,
        false,
    );

    let journal = Rc::new(RefCell::new(Vec::new()));
    let (_server_addr, mut input, _sp, _tx_log, peers) =
        spawn_paired_multi_peers(1, 39110, &mut coord, &journal);
    let sess0 = peers[0].session;
    let src0 = peers[0].source;
    let uid0 = peers[0].uid.clone();

    let start_pos = coord.enforce_mission.player_sim(&uid0).unwrap().position;
    let mut base_pos = [start_pos.x, start_pos.y, start_pos.z];
    let target_yaw = 1.15f32;
    let (sin_y, cos_y) = target_yaw.sin_cos();
    let chunk_step_m = 0.80f32; // 4.0m per 5-chunk (1.0s) packet (< max_sprint_speed * 1.0s)
    let packet_count = 15usize; // 60m total, crosses the 50m re-anchor boundary without tripping instant burst limit

    let mut actual_pos = base_pos;
    let mut ts = 100u32;
    for _ in 0..packet_count {
        let mut chunks = Vec::with_capacity(5);
        for chunk_idx in 0..5 {
            actual_pos[0] += sin_y * chunk_step_m;
            actual_pos[2] += cos_y * chunk_step_m;
            let chunk_id = ((4 - chunk_idx) * 200) as u32;
            chunks.push(NetworkInputChunk {
                chunk_id,
                bit_001: Some(vec![
                    InputU8Sample::from_unit_f32(UA_MOVE_FORWARD as i32, 1.0),
                    InputU8Sample::from_unit_f32(UA_TURBO as i32, 1.0),
                ]),
                ..Default::default()
            });
        }
        ts += 1000;
        if (actual_pos[0] - base_pos[0]).abs() > 49.5
            || (actual_pos[2] - base_pos[2]).abs() > 49.5
        {
            base_pos = actual_pos;
        }
        let pkt = ReplicationMessage::UpdateNetworkInputActions(UpdateNetworkInputActionsMsg {
            input_data: NetworkInputData {
                frame_or_timestamp: ts,
                chunks,
            },
            latest_move: encode_latest_move_pose(base_pos, actual_pos, Some(target_yaw)),
        })
        .encode_framed()
        .unwrap();
        coord.handle_game_message(&mut input, sess0, src0, &pkt, &journal);
        coord.tick_world(&mut input, 50, &journal);
    }

    assert!(
        !journal
            .borrow()
            .iter()
            .any(|e| e.stage == "anticheat_movement_clamped"),
        "smooth quantized delta across 50m re-anchor must never trigger anticheat clamp"
    );

    let sim = coord.enforce_mission.player_sim(&uid0).unwrap();
    assert!(
        (sim.position.x - actual_pos[0]).hypot(sim.position.z - actual_pos[2]) < 0.05,
        "sim.position {:?} did not track actual_pos {:?} (base_pos={:?})",
        sim.position,
        actual_pos,
        base_pos
    );
    assert!(
        (sim.yaw - target_yaw).abs() < 0.02,
        "sim.yaw={} expected ~{}",
        sim.yaw,
        target_yaw
    );
    let sess = coord.sessions.get(&sess0).unwrap();
    assert!(
        (sess.spawn_pos[0] - actual_pos[0]).hypot(sess.spawn_pos[2] - actual_pos[2]) < 0.05,
        "session.spawn_pos {:?} did not track actual_pos {:?}",
        sess.spawn_pos,
        actual_pos
    );
    assert!(
        (sess.spawn_yaw - target_yaw).abs() < 0.02,
        "session.spawn_yaw={} expected ~{}",
        sess.spawn_yaw,
        target_yaw
    );
}

#[test]
fn retail_9byte_latest_move_updates_player_pos_and_triggers_zombie_aggro() {
    use dayz_config::{
        admin_lists::{AccessControlLists, BeServerConfig},
        beta_config::DedicatedServerConfig,
        cli_compat::DedicatedCliArgs,
        messages_xml::MessagesConfig,
    };
    use dayz_enforce::{
        storage_file::AsyncFilePlayersDb, world_storage::AsyncWorldObjectStore,
    };
    use dayz_world::{
        replication_wire::{
            InputU8Sample, NetworkInputChunk, NetworkInputData, ReplicationMessage,
            UpdateNetworkInputActionsMsg,
        },
        wire_codec::{UA_MOVE_FORWARD, UA_TURBO, encode_retail_latest_move_pose},
    };

    let root = diagnostic_report_case();
    let persistence_dir = root.join("storage_1");
    let mpmissions = root.join("mpmissions");
    std::fs::create_dir_all(&persistence_dir).unwrap();
    std::fs::create_dir_all(mpmissions.join("dayzOffline.chernarusplus")).unwrap();

    let cfg = DedicatedServerConfig::from_raw_texts(
        "hostname=\"Retail 9B LatestMove Aggro\"; maxPlayers=8; verifySignatures=0; class Missions { class DayZ { template=\"dayzOffline.chernarusplus\"; }; };",
        DedicatedCliArgs {
            persistence_dir: Some(persistence_dir.clone()),
            ..Default::default()
        },
        &mpmissions,
        "<types/>",
        FALLBACK_CHERNARUS_SPAWN_XML,
    )
    .unwrap()
    .with_ops_configs(
        MessagesConfig::default(),
        None,
        BeServerConfig::default(),
        None,
        AccessControlLists::default(),
        None,
        None,
    )
    .unwrap();

    let players_db = AsyncFilePlayersDb::open(&persistence_dir).unwrap();
    let world_store = AsyncWorldObjectStore::open(&persistence_dir).unwrap();
    let mut coord = super::stage4::Stage4Coordinator::from_dedicated_config_live(
        &cfg,
        Some(&root),
        players_db,
        world_store,
        false,
    );

    let journal = Rc::new(RefCell::new(Vec::new()));
    let (_server_addr, mut input, _sp, _tx_log, peers) =
        spawn_paired_multi_peers(1, 39130, &mut coord, &journal);
    let sess0 = peers[0].session;
    let src0 = peers[0].source;
    let uid0 = peers[0].uid.clone();
    let player_oid = coord.sessions[&sess0].world_object_id.unwrap();

    // Advance beyond spawn protection and place an infected 12m ahead along +X.
    if let Some(s) = coord.sessions.get_mut(&sess0) {
        s.spawn_protected_until_ms = 0;
        s.client_sim_ready = true;
    }
    let p0 = coord.enforce_mission.player_sim(&uid0).unwrap().position;
    let zmb_pos = [p0.x + 12.0, p0.y, p0.z];
    let zmb_id = coord
        .creature_ai
        .spawn_agent(dayz_world::CreatureKind::Infected, "ZmbM_PatrolNormal_Autumn", zmb_pos, 15.0, None)
        .unwrap();

    // Walk toward the infected using retail 9-byte [NetworkId(8) + count(1)] latest_move packets.
    let target_pos = [p0.x + 4.0, p0.y, p0.z];
    let mut cur = [p0.x, p0.y, p0.z];
    let mut ts = 100u32;
    for step in 1..=4 {
        cur[0] = p0.x + step as f32 * 1.0;
        ts += 250;
        let pkt = ReplicationMessage::UpdateNetworkInputActions(UpdateNetworkInputActionsMsg {
            input_data: NetworkInputData {
                frame_or_timestamp: ts,
                chunks: vec![NetworkInputChunk {
                    chunk_id: 200,
                    bit_001: Some(vec![
                        InputU8Sample::from_unit_f32(UA_MOVE_FORWARD as i32, 1.0),
                        InputU8Sample::from_unit_f32(UA_TURBO as i32, 1.0),
                    ]),
                    ..Default::default()
                }],
            },
            latest_move: encode_retail_latest_move_pose(player_oid, 2, cur, cur, Some(1.57)),
        })
        .encode_framed()
        .unwrap();
        coord.handle_game_message(&mut input, sess0, src0, &pkt, &journal);
    }

    let sim_after = coord.enforce_mission.player_sim(&uid0).unwrap();
    assert!(
        (sim_after.position.x - target_pos[0]).abs() < 0.1,
        "player position must track retail 9-byte latest_move: got {:?}, expected ~{target_pos:?}",
        sim_after.position
    );

    coord.creature_ai.alert_noise([sim_after.position.x, sim_after.position.y, sim_after.position.z], 10.0, Some(peers[0].dpnid.max(1) as u64));
    coord.last_ai_tick_ms = 0;
    coord.tick_world(&mut input, 100, &journal);
    let agent = coord.creature_ai.agent(zmb_id).unwrap();
    assert_eq!(
        agent.brain,
        dayz_world::AiBrainState::Chase,
        "nearby infected must aggro onto player tracked via retail 9-byte latest_move"
    );
    assert!(agent.target_player_id.is_some());
}

#[test]
fn retail_25byte_dayz_player_latest_move_tracks_position_aggro_and_melee() {
    use dayz_config::{
        admin_lists::{AccessControlLists, BeServerConfig},
        beta_config::DedicatedServerConfig,
        cli_compat::DedicatedCliArgs,
        messages_xml::MessagesConfig,
    };
    use dayz_enforce::{storage_file::AsyncFilePlayersDb, world_storage::AsyncWorldObjectStore};
    use dayz_world::{
        replication_wire::{
            InputU8Sample, NetworkInputChunk, NetworkInputData, ReplicationMessage,
            UpdateNetworkInputActionsMsg,
        },
        wire_codec::{UA_MOVE_FORWARD, UA_TURBO, encode_retail_dayz_player_latest_move},
    };

    let root = diagnostic_report_case();
    let persistence_dir = root.join("storage_1");
    let mpmissions = root.join("mpmissions");
    std::fs::create_dir_all(&persistence_dir).unwrap();
    std::fs::create_dir_all(mpmissions.join("dayzOffline.chernarusplus")).unwrap();

    let cfg = DedicatedServerConfig::from_raw_texts(
        "hostname=\"Retail 25B DayZPlayerMove\"; maxPlayers=8; verifySignatures=0; class Missions { class DayZ { template=\"dayzOffline.chernarusplus\"; }; };",
        DedicatedCliArgs {
            persistence_dir: Some(persistence_dir.clone()),
            ..Default::default()
        },
        &mpmissions,
        "<types/>",
        FALLBACK_CHERNARUS_SPAWN_XML,
    )
    .unwrap()
    .with_ops_configs(
        MessagesConfig::default(),
        None,
        BeServerConfig::default(),
        None,
        AccessControlLists::default(),
        None,
        None,
    )
    .unwrap();

    let players_db = AsyncFilePlayersDb::open(&persistence_dir).unwrap();
    let world_store = AsyncWorldObjectStore::open(&persistence_dir).unwrap();
    let mut coord = super::stage4::Stage4Coordinator::from_dedicated_config_live(
        &cfg,
        Some(&root),
        players_db,
        world_store,
        false,
    );

    let journal = Rc::new(RefCell::new(Vec::new()));
    let (_server_addr, mut input, _sp, _tx_log, peers) =
        spawn_paired_multi_peers(1, 39140, &mut coord, &journal);
    let sess0 = peers[0].session;
    let src0 = peers[0].source;
    let uid0 = peers[0].uid.clone();
    let player_oid = coord.sessions[&sess0].world_object_id.unwrap();

    if let Some(s) = coord.sessions.get_mut(&sess0) {
        s.spawn_protected_until_ms = 0;
        s.client_sim_ready = true;
    }
    let p0 = coord.enforce_mission.player_sim(&uid0).unwrap().position;
    let zmb_pos = [p0.x + 12.0, p0.y, p0.z];
    let zmb_id = coord
        .creature_ai
        .spawn_agent(dayz_world::CreatureKind::Infected, "ZmbM_PatrolNormal_Autumn", zmb_pos, 15.0, None)
        .unwrap();

    let target_pos = [p0.x + 4.0, p0.y, p0.z];
    let mut cur = [p0.x, p0.y, p0.z];
    let mut ts = 100u32;
    for step in 1..=4 {
        cur[0] = p0.x + step as f32 * 1.0;
        ts += 250;
        let pkt = ReplicationMessage::UpdateNetworkInputActions(UpdateNetworkInputActionsMsg {
            input_data: NetworkInputData {
                frame_or_timestamp: ts,
                chunks: vec![NetworkInputChunk {
                    chunk_id: 200,
                    bit_001: Some(vec![
                        InputU8Sample::from_unit_f32(UA_MOVE_FORWARD as i32, 1.0),
                        InputU8Sample::from_unit_f32(UA_TURBO as i32, 1.0),
                    ]),
                    ..Default::default()
                }],
            },
            latest_move: encode_retail_dayz_player_latest_move(player_oid, 1, ts, cur),
        })
        .encode_framed()
        .unwrap();
        coord.handle_game_message(&mut input, sess0, src0, &pkt, &journal);
    }

    assert!(
        !journal.borrow().iter().any(|e| e.stage == "anticheat_movement_clamped"),
        "retail 25B DayZPlayerMove tracking must not clamp"
    );
    let sim_after = coord.enforce_mission.player_sim(&uid0).unwrap();
    assert!(
        (sim_after.position.x - target_pos[0]).abs() < 0.05,
        "sim.position must track retail 25B DayZPlayerMove: got {:?}, expected ~{target_pos:?}",
        sim_after.position
    );
    let sess_after = coord.sessions.get(&sess0).unwrap();
    assert!(
        (sess_after.spawn_pos[0] - target_pos[0]).abs() < 0.05,
        "sess.spawn_pos must track retail 25B DayZPlayerMove: got {:?}",
        sess_after.spawn_pos
    );

    coord.creature_ai.alert_noise([sim_after.position.x, sim_after.position.y, sim_after.position.z], 10.0, Some(peers[0].dpnid.max(1) as u64));
    coord.last_ai_tick_ms = 0;
    coord.tick_world(&mut input, 100, &journal);
    let agent = coord.creature_ai.agent(zmb_id).unwrap();
    assert_eq!(agent.brain, dayz_world::AiBrainState::Chase);
    assert!(agent.target_player_id.is_some());
}

#[test]
fn spawn_protected_session_still_receives_20hz_creature_updates() {
    use dayz_config::{
        admin_lists::{AccessControlLists, BeServerConfig},
        beta_config::DedicatedServerConfig,
        cli_compat::DedicatedCliArgs,
        messages_xml::MessagesConfig,
    };
    use dayz_enforce::{
        storage_file::AsyncFilePlayersDb, world_storage::AsyncWorldObjectStore,
    };
    use dayz_world::{
        AiBrainState, CreatureKind,
        replication_wire::{ReplicationMessage, decode_message_packet},
    };

    let root = diagnostic_report_case();
    let persistence_dir = root.join("storage_1");
    let mpmissions = root.join("mpmissions");
    std::fs::create_dir_all(&persistence_dir).unwrap();
    std::fs::create_dir_all(mpmissions.join("dayzOffline.chernarusplus")).unwrap();

    let cfg = DedicatedServerConfig::from_raw_texts(
        "hostname=\"SpawnProtected 20Hz\"; maxPlayers=8; verifySignatures=0; class Missions { class DayZ { template=\"dayzOffline.chernarusplus\"; }; };",
        DedicatedCliArgs {
            persistence_dir: Some(persistence_dir.clone()),
            ..Default::default()
        },
        &mpmissions,
        "<types/>",
        FALLBACK_CHERNARUS_SPAWN_XML,
    )
    .unwrap()
    .with_ops_configs(
        MessagesConfig::default(),
        None,
        BeServerConfig::default(),
        None,
        AccessControlLists::default(),
        None,
        None,
    )
    .unwrap();

    let players_db = AsyncFilePlayersDb::open(&persistence_dir).unwrap();
    let world_store = AsyncWorldObjectStore::open(&persistence_dir).unwrap();
    let mut coord = super::stage4::Stage4Coordinator::from_dedicated_config_live(
        &cfg,
        Some(&root),
        players_db,
        world_store,
        false,
    );

    let journal = Rc::new(RefCell::new(Vec::new()));
    let (server_addr, mut input, _sp, tx_log, mut peers) =
        spawn_paired_multi_peers(1, 39150, &mut coord, &journal);
    let sess0 = peers[0].session;
    let uid0 = peers[0].uid.clone();

    let now_ms = coord.elapsed_ms();
    let p0 = coord.enforce_mission.player_sim(&uid0).unwrap().position;
    let zmb_pos = [p0.x + 15.0, p0.y, p0.z];
    let zmb_id = coord
        .creature_ai
        .spawn_agent(CreatureKind::Infected, "ZmbM_PatrolNormal_Autumn", zmb_pos, 15.0, None)
        .unwrap();
    let zmb_net = coord
        .world_runtime
        .spawn_world_object(
            dayz_world::entity::NetworkObjectSpec {
                kind: dayz_world::entity::EntityKind::DayZCreature,
                shape: "ZmbM_PatrolNormal_Autumn".to_owned(),
                position: zmb_pos,
                orientation: super::stage5::yaw_to_mat3(0.0),
                scale: 1.0,
                parent_net_id: None,
                local: false,
                initial_flags: 0,
            },
            now_ms,
        )
        .unwrap();
    let zmb_oid = coord.world_runtime.registry().get(zmb_net).unwrap().object_id;
    coord.creature_ai.bind_net_id(zmb_id, zmb_net);
    coord.creature_by_net_id.insert(zmb_net, zmb_id);
    coord.creature_by_object_id.insert(zmb_oid, zmb_id);
    coord.creature_bindings.insert(zmb_id, (zmb_net, zmb_oid));

    // Propagate creation to peer bubble and advance AI while keeping peer 0 spawn-protected.
    coord.force_replication_refresh = true;
    for _ in 0..30 {
        let t = coord.elapsed_ms();
        if let Some(s) = coord.sessions.get_mut(&sess0) {
            s.spawn_protected_until_ms = t + 5_000;
        }
        coord.started_at -= std::time::Duration::from_millis(200);
        coord.last_ai_tick_ms = 0;
        coord.tick_world(&mut input, 50, &journal);
        if coord.creature_ai.agent(zmb_id).is_some_and(|a| a.brain == AiBrainState::Wander) {
            break;
        }
    }
    assert_eq!(
        coord.creature_ai.agent(zmb_id).unwrap().brain,
        AiBrainState::Wander,
        "infected should enter Wander while solo player is spawn-protected"
    );

    let mut dec = vec![0u8; 4096];
    let mut updates_received = 0usize;
    for _ in 0..4 {
        let t = coord.elapsed_ms();
        if let Some(s) = coord.sessions.get_mut(&sess0) {
            s.spawn_protected_until_ms = t + 5_000;
        }
        coord.started_at -= std::time::Duration::from_millis(50);
        let cur_t = coord.elapsed_ms();
        let tx_start = tx_log.borrow().len();
        coord.step_creature_ai(&mut input, cur_t, 0.05, &journal);
        for (dest, wire) in &tx_log.borrow()[tx_start..] {
            if *dest != peers[0].source {
                continue;
            }
            let mut used = dec.len() as u64;
            if peers[0]
                .client
                .receive_local(server_addr, wire, &mut dec, &mut used)
                .is_ok()
                && let Ok(msgs) = decode_message_packet(&dec[24..used as usize])
                && msgs.iter().any(|m| {
                    matches!(
                        m,
                        ReplicationMessage::UpdateDayZCreatureAIIncremental(inc)
                            if inc.object_id == zmb_oid
                    )
                })
            {
                updates_received += 1;
            }
        }
    }
    assert!(
        updates_received >= 3,
        "spawn-protected session must receive 20 Hz updates for nearby wandering creatures, got {updates_received}"
    );
}

#[test]
fn downhill_terrain_walk_never_triggers_fall_damage() {
    use dayz_config::{
        admin_lists::{AccessControlLists, BeServerConfig},
        beta_config::DedicatedServerConfig,
        cli_compat::DedicatedCliArgs,
        messages_xml::MessagesConfig,
    };
    use dayz_enforce::{
        storage_file::AsyncFilePlayersDb, world_storage::AsyncWorldObjectStore,
    };

    let root = diagnostic_report_case();
    let persistence_dir = root.join("storage_1");
    let mpmissions = root.join("mpmissions");
    std::fs::create_dir_all(&persistence_dir).unwrap();
    std::fs::create_dir_all(mpmissions.join("dayzOffline.chernarusplus")).unwrap();

    let cfg = DedicatedServerConfig::from_raw_texts(
        "hostname=\"Downhill Fall Test\"; maxPlayers=8; verifySignatures=0; class Missions { class DayZ { template=\"dayzOffline.chernarusplus\"; }; };",
        DedicatedCliArgs {
            persistence_dir: Some(persistence_dir.clone()),
            ..Default::default()
        },
        &mpmissions,
        "<types/>",
        FALLBACK_CHERNARUS_SPAWN_XML,
    )
    .unwrap()
    .with_ops_configs(
        MessagesConfig::default(),
        None,
        BeServerConfig::default(),
        None,
        AccessControlLists::default(),
        None,
        None,
    )
    .unwrap();

    let players_db = AsyncFilePlayersDb::open(&persistence_dir).unwrap();
    let world_store = AsyncWorldObjectStore::open(&persistence_dir).unwrap();
    let mut coord = super::stage4::Stage4Coordinator::from_dedicated_config_live(
        &cfg,
        Some(&root),
        players_db,
        world_store,
        false,
    );
    // Smooth downward slope on a 10m terrain grid (50.0 -> 30.0 along +Z)
    let mut heights = vec![50.0f32; 25];
    for row in 0..5 {
        for col in 0..5 {
            heights[row * 5 + col] = 50.0 - (row as f32) * 5.0;
        }
    }
    coord.terrain = Some(dayz_world::terrain::TerrainHeightfield::from_heights(5, 5, 10.0, heights).unwrap());

    let journal = Rc::new(RefCell::new(Vec::new()));
    let (_server_addr, mut input, _sp, _tx_log, peers) =
        spawn_paired_multi_peers(1, 39180, &mut coord, &journal);
    let sess0 = peers[0].session;
    let uid0 = peers[0].uid.clone();
    {
        let s = coord.sessions.get_mut(&sess0).unwrap();
        s.client_sim_ready = true;
        s.climbing_ladder = false;
        s.seated_vehicle_oid = None;
        s.fall_peak_y = None;
        s.fall_descending_ticks = 0;
    }
    let hp_before = coord.enforce_mission.player_sim(&uid0).unwrap().vitals.health;
    let mut prev = [15.0f32, 48.0, 4.0];
    for step in 1..=35u64 {
        let z = 4.0 + (step as f32) * 0.4;
        let y = coord.terrain.as_ref().unwrap().height_at(15.0, z).unwrap();
        let cur = [15.0, y, z];
        coord.apply_player_fall_check(&mut input, sess0, prev, cur, 10_000 + step * 50, &journal);
        prev = cur;
    }
    coord.apply_player_fall_check(&mut input, sess0, prev, prev, 12_000, &journal);
    let sim_after = coord.enforce_mission.player_sim(&uid0).unwrap();
    assert_eq!(sim_after.vitals.health, hp_before, "walking downhill on terrain must not deal fall damage");
    assert_eq!(sim_after.medical.broken_legs_state, 0);
}

#[test]
fn melee_target_zero_hit_pos_hits_infected_staggers_and_emits_zombie_sync() {
    use dayz_config::{
        admin_lists::{AccessControlLists, BeServerConfig},
        beta_config::DedicatedServerConfig,
        cli_compat::DedicatedCliArgs,
        messages_xml::MessagesConfig,
    };
    use dayz_enforce::{
        storage_file::AsyncFilePlayersDb, world_storage::AsyncWorldObjectStore,
    };
    use dayz_world::{
        CreatureKind, ZOMBIE_MIND_STATE_CHASE, decode_zombie_script_sync,
        entity::{EntityKind, NetworkObjectSpec},
        replication_wire::{ReplicationMessage, decode_message_packet},
    };

    let root = diagnostic_report_case();
    let persistence_dir = root.join("storage_1");
    let mpmissions = root.join("mpmissions");
    std::fs::create_dir_all(&persistence_dir).unwrap();
    std::fs::create_dir_all(mpmissions.join("dayzOffline.chernarusplus")).unwrap();

    let cfg = DedicatedServerConfig::from_raw_texts(
        "hostname=\"Melee Zombie Test\"; maxPlayers=8; verifySignatures=0; class Missions { class DayZ { template=\"dayzOffline.chernarusplus\"; }; };",
        DedicatedCliArgs {
            persistence_dir: Some(persistence_dir.clone()),
            ..Default::default()
        },
        &mpmissions,
        "<types/>",
        FALLBACK_CHERNARUS_SPAWN_XML,
    )
    .unwrap()
    .with_ops_configs(
        MessagesConfig::default(),
        None,
        BeServerConfig::default(),
        None,
        AccessControlLists::default(),
        None,
        None,
    )
    .unwrap();

    let players_db = AsyncFilePlayersDb::open(&persistence_dir).unwrap();
    let world_store = AsyncWorldObjectStore::open(&persistence_dir).unwrap();
    let mut coord = super::stage4::Stage4Coordinator::from_dedicated_config_live(
        &cfg,
        Some(&root),
        players_db,
        world_store,
        false,
    );

    let journal = Rc::new(RefCell::new(Vec::new()));
    let (server_addr, mut input, _sp, tx_log, mut peers) =
        spawn_paired_multi_peers(1, 39200, &mut coord, &journal);
    let sess0 = peers[0].session;
    let p_pos = coord.sessions.get(&sess0).unwrap().spawn_pos;
    let zmb_pos = [p_pos[0], p_pos[1], p_pos[2] + 1.8];
    let now_ms = coord.elapsed_ms();
    let zmb_id = coord
        .creature_ai
        .spawn_agent(CreatureKind::Infected, "ZmbM_PatrolNormal_Autumn", zmb_pos, 15.0, None)
        .unwrap();
    let zmb_net = coord
        .world_runtime
        .spawn_world_object(
            NetworkObjectSpec {
                kind: EntityKind::DayZCreature,
                shape: "ZmbM_PatrolNormal_Autumn".to_owned(),
                position: zmb_pos,
                orientation: super::stage5::yaw_to_mat3(0.0),
                scale: 1.0,
                parent_net_id: None,
                local: false,
                initial_flags: 0,
            },
            now_ms,
        )
        .unwrap();
    let zmb_oid = coord.world_runtime.registry().get(zmb_net).unwrap().object_id;
    coord.creature_ai.bind_net_id(zmb_id, zmb_net);
    coord.creature_by_object_id.insert(zmb_oid, zmb_id);
    coord.creature_by_net_id.insert(zmb_net, zmb_id);
    coord.creature_bindings.insert(zmb_id, (zmb_net, zmb_oid));

    coord.force_replication_refresh = true;
    coord.tick_world(&mut input, 50, &journal);

    coord.sessions.get_mut(&sess0).unwrap().spawn_yaw = std::f32::consts::PI;
    let before = coord.creature_ai.agent(zmb_id).unwrap().health;
    for invalid_target in [zmb_oid, u64::MAX] {
        coord.handle_melee_target_udt(
            &mut input,
            sess0,
            invalid_target,
            Some(zmb_pos),
            0,
            0,
            peers[0].source,
            &journal,
        );
    }
    assert_eq!(coord.creature_ai.agent(zmb_id).unwrap().health, before);
    coord.sessions.get_mut(&sess0).unwrap().spawn_yaw = 0.0;
    let tx_start = tx_log.borrow().len();
    coord.handle_melee_target_udt(
        &mut input,
        sess0,
        zmb_oid,
        Some([0.0, 0.0, 0.0]),
        12,
        0,
        peers[0].source,
        &journal,
    );
    let zmb_after = coord.creature_ai.agent(zmb_id).unwrap();
    assert!(zmb_after.health < 100.0, "zeroed hit_pos fallback must damage infected");
    assert!(zmb_after.stagger_timer_secs > 0.3, "infected hit must trigger stagger timer");

    // Next AI tick should replicate ZombieBase m_MindState scriptSynchronization (CHASE/FIGHT)
    coord.started_at -= std::time::Duration::from_millis(60);
    let cur_t = coord.elapsed_ms();
    coord.step_creature_ai(&mut input, cur_t, 0.05, &journal);
    let mut dec = vec![0u8; 4096];
    let mut saw_script_sync = false;
    for (dest, wire) in &tx_log.borrow()[tx_start..] {
        if *dest != peers[0].source {
            continue;
        }
        let mut used = dec.len() as u64;
        if peers[0]
            .client
            .receive_local(server_addr, wire, &mut dec, &mut used)
            .is_ok()
            && let Ok(msgs) = decode_message_packet(&dec[24..used as usize])
        {
            for m in msgs {
                if let ReplicationMessage::UpdateDayZCreatureAIIncremental(inc) = m
                    && inc.object_id == zmb_oid
                    && let Some(ref sync) = inc.script_synchronization
                    && let Ok((_, Some(mind), _)) = decode_zombie_script_sync(sync)
                    && mind >= ZOMBIE_MIND_STATE_CHASE
                {
                    saw_script_sync = true;
                }
            }
        }
    }
    assert!(saw_script_sync, "client must receive ZombieBase m_MindState scriptSynchronization");
}

#[test]
fn vitals_sync_emits_positive_shock_delta_only() {
    use dayz_enforce::player_sim::PlayerVitals;
    use dayz_world::{
        QStreamReader,
        replication_wire::{ERPC_SHOCK, ReplicationMessage, decode_message_packet},
    };

    let mut vitals = PlayerVitals {
        health: 100.0,
        blood: 5000.0,
        shock: 20.0,
        ..Default::default()
    };
    let mut last_health = 100.0;
    let mut last_blood = 5000.0;
    let mut last_shock = 0.0;
    let mut last_temp_c = vitals.temperature_c;
    let mut out = Vec::new();
    super::stage5::build_vitals_sync_packets(
        77,
        2,
        &vitals,
        &mut last_health,
        &mut last_blood,
        &mut last_shock,
        &mut last_temp_c,
        &mut out,
    );
    let shock_vals: Vec<f32> = out
        .iter()
        .flat_map(|p| decode_message_packet(p).unwrap())
        .filter_map(|m| match m {
            ReplicationMessage::ScriptRPC(rpc) if rpc.rpc_type == ERPC_SHOCK => {
                QStreamReader::new(&rpc.rpc_params).read_f32().ok()
            }
            _ => None,
        })
        .collect();
    assert_eq!(shock_vals, vec![20.0]);

    // Decaying shock must not re-send ERPC_SHOCK damage.
    vitals.shock = 10.0;
    super::stage5::build_vitals_sync_packets(
        77,
        2,
        &vitals,
        &mut last_health,
        &mut last_blood,
        &mut last_shock,
        &mut last_temp_c,
        &mut out,
    );
    let decay_rpcs: usize = out
        .iter()
        .flat_map(|p| decode_message_packet(p).unwrap())
        .filter(|m| matches!(m, ReplicationMessage::ScriptRPC(rpc) if rpc.rpc_type == ERPC_SHOCK))
        .count();
    assert_eq!(decay_rpcs, 0);
}

#[test]
fn stage4_fixed_20hz_ai_cadence_and_inline_lod_override_parity() {
    use dayz_config::{
        admin_lists::{AccessControlLists, BeServerConfig},
        beta_config::DedicatedServerConfig,
        cli_compat::DedicatedCliArgs,
        messages_xml::MessagesConfig,
    };
    use dayz_enforce::{
        storage_file::AsyncFilePlayersDb,
        world_storage::AsyncWorldObjectStore,
    };
    use dayz_world::{
        CreatureKind, EntityKind, NetworkObjectSpec,
        replication_wire::{ReplicationMessage, decode_message_packet},
        wire_codec::{
            decode_infected_update_state_with_transform, decode_zombie_script_sync_with_speed,
        },
    };

    let root = diagnostic_report_case();
    let persistence_dir = root.join("storage_1");
    let mpmissions = root.join("mpmissions");
    std::fs::create_dir_all(&persistence_dir).unwrap();
    std::fs::create_dir_all(mpmissions.join("dayzOffline.chernarusplus")).unwrap();

    let cfg = DedicatedServerConfig::from_raw_texts(
        "hostname=\"20Hz LOD Test\"; maxPlayers=8; verifySignatures=0; class Missions { class DayZ { template=\"dayzOffline.chernarusplus\"; }; };",
        DedicatedCliArgs {
            persistence_dir: Some(persistence_dir.clone()),
            ..Default::default()
        },
        &mpmissions,
        "<types/>",
        FALLBACK_CHERNARUS_SPAWN_XML,
    )
    .unwrap()
    .with_ops_configs(
        MessagesConfig::default(),
        None,
        BeServerConfig::default(),
        None,
        AccessControlLists::default(),
        None,
        None,
    )
    .unwrap();
    let players_db = AsyncFilePlayersDb::open(&persistence_dir).unwrap();
    let world_store = AsyncWorldObjectStore::open(&persistence_dir).unwrap();
    let mut coord = super::stage4::Stage4Coordinator::from_dedicated_config_live(
        &cfg,
        Some(&root),
        players_db,
        world_store,
        false,
    );

    let journal = Rc::new(RefCell::new(Vec::new()));
    let (server_addr, mut input, _sp, tx_log, mut peers) =
        spawn_paired_multi_peers(1, 39240, &mut coord, &journal);
    let sess0 = peers[0].session;
    // Clear spawn protection so the infected immediately chases the player.
    if let Some(s) = coord.sessions.get_mut(&sess0) {
        s.spawn_protected_until_ms = 0;
    }
    let p_pos = coord.sessions.get(&sess0).unwrap().spawn_pos;
    // Place infected 12m away -> lod 0 (50ms / 20Hz).
    let zmb_pos = [p_pos[0] + 12.0, p_pos[1], p_pos[2]];
    let now_ms = coord.elapsed_ms();
    let zmb_id = coord
        .creature_ai
        .spawn_agent(CreatureKind::Infected, "ZmbM_PatrolNormal_Autumn", zmb_pos, 15.0, None)
        .unwrap();
    let zmb_net = coord
        .world_runtime
        .spawn_world_object(
            NetworkObjectSpec {
                kind: EntityKind::DayZCreature,
                shape: "ZmbM_PatrolNormal_Autumn".to_owned(),
                position: zmb_pos,
                orientation: super::stage5::yaw_to_mat3(0.0),
                scale: 1.0,
                parent_net_id: None,
                local: false,
                initial_flags: 0,
            },
            now_ms,
        )
        .unwrap();
    let zmb_oid = coord.world_runtime.registry().get(zmb_net).unwrap().object_id;
    coord.creature_ai.bind_net_id(zmb_id, zmb_net);
    coord.creature_by_object_id.insert(zmb_oid, zmb_id);
    coord.creature_by_net_id.insert(zmb_net, zmb_id);
    coord.creature_bindings.insert(zmb_id, (zmb_net, zmb_oid));

    // Establish aggro independently of random spawn facing for this cadence test.
    coord.creature_ai.alert_noise(p_pos, 15.0, Some(peers[0].dpnid as u64));
    coord.force_replication_refresh = true;
    coord.tick_world(&mut input, 16, &journal);

    // Simulate 1.0 second of 16ms OS ticks (62 ticks = 992ms): fixed-step 50ms accumulator MUST
    // fire 19-20 AI ticks (NOT drift down to 15-16 Hz = 64ms/tick!).
    let ai_before = coord.ai_ticks;
    let tx_start = tx_log.borrow().len();
    for _ in 0..62 {
        coord.started_at -= std::time::Duration::from_millis(16);
        coord.tick_world(&mut input, 16, &journal);
    }
    let ai_ran = coord.ai_ticks - ai_before;
    assert!(
        ai_ran >= 19,
        "fixed-step 20 Hz accumulator under 16ms ticks must run >=19 AI ticks/sec, ran {ai_ran}"
    );

    // Verify client received continuous lod=0 updates + m_MovementSpeed in scriptSynchronization.
    let mut dec = vec![0u8; 4096];
    let mut update_count = 0usize;
    let mut saw_script_speed = false;
    for (dest, wire) in &tx_log.borrow()[tx_start..] {
        if *dest != peers[0].source {
            continue;
        }
        let mut used = dec.len() as u64;
        if peers[0]
            .client
            .receive_local(server_addr, wire, &mut dec, &mut used)
            .is_ok()
            && let Ok(msgs) = decode_message_packet(&dec[24..used as usize])
        {
            for m in msgs {
                if let ReplicationMessage::UpdateDayZCreatureAIIncremental(inc) = m
                    && inc.object_id == zmb_oid
                {
                    if let Some(ref us) = inc.update_state
                        && let Ok((st, Some(_), Some(_))) =
                            decode_infected_update_state_with_transform(us)
                    {
                        assert_eq!(st.lod_override, None, "nearby lod=0 should omit redundant override");
                        update_count += 1;
                    }
                    if let Some(ref sync) = inc.script_synchronization
                        && let Ok((_, _, _, Some(spd))) =
                            decode_zombie_script_sync_with_speed(sync)
                        && spd >= 1.0
                    {
                        saw_script_speed = true;
                    }
                }
            }
        }
    }
    assert!(
        update_count >= 18,
        "nearby chasing zombie must deliver continuous ~20 Hz stream, got {update_count}"
    );
    assert!(saw_script_speed, "expected m_MovementSpeed synced via ZombieBase::scriptSynchronization");

    // Move player 130m away -> next AI step at >=100ms MUST emit inline `lod_override = Some(1)`!
    let far_pos = [zmb_pos[0] + 130.0, zmb_pos[1], zmb_pos[2]];
    let uid = coord.sessions.get(&sess0).unwrap().uid.clone();
    if let Some(sim) = coord.enforce_mission.player_sim_mut(&uid) {
        sim.position.x = far_pos[0];
        sim.position.y = far_pos[1];
        sim.position.z = far_pos[2];
    }
    let tx_lod = tx_log.borrow().len();
    coord.started_at -= std::time::Duration::from_millis(120);
    let cur_t = coord.elapsed_ms();
    coord.step_creature_ai(&mut input, cur_t, 0.05, &journal);
    let mut saw_lod1 = false;
    for (dest, wire) in &tx_log.borrow()[tx_lod..] {
        if *dest != peers[0].source {
            continue;
        }
        let mut used = dec.len() as u64;
        if peers[0]
            .client
            .receive_local(server_addr, wire, &mut dec, &mut used)
            .is_ok()
            && let Ok(msgs) = decode_message_packet(&dec[24..used as usize])
        {
            for m in msgs {
                if let ReplicationMessage::UpdateDayZCreatureAIIncremental(inc) = m
                    && inc.object_id == zmb_oid
                    && let Some(ref us) = inc.update_state
                    && let Ok((st, _, _)) = decode_infected_update_state_with_transform(us)
                    && st.lod_override == Some(1)
                {
                    saw_lod1 = true;
                }
            }
        }
    }
    assert!(saw_lod1, "expected inline lod_override=Some(1) when distance crosses 100..160m");
}

#[test]
fn stage4_per_session_lod_override_on_second_peer_and_catchup_ticks() {
    use dayz_config::{
        admin_lists::{AccessControlLists, BeServerConfig},
        beta_config::DedicatedServerConfig,
        cli_compat::DedicatedCliArgs,
        messages_xml::MessagesConfig,
    };
    use dayz_enforce::{
        storage_file::AsyncFilePlayersDb,
        world_storage::AsyncWorldObjectStore,
    };
    use dayz_world::{
        CreatureKind, EntityKind, NetworkObjectSpec,
        replication_wire::{ReplicationMessage, decode_message_packet},
        wire_codec::decode_infected_update_state_with_transform,
    };

    let root = diagnostic_report_case();
    let persistence_dir = root.join("storage_1");
    let mpmissions = root.join("mpmissions");
    std::fs::create_dir_all(&persistence_dir).unwrap();
    std::fs::create_dir_all(mpmissions.join("dayzOffline.chernarusplus")).unwrap();

    let cfg = DedicatedServerConfig::from_raw_texts(
        "hostname=\"Per-Session LOD Test\"; maxPlayers=8; verifySignatures=0; class Missions { class DayZ { template=\"dayzOffline.chernarusplus\"; }; };",
        DedicatedCliArgs {
            persistence_dir: Some(persistence_dir.clone()),
            ..Default::default()
        },
        &mpmissions,
        "<types/>",
        FALLBACK_CHERNARUS_SPAWN_XML,
    )
    .unwrap()
    .with_ops_configs(
        MessagesConfig::default(),
        None,
        BeServerConfig::default(),
        None,
        AccessControlLists::default(),
        None,
        None,
    )
    .unwrap();
    let players_db = AsyncFilePlayersDb::open(&persistence_dir).unwrap();
    let world_store = AsyncWorldObjectStore::open(&persistence_dir).unwrap();
    let mut coord = super::stage4::Stage4Coordinator::from_dedicated_config_live(
        &cfg,
        Some(&root),
        players_db,
        world_store,
        false,
    );

    let journal = Rc::new(RefCell::new(Vec::new()));
    let (server_addr, mut input, _sp, tx_log, mut peers) =
        spawn_paired_multi_peers(2, 39250, &mut coord, &journal);
    let sess0 = peers[0].session;
    let sess1 = peers[1].session;
    for s_id in [sess0, sess1] {
        if let Some(s) = coord.sessions.get_mut(&s_id) {
            s.spawn_protected_until_ms = 0;
        }
    }
    let p0 = coord.sessions.get(&sess0).unwrap().spawn_pos;
    // Place zombie at +130m from peer 0 (lod 1), and put peer 1 far outside bubble first (+900m).
    let zmb_pos = [p0[0] + 130.0, p0[1], p0[2]];
    let uid1 = coord.sessions.get(&sess1).unwrap().uid.clone();
    if let Some(sim1) = coord.enforce_mission.player_sim_mut(&uid1) {
        sim1.position.x = p0[0] + 900.0;
        sim1.position.y = p0[1];
        sim1.position.z = p0[2];
    }
    if let Some(s1) = coord.sessions.get_mut(&sess1) {
        s1.spawn_pos = [p0[0] + 900.0, p0[1], p0[2]];
    }
    let p1_net_id = coord.sessions.get(&sess1).unwrap().world_net_id.unwrap();
    let _ = coord
        .world_runtime
        .update_entity_transform(p1_net_id, [p0[0] + 900.0, p0[1], p0[2]], None, 1);

    let now_ms = coord.elapsed_ms();
    let zmb_id = coord
        .creature_ai
        .spawn_agent(CreatureKind::Infected, "ZmbM_PatrolNormal_Autumn", zmb_pos, 15.0, None)
        .unwrap();
    let zmb_net = coord
        .world_runtime
        .spawn_world_object(
            NetworkObjectSpec {
                kind: EntityKind::DayZCreature,
                shape: "ZmbM_PatrolNormal_Autumn".to_owned(),
                position: zmb_pos,
                orientation: super::stage5::yaw_to_mat3(0.0),
                scale: 1.0,
                parent_net_id: None,
                local: false,
                initial_flags: 0,
            },
            now_ms,
        )
        .unwrap();
    let zmb_oid = coord.world_runtime.registry().get(zmb_net).unwrap().object_id;
    coord.creature_ai.bind_net_id(zmb_id, zmb_net);
    coord.creature_by_object_id.insert(zmb_oid, zmb_id);
    coord.creature_by_net_id.insert(zmb_net, zmb_id);
    coord.creature_bindings.insert(zmb_id, (zmb_net, zmb_oid));

    // Tick 1 replicates CreateDayZCreature into Peer 0's bubble; Tick 2 sends Peer 0's first AI update -> creature_last_lod = 1.
    coord.force_replication_refresh = true;
    coord.tick_world(&mut input, 10, &journal);
    coord.started_at -= std::time::Duration::from_millis(60);
    coord.tick_world(&mut input, 10, &journal);
    assert_eq!(coord.creature_last_lod.get(&zmb_id).copied(), Some(1));

    // Now move Peer 1 into AoI at 130m from the zombie -> Peer 1 gets CreateDayZCreature(lod=0)
    // and MUST receive an inline `lod_override = Some(1)` + `variations_stance` on its first update!
    let p1_in_aoi = [zmb_pos[0] + 130.0, zmb_pos[1], zmb_pos[2]];
    if let Some(sim1) = coord.enforce_mission.player_sim_mut(&uid1) {
        sim1.position.x = p1_in_aoi[0];
        sim1.position.y = p1_in_aoi[1];
        sim1.position.z = p1_in_aoi[2];
    }
    if let Some(s1) = coord.sessions.get_mut(&sess1) {
        s1.spawn_pos = p1_in_aoi;
    }
    let tx_p1 = tx_log.borrow().len();
    let _ = coord
        .world_runtime
        .update_entity_transform(p1_net_id, p1_in_aoi, None, coord.elapsed_ms());
    coord.force_replication_refresh = true;
    coord.started_at -= std::time::Duration::from_millis(60);
    coord.tick_world(&mut input, 10, &journal);
    coord.started_at -= std::time::Duration::from_millis(60);
    coord.tick_world(&mut input, 10, &journal);

    let mut dec = vec![0u8; 4096];
    let mut p1_saw_lod1 = false;
    let mut p1_saw_stance = false;
    for (dest, wire) in &tx_log.borrow()[tx_p1..] {
        if *dest != peers[1].source {
            continue;
        }
        let mut used = dec.len() as u64;
        if peers[1]
            .client
            .receive_local(server_addr, wire, &mut dec, &mut used)
            .is_ok()
            && let Ok(msgs) = decode_message_packet(&dec[24..used as usize])
        {
            for m in msgs {
                if let ReplicationMessage::UpdateDayZCreatureAIIncremental(inc) = m
                    && inc.object_id == zmb_oid
                    && let Some(ref us) = inc.update_state
                    && let Ok((st, _, _)) = decode_infected_update_state_with_transform(us)
                {
                    if st.lod_override == Some(1) {
                        p1_saw_lod1 = true;
                    }
                    if st.variations_stance.is_some() {
                        p1_saw_stance = true;
                    }
                }
            }
        }
    }
    assert!(
        p1_saw_lod1,
        "newly entering peer must receive per-session lod_override=Some(1) even when creature_last_lod is already 1"
    );
    assert!(
        p1_saw_stance,
        "newly entering peer must receive initial variations_stance on its first sync"
    );

    // Move Peer 0 right next to zombie (10m -> lod 0) and simulate a 120ms stall followed by
    // two 10ms catchup ticks: BOTH catchup AI ticks must emit chunks without dropping the 2nd!
    let uid0 = coord.sessions.get(&sess0).unwrap().uid.clone();
    let near_p0 = [zmb_pos[0] - 10.0, zmb_pos[1], zmb_pos[2]];
    if let Some(sim0) = coord.enforce_mission.player_sim_mut(&uid0) {
        sim0.position.x = near_p0[0];
        sim0.position.y = near_p0[1];
        sim0.position.z = near_p0[2];
    }
    if let Some(s0) = coord.sessions.get_mut(&sess0) {
        s0.spawn_pos = near_p0;
    }
    coord.started_at -= std::time::Duration::from_millis(60);
    coord.tick_world(&mut input, 10, &journal);
    // Drain peer 0 decrypt state before measuring catchup ticks.
    for (dest, wire) in &tx_log.borrow()[..] {
        if *dest == peers[0].source {
            let mut used = dec.len() as u64;
            let _ = peers[0].client.receive_local(server_addr, wire, &mut dec, &mut used);
        }
    }
    let tx_catchup = tx_log.borrow().len();
    // Start the stall at the last scheduled AI tick. Real time spent setting up
    // peers and decrypting can otherwise push the gap past the 200 ms reset.
    let last = coord.last_ai_tick_ms;
    coord.tick_world_at(&mut input, 10, &journal, last + 120);
    coord.tick_world_at(&mut input, 10, &journal, last + 130);
    assert_eq!(coord.last_ai_tick_ms, last + 100);
    let mut catchup_chunks = 0usize;
    for (dest, wire) in &tx_log.borrow()[tx_catchup..] {
        if *dest != peers[0].source {
            continue;
        }
        let mut used = dec.len() as u64;
        if peers[0]
            .client
            .receive_local(server_addr, wire, &mut dec, &mut used)
            .is_ok()
            && let Ok(msgs) = decode_message_packet(&dec[24..used as usize])
        {
            for m in msgs {
                if let ReplicationMessage::UpdateDayZCreatureAIIncremental(inc) = m
                    && inc.object_id == zmb_oid
                    && inc.update_state.is_some()
                {
                    catchup_chunks += 1;
                }
            }
        }
    }
    assert_eq!(
        catchup_chunks, 2,
        "both 50ms catchup ticks spaced 10ms apart must emit lod=0 chunks without wall-clock drop"
    );
}

#[test]
fn stage4_infected_hit_and_death_commands_match_retail_combat_agf_and_dr02_restores_open_doors() {
    use dayz_config::{
        admin_lists::{AccessControlLists, BeServerConfig},
        beta_config::DedicatedServerConfig,
        cli_compat::DedicatedCliArgs,
        messages_xml::MessagesConfig,
    };
    use dayz_enforce::{
        storage_file::AsyncFilePlayersDb,
        world_storage::AsyncWorldObjectStore,
    };
    use dayz_world::{
        CreatureKind, EntityKind, NetworkObjectSpec,
        replication_wire::{ReplicationMessage, decode_message_packet},
        wire_codec::{
            INFECTED_CMD_DEATH, INFECTED_CMD_HIT_HEAVY, INFECTED_CMD_HIT_LIGHT,
            ZOMBIE_MIND_STATE_DEAD, decode_infected_update_state_with_transform,
            decode_zombie_script_sync_with_speed,
        },
    };
    use std::collections::HashMap;

    // 1. Verify DR02 static door persistence round-trips open door positions for navmesh unlock.
    let bldg_oid = 0x8004_4000_6c00_44cd_u64;
    let door_pos = [13_002.2_f32, 7.30, 8214.37];
    let mut open_map = HashMap::new();
    open_map.insert((bldg_oid, 0usize), door_pos);
    let dr02 = super::stage5::encode_static_door_dr02_payload(bldg_oid, &[true, false, false], &open_map);
    let (dec_oid, dec_doors, dec_positions) =
        super::stage5::decode_static_door_payload(&dr02).expect("decode DR02");
    assert_eq!(dec_oid, bldg_oid);
    assert_eq!(dec_doors, vec![true, false, false]);
    assert_eq!(dec_positions, vec![(0, door_pos)]);

    // Legacy DR01 still decodes cleanly.
    let dr01 = super::stage5::encode_static_door_dr01_payload(bldg_oid, &[false, true]);
    let (d1_oid, d1_doors, d1_pos) =
        super::stage5::decode_static_door_payload(&dr01).expect("decode legacy DR01");
    assert_eq!(d1_oid, bldg_oid);
    assert_eq!(d1_doors, vec![false, true]);
    assert!(d1_pos.is_empty());

    // 2. Verify melee torso hit & lethal kill emit retail Combat.agf / Locomotion.agf params.
    let root = diagnostic_report_case();
    let persistence_dir = root.join("storage_1");
    let mpmissions = root.join("mpmissions");
    std::fs::create_dir_all(&persistence_dir).unwrap();
    std::fs::create_dir_all(mpmissions.join("dayzOffline.chernarusplus")).unwrap();

    let cfg = DedicatedServerConfig::from_raw_texts(
        "hostname=\"Combat AGF Test\"; maxPlayers=8; verifySignatures=0; class Missions { class DayZ { template=\"dayzOffline.chernarusplus\"; }; };",
        DedicatedCliArgs {
            persistence_dir: Some(persistence_dir.clone()),
            ..Default::default()
        },
        &mpmissions,
        "<types/>",
        FALLBACK_CHERNARUS_SPAWN_XML,
    )
    .unwrap()
    .with_ops_configs(
        MessagesConfig::default(),
        None,
        BeServerConfig::default(),
        None,
        AccessControlLists::default(),
        None,
        None,
    )
    .unwrap();
    let players_db = AsyncFilePlayersDb::open(&persistence_dir).unwrap();
    let world_store = AsyncWorldObjectStore::open(&persistence_dir).unwrap();
    let mut coord = super::stage4::Stage4Coordinator::from_dedicated_config_live(
        &cfg,
        Some(&root),
        players_db,
        world_store,
        false,
    );
    let journal = Rc::new(RefCell::new(Vec::new()));
    let (server_addr, mut input, _sp, tx_log, mut peers) =
        spawn_paired_multi_peers(1, 39260, &mut coord, &journal);
    let sess0 = peers[0].session;
    let p_pos = coord.sessions.get(&sess0).unwrap().spawn_pos;
    coord.sessions.get_mut(&sess0).unwrap().spawn_yaw = std::f32::consts::FRAC_PI_2;
    let zmb_pos = [p_pos[0] + 1.2, p_pos[1], p_pos[2]];
    let now_ms = coord.elapsed_ms();
    let zmb_id = coord
        .creature_ai
        .spawn_agent(CreatureKind::Infected, "ZmbM_HermitSkinny_Base", zmb_pos, 10.0, None)
        .unwrap();
    let zmb_net = coord
        .world_runtime
        .spawn_world_object(
            NetworkObjectSpec {
                kind: EntityKind::DayZCreature,
                shape: "ZmbM_HermitSkinny_Base".to_owned(),
                position: zmb_pos,
                orientation: super::stage5::yaw_to_mat3(0.0),
                scale: 1.0,
                parent_net_id: None,
                local: false,
                initial_flags: 0,
            },
            now_ms,
        )
        .unwrap();
    let zmb_oid = coord.world_runtime.registry().get(zmb_net).unwrap().object_id;
    coord.creature_ai.bind_net_id(zmb_id, zmb_net);
    coord.creature_by_object_id.insert(zmb_oid, zmb_id);
    coord.creature_by_net_id.insert(zmb_net, zmb_id);
    coord.creature_bindings.insert(zmb_id, (zmb_net, zmb_oid));
    coord.force_replication_refresh = true;
    coord.tick_world(&mut input, 10, &journal);

    let mut dec = vec![0u8; 4096];
    for (dest, wire) in &tx_log.borrow()[..] {
        if *dest == peers[0].source {
            let mut used = dec.len() as u64;
            let _ = peers[0].client.receive_local(server_addr, wire, &mut dec, &mut used);
        }
    }

    // Punch torso (hit_zone_idx=1, finisher_type=0=Light) repeatedly until dead!
    let tx_hit = tx_log.borrow().len();
    for _ in 0..14 {
        coord.handle_melee_target_udt(
            &mut input,
            sess0,
            zmb_oid,
            Some([zmb_pos[0], zmb_pos[1] + 1.1, zmb_pos[2]]),
            1,
            0,
            peers[0].source,
            &journal,
        );
        if coord.creature_ai.agent(zmb_id).is_some_and(|a| !a.alive) {
            break;
        }
    }
    assert!(
        coord.creature_ai.agent(zmb_id).is_some_and(|a| !a.alive),
        "expected melee punches to kill infected"
    );

    let mut saw_valid_hit = false;
    let mut saw_valid_death = false;
    let mut saw_dead_script_speed = false;
    for (dest, wire) in &tx_log.borrow()[tx_hit..] {
        if *dest != peers[0].source {
            continue;
        }
        let mut used = dec.len() as u64;
        if peers[0]
            .client
            .receive_local(server_addr, wire, &mut dec, &mut used)
            .is_ok()
            && let Ok(msgs) = decode_message_packet(&dec[24..used as usize])
        {
            for m in msgs {
                if let ReplicationMessage::UpdateDayZCreatureAIIncremental(inc) = m
                    && inc.object_id == zmb_oid
                {
                    if let Some(ref us) = inc.update_state
                        && let Ok((st, _, _)) = decode_infected_update_state_with_transform(us)
                    {
                        for cmd in &st.commands {
                            if cmd.command_id == INFECTED_CMD_HIT_LIGHT
                                || cmd.command_id == INFECTED_CMD_HIT_HEAVY
                            {
                                assert!(
                                    (0..=2).contains(&cmd.int_param),
                                    "Combat.agf CMD_HIT int_param must be 0..=2, got {}",
                                    cmd.int_param
                                );
                                assert!(
                                    (-180.0..=180.0).contains(&cmd.float_param),
                                    "Combat.agf CMD_HIT float_param must be degrees in -180..=180"
                                );
                                saw_valid_hit = true;
                            }
                            if cmd.command_id == INFECTED_CMD_DEATH {
                                assert_eq!(
                                    cmd.int_param, 0,
                                    "Light melee kill must use ANIM_DEATH_DEFAULT(0), not quadrant index {}",
                                    cmd.int_param
                                );
                                assert!(
                                    (-180.0..=180.0).contains(&cmd.float_param),
                                    "Locomotion.agf CMD_DEATH float_param must be direction degrees"
                                );
                                saw_valid_death = true;
                            }
                        }
                    }
                    if let Some(ref sync) = inc.script_synchronization
                        && let Ok((_, Some(mind), _, Some(spd))) =
                            decode_zombie_script_sync_with_speed(sync)
                        && mind == ZOMBIE_MIND_STATE_DEAD
                        && (spd - (-1.0)).abs() < 0.15
                    {
                        saw_dead_script_speed = true;
                    }
                }
            }
        }
    }
    assert!(saw_valid_hit, "expected valid Combat.agf CMD_HIT_LIGHT/HEAVY command");
    assert!(saw_valid_death, "expected valid Locomotion.agf CMD_DEATH command");
    assert!(
        saw_dead_script_speed,
        "expected ZombieBase.c:354 m_MovementSpeed=-1.0 + m_MindState=-1 on death"
    );
}

#[test]
fn stage4_unreliable_creature_movement_first_sync_priming_and_created_gate() {
    use dayz_config::{
        admin_lists::{AccessControlLists, BeServerConfig},
        beta_config::DedicatedServerConfig,
        cli_compat::DedicatedCliArgs,
        messages_xml::MessagesConfig,
    };
    use dayz_enforce::{
        storage_file::AsyncFilePlayersDb,
        world_storage::AsyncWorldObjectStore,
    };
    use dayz_world::{
        CreatureKind, EntityKind, NetworkObjectSpec,
        replication_wire::{ReplicationMessage, decode_message_packet},
        wire_codec::{INFECTED_CMD_ATTACK, decode_infected_update_state_with_transform},
    };

    let root = diagnostic_report_case();
    let persistence_dir = root.join("storage_1");
    let mpmissions = root.join("mpmissions");
    std::fs::create_dir_all(&persistence_dir).unwrap();
    std::fs::create_dir_all(mpmissions.join("dayzOffline.chernarusplus")).unwrap();

    let cfg = DedicatedServerConfig::from_raw_texts(
        "hostname=\"Unreliable Creature Stream Test\"; maxPlayers=8; verifySignatures=0; class Missions { class DayZ { template=\"dayzOffline.chernarusplus\"; }; };",
        DedicatedCliArgs {
            persistence_dir: Some(persistence_dir.clone()),
            ..Default::default()
        },
        &mpmissions,
        "<types/>",
        FALLBACK_CHERNARUS_SPAWN_XML,
    )
    .unwrap()
    .with_ops_configs(
        MessagesConfig::default(),
        None,
        BeServerConfig::default(),
        None,
        AccessControlLists::default(),
        None,
        None,
    )
    .unwrap();
    let players_db = AsyncFilePlayersDb::open(&persistence_dir).unwrap();
    let world_store = AsyncWorldObjectStore::open(&persistence_dir).unwrap();
    let mut coord = super::stage4::Stage4Coordinator::from_dedicated_config_live(
        &cfg,
        Some(&root),
        players_db,
        world_store,
        false,
    );

    let journal = Rc::new(RefCell::new(Vec::new()));
    let (server_addr, mut input, _sp, tx_log, mut peers) =
        spawn_paired_multi_peers(1, 39280, &mut coord, &journal);
    let sess0 = peers[0].session;
    let uid0 = coord.sessions.get(&sess0).unwrap().uid.clone();
    if let Some(s) = coord.sessions.get_mut(&sess0) {
        s.spawn_protected_until_ms = 0;
    }
    let p0 = coord.sessions.get(&sess0).unwrap().spawn_pos;

    // 1. Spawn a creature right in front of Peer 0, plus a bunch of ground items so deferred queue holds items.
    let now_ms = coord.elapsed_ms();
    let zmb_pos = [p0[0] + 6.0, p0[1], p0[2]];
    let zmb_id = coord
        .creature_ai
        .spawn_agent(CreatureKind::Infected, "ZmbM_PatrolNormal_Autumn", zmb_pos, 15.0, None)
        .unwrap();
    let zmb_net = coord
        .world_runtime
        .spawn_world_object(
            NetworkObjectSpec {
                kind: EntityKind::DayZCreature,
                shape: "ZmbM_PatrolNormal_Autumn".to_owned(),
                position: zmb_pos,
                orientation: super::stage5::yaw_to_mat3(0.0),
                scale: 1.0,
                parent_net_id: None,
                local: false,
                initial_flags: 0,
            },
            now_ms,
        )
        .unwrap();
    let zmb_oid = coord.world_runtime.registry().get(zmb_net).unwrap().object_id;
    coord.creature_ai.bind_net_id(zmb_id, zmb_net);
    coord.creature_by_object_id.insert(zmb_oid, zmb_id);
    coord.creature_by_net_id.insert(zmb_net, zmb_id);
    coord.creature_bindings.insert(zmb_id, (zmb_net, zmb_oid));
    // Prime infected aggro to isolate unreliable movement stream & created gate.
    coord.creature_ai.alert_noise(p0, 15.0, Some(peers[0].dpnid.max(1) as u64));

    // Also spawn an ambient invisible creature queued behind >15 ground items on an initial tick.
    for i in 0..20u64 {
        let _ = coord.world_runtime.spawn_world_object(
            NetworkObjectSpec {
                kind: EntityKind::Item,
                shape: format!("Apple_{i}"),
                position: [p0[0] + 1.0, p0[1], p0[2]],
                orientation: super::stage5::yaw_to_mat3(0.0),
                scale: 1.0,
                parent_net_id: None,
                local: false,
                initial_flags: 0,
            },
            now_ms,
        );
    }

    // Drain any prior packets, then force a refresh tick: CreateDayZCreature(55) flushes first.
    let mut dec = vec![0u8; 4096];
    for (dest, wire) in &tx_log.borrow()[..] {
        if *dest == peers[0].source {
            let mut used = dec.len() as u64;
            let _ = peers[0].client.receive_local(server_addr, wire, &mut dec, &mut used);
        }
    }
    let tx_create = tx_log.borrow().len();
    coord.force_replication_refresh = true;
    coord.tick_world(&mut input, 10, &journal);
    let mut create_count = 0usize;
    let mut lod_count = 0usize;
    for (dest, wire) in &tx_log.borrow()[tx_create..] {
        if *dest != peers[0].source {
            continue;
        }
        let mut used = dec.len() as u64;
        if peers[0]
            .client
            .receive_local(server_addr, wire, &mut dec, &mut used)
            .is_ok()
            && let Ok(msgs) = decode_message_packet(&dec[24..used as usize])
        {
            for m in msgs {
                match m {
                    ReplicationMessage::CreateDayZCreature(c) if c.vehicle.object_id == zmb_oid => {
                        create_count += 1;
                    }
                    ReplicationMessage::UpdateDayZCreature(u) if u.vehicle.object_id == zmb_oid => {
                        lod_count += 1;
                    }
                    ReplicationMessage::UpdateDayZCreatureAIIncremental(inc)
                        if inc.object_id == zmb_oid =>
                    {
                        panic!("uncreated creature must not emit UpdateDayZCreatureAIIncremental before CreateDayZCreature");
                    }
                    _ => {}
                }
            }
        }
    }
    assert_eq!(create_count, 1);
    assert_eq!(lod_count, 1, "expected exactly 1 initial UpdateDayZCreature(56) LOD=0 packet (no duplicate)");

    // 2. First AI sync after creation must prime AnimNetSync with 2 reliable UpdateDayZCreatureAIIncremental(58) frames.
    let tx_first = tx_log.borrow().len();
    coord.started_at -= std::time::Duration::from_millis(60);
    coord.tick_world(&mut input, 10, &journal);
    let mut first_sync_reliable = 0usize;
    for (dest, wire) in &tx_log.borrow()[tx_first..] {
        if *dest != peers[0].source {
            continue;
        }
        let mut used = dec.len() as u64;
        if peers[0]
            .client
            .receive_local(server_addr, wire, &mut dec, &mut used)
            .is_ok()
        {
            let flags = u16::from_le_bytes([dec[2], dec[3]]);
            if let Ok(msgs) = decode_message_packet(&dec[24..used as usize]) {
                for m in msgs {
                    if let ReplicationMessage::UpdateDayZCreatureAIIncremental(inc) = m
                        && inc.object_id == zmb_oid
                        && (flags & 0x8000) != 0
                    {
                        first_sync_reliable += 1;
                    }
                }
            }
        }
    }
    assert_eq!(
        first_sync_reliable, 2,
        "first creature AI sync must prime AnimNetSync FIFO with 2 reliable chunks"
    );

    // 3. Once chasing steadily (~10 ticks), routine movement ticks must use unreliable frames (`flags & 0x8000 == 0`),
    // while Attack command frames must use reliable (`flags & 0x8000 != 0`).
    for _ in 0..8 {
        coord.started_at -= std::time::Duration::from_millis(50);
        coord.tick_world(&mut input, 10, &journal);
    }
    for (dest, wire) in &tx_log.borrow()[..] {
        if *dest == peers[0].source {
            let mut used = dec.len() as u64;
            let _ = peers[0].client.receive_local(server_addr, wire, &mut dec, &mut used);
        }
    }
    let tx_steady = tx_log.borrow().len();
    coord.started_at -= std::time::Duration::from_millis(50);
    coord.tick_world(&mut input, 10, &journal);
    let mut steady_unreliable = 0usize;
    let mut steady_reliable = 0usize;
    for (dest, wire) in &tx_log.borrow()[tx_steady..] {
        if *dest != peers[0].source {
            continue;
        }
        let mut used = dec.len() as u64;
        if peers[0]
            .client
            .receive_local(server_addr, wire, &mut dec, &mut used)
            .is_ok()
        {
            let flags = u16::from_le_bytes([dec[2], dec[3]]);
            if let Ok(msgs) = decode_message_packet(&dec[24..used as usize]) {
                for m in msgs {
                    if let ReplicationMessage::UpdateDayZCreatureAIIncremental(inc) = m
                        && inc.object_id == zmb_oid
                        && let Some(ref us) = inc.update_state
                        && let Ok((st, _, _)) = decode_infected_update_state_with_transform(us)
                        && st.commands.is_empty()
                        && inc.script_synchronization.is_none()
                        && st.lod_override.is_none()
                    {
                        if (flags & 0x8000) == 0 {
                            steady_unreliable += 1;
                        } else {
                            steady_reliable += 1;
                        }
                    }
                }
            }
        }
    }
    assert_eq!(steady_reliable, 0, "routine creature movement must not use reliable channel");
    assert_eq!(steady_unreliable, 1, "routine creature movement must emit 1 unreliable chunk");

    // 4. Advance until zombie reaches melee range -> AttackStarted command must send reliably, and when
    // an uncreated creature hits (forced `!is_entity_created`), health must NOT drop!
    let mut saw_reliable_attack = false;
    for _ in 0..40 {
        let tx_atk = tx_log.borrow().len();
        coord.started_at -= std::time::Duration::from_millis(50);
        coord.tick_world(&mut input, 10, &journal);
        for (dest, wire) in &tx_log.borrow()[tx_atk..] {
            if *dest != peers[0].source {
                continue;
            }
            let mut used = dec.len() as u64;
            if peers[0]
                .client
                .receive_local(server_addr, wire, &mut dec, &mut used)
                .is_ok()
            {
                let flags = u16::from_le_bytes([dec[2], dec[3]]);
                if let Ok(msgs) = decode_message_packet(&dec[24..used as usize]) {
                    for m in msgs {
                        if let ReplicationMessage::UpdateDayZCreatureAIIncremental(inc) = m
                            && inc.object_id == zmb_oid
                            && let Some(ref us) = inc.update_state
                            && let Ok((st, _, _)) = decode_infected_update_state_with_transform(us)
                            && st.commands.iter().any(|c| c.command_id == INFECTED_CMD_ATTACK)
                        {
                            assert_ne!(flags & 0x8000, 0, "INFECTED_CMD_ATTACK must travel on reliable stream");
                            saw_reliable_attack = true;
                        }
                    }
                }
            }
        }
        if saw_reliable_attack {
            break;
        }
    }
    assert!(saw_reliable_attack, "expected reliable INFECTED_CMD_ATTACK when zombie reaches player");

    // 5. Verify a zombie whose bubble entry has NOT been created on the client cannot damage the player.
    let invisible_pos = coord
        .enforce_mission
        .player_sim(&uid0)
        .map(|s| [s.position.x + 1.0, s.position.y, s.position.z])
        .unwrap();
    let inv_id = coord
        .creature_ai
        .spawn_agent(CreatureKind::Infected, "ZmbM_PatrolNormal_Autumn", invisible_pos, 15.0, None)
        .unwrap();
    let inv_net = coord
        .world_runtime
        .spawn_world_object(
            NetworkObjectSpec {
                kind: EntityKind::DayZCreature,
                shape: "ZmbM_PatrolNormal_Autumn".to_owned(),
                position: invisible_pos,
                orientation: super::stage5::yaw_to_mat3(0.0),
                scale: 1.0,
                parent_net_id: None,
                local: false,
                initial_flags: 0,
            },
            coord.elapsed_ms(),
        )
        .unwrap();
    let inv_oid = coord.world_runtime.registry().get(inv_net).unwrap().object_id;
    coord.creature_ai.bind_net_id(inv_id, inv_net);
    coord.creature_by_object_id.insert(inv_oid, inv_id);
    coord.creature_by_net_id.insert(inv_net, inv_id);
    coord.creature_bindings.insert(inv_id, (inv_net, inv_oid));
    // Heal player to full 100 and disable zmb_id so only inv_id could swing; run step_creature_ai directly without dispatching Create.
    if let Some(sim) = coord.enforce_mission.player_sim_mut(&uid0) {
        sim.vitals.health = 100.0;
    }
    let _ = coord.creature_ai.apply_damage(zmb_id, 500.0);
    for _ in 0..12 {
        coord.step_creature_ai(&mut input, coord.elapsed_ms(), 0.05, &journal);
    }
    let hp_after = coord.enforce_mission.player_sim(&uid0).unwrap().vitals.health;
    assert_eq!(
        hp_after, 100.0,
        "uncreated creature not yet flushed to ClientBubble must NEVER deal hidden damage"
    );
}

#[test]
fn stage4_dead_player_suppresses_backtracking_and_client_sim_ready() {
    use dayz_config::{
        admin_lists::{AccessControlLists, BeServerConfig},
        beta_config::DedicatedServerConfig,
        cli_compat::DedicatedCliArgs,
        messages_xml::MessagesConfig,
    };
    use dayz_enforce::{
        storage_file::AsyncFilePlayersDb,
        world_storage::AsyncWorldObjectStore,
    };
    use dayz_world::{
        replication_wire::{
            InputU8Sample, NetworkInputChunk, NetworkInputData, ReplicationMessage,
            SJ_ACTION_ACK_ACCEPT, SyncJunctureMsg, UpdateDayZPlayerMsg,
            UpdateNetworkInputActionsMsg, decode_message_packet,
        },
        wire_codec::{UA_AIM_LEFT, encode_dayz_player_update_state_array, encode_latest_move_pos},
    };

    let root = diagnostic_report_case();
    let persistence_dir = root.join("storage_1");
    let mpmissions = root.join("mpmissions");
    std::fs::create_dir_all(&persistence_dir).unwrap();
    std::fs::create_dir_all(mpmissions.join("dayzOffline.chernarusplus")).unwrap();

    let cfg = DedicatedServerConfig::from_raw_texts(
        "hostname=\"Dead Player Backtracking Test\"; maxPlayers=8; verifySignatures=0; class Missions { class DayZ { template=\"dayzOffline.chernarusplus\"; }; };",
        DedicatedCliArgs {
            persistence_dir: Some(persistence_dir.clone()),
            ..Default::default()
        },
        &mpmissions,
        "<types/>",
        FALLBACK_CHERNARUS_SPAWN_XML,
    )
    .unwrap()
    .with_ops_configs(
        MessagesConfig::default(),
        None,
        BeServerConfig::default(),
        None,
        AccessControlLists::default(),
        None,
        None,
    )
    .unwrap();
    let players_db = AsyncFilePlayersDb::open(&persistence_dir).unwrap();
    let world_store = AsyncWorldObjectStore::open(&persistence_dir).unwrap();
    let mut coord = super::stage4::Stage4Coordinator::from_dedicated_config_live(
        &cfg,
        Some(&root),
        players_db,
        world_store,
        true,
    );
    let journal = Rc::new(RefCell::new(Vec::new()));
    let (server_addr, mut input, _sp, tx_log, mut peers) =
        spawn_paired_multi_peers(1, 37910, &mut coord, &journal);
    let mut dec = vec![0u8; 4096];

    let now_ms = coord.elapsed_ms();
    let (uid, oid, pos) = {
        let s = coord.sessions.get_mut(&peers[0].session).unwrap();
        s.client_state = 9;
        s.on_connect_sent = true;
        s.client_sim_ready = true;
        s.inputs_received = 5;
        s.first_playing_input_ms = Some(now_ms);
        s.first_playing_input_base_ts = Some(100);
        (s.uid.clone(), s.world_object_id.unwrap(), s.spawn_pos)
    };

    // Kill the player and finalize death: DayZ_x64 destroys the dead DayZPlayer's backtracking buffer.
    coord.enforce_mission.player_sim_mut(&uid).unwrap().vitals.health = 0.0;
    coord.finalize_player_death(&mut input, peers[0].session, 0, 0, false, now_ms);
    {
        let s = &coord.sessions[&peers[0].session];
        assert!(!s.client_sim_ready);
        assert!(s.first_playing_input_ms.is_none());
        assert!(s.first_playing_input_base_ts.is_none());
    }

    let tx_after_death = tx_log.borrow().len();

    // 1. Clamped UpdateNetworkInputActions(9) via latest_move must emit neither BacktrackingStateDayZPlayer(54)
    //    nor NetworkMovement(31), nor re-arm client_sim_ready/first_playing_input_*.
    let clamped_input_pkt =
        ReplicationMessage::UpdateNetworkInputActions(UpdateNetworkInputActionsMsg {
            input_data: NetworkInputData {
                frame_or_timestamp: 200,
                chunks: vec![NetworkInputChunk {
                    chunk_id: 0,
                    bit_001: Some(vec![InputU8Sample::from_unit_f32(UA_AIM_LEFT as i32, 0.1)]),
                    ..Default::default()
                }],
            },
            latest_move: encode_latest_move_pos(Some([pos[0] + 15.0, pos[1], pos[2]])),
        })
        .encode_framed()
        .unwrap();
    coord.started_at -= std::time::Duration::from_millis(600);
    coord.handle_game_message(
        &mut input,
        peers[0].session,
        peers[0].source,
        &clamped_input_pkt,
        &journal,
    );

    // 2. Clamped UpdateNetworkInputActions(9) via empty-steps bit_400 path (stale chunk_id <= last_processed_input_ts).
    {
        let last_ts = coord.sessions[&peers[0].session]
            .last_processed_input_ts
            .unwrap_or(200);
        let stale_bit400_pkt =
            ReplicationMessage::UpdateNetworkInputActions(UpdateNetworkInputActionsMsg {
                input_data: NetworkInputData {
                    frame_or_timestamp: last_ts,
                    chunks: vec![NetworkInputChunk {
                        chunk_id: 0,
                        bit_400: Some([pos[0] + 15.0, pos[1], pos[2]]),
                        ..Default::default()
                    }],
                },
                latest_move: Vec::new(),
            })
            .encode_framed()
            .unwrap();
        coord.started_at -= std::time::Duration::from_millis(600);
        coord.handle_game_message(
            &mut input,
            peers[0].session,
            peers[0].source,
            &stale_bit400_pkt,
            &journal,
        );
    }

    // 3. Clamped UpdateDayZPlayer(53) while dead.
    let clamped_upd_state =
        encode_dayz_player_update_state_array([pos[0] + 10.0, pos[1], pos[2]], [0.0, 0.0, 0.0, 1.0]);
    let clamped_upd_pkt = ReplicationMessage::UpdateDayZPlayer(UpdateDayZPlayerMsg {
        object_id: oid,
        update_state: Some(clamped_upd_state.to_vec()),
        input_for_remotes: None,
    })
    .encode_framed()
    .unwrap();
    coord.started_at -= std::time::Duration::from_millis(600);
    coord.handle_game_message(
        &mut input,
        peers[0].session,
        peers[0].source,
        &clamped_upd_pkt,
        &journal,
    );

    // 4. Inbound SyncJuncture echo while dead must NOT re-arm client_sim_ready.
    let sj_pkt = ReplicationMessage::SyncJuncture(SyncJunctureMsg {
        juncture_id: SJ_ACTION_ACK_ACCEPT,
        params: Vec::new(),
    })
    .encode_framed()
    .unwrap();
    coord.handle_game_message(
        &mut input,
        peers[0].session,
        peers[0].source,
        &sj_pkt,
        &journal,
    );

    {
        let s = &coord.sessions[&peers[0].session];
        assert!(!s.client_sim_ready, "dead player must not re-arm client_sim_ready");
        assert!(s.first_playing_input_ms.is_none());
        assert!(s.first_playing_input_base_ts.is_none());
    }

    for (dest, wire) in &tx_log.borrow()[tx_after_death..] {
        if *dest != peers[0].source {
            continue;
        }
        let mut used = dec.len() as u64;
        if peers[0]
            .client
            .receive_local(server_addr, wire, &mut dec, &mut used)
            .is_ok()
            && let Ok(msgs) = decode_message_packet(&dec[24..used as usize])
        {
            for msg in msgs {
                assert!(
                    !matches!(msg, ReplicationMessage::BacktrackingStateDayZPlayer(_)),
                    "dead player must NEVER receive BacktrackingStateDayZPlayer(54), saw {msg:?}"
                );
                assert!(
                    !matches!(msg, ReplicationMessage::NetworkMovement(_)),
                    "dead player must NEVER receive NetworkMovement(31), saw {msg:?}"
                );
            }
        }
    }
}

#[test]
fn water_and_treatment_actions_bind_source_item_and_patient() {
    use dayz_enforce::BloodType;
    use dayz_world::{
        StaticBuildingCollider, TerrainHeightfield,
        entity::{EntityKind, NetworkObjectSpec},
        traversal::Feature,
        wire_codec::ParamsWriter,
    };
    let mut coord = Stage4Coordinator::new(
        None,
        PlayerSpawnPointsConfig::parse(FALLBACK_CHERNARUS_SPAWN_XML).unwrap(),
        None,
    );
    coord.sig_ver_required = 0;
    let journal = Rc::new(RefCell::new(Vec::new()));
    let (_addr, mut input, _sp, _tx, peers) =
        spawn_paired_multi_peers(2, 38410, &mut coord, &journal);
    let actor = peers[0].session;
    let patient = peers[1].session;
    let pos = coord.sessions[&actor].spawn_pos;
    let other = coord.sessions[&patient].world_object_id.unwrap();
    coord.sessions.get_mut(&patient).unwrap().spawn_pos = pos;
    let create = |c: &mut Stage4Coordinator, shape: &str| {
        let nid = c
            .world_runtime
            .spawn_world_object(
                NetworkObjectSpec {
                    kind: EntityKind::Item,
                    shape: shape.to_owned(),
                    position: pos,
                    ..Default::default()
                },
                0,
            )
            .unwrap();
        (nid, c.world_runtime.registry().get(nid).unwrap().object_id)
    };
    let find = |c: &Stage4Coordinator, name: &str| {
        c.world_runtime
            .registry()
            .iter_active()
            .find(|o| o.shape == name)
            .unwrap()
            .object_id
    };
    let start = |id, item, target| {
        let mut w = ParamsWriter::new();
        w.write_int(1);
        w.write_int(id);
        w.write_network_id(item);
        if super::action_manager::lookup_action_meta(id)
            .unwrap()
            .has_target
        {
            w.write_network_id(target);
            w.write_network_id(0);
            w.write_int(0);
            w.write_vec3(pos).unwrap();
        }
        if id == 64 {
            w.write_int(78); // m_RecipeID (retail order before ack_id)
        }
        w.write_int(1);
        w.into_bytes()
    };
    let mut run = |c: &mut Stage4Coordinator, id, item, target, move_away| {
        let data = start(id, item, target);
        c.dispatch_client_udt_entry(&mut input, actor, &data, peers[0].source, &journal);
        if move_away {
            c.sessions.get_mut(&patient).unwrap().spawn_pos[0] += 10.0;
        }
        c.tick_continuous_actions(&mut input, c.elapsed_ms() + 12_000);
        c.sessions.get_mut(&patient).unwrap().spawn_pos = pos;
    };

    let donor = coord.enforce_mission.player_sim_mut(&peers[0].uid).unwrap();
    donor.medical.blood_type = BloodType::ABPos;
    donor.vitals.blood = 5000.0;
    let recipient = coord.enforce_mission.player_sim_mut(&peers[1].uid).unwrap();
    recipient.medical.blood_type = BloodType::ONeg;
    recipient.vitals.blood = 4000.0;
    let (_, bag) = create(&mut coord, "BloodBagEmpty");
    run(&mut coord, 100, bag, 0, false);
    assert_eq!(
        coord
            .enforce_mission
            .player_sim(&peers[0].uid)
            .unwrap()
            .vitals
            .blood,
        4500.0
    );
    let full = find(&coord, "BloodBagFull");
    let (_, kit) = create(&mut coord, "StartKitIV");
    run(&mut coord, 64, kit, full, false);
    assert!(
        coord
            .world_runtime
            .registry()
            .get_by_object_id(full)
            .is_none()
    );
    let iv = find(&coord, "BloodBagIV");
    run(&mut coord, 97, iv, other, true);
    assert_eq!(
        coord
            .enforce_mission
            .player_sim(&peers[1].uid)
            .unwrap()
            .vitals
            .blood,
        4000.0
    );
    run(&mut coord, 97, iv, other, false);
    assert_eq!(
        coord
            .enforce_mission
            .player_sim(&peers[1].uid)
            .unwrap()
            .vitals
            .blood,
        3600.0
    );
    assert!(
        coord
            .world_runtime
            .registry()
            .get_by_object_id(iv)
            .is_none()
    );

    let (bottle_nid, bottle) = create(&mut coord, "WaterBottle");
    let (pot_nid, pot) = create(&mut coord, "Pot");
    run(&mut coord, 195, pot, 0, false);
    run(&mut coord, 188, bottle, pot, false);
    assert_eq!(
        coord.world_runtime.item_quantity(pot_nid).unwrap().quantity,
        1000.0
    );
    assert_eq!(
        coord
            .world_runtime
            .item_quantity(bottle_nid)
            .unwrap()
            .quantity,
        0.0
    );
    run(&mut coord, 110, pot, 0, false);
    assert_eq!(
        coord.world_runtime.item_quantity(pot_nid).unwrap().quantity,
        1000.0
    );
    run(&mut coord, 110, pot, other, false);
    assert!(coord.session_stomach[&patient].stomach_water > 0.0);
    assert_eq!(
        coord.world_runtime.item_quantity(pot_nid).unwrap().quantity,
        0.0
    );

    coord.terrain =
        Some(TerrainHeightfield::from_heights(2, 2, 20000., vec![pos[1] - 2.; 4]).unwrap());
    run(&mut coord, 159, 0, 0, false);
    assert_eq!(
        coord
            .enforce_mission
            .player_sim(&peers[0].uid)
            .unwrap()
            .medical
            .cholera_level,
        0.
    );
    coord.static_building_colliders.features.insert(
        Feature::Pond,
        StaticBuildingCollider {
            building_oid: 123,
            min: [pos[0] - 1., pos[1] - 2., pos[2] - 1.],
            max: [pos[0] + 1., pos[1], pos[2] + 1.],
        },
    );
    run(&mut coord, 159, 0, 0, false);
    assert!(
        coord
            .enforce_mission
            .player_sim(&peers[0].uid)
            .unwrap()
            .medical
            .cholera_level
            > 0.
    );
}

#[test]
fn restored_ground_loot_keeps_root_state_and_spawnable_children_across_weather_ticks() {
    use dayz_config::{beta_config::DedicatedServerConfig, cli_compat::DedicatedCliArgs};
    use dayz_enforce::{
        storage_file::AsyncFilePlayersDb,
        world_storage::{
            AsyncWorldObjectStore, PersistedWorldObject, WorldObjectKind,
            encode_world_container_payload,
        },
    };
    use dayz_world::wire_codec::CreateLocation;

    let root = diagnostic_report_case();
    let storage = root.join("storage");
    let mission = root.join("mpmissions/dayzOffline.chernarusplus");
    std::fs::create_dir_all(&storage).unwrap();
    std::fs::create_dir_all(mission.join("db")).unwrap();
    std::fs::write(
        root.join("serverDZ.cfg"),
        r#"hostname="CE restart"; maxPlayers=4; verifySignatures=0;
           class Missions { class DayZ { template="dayzOffline.chernarusplus"; }; };"#,
    )
    .unwrap();
    std::fs::write(
        mission.join("cfgplayerspawnpoints.xml"),
        FALLBACK_CHERNARUS_SPAWN_XML,
    )
    .unwrap();
    std::fs::write(
        mission.join("db/types.xml"),
        r#"<types><type name="Apple"><nominal>1</nominal><lifetime>900</lifetime>
        <restock>0</restock><min>1</min><quantmin>40</quantmin><quantmax>40</quantmax>
        <cost>1</cost><flags count_in_cargo="0" count_in_hoarder="0" count_in_map="1"
        count_in_player="0" crafted="0" deloot="0"/></type></types>"#,
    )
    .unwrap();
    std::fs::write(
        mission.join("cfgspawnabletypes.xml"),
        r#"<spawnabletypes><type name="TestBag">
        <damage min="0" max="0"/>
        <attachments chance="1"><item name="Light" chance="1"/></attachments>
        <cargo chance="1"><item name="Apple" chance="1"/></cargo>
        </type></spawnabletypes>"#,
    )
    .unwrap();
    let cfg = DedicatedServerConfig::load_from_server_root(
        &root,
        DedicatedCliArgs {
            config_path: Some(root.join("serverDZ.cfg")),
            persistence_dir: Some(storage.clone()),
            ..Default::default()
        },
    )
    .unwrap();
    let mut store = AsyncWorldObjectStore::open(&storage).unwrap();
    store
        .upsert(PersistedWorldObject {
            object_id: 999_123,
            kind: WorldObjectKind::DynamicLoot,
            classname: "TestBag".into(),
            position: [3200., 12., 3200.],
            yaw: 0.,
            health01: 0.25,
            state_flags: 0,
            payload: encode_world_container_payload(0.5, None, &[]),
        })
        .unwrap();
    store.shutdown_and_flush().unwrap();

    for (expected, rain, seconds) in [(0.5, 1., 60.), (1., 0., 300.), (0., 0., 60.)] {
        let mut coord = super::stage4::Stage4Coordinator::from_dedicated_config_live(
            &cfg,
            None,
            AsyncFilePlayersDb::open(&storage).unwrap(),
            AsyncWorldObjectStore::open(&storage).unwrap(),
            false,
        );
        let world = &coord.world_runtime;
        let root = world
            .registry()
            .iter_active()
            .find(|o| o.shape == "TestBag")
            .unwrap();
        assert_eq!(coord.item_health[&root.net_id], 25.);
        assert_eq!(world.item_wetness(root.net_id), expected);
        let children = world.registry().children_of(root.net_id);
        assert_eq!(children.len(), 2);
        assert!(children.iter().any(|&id| matches!(world.item_location(id),
            Some(CreateLocation::Attachment { parent_net_id, .. }) if *parent_net_id == root.object_id
        )));
        assert!(children.iter().any(|&id| matches!(world.item_location(id),
            Some(CreateLocation::Cargo { parent_net_id, .. }) if *parent_net_id == root.object_id
        ) && world.item_quantity(id).unwrap().quantity == 50.));
        coord.weather_ground_loot(rain, seconds);
        coord.shutdown_persistence();
    }
}

fn creature_test_player(
    coord: &mut Stage4Coordinator,
    source: std::net::SocketAddr,
) -> (dayz_session::SessionId, [f32; 3], dayz_world::SpawnedPlayerResult) {
    let sid = dayz_session::SessionRegistry::new(1)
        .unwrap()
        .admit(source, ())
        .unwrap();
    let (p, _, _) = coord.prepare_character_for_session(sid, 12, 1, "hunter", "Hunter");
    coord.world_runtime.register_client(12).unwrap();
    let player = coord
        .world_runtime
        .spawn_player(
            12,
            dayz_world::PlayerSpawnRequest {
                position: p,
                ..Default::default()
            },
            0,
        )
        .unwrap();
    let session = coord.sessions.get_mut(&sid).unwrap();
    session.world_net_id = Some(player.net_id);
    session.world_object_id = Some(player.object_id);
    (sid, p, player)
}

#[test]
fn wildlife_hunt_cargo_and_timed_skinning_are_single_use() {
    use super::action_manager::{
        InventoryUdtMove, StandardActionStartPayload, WireInventoryLocation,
    };
    use dayz_enforce::combat::{BallisticProfile, HitDamageRequest, HitZone};
    use dayz_world::{
        CreatureKind,
        entity::{EntityKind, NetworkObjectSpec},
    };
    use dayz_world::wire_codec::CreateLocation;
    let mut coord = Stage4Coordinator::new(
        None,
        PlayerSpawnPointsConfig::parse(FALLBACK_CHERNARUS_SPAWN_XML).unwrap(),
        None,
    );
    let journal = Rc::new(RefCell::new(Vec::new()));
    // Test the gameplay coordinator independently of transport and Steam.
    let (_, mut input, _, _, _) = spawn_paired_multi_peers(0, 38191, &mut coord, &journal);
    let (sid, p, player) = creature_test_player(&mut coord, "127.0.0.1:38191".parse().unwrap());
    let pos = [p[0], p[1], p[2] + 1.5];
    let mut spawn = |kind, name: &str, position| {
        let nid = coord
            .world_runtime
            .spawn_world_object(
                NetworkObjectSpec {
                    kind,
                    shape: name.into(),
                    position,
                    ..Default::default()
                },
                0,
            )
            .unwrap();
        (
            nid,
            coord.world_runtime.registry().get(nid).unwrap().object_id,
        )
    };
    let (body, oid) = spawn(EntityKind::DayZCreature, "Animal_LepusEuropaeus", pos);
    let cid = coord
        .creature_ai
        .spawn_agent(CreatureKind::Hare, "Animal_LepusEuropaeus", pos, 3., None)
        .unwrap();
    coord.creature_ai.bind_net_id(cid, body);
    coord.creature_bindings.insert(cid, (body, oid));
    coord.creature_by_net_id.insert(body, cid);
    coord.creature_by_object_id.insert(oid, cid);
    let req = HitDamageRequest::from_ballistic(
        Some(12),
        body.raw() as u32,
        HitZone::Torso,
        BallisticProfile::rifle_556(),
        1.5,
        1,
    );
    let hit = coord
        .validate_and_apply_combat_hit(
            &mut input,
            12,
            Some("hunter"),
            true,
            Some(player.net_id),
            player.object_id,
            p,
            body,
            oid,
            pos,
            None,
            HitZone::Torso,
            &req,
            None,
            &journal,
        )
        .unwrap();
    assert!(hit.killed);
    let registry = coord.world_runtime.registry();
    assert!(registry.get(body).unwrap().is_destroyed);
    let cargo = registry.children_of(body);
    assert_eq!(cargo.len(), 1);
    let meat = cargo[0];
    assert_eq!(registry.get(meat).unwrap().shape, "HareLegMeat");
    assert!(coord.world_runtime.item_quantity(meat).is_some());

    let meat_oid = registry.get(meat).unwrap().object_id;
    let take = InventoryUdtMove {
        item_oid: meat_oid,
        src: None,
        dst: WireInventoryLocation::Hands {
            parent_oid: player.object_id,
            item_oid: meat_oid,
        },
    };
    assert!(
        coord
            .validate_inventory_udt_move(
                "hunter",
                Some(player.net_id),
                player.object_id,
                [p[0] + 50., p[1], p[2]],
                &take
            )
            .is_err()
    );
    coord
        .validate_inventory_udt_move("hunter", Some(player.net_id), player.object_id, p, &take)
        .unwrap();
    coord
        .world_runtime
        .move_inventory_item(
            meat,
            CreateLocation::Hands {
                parent_net_id: player.object_id,
            },
            1,
        )
        .unwrap();
    coord
        .world_runtime
        .move_inventory_item(
            meat,
            CreateLocation::Cargo {
                parent_net_id: player.object_id,
                cargo_idx: 0,
                row: 0,
                col: 0,
                flip: false,
            },
            2,
        )
        .unwrap();

    let knife = coord
        .world_runtime
        .spawn_world_object(
            NetworkObjectSpec {
                kind: EntityKind::Item,
                shape: "KitchenKnife".into(),
                position: p,
                ..Default::default()
            },
            3,
        )
        .unwrap();
    let tool = coord.world_runtime.registry().get(knife).unwrap().object_id;
    let skin = StandardActionStartPayload {
        action_id: 78,
        main_item_oid: Some(tool),
        target_oid: Some(oid),
        target_parent_oid: None,
        component_idx: None,
        cursor_hit_pos: Some(pos),
        ack_id: None,
        recipe_id: None,
        part_type: None,
    };
    let start = |c: &mut Stage4Coordinator, now| {
        c.sessions
            .get_mut(&sid)
            .unwrap()
            .action_state
            .resolve_start(&skin, Some("KitchenKnife"), None, now);
    };
    start(&mut coord, 10);
    coord.tick_continuous_actions(&mut input, 2510);
    assert!(coord.creature_ai.agent(cid).is_some(), "knife must be held");
    coord
        .world_runtime
        .move_inventory_item(
            knife,
            CreateLocation::Hands {
                parent_net_id: player.object_id,
            },
            2511,
        )
        .unwrap();
    coord.session_hands_item.insert(sid, tool);
    start(&mut coord, 3000);
    coord.tick_continuous_actions(&mut input, 5499);
    assert!(coord.creature_ai.agent(cid).is_some());
    coord.tick_continuous_actions(&mut input, 5500);
    assert!(coord.creature_ai.agent(cid).is_none());
    assert!(!coord.creature_bindings.contains_key(&cid));
    assert!(!coord.creature_by_net_id.contains_key(&body));
    assert!(!coord.creature_by_object_id.contains_key(&oid));
    assert_eq!(
        coord
            .world_runtime
            .registry()
            .get(meat)
            .unwrap()
            .parent_net_id,
        Some(player.net_id)
    );
    start(&mut coord, 6000);
    coord.tick_continuous_actions(&mut input, 8500);
    assert_eq!(
        coord
            .world_runtime
            .registry()
            .iter_active()
            .filter(|o| o.shape == "HareLegMeat")
            .count(),
        2
    );
}

#[test]
fn smoke_distracts_infected_without_blast_damage() {
    use dayz_world::{CreatureKind, EntityKind, NetworkObjectSpec};
    let mut coord = Stage4Coordinator::new(
        None,
        PlayerSpawnPointsConfig::parse(FALLBACK_CHERNARUS_SPAWN_XML).unwrap(),
        None,
    );
    let journal = Rc::new(RefCell::new(Vec::new()));
    let (_, mut input, _, _, _) = spawn_paired_multi_peers(0, 38192, &mut coord, &journal);
    let source = "127.0.0.1:38192".parse().unwrap();
    let (sid, p, _) = creature_test_player(&mut coord, source);
    let infected_pos = [p[0], p[1], p[2] + 3.];
    let smoke = coord
        .world_runtime
        .spawn_world_object(
            NetworkObjectSpec {
                kind: EntityKind::Item,
                shape: "M18SmokeGrenade_Green".into(),
                position: p,
                ..Default::default()
            },
            0,
        )
        .unwrap();
    let oid = coord.world_runtime.registry().get(smoke).unwrap().object_id;
    let mut request = dayz_world::wire_codec::ParamsWriter::new();
    request.write_int(1);
    request.write_int(286);
    request.write_network_id(oid);
    request.write_network_id(0);
    request.write_network_id(0);
    request.write_int(-1);
    request.write_vec3(p).unwrap();
    request.write_int(3);
    coord.dispatch_client_udt_entry(&mut input, sid, &request.into_bytes(), source, &journal);
    let due = coord.armed_explosives[&oid].3;
    let cid = coord
        .creature_ai
        .spawn_agent(
            CreatureKind::Infected,
            "infected",
            infected_pos,
            5.,
            None,
        )
        .unwrap();
    let nid = coord
        .world_runtime
        .spawn_world_object(
            NetworkObjectSpec {
                kind: EntityKind::DayZCreature,
                shape: "infected".into(),
                position: infected_pos,
                ..Default::default()
            },
            0,
        )
        .unwrap();
    coord.creature_ai.bind_net_id(cid, nid);
    coord.creature_bindings.insert(
        cid,
        (
            nid,
            coord.world_runtime.registry().get(nid).unwrap().object_id,
        ),
    );
    coord.tick_armed_explosives(&mut input, due, &journal);
    coord.step_creature_ai(&mut input, due + 50, 0.05, &journal);
    let a = coord.creature_ai.agent(cid).unwrap();
    assert_eq!(a.health, a.max_health);
    assert_eq!(a.brain, dayz_world::AiBrainState::Alert);
    assert_eq!(a.target_player_id, None);
    assert!(a.position[2] < infected_pos[2]);
    assert!(coord.armed_explosives.is_empty());
}

#[test]
fn wildlife_territories_select_the_matching_graph_and_species() {
    use super::stage5::{default_creature_classname, infer_wildlife_kind};
    use dayz_world::CreatureKind::*;
    for (key, species) in [
        ("wolf", Wolf),
        ("bear", Bear),
        ("reddeer", Deer),
        ("wildboar", Boar),
        ("hare", Hare),
        ("hen", Hen),
    ] {
        assert_eq!(infer_wildlife_kind(key), species);
        assert_eq!(infer_wildlife_kind(default_creature_classname(species)), species);
    }
}

#[test]
fn unconscious_and_restrained_player_never_receives_backtracking_state() {
    use dayz_config::{
        admin_lists::{AccessControlLists, BeServerConfig},
        beta_config::DedicatedServerConfig,
        cli_compat::DedicatedCliArgs,
        messages_xml::MessagesConfig,
    };
    use dayz_enforce::{
        storage_file::AsyncFilePlayersDb,
        world_storage::AsyncWorldObjectStore,
    };
    use dayz_world::{
        replication_wire::{
            InputU8Sample, NetworkInputChunk, NetworkInputData, ReplicationMessage,
            UpdateDayZPlayerMsg, UpdateNetworkInputActionsMsg, decode_message_packet,
        },
        wire_codec::{UA_AIM_LEFT, encode_dayz_player_update_state_array, encode_latest_move_pos},
    };

    let root = diagnostic_report_case();
    let persistence_dir = root.join("storage_1");
    let mpmissions = root.join("mpmissions");
    std::fs::create_dir_all(&persistence_dir).unwrap();
    std::fs::create_dir_all(mpmissions.join("dayzOffline.chernarusplus")).unwrap();

    let cfg = DedicatedServerConfig::from_raw_texts(
        "hostname=\"Unconscious Backtracking Guard Test\"; maxPlayers=8; verifySignatures=0; class Missions { class DayZ { template=\"dayzOffline.chernarusplus\"; }; };",
        DedicatedCliArgs {
            persistence_dir: Some(persistence_dir.clone()),
            ..Default::default()
        },
        &mpmissions,
        "<types/>",
        FALLBACK_CHERNARUS_SPAWN_XML,
    )
    .unwrap()
    .with_ops_configs(
        MessagesConfig::default(),
        None,
        BeServerConfig::default(),
        None,
        AccessControlLists::default(),
        None,
        None,
    )
    .unwrap();
    let players_db = AsyncFilePlayersDb::open(&persistence_dir).unwrap();
    let world_store = AsyncWorldObjectStore::open(&persistence_dir).unwrap();
    let mut coord = super::stage4::Stage4Coordinator::from_dedicated_config_live(
        &cfg,
        Some(&root),
        players_db,
        world_store,
        true,
    );
    let journal = Rc::new(RefCell::new(Vec::new()));
    let (server_addr, mut input, _sp, tx_log, mut peers) =
        spawn_paired_multi_peers(1, 39220, &mut coord, &journal);
    let mut dec = vec![0u8; 4096];

    let now_ms = coord.elapsed_ms();
    let (uid, oid, pos) = {
        let s = coord.sessions.get_mut(&peers[0].session).unwrap();
        s.client_state = 9;
        s.on_connect_sent = true;
        s.client_sim_ready = true;
        s.inputs_received = 5;
        s.first_playing_input_ms = Some(now_ms);
        s.first_playing_input_base_ts = Some(100);
        (s.uid.clone(), s.world_object_id.unwrap(), s.spawn_pos)
    };

    for (label, unconscious, restrained, ts, upd_y_offset) in [
        ("unconscious", true, false, 200u32, 0.0f32),
        ("restrained", false, true, 210u32, 0.1f32),
    ] {
        {
            let sim = coord.enforce_mission.player_sim_mut(&uid).unwrap();
            sim.is_unconscious = unconscious;
            sim.is_restrained = restrained;
        }
        let tx_start = tx_log.borrow().len();

        let clamped_input_pkt =
            ReplicationMessage::UpdateNetworkInputActions(UpdateNetworkInputActionsMsg {
                input_data: NetworkInputData {
                    frame_or_timestamp: ts,
                    chunks: vec![NetworkInputChunk {
                        chunk_id: 0,
                        bit_001: Some(vec![InputU8Sample::from_unit_f32(UA_AIM_LEFT as i32, 0.1)]),
                        ..Default::default()
                    }],
                },
                latest_move: encode_latest_move_pos(Some([pos[0] + 15.0, pos[1], pos[2]])),
            })
            .encode_framed()
            .unwrap();
        coord.started_at -= std::time::Duration::from_millis(600);
        coord.handle_game_message(
            &mut input,
            peers[0].session,
            peers[0].source,
            &clamped_input_pkt,
            &journal,
        );

        let upd_pkt = ReplicationMessage::UpdateDayZPlayer(UpdateDayZPlayerMsg {
            object_id: oid,
            update_state: Some(
                encode_dayz_player_update_state_array(
                    [pos[0] + 10.0, pos[1] + upd_y_offset, pos[2]],
                    [0.0, 0.0, 0.0, 1.0],
                )
                .to_vec(),
            ),
            input_for_remotes: None,
        })
        .encode_framed()
        .unwrap();
        coord.started_at -= std::time::Duration::from_millis(600);
        coord.handle_game_message(
            &mut input,
            peers[0].session,
            peers[0].source,
            &upd_pkt,
            &journal,
        );

        for (dest, wire) in &tx_log.borrow()[tx_start..] {
            if *dest != peers[0].source {
                continue;
            }
            let mut used = dec.len() as u64;
            if peers[0]
                .client
                .receive_local(server_addr, wire, &mut dec, &mut used)
                .is_ok()
                && let Ok(msgs) = decode_message_packet(&dec[24..used as usize])
            {
                for msg in msgs {
                    assert!(
                        !matches!(msg, ReplicationMessage::BacktrackingStateDayZPlayer(_)),
                        "{label} player must NEVER receive BacktrackingStateDayZPlayer(54), saw {msg:?}"
                    );
                }
            }
        }
    }
}

#[test]
fn retail_latest_move_without_yaw_allows_melee_hit_and_keeps_rolling_speed() {
    use dayz_config::{
        admin_lists::{AccessControlLists, BeServerConfig},
        beta_config::DedicatedServerConfig,
        cli_compat::DedicatedCliArgs,
        messages_xml::MessagesConfig,
    };
    use dayz_enforce::{
        storage_file::AsyncFilePlayersDb,
        world_storage::AsyncWorldObjectStore,
    };
    use dayz_world::{
        CreatureKind,
        entity::{EntityKind, NetworkObjectSpec},
        replication_wire::{
            InputU8Sample, NetworkInputChunk, NetworkInputData, ReplicationMessage,
            UpdateNetworkInputActionsMsg,
        },
        wire_codec::{UA_MOVE_FORWARD, UA_TURBO, encode_retail_dayz_player_latest_move},
    };

    let root = diagnostic_report_case();
    let persistence_dir = root.join("storage_1");
    let mpmissions = root.join("mpmissions");
    std::fs::create_dir_all(&persistence_dir).unwrap();
    std::fs::create_dir_all(mpmissions.join("dayzOffline.chernarusplus")).unwrap();

    let cfg = DedicatedServerConfig::from_raw_texts(
        "hostname=\"Retail Melee Yawless Move Test\"; maxPlayers=8; verifySignatures=0; class Missions { class DayZ { template=\"dayzOffline.chernarusplus\"; }; };",
        DedicatedCliArgs {
            persistence_dir: Some(persistence_dir.clone()),
            ..Default::default()
        },
        &mpmissions,
        "<types/>",
        FALLBACK_CHERNARUS_SPAWN_XML,
    )
    .unwrap()
    .with_ops_configs(
        MessagesConfig::default(),
        None,
        BeServerConfig::default(),
        None,
        AccessControlLists::default(),
        None,
        None,
    )
    .unwrap();

    let players_db = AsyncFilePlayersDb::open(&persistence_dir).unwrap();
    let world_store = AsyncWorldObjectStore::open(&persistence_dir).unwrap();
    let mut coord = super::stage4::Stage4Coordinator::from_dedicated_config_live(
        &cfg,
        Some(&root),
        players_db,
        world_store,
        false,
    );
    let journal = Rc::new(RefCell::new(Vec::new()));
    let (_server_addr, mut input, _sp, _tx_log, peers) =
        spawn_paired_multi_peers(1, 39240, &mut coord, &journal);
    let sess0 = peers[0].session;
    let oid = coord.sessions[&sess0].world_object_id.unwrap();
    let p_pos = coord.sessions[&sess0].spawn_pos;

    // 1. Deliver retail 25-byte latest_move (yaw = None) moving at sprint speed, followed by a
    //    short 33ms packet repeating the same position: measured_h_speed must not drop to 0 early.
    let step1_pos = [p_pos[0], p_pos[1], p_pos[2] + 1.2];
    coord.started_at -= std::time::Duration::from_millis(200);
    let pkt1 = ReplicationMessage::UpdateNetworkInputActions(UpdateNetworkInputActionsMsg {
        input_data: NetworkInputData {
            frame_or_timestamp: 10,
            chunks: vec![NetworkInputChunk {
                chunk_id: 0,
                bit_001: Some(vec![InputU8Sample::from_unit_f32(UA_MOVE_FORWARD as i32, 1.0)]),
                bit_002: Some(vec![InputU8Sample::from_unit_f32(UA_TURBO as i32, 1.0)]),
                ..Default::default()
            }],
        },
        latest_move: encode_retail_dayz_player_latest_move(oid, 1, 11, step1_pos),
    })
    .encode_framed()
    .unwrap();
    coord.handle_game_message(&mut input, sess0, peers[0].source, &pkt1, &journal);

    coord.started_at -= std::time::Duration::from_millis(160);
    let step2_pos = [p_pos[0], p_pos[1], p_pos[2] + 2.2];
    let pkt2 = ReplicationMessage::UpdateNetworkInputActions(UpdateNetworkInputActionsMsg {
        input_data: NetworkInputData {
            frame_or_timestamp: 11,
            chunks: vec![NetworkInputChunk {
                chunk_id: 0,
                bit_001: Some(vec![InputU8Sample::from_unit_f32(UA_MOVE_FORWARD as i32, 1.0)]),
                bit_002: Some(vec![InputU8Sample::from_unit_f32(UA_TURBO as i32, 1.0)]),
                ..Default::default()
            }],
        },
        latest_move: encode_retail_dayz_player_latest_move(oid, 1, 12, step2_pos),
    })
    .encode_framed()
    .unwrap();
    coord.handle_game_message(&mut input, sess0, peers[0].source, &pkt2, &journal);
    let speed_after_sprint = coord.sessions[&sess0].measured_h_speed;
    assert!(speed_after_sprint > 4.6, "expected rolling speed >= 4.6, got {speed_after_sprint}");

    coord.started_at -= std::time::Duration::from_millis(33);
    let pkt3_repeat = ReplicationMessage::UpdateNetworkInputActions(UpdateNetworkInputActionsMsg {
        input_data: NetworkInputData {
            frame_or_timestamp: 12,
            chunks: vec![NetworkInputChunk {
                chunk_id: 0,
                bit_001: Some(vec![InputU8Sample::from_unit_f32(UA_MOVE_FORWARD as i32, 1.0)]),
                bit_002: Some(vec![InputU8Sample::from_unit_f32(UA_TURBO as i32, 1.0)]),
                ..Default::default()
            }],
        },
        latest_move: encode_retail_dayz_player_latest_move(oid, 1, 13, step2_pos),
    })
    .encode_framed()
    .unwrap();
    coord.handle_game_message(&mut input, sess0, peers[0].source, &pkt3_repeat, &journal);
    assert!(
        coord.sessions[&sess0].measured_h_speed > 4.6,
        "intermediate repeated latest_move within <150ms window must not zero rolling speed"
    );

    // 2. Retail 25B latest_move omitted yaw -> has_authoritative_yaw == false, so punching an infected
    //    behind stale spawn_yaw=0.0 (-Z) succeeds when facing was turned client-side.
    assert!(!coord.sessions[&sess0].has_authoritative_yaw);
    coord.sessions.get_mut(&sess0).unwrap().spawn_yaw = 0.0;
    let cur_pos = coord.sessions[&sess0].spawn_pos;
    let zmb_pos = [cur_pos[0], cur_pos[1], cur_pos[2] - 1.8];
    let now_ms = coord.elapsed_ms();
    let zmb_id = coord
        .creature_ai
        .spawn_agent(CreatureKind::Infected, "ZmbM_PatrolNormal_Autumn", zmb_pos, 15.0, None)
        .unwrap();
    let zmb_net = coord
        .world_runtime
        .spawn_world_object(
            NetworkObjectSpec {
                kind: EntityKind::DayZCreature,
                shape: "ZmbM_PatrolNormal_Autumn".to_owned(),
                position: zmb_pos,
                orientation: super::stage5::yaw_to_mat3(0.0),
                scale: 1.0,
                parent_net_id: None,
                local: false,
                initial_flags: 0,
            },
            now_ms,
        )
        .unwrap();
    let zmb_oid = coord.world_runtime.registry().get(zmb_net).unwrap().object_id;
    coord.creature_ai.bind_net_id(zmb_id, zmb_net);
    coord.creature_by_object_id.insert(zmb_oid, zmb_id);
    coord.creature_by_net_id.insert(zmb_net, zmb_id);
    coord.creature_bindings.insert(zmb_id, (zmb_net, zmb_oid));

    coord.handle_melee_target_udt(
        &mut input,
        sess0,
        zmb_oid,
        Some([0.0, 0.0, 0.0]),
        12,
        0,
        peers[0].source,
        &journal,
    );
    let zmb_after = coord.creature_ai.agent(zmb_id).unwrap();
    assert!(
        zmb_after.health < 100.0,
        "retail yawless latest_move must allow melee hit against infected regardless of stale spawn_yaw"
    );
}

#[test]
fn retail_130_reconciliation_client_never_receives_backtracking_state_54_when_clamped() {
    use dayz_config::{
        admin_lists::{AccessControlLists, BeServerConfig},
        beta_config::DedicatedServerConfig,
        cli_compat::DedicatedCliArgs,
        messages_xml::MessagesConfig,
    };
    use dayz_enforce::{storage_file::AsyncFilePlayersDb, world_storage::AsyncWorldObjectStore};
    use dayz_world::{
        replication_wire::{
            InputU8Sample, NetworkInputChunk, NetworkInputData, ReplicationMessage,
            UpdateNetworkInputActionsMsg, decode_message_packet,
        },
        wire_codec::{UA_MOVE_FORWARD, UA_TURBO, encode_retail_dayz_player_latest_move},
    };

    let root = diagnostic_report_case();
    let persistence_dir = root.join("storage_1");
    let mpmissions = root.join("mpmissions");
    std::fs::create_dir_all(&persistence_dir).unwrap();
    std::fs::create_dir_all(mpmissions.join("dayzOffline.chernarusplus")).unwrap();

    let cfg = DedicatedServerConfig::from_raw_texts(
        "hostname=\"Retail 1.30 Clamp No Backtrack Test\"; maxPlayers=8; verifySignatures=0; class Missions { class DayZ { template=\"dayzOffline.chernarusplus\"; }; };",
        DedicatedCliArgs {
            persistence_dir: Some(persistence_dir.clone()),
            ..Default::default()
        },
        &mpmissions,
        "<types/>",
        FALLBACK_CHERNARUS_SPAWN_XML,
    )
    .unwrap()
    .with_ops_configs(
        MessagesConfig::default(),
        None,
        BeServerConfig::default(),
        None,
        AccessControlLists::default(),
        None,
        None,
    )
    .unwrap();

    let players_db = AsyncFilePlayersDb::open(&persistence_dir).unwrap();
    let world_store = AsyncWorldObjectStore::open(&persistence_dir).unwrap();
    let mut coord = super::stage4::Stage4Coordinator::from_dedicated_config_live(
        &cfg,
        Some(&root),
        players_db,
        world_store,
        false,
    );
    let journal = Rc::new(RefCell::new(Vec::new()));
    let (server_addr, mut input, _sp, tx_log, mut peers) =
        spawn_paired_multi_peers(1, 39260, &mut coord, &journal);
    let sess0 = peers[0].session;
    let oid = coord.sessions[&sess0].world_object_id.unwrap();
    let p_pos = coord.sessions[&sess0].spawn_pos;

    // Arm retail 25B reconciliation client via valid retail latest_move (yaw omitted).
    coord.started_at -= std::time::Duration::from_millis(200);
    let arm_pkt = ReplicationMessage::UpdateNetworkInputActions(UpdateNetworkInputActionsMsg {
        input_data: NetworkInputData {
            frame_or_timestamp: 1,
            chunks: vec![NetworkInputChunk {
                chunk_id: 0,
                bit_001: Some(vec![InputU8Sample::from_unit_f32(UA_MOVE_FORWARD as i32, 1.0)]),
                ..Default::default()
            }],
        },
        latest_move: encode_retail_dayz_player_latest_move(oid, 1, 2, [p_pos[0], p_pos[1], p_pos[2] + 0.5]),
    })
    .encode_framed()
    .unwrap();
    coord.handle_game_message(&mut input, sess0, peers[0].source, &arm_pkt, &journal);
    assert!(coord.sessions[&sess0].retail_reconciliation_client);
    coord.sessions.get_mut(&sess0).unwrap().client_sim_ready = true;
    coord.started_at -= std::time::Duration::from_millis(200);

    // Trigger a speed-clamped movement step (+15m jump while alive).
    let tx_before_clamp = tx_log.borrow().len();
    let cur = coord.sessions[&sess0].spawn_pos;
    let clamped_pkt = ReplicationMessage::UpdateNetworkInputActions(UpdateNetworkInputActionsMsg {
        input_data: NetworkInputData {
            frame_or_timestamp: 20,
            chunks: vec![NetworkInputChunk {
                chunk_id: 0,
                bit_001: Some(vec![InputU8Sample::from_unit_f32(UA_MOVE_FORWARD as i32, 1.0)]),
                bit_002: Some(vec![InputU8Sample::from_unit_f32(UA_TURBO as i32, 1.0)]),
                ..Default::default()
            }],
        },
        latest_move: encode_retail_dayz_player_latest_move(
            oid,
            1,
            21,
            [cur[0], cur[1] + 1.6, cur[2] + 15.0],
        ),
    })
    .encode_framed()
    .unwrap();
    coord.handle_game_message(&mut input, sess0, peers[0].source, &clamped_pkt, &journal);

    let mut dec = [0u8; 4096];
    let mut saw_network_movement = false;
    for (dest, wire) in &tx_log.borrow()[tx_before_clamp..] {
        if *dest != peers[0].source {
            continue;
        }
        let mut used = dec.len() as u64;
        if peers[0]
            .client
            .receive_local(server_addr, wire, &mut dec, &mut used)
            .is_ok()
            && let Ok(msgs) = decode_message_packet(&dec[24..used as usize])
        {
            for msg in msgs {
                assert!(
                    !matches!(msg, ReplicationMessage::BacktrackingStateDayZPlayer(_)),
                    "retail 1.30 client must NEVER receive BacktrackingStateDayZPlayer(54), saw {msg:?}"
                );
                if matches!(msg, ReplicationMessage::NetworkMovement(_)) {
                    saw_network_movement = true;
                }
            }
        }
    }
    assert!(
        saw_network_movement,
        "retail 1.30 client must still receive NetworkMovement(31) ACK on clamped step"
    );
}

#[test]
fn killed_infected_pumps_death_anim_for_3s_and_emits_close_combat_effects_28() {
    use dayz_config::{
        admin_lists::{AccessControlLists, BeServerConfig},
        beta_config::DedicatedServerConfig,
        cli_compat::DedicatedCliArgs,
        messages_xml::MessagesConfig,
    };
    use dayz_enforce::{storage_file::AsyncFilePlayersDb, world_storage::AsyncWorldObjectStore};
    use dayz_world::{
        creature_ai::CreatureKind,
        entity::{EntityKind, NetworkObjectSpec},
        replication_wire::{
            MSG_IMPACT_EFFECTS_28, ReplicationMessage, decode_message_packet,
        },
        wire_codec::{INFECTED_CMD_DEATH, decode_infected_update_state_with_transform},
    };

    let root = diagnostic_report_case();
    let persistence_dir = root.join("storage_1");
    let mpmissions = root.join("mpmissions");
    std::fs::create_dir_all(&persistence_dir).unwrap();
    std::fs::create_dir_all(mpmissions.join("dayzOffline.chernarusplus")).unwrap();

    let cfg = DedicatedServerConfig::from_raw_texts(
        "hostname=\"Infected Death Pump & CloseCombatEffects Test\"; maxPlayers=8; verifySignatures=0; class Missions { class DayZ { template=\"dayzOffline.chernarusplus\"; }; };",
        DedicatedCliArgs {
            persistence_dir: Some(persistence_dir.clone()),
            ..Default::default()
        },
        &mpmissions,
        "<types/>",
        FALLBACK_CHERNARUS_SPAWN_XML,
    )
    .unwrap()
    .with_ops_configs(
        MessagesConfig::default(),
        None,
        BeServerConfig::default(),
        None,
        AccessControlLists::default(),
        None,
        None,
    )
    .unwrap();

    let players_db = AsyncFilePlayersDb::open(&persistence_dir).unwrap();
    let world_store = AsyncWorldObjectStore::open(&persistence_dir).unwrap();
    let mut coord = super::stage4::Stage4Coordinator::from_dedicated_config_live(
        &cfg,
        Some(&root),
        players_db,
        world_store,
        false,
    );
    let journal = Rc::new(RefCell::new(Vec::new()));
    let (server_addr, mut input, _sp, tx_log, mut peers) =
        spawn_paired_multi_peers(1, 39280, &mut coord, &journal);
    let sess0 = peers[0].session;
    let p_pos = coord.sessions[&sess0].spawn_pos;
    let zmb_pos = [p_pos[0], p_pos[1], p_pos[2] + 1.5];
    let now_ms = coord.elapsed_ms();
    let zmb_id = coord
        .creature_ai
        .spawn_agent(CreatureKind::Infected, "ZmbM_PatrolNormal_Autumn", zmb_pos, 15.0, None)
        .unwrap();
    let zmb_net = coord
        .world_runtime
        .spawn_world_object(
            NetworkObjectSpec {
                kind: EntityKind::DayZCreature,
                shape: "ZmbM_PatrolNormal_Autumn".to_owned(),
                position: zmb_pos,
                orientation: super::stage5::yaw_to_mat3(0.0),
                scale: 1.0,
                parent_net_id: None,
                local: false,
                initial_flags: 0,
            },
            now_ms,
        )
        .unwrap();
    let zmb_oid = coord.world_runtime.registry().get(zmb_net).unwrap().object_id;
    coord.creature_ai.bind_net_id(zmb_id, zmb_net);
    coord.creature_by_object_id.insert(zmb_oid, zmb_id);
    coord.creature_by_net_id.insert(zmb_net, zmb_id);
    coord.creature_bindings.insert(zmb_id, (zmb_net, zmb_oid));
    // Put infected inside peer bubble and weaken it so a single head punch kills it.
    coord.force_replication_refresh = true;
    coord.tick_world(&mut input, 100, &journal);
    let _ = coord.creature_ai.apply_localized_damage(zmb_id, 92.0, None, false);

    let tx_before_kill = tx_log.borrow().len();
    coord.handle_melee_target_udt(
        &mut input,
        sess0,
        zmb_oid,
        Some([zmb_pos[0], zmb_pos[1] + 1.55, zmb_pos[2]]),
        12, // Head (2.5x)
        1,  // Heavy punch
        peers[0].source,
        &journal,
    );
    assert_eq!(coord.kills_recorded, 1);

    let mut dec = [0u8; 4096];
    let mut saw_close_combat_28 = false;
    let mut saw_death_cmd = false;
    for (dest, wire) in &tx_log.borrow()[tx_before_kill..] {
        if *dest != peers[0].source {
            continue;
        }
        let mut used = dec.len() as u64;
        if peers[0]
            .client
            .receive_local(server_addr, wire, &mut dec, &mut used)
            .is_ok()
            && let Ok(msgs) = decode_message_packet(&dec[24..used as usize])
        {
            for msg in msgs {
                if let ReplicationMessage::ImpactEffects(imp) = &msg
                    && imp.msg_type == MSG_IMPACT_EFFECTS_28
                    && imp.direct_hit_oid == zmb_oid
                {
                    assert_eq!(imp.ammo_type, "MeleeFist_Heavy");
                    assert_eq!(imp.surface, "Hit_MeatBones");
                    saw_close_combat_28 = true;
                }
                if let ReplicationMessage::UpdateDayZCreatureAIIncremental(inc) = &msg
                    && inc.object_id == zmb_oid
                    && let Some(ref st) = inc.update_state
                    && let Ok((state, _, _)) = decode_infected_update_state_with_transform(st)
                    && let Some(cmd) = state.commands.iter().find(|c| c.command_id == INFECTED_CMD_DEATH)
                {
                    assert_eq!(cmd.int_param, 0);
                    saw_death_cmd = true;
                }
            }
        }
    }
    assert!(saw_close_combat_28, "attacker must receive CloseCombatEffects(28) on melee hit");
    assert!(saw_death_cmd, "killed infected must emit INFECTED_CMD_DEATH with int_param=0");

    // Step AI within the 3s death animation window -> continues pumping 20Hz AnimNetSync chunks.
    coord.started_at -= std::time::Duration::from_millis(50);
    let tx_mid_death = tx_log.borrow().len();
    let mid_now = coord.elapsed_ms();
    coord.step_creature_ai(&mut input, mid_now, 0.05, &journal);
    let mut saw_death_pump = false;
    for (dest, wire) in &tx_log.borrow()[tx_mid_death..] {
        if *dest != peers[0].source {
            continue;
        }
        let mut used = dec.len() as u64;
        if peers[0]
            .client
            .receive_local(server_addr, wire, &mut dec, &mut used)
            .is_ok()
            && let Ok(msgs) = decode_message_packet(&dec[24..used as usize])
        {
            for msg in msgs {
                if let ReplicationMessage::UpdateDayZCreatureAIIncremental(inc) = &msg
                    && inc.object_id == zmb_oid
                    && let Some(ref st) = inc.update_state
                    && let Ok((state, _, _)) = decode_infected_update_state_with_transform(st)
                {
                    assert_eq!(state.movement_speed, 0.0);
                    assert!(state.commands.is_empty());
                    saw_death_pump = true;
                }
            }
        }
    }
    assert!(saw_death_pump, "dead infected must keep pumping UpdateDayZCreatureAIIncremental(58) during 3s window");

    // Advance past the 3s window -> pumping stops cleanly.
    coord.started_at -= std::time::Duration::from_millis(3_200);
    let tx_after_death = tx_log.borrow().len();
    let after_now = coord.elapsed_ms();
    coord.step_creature_ai(&mut input, after_now, 0.05, &journal);
    for (dest, wire) in &tx_log.borrow()[tx_after_death..] {
        if *dest != peers[0].source {
            continue;
        }
        let mut used = dec.len() as u64;
        if peers[0]
            .client
            .receive_local(server_addr, wire, &mut dec, &mut used)
            .is_ok()
            && let Ok(msgs) = decode_message_packet(&dec[24..used as usize])
        {
            for msg in msgs {
                if let ReplicationMessage::UpdateDayZCreatureAIIncremental(inc) = &msg {
                    assert_ne!(inc.object_id, zmb_oid, "dead infected must stop pumping after 3s window");
                }
            }
        }
    }
}

#[test]
fn hand_event_drop_action_drop_and_throw_sync_ground_and_stamina_recovers_after_melee() {
    use dayz_config::{
        admin_lists::{AccessControlLists, BeServerConfig},
        beta_config::DedicatedServerConfig,
        cli_compat::DedicatedCliArgs,
        messages_xml::MessagesConfig,
    };
    use dayz_enforce::{storage_file::AsyncFilePlayersDb, world_storage::AsyncWorldObjectStore};
    use dayz_world::{
        creature_ai::CreatureKind,
        entity::{EntityKind, NetworkObjectSpec},
        replication_wire::{
            INPUT_UDT_INVENTORY, INPUT_UDT_STANDARD_ACTION_START, NetworkInputChunk,
            NetworkInputData, ReplicationMessage, SJ_INVENTORY, UpdateNetworkInputActionsMsg,
            decode_message_packet,
        },
        wire_codec::{CreateLocation, ParamsReader, ParamsWriter},
    };

    let root = diagnostic_report_case();
    let persistence_dir = root.join("storage_1");
    let mpmissions = root.join("mpmissions");
    std::fs::create_dir_all(&persistence_dir).unwrap();
    std::fs::create_dir_all(mpmissions.join("dayzOffline.chernarusplus")).unwrap();

    let cfg = DedicatedServerConfig::from_raw_texts(
        "hostname=\"Drop Throw Stamina Test\"; maxPlayers=8; verifySignatures=0; class Missions { class DayZ { template=\"dayzOffline.chernarusplus\"; }; };",
        DedicatedCliArgs {
            persistence_dir: Some(persistence_dir.clone()),
            ..Default::default()
        },
        &mpmissions,
        "<types/>",
        FALLBACK_CHERNARUS_SPAWN_XML,
    )
    .unwrap()
    .with_ops_configs(
        MessagesConfig::default(),
        None,
        BeServerConfig::default(),
        None,
        AccessControlLists::default(),
        None,
        None,
    )
    .unwrap();

    let players_db = AsyncFilePlayersDb::open(&persistence_dir).unwrap();
    let world_store = AsyncWorldObjectStore::open(&persistence_dir).unwrap();
    let mut coord = super::stage4::Stage4Coordinator::from_dedicated_config_live(
        &cfg,
        Some(&root),
        players_db,
        world_store,
        false,
    );
    let journal = Rc::new(RefCell::new(Vec::new()));
    let (server_addr, mut input, _sp, tx_log, mut peers) =
        spawn_paired_multi_peers(1, 39300, &mut coord, &journal);
    let sess0 = peers[0].session;
    let p_net = coord.sessions[&sess0].world_net_id.unwrap();
    let p_oid = coord.sessions[&sess0].world_object_id.unwrap();
    let p_pos = [13102.389, 7.216344, 10502.396];
    coord.sessions.get_mut(&sess0).unwrap().spawn_pos = p_pos;
    {
        let pos = &mut coord
            .enforce_mission
            .player_sim_mut(&peers[0].uid)
            .unwrap()
            .position;
        pos.x = p_pos[0];
        pos.y = p_pos[1];
        pos.z = p_pos[2];
    }

    // Spawn an Apple directly in the player's hands on an elevated floor (y=7.216).
    let now_ms = coord.elapsed_ms();
    let item_net = coord
        .world_runtime
        .spawn_world_object(
            NetworkObjectSpec {
                kind: EntityKind::Item,
                shape: "Apple".to_owned(),
                position: p_pos,
                orientation: super::stage5::yaw_to_mat3(0.0),
                scale: 1.0,
                parent_net_id: Some(p_net),
                local: false,
                initial_flags: 0,
            },
            now_ms,
        )
        .unwrap();
    let item_oid = coord.world_runtime.registry().get(item_net).unwrap().object_id;
    coord
        .world_runtime
        .set_item_location(item_net, CreateLocation::Hands { parent_net_id: p_oid });
    coord.session_hands_item.insert(sess0, item_oid);
    coord.force_replication_refresh = true;
    coord.tick_world(&mut input, 100, &journal);

    // 1. HandEventDrop(3) with client-style m_IsSet=false and m_Dst=UNKNOWN -> sets Ground at player elevation + SJ_INVENTORY(5) m_IsSet=true.
    let mut pw_drop = ParamsWriter::new();
    pw_drop.write_int(INPUT_UDT_INVENTORY);
    pw_drop.write_int(2); // HAND_EVENT
    pw_drop.write_int(3); // DROP
    pw_drop.write_network_id(p_oid);
    pw_drop.write_bool(true);
    pw_drop.write_int(4); // HANDS
    pw_drop.write_network_id(p_oid);
    pw_drop.write_network_id(item_oid);
    pw_drop.write_int(-1); // anim_id
    pw_drop.write_bool(true); // m_CanPerformDrop
    pw_drop.write_bool(false); // m_IsSet
    pw_drop.write_bool(true); // dst present
    pw_drop.write_int(0); // UNKNOWN
    let drop_pkt = ReplicationMessage::UpdateNetworkInputActions(UpdateNetworkInputActionsMsg {
        input_data: NetworkInputData {
            frame_or_timestamp: 10,
            chunks: vec![NetworkInputChunk {
                chunk_id: 0,
                bit_010: Some(vec![pw_drop.into_bytes()]),
                ..Default::default()
            }],
        },
        latest_move: Vec::new(),
    })
    .encode_framed()
    .unwrap();
    let tx_before_drop = tx_log.borrow().len();
    coord.handle_game_message(&mut input, sess0, peers[0].source, &drop_pkt, &journal);
    assert!(
        coord.session_hands_item.get(&sess0).is_none(),
        "HandEventDrop must clear session_hands_item"
    );
    match coord.world_runtime.item_location(item_net) {
        Some(CreateLocation::Ground { position, .. }) => {
            assert!((position[1] - p_pos[1]).abs() < 0.05, "drop must stay on railcar/floor elevation");
        }
        other => panic!("expected Ground location after HandEventDrop, got {other:?}"),
    }

    let mut dec = [0u8; 4096];
    let mut saw_completed_drop_sj = false;
    for (dest, wire) in &tx_log.borrow()[tx_before_drop..] {
        if *dest != peers[0].source {
            continue;
        }
        let mut used = dec.len() as u64;
        if peers[0]
            .client
            .receive_local(server_addr, wire, &mut dec, &mut used)
            .is_ok()
            && let Ok(msgs) = decode_message_packet(&dec[24..used as usize])
        {
            for msg in msgs {
                if let ReplicationMessage::SyncJuncture(sj) = msg
                    && sj.juncture_id == SJ_INVENTORY
                {
                    let mut pr = ParamsReader::new(&sj.params);
                    let _udt = pr.read_int().unwrap();
                    let _cmd = pr.read_int().unwrap();
                    let ev = pr.read_int().unwrap();
                    let _pl = pr.read_network_id().unwrap();
                    let _has_src = pr.read_bool().unwrap();
                    let _src_ty = pr.read_int().unwrap();
                    let _sp = pr.read_network_id().unwrap();
                    let _si = pr.read_network_id().unwrap();
                    let _anim = pr.read_int().unwrap();
                    let can_drop = pr.read_bool().unwrap();
                    let is_set = pr.read_bool().unwrap();
                    let dst_present = pr.read_bool().unwrap();
                    let dst_ty = pr.read_int().unwrap();
                    assert_eq!(ev, 3);
                    assert!(can_drop && is_set && dst_present && dst_ty == 1);
                    saw_completed_drop_sj = true;
                }
            }
        }
    }
    assert!(saw_completed_drop_sj, "expected SJ_INVENTORY(5) HandEventDrop with m_IsSet=true & Ground dst");

    // 2. ActionDropItem (action_id = 49) G-key -> clears hands & emits SJ_INVENTORY(5) HandEventDrop.
    coord
        .world_runtime
        .move_inventory_item(item_net, CreateLocation::Hands { parent_net_id: p_oid }, now_ms + 10)
        .unwrap();
    coord.session_hands_item.insert(sess0, item_oid);
    let mut pw_g = ParamsWriter::new();
    pw_g.write_int(INPUT_UDT_STANDARD_ACTION_START);
    pw_g.write_int(49); // ActionDropItem
    pw_g.write_bool(false); // no target
    pw_g.write_bool(false); // no ack
    let g_pkt = ReplicationMessage::UpdateNetworkInputActions(UpdateNetworkInputActionsMsg {
        input_data: NetworkInputData {
            frame_or_timestamp: 20,
            chunks: vec![NetworkInputChunk {
                chunk_id: 0,
                bit_010: Some(vec![pw_g.into_bytes()]),
                ..Default::default()
            }],
        },
        latest_move: Vec::new(),
    })
    .encode_framed()
    .unwrap();
    let tx_before_g = tx_log.borrow().len();
    coord.handle_game_message(&mut input, sess0, peers[0].source, &g_pkt, &journal);
    assert!(coord.session_hands_item.get(&sess0).is_none());
    let mut saw_g_sj = false;
    for (dest, wire) in &tx_log.borrow()[tx_before_g..] {
        if *dest != peers[0].source {
            continue;
        }
        let mut used = dec.len() as u64;
        if peers[0]
            .client
            .receive_local(server_addr, wire, &mut dec, &mut used)
            .is_ok()
            && let Ok(msgs) = decode_message_packet(&dec[24..used as usize])
        {
            for msg in msgs {
                if let ReplicationMessage::SyncJuncture(sj) = msg
                    && sj.juncture_id == SJ_INVENTORY
                {
                    saw_g_sj = true;
                }
            }
        }
    }
    assert!(saw_g_sj, "ActionDropItem(49) must emit SJ_INVENTORY(5) HandEventDrop");

    // 3. HandEventThrow(4) with non-optional Ground dst + m_Force -> creates active Toss and echoes SJ_INVENTORY(5).
    coord
        .world_runtime
        .move_inventory_item(item_net, CreateLocation::Hands { parent_net_id: p_oid }, now_ms + 20)
        .unwrap();
    coord.session_hands_item.insert(sess0, item_oid);
    let mut pw_throw = ParamsWriter::new();
    pw_throw.write_int(INPUT_UDT_INVENTORY);
    pw_throw.write_int(2); // HAND_EVENT
    pw_throw.write_int(4); // THROW
    pw_throw.write_network_id(p_oid);
    pw_throw.write_bool(true);
    pw_throw.write_int(4); // HANDS
    pw_throw.write_network_id(p_oid);
    pw_throw.write_network_id(item_oid);
    pw_throw.write_int(0); // anim_id
    pw_throw.write_int(1); // non-optional GROUND
    pw_throw.write_network_id(item_oid);
    pw_throw.write_script_vec3([p_pos[0], p_pos[1] + 1.35, p_pos[2]]).unwrap();
    pw_throw.write_script_float4([0.0, 0.0, 0.0, 1.0]).unwrap();
    pw_throw.write_float(0.0).unwrap(); // m_Force.x
    pw_throw.write_float(4.0).unwrap(); // m_Force.y
    pw_throw.write_float(12.0).unwrap(); // m_Force.z
    let throw_pkt = ReplicationMessage::UpdateNetworkInputActions(UpdateNetworkInputActionsMsg {
        input_data: NetworkInputData {
            frame_or_timestamp: 30,
            chunks: vec![NetworkInputChunk {
                chunk_id: 0,
                bit_010: Some(vec![pw_throw.into_bytes()]),
                ..Default::default()
            }],
        },
        latest_move: Vec::new(),
    })
    .encode_framed()
    .unwrap();
    coord.handle_game_message(&mut input, sess0, peers[0].source, &throw_pkt, &journal);
    assert!(coord.session_hands_item.get(&sess0).is_none());
    assert!(coord.throws.contains_key(&item_net), "HandEventThrow(4) must spawn active Toss trajectory");

    // 3b. SYNC_MOVE cargo -> Ground (e.g. dragging Pear out of shirt onto ground) with retail 0x83 + 0x84 tags.
    let mut pw_pear = ParamsWriter::new();
    pw_pear.write_int(INPUT_UDT_INVENTORY);
    pw_pear.write_int(1); // SYNC_MOVE
    pw_pear.write_int(3); // CARGO
    pw_pear.write_network_id(p_oid);
    pw_pear.write_network_id(item_oid);
    pw_pear.write_int(0);
    pw_pear.write_int(0);
    pw_pear.write_int(0);
    pw_pear.write_bool(false);
    pw_pear.write_int(1); // GROUND
    pw_pear.write_network_id(item_oid);
    pw_pear.write_script_vec3([p_pos[0] + 0.25, p_pos[1], p_pos[2] + 0.15]).unwrap();
    pw_pear.write_script_float4([0.0, 0.0, 0.0, 1.0]).unwrap();
    coord
        .world_runtime
        .move_inventory_item(
            item_net,
            CreateLocation::Cargo {
                parent_net_id: p_oid,
                cargo_idx: 0,
                row: 0,
                col: 0,
                flip: false,
            },
            now_ms + 25,
        )
        .unwrap();
    let sync_pkt = ReplicationMessage::UpdateNetworkInputActions(UpdateNetworkInputActionsMsg {
        input_data: NetworkInputData {
            frame_or_timestamp: 35,
            chunks: vec![NetworkInputChunk {
                chunk_id: 0,
                bit_010: Some(vec![pw_pear.into_bytes()]),
                ..Default::default()
            }],
        },
        latest_move: Vec::new(),
    })
    .encode_framed()
    .unwrap();
    coord.handle_game_message(&mut input, sess0, peers[0].source, &sync_pkt, &journal);
    assert!(
        matches!(
            coord.world_runtime.item_location(item_net),
            Some(CreateLocation::Ground { .. })
        ),
        "SYNC_MOVE cargo->ground must drop item to Ground"
    );

    // 4. Punching an infected must NEVER lock stance raised and stall stamina recovery at 0.
    let zmb_pos = [p_pos[0], p_pos[1], p_pos[2] + 1.4];
    let zmb_id = coord
        .creature_ai
        .spawn_agent(CreatureKind::Infected, "ZmbM_PatrolNormal_Autumn", zmb_pos, 15.0, None)
        .unwrap();
    let zmb_net = coord
        .world_runtime
        .spawn_world_object(
            NetworkObjectSpec {
                kind: EntityKind::DayZCreature,
                shape: "ZmbM_PatrolNormal_Autumn".to_owned(),
                position: zmb_pos,
                orientation: super::stage5::yaw_to_mat3(0.0),
                scale: 1.0,
                parent_net_id: None,
                local: false,
                initial_flags: 0,
            },
            now_ms + 30,
        )
        .unwrap();
    let zmb_oid = coord.world_runtime.registry().get(zmb_net).unwrap().object_id;
    coord.creature_ai.bind_net_id(zmb_id, zmb_net);
    coord.creature_by_object_id.insert(zmb_oid, zmb_id);
    coord.creature_by_net_id.insert(zmb_net, zmb_id);
    coord.creature_bindings.insert(zmb_id, (zmb_net, zmb_oid));

    coord.session_stamina.get_mut(&sess0).unwrap().stamina = 10.0;
    coord.handle_melee_target_udt(
        &mut input,
        sess0,
        zmb_oid,
        Some([zmb_pos[0], zmb_pos[1] + 1.4, zmb_pos[2]]),
        13,
        1, // Heavy punch drains stamina to 0
        peers[0].source,
        &journal,
    );
    assert_eq!(coord.session_stamina[&sess0].stamina, 0.0);
    // Step survival past recovery cooldown -> stamina must recover above 0!
    for _ in 0..4 {
        coord.step_survival(&mut input, now_ms + 500, 1.0, &journal);
    }
    assert!(
        coord.session_stamina[&sess0].stamina > 20.0,
        "stamina must recover after melee fight instead of staying stuck at 0: {}",
        coord.session_stamina[&sess0].stamina
    );

    // 5. ActionDropItemSimple (50) must NOT emit a colliding synthetic SJ_INVENTORY(5).
    let rod_net = coord
        .world_runtime
        .spawn_world_object(
            NetworkObjectSpec {
                kind: EntityKind::Item,
                shape: "FishingRod".to_owned(),
                position: p_pos,
                orientation: super::stage5::yaw_to_mat3(0.0),
                scale: 1.0,
                parent_net_id: Some(p_net),
                local: false,
                initial_flags: 0,
            },
            now_ms + 40,
        )
        .unwrap();
    let rod_oid = coord.world_runtime.registry().get(rod_net).unwrap().object_id;
    coord
        .world_runtime
        .move_inventory_item(rod_net, CreateLocation::Hands { parent_net_id: p_oid }, now_ms + 45)
        .unwrap();
    coord.session_hands_item.insert(sess0, rod_oid);
    let mut pw_simple_drop = ParamsWriter::new();
    pw_simple_drop.write_int(INPUT_UDT_STANDARD_ACTION_START);
    pw_simple_drop.write_int(50); // ActionDropItemSimple
    pw_simple_drop.write_bool(false);
    pw_simple_drop.write_bool(false);
    let tx_before_simple = tx_log.borrow().len();
    coord.dispatch_client_udt_entry(
        &mut input,
        sess0,
        &pw_simple_drop.into_bytes(),
        peers[0].source,
        &journal,
    );
    let mut saw_simple_sj = false;
    for (dest, wire) in &tx_log.borrow()[tx_before_simple..] {
        if *dest != peers[0].source {
            continue;
        }
        let mut used = dec.len() as u64;
        if peers[0]
            .client
            .receive_local(server_addr, wire, &mut dec, &mut used)
            .is_ok()
            && let Ok(msgs) = decode_message_packet(&dec[24..used as usize])
        {
            for msg in msgs {
                if let ReplicationMessage::SyncJuncture(sj) = msg
                    && sj.juncture_id == SJ_INVENTORY
                {
                    saw_simple_sj = true;
                }
            }
        }
    }
    assert!(
        !saw_simple_sj,
        "ActionDropItemSimple(50) must defer to retail UDT(8) HandEventDrop instead of emitting duplicate SJ_INVENTORY(5)"
    );
    // And ActionDropItem(49) without session_hands_item still drops via CreateLocation::Hands scan fallback.
    coord.session_hands_item.remove(&sess0);
    let mut pw_fallback_drop = ParamsWriter::new();
    pw_fallback_drop.write_int(INPUT_UDT_STANDARD_ACTION_START);
    pw_fallback_drop.write_int(49); // ActionDropItem
    pw_fallback_drop.write_bool(false);
    pw_fallback_drop.write_bool(false);
    coord.dispatch_client_udt_entry(
        &mut input,
        sess0,
        &pw_fallback_drop.into_bytes(),
        peers[0].source,
        &journal,
    );
    assert!(
        matches!(
            coord.world_runtime.item_location(rod_net),
            Some(CreateLocation::Ground { .. })
        ),
        "ActionDropItem(49) fallback must drop FishingRod to Ground"
    );

    // 6. ActionOpenBarrel(259) / ActionCloseBarrel(260) sync UpdateEntityAiIncremental bits.
    let barrel_net = coord
        .world_runtime
        .spawn_world_object(
            NetworkObjectSpec {
                kind: EntityKind::Item,
                shape: "Barrel_Red".to_owned(),
                position: [p_pos[0] + 1.2, p_pos[1], p_pos[2]],
                orientation: super::stage5::yaw_to_mat3(0.0),
                scale: 1.0,
                parent_net_id: None,
                local: false,
                initial_flags: 0,
            },
            now_ms + 50,
        )
        .unwrap();
    let barrel_oid = coord.world_runtime.registry().get(barrel_net).unwrap().object_id;
    let p0_src = peers[0].source;
    let send_barrel_action = |coord: &mut super::stage4::Stage4Coordinator,
                              input: &mut ServerInputRuntime<_, _, _, _>,
                              action_id: i32,
                              ack: i32| {
        let mut pw = ParamsWriter::new();
        pw.write_int(INPUT_UDT_STANDARD_ACTION_START);
        pw.write_int(action_id);
        pw.write_network_id(barrel_oid);
        pw.write_network_id(0);
        pw.write_int(-1);
        pw.write_vec3([p_pos[0] + 1.2, p_pos[1] + 0.5, p_pos[2]]).unwrap();
        pw.write_int(ack);
        coord.dispatch_client_udt_entry(input, sess0, &pw.into_bytes(), p0_src, &journal);
    };
    let tx_before_open = tx_log.borrow().len();
    send_barrel_action(&mut coord, &mut input, 259, 100);
    assert!(coord.open_barrels.contains(&barrel_net));
    let expected_open = dayz_world::encode_barrel_script_sync(true, false);
    let mut saw_open_sync = false;
    for (dest, wire) in &tx_log.borrow()[tx_before_open..] {
        if *dest != peers[0].source {
            continue;
        }
        let mut used = dec.len() as u64;
        if peers[0]
            .client
            .receive_local(server_addr, wire, &mut dec, &mut used)
            .is_ok()
            && let Ok(msgs) = decode_message_packet(&dec[24..used as usize])
        {
            for msg in msgs {
                if let ReplicationMessage::UpdateEntityAiIncremental(u) = msg
                    && u.object_id == barrel_oid
                    && u.script_synchronization.as_deref() == Some(expected_open.as_slice())
                {
                    saw_open_sync = true;
                }
            }
        }
    }
    assert!(saw_open_sync, "ActionOpenBarrel(259) must emit UpdateEntityAiIncremental script sync");
    send_barrel_action(&mut coord, &mut input, 260, 101);
    assert!(!coord.open_barrels.contains(&barrel_net));

    // 7. constrain_step recovers after 4 consecutive smooth steps across a static collider mismatch,
    // while still blocking large teleport jumps.
    let base_pos = coord.sessions[&sess0].spawn_pos;
    coord.static_building_colliders = dayz_world::StaticBuildingColliderIndex::from_solid_boxes(vec![
        dayz_world::StaticBuildingCollider {
            building_oid: 991,
            min: [base_pos[0] - 5.0, base_pos[1] - 1.0, base_pos[2] + 0.55],
            max: [base_pos[0] + 5.0, base_pos[1] + 4.0, base_pos[2] + 5.0],
        },
    ]);
    let s1 = [base_pos[0], base_pos[1], base_pos[2] + 0.7];
    let s2 = [base_pos[0], base_pos[1], base_pos[2] + 1.05];
    let s3 = [base_pos[0], base_pos[1], base_pos[2] + 1.4];
    let s4 = [base_pos[0], base_pos[1], base_pos[2] + 1.75];
    let big_jump = [base_pos[0], base_pos[1], base_pos[2] + 20.0];
    assert_eq!(coord.constrain_step(sess0, s1, 0.05), base_pos);
    assert_eq!(coord.sessions[&sess0].collider_clamp_streak, 1);
    assert_eq!(coord.constrain_step(sess0, s2, 0.05), base_pos);
    assert_eq!(coord.sessions[&sess0].collider_clamp_streak, 2);
    // Teleport jump mid-streak must NOT inherit smooth streak.
    assert_eq!(coord.constrain_step(sess0, big_jump, 0.05), base_pos);
    assert_eq!(coord.sessions[&sess0].collider_clamp_streak, 1);
    coord.sessions.get_mut(&sess0).unwrap().collider_clamp_streak = 0;
    coord.sessions.get_mut(&sess0).unwrap().last_client_pos = None;
    assert_eq!(coord.constrain_step(sess0, s1, 0.05), base_pos);
    assert_eq!(coord.constrain_step(sess0, s2, 0.05), base_pos);
    assert_eq!(coord.constrain_step(sess0, s3, 0.05), base_pos);
    assert_eq!(coord.sessions[&sess0].collider_clamp_streak, 3);
    assert_eq!(coord.constrain_step(sess0, s4, 0.05), s4);
    assert_eq!(coord.sessions[&sess0].collider_clamp_streak, 0);
    assert_eq!(coord.sessions[&sess0].last_client_pos, None);
}

#[test]
fn phase1_wiring_max_ping_rcon_phase_c_corpses_persistence_and_incapacitated_gating() {
    use dayz_config::{
        admin_lists::{AccessControlLists, BeServerConfig},
        beta_config::DedicatedServerConfig,
        cli_compat::DedicatedCliArgs,
        messages_xml::MessagesConfig,
    };
    use dayz_enforce::{
        storage_file::AsyncFilePlayersDb,
        world_storage::{AsyncWorldObjectStore, WorldObjectKind},
    };
    use dayz_pbo::{
        bisign::{BikeyAllowlist, BikeyMetadata},
        catalog::{PboCatalog, PboScanConfig},
        session_verifier::{PboSessionState, PboSessionVerdict, PboVerifierStep},
        verify::{PboVerificationEngine, PboVerificationPolicy, SignatureVerificationLevel},
    };
    use dayz_session::rcon::{BeRconCommand, BeRconConfig, BeRconServer};
    use dayz_world::{
        entity::{EntityKind, NetworkObjectSpec},
        replication_wire::{
            INPUT_UDT_INVENTORY, ReplicationMessage, SJ_INVENTORY_FAILURE, decode_message_packet,
        },
        wire_codec::ParamsWriter,
    };
    use std::net::{IpAddr, Ipv4Addr, SocketAddr};

    let root = diagnostic_report_case();
    let persistence_dir = root.join("storage_1");
    let mpmissions = root.join("mpmissions");
    std::fs::create_dir_all(&persistence_dir).unwrap();
    std::fs::create_dir_all(mpmissions.join("dayzOffline.chernarusplus")).unwrap();

    let be_cfg = BeServerConfig::parse_str(
        "RConPassword Phase1Pass\nRConPort 29501\nRConIP 127.0.0.1\nMaxPing 50\nRestrictRCon 1\n",
    )
    .unwrap();
    assert_eq!(be_cfg.max_ping, Some(50));
    assert!(be_cfg.restrict_rcon);
    let mut rcon_cfg = BeRconConfig::new("Phase1Pass");
    if be_cfg.restrict_rcon {
        rcon_cfg.allowed_ips.push(IpAddr::V4(Ipv4Addr::LOCALHOST));
    }
    let rcon_srv = BeRconServer::new(rcon_cfg);
    assert!(rcon_srv.is_ip_allowed(&SocketAddr::from((Ipv4Addr::LOCALHOST, 50000))));
    assert!(!rcon_srv.is_ip_allowed(&SocketAddr::from((Ipv4Addr::new(10, 0, 0, 5), 50000))));

    let cfg = DedicatedServerConfig::from_raw_texts(
        "hostname=\"Phase1 Wiring Test\"; maxPlayers=8; verifySignatures=0; class Missions { class DayZ { template=\"dayzOffline.chernarusplus\"; }; };",
        DedicatedCliArgs {
            persistence_dir: Some(persistence_dir.clone()),
            ..Default::default()
        },
        &mpmissions,
        "<types/>",
        FALLBACK_CHERNARUS_SPAWN_XML,
    )
    .unwrap()
    .with_ops_configs(
        MessagesConfig::default(),
        None,
        be_cfg,
        None,
        AccessControlLists::default(),
        None,
        None,
    )
    .unwrap();

    let players_db = AsyncFilePlayersDb::open(&persistence_dir).unwrap();
    let world_store = AsyncWorldObjectStore::open(&persistence_dir).unwrap();
    let mut coord = super::stage4::Stage4Coordinator::from_dedicated_config_live(
        &cfg,
        Some(&root),
        players_db,
        world_store,
        false,
    );
    coord.max_ping_ms = 50;

    let journal = Rc::new(RefCell::new(Vec::new()));
    let (server_addr, mut input, _sp, tx_log, mut peers) =
        spawn_paired_multi_peers(2, 37600, &mut coord, &journal);
    let mut dec = vec![0u8; 8192];

    let sess0 = peers[0].session;
    let uid0 = peers[0].uid.clone();
    let p0_nid = coord.sessions[&sess0].world_net_id.unwrap();
    let _p0_oid = coord.sessions[&sess0].world_object_id.unwrap();
    let p0_pos = coord.sessions[&sess0].spawn_pos;

    // 1. Incapacitated gating: while unconscious, DecodedUdt::Inventory emits SJ_INVENTORY_FAILURE(26).
    let crate_nid = coord
        .world_runtime
        .spawn_world_object(
            NetworkObjectSpec {
                kind: EntityKind::Item,
                shape: "WoodenCrate".to_owned(),
                position: [p0_pos[0] + 1.0, p0_pos[1], p0_pos[2]],
                ..Default::default()
            },
            coord.elapsed_ms(),
        )
        .unwrap();
    let crate_oid = coord.world_runtime.registry().get(crate_nid).unwrap().object_id;
    let rag_nid = coord
        .world_runtime
        .spawn_world_object(
            NetworkObjectSpec {
                kind: EntityKind::Item,
                shape: "Rag".to_owned(),
                position: p0_pos,
                ..Default::default()
            },
            coord.elapsed_ms(),
        )
        .unwrap();
    let rag_oid = coord.world_runtime.registry().get(rag_nid).unwrap().object_id;

    let mut inv_pw = ParamsWriter::with_capacity(64);
    inv_pw.write_int(INPUT_UDT_INVENTORY);
    inv_pw.write_int(1); // SYNC_MOVE
    inv_pw.write_int(1); // Ground
    inv_pw.write_network_id(rag_oid);
    inv_pw.write_vec3(p0_pos).unwrap();
    inv_pw.write_float(0.0).unwrap();
    inv_pw.write_float(0.0).unwrap();
    inv_pw.write_float(0.0).unwrap();
    inv_pw.write_float(1.0).unwrap();
    inv_pw.write_int(3); // Cargo into WoodenCrate
    inv_pw.write_network_id(crate_oid);
    inv_pw.write_network_id(rag_oid);
    inv_pw.write_int(0);
    inv_pw.write_int(0);
    inv_pw.write_int(0);
    inv_pw.write_bool(false);
    let inv_bytes = inv_pw.into_bytes();

    coord.enforce_mission.player_sim_mut(&uid0).unwrap().is_unconscious = true;
    let tx_before_uncon = tx_log.borrow().len();
    let denials_before = coord.combat_anticheat_denials;
    coord.dispatch_client_udt_entry(&mut input, sess0, &inv_bytes, peers[0].source, &journal);
    assert!(coord.combat_anticheat_denials > denials_before);
    let mut saw_fail = false;
    for (dest, wire) in &tx_log.borrow()[tx_before_uncon..] {
        if *dest != peers[0].source {
            continue;
        }
        let mut used = dec.len() as u64;
        if peers[0]
            .client
            .receive_local(server_addr, wire, &mut dec, &mut used)
            .is_ok()
            && let Ok(msgs) = decode_message_packet(&dec[24..used as usize])
        {
            for m in msgs {
                if let ReplicationMessage::SyncJuncture(sj) = m
                    && sj.juncture_id == SJ_INVENTORY_FAILURE
                {
                    saw_fail = true;
                }
            }
        }
    }
    assert!(saw_fail, "incapacitated player must receive SJ_INVENTORY_FAILURE(26)");

    // 2. Wake up -> container move persists WoodenCrate into world_store.
    coord.enforce_mission.player_sim_mut(&uid0).unwrap().is_unconscious = false;
    coord.dispatch_client_udt_entry(&mut input, sess0, &inv_bytes, peers[0].source, &journal);
    assert_eq!(
        coord.world_runtime.registry().get(rag_nid).unwrap().parent_net_id,
        Some(crate_nid)
    );
    let stored_crate = coord.world_store.as_ref().unwrap().get(crate_oid).unwrap();
    assert_eq!(stored_crate.kind, WorldObjectKind::StashContainer);

    // 3. Dead corpse preservation on respawn and disconnect.
    let sim0 = coord.enforce_mission.player_sim_mut(&uid0).unwrap();
    sim0.vitals.health = 0.0;
    let respawn_wire = ReplicationMessage::RequestRespawn.encode_framed().unwrap();
    coord.handle_game_message(&mut input, sess0, peers[0].source, &respawn_wire, &journal);
    assert!(
        coord.dead_player_corpses.iter().any(|(nid, _)| *nid == p0_nid),
        "respawn of dead player must detach old body into dead_player_corpses"
    );
    assert!(
        coord.world_runtime.registry().get(p0_nid).is_some(),
        "detached corpse must remain lootable in world_runtime"
    );

    let sess1 = peers[1].session;
    let uid1 = peers[1].uid.clone();
    let p1_nid = coord.sessions[&sess1].world_net_id.unwrap();
    let sim1 = coord.enforce_mission.player_sim_mut(&uid1).unwrap();
    sim1.vitals.health = 0.0;
    coord.on_session_disconnected(sess1);
    assert!(
        coord.dead_player_corpses.iter().any(|(nid, _)| *nid == p1_nid),
        "disconnect of dead player must detach body into dead_player_corpses"
    );
    assert!(coord.world_runtime.registry().get(p1_nid).is_some());

    // 4. RCon `Players` reports live `ping_ms` and `maxPing` kicks sustained high ping after 30s grace.
    coord.sessions.get_mut(&sess0).unwrap().ping_ms = 120;
    let players_reply = coord
        .handle_rcon_command(&mut input, server_addr, BeRconCommand::Players, &journal)
        .expect("RCon Players response");
    assert!(players_reply.contains("120"), "Players reply must include live ping_ms: {players_reply}");
    coord.started_at -= std::time::Duration::from_secs(40);
    coord.tick_world(&mut input, 50, &journal);
    assert!(coord.sessions.get(&sess0).unwrap().high_ping_since_ms.is_some());
    coord.started_at -= std::time::Duration::from_secs(16);
    coord.tick_world(&mut input, 50, &journal);
    assert!(coord.sessions.get(&sess0).is_none(), "sustained >maxPing player must be kicked");

    // 5. Phase C RSA trigger when `.bikey` + `.bisign` exist and `sig_ver_required >= 2`.
    let pbo_dir = root.join("phase_c_dta");
    std::fs::create_dir_all(&pbo_dir).unwrap();
    let mut pbo_raw = Vec::new();
    pbo_raw.push(0);
    pbo_raw.extend_from_slice(&0x5665_7273u32.to_le_bytes());
    pbo_raw.extend_from_slice(&[0u8; 16]);
    pbo_raw.extend_from_slice(b"prefix\0scripts\\\0\0");
    pbo_raw.extend_from_slice(b"init.c\0");
    pbo_raw.extend_from_slice(&0u32.to_le_bytes());
    pbo_raw.extend_from_slice(&4u32.to_le_bytes());
    pbo_raw.extend_from_slice(&0u32.to_le_bytes());
    pbo_raw.extend_from_slice(&0u32.to_le_bytes());
    pbo_raw.extend_from_slice(&4u32.to_le_bytes());
    pbo_raw.extend_from_slice(&[0u8; 21]);
    pbo_raw.extend_from_slice(b"void");
    pbo_raw.push(0);
    pbo_raw.extend_from_slice(&[0xAAu8; 20]);
    std::fs::write(pbo_dir.join("scripts.pbo"), &pbo_raw).unwrap();

    let mut bikey_blob = Vec::with_capacity(148);
    bikey_blob.extend_from_slice(&0x0000_0006u32.to_le_bytes());
    bikey_blob.extend_from_slice(&0x0000_2400u32.to_le_bytes());
    bikey_blob.extend_from_slice(b"RSA1");
    bikey_blob.extend_from_slice(&1024u32.to_le_bytes());
    bikey_blob.extend_from_slice(&65537u32.to_le_bytes());
    bikey_blob.extend(std::iter::repeat_n(0x11u8, 128));
    let mut bikey_bytes = Vec::new();
    bikey_bytes.extend_from_slice(b"sigkey\0");
    bikey_bytes.extend_from_slice(&(bikey_blob.len() as u32).to_le_bytes());
    bikey_bytes.extend_from_slice(&bikey_blob);
    std::fs::write(pbo_dir.join("sigkey.bikey"), &bikey_bytes).unwrap();

    let mut bisign_bytes = bikey_bytes.clone();
    bisign_bytes.extend_from_slice(&128u32.to_le_bytes());
    bisign_bytes.extend(std::iter::repeat_n(0x22u8, 128));
    bisign_bytes.extend_from_slice(&3u32.to_le_bytes());
    bisign_bytes.extend_from_slice(&128u32.to_le_bytes());
    bisign_bytes.extend(std::iter::repeat_n(0x33u8, 128));
    bisign_bytes.extend_from_slice(&128u32.to_le_bytes());
    bisign_bytes.extend(std::iter::repeat_n(0x44u8, 128));
    std::fs::write(pbo_dir.join("scripts.pbo.sigkey.bisign"), &bisign_bytes).unwrap();

    let catalog = PboCatalog::scan_directory(&pbo_dir, &PboScanConfig::default()).unwrap();
    let mut allowlist = BikeyAllowlist::new();
    allowlist.insert(BikeyMetadata::parse(&bikey_bytes).unwrap());
    let eng = PboVerificationEngine::new(
        catalog,
        PboVerificationPolicy {
            signature_level: SignatureVerificationLevel::Strict,
            require_client_gproj_hash: false,
            allowed_bikeys: allowlist,
            ..PboVerificationPolicy::default()
        },
    );
    let (_sa2, mut in2, _sp2, tx2, mut peers2) =
        spawn_paired_multi_peers(1, 37650, &mut coord, &journal);
    let mut p2 = peers2.pop().unwrap();
    let ps = p2.session;
    coord.sig_ver_required = 2;
    coord.pbo_engine = Some(eng.clone());
    let mut verifier = dayz_pbo::session_verifier::PboSessionVerifier::new(
        eng,
        dayz_pbo::session_verifier::PboSessionVerifierConfig {
            mode: dayz_pbo::session_verifier::SigVerMode::Strict,
            require_client_gproj_hash: false,
            ..Default::default()
        },
    );
    let _ = verifier.start(1, 1000).unwrap();
    coord.pbo_verifiers.insert(ps, verifier);
    let passed_before = coord.pbo_verifications_passed;
    let tx_before_phase_c = tx2.borrow().len();
    coord.apply_pbo_verifier_step(
        &mut in2,
        ps,
        server_addr,
        75,
        false,
        PboVerifierStep {
            state: PboSessionState::Idle,
            verdict: Some(PboSessionVerdict::Approved {
                verified_count: 1,
            }),
            outbound_frames: Vec::new(),
        },
        &journal,
    );
    assert!(
        coord.sessions[&ps].phase_c_ask_sent,
        "approved Phase B with .bikey+.bisign must trigger Phase C FileSignatureAsk"
    );
    assert_eq!(coord.pbo_verifications_passed, passed_before);
    let mut dec_phase_c = [0u8; 4096];
    let mut saw_scripts_config_ask = false;
    for (dest, wire) in &tx2.borrow()[tx_before_phase_c..] {
        if *dest != p2.source {
            continue;
        }
        let mut used = dec_phase_c.len() as u64;
        if p2.client.receive_local(server_addr, wire, &mut dec_phase_c, &mut used).is_ok()
            && used as usize > 24
            && let Ok(dayz_pbo::StructuredPboMessage::FileSignatureAsk(ask)) =
                dayz_pbo::StructuredPboMessage::decode(&dec_phase_c[24..used as usize])
        {
            assert_eq!(ask.file, "scripts\\config.cpp");
            assert_eq!(ask.level, 0);
            saw_scripts_config_ask = true;
        }
    }
    assert!(
        saw_scripts_config_ask,
        "Phase C must emit FileSignatureAsk(87) for scripts\\config.cpp at level=0"
    );
}

#[test]
fn phase2_wiring_von_session_rpc_inventory_udts_shot_and_radio_sync() {
    use dayz_config::{
        admin_lists::{AccessControlLists, BeServerConfig},
        beta_config::DedicatedServerConfig,
        cli_compat::DedicatedCliArgs,
        messages_xml::MessagesConfig,
    };
    use dayz_enforce::{
        CombinationLockState,
        combat::{FirearmSpec, RecentFirearmShot},
        storage_file::AsyncFilePlayersDb,
        world_storage::AsyncWorldObjectStore,
    };
    use dayz_session::von::{VON_MESSAGE_MAGIC, VonOpcode, VonWirePacket};
    use dayz_world::{
        entity::{EntityKind, NetworkObjectSpec},
        replication_wire::{
            CreateShotMsg, ERPC_CODE_LOCK_REQUEST, ERPC_CODE_LOCK_RESPONSE, ERPC_WRITE_NOTE,
            ERPC_WRITE_NOTE_CLIENT, INPUT_UDT_INVENTORY, INPUT_UDT_INVENTORY_CHECK,
            INPUT_UDT_ITEM_MANIPULATION, INPUT_UDT_QUICKABARSHORTCUT, ReplicationMessage,
            SJ_INVENTORY, SJ_INVENTORY_FAILURE, SJ_INVENTORY_REPAIR, SJ_QUICKBAR_SET_SHORTCUT,
            ScriptRpcMsg, ShotEventMsg, TransmitterStateMsg, UpdateInventoryItemMsg,
            UpdateVehicleMsg, decode_message_packet,
        },
        wire_codec::{ParamsWriter, QStreamReader, QStreamWriter},
    };

    let root = diagnostic_report_case();
    let persistence_dir = root.join("storage_1");
    let mpmissions = root.join("mpmissions");
    std::fs::create_dir_all(&persistence_dir).unwrap();
    std::fs::create_dir_all(mpmissions.join("dayzOffline.chernarusplus")).unwrap();

    let cfg = DedicatedServerConfig::from_raw_texts(
        "hostname=\"Phase2 Wiring Test\"; maxPlayers=8; verifySignatures=0; class Missions { class DayZ { template=\"dayzOffline.chernarusplus\"; }; };",
        DedicatedCliArgs {
            persistence_dir: Some(persistence_dir.clone()),
            ..Default::default()
        },
        &mpmissions,
        "<types/>",
        FALLBACK_CHERNARUS_SPAWN_XML,
    )
    .unwrap()
    .with_ops_configs(
        MessagesConfig::default(),
        None,
        BeServerConfig::default(),
        None,
        AccessControlLists::default(),
        None,
        None,
    )
    .unwrap();

    let players_db = AsyncFilePlayersDb::open(&persistence_dir).unwrap();
    let world_store = AsyncWorldObjectStore::open(&persistence_dir).unwrap();
    let mut coord = super::stage4::Stage4Coordinator::from_dedicated_config_live(
        &cfg,
        Some(&root),
        players_db,
        world_store,
        false,
    );

    let journal = Rc::new(RefCell::new(Vec::new()));
    let (server_addr, mut input, _sp, tx_log, mut peers) =
        spawn_paired_multi_peers(2, 37700, &mut coord, &journal);
    let mut dec = vec![0u8; 8192];

    let sess0 = peers[0].session;
    let sess1 = peers[1].session;
    let uid0 = peers[0].uid.clone();
    let p0_nid = coord.sessions[&sess0].world_net_id.unwrap();
    let p0_oid = coord.sessions[&sess0].world_object_id.unwrap();
    let p0_dpnid = coord.sessions[&sess0].dpnid.max(1) as u32;
    let p0_pos = coord.sessions[&sess0].spawn_pos;

    // Position peer 1 nearby so VoN proximity relay reaches peer 1.
    if let Some(sim) = coord.enforce_mission.player_sim_mut(&peers[1].uid) {
        sim.position = dayz_enforce::mission_server::Vec3::new(p0_pos[0] + 4.0, p0_pos[1], p0_pos[2]);
    }
    coord.sessions.get_mut(&sess1).unwrap().spawn_pos = [p0_pos[0] + 4.0, p0_pos[1], p0_pos[2]];
    let p1_dpnid = coord.sessions[&sess1].dpnid.max(1) as u32;
    coord.von_relay.update_peer_position(p1_dpnid, [p0_pos[0] + 4.0, p0_pos[1], p0_pos[2]]);

    // 1a. Encrypted session VoN eid=39 (0xC1C1A027 magic) relays to peer 1.
    let mut von_session_msg = Vec::new();
    let opus = [0x5Au8; 24];
    von_session_msg.extend_from_slice(&VON_MESSAGE_MAGIC.to_le_bytes());
    von_session_msg.extend_from_slice(&p0_dpnid.to_le_bytes());
    von_session_msg.push(VonOpcode::VoiceData as u8);
    von_session_msg.extend_from_slice(&((24 + opus.len()) as u16).to_le_bytes());
    von_session_msg.extend_from_slice(&[0u8; 20]);
    von_session_msg.extend_from_slice(&5.0f32.to_le_bytes());
    von_session_msg.extend_from_slice(&opus);
    let relayed_before = coord.von_relay.stats().frames_relayed;
    coord.handle_raw_game_message(&mut input, sess0, peers[0].source, 39, &von_session_msg, &journal);
    assert_eq!(coord.von_relay.stats().frames_relayed, relayed_before + 1);

    // 1b. Control opcode StopSpeaking(4) emits VoiceOn(70) to peer 1.
    let mut ctrl_buf = Vec::new();
    VonWirePacket {
        dpnid: p0_dpnid,
        opcode: VonOpcode::StopSpeaking,
        body: &[],
    }
    .encode_into(&mut ctrl_buf)
    .unwrap();
    let tx_before_ctrl = tx_log.borrow().len();
    coord.handle_raw_game_message(&mut input, sess0, peers[0].source, 39, &ctrl_buf, &journal);
    let mut saw_voice_off = false;
    for (dest, wire) in &tx_log.borrow()[tx_before_ctrl..] {
        if *dest != peers[1].source {
            continue;
        }
        let mut used = dec.len() as u64;
        if peers[1].client.receive_local(server_addr, wire, &mut dec, &mut used).is_ok()
            && let Ok(msgs) = decode_message_packet(&dec[24..used as usize])
        {
            for m in msgs {
                if let ReplicationMessage::VoiceOn(v) = m && !v.voice_on {
                    saw_voice_off = true;
                }
            }
        }
    }
    assert!(saw_voice_off, "VonOpcode::StopSpeaking must emit VoiceOn(false) to peer 1");

    // 1c. Unbatched CreateShot(39) without 0xC1C1A027 magic passes through and relays to peer 1.
    let shot_pkt = ReplicationMessage::CreateShot(CreateShotMsg {
        object_id: 9090,
        ammo_type: Some("Bullet_556x45".to_owned()),
        create_pos: Some(p0_pos),
        ..Default::default()
    })
    .encode_framed()
    .unwrap();
    let tx_before_shot39 = tx_log.borrow().len();
    coord.handle_raw_game_message(&mut input, sess0, peers[0].source, 39, &shot_pkt, &journal);
    let mut saw_create_shot = false;
    for (dest, wire) in &tx_log.borrow()[tx_before_shot39..] {
        if *dest != peers[1].source {
            continue;
        }
        let mut used = dec.len() as u64;
        if peers[1].client.receive_local(server_addr, wire, &mut dec, &mut used).is_ok()
            && let Ok(msgs) = decode_message_packet(&dec[24..used as usize])
        {
            for m in msgs {
                if matches!(m, ReplicationMessage::CreateShot(cs) if cs.object_id == 9090) {
                    saw_create_shot = true;
                }
            }
        }
    }
    assert!(saw_create_shot, "unbatched CreateShot(39) must not be dropped by VoN eid=39 check");

    // 2. Radio freq sync via UpdateItemRadio(103) + TransmitterState(107).
    let radio_nid = coord
        .world_runtime
        .spawn_world_object(
            NetworkObjectSpec {
                kind: EntityKind::Item,
                shape: "PersonalRadio".to_owned(),
                position: p0_pos,
                parent_net_id: Some(p0_nid),
                ..Default::default()
            },
            coord.elapsed_ms(),
        )
        .unwrap();
    let radio_oid = coord.world_runtime.registry().get(radio_nid).unwrap().object_id;
    let upd_radio = ReplicationMessage::UpdateItemRadio(UpdateInventoryItemMsg {
        vehicle: UpdateVehicleMsg {
            object_id: radio_oid,
            ..Default::default()
        },
        pilot_light: None,
        collision_light: None,
        is_pending_deletion: None,
        inventory_lock_data: None,
        inventory_script_lock_count: None,
        attachment_locks: None,
        textures: None,
        materials: None,
        is_on: Some(true),
        ammo: None,
    })
    .encode_framed()
    .unwrap();
    coord.handle_game_message(&mut input, sess0, peers[0].source, &upd_radio, &journal);
    assert!(coord.active_energy_items[&radio_nid].switched_on);
    let tx_radio = ReplicationMessage::TransmitterState(TransmitterStateMsg {
        vehicle: UpdateVehicleMsg {
            object_id: radio_oid,
            ..Default::default()
        },
        pilot_light: None,
        collision_light: None,
        is_pending_deletion: None,
        inventory_lock_data: None,
        inventory_script_lock_count: None,
        attachment_locks: None,
        textures: None,
        materials: None,
        is_on: Some(true),
        chan_ix: Some(3),
        broadcast_enabled: None,
        receive_enabled: None,
    })
    .encode_framed()
    .unwrap();
    coord.handle_game_message(&mut input, sess0, peers[0].source, &tx_radio, &journal);
    assert_eq!(coord.active_energy_items[&radio_nid].radio_channel, 3);

    // 3. Vanilla ScriptRPC(101): ERPC_WRITE_NOTE_CLIENT(3) & ERPC_CODE_LOCK_REQUEST(108).
    let paper_nid = coord
        .world_runtime
        .spawn_world_object(
            NetworkObjectSpec {
                kind: EntityKind::Item,
                shape: "Paper".to_owned(),
                position: p0_pos,
                ..Default::default()
            },
            coord.elapsed_ms(),
        )
        .unwrap();
    let paper_oid = coord.world_runtime.registry().get(paper_nid).unwrap().object_id;
    let mut note_q = QStreamWriter::with_capacity(16);
    note_q.write_string("meet at NWAF");
    let note_pkt = ReplicationMessage::ScriptRPC(ScriptRpcMsg {
        rpc_type: ERPC_WRITE_NOTE_CLIENT,
        rpc_target: paper_oid,
        rpc_params: note_q.into_bytes(),
    })
    .encode_framed()
    .unwrap();

    let lock_nid = coord
        .world_runtime
        .spawn_world_object(
            NetworkObjectSpec {
                kind: EntityKind::Item,
                shape: "CombinationLock4".to_owned(),
                position: p0_pos,
                ..Default::default()
            },
            coord.elapsed_ms(),
        )
        .unwrap();
    let lock_oid = coord.world_runtime.registry().get(lock_nid).unwrap().object_id;
    coord.insert_code_lock(lock_oid, CombinationLockState::new(lock_oid, 4, 1234));
    let mut code_q = QStreamWriter::with_capacity(8);
    code_q.write_string("1234");
    let lock_pkt = ReplicationMessage::ScriptRPC(ScriptRpcMsg {
        rpc_type: ERPC_CODE_LOCK_REQUEST,
        rpc_target: lock_oid,
        rpc_params: code_q.into_bytes(),
    })
    .encode_framed()
    .unwrap();

    let tx_before_rpc = tx_log.borrow().len();
    coord.handle_game_message(&mut input, sess0, peers[0].source, &note_pkt, &journal);
    coord.handle_game_message(&mut input, sess0, peers[0].source, &lock_pkt, &journal);
    assert_eq!(coord.paper_notes.get(&paper_oid).map(String::as_str), Some("meet at NWAF"));
    assert!(!coord.code_lock(lock_oid).unwrap().is_locked);
    let (mut saw_note_out, mut saw_lock_resp) = (false, false);
    for (dest, wire) in &tx_log.borrow()[tx_before_rpc..] {
        if *dest != peers[0].source {
            continue;
        }
        let mut used = dec.len() as u64;
        if peers[0].client.receive_local(server_addr, wire, &mut dec, &mut used).is_ok()
            && let Ok(msgs) = decode_message_packet(&dec[24..used as usize])
        {
            for m in msgs {
                if let ReplicationMessage::ScriptRPC(r) = m {
                    if r.rpc_type == ERPC_WRITE_NOTE && r.rpc_target == paper_oid {
                        assert_eq!(QStreamReader::new(&r.rpc_params).read_string().unwrap(), "meet at NWAF");
                        saw_note_out = true;
                    } else if r.rpc_type == ERPC_CODE_LOCK_RESPONSE && r.rpc_target == lock_oid {
                        assert!(QStreamReader::new(&r.rpc_params).read_bool().unwrap());
                        saw_lock_resp = true;
                    }
                }
            }
        }
    }
    assert!(saw_note_out && saw_lock_resp);

    // 4. Retail INPUT_UDT_ITEM_MANIPULATION(7): split (kind=2) + combine (kind=-1).
    let now_ms = coord.elapsed_ms();
    let stack_nid = coord
        .world_runtime
        .spawn_world_object(
            NetworkObjectSpec {
                kind: EntityKind::Item,
                shape: "Rag".to_owned(),
                position: p0_pos,
                ..Default::default()
            },
            now_ms,
        )
        .unwrap();
    let stack_oid = coord.world_runtime.registry().get(stack_nid).unwrap().object_id;
    let _ = coord.world_runtime.set_item_quantity(stack_nid, 6.0, now_ms);
    let crate_nid = coord
        .world_runtime
        .spawn_world_object(
            NetworkObjectSpec {
                kind: EntityKind::Item,
                shape: "WoodenCrate".to_owned(),
                position: p0_pos,
                ..Default::default()
            },
            now_ms,
        )
        .unwrap();
    let crate_oid = coord.world_runtime.registry().get(crate_nid).unwrap().object_id;

    let mut split_pw = ParamsWriter::with_capacity(40);
    split_pw.write_int(INPUT_UDT_ITEM_MANIPULATION);
    split_pw.write_int(2); // split cargo
    split_pw.write_network_id(stack_oid);
    split_pw.write_network_id(crate_oid);
    split_pw.write_bool(false);
    split_pw.write_int(0);
    split_pw.write_int(0);
    split_pw.write_int(0);
    coord.dispatch_client_udt_entry(&mut input, sess0, &split_pw.into_bytes(), peers[0].source, &journal);
    assert!((coord.world_runtime.item_quantity(stack_nid).unwrap().quantity - 3.0).abs() < 0.01);
    let child_oid = coord
        .world_runtime
        .registry()
        .iter_active()
        .find(|o| o.parent_net_id == Some(crate_nid) && o.shape == "Rag")
        .expect("split child rag inside crate")
        .object_id;

    let mut comb_pw = ParamsWriter::with_capacity(32);
    comb_pw.write_int(INPUT_UDT_ITEM_MANIPULATION);
    comb_pw.write_int(-1); // combine
    comb_pw.write_network_id(child_oid);
    comb_pw.write_network_id(stack_oid);
    comb_pw.write_bool(false);
    coord.dispatch_client_udt_entry(&mut input, sess0, &comb_pw.into_bytes(), peers[0].source, &journal);
    assert!((coord.world_runtime.item_quantity(stack_nid).unwrap().quantity - 6.0).abs() < 0.01);

    // 5. Unparsed INPUT_UDT_INVENTORY(8) is rejected without SJ_INVENTORY(5) echo.
    let mut bad_inv_pw = ParamsWriter::with_capacity(16);
    bad_inv_pw.write_int(INPUT_UDT_INVENTORY);
    bad_inv_pw.write_int(1);
    bad_inv_pw.write_network_id(0xBAD_u64);
    let tx_before_bad_inv = tx_log.borrow().len();
    let denials_before_bad = coord.combat_anticheat_denials;
    coord.dispatch_client_udt_entry(&mut input, sess0, &bad_inv_pw.into_bytes(), peers[0].source, &journal);
    assert_eq!(coord.combat_anticheat_denials, denials_before_bad + 1);
    let (mut saw_bad_fail, mut saw_bad_echo) = (false, false);
    for (dest, wire) in &tx_log.borrow()[tx_before_bad_inv..] {
        if *dest != peers[0].source {
            continue;
        }
        let mut used = dec.len() as u64;
        if peers[0].client.receive_local(server_addr, wire, &mut dec, &mut used).is_ok()
            && let Ok(msgs) = decode_message_packet(&dec[24..used as usize])
        {
            for m in msgs {
                if let ReplicationMessage::SyncJuncture(sj) = m {
                    if sj.juncture_id == SJ_INVENTORY_FAILURE {
                        saw_bad_fail = true;
                    } else if sj.juncture_id == SJ_INVENTORY {
                        saw_bad_echo = true;
                    }
                }
            }
        }
    }
    assert!(saw_bad_fail && !saw_bad_echo);

    // 6. Self-parenting rejection and failed swap custody rollback.
    let self_parent = super::action_manager::InventoryUdtMove {
        item_oid: stack_oid,
        src: None,
        dst: super::action_manager::WireInventoryLocation::Cargo {
            parent_oid: stack_oid,
            item_oid: stack_oid,
            idx: 0,
            row: 0,
            col: 0,
            flip: false,
        },
    };
    assert!(
        coord
            .validate_inventory_udt_move(&uid0, Some(p0_nid), p0_oid, p0_pos, &self_parent)
            .is_err()
    );
    let mut swap_pw = ParamsWriter::with_capacity(96);
    swap_pw.write_int(INPUT_UDT_INVENTORY);
    swap_pw.write_int(5); // InventoryCommandType::SWAP
    // valid primary: stack_oid ground -> p0 hands
    swap_pw.write_int(1);
    swap_pw.write_network_id(stack_oid);
    swap_pw.write_vec3(p0_pos).unwrap();
    swap_pw.write_float(0.0).unwrap();
    swap_pw.write_float(0.0).unwrap();
    swap_pw.write_float(0.0).unwrap();
    swap_pw.write_float(1.0).unwrap();
    swap_pw.write_int(4);
    swap_pw.write_network_id(p0_oid);
    swap_pw.write_network_id(stack_oid);
    // invalid secondary: unknown item_oid 0x999999 -> forces swap rollback
    swap_pw.write_int(1);
    swap_pw.write_network_id(0x99_9999);
    swap_pw.write_vec3(p0_pos).unwrap();
    swap_pw.write_float(0.0).unwrap();
    swap_pw.write_float(0.0).unwrap();
    swap_pw.write_float(0.0).unwrap();
    swap_pw.write_float(1.0).unwrap();
    swap_pw.write_int(1);
    swap_pw.write_network_id(0x99_9999);
    swap_pw.write_vec3(p0_pos).unwrap();
    swap_pw.write_float(0.0).unwrap();
    swap_pw.write_float(0.0).unwrap();
    swap_pw.write_float(0.0).unwrap();
    swap_pw.write_float(1.0).unwrap();
    coord.dispatch_client_udt_entry(&mut input, sess0, &swap_pw.into_bytes(), peers[0].source, &journal);
    assert_eq!(
        coord.gameplay_rpc.inventory_validator().custody_owner(stack_oid),
        None,
        "failed swap must roll back move 1 custody"
    );

    // 7. InventoryCheck(16) emits SJ_INVENTORY_REPAIR(17) and QuickbarShortcut(4) validates slots.
    let mut chk_pw = ParamsWriter::with_capacity(8);
    chk_pw.write_int(INPUT_UDT_INVENTORY_CHECK);
    chk_pw.write_int(0);
    let mut qb_ok = ParamsWriter::with_capacity(20);
    qb_ok.write_int(INPUT_UDT_QUICKABARSHORTCUT);
    qb_ok.write_network_id(stack_oid);
    qb_ok.write_int(2);
    qb_ok.write_bool(false);
    let mut qb_bad = ParamsWriter::with_capacity(20);
    qb_bad.write_int(INPUT_UDT_QUICKABARSHORTCUT);
    qb_bad.write_network_id(stack_oid);
    qb_bad.write_int(12); // out of 0..10
    qb_bad.write_bool(false);

    let tx_before_chk = tx_log.borrow().len();
    coord.dispatch_client_udt_entry(&mut input, sess0, &chk_pw.into_bytes(), peers[0].source, &journal);
    coord.dispatch_client_udt_entry(&mut input, sess0, &qb_ok.into_bytes(), peers[0].source, &journal);
    coord.dispatch_client_udt_entry(&mut input, sess0, &qb_bad.into_bytes(), peers[0].source, &journal);
    assert_eq!(coord.session_quickbar[&sess0][2], stack_oid);
    let (mut saw_repair, mut saw_qb) = (false, false);
    for (dest, wire) in &tx_log.borrow()[tx_before_chk..] {
        if *dest != peers[0].source {
            continue;
        }
        let mut used = dec.len() as u64;
        if peers[0].client.receive_local(server_addr, wire, &mut dec, &mut used).is_ok()
            && let Ok(msgs) = decode_message_packet(&dec[24..used as usize])
        {
            for m in msgs {
                if let ReplicationMessage::SyncJuncture(sj) = m {
                    if sj.juncture_id == SJ_INVENTORY_REPAIR {
                        saw_repair = true;
                    } else if sj.juncture_id == SJ_QUICKBAR_SET_SHORTCUT {
                        saw_qb = true;
                    }
                }
            }
        }
    }
    assert!(saw_repair && saw_qb);

    // 8. Single ShotEvent(110) routes through handle_shot_event_batch_msg and relays to peer 1.
    let fired_at_ms = coord.elapsed_ms();
    coord.recent_firearm_shots.entry(sess0).or_default().push_back(RecentFirearmShot {
        weapon_oid: 5555,
        spec: FirearmSpec::from_classname("M4A1"),
        origin: p0_pos,
        fired_at_ms,
        remaining_hits: 1,
        max_range_m: 100.0,
    });
    let shot_ev = ReplicationMessage::ShotEvent(ShotEventMsg {
        source_oid: 5555,
        in_pos: p0_pos,
        out_pos: [p0_pos[0] + 1.0, p0_pos[1], p0_pos[2]],
        ..Default::default()
    })
    .encode_framed()
    .unwrap();
    let tx_before_shot110 = tx_log.borrow().len();
    coord.handle_game_message(&mut input, sess0, peers[0].source, &shot_ev, &journal);
    let mut saw_shot_batch = false;
    for (dest, wire) in &tx_log.borrow()[tx_before_shot110..] {
        if *dest != peers[1].source {
            continue;
        }
        let mut used = dec.len() as u64;
        if peers[1].client.receive_local(server_addr, wire, &mut dec, &mut used).is_ok()
            && let Ok(msgs) = decode_message_packet(&dec[24..used as usize])
        {
            for m in msgs {
                if let ReplicationMessage::ShotEventBatch(b) = m
                    && b.events.iter().flatten().any(|e| e.source_oid == 5555)
                {
                    saw_shot_batch = true;
                }
            }
        }
    }
    assert!(saw_shot_batch, "single ShotEvent(110) must be processed and relayed");
}

#[test]
fn stage4_phase_c_retail_rsa_and_von_eid39_0xc1c1a027_regression() {
    use dayz_bootstrap::synthetic_pbo::{SyntheticPboBuilder, TEST_KEYPAIR_DAYZ, sha1_digest};
    use dayz_pbo::{
        FileSignatureAnswerMessage, FileSignatureAskMessage, PboCatalog, PboScanConfig,
        PboSessionVerifier, PboSessionVerifierConfig, PboSessionVerdict, PboVerificationEngine,
        PboVerificationPolicy, SignatureVerificationLevel, StructuredPboMessage,
        bisign::{BikeyAllowlist, BikeyMetadata},
    };

    // 1. Full RSA1 FileSignatureAsk("scripts\\config.cpp", level=0) -> FileSignatureAnswer(88)
    //    with retail `hash1 || hash2 || bank_prefix` + SHA1(data_to_hash) signature verification.
    let root = diagnostic_report_case();
    let pbo_dir = root.join("retail_phase_c");
    std::fs::create_dir_all(pbo_dir.join("dta")).unwrap();
    std::fs::create_dir_all(pbo_dir.join("keys")).unwrap();

    let scripts_pbo = SyntheticPboBuilder::new()
        .with_prefix("scripts")
        .add_file("config.cpp", b"class CfgPatches { class DZ_Scripts {}; };")
        .build();
    let signed = scripts_pbo.sign_bisign(&TEST_KEYPAIR_DAYZ, "dayz", 3);
    std::fs::write(pbo_dir.join("dta/scripts.pbo"), &scripts_pbo.pbo_bytes).unwrap();
    std::fs::write(
        pbo_dir.join("dta/scripts.pbo.dayz.bisign"),
        &signed.bisign_bytes,
    )
    .unwrap();
    std::fs::write(pbo_dir.join("keys/dayz.bikey"), &signed.bikey_bytes).unwrap();

    let catalog = PboCatalog::scan_named_directories(
        [("dta", pbo_dir.join("dta").as_path())],
        &PboScanConfig::default(),
    )
    .unwrap();
    let mut allowlist = BikeyAllowlist::new();
    allowlist.insert(BikeyMetadata::parse(&signed.bikey_bytes).unwrap());
    let engine = PboVerificationEngine::new(
        catalog,
        PboVerificationPolicy {
            signature_level: SignatureVerificationLevel::Strict,
            verify_rsa_signatures: true,
            require_client_gproj_hash: false,
            allowed_bikeys: allowlist,
            ..PboVerificationPolicy::default()
        },
    );

    let entry = engine
        .catalog()
        .get_by_virtual_path("scripts\\config.cpp")
        .expect("scripts\\config.cpp must resolve via bank_prefix");
    assert_eq!(entry.canonical_name, "scripts.pbo");

    let mut data_to_hash = Vec::with_capacity(48);
    data_to_hash.extend_from_slice(&entry.footer_sha1);
    data_to_hash.extend_from_slice(&[0x3Cu8; 20]);
    data_to_hash.extend_from_slice(b"scripts\\");
    let rsa_digest = sha1_digest(&data_to_hash);
    let valid_sig = TEST_KEYPAIR_DAYZ.sign_pkcs1_sha1(&rsa_digest).to_vec();

    // Reject 1-bit tampered RSA signature fail-closed.
    let mut bad_sig = valid_sig.clone();
    bad_sig[0] ^= 0x01;
    let mut v_bad = PboSessionVerifier::new(
        engine.clone(),
        PboSessionVerifierConfig {
            require_client_gproj_hash: false,
            verify_rsa_signatures: true,
            ..Default::default()
        },
    );
    v_bad.start(1, 1_000).unwrap();
    let ask_step = v_bad
        .issue_file_signature_ask("scripts\\config.cpp", 0, 1_100)
        .unwrap();
    assert_eq!(
        StructuredPboMessage::decode(&ask_step.outbound_frames[0]).unwrap(),
        StructuredPboMessage::FileSignatureAsk(FileSignatureAskMessage {
            file: "scripts\\config.cpp".to_owned(),
            level: 0,
        })
    );
    let bad_ans = FileSignatureAnswerMessage {
        file_name: "scripts\\config.cpp".to_owned(),
        key_name: "dayz".to_owned(),
        key_content: signed.bikey_bytes.clone(),
        signature: bad_sig,
        data_to_hash: data_to_hash.clone(),
        version: 3,
        level: 0,
        index: 0,
    }
    .encode()
    .unwrap();
    let rej_step = v_bad.on_inbound_frame(&bad_ans, 1_200);
    assert!(matches!(
        rej_step.verdict,
        Some(PboSessionVerdict::Rejected { .. })
    ));

    // Accept valid level=0 retail RSA answer.
    let mut v_ok = PboSessionVerifier::new(
        engine,
        PboSessionVerifierConfig {
            require_client_gproj_hash: false,
            verify_rsa_signatures: true,
            ..Default::default()
        },
    );
    v_ok.start(2, 2_000).unwrap();
    v_ok.issue_file_signature_ask("scripts\\config.cpp", 0, 2_100)
        .unwrap();
    let ok_ans = FileSignatureAnswerMessage {
        file_name: "scripts\\config.cpp".to_owned(),
        key_name: "dayz".to_owned(),
        key_content: signed.bikey_bytes,
        signature: valid_sig,
        data_to_hash,
        version: 3,
        level: 0,
        index: 0,
    }
    .encode()
    .unwrap();
    let ok_step = v_ok.on_inbound_frame(&ok_ans, 2_200);
    assert!(v_ok.is_approved(), "valid retail Phase C RSA answer rejected: {:?}", ok_step.verdict);

    // 2. Captured live retail 0xC1C1A027 VoN control frames (`eid=39`, len=14) must route cleanly
    //    both standalone and inside MessagesBatch(3) without triggering CreateShot(39) decode failure.
    let journal = Rc::new(RefCell::new(Vec::new()));
    let mut coord = super::stage4::Stage4Coordinator::from_server_root(&root);
    let (server_addr, mut input, _sp, _tx, peers) =
        spawn_paired_multi_peers(1, 37750, &mut coord, &journal);
    let sess0 = peers[0].session;
    coord.sessions.get_mut(&sess0).unwrap().von_muted = true;

    let von_start = [
        0x27, 0xA0, 0xC1, 0xC1, 0x57, 0xAF, 0x8B, 0x00, 0x01, 0x03, 0x00, 0x04, 0x80, 0x3E,
    ];
    let von_mute = [
        0x27, 0xA0, 0xC1, 0xC1, 0x57, 0xAF, 0x8B, 0x00, 0x03, 0x03, 0x00, 0x04, 0x80, 0x3E,
    ];

    coord.handle_game_message(&mut input, sess0, server_addr, &von_start, &journal);
    assert_eq!(coord.malformed_log_count, 0);
    assert!(
        !coord.sessions[&sess0].von_muted,
        "standalone VoN StartOrSubscribe(1) must unmute session"
    );

    coord.handle_game_message(&mut input, sess0, server_addr, &von_mute, &journal);
    assert_eq!(coord.malformed_log_count, 0);
    assert!(
        coord.sessions[&sess0].von_muted,
        "standalone VoN DisallowOrMute(3) must mute session"
    );

    let mut batch = vec![3u8, 2u8]; // MessagesBatch(3), count=2
    batch.extend_from_slice(&von_start);
    batch.extend_from_slice(&von_mute);
    coord.handle_game_message(&mut input, sess0, server_addr, &batch, &journal);
    assert_eq!(
        coord.malformed_log_count, 0,
        "batched VoN 0xC1C1A027 frames must not be rejected by CreateShot(39) length probe"
    );
    assert!(coord.sessions[&sess0].von_muted);
}

#[test]
fn vanilla_starting_equip_places_fruit_in_pants_without_shirt_cargo_collision() {
    use dayz_config::{beta_config::DedicatedServerConfig, cli_compat::DedicatedCliArgs};
    use dayz_enforce::{
        storage_file::AsyncFilePlayersDb, world_storage::AsyncWorldObjectStore,
    };
    use dayz_world::wire_codec::CreateLocation;

    let ts = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let root = std::env::temp_dir().join(format!("dayz_starter_fruit_cargo_{ts}"));
    let mission_dir = root.join("mpmissions").join("dayzOffline.chernarusplus");
    let persistence_dir = root.join("persistence");
    std::fs::create_dir_all(&mission_dir).unwrap();
    std::fs::create_dir_all(&persistence_dir).unwrap();
    std::fs::write(
        mission_dir.join("init.c"),
        r#"
void main() {}
class CustomMission : MissionServer {
    void SetRandomHealth(EntityAI itemEnt) {}
    override void StartingEquipSetup(PlayerBase player, bool clothesChosen) {
        EntityAI itemClothing = player.FindAttachmentBySlotName("Body");
        if (itemClothing) {
            EntityAI itemEnt = itemClothing.GetInventory().CreateInInventory("BandageDressing");
            string chemlightArray[] = { "Chemlight_White", "Chemlight_Yellow", "Chemlight_Green", "Chemlight_Red" };
            int rndIndex = Math.RandomInt(0, 4);
            itemEnt = itemClothing.GetInventory().CreateInInventory(chemlightArray[rndIndex]);
            float rand = Math.RandomFloatInclusive(0.0, 1.0);
            if (rand < 0.35)
                itemEnt = player.GetInventory().CreateInInventory("Apple");
            else if (rand > 0.65)
                itemEnt = player.GetInventory().CreateInInventory("Pear");
            else
                itemEnt = player.GetInventory().CreateInInventory("Plum");
        }
    }
};
Mission CreateCustomMission(string path) { return new CustomMission(); }
"#,
    )
    .unwrap();
    std::fs::write(
        mission_dir.join("cfgplayerspawnpoints.xml"),
        FALLBACK_CHERNARUS_SPAWN_XML,
    )
    .unwrap();
    std::fs::write(
        mission_dir.join("types.xml"),
        r#"<types><type name="Apple"><nominal>4</nominal><lifetime>1800</lifetime><restock>0</restock><min>2</min><quantmin>-1</quantmin><quantmax>-1</quantmax><cost>100</cost><flags count_in_cargo="0" count_in_hoarder="0" count_in_map="1" count_in_player="0" crafted="0" deloot="0"/></type></types>"#,
    )
    .unwrap();
    std::fs::write(
        root.join("serverDZ.cfg"),
        "hostname=\"FruitTest\"; maxPlayers=8; verifySignatures=0; class Missions { class DayZ { template=\"dayzOffline.chernarusplus\"; }; };",
    )
    .unwrap();

    let cfg = DedicatedServerConfig::load_from_server_root(
        &root,
        DedicatedCliArgs {
            config_path: Some(root.join("serverDZ.cfg")),
            persistence_dir: Some(persistence_dir.clone()),
            ..Default::default()
        },
    )
    .unwrap();
    let players_db = AsyncFilePlayersDb::open(&persistence_dir).unwrap();
    let world_store = AsyncWorldObjectStore::open(&persistence_dir).unwrap();
    let mut coord = super::stage4::Stage4Coordinator::from_dedicated_config_live(
        &cfg,
        Some(&root),
        players_db,
        world_store,
        false,
    );
    let journal = Rc::new(RefCell::new(Vec::new()));
    let (_srv, _input, _sp, _tx, peers) = spawn_paired_multi_peers(1, 38160, &mut coord, &journal);
    let p0_nid = coord.sessions[&peers[0].session].world_net_id.unwrap();

    let children = coord.world_runtime.collect_children_bfs(p0_nid, 64);
    let mut shirt_oid = None;
    let mut pants_oid = None;
    let mut pocket_locs = Vec::new();
    for nid in children {
        let obj = coord.world_runtime.registry().get(nid).unwrap();
        let loc = coord.world_runtime.item_location(nid).cloned();
        if obj.shape.starts_with("TShirt_") {
            shirt_oid = Some(obj.object_id);
        } else if obj.shape.starts_with("Jeans_") {
            pants_oid = Some(obj.object_id);
        } else if obj.shape == "BandageDressing"
            || obj.shape.starts_with("Chemlight_")
            || matches!(obj.shape.as_str(), "Apple" | "Pear" | "Plum")
        {
            pocket_locs.push((obj.shape.clone(), loc));
        }
    }
    let shirt_oid = shirt_oid.expect("TShirt attached");
    let pants_oid = pants_oid.expect("Jeans attached");
    assert_eq!(pocket_locs.len(), 3, "expected 3 pocket items, got {pocket_locs:?}");

    let bandage = pocket_locs.iter().find(|(s, _)| s == "BandageDressing").unwrap();
    assert!(matches!(
        bandage.1,
        Some(CreateLocation::Cargo { parent_net_id, row: 0, col: 0, .. }) if parent_net_id == shirt_oid
    ));
    let chemlight = pocket_locs.iter().find(|(s, _)| s.starts_with("Chemlight_")).unwrap();
    assert!(matches!(
        chemlight.1,
        Some(CreateLocation::Cargo { parent_net_id, row: 0, col: 1, .. }) if parent_net_id == shirt_oid
    ));
    let fruit = pocket_locs
        .iter()
        .find(|(s, _)| matches!(s.as_str(), "Apple" | "Pear" | "Plum"))
        .unwrap();
    assert!(matches!(
        fruit.1,
        Some(CreateLocation::Cargo { parent_net_id, row: 0, col: 0, .. }) if parent_net_id == pants_oid
    ), "fruit must be in Jeans cargo (0,0), got {:?}", fruit);

    drop(coord);
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn dynamic_building_doors_toggle_and_retail_inventory_juncture_udts_match_130() {
    use dayz_config::{
        beta_config::DedicatedServerConfig,
        cli_compat::DedicatedCliArgs,
    };
    use dayz_enforce::{storage_file::AsyncFilePlayersDb, world_storage::AsyncWorldObjectStore};
    use dayz_world::{
        StaticBuildingDoorIndex, StaticBuildingModel,
        entity::{EntityKind, NetworkObjectSpec},
        replication_wire::{
            INPUT_UDT_INVENTORY, ReplicationMessage, SJ_INVENTORY,
            decode_door_states_2bit, decode_message_packet,
        },
        wire_codec::{CreateLocation, ParamsWriter},
    };
    use std::collections::HashMap;

    let unique = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let root = std::env::temp_dir().join(format!("dayz_dyn_door_throw_{unique}"));
    let _ = std::fs::remove_dir_all(&root);
    let mission_dir = root.join("mpmissions").join("dayzOffline.chernarusplus");
    let persistence_dir = root.join("storage_1");
    std::fs::create_dir_all(&mission_dir).unwrap();
    std::fs::create_dir_all(&persistence_dir).unwrap();
    std::fs::write(
        mission_dir.join("cfgplayerspawnpoints.xml"),
        FALLBACK_CHERNARUS_SPAWN_XML,
    )
    .unwrap();
    std::fs::write(mission_dir.join("types.xml"), "<types/>").unwrap();
    std::fs::write(
        root.join("serverDZ.cfg"),
        "hostname=\"DynDoorThrow\"; maxPlayers=8; verifySignatures=0; class Missions { class DayZ { template=\"dayzOffline.chernarusplus\"; }; };",
    )
    .unwrap();

    let cfg = DedicatedServerConfig::load_from_server_root(
        &root,
        DedicatedCliArgs {
            config_path: Some(root.join("serverDZ.cfg")),
            persistence_dir: Some(persistence_dir.clone()),
            ..Default::default()
        },
    )
    .unwrap();
    let players_db = AsyncFilePlayersDb::open(&persistence_dir).unwrap();
    let world_store = AsyncWorldObjectStore::open(&persistence_dir).unwrap();
    let mut coord = super::stage4::Stage4Coordinator::from_dedicated_config_live(
        &cfg,
        Some(&root),
        players_db,
        world_store,
        false,
    );
    coord.static_building_doors = StaticBuildingDoorIndex::from_parts(
        vec![StaticBuildingModel {
            class_name: "land_container_1bo".to_owned(),
            door_count: 2,
            anim_count: 2,
            door_to_anim: vec![0, 1],
            component_to_door: HashMap::new(),
        }],
        vec![],
    );

    let journal = Rc::new(RefCell::new(Vec::new()));
    let (srv_addr, mut input, sp, tx_log, mut peers) =
        spawn_paired_multi_peers(1, 38190, &mut coord, &journal);
    let p0_pos = coord.enforce_mission.player_sim(&peers[0].uid).unwrap().position;
    let p0_nid = coord.sessions[&peers[0].session].world_net_id.unwrap();
    let p0_oid = coord.sessions[&peers[0].session].world_object_id.unwrap();

    // 1. Dynamic EntityKind::Building ("Land_Container_1Bo_DE") door opens & closes via ActionOpenDoors/CloseDoors
    //    and syncs via sync_static_doors_for_session.
    let cont_nid = coord
        .world_runtime
        .spawn_world_object(
            NetworkObjectSpec {
                kind: EntityKind::Building,
                shape: "Land_Container_1Bo_DE".to_owned(),
                position: [p0_pos.x + 2.0, p0_pos.y, p0_pos.z + 2.0],
                ..Default::default()
            },
            coord.elapsed_ms(),
        )
        .unwrap();
    let cont_oid = coord.world_runtime.registry().get(cont_nid).unwrap().object_id;

    let tx_before_door = tx_log.borrow().len();
    assert!(coord.handle_static_door_action(
        &mut input,
        peers[0].session,
        cont_oid,
        None,
        5,
        None,
        None,
        Some(true),
        &[0x01, 0xd1, 0x07],
        peers[0].source,
        &journal,
    ));
    assert_eq!(coord.static_door_states[&cont_oid], vec![false, true]);
    let mut dec = [0u8; 4096];
    let mut saw_open_update = false;
    for (dest, wire) in &tx_log.borrow()[tx_before_door..] {
        if *dest != peers[0].source {
            continue;
        }
        let mut used = dec.len() as u64;
        if peers[0]
            .client
            .receive_local(srv_addr, wire, &mut dec, &mut used)
            .is_ok()
            && let Ok(msgs) = decode_message_packet(&dec[24..used as usize])
        {
            for m in msgs {
                if let ReplicationMessage::UpdateBuilding(ub) = m
                    && ub.vehicle.object_id == cont_oid
                {
                    assert_eq!(ub.vehicle.animations.as_deref(), Some(&[0.0, 1.0][..]));
                    assert_eq!(
                        decode_door_states_2bit(ub.door_states.as_deref().unwrap(), 2).unwrap(),
                        vec![false, false]
                    );
                    saw_open_update = true;
                }
            }
        }
    }
    assert!(saw_open_update, "expected UpdateBuilding(99) on dynamic container door open");

    // Re-syncing cleared session door cache sends the dynamic building's UpdateBuilding(99) too.
    coord.synced_doors.remove(&peers[0].session);
    let tx_before_resync = tx_log.borrow().len();
    coord.sync_static_doors_for_session(&mut input, peers[0].session);
    let mut saw_resync_update = false;
    for (dest, wire) in &tx_log.borrow()[tx_before_resync..] {
        if *dest != peers[0].source {
            continue;
        }
        let mut used = dec.len() as u64;
        if peers[0]
            .client
            .receive_local(srv_addr, wire, &mut dec, &mut used)
            .is_ok()
            && let Ok(msgs) = decode_message_packet(&dec[24..used as usize])
        {
            saw_resync_update |= msgs.iter().any(|m| {
                matches!(m, ReplicationMessage::UpdateBuilding(ub) if ub.vehicle.object_id == cont_oid)
            });
        }
    }
    assert!(saw_resync_update, "expected dynamic building door resync");

    // 2. Retail 1.30 `NeedInventoryJunctureFromServer` unconditionally returns `true` in multiplayer:
    //    `HandEventTake(1)` (own jeans cargo -> hands), `HandEventThrow(4)`, and `HandEventDrop(3)`
    //    all emit `SJ_INVENTORY(5)`, while `USER_RESERVATION_CANCEL(7)` does NOT.
    let jeans_nid = coord
        .world_runtime
        .spawn_world_object(
            NetworkObjectSpec {
                kind: EntityKind::Item,
                shape: "Jeans_Blue".to_owned(),
                position: [p0_pos.x, p0_pos.y, p0_pos.z],
                parent_net_id: Some(p0_nid),
                ..Default::default()
            },
            coord.elapsed_ms(),
        )
        .unwrap();
    let jeans_oid = coord.world_runtime.registry().get(jeans_nid).unwrap().object_id;
    coord.world_runtime.set_item_location(
        jeans_nid,
        CreateLocation::Attachment {
            parent_net_id: p0_oid,
            slot_id: 1,
        },
    );

    let apple_nid = coord
        .world_runtime
        .spawn_world_object(
            NetworkObjectSpec {
                kind: EntityKind::Item,
                shape: "Apple".to_owned(),
                position: [p0_pos.x, p0_pos.y, p0_pos.z],
                parent_net_id: Some(jeans_nid),
                ..Default::default()
            },
            coord.elapsed_ms(),
        )
        .unwrap();
    let apple_oid = coord.world_runtime.registry().get(apple_nid).unwrap().object_id;
    coord.world_runtime.set_item_location(
        apple_nid,
        CreateLocation::Cargo {
            parent_net_id: jeans_oid,
            cargo_idx: 0,
            row: 0,
            col: 0,
            flip: false,
        },
    );

    let mut take_pw = ParamsWriter::with_capacity(64);
    take_pw.write_int(INPUT_UDT_INVENTORY);
    take_pw.write_int(2); // HAND_EVENT
    take_pw.write_int(1); // HandEventID::TAKE
    take_pw.write_network_id(p0_oid);
    take_pw.write_bool(true);
    take_pw.write_int(3); // Cargo(3)
    take_pw.write_network_id(jeans_oid);
    take_pw.write_network_id(apple_oid);
    take_pw.write_int(0);
    take_pw.write_int(0);
    take_pw.write_int(0);
    take_pw.write_bool(false);
    take_pw.write_int(-1); // anim_id

    let tx_before_take = tx_log.borrow().len();
    coord.dispatch_client_udt_entry(
        &mut input,
        peers[0].session,
        &take_pw.into_bytes(),
        peers[0].source,
        &journal,
    );
    assert_eq!(coord.session_hands_item.get(&peers[0].session), Some(&apple_oid));
    let mut saw_take_juncture = false;
    for (dest, wire) in &tx_log.borrow()[tx_before_take..] {
        if *dest != peers[0].source {
            continue;
        }
        let mut used = dec.len() as u64;
        if peers[0]
            .client
            .receive_local(srv_addr, wire, &mut dec, &mut used)
            .is_ok()
            && let Ok(msgs) = decode_message_packet(&dec[24..used as usize])
        {
            saw_take_juncture |= msgs.iter().any(|m| {
                matches!(m, ReplicationMessage::SyncJuncture(sj) if sj.juncture_id == SJ_INVENTORY)
            });
        }
    }
    assert!(
        saw_take_juncture,
        "retail 1.30 HandEventTake from own cargo MUST emit SJ_INVENTORY(5)"
    );

    // HandEventThrow(4) moves apple to ground with Toss and emits SJ_INVENTORY(5).
    let mut throw_pw = ParamsWriter::with_capacity(96);
    throw_pw.write_int(INPUT_UDT_INVENTORY);
    throw_pw.write_int(2); // HAND_EVENT
    throw_pw.write_int(4); // HandEventID::THROW
    throw_pw.write_network_id(p0_oid);
    throw_pw.write_bool(true);
    throw_pw.write_int(4); // src = Hands(4)
    throw_pw.write_network_id(p0_oid);
    throw_pw.write_network_id(apple_oid);
    throw_pw.write_int(-1); // anim_id
    throw_pw.write_int(1); // dst = Ground(1)
    throw_pw.write_network_id(apple_oid);
    throw_pw.write_vec3([p0_pos.x, p0_pos.y + 1.35, p0_pos.z]).unwrap();
    throw_pw.write_float(0.0).unwrap();
    throw_pw.write_float(0.0).unwrap();
    throw_pw.write_float(0.0).unwrap();
    throw_pw.write_float(1.0).unwrap();
    throw_pw.write_float(3.0).unwrap();
    throw_pw.write_float(5.0).unwrap();
    throw_pw.write_float(0.0).unwrap();

    let tx_before_throw = tx_log.borrow().len();
    coord.dispatch_client_udt_entry(
        &mut input,
        peers[0].session,
        &throw_pw.into_bytes(),
        peers[0].source,
        &journal,
    );
    assert!(!coord.session_hands_item.contains_key(&peers[0].session));
    assert!(coord.throws.contains_key(&apple_nid));
    let mut saw_throw_juncture = false;
    for (dest, wire) in &tx_log.borrow()[tx_before_throw..] {
        if *dest != peers[0].source {
            continue;
        }
        let mut used = dec.len() as u64;
        if peers[0]
            .client
            .receive_local(srv_addr, wire, &mut dec, &mut used)
            .is_ok()
            && let Ok(msgs) = decode_message_packet(&dec[24..used as usize])
        {
            saw_throw_juncture |= msgs.iter().any(|m| {
                matches!(m, ReplicationMessage::SyncJuncture(sj) if sj.juncture_id == SJ_INVENTORY)
            });
        }
    }
    assert!(
        saw_throw_juncture,
        "retail 1.30 HandEventThrow MUST emit SJ_INVENTORY(5)"
    );

    // HandEventDrop(3) MUST still emit SJ_INVENTORY(5) with ground coords.
    let drop_item_nid = coord
        .world_runtime
        .spawn_world_object(
            NetworkObjectSpec {
                kind: EntityKind::Item,
                shape: "Plum".to_owned(),
                position: [p0_pos.x, p0_pos.y, p0_pos.z],
                parent_net_id: Some(p0_nid),
                ..Default::default()
            },
            coord.elapsed_ms(),
        )
        .unwrap();
    let drop_item_oid = coord.world_runtime.registry().get(drop_item_nid).unwrap().object_id;
    coord.world_runtime.set_item_location(
        drop_item_nid,
        CreateLocation::Hands {
            parent_net_id: p0_oid,
        },
    );
    coord.session_hands_item.insert(peers[0].session, drop_item_oid);

    let mut drop_pw = ParamsWriter::with_capacity(64);
    drop_pw.write_int(INPUT_UDT_INVENTORY);
    drop_pw.write_int(2); // HAND_EVENT
    drop_pw.write_int(3); // HandEventID::DROP
    drop_pw.write_network_id(p0_oid);
    drop_pw.write_bool(true);
    drop_pw.write_int(4); // Hands(4)
    drop_pw.write_network_id(p0_oid);
    drop_pw.write_network_id(drop_item_oid);
    drop_pw.write_int(7); // anim_id
    drop_pw.write_bool(true); // canPerformDrop
    drop_pw.write_bool(false); // isSet
    drop_pw.write_bool(false); // omitted dst -> server fills Ground

    let tx_before_drop = tx_log.borrow().len();
    coord.dispatch_client_udt_entry(
        &mut input,
        peers[0].session,
        &drop_pw.into_bytes(),
        peers[0].source,
        &journal,
    );
    let mut saw_drop_juncture = false;
    for (dest, wire) in &tx_log.borrow()[tx_before_drop..] {
        if *dest != peers[0].source {
            continue;
        }
        let mut used = dec.len() as u64;
        if peers[0]
            .client
            .receive_local(srv_addr, wire, &mut dec, &mut used)
            .is_ok()
            && let Ok(msgs) = decode_message_packet(&dec[24..used as usize])
        {
            saw_drop_juncture |= msgs.iter().any(|m| {
                matches!(m, ReplicationMessage::SyncJuncture(sj) if sj.juncture_id == SJ_INVENTORY)
            });
        }
    }
    assert!(saw_drop_juncture, "HandEventDrop(3) MUST emit SJ_INVENTORY(5)");

    // InventoryCommandType::USER_RESERVATION_CANCEL (7) must NOT emit SJ_INVENTORY(5).
    let mut cancel_pw = ParamsWriter::with_capacity(16);
    cancel_pw.write_int(INPUT_UDT_INVENTORY);
    cancel_pw.write_int(7);
    let tx_before_cancel = tx_log.borrow().len();
    coord.dispatch_client_udt_entry(
        &mut input,
        peers[0].session,
        &cancel_pw.into_bytes(),
        peers[0].source,
        &journal,
    );
    let mut saw_cancel_juncture = false;
    for (dest, wire) in &tx_log.borrow()[tx_before_cancel..] {
        if *dest != peers[0].source {
            continue;
        }
        let mut used = dec.len() as u64;
        if peers[0]
            .client
            .receive_local(srv_addr, wire, &mut dec, &mut used)
            .is_ok()
            && let Ok(msgs) = decode_message_packet(&dec[24..used as usize])
        {
            saw_cancel_juncture |= msgs.iter().any(|m| {
                matches!(m, ReplicationMessage::SyncJuncture(sj) if sj.juncture_id == SJ_INVENTORY)
            });
        }
    }
    assert!(
        !saw_cancel_juncture,
        "USER_RESERVATION_CANCEL(7) must NOT emit SJ_INVENTORY(5)"
    );
    drop(sp);
    drop(coord);
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn movement_recovers_after_barrier_or_validator_clamp_without_permanent_freeze() {
    use dayz_config::{
        beta_config::DedicatedServerConfig, cli_compat::DedicatedCliArgs,
    };
    use dayz_enforce::{
        storage_file::AsyncFilePlayersDb, world_storage::AsyncWorldObjectStore,
    };
    use dayz_world::{
        replication_wire::{
            NetworkInputChunk, NetworkInputData, ReplicationMessage, UpdateNetworkInputActionsMsg,
        },
        wire_codec::encode_retail_latest_move_pose,
    };
    use std::cell::RefCell;
    use std::rc::Rc;

    let root = diagnostic_report_case();
    let mission_dir = root.join("mpmissions").join("dayzOffline.chernarusplus");
    let persistence_dir = root.join("storage_1");
    std::fs::create_dir_all(&mission_dir).unwrap();
    std::fs::create_dir_all(&persistence_dir).unwrap();
    std::fs::write(
        mission_dir.join("cfgplayerspawnpoints.xml"),
        FALLBACK_CHERNARUS_SPAWN_XML,
    )
    .unwrap();
    std::fs::write(mission_dir.join("types.xml"), "<types/>").unwrap();
    std::fs::write(
        root.join("serverDZ.cfg"),
        "hostname=\"MoveRecover\"; maxPlayers=8; verifySignatures=0; class Missions { class DayZ { template=\"dayzOffline.chernarusplus\"; }; };",
    )
    .unwrap();

    let cfg = DedicatedServerConfig::load_from_server_root(
        &root,
        DedicatedCliArgs {
            config_path: Some(root.join("serverDZ.cfg")),
            persistence_dir: Some(persistence_dir.clone()),
            ..Default::default()
        },
    )
    .unwrap();
    let players_db = AsyncFilePlayersDb::open(&persistence_dir).unwrap();
    let world_store = AsyncWorldObjectStore::open(&persistence_dir).unwrap();
    let mut coord = super::stage4::Stage4Coordinator::from_dedicated_config_live(
        &cfg,
        Some(&root),
        players_db,
        world_store,
        false,
    );
    coord.anti_cheat_enabled = true;
    let journal = Rc::new(RefCell::new(Vec::new()));
    let (_srv_addr, mut input, sp, _tx_log, peers) =
        spawn_paired_multi_peers(1, 38210, &mut coord, &journal);
    let sess0 = peers[0].session;
    let uid0 = peers[0].uid.clone();
    let src0 = peers[0].source;
    let p0_oid = coord.sessions[&sess0].world_object_id.unwrap();
    let start_pos = coord.sessions[&sess0].spawn_pos;
    coord.sessions.get_mut(&sess0).unwrap().client_sim_ready = true;
    coord.sessions.get_mut(&sess0).unwrap().retail_reconciliation_client = true;

    let mut ts = 100u32;
    let mut send_move = |coord: &mut super::stage4::Stage4Coordinator,
                         input: &mut ServerInputRuntime<_, _, _, _>,
                         target: [f32; 3]| {
        ts += 1;
        let lm = encode_retail_latest_move_pose(p0_oid, 1, start_pos, target, None);
        let pkt = ReplicationMessage::UpdateNetworkInputActions(UpdateNetworkInputActionsMsg {
            input_data: NetworkInputData {
                frame_or_timestamp: ts,
                chunks: vec![NetworkInputChunk {
                    chunk_id: 0,
                    ..Default::default()
                }],
            },
            latest_move: lm,
        })
        .encode_framed()
        .unwrap();
        coord.handle_game_message(input, sess0, src0, &pkt, &journal);
    };

    // Initial large step (> max_horiz_step) triggers MovementValidator clamp, starting smooth streak=1.
    let c1 = [start_pos[0] + 15.0, start_pos[1], start_pos[2]];
    let c2 = [start_pos[0] + 15.35, start_pos[1], start_pos[2]];
    let c3 = [start_pos[0] + 15.70, start_pos[1], start_pos[2]];
    let c4 = [start_pos[0] + 16.05, start_pos[1], start_pos[2]];
    send_move(&mut coord, &mut input, c1);
    assert_eq!(coord.sessions[&sess0].collider_clamp_streak, 1);

    // Big teleport mid-streak must reset streak back to 1 instead of recovering.
    send_move(&mut coord, &mut input, [start_pos[0] + 80.0, start_pos[1], start_pos[2]]);
    assert_eq!(coord.sessions[&sess0].collider_clamp_streak, 1);

    // Now 4 smooth consecutive steps recover server position without permanent freeze.
    coord.sessions.get_mut(&sess0).unwrap().collider_clamp_streak = 0;
    coord.sessions.get_mut(&sess0).unwrap().last_client_pos = None;
    send_move(&mut coord, &mut input, c1);
    assert_eq!(coord.sessions[&sess0].collider_clamp_streak, 1);
    send_move(&mut coord, &mut input, c2);
    assert_eq!(coord.sessions[&sess0].collider_clamp_streak, 2);
    send_move(&mut coord, &mut input, c3);
    assert_eq!(coord.sessions[&sess0].collider_clamp_streak, 3);
    send_move(&mut coord, &mut input, c4);
    assert_eq!(coord.sessions[&sess0].collider_clamp_streak, 0);
    let final_pos = coord.enforce_mission.player_sim(&uid0).unwrap().position;
    assert!(
        (final_pos.x - c4[0]).abs() < 0.05 && (final_pos.z - c4[2]).abs() < 0.05,
        "expected server position to recover to {c4:?}, stayed stuck at {final_pos:?}"
    );
    drop(sp);
    drop(coord);
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn single_door_static_building_opens_with_unmapped_component_and_infected_hit_respects_wall_height_and_clamp() {
    use dayz_config::{
        beta_config::DedicatedServerConfig, cli_compat::DedicatedCliArgs,
    };
    use dayz_enforce::{
        storage_file::AsyncFilePlayersDb, world_storage::AsyncWorldObjectStore,
    };
    use dayz_world::{
        StaticBuildingCollider, StaticBuildingColliderIndex, StaticBuildingDoorIndex,
        StaticBuildingInstance, StaticBuildingModel,
        creature_ai::CreatureKind,
        entity::{EntityKind, NetworkObjectSpec},
    };
    use std::cell::RefCell;
    use std::collections::HashMap;
    use std::rc::Rc;

    let root = diagnostic_report_case();
    let mission_dir = root.join("mpmissions").join("dayzOffline.chernarusplus");
    let persistence_dir = root.join("storage_1");
    std::fs::create_dir_all(&mission_dir).unwrap();
    std::fs::create_dir_all(&persistence_dir).unwrap();
    std::fs::write(
        mission_dir.join("cfgplayerspawnpoints.xml"),
        FALLBACK_CHERNARUS_SPAWN_XML,
    )
    .unwrap();
    std::fs::write(mission_dir.join("types.xml"), "<types/>").unwrap();
    std::fs::write(
        root.join("serverDZ.cfg"),
        "hostname=\"DoorAndHitGuard\"; maxPlayers=8; verifySignatures=0; class Missions { class DayZ { template=\"dayzOffline.chernarusplus\"; }; };",
    )
    .unwrap();

    let cfg = DedicatedServerConfig::load_from_server_root(
        &root,
        DedicatedCliArgs {
            config_path: Some(root.join("serverDZ.cfg")),
            persistence_dir: Some(persistence_dir.clone()),
            ..Default::default()
        },
    )
    .unwrap();
    let players_db = AsyncFilePlayersDb::open(&persistence_dir).unwrap();
    let world_store = AsyncWorldObjectStore::open(&persistence_dir).unwrap();
    let mut coord = super::stage4::Stage4Coordinator::from_dedicated_config_live(
        &cfg,
        Some(&root),
        players_db,
        world_store,
        false,
    );
    let journal = Rc::new(RefCell::new(Vec::new()));
    let (_srv_addr, mut input, sp, _tx_log, peers) =
        spawn_paired_multi_peers(1, 38220, &mut coord, &journal);
    let sess0 = peers[0].session;
    let uid0 = peers[0].uid.clone();
    let dpnid0 = coord.sessions[&sess0].dpnid.max(1) as u32;
    let src0 = peers[0].source;
    let p0_pos = coord.enforce_mission.player_sim(&uid0).unwrap().position;

    // 1. Single-door static building with unmapped ViewGeo component resolves via single_door_fallback.
    let static_oid = 0x8004_0000_1234_5678u64;
    coord.static_building_doors = StaticBuildingDoorIndex::from_parts(
        vec![StaticBuildingModel {
            class_name: "land_guardhouse".to_owned(),
            door_count: 1,
            anim_count: 1,
            door_to_anim: vec![0],
            component_to_door: HashMap::new(),
        }],
        vec![StaticBuildingInstance {
            object_id: static_oid,
            position: [p0_pos.x + 2.0, p0_pos.y, p0_pos.z],
            model_idx: 0,
        }],
    );
    assert!(coord.handle_static_door_action(
        &mut input,
        sess0,
        static_oid,
        None,
        99, // unmapped component index
        None,
        Some([p0_pos.x + 2.0, p0_pos.y + 1.0, p0_pos.z]),
        Some(true),
        &[],
        src0,
        &journal,
    ));
    assert_eq!(coord.static_door_states.get(&static_oid).map(Vec::as_slice), Some(&[true][..]));

    // 2. Infected hit must be blocked when player is mid-clamp, behind a wall mesh, or >1.8m higher.
    let z_pos = [p0_pos.x, p0_pos.y, p0_pos.z + 1.4];
    let cid = coord
        .creature_ai
        .spawn_agent(CreatureKind::Infected, "ZmbM_PatrolNormal_Autumn", z_pos, 10.0, None)
        .unwrap();
    let net_id = coord
        .world_runtime
        .spawn_world_object(
            NetworkObjectSpec {
                kind: EntityKind::DayZCreature,
                shape: "ZmbM_PatrolNormal_Autumn".to_owned(),
                position: z_pos,
                orientation: super::stage5::yaw_to_mat3(0.0),
                scale: 1.0,
                parent_net_id: None,
                local: false,
                initial_flags: 0,
            },
            coord.elapsed_ms(),
        )
        .unwrap();
    let obj_id = coord.world_runtime.registry().get(net_id).unwrap().object_id;
    coord.creature_ai.bind_net_id(cid, net_id);
    coord.creature_by_object_id.insert(obj_id, cid);
    coord.creature_by_net_id.insert(net_id, cid);
    coord.creature_bindings.insert(cid, (net_id, obj_id));
    coord.tick_world(&mut input, 10, &journal);
    assert!(
        coord
            .world_runtime
            .client_bubble(dpnid0)
            .is_some_and(|b| b.is_entity_created(net_id))
    );
    coord.session_creature_synced.entry(sess0).or_default().insert(cid);

    // Put a solid mesh wall right between zombie (z + 1.4) and player (z).
    coord.static_building_colliders = StaticBuildingColliderIndex::from_solid_boxes(vec![
        StaticBuildingCollider {
            building_oid: 0x8004_0000_9999_0001,
            min: [p0_pos.x - 3.0, p0_pos.y - 1.0, p0_pos.z + 0.5],
            max: [p0_pos.x + 3.0, p0_pos.y + 4.0, p0_pos.z + 0.9],
        },
    ]);
    let _ = coord.creature_ai.apply_damage_with_attacker(cid, 1.0, Some(u64::from(dpnid0)));
    coord.enforce_mission.player_sim_mut(&uid0).unwrap().vitals.health = 100.0;
    for i in 0..15 {
        let t = coord.elapsed_ms() + (i + 1) * 50;
        coord.step_creature_ai(&mut input, t, 0.05, &journal);
    }
    assert_eq!(
        coord.enforce_mission.player_sim(&uid0).unwrap().vitals.health,
        100.0,
        "infected hit through solid building mesh wall must deal zero damage"
    );

    // Remove wall, raise player +2.5m vertically -> height guard must reject hit.
    coord.static_building_colliders = StaticBuildingColliderIndex::empty();
    coord.enforce_mission.player_sim_mut(&uid0).unwrap().position.y = p0_pos.y + 2.5;
    for i in 15..30 {
        let t = coord.elapsed_ms() + (i + 1) * 50;
        coord.step_creature_ai(&mut input, t, 0.05, &journal);
    }
    assert_eq!(
        coord.enforce_mission.player_sim(&uid0).unwrap().vitals.health,
        100.0,
        "infected hit with >1.8m vertical delta must deal zero damage"
    );

    // Restore player height, set collider_clamp_streak = 2 -> clamp divergence guard rejects hit.
    coord.enforce_mission.player_sim_mut(&uid0).unwrap().position.y = p0_pos.y;
    coord.sessions.get_mut(&sess0).unwrap().collider_clamp_streak = 2;
    for i in 30..45 {
        let t = coord.elapsed_ms() + (i + 1) * 50;
        coord.step_creature_ai(&mut input, t, 0.05, &journal);
    }
    assert_eq!(
        coord.enforce_mission.player_sim(&uid0).unwrap().vitals.health,
        100.0,
        "infected hit while collider_clamp_streak > 0 must deal zero damage"
    );

    drop(sp);
    drop(coord);
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn update_dayz_player_rejected_disconnect_recovers_smoothly_and_constrain_step_recovers_4_ticks() {
    use dayz_config::{
        beta_config::DedicatedServerConfig, cli_compat::DedicatedCliArgs,
    };
    use dayz_enforce::{
        storage_file::AsyncFilePlayersDb, world_storage::AsyncWorldObjectStore,
    };
    use dayz_world::{
        StaticBuildingCollider, StaticBuildingColliderIndex,
        replication_wire::{
            NetworkInputChunk, NetworkInputData, ReplicationMessage, UpdateDayZPlayerMsg,
            UpdateNetworkInputActionsMsg,
        },
        wire_codec::{encode_dayz_player_update_state_array, encode_retail_latest_move_pose},
    };
    use std::cell::RefCell;
    use std::rc::Rc;

    let root = diagnostic_report_case();
    let mission_dir = root.join("mpmissions").join("dayzOffline.chernarusplus");
    let persistence_dir = root.join("storage_1");
    std::fs::create_dir_all(&mission_dir).unwrap();
    std::fs::create_dir_all(&persistence_dir).unwrap();
    std::fs::write(
        mission_dir.join("cfgplayerspawnpoints.xml"),
        FALLBACK_CHERNARUS_SPAWN_XML,
    )
    .unwrap();
    std::fs::write(mission_dir.join("types.xml"), "<types/>").unwrap();
    std::fs::write(
        root.join("serverDZ.cfg"),
        "hostname=\"UpdatePersonRecover\"; maxPlayers=8; verifySignatures=0; class Missions { class DayZ { template=\"dayzOffline.chernarusplus\"; }; };",
    )
    .unwrap();

    let cfg = DedicatedServerConfig::load_from_server_root(
        &root,
        DedicatedCliArgs {
            config_path: Some(root.join("serverDZ.cfg")),
            persistence_dir: Some(persistence_dir.clone()),
            ..Default::default()
        },
    )
    .unwrap();
    let players_db = AsyncFilePlayersDb::open(&persistence_dir).unwrap();
    let world_store = AsyncWorldObjectStore::open(&persistence_dir).unwrap();
    let mut coord = super::stage4::Stage4Coordinator::from_dedicated_config_live(
        &cfg,
        Some(&root),
        players_db,
        world_store,
        false,
    );
    coord.anti_cheat_enabled = true;
    let journal = Rc::new(RefCell::new(Vec::new()));
    let (_srv_addr, mut input, sp, _tx_log, peers) =
        spawn_paired_multi_peers(1, 38230, &mut coord, &journal);
    let sess0 = peers[0].session;
    let uid0 = peers[0].uid.clone();
    let src0 = peers[0].source;
    let p0_oid = coord.sessions[&sess0].world_object_id.unwrap();
    let start_pos = coord.sessions[&sess0].spawn_pos;
    coord.sessions.get_mut(&sess0).unwrap().client_sim_ready = true;
    coord.sessions.get_mut(&sess0).unwrap().retail_reconciliation_client = true;

    let send_upd = |coord: &mut super::stage4::Stage4Coordinator,
                    input: &mut ServerInputRuntime<_, _, _, _>,
                    pos: [f32; 3]| {
        let state = encode_dayz_player_update_state_array(pos, [0.0, 0.0, 0.0, 1.0]);
        let pkt = ReplicationMessage::UpdateDayZPlayer(UpdateDayZPlayerMsg {
            object_id: p0_oid,
            update_state: Some(state.to_vec()),
            input_for_remotes: None,
        })
        .encode_framed()
        .unwrap();
        coord.handle_game_message(input, sess0, src0, &pkt, &journal);
    };

    // 1. A 30m lag jump (> 25m teleport_distance_meters -> RejectedDisconnect) must NOT kick on tick 1;
    //    it steps smoothly toward target on ticks 1-3 and recovers on tick 4.
    let c1 = [start_pos[0] + 30.0, start_pos[1], start_pos[2]];
    let c2 = [start_pos[0] + 30.35, start_pos[1], start_pos[2]];
    let c3 = [start_pos[0] + 30.70, start_pos[1], start_pos[2]];
    let c4 = [start_pos[0] + 31.05, start_pos[1], start_pos[2]];
    send_upd(&mut coord, &mut input, c1);
    assert!(coord.sessions.contains_key(&sess0), "tick 1 lag jump must not kick");
    assert_eq!(coord.sessions[&sess0].collider_clamp_streak, 1);
    send_upd(&mut coord, &mut input, c2);
    assert!(coord.sessions.contains_key(&sess0), "tick 2 must not kick");
    assert_eq!(coord.sessions[&sess0].collider_clamp_streak, 2);
    send_upd(&mut coord, &mut input, c3);
    assert!(coord.sessions.contains_key(&sess0), "tick 3 must not kick");
    assert_eq!(coord.sessions[&sess0].collider_clamp_streak, 3);
    send_upd(&mut coord, &mut input, c4);
    assert!(coord.sessions.contains_key(&sess0), "tick 4 must recover");
    assert_eq!(coord.sessions[&sess0].collider_clamp_streak, 0);
    let recovered_pos = coord.enforce_mission.player_sim(&uid0).unwrap().position;
    assert!(
        (recovered_pos.x - c4[0]).abs() < 0.05 && (recovered_pos.z - c4[2]).abs() < 0.05,
        "expected UpdateDayZPlayer to recover to {c4:?}, got {recovered_pos:?}"
    );

    // 2. constrain_step 4-tick divergence across a static building collider recovers on both
    //    UpdateDayZPlayer and UpdateNetworkInputActions without trapping the player.
    let base = coord.sessions[&sess0].spawn_pos;
    coord.static_building_colliders = StaticBuildingColliderIndex::from_solid_boxes(vec![
        StaticBuildingCollider {
            building_oid: 0x8004_0000_2222_3333,
            min: [base[0] - 5.0, base[1] - 1.0, base[2] + 0.5],
            max: [base[0] + 5.0, base[1] + 4.0, base[2] + 4.0],
        },
    ]);
    let s1 = [base[0], base[1], base[2] + 0.70];
    let s2 = [base[0], base[1], base[2] + 1.05];
    let s3 = [base[0], base[1], base[2] + 1.40];
    let s4 = [base[0], base[1], base[2] + 1.75];
    send_upd(&mut coord, &mut input, s1);
    assert_eq!(coord.sessions[&sess0].collider_clamp_streak, 1);
    send_upd(&mut coord, &mut input, s2);
    assert_eq!(coord.sessions[&sess0].collider_clamp_streak, 2);
    send_upd(&mut coord, &mut input, s3);
    assert_eq!(coord.sessions[&sess0].collider_clamp_streak, 3);
    send_upd(&mut coord, &mut input, s4);
    assert_eq!(coord.sessions[&sess0].collider_clamp_streak, 0);
    let after_upd_pos = coord.sessions[&sess0].spawn_pos;
    assert!((after_upd_pos[2] - s4[2]).abs() < 0.05);

    // Also verify UpdateNetworkInputActions 4-tick constrain_step recovery.
    let base2 = coord.sessions[&sess0].spawn_pos;
    let m1 = [base2[0], base2[1], base2[2] + 0.70];
    let m2 = [base2[0], base2[1], base2[2] + 1.05];
    let m3 = [base2[0], base2[1], base2[2] + 1.40];
    let m4 = [base2[0], base2[1], base2[2] + 1.75];
    coord.static_building_colliders = StaticBuildingColliderIndex::from_solid_boxes(vec![
        StaticBuildingCollider {
            building_oid: 0x8004_0000_2222_4444,
            min: [base2[0] - 5.0, base2[1] - 1.0, base2[2] + 0.5],
            max: [base2[0] + 5.0, base2[1] + 4.0, base2[2] + 4.0],
        },
    ]);
    let mut ts = 200u32;
    let mut send_input_move = |coord: &mut super::stage4::Stage4Coordinator,
                               input: &mut ServerInputRuntime<_, _, _, _>,
                               target: [f32; 3]| {
        ts += 1;
        let lm = encode_retail_latest_move_pose(p0_oid, 1, base2, target, None);
        let pkt = ReplicationMessage::UpdateNetworkInputActions(UpdateNetworkInputActionsMsg {
            input_data: NetworkInputData {
                frame_or_timestamp: ts,
                chunks: vec![NetworkInputChunk {
                    chunk_id: 0,
                    ..Default::default()
                }],
            },
            latest_move: lm,
        })
        .encode_framed()
        .unwrap();
        coord.handle_game_message(input, sess0, src0, &pkt, &journal);
    };
    send_input_move(&mut coord, &mut input, m1);
    assert_eq!(coord.sessions[&sess0].collider_clamp_streak, 1);
    send_input_move(&mut coord, &mut input, m2);
    assert_eq!(coord.sessions[&sess0].collider_clamp_streak, 2);
    send_input_move(&mut coord, &mut input, m3);
    assert_eq!(coord.sessions[&sess0].collider_clamp_streak, 3);
    send_input_move(&mut coord, &mut input, m4);
    assert_eq!(coord.sessions[&sess0].collider_clamp_streak, 0);
    assert!((coord.sessions[&sess0].spawn_pos[2] - m4[2]).abs() < 0.05);

    // 3. Gross teleport exploit (> 500m) on UpdateDayZPlayer must still disconnect.
    coord.static_building_colliders = StaticBuildingColliderIndex::empty();
    send_upd(
        &mut coord,
        &mut input,
        [m4[0] + 2000.0, m4[1], m4[2] + 2000.0],
    );
    assert!(
        !coord.sessions.contains_key(&sess0),
        "gross out-of-envelope teleport exploit must still disconnect"
    );

    drop(sp);
    drop(coord);
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn infected_hit_los_respects_player_stance_behind_low_cover_and_logs_blocked_hits() {
    use dayz_config::{
        beta_config::DedicatedServerConfig, cli_compat::DedicatedCliArgs,
    };
    use dayz_enforce::{
        player_sim::PlayerStance,
        storage_file::AsyncFilePlayersDb,
        world_storage::AsyncWorldObjectStore,
    };
    use dayz_world::{
        StaticBuildingCollider, StaticBuildingColliderIndex,
        creature_ai::CreatureKind,
        entity::{EntityKind, NetworkObjectSpec},
    };
    use std::cell::RefCell;
    use std::rc::Rc;

    let root = diagnostic_report_case();
    let mission_dir = root.join("mpmissions").join("dayzOffline.chernarusplus");
    let persistence_dir = root.join("storage_1");
    std::fs::create_dir_all(&mission_dir).unwrap();
    std::fs::create_dir_all(&persistence_dir).unwrap();
    std::fs::write(
        mission_dir.join("cfgplayerspawnpoints.xml"),
        FALLBACK_CHERNARUS_SPAWN_XML,
    )
    .unwrap();
    std::fs::write(mission_dir.join("types.xml"), "<types/>").unwrap();
    std::fs::write(
        root.join("serverDZ.cfg"),
        "hostname=\"StanceLos\"; maxPlayers=8; verifySignatures=0; class Missions { class DayZ { template=\"dayzOffline.chernarusplus\"; }; };",
    )
    .unwrap();

    let cfg = DedicatedServerConfig::load_from_server_root(
        &root,
        DedicatedCliArgs {
            config_path: Some(root.join("serverDZ.cfg")),
            persistence_dir: Some(persistence_dir.clone()),
            ..Default::default()
        },
    )
    .unwrap();
    let players_db = AsyncFilePlayersDb::open(&persistence_dir).unwrap();
    let world_store = AsyncWorldObjectStore::open(&persistence_dir).unwrap();
    let mut coord = super::stage4::Stage4Coordinator::from_dedicated_config_live(
        &cfg,
        Some(&root),
        players_db,
        world_store,
        false,
    );
    let journal = Rc::new(RefCell::new(Vec::new()));
    let (_srv_addr, mut input, sp, _tx_log, peers) =
        spawn_paired_multi_peers(1, 38240, &mut coord, &journal);
    let sess0 = peers[0].session;
    let uid0 = peers[0].uid.clone();
    let dpnid0 = coord.sessions[&sess0].dpnid.max(1) as u32;
    let p0_pos = coord.enforce_mission.player_sim(&uid0).unwrap().position;

    let z_pos = [p0_pos.x, p0_pos.y, p0_pos.z + 1.3];
    let cid = coord
        .creature_ai
        .spawn_agent(CreatureKind::Infected, "ZmbM_PatrolNormal_Autumn", z_pos, 10.0, None)
        .unwrap();
    let net_id = coord
        .world_runtime
        .spawn_world_object(
            NetworkObjectSpec {
                kind: EntityKind::DayZCreature,
                shape: "ZmbM_PatrolNormal_Autumn".to_owned(),
                position: z_pos,
                orientation: super::stage5::yaw_to_mat3(std::f32::consts::PI),
                scale: 1.0,
                parent_net_id: None,
                local: false,
                initial_flags: 0,
            },
            coord.elapsed_ms(),
        )
        .unwrap();
    let obj_id = coord.world_runtime.registry().get(net_id).unwrap().object_id;
    coord.creature_ai.bind_net_id(cid, net_id);
    coord.creature_by_object_id.insert(obj_id, cid);
    coord.creature_by_net_id.insert(net_id, cid);
    coord.creature_bindings.insert(cid, (net_id, obj_id));
    coord.tick_world(&mut input, 10, &journal);
    coord.session_creature_synced.entry(sess0).or_default().insert(cid);
    coord.sessions.get_mut(&sess0).unwrap().spawn_protected_until_ms = 0;

    // 1.05m low cover between zombie (z + 1.3) and player (z).
    coord.static_building_colliders = StaticBuildingColliderIndex::from_solid_boxes(vec![
        StaticBuildingCollider {
            building_oid: 0x8004_0000_9999_0002,
            min: [p0_pos.x - 10.0, p0_pos.y - 0.5, p0_pos.z + 0.2],
            max: [p0_pos.x + 10.0, p0_pos.y + 1.05, p0_pos.z + 0.6],
        },
    ]);
    let _ = coord
        .creature_ai
        .apply_damage_with_attacker(cid, 1.0, Some(u64::from(dpnid0)));

    // Prone & Crouch are shielded by 1.05m cover; Erect stands above it and gets hit.
    for stance in [PlayerStance::Prone, PlayerStance::Crouch] {
        coord.enforce_mission.player_sim_mut(&uid0).unwrap().stance = stance;
        coord.enforce_mission.player_sim_mut(&uid0).unwrap().vitals.health = 100.0;
        let los_logs_before = coord.infected_los_log_count;
        for i in 0..40 {
            let t = coord.elapsed_ms() + (i + 1) * 50;
            coord.step_creature_ai(&mut input, t, 0.05, &journal);
        }
        assert_eq!(
            coord.enforce_mission.player_sim(&uid0).unwrap().vitals.health,
            100.0,
            "{stance:?} player behind 1.05m low cover must not be hit"
        );
        assert!(
            coord.infected_los_log_count > los_logs_before,
            "expected [stage4] infected_hit_blocked_los log for blocked {stance:?} hit"
        );
    }

    coord.enforce_mission.player_sim_mut(&uid0).unwrap().stance = PlayerStance::Erect;
    coord.enforce_mission.player_sim_mut(&uid0).unwrap().vitals.health = 100.0;
    for i in 0..40 {
        let t = coord.elapsed_ms() + (i + 1) * 50;
        coord.step_creature_ai(&mut input, t, 0.05, &journal);
        if coord.enforce_mission.player_sim(&uid0).unwrap().vitals.health < 100.0 {
            break;
        }
    }
    assert!(
        coord.enforce_mission.player_sim(&uid0).unwrap().vitals.health < 100.0,
        "erect player standing over 1.05m low cover should be hit"
    );

    // Mid-torso 0.5m check when dy_abs > 0.5: lower player -0.8m behind waist-level cover
    // (1.2m ray clears cover > max_y, while 0.5m mid-torso ray intersects it).
    coord.enforce_mission.player_sim_mut(&uid0).unwrap().position.y = p0_pos.y - 0.8;
    coord.static_building_colliders = StaticBuildingColliderIndex::from_solid_boxes(vec![
        StaticBuildingCollider {
            building_oid: 0x8004_0000_9999_0003,
            min: [p0_pos.x - 10.0, p0_pos.y - 0.5, p0_pos.z + 0.2],
            max: [p0_pos.x + 10.0, p0_pos.y + 0.5, p0_pos.z + 0.6],
        },
    ]);
    coord.enforce_mission.player_sim_mut(&uid0).unwrap().vitals.health = 100.0;
    let los_logs_elev = coord.infected_los_log_count;
    for i in 0..40 {
        let t = coord.elapsed_ms() + (i + 1) * 50;
        coord.step_creature_ai(&mut input, t, 0.05, &journal);
    }
    assert_eq!(
        coord.enforce_mission.player_sim(&uid0).unwrap().vitals.health,
        100.0,
        "mid-torso +0.5m occlusion with dy_abs > 0.5 must block ghost hit"
    );
    assert!(coord.infected_los_log_count > los_logs_elev);

    drop(sp);
    drop(coord);
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn door_failure_logging_persists_past_200_toggles_and_interact_building_routes_dynamic_and_multi_fallback() {
    use dayz_config::{
        beta_config::DedicatedServerConfig, cli_compat::DedicatedCliArgs,
    };
    use dayz_enforce::{
        storage_file::AsyncFilePlayersDb, world_storage::AsyncWorldObjectStore,
    };
    use dayz_world::{
        StaticBuildingDoorIndex, StaticBuildingInstance, StaticBuildingModel,
        entity::{EntityKind, NetworkObjectSpec},
        replication_wire::{INPUT_UDT_STANDARD_ACTION_START, InteractBuildingMsg, ReplicationMessage},
        wire_codec::ParamsWriter,
    };
    use std::cell::RefCell;
    use std::collections::HashMap;
    use std::rc::Rc;

    let root = diagnostic_report_case();
    let mission_dir = root.join("mpmissions").join("dayzOffline.chernarusplus");
    let persistence_dir = root.join("storage_1");
    std::fs::create_dir_all(&mission_dir).unwrap();
    std::fs::create_dir_all(&persistence_dir).unwrap();
    std::fs::write(
        mission_dir.join("cfgplayerspawnpoints.xml"),
        FALLBACK_CHERNARUS_SPAWN_XML,
    )
    .unwrap();
    std::fs::write(mission_dir.join("types.xml"), "<types/>").unwrap();
    std::fs::write(
        root.join("serverDZ.cfg"),
        "hostname=\"DoorLogAndFallback\"; maxPlayers=8; verifySignatures=0; class Missions { class DayZ { template=\"dayzOffline.chernarusplus\"; }; };",
    )
    .unwrap();

    let cfg = DedicatedServerConfig::load_from_server_root(
        &root,
        DedicatedCliArgs {
            config_path: Some(root.join("serverDZ.cfg")),
            persistence_dir: Some(persistence_dir.clone()),
            ..Default::default()
        },
    )
    .unwrap();
    let players_db = AsyncFilePlayersDb::open(&persistence_dir).unwrap();
    let world_store = AsyncWorldObjectStore::open(&persistence_dir).unwrap();
    let mut coord = super::stage4::Stage4Coordinator::from_dedicated_config_live(
        &cfg,
        Some(&root),
        players_db,
        world_store,
        false,
    );
    let journal = Rc::new(RefCell::new(Vec::new()));
    let (_srv_addr, mut input, sp, _tx_log, peers) =
        spawn_paired_multi_peers(1, 38250, &mut coord, &journal);
    let sess0 = peers[0].session;
    let src0 = peers[0].source;
    let p0_pos = coord
        .enforce_mission
        .player_sim(&peers[0].uid)
        .unwrap()
        .position;

    let static_single_oid = 0x8004_0000_AAAA_0001u64;
    let static_multi_oid = 0x8004_0000_AAAA_0002u64;
    let static_bad_anim_oid = 0x8004_0000_AAAA_0003u64;
    coord.static_building_doors = StaticBuildingDoorIndex::from_parts(
        vec![
            StaticBuildingModel {
                class_name: "land_shed_single".to_owned(),
                door_count: 1,
                anim_count: 1,
                door_to_anim: vec![0],
                component_to_door: HashMap::new(),
            },
            StaticBuildingModel {
                class_name: "land_container_1bo".to_owned(),
                door_count: 2,
                anim_count: 2,
                door_to_anim: vec![0, 1],
                component_to_door: HashMap::new(),
            },
            StaticBuildingModel {
                class_name: "land_multi_static_nocomp".to_owned(),
                door_count: 3,
                anim_count: 3,
                door_to_anim: vec![0, 1, 2],
                component_to_door: HashMap::new(),
            },
            StaticBuildingModel {
                class_name: "land_broken_anim".to_owned(),
                door_count: 1,
                anim_count: 1,
                door_to_anim: vec![9], // out of bounds -> encode_model_door_update_packet returns None
                component_to_door: HashMap::new(),
            },
        ],
        vec![
            StaticBuildingInstance {
                object_id: static_single_oid,
                position: [p0_pos.x + 2.0, p0_pos.y, p0_pos.z],
                model_idx: 0,
            },
            StaticBuildingInstance {
                object_id: static_multi_oid,
                position: [p0_pos.x + 3.0, p0_pos.y, p0_pos.z],
                model_idx: 2,
            },
            StaticBuildingInstance {
                object_id: static_bad_anim_oid,
                position: [p0_pos.x + 1.5, p0_pos.y, p0_pos.z],
                model_idx: 3,
            },
        ],
    );

    // 1. Toggle a valid static door >200 times -> door_toggle_log_count caps at 80, door_fail_log_count stays 0.
    for _ in 0..210 {
        assert!(coord.handle_static_door_action(
            &mut input,
            sess0,
            static_single_oid,
            None,
            0,
            None,
            None,
            None,
            &[],
            src0,
            &journal,
        ));
    }
    assert_eq!(coord.door_toggle_log_count, 80);
    assert_eq!(coord.door_fail_log_count, 0);

    // 2. Door failures still increment door_fail_log_count after >200 toggles & saturated udt_log_count.
    coord.udt_log_count = 100;

    // 2a. InteractBuilding with ib.door < 0 logs interact_building_invalid_door.
    let invalid_ib = ReplicationMessage::InteractBuilding(InteractBuildingMsg {
        building: static_single_oid,
        door: -1,
    })
    .encode_framed()
    .unwrap();
    coord.handle_game_message(&mut input, sess0, src0, &invalid_ib, &journal);
    assert_eq!(coord.door_fail_log_count, 1);

    // 2b. InteractBuilding on unknown building logs both static resolve_door=None and dynamic/unresolved failure.
    let unknown_ib = ReplicationMessage::InteractBuilding(InteractBuildingMsg {
        building: 0xDEAD_BEEF,
        door: 0,
    })
    .encode_framed()
    .unwrap();
    coord.handle_game_message(&mut input, sess0, src0, &unknown_ib, &journal);
    assert!(coord.door_fail_log_count >= 3);

    // 2c. Model-backed building whose encode_model_door_update_packet fails logs static_door_encode_failed
    //     and InteractBuilding must NOT fall through to gameplay_rpc.
    let fails_before_encode = coord.door_fail_log_count;
    let bad_anim_ib = ReplicationMessage::InteractBuilding(InteractBuildingMsg {
        building: static_bad_anim_oid,
        door: 0,
    })
    .encode_framed()
    .unwrap();
    coord.handle_game_message(&mut input, sess0, src0, &bad_anim_ib, &journal);
    assert_eq!(coord.door_fail_log_count, fails_before_encode + 1);

    // 2d. resolve_action ActionOpenDoors(263) on unresolved target logs door_unresolved even with udt_log_count >= 40.
    let fails_before_udt = coord.door_fail_log_count;
    let mut udt_pw = ParamsWriter::with_capacity(32);
    udt_pw.write_int(INPUT_UDT_STANDARD_ACTION_START);
    udt_pw.write_int(263); // ActionOpenDoors
    udt_pw.write_network_id(0xBEEF_CAFE);
    udt_pw.write_int(0); // null targetParent
    udt_pw.write_int(0); // component_idx
    udt_pw.write_vec3([p0_pos.x, p0_pos.y + 1.0, p0_pos.z]).unwrap();
    udt_pw.write_int(77); // ack_id
    coord.dispatch_client_udt_entry(&mut input, sess0, &udt_pw.into_bytes(), src0, &journal);
    assert!(coord.door_fail_log_count > fails_before_udt);

    // 3. InteractBuilding routes dynamic EntityKind::Building ("Land_Container_1Bo_DE") through handle_static_door_action.
    let cont_nid = coord
        .world_runtime
        .spawn_world_object(
            NetworkObjectSpec {
                kind: EntityKind::Building,
                shape: "Land_Container_1Bo_DE".to_owned(),
                position: [p0_pos.x + 2.0, p0_pos.y, p0_pos.z + 2.0],
                ..Default::default()
            },
            coord.elapsed_ms(),
        )
        .unwrap();
    let cont_oid = coord.world_runtime.registry().get(cont_nid).unwrap().object_id;
    let dyn_ib = ReplicationMessage::InteractBuilding(InteractBuildingMsg {
        building: cont_oid,
        door: 1,
    })
    .encode_framed()
    .unwrap();
    coord.handle_game_message(&mut input, sess0, src0, &dyn_ib, &journal);
    assert_eq!(
        coord.static_door_states.get(&cont_oid).map(Vec::as_slice),
        Some(&[false, true][..])
    );

    // 4. Static multi-door building with empty component_to_door and anchors resolves via static_multi_fallback.
    assert!(coord.handle_static_door_action(
        &mut input,
        sess0,
        static_multi_oid,
        None,
        4, // 4 % 3 == 1
        None,
        None,
        Some(true),
        &[],
        src0,
        &journal,
    ));
    assert_eq!(
        coord.static_door_states.get(&static_multi_oid).map(Vec::as_slice),
        Some(&[false, true, false][..])
    );
    // Second open request with same component_idx=4 prefers closed door 0 (!= want_open).
    assert!(coord.handle_static_door_action(
        &mut input,
        sess0,
        static_multi_oid,
        None,
        4,
        None,
        None,
        Some(true),
        &[],
        src0,
        &journal,
    ));
    assert_eq!(
        coord.static_door_states.get(&static_multi_oid).map(Vec::as_slice),
        Some(&[true, true, false][..])
    );

    drop(sp);
    drop(coord);
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn update_dayz_player_disconnects_immediately_on_nan_and_infinity() {
    use dayz_config::{
        beta_config::DedicatedServerConfig, cli_compat::DedicatedCliArgs,
    };
    use dayz_enforce::{
        storage_file::AsyncFilePlayersDb, world_storage::AsyncWorldObjectStore,
    };
    use dayz_world::{
        replication_wire::{ReplicationMessage, UpdateDayZPlayerMsg},
        wire_codec::encode_dayz_player_update_state_array,
    };
    use std::cell::RefCell;
    use std::rc::Rc;

    let root = diagnostic_report_case();
    let mission_dir = root.join("mpmissions").join("dayzOffline.chernarusplus");
    let persistence_dir = root.join("storage_1");
    std::fs::create_dir_all(&mission_dir).unwrap();
    std::fs::create_dir_all(&persistence_dir).unwrap();
    std::fs::write(
        mission_dir.join("cfgplayerspawnpoints.xml"),
        FALLBACK_CHERNARUS_SPAWN_XML,
    )
    .unwrap();
    std::fs::write(mission_dir.join("types.xml"), "<types/>").unwrap();
    std::fs::write(
        root.join("serverDZ.cfg"),
        "hostname=\"NonFiniteKick\"; maxPlayers=8; verifySignatures=0; class Missions { class DayZ { template=\"dayzOffline.chernarusplus\"; }; };",
    )
    .unwrap();

    let cfg = DedicatedServerConfig::load_from_server_root(
        &root,
        DedicatedCliArgs {
            config_path: Some(root.join("serverDZ.cfg")),
            persistence_dir: Some(persistence_dir.clone()),
            ..Default::default()
        },
    )
    .unwrap();
    let players_db = AsyncFilePlayersDb::open(&persistence_dir).unwrap();
    let world_store = AsyncWorldObjectStore::open(&persistence_dir).unwrap();
    let mut coord = super::stage4::Stage4Coordinator::from_dedicated_config_live(
        &cfg,
        Some(&root),
        players_db,
        world_store,
        false,
    );
    coord.anti_cheat_enabled = true;
    let journal = Rc::new(RefCell::new(Vec::new()));
    let (_srv_addr, mut input, sp, _tx_log, peers) =
        spawn_paired_multi_peers(2, 38260, &mut coord, &journal);

    // Peer 0 sends raw wire f32::NAN in UpdateDayZPlayer -> must disconnect immediately
    // (not masked by constrain_step).
    let sess0 = peers[0].session;
    let oid0 = coord.sessions[&sess0].world_object_id.unwrap();
    let pos0 = coord.sessions[&sess0].spawn_pos;
    let mut nan_state = encode_dayz_player_update_state_array(pos0, [0.0, 0.0, 0.0, 1.0]);
    nan_state[2..6].copy_from_slice(&f32::NAN.to_le_bytes());
    let nan_pkt = ReplicationMessage::UpdateDayZPlayer(UpdateDayZPlayerMsg {
        object_id: oid0,
        update_state: Some(nan_state.to_vec()),
        input_for_remotes: None,
    })
    .encode_framed()
    .unwrap();
    coord.handle_game_message(&mut input, sess0, peers[0].source, &nan_pkt, &journal);
    assert!(
        !coord.sessions.contains_key(&sess0),
        "UpdateDayZPlayer with f32::NAN must disconnect immediately"
    );

    // Peer 1 sends raw wire f32::INFINITY in UpdateDayZPlayer -> must disconnect immediately.
    let sess1 = peers[1].session;
    let oid1 = coord.sessions[&sess1].world_object_id.unwrap();
    let pos1 = coord.sessions[&sess1].spawn_pos;
    let mut inf_state = encode_dayz_player_update_state_array(pos1, [0.0, 0.0, 0.0, 1.0]);
    inf_state[10..14].copy_from_slice(&f32::INFINITY.to_le_bytes());
    let inf_pkt = ReplicationMessage::UpdateDayZPlayer(UpdateDayZPlayerMsg {
        object_id: oid1,
        update_state: Some(inf_state.to_vec()),
        input_for_remotes: None,
    })
    .encode_framed()
    .unwrap();
    coord.handle_game_message(&mut input, sess1, peers[1].source, &inf_pkt, &journal);
    assert!(
        !coord.sessions.contains_key(&sess1),
        "UpdateDayZPlayer with f32::INFINITY must disconnect immediately"
    );

    let kick_events = journal
        .borrow()
        .iter()
        .filter(|ev| ev.stage == "anticheat_movement_kicked")
        .count();
    assert_eq!(kick_events, 2, "expected 2 non-finite movement kick events");

    drop(sp);
    drop(coord);
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn infected_los_09m_cover_blocks_prone_near_and_crouch_midpoint_while_open_flat_hits() {
    use dayz_config::{
        beta_config::DedicatedServerConfig, cli_compat::DedicatedCliArgs,
    };
    use dayz_enforce::{
        player_sim::PlayerStance,
        storage_file::AsyncFilePlayersDb,
        world_storage::AsyncWorldObjectStore,
    };
    use dayz_world::{
        StaticBuildingCollider, StaticBuildingColliderIndex,
        creature_ai::CreatureKind,
        entity::{EntityKind, NetworkObjectSpec},
    };
    use std::cell::RefCell;
    use std::rc::Rc;

    let root = diagnostic_report_case();
    let mission_dir = root.join("mpmissions").join("dayzOffline.chernarusplus");
    let persistence_dir = root.join("storage_1");
    std::fs::create_dir_all(&mission_dir).unwrap();
    std::fs::create_dir_all(&persistence_dir).unwrap();
    std::fs::write(
        mission_dir.join("cfgplayerspawnpoints.xml"),
        FALLBACK_CHERNARUS_SPAWN_XML,
    )
    .unwrap();
    std::fs::write(mission_dir.join("types.xml"), "<types/>").unwrap();
    std::fs::write(
        root.join("serverDZ.cfg"),
        "hostname=\"Cover09m\"; maxPlayers=8; verifySignatures=0; class Missions { class DayZ { template=\"dayzOffline.chernarusplus\"; }; };",
    )
    .unwrap();

    let cfg = DedicatedServerConfig::load_from_server_root(
        &root,
        DedicatedCliArgs {
            config_path: Some(root.join("serverDZ.cfg")),
            persistence_dir: Some(persistence_dir.clone()),
            ..Default::default()
        },
    )
    .unwrap();
    let players_db = AsyncFilePlayersDb::open(&persistence_dir).unwrap();
    let world_store = AsyncWorldObjectStore::open(&persistence_dir).unwrap();
    let mut coord = super::stage4::Stage4Coordinator::from_dedicated_config_live(
        &cfg,
        Some(&root),
        players_db,
        world_store,
        false,
    );
    let journal = Rc::new(RefCell::new(Vec::new()));
    let (_srv_addr, mut input, sp, _tx_log, peers) =
        spawn_paired_multi_peers(1, 38270, &mut coord, &journal);
    let sess0 = peers[0].session;
    let uid0 = peers[0].uid.clone();
    let dpnid0 = coord.sessions[&sess0].dpnid.max(1) as u32;
    let p0_pos = coord.enforce_mission.player_sim(&uid0).unwrap().position;

    let z_pos = [p0_pos.x, p0_pos.y, p0_pos.z + 1.4];
    let cid = coord
        .creature_ai
        .spawn_agent(CreatureKind::Infected, "ZmbM_PatrolNormal_Autumn", z_pos, 10.0, None)
        .unwrap();
    let net_id = coord
        .world_runtime
        .spawn_world_object(
            NetworkObjectSpec {
                kind: EntityKind::DayZCreature,
                shape: "ZmbM_PatrolNormal_Autumn".to_owned(),
                position: z_pos,
                orientation: super::stage5::yaw_to_mat3(std::f32::consts::PI),
                scale: 1.0,
                parent_net_id: None,
                local: false,
                initial_flags: 0,
            },
            coord.elapsed_ms(),
        )
        .unwrap();
    let obj_id = coord.world_runtime.registry().get(net_id).unwrap().object_id;
    coord.creature_ai.bind_net_id(cid, net_id);
    coord.creature_by_object_id.insert(obj_id, cid);
    coord.creature_by_net_id.insert(net_id, cid);
    coord.creature_bindings.insert(cid, (net_id, obj_id));
    coord.tick_world(&mut input, 10, &journal);
    coord.session_creature_synced.entry(sess0).or_default().insert(cid);
    coord.sessions.get_mut(&sess0).unwrap().spawn_protected_until_ms = 0;
    let _ = coord
        .creature_ai
        .apply_damage_with_attacker(cid, 1.0, Some(u64::from(dpnid0)));

    // 1. 0.9m cover near zombie (z + 0.85..1.05): Prone (0.25m core ray) is blocked.
    coord.static_building_colliders = StaticBuildingColliderIndex::from_solid_boxes(vec![
        StaticBuildingCollider {
            building_oid: 0x8004_0000_9999_0011,
            min: [p0_pos.x - 10.0, p0_pos.y - 0.5, p0_pos.z + 0.85],
            max: [p0_pos.x + 10.0, p0_pos.y + 0.90, p0_pos.z + 1.05],
        },
    ]);
    coord.enforce_mission.player_sim_mut(&uid0).unwrap().stance = PlayerStance::Prone;
    coord.enforce_mission.player_sim_mut(&uid0).unwrap().vitals.health = 100.0;
    let los_before_prone = coord.infected_los_log_count;
    for i in 0..40 {
        let t = coord.elapsed_ms() + (i + 1) * 50;
        coord.step_creature_ai(&mut input, t, 0.05, &journal);
    }
    assert_eq!(
        coord.enforce_mission.player_sim(&uid0).unwrap().vitals.health,
        100.0,
        "prone player behind 0.9m near cover must not take melee hit"
    );
    assert!(coord.infected_los_log_count > los_before_prone);

    // 2. 0.9m cover at midpoint (z + 0.50..0.90): Crouch (0.50m core ray) is blocked.
    coord.static_building_colliders = StaticBuildingColliderIndex::from_solid_boxes(vec![
        StaticBuildingCollider {
            building_oid: 0x8004_0000_9999_0012,
            min: [p0_pos.x - 10.0, p0_pos.y - 0.5, p0_pos.z + 0.50],
            max: [p0_pos.x + 10.0, p0_pos.y + 0.90, p0_pos.z + 0.90],
        },
    ]);
    coord.enforce_mission.player_sim_mut(&uid0).unwrap().stance = PlayerStance::Crouch;
    coord.enforce_mission.player_sim_mut(&uid0).unwrap().vitals.health = 100.0;
    let los_before_crouch = coord.infected_los_log_count;
    for i in 0..40 {
        let t = coord.elapsed_ms() + (i + 1) * 50;
        coord.step_creature_ai(&mut input, t, 0.05, &journal);
    }
    assert_eq!(
        coord.enforce_mission.player_sim(&uid0).unwrap().vitals.health,
        100.0,
        "crouched player behind 0.9m midpoint cover must not take melee hit"
    );
    assert!(coord.infected_los_log_count > los_before_crouch);

    // 3. Open flat ground (no cover): Crouch and Prone hits land normally.
    coord.static_building_colliders = StaticBuildingColliderIndex::empty();
    for stance in [PlayerStance::Crouch, PlayerStance::Prone] {
        coord.enforce_mission.player_sim_mut(&uid0).unwrap().stance = stance;
        coord.enforce_mission.player_sim_mut(&uid0).unwrap().vitals.health = 100.0;
        for i in 0..40 {
            let t = coord.elapsed_ms() + (i + 1) * 50;
            coord.step_creature_ai(&mut input, t, 0.05, &journal);
            if coord.enforce_mission.player_sim(&uid0).unwrap().vitals.health < 100.0 {
                break;
            }
        }
        assert!(
            coord.enforce_mission.player_sim(&uid0).unwrap().vitals.health < 100.0,
            "{stance:?} hit on open flat ground must land"
        );
    }

    drop(sp);
    drop(coord);
    let _ = std::fs::remove_dir_all(&root);
}


#[test]
fn house_floor_drop_keeps_items_above_static_floor_mesh() {
    use dayz_world::replication_wire::{
        INPUT_UDT_INVENTORY, INPUT_UDT_STANDARD_ACTION_START, NetworkInputChunk, NetworkInputData, ReplicationMessage,
        UpdateNetworkInputActionsMsg,
    };
    use dayz_world::wrp_doors::{StaticBuildingCollider, StaticBuildingColliderIndex};
    use dayz_world::wire_codec::CreateLocation;
    use dayz_world::{EntityKind, NetworkObjectSpec, ParamsWriter};

    let root = diagnostic_report_case();
    let journal = Rc::new(RefCell::new(Vec::new()));
    let mut coord = super::stage4::Stage4Coordinator::from_server_root(&root);
    let (_server_addr, mut input, sp, _tx_log, peers) =
        spawn_paired_multi_peers(1, 37810, &mut coord, &journal);
    let sess0 = peers[0].session;
    let p_pos = coord.sessions.get(&sess0).unwrap().spawn_pos;
    let p_oid = coord.sessions.get(&sess0).unwrap().world_object_id.unwrap();
    let now_ms = coord.elapsed_ms() + 100;

    // Place a solid building floor slab 0.35m above the player's base terrain height,
    // and move the player onto the house floor.
    let floor_y = p_pos[1] + 0.35;
    let on_floor_pos = [p_pos[0], floor_y, p_pos[2]];
    coord.sessions.get_mut(&sess0).unwrap().spawn_pos = on_floor_pos;
    coord.static_building_colliders = StaticBuildingColliderIndex::from_solid_boxes(vec![
        StaticBuildingCollider {
            building_oid: 777,
            min: [p_pos[0] - 5.0, p_pos[1] - 0.1, p_pos[2] - 5.0],
            max: [p_pos[0] + 5.0, floor_y, p_pos[2] + 5.0],
        },
    ]);

    // Direct helper checks.
    let resolved = coord.resolve_drop_surface_pos(on_floor_pos, 0.0, 0.35);
    assert!(
        resolved[1] >= floor_y + 0.02,
        "resolve_drop_surface_pos must stay above house floor {floor_y}, got {resolved:?}"
    );
    let sanitized = coord.sanitize_ground_drop_pos(on_floor_pos, [p_pos[0], p_pos[1], p_pos[2]]);
    assert!(
        sanitized[1] >= floor_y + 0.02,
        "sanitize_ground_drop_pos must lift terrain-y drop above house floor {floor_y}, got {sanitized:?}"
    );

    // Spawn an item in Hands and drop via ActionDropItem(49).
    let item_net = coord
        .world_runtime
        .spawn_world_object(
            NetworkObjectSpec {
                kind: EntityKind::Item,
                shape: "Apple".to_owned(),
                position: on_floor_pos,
                orientation: [1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0],
                scale: 1.0,
                parent_net_id: None,
                local: false,
                initial_flags: 0,
            },
            now_ms,
        )
        .unwrap();
    let item_oid = coord.world_runtime.registry().get(item_net).unwrap().object_id;
    coord
        .world_runtime
        .move_inventory_item(item_net, CreateLocation::Hands { parent_net_id: p_oid }, now_ms)
        .unwrap();
    coord.session_hands_item.insert(sess0, item_oid);

    let mut pw_drop = ParamsWriter::new();
    pw_drop.write_int(INPUT_UDT_STANDARD_ACTION_START);
    pw_drop.write_int(49); // ActionDropItem
    pw_drop.write_bool(false);
    pw_drop.write_bool(false);
    let drop_pkt = ReplicationMessage::UpdateNetworkInputActions(UpdateNetworkInputActionsMsg {
        input_data: NetworkInputData {
            frame_or_timestamp: 10,
            chunks: vec![NetworkInputChunk {
                chunk_id: 0,
                bit_010: Some(vec![pw_drop.into_bytes()]),
                ..Default::default()
            }],
        },
        latest_move: Vec::new(),
    })
    .encode_framed()
    .unwrap();
    coord.handle_game_message(&mut input, sess0, peers[0].source, &drop_pkt, &journal);
    let pos_after_g = coord.world_runtime.registry().get(item_net).unwrap().position;
    assert!(
        pos_after_g[1] >= floor_y + 0.02,
        "ActionDropItem(49) dropped below house floor {floor_y}: {pos_after_g:?}"
    );

    // Move to Cargo and drop via SYNC_MOVE Ground with a client-submitted terrain-level y.
    coord
        .world_runtime
        .move_inventory_item(
            item_net,
            CreateLocation::Cargo {
                parent_net_id: p_oid,
                cargo_idx: 0,
                row: 0,
                col: 0,
                flip: false,
            },
            now_ms + 10,
        )
        .unwrap();
    let mut pw_sync = ParamsWriter::new();
    pw_sync.write_int(INPUT_UDT_INVENTORY);
    pw_sync.write_int(1); // SYNC_MOVE
    pw_sync.write_int(3); // CARGO
    pw_sync.write_network_id(p_oid);
    pw_sync.write_network_id(item_oid);
    pw_sync.write_int(0);
    pw_sync.write_int(0);
    pw_sync.write_int(0);
    pw_sync.write_bool(false);
    pw_sync.write_int(1); // GROUND
    pw_sync.write_network_id(item_oid);
    pw_sync
        .write_script_vec3([p_pos[0] + 0.25, p_pos[1], p_pos[2] + 0.15])
        .unwrap();
    pw_sync.write_script_float4([0.0, 0.0, 0.0, 1.0]).unwrap();
    let sync_pkt = ReplicationMessage::UpdateNetworkInputActions(UpdateNetworkInputActionsMsg {
        input_data: NetworkInputData {
            frame_or_timestamp: 20,
            chunks: vec![NetworkInputChunk {
                chunk_id: 0,
                bit_010: Some(vec![pw_sync.into_bytes()]),
                ..Default::default()
            }],
        },
        latest_move: Vec::new(),
    })
    .encode_framed()
    .unwrap();
    coord.handle_game_message(&mut input, sess0, peers[0].source, &sync_pkt, &journal);
    let pos_after_sync = coord.world_runtime.registry().get(item_net).unwrap().position;
    assert!(
        pos_after_sync[1] >= floor_y + 0.02,
        "SYNC_MOVE Ground dropped below house floor {floor_y}: {pos_after_sync:?}"
    );

    drop(sp);
    drop(coord);
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn baked_beans_can_with_kitchen_knife_replaces_in_hands_with_opened_can() {
    use dayz_world::wire_codec::CreateLocation;
    use dayz_world::{EntityKind, NetworkObjectSpec};

    let root = diagnostic_report_case();
    let journal = Rc::new(RefCell::new(Vec::new()));
    let mut coord = super::stage4::Stage4Coordinator::from_server_root(&root);
    let (_server_addr, mut input, sp, _tx_log, peers) =
        spawn_paired_multi_peers(1, 37820, &mut coord, &journal);
    let sess0 = peers[0].session;
    let p_pos = coord.sessions.get(&sess0).unwrap().spawn_pos;
    let p_oid = coord.sessions.get(&sess0).unwrap().world_object_id.unwrap();
    let now_ms = coord.elapsed_ms() + 100;

    let can_net = coord
        .world_runtime
        .spawn_world_object(
            NetworkObjectSpec {
                kind: EntityKind::Item,
                shape: "BakedBeansCan".to_owned(),
                position: p_pos,
                orientation: [1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0],
                scale: 1.0,
                parent_net_id: None,
                local: false,
                initial_flags: 0,
            },
            now_ms,
        )
        .unwrap();
    let can_oid = coord.world_runtime.registry().get(can_net).unwrap().object_id;
    coord
        .world_runtime
        .move_inventory_item(can_net, CreateLocation::Hands { parent_net_id: p_oid }, now_ms)
        .unwrap();
    coord.session_hands_item.insert(sess0, can_oid);

    let knife_net = coord
        .world_runtime
        .spawn_world_object(
            NetworkObjectSpec {
                kind: EntityKind::Item,
                shape: "KitchenKnife".to_owned(),
                position: p_pos,
                orientation: [1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0],
                scale: 1.0,
                parent_net_id: None,
                local: false,
                initial_flags: 0,
            },
            now_ms,
        )
        .unwrap();
    let knife_oid = coord.world_runtime.registry().get(knife_net).unwrap().object_id;
    coord
        .world_runtime
        .move_inventory_item(
            knife_net,
            CreateLocation::Cargo {
                parent_net_id: p_oid,
                cargo_idx: 0,
                row: 0,
                col: 0,
                flip: false,
            },
            now_ms,
        )
        .unwrap();

    coord.execute_craft_completion(
        &mut input,
        sess0,
        64, // ActionWorldCraft
        Some(74), // OpenCan
        Some(knife_oid),
        Some(can_oid),
        now_ms + 50,
    );

    assert!(
        coord.world_runtime.registry().get_by_object_id(can_oid).is_none(),
        "unopened BakedBeansCan must be consumed"
    );
    assert!(
        coord.world_runtime.registry().get_by_object_id(knife_oid).is_some(),
        "KitchenKnife must remain intact"
    );
    let new_hands_oid = coord
        .session_hands_item
        .get(&sess0)
        .copied()
        .expect("opened can must replace unopened can in Hands");
    let new_obj = coord
        .world_runtime
        .registry()
        .get_by_object_id(new_hands_oid)
        .expect("opened can entity must exist");
    assert_eq!(new_obj.shape, "BakedBeansCan_Opened");
    assert!(matches!(
        coord.world_runtime.item_location(new_obj.net_id),
        Some(CreateLocation::Hands { parent_net_id }) if *parent_net_id == p_oid
    ));
    let qty = coord
        .world_runtime
        .item_quantity(new_obj.net_id)
        .expect("BakedBeansCan_Opened must have quantity");
    assert_eq!(qty.quantity, 400.0);
    assert_eq!(qty.quantity_max, 400.0);

    drop(sp);
    drop(coord);
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn ij70_mag_load_and_quick_load_emit_update_magazine_bit18() {
    use dayz_world::replication_wire::{
        INPUT_UDT_STANDARD_ACTION_START, NetworkInputChunk, NetworkInputData, ReplicationMessage,
        UpdateNetworkInputActionsMsg, ammo_type_net_id, decode_message_packet,
    };
    use dayz_world::wire_codec::CreateLocation;
    use dayz_world::{EntityKind, NetworkObjectSpec, ParamsWriter};

    let root = diagnostic_report_case();
    let journal = Rc::new(RefCell::new(Vec::new()));
    let mut coord = super::stage4::Stage4Coordinator::from_server_root(&root);
    let (server_addr, mut input, sp, tx_log, mut peers) =
        spawn_paired_multi_peers(1, 37830, &mut coord, &journal);
    let sess0 = peers[0].session;
    let p_pos = coord.sessions.get(&sess0).unwrap().spawn_pos;
    let p_oid = coord.sessions.get(&sess0).unwrap().world_object_id.unwrap();
    let now_ms = coord.elapsed_ms() + 100;

    // Retail 1.30 `Mag_IJ70_8Rnd` has capacity 12.
    assert_eq!(
        super::stage4::Stage4Coordinator::default_ammo_or_mag_capacity("Mag_IJ70_8Rnd"),
        12
    );

    let mag_net = coord
        .world_runtime
        .spawn_world_object(
            NetworkObjectSpec {
                kind: EntityKind::Item,
                shape: "Mag_IJ70_8Rnd".to_owned(),
                position: p_pos,
                orientation: [1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0],
                scale: 1.0,
                parent_net_id: None,
                local: false,
                initial_flags: 0,
            },
            now_ms,
        )
        .unwrap();
    coord.initialize_ce_item(mag_net, now_ms);
    let mag_oid = coord.world_runtime.registry().get(mag_net).unwrap().object_id;
    assert_eq!(coord.magazine_ammo.get(&mag_net).copied(), Some(0));
    coord
        .world_runtime
        .move_inventory_item(mag_net, CreateLocation::Hands { parent_net_id: p_oid }, now_ms)
        .unwrap();
    coord.session_hands_item.insert(sess0, mag_oid);

    let ammo_net = coord
        .world_runtime
        .spawn_world_object(
            NetworkObjectSpec {
                kind: EntityKind::Item,
                shape: "Ammo_380".to_owned(),
                position: p_pos,
                orientation: [1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0],
                scale: 1.0,
                parent_net_id: None,
                local: false,
                initial_flags: 0,
            },
            now_ms,
        )
        .unwrap();
    let ammo_oid = coord.world_runtime.registry().get(ammo_net).unwrap().object_id;
    coord.magazine_ammo.insert(ammo_net, 20);
    coord
        .world_runtime
        .move_inventory_item(
            ammo_net,
            CreateLocation::Cargo {
                parent_net_id: p_oid,
                cargo_idx: 0,
                row: 0,
                col: 0,
                flip: false,
            },
            now_ms,
        )
        .unwrap();

    // 1. Start ActionLoadMagazine(152) and step 450ms repeat interval -> loads 1 round & emits bit 18.
    let mut pw_load = ParamsWriter::new();
    pw_load.write_int(INPUT_UDT_STANDARD_ACTION_START);
    pw_load.write_int(152); // ActionLoadMagazine
    pw_load.write_network_id(mag_oid);
    pw_load.write_network_id(ammo_oid);
    pw_load.write_network_id(p_oid);
    pw_load.write_int(0);
    pw_load.write_vec3(p_pos).unwrap();
    pw_load.write_int(1); // ack_id
    let load_pkt = ReplicationMessage::UpdateNetworkInputActions(UpdateNetworkInputActionsMsg {
        input_data: NetworkInputData {
            frame_or_timestamp: 10,
            chunks: vec![NetworkInputChunk {
                chunk_id: 0,
                bit_010: Some(vec![pw_load.into_bytes()]),
                ..Default::default()
            }],
        },
        latest_move: Vec::new(),
    })
    .encode_framed()
    .unwrap();
    let tx_before = tx_log.borrow().len();
    coord.handle_game_message(&mut input, sess0, peers[0].source, &load_pkt, &journal);
    let started_ms = coord.elapsed_ms();
    // Advance past 1st 450ms repeat boundary.
    coord.tick_continuous_actions(&mut input, started_ms + 460);
    assert_eq!(coord.magazine_ammo.get(&mag_net).copied(), Some(1));
    assert_eq!(coord.magazine_ammo.get(&ammo_net).copied(), Some(19));

    let expected_hash = ammo_type_net_id("Bullet_380");
    let mut dec = vec![0u8; 65536];
    let mut saw_mag_1 = false;
    let mut saw_ammo_19 = false;
    for (dest, wire) in &tx_log.borrow()[tx_before..] {
        if *dest != peers[0].source {
            continue;
        }
        let mut used = dec.len() as u64;
        if peers[0]
            .client
            .receive_local(server_addr, wire, &mut dec, &mut used)
            .is_ok()
            && let Ok(msgs) = decode_message_packet(&dec[24..used as usize])
        {
            for msg in msgs {
                if let ReplicationMessage::UpdateMagazine(m) = msg
                    && let Some(ammo) = m.ammo
                {
                    if m.vehicle.object_id == mag_oid
                        && ammo.len() == 1
                        && ammo[0].ammo_type_id == expected_hash
                    {
                        saw_mag_1 = true;
                    }
                    if m.vehicle.object_id == ammo_oid
                        && ammo.len() == 19
                        && ammo[0].ammo_type_id == expected_hash
                    {
                        saw_ammo_19 = true;
                    }
                }
            }
        }
    }
    assert!(saw_mag_1, "expected framed UpdateMagazine(96) bit 18 for mag (1 rnd)");
    assert!(saw_ammo_19, "expected framed UpdateMagazine(96) bit 18 for ammo stack (19 rnds)");

    // 2. Quick-load (ActionLoadMagazineQuick(314), HasTarget=false) auto-finds Ammo_380 in inventory
    //    and loads remaining 11 rounds up to 12/12!
    let mut pw_quick = ParamsWriter::new();
    pw_quick.write_int(INPUT_UDT_STANDARD_ACTION_START);
    pw_quick.write_int(314); // ActionLoadMagazineQuick
    pw_quick.write_network_id(mag_oid);
    pw_quick.write_int(2); // ack_id
    let quick_pkt = ReplicationMessage::UpdateNetworkInputActions(UpdateNetworkInputActionsMsg {
        input_data: NetworkInputData {
            frame_or_timestamp: 20,
            chunks: vec![NetworkInputChunk {
                chunk_id: 0,
                bit_010: Some(vec![pw_quick.into_bytes()]),
                ..Default::default()
            }],
        },
        latest_move: Vec::new(),
    })
    .encode_framed()
    .unwrap();
    coord.handle_game_message(&mut input, sess0, peers[0].source, &quick_pkt, &journal);
    let q_started = coord.elapsed_ms();
    // Tick until full (12/12).
    for i in 1..=15 {
        coord.tick_continuous_actions(&mut input, q_started + i * 460);
    }
    assert_eq!(coord.magazine_ammo.get(&mag_net).copied(), Some(12));
    assert_eq!(coord.magazine_ammo.get(&ammo_net).copied(), Some(8));

    drop(sp);
    drop(coord);
    let _ = std::fs::remove_dir_all(&root);
}


#[test]
fn zombie_corpse_with_loot_never_persists_as_stash_and_quarantines_legacy_record() {
    use dayz_config::types_xml::TypesDatabase;
    use dayz_enforce::world_storage::{AsyncWorldObjectStore, PersistedWorldObject, WorldObjectKind};
    use dayz_world::{EntityKind, NetworkObjectSpec};

    let root = diagnostic_report_case();
    let persistence_dir = root.join("storage_1");
    std::fs::create_dir_all(&persistence_dir).unwrap();
    let mut coord = super::stage4::Stage4Coordinator::from_server_root(&root);
    let now_ms = coord.elapsed_ms() + 100;

    // 1. Spawn a zombie entity with a child item and verify is_persistable_world_container rejects it.
    let zmb_nid = coord
        .world_runtime
        .spawn_world_object(
            NetworkObjectSpec {
                kind: EntityKind::DayZCreature,
                shape: "ZmbM_FishermanOld_Blue".to_owned(),
                position: [12944.0, 12.8, 8168.0],
                orientation: [1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0],
                scale: 1.0,
                parent_net_id: None,
                local: false,
                initial_flags: 0,
            },
            now_ms,
        )
        .unwrap();
    let _loot_nid = coord
        .world_runtime
        .spawn_world_object(
            NetworkObjectSpec {
                kind: EntityKind::Item,
                shape: "RadarCap_Black".to_owned(),
                position: [12944.0, 12.8, 8168.0],
                orientation: [1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0],
                scale: 1.0,
                parent_net_id: Some(zmb_nid),
                local: false,
                initial_flags: 0,
            },
            now_ms,
        )
        .unwrap();
    assert!(
        !coord.is_persistable_world_container(zmb_nid),
        "DayZCreature with loot must NEVER persist as StashContainer"
    );

    // 2. Legacy corrupted ZmbM_FishermanOld_Blue StashContainer record is auto-quarantined on restore.
    let mut store = AsyncWorldObjectStore::open(&persistence_dir).unwrap();
    let _ = store.upsert(PersistedWorldObject {
        object_id: 0xDEAD_BEEF,
        kind: WorldObjectKind::StashContainer,
        classname: "ZmbM_FishermanOld_Blue".to_owned(),
        position: [12944.0, 12.8, 8168.0],
        yaw: 0.0,
        health01: 0.0,
        state_flags: 0,
        payload: b"CT01\0\0\0\0\0\0\0\0\0".to_vec(),
    });
    let _ = store.upsert(PersistedWorldObject {
        object_id: 0xCAFE_BABE,
        kind: WorldObjectKind::DynamicLoot,
        classname: "Apple".to_owned(),
        position: [12945.0, 12.8, 8168.0],
        yaw: 0.0,
        health01: 1.0,
        state_flags: 0,
        payload: Vec::new(),
    });
    let mut world = dayz_world::world_runtime::WorldReplicationRuntime::new(1, 1000.0).unwrap();
    let types = TypesDatabase::parse("<types/>").unwrap();
    let bounds = dayz_world::terrain::WorldBounds {
        min_x: 0.0,
        max_x: 15360.0,
        min_z: 0.0,
        max_z: 15360.0,
        cell_size: 10.0,
        columns: 1536,
        rows: 1536,
    };
    let _ = super::stage5::spawn_ce_world_objects_with_restore(
        &types,
        None,
        None,
        &mut world,
        Some(&mut store),
        None,
        false,
        true,
        "ChernarusPlus",
        bounds,
        None,
        0,
    );
    assert!(
        store.get(0xDEAD_BEEF).is_none(),
        "corrupted ZmbM_FishermanOld_Blue StashContainer must be quarantined"
    );
    assert!(
        store.get(0xCAFE_BABE).is_some(),
        "valid DynamicLoot record must be preserved"
    );
    assert!(
        !world
            .registry()
            .iter_active()
            .any(|o| o.shape == "ZmbM_FishermanOld_Blue"),
        "corrupted zombie StashContainer must not spawn into world"
    );

    drop(coord);
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn craft_rag_spills_pocket_items_and_uses_retail_rag_quantity() {
    use dayz_world::wire_codec::CreateLocation;
    use dayz_world::{EntityKind, NetworkObjectSpec};

    let root = diagnostic_report_case();
    let journal = Rc::new(RefCell::new(Vec::new()));
    let mut coord = super::stage4::Stage4Coordinator::from_server_root(&root);
    let (_server_addr, mut input, sp, _tx_log, peers) =
        spawn_paired_multi_peers(1, 37840, &mut coord, &journal);
    let sess0 = peers[0].session;
    let p_pos = coord.sessions.get(&sess0).unwrap().spawn_pos;
    let p_oid = coord.sessions.get(&sess0).unwrap().world_object_id.unwrap();
    let now_ms = coord.elapsed_ms() + 100;

    let pants_net = coord
        .world_runtime
        .spawn_world_object(
            NetworkObjectSpec {
                kind: EntityKind::Item,
                shape: "TrackSuitPants_Red".to_owned(),
                position: p_pos,
                orientation: [1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0],
                scale: 1.0,
                parent_net_id: None,
                local: false,
                initial_flags: 0,
            },
            now_ms,
        )
        .unwrap();
    let pants_oid = coord.world_runtime.registry().get(pants_net).unwrap().object_id;
    let apple_net = coord
        .world_runtime
        .spawn_world_object(
            NetworkObjectSpec {
                kind: EntityKind::Item,
                shape: "Apple".to_owned(),
                position: p_pos,
                orientation: [1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0],
                scale: 1.0,
                parent_net_id: None,
                local: false,
                initial_flags: 0,
            },
            now_ms,
        )
        .unwrap();
    coord
        .world_runtime
        .move_inventory_item(
            apple_net,
            CreateLocation::Cargo {
                parent_net_id: pants_oid,
                cargo_idx: 0,
                row: 0,
                col: 0,
                flip: false,
            },
            now_ms,
        )
        .unwrap();
    let knife_net = coord
        .world_runtime
        .spawn_world_object(
            NetworkObjectSpec {
                kind: EntityKind::Item,
                shape: "KukriKnife".to_owned(),
                position: p_pos,
                orientation: [1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0],
                scale: 1.0,
                parent_net_id: None,
                local: false,
                initial_flags: 0,
            },
            now_ms,
        )
        .unwrap();
    let knife_oid = coord.world_runtime.registry().get(knife_net).unwrap().object_id;
    coord
        .world_runtime
        .move_inventory_item(knife_net, CreateLocation::Hands { parent_net_id: p_oid }, now_ms)
        .unwrap();
    coord.session_hands_item.insert(sess0, knife_oid);

    coord.execute_craft_completion(
        &mut input,
        sess0,
        64,
        Some(109), // CraftRag
        Some(knife_oid),
        Some(pants_oid),
        now_ms + 50,
    );

    assert!(
        coord.world_runtime.registry().get(pants_net).is_none(),
        "TrackSuitPants_Red must be consumed"
    );
    let apple_obj = coord
        .world_runtime
        .registry()
        .get(apple_net)
        .expect("pocket item must survive CraftRag");
    assert!(
        apple_obj.parent_net_id.is_none(),
        "pocket item must be spilled to the ground before consuming clothing"
    );
    let rag_obj = coord
        .world_runtime
        .registry()
        .iter_active()
        .find(|o| o.shape == "Rag" && o.parent_net_id.is_none())
        .expect("CraftRag must spawn Rag");
    let rag_qty = coord
        .world_runtime
        .item_quantity(rag_obj.net_id)
        .expect("Rag must have quantity");
    assert_eq!(rag_qty.quantity, 3.0);

    drop(sp);
    drop(coord);
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn sharp_melee_syncs_player_bleeding_bits_damage_hit_and_creature_bleed() {
    use dayz_world::replication_wire::{ReplicationMessage, decode_message_packet};
    use dayz_world::wire_codec::{
        CreateLocation, decode_player_bleeding_bits_script_sync,
    };
    use dayz_world::{EntityKind, NetworkObjectSpec};

    let root = diagnostic_report_case();
    let journal = Rc::new(RefCell::new(Vec::new()));
    let mut coord = super::stage4::Stage4Coordinator::from_server_root(&root);
    let (server_addr, mut input, sp, tx_log, mut peers) =
        spawn_paired_multi_peers(2, 37850, &mut coord, &journal);
    let sess0 = peers[0].session;
    let sess1 = peers[1].session;
    let p_pos = coord.sessions.get(&sess0).unwrap().spawn_pos;
    let p0_oid = coord.sessions.get(&sess0).unwrap().world_object_id.unwrap();
    let p1_oid = coord.sessions.get(&sess1).unwrap().world_object_id.unwrap();
    let p1_uid = peers[1].uid.clone();
    let now_ms = coord.elapsed_ms() + 100;

    // Equip KitchenKnife on peer 0 and place peer 1 directly in front within reach.
    let knife_net = coord
        .world_runtime
        .spawn_world_object(
            NetworkObjectSpec {
                kind: EntityKind::Item,
                shape: "KitchenKnife".to_owned(),
                position: p_pos,
                orientation: [1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0],
                scale: 1.0,
                parent_net_id: None,
                local: false,
                initial_flags: 0,
            },
            now_ms,
        )
        .unwrap();
    let knife_oid = coord.world_runtime.registry().get(knife_net).unwrap().object_id;
    coord
        .world_runtime
        .move_inventory_item(knife_net, CreateLocation::Hands { parent_net_id: p0_oid }, now_ms)
        .unwrap();
    coord.session_hands_item.insert(sess0, knife_oid);
    coord.sessions.get_mut(&sess0).unwrap().has_authoritative_yaw = false;
    coord.sessions.get_mut(&sess1).unwrap().spawn_pos = [p_pos[0], p_pos[1], p_pos[2] + 1.2];
    coord.sessions.get_mut(&sess1).unwrap().spawn_protected_until_ms = 0;

    // Trigger bleeding via sharp melee hits (heavy knife slash has 0.80 bleed chance).
    let tx_before = tx_log.borrow().len();
    for _ in 0..8 {
        if coord.enforce_mission.player_sim(&p1_uid).unwrap().vitals.bleeding_sources > 0 {
            break;
        }
        coord.handle_melee_target_udt(
            &mut input,
            sess0,
            p1_oid,
            Some([p_pos[0], p_pos[1] + 1.1, p_pos[2] + 1.2]),
            1,
            1, // Heavy slash
            peers[0].source,
            &journal,
        );
    }
    assert!(
        coord.enforce_mission.player_sim(&p1_uid).unwrap().vitals.bleeding_sources > 0,
        "heavy KitchenKnife strikes must inflict at least one bleeding cut"
    );

    let mut dec = vec![0u8; 65536];
    let mut saw_bleeding_bits = false;
    let mut saw_damage_hit = false;
    for (dest, wire) in &tx_log.borrow()[tx_before..] {
        if *dest != peers[1].source {
            continue;
        }
        let mut used = dec.len() as u64;
        if peers[1]
            .client
            .receive_local(server_addr, wire, &mut dec, &mut used)
            .is_ok()
            && let Ok(msgs) = decode_message_packet(&dec[24..used as usize])
        {
            for msg in msgs {
                match msg {
                    ReplicationMessage::UpdateEntityAiIncremental(u)
                        if u.object_id == p1_oid =>
                    {
                        if let Some(ref sync) = u.script_synchronization
                            && let Ok(Some(bits)) = decode_player_bleeding_bits_script_sync(sync)
                            && bits != 0
                        {
                            saw_bleeding_bits = true;
                        }
                    }
                    ReplicationMessage::SyncJuncture(sj) if sj.juncture_id == 0 => {
                        saw_damage_hit = true;
                    }
                    _ => {}
                }
            }
        }
    }
    assert!(saw_bleeding_bits, "expected m_BleedingBits != 0 synced to hit player");
    assert!(saw_damage_hit, "expected SyncJunctureMsg::damage_hit(0) sent to hit player");

    drop(sp);
    drop(coord);
    let _ = std::fs::remove_dir_all(&root);
}
