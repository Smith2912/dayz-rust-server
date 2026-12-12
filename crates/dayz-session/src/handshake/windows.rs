//! Concrete crypto and map mutations under one validated owned record borrow.
use super::*;
use dayz_transport::{
    peer_keys_windows::OwnedPeerKey,
    receive_transform::ReceiveTransformError,
    rsa_public_windows::{OwnedRsaKeyPair, RsaDecodeSafetyError},
    send_transform::SendTransformError,
    state_session::{
        StateSessionBackend, StateSessionError, process_state_four, process_state_three,
    },
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MigrationCryptoError {
    Transform(ReceiveTransformError),
    Decode(RsaDecodeSafetyError),
    Reply(SendTransformError),
    Binding(BindingError),
    MissingRsa,
}

struct Backend<'a> {
    rsa: Option<&'a OwnedRsaKeyPair>,
    bindings: &'a mut Bindings,
    selection: Selection,
}

impl StateSessionBackend for Backend<'_> {
    type Key = OwnedPeerKey;
    type Error = MigrationCryptoError;

    fn transform(
        &mut self,
        key: &mut Self::Key,
        output: &mut [u8],
        count: &mut u64,
        _capacity: u64,
    ) -> Result<u64, Self::Error> {
        // The core supplies exactly the admitted logical slice; the recovered
        // transform takes count/physical storage, with no separate capacity use.
        key.transform(output, count)
            .map(u64::from)
            .map_err(MigrationCryptoError::Transform)
    }
    fn decode(
        &mut self,
        output: &mut [u8],
        count: &mut u64,
        capacity: u64,
    ) -> Result<u64, Self::Error> {
        self.rsa
            .ok_or(MigrationCryptoError::MissingRsa)?
            .decode_local(output, count, capacity)
            .map(u64::from)
            .map_err(MigrationCryptoError::Decode)
    }
    fn reply(
        &mut self,
        key: &mut Self::Key,
        output: &mut [u8],
        count: &mut u64,
    ) -> Result<u64, Self::Error> {
        key.write_handshake_reply(output, count)
            .map_err(MigrationCryptoError::Reply)
    }
    fn associate_established(
        &mut self,
        association: EstablishedAssociation,
    ) -> Result<(), Self::Error> {
        self.bindings
            .associate(self.selection, association)
            .map_err(MigrationCryptoError::Binding)
    }
    fn remove_pending(&mut self) -> Result<bool, Self::Error> {
        self.bindings
            .remove_pending(self.selection)
            .map_err(MigrationCryptoError::Binding)
    }
}

type MigrationResult = Result<u64, OwnerStateError<StateSessionError<MigrationCryptoError>>>;

impl HandshakeOwner<OwnedPeerKey> {
    /// Receive using the actual established record's owned CNG key and state.
    /// The supplied bytes/source must come from one fresh positive IPv4 read.
    pub fn receive_local(
        &mut self,
        source: SocketAddrV4,
        input: &[u8],
        output: &mut [u8],
        count: &mut u64,
    ) -> Result<OwnedReceiveOutcome, OwnerReceiveError<ReceiveTransformError>> {
        self.receive_local_with(source, input, output, count, |key, bytes, local, _| {
            key.transform(bytes, local)
        })
    }

    pub fn process_state_three(
        &mut self,
        id: SessionId,
        input: &[u8],
        output: &mut [u8],
        count: &mut u64,
        result: &mut Option<HandlerOutput>,
    ) -> MigrationResult {
        let entry = self
            .sessions
            .get_mut(id)
            .ok_or(OwnerStateError::UnknownSession)?;
        let selection = Selection {
            peer: entry.peer,
            pending: entry.pending,
            id,
        };
        let mut backend = Backend {
            rsa: None,
            bindings: &mut self.bindings,
            selection,
        };
        process_state_three(
            &mut backend,
            &mut entry.record,
            input,
            output,
            count,
            result,
        )
        .map_err(OwnerStateError::Processing)
    }

