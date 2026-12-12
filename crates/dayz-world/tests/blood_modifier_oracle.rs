// Synthetic state-transition test cases for BloodModifier.
use dayz_world::blood_modifier::{
    ActivationRequest, BloodModifier, Error, HealthFacts, Input, State,
};

// C39 permits partially specified input facts; the public API pairs them.
// This test-only adapter rejects a partial pair before invoking the component.
fn pair_health(current: Option<f32>, maximum: Option<f32>) -> Result<Option<HealthFacts>, Error> {
    match (current, maximum) {
        (None, None) => Ok(None),
        (Some(current_blood), Some(max_blood)) => Ok(Some(HealthFacts {
            current_blood,
            max_blood,
        })),
        _ => Err(Error::MissingHealth),
    }
}

#[test]
fn c39_disabled_preserves_seed() {
    let mut modifier = BloodModifier::new(State {
        active: false,
        pending_request: None,
        activation_check_enabled: false,
        locked: false,
        inactive_accumulator: f32::from_bits(0x40400000_u32),
    })
    .unwrap();
    let health = pair_health(None, None);
    let result = modifier.tick(Input {
        delta: f32::from_bits(0x45610000_u32),
        health: health.unwrap(),
    });
    let report = result.unwrap();
    assert_eq!(report.final_accumulator_bits, 0x40400000_u32);
    assert_eq!(report.condition_result, None);
    assert!(!report.condition_result.is_some());
    assert_eq!(report.request_generated, None);
    assert_eq!(report.pending_request, None);
    assert!(!report.active_after);
    assert!(!report.original_host_operations_run);
    assert_eq!(
        modifier.state().inactive_accumulator.to_bits(),
        0x40400000_u32
    );
    assert!(!modifier.state().active);
    assert!(!modifier.state().activation_check_enabled);
    assert!(!modifier.state().locked);
    assert_eq!(modifier.state().pending_request, None);
}

#[test]
fn c39_below_three() {
    let mut modifier = BloodModifier::new(State {
        active: false,
        pending_request: None,
        activation_check_enabled: true,
        locked: false,
        inactive_accumulator: f32::from_bits(0x3f800000_u32),
    })
    .unwrap();
    let health = pair_health(None, None);
    let result = modifier.tick(Input {
        delta: f32::from_bits(0x3f800000_u32),
        health: health.unwrap(),
    });
    let report = result.unwrap();
    assert_eq!(report.final_accumulator_bits, 0x40000000_u32);
    assert_eq!(report.condition_result, None);
    assert!(!report.condition_result.is_some());
    assert_eq!(report.request_generated, None);
    assert_eq!(report.pending_request, None);
    assert!(!report.active_after);
    assert!(!report.original_host_operations_run);
    assert_eq!(
        modifier.state().inactive_accumulator.to_bits(),
        0x40000000_u32
    );
    assert!(!modifier.state().active);
    assert!(modifier.state().activation_check_enabled);
    assert!(!modifier.state().locked);
    assert_eq!(modifier.state().pending_request, None);
}

#[test]
fn c39_exact_three() {
    let mut modifier = BloodModifier::new(State {
        active: false,
        pending_request: None,
        activation_check_enabled: true,
        locked: false,
        inactive_accumulator: f32::from_bits(0x3f800000_u32),
    })
    .unwrap();
    let health = pair_health(None, None);
    let result = modifier.tick(Input {
        delta: f32::from_bits(0x40000000_u32),
        health: health.unwrap(),
    });
    let report = result.unwrap();
    assert_eq!(report.final_accumulator_bits, 0x40400000_u32);
    assert_eq!(report.condition_result, None);
    assert!(!report.condition_result.is_some());
    assert_eq!(report.request_generated, None);
    assert_eq!(report.pending_request, None);
    assert!(!report.active_after);
    assert!(!report.original_host_operations_run);
    assert_eq!(
        modifier.state().inactive_accumulator.to_bits(),
        0x40400000_u32
    );
    assert!(!modifier.state().active);
    assert!(modifier.state().activation_check_enabled);
    assert!(!modifier.state().locked);
    assert_eq!(modifier.state().pending_request, None);
}

