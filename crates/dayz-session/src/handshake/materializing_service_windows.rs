//! Selected nonzero-profile owner, stopping at the unresolved callback boundary.
//! Serialized storage and context are Rust policy, not a native pool or identity.
use super::{manager_windows::ServiceContext, service_windows::ServiceOwner};
use dayz_transport::packet_materialization::{
    MaterializeError, PacketBuffer, PacketClock, PacketCreateError,
};
use dayz_transport::{
    controlled_server_state::{
        ConnectedDecision, ControlledDecision, ControlledServerState, connected_server_prefix,
    },
    handshake_record::HandshakePeer,
    server_callback_prefix::{
        HostObservation, MessageObservation, PrefixDecision, RecognizedId, SourceObservation,
        Unavailable, server_callback_prefix,
    },
};
use std::{
    net::SocketAddr,
    num::NonZeroU8,
    sync::{Arc, Mutex, TryLockError},
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MaterializationPhase {
    Initialized,
    ClockFailed,
    CallbackSelection,
    ServerPrefix,
}

#[derive(Debug, PartialEq, Eq)]
pub enum MaterializingServiceError<E> {
    Poisoned,
    InvalidInput,
    Clock(E),
    CallbackSelection,
    Busy,
    HostBusy,
    HostPoisoned,
    ServerPrefix(ConnectedDecision),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InspectionError {
    Poisoned,
    Busy,
    OutputTooSmall { required: usize },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MaterializationInspection {
    pub used: usize,
    pub timestamps: [u64; 2],
    pub phase: MaterializationPhase,
    pub bound_context: Option<u64>,
}

struct State<C> {
    packet: PacketBuffer,
    clock: C,
    phase: MaterializationPhase,
    bound_context: Option<u64>,
}

#[derive(Clone, Copy)]
pub enum BoundSource {
    Unavailable,
    Observed {
        peer: SocketAddr,
        source8: [u8; 8],
    },
}
pub struct ServerCallbackB {
    pub host: HostObservation,
    pub source: BoundSource,
    pub state: Arc<Mutex<ControlledServerState>>,
}

/// Holds one bounded packet under a serialized Rust owner. The token is opaque
/// caller data, not a native pointer, peer identity or authenticated capability.
pub struct MaterializingService<C: PacketClock> {
    profile: NonZeroU8,
    provider_context: u64,
    state: Mutex<State<C>>,
    server_b: Option<ServerCallbackB>,
}
impl<C: PacketClock> MaterializingService<C> {
    pub fn new(
        profile: NonZeroU8,
        provider_context: u64,
        clock: C,
        requested_count: usize,
        max_capacity: usize,
    ) -> Result<Self, PacketCreateError> {
        Ok(Self {
            profile,
            provider_context,
            server_b: None,
            state: Mutex::new(State {
                packet: PacketBuffer::try_new(requested_count, max_capacity)?,
                clock,
                phase: MaterializationPhase::Initialized,
                bound_context: None,
            }),
        })
    }
    pub fn new_server_callback_b(
        profile: NonZeroU8,
        provider_context: u64,
        clock: C,
        requested_count: usize,
        max_capacity: usize,
        config: ServerCallbackB,
    ) -> Result<Self, PacketCreateError> {
        let mut service = Self::new(
            profile,
            provider_context,
            clock,
            requested_count,
            max_capacity,
        )?;
        service.server_b = Some(config);
        Ok(service)
    }
    pub fn profile(&self) -> NonZeroU8 {
        self.profile
    }
    /// Copy the used prefix into caller storage; shortage never alters output.
    pub fn inspect(&self, output: &mut [u8]) -> Result<MaterializationInspection, InspectionError> {
        let state = if self.server_b.is_some() {
            self.state.try_lock().map_err(|e| match e {
                TryLockError::WouldBlock => InspectionError::Busy,
                TryLockError::Poisoned(_) => InspectionError::Poisoned,
            })?
        } else {
            self.state.lock().map_err(|_| InspectionError::Poisoned)?
        };
        let used = state.packet.used();
        if output.len() < used {
            return Err(InspectionError::OutputTooSmall { required: used });
        }
        output[..used].copy_from_slice(state.packet.bytes());
        Ok(MaterializationInspection {
            used,
            timestamps: state.packet.timestamps(),
            phase: state.phase,
            bound_context: state.bound_context,
        })
    }
}
impl<C: PacketClock> ServiceOwner for MaterializingService<C> {
    type Error = MaterializingServiceError<C::Error>;
    fn consume(
        &self,
        source: &mut SocketAddr,
        bytes: &mut [u8],
        _context: ServiceContext,
    ) -> Result<(), Self::Error> {
        let mut state = if self.server_b.is_some() {
            self.state.try_lock().map_err(|e| match e {
                TryLockError::WouldBlock => MaterializingServiceError::Busy,
                TryLockError::Poisoned(_) => MaterializingServiceError::Poisoned,
            })?
        } else {
            self.state
                .lock()
                .map_err(|_| MaterializingServiceError::Poisoned)?
        };
        if bytes.len() < 24 {
            return Err(MaterializingServiceError::InvalidInput);
        }
        let count = usize::from(u16::from_le_bytes([bytes[0], bytes[1]]));
        if count < 24 || count > bytes.len() || count > state.packet.capacity() {
            return Err(MaterializingServiceError::InvalidInput);
        }
        state.bound_context = Some(self.provider_context);
        let State { packet, clock, .. } = &mut *state;
        match packet.materialize(bytes, clock) {
            Ok(()) => {
                state.phase = MaterializationPhase::CallbackSelection;
                let Some(config) = &self.server_b else {
                    return Err(MaterializingServiceError::CallbackSelection);
                };
                // Stop on host/message/length/first-flag guards before even
                // validating the bound source. The second flag remains later.
                let early = server_callback_prefix(
                    config.host,
                    MessageObservation::Packet(&state.packet),
                    SourceObservation::Unavailable,
                );
                if !matches!(
                    early,
                    PrefixDecision::Unavailable(Unavailable::Source8 { .. })
                ) {
                    state.phase = MaterializationPhase::ServerPrefix;
                    return Err(MaterializingServiceError::ServerPrefix(
                        ConnectedDecision::Earlier(ControlledDecision::Prefix(early)),
                    ));
                }
                let source_observation = match config.source {
                    BoundSource::Observed { peer, source8 }
                        if peer.is_ipv4() && peer == *source
                            && source8[..6] == HandshakePeer::from(peer).auxiliary()[..6] =>
                    {
                        SourceObservation::Observed(source8)
                    }
                    _ => SourceObservation::Unavailable,
                };
                let prefix = server_callback_prefix(
                    config.host,
                    MessageObservation::Packet(&state.packet),
                    source_observation,
                );
                if !matches!(
                    prefix,
                    PrefixDecision::RecognizedUnresolved {
                        branch: RecognizedId::Idccca5e62,
                        ..
                    }
                ) {
                    let earlier = if matches!(prefix, PrefixDecision::RecognizedUnresolved { .. }) {
                        ControlledDecision::OtherBranch(prefix)
                    } else {
                        ControlledDecision::Prefix(prefix)
                    };
                    state.phase = MaterializationPhase::ServerPrefix;
                    return Err(MaterializingServiceError::ServerPrefix(
                        ConnectedDecision::Earlier(earlier),
                    ));
                }
                let mut host = config.state.try_lock().map_err(|e| match e {
                    TryLockError::WouldBlock => MaterializingServiceError::HostBusy,
                    TryLockError::Poisoned(_) => MaterializingServiceError::HostPoisoned,
                })?;
                let decision = connected_server_prefix(
                    &mut host,
                    config.host,
                    MessageObservation::Packet(&state.packet),
                    source_observation,
                );
                state.phase = MaterializationPhase::ServerPrefix;
                Err(MaterializingServiceError::ServerPrefix(decision))
            }
            Err(MaterializeError::Clock(error)) => {
                state.phase = MaterializationPhase::ClockFailed;
                Err(MaterializingServiceError::Clock(error))
            }
            // These bounds were checked while holding the same exclusive guard.
            Err(MaterializeError::ShortSource | MaterializeError::InvalidDeclaredCount) => {
                Err(MaterializingServiceError::InvalidInput)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::handshake::{
        InputContinuation, InputOutcome, OwnedReceiveOutcome, PendingDispatchOutcome,
    };
    use dayz_transport::local_receive::{LocalReceiveOutcome, LocalReceivePath};
    use std::{
        panic::{AssertUnwindSafe, catch_unwind},
        sync::{
            Arc,
            atomic::{AtomicBool, AtomicUsize, Ordering},
        },
    };

    struct Clock {
        calls: Arc<AtomicUsize>,
        fail: Arc<AtomicBool>,
    }
    impl PacketClock for Clock {
        type Error = &'static str;
        fn elapsed_micros(&mut self) -> Result<u64, Self::Error> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            if self.fail.load(Ordering::SeqCst) {
                Err("clock")
            } else {
                Ok(17)
            }
        }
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
    fn source() -> SocketAddr {
        SocketAddr::new([127, 0, 0, 1].into(), 1234)
    }
    fn packet(length: usize, declared: u16, byte: u8) -> Vec<u8> {
        let mut bytes = vec![byte; length];
        bytes[..2].copy_from_slice(&declared.to_le_bytes());
        bytes
    }
    fn service(
        calls: &Arc<AtomicUsize>,
        fail: &Arc<AtomicBool>,
        token: u64,
    ) -> MaterializingService<Clock> {
        MaterializingService::new(
            NonZeroU8::new(1).unwrap(),
            token,
            Clock {
                calls: calls.clone(),
                fail: fail.clone(),
            },
            8,
            32,
        )
        .unwrap()
    }
    #[test]
    fn invalid_inputs_leave_state_input_and_clock_unchanged() {
        let calls = Arc::new(AtomicUsize::new(0));
        let fail = Arc::new(AtomicBool::new(false));
        let service = service(&calls, &fail, 0x1234);
        let mut before = [0; 32];
        let initial = service.inspect(&mut before).unwrap();
        assert_eq!(initial.phase, MaterializationPhase::Initialized);
        assert_eq!(initial.bound_context, None);
        for mut input in [
            vec![3; 23],
            packet(24, 23, 3),
            packet(24, 25, 3),
            packet(33, 33, 3),
        ] {
            let original = input.clone();
            let mut peer = source();
            assert_eq!(
                service.consume(&mut peer, &mut input, context()),
                Err(MaterializingServiceError::InvalidInput)
            );
            assert_eq!(input, original);
            assert_eq!(peer, source());
            let mut actual = [0; 32];
            assert_eq!(service.inspect(&mut actual).unwrap(), initial);
            assert_eq!(actual, before);
        }
        assert_eq!(calls.load(Ordering::SeqCst), 0);
        assert!(matches!(
            MaterializingService::new(NonZeroU8::new(1).unwrap(), 0, Clock { calls, fail }, 9, 32),
            Err(PacketCreateError::CapacityLimit)
        ));
    }
    #[test]
    fn materialization_reuses_storage_preserves_tail_and_inspection_bounds() {
        let calls = Arc::new(AtomicUsize::new(0));
        let fail = Arc::new(AtomicBool::new(false));
        let service = service(&calls, &fail, 0xfedc);
        let pointer = service.state.lock().unwrap().packet.storage().as_ptr();
        let mut input = packet(32, 24, 9);
        let original = input.clone();
        let mut peer = source();
        assert_eq!(
            service.consume(&mut peer, &mut input, context()),
            Err(MaterializingServiceError::CallbackSelection)
        );
        assert_eq!(input, original);
        assert_eq!(peer, source());
        let mut short = [0x77; 23];
        assert_eq!(
            service.inspect(&mut short),
            Err(InspectionError::OutputTooSmall { required: 24 })
        );
        assert_eq!(short, [0x77; 23]);
        let mut output = [0xee; 32];
        let view = service.inspect(&mut output).unwrap();
        assert_eq!(&output[..24], &original[..24]);
        assert_eq!(&output[24..], &[0xee; 8]);
        assert_eq!(
            view,
            MaterializationInspection {
                used: 24,
                timestamps: [17, 17],
                phase: MaterializationPhase::CallbackSelection,
                bound_context: Some(0xfedc)
            }
        );
        let mut longer = packet(32, 32, 4);
        assert_eq!(
            service.consume(&mut peer, &mut longer, context()),
            Err(MaterializingServiceError::CallbackSelection)
        );
        assert_eq!(
            service.state.lock().unwrap().packet.storage().as_ptr(),
            pointer
        );
        assert_eq!(calls.load(Ordering::SeqCst), 2);
    }
    #[test]
    fn clock_error_publishes_copy_and_context_then_recovers() {
        let calls = Arc::new(AtomicUsize::new(0));
        let fail = Arc::new(AtomicBool::new(false));
        let service = service(&calls, &fail, 99);
        let mut peer = source();
        let mut first = packet(24, 24, 1);
        assert_eq!(
            service.consume(&mut peer, &mut first, context()),
            Err(MaterializingServiceError::CallbackSelection)
        );
        fail.store(true, Ordering::SeqCst);
        let mut next = packet(32, 32, 2);
        let original = next.clone();
        assert_eq!(
            service.consume(&mut peer, &mut next, context()),
            Err(MaterializingServiceError::Clock("clock"))
        );
        let mut out = [0; 32];
        let snapshot = service.inspect(&mut out).unwrap();
        assert_eq!(out.as_slice(), original);
        assert_eq!(
            snapshot,
            MaterializationInspection {
                used: 32,
                timestamps: [17, 17],
                phase: MaterializationPhase::ClockFailed,
                bound_context: Some(99)
            }
        );
        fail.store(false, Ordering::SeqCst);
        assert_eq!(
            service.consume(&mut peer, &mut first, context()),
            Err(MaterializingServiceError::CallbackSelection)
        );
        assert_eq!(
            service.inspect(&mut out).unwrap().phase,
            MaterializationPhase::CallbackSelection
        );
        assert_eq!(calls.load(Ordering::SeqCst), 3);
    }
    #[test]
    fn poisoned_state_fails_closed_for_inspection_and_input() {
        let calls = Arc::new(AtomicUsize::new(0));
        let fail = Arc::new(AtomicBool::new(false));
        let service = service(&calls, &fail, 3);
        let _ = catch_unwind(AssertUnwindSafe(|| {
            let _guard = service.state.lock().unwrap();
            panic!("poison fixture");
        }));
        let mut out = [0x33; 32];
        assert_eq!(service.inspect(&mut out), Err(InspectionError::Poisoned));
        assert_eq!(out, [0x33; 32]);
        let mut input = packet(24, 24, 9);
        let before = input.clone();
        let mut peer = source();
        assert_eq!(
            service.consume(&mut peer, &mut input, context()),
            Err(MaterializingServiceError::Poisoned)
        );
        assert_eq!(input, before);
        assert_eq!(calls.load(Ordering::SeqCst), 0);
    }
    #[test]
    fn n175_configured_packet_and_inspection_are_nonblocking() {
        use dayz_transport::controlled_server_state::{
            ControlledServerState, GlobalSlotObservation, Observation, TableSeed,
        };
        use dayz_transport::server_callback_prefix::HostObservation;
        let host = Arc::new(Mutex::new(
            ControlledServerState::try_new_connected(
                Observation::Unavailable,
                Observation::Unavailable,
                TableSeed::Unavailable,
                TableSeed::Unavailable,
                GlobalSlotObservation::Unavailable,
            )
            .unwrap(),
        ));
        let service = MaterializingService::new_server_callback_b(
            NonZeroU8::new(1).unwrap(),
            0,
            Clock {
                calls: Arc::new(AtomicUsize::new(0)),
                fail: Arc::new(AtomicBool::new(false)),
            },
            8,
            32,
            ServerCallbackB {
                host: HostObservation::Absent,
                source: BoundSource::Unavailable,
                state: host,
            },
        )
        .unwrap();
        let held = service.state.lock().unwrap();
        assert!(matches!(
            service.inspect(&mut [0; 32]),
            Err(InspectionError::Busy)
        ));
        let mut source = SocketAddr::new([127, 0, 0, 1].into(), 1);
        let mut data = [0u8; 24];
        assert!(matches!(
            service.consume(&mut source, &mut data, context()),
            Err(MaterializingServiceError::Busy)
        ));
        drop(held);
    }

    fn configured<C: PacketClock>(clock: C) -> MaterializingService<C> {
        use dayz_transport::controlled_server_state::{
            GlobalSlotObservation, Observation, TableSeed,
        };
        let host = ControlledServerState::try_new_connected(
            Observation::Unavailable,
            Observation::Unavailable,
            TableSeed::Unavailable,
            TableSeed::Unavailable,
            GlobalSlotObservation::Unavailable,
        )
        .unwrap();
        MaterializingService::new_server_callback_b(
            NonZeroU8::new(1).unwrap(),
            42,
            clock,
            8,
            32,
            ServerCallbackB {
                host: HostObservation::Absent,
                source: BoundSource::Unavailable,
                state: Arc::new(Mutex::new(host)),
            },
        )
        .unwrap()
    }

    struct ReentrantClock {
        owner: std::sync::Weak<MaterializingService<ReentrantClock>>,
        checks: Arc<AtomicUsize>,
    }
    impl PacketClock for ReentrantClock {
        type Error = &'static str;
        fn elapsed_micros(&mut self) -> Result<u64, Self::Error> {
            let owner = self.owner.upgrade().unwrap();
            assert_eq!(owner.inspect(&mut [0; 32]), Err(InspectionError::Busy));
            let mut input = packet(24, 24, 0);
            assert_eq!(
                owner.consume(&mut source(), &mut input, context()),
                Err(MaterializingServiceError::Busy)
            );
            self.checks.fetch_add(1, Ordering::SeqCst);
            Ok(123)
        }
    }
    #[test]
    fn n175_r1_clock_reentry_is_busy_and_outer_operation_completes() {
        let checks = Arc::new(AtomicUsize::new(0));
        let service = Arc::new_cyclic(|owner| {
            configured(ReentrantClock {
                owner: owner.clone(),
                checks: checks.clone(),
            })
        });
        let mut input = packet(32, 32, 0);
        let original = input.clone();
        assert!(matches!(
            service.consume(&mut source(), &mut input, context()),
            Err(MaterializingServiceError::ServerPrefix(_))
        ));
        assert_eq!(checks.load(Ordering::SeqCst), 1);
        let mut output = [0; 32];
        let view = service.inspect(&mut output).unwrap();
        assert_eq!(output.as_slice(), original);
        assert_eq!(view.timestamps, [123, 123]);
        assert_eq!(view.phase, MaterializationPhase::ServerPrefix);
        assert_eq!(view.bound_context, Some(42));
    }
    #[test]
    fn n175_r1_configured_packet_poison_is_typed_for_consume_and_inspect() {
        let calls = Arc::new(AtomicUsize::new(0));
        let service = configured(Clock {
            calls: calls.clone(),
            fail: Arc::new(AtomicBool::new(false)),
        });
        let _ = catch_unwind(AssertUnwindSafe(|| {
            let _held = service.state.lock().unwrap();
            panic!("poison fixture");
        }));
        let mut output = [0x33; 32];
        assert_eq!(service.inspect(&mut output), Err(InspectionError::Poisoned));
        assert_eq!(output, [0x33; 32]);
        let mut input = packet(24, 24, 9);
        let before = input.clone();
        assert_eq!(
            service.consume(&mut source(), &mut input, context()),
            Err(MaterializingServiceError::Poisoned)
        );
        assert_eq!(input, before);
        assert_eq!(calls.load(Ordering::SeqCst), 0);
    }
}
