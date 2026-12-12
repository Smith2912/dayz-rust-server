use super::*;
use crate::handshake::{
    InputContinuation, InputOutcome, OwnedReceiveOutcome, PendingDispatchOutcome,
};
use dayz_transport::{
    local_receive::{LocalReceiveOutcome, LocalReceivePath},
    matched_prefix::{PrefixEffect, PrefixSeed},
};
use std::{
    panic::{AssertUnwindSafe, catch_unwind},
    sync::{
        Arc, Weak,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
};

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
fn source() -> SocketAddrV4 {
    SocketAddrV4::new([10, 2, 3, 4].into(), 1234)
}
fn frame(field: u32, flags: u16) -> [u8; 32] {
    let mut bytes = [0x35; 32];
    bytes[..2].copy_from_slice(&32_u16.to_le_bytes());
    bytes[2..4].copy_from_slice(&flags.to_le_bytes());
    bytes[8..12].copy_from_slice(&field.to_le_bytes());
    bytes
}
fn config(policy: PacketReturnPolicy, marker: Option<u8>) -> MatchedOwnerConfig {
    MatchedOwnerConfig {
        provider_context: 0x8877_6655_4433_2211,
        requested_count: 8,
        max_capacity: 32,
        marker_observation: marker,
        return_policy: policy,
    }
}
fn seed(words: &[u32]) -> PrefixSeed<'_> {
    PrefixSeed {
        threshold: 1,
        window_low: 0,
        window_high: 32,
        window: words,
        counter_a: 1,
        counter_b: 1,
        tracking_limit: 1,
        ring_head: 0,
        ring_tail: 0,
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
            Err("clock")
        } else {
            Ok(0x2_0000_0011)
        }
    }
}
type Probe = (MatchedOwner<ProbeClock>, Arc<AtomicUsize>, Arc<AtomicBool>);
fn make_owner(prefix: MatchedPrefix, policy: PacketReturnPolicy, marker: Option<u8>) -> Probe {
    let calls = Arc::new(AtomicUsize::new(0));
    let fail = Arc::new(AtomicBool::new(false));
    let owner = MatchedOwner::new(
        config(policy, marker),
        prefix,
        ProbeClock {
            calls: calls.clone(),
            fail: fail.clone(),
        },
    )
    .unwrap();
    (owner, calls, fail)
}

#[test]
fn n127_owner_validation_retains_populated_state_and_inspection_bounds() {
    let (owner, calls, _) = make_owner(
        MatchedPrefix::observed_initial().unwrap(),
        PacketReturnPolicy::ResetOwnedBuffer,
        None,
    );
    let mut peer = source();
    let mut good = frame(1, 1);
    assert_eq!(
        owner.consume(&mut peer, &mut good, context()),
        Err(MatchedOwnerError::CallbackSelection)
    );
    let mut previous = [0; 32];
    let before = owner.inspect(&mut previous).unwrap();
    for (physical, declared) in [(23, 23_u16), (24, 0), (24, 23), (24, 32), (33, 33)] {
        let mut input = vec![0x89; physical];
        input[..2].copy_from_slice(&declared.to_le_bytes());
        let original = input.clone();
        assert_eq!(
            owner.consume(&mut peer, &mut input, context()),
            Err(MatchedOwnerError::InvalidInput)
        );
        let mut after = [0; 32];
        assert_eq!(owner.inspect(&mut after).unwrap(), before);
        assert_eq!(after, previous);
        assert_eq!(input, original);
        assert_eq!(peer, source());
    }
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    let mut short = [0xee; 31];
    assert_eq!(
        owner.inspect(&mut short),
        Err(MatchedInspectionError::OutputTooSmall { required: 32 })
    );
    assert_eq!(short, [0xee; 31]);
    assert_eq!(
        owner.inspect_slot(1024),
        Err(MatchedInspectionError::InvalidSlot)
    );
}

