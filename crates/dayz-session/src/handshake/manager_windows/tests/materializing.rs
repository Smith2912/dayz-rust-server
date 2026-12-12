//! Executes Rust driver/manager/service effects, never a client protocol test.
use super::*;
use crate::handshake::{
    materializing_service_windows::{
        MaterializationPhase, MaterializingService, MaterializingServiceError,
    },
    service_windows::ServiceOwner,
};
use dayz_transport::packet_materialization::{PacketClock, QpcClock};
use std::{
    num::NonZeroU8,
    sync::atomic::{AtomicBool, AtomicUsize, Ordering},
};

type AttemptError<E> = ManagerError<
    ControlEventError,
    &'static str,
    OwnedServiceError<MaterializingServiceError<E>, MissingServiceImplementation>,
>;
struct Attempt<E> {
    result: Result<ManagerOutcome, AttemptError<E>>,
    buffers: InputBuffers,
    frame: Vec<u8>,
}

fn drive<C: PacketClock>(
    endpoint: &Arc<EndpointService<MaterializingService<C>>>,
    flags: u16,
    bad_hash: bool,
) -> Attempt<C::Error> {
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
    frame[..2].copy_from_slice(&32_u16.to_le_bytes());
    frame[2..4].copy_from_slice(&flags.to_le_bytes());
    frame[24..].copy_from_slice(&[0x19, 0x35, 0x61, 0x81, 4, 3, 2, 1]);
    let digest = processed_output_hash(&frame, 0);
    frame[4..8].copy_from_slice(&digest.to_le_bytes());
    if bad_hash {
        frame[24] ^= 1;
    }
    let mut input = frame.clone();
    // Explicit local type-six fixture suffix. Not observed client framing.
    input.extend_from_slice(&[0x60, 32]);
    let mut sink = TestReply::default();
    let mut driver = WindowsInputDriver::new(FixtureIo {
        source: endpoint.source(),
        input: &input,
        reply: &mut sink,
        receive_calls: 0,
    });
    let mut processed: OwnedProcessedServices<_, UnavailableAlternateService> =
        OwnedProcessedServices::for_initial_hook(
            ServiceOwners::new(1).unwrap(),
            Some(endpoint.clone()),
            None,
        );
    assert!(processed.register_endpoint(endpoint.clone()).is_ok());
    let mut buffers = InputBuffers::new();
    let (receipt, result) = driver
        .poll_once(
            &mut manager,
            &mut crypto,
            &mut FixtureAdmission(PendingAdmission::Disabled),
            &mut processed,
            &mut buffers,
        )
        .unwrap()
        .into_parts();
    assert_eq!(
        receipt,
        DatagramPoll::Received {
            source: endpoint.source(),
            length: input.len(),
        }
    );
    assert_eq!(driver.into_io().receive_calls, 1);
    assert!(sink.calls.is_empty());
    assert_eq!(buffers.count, 32);
    assert_eq!(&buffers.input[..input.len()], &input);
    assert_eq!(manager.control(), control(1));
    assert_eq!(manager.owner.len(), 0);
    assert_eq!(manager.cached_reply(), None);
    assert!(processed.unregister_endpoint(endpoint));
    drop(processed.replace_fallback(None));
    drop(processed);
    assert_eq!(Arc::strong_count(endpoint), 1);
    Attempt {
        result: result.expect("positive receipt enters manager"),
        buffers,
        frame,
    }
}