#[test]
fn c39_f32_rounds_to_three() {
    let mut modifier = BloodModifier::new(State {
        active: false,
        pending_request: None,
        activation_check_enabled: true,
        locked: false,
        inactive_accumulator: f32::from_bits(0x40400000_u32),
    })
    .unwrap();
    let health = pair_health(None, None);
    let result = modifier.tick(Input {
        delta: f32::from_bits(0x33800000_u32),
        health: health.unwrap(),
    });
    let report = result.unwrap();
    assert_eq!(report.final_accumulator_bits, 0x40400000_u32);
    assert_eq!(report.condition_result, None);
    assert!(!report.condition_result.is_some());
    assert_eq!(report.request_generated, None);
    assert_eq!(report.pending_request, None);
    assert!(!report.active_after);
    assert!(!report.original_host_operations_run);
    assert_eq!(
        modifier.state().inactive_accumulator.to_bits(),
        0x40400000_u32
    );
    assert!(!modifier.state().active);
    assert!(modifier.state().activation_check_enabled);
    assert!(!modifier.state().locked);
    assert_eq!(modifier.state().pending_request, None);
}

#[test]
fn c39_one_ulp_above_three_equal_blood() {
    let mut modifier = BloodModifier::new(State {
        active: false,
        pending_request: None,
        activation_check_enabled: true,
        locked: false,
        inactive_accumulator: f32::from_bits(0x40400000_u32),
    })
    .unwrap();
    let health = pair_health(
        Some(f32::from_bits(0x3f800000_u32)),
        Some(f32::from_bits(0x3f800000_u32)),
    );
    let result = modifier.tick(Input {
        delta: f32::from_bits(0x34800000_u32),
        health: health.unwrap(),
    });
    let report = result.unwrap();
    assert_eq!(report.final_accumulator_bits, 0x00000000_u32);
    assert_eq!(report.condition_result, Some(true));
    assert!(report.condition_result.is_some());
    assert_eq!(
        report.request_generated,
        Some(ActivationRequest::TriggerEventOnActivation)
    );
    assert_eq!(
        report.pending_request,
        Some(ActivationRequest::TriggerEventOnActivation)
    );
    assert!(!report.active_after);
    assert!(!report.original_host_operations_run);
    assert_eq!(
        modifier.state().inactive_accumulator.to_bits(),
        0x00000000_u32
    );
    assert!(!modifier.state().active);
    assert!(modifier.state().activation_check_enabled);
    assert!(!modifier.state().locked);
    assert_eq!(
        modifier.state().pending_request,
        Some(ActivationRequest::TriggerEventOnActivation)
    );
}

#[test]
fn c39_cross_condition_false() {
    let mut modifier = BloodModifier::new(State {
        active: false,
        pending_request: None,
        activation_check_enabled: true,
        locked: false,
        inactive_accumulator: f32::from_bits(0x40000000_u32),
    })
    .unwrap();
    let health = pair_health(
        Some(f32::from_bits(0x40000000_u32)),
        Some(f32::from_bits(0x3f800000_u32)),
    );
    let result = modifier.tick(Input {
        delta: f32::from_bits(0x40000000_u32),
        health: health.unwrap(),
    });
    let report = result.unwrap();
    assert_eq!(report.final_accumulator_bits, 0x00000000_u32);
    assert_eq!(report.condition_result, Some(false));
    assert!(report.condition_result.is_some());
    assert_eq!(report.request_generated, None);
    assert_eq!(report.pending_request, None);
    assert!(!report.active_after);
    assert!(!report.original_host_operations_run);
    assert_eq!(
        modifier.state().inactive_accumulator.to_bits(),
        0x00000000_u32
    );
    assert!(!modifier.state().active);
    assert!(modifier.state().activation_check_enabled);
    assert!(!modifier.state().locked);
    assert_eq!(modifier.state().pending_request, None);
}

#[test]
fn c39_cross_locked_true() {
    let mut modifier = BloodModifier::new(State {
        active: false,
        pending_request: None,
        activation_check_enabled: true,
        locked: true,
        inactive_accumulator: f32::from_bits(0x40000000_u32),
    })
    .unwrap();
    let health = pair_health(
        Some(f32::from_bits(0x3f800000_u32)),
        Some(f32::from_bits(0x40000000_u32)),
    );
    let result = modifier.tick(Input {
        delta: f32::from_bits(0x40000000_u32),
        health: health.unwrap(),
    });
    let report = result.unwrap();
    assert_eq!(report.final_accumulator_bits, 0x00000000_u32);
    assert_eq!(report.condition_result, Some(true));
    assert!(report.condition_result.is_some());
    assert_eq!(report.request_generated, None);
    assert_eq!(report.pending_request, None);
    assert!(!report.active_after);
    assert!(!report.original_host_operations_run);
    assert_eq!(
        modifier.state().inactive_accumulator.to_bits(),
        0x00000000_u32
    );
    assert!(!modifier.state().active);
    assert!(modifier.state().activation_check_enabled);
    assert!(modifier.state().locked);
    assert_eq!(modifier.state().pending_request, None);
}

