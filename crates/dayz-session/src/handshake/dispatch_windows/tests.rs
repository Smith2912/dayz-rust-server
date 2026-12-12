use super::*;
use dayz_transport::{
    handshake_record::RecordMetadata,
    local_receive::{LocalReceivePath, local_fallback_payload},
    receive_crypto_windows::HashMode,
    rsa_public_windows::RsaBindingContext,
};
use std::rc::Rc;

const OLD: HandlerOutput = HandlerOutput {
    kind: 99,
    metadata: RecordMetadata {
        association: 99,
        route: [99; 8],
        auxiliary: [99; 8],
    },
};

pub(in crate::handshake) fn source(port: u16) -> SocketAddr {
    SocketAddr::new([127, 0, 0, 1].into(), port)
}
pub(in crate::handshake) fn metadata(association: u32) -> RecordMetadata {
    RecordMetadata {
        association,
        route: [7; 8],
        auxiliary: [8; 8],
    }
}
pub(in crate::handshake) fn request(port: u16, enabled: bool) -> HandshakeInputRequest {
    HandshakeInputRequest {
        source: source(port),
        admission: if enabled {
            PendingAdmission::Enabled {
                pending: PendingSelector(port + 10),
                metadata: metadata(u32::from(port + 100)),
            }
        } else {
            PendingAdmission::Disabled
        },
    }
}
pub(in crate::handshake) fn rsa() -> Rc<OwnedRsaKeyPair> {
    let provider = RsaBindingProvider::new(1).unwrap();
    let mut binding = RsaBindingContext::from_parts(0, None, None, None);
    assert_eq!(provider.bind(&mut binding, 1_u32), 0);
    binding.right().unwrap().clone()
}
fn admit(owner: &mut HandshakeOwner<OwnedPeerKey>, port: u16, state: u32) -> SessionId {
    owner
        .admit(
            source(port),
            PendingSelector(port + 10),
            HandshakeRecord {
                state,
                key: None,
                metadata: metadata(u32::from(port + 100)),
                reset_words: [9, 10],
            },
        )
        .unwrap_or_else(|_| panic!("owned fixture admission"))
}

struct Step {
    outcome: InputOutcome,
    output: [u8; 512],
    count: u64,
    handler: Option<HandlerOutput>,
}
fn step(
    owner: &mut HandshakeOwner<OwnedPeerKey>,
    crypto: &mut WindowsHandshakeCrypto<'_>,
    request: HandshakeInputRequest,
    input: &[u8],
) -> Step {
    let mut output = [0xee; 512];
    let mut count = 512;
    let mut handler = Some(OLD);
    let outcome = owner
        .process_input(
            request,
            crypto,
            input,
            &mut output,
            &mut count,
            &mut handler,
        )
        .unwrap();
    Step {
        outcome,
        output,
        count,
        handler,
    }
}
fn pending(step: &Step, status: u64, created: bool) -> Option<SessionId> {
    let InputContinuation::Pending(outcome) = step.outcome.continuation else {
        panic!("expected pending operation: {:?}", step.outcome)
    };
    assert_eq!(outcome.status, status);
    assert_eq!(outcome.created, created);
    outcome.session
}
fn packet(step: &Step) -> &[u8] {
    &step.output[..usize::try_from(step.count).unwrap()]
}

