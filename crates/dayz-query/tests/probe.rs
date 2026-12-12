//! Socket tests use synthetic loopback oracles, not a live DayZ server.
use dayz_query::probe::{MAX_BUDGET, ProbeError, connect_address_hint, probe_info};
use dayz_query::{Info, Reply, decode_reply, encode_reply, info_request};
use std::{
    net::{SocketAddr, UdpSocket},
    thread::{self, JoinHandle},
    time::Duration,
};

const INFO: &[u8] = include_bytes!("../fixtures/dayz130-fresh08-info.bin");
fn oracle(f: impl FnOnce(UdpSocket) + Send + 'static) -> (SocketAddr, JoinHandle<()>) {
    let socket = UdpSocket::bind("127.0.0.1:0").unwrap();
    socket
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    let address = socket.local_addr().unwrap();
    (address, thread::spawn(move || f(socket)))
}
fn receive(socket: &UdpSocket) -> (Vec<u8>, SocketAddr) {
    let mut bytes = [0; 64];
    let (length, peer) = socket.recv_from(&mut bytes).unwrap();
    (bytes[..length].to_vec(), peer)
}
fn info() -> Box<Info> {
    let Reply::Info(value) = decode_reply(INFO).unwrap() else {
        panic!()
    };
    value
}

#[test]
fn exchanges_a_captured_info_reply_with_exact_request_and_peer() {
    let (address, worker) = oracle(|socket| {
        let (request, peer) = receive(&socket);
        assert_eq!(request, info_request(None));
        socket.send_to(INFO, peer).unwrap();
    });
    let result = probe_info(address, Duration::from_secs(2)).unwrap();
    worker.join().unwrap();
    assert_eq!(result.peer, address);
    assert!(result.local.ip().is_loopback());
    assert_eq!(result.info, info());
    assert_eq!(result.exchanges.len(), 1);
    assert_eq!(
        result.exchanges[0].request_hex,
        "ffffffff54536f7572636520456e67696e6520517565727900"
    );
    assert_eq!(result.exchanges[0].response_hex.len(), INFO.len() * 2);
    assert_eq!(
        result.connect_address_hint,
        Some(format!("127.0.0.1:29402:{}", address.port()))
    );
}

#[test]
fn follows_two_rotating_opaque_challenges_within_the_same_budget() {
    let (address, worker) = oracle(|socket| {
        let first = [0xff, 0, 0x80, 7];
        let second = [0, 1, 2, 3];
        let (request, peer) = receive(&socket);
        assert_eq!(request, info_request(None));
        socket
            .send_to(&encode_reply(&Reply::Challenge(first)).unwrap(), peer)
            .unwrap();
        let (request, peer) = receive(&socket);
        assert_eq!(request, info_request(Some(first)));
        socket
            .send_to(&encode_reply(&Reply::Challenge(second)).unwrap(), peer)
            .unwrap();
        let (request, peer) = receive(&socket);
        assert_eq!(request, info_request(Some(second)));
        socket.send_to(INFO, peer).unwrap();
    });
    let result = probe_info(address, Duration::from_secs(2)).unwrap();
    worker.join().unwrap();
    assert_eq!(result.exchanges.len(), 3);
    assert_eq!(result.info.name, "Rust fresh reference");
}

#[test]
fn refuses_an_endless_challenge_cycle_after_three_sends() {
    let (address, worker) = oracle(|socket| {
        for value in 0..3 {
            let (_, peer) = receive(&socket);
            socket
                .send_to(&encode_reply(&Reply::Challenge([value; 4])).unwrap(), peer)
                .unwrap();
        }
    });
    assert!(matches!(
        probe_info(address, Duration::from_secs(2)),
        Err(ProbeError::ChallengeLimit)
    ));
    worker.join().unwrap();
}

#[test]
fn malformed_replies_are_errors_instead_of_successful_discovery() {
    let (address, worker) = oracle(|socket| {
        let (_, peer) = receive(&socket);
        socket.send_to(b"\xff\xff\xff\xffI", peer).unwrap();
    });
    assert!(matches!(
        probe_info(address, Duration::from_secs(2)),
        Err(ProbeError::Decode(_))
    ));
    worker.join().unwrap();
}

