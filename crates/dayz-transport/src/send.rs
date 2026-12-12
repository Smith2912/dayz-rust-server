//! One bounded Windows raw send attempt using an already-owned socket.
//!
//! No socket creation, bind, connect, retry, framing, delivery, or peer
//! acceptance is implied by this local submission result.
use std::{
    error::Error,
    fmt,
    mem::size_of,
    net::{SocketAddrV4, UdpSocket},
    os::windows::io::AsRawSocket,
};
use windows_sys::Win32::Networking::WinSock::{
    AF_INET, SOCKADDR, SOCKADDR_IN, SOCKET, WSAEWOULDBLOCK, WSAGetLastError, sendto,
};

/// A positive local submission count or a nonblocking would-block result.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RawSendOutcome {
    Positive { bytes: usize },
    WouldBlock,
}

/// Rust backend-count validation or the immediate WinSock error and result.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RawSendError {
    InvalidCount { count: i32, capacity: usize },
    Os { result: i32, code: i32 },
}

impl fmt::Display for RawSendError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidCount { count, capacity } => {
                write!(f, "send count {count} is outside 1..={capacity}")
            }
            Self::Os { result, code } => {
                write!(f, "send returned {result} with WinSock error {code}")
            }
        }
    }
}
impl Error for RawSendError {}

#[derive(Clone, Copy)]
enum BackendResult {
    Count(i32),
    NonPositive { result: i32, code: i32 },
}

trait SendBackend {
    fn send(
        &mut self,
        input: &[u8],
        destination: &SOCKADDR_IN,
        flags: i32,
        address_len: i32,
    ) -> BackendResult;
}

struct SocketBackend<'a> {
    socket: &'a UdpSocket,
}

impl SendBackend for SocketBackend<'_> {
    fn send(
        &mut self,
        input: &[u8],
        destination: &SOCKADDR_IN,
        flags: i32,
        address_len: i32,
    ) -> BackendResult {
        // SAFETY: The socket is borrowed and remains live. Input is an immutable
        // prefix bounded to i32::MAX; destination is initialized SDK storage,
        // passed with its exact length. All pointers live for this one call.
        let result = unsafe {
            sendto(
                self.socket.as_raw_socket() as SOCKET,
                input.as_ptr(),
                input.len() as i32,
                flags,
                (destination as *const SOCKADDR_IN).cast::<SOCKADDR>(),
                address_len,
            )
        };
        if result > 0 {
            BackendResult::Count(result)
        } else {
            // SAFETY: Query this thread's WinSock error immediately for every
            // nonpositive result, including zero, before any other OS call.
            let code = unsafe { WSAGetLastError() };
            BackendResult::NonPositive { result, code }
        }
    }
}

fn clamped_length(length: usize) -> usize {
    length.min(i32::MAX as usize)
}

fn socket_address(destination: SocketAddrV4) -> SOCKADDR_IN {
    let mut address = SOCKADDR_IN {
        sin_family: AF_INET,
        sin_port: destination.port().to_be(),
        ..SOCKADDR_IN::default()
    };
    // Writing a union integer view is safe; from_ne_bytes preserves the four
    // IPv4 octets in memory regardless of host byte order.
    address.sin_addr.S_un.S_addr = u32::from_ne_bytes(destination.ip().octets());
    address
}

fn send_with_backend(
    backend: &mut impl SendBackend,
    destination: SocketAddrV4,
    input: &[u8],
) -> Result<RawSendOutcome, RawSendError> {
    let prefix = &input[..clamped_length(input.len())];
    let address = socket_address(destination);
    match backend.send(prefix, &address, 0, size_of::<SOCKADDR_IN>() as i32) {
        BackendResult::Count(count) => {
            if count <= 0 || count as usize > prefix.len() {
                return Err(RawSendError::InvalidCount {
                    count,
                    capacity: prefix.len(),
                });
            }
            Ok(RawSendOutcome::Positive {
                bytes: count as usize,
            })
        }
        BackendResult::NonPositive { result, code } => {
            if result > 0 {
                return Err(RawSendError::InvalidCount {
                    count: result,
                    capacity: prefix.len(),
                });
            }
            if code == WSAEWOULDBLOCK {
                Ok(RawSendOutcome::WouldBlock)
            } else {
                Err(RawSendError::Os { result, code })
            }
        }
    }
}