#[test]
fn c39_max_delta() {
    let mut modifier = BloodModifier::new(State {
        active: false,
        pending_request: None,
        activation_check_enabled: true,
        locked: false,
        inactive_accumulator: f32::from_bits(0x00000000_u32),
    })
    .unwrap();
    let health = pair_health(
        Some(f32::from_bits(0x00000000_u32)),
        Some(f32::from_bits(0x3f800000_u32)),
    );
    let result = modifier.tick(Input {
        delta: f32::from_bits(0x45610000_u32),
        health: health.unwrap(),
    });
    let report = result.unwrap();
    assert_eq!(report.final_accumulator_bits, 0x00000000_u32);
    assert_eq!(report.condition_result, Some(true));
    assert!(report.condition_result.is_some());
    assert_eq!(
        report.request_generated,
        Some(ActivationRequest::TriggerEventOnActivation)
    );
    assert_eq!(
        report.pending_request,
        Some(ActivationRequest::TriggerEventOnActivation)
    );
    assert!(!report.active_after);
    assert!(!report.original_host_operations_run);
    assert_eq!(
        modifier.state().inactive_accumulator.to_bits(),
        0x00000000_u32
    );
    assert!(!modifier.state().active);
    assert!(modifier.state().activation_check_enabled);
    assert!(!modifier.state().locked);
    assert_eq!(
        modifier.state().pending_request,
        Some(ActivationRequest::TriggerEventOnActivation)
    );
}

#[test]
fn c39_negative_zero_disabled_preserved() {
    let mut modifier = BloodModifier::new(State {
        active: false,
        pending_request: None,
        activation_check_enabled: false,
        locked: false,
        inactive_accumulator: f32::from_bits(0x80000000_u32),
    })
    .unwrap();
    let health = pair_health(None, None);
    let result = modifier.tick(Input {
        delta: f32::from_bits(0x00000000_u32),
        health: health.unwrap(),
    });
    let report = result.unwrap();
    assert_eq!(report.final_accumulator_bits, 0x80000000_u32);
    assert_eq!(report.condition_result, None);
    assert!(!report.condition_result.is_some());
    assert_eq!(report.request_generated, None);
    assert_eq!(report.pending_request, None);
    assert!(!report.active_after);
    assert!(!report.original_host_operations_run);
    assert_eq!(
        modifier.state().inactive_accumulator.to_bits(),
        0x80000000_u32
    );
    assert!(!modifier.state().active);
    assert!(!modifier.state().activation_check_enabled);
    assert!(!modifier.state().locked);
    assert_eq!(modifier.state().pending_request, None);
}

#[test]
fn c39_negative_zero_plus_negative_zero() {
    let mut modifier = BloodModifier::new(State {
        active: false,
        pending_request: None,
        activation_check_enabled: true,
        locked: false,
        inactive_accumulator: f32::from_bits(0x80000000_u32),
    })
    .unwrap();
    let health = pair_health(None, None);
    let result = modifier.tick(Input {
        delta: f32::from_bits(0x80000000_u32),
        health: health.unwrap(),
    });
    let report = result.unwrap();
    assert_eq!(report.final_accumulator_bits, 0x80000000_u32);
    assert_eq!(report.condition_result, None);
    assert!(!report.condition_result.is_some());
    assert_eq!(report.request_generated, None);
    assert_eq!(report.pending_request, None);
    assert!(!report.active_after);
    assert!(!report.original_host_operations_run);
    assert_eq!(
        modifier.state().inactive_accumulator.to_bits(),
        0x80000000_u32
    );
    assert!(!modifier.state().active);
    assert!(modifier.state().activation_check_enabled);
    assert!(!modifier.state().locked);
    assert_eq!(modifier.state().pending_request, None);
}

