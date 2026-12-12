//! R43's established-record opaque value update on the actual owned record.
use super::*;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ControlUpdate {
    Missing,
    Updated { session: SessionId },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ControlUpdateError {
    BindingUnavailable,
}

impl<K> HandshakeOwner<K> {
    pub fn record_control(&self, id: SessionId) -> Option<u64> {
        self.sessions.get(id).map(|entry| entry.control_word)
    }

    /// Set S+18's logical opaque field, then clear both reset words. A genuine
    /// miss models native1; no key/state predicate or key mutation is added.
    pub fn set_established_control(
        &mut self,
        source: SocketAddrV4,
        value: u64,
    ) -> Result<ControlUpdate, ControlUpdateError> {
        let peer = HandshakePeer::from_ipv4(source);
        let Some(row) = self
            .bindings
            .established
            .iter()
            .find(|row| row.peer.same_identity(peer))
            .copied()
        else {
            return Ok(ControlUpdate::Missing);
        };
        if self.sessions.peer(row.id) != Some(SocketAddr::V4(source)) {
            return Err(ControlUpdateError::BindingUnavailable);
        }
        let entry = self
            .sessions
            .get_mut(row.id)
            .ok_or(ControlUpdateError::BindingUnavailable)?;
        if !entry.peer.same_identity(row.peer)
            || EstablishedAssociation(entry.record.metadata.association as u16) != row.selector
        {
            return Err(ControlUpdateError::BindingUnavailable);
        }
        entry.control_word = value;
        entry.record.reset_words = [0, 0];
        Ok(ControlUpdate::Updated { session: row.id })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dayz_transport::handshake_record::RecordMetadata;
    fn source() -> SocketAddrV4 {
        SocketAddrV4::new([127, 0, 0, 1].into(), 7)
    }
    #[test]
    fn actual_control_updates_without_a_crypto_key_or_state_gate() {
        let mut owner = HandshakeOwner::<u32>::new(1, 1).unwrap();
        assert_eq!(
            owner.set_established_control(source(), 99),
            Ok(ControlUpdate::Missing)
        );
        let id = owner
            .admit(
                source(),
                PendingSelector(5),
                HandshakeRecord {
                    state: 99,
                    key: None,
                    metadata: RecordMetadata {
                        association: 0xabcd_0065,
                        route: [7; 8],
                        auxiliary: [8; 8],
                    },
                    reset_words: [9, 10],
                },
            )
            .unwrap();
        owner
            .bindings
            .associate(
                Selection {
                    id,
                    peer: HandshakePeer::from_ipv4(source()),
                    pending: PendingSelector(5),
                },
                EstablishedAssociation(101),
            )
            .unwrap();
        assert_eq!(owner.record_control(id), Some(0));
        assert_eq!(
            owner.set_established_control(source(), 0xdead_beef_0123_4567),
            Ok(ControlUpdate::Updated { session: id })
        );
        assert_eq!(owner.record_control(id), Some(0xdead_beef_0123_4567));
        let record = owner.record(id).unwrap();
        assert_eq!(record.state, 99);
        assert_eq!(record.key, None);
        assert_eq!(record.reset_words, [0, 0]);
        assert_eq!(record.metadata.route, [7; 8]);
        owner.bindings.established[0].selector = EstablishedAssociation(999);
        assert_eq!(
            owner.set_established_control(source(), 1),
            Err(ControlUpdateError::BindingUnavailable)
        );
        assert_eq!(owner.record_control(id), Some(0xdead_beef_0123_4567));
        assert!(owner.remove(id).is_some());
        assert_eq!(
            owner.set_established_control(source(), 1),
            Ok(ControlUpdate::Missing)
        );
    }
}