// This is a local SDK/branch fixture, not a client protocol. Before a record
// is established, native receive may classify arbitrary ciphertext ending in
// a valid type6 suffix as original plaintext. Select noncolliding fixture bytes
// by bounding whole disposable exchanges to8 attempts; never alter a ciphertext
// or suppress the production classifier. Full wire framing remains unproved.
fn exchange(mode: HashMode, ip: std::net::IpAddr) -> bool {
    let source = |port| SocketAddr::new(ip, port);
    let request = |port, enabled| HandshakeInputRequest {
        source: source(port),
        ..request(port, enabled)
    };
    let rsa = rsa();
    let public = RsaBindingProvider::new(1).unwrap();
    let mut left_peers = PeerKeyProvider::new(1, mode).unwrap();
    let mut right_peers = PeerKeyProvider::new(1, mode).unwrap();
    let mut left = HandshakeOwner::new(1, 1).unwrap();
    let mut right = HandshakeOwner::new(1, 1).unwrap();
    let mut initial = [0xee; 512];
    let mut initial_count = 512;
    let mut initial_result = None;
    let a = left
        .start_state_one(
            NewStateOne {
                source: source(2),
                pending: PendingSelector(12),
                metadata: metadata(102),
            },
            &mut WindowsStateOneBackend::new(&public, &mut left_peers),
            &[],
            &mut initial,
            &mut initial_count,
            &mut initial_result,
        )
        .unwrap()
        .session
        .unwrap();
    assert_eq!(initial_count, 2);
    assert_eq!(&initial[..2], &[0, 0]);
    let mut lc = WindowsHandshakeCrypto::new(&rsa, &public, &mut left_peers);
    let mut rc = WindowsHandshakeCrypto::new(&rsa, &public, &mut right_peers);

    let public_reply = step(
        &mut right,
        &mut rc,
        request(1, true),
        &initial[..initial_count as usize],
    );
    let b = pending(&public_reply, 0, true).unwrap();
    assert_eq!(public_reply.handler.unwrap().kind, 3);
    assert_eq!(right.record(b).unwrap().state, 2);
    assert_eq!(
        right.pending_for_source(source(1)),
        Some((PendingSelector(11), b))
    );
    assert_eq!(
        right.record(b).unwrap().metadata.auxiliary,
        HandshakePeer::from(source(1)).auxiliary()
    );

    let material = step(&mut left, &mut lc, request(2, false), packet(&public_reply));
    assert_eq!(pending(&material, 0, false), Some(a));
    assert_eq!(material.handler.unwrap().kind, 1);
    assert_eq!(left.record(a).unwrap().state, 3);
    if local_fallback_payload(packet(&material)).is_some() {
        return false;
    }

    let encrypted_reply = step(&mut right, &mut rc, request(1, false), packet(&material));
    assert_eq!(pending(&encrypted_reply, 0, false), Some(b));
    assert_eq!(encrypted_reply.handler.unwrap().kind, 3);
    assert_eq!(right.record(b).unwrap().state, 4);
    if local_fallback_payload(packet(&encrypted_reply)).is_some() {
        return false;
    }

    let migrated_left = step(
        &mut left,
        &mut lc,
        request(2, false),
        packet(&encrypted_reply),
    );
    assert_eq!(pending(&migrated_left, 0, false), Some(a));
    assert_eq!(migrated_left.handler.unwrap().kind, 0);
    assert_eq!(migrated_left.count, 512); // state3 publishes no caller payload
    assert_eq!(migrated_left.output, [0xee; 512]);
    assert_eq!(left.record(a).unwrap().state, 5);
    assert_eq!(left.pending_len(), 0);
    assert_eq!(
        left.established_for_source(source(2)),
        Some((EstablishedAssociation(102), a))
    );

    let mut frame = [0; 26];
    frame[0] = 24;
    let hash = dayz_transport::processed_hash::processed_output_hash(&frame[..24], 0);
    frame[4..8].copy_from_slice(&hash.to_le_bytes());
    frame[24..].copy_from_slice(&[0x40, 24]);
    let mut encrypted = [0; 512];
    encrypted[..26].copy_from_slice(&frame);
    let mut count = 26;
    assert_eq!(
        left.transform_local_output(a, &mut encrypted, &mut count, 512),
        Ok(0)
    );
    if local_fallback_payload(&encrypted[..count as usize]).is_some() {
        return false;
    }
    let migrated_right = step(
        &mut right,
        &mut rc,
        request(1, false),
        &encrypted[..count as usize],
    );
    assert_eq!(pending(&migrated_right, 0, false), Some(b));
    assert_eq!(migrated_right.handler.unwrap().kind, 2);
    assert_eq!(migrated_right.count, 24);
    assert_eq!(packet(&migrated_right), &frame[..24]);
    assert_eq!(right.record(b).unwrap().state, 6);
    assert_eq!(right.pending_len(), 0);
    assert_eq!(
        right.established_for_source(source(1)),
        Some((EstablishedAssociation(101), b))
    );

    for to_right in [true, false] {
        let (sender, receiver, crypto, peer, id, association, tag) = if to_right {
            (&mut left, &mut right, &mut rc, 1, a, 101, 0x40)
        } else {
            (&mut right, &mut left, &mut lc, 2, b, 102, 0x50)
        };
        encrypted[..26].copy_from_slice(&frame);
        encrypted[24] = tag;
        count = 26;
        assert_eq!(
            sender.transform_local_output(id, &mut encrypted, &mut count, 512),
            Ok(0)
        );
        let received = step(
            receiver,
            crypto,
            request(peer, true),
            &encrypted[..count as usize],
        );
        assert_eq!(
            received.outcome.continuation,
            InputContinuation::Processed { alternate: false }
        );
        assert_eq!(
            received.outcome.receive.selected.map(|(label, _)| label),
            Some(EstablishedAssociation(association))
        );
        assert_eq!(
            received.outcome.receive.local.path,
            LocalReceivePath::KnownTransformed
        );
        assert_eq!(received.outcome.receive.transform_status, Some(0));
        assert_eq!(received.count, 24);
        assert_eq!(packet(&received), &frame[..24]);
        assert_eq!(received.handler, Some(OLD)); // no pending handler was called
    }
    assert_eq!(left.established_len(), 1);
    assert_eq!(right.established_len(), 1);
    assert_eq!(left_peers.live_records(), 1);
    assert_eq!(right_peers.live_records(), 1);
    drop(left);
    drop(right);
    assert_eq!(left_peers.live_records(), 0);
    assert_eq!(right_peers.live_records(), 0);
    assert_eq!(public.live_records(), 0); // all temporary public imports released
    true
}