#[test]
fn n125_real_driver_matched_and_forced_fallback_materialize_with_qpc_then_stop() {
    for (flags, selection) in [
        (1, OwnerSelection::Matched),
        (0x801, OwnerSelection::Fallback),
    ] {
        let endpoint = Arc::new(EndpointService::new(
            source(0x1234),
            MaterializingService::new(
                NonZeroU8::new(17).unwrap(),
                0x1122_3344_5566_7788,
                QpcClock::new(),
                8,
                32,
            )
            .unwrap(),
        ));
        let attempt = drive(&endpoint, flags, false);
        let error = attempt.result.err().unwrap();
        assert_eq!(error.phase, ManagerPhase::EnvelopeChecked);
        assert_eq!(error.source, endpoint.source());
        assert_eq!(error.handler, None);
        assert_eq!(
            error.cause,
            ManagerCause::Service {
                kind: ServiceKind::Dispatch,
                error: OwnedServiceError::Owner {
                    selection,
                    error: MaterializingServiceError::CallbackSelection,
                },
            }
        );
        // Envelope hash restoration and manager output survive service failure.
        assert_eq!(&attempt.buffers.output[..32], &attempt.frame);
        let mut retained = [0xee; 40];
        let observed = endpoint.service().inspect(&mut retained).unwrap();
        assert_eq!(observed.phase, MaterializationPhase::CallbackSelection);
        assert_eq!(observed.used, 32);
        assert_eq!(observed.timestamps[0], observed.timestamps[1]);
        assert_eq!(observed.bound_context, Some(0x1122_3344_5566_7788));
        assert_eq!(&retained[..32], &attempt.frame);
        assert_eq!(&retained[32..], &[0xee; 8]);
    }
}

struct ProbeClock {
    calls: Arc<AtomicUsize>,
    fail: Arc<AtomicBool>,
}
impl PacketClock for ProbeClock {
    type Error = &'static str;
    fn elapsed_micros(&mut self) -> Result<u64, Self::Error> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        if self.fail.load(Ordering::SeqCst) {
            Err("sample failed")
        } else {
            Ok(713)
        }
    }
}
fn probe(
    capacity: usize,
) -> (
    Arc<EndpointService<MaterializingService<ProbeClock>>>,
    Arc<AtomicUsize>,
    Arc<AtomicBool>,
) {
    let calls = Arc::new(AtomicUsize::new(0));
    let fail = Arc::new(AtomicBool::new(false));
    let endpoint = Arc::new(EndpointService::new(
        source(300),
        MaterializingService::new(
            NonZeroU8::new(1).unwrap(),
            29,
            ProbeClock {
                calls: calls.clone(),
                fail: fail.clone(),
            },
            capacity - 24,
            capacity,
        )
        .unwrap(),
    ));
    (endpoint, calls, fail)
}

#[test]
fn n125_driver_clock_failure_retains_copy_and_prior_timestamps() {
    let (endpoint, calls, fail) = probe(32);
    let mut initial = frame();
    assert_eq!(
        endpoint.service().consume(
            &mut endpoint.source(),
            &mut initial,
            ServiceContext {
                input: pending_input(0),
                handler: None,
                outer_metadata: None,
            },
        ),
        Err(MaterializingServiceError::CallbackSelection)
    );
    fail.store(true, Ordering::SeqCst);
    let attempt = drive(&endpoint, 1, false);
    let error = attempt.result.err().unwrap();
    assert_eq!(error.phase, ManagerPhase::EnvelopeChecked);
    assert!(matches!(
        error.cause,
        ManagerCause::Service {
            error: OwnedServiceError::Owner {
                selection: OwnerSelection::Matched,
                error: MaterializingServiceError::Clock("sample failed"),
            },
            ..
        }
    ));
    assert_eq!(calls.load(Ordering::SeqCst), 2);
    assert_eq!(&attempt.buffers.output[..32], &attempt.frame);
    let mut retained = [0; 32];
    let observed = endpoint.service().inspect(&mut retained).unwrap();
    assert_eq!(observed.phase, MaterializationPhase::ClockFailed);
    assert_eq!(observed.used, 32);
    assert_eq!(observed.timestamps, [713, 713]);
    assert_eq!(retained.as_slice(), attempt.frame);
}

#[test]
fn n125_driver_capacity_failure_preserves_initialized_packet_and_skips_clock() {
    let (endpoint, calls, _) = probe(24);
    let attempt = drive(&endpoint, 1, false);
    let error = attempt.result.err().unwrap();
    assert_eq!(error.phase, ManagerPhase::EnvelopeChecked);
    assert!(matches!(
        error.cause,
        ManagerCause::Service {
            error: OwnedServiceError::Owner {
                error: MaterializingServiceError::InvalidInput,
                ..
            },
            ..
        }
    ));
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    assert_eq!(&attempt.buffers.output[..32], &attempt.frame);
    let mut retained = [0xee; 32];
    let observed = endpoint.service().inspect(&mut retained).unwrap();
    assert_eq!(observed.phase, MaterializationPhase::Initialized);
    assert_eq!(observed.bound_context, None);
    assert_eq!(observed.used, 24);
    assert_eq!(observed.timestamps, [0, 0]);
    assert_eq!(&retained[..2], &24_u16.to_le_bytes());
    assert_eq!(&retained[24..], &[0xee; 8]);
}

