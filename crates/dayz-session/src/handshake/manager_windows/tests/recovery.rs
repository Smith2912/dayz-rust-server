//! Exercise actual encrypted datagrams with deterministic receiver-side loss.
//! Session keys are generated locally. The dispatch suite covers RSA exchange.
use super::*;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, UdpSocket};

fn manager(cap: usize) -> LiveManager {
    WindowsInputManager::new(
        HandshakeOwner::new(cap, cap).unwrap(),
        OuterAssociations::new(256, cap).unwrap(),
        control(0),
        values(),
        Arc::new(OwnedControlEvent::new(false, false).unwrap()),
    )
}

fn bind(
    owner: &mut HandshakeOwner<OwnedPeerKey>,
    peer: SocketAddr,
    selector: u16,
    state: u32,
    key: Option<OwnedPeerKey>,
) -> SessionId {
    let pending = PendingSelector(selector);
    let id = owner
        .admit(
            peer,
            pending,
            HandshakeRecord {
                state,
                key,
                metadata: metadata(u32::from(selector)),
                reset_words: [0; 2],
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
            EstablishedAssociation(selector),
        )
        .unwrap();
    id
}

fn channel(manager: &LiveManager, id: SessionId) -> &MatchedJoinChannel {
    &manager
        .owner
        .sessions
        .get(id)
        .unwrap()
        .pending_player
        .as_ref()
        .unwrap()
        .channel
}

#[test]
fn fifo_positions_retry_and_retirement_are_generation_scoped() {
    let mut m = manager(4);
    m.set_login_queue_limits(1, 2);
    let mut provider = PeerKeyProvider::new(4, HashMode::Ephemeral).unwrap();
    let mut add = |m: &mut LiveManager, n| {
        let mut key = None;
        assert_eq!(provider.generate(&mut key), 0);
        bind(
            &mut m.owner,
            SocketAddr::new(Ipv6Addr::LOCALHOST.into(), n),
            n,
            6,
            key,
        )
    };
    let [a, b, c, d] = [1, 2, 3, 4].map(|n| add(&mut m, n));
    // Join order differs from transport establishment order.
    for id in [c, b, a] {
        m.prepare_pending_player(id, 3, 0).unwrap();
    }
    assert!(matches!(
        m.prepare_pending_player(d, 3, 0),
        Err(JoinRequestError::AuthQueueFull)
    ));
    let mut sink = TestReply {
        next: Some(Ok(RawSendOutcome::WouldBlock)),
        ..Default::default()
    };
    assert_eq!(
        m.process_auth_queue_at(&mut sink, 1),
        Err(JoinChallengeOutputError::IncompleteSubmit(
            RawSendOutcome::WouldBlock
        ))
    );
    assert_eq!(m.login_queue_position_for(c), Some(1));
    assert!(m.active_auth_sessions().is_empty());
    let report = |m: &mut LiveManager, sink: &mut TestReply, id, pos: u32| {
        assert_eq!(
            m.process_auth_queue_at(sink, 2),
            Ok(Some(RawSendOutcome::Positive { bytes: 74 }))
        );
        assert_eq!(
            sink.calls.last().unwrap().0,
            m.owner.sessions.peer(id).unwrap()
        );
        let ch = channel(m, id);
        assert_eq!(ch.unacked_count, 1);
        let rec = ch.unacked_reliable.iter().flatten().next().unwrap();
        assert_eq!(rec.flags, 0x8001);
        assert_eq!(&rec.payload[..4], &QUEUE_UPDATE_MAGIC.to_le_bytes());
        assert_eq!(&rec.payload[4..], &pos.to_le_bytes());
    };
    report(&mut m, &mut sink, c, 0);
    report(&mut m, &mut sink, b, 1);
    report(&mut m, &mut sink, a, 2);
    assert_eq!(m.process_auth_queue_at(&mut sink, 3), Ok(None));
    assert_eq!(
        m.open_auth_request(b, 123),
        Err(AdmissionOpenError::NotInAuthPhase)
    );
    assert_eq!(
        m.send_pending_player_login_for_session(&mut sink, b, 1, false, 4),
        Ok(None)
    );
    m.remove(b).unwrap();
    report(&mut m, &mut sink, a, 1);
    let replacement = add(&mut m, 2);
    assert_ne!(replacement, b);
    m.prepare_pending_player(replacement, 3, 5).unwrap();
    assert_eq!(m.login_queue_position_for(b), None);
    report(&mut m, &mut sink, replacement, 2);
    m.remove(c).unwrap();
    report(&mut m, &mut sink, a, 0);
    report(&mut m, &mut sink, replacement, 1);
    assert_eq!(m.active_auth_sessions(), vec![a]);
    // A successful admission frees a lane without disconnecting the player.
    use crate::handshake::admission_gate::ContentVerdict;
    let request = m.open_auth_request(a, 123).unwrap();
    m.apply_steam_validation(123, 0).unwrap();
    m.apply_content_verdict(ContentVerdictEvent {
        session: a,
        local_key: request.local_key,
        expected_steam_id: 123,
        request_id: request.request_id,
        verdict: ContentVerdict::Approved,
    })
    .unwrap();
    m.try_complete_admission(a).unwrap();
    report(&mut m, &mut sink, replacement, 0);
    assert!(m.is_session_admitted(a));
}

#[test]
fn login_resumes_at_the_first_unsent_frame() {
    struct BlockOnce(usize);
    impl ReplySink for BlockOnce {
        type Error = ();
        fn submit(&mut self, _: SocketAddr, bytes: &[u8]) -> Result<RawSendOutcome, ()> {
            self.0 += 1;
            if self.0 == 3 {
                return Ok(RawSendOutcome::WouldBlock);
            }
            Ok(RawSendOutcome::Positive { bytes: bytes.len() })
        }
    }
    let mut m = manager(1);
    let mut provider = PeerKeyProvider::new(1, HashMode::Ephemeral).unwrap();
    let id = bind_challenge_peer(&mut m.owner, &mut provider, source(1), 6);
    m.prepare_pending_player(id, 3, 0).unwrap();
    m.process_auth_queue_at(&mut TestReply::default(), 1)
        .unwrap();
    let mut sink = BlockOnce(0);
    assert_eq!(
        m.send_pending_player_login(&mut sink, 1, false, 2),
        Err(JoinChallengeOutputError::IncompleteSubmit(
            RawSendOutcome::WouldBlock
        ))
    );
    assert!(
        m.send_pending_player_login(&mut sink, 1, false, 3)
            .unwrap()
            .is_some()
    );
    assert_eq!(
        m.send_pending_player_login(&mut sink, 1, false, 4),
        Ok(None)
    );
    assert_eq!(sink.0, 4);
    assert_eq!(channel(&m, id).unacked_count, 4);
}

fn receive(socket: &UdpSocket, expected: SocketAddr) -> Vec<u8> {
    let mut buffer = [0; 2048];
    let (len, source) = socket.recv_from(&mut buffer).unwrap();
    assert_eq!(source, expected);
    buffer[..len].to_vec()
}

fn decrypt(client: &mut HandshakeOwner<OwnedPeerKey>, peer: SocketAddr, wire: &[u8]) -> Vec<u8> {
    let mut plain = [0; 2048];
    let mut used = plain.len() as u64;
    let result = client
        .receive_local(peer, wire, &mut plain, &mut used)
        .unwrap();
    assert_eq!(result.transform_status, Some(0));
    let plain = &plain[..used as usize];
    assert!(MatchedControlHeader::decode(plain).is_some());
    plain.to_vec()
}

#[test]
fn udp_loss_extended_feedback_and_same_endpoint_reconnects() {
    const CLIENTS: usize = 4;
    let rsa = rsa();
    let public = RsaBindingProvider::new(1).unwrap();
    for ip in [
        IpAddr::V4(Ipv4Addr::LOCALHOST),
        IpAddr::V6(Ipv6Addr::LOCALHOST),
    ] {
        let socket = || {
            let socket = UdpSocket::bind((ip, 0)).unwrap();
            socket
                .set_read_timeout(Some(Duration::from_secs(2)))
                .unwrap();
            socket
        };
        let server = socket();
        let addr = server.local_addr().unwrap();
        let mut tx = WindowsReceiver::from_socket(server).unwrap();
        let sockets: Vec<_> = (0..CLIENTS).map(|_| socket()).collect();
        let mut keys = PeerKeyProvider::new(2 * CLIENTS, HashMode::Ephemeral).unwrap();
        let mut m = manager(CLIENTS);
        let mut stale = Vec::new();
        for round in 0..8 {
            let mut clients = Vec::new();
            for (idx, socket) in sockets.iter().enumerate() {
                let peer = socket.local_addr().unwrap();
                let mut key = None;
                assert_eq!(keys.generate(&mut key), 0);
                let mut material = [0; 72];
                assert_eq!(
                    key.as_ref().unwrap().write_material(&mut material, &mut 72),
                    Ok(0)
                );
                let mut imported = None;
                assert_eq!(keys.import(&material, &mut imported), 0);
                let sid = bind(&mut m.owner, peer, idx as u16 + 1, 6, imported);
                let mut client = owner();
                let cid = bind(&mut client, addr, 1, 5, key);
                m.prepare_pending_player(sid, 3, 0).unwrap();
                assert_eq!(m.peer_bandwidth_bps(sid), Some(0));
                assert!(!channel(&m, sid).extended_ack);
                clients.push((sid, client, cid, socket));
            }
            for old in stale.drain(..) {
                assert!(m.remove(old).is_none());
                assert!(m.peer_bandwidth_bps(old).is_none());
            }
            let mut crypto = WindowsHandshakeCrypto::new(&rsa, &public, &mut keys);
            m.set_login_queue_limits(1, CLIENTS as u32);
            for (idx, (_, client, _, socket)) in clients.iter_mut().enumerate() {
                m.process_auth_queue_at(&mut tx, 1).unwrap().unwrap();
                let queue = decrypt(client, addr, &receive(socket, addr));
                assert_eq!(&queue[24..28], &[0x42, 0x15, 0xcc, 0x0c]);
                assert_eq!(&queue[28..], &(idx as u32).to_le_bytes());
            }
            m.set_login_queue_limits(CLIENTS as u32, CLIENTS as u32);
            for (idx, (sid, client, cid, socket)) in clients.iter_mut().enumerate() {
                let peer = socket.local_addr().unwrap();
                if idx != 0 {
                    m.process_auth_queue_at(&mut tx, 2).unwrap().unwrap();
                    let promoted = decrypt(client, addr, &receive(socket, addr));
                    assert_eq!(&promoted[28..], &[0; 4]);
                }
                let mut history = ReceiveHistory::default();
                history.record(2);
                if idx != 0 {
                    history.record(3);
                }
                let first = history.newest + 1;
                for seq in first..first + 96 {
                    let payload = [round, seq as u8];
                    m.send_reliable_game_messages_batch(&mut tx, *sid, &[payload], 10)
                        .unwrap();
                    let wire = receive(socket, addr);
                    if (seq - first) % 4 == 0 {
                        continue;
                    } // discard 25% before decryption
                    let frame = decrypt(client, addr, &wire);
                    assert_eq!(&frame[24..], &payload);
                    history.record(seq);
                }
                let mut report = |client: &mut HandshakeOwner<OwnedPeerKey>,
                                  m: &mut LiveManager,
                                  history: &ReceiveHistory,
                                  tx: &mut WindowsReceiver,
                                  sequence,
                                  rate| {
                    let mut feedback = [0; MAX_LOCAL_ACK_LEN];
                    let n = history.encode_into(rate, &mut feedback).unwrap();
                    let packet = (0..16)
                        .find_map(|_| {
                            sealed_client_frame(
                                client,
                                *cid,
                                0x40,
                                FLAG_CHANNEL_CONTROL,
                                sequence,
                                history.newest,
                                history.bits_at(0),
                                &feedback[..n],
                            )
                        })
                        .unwrap();
                    socket.send_to(&packet, addr).unwrap();
                    let deadline = Instant::now() + Duration::from_secs(2);
                    let mut buffer = [0; 2048];
                    let wire = loop {
                        match tx.receive(&mut buffer).unwrap() {
                            dayz_transport::ReceiveOutcome::Received(packet) => {
                                assert_eq!(packet.source(), peer);
                                break packet.bytes().to_vec();
                            }
                            dayz_transport::ReceiveOutcome::WouldBlock
                                if Instant::now() < deadline =>
                            {
                                std::thread::yield_now();
                            }
                            other => panic!("expected feedback, received {other:?}"),
                        }
                    };
                    let result = m
                        .process_at(
                            HandshakeInputRequest {
                                source: peer,
                                admission: PendingAdmission::Disabled,
                            },
                            &mut crypto,
                            &wire,
                            &mut [0; 2048],
                            &mut 2048,
                            ManagerConsumers {
                                reply: tx,
                                processed: &mut CompatServices,
                            },
                            100 + u64::from(sequence),
                        )
                        .unwrap();
                    assert!(matches!(
                        result.disposition,
                        OutputDisposition::MatchedControl { .. }
                    ));
                };
                report(client, &mut m, &history, &mut tx, 1, 64000);
                assert_eq!(m.peer_bandwidth_bps(*sid), Some(64000));
                assert_eq!(channel(&m, *sid).unacked_count, 24);
                m.process_channel_timers_at(&mut tx, 200).unwrap().unwrap();
                for _ in 0..24 {
                    let frame = decrypt(client, addr, &receive(socket, addr));
                    let seq = MatchedControlHeader::decode(&frame).unwrap().sequence;
                    assert!(!history.contains(seq));
                    assert_eq!(&frame[24..], &[round, seq as u8]);
                    history.record(seq);
                }
                report(client, &mut m, &history, &mut tx, 2, 125000);
                assert_eq!(m.peer_bandwidth_bps(*sid), Some(79250));
                assert_eq!(channel(&m, *sid).unacked_count, 0);
                report(client, &mut m, &history, &mut tx, 3, 0);
                assert_eq!(m.peer_bandwidth_bps(*sid), Some(79250));
                assert_eq!(m.reliable_drop_counters(*sid), Some((0, 0)));
            }
            for (sid, ..) in clients {
                m.remove(sid).unwrap();
                stale.push(sid);
            }
            assert_eq!(keys.live_records(), 0);
        }
    }
}

#[test]
fn explicit_ranges_override_overlap_and_sample_verified_bytes() {
    let mut channel = MatchedJoinChannel::new(100);
    channel.sample_receive_rate(500, 500_100);
    assert_eq!(channel.rx_bandwidth_bps, 0);
    channel.sample_receive_rate(2500, 1_500_100);
    assert_eq!(channel.rx_bandwidth_bps, 2000);
    channel.sample_receive_rate(100, 2_500_100);
    assert_eq!(channel.rx_bandwidth_bps, 100);

    for seq in [1, 100, 101, 105, 112, 132, 133] {
        channel.track_reliable_outbound(seq, FLAG_RELIABLE, &[1], 0);
    }
    let mut history = ReceiveHistory::default();
    for seq in 101..=132 {
        if !matches!(seq, 105 | 112) {
            history.record(seq);
        }
    }
    let mut feedback = [0; 20];
    history.encode_into(u32::MAX, &mut feedback).unwrap();
    let ack = ExtendedAck::decode(&feedback).unwrap();
    let header = MatchedControlHeader {
        flags: FLAG_CHANNEL_CONTROL,
        sequence: 1,
        acknowledgment: 100,
        history: u64::MAX,
        sideband: None,
        payload_length: feedback.len(),
    };
    channel.process_inbound_acks(header, Some(ack), 1);
    assert_eq!(channel.unacked_count, 4);
    channel.process_inbound_acks(
        MatchedControlHeader {
            acknowledgment: 132,
            ..header
        },
        Some(ack),
        2,
    );
    assert_eq!(channel.peer_bandwidth_bps, u32::MAX);
    let remaining: Vec<_> = channel
        .unacked_reliable
        .iter()
        .flatten()
        .map(|r| (r.sequence, r.fast_retransmit_due))
        .collect();
    assert_eq!(
        remaining,
        [(1, false), (105, true), (112, true), (133, false)]
    );
}