#[test]
fn actual_composed_exchange_creates_state_two_migrates_and_processes_both_directions() {
    for mode in [HashMode::Ephemeral, HashMode::Reusable] {
        assert!(
            (0..8).any(|_| exchange(mode, [127, 0, 0, 1].into())),
            "could not select noncolliding local fixture bytes"
        );
    }
}

#[test]
fn ipv6_encrypted_handshake_migrates_and_routes_both_directions() {
    assert!((0..8).any(|_| exchange(HashMode::Reusable, std::net::Ipv6Addr::LOCALHOST.into())));
}

#[test]
fn processed_plaintext_and_capacity_stop_do_not_enter_pending_creation() {
    let rsa = rsa();
    let public = RsaBindingProvider::new(1).unwrap();
    let mut peers = PeerKeyProvider::new(1, HashMode::Reusable).unwrap();
    let mut crypto = WindowsHandshakeCrypto::new(&rsa, &public, &mut peers);
    let mut owner = HandshakeOwner::new(1, 1).unwrap();
    let received = step(&mut owner, &mut crypto, request(1, true), &[b'x', 0x60, 1]);
    assert_eq!(
        received.outcome.continuation,
        InputContinuation::Processed { alternate: false }
    );
    assert_eq!(
        received.outcome.receive.local.path,
        LocalReceivePath::MissingFallback
    );
    assert_eq!(received.handler, Some(OLD));
    assert!(owner.is_empty());
    let mut output = [0xee; 8];
    let mut count = 0;
    let mut result = Some(OLD);
    let stopped = owner
        .process_input(
            request(1, true),
            &mut crypto,
            &[b'x', 0x60, 1],
            &mut output,
            &mut count,
            &mut result,
        )
        .unwrap();
    assert_eq!(
        stopped.continuation,
        InputContinuation::Stopped { status: 3 }
    );
    assert_eq!(output, [0xee; 8]);
    assert_eq!(count, 0);
    assert_eq!(result, Some(OLD));
    assert!(owner.is_empty());
}