#[test]
fn c39_negative_zero_plus_positive_zero() {
    let mut modifier = BloodModifier::new(State {
        active: false,
        pending_request: None,
        activation_check_enabled: true,
        locked: false,
        inactive_accumulator: f32::from_bits(0x80000000_u32),
    })
    .unwrap();
    let health = pair_health(None, None);
    let result = modifier.tick(Input {
        delta: f32::from_bits(0x00000000_u32),
        health: health.unwrap(),
    });
    let report = result.unwrap();
    assert_eq!(report.final_accumulator_bits, 0x00000000_u32);
    assert_eq!(report.condition_result, None);
    assert!(!report.condition_result.is_some());
    assert_eq!(report.request_generated, None);
    assert_eq!(report.pending_request, None);
    assert!(!report.active_after);
    assert!(!report.original_host_operations_run);
    assert_eq!(
        modifier.state().inactive_accumulator.to_bits(),
        0x00000000_u32
    );
    assert!(!modifier.state().active);
    assert!(modifier.state().activation_check_enabled);
    assert!(!modifier.state().locked);
    assert_eq!(modifier.state().pending_request, None);
}

#[test]
fn c39_negative_blood_facts_finite() {
    let mut modifier = BloodModifier::new(State {
        active: false,
        pending_request: None,
        activation_check_enabled: true,
        locked: false,
        inactive_accumulator: f32::from_bits(0x40400000_u32),
    })
    .unwrap();
    let health = pair_health(
        Some(f32::from_bits(0xbf800000_u32)),
        Some(f32::from_bits(0x00000000_u32)),
    );
    let result = modifier.tick(Input {
        delta: f32::from_bits(0x3f800000_u32),
        health: health.unwrap(),
    });
    let report = result.unwrap();
    assert_eq!(report.final_accumulator_bits, 0x00000000_u32);
    assert_eq!(report.condition_result, Some(true));
    assert!(report.condition_result.is_some());
    assert_eq!(
        report.request_generated,
        Some(ActivationRequest::TriggerEventOnActivation)
    );
    assert_eq!(
        report.pending_request,
        Some(ActivationRequest::TriggerEventOnActivation)
    );
    assert!(!report.active_after);
    assert!(!report.original_host_operations_run);
    assert_eq!(
        modifier.state().inactive_accumulator.to_bits(),
        0x00000000_u32
    );
    assert!(!modifier.state().active);
    assert!(modifier.state().activation_check_enabled);
    assert!(!modifier.state().locked);
    assert_eq!(
        modifier.state().pending_request,
        Some(ActivationRequest::TriggerEventOnActivation)
    );
}

#[test]
fn c39_negative_zero_health_equal() {
    let mut modifier = BloodModifier::new(State {
        active: false,
        pending_request: None,
        activation_check_enabled: true,
        locked: false,
        inactive_accumulator: f32::from_bits(0x40400000_u32),
    })
    .unwrap();
    let health = pair_health(
        Some(f32::from_bits(0x80000000_u32)),
        Some(f32::from_bits(0x00000000_u32)),
    );
    let result = modifier.tick(Input {
        delta: f32::from_bits(0x3f800000_u32),
        health: health.unwrap(),
    });
    let report = result.unwrap();
    assert_eq!(report.final_accumulator_bits, 0x00000000_u32);
    assert_eq!(report.condition_result, Some(true));
    assert!(report.condition_result.is_some());
    assert_eq!(
        report.request_generated,
        Some(ActivationRequest::TriggerEventOnActivation)
    );
    assert_eq!(
        report.pending_request,
        Some(ActivationRequest::TriggerEventOnActivation)
    );
    assert!(!report.active_after);
    assert!(!report.original_host_operations_run);
    assert_eq!(
        modifier.state().inactive_accumulator.to_bits(),
        0x00000000_u32
    );
    assert!(!modifier.state().active);
    assert!(modifier.state().activation_check_enabled);
    assert!(!modifier.state().locked);
    assert_eq!(
        modifier.state().pending_request,
        Some(ActivationRequest::TriggerEventOnActivation)
    );
}

#[test]
fn c39_missing_facts() {
    let mut modifier = BloodModifier::new(State {
        active: false,
        pending_request: None,
        activation_check_enabled: true,
        locked: false,
        inactive_accumulator: f32::from_bits(0x40400000_u32),
    })
    .unwrap();
    let health = pair_health(None, None);
    let result = modifier.tick(Input {
        delta: f32::from_bits(0x3f800000_u32),
        health: health.unwrap(),
    });
    assert_eq!(result, Err(Error::MissingHealth));
    assert_eq!(
        modifier.state().inactive_accumulator.to_bits(),
        0x40400000_u32
    );
    assert!(!modifier.state().active);
    assert!(modifier.state().activation_check_enabled);
    assert!(!modifier.state().locked);
    assert_eq!(modifier.state().pending_request, None);
}

