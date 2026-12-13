//! Explicit composition of the accepted checksum and inner plain-manager output.
//!
//! Callers select plain output. Peer active gates, Basic caller/order, native
//! receiver/lifetime, retry/rebind and EEE construction remain outside this API.

use crate::{
    local_reply::{LocalReplySafetyError, plain_manager_output},
    packet_materialization::{PacketBuffer, PacketChecksumError},
};

/// Safety failures remain distinct from the inner manager's nonzero status.
/// This does not model the outer manager's status mapping or native return 9.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlainPeerPrepareError {
    ChecksumSafety(PacketChecksumError),
    LocalSafety(LocalReplySafetyError),
    InnerManagerStatus(u32),
}

/// Immutable prepared bytes in the recovered peer's fixed output bound.
pub struct PlainPeerDatagram {
    storage: [u8; 2048],
    length: usize,
}

impl PlainPeerDatagram {
    /// Prepare checksum first, then frame into exactly 2048 bytes of capacity.
    ///
    /// Counts 24..=2046 fit. Counts 2047/2048 retain the checksum mutation when
    /// framing rejects them; larger counts reject before checksum mutation.
    pub fn prepare(packet: &mut PacketBuffer) -> Result<Self, PlainPeerPrepareError> {
        packet
            .prepare_peer_checksum()
            .map_err(PlainPeerPrepareError::ChecksumSafety)?;
        let mut storage = [0; 2048];
        let mut count = 2048;
        let status = plain_manager_output(packet.bytes(), &mut storage, &mut count)
            .map_err(PlainPeerPrepareError::LocalSafety)?;
        if status != 0 {
            return Err(PlainPeerPrepareError::InnerManagerStatus(status));
        }
        // The accepted helper publishes count only after bounded footer writes.
        Ok(Self {
            storage,
            length: count as usize,
        })
    }

    /// Only the exact prepared extent, with no unused storage tail.
    pub fn bytes(&self) -> &[u8] {
        &self.storage[..self.length]
    }

    /// Submit these exact bytes once through the caller's borrowed socket.
    ///
    /// Invoking this requires caller-selected plain output and an explicit
    /// destination. This does not select a peer or implement its active gate,
    /// socket lifetime, retries or rebinds. Positive byte counts and WouldBlock
    /// remain distinct local outcomes; neither proves delivery or admission.
    #[cfg(any(windows, target_os = "linux"))]
    pub fn submit_once(
        &self,
        socket: &std::net::UdpSocket,
        destination: std::net::SocketAddr,
    ) -> Result<crate::send::RawSendOutcome, crate::send::RawSendError> {
        crate::send::send_on_socket(socket, destination, self.bytes())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::packet_materialization::PacketClock;

    struct Clock;
    impl PacketClock for Clock {
        type Error = ();
        fn elapsed_micros(&mut self) -> Result<u64, Self::Error> {
            Ok(42)
        }
    }

    fn packet(count: usize) -> PacketBuffer {
        let mut packet = PacketBuffer::try_new(count - 24 + 7, count + 7).unwrap();
        let mut source: Vec<u8> = (0..count).map(|i| (i % 251) as u8).collect();
        source[..2].copy_from_slice(&(count as u16).to_le_bytes());
        source[4..8].fill(0xa5); // Must be cleared before checksum calculation.
        packet.materialize(&source, &mut Clock).unwrap();
        packet
    }

    // Independent polynomial long division, rather than the production table.
    fn expected_packet(input: &[u8]) -> Vec<u8> {
        let mut expected = input.to_vec();
        expected[4..8].fill(0);
        let mut remainder = u64::from(u32::MAX);
        for &byte in &expected {
            remainder = (remainder << 8) | u64::from(byte);
            for power in (32..40).rev() {
                if remainder & (1_u64 << power) != 0 {
                    remainder ^= 0x1_04c1_1db7_u64 << (power - 32);
                }
            }
        }
        expected[4..8].copy_from_slice(&(!(remainder as u32)).to_le_bytes());
        expected
    }

    #[test]
    fn exact_bytes_checksum_then_footer_at_success_boundaries() {
        for count in [24, 255, 256, 2046] {
            let mut packet = packet(count);
            let expected = expected_packet(packet.bytes());
            let tail = packet.storage()[count..].to_vec();
            let prepared = PlainPeerDatagram::prepare(&mut packet).unwrap();
            let mut wire = expected.clone();
            wire.extend_from_slice(&[0x60 | ((count >> 8) as u8), count as u8]);
            assert_eq!(prepared.bytes(), wire);
            assert_eq!(prepared.bytes().len(), count + 2);
            assert_eq!(packet.bytes(), expected);
            assert_eq!(packet.timestamps(), [42, 42]);
            assert_eq!(&packet.storage()[count..], tail);
            let payload = crate::local_receive::local_fallback_payload(prepared.bytes()).unwrap();
            let mut received = payload.to_vec();
            assert_eq!(
                crate::processed_hash::validate_processed_output(
                    &mut received,
                    count as u64,
                    false
                ),
                Ok(crate::processed_envelope::EnvelopeDecision::Dispatch)
            );
            assert_eq!(received, expected);
        }
    }

    #[test]
    fn framing_rejection_keeps_checksum_and_other_packet_state() {
        for count in [2047, 2048] {
            let mut packet = packet(count);
            let expected = expected_packet(packet.bytes());
            let tail = packet.storage()[count..].to_vec();
            assert!(matches!(
                PlainPeerDatagram::prepare(&mut packet),
                Err(PlainPeerPrepareError::InnerManagerStatus(3))
            ));
            assert_eq!(packet.bytes(), expected);
            assert_eq!(packet.timestamps(), [42, 42]);
            assert_eq!(&packet.storage()[count..], tail);
        }
    }

    #[test]
    fn oversized_checksum_rejection_preserves_entire_storage() {
        let mut packet = packet(2049);
        let original = packet.storage().to_vec();
        assert!(matches!(
            PlainPeerDatagram::prepare(&mut packet),
            Err(PlainPeerPrepareError::ChecksumSafety(
                PacketChecksumError::PeerCapacityExceeded
            ))
        ));
        assert_eq!(packet.storage(), original);
        assert_eq!(packet.used(), 2049);
        assert_eq!(packet.timestamps(), [42, 42]);
    }

    #[test]
    fn repeated_preparation_is_deterministic_and_owns_exact_bytes() {
        let mut packet = packet(24);
        let first = PlainPeerDatagram::prepare(&mut packet).unwrap();
        let second = PlainPeerDatagram::prepare(&mut packet).unwrap();
        assert_eq!(first.bytes(), second.bytes());
        let saved = first.bytes().to_vec();
        packet.reset();
        assert_eq!(first.bytes(), saved);
        assert_eq!(first.bytes().len(), 26);
    }
}
