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

/// Retains eight owned bytes; native lookup identity compares only the first6.
#[derive(Debug, Clone, Copy)]
pub struct HandshakePeer(pub [u8; 8]);

impl HandshakePeer {
    /// Fresh validated IPv4 source adapter; final2 bytes are Rust-owned zeros.
    /// This uses R35's address4/host-port2 observations, not a native SocketAddr ABI.
    pub fn from_ipv4(source: std::net::SocketAddrV4) -> Self {
        let mut bytes = [0; 8];
        bytes[..4].copy_from_slice(&source.ip().octets());
        bytes[4..6].copy_from_slice(&source.port().to_le_bytes());
        Self(bytes)
    }

    pub fn same_identity(self, other: Self) -> bool {
        self.0[..6] == other.0[..6]
    }
}
