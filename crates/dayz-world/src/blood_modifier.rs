//! Isolated controlled inactive BloodRegen transition.
//!
//! Inputs, f32 behavior, preflight and error semantics are model policy, not
//! native construction, callback execution, health modification or rollback.

const INTERVAL: f32 = 3.0;
const MAX_DELTA: f32 = 3600.0;

/// Explicit source-profile request, without a native enum representation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ActivationRequest {
    TriggerEventOnActivation,
}

/// All source-profile state is supplied explicitly; no player is constructed.
/// Active or pending seeds are retained only so their unsupported boundary can
/// be reported without mutating them; no successful transition admits them.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct State {
    pub active: bool,
    pub pending_request: Option<ActivationRequest>,
    pub activation_check_enabled: bool,
    pub locked: bool,
    pub inactive_accumulator: f32,
}

/// Supplied health read facts; neither getter is invoked by this component.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct HealthFacts {
    pub current_blood: f32,
    pub max_blood: f32,
}

/// One controlled transition's delta and optional paired health facts.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Input {
    pub delta: f32,
    pub health: Option<HealthFacts>,
}

/// Failure is atomic: the stored state is unchanged on every returned error.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Error {
    InvalidAccumulator,
    InvalidDelta,
    InvalidHealth,
    MissingHealth,
    UnexpectedHealth,
    UnsupportedActiveOrPending,
}

/// Exact controlled f32 bits and explicit distinction from real activation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Report {
    pub previous_accumulator_bits: u32,
    pub delta_bits: u32,
    /// Absent when activation checks are disabled and no addition is performed.
    pub accumulated_bits: Option<u32>,
    pub final_accumulator_bits: u32,
    /// Absent unless the enabled interval is crossed and health is checked.
    pub condition_result: Option<bool>,
    pub request_generated: Option<ActivationRequest>,
    pub pending_request: Option<ActivationRequest>,
    pub active_after: bool,
    pub original_host_operations_run: bool,
}

/// One caller-owned record, independent from `PlayerTicks` and all engine state.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BloodModifier {
    state: State,
}

fn valid_nonnegative(value: f32, maximum: f32) -> bool {
    value.is_finite() && value >= 0.0 && value <= maximum
}

impl BloodModifier {
    /// Validate the explicit seed; signed zero is retained bit-for-bit.
    pub fn new(state: State) -> Result<Self, Error> {
        if !valid_nonnegative(state.inactive_accumulator, INTERVAL) {
            return Err(Error::InvalidAccumulator);
        }
        Ok(Self { state })
    }

    /// Return a copy of the controlled state, including exact accumulator bits.
    pub fn state(&self) -> State {
        self.state
    }

    /// Apply one inactive profile step. All validation precedes mutation.
    pub fn tick(&mut self, input: Input) -> Result<Report, Error> {
        let before = self.state;
        if before.active || before.pending_request.is_some() {
            return Err(Error::UnsupportedActiveOrPending);
        }
        if !valid_nonnegative(before.inactive_accumulator, INTERVAL) {
            return Err(Error::InvalidAccumulator);
        }
        if !valid_nonnegative(input.delta, MAX_DELTA) {
            return Err(Error::InvalidDelta);
        }

        let accumulated = if before.activation_check_enabled {
            Some(before.inactive_accumulator + input.delta)
        } else {
            None
        };
        let crosses = accumulated.is_some_and(|value| value > INTERVAL);
        let condition = match (crosses, input.health) {
            (true, None) => return Err(Error::MissingHealth),
            (false, Some(_)) => return Err(Error::UnexpectedHealth),
            (false, None) => None,
            (true, Some(health)) => {
                if !health.current_blood.is_finite() || !health.max_blood.is_finite() {
                    return Err(Error::InvalidHealth);
                }
                Some(health.current_blood <= health.max_blood)
            }
        };
        let request = if condition == Some(true) && !before.locked {
            Some(ActivationRequest::TriggerEventOnActivation)
        } else {
            None
        };
        let mut after = before;
        if let Some(value) = accumulated {
            after.inactive_accumulator = if crosses { 0.0 } else { value };
        }
        after.pending_request = request;

        let report = Report {
            previous_accumulator_bits: before.inactive_accumulator.to_bits(),
            delta_bits: input.delta.to_bits(),
            accumulated_bits: accumulated.map(f32::to_bits),
            final_accumulator_bits: after.inactive_accumulator.to_bits(),
            condition_result: condition,
            request_generated: request,
            pending_request: after.pending_request,
            active_after: after.active,
            original_host_operations_run: false,
        };
        self.state = after;
        Ok(report)
    }
}
