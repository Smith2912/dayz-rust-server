//! Established lookup and local receive processing under one actual owner.
use super::*;
use dayz_transport::local_receive::{
    LocalReceiveError, LocalReceiveOutcome, ReceiveRecord, ReceiveSelection,
    local_receive_postprocess, process_local_receive_tracked,
};

/// The actual selected binding (if any), and the branch taken on local bytes.
/// Neither a selected record nor a successful local status authenticates a peer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OwnedReceiveOutcome {
    pub selected: Option<(EstablishedAssociation, SessionId)>,
    pub local: LocalReceiveOutcome,
    /// Actual numeric transform result before state/suffix or original fallback.
    /// None means no transform ran. This is additional Rust provenance, not a
    /// native output field or an authentication assertion.
    pub transform_status: Option<u32>,
}

/// Rust custody/safety failures, separate from native numeric branch statuses.
#[derive(Debug, PartialEq, Eq)]
pub enum OwnerReceiveError<E> {
    BindingUnavailable,
    MissingKey,
    Local(LocalReceiveError),
    Transform(E),
}

impl<K> HandshakeOwner<K> {
    /// Select the established record and exclusively use its actual owned key.
    ///
    /// `source` and `input` must be from the same fresh positive IPv4 receive.
    /// This does not poll a socket or turn WouldBlock into an empty packet.
    /// Pending-only entries do not select a key. Broken established bindings
    /// fail explicitly, without the missing-record plaintext fallback. No maps
    /// or handshake states are changed, and no packet-sized allocation occurs.
    pub fn receive_local_with<E, F>(
        &mut self,
        source: SocketAddrV4,
        input: &[u8],
        output: &mut [u8],
        count: &mut u64,
        transform: F,
    ) -> Result<OwnedReceiveOutcome, OwnerReceiveError<E>>
    where
        F: FnOnce(&mut K, &mut [u8], &mut u64, u64) -> Result<u32, E>,
    {
        let peer = HandshakePeer::from_ipv4(source);
        let row = self
            .bindings
            .established
            .iter()
            .find(|row| row.peer.same_identity(peer))
            .copied();
        let Some(row) = row else {
            let local = process_local_receive_tracked(
                ReceiveSelection::<()>::Missing,
                input,
                output,
                count,
                |_, _, _, _| Err(LocalReceiveError::TransformUnavailable),
                |tag, bytes, local, outer| local_receive_postprocess(tag, bytes, local, outer),
            )
            .map_err(OwnerReceiveError::Local)?;
            return Ok(OwnedReceiveOutcome {
                selected: None,
                local,
                transform_status: None,
            });
        };
        // Validate the registry identity as well as the independently owned
        // index and record metadata. An unavailable row is not an ordinary miss.
        if self.sessions.peer(row.id) != Some(SocketAddr::V4(source)) {
            return Err(OwnerReceiveError::BindingUnavailable);
        }
        let entry = self
            .sessions
            .get_mut(row.id)
            .ok_or(OwnerReceiveError::BindingUnavailable)?;
        if !entry.peer.same_identity(row.peer)
            || EstablishedAssociation(entry.record.metadata.association as u16) != row.selector
        {
            return Err(OwnerReceiveError::BindingUnavailable);
        }
        let key = entry
            .record
            .key
            .as_mut()
            .ok_or(OwnerReceiveError::MissingKey)?;
        let record = ReceiveRecord {
            state: entry.record.state,
            key: (),
        };
        let mut transform_error = None;
        let mut transform_status = None;
        let processed = process_local_receive_tracked(
            ReceiveSelection::Known(&record),
            input,
            output,
            count,
            |_, bytes, local, capacity| {
                let status = transform(key, bytes, local, capacity).map_err(|error| {
                    transform_error = Some(error);
                    LocalReceiveError::TransformUnavailable
                })?;
                transform_status = Some(status);
                Ok(status)
            },
            |tag, bytes, local, outer| local_receive_postprocess(tag, bytes, local, outer),
        );
        if let Some(error) = transform_error {
            return Err(OwnerReceiveError::Transform(error));
        }
        Ok(OwnedReceiveOutcome {
            selected: Some((row.selector, row.id)),
            local: processed.map_err(OwnerReceiveError::Local)?,
            transform_status,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dayz_transport::{handshake_record::RecordMetadata, local_receive::LocalReceivePath};

    fn source(port: u16) -> SocketAddrV4 {
        SocketAddrV4::new([127, 0, 0, 1].into(), port)
    }

    fn establish(owner: &mut HandshakeOwner<u32>, port: u16, state: u32) -> SessionId {
        let id = owner
            .admit(
                source(port),
                PendingSelector(port + 10),
                HandshakeRecord {
                    state,
                    key: Some(u32::from(port)),
                    metadata: RecordMetadata {
                        association: 0x10000 + u32::from(port + 100),
                        route: [7; 8],
                        auxiliary: [8; 8],
                    },
                    reset_words: [9, 10],
                },
            )
            .unwrap();
        let selection = Selection {
            id,
            peer: HandshakePeer::from_ipv4(source(port)),
            pending: PendingSelector(port + 10),
        };
        owner
            .bindings
            .associate(selection, EstablishedAssociation(port + 100))
            .unwrap();
        owner.bindings.remove_pending(selection).unwrap();
        id
    }

    fn unreachable_transform(
        _: &mut u32,
        _: &mut [u8],
        _: &mut u64,
        _: u64,
    ) -> Result<u32, &'static str> {
        panic!("must not select a key")
    }

    #[test]
    fn owned_source_selects_exact_key_and_state_without_map_growth() {
        let mut owner = HandshakeOwner::new(2, 2).unwrap();
        let first = establish(&mut owner, 1, 5);
        let second = establish(&mut owner, 2, 6);
        let capacities = (
            owner.bindings.pending.capacity(),
            owner.bindings.established.capacity(),
        );
        for _ in 0..100 {
            for (port, id, tag) in [(1, first, 0x50), (2, second, 0x40)] {
                let mut output = [0xee; 8];
                let mut count = 7;
                let result = owner
                    .receive_local_with(
                        source(port),
                        b"input",
                        &mut output,
                        &mut count,
                        |key, bytes, n, cap| {
                            assert_eq!(*key, u32::from(port));
                            assert_eq!(&bytes[..5], b"input");
                            assert_eq!(cap, 7);
                            assert_eq!(bytes.len(), 7);
                            bytes[..3].copy_from_slice(&[port as u8, tag, 1]);
                            *n = 3;
                            Ok::<_, ()>(0)
                        },
                    )
                    .unwrap();
                assert_eq!(
                    result.selected,
                    Some((EstablishedAssociation(port + 100), id))
                );
                assert_eq!(result.local.status, 0);
                assert_eq!(result.transform_status, Some(0));
                assert_eq!(result.local.path, LocalReceivePath::KnownTransformed);
                assert_eq!(count, 1);
                assert_eq!(output[0], port as u8);
                assert_eq!(output[7], 0xee);
                assert_eq!(owner.record(id).unwrap().reset_words, [9, 10]);
            }
        }
        assert_eq!(owner.len(), 2);
        assert_eq!(owner.pending_len(), 0);
        assert_eq!(owner.established_len(), 2);
        assert_eq!(
            capacities,
            (
                owner.bindings.pending.capacity(),
                owner.bindings.established.capacity()
            )
        );
    }

    #[test]
    fn genuine_miss_and_pending_only_keep_original_fallback_provenance() {
        let mut owner = HandshakeOwner::new(1, 1).unwrap();
        let id = establish(&mut owner, 1, 5);
        let row = owner.bindings.established.pop().unwrap();
        owner.bindings.pending.push(Binding {
            peer: row.peer,
            selector: PendingSelector(11),
            id,
        });
        for port in [1, 2] {
            let mut output = [0xee; 5];
            let mut count = 5;
            let outcome = owner
                .receive_local_with(
                    source(port),
                    b"bad",
                    &mut output,
                    &mut count,
                    unreachable_transform,
                )
                .unwrap();
            assert_eq!(outcome.selected, None);
            assert_eq!(outcome.transform_status, None);
            assert_eq!(outcome.local.path, LocalReceivePath::MissingUnmatched);
            assert_eq!(outcome.local.status, 1);
            assert_eq!(output, [0xee; 5]);
            count = 1; // Only the original payload must fit on a genuine miss.
            let outcome = owner
                .receive_local_with(
                    source(port),
                    &[b'x', 0x60, 1],
                    &mut output,
                    &mut count,
                    unreachable_transform,
                )
                .unwrap();
            assert_eq!(outcome.local.path, LocalReceivePath::MissingFallback);
            assert_eq!(outcome.local.status, 0);
            assert_eq!(count, 1);
            assert_eq!(output, [b'x', 0xee, 0xee, 0xee, 0xee]);
        }
        assert_eq!(owner.record(id).unwrap().key, Some(1));
        assert_eq!(owner.pending_len(), 1);
    }

    #[test]
    fn broken_bindings_never_become_plaintext_misses() {
        for corruption in 0..6 {
            let mut owner = HandshakeOwner::new(2, 2).unwrap();
            let id = establish(&mut owner, 1, 5);
            let second = establish(&mut owner, 2, 6);
            let mut foreign = HandshakeOwner::new(1, 1).unwrap();
            let foreign_id = establish(&mut foreign, 1, 5);
            match corruption {
                0 => {
                    owner.sessions.remove(id);
                }
                1 => owner.bindings.established[0].id = foreign_id,
                2 => owner.bindings.established[0].selector = EstablishedAssociation(999),
                3 => owner.sessions.get_mut(id).unwrap().peer = HandshakePeer::from_ipv4(source(9)),
                4 => owner.bindings.established[0].id = second,
                5 => owner.sessions.get_mut(id).unwrap().record.key = None,
                _ => unreachable!(),
            }
            let mut output = [0xee; 8];
            let mut count = 8;
            assert_eq!(
                owner.receive_local_with(
                    source(1),
                    &[b'x', 0x60, 1],
                    &mut output,
                    &mut count,
                    unreachable_transform
                ),
                Err(if corruption == 5 {
                    OwnerReceiveError::MissingKey
                } else {
                    OwnerReceiveError::BindingUnavailable
                })
            );
            assert_eq!(output, [0xee; 8]);
            assert_eq!(count, 8);
        }
    }

    #[test]
    fn transform_failures_keep_partial_effects_and_original_fallback_rules() {
        let mut owner = HandshakeOwner::new(1, 1).unwrap();
        let id = establish(&mut owner, 1, 5);
        let input = [b'x', 0x60, 1];
        let mut output = [0xee; 8];
        let mut count = 8;
        assert_eq!(
            owner.receive_local_with(
                source(1),
                &input,
                &mut output,
                &mut count,
                |key, bytes, n, _| {
                    *key = 44;
                    bytes[0] = b'z';
                    *n = 999;
                    Err("typed transform safety failure")
                }
            ),
            Err(OwnerReceiveError::Transform(
                "typed transform safety failure"
            ))
        );
        assert_eq!(output[0], b'z');
        assert_eq!(count, 8);
        assert_eq!(owner.record(id).unwrap().key, Some(44));
        let result = owner
            .receive_local_with(
                source(1),
                &input,
                &mut output,
                &mut count,
                |_, bytes, n, _| {
                    bytes[..3].fill(b'z');
                    *n = 999;
                    Ok::<_, ()>(4)
                },
            )
            .unwrap();
        assert_eq!(result.local.path, LocalReceivePath::KnownOriginalFallback);
        assert_eq!(result.local.status, 5);
        assert_eq!(result.transform_status, Some(4));
        assert_eq!(count, 1);
        assert_eq!(&output[..3], b"xzz");
        assert_eq!(owner.record(id).unwrap().state, 5);
        assert_eq!(owner.established_len(), 1);
    }

    #[test]
    fn capacity_and_provider_length_failures_do_not_bypass_owned_selection() {
        let mut owner = HandshakeOwner::new(1, 1).unwrap();
        let id = establish(&mut owner, 1, 5);
        let mut output = [0xee; 8];
        let mut count = 1;
        let result = owner
            .receive_local_with(
                source(1),
                &[b'x', 0x60, 1],
                &mut output,
                &mut count,
                unreachable_transform,
            )
            .unwrap();
        assert_eq!(result.selected, Some((EstablishedAssociation(101), id)));
        assert_eq!(result.local.status, 3);
        assert_eq!(result.transform_status, None);
        assert_eq!(result.local.path, LocalReceivePath::KnownCapacity);
        assert_eq!(count, 1);
        assert_eq!(output, [0xee; 8]);
        count = 9;
        assert_eq!(
            owner.receive_local_with(
                source(1),
                &[],
                &mut output,
                &mut count,
                unreachable_transform
            ),
            Err(OwnerReceiveError::Local(LocalReceiveError::InvalidCapacity))
        );
        assert_eq!(output, [0xee; 8]);
        count = 8;
        assert_eq!(
            owner.receive_local_with(
                source(1),
                b"x",
                &mut output,
                &mut count,
                |_, bytes, local, _| {
                    bytes[0] = b'z';
                    *local = 999;
                    Ok::<_, ()>(0)
                }
            ),
            Err(OwnerReceiveError::Local(
                LocalReceiveError::InvalidTransformedLength
            ))
        );
        assert_eq!(count, 8);
        assert_eq!(output[0], b'z');
        assert_eq!(owner.record(id).unwrap().state, 5);
    }

    #[test]
    fn remove_and_reuse_cannot_select_a_previous_key() {
        let mut owner = HandshakeOwner::new(1, 1).unwrap();
        let old = establish(&mut owner, 1, 5);
        assert!(owner.remove(old).is_some());
        let new = establish(&mut owner, 2, 6);
        assert_ne!(old, new);
        let mut output = [0xee; 8];
        let mut count = 8;
        let result = owner
            .receive_local_with(
                source(1),
                &[b'x', 0x60, 1],
                &mut output,
                &mut count,
                unreachable_transform,
            )
            .unwrap();
        assert_eq!(result.selected, None);
        assert_eq!(result.local.path, LocalReceivePath::MissingFallback);
        // Simulate a retained stale binding to the reused slot: fail closed.
        owner.bindings.established[0] = Binding {
            id: old,
            peer: HandshakePeer::from_ipv4(source(1)),
            selector: EstablishedAssociation(101),
        };
        count = 8;
        assert_eq!(
            owner.receive_local_with(
                source(1),
                &[b'x', 0x60, 1],
                &mut output,
                &mut count,
                unreachable_transform
            ),
            Err(OwnerReceiveError::BindingUnavailable)
        );
        assert_eq!(owner.record(new).unwrap().key, Some(2));
    }
}