#[test]
fn n125_driver_bad_envelope_never_reaches_materializer() {
    let (endpoint, calls, _) = probe(32);
    let attempt = drive(&endpoint, 1, true);
    assert!(matches!(
        attempt.result.unwrap().disposition,
        OutputDisposition::Processed {
            decision: EnvelopeDecision::Discard,
            service: None,
            ..
        }
    ));
    assert_eq!(&attempt.buffers.output[4..8], &[0; 4]);
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    let observed = endpoint.service().inspect(&mut [0; 32]).unwrap();
    assert_eq!(observed.phase, MaterializationPhase::Initialized);
    assert_eq!(observed.bound_context, None);
}

use crate::handshake::materializing_service_windows::{BoundSource, ServerCallbackB};
use dayz_transport::{
    controlled_server_state::{
        ConnectedDecision, ConnectedStop, ControlledDecision, ControlledServerState, GlobalGate,
        GlobalSlotObservation, Observation, TableSeed,
    },
    handshake_record::HandshakePeer,
    server_callback_prefix::{HostObservation, PrefixDecision, Unavailable},
};
use std::sync::Mutex;

fn n175_record(source: [u8; 8], key: u32, marker: u8) -> [u8; 24] {
    let mut r = [marker; 24];
    r[..8].copy_from_slice(&source);
    r[8..12].copy_from_slice(&key.to_le_bytes());
    r
}
fn n175_frame(flags: u16) -> Vec<u8> {
    let mut frame = vec![0; 24 + 0x105];
    let len = frame.len() as u16;
    frame[..2].copy_from_slice(&len.to_le_bytes());
    frame[2..4].copy_from_slice(&flags.to_le_bytes());
    frame[24..28].copy_from_slice(&0xccca_5e62u32.to_le_bytes());
    frame[28..32].copy_from_slice(&7u32.to_le_bytes());
    frame[24 + 0xfb..24 + 0xff].copy_from_slice(&20u32.to_le_bytes());
    frame[24 + 0x101..24 + 0x105].copy_from_slice(&19u32.to_le_bytes());
    let digest = processed_output_hash(&frame, 0);
    frame[4..8].copy_from_slice(&digest.to_le_bytes());
    frame
}
fn n175_config(
    slot: GlobalSlotObservation,
    second: bool,
    bound: bool,
    host: HostObservation,
) -> (
    Arc<EndpointService<MaterializingService<ProbeClock>>>,
    Arc<Mutex<ControlledServerState>>,
    [u8; 8],
) {
    let peer = source(0x1234);
    let mut s = HandshakePeer::from(peer).auxiliary();
    s[6..].copy_from_slice(&[0xa5, 0x5a]);
    let mut alternate = s;
    alternate[6..].copy_from_slice(&[0x11, 0x22]);
    let other = n175_record([9; 8], 50, 0x44);
    let a = [
        n175_record(s, 19, 0x10),
        n175_record(alternate, 22, 0x20),
        other,
    ]
    .concat();
    let b = [n175_record(alternate, 3, 0x30), other].concat();
    let table_b = if second {
        TableSeed::Records {
            bytes: &b,
            count: 2,
            capacity: 3,
        }
    } else {
        TableSeed::Unavailable
    };
    let state = Arc::new(Mutex::new(
        ControlledServerState::try_new_connected(
            Observation::Known(1),
            Observation::Known(7),
            TableSeed::Records {
                bytes: &a,
                count: 3,
                capacity: 4,
            },
            table_b,
            slot,
        )
        .unwrap(),
    ));
    let config = ServerCallbackB {
        host,
        source: if bound {
            BoundSource::Observed { peer, source8: s }
        } else {
            BoundSource::Unavailable
        },
        state: state.clone(),
    };
    let service = MaterializingService::new_server_callback_b(
        NonZeroU8::new(1).unwrap(),
        9,
        ProbeClock {
            calls: Arc::new(AtomicUsize::new(0)),
            fail: Arc::new(AtomicBool::new(false)),
        },
        300,
        324,
        config,
    )
    .unwrap();
    (Arc::new(EndpointService::new(peer, service)), state, s)
}
fn n175_drive(
    endpoint: &Arc<EndpointService<MaterializingService<ProbeClock>>>,
    frame: Vec<u8>,
) -> Attempt<&'static str> {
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
    let mut input = frame.clone();
    let n = frame.len();
    input.extend_from_slice(&[0x60 | ((n >> 8) as u8), n as u8]);
    let mut sink = TestReply::default();
    let mut driver = WindowsInputDriver::new(FixtureIo {
        source: endpoint.source(),
        input: &input,
        reply: &mut sink,
        receive_calls: 0,
    });
    let mut processed: OwnedProcessedServices<_, UnavailableAlternateService> =
        OwnedProcessedServices::for_initial_hook(
            ServiceOwners::new(1).unwrap(),
            Some(endpoint.clone()),
            None,
        );
    assert!(processed.register_endpoint(endpoint.clone()).is_ok());
    let mut buffers = InputBuffers::new();
    let (_, result) = driver
        .poll_once(
            &mut manager,
            &mut crypto,
            &mut FixtureAdmission(PendingAdmission::Disabled),
            &mut processed,
            &mut buffers,
        )
        .unwrap()
        .into_parts();
    Attempt {
        result: result.unwrap(),
        buffers,
        frame,
    }
}
fn n175_decision(result: Result<ManagerOutcome, AttemptError<&'static str>>) -> ConnectedDecision {
    match result.unwrap_err().cause {
        ManagerCause::Service {
            error:
                OwnedServiceError::Owner {
                    error: MaterializingServiceError::ServerPrefix(v),
                    ..
                },
            ..
        } => v,
        other => panic!("unexpected result: {other:?}"),
    }
}
#[test]
fn n175_real_driver_filters_both_and_preserves_source8_for_each_slot() {
    for slot in [
        GlobalSlotObservation::KnownNull,
        GlobalSlotObservation::KnownNonNull(Observation::Known(0)),
        GlobalSlotObservation::KnownNonNull(Observation::Known(5)),
        GlobalSlotObservation::Unavailable,
        GlobalSlotObservation::KnownNonNull(Observation::Unavailable),
    ] {
        let (ep, host, source8) = n175_config(slot, true, true, HostObservation::Present);
        let attempt = n175_drive(&ep, n175_frame(1));
        let decision = n175_decision(attempt.result);
        let stop = match slot {
            GlobalSlotObservation::Unavailable => ConnectedStop::SlotUnavailable,
            GlobalSlotObservation::KnownNonNull(Observation::Unavailable) => {
                ConnectedStop::ByteUnavailable
            }
            _ => ConnectedStop::BeforeLaterComparison,
        };
        let gate = match slot {
            GlobalSlotObservation::KnownNull
            | GlobalSlotObservation::KnownNonNull(Observation::Known(0)) => Some(GlobalGate::Zero),
            GlobalSlotObservation::KnownNonNull(Observation::Known(_)) => Some(GlobalGate::NonZero),
            _ => None,
        };
        assert!(
            matches!(decision, ConnectedDecision::Stopped { source8:s, filtered_a:1, filtered_b:Some(1), slot:Some(x), gate:g, stop:y, .. } if s==source8 && x==slot && g==gate && y==stop)
        );
        let h = host.lock().unwrap();
        assert_eq!(h.records().unwrap().len(), 1);
        assert_eq!(h.records_b().unwrap().len(), 1);
        assert_eq!(attempt.buffers.count, attempt.frame.len() as u64);
    }
}
#[test]
fn n175_missing_second_table_keeps_first_filter() {
    let (ep, host, source8) = n175_config(
        GlobalSlotObservation::KnownNull,
        false,
        true,
        HostObservation::Present,
    );
    let d = n175_decision(n175_drive(&ep, n175_frame(1)).result);
    assert!(
        matches!(d,ConnectedDecision::Stopped { source8:s,filtered_a:1,filtered_b:None,slot:None,stop:ConnectedStop::SecondTableUnavailable,.. } if s==source8)
    );
    assert_eq!(host.lock().unwrap().records().unwrap().len(), 1);
}
#[test]
fn n175_source_unavailable_precedes_second_flag_and_host_busy() {
    let (ep, host, _) = n175_config(
        GlobalSlotObservation::KnownNull,
        true,
        false,
        HostObservation::Present,
    );
    let guard = host.lock().unwrap();
    let d = n175_decision(n175_drive(&ep, n175_frame(3)).result);
    assert!(matches!(
        d,
        ConnectedDecision::Earlier(ControlledDecision::Prefix(PrefixDecision::Unavailable(
            Unavailable::Source8 { .. }
        )))
    ));
    assert_eq!(guard.records().unwrap().len(), 3);
}
#[test]
fn n175_excluded_and_bad_envelope_do_not_access_host() {
    let (ep, host, _) = n175_config(
        GlobalSlotObservation::KnownNull,
        true,
        true,
        HostObservation::Present,
    );
    let guard = host.lock().unwrap();
    let d = n175_decision(n175_drive(&ep, n175_frame(0)).result);
    assert!(matches!(
        d,
        ConnectedDecision::Earlier(ControlledDecision::Prefix(PrefixDecision::Excluded { .. }))
    ));
    let mut bad = n175_frame(1);
    bad[24] ^= 1;
    let a = n175_drive(&ep, bad);
    assert!(a.result.is_ok());
    assert_eq!(guard.records().unwrap().len(), 3);
}

