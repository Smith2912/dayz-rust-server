//! A bounded Rust service lifecycle around the existing source-bound mission owner.
//! These phases are not native callbacks or a claim of terrain qualification.
use crate::alpha_mission::{
    AlphaMission, MissionDefinition, MissionSnapshot, PrepareHeightError, TickError,
};
use dayz_world::wrp32::Limits;
use serde::Serialize;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum ServicePhase {
    Owned,
    Initialized,
    Started,
    Stopped,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct Transition {
    pub from: ServicePhase,
    pub to: ServicePhase,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InvalidOrder {
    pub actual: ServicePhase,
    pub required: ServicePhase,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InitializeError {
    InvalidOrder(InvalidOrder),
    Prepare(PrepareHeightError),
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ServiceTickError {
    InvalidOrder(InvalidOrder),
    Tick(TickError),
}

#[derive(Debug, Clone, Serialize)]
pub struct LifecycleSnapshot {
    pub service_phase: ServicePhase,
    pub transitions: [Option<Transition>; 3],
    pub mission: MissionSnapshot,
}
#[derive(Debug, Clone, Serialize)]
pub struct StoppedReceipt {
    pub service_phase: ServicePhase,
    pub transitions: [Option<Transition>; 3],
    pub mission: MissionSnapshot,
}

// Private policy: mutations occur only after the real operation returns success.
#[derive(Debug)]
struct State {
    phase: ServicePhase,
    transitions: [Option<Transition>; 3],
    count: usize,
}
impl State {
    fn new() -> Self {
        Self {
            phase: ServicePhase::Owned,
            transitions: [None; 3],
            count: 0,
        }
    }
    fn require(&self, required: ServicePhase) -> Result<(), InvalidOrder> {
        if self.phase == required {
            Ok(())
        } else {
            Err(InvalidOrder {
                actual: self.phase,
                required,
            })
        }
    }
    fn advance(&mut self, to: ServicePhase) {
        debug_assert!(self.count < self.transitions.len());
        self.transitions[self.count] = Some(Transition {
            from: self.phase,
            to,
        });
        self.count += 1;
        self.phase = to;
    }
    fn initialize<E>(
        &mut self,
        operation: impl FnOnce() -> Result<(), E>,
    ) -> Result<(), InitPolicyError<E>> {
        self.require(ServicePhase::Owned)
            .map_err(InitPolicyError::InvalidOrder)?;
        operation().map_err(InitPolicyError::Operation)?;
        self.advance(ServicePhase::Initialized);
        Ok(())
    }
    fn start(&mut self) -> Result<(), InvalidOrder> {
        self.require(ServicePhase::Initialized)?;
        self.advance(ServicePhase::Started);
        Ok(())
    }
    fn tick<T, E>(
        &self,
        operation: impl FnOnce() -> Result<T, E>,
    ) -> Result<T, TickPolicyError<E>> {
        self.require(ServicePhase::Started)
            .map_err(TickPolicyError::InvalidOrder)?;
        operation().map_err(TickPolicyError::Operation)
    }
    fn stop(&mut self) {
        self.advance(ServicePhase::Stopped);
    }
}
enum InitPolicyError<E> {
    InvalidOrder(InvalidOrder),
    Operation(E),
}
enum TickPolicyError<E> {
    InvalidOrder(InvalidOrder),
    Operation(E),
}

/// Dynamic, unpinned mission state for arbitrary server maps and custom `init.c` files.
#[derive(Debug)]
struct DynamicMission {
    world_name: String,
    init_c_path: Option<PathBuf>,
    ticks: u64,
    elapsed_ms: u64,
    initialized: bool,
    running: bool,
}

impl DynamicMission {
    fn new(world_name: impl Into<String>, init_c_path: Option<PathBuf>) -> Self {
        Self {
            world_name: world_name.into(),
            init_c_path,
            ticks: 0,
            elapsed_ms: 0,
            initialized: false,
            running: true,
        }
    }

    fn initialize(&mut self, cancelled: &AtomicBool) -> Result<(), PrepareHeightError> {
        if self.initialized {
            return Err(PrepareHeightError::AlreadyPrepared);
        }
        if cancelled.load(Ordering::Relaxed) {
            return Err(PrepareHeightError::Decode(
                dayz_world::wrp32::DecodeError::Cancelled,
            ));
        }
        self.initialized = true;
        Ok(())
    }

    fn snapshot(&self) -> MissionSnapshot {
        MissionSnapshot {
            profile: "dynamic-owned-mission-v1",
            mission_lifecycle_running: self.running,
            server_ready: self.initialized && self.running,
            candidate_height_words: 0,
            tick_count: self.ticks,
            elapsed_ms: self.elapsed_ms,
            world_name: self.world_name.clone(),
            world_sha256: "dynamic",
            wrp_sha256: "dynamic",
            mission_definition: MissionDefinition {
                class_span: 0..0,
                factory_span: 0..0,
            },
            unavailable: [
                if self.init_c_path.is_some() {
                    "init_c_on_disk"
                } else {
                    "init_c_builtin"
                },
                "unpinned",
                "dynamic_map",
                "rust_simulation",
            ],
        }
    }

    fn tick(&mut self, elapsed_ms: u64) -> Result<MissionSnapshot, TickError> {
        if elapsed_ms > 60_000 {
            return Err(TickError::DurationLimit);
        }
        self.ticks = self.ticks.checked_add(1).ok_or(TickError::CounterOverflow)?;
        self.elapsed_ms = self
            .elapsed_ms
            .checked_add(elapsed_ms)
            .ok_or(TickError::CounterOverflow)?;
        Ok(self.snapshot())
    }

    fn shutdown(mut self) -> MissionSnapshot {
        self.running = false;
        self.snapshot()
    }
}

enum OwnedMissionInner {
    Alpha(AlphaMission),
    Dynamic(DynamicMission),
}

/// Retains the one existing mission; supports both pinned stock `AlphaMission` and unpinned
/// dynamic server missions (`new_dynamic`).
pub struct OwnedMissionLifecycle {
    mission: OwnedMissionInner,
    state: State,
}
impl OwnedMissionLifecycle {
    pub fn new(mission: AlphaMission) -> Self {
        Self {
            mission: OwnedMissionInner::Alpha(mission),
            state: State::new(),
        }
    }

    /// Creates an unpinned lifecycle for any map or custom `init.c` without requiring fixed
    /// ChernarusPlus hashes or exact 2788-byte `init.c` length.
    pub fn new_dynamic(world_name: impl Into<String>, init_c_path: Option<PathBuf>) -> Self {
        Self {
            mission: OwnedMissionInner::Dynamic(DynamicMission::new(world_name, init_c_path)),
            state: State::new(),
        }
    }

    pub fn initialize(
        &mut self,
        limits: Limits,
        cancelled: &AtomicBool,
    ) -> Result<(), InitializeError> {
        let mission = &mut self.mission;
        self.state
            .initialize(|| match mission {
                OwnedMissionInner::Alpha(m) => {
                    m.prepare_height_candidate(limits, cancelled).map(|_| ())
                }
                OwnedMissionInner::Dynamic(m) => m.initialize(cancelled),
            })
            .map_err(|e| match e {
                InitPolicyError::InvalidOrder(e) => InitializeError::InvalidOrder(e),
                InitPolicyError::Operation(e) => InitializeError::Prepare(e),
            })
    }
    pub fn start(&mut self) -> Result<(), InvalidOrder> {
        self.state.start()
    }
    pub fn tick(&mut self, elapsed_ms: u64) -> Result<MissionSnapshot, ServiceTickError> {
        let mission = &mut self.mission;
        self.state
            .tick(|| match mission {
                OwnedMissionInner::Alpha(m) => m.tick(elapsed_ms),
                OwnedMissionInner::Dynamic(m) => m.tick(elapsed_ms),
            })
            .map_err(|e| match e {
                TickPolicyError::InvalidOrder(e) => ServiceTickError::InvalidOrder(e),
                TickPolicyError::Operation(e) => ServiceTickError::Tick(e),
            })
    }
    pub fn snapshot(&self) -> LifecycleSnapshot {
        let mission = match &self.mission {
            OwnedMissionInner::Alpha(m) => m.snapshot(),
            OwnedMissionInner::Dynamic(m) => m.snapshot(),
        };
        LifecycleSnapshot {
            service_phase: self.state.phase,
            transitions: self.state.transitions,
            mission,
        }
    }
    pub fn shutdown(mut self) -> StoppedReceipt {
        self.state.stop();
        let mission = match self.mission {
            OwnedMissionInner::Alpha(m) => m.shutdown(),
            OwnedMissionInner::Dynamic(m) => m.shutdown(),
        };
        StoppedReceipt {
            service_phase: self.state.phase,
            transitions: self.state.transitions,
            mission,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;
    #[test]
    fn policy_order_rejects_reentry_and_calls_only_after_admission() {
        let mut state = State::new();
        let calls = Cell::new(0);
        assert!(state.start().is_err());
        assert!(matches!(
            state.tick(|| {
                calls.set(calls.get() + 1);
                Ok::<_, ()>(())
            }),
            Err(TickPolicyError::InvalidOrder(_))
        ));
        assert!(
            state
                .initialize(|| {
                    calls.set(calls.get() + 1);
                    Ok::<_, ()>(())
                })
                .is_ok()
        );
        assert!(matches!(
            state.initialize(|| {
                calls.set(calls.get() + 1);
                Ok::<_, ()>(())
            }),
            Err(InitPolicyError::InvalidOrder(_))
        ));
        assert_eq!(calls.get(), 1);
        assert!(state.start().is_ok());
        assert!(state.start().is_err());
        assert!(
            state
                .tick(|| {
                    calls.set(calls.get() + 1);
                    Ok::<_, ()>(())
                })
                .is_ok()
        );
        assert_eq!(calls.get(), 2);
        state.stop();
        assert_eq!(
            state.transitions,
            [
                Some(Transition {
                    from: ServicePhase::Owned,
                    to: ServicePhase::Initialized
                }),
                Some(Transition {
                    from: ServicePhase::Initialized,
                    to: ServicePhase::Started
                }),
                Some(Transition {
                    from: ServicePhase::Started,
                    to: ServicePhase::Stopped
                })
            ]
        );
    }
    #[test]
    fn failure_never_promotes_and_shutdown_is_bounded_from_each_phase() {
        for stop_at in 0..=2 {
            let mut state = State::new();
            assert!(matches!(
                state.initialize(|| Err::<(), _>("cancelled")),
                Err(InitPolicyError::Operation("cancelled"))
            ));
            assert_eq!(state.phase, ServicePhase::Owned);
            assert_eq!(state.transitions, [None; 3]);
            if stop_at >= 1 {
                assert!(state.initialize(|| Ok::<_, ()>(())).is_ok());
            }
            if stop_at >= 2 {
                state.start().unwrap();
                assert!(matches!(
                    state.tick(|| Err::<(), _>("tick failed")),
                    Err(TickPolicyError::Operation("tick failed"))
                ));
                assert_eq!(state.phase, ServicePhase::Started);
            }
            state.stop();
            assert_eq!(state.phase, ServicePhase::Stopped);
            assert_eq!(state.transitions.iter().flatten().count(), stop_at + 1);
        }
    }
    #[cfg(windows)]
    #[test]
    #[ignore = "requires DAYZ_ALPHA_SERVER_ROOT current-cohort inputs and world"]
    fn installed_owner_initialize_and_shutdown() {
        use crate::alpha_inputs::AlphaInputs;
        use std::{path::Path, sync::atomic::Ordering};
        let root =
            std::env::var_os("DAYZ_ALPHA_SERVER_ROOT").expect("DAYZ_ALPHA_SERVER_ROOT required");
        let root = Path::new(&root);
        let inputs = AlphaInputs::load_files(
            &root.join("dta/bin.pbo"),
            &root.join("dta/scripts.pbo"),
            &root.join("mpmissions/dayzOffline.chernarusplus/init.c"),
        )
        .expect("input admission");
        let mission = AlphaMission::start(inputs, &root.join("addons/worlds_chernarusplus.pbo"))
            .expect("mission owner");
        let mut service = OwnedMissionLifecycle::new(mission);
        let cancel = AtomicBool::new(true);
        assert!(matches!(
            service.initialize(Limits::default(), &cancel),
            Err(InitializeError::Prepare(_))
        ));
        assert_eq!(service.snapshot().service_phase, ServicePhase::Owned);
        assert_eq!(service.snapshot().mission.candidate_height_words, 0);
        cancel.store(false, Ordering::Relaxed);
        service
            .initialize(Limits::default(), &cancel)
            .expect("candidate preparation");
        assert!(service.snapshot().mission.candidate_height_words > 0);
        assert!(matches!(
            service.initialize(Limits::default(), &cancel),
            Err(InitializeError::InvalidOrder(_))
        ));
        service.start().unwrap();
        assert!(matches!(
            service.tick(60_001),
            Err(ServiceTickError::Tick(TickError::DurationLimit))
        ));
        assert_eq!(service.snapshot().service_phase, ServicePhase::Started);
        assert!(!service.tick(1).unwrap().server_ready);
        let receipt = service.shutdown();
        assert_eq!(receipt.service_phase, ServicePhase::Stopped);
        assert!(!receipt.mission.mission_lifecycle_running && !receipt.mission.server_ready);
    }
    #[cfg(windows)]
    #[test]
    #[ignore = "requires DAYZ_ALPHA_SERVER_ROOT current-cohort inputs and world"]
    fn installed_prepared_owner_is_not_silently_admitted() {
        use crate::alpha_inputs::AlphaInputs;
        use std::path::Path;
        let root =
            std::env::var_os("DAYZ_ALPHA_SERVER_ROOT").expect("DAYZ_ALPHA_SERVER_ROOT required");
        let root = Path::new(&root);
        let inputs = AlphaInputs::load_files(
            &root.join("dta/bin.pbo"),
            &root.join("dta/scripts.pbo"),
            &root.join("mpmissions/dayzOffline.chernarusplus/init.c"),
        )
        .expect("input admission");
        let mut mission =
            AlphaMission::start(inputs, &root.join("addons/worlds_chernarusplus.pbo"))
                .expect("mission owner");
        let cancel = AtomicBool::new(false);
        mission
            .prepare_height_candidate(Limits::default(), &cancel)
            .expect("candidate preparation");
        let mut service = OwnedMissionLifecycle::new(mission);
        assert!(matches!(
            service.initialize(Limits::default(), &cancel),
            Err(InitializeError::Prepare(
                PrepareHeightError::AlreadyPrepared
            ))
        ));
        assert_eq!(service.snapshot().service_phase, ServicePhase::Owned);
        let receipt = service.shutdown();
        assert_eq!(receipt.service_phase, ServicePhase::Stopped);
        assert!(!receipt.mission.server_ready);
    }
}