#[test]
fn disabled_full_selector_and_invalid_state_preserve_owned_records_and_outputs() {
    let rsa = rsa();
    let public = RsaBindingProvider::new(1).unwrap();
    let mut peers = PeerKeyProvider::new(1, HashMode::Reusable).unwrap();
    let mut crypto = WindowsHandshakeCrypto::new(&rsa, &public, &mut peers);
    let mut owner = HandshakeOwner::new(1, 1).unwrap();
    let disabled = step(&mut owner, &mut crypto, request(1, false), &[0, 0]);
    assert_eq!(pending(&disabled, 1, false), None);
    assert_eq!(disabled.output, [0xee; 512]);
    assert_eq!(disabled.count, 512);
    assert_eq!(disabled.handler, Some(OLD));
    let failed = step(&mut owner, &mut crypto, request(1, true), &[7]);
    // The actual CNG OAEP decoder reports API failure6 for this short input.
    assert_eq!(pending(&failed, 6, false), None);
    assert!(owner.is_empty());
    let created = step(&mut owner, &mut crypto, request(1, true), &[0, 0]);
    let id = pending(&created, 0, true).unwrap();
    assert_eq!(
        pending(
            &step(&mut owner, &mut crypto, request(2, true), &[0, 0]),
            2,
            false
        ),
        None
    );
    let failed = step(&mut owner, &mut crypto, request(1, false), &[7]);
    assert_eq!(pending(&failed, 6, false), Some(id));
    assert_eq!(owner.record(id).unwrap().state, 2);
    for state in [0, 5, 6, 7, u32::MAX] {
        owner.sessions.get_mut(id).unwrap().record.state = state;
        let failed = step(&mut owner, &mut crypto, request(1, false), &[0, 0]);
        assert_eq!(pending(&failed, 6, false), Some(id));
        assert_eq!(failed.output, [0xee; 512]);
        assert_eq!(failed.count, 512);
        assert_eq!(failed.handler, Some(OLD));
    }
    let mut owner = HandshakeOwner::new(2, 2).unwrap();
    let id = admit(&mut owner, 1, 2);
    let req = HandshakeInputRequest {
        source: source(2),
        admission: PendingAdmission::Enabled {
            pending: PendingSelector(11),
            metadata: metadata(102),
        },
    };
    let mut output = [0xee; 512];
    let mut count = 512;
    let mut result = Some(OLD);
    assert_eq!(
        owner.process_input(
            req,
            &mut crypto,
            &[0, 0],
            &mut output,
            &mut count,
            &mut result
        ),
        Err(InputError::Pending(PendingDispatchError::NewStateTwo(
            StartStateTwoError::Admission(HandshakeAdmissionKind::PendingSelectorInUse)
        )))
    );
    assert_eq!(owner.len(), 1);
    assert_eq!(owner.record(id).unwrap().state, 2);
    assert_eq!(output, [0xee; 512]);
    assert_eq!(result, Some(OLD));
}

#[test]
fn broken_pending_bindings_are_not_new_entry_misses() {
    let rsa = rsa();
    let public = RsaBindingProvider::new(1).unwrap();
    let mut peers = PeerKeyProvider::new(1, HashMode::Reusable).unwrap();
    let mut crypto = WindowsHandshakeCrypto::new(&rsa, &public, &mut peers);
    for corruption in 0..5 {
        let mut owner = HandshakeOwner::new(2, 2).unwrap();
        let id = admit(&mut owner, 1, 2);
        let second = admit(&mut owner, 2, 2);
        let mut foreign = HandshakeOwner::new(1, 1).unwrap();
        let foreign_id = admit(&mut foreign, 1, 2);
        match corruption {
            0 => {
                owner.sessions.remove(id);
            }
            1 => owner.bindings.pending[0].id = foreign_id,
            2 => owner.bindings.pending[0].selector = PendingSelector(999),
            3 => owner.sessions.get_mut(id).unwrap().peer = HandshakePeer::from(source(9)),
            4 => owner.bindings.pending[0].id = second,
            _ => unreachable!(),
        }
        let before = owner.len();
        let mut output = [0xee; 512];
        let mut count = 512;
        let mut result = Some(OLD);
        assert_eq!(
            owner.process_input(
                request(1, true),
                &mut crypto,
                &[0, 0],
                &mut output,
                &mut count,
                &mut result
            ),
            Err(InputError::Pending(
                PendingDispatchError::BindingUnavailable
            ))
        );
        assert_eq!(owner.len(), before);
        assert_eq!(owner.pending_len(), 2);
        assert_eq!(output, [0xee; 512]);
        assert_eq!(count, 512);
        assert_eq!(result, Some(OLD));
    }
}

