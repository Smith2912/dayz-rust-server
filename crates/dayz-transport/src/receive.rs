//! One raw receive attempt, with no packet allocation or retention.
//!
//! N5 Evidence ev_dfd77c327dae06257e4d0a235f4cdd58d69a7dc9ed5c84d81715542b3c774974
//! records flags-0 recvfrom and local count/source behavior. The callback in
//! ev_1c8d122ea0b934df3f3ad28157bfb46b16cfa2728e57742328bb2b7bf8dc81b4
//! supplies 2047 input bytes, distinct from 2048 downstream output capacity.
//! N6 deliberately chooses socket ownership/nonblocking setup, typed endpoints and
//! outcomes. Native mode setup, source-context carry and computed manager target
//! remain unrecovered; this module performs no manager call or native ABI mapping.

use std::{
    error::Error,
    fmt, io,
    net::{SocketAddr, UdpSocket},
};
#[cfg(windows)]
use std::{
    mem::size_of,
    net::{Ipv4Addr, SocketAddrV6},
    os::windows::io::AsRawSocket,
};
#[cfg(windows)]
use windows_sys::Win32::Networking::WinSock::{
    AF_INET, AF_INET6, SOCKADDR, SOCKADDR_IN, SOCKADDR_IN6, SOCKADDR_INET, SOCKET, SOCKET_ERROR,
    WSAEWOULDBLOCK, WSAGetLastError, recvfrom,
};

/// Input capacity of the selected native callback, not a general MTU or protocol limit.
pub const OBSERVED_RECEIVE_CAPACITY: usize = 2047;

/// A positive datagram view into the actual caller-supplied buffer prefix.
///
/// Source validity conveys no authentication, decoding, or native session identity.
pub struct ReceivedDatagram<'b> {
    bytes: &'b [u8],
    source: SocketAddr,
}

impl ReceivedDatagram<'_> {
    pub fn bytes(&self) -> &[u8] {
        self.bytes
    }

    pub fn source(&self) -> SocketAddr {
        self.source
    }
}

impl fmt::Debug for ReceivedDatagram<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ReceivedDatagram")
            .field("length", &self.bytes.len())
            .field("source", &self.source)
            .finish_non_exhaustive()
    }
}

/// Exactly one receive attempt; the nonpositive outcomes expose no bytes or source.
#[derive(Debug)]
pub enum ReceiveOutcome<'b> {
    Received(ReceivedDatagram<'b>),
    WouldBlock,
    ZeroLengthDatagram,
}

/// Rust validation and OS errors, never native game/disconnect codes or packet data.
#[derive(Debug)]
pub enum ReceiveError {
    BufferTooSmall { provided: usize, required: usize },
    InvalidCount { count: i32, capacity: usize },
    InvalidSourceAddress { length: i32, family: u16 },
    Os(io::Error),
}

impl fmt::Display for ReceiveError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::BufferTooSmall { provided, required } => {
                write!(
                    f,
                    "receive buffer has {provided} bytes; requires {required}"
                )
            }
            Self::InvalidCount { count, capacity } => {
                write!(f, "receive count {count} is outside 1..={capacity}")
            }
            Self::InvalidSourceAddress { length, family } => {
                write!(f, "invalid receive source length {length}, family {family}")
            }
            Self::Os(error) => write!(f, "receive OS error: {error}"),
        }
    }
}

impl Error for ReceiveError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Os(error) => Some(error),
            _ => None,
        }
    }
}

/// Owns a caller-created socket for serialized receive and explicit raw send.
/// No bind/connect, background work, automatic retry or buffering is performed.
///
/// Caller-retained clones must not receive from this socket or change its shared
/// blocking mode. This API cannot prevent already-existing clones outside its ownership.
pub struct WindowsReceiver {
    socket: UdpSocket,
    #[cfg(target_os = "linux")]
    scratch: [u8; OBSERVED_RECEIVE_CAPACITY + 1],
}

impl WindowsReceiver {
    /// Consume an existing IPv4 or IPv6 socket, then configure it nonblocking.
    ///
    /// This mode setup is an N6 Rust policy, not recovered native setup. Validation
    /// or configuration failure drops the consumed socket. No socket is created,
    /// bound, connected, cloned or converted into a second raw-handle owner.
    pub fn from_socket(socket: UdpSocket) -> io::Result<Self> {
        socket.set_nonblocking(true)?;
        Ok(Self {
            socket,
            #[cfg(target_os = "linux")]
            scratch: [0; OBSERVED_RECEIVE_CAPACITY + 1],
        })
    }

