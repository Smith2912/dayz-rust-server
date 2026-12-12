//! Bounded loopback-only query transport for reference comparisons.
//! This sends public INFO queries, not DayZ connection/authentication messages.
use crate::{Info, MAX_DATAGRAM, Reply, decode_reply, info_request};
use serde::Serialize;
use std::{
    fmt, io,
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, UdpSocket},
    time::{Duration, Instant},
};

pub const MAX_BUDGET: Duration = Duration::from_secs(5);
pub const MAX_CHALLENGES: usize = 2;

#[derive(Debug)]
pub enum ProbeError {
    LoopbackRequired,
    InvalidPort,
    InvalidBudget,
    Timeout,
    ChallengeLimit,
    Io(io::Error),
    Decode(crate::Error),
}
impl fmt::Display for ProbeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::LoopbackRequired => f.write_str("probe destination must be a loopback IP"),
            Self::InvalidPort => f.write_str("query destination port must be nonzero"),
            Self::InvalidBudget => {
                f.write_str("query budget must be greater than zero and at most five seconds")
            }
            Self::Timeout => f.write_str("query deadline expired"),
            Self::ChallengeLimit => f.write_str("query challenge rotation limit reached"),
            Self::Io(error) => write!(f, "query I/O: {error}"),
            Self::Decode(error) => write!(f, "query reply: {error}"),
        }
    }
}
impl std::error::Error for ProbeError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(error) => Some(error),
            Self::Decode(error) => Some(error),
            _ => None,
        }
    }
}
impl From<io::Error> for ProbeError {
    fn from(error: io::Error) -> Self {
        if matches!(
            error.kind(),
            io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock
        ) {
            Self::Timeout
        } else {
            Self::Io(error)
        }
    }
}

#[derive(Debug, Serialize)]
pub struct Exchange {
    pub request_hex: String,
    pub response_hex: String,
}
#[derive(Debug, Serialize)]
pub struct ProbeResult {
    pub peer: SocketAddr,
    pub local: SocketAddr,
    pub elapsed_ms: u64,
    pub exchanges: Vec<Exchange>,
    pub info: Box<Info>,
    /// The IPv4 representation used by shipped DayZGame.Connect when its query
    /// port is explicit. No game-port inference is made if EDF omits it.
    pub connect_address_hint: Option<String>,
}

fn hex(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &byte in bytes {
        out.push(DIGITS[(byte >> 4) as usize] as char);
        out.push(DIGITS[(byte & 15) as usize] as char);
    }
    out
}

/// Derive an explicit query-port hint without guessing an absent game port or
/// unmeasured IPv6 DayZ address syntax. This does not connect a game client.
pub fn connect_address_hint(peer: SocketAddr, info: &Info) -> Option<String> {
    let IpAddr::V4(ip) = peer.ip() else {
        return None;
    };
    let game_port = info.extra.as_ref()?.game_port?;
    if game_port == 0 || peer.port() == 0 {
        return None;
    }
    Some(format!("{ip}:{game_port}:{}", peer.port()))
}

/// Probe one literal loopback endpoint with one total deadline and at most
/// three sends. A connected UDP socket filters replies to the selected peer.
/// Invalid packets and unsupported split replies fail; they are never success.
pub fn probe_info(peer: SocketAddr, budget: Duration) -> Result<ProbeResult, ProbeError> {
    if !peer.ip().is_loopback() {
        return Err(ProbeError::LoopbackRequired);
    }
    if peer.port() == 0 {
        return Err(ProbeError::InvalidPort);
    }
    if budget.is_zero() || budget > MAX_BUDGET {
        return Err(ProbeError::InvalidBudget);
    }
    let start = Instant::now();
    let local_ip = if peer.is_ipv4() {
        IpAddr::V4(Ipv4Addr::LOCALHOST)
    } else {
        IpAddr::V6(Ipv6Addr::LOCALHOST)
    };
    let socket = UdpSocket::bind(SocketAddr::new(local_ip, 0))?;
    socket.connect(peer)?;
    let local = socket.local_addr()?;
    let mut challenge = None;
    let mut exchanges = Vec::new();
    let mut buffer = vec![0_u8; MAX_DATAGRAM + 1];
    for attempt in 0..=MAX_CHALLENGES {
        let remaining = budget
            .checked_sub(start.elapsed())
            .filter(|d| !d.is_zero())
            .ok_or(ProbeError::Timeout)?;
        socket.set_write_timeout(Some(remaining))?;
        let request = info_request(challenge);
        if socket.send(&request)? != request.len() {
            return Err(ProbeError::Io(io::Error::new(
                io::ErrorKind::WriteZero,
                "partial UDP send",
            )));
        }
        let remaining = budget
            .checked_sub(start.elapsed())
            .filter(|d| !d.is_zero())
            .ok_or(ProbeError::Timeout)?;
        socket.set_read_timeout(Some(remaining))?;
        let length = socket.recv(&mut buffer)?;
        if start.elapsed() >= budget {
            return Err(ProbeError::Timeout);
        }
        let response = &buffer[..length];
        let reply = decode_reply(response).map_err(ProbeError::Decode)?;
        exchanges.push(Exchange {
            request_hex: hex(&request),
            response_hex: hex(response),
        });
        match reply {
            Reply::Info(info) => {
                let hint = connect_address_hint(peer, &info);
                return Ok(ProbeResult {
                    peer,
                    local,
                    elapsed_ms: start.elapsed().as_millis() as u64,
                    exchanges,
                    info,
                    connect_address_hint: hint,
                });
            }
            Reply::Challenge(value) if attempt < MAX_CHALLENGES => challenge = Some(value),
            Reply::Challenge(_) => return Err(ProbeError::ChallengeLimit),
        }
    }
    unreachable!("every final iteration returns metadata, an error or the challenge limit")
}