fn encrypted_material(rsa: &OwnedRsaKeyPair, public: &RsaBindingProvider) -> Vec<u8> {
    let mut components = [0; 1024];
    let mut n = 1024;
    assert_eq!(rsa.write_components(&mut components, &mut n), Ok(0));
    let mut key = None;
    assert_eq!(
        public.import_components(&components[..n as usize], &mut key),
        Ok(0)
    );
    for _ in 0..8 {
        let mut output = [0; 512];
        for (i, byte) in output[..72].iter_mut().enumerate() {
            *byte = i as u8 + 1;
        }
        output[72..74].copy_from_slice(&[0x20, 72]);
        n = 74;
        assert_eq!(
            key.as_ref()
                .unwrap()
                .encrypt_local(&mut output, &mut n, 512),
            Ok(0)
        );
        if local_fallback_payload(&output[..n as usize]).is_none() {
            return output[..n as usize].to_vec();
        }
    }
    panic!("could not select noncolliding local OAEP fixture");
}

#[test]
fn actual_new_import_reply_failure_cleans_key_but_existing_failure_keeps_it() {
    let rsa = rsa();
    let public = RsaBindingProvider::new(1).unwrap();
    let ciphertext = encrypted_material(&rsa, &public);
    for existing in [false, true] {
        let mut peers = PeerKeyProvider::new(1, HashMode::Reusable).unwrap();
        let mut owner = HandshakeOwner::new(1, 1).unwrap();
        let id = existing.then(|| admit(&mut owner, 1, 2));
        let mut output = [0xee; 512];
        let mut count = 41;
        let mut handler = Some(OLD);
        let received = owner
            .process_input(
                request(1, true),
                &mut WindowsHandshakeCrypto::new(&rsa, &public, &mut peers),
                &ciphertext,
                &mut output,
                &mut count,
                &mut handler,
            )
            .unwrap();
        let InputContinuation::Pending(dispatched) = received.continuation else {
            panic!("must dispatch")
        };
        assert_eq!(dispatched.status, 3);
        assert!(!dispatched.created);
        assert_eq!(dispatched.session, id);
        assert_eq!(count, 41);
        assert_eq!(&output[..2], &[0x30, 0]);
        assert_eq!(handler, Some(OLD));
        assert_eq!(owner.len(), usize::from(existing));
        assert_eq!(owner.pending_len(), usize::from(existing));
        assert_eq!(peers.live_records(), usize::from(existing));
        if let Some(id) = id {
            assert_eq!(owner.record(id).unwrap().state, 4);
        }
        drop(owner);
        assert_eq!(peers.live_records(), 0);
    }
}