#[test]
fn c39_missing_current() {
    let modifier = BloodModifier::new(State {
        active: false,
        pending_request: None,
        activation_check_enabled: true,
        locked: false,
        inactive_accumulator: f32::from_bits(0x40400000_u32),
    })
    .unwrap();
    let health = pair_health(None, Some(f32::from_bits(0x3f800000_u32)));
    assert_eq!(health, Err(Error::MissingHealth));
    assert_eq!(
        modifier.state().inactive_accumulator.to_bits(),
        0x40400000_u32
    );
    assert!(!modifier.state().active);
    assert!(modifier.state().activation_check_enabled);
    assert!(!modifier.state().locked);
    assert_eq!(modifier.state().pending_request, None);
}

#[test]
fn c39_missing_maximum() {
    let modifier = BloodModifier::new(State {
        active: false,
        pending_request: None,
        activation_check_enabled: true,
        locked: false,
        inactive_accumulator: f32::from_bits(0x40400000_u32),
    })
    .unwrap();
    let health = pair_health(Some(f32::from_bits(0x3f800000_u32)), None);
    assert_eq!(health, Err(Error::MissingHealth));
    assert_eq!(
        modifier.state().inactive_accumulator.to_bits(),
        0x40400000_u32
    );
    assert!(!modifier.state().active);
    assert!(modifier.state().activation_check_enabled);
    assert!(!modifier.state().locked);
    assert_eq!(modifier.state().pending_request, None);
}

#[test]
fn c39_extra_below() {
    let mut modifier = BloodModifier::new(State {
        active: false,
        pending_request: None,
        activation_check_enabled: true,
        locked: false,
        inactive_accumulator: f32::from_bits(0x3f800000_u32),
    })
    .unwrap();
    let health = pair_health(
        Some(f32::from_bits(0x3f800000_u32)),
        Some(f32::from_bits(0x3f800000_u32)),
    );
    let result = modifier.tick(Input {
        delta: f32::from_bits(0x3f800000_u32),
        health: health.unwrap(),
    });
    assert_eq!(result, Err(Error::UnexpectedHealth));
    assert_eq!(
        modifier.state().inactive_accumulator.to_bits(),
        0x3f800000_u32
    );
    assert!(!modifier.state().active);
    assert!(modifier.state().activation_check_enabled);
    assert!(!modifier.state().locked);
    assert_eq!(modifier.state().pending_request, None);
}

#[test]
fn c39_extra_disabled() {
    let mut modifier = BloodModifier::new(State {
        active: false,
        pending_request: None,
        activation_check_enabled: false,
        locked: false,
        inactive_accumulator: f32::from_bits(0x3f800000_u32),
    })
    .unwrap();
    let health = pair_health(
        Some(f32::from_bits(0x3f800000_u32)),
        Some(f32::from_bits(0x3f800000_u32)),
    );
    let result = modifier.tick(Input {
        delta: f32::from_bits(0x3f800000_u32),
        health: health.unwrap(),
    });
    assert_eq!(result, Err(Error::UnexpectedHealth));
    assert_eq!(
        modifier.state().inactive_accumulator.to_bits(),
        0x3f800000_u32
    );
    assert!(!modifier.state().active);
    assert!(!modifier.state().activation_check_enabled);
    assert!(!modifier.state().locked);
    assert_eq!(modifier.state().pending_request, None);
}

#[test]
fn c39_negative_delta() {
    let mut modifier = BloodModifier::new(State {
        active: false,
        pending_request: None,
        activation_check_enabled: true,
        locked: false,
        inactive_accumulator: f32::from_bits(0x00000000_u32),
    })
    .unwrap();
    let health = pair_health(None, None);
    let result = modifier.tick(Input {
        delta: f32::from_bits(0xbf800000_u32),
        health: health.unwrap(),
    });
    assert_eq!(result, Err(Error::InvalidDelta));
    assert_eq!(
        modifier.state().inactive_accumulator.to_bits(),
        0x00000000_u32
    );
    assert!(!modifier.state().active);
    assert!(modifier.state().activation_check_enabled);
    assert!(!modifier.state().locked);
    assert_eq!(modifier.state().pending_request, None);
}

