#![cfg(any(windows, target_os = "linux"))]

use dayz_transport::{RawSendOutcome, ReceiveOutcome, WindowsReceiver};
use std::{
    net::{IpAddr, Ipv4Addr, Ipv6Addr, UdpSocket},
    time::{Duration, Instant},
};

#[test]
fn owned_ipv4_socket_roundtrip_uses_real_send_and_receive_without_game_protocol() {
    roundtrip(Ipv4Addr::LOCALHOST.into());
}

#[test]
fn owned_ipv6_socket_roundtrip() {
    roundtrip(Ipv6Addr::LOCALHOST.into());
}

fn roundtrip(ip: IpAddr) {
    let sender = UdpSocket::bind((ip, 0)).expect("owned loopback sender");
    let receiver = UdpSocket::bind((ip, 0)).expect("owned loopback receiver");
    let sender_address = sender.local_addr().unwrap();
    let receiver_address = receiver.local_addr().unwrap();
    assert!(sender_address.ip().is_loopback() && receiver_address.ip().is_loopback());
    let mut sender = WindowsReceiver::from_socket(sender).expect("consume/configure sender");
    let mut receiver = WindowsReceiver::from_socket(receiver).expect("consume/configure receiver");
    let mut storage = [0x5a; 2048];
    assert!(matches!(
        receiver.receive(&mut storage),
        Ok(ReceiveOutcome::WouldBlock)
    ));
    let fixture = b"owned non-game component fixture";
    assert_eq!(
        sender.send_to(receiver_address, fixture),
        Ok(RawSendOutcome::Positive {
            bytes: fixture.len()
        })
    );
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        match receiver
            .receive(&mut storage)
            .expect("receive owned fixture")
        {
            ReceiveOutcome::Received(message) => {
                assert_eq!(message.bytes(), fixture);
                assert_eq!(message.source(), sender_address);
                break;
            }
            ReceiveOutcome::WouldBlock => {
                assert!(Instant::now() < deadline, "owned loopback receive deadline");
                std::thread::sleep(Duration::from_millis(1));
            }
            ReceiveOutcome::ZeroLengthDatagram => panic!("unexpected empty fixture"),
        }
    }
    assert_eq!(
        storage[2047], 0x5a,
        "backend receives only admitted2047-byte prefix"
    );
    drop(sender);
    drop(receiver);
}