#[test]
fn n127_owner_clock_failure_precedes_state_and_real_return_reuses_buffer() {
    let (owner, calls, fail) = make_owner(
        MatchedPrefix::observed_initial().unwrap(),
        PacketReturnPolicy::ResetOwnedBuffer,
        None,
    );
    let pointer = owner.state.try_lock().unwrap().packet.storage().as_ptr();
    let mut peer = source();
    assert_eq!(
        owner.consume(&mut peer, &mut frame(1, 1), context()),
        Err(MatchedOwnerError::CallbackSelection)
    );
    fail.store(true, Ordering::SeqCst);
    let mut bytes = frame(0, 0x8000);
    let original = bytes;
    assert_eq!(
        owner.consume(&mut peer, &mut bytes, context()),
        Err(MatchedOwnerError::Clock("clock"))
    );
    let mut retained = [0; 32];
    let observation = owner.inspect(&mut retained).unwrap();
    assert_eq!(observation.phase, MatchedPhase::ClockFailed);
    assert_eq!(observation.used, 32);
    assert_eq!(observation.timestamps, [0x2_0000_0011; 2]);
    assert_eq!(observation.prefix_outcome, None);
    assert!(observation.bound_context.is_some());
    assert_eq!(retained, original);
    assert_eq!(observation.ring, [None; 8]);
    fail.store(false, Ordering::SeqCst);
    assert_eq!(owner.consume(&mut peer, &mut bytes, context()), Ok(()));
    retained.fill(0xee);
    let observation = owner.inspect(&mut retained).unwrap();
    assert_eq!(observation.phase, MatchedPhase::EarlyReturned);
    assert_eq!(observation.used, 24);
    assert_eq!(observation.timestamps, [0, 0]);
    assert_eq!(observation.bound_context, None);
    assert_eq!(
        observation.prefix_outcome,
        Some(PrefixOutcome::ReturnRequired(PrefixEffect::None))
    );
    let mut reset = [0; 24];
    reset[..2].copy_from_slice(&24_u16.to_le_bytes());
    reset[12..16].copy_from_slice(&1_u32.to_le_bytes());
    assert_eq!(&retained[..24], &reset);
    assert_eq!(&retained[24..], &[0xee; 8]);
    assert_eq!(bytes, original);
    assert_eq!(peer, source());
    assert_eq!(
        owner.state.try_lock().unwrap().packet.storage().as_ptr(),
        pointer
    );
    assert_eq!(calls.load(Ordering::SeqCst), 3);
}

#[test]
fn n127_owner_missing_marker_preserves_timestamp_before_error() {
    let (owner, _, _) = make_owner(
        MatchedPrefix::from_seed(seed(&[1 << 5])).unwrap(),
        PacketReturnPolicy::ResetOwnedBuffer,
        None,
    );
    let mut bytes = frame(5, 0x8000);
    assert_eq!(
        owner.consume(&mut source(), &mut bytes, context()),
        Err(MatchedOwnerError::Prefix(PrefixError::MissingMarker))
    );
    let observed = owner.inspect(&mut [0; 32]).unwrap();
    assert_eq!(observed.phase, MatchedPhase::PrefixFailed);
    assert_eq!(observed.used, 32);
    assert_eq!(observed.timestamps, [0x2_0000_0011; 2]);
    assert!(observed.bound_context.is_some());
    assert_eq!(
        owner.inspect_slot(5).unwrap(),
        PrefixSlotObservation {
            timestamp: 17,
            marker: None
        }
    );
}

#[test]
fn n127_owner_real_return_preserves_marker_and_ring_effects() {
    let (owner, _, _) = make_owner(
        MatchedPrefix::from_seed(seed(&[1 << 5])).unwrap(),
        PacketReturnPolicy::ResetOwnedBuffer,
        Some(0x79),
    );
    assert_eq!(
        owner.consume(&mut source(), &mut frame(5, 0x8000), context()),
        Ok(())
    );
    assert_eq!(
        owner.inspect_slot(5).unwrap(),
        PrefixSlotObservation {
            timestamp: 17,
            marker: Some(0x79)
        }
    );
    let mut ring_seed = seed(&[1 << 5]);
    ring_seed.tracking_limit = 10;
    let (ring_owner, calls, _) = make_owner(
        MatchedPrefix::from_seed(ring_seed).unwrap(),
        PacketReturnPolicy::ResetOwnedBuffer,
        None,
    );
    for tail in 1..=2 {
        assert_eq!(
            ring_owner.consume(&mut source(), &mut frame(5, 0), context()),
            Ok(())
        );
        let observed = ring_owner.inspect(&mut [0; 32]).unwrap();
        assert_eq!(observed.phase, MatchedPhase::EarlyReturned);
        assert_eq!(observed.ring_positions, (0, tail));
        assert_eq!(observed.ring[tail as usize - 1], Some(5));
        assert_eq!(observed.used, 24);
    }
    assert_eq!(calls.load(Ordering::SeqCst), 2);
}

#[test]
fn n127_owner_unavailable_return_retains_packet_and_prefix_effect() {
    let (owner, _, _) = make_owner(
        MatchedPrefix::from_seed(seed(&[1 << 5])).unwrap(),
        PacketReturnPolicy::Unavailable,
        None,
    );
    let mut input = frame(5, 0);
    assert_eq!(
        owner.consume(&mut source(), &mut input, context()),
        Err(MatchedOwnerError::PacketReturnUnavailable)
    );
    let mut retained = [0; 32];
    let observed = owner.inspect(&mut retained).unwrap();
    assert_eq!(observed.phase, MatchedPhase::PacketReturnUnavailable);
    assert_eq!(observed.used, 32);
    assert!(observed.bound_context.is_some());
    assert_eq!(retained, input);
    assert_eq!(owner.inspect_slot(5).unwrap().timestamp, 17);
}

