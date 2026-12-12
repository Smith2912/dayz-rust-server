//! Explicit Rust-owned record shared by the scoped handshake state branches.
//! Fields are logical data, not a native layout or recovered peer identity.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RecordMetadata {
    pub association: u32,
    pub route: [u8; 8],
    pub auxiliary: [u8; 8],
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HandlerOutput {
    pub kind: u32,
    pub metadata: RecordMetadata,
}

#[derive(Debug, PartialEq, Eq)]
pub struct HandshakeRecord<K> {
    pub state: u32,
    pub key: Option<K>,
    pub metadata: RecordMetadata,
    /// Opaque DWORD pair cleared by the observed state3/4 migration branches.
    pub reset_words: [u32; 2],
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PendingSelector(pub u16);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EstablishedAssociation(pub u16);

/// Only the legacy IPv4 representation has two trailing padding bytes.
/// IPv6 routing always uses the complete endpoint, including the scope ID.
#[derive(Debug, Clone, Copy)]
pub enum HandshakePeer {
    V4([u8; 8]),
    V6(std::net::SocketAddrV6),
}

impl From<std::net::SocketAddr> for HandshakePeer {
    fn from(source: std::net::SocketAddr) -> Self {
        match source {
            std::net::SocketAddr::V4(addr) => {
                let mut bytes = [0; 8];
                bytes[..4].copy_from_slice(&addr.ip().octets());
                bytes[4..6].copy_from_slice(&addr.port().to_le_bytes());
                Self::V4(bytes)
            }
            std::net::SocketAddr::V6(addr) => Self::V6(addr),
        }
    }
}

impl HandshakePeer {
    /// IPv4-only record metadata. Never use these bytes for routing.
    pub fn auxiliary(self) -> [u8; 8] {
        match self {
            Self::V4(bytes) => bytes,
            Self::V6(_) => [0; 8],
        }
    }

    pub fn same_identity(self, other: Self) -> bool {
        match (self, other) {
            (Self::V4(a), Self::V4(b)) => a[..6] == b[..6],
            (Self::V6(a), Self::V6(b)) => a == b,
            _ => false,
        }
    }
}
