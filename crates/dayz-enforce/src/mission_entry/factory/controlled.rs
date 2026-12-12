//! A deliberately hypothetical, incomplete Rust-only initializer model.
//! This is not VM execution, a constructed mission, or a host implementation.
use super::{FactoryPlan, MissionClass, MissionOrigin};
use std::{fmt, rc::Rc};

const INVOKERS: [&str; 6] = [
    "m_OnInputDeviceChanged",
    "m_OnInputPresetChanged",
    "m_OnInputDeviceConnected",
    "m_OnInputDeviceDisconnected",
    "m_OnModMenuVisibilityChanged",
    "m_OnTimeChanged",
];
const OBJECTS: usize = 7;

/// An explicit Rust-policy sequence, not an inferred VM schedule or active profile.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InitializerPolicy {
    InvokersThenDummyArray,
}

/// A logical object bound and deterministic before-step failure for testing.
/// This does not bound allocator overhead, RSS, or recover from process OOM.
#[derive(Debug, Clone, Copy)]
pub struct InitializerLimits {
    pub max_objects: usize,
    /// Zero-based selected step, or None. Values outside 0..7 are rejected.
    pub fail_before_step: Option<usize>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InitializerError {
    AlreadyAttempted,
    InvalidLimits,
    SourceMismatch,
    ResourceLimit { completed: usize },
    InjectedFailure { completed: usize },
    Allocation { completed: usize },
}
impl fmt::Display for InitializerError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{self:?}")
    }
}
impl std::error::Error for InitializerError {}

/// A single Rust attempt. Every call consumes it, including invalid inputs.
#[derive(Debug, Default)]
pub struct InitializerAttempt {
    consumed: bool,
}
impl InitializerAttempt {
    pub fn new() -> Self {
        Self::default()
    }
    pub fn consumed(&self) -> bool {
        self.consumed
    }
    pub fn run<'p, 's>(
        &mut self,
        plan: &'p FactoryPlan<'s>,
        policy: InitializerPolicy,
        limits: InitializerLimits,
    ) -> Result<IncompleteInitializers<'p, 's>, InitializerError> {
        if self.consumed {
            return Err(InitializerError::AlreadyAttempted);
        }
        self.consumed = true;
        if limits.max_objects > OBJECTS || limits.fail_before_step.is_some_and(|n| n >= OBJECTS) {
            return Err(InitializerError::InvalidLimits);
        }
        // Admission pins the package and mission. Independently check each selected
        // declaration and exact expression before creating any controlled state.
        for name in INVOKERS {
            verify_expression(plan, MissionClass::Mission, name, b"new ScriptInvoker()")?;
        }
        verify_expression(
            plan,
            MissionClass::MissionBase,
            "m_DummyPlayers",
            b"new array<PlayerBase>",
        )?;
        let mut invokers = Vec::new();
        for (step, name) in INVOKERS.into_iter().enumerate() {
            check_step(step, limits)?;
            invokers
                .try_reserve_exact(1)
                .map_err(|_| InitializerError::Allocation { completed: step })?;
            invokers.push(ControlledInvoker {
                name,
                identity: Rc::new(()),
                listeners: Vec::new(),
            });
        }
        check_step(6, limits)?;
        Ok(IncompleteInitializers {
            plan,
            policy,
            invokers,
            dummy_players: Vec::new(),
        })
    }
}
fn check_step(step: usize, limits: InitializerLimits) -> Result<(), InitializerError> {
    if limits.fail_before_step == Some(step) {
        return Err(InitializerError::InjectedFailure { completed: step });
    }
    if step >= limits.max_objects {
        return Err(InitializerError::ResourceLimit { completed: step });
    }
    Ok(())
}
fn verify_expression(
    plan: &FactoryPlan<'_>,
    owner: MissionClass,
    name: &str,
    wanted: &[u8],
) -> Result<(), InitializerError> {
    let mut matches = plan
        .field_initializers()
        .iter()
        .filter(|f| f.owner == owner && f.field == name);
    let field = matches.next().ok_or(InitializerError::SourceMismatch)?;
    if matches.next().is_some() || field.source_guard.is_some() || field.declared_const {
        return Err(InitializerError::SourceMismatch);
    }
    let MissionOrigin::PackageMember(index) = field.expression.origin else {
        return Err(InitializerError::SourceMismatch);
    };
    let package = plan.source().shared_package().package();
    let raw = package
        .stored_member_at(index)
        .map_err(|_| InitializerError::SourceMismatch)?;
    if raw.get(field.expression.range.clone()) != Some(wanted) {
        return Err(InitializerError::SourceMismatch);
    }
    Ok(())
}

/// A Rust-owned empty listener collection. It cannot register or dispatch callbacks.
#[derive(Debug)]
pub struct ControlledInvoker {
    name: &'static str,
    identity: Rc<()>,
    listeners: Vec<()>,
}
impl ControlledInvoker {
    pub fn field_name(&self) -> &'static str {
        self.name
    }
    pub fn listener_count(&self) -> usize {
        self.listeners.len()
    }
    /// Rust identity comparison only; not an engine handle.
    pub fn same_object(&self, other: &Self) -> bool {
        Rc::ptr_eq(&self.identity, &other.identity)
    }
}
#[derive(Debug)]
struct ControlledPlayer;

