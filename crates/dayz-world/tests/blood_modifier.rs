use dayz_world::blood_modifier::{
    ActivationRequest, BloodModifier, Error, HealthFacts, Input, State,
};

fn seed(enabled: bool, locked: bool, accumulator: f32) -> State {
    State {
        active: false,
        pending_request: None,
        activation_check_enabled: enabled,
        locked,
        inactive_accumulator: accumulator,
    }
}

fn facts(current_blood: f32, max_blood: f32) -> Option<HealthFacts> {
    Some(HealthFacts {
        current_blood,
        max_blood,
    })
}

fn input(delta: f32, health: Option<HealthFacts>) -> Input {
    Input { delta, health }
}

fn assert_unchanged(modifier: &BloodModifier, old: State) {
    let new = modifier.state();
    assert_eq!(new.active, old.active);
    assert_eq!(new.pending_request, old.pending_request);
    assert_eq!(new.activation_check_enabled, old.activation_check_enabled);
    assert_eq!(new.locked, old.locked);
    assert_eq!(
        new.inactive_accumulator.to_bits(),
        old.inactive_accumulator.to_bits()
    );
}

#[test]
fn disabled_and_at_or_below_interval() {
    let mut disabled = BloodModifier::new(seed(false, false, -0.0)).unwrap();
    let r = disabled.tick(input(1.0, None)).unwrap();
    assert_eq!(r.accumulated_bits, None);
    assert_eq!(r.final_accumulator_bits, (-0.0_f32).to_bits());
    assert_eq!(r.condition_result, None);
    let mut below = BloodModifier::new(seed(true, false, 1.0)).unwrap();
    assert_eq!(
        below.tick(input(1.0, None)).unwrap().final_accumulator_bits,
        2.0_f32.to_bits()
    );
    let r = below.tick(input(1.0, None)).unwrap();
    assert_eq!(r.final_accumulator_bits, 3.0_f32.to_bits());
    assert_eq!(r.condition_result, None);
    assert_eq!(r.request_generated, None);
    assert!(!r.original_host_operations_run);
}

#[test]
fn above_interval_equality_requests_but_does_not_activate() {
    let mut modifier = BloodModifier::new(seed(true, false, 3.0)).unwrap();
    let r = modifier
        .tick(input(f32::EPSILON * 2.0, facts(100.0, 100.0)))
        .unwrap();
    assert_eq!(r.condition_result, Some(true));
    assert_eq!(
        r.request_generated,
        Some(ActivationRequest::TriggerEventOnActivation)
    );
    assert_eq!(r.pending_request, r.request_generated);
    assert_eq!(r.final_accumulator_bits, 0.0_f32.to_bits());
    assert!(!r.active_after);
    let before = modifier.state();
    assert_eq!(
        modifier.tick(input(0.0, None)),
        Err(Error::UnsupportedActiveOrPending)
    );
    assert_unchanged(&modifier, before);
}

#[test]
fn false_condition_and_lock_reset_without_request() {
    for (locked, current, maximum, expected) in
        [(false, 101.0, 100.0, false), (true, 99.0, 100.0, true)]
    {
        let mut modifier = BloodModifier::new(seed(true, locked, 2.0)).unwrap();
        let r = modifier.tick(input(2.0, facts(current, maximum))).unwrap();
        assert_eq!(r.condition_result, Some(expected));
        assert_eq!(r.final_accumulator_bits, 0.0_f32.to_bits());
        assert_eq!(r.pending_request, None);
        assert!(!modifier.state().active);
    }
}

#[test]
fn invalid_and_mismatched_inputs_are_atomic() {
    let mut m = BloodModifier::new(seed(true, false, 2.0)).unwrap();
    for (arg, error) in [
        (input(2.0, None), Error::MissingHealth),
        (input(1.0, facts(1.0, 1.0)), Error::UnexpectedHealth),
        (input(-1.0, None), Error::InvalidDelta),
        (input(f32::NAN, None), Error::InvalidDelta),
        (input(f32::INFINITY, None), Error::InvalidDelta),
        (input(3601.0, None), Error::InvalidDelta),
        (
            input(2.0, facts(f32::NEG_INFINITY, 1.0)),
            Error::InvalidHealth,
        ),
        (input(2.0, facts(1.0, f32::NAN)), Error::InvalidHealth),
    ] {
        let before = m.state();
        assert_eq!(m.tick(arg), Err(error));
        assert_unchanged(&m, before);
    }
}

#[test]
fn invalid_seeds_active_state_and_independent_instances() {
    for bad in [-1.0, 3.000_001, f32::NAN, f32::INFINITY] {
        assert_eq!(
            BloodModifier::new(seed(true, false, bad)),
            Err(Error::InvalidAccumulator)
        );
    }
    let mut active_seed = seed(true, false, 0.0);
    active_seed.active = true;
    let mut active = BloodModifier::new(active_seed).unwrap();
    assert_eq!(
        active.tick(input(0.0, None)),
        Err(Error::UnsupportedActiveOrPending)
    );
    assert_unchanged(&active, active_seed);
    let mut left = BloodModifier::new(seed(true, false, 0.0)).unwrap();
    let right = BloodModifier::new(seed(true, false, 0.0)).unwrap();
    left.tick(input(1.0, None)).unwrap();
    assert_eq!(left.state().inactive_accumulator, 1.0);
    assert_eq!(right.state().inactive_accumulator, 0.0);
}

#[test]
fn signed_zero_and_maximum_delta_are_explicit() {
    let mut m = BloodModifier::new(seed(true, false, -0.0)).unwrap();
    let r = m.tick(input(-0.0, None)).unwrap();
    assert_eq!(r.previous_accumulator_bits, (-0.0_f32).to_bits());
    assert_eq!(r.delta_bits, (-0.0_f32).to_bits());
    assert_eq!(r.final_accumulator_bits, (-0.0_f32).to_bits());
    let r = m.tick(input(3600.0, facts(-0.0, 0.0))).unwrap();
    assert_eq!(r.condition_result, Some(true));
    assert_eq!(r.final_accumulator_bits, 0.0_f32.to_bits());
}
