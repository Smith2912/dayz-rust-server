//! One bounded raw send attempt using an already-owned socket.
//!
//! No socket creation, bind, connect, retry, framing, delivery, or peer
//! acceptance is implied by this local submission result.
use std::{
    error::Error,
    fmt,
    net::{SocketAddr, UdpSocket},
};
#[cfg(windows)]
use std::{mem::size_of, os::windows::io::AsRawSocket};
#[cfg(windows)]
use windows_sys::Win32::Networking::WinSock::{
    AF_INET, AF_INET6, SOCKADDR, SOCKADDR_IN, SOCKADDR_IN6, SOCKADDR_INET, SOCKET, WSAEWOULDBLOCK,
    WSAGetLastError, sendto,
};

/// A positive local submission count or a nonblocking would-block result.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RawSendOutcome {
    Positive { bytes: usize },
    WouldBlock,
}

/// Rust backend-count validation or the immediate socket error and result.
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
                write!(f, "send returned {result} with socket error {code}")
            }
        }
    }
}
impl Error for RawSendError {}

#[cfg(windows)]
#[derive(Clone, Copy)]
enum BackendResult {
    Count(i32),
    NonPositive { result: i32, code: i32 },
}

#[cfg(windows)]
trait SendBackend {
    fn send(
        &mut self,
        input: &[u8],
        destination: &SOCKADDR_INET,
        flags: i32,
        address_len: i32,
    ) -> BackendResult;
}

#[cfg(windows)]
struct SocketBackend<'a> {
    socket: &'a UdpSocket,
}

#[cfg(windows)]
impl SendBackend for SocketBackend<'_> {
    fn send(
        &mut self,
        input: &[u8],
        destination: &SOCKADDR_INET,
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
                (destination as *const SOCKADDR_INET).cast::<SOCKADDR>(),
                address_len,
            )
        };
        if result > 0 {
            BackendResult::Count(result)
        } else {
            // SAFETY: Query this thread's socket error immediately for every
            // nonpositive result, including zero, before any other OS call.
            let code = unsafe { WSAGetLastError() };
            BackendResult::NonPositive { result, code }
        }
    }
}

fn clamped_length(length: usize) -> usize {
    length.min(i32::MAX as usize)
}

#[cfg(windows)]
fn socket_address(destination: SocketAddr) -> (SOCKADDR_INET, i32) {
    match destination {
        SocketAddr::V4(addr) => {
            let mut raw = SOCKADDR_IN {
                sin_family: AF_INET,
                sin_port: addr.port().to_be(),
                ..Default::default()
            };
            raw.sin_addr.S_un.S_addr = u32::from_ne_bytes(addr.ip().octets());
            (SOCKADDR_INET { Ipv4: raw }, size_of::<SOCKADDR_IN>() as i32)
        }
        SocketAddr::V6(addr) => {
            let mut raw = SOCKADDR_IN6 {
                sin6_family: AF_INET6,
                sin6_port: addr.port().to_be(),
                sin6_flowinfo: addr.flowinfo().to_be(),
                ..Default::default()
            };
            raw.sin6_addr.u.Byte = addr.ip().octets();
            raw.Anonymous.sin6_scope_id = addr.scope_id();
            (
                SOCKADDR_INET { Ipv6: raw },
                size_of::<SOCKADDR_IN6>() as i32,
            )
        }
    }
}

#[cfg(windows)]
fn send_with_backend(
    backend: &mut impl SendBackend,
    destination: SocketAddr,
    input: &[u8],
) -> Result<RawSendOutcome, RawSendError> {
    let prefix = &input[..clamped_length(input.len())];
    let (address, length) = socket_address(destination);
    match backend.send(prefix, &address, 0, length) {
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
    destination: SocketAddr,
    input: &[u8],
) -> Result<RawSendOutcome, RawSendError> {
    #[cfg(target_os = "linux")]
    match socket.send_to(&input[..clamped_length(input.len())], destination) {
        Ok(0) => Err(RawSendError::InvalidCount {
            count: 0,
            capacity: input.len(),
        }),
        Ok(bytes) => Ok(RawSendOutcome::Positive { bytes }),
        Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => Ok(RawSendOutcome::WouldBlock),
        Err(e) => Err(RawSendError::Os {
            result: -1,
            code: e.raw_os_error().unwrap_or(0),
        }),
    }
    #[cfg(windows)]
    send_with_backend(&mut SocketBackend { socket }, destination, input)
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;
    use std::net::Ipv4Addr;

    struct Fake {
        response: BackendResult,
        calls: usize,
        bytes: Vec<u8>,
        address: Option<SOCKADDR_INET>,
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
            destination: &SOCKADDR_INET,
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
    fn destination() -> SocketAddr {
        SocketAddr::new(Ipv4Addr::new(192, 0, 2, 7).into(), 0x1234)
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
        let address = unsafe { backend.address.unwrap().Ipv4 };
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