    pub fn process_state_four(
        &mut self,
        id: SessionId,
        rsa: &OwnedRsaKeyPair,
        input: &[u8],
        output: &mut [u8],
        count: &mut u64,
        result: &mut Option<HandlerOutput>,
    ) -> MigrationResult {
        let entry = self
            .sessions
            .get_mut(id)
            .ok_or(OwnerStateError::UnknownSession)?;
        let selection = Selection {
            peer: entry.peer,
            pending: entry.pending,
            id,
        };
        let mut backend = Backend {
            rsa: Some(rsa),
            bindings: &mut self.bindings,
            selection,
        };
        process_state_four(
            &mut backend,
            &mut entry.record,
            input,
            output,
            count,
            result,
        )
        .map_err(OwnerStateError::Processing)
    }

    /// Transform explicitly supplied local bytes using the held key. This does
    /// not select a packet format, authorize a state, submit output or send it.
    pub fn transform_local_output(
        &mut self,
        id: SessionId,
        output: &mut [u8],
        count: &mut u64,
        capacity: u64,
    ) -> Result<u32, OwnerStateError<SendTransformError>> {
        let entry = self
            .sessions
            .get_mut(id)
            .ok_or(OwnerStateError::UnknownSession)?;
        let key = entry
            .record
            .key
            .as_mut()
            .ok_or(OwnerStateError::MissingKey)?;
        key.transform_send(output, count, capacity)
            .map_err(OwnerStateError::Processing)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dayz_transport::{
        handshake_record::RecordMetadata,
        peer_keys_windows::PeerKeyProvider,
        receive_crypto_windows::HashMode,
        rsa_public_windows::{RsaBindingContext, RsaBindingProvider},
        state_one_windows::WindowsStateOneBackend,
        state_session::MigrationPhase,
        state_two_windows::WindowsStateTwoBackend,
    };
    use std::rc::Rc;

    fn source(port: u16) -> SocketAddrV4 {
        SocketAddrV4::new([127, 0, 0, 1].into(), port)
    }
    fn record(
        state: u32,
        association: u32,
        key: Option<OwnedPeerKey>,
    ) -> HandshakeRecord<OwnedPeerKey> {
        HandshakeRecord {
            state,
            key,
            metadata: RecordMetadata {
                association,
                route: [0x34; 8],
                auxiliary: [0x56; 8],
            },
            reset_words: [17, 23],
        }
    }
    fn rsa() -> Rc<OwnedRsaKeyPair> {
        let provider = RsaBindingProvider::new(1).unwrap();
        let mut binding = RsaBindingContext::from_parts(0, None, None, None);
        assert_eq!(provider.bind(&mut binding, 1_u32), 0);
        binding.right().unwrap().clone()
    }
    fn admit(
        owner: &mut HandshakeOwner<OwnedPeerKey>,
        port: u16,
        pending: u16,
        value: HandshakeRecord<OwnedPeerKey>,
    ) -> SessionId {
        owner
            .admit(source(port), PendingSelector(pending), value)
            .unwrap_or_else(|_| panic!("disposable admission"))
    }
    fn material() -> [u8; 72] {
        let mut value = [0; 72];
        // Published NIST AES256 and RFC4231 material, not production keys.
        let hex = b"603deb1015ca71be2b73aef0857d77811f352c073b6108d72d9810a30914dff4";
        for (out, pair) in value[..32].iter_mut().zip(hex.chunks_exact(2)) {
            *out = u8::from_str_radix(std::str::from_utf8(pair).unwrap(), 16).unwrap();
        }
        value[32..52].fill(0x0b);
        value[64..68].copy_from_slice(&[0xf0, 0xf1, 0xf2, 0xf3]);
        value[68..].copy_from_slice(&[0xfc, 0xfd, 0xfe, 0xff]);
        value
    }
    fn keys(mode: HashMode) -> (OwnedPeerKey, OwnedPeerKey) {
        let mut provider = PeerKeyProvider::new(2, mode).unwrap();
        let mut a = None;
        let mut b = None;
        assert_eq!(provider.import(&material(), &mut a), 0);
        assert_eq!(provider.import(&material(), &mut b), 0);
        (a.unwrap(), b.unwrap())
    }
    fn encrypt(key: &mut OwnedPeerKey, payload: &[u8]) -> Vec<u8> {
        let mut bytes = vec![0; payload.len() + 40];
        bytes[..payload.len()].copy_from_slice(payload);
        let mut count = payload.len() as u64;
        let capacity = bytes.len() as u64;
        assert_eq!(key.transform_send(&mut bytes, &mut count, capacity), Ok(0));
        assert_eq!(count, capacity);
        bytes
    }
    fn rsa_input(rsa: &OwnedRsaKeyPair, plain: &[u8]) -> Vec<u8> {
        let mut components = [0; 1024];
        let mut count = 1024;
        assert_eq!(rsa.write_components(&mut components, &mut count), Ok(0));
        let provider = RsaBindingProvider::new(1).unwrap();
        let mut public = None;
        assert_eq!(
            provider.import_components(&components[..count as usize], &mut public),
            Ok(0)
        );
        let mut bytes = vec![0; 512];
        bytes[..plain.len()].copy_from_slice(plain);
        count = plain.len() as u64;
        assert_eq!(
            public
                .as_ref()
                .unwrap()
                .encrypt_local(&mut bytes, &mut count, 512),
            Ok(0)
        );
        bytes.truncate(count as usize);
        bytes
    }

    #[test]
    fn actual_exchange_executes_both_migrations_with_distinct_selectors_and_owned_ids() {
        let rsa = rsa();
        for mode in [HashMode::Ephemeral, HashMode::Reusable] {
            let mut left = HandshakeOwner::new(1, 1).unwrap();
            let mut right = HandshakeOwner::new(1, 1).unwrap();
            let a = admit(&mut left, 30002, 7, record(1, 101, None));
            let b = admit(&mut right, 30001, 9, record(2, 202, None));
            let public = RsaBindingProvider::new(1).unwrap();
            let mut lf = PeerKeyProvider::new(1, mode).unwrap();
            let mut rf = PeerKeyProvider::new(1, mode).unwrap();
            let mut lb = WindowsStateOneBackend::new(&public, &mut lf);
            let mut rb = WindowsStateTwoBackend::new(&rsa, &mut rf);
            let mut output = [0xaa; 512];
            let mut count = 512;
            let mut result = None;
            assert_eq!(
                left.process_state_one(a, &mut lb, &[], &mut output, &mut count, &mut result),
                Ok(0)
            );
            let input = output[..count as usize].to_vec();
            count = 512;
            assert_eq!(
                right.process_state_two(b, &mut rb, &input, &mut output, &mut count, &mut result),
                Ok(0)
            );
            let input = output[..count as usize].to_vec();
            count = 512;
            assert_eq!(
                left.process_state_one(a, &mut lb, &input, &mut output, &mut count, &mut result),
                Ok(0)
            );
            let input = output[..count as usize].to_vec();
            count = 512;
            assert_eq!(
                right.process_state_two(b, &mut rb, &input, &mut output, &mut count, &mut result),
                Ok(0)
            );
            let input = output[..count as usize].to_vec();
            let mut untouched = [0xee; 3];
            count = u64::MAX;
            result = None;
            assert_eq!(
                left.process_state_three(a, &input, &mut untouched, &mut count, &mut result),
                Ok(0)
            );
            assert_eq!(count, u64::MAX);
            assert_eq!(untouched, [0xee; 3]);
            assert_eq!(left.record(a).unwrap().state, 5);
            assert_eq!(left.record(a).unwrap().reset_words, [0, 0]);
            assert_eq!(result.unwrap().kind, 0);
            assert_eq!(left.pending_len(), 0);
            assert_eq!(
                left.established_for_source(source(30002)),
                Some((EstablishedAssociation(101), a))
            );
            output[..5].copy_from_slice(&[b'a', b'b', b'c', 0x40, 3]);
            count = 5;
            assert_eq!(
                left.transform_local_output(a, &mut output, &mut count, 512),
                Ok(0)
            );
            let input = output[..count as usize].to_vec();
            count = 512;
            result = None;
            assert_eq!(
                right.process_state_four(b, &rsa, &input, &mut output, &mut count, &mut result),
                Ok(0)
            );
            assert_eq!(count, 3);
            assert_eq!(&output[..3], b"abc");
            assert_eq!(result.unwrap().kind, 2);
            assert_eq!(right.record(b).unwrap().state, 6);
            assert_eq!(right.record(b).unwrap().reset_words, [0, 0]);
            assert_eq!(right.pending_len(), 0);
            assert_eq!(
                right.established_for_source(source(30001)),
                Some((EstablishedAssociation(202), b))
            );
            assert_eq!(lf.live_records(), 1);
            assert_eq!(rf.live_records(), 1);
            // The migrated table selects the actual peer key: no caller-supplied
            // state/key pair, selector/SessionId cast or detached receive model.
            for to_right in [true, false] {
                let (sender, receiver, peer, id, association, tag) = if to_right {
                    (&mut left, &mut right, source(30001), b, 202, 0x40)
                } else {
                    (&mut right, &mut left, source(30002), a, 101, 0x50)
                };
                let sender_id = if to_right { a } else { b };
                output[..4].copy_from_slice(&[b'o', b'k', tag, 2]);
                count = 4;
                assert_eq!(
                    sender.transform_local_output(sender_id, &mut output, &mut count, 512),
                    Ok(0)
                );
                let ciphertext = output[..count as usize].to_vec();
                count = 512;
                let received = receiver
                    .receive_local(peer, &ciphertext, &mut output, &mut count)
                    .unwrap();
                assert_eq!(
                    received.selected,
                    Some((EstablishedAssociation(association), id))
                );
                assert_eq!(received.local.status, 0);
                assert_eq!(received.transform_status, Some(0));
                assert_eq!(
                    received.local.path,
                    dayz_transport::local_receive::LocalReceivePath::KnownTransformed
                );
                assert_eq!(count, 2);
                assert_eq!(&output[..2], b"ok");
            }
            let returned = left.remove(a).unwrap();
            assert_eq!(lf.live_records(), 1);
            drop(returned);
            assert_eq!(lf.live_records(), 0);
            drop(right.remove(b));
            assert_eq!(rf.live_records(), 0);
            assert!(left.record(a).is_none());
            assert_eq!(left.established_len(), 0);
            let mut count = 0;
            let mut result = None;
            assert_eq!(
                right.process_state_three(a, &[], &mut [], &mut count, &mut result),
                Err(OwnerStateError::UnknownSession)
            );
        }
    }

    #[test]
    fn actual_receive_binds_each_source_to_its_own_cng_key() {
        use dayz_transport::local_receive::LocalReceivePath;
        for mode in [HashMode::Ephemeral, HashMode::Reusable] {
            let mut provider = PeerKeyProvider::new(4, mode).unwrap();
            let mut owner = HandshakeOwner::new(2, 2).unwrap();
            let mut senders = Vec::new();
            let mut ids = Vec::new();
            for port in [1, 2] {
                let mut value = material();
                value[32] ^= port as u8; // distinct actual HMAC keys
                let mut sender = None;
                let mut receiver = None;
                assert_eq!(provider.import(&value, &mut sender), 0);
                assert_eq!(provider.import(&value, &mut receiver), 0);
                let id = admit(
                    &mut owner,
                    port,
                    port + 7,
                    record(5, u32::from(port + 100), receiver),
                );
                let selection = Selection {
                    id,
                    peer: HandshakePeer::from_ipv4(source(port)),
                    pending: PendingSelector(port + 7),
                };
                owner
                    .bindings
                    .associate(selection, EstablishedAssociation(port + 100))
                    .unwrap();
                owner.bindings.remove_pending(selection).unwrap();
                senders.push(sender.unwrap());
                ids.push(id);
            }
            let mut output = [0xee; 128];
            for port in [1, 2] {
                let ciphertext = encrypt(&mut senders[usize::from(port - 1)], &[b'x', 0x50, 1]);
                let mut count = 128;
                let good = owner
                    .receive_local(source(port), &ciphertext, &mut output, &mut count)
                    .unwrap();
                assert_eq!(
                    good.selected,
                    Some((
                        EstablishedAssociation(port + 100),
                        ids[usize::from(port - 1)]
                    ))
                );
                assert_eq!(good.local.path, LocalReceivePath::KnownTransformed);
                assert_eq!(good.local.status, 0);
                assert_eq!(good.transform_status, Some(0));
                assert_eq!(count, 1);
                let mut bad = ciphertext;
                // Keep the MAC intact but change its covered trailer, and keep
                // the original suffix ineligible for type6 fallback.
                let end = bad.len();
                bad[end - 33] ^= 1;
                if bad[end - 2] & 0xf0 == 0x60 {
                    bad[end - 2] = 0;
                }
                count = 128;
                let rejected = owner
                    .receive_local(source(port), &bad, &mut output, &mut count)
                    .unwrap();
                assert_eq!(
                    rejected.local.path,
                    LocalReceivePath::KnownTransformRejected
                );
                assert_eq!(rejected.local.status, 4);
                assert_eq!(count, 128);
                // An intact packet cannot pass the other source's key. An
                // incidental original type6 suffix stays a plaintext branch.
                let other_port = 3 - port;
                let foreign = encrypt(&mut senders[usize::from(port - 1)], &[b'y', 0x50, 1]);
                let fallback = dayz_transport::local_receive::local_fallback_payload(&foreign);
                count = 128;
                let rejected = owner
                    .receive_local(source(other_port), &foreign, &mut output, &mut count)
                    .unwrap();
                assert_eq!(rejected.transform_status, Some(4));
                assert_eq!(
                    rejected.selected,
                    Some((
                        EstablishedAssociation(other_port + 100),
                        ids[usize::from(other_port - 1)]
                    ))
                );
                if let Some(original) = fallback {
                    assert_eq!(rejected.local.path, LocalReceivePath::KnownOriginalFallback);
                    assert_eq!(rejected.local.status, 5);
                    assert_eq!(count, original.len() as u64);
                    assert_eq!(&output[..original.len()], original);
                } else {
                    assert_eq!(
                        rejected.local.path,
                        LocalReceivePath::KnownTransformRejected
                    );
                    assert_eq!(rejected.local.status, 4);
                    assert_eq!(count, 128);
                }
            }
            assert_eq!(provider.live_records(), 4);
            drop(owner);
            assert_eq!(provider.live_records(), 2);
            drop(senders);
            assert_eq!(provider.live_records(), 0);
        }
    }

    #[test]
    fn actual_receive_gates_suffix_after_crypto_and_preserves_plaintext_origin() {
        use dayz_transport::local_receive::LocalReceivePath;
        for mode in [HashMode::Ephemeral, HashMode::Reusable] {
            let (mut sender, receiver) = keys(mode);
            let mut owner = HandshakeOwner::new(1, 1).unwrap();
            let id = admit(&mut owner, 1, 7, record(5, 0x10065, Some(receiver)));
            let selection = Selection {
                id,
                peer: HandshakePeer::from_ipv4(source(1)),
                pending: PendingSelector(7),
            };
            owner
                .bindings
                .associate(selection, EstablishedAssociation(101))
                .unwrap();
            owner.bindings.remove_pending(selection).unwrap();
            let mut output = [0xee; 128];
            for (state, tag, status, path) in [
                (5, 0x50, 0, LocalReceivePath::KnownTransformed),
                (5, 0x40, 4, LocalReceivePath::KnownSuffixRejected),
                (6, 0x40, 0, LocalReceivePath::KnownTransformed),
                (6, 0x50, 4, LocalReceivePath::KnownSuffixRejected),
                (2, 0x50, 4, LocalReceivePath::KnownStateRejected),
            ] {
                owner.sessions.get_mut(id).unwrap().record.state = state;
                let encrypted = encrypt(&mut sender, &[b'x', tag, 1]);
                let mut count = 128;
                let received = owner
                    .receive_local(source(1), &encrypted, &mut output, &mut count)
                    .unwrap();
                assert_eq!(received.selected, Some((EstablishedAssociation(101), id)));
                assert_eq!(received.local.status, status);
                assert_eq!(received.transform_status, Some(0));
                assert_eq!(received.local.path, path);
                assert_eq!(count, if status == 0 { 1 } else { 128 });
                assert_eq!(output[0], b'x'); // transform precedes state/suffix gates
                assert_eq!(owner.record(id).unwrap().state, state);
            }
            owner.sessions.get_mut(id).unwrap().record.state = 5;
            let mut corrupted = encrypt(&mut sender, &[b'x', 0x50, 1]);
            // Shorten below the 41-byte crypto minimum and remove any type6
            // original suffix, so this cannot become plaintext fallback.
            corrupted.truncate(40);
            corrupted[38..].fill(0);
            let mut count = 128;
            let rejected = owner
                .receive_local(source(1), &corrupted, &mut output, &mut count)
                .unwrap();
            assert_eq!(rejected.local.status, 4);
            assert_eq!(
                rejected.local.path,
                LocalReceivePath::KnownTransformRejected
            );
            assert_eq!(count, 128);
            assert_eq!(&output[..40], corrupted);
            let original = [b'p', 0x60, 1];
            let received = owner
                .receive_local(source(1), &original, &mut output, &mut count)
                .unwrap();
            assert_eq!(received.local.status, 5);
            assert_eq!(received.transform_status, Some(4));
            assert_eq!(received.local.path, LocalReceivePath::KnownOriginalFallback);
            assert_eq!(received.selected, Some((EstablishedAssociation(101), id)));
            assert_eq!(count, 1);
            assert_eq!(output[0], b'p');
            count = 128;
            let missing = owner
                .receive_local(source(2), &original, &mut output, &mut count)
                .unwrap();
            assert_eq!(missing.selected, None);
            assert_eq!(missing.transform_status, None);
            assert_eq!(missing.local.path, LocalReceivePath::MissingFallback);
            assert_eq!(missing.local.status, 0);
            assert_eq!(
                owner.record(id).unwrap().key.as_ref().unwrap().parameters(),
                sender.parameters()
            );
        }
    }

    #[test]
    fn real_map_failures_preserve_each_completed_migration_phase() {
        let rsa = rsa();
        for state in [3, 4] {
            for removal_conflict in [false, true] {
                let (mut sender, receiver) = keys(HashMode::Reusable);
                let mut owner = HandshakeOwner::new(1, usize::from(removal_conflict)).unwrap();
                let id = admit(&mut owner, 1, 7, record(state, 91, Some(receiver)));
                if removal_conflict {
                    owner.bindings.pending[0].selector = PendingSelector(999);
                }
                let input = encrypt(
                    &mut sender,
                    if state == 3 {
                        &[0x30, 0]
                    } else {
                        &[b'a', b'b', b'c', 0x40, 3]
                    },
                );
                let mut output = [0xaa; 128];
                let mut count = 128;
                let old = Some(HandlerOutput {
                    kind: 99,
                    metadata: owner.record(id).unwrap().metadata,
                });
                let mut result = old;
                let actual = if state == 3 {
                    owner.process_state_three(id, &input, &mut output, &mut count, &mut result)
                } else {
                    owner.process_state_four(id, &rsa, &input, &mut output, &mut count, &mut result)
                };
                let phase = match (state, removal_conflict) {
                    (3, false) => MigrationPhase::StateThreeValidated,
                    (3, true) => MigrationPhase::StateFivePublished,
                    (4, false) => MigrationPhase::StateSixPublished,
                    _ => MigrationPhase::StateSixAssociated,
                };
                let error = if removal_conflict {
                    BindingError::CustodyConflict
                } else {
                    BindingError::Full
                };
                assert_eq!(
                    actual,
                    Err(OwnerStateError::Processing(StateSessionError::Migration {
                        phase,
                        error: MigrationCryptoError::Binding(error)
                    }))
                );
                let value = owner.record(id).unwrap();
                assert!(value.key.is_some());
                assert_eq!(result, old);
                assert_eq!(owner.pending_len(), 1);
                assert_eq!(owner.established_len(), usize::from(removal_conflict));
                if state == 3 {
                    assert_eq!(output, [0xaa; 128]);
                    assert_eq!(count, 128);
                    assert_eq!(value.state, if removal_conflict { 5 } else { 3 });
                    assert_eq!(
                        value.reset_words,
                        if removal_conflict { [0, 0] } else { [17, 23] }
                    );
                } else {
                    assert_eq!(count, 3);
                    assert_eq!(&output[..3], b"abc");
                    assert_eq!(value.state, 6);
                    assert_eq!(value.reset_words, [0, 0]);
                }
            }
        }
    }

    #[test]
    fn actual_state_four_fallback_keeps_the_existing_key_and_does_not_reimport_payload() {
        let rsa = rsa();
        for mode in [HashMode::Ephemeral, HashMode::Reusable] {
            let (mut counterpart, receiver) = keys(mode);
            let mut owner = HandshakeOwner::new(1, 1).unwrap();
            let id = admit(&mut owner, 1, 7, record(4, 91, Some(receiver)));
            // Valid type2 with ZERO payload: fallback validates structure only.
            let input = rsa_input(&rsa, &[0x20, 0]);
            let mut output = [0xaa; 512];
            let mut count = 512;
            let mut result = None;
            assert_eq!(
                owner.process_state_four(id, &rsa, &input, &mut output, &mut count, &mut result),
                Ok(0)
            );
            assert_eq!(count, 42);
            assert_eq!(result.unwrap().kind, 3);
            assert_eq!(owner.record(id).unwrap().state, 4);
            assert_eq!(owner.record(id).unwrap().reset_words, [17, 23]);
            assert_eq!((owner.pending_len(), owner.established_len()), (1, 0));
            assert_eq!(counterpart.transform(&mut output, &mut count), Ok(0));
            assert_eq!(count, 2);
            assert_eq!(output[..2], [0x30, 0]);
            let mut serialized = [0; 72];
            let mut size = 72;
            assert_eq!(
                owner
                    .record(id)
                    .unwrap()
                    .key
                    .as_ref()
                    .unwrap()
                    .write_material(&mut serialized, &mut size),
                Ok(0)
            );
            assert!(serialized == material());
            // A successful symmetric transform with the wrong suffix falls back
            // to RSA; its earlier plaintext bytes remain after RSA rejection.
            let input = encrypt(&mut counterpart, &[0x50, 0]);
            count = 512;
            let old = result;
            assert_eq!(
                owner.process_state_four(id, &rsa, &input, &mut output, &mut count, &mut result),
                Ok(6)
            );
            assert_eq!(output[..2], [0x50, 0]);
            assert_eq!(count, 512);
            assert_eq!(result, old);
            assert_eq!(owner.record(id).unwrap().state, 4);
            assert_eq!((owner.pending_len(), owner.established_len()), (1, 0));
        }
    }

    #[test]
    fn actual_new_entry_cleanup_differs_from_existing_entry_failure() {
        let rsa = rsa();
        let mut public_reply = [0; 512];
        let mut public_count = 512;
        assert_eq!(
            rsa.write_local_reply(&mut public_reply, &mut public_count),
            Ok(0)
        );
        let input = &public_reply[..public_count as usize];
        for mode in [HashMode::Ephemeral, HashMode::Reusable] {
            let public = RsaBindingProvider::new(1).unwrap();
            let mut peers = PeerKeyProvider::new(1, mode).unwrap();
            let mut backend = WindowsStateOneBackend::new(&public, &mut peers);
            let mut owner = HandshakeOwner::new(1, 1).unwrap();
            let request = NewStateOne {
                source: source(12001),
                pending: PendingSelector(7),
                metadata: record(1, 0x1234_5678, None).metadata,
            };
            let mut output = [0xaa; 512];
            let mut count = 74;
            let mut result = None;
            assert_eq!(
                owner.start_state_one(
                    request,
                    &mut backend,
                    input,
                    &mut output,
                    &mut count,
                    &mut result
                ),
                Ok(StartedStateOne {
                    status: 3,
                    session: None
                })
            );
            assert_eq!(
                (owner.len(), owner.pending_len(), owner.established_len()),
                (0, 0, 0)
            );
            assert_eq!(public.live_records(), 0);
            // Native CNG output-shortage byte effects remain unasserted.
            assert_eq!(count, 74);
            assert_eq!(result, None);
            count = 512;
            let started = owner
                .start_state_one(
                    request,
                    &mut backend,
                    &[],
                    &mut output,
                    &mut count,
                    &mut result,
                )
                .unwrap();
            let id = started.session.unwrap();
            assert_eq!(started.status, 0);
            assert_eq!(count, 2);
            assert_eq!(owner.record(id).unwrap().state, 1);
            assert_eq!(owner.record(id).unwrap().reset_words, [0, 0]);
            assert_eq!(
                owner.record(id).unwrap().metadata.auxiliary,
                HandshakePeer::from_ipv4(request.source).0
            );
            output.fill(0xaa);
            count = 512;
            let saved = result;
            assert_eq!(
                owner.start_state_one(
                    request,
                    &mut backend,
                    input,
                    &mut output,
                    &mut count,
                    &mut result
                ),
                Ok(StartedStateOne {
                    status: 6,
                    session: None
                })
            );
            assert_eq!(output, [0xaa; 512]);
            assert_eq!(count, 512);
            assert_eq!(result, saved);
            count = 74;
            assert_eq!(
                owner.process_state_one(
                    id,
                    &mut backend,
                    input,
                    &mut output,
                    &mut count,
                    &mut result
                ),
                Ok(3)
            );
            assert_eq!((owner.len(), owner.pending_len()), (1, 1));
            assert_eq!(owner.record(id).unwrap().state, 1);
            assert!(owner.record(id).unwrap().key.is_none());
            drop(owner.remove(id));
            count = 512;
            let next = owner
                .start_state_one(
                    request,
                    &mut backend,
                    input,
                    &mut output,
                    &mut count,
                    &mut result,
                )
                .unwrap();
            let next_id = next.session.unwrap();
            assert_ne!(id, next_id);
            assert_eq!(next.status, 0);
            assert_eq!(count, 256);
            assert_eq!(owner.record(next_id).unwrap().state, 3);
            assert_eq!(peers.live_records(), 1);
            let returned = owner.remove(next_id).unwrap();
            assert_eq!(peers.live_records(), 1);
            drop(returned);
            assert_eq!(peers.live_records(), 0);
        }
    }

    #[test]
    fn actual_new_entry_typed_and_generation_errors_leave_no_pending_record() {
        let rsa = rsa();
        let public = RsaBindingProvider::new(1).unwrap();
        let mut peers = PeerKeyProvider::new(0, HashMode::Ephemeral).unwrap();
        let mut backend = WindowsStateOneBackend::new(&public, &mut peers);
        let mut owner = HandshakeOwner::new(1, 1).unwrap();
        let request = NewStateOne {
            source: source(12001),
            pending: PendingSelector(7),
            metadata: record(1, 91, None).metadata,
        };
        let mut short = [0xaa; 1];
        let mut count = 2;
        let mut result = None;
        assert_eq!(
            owner.start_state_one(
                request,
                &mut backend,
                &[],
                &mut short,
                &mut count,
                &mut result
            ),
            Err(StartStateOneError::Handler(
                dayz_transport::state_one::StateOneError::InvalidCapacity
            ))
        );
        assert_eq!((owner.len(), owner.pending_len()), (0, 0));
        assert_eq!(short, [0xaa]);
        assert_eq!(count, 2);
        let mut input = [0; 512];
        let mut input_count = 512;
        assert_eq!(rsa.write_local_reply(&mut input, &mut input_count), Ok(0));
        let mut output = [0xaa; 512];
        count = 512;
        assert_eq!(
            owner.start_state_one(
                request,
                &mut backend,
                &input[..input_count as usize],
                &mut output,
                &mut count,
                &mut result
            ),
            Ok(StartedStateOne {
                status: 2,
                session: None
            })
        );
        assert_eq!((owner.len(), owner.pending_len()), (0, 0));
        assert_eq!(public.live_records(), 0);
        assert_eq!(output, [0xaa; 512]);
        assert_eq!(count, 512);
        assert_eq!(result, None);
    }
}