/// Submit at most one datagram using an existing borrowed socket.
///
/// Positive or would-block outcomes describe the local operation only. No
/// remote delivery, retry, socket lifecycle or game-protocol claim follows.
pub(crate) fn send_on_socket(
    socket: &UdpSocket,
    destination: SocketAddrV4,
    input: &[u8],
) -> Result<RawSendOutcome, RawSendError> {
    send_with_backend(&mut SocketBackend { socket }, destination, input)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::Ipv4Addr;

    struct Fake {
        response: BackendResult,
        calls: usize,
        bytes: Vec<u8>,
        address: Option<SOCKADDR_IN>,
        flags: i32,
        address_len: i32,
    }
    impl Fake {
        fn new(response: BackendResult) -> Self {
            Self {
                response,
                calls: 0,
                bytes: Vec::new(),
                address: None,
                flags: -1,
                address_len: -1,
            }
        }
    }
    impl SendBackend for Fake {
        fn send(
            &mut self,
            input: &[u8],
            destination: &SOCKADDR_IN,
            flags: i32,
            address_len: i32,
        ) -> BackendResult {
            self.calls += 1;
            self.bytes.extend_from_slice(input);
            self.address = Some(*destination);
            self.flags = flags;
            self.address_len = address_len;
            self.response
        }
    }
    fn destination() -> SocketAddrV4 {
        SocketAddrV4::new(Ipv4Addr::new(192, 0, 2, 7), 0x1234)
    }

    #[test]
    fn unsigned_clamp_covers_boundary_without_large_allocation() {
        assert_eq!(clamped_length(i32::MAX as usize), i32::MAX as usize);
        assert_eq!(clamped_length(i32::MAX as usize + 1), i32::MAX as usize);
        assert_eq!(clamped_length(usize::MAX), i32::MAX as usize);
    }

    #[test]
    fn destination_flags_input_and_partial_positive_are_preserved() {
        let mut backend = Fake::new(BackendResult::Count(2));
        assert_eq!(
            send_with_backend(&mut backend, destination(), &[4, 5, 6]),
            Ok(RawSendOutcome::Positive { bytes: 2 })
        );
        assert_eq!(backend.calls, 1);
        assert_eq!(backend.bytes, [4, 5, 6]);
        assert_eq!(backend.flags, 0);
        assert_eq!(backend.address_len, 16);
        let address = backend.address.unwrap();
        assert_eq!(size_of::<SOCKADDR_IN>(), 16);
        assert_eq!(address.sin_family, AF_INET);
        assert_eq!(address.sin_port.to_ne_bytes(), [0x12, 0x34]);
        // SAFETY: socket_address initialized the entire integer union view.
        assert_eq!(
            unsafe { address.sin_addr.S_un.S_addr }.to_ne_bytes(),
            [192, 0, 2, 7]
        );
        assert_eq!(address.sin_zero, [0; 8]);
    }

    #[test]
    fn empty_input_still_calls_and_zero_result_uses_error_code() {
        for (code, expected) in [
            (WSAEWOULDBLOCK, Ok(RawSendOutcome::WouldBlock)),
            (0, Err(RawSendError::Os { result: 0, code: 0 })),
        ] {
            let mut backend = Fake::new(BackendResult::NonPositive { result: 0, code });
            assert_eq!(
                send_with_backend(&mut backend, destination(), &[]),
                expected
            );
            assert_eq!(backend.calls, 1);
            assert!(backend.bytes.is_empty());
        }
    }

    #[test]
    fn nonpositive_error_and_invalid_injected_counts_remain_distinct() {
        let mut backend = Fake::new(BackendResult::NonPositive {
            result: -1,
            code: WSAEWOULDBLOCK,
        });
        assert_eq!(
            send_with_backend(&mut backend, destination(), &[1]),
            Ok(RawSendOutcome::WouldBlock)
        );
        backend.response = BackendResult::NonPositive {
            result: -1,
            code: 77,
        };
        assert_eq!(
            send_with_backend(&mut backend, destination(), &[1]),
            Err(RawSendError::Os {
                result: -1,
                code: 77
            })
        );
        backend.response = BackendResult::Count(0);
        assert_eq!(
            send_with_backend(&mut backend, destination(), &[1]),
            Err(RawSendError::InvalidCount {
                count: 0,
                capacity: 1
            })
        );
        backend.response = BackendResult::Count(-1);
        assert_eq!(
            send_with_backend(&mut backend, destination(), &[1]),
            Err(RawSendError::InvalidCount {
                count: -1,
                capacity: 1
            })
        );
        backend.response = BackendResult::Count(2);
        assert_eq!(
            send_with_backend(&mut backend, destination(), &[1]),
            Err(RawSendError::InvalidCount {
                count: 2,
                capacity: 1
            })
        );
    }
}