#[test]
fn n175_busy_and_unavailable_host_remain_explicit() {
    let (ep, host, _) = n175_config(
        GlobalSlotObservation::KnownNull,
        true,
        true,
        HostObservation::Present,
    );
    let held = host.lock().unwrap();
    let err = n175_drive(&ep, n175_frame(1)).result.unwrap_err();
    assert!(matches!(
        err.cause,
        ManagerCause::Service {
            error: OwnedServiceError::Owner {
                error: MaterializingServiceError::HostBusy,
                ..
            },
            ..
        }
    ));
    assert_eq!(held.records().unwrap().len(), 3);
    drop(held);
    let (ep, host, _) = n175_config(
        GlobalSlotObservation::KnownNull,
        true,
        true,
        HostObservation::Unavailable,
    );
    let held = host.lock().unwrap();
    let d = n175_decision(n175_drive(&ep, n175_frame(1)).result);
    assert!(matches!(
        d,
        ConnectedDecision::Earlier(ControlledDecision::Prefix(PrefixDecision::Unavailable(
            Unavailable::Host
        )))
    ));
    assert_eq!(held.records().unwrap().len(), 3);
}
#[test]
fn n175_clock_failure_preserves_packet_and_skips_host() {
    let (base, host, source8) = n175_config(
        GlobalSlotObservation::KnownNull,
        true,
        true,
        HostObservation::Present,
    );
    let config = ServerCallbackB {
        host: HostObservation::Present,
        source: BoundSource::Observed {
            peer: base.source(),
            source8,
        },
        state: host.clone(),
    };
    let ep = Arc::new(EndpointService::new(
        base.source(),
        MaterializingService::new_server_callback_b(
            NonZeroU8::new(1).unwrap(),
            9,
            ProbeClock {
                calls: Arc::new(AtomicUsize::new(0)),
                fail: Arc::new(AtomicBool::new(true)),
            },
            300,
            324,
            config,
        )
        .unwrap(),
    ));
    let held = host.lock().unwrap();
    let attempt = n175_drive(&ep, n175_frame(1));
    assert!(matches!(
        attempt.result.unwrap_err().cause,
        ManagerCause::Service {
            error: OwnedServiceError::Owner {
                error: MaterializingServiceError::Clock("sample failed"),
                ..
            },
            ..
        }
    ));
    assert_eq!(held.records().unwrap().len(), 3);
    let mut out = [0; 324];
    let observed = ep.service().inspect(&mut out).unwrap();
    assert_eq!(observed.phase, MaterializationPhase::ClockFailed);
    assert_eq!(observed.used, attempt.frame.len());
    assert_eq!(&out[..observed.used], &attempt.frame);
}
#[test]
fn n175_forced_fallback_and_source_mismatch() {
    let (ep, host, _) = n175_config(
        GlobalSlotObservation::KnownNull,
        true,
        true,
        HostObservation::Present,
    );
    let result = n175_drive(&ep, n175_frame(0x801)).result.unwrap_err();
    assert!(matches!(
        result.cause,
        ManagerCause::Service {
            error: OwnedServiceError::Owner {
                selection: OwnerSelection::Fallback,
                error: MaterializingServiceError::ServerPrefix(ConnectedDecision::Stopped { .. }),
                ..
            },
            ..
        }
    ));
    assert_eq!(host.lock().unwrap().records().unwrap().len(), 1);
    let (base, host, mut source8) = n175_config(
        GlobalSlotObservation::KnownNull,
        true,
        true,
        HostObservation::Present,
    );
    source8[0] ^= 1;
    let config = ServerCallbackB {
        host: HostObservation::Present,
        source: BoundSource::Observed {
            peer: base.source(),
            source8,
        },
        state: host.clone(),
    };
    let ep = Arc::new(EndpointService::new(
        base.source(),
        MaterializingService::new_server_callback_b(
            NonZeroU8::new(1).unwrap(),
            9,
            ProbeClock {
                calls: Arc::new(AtomicUsize::new(0)),
                fail: Arc::new(AtomicBool::new(false)),
            },
            300,
            324,
            config,
        )
        .unwrap(),
    ));
    assert!(matches!(
        n175_decision(n175_drive(&ep, n175_frame(1)).result),
        ConnectedDecision::Earlier(ControlledDecision::Prefix(PrefixDecision::Unavailable(
            Unavailable::Source8 { .. }
        )))
    ));
    assert_eq!(host.lock().unwrap().records().unwrap().len(), 3);
}

