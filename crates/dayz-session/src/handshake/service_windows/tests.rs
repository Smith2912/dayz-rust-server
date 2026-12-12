use super::*;
use crate::{
    handshake::{
        HandshakeOwner, InputContinuation, InputOutcome, OwnedReceiveOutcome,
        PendingDispatchOutcome, WindowsHandshakeCrypto,
        dispatch_windows::tests::{request, rsa, source},
        manager_windows::{
            ControlValues, ManagerCause, ManagerConsumers, ManagerControl, ManagerPhase,
            OutputDisposition, ReplySink, WindowsInputManager,
        },
    },
    outer_association::OuterAssociations,
};
use dayz_transport::{
    RawSendOutcome,
    control_event_windows::OwnedControlEvent,
    local_receive::{LocalReceiveOutcome, LocalReceivePath},
    peer_keys_windows::PeerKeyProvider,
    processed_envelope::EnvelopeDecision,
    processed_hash::processed_output_hash,
    receive_crypto_windows::HashMode,
    rsa_public_windows::RsaBindingProvider,
};
use std::sync::{
    Mutex, Weak,
    atomic::{AtomicUsize, Ordering},
};

// Synthetic callback fixtures validate ownership, selection and mutations only.
type ObservedCalls = Arc<Mutex<Vec<(u8, SocketAddrV4, ServiceContext)>>>;
#[derive(Debug)]
struct ObservedOwner {
    id: u8,
    calls: ObservedCalls,
    weak: Weak<ObservedOwner>,
    drops: Arc<AtomicUsize>,
    fail: bool,
}
impl Drop for ObservedOwner {
    fn drop(&mut self) {
        self.drops.fetch_add(1, Ordering::SeqCst);
    }
}
impl ServiceOwner for ObservedOwner {
    type Error = &'static str;
    fn consume(
        &self,
        source: &mut SocketAddrV4,
        bytes: &mut [u8],
        context: ServiceContext,
    ) -> Result<(), Self::Error> {
        let lease = self.weak.upgrade().unwrap();
        // table/fallback owns one, adapter holds one, upgrade contributes one.
        assert!(Arc::strong_count(&lease) >= 3);
        self.calls.lock().unwrap().push((self.id, *source, context));
        bytes[8] = self.id;
        source.set_port(source.port() + 100);
        if self.fail {
            Err("fixture owner failure")
        } else {
            Ok(())
        }
    }
}
#[derive(Default)]
struct ObservedAlternate {
    calls: usize,
    fail: bool,
}
impl AlternateService for ObservedAlternate {
    type Error = &'static str;
    fn consume(
        &mut self,
        source: &mut SocketAddrV4,
        bytes: &mut [u8],
        _: ServiceContext,
    ) -> Result<(), Self::Error> {
        self.calls += 1;
        bytes[0] = 99;
        source.set_port(source.port() + 200);
        if self.fail {
            Err("fixture alternate failure")
        } else {
            Ok(())
        }
    }
}
fn owner(
    id: u8,
    fail: bool,
    calls: &ObservedCalls,
    drops: &Arc<AtomicUsize>,
) -> Arc<ObservedOwner> {
    Arc::new_cyclic(|weak| ObservedOwner {
        id,
        calls: calls.clone(),
        weak: weak.clone(),
        drops: drops.clone(),
        fail,
    })
}
fn context() -> ServiceContext {
    ServiceContext {
        input: InputOutcome {
            receive: OwnedReceiveOutcome {
                selected: None,
                local: LocalReceiveOutcome {
                    status: 1,
                    path: LocalReceivePath::MissingUnmatched,
                },
                transform_status: None,
            },
            continuation: InputContinuation::Pending(PendingDispatchOutcome {
                status: 0,
                session: None,
                created: false,
            }),
        },
        handler: None,
        outer_metadata: Some(0xfedc_0123),
    }
}
fn frame(flags: u16) -> [u8; 24] {
    let mut bytes = [0; 24];
    bytes[0] = 24;
    bytes[2..4].copy_from_slice(&flags.to_le_bytes());
    let hash = processed_output_hash(&bytes, 0);
    bytes[4..8].copy_from_slice(&hash.to_le_bytes());
    bytes
}

