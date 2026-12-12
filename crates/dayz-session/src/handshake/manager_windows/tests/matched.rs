//! Synthetic local frames through the actual Rust driver/manager, not DayZ joins.
use super::*;
use crate::handshake::{
    matched_service_windows::{
        MatchedOwner, MatchedOwnerConfig, MatchedOwnerError, MatchedPhase, PacketReturnPolicy,
    },
    materializing_service_windows::{MaterializingService, MaterializingServiceError},
    service_windows::ServiceOwner,
};
use dayz_transport::{
    matched_prefix::{MatchedPrefix, PrefixError, PrefixSeed},
    packet_materialization::{PacketClock, QpcClock},
};
use std::{
    num::NonZeroU8,
    sync::atomic::{AtomicUsize, Ordering},
};

type AttemptError<E> = ManagerError<
    ControlEventError,
    &'static str,
    OwnedServiceError<E, MissingServiceImplementation>,
>;
struct Attempt<E> {
    result: Result<ManagerOutcome, AttemptError<E>>,
    buffers: InputBuffers,
    frame: Vec<u8>,
}
#[derive(Clone, Copy)]
enum EnvelopeProbe {
    Valid,
    WrongDeclaredCount,
    BadHash,
}
fn drive<O: ServiceOwner>(
    endpoint: &Arc<EndpointService<O>>,
    fallback: Option<Arc<EndpointService<O>>>,
    field: u32,
    flags: u16,
    envelope: EnvelopeProbe,
    received_source: SocketAddrV4,
) -> Attempt<O::Error> {
    let rsa = rsa();
    let public = RsaBindingProvider::new(1).unwrap();
    let mut peers = PeerKeyProvider::new(1, HashMode::Reusable).unwrap();
    let mut crypto = WindowsHandshakeCrypto::new(&rsa, &public, &mut peers);
    let mut manager = WindowsInputManager::new(
        owner(),
        OuterAssociations::new(256, 1).unwrap(),
        control(1),
        values(),
        OwnedControlEvent::new(true, false).unwrap(),
    );
    let mut frame = vec![0; 32];
    let declared = if matches!(envelope, EnvelopeProbe::WrongDeclaredCount) {
        31_u16
    } else {
        32
    };
    frame[..2].copy_from_slice(&declared.to_le_bytes());
    frame[2..4].copy_from_slice(&flags.to_le_bytes());
    frame[8..12].copy_from_slice(&field.to_le_bytes());
    frame[24..].copy_from_slice(&[0x91, 0x37, 0x21, 0x45, 8, 6, 4, 2]);
    let digest = processed_output_hash(&frame, 0);
    frame[4..8].copy_from_slice(&digest.to_le_bytes());
    if matches!(envelope, EnvelopeProbe::BadHash) {
        frame[24] ^= 1;
    }
    let mut input = frame.clone();
    input.extend_from_slice(&[0x60, 32]);
    let mut sink = TestReply::default();
    let mut driver = WindowsInputDriver::new(FixtureIo {
        source: received_source,
        input: &input,
        reply: &mut sink,
        receive_calls: 0,
    });
    let mut services: OwnedProcessedServices<_, UnavailableAlternateService> =
        OwnedProcessedServices::for_initial_hook(ServiceOwners::new(1).unwrap(), fallback, None);
    assert!(services.register_endpoint(endpoint.clone()).is_ok());
    let mut buffers = InputBuffers::new();
    let (receipt, result) = driver
        .poll_once(
            &mut manager,
            &mut crypto,
            &mut FixtureAdmission(PendingAdmission::Disabled),
            &mut services,
            &mut buffers,
        )
        .unwrap()
        .into_parts();
    assert_eq!(
        receipt,
        DatagramPoll::Received {
            source: received_source,
            length: input.len()
        }
    );
    assert_eq!(driver.into_io().receive_calls, 1);
    assert!(sink.calls.is_empty());
    assert_eq!(&buffers.input[..input.len()], &input);
    assert_eq!(buffers.count, 32);
    assert_eq!(manager.control(), control(1));
    assert_eq!(manager.owner.len(), 0);
    assert_eq!(manager.cached_reply(), None);
    assert!(services.unregister_endpoint(endpoint));
    drop(services.replace_fallback(None));
    drop(services);
    assert_eq!(Arc::strong_count(endpoint), 1);
    Attempt {
        result: result.expect("positive receipt enters manager"),
        buffers,
        frame,
    }
}
fn config(policy: PacketReturnPolicy, capacity: usize) -> MatchedOwnerConfig {
    MatchedOwnerConfig {
        provider_context: 0x1122_3344_5566_7788,
        requested_count: capacity - 24,
        max_capacity: capacity,
        marker_observation: None,
        return_policy: policy,
    }
}
struct Clock {
    calls: Arc<AtomicUsize>,
    fail: bool,
}
impl PacketClock for Clock {
    type Error = &'static str;
    fn elapsed_micros(&mut self) -> Result<u64, Self::Error> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        if self.fail {
            Err("clock")
        } else {
            Ok(0x3_0000_0017)
        }
    }
}
fn clock(fail: bool) -> (Clock, Arc<AtomicUsize>) {
    let calls = Arc::new(AtomicUsize::new(0));
    (
        Clock {
            calls: calls.clone(),
            fail,
        },
        calls,
    )
}