#[test]
fn n175_poisoned_host_is_not_touched_by_early_exclusion() {
    let (ep, host, _) = n175_config(
        GlobalSlotObservation::KnownNull,
        true,
        true,
        HostObservation::Present,
    );
    let _ = std::panic::catch_unwind(|| {
        let _held = host.lock().unwrap();
        panic!("poison fixture");
    });
    let d = n175_decision(n175_drive(&ep, n175_frame(0)).result);
    assert!(matches!(
        d,
        ConnectedDecision::Earlier(ControlledDecision::Prefix(PrefixDecision::Excluded { .. }))
    ));
    let e = n175_drive(&ep, n175_frame(1)).result.unwrap_err();
    assert!(matches!(
        e.cause,
        ManagerCause::Service {
            error: OwnedServiceError::Owner {
                error: MaterializingServiceError::HostPoisoned,
                ..
            },
            ..
        }
    ));
    assert_eq!(
        host.lock()
            .err()
            .unwrap()
            .into_inner()
            .records()
            .unwrap()
            .len(),
        3
    );
}
#[test]
fn n175_absent_host_short_circuits_source_and_busy_host() {
    let (ep, host, _) = n175_config(
        GlobalSlotObservation::KnownNull,
        true,
        false,
        HostObservation::Absent,
    );
    let guard = host.lock().unwrap();
    let d = n175_decision(n175_drive(&ep, n175_frame(1)).result);
    assert!(matches!(
        d,
        ConnectedDecision::Earlier(ControlledDecision::Prefix(PrefixDecision::Excluded {
            raw_return: 14,
            ..
        }))
    ));
    assert_eq!(guard.records().unwrap().len(), 3);
}