#[test]
fn actual_selection_forces_fallback_even_on_hit_and_does_not_revert_when_absent() {
    let calls = Arc::new(Mutex::new(Vec::new()));
    let drops = Arc::new(AtomicUsize::new(0));
    let matched = owner(10, false, &calls, &drops);
    let weak = Arc::downgrade(&matched);
    let fallback = owner(20, false, &calls, &drops);
    let mut owners = ServiceOwners::new(1).unwrap();
    owners
        .insert(ServiceKey::from_ipv4(source(1)), matched)
        .unwrap();
    let mut adapter =
        OwnedProcessedServices::for_initial_hook(owners, Some(fallback), None::<ObservedAlternate>);
    for (flags, peer, selected) in [
        (0, source(1), OwnerSelection::Matched),
        (0x800, source(1), OwnerSelection::Fallback),
        (0, source(2), OwnerSelection::Fallback),
    ] {
        let mut peer = peer;
        let mut bytes = frame(flags);
        let before = peer;
        assert_eq!(
            adapter.consume(ServiceKind::Dispatch, &mut peer, &mut bytes, context()),
            Ok(ServiceDisposition::Dispatched(selected))
        );
        assert_eq!(peer.port(), before.port() + 100);
        assert_eq!(
            bytes[8],
            if selected == OwnerSelection::Matched {
                10
            } else {
                20
            }
        );
        assert_eq!(calls.lock().unwrap().last().unwrap().2, context());
        assert_eq!(weak.strong_count(), 1); // local dispatch lease was released
    }
    drop(adapter.replace_fallback(None));
    assert_eq!(drops.load(Ordering::SeqCst), 1);
    let mut bytes = frame(0x800);
    let before = bytes;
    let mut peer = source(1);
    assert_eq!(
        adapter.consume(ServiceKind::Dispatch, &mut peer, &mut bytes, context()),
        Ok(ServiceDisposition::Skipped(ServiceSkip::NoOwner))
    );
    assert_eq!(bytes, before);
    assert_eq!(peer, source(1));
    assert_eq!(calls.lock().unwrap().len(), 3);
    drop(
        adapter
            .owners_mut()
            .remove(ServiceKey::from_ipv4(source(1))),
    );
    assert!(weak.upgrade().is_none());
    assert_eq!(drops.load(Ordering::SeqCst), 2);
}

#[test]
fn alternate_is_explicit_and_bypasses_owner_selection_without_masking_errors() {
    let mut adapter = OwnedProcessedServices::for_initial_hook(
        ServiceOwners::<UnavailableServiceOwner>::new(0).unwrap(),
        None,
        Some(ObservedAlternate {
            calls: 0,
            fail: true,
        }),
    );
    let mut peer = source(1);
    let mut bytes = [1];
    assert_eq!(
        adapter.consume(ServiceKind::Alternate, &mut peer, &mut bytes, context()),
        Err(OwnedServiceError::Alternate("fixture alternate failure"))
    );
    assert_eq!(peer.port(), 201);
    assert_eq!(bytes, [99]);
    assert_eq!(adapter.alternate_mut().unwrap().calls, 1);
    adapter.alternate = None;
    assert_eq!(
        adapter.consume(ServiceKind::Alternate, &mut peer, &mut [], context()),
        Ok(ServiceDisposition::Skipped(ServiceSkip::NoAlternate))
    );
    assert_eq!(
        adapter.consume(ServiceKind::Dispatch, &mut peer, &mut [0; 23], context()),
        Err(OwnedServiceError::InvalidDispatchLength)
    );
}