#[test]
fn n127_owner_unsafe_window_fails_after_copy_without_return() {
    let (owner, calls, _) = make_owner(
        MatchedPrefix::from_seed(seed(&[])).unwrap(),
        PacketReturnPolicy::ResetOwnedBuffer,
        None,
    );
    let mut input = frame(1, 0);
    assert_eq!(
        owner.consume(&mut source(), &mut input, context()),
        Err(MatchedOwnerError::Prefix(PrefixError::WindowIndex))
    );
    let mut retained = [0; 32];
    assert_eq!(
        owner.inspect(&mut retained).unwrap().phase,
        MatchedPhase::PrefixFailed
    );
    assert_eq!(retained, input);
    assert_eq!(owner.inspect_slot(1).unwrap().timestamp, 0);
    assert_eq!(calls.load(Ordering::SeqCst), 1);
}

type ReentrantTarget = Arc<Mutex<Option<Weak<MatchedOwner<ReentrantClock>>>>>;
struct ReentrantClock {
    target: ReentrantTarget,
    observed: Arc<AtomicUsize>,
}

#[test]
fn n127_owner_creation_rejects_overflow_and_capacity_before_clock() {
    let calls = Arc::new(AtomicUsize::new(0));
    let fail = Arc::new(AtomicBool::new(false));
    for (requested, maximum, expected) in [
        (usize::MAX, usize::MAX, PacketCreateError::CapacityOverflow),
        (9, 32, PacketCreateError::CapacityLimit),
        (0, 23, PacketCreateError::CapacityLimit),
    ] {
        let mut cfg = config(PacketReturnPolicy::ResetOwnedBuffer, None);
        cfg.requested_count = requested;
        cfg.max_capacity = maximum;
        let error = MatchedOwner::new(
            cfg,
            MatchedPrefix::observed_initial().unwrap(),
            ProbeClock {
                calls: calls.clone(),
                fail: fail.clone(),
            },
        )
        .err()
        .unwrap();
        assert_eq!(error, expected);
    }
    assert_eq!(calls.load(Ordering::SeqCst), 0);
}
impl PacketClock for ReentrantClock {
    type Error = &'static str;
    fn elapsed_micros(&mut self) -> Result<u64, Self::Error> {
        let owner = self
            .target
            .lock()
            .unwrap()
            .as_ref()
            .unwrap()
            .upgrade()
            .unwrap();
        assert_eq!(
            owner.consume(&mut source(), &mut frame(0, 0), context()),
            Err(MatchedOwnerError::Access(AccessError::Busy))
        );
        let mut output = [0xee; 32];
        assert_eq!(
            owner.inspect(&mut output),
            Err(MatchedInspectionError::Access(AccessError::Busy))
        );
        assert_eq!(output, [0xee; 32]);
        self.observed.fetch_add(1, Ordering::SeqCst);
        Ok(17)
    }
}
#[test]
fn n127_owner_reentrant_clock_fails_busy_and_poison_is_explicit() {
    let target = Arc::new(Mutex::new(None));
    let observed = Arc::new(AtomicUsize::new(0));
    let owner = Arc::new(
        MatchedOwner::new(
            config(PacketReturnPolicy::ResetOwnedBuffer, None),
            MatchedPrefix::observed_initial().unwrap(),
            ReentrantClock {
                target: target.clone(),
                observed: observed.clone(),
            },
        )
        .unwrap(),
    );
    *target.lock().unwrap() = Some(Arc::downgrade(&owner));
    assert_eq!(
        owner.consume(&mut source(), &mut frame(0, 0), context()),
        Ok(())
    );
    assert_eq!(observed.load(Ordering::SeqCst), 1);
    assert_eq!(Arc::strong_count(&owner), 1);
    let _ = catch_unwind(AssertUnwindSafe(|| {
        let _guard = owner.state.try_lock().unwrap();
        panic!("poison fixture");
    }));
    let mut input = frame(0, 0);
    let original = input;
    assert_eq!(
        owner.consume(&mut source(), &mut input, context()),
        Err(MatchedOwnerError::Access(AccessError::Poisoned))
    );
    assert_eq!(input, original);
    assert_eq!(
        owner.inspect(&mut [0; 32]),
        Err(MatchedInspectionError::Access(AccessError::Poisoned))
    );
    assert_eq!(observed.load(Ordering::SeqCst), 1);
}