#[test]
fn n127_driver_profile_zero_initial_return_and_selection_with_windows_qpc() {
    for field in [0, 1] {
        let endpoint = Arc::new(EndpointService::new(
            source(1),
            MatchedOwner::new(
                config(PacketReturnPolicy::ResetOwnedBuffer, 32),
                MatchedPrefix::observed_initial().unwrap(),
                QpcClock::new(),
            )
            .unwrap(),
        ));
        let attempt = drive(&endpoint, None, field, 1, EnvelopeProbe::Valid, source(1));
        let mut retained = [0xee; 40];
        let seen = endpoint.service().inspect(&mut retained).unwrap();
        assert_eq!(&attempt.buffers.output[..32], &attempt.frame);
        if field == 0 {
            let result = attempt.result.unwrap();
            assert_eq!(
                result.disposition,
                OutputDisposition::Processed {
                    decision: EnvelopeDecision::Dispatch,
                    service: Some(ServiceDisposition::Dispatched(OwnerSelection::Matched)),
                    source: source(1),
                }
            );
            assert_eq!(seen.phase, MatchedPhase::EarlyReturned);
            assert_eq!(seen.used, 24);
            assert_eq!(seen.timestamps, [0, 0]);
            assert_eq!(seen.bound_context, None);
            assert_eq!(&retained[..2], &24_u16.to_le_bytes());
            assert_eq!(&retained[24..], &[0xee; 16]);
        } else {
            let error = attempt.result.err().unwrap();
            assert_eq!(error.phase, ManagerPhase::EnvelopeChecked);
            assert_eq!(error.source, source(1));
            assert_eq!(
                error.cause,
                ManagerCause::Service {
                    kind: ServiceKind::Dispatch,
                    error: OwnedServiceError::Owner {
                        selection: OwnerSelection::Matched,
                        error: MatchedOwnerError::CallbackSelection,
                    },
                }
            );
            assert_eq!(seen.phase, MatchedPhase::CallbackSelection);
            assert_eq!(seen.used, 32);
            assert_eq!(seen.timestamps[0], seen.timestamps[1]);
            assert_eq!(seen.bound_context, Some(0x1122_3344_5566_7788));
            assert_eq!(&retained[..32], &attempt.frame);
        }
    }
}