struct NoReply;
impl ReplySink for NoReply {
    type Error = ();
    fn submit(&mut self, _: SocketAddrV4, _: &[u8]) -> Result<RawSendOutcome, ()> {
        panic!("processed input cannot submit a reply");
    }
}

#[test]
fn real_manager_preserves_service_mutations_on_success_error_and_hash_discard() {
    let rsa = rsa();
    let public = RsaBindingProvider::new(1).unwrap();
    for fail in [false, true] {
        let calls = Arc::new(Mutex::new(Vec::new()));
        let drops = Arc::new(AtomicUsize::new(0));
        let mut owners = ServiceOwners::new(1).unwrap();
        let selected = owner(30, fail, &calls, &drops);
        let weak = Arc::downgrade(&selected);
        owners
            .insert(ServiceKey::from_ipv4(source(1)), selected)
            .unwrap();
        let mut services =
            OwnedProcessedServices::for_initial_hook(owners, None, None::<ObservedAlternate>);
        let mut keys = PeerKeyProvider::new(1, HashMode::Reusable).unwrap();
        let mut crypto = WindowsHandshakeCrypto::new(&rsa, &public, &mut keys);
        let mut manager = WindowsInputManager::new(
            HandshakeOwner::new(1, 1).unwrap(),
            OuterAssociations::new(0, 0).unwrap(),
            ManagerControl {
                state: 0,
                flag: false,
                timer_bits: 0,
            },
            ControlValues {
                client: 0,
                server: 0,
            },
            OwnedControlEvent::new(true, false).unwrap(),
        );
        let mut input = [0; 26];
        input[..24].copy_from_slice(&frame(0));
        input[24..].copy_from_slice(&[0x60, 24]);
        let mut output = [0xee; 512];
        let mut count = 512;
        let result = manager.process(
            request(1, false),
            &mut crypto,
            &input,
            &mut output,
            &mut count,
            ManagerConsumers {
                reply: &mut NoReply,
                processed: &mut services,
            },
        );
        let changed = SocketAddrV4::new(*source(1).ip(), 101);
        if fail {
            let error = result.unwrap_err();
            assert_eq!(error.phase, ManagerPhase::EnvelopeChecked);
            assert_eq!(error.source, changed);
            assert_eq!(
                error.cause,
                ManagerCause::Service {
                    kind: ServiceKind::Dispatch,
                    error: OwnedServiceError::Owner {
                        selection: OwnerSelection::Matched,
                        error: "fixture owner failure"
                    },
                }
            );
        } else {
            assert_eq!(
                result.unwrap().disposition,
                OutputDisposition::Processed {
                    decision: EnvelopeDecision::Dispatch,
                    service: Some(ServiceDisposition::Dispatched(OwnerSelection::Matched)),
                    source: changed,
                }
            );
        }
        assert_eq!(output[8], 30);
        assert_eq!(count, 24);
        assert_eq!(weak.strong_count(), 1);
        assert_eq!(calls.lock().unwrap().len(), 1);
        // Corrupt a covered byte: discard zeroes the hash and never selects/calls.
        input[8] ^= 1;
        count = 512;
        let outcome = manager
            .process(
                request(1, false),
                &mut crypto,
                &input,
                &mut output,
                &mut count,
                ManagerConsumers {
                    reply: &mut NoReply,
                    processed: &mut services,
                },
            )
            .unwrap();
        assert_eq!(
            outcome.disposition,
            OutputDisposition::Processed {
                decision: EnvelopeDecision::Discard,
                service: None,
                source: source(1),
            }
        );
        assert_eq!(calls.lock().unwrap().len(), 1);
        assert_eq!(&output[4..8], &[0; 4]);
        assert!(manager.owner().is_empty());
        assert_eq!(keys.live_records(), 0);
        drop(services);
        assert!(weak.upgrade().is_none());
        assert_eq!(drops.load(Ordering::SeqCst), 1);
    }
}