#[test]
fn n175_r1_shared_host_two_driver_endpoints_observe_mutations() {
    let first_peer = source(0x1234);
    let first_source = HandshakePeer::from(first_peer).auxiliary();
    let second_peer = source(0x4321);
    let second_source = HandshakePeer::from(second_peer).auxiliary();
    let other = n175_record([9; 8], 50, 0x44);
    let records = [
        n175_record(first_source, 19, 0x10),
        n175_record(second_source, 19, 0x20),
        other,
    ]
    .concat();
    let host = Arc::new(Mutex::new(
        ControlledServerState::try_new_connected(
            Observation::Known(1),
            Observation::Known(7),
            TableSeed::Records {
                bytes: &records,
                count: 3,
                capacity: 4,
            },
            TableSeed::Records {
                bytes: &records,
                count: 3,
                capacity: 4,
            },
            GlobalSlotObservation::KnownNull,
        )
        .unwrap(),
    ));
    let first = Arc::new(EndpointService::new(
        first_peer,
        MaterializingService::new_server_callback_b(
            NonZeroU8::new(1).unwrap(),
            9,
            ProbeClock {
                calls: Arc::new(AtomicUsize::new(0)),
                fail: Arc::new(AtomicBool::new(false)),
            },
            300,
            324,
            ServerCallbackB {
                host: HostObservation::Present,
                source: BoundSource::Observed {
                    peer: first_peer,
                    source8: first_source,
                },
                state: host.clone(),
            },
        )
        .unwrap(),
    ));
    let second = Arc::new(EndpointService::new(
        second_peer,
        MaterializingService::new_server_callback_b(
            NonZeroU8::new(1).unwrap(),
            9,
            ProbeClock {
                calls: Arc::new(AtomicUsize::new(0)),
                fail: Arc::new(AtomicBool::new(false)),
            },
            300,
            324,
            ServerCallbackB {
                host: HostObservation::Present,
                source: BoundSource::Observed {
                    peer: second_peer,
                    source8: second_source,
                },
                state: host.clone(),
            },
        )
        .unwrap(),
    ));
    let first_decision = n175_decision(n175_drive(&first, n175_frame(1)).result);
    assert!(matches!(
        first_decision,
        ConnectedDecision::Stopped {
            filtered_a: 0,
            filtered_b: Some(1),
            ..
        }
    ));
    let before = {
        let h = host.lock().unwrap();
        (
            h.records().unwrap().to_vec(),
            h.records_b().unwrap().to_vec(),
        )
    };
    assert_eq!(before.0.len(), 2);
    assert_eq!(before.1.len(), 2);
    let second_decision = n175_decision(n175_drive(&second, n175_frame(1)).result);
    assert!(matches!(
        second_decision,
        ConnectedDecision::Stopped {
            filtered_a: 0,
            filtered_b: Some(1),
            ..
        }
    ));
    let h = host.lock().unwrap();
    assert_eq!(h.records().unwrap().len(), 1);
    assert_eq!(h.records_b().unwrap().len(), 1);
    assert_eq!(h.records().unwrap()[0], before.0[1]);
    assert_eq!(h.records_b().unwrap()[0], before.1[1]);
}