/// Owned partial state. No mission handle, world access or readiness is exposed.
/// Dropping this value releases its Rust-owned state. Its source plan must outlive it.
#[derive(Debug)]
pub struct IncompleteInitializers<'p, 's> {
    plan: &'p FactoryPlan<'s>,
    policy: InitializerPolicy,
    invokers: Vec<ControlledInvoker>,
    dummy_players: Vec<ControlledPlayer>,
}
impl<'p, 's> IncompleteInitializers<'p, 's> {
    pub fn source_plan(&self) -> &'p FactoryPlan<'s> {
        self.plan
    }
    pub fn policy(&self) -> InitializerPolicy {
        self.policy
    }
    pub fn invokers(&self) -> &[ControlledInvoker] {
        &self.invokers
    }
    pub fn dummy_player_count(&self) -> usize {
        self.dummy_players.len()
    }
    pub fn boundary(&self) -> &'static str {
        "unmodeled field/base construction and host effects"
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mission_entry::{
        MissionMainSource,
        factory::{FactoryLimits, prepare_factory},
    };
    use dayz_pbo::SharedPinnedPackage;
    use sha2::{Digest, Sha256};
    #[test]
    #[ignore = "requires explicit pinned original inputs"]
    fn pinned_policy_attempt_limits_source_and_cleanup() {
        let root = std::path::PathBuf::from(
            std::env::var_os("DAYZ_C58_REFERENCE").expect("reference root"),
        );
        let bytes = std::fs::read(root.join("dta/scripts.pbo")).unwrap();
        let hash: [u8; 32] = Sha256::digest(&bytes).into();
        let package = SharedPinnedPackage::from_bytes(bytes, &[hash]).unwrap();
        let mission =
            std::fs::read(root.join("mpmissions/dayzOffline.chernarusplus/init.c")).unwrap();
        let mut altered = mission.clone();
        altered[0] ^= 1;
        assert!(MissionMainSource::from_shared(altered, package.clone()).is_err());
        let source = MissionMainSource::from_shared(mission, package).unwrap();
        let mut plan = prepare_factory(&source, FactoryLimits::default()).unwrap();
        let limit = InitializerLimits {
            max_objects: 7,
            fail_before_step: None,
        };
        let mut attempt = InitializerAttempt::new();
        let state = attempt
            .run(&plan, InitializerPolicy::InvokersThenDummyArray, limit)
            .unwrap();
        assert!(std::ptr::eq(state.source_plan(), &plan));
        assert!(std::ptr::eq(state.source_plan().source(), &source));
        assert_eq!(state.policy(), InitializerPolicy::InvokersThenDummyArray);
        assert_eq!(state.invokers().len(), 6);
        assert_eq!(state.dummy_player_count(), 0);
        assert!(state.invokers().iter().all(|i| i.listener_count() == 0));
        assert!(!state.invokers()[0].same_object(&state.invokers()[1]));
        let weak = Rc::downgrade(&state.invokers()[0].identity);
        assert_eq!(
            attempt
                .run(&plan, InitializerPolicy::InvokersThenDummyArray, limit)
                .unwrap_err(),
            InitializerError::AlreadyAttempted
        );
        drop(state);
        assert!(weak.upgrade().is_none());
        for n in 0..7 {
            let mut a = InitializerAttempt::new();
            assert_eq!(
                a.run(
                    &plan,
                    InitializerPolicy::InvokersThenDummyArray,
                    InitializerLimits {
                        max_objects: n,
                        fail_before_step: None
                    }
                )
                .unwrap_err(),
                InitializerError::ResourceLimit { completed: n }
            );
            assert!(a.consumed());
            let mut b = InitializerAttempt::new();
            assert_eq!(
                b.run(
                    &plan,
                    InitializerPolicy::InvokersThenDummyArray,
                    InitializerLimits {
                        max_objects: 7,
                        fail_before_step: Some(n)
                    }
                )
                .unwrap_err(),
                InitializerError::InjectedFailure { completed: n }
            );
        }
        let mut invalid = InitializerAttempt::new();
        assert_eq!(
            invalid
                .run(
                    &plan,
                    InitializerPolicy::InvokersThenDummyArray,
                    InitializerLimits {
                        max_objects: 8,
                        fail_before_step: None
                    }
                )
                .unwrap_err(),
            InitializerError::InvalidLimits
        );
        assert!(invalid.consumed());
        let field = plan
            .initializers
            .iter_mut()
            .find(|f| f.field == "m_DummyPlayers")
            .unwrap();
        field.expression.range.start += 1;
        let mut wrong = InitializerAttempt::new();
        assert_eq!(
            wrong
                .run(&plan, InitializerPolicy::InvokersThenDummyArray, limit)
                .unwrap_err(),
            InitializerError::SourceMismatch
        );
        assert!(wrong.consumed());
    }
}