#[test]
fn n127_driver_missing_marker_retains_real_copy_and_low32_timestamp_write() {
    let (clock, calls) = clock(false);
    let prefix = MatchedPrefix::from_seed(PrefixSeed {
        threshold: 1,
        window_low: 0,
        window_high: 32,
        window: &[1 << 5],
        counter_a: 1,
        counter_b: 1,
        tracking_limit: 1,
        ring_head: 0,
        ring_tail: 0,
    })
    .unwrap();
    let endpoint = Arc::new(EndpointService::new(
        source(1),
        MatchedOwner::new(
            config(PacketReturnPolicy::ResetOwnedBuffer, 32),
            prefix,
            clock,
        )
        .unwrap(),
    ));
    let attempt = drive(&endpoint, None, 5, 0x8000, EnvelopeProbe::Valid, source(1));
    let error = attempt.result.err().unwrap();
    assert_eq!(error.phase, ManagerPhase::EnvelopeChecked);
    assert!(matches!(
        error.cause,
        ManagerCause::Service {
            error: OwnedServiceError::Owner {
                error: MatchedOwnerError::Prefix(PrefixError::MissingMarker),
                ..
            },
            ..
        }
    ));
    let mut retained = [0; 32];
    let seen = endpoint.service().inspect(&mut retained).unwrap();
    assert_eq!(seen.phase, MatchedPhase::PrefixFailed);
    assert_eq!(seen.timestamps, [0x3_0000_0017; 2]);
    assert_eq!(seen.used, 32);
    assert_eq!(retained.as_slice(), attempt.frame);
    assert_eq!(endpoint.service().inspect_slot(5).unwrap().timestamp, 0x17);
    assert_eq!(endpoint.service().inspect_slot(5).unwrap().marker, None);
    assert_eq!(calls.load(Ordering::SeqCst), 1);
}

#[test]
fn n127_driver_clock_capacity_and_unavailable_return_keep_distinct_phases() {
    for case in 0..3 {
        let (clock, calls) = clock(case == 0);
        let policy = if case == 2 {
            PacketReturnPolicy::Unavailable
        } else {
            PacketReturnPolicy::ResetOwnedBuffer
        };
        let capacity = if case == 1 { 24 } else { 32 };
        let endpoint = Arc::new(EndpointService::new(
            source(1),
            MatchedOwner::new(
                config(policy, capacity),
                MatchedPrefix::observed_initial().unwrap(),
                clock,
            )
            .unwrap(),
        ));
        let attempt = drive(&endpoint, None, 0, 0, EnvelopeProbe::Valid, source(1));
        let error = attempt.result.err().unwrap();
        assert_eq!(error.phase, ManagerPhase::EnvelopeChecked);
        let expected = match case {
            0 => MatchedOwnerError::Clock("clock"),
            1 => MatchedOwnerError::InvalidInput,
            _ => MatchedOwnerError::PacketReturnUnavailable,
        };
        assert_eq!(
            error.cause,
            ManagerCause::Service {
                kind: ServiceKind::Dispatch,
                error: OwnedServiceError::Owner {
                    selection: OwnerSelection::Matched,
                    error: expected
                },
            }
        );
        let mut retained = [0; 32];
        let seen = endpoint.service().inspect(&mut retained).unwrap();
        assert_eq!(
            seen.phase,
            match case {
                0 => MatchedPhase::ClockFailed,
                1 => MatchedPhase::Initialized,
                _ => MatchedPhase::PacketReturnUnavailable,
            }
        );
        assert_eq!(calls.load(Ordering::SeqCst), usize::from(case != 1));
        assert_eq!(seen.used, if case == 1 { 24 } else { 32 });
        if case != 1 {
            assert_eq!(retained.as_slice(), attempt.frame);
        }
        assert_eq!(&attempt.buffers.output[..32], &attempt.frame);
        assert_eq!(seen.ring_positions, (0, 0));
    }
}