#[test]
fn challenge_progress_does_not_reset_the_total_deadline() {
    let (address, worker) = oracle(|socket| {
        let (_, peer) = receive(&socket);
        thread::sleep(Duration::from_millis(250));
        socket
            .send_to(&encode_reply(&Reply::Challenge([1; 4])).unwrap(), peer)
            .unwrap();
        // The client may already have reached its deadline on a loaded host.
        let mut request = [0; 64];
        if let Ok((_, peer)) = socket.recv_from(&mut request) {
            thread::sleep(Duration::from_millis(250));
            let _ = socket.send_to(INFO, peer);
        }
    });
    assert!(matches!(
        probe_info(address, Duration::from_millis(400)),
        Err(ProbeError::Timeout)
    ));
    worker.join().unwrap();
}

#[test]
fn connected_socket_ignores_a_reply_from_another_source_port() {
    let (address, worker) = oracle(|socket| {
        let (_, peer) = receive(&socket);
        let other = UdpSocket::bind("127.0.0.1:0").unwrap();
        other.send_to(b"invalid unsolicited reply", peer).unwrap();
        thread::sleep(Duration::from_millis(20));
        socket.send_to(INFO, peer).unwrap();
    });
    let result = probe_info(address, Duration::from_secs(2)).unwrap();
    worker.join().unwrap();
    assert_eq!(result.exchanges.len(), 1);
    assert_eq!(result.info, info());
}

#[test]
fn rejects_nonloopback_zero_port_and_out_of_range_budgets_before_io() {
    assert!(matches!(
        probe_info("192.0.2.1:29416".parse().unwrap(), Duration::from_secs(1)),
        Err(ProbeError::LoopbackRequired)
    ));
    assert!(matches!(
        probe_info("127.0.0.1:0".parse().unwrap(), Duration::from_secs(1)),
        Err(ProbeError::InvalidPort)
    ));
    assert!(matches!(
        probe_info("127.0.0.1:1".parse().unwrap(), Duration::ZERO),
        Err(ProbeError::InvalidBudget)
    ));
    assert!(matches!(
        probe_info(
            "127.0.0.1:1".parse().unwrap(),
            MAX_BUDGET + Duration::from_millis(1)
        ),
        Err(ProbeError::InvalidBudget)
    ));
}

#[test]
fn address_hints_preserve_both_ports_and_do_not_invent_missing_data() {
    let peer = "127.0.0.1:29416".parse().unwrap();
    let mut info = info();
    assert_eq!(
        connect_address_hint(peer, &info),
        Some("127.0.0.1:29402:29416".into())
    );
    assert_eq!(
        connect_address_hint("[::1]:29416".parse().unwrap(), &info),
        None
    );
    assert_eq!(
        connect_address_hint("127.0.0.1:0".parse().unwrap(), &info),
        None
    );
    info.extra.as_mut().unwrap().game_port = Some(0);
    assert_eq!(connect_address_hint(peer, &info), None);
    info.extra.as_mut().unwrap().game_port = None;
    assert_eq!(connect_address_hint(peer, &info), None);
    info.extra = None;
    assert_eq!(connect_address_hint(peer, &info), None);
}

#[test]
fn ipv6_loopback_queries_work_without_inventing_a_dayz_address_hint() {
    let socket = UdpSocket::bind("[::1]:0").unwrap();
    socket
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    let address = socket.local_addr().unwrap();
    let worker = thread::spawn(move || {
        let (_, peer) = receive(&socket);
        socket.send_to(INFO, peer).unwrap();
    });
    let result = probe_info(address, Duration::from_secs(2)).unwrap();
    worker.join().unwrap();
    assert_eq!(result.info, info());
    assert!(result.local.is_ipv6());
    assert_eq!(result.connect_address_hint, None);
}

#[test]
fn public_responder_and_probe_complete_a_loopback_challenge() {
    use dayz_query::responder::{Challenges, Request};
    let (address, worker) = oracle(|socket| {
        let challenges = Challenges::default();
        let (first, peer) = receive(&socket);
        let Request::Challenge(cookie) = challenges.classify(peer.ip(), 29, true, &first) else {
            panic!("expected a cookie");
        };
        let reply = encode_reply(&Reply::Challenge(cookie)).unwrap();
        socket.send_to(&reply, peer).unwrap();
        let (retry, source) = receive(&socket);
        assert_eq!(source, peer);
        assert_eq!(
            challenges.classify(peer.ip(), 30, true, &retry),
            Request::Info
        );
        socket.send_to(INFO, peer).unwrap();
    });
    let result = probe_info(address, Duration::from_secs(2)).unwrap();
    worker.join().unwrap();
    assert_eq!(result.exchanges.len(), 2);
    assert_eq!(result.info, info());
}