    /// Borrow caller storage for exactly one attempt, with no waiting or retry.
    ///
    /// Buffers smaller than 2047 fail before the backend is entered. Larger
    /// suffixes are never supplied to the backend. An OS/error outcome can leave
    /// the prefix modified, but exposes no valid datagram view. Would-block and
    /// zero do not supply a fresh source or reproduce native source-context carry.
    pub fn receive<'b>(
        &mut self,
        buffer: &'b mut [u8],
    ) -> Result<ReceiveOutcome<'b>, ReceiveError> {
        #[cfg(target_os = "linux")]
        {
            if buffer.len() < OBSERVED_RECEIVE_CAPACITY {
                return Err(ReceiveError::BufferTooSmall {
                    provided: buffer.len(),
                    required: OBSERVED_RECEIVE_CAPACITY,
                });
            }
            // recv_from silently truncates on Linux. A spare byte distinguishes
            // oversized datagrams without exposing a truncated packet to the parser.
            match self.socket.recv_from(&mut self.scratch) {
                Ok((0, _)) => Ok(ReceiveOutcome::ZeroLengthDatagram),
                Ok((n, _)) if n > OBSERVED_RECEIVE_CAPACITY => Err(ReceiveError::InvalidCount {
                    count: n as i32,
                    capacity: OBSERVED_RECEIVE_CAPACITY,
                }),
                Ok((n, source)) => {
                    buffer[..n].copy_from_slice(&self.scratch[..n]);
                    Ok(ReceiveOutcome::Received(ReceivedDatagram {
                        bytes: &buffer[..n],
                        source,
                    }))
                }
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => Ok(ReceiveOutcome::WouldBlock),
                Err(e) => Err(ReceiveError::Os(e)),
            }
        }
        #[cfg(windows)]
        receive_with_backend(
            &mut SocketBackend {
                socket: &self.socket,
            },
            buffer,
        )
    }

    /// One flags-zero send attempt on this same caller-created socket.
    /// A positive OS count is not delivery; WouldBlock never claims a sent packet.
    pub fn send_to(
        &mut self,
        destination: SocketAddr,
        input: &[u8],
    ) -> Result<crate::send::RawSendOutcome, crate::send::RawSendError> {
        crate::send::send_on_socket(&self.socket, destination, input)
    }
}

#[cfg(windows)]
enum BackendResult {
    Count {
        count: i32,
        source: SOCKADDR_INET,
        source_length: i32,
    },
    OsError(i32),
}

#[cfg(windows)]
trait ReceiveBackend {
    fn receive(&mut self, buffer: &mut [u8]) -> BackendResult;
}

#[cfg(windows)]
struct SocketBackend<'s> {
    socket: &'s UdpSocket,
}

#[cfg(windows)]
impl ReceiveBackend for SocketBackend<'_> {
    fn receive(&mut self, buffer: &mut [u8]) -> BackendResult {
        debug_assert_eq!(buffer.len(), OBSERVED_RECEIVE_CAPACITY);
        let mut source = SOCKADDR_INET::default();
        let mut source_length = size_of::<SOCKADDR_INET>() as i32;
        // SAFETY: The owned standard-library socket remains live and its raw
        // handle is borrowed only. The private common path supplies exactly 2047
        // writable bytes, which fit i32. `source` is a zero-initialized SDK object,
        // and its advertised capacity is exactly its allocation. All pointers
        // remain live for this one synchronous call; none is retained here.
        let count = unsafe {
            recvfrom(
                self.socket.as_raw_socket() as SOCKET,
                buffer.as_mut_ptr(),
                buffer.len() as i32,
                0,
                (&raw mut source).cast::<SOCKADDR>(),
                &raw mut source_length,
            )
        };
        if count == SOCKET_ERROR {
            // SAFETY: Capture this thread's WinSock error immediately after the
            // failed call, before any other OS call. std owns WSA/socket lifetime;
            // no WSAStartup, cleanup, close or duplicate ownership is introduced.
            let code = unsafe { WSAGetLastError() };
            BackendResult::OsError(code)
        } else {
            BackendResult::Count {
                count,
                source,
                source_length,
            }
        }
    }
}

#[cfg(windows)]
fn source_address(source: &SOCKADDR_INET, length: i32) -> Result<SocketAddr, ReceiveError> {
    // SAFETY: recvfrom receives zeroed storage large enough for both families.
    // The common family field and exact length select the initialized SDK view.
    let family = unsafe { source.si_family };
    match family {
        AF_INET if length == size_of::<SOCKADDR_IN>() as i32 => {
            let addr = unsafe { source.Ipv4 };
            let ip = unsafe { addr.sin_addr.S_un.S_addr }.to_ne_bytes();
            Ok(SocketAddr::new(
                Ipv4Addr::from(ip).into(),
                u16::from_be(addr.sin_port),
            ))
        }
        AF_INET6 if length == size_of::<SOCKADDR_IN6>() as i32 => {
            let addr = unsafe { source.Ipv6 };
            Ok(SocketAddr::V6(SocketAddrV6::new(
                unsafe { addr.sin6_addr.u.Byte }.into(),
                u16::from_be(addr.sin6_port),
                u32::from_be(addr.sin6_flowinfo),
                unsafe { addr.Anonymous.sin6_scope_id },
            )))
        }
        _ => Err(ReceiveError::InvalidSourceAddress { length, family }),
    }
}

#[cfg(windows)]
fn receive_with_backend<'b>(
    backend: &mut impl ReceiveBackend,
    buffer: &'b mut [u8],
) -> Result<ReceiveOutcome<'b>, ReceiveError> {
    if buffer.len() < OBSERVED_RECEIVE_CAPACITY {
        return Err(ReceiveError::BufferTooSmall {
            provided: buffer.len(),
            required: OBSERVED_RECEIVE_CAPACITY,
        });
    }
    let prefix = &mut buffer[..OBSERVED_RECEIVE_CAPACITY];
    match backend.receive(prefix) {
        BackendResult::OsError(WSAEWOULDBLOCK) => Ok(ReceiveOutcome::WouldBlock),
        BackendResult::OsError(code) => Err(ReceiveError::Os(io::Error::from_raw_os_error(code))),
        BackendResult::Count { count: 0, .. } => Ok(ReceiveOutcome::ZeroLengthDatagram),
        BackendResult::Count {
            count,
            source,
            source_length,
        } => {
            if count < 1 || count as usize > prefix.len() {
                return Err(ReceiveError::InvalidCount {
                    count,
                    capacity: prefix.len(),
                });
            }
            let source = source_address(&source, source_length)?;
            Ok(ReceiveOutcome::Received(ReceivedDatagram {
                bytes: &prefix[..count as usize],
                source,
            }))
        }
    }
}

#[cfg(all(test, windows))]
mod tests;