#[test]
fn typed_new_handler_failure_cleans_only_the_new_entry() {
    let rsa = rsa();
    let public = RsaBindingProvider::new(1).unwrap();
    let mut peers = PeerKeyProvider::new(1, HashMode::Reusable).unwrap();
    let mut crypto = WindowsHandshakeCrypto::new(&rsa, &public, &mut peers);
    let mut owner = HandshakeOwner::new(1, 1).unwrap();
    for existing in [false, true] {
        let id = existing.then(|| admit(&mut owner, 1, 2));
        let mut output = [0xee; 8];
        let mut count = 9;
        let mut result = Some(OLD);
        let error = owner
            .dispatch_pending(
                request(1, true),
                &mut crypto,
                &[0, 0],
                &mut output,
                &mut count,
                &mut result,
            )
            .unwrap_err();
        if existing {
            assert_eq!(
                error,
                PendingDispatchError::StateTwo(OwnerStateError::Processing(
                    StateTwoError::InvalidCapacity
                ))
            );
            assert!(owner.record(id.unwrap()).is_some());
        } else {
            assert_eq!(
                error,
                PendingDispatchError::NewStateTwo(StartStateTwoError::Handler(
                    StateTwoError::InvalidCapacity
                ))
            );
            assert!(owner.is_empty());
            assert_eq!(owner.pending_len(), 0);
        }
        assert_eq!(output, [0xee; 8]);
        assert_eq!(count, 9);
        assert_eq!(result, Some(OLD));
    }
}

#[test]
fn n161_synthetic_selected_status_one_uses_production_continuation_and_refuses_late_miss() {
    use super::super::miss_admission::{
        MissAdmissionPolicy, MissDecision, MissPolicyError, MissReservation, RetainedAdmission,
    };
    use dayz_transport::{
        handshake_record::{EstablishedAssociation, HandshakePeer},
        local_receive::LocalReceiveOutcome,
    };
    struct NeverReserve(usize);
    impl MissAdmissionPolicy for NeverReserve {
        fn reserve(&mut self, _: SocketAddr, _: &[u8]) -> Result<MissDecision, MissPolicyError> {
            self.0 += 1;
            panic!("unexpected reserve")
        }
        fn commit(
            &mut self,
            _: &MissReservation,
            _: RetainedAdmission,
        ) -> Result<(), MissPolicyError> {
            panic!("unexpected commit")
        }
        fn release(&mut self, _: &MissReservation) -> Result<(), MissPolicyError> {
            panic!("unexpected release")
        }
    }
    let mut owner = HandshakeOwner::new(1, 1).unwrap();
    let id = admit(&mut owner, 1, 5);
    let selected = Selection {
        id,
        peer: HandshakePeer::from(source(1)),
        pending: PendingSelector(11),
    };
    owner
        .bindings
        .associate(selected, EstablishedAssociation(101))
        .unwrap();
    owner.bindings.remove_pending(selected).unwrap();
    let rsa = rsa();
    let public = RsaBindingProvider::new(1).unwrap();
    let mut peers = PeerKeyProvider::new(1, HashMode::Reusable).unwrap();
    let mut crypto = WindowsHandshakeCrypto::new(&rsa, &public, &mut peers);
    let receive = OwnedReceiveOutcome {
        selected: Some((EstablishedAssociation(101), id)),
        local: LocalReceiveOutcome {
            status: 1,
            path: LocalReceivePath::KnownTransformRejected,
        },
        transform_status: Some(1),
    };
    let mut policy = NeverReserve(0);
    let mut output = [0x42; 16];
    let mut count = 7;
    let mut handler = Some(OLD);
    let error = owner
        .continue_after_receive(
            request(1, false),
            &mut crypto,
            &[7, 8],
            &mut output,
            &mut count,
            &mut handler,
            Some(&mut policy),
            receive,
        )
        .unwrap_err();
    assert_eq!(
        error,
        InputError::Pending(PendingDispatchError::BindingUnavailable)
    );
    assert_eq!((policy.0, owner.len(), owner.pending_len()), (0, 1, 0));
    assert_eq!((output, count, handler), ([0x42; 16], 7, Some(OLD)));
    let legacy = owner
        .continue_after_receive(
            request(1, false),
            &mut crypto,
            &[7, 8],
            &mut output,
            &mut count,
            &mut handler,
            None,
            receive,
        )
        .unwrap();
    assert!(matches!(
        legacy.continuation,
        InputContinuation::Pending(PendingDispatchOutcome {
            status: 1,
            session: None,
            created: false
        })
    ));
}
