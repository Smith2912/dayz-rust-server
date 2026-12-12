use super::*;
use crate::handshake::{
    InputContinuation, InputOutcome, OwnedReceiveOutcome, PendingDispatchOutcome,
};
use dayz_transport::local_receive::{LocalReceiveOutcome, LocalReceivePath};
use std::sync::{
    Weak,
    atomic::{AtomicUsize, Ordering},
};

fn source(port: u16) -> SocketAddrV4 {
    SocketAddrV4::new([10, 2, 3, 4].into(), port)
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
        outer_metadata: None,
    }
}

struct Fixture {
    drops: Arc<AtomicUsize>,
    observed: Option<(Weak<EndpointService<Fixture>>, Arc<AtomicUsize>)>,
}
impl Drop for Fixture {
    fn drop(&mut self) {
        self.drops.fetch_add(1, Ordering::SeqCst);
        if let Some((input, count)) = &self.observed {
            count.store(input.strong_count(), Ordering::SeqCst);
        }
    }
}
impl ServiceOwner for Fixture {
    type Error = &'static str;
    fn consume(
        &self,
        source: &mut SocketAddrV4,
        bytes: &mut [u8],
        _: ServiceContext,
    ) -> Result<(), Self::Error> {
        source.set_port(9876);
        bytes[8] = 42;
        Err("fixture failure")
    }
}
fn fixture(port: u16, drops: &Arc<AtomicUsize>) -> Arc<EndpointService<Fixture>> {
    Arc::new(EndpointService::new(
        source(port),
        Fixture {
            drops: drops.clone(),
            observed: None,
        },
    ))
}

type Adapter = OwnedProcessedServices<EndpointService<Fixture>, UnavailableAlternateService>;
fn adapter(capacity: usize, fallback: Option<Arc<EndpointService<Fixture>>>) -> Adapter {
    OwnedProcessedServices::for_initial_hook(ServiceOwners::new(capacity).unwrap(), fallback, None)
}

#[test]
fn endpoint_key_dispatch_delegates_mutations_and_typed_failure() {
    let drops = Arc::new(AtomicUsize::new(0));
    let endpoint = fixture(100, &drops);
    assert_eq!(endpoint.source(), source(100));
    assert_eq!(endpoint.service().drops.load(Ordering::SeqCst), 0);
    let mut services = adapter(1, None);
    assert!(services.register_endpoint(endpoint).is_ok());
    let mut addr = source(100);
    let mut bytes = [0; 24];
    assert_eq!(
        services.consume(ServiceKind::Dispatch, &mut addr, &mut bytes, context()),
        Err(OwnedServiceError::Owner {
            selection: OwnerSelection::Matched,
            error: "fixture failure"
        })
    );
    assert_eq!(addr.port(), 9876);
    assert_eq!(bytes[8], 42);
    let mut addr = source(101);
    let mut bytes = [0; 24];
    assert_eq!(
        services.consume(ServiceKind::Dispatch, &mut addr, &mut bytes, context()),
        Ok(ServiceDisposition::Skipped(ServiceSkip::NoOwner))
    );
}

#[test]
fn removal_by_key_keeps_temporary_during_other_owner_drop_and_preserves_fallback() {
    let drops = Arc::new(AtomicUsize::new(0));
    let seen = Arc::new(AtomicUsize::new(0));
    let input = fixture(100, &drops);
    let stored = Arc::new(EndpointService::new(
        source(100),
        Fixture {
            drops: drops.clone(),
            observed: Some((Arc::downgrade(&input), seen.clone())),
        },
    ));
    let fallback = fixture(200, &drops);
    let fallback_weak = Arc::downgrade(&fallback);
    let mut services = adapter(1, Some(fallback));
    assert!(services.register_endpoint(stored).is_ok());
    assert!(services.unregister_endpoint(&input));
    assert_eq!(seen.load(Ordering::SeqCst), 2); // caller's input plus method's temporary
    assert_eq!(drops.load(Ordering::SeqCst), 1);
    assert!(services.owners().is_empty());
    assert!(!services.unregister_endpoint(&input));
    assert_eq!(Arc::strong_count(&input), 1);
    let kept = services.replace_fallback(None).unwrap();
    assert!(Arc::ptr_eq(&kept, &fallback_weak.upgrade().unwrap()));
}

#[test]
fn lease_survives_removal_duplicate_and_full_return_original_arcs() {
    let drops = Arc::new(AtomicUsize::new(0));
    let original = fixture(1, &drops);
    let mut services = adapter(1, None);
    assert!(services.register_endpoint(original.clone()).is_ok());
    let duplicate = fixture(1, &drops);
    let duplicate_ptr = Arc::as_ptr(&duplicate);
    match services.register_endpoint(duplicate) {
        Err(ServiceInsertError::Duplicate { value }) => {
            assert_eq!(Arc::as_ptr(&value), duplicate_ptr)
        }
        _ => panic!("expected duplicate"),
    }
    let full = fixture(2, &drops);
    let full_ptr = Arc::as_ptr(&full);
    match services.register_endpoint(full) {
        Err(ServiceInsertError::Full { value }) => assert_eq!(Arc::as_ptr(&value), full_ptr),
        _ => panic!("expected full"),
    }
    let mut lease = None;
    assert!(
        services
            .owners()
            .lookup_replace(ServiceKey::from_ipv4(source(1)), &mut lease)
    );
    assert!(services.unregister_endpoint(&original));
    drop(original);
    assert_eq!(drops.load(Ordering::SeqCst), 2); // rejected owners only
    assert_eq!(lease.as_ref().unwrap().source(), source(1));
    drop(lease);
    assert_eq!(drops.load(Ordering::SeqCst), 3);
}

#[test]
fn unavailable_owner_stays_typed_and_bounded_table_can_churn() {
    let mut services: OwnedProcessedServices<
        EndpointService<UnavailableServiceOwner>,
        UnavailableAlternateService,
    > = OwnedProcessedServices::for_initial_hook(ServiceOwners::new(1).unwrap(), None, None);
    for _ in 0..16 {
        let owner = Arc::new(EndpointService::new(source(1), UnavailableServiceOwner));
        assert!(services.register_endpoint(owner.clone()).is_ok());
        let mut addr = source(1);
        let mut bytes = [0; 24];
        assert_eq!(
            services.consume(ServiceKind::Dispatch, &mut addr, &mut bytes, context()),
            Err(OwnedServiceError::Owner {
                selection: OwnerSelection::Matched,
                error: MissingServiceImplementation
            })
        );
        assert_eq!(services.owners().capacity(), 1);
        assert!(services.unregister_endpoint(&owner));
        assert!(services.owners().is_empty());
    }
}
