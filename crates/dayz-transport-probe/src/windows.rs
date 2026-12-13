//! Fixed, finite scenario using the selected loopback family.

use dayz_transport::{OBSERVED_RECEIVE_CAPACITY, ReceiveError, ReceiveOutcome, WindowsReceiver};
use serde_json::{Value, json};
use std::{
    net::{IpAddr, SocketAddr, UdpSocket},
    thread,
    time::{Duration, Instant},
};

const POLLING_BUDGET: Duration = Duration::from_secs(5);
const MAX_ATTEMPTS: u32 = 5_000;
const OVERSIZE_ERROR: i32 = 10040;
const SUFFIX: usize = 19;
const SENTINEL: u8 = 0x5a;

enum Expected<'a> {
    Packet(&'a [u8]),
    Zero,
    Oversize,
}

pub(super) fn scenario(started: Instant, ip: IpAddr, cases: &mut Vec<Value>) -> Result<(), String> {
    let deadline = started + POLLING_BUDGET;
    let receiver_socket =
        UdpSocket::bind((ip, 0)).map_err(|error| format!("receiver loopback bind: {error}"))?;
    let receiver_address = local_endpoint(&receiver_socket, ip)?;
    let sender =
        UdpSocket::bind((ip, 0)).map_err(|error| format!("sender loopback bind: {error}"))?;
    let sender_address = local_endpoint(&sender, ip)?;
    sender
        .set_nonblocking(true)
        .map_err(|error| format!("sender nonblocking setup: {error}"))?;
    let mut receiver = WindowsReceiver::from_socket(receiver_socket)
        .map_err(|error| format!("N6 constructor: {error}"))?;
    cases.push(json!({
        "case": "setup", "status": "passed",
        "receiver": receiver_address.to_string(),
        "sender": sender_address.to_string()
    }));
    let mut storage = [SENTINEL; OBSERVED_RECEIVE_CAPACITY + SUFFIX];
    require_empty(&mut receiver, &mut storage, "initial empty queue")?;
    cases.push(json!({"case": "initial_would_block", "status": "passed"}));

    let maximum = [0x77; OBSERVED_RECEIVE_CAPACITY];
    let oversize = [0x88; OBSERVED_RECEIVE_CAPACITY + 1];
    for (name, payload, expected) in [
        (
            "positive",
            b"rust-probe".as_slice(),
            Expected::Packet(b"rust-probe"),
        ),
        ("zero_length", &[][..], Expected::Zero),
        ("maximum", maximum.as_slice(), Expected::Packet(&maximum)),
        ("oversize", oversize.as_slice(), Expected::Oversize),
        (
            "recovery",
            b"after-error".as_slice(),
            Expected::Packet(b"after-error"),
        ),
    ] {
        if Instant::now() >= deadline {
            return Err(format!(
                "{name}: shared polling deadline expired before send"
            ));
        }
        let sent = sender
            .send_to(payload, receiver_address)
            .map_err(|error| format!("{name}: single nonblocking send: {error}"))?;
        if sent != payload.len() {
            return Err(format!(
                "{name}: sent {sent} bytes, expected {}",
                payload.len()
            ));
        }
        let observation = wait_for_result(
            &mut receiver,
            &mut storage,
            sender_address,
            expected,
            deadline,
        )
        .map_err(|error| format!("{name}: {error}"))?;
        if storage[OBSERVED_RECEIVE_CAPACITY..] != [SENTINEL; SUFFIX] {
            return Err(format!("{name}: inaccessible buffer suffix changed"));
        }
        cases.push(json!({
            "case": name, "status": "passed", "sent_bytes": sent,
            "observation": observation
        }));
        if name == "oversize" {
            require_empty(&mut receiver, &mut storage, "queue after oversize")?;
            cases.push(json!({"case": "empty_after_oversize", "status": "passed"}));
        }
    }
    // Both sockets are ordinary owned values and drop on success and all errors.
    Ok(())
}

fn local_endpoint(socket: &UdpSocket, ip: IpAddr) -> Result<SocketAddr, String> {
    match socket.local_addr().map_err(|error| error.to_string())? {
        address if address.ip() == ip && ip.is_loopback() && address.port() != 0 => Ok(address),
        address => Err(format!(
            "unexpected local endpoint {address}; expected loopback {ip} with ephemeral port"
        )),
    }
}

fn require_empty(
    receiver: &mut WindowsReceiver,
    storage: &mut [u8],
    label: &str,
) -> Result<(), String> {
    match receiver.receive(storage) {
        Ok(ReceiveOutcome::WouldBlock) => Ok(()),
        result => Err(format!("{label}: expected WouldBlock, observed {result:?}")),
    }
}

fn wait_for_result(
    receiver: &mut WindowsReceiver,
    storage: &mut [u8],
    sender: SocketAddr,
    expected: Expected<'_>,
    deadline: Instant,
) -> Result<Value, String> {
    let pointer = storage.as_ptr();
    for attempt in 1..=MAX_ATTEMPTS {
        if Instant::now() >= deadline {
            return Err("shared polling deadline expired".into());
        }
        match receiver.receive(storage) {
            Ok(ReceiveOutcome::WouldBlock) => thread::sleep(Duration::from_millis(1)),
            Ok(ReceiveOutcome::Received(datagram)) => {
                let Expected::Packet(bytes) = &expected else {
                    return Err("unexpected positive datagram".into());
                };
                if datagram.bytes() != *bytes
                    || datagram.bytes().as_ptr() != pointer
                    || datagram.source() != sender
                {
                    return Err(
                        "positive bytes, borrowed pointer or sender endpoint mismatch".into(),
                    );
                }
                return Ok(json!({
                    "outcome": "Received", "bytes": datagram.bytes().len(),
                    "source": datagram.source().to_string(), "attempts": attempt,
                    "borrowed_pointer_matches": true
                }));
            }
            Ok(ReceiveOutcome::ZeroLengthDatagram) => {
                if !matches!(expected, Expected::Zero) {
                    return Err("unexpected ZeroLengthDatagram".into());
                }
                return Ok(json!({"outcome": "ZeroLengthDatagram", "attempts": attempt}));
            }
            #[cfg(target_os = "linux")]
            Err(ReceiveError::InvalidCount { count, capacity })
                if matches!(expected, Expected::Oversize) && count as usize > capacity =>
            {
                return Ok(json!({"outcome": "Oversize", "attempts": attempt}));
            }
            Err(ReceiveError::Os(error)) => {
                if !matches!(expected, Expected::Oversize)
                    || error.raw_os_error() != Some(OVERSIZE_ERROR)
                {
                    return Err(format!(
                        "unexpected OS error: {error}, raw={:?}",
                        error.raw_os_error()
                    ));
                }
                return Ok(
                    json!({"outcome": "Os", "raw_os_error": OVERSIZE_ERROR, "attempts": attempt}),
                );
            }
            Err(error) => return Err(format!("unexpected receive validation error: {error}")),
        }
    }
    Err("finite receive attempt limit reached".into())
}