#[test]
fn c39_delta_above_3600() {
    let mut modifier = BloodModifier::new(State {
        active: false,
        pending_request: None,
        activation_check_enabled: true,
        locked: false,
        inactive_accumulator: f32::from_bits(0x00000000_u32),
    })
    .unwrap();
    let health = pair_health(None, None);
    let result = modifier.tick(Input {
        delta: f32::from_bits(0x45610001_u32),
        health: health.unwrap(),
    });
    assert_eq!(result, Err(Error::InvalidDelta));
    assert_eq!(
        modifier.state().inactive_accumulator.to_bits(),
        0x00000000_u32
    );
    assert!(!modifier.state().active);
    assert!(modifier.state().activation_check_enabled);
    assert!(!modifier.state().locked);
    assert_eq!(modifier.state().pending_request, None);
}

#[test]
fn c39_delta_infinity() {
    let mut modifier = BloodModifier::new(State {
        active: false,
        pending_request: None,
        activation_check_enabled: true,
        locked: false,
        inactive_accumulator: f32::from_bits(0x00000000_u32),
    })
    .unwrap();
    let health = pair_health(None, None);
    let result = modifier.tick(Input {
        delta: f32::from_bits(0x7f800000_u32),
        health: health.unwrap(),
    });
    assert_eq!(result, Err(Error::InvalidDelta));
    assert_eq!(
        modifier.state().inactive_accumulator.to_bits(),
        0x00000000_u32
    );
    assert!(!modifier.state().active);
    assert!(modifier.state().activation_check_enabled);
    assert!(!modifier.state().locked);
    assert_eq!(modifier.state().pending_request, None);
}

#[test]
fn c39_delta_negative_infinity() {
    let mut modifier = BloodModifier::new(State {
        active: false,
        pending_request: None,
        activation_check_enabled: true,
        locked: false,
        inactive_accumulator: f32::from_bits(0x00000000_u32),
    })
    .unwrap();
    let health = pair_health(None, None);
    let result = modifier.tick(Input {
        delta: f32::from_bits(0xff800000_u32),
        health: health.unwrap(),
    });
    assert_eq!(result, Err(Error::InvalidDelta));
    assert_eq!(
        modifier.state().inactive_accumulator.to_bits(),
        0x00000000_u32
    );
    assert!(!modifier.state().active);
    assert!(modifier.state().activation_check_enabled);
    assert!(!modifier.state().locked);
    assert_eq!(modifier.state().pending_request, None);
}

#[test]
fn c39_delta_nan() {
    let mut modifier = BloodModifier::new(State {
        active: false,
        pending_request: None,
        activation_check_enabled: true,
        locked: false,
        inactive_accumulator: f32::from_bits(0x00000000_u32),
    })
    .unwrap();
    let health = pair_health(None, None);
    let result = modifier.tick(Input {
        delta: f32::from_bits(0x7fc00000_u32),
        health: health.unwrap(),
    });
    assert_eq!(result, Err(Error::InvalidDelta));
    assert_eq!(
        modifier.state().inactive_accumulator.to_bits(),
        0x00000000_u32
    );
    assert!(!modifier.state().active);
    assert!(modifier.state().activation_check_enabled);
    assert!(!modifier.state().locked);
    assert_eq!(modifier.state().pending_request, None);
}

#[test]
fn c39_nan_current() {
    let mut modifier = BloodModifier::new(State {
        active: false,
        pending_request: None,
        activation_check_enabled: true,
        locked: false,
        inactive_accumulator: f32::from_bits(0x40400000_u32),
    })
    .unwrap();
    let health = pair_health(
        Some(f32::from_bits(0x7fc00000_u32)),
        Some(f32::from_bits(0x3f800000_u32)),
    );
    let result = modifier.tick(Input {
        delta: f32::from_bits(0x3f800000_u32),
        health: health.unwrap(),
    });
    assert_eq!(result, Err(Error::InvalidHealth));
    assert_eq!(
        modifier.state().inactive_accumulator.to_bits(),
        0x40400000_u32
    );
    assert!(!modifier.state().active);
    assert!(modifier.state().activation_check_enabled);
    assert!(!modifier.state().locked);
    assert_eq!(modifier.state().pending_request, None);
}