enum Delegate<C: PacketClock> {
    Matched(Arc<MatchedOwner<C>>),
    Fallback(Arc<MaterializingService<C>>),
}
#[derive(Debug, PartialEq, Eq)]
enum DelegatedError<E> {
    Matched(MatchedOwnerError<E>),
    Fallback(MaterializingServiceError<E>),
}
impl<C: PacketClock> ServiceOwner for Delegate<C> {
    type Error = DelegatedError<C::Error>;
    fn consume(
        &self,
        source: &mut SocketAddrV4,
        bytes: &mut [u8],
        context: ServiceContext,
    ) -> Result<(), Self::Error> {
        match self {
            Self::Matched(owner) => owner
                .consume(source, bytes, context)
                .map_err(DelegatedError::Matched),
            Self::Fallback(owner) => owner
                .consume(source, bytes, context)
                .map_err(DelegatedError::Fallback),
        }
    }
}
#[test]
fn n127_driver_forced_fallback_invokes_distinct_nonzero_production_owner() {
    let (matched_clock, matched_calls) = clock(false);
    let (fallback_clock, fallback_calls) = clock(false);
    let matched = Arc::new(
        MatchedOwner::new(
            config(PacketReturnPolicy::ResetOwnedBuffer, 32),
            MatchedPrefix::observed_initial().unwrap(),
            matched_clock,
        )
        .unwrap(),
    );
    let fallback = Arc::new(
        MaterializingService::new(NonZeroU8::new(1).unwrap(), 29, fallback_clock, 8, 32).unwrap(),
    );
    let endpoint = Arc::new(EndpointService::new(
        source(1),
        Delegate::Matched(matched.clone()),
    ));
    let fallback_endpoint = Arc::new(EndpointService::new(
        source(99),
        Delegate::Fallback(fallback.clone()),
    ));
    let attempt = drive(
        &endpoint,
        Some(fallback_endpoint),
        0,
        0x800,
        EnvelopeProbe::Valid,
        source(1),
    );
    let error = attempt.result.err().unwrap();
    assert!(matches!(
        error.cause,
        ManagerCause::Service {
            error: OwnedServiceError::Owner {
                selection: OwnerSelection::Fallback,
                error: DelegatedError::Fallback(MaterializingServiceError::CallbackSelection),
            },
            ..
        }
    ));
    assert_eq!(matched_calls.load(Ordering::SeqCst), 0);
    assert_eq!(fallback_calls.load(Ordering::SeqCst), 1);
    assert_eq!(
        matched.inspect(&mut [0; 32]).unwrap().phase,
        MatchedPhase::Initialized
    );
    let mut retained = [0; 32];
    assert_eq!(fallback.inspect(&mut retained).unwrap().used, 32);
    assert_eq!(retained.as_slice(), attempt.frame);
}

#[test]
fn n127_driver_missing_owner_alternate_and_bad_hash_exclude_profile_zero() {
    for case in 0..3 {
        let (clock, calls) = clock(false);
        let endpoint = Arc::new(EndpointService::new(
            source(1),
            MatchedOwner::new(
                config(PacketReturnPolicy::ResetOwnedBuffer, 32),
                MatchedPrefix::observed_initial().unwrap(),
                clock,
            )
            .unwrap(),
        ));
        let envelope = match case {
            0 => EnvelopeProbe::Valid,
            1 => EnvelopeProbe::WrongDeclaredCount,
            _ => EnvelopeProbe::BadHash,
        };
        let received = if case == 0 { source(2) } else { source(1) };
        let attempt = drive(&endpoint, None, 0, 0, envelope, received);
        let disposition = attempt.result.unwrap().disposition;
        match case {
            0 => assert!(matches!(
                disposition,
                OutputDisposition::Processed {
                    decision: EnvelopeDecision::Dispatch,
                    service: Some(ServiceDisposition::Skipped(ServiceSkip::NoOwner)),
                    ..
                }
            )),
            1 => assert!(matches!(
                disposition,
                OutputDisposition::Processed {
                    decision: EnvelopeDecision::Alternate,
                    service: Some(ServiceDisposition::Skipped(ServiceSkip::NoAlternate)),
                    ..
                }
            )),
            _ => {
                assert!(matches!(
                    disposition,
                    OutputDisposition::Processed {
                        decision: EnvelopeDecision::Discard,
                        service: None,
                        ..
                    }
                ));
                assert_eq!(&attempt.buffers.output[4..8], &[0; 4]);
            }
        }
        assert_eq!(calls.load(Ordering::SeqCst), 0);
        let seen = endpoint.service().inspect(&mut [0; 32]).unwrap();
        assert_eq!(seen.phase, MatchedPhase::Initialized);
        assert_eq!(seen.bound_context, None);
    }
}