#[test]
fn n175_r1_bound_peer_mismatch_fails_before_host_mutation() {
    let (base, host, _) = n175_config(
        GlobalSlotObservation::KnownNull,
        true,
        true,
        HostObservation::Present,
    );
    let bound_peer = source(0x4321);
    let bound_source = HandshakePeer::from(bound_peer).auxiliary();
    let endpoint = Arc::new(EndpointService::new(
        base.source(),
        MaterializingService::new_server_callback_b(
            NonZeroU8::new(1).unwrap(),
            9,
            ProbeClock {
                calls: Arc::new(AtomicUsize::new(0)),
                fail: Arc::new(AtomicBool::new(false)),
            },
            300,
            324,
            ServerCallbackB {
                host: HostObservation::Present,
                source: BoundSource::Observed {
                    peer: bound_peer,
                    source8: bound_source,
                },
                state: host.clone(),
            },
        )
        .unwrap(),
    ));
    let before = {
        let h = host.lock().unwrap();
        (
            h.records().unwrap().to_vec(),
            h.records_b().unwrap().to_vec(),
        )
    };
    assert!(matches!(
        n175_decision(n175_drive(&endpoint, n175_frame(1)).result),
        ConnectedDecision::Earlier(ControlledDecision::Prefix(PrefixDecision::Unavailable(
            Unavailable::Source8 { .. }
        )))
    ));
    let h = host.lock().unwrap();
    assert_eq!(h.records().unwrap(), before.0);
    assert_eq!(h.records_b().unwrap(), before.1);
}