#[test]
fn c39_infinite_current() {
    let mut modifier = BloodModifier::new(State {
        active: false,
        pending_request: None,
        activation_check_enabled: true,
        locked: false,
        inactive_accumulator: f32::from_bits(0x40400000_u32),
    })
    .unwrap();
    let health = pair_health(
        Some(f32::from_bits(0x7f800000_u32)),
        Some(f32::from_bits(0x3f800000_u32)),
    );
    let result = modifier.tick(Input {
        delta: f32::from_bits(0x3f800000_u32),
        health: health.unwrap(),
    });
    assert_eq!(result, Err(Error::InvalidHealth));
    assert_eq!(
        modifier.state().inactive_accumulator.to_bits(),
        0x40400000_u32
    );
    assert!(!modifier.state().active);
    assert!(modifier.state().activation_check_enabled);
    assert!(!modifier.state().locked);
    assert_eq!(modifier.state().pending_request, None);
}

#[test]
fn c39_infinite_maximum() {
    let mut modifier = BloodModifier::new(State {
        active: false,
        pending_request: None,
        activation_check_enabled: true,
        locked: false,
        inactive_accumulator: f32::from_bits(0x40400000_u32),
    })
    .unwrap();
    let health = pair_health(
        Some(f32::from_bits(0x3f800000_u32)),
        Some(f32::from_bits(0xff800000_u32)),
    );
    let result = modifier.tick(Input {
        delta: f32::from_bits(0x3f800000_u32),
        health: health.unwrap(),
    });
    assert_eq!(result, Err(Error::InvalidHealth));
    assert_eq!(
        modifier.state().inactive_accumulator.to_bits(),
        0x40400000_u32
    );
    assert!(!modifier.state().active);
    assert!(modifier.state().activation_check_enabled);
    assert!(!modifier.state().locked);
    assert_eq!(modifier.state().pending_request, None);
}

#[test]
fn c39_already_active() {
    let mut modifier = BloodModifier::new(State {
        active: true,
        pending_request: None,
        activation_check_enabled: true,
        locked: false,
        inactive_accumulator: f32::from_bits(0x3f800000_u32),
    })
    .unwrap();
    let health = pair_health(None, None);
    let result = modifier.tick(Input {
        delta: f32::from_bits(0x00000000_u32),
        health: health.unwrap(),
    });
    assert_eq!(result, Err(Error::UnsupportedActiveOrPending));
    assert_eq!(
        modifier.state().inactive_accumulator.to_bits(),
        0x3f800000_u32
    );
    assert!(modifier.state().active);
    assert!(modifier.state().activation_check_enabled);
    assert!(!modifier.state().locked);
    assert_eq!(modifier.state().pending_request, None);
}

#[test]
fn c39_already_pending() {
    let mut modifier = BloodModifier::new(State {
        active: false,
        pending_request: Some(ActivationRequest::TriggerEventOnActivation),
        activation_check_enabled: true,
        locked: false,
        inactive_accumulator: f32::from_bits(0x3f800000_u32),
    })
    .unwrap();
    let health = pair_health(None, None);
    let result = modifier.tick(Input {
        delta: f32::from_bits(0x00000000_u32),
        health: health.unwrap(),
    });
    assert_eq!(result, Err(Error::UnsupportedActiveOrPending));
    assert_eq!(
        modifier.state().inactive_accumulator.to_bits(),
        0x3f800000_u32
    );
    assert!(!modifier.state().active);
    assert!(modifier.state().activation_check_enabled);
    assert!(!modifier.state().locked);
    assert_eq!(
        modifier.state().pending_request,
        Some(ActivationRequest::TriggerEventOnActivation)
    );
}

#[test]
fn c39_invalid_seed_patterns() {
    assert_eq!(
        BloodModifier::new(State {
            active: false,
            pending_request: None,
            activation_check_enabled: true,
            locked: false,
            inactive_accumulator: f32::from_bits(0xbf800000_u32)
        }),
        Err(Error::InvalidAccumulator)
    );
    assert_eq!(
        BloodModifier::new(State {
            active: false,
            pending_request: None,
            activation_check_enabled: true,
            locked: false,
            inactive_accumulator: f32::from_bits(0x40400001_u32)
        }),
        Err(Error::InvalidAccumulator)
    );
    assert_eq!(
        BloodModifier::new(State {
            active: false,
            pending_request: None,
            activation_check_enabled: true,
            locked: false,
            inactive_accumulator: f32::from_bits(0x7f800000_u32)
        }),
        Err(Error::InvalidAccumulator)
    );
    assert_eq!(
        BloodModifier::new(State {
            active: false,
            pending_request: None,
            activation_check_enabled: true,
            locked: false,
            inactive_accumulator: f32::from_bits(0xff800000_u32)
        }),
        Err(Error::InvalidAccumulator)
    );
    assert_eq!(
        BloodModifier::new(State {
            active: false,
            pending_request: None,
            activation_check_enabled: true,
            locked: false,
            inactive_accumulator: f32::from_bits(0x7fc00000_u32)
        }),
        Err(Error::InvalidAccumulator)
    );
}

#[test]
fn c39_separate_instances_and_deferred_request() {
    let mut a = BloodModifier::new(State {
        active: false,
        pending_request: None,
        activation_check_enabled: true,
        locked: false,
        inactive_accumulator: f32::from_bits(0x40000000_u32),
    })
    .unwrap();
    let mut b = BloodModifier::new(State {
        active: false,
        pending_request: None,
        activation_check_enabled: true,
        locked: false,
        inactive_accumulator: f32::from_bits(0x3f800000_u32),
    })
    .unwrap();
    let health = pair_health(
        Some(f32::from_bits(0x3f800000_u32)),
        Some(f32::from_bits(0x3f800000_u32)),
    );
    let result = a.tick(Input {
        delta: f32::from_bits(0x40000000_u32),
        health: health.unwrap(),
    });
    let report = result.unwrap();
    assert_eq!(report.final_accumulator_bits, 0x00000000_u32);
    assert_eq!(report.condition_result, Some(true));
    assert!(report.condition_result.is_some());
    assert_eq!(
        report.request_generated,
        Some(ActivationRequest::TriggerEventOnActivation)
    );
    assert_eq!(
        report.pending_request,
        Some(ActivationRequest::TriggerEventOnActivation)
    );
    assert!(!report.active_after);
    assert!(!report.original_host_operations_run);
    assert_eq!(a.state().inactive_accumulator.to_bits(), 0x00000000_u32);
    assert!(!a.state().active);
    assert!(a.state().activation_check_enabled);
    assert!(!a.state().locked);
    assert_eq!(
        a.state().pending_request,
        Some(ActivationRequest::TriggerEventOnActivation)
    );
    let health = pair_health(None, None);
    let result = b.tick(Input {
        delta: f32::from_bits(0x3f800000_u32),
        health: health.unwrap(),
    });
    let report = result.unwrap();
    assert_eq!(report.final_accumulator_bits, 0x40000000_u32);
    assert_eq!(report.condition_result, None);
    assert!(!report.condition_result.is_some());
    assert_eq!(report.request_generated, None);
    assert_eq!(report.pending_request, None);
    assert!(!report.active_after);
    assert!(!report.original_host_operations_run);
    assert_eq!(b.state().inactive_accumulator.to_bits(), 0x40000000_u32);
    assert!(!b.state().active);
    assert!(b.state().activation_check_enabled);
    assert!(!b.state().locked);
    assert_eq!(b.state().pending_request, None);
    let health = pair_health(None, None);
    let result = a.tick(Input {
        delta: f32::from_bits(0x00000000_u32),
        health: health.unwrap(),
    });
    assert_eq!(result, Err(Error::UnsupportedActiveOrPending));
    assert_eq!(a.state().inactive_accumulator.to_bits(), 0x00000000_u32);
    assert!(!a.state().active);
    assert!(a.state().activation_check_enabled);
    assert!(!a.state().locked);
    assert_eq!(
        a.state().pending_request,
        Some(ActivationRequest::TriggerEventOnActivation)
    );
    assert_eq!(a.state().inactive_accumulator.to_bits(), 0x00000000_u32);
    assert!(!a.state().active);
    assert!(a.state().activation_check_enabled);
    assert!(!a.state().locked);
    assert_eq!(
        a.state().pending_request,
        Some(ActivationRequest::TriggerEventOnActivation)
    );
    assert_eq!(b.state().inactive_accumulator.to_bits(), 0x40000000_u32);
    assert!(!b.state().active);
    assert!(b.state().activation_check_enabled);
    assert!(!b.state().locked);
    assert_eq!(b.state().pending_request, None);
}
