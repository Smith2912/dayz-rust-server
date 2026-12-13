//! Pinned offline preflight, source models and an owned mission foundation.
//! None of these entry points starts a game listener or establishes client readiness.
pub mod alpha_inputs;
pub mod alpha_mission;
pub mod ce_events;
pub mod horticulture;
pub mod lifespan;
pub mod mod_loader;
pub mod owned_lifecycle;
#[cfg(any(windows, target_os = "linux"))]
pub mod server_runtime_windows;
pub mod synthetic_pbo;
use dayz_config::{ConfigPackage, DeclaredValue, QueryLimits};
use dayz_enforce::dispatcher::{
    self, CallerCreationPlan, CallerProfile, DispatcherPlan, DispatcherRef, DispatcherSession,
};
use dayz_enforce::mission_entry::factory::controlled::{
    IncompleteInitializers, InitializerAttempt, InitializerError, InitializerLimits,
    InitializerPolicy,
};
use dayz_enforce::mission_entry::factory::{FactoryLimits, FactoryPlan, prepare_factory};
use dayz_enforce::mission_entry::{
    ControlledMissionHost, MissionDate, MissionExecutionReport, MissionExecutionStatus,
    MissionLimits, MissionMainSource, MissionPrepareError, MissionPrepareLimits,
    NullHiveSnapshotError, execute_mission_main, prepare_mission_main,
    run_null_hive_world_snapshot,
};
use dayz_enforce::plugin_partial::{self, PartialSession};
use dayz_pbo::SharedPinnedPackage;
use dayz_world::{DisposableWorld, WorldCommitError, WorldId};
use serde::Serialize;
use std::{
    cell::Cell,
    fmt,
    fs::File,
    io::{self, Read},
    path::Path,
};

pub const PACKAGE_LIMIT: usize = 16 * 1024 * 1024;
pub const MISSION_LIMIT: usize = 64 * 1024;
pub const BIN_SHA256: [u8; 32] = [
    10, 171, 129, 248, 117, 123, 125, 116, 23, 67, 135, 111, 245, 45, 235, 40, 229, 194, 244, 226,
    52, 166, 222, 163, 188, 183, 107, 125, 188, 162, 180, 211,
];
pub const SCRIPTS_SHA256: [u8; 32] = [
    255, 10, 215, 238, 82, 151, 199, 93, 167, 67, 100, 86, 154, 131, 11, 192, 34, 51, 21, 192, 19,
    21, 121, 160, 193, 26, 120, 117, 214, 76, 178, 226,
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stage {
    ReadBin,
    ReadScripts,
    ReadMission,
    BinPackage,
    ScriptsPackage,
    BinConfig,
    ScriptsConfig,
    BinQuery,
    ScriptsQuery,
    MissionSource,
    MissionPrepare,
}
#[derive(Debug)]
pub struct Error {
    pub stage: Stage,
    pub detail: String,
}
impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:?}: {}", self.stage, self.detail)
    }
}
impl std::error::Error for Error {}
fn fail(stage: Stage, e: impl fmt::Display) -> Error {
    Error {
        stage,
        detail: e.to_string(),
    }
}

#[derive(Debug, Serialize)]
pub struct DeclaredArray {
    pub path: &'static str,
    pub values: Vec<String>,
    pub package_value_span: std::ops::Range<usize>,
}
#[derive(Debug, Serialize)]
pub struct Report {
    pub profile: &'static str,
    pub bin_sha256: [u8; 32],
    pub scripts_sha256: [u8; 32],
    pub mission_sha256: [u8; 32],
    pub scripts_shared_owner: bool,
    pub declarations: [DeclaredArray; 2],
    pub mission_prepared_nodes: usize,
    pub mission_prepared_functions: usize,
    pub mission_prepared_locals: usize,
    pub mission_ir_charged_bytes: usize,
    pub unsupported_stages: [&'static str; 7],
}

/// Bounded read, consuming no more than limit + 1 bytes. Does not open a listener.
pub fn read_bounded(mut reader: impl Read, limit: usize) -> io::Result<Vec<u8>> {
    let mut output = Vec::new();
    let mut chunk = [0u8; 8192];
    loop {
        let remaining = limit.saturating_sub(output.len());
        let want = chunk.len().min(remaining.saturating_add(1));
        let n = reader.read(&mut chunk[..want])?;
        if n == 0 {
            return Ok(output);
        }
        if n > remaining {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "input exceeds limit",
            ));
        }
        output
            .try_reserve(n)
            .map_err(|_| io::Error::other("input allocation failed"))?;
        output.extend_from_slice(&chunk[..n]);
    }
}

fn declared(
    config: &ConfigPackage,
    path: &[&[u8]],
    name: &'static str,
    stage: Stage,
) -> Result<DeclaredArray, Error> {
    let result = config
        .compiled_view()
        .query_declared(path, QueryLimits::default())
        .map_err(|e| fail(stage, e))?;
    let DeclaredValue::StringArray(array) = result.value.value else {
        return Err(fail(stage, "declared value is not a string array"));
    };
    if array.len() > 256 {
        return Err(fail(stage, "array exceeds preflight bound"));
    }
    let mut values = Vec::new();
    values
        .try_reserve_exact(array.len())
        .map_err(|_| fail(stage, "array allocation failed"))?;
    for item in array {
        if item.bytes.len() > 256 {
            return Err(fail(stage, "string exceeds preflight bound"));
        }
        let text = std::str::from_utf8(item.bytes)
            .map_err(|_| fail(stage, "non-UTF8 string unsupported"))?;
        let mut owned = String::new();
        owned
            .try_reserve_exact(text.len())
            .map_err(|_| fail(stage, "string allocation failed"))?;
        owned.push_str(text);
        values.push(owned);
    }
    Ok(DeclaredArray {
        path: name,
        values,
        package_value_span: result.value.package_value_span,
    })
}

/// Source-owned, one-attempt controlled session; not a native startup.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionState {
    Admitted,
    ControlledMainCompleted,
    AttemptFailed,
}

/// This controlled session has no supported native startup continuation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ContinuationStatus {
    MainNotCompleted,
    UnsupportedNextStage,
}

#[derive(Debug)]
pub enum AttemptError {
    AlreadyAttempted,
    Preparation(MissionPrepareError),
}

/// Result of a controlled null-Hive source attempt, not a ready world.
#[derive(Debug)]
pub struct DisposableAttempt {
    pub report: MissionExecutionReport,
    pub date_applied: bool,
}

#[derive(Debug)]
pub enum DisposableAttemptError {
    Evaluation(NullHiveSnapshotError<AttemptError>),
    Commit(WorldCommitError),
}

/// Factory admission is separate from the main attempt and never creates a mission.
#[derive(Debug)]
pub enum FactoryAdmissionError {
    AlreadyAttempted,
    MainNotBound,
    WrongWorld,
    Preparation(MissionPrepareError),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FactoryAdmissionOutcome {
    UnsupportedConstruction,
}

#[derive(Debug)]
pub enum ScopedInitializerError {
    AlreadyAttempted,
    NotPrepared,
    WrongSource,
    Preparation(MissionPrepareError),
    Initializers(InitializerError),
}

/// Explicitly hypothetical composition, not native initialization order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScopedCallerPolicy {
    SelectedInitializersThenIsolatedCaller,
}

#[derive(Debug)]
pub enum ScopedCallerError {
    Initializers(ScopedInitializerError),
    Dispatcher(dispatcher::Error),
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum ScopePhase {
    Fresh,
    Prepared,
    Consumed,
}

/// Retains an exclusive borrow of the actual world and the admitted source.
/// This scope is a Rust policy and is not a constructed mission.
/// ```compile_fail
/// use dayz_bootstrap::AdmittedStartup;
/// use dayz_world::DisposableWorld;
/// fn cannot_replace(startup: &mut AdmittedStartup, world: &mut DisposableWorld) {
///     let scope = startup.begin_disposable_initializers_once(world).unwrap();
///     world.set_date([2026, 1, 1, 0, 0]);
///     drop(scope);
/// }
/// ```
/// ```compile_fail
/// use dayz_bootstrap::AdmittedStartup;
/// use dayz_enforce::mission_entry::factory::FactoryLimits;
/// use dayz_world::DisposableWorld;
/// fn plan_cannot_outlive_scope(startup: &mut AdmittedStartup, world: &mut DisposableWorld) {
///     let plan = {
///         let scope = startup.begin_disposable_initializers_once(world).unwrap();
///         scope.prepare_plan(FactoryLimits::default()).unwrap()
///     };
///     drop(plan);
/// }
/// ```
#[derive(Debug)]
pub struct ConstructionScope<'a> {
    _world: &'a mut DisposableWorld,
    source: &'a MissionMainSource,
    phase: Cell<ScopePhase>,
}

/// Owned controlled state tied to both its plan and the actual world scope.
#[derive(Debug)]
pub struct ScopedIncomplete<'scope, 'plan, 'src> {
    _scope: &'scope ConstructionScope<'scope>,
    state: IncompleteInitializers<'plan, 'src>,
}

/// Holds the incomplete state and a private, isolated Rust dispatcher session.
/// Neither the dispatcher reference nor the world borrow can be extracted.
/// ```compile_fail
/// use dayz_bootstrap::{AdmittedStartup, ScopedCallerPolicy};
/// use dayz_enforce::mission_entry::factory::{FactoryLimits, controlled::InitializerLimits};
/// use dayz_world::DisposableWorld;
/// fn cannot_release_world(startup: &mut AdmittedStartup, world: &mut DisposableWorld) {
///     let scope = startup.begin_disposable_initializers_once(world).unwrap();
///     let plan = scope.prepare_plan(FactoryLimits::default()).unwrap();
///     let state = scope.run_with_caller(&plan, ScopedCallerPolicy::SelectedInitializersThenIsolatedCaller,
///         InitializerLimits { max_objects: 7, fail_before_step: None }, 1).unwrap();
///     world.set_date([2026, 1, 1, 0, 0]);
///     drop(state);
/// }
/// ```
#[derive(Debug)]
pub struct ScopedCallerIncomplete<'scope, 'plan, 'src> {
    initializers: ScopedIncomplete<'scope, 'plan, 'src>,
    caller: DispatcherRef,
    dispatcher: DispatcherSession,
    policy: ScopedCallerPolicy,
}

/// Partial plugin state, retaining the caller and actual world scope.
/// No plugin registration, native host or mission readiness is exposed.
/// ```compile_fail
/// use dayz_bootstrap::{AdmittedStartup, ScopedCallerPolicy};
/// use dayz_enforce::{mission_entry::factory::{FactoryLimits, controlled::InitializerLimits}, plugin_partial};
/// use dayz_world::DisposableWorld;
/// fn cannot_release_world(startup: &mut AdmittedStartup, world: &mut DisposableWorld) {
///     let scope = startup.begin_disposable_initializers_once(world).unwrap();
///     let plan = scope.prepare_plan(FactoryLimits::default()).unwrap();
///     let caller = scope.run_with_caller(&plan, ScopedCallerPolicy::SelectedInitializersThenIsolatedCaller,
///         InitializerLimits { max_objects: 7, fail_before_step: None }, 1).unwrap();
///     let plugins = caller.with_partial_plugins(plugin_partial::Policy::FreshIsolatedPartial,
///         plugin_partial::Limits { max_steps: 3, fail_before_step: None }).unwrap();
///     world.set_date([2026, 1, 1, 0, 0]);
///     drop(plugins);
/// }
/// ```
#[derive(Debug)]
pub struct ScopedPluginIncomplete<'scope, 'plan, 'src> {
    caller: ScopedCallerIncomplete<'scope, 'plan, 'src>,
    plugin: PartialSession<'plan, 'src>,
}

/// Retains the actual scoped state and any registered prefix after a terminal
/// registration attempt. A successful sequence still stops before host insertion.
#[derive(Debug)]
pub struct ScopedRegistrationResult<'scope, 'plan, 'src> {
    state: ScopedPluginIncomplete<'scope, 'plan, 'src>,
    outcome:
        Result<plugin_partial::sequence::SequenceProgress, plugin_partial::sequence::SequenceError>,
}
impl<'scope, 'plan, 'src> ScopedRegistrationResult<'scope, 'plan, 'src> {
    /// Copy the pending request's bounded context into an isolated fixture
    /// model. Replies affect only that model; the actual recipe remains pending.
    /// The returned data owns no world, recipe, frame or native response.
    /// Borrowed request views remain tied to the detached model.
    /// ```compile_fail
    /// use dayz_enforce::plugin_partial::recipes_seed::fixture_wrapper::{FixtureRequestView, FixtureWrapperModel};
    /// fn escape(model: &FixtureWrapperModel) -> FixtureRequestView<'static> {
    ///     model.next_request().unwrap()
    /// }
    /// ```
    /// ```compile_fail
    /// use dayz_enforce::plugin_partial::recipes_seed::fixture_wrapper::{FixtureReply, FixtureWrapperModel};
    /// fn held(mut model: FixtureWrapperModel) {
    ///     let request = model.next_request().unwrap();
    ///     let token = request.token();
    ///     model.accept_reply(&token, FixtureReply::Normal { output: &[], provenance: "synthetic" }).unwrap();
    ///     drop(request);
    /// }
    /// ```
    pub fn prepare_fixture_ancestry_model(
        &self,
        policy: plugin_partial::recipes_seed::fixture_wrapper::FixturePolicy,
        limits: plugin_partial::recipes_seed::fixture_wrapper::FixtureLimits,
        identity: plugin_partial::recipes_seed::fixture_wrapper::FixtureIdentity<'_>,
    ) -> Result<
        plugin_partial::recipes_seed::fixture_wrapper::FixtureWrapperModel,
        plugin_partial::recipes_seed::fixture_wrapper::FixtureError,
    > {
        use plugin_partial::recipes_seed::fixture_wrapper::{FixtureError, FixtureWrapperModel};
        let seed = self.partial_recipes_seed().ok_or(FixtureError::Context)?;
        let frame = seed
            .split_frame_view()
            .map_err(|_| FixtureError::Context)?
            .ok_or(FixtureError::Context)?;
        FixtureWrapperModel::from_pending(
            self.state.plugin.source_plan(),
            &frame.request(),
            policy,
            limits,
            identity,
        )
    }
    /// Retain the next recipe's initialized prefix and an uninvoked native
    /// request in the same world scope. This supplies no ancestry response.
    /// A borrowed pending frame prevents mutable continuation.
    /// ```compile_fail
    /// use dayz_bootstrap::ScopedRegistrationResult;
    /// use dayz_enforce::plugin_partial::recipes_seed::{PrefixLimits, PrefixPolicy};
    /// fn held(mut state: ScopedRegistrationResult<'_, '_, '_>) {
    ///     let frame = state.partial_recipes_seed().unwrap().split_frame_view().unwrap();
    ///     state.begin_split_prefix(PrefixPolicy::PinnedNonNullReceiverEmptyInsertBinary32, PrefixLimits::default()).unwrap();
    ///     drop(frame);
    /// }
    /// ```
    pub fn begin_split_prefix(
        &mut self,
        policy: plugin_partial::recipes_seed::PrefixPolicy,
        limits: plugin_partial::recipes_seed::PrefixLimits,
    ) -> Result<
        plugin_partial::recipes_seed::PrefixProgress,
        plugin_partial::recipes_seed::PrefixError,
    > {
        self.state.plugin.begin_split_prefix_once(policy, limits)
    }
    /// Append the admitted single-metadata/default recipe batch under its
    /// explicit empty-insertion policy, stopping before any ancestry host.
    pub fn continue_recipe_animation_batch(
        &mut self,
        policy: plugin_partial::recipes_seed::AnimationBatchPolicy,
        limits: plugin_partial::recipes_seed::AnimationBatchLimits,
    ) -> Result<
        plugin_partial::recipes_seed::AnimationBatchProgress,
        plugin_partial::recipes_seed::AnimationBatchError,
    > {
        self.state
            .plugin
            .continue_recipe_animation_batch_once(policy, limits)
    }
    /// Parse and append the fixed admitted literal-initializer batch. All entries
    /// are staged before publication; this does not complete RecipesManager.
    pub fn continue_recipe_batch(
        &mut self,
        policy: plugin_partial::recipes_seed::BatchPolicy,
        limits: plugin_partial::recipes_seed::BatchLimits,
    ) -> Result<plugin_partial::recipes_seed::BatchProgress, plugin_partial::recipes_seed::BatchError>
    {
        self.state.plugin.continue_recipe_batch_once(policy, limits)
    }
    /// Append the next admitted recipe to the existing partial authority.
    /// RecipesManager remains incomplete; no native recipe or gameplay is run.
    /// A guarded aggregate view prevents mutable continuation while it is held.
    /// ```compile_fail
    /// use dayz_bootstrap::ScopedRegistrationResult;
    /// use dayz_enforce::plugin_partial::recipes_seed::{ContinuationLimits, ContinuationPolicy};
    /// fn hold_view(mut state: ScopedRegistrationResult<'_, '_, '_>) {
    ///     let seed = state.partial_recipes_seed().unwrap();
    ///     let view = seed.registration_view().unwrap();
    ///     state.continue_recipes(ContinuationPolicy::FieldInitBaseDerivedSymbolicBinary32, ContinuationLimits {
    ///         max_recipe_entries: 2, max_name_entries: 2, max_total_ingredient_values: 29,
    ///         max_total_sound_values: 29, max_helper_events: 31,
    ///         max_result_slots_per_recipe: 10, max_operations: 63, fail_before_commit: false,
    ///     }).unwrap();
    ///     drop(view);
    /// }
    /// ```
    pub fn continue_recipes(
        &mut self,
        policy: plugin_partial::recipes_seed::ContinuationPolicy,
        limits: plugin_partial::recipes_seed::ContinuationLimits,
    ) -> Result<
        plugin_partial::recipes_seed::ContinuationProgress,
        plugin_partial::recipes_seed::ContinuationError,
    > {
        self.state.plugin.continue_recipes_once(policy, limits)
    }
    /// Retain only the first recipe's partial eighth-constructor state. Success
    /// remains incomplete and cannot publish a RecipesManager plugin.
    /// ```compile_fail
    /// use dayz_bootstrap::ScopedRegistrationResult;
    /// use dayz_enforce::plugin_partial::recipes_seed::{Limits, Policy, PartialRecipesSeed};
    /// fn escape<'w, 'p, 's>(mut state: ScopedRegistrationResult<'w, 'p, 's>) -> &'w PartialRecipesSeed {
    ///     state.begin_first_recipe(Policy::FieldInitBaseDerivedFreshSymbolicBinary32, Limits {
    ///         max_phase_objects: 7, max_recipe_entries: 1, max_name_entries: 1,
    ///         max_ingredient_values: 3, max_result_slots: 10, max_manager_fixed_slots: 534,
    ///         fail_before_publish: false,
    ///     }).unwrap()
    /// }
    /// ```
    pub fn begin_first_recipe(
        &mut self,
        policy: plugin_partial::recipes_seed::Policy,
        limits: plugin_partial::recipes_seed::Limits,
    ) -> Result<
        &plugin_partial::recipes_seed::PartialRecipesSeed,
        plugin_partial::recipes_seed::SeedError,
    > {
        self.state.plugin.begin_first_recipe_once(policy, limits)
    }
    pub fn partial_recipes_seed(
        &self,
    ) -> Option<&plugin_partial::recipes_seed::PartialRecipesSeed> {
        self.state.plugin.partial_recipes_seed()
    }
    /// Non-owning diagnostics cannot retain or revive recipe construction state.
    pub fn recipe_seed_probe(&self) -> Option<plugin_partial::recipes_seed::SeedProbe> {
        self.state.plugin.recipe_seed_probe()
    }
    /// Retain the seventh source-derived object and its same-session pending
    /// system timer request. This does not execute a clock or callback.
    /// A target reference cannot escape its owning scoped state.
    /// ```compile_fail
    /// use dayz_bootstrap::ScopedRegistrationResult;
    /// use dayz_enforce::plugin_partial::objects_interaction::{Limits, Policy, ObjectsInteractionManager};
    /// fn escape<'w, 'p, 's>(mut state: ScopedRegistrationResult<'w, 'p, 's>) -> &'w ObjectsInteractionManager {
    ///     state.construct_objects_interaction(Policy::PendingOnly, Limits {
    ///         max_phase_objects: 7, max_pending_requests: 1, fail_after_queue_insert: false,
    ///     }).unwrap()
    /// }
    /// ```
    pub fn construct_objects_interaction(
        &mut self,
        policy: plugin_partial::objects_interaction::Policy,
        limits: plugin_partial::objects_interaction::Limits,
    ) -> Result<
        &plugin_partial::objects_interaction::ObjectsInteractionManager,
        plugin_partial::objects_interaction::Error,
    > {
        self.state
            .plugin
            .construct_objects_interaction_once(policy, limits)
    }
    /// Weak diagnostic access cannot retain the queue, timer or target beyond
    /// this world's exclusive initializer scope.
    pub fn timer_queue_probe(&self) -> plugin_partial::objects_interaction::TimerQueueProbe {
        self.state.plugin.timer_queue_probe()
    }
    /// Continue after the retained Lifespan object, preserving its exact profile
    /// and numeric/provenance qualifiers on the Variables object.
    pub fn construct_variables(
        &mut self,
        policy: plugin_partial::variables::Policy,
        limits: plugin_partial::variables::Limits,
    ) -> Result<&plugin_partial::variables::Variables, plugin_partial::variables::Error> {
        self.state.plugin.construct_variables_once(policy, limits)
    }
    /// Continue with the source-ordered Lifespan loader under the host's explicit
    /// config profile. Native effective configuration and hooks are unproved.
    pub fn construct_lifespan<H: plugin_partial::lifespan::ConfigHost>(
        &mut self,
        policy: plugin_partial::lifespan::Policy,
        host: &mut H,
        limits: plugin_partial::lifespan::Limits,
    ) -> Result<&plugin_partial::lifespan::Lifespan, plugin_partial::lifespan::Error> {
        self.state
            .plugin
            .construct_lifespan_once(policy, host, limits)
    }
    /// Retain the selected MessageManager's initial receiver collections after
    /// the three-object prefix. No receiver, subscription or native hook is run.
    pub fn construct_message_manager(
        &mut self,
        policy: plugin_partial::construction::ConstructionPolicy,
        limits: plugin_partial::message_manager::MessageLimits,
    ) -> Result<
        &plugin_partial::message_manager::MessageManager,
        plugin_partial::construction::ConstructionError,
    > {
        self.state
            .plugin
            .construct_message_manager_once(policy, limits)
    }
    /// Continue the selected controlled spawn prefix after Horticulture.
    /// Derived Repairing has no declared payload; native base effects are unproved.
    pub fn construct_repairing(
        &mut self,
        policy: plugin_partial::construction::ConstructionPolicy,
        limits: plugin_partial::construction::ConstructionLimits,
    ) -> Result<
        &plugin_partial::construction::Repairing,
        plugin_partial::construction::ConstructionError,
    > {
        self.state.plugin.construct_repairing_once(policy, limits)
    }
    /// Retain the source-derived notifier maps after the Repairing prefix.
    /// Default-null/container behavior is explicit controlled Rust policy.
    pub fn construct_player_status(
        &mut self,
        policy: plugin_partial::construction::ConstructionPolicy,
        limits: plugin_partial::construction::ConstructionLimits,
    ) -> Result<
        &plugin_partial::construction::PlayerStatus,
        plugin_partial::construction::ConstructionError,
    > {
        self.state
            .plugin
            .construct_player_status_once(policy, limits)
    }
    /// Construct the first source-qualified Horticulture object using a concrete
    /// controlled config host. Native Spawn/cast and inherited OnInit are unmodeled.
    pub fn construct_horticulture<H: plugin_partial::horticulture::ConfigHost>(
        &mut self,
        policy: plugin_partial::horticulture::ConstructionPolicy,
        host: &mut H,
        limits: plugin_partial::horticulture::ConstructionLimits,
    ) -> Result<
        &plugin_partial::horticulture::Horticulture,
        plugin_partial::horticulture::ConstructionError,
    > {
        self.state
            .plugin
            .construct_horticulture_once(policy, host, limits)
    }
    /// Install the private controlled callback only after complete registration.
    pub fn insert_lifecycle(
        &mut self,
        policy: plugin_partial::lifecycle::LifecyclePolicy,
    ) -> Result<plugin_partial::lifecycle::CallbackHandle, plugin_partial::lifecycle::LifecycleError>
    {
        self.state.plugin.insert_lifecycle_once(policy)
    }
    /// Explicit empty-plugin-map dispatch; no scheduler or plugin update is run.
    pub fn dispatch_lifecycle(
        &self,
        handle: &plugin_partial::lifecycle::CallbackHandle,
    ) -> Result<(), plugin_partial::lifecycle::LifecycleError> {
        self.state.plugin.dispatch_lifecycle(handle)
    }
    pub fn remove_lifecycle(
        &mut self,
        handle: &plugin_partial::lifecycle::CallbackHandle,
    ) -> Result<(), plugin_partial::lifecycle::LifecycleError> {
        self.state.plugin.remove_lifecycle(handle)
    }
    pub fn state(&self) -> &ScopedPluginIncomplete<'scope, 'plan, 'src> {
        &self.state
    }
    pub fn outcome(
        &self,
    ) -> &Result<plugin_partial::sequence::SequenceProgress, plugin_partial::sequence::SequenceError>
    {
        &self.outcome
    }
}

impl<'scope, 'plan, 'src> ScopedPluginIncomplete<'scope, 'plan, 'src> {
    /// Source-qualified symbolic registration under explicit stable host facts.
    /// The outcome owns the partial prefix even when resolution or limits fail.
    pub fn register_sequence(
        mut self,
        profile: plugin_partial::sequence::CompileProfile,
        facts: plugin_partial::RoleFacts,
        catalog: &mut plugin_partial::sequence::SourceCatalog<'_, '_>,
        limits: plugin_partial::sequence::SequenceLimits,
    ) -> ScopedRegistrationResult<'scope, 'plan, 'src> {
        let outcome = self
            .plugin
            .register_sequence_once(profile, facts, catalog, limits);
        ScopedRegistrationResult {
            state: self,
            outcome,
        }
    }
    /// Consume the partial state to attempt the one pinned controlled registration.
    /// The host catalog asserts Rust type identity; it is not a native resolver.
    pub fn register_first(
        mut self,
        policy: plugin_partial::RegistrationPolicy,
        facts: plugin_partial::RoleFacts,
        catalog: &plugin_partial::TypeCatalog,
        limits: plugin_partial::RegistrationLimits,
    ) -> Result<Self, plugin_partial::RegistrationError> {
        self.plugin
            .register_first_once(policy, facts, catalog, limits)?;
        Ok(self)
    }
    pub fn next_unsupported(&self) -> &dayz_enforce::mission_entry::MissionSpan {
        self.plugin.next_unsupported()
    }
    pub fn caller(&self) -> &ScopedCallerIncomplete<'scope, 'plan, 'src> {
        &self.caller
    }
    pub fn partial_manager(&self) -> &plugin_partial::PartialManager {
        self.plugin
            .global()
            .expect("successful construction installs the private partial manager")
    }
}
impl<'scope, 'plan, 'src> ScopedCallerIncomplete<'scope, 'plan, 'src> {
    /// Consume this controlled state and install a private partial plugin global.
    /// The selected order is Rust policy, not a claim about the original VM.
    pub fn with_partial_plugins(
        self,
        policy: plugin_partial::Policy,
        limits: plugin_partial::Limits,
    ) -> Result<ScopedPluginIncomplete<'scope, 'plan, 'src>, plugin_partial::Error> {
        let plan = self.initializers.state.source_plan();
        let mut plugin = PartialSession::prepare(plan)?;
        plugin.run_once(policy, limits)?;
        Ok(ScopedPluginIncomplete {
            caller: self,
            plugin,
        })
    }
    pub fn initializers(&self) -> &IncompleteInitializers<'plan, 'src> {
        self.initializers.initializers()
    }
    pub fn policy(&self) -> ScopedCallerPolicy {
        self.policy
    }
    pub fn caller_is_isolated(&self) -> bool {
        self.caller.is_isolated_pinned_caller()
    }
    pub fn caller_is_private_global(&self) -> bool {
        self.dispatcher
            .global()
            .is_some_and(|value| value.same_object(&self.caller))
    }
    pub fn boundary(&self) -> &'static str {
        "incomplete construction; plugin and other host effects unsupported"
    }
}

impl<'scope, 'plan, 'src> ScopedIncomplete<'scope, 'plan, 'src> {
    pub fn initializers(&self) -> &IncompleteInitializers<'plan, 'src> {
        &self.state
    }
}

impl ConstructionScope<'_> {
    /// Preparation consumes the scope's preparation opportunity, even on error.
    pub fn prepare_plan(
        &self,
        limits: FactoryLimits,
    ) -> Result<FactoryPlan<'_>, ScopedInitializerError> {
        if self.phase.replace(ScopePhase::Consumed) != ScopePhase::Fresh {
            return Err(ScopedInitializerError::AlreadyAttempted);
        }
        let plan =
            prepare_factory(self.source, limits).map_err(ScopedInitializerError::Preparation)?;
        self.phase.set(ScopePhase::Prepared);
        Ok(plan)
    }

    pub fn run<'scope, 'plan, 'src>(
        &'scope self,
        plan: &'plan FactoryPlan<'src>,
        policy: InitializerPolicy,
        limits: InitializerLimits,
    ) -> Result<ScopedIncomplete<'scope, 'plan, 'src>, ScopedInitializerError> {
        match self.phase.replace(ScopePhase::Consumed) {
            ScopePhase::Fresh => return Err(ScopedInitializerError::NotPrepared),
            ScopePhase::Consumed => return Err(ScopedInitializerError::AlreadyAttempted),
            ScopePhase::Prepared => {}
        }
        if !std::ptr::eq(plan.source(), self.source) {
            return Err(ScopedInitializerError::WrongSource);
        }
        let state = InitializerAttempt::new()
            .run(plan, policy, limits)
            .map_err(ScopedInitializerError::Initializers)?;
        Ok(ScopedIncomplete {
            _scope: self,
            state,
        })
    }

    /// Compose the selected C81 initializers then C68's isolated caller statement
    /// in this explicit Rust policy. This is not original VM ordering or a mission.
    /// The private dispatcher capacity is caller-bounded; failure drops local state.
    pub fn run_with_caller<'scope, 'plan, 'src>(
        &'scope self,
        plan: &'plan FactoryPlan<'src>,
        policy: ScopedCallerPolicy,
        limits: InitializerLimits,
        max_dispatchers: usize,
    ) -> Result<ScopedCallerIncomplete<'scope, 'plan, 'src>, ScopedCallerError> {
        let initializers = self
            .run(plan, InitializerPolicy::InvokersThenDummyArray, limits)
            .map_err(ScopedCallerError::Initializers)?;
        let caller_plan = dispatcher::prepare_caller_creation(
            plan.source().shared_package().clone(),
            CallerProfile::IsolatedPinnedDeclarations,
        )
        .map_err(ScopedCallerError::Dispatcher)?;
        let mut dispatcher =
            DispatcherSession::new(max_dispatchers).map_err(ScopedCallerError::Dispatcher)?;
        let caller = caller_plan
            .execute(&mut dispatcher)
            .map_err(ScopedCallerError::Dispatcher)?;
        Ok(ScopedCallerIncomplete {
            initializers,
            caller,
            dispatcher,
            policy,
        })
    }
}
impl fmt::Display for AttemptError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::AlreadyAttempted => write!(f, "session attempt already consumed"),
            Self::Preparation(e) => write!(f, "mission preparation: {e}"),
        }
    }
}
impl std::error::Error for AttemptError {}

#[derive(Debug)]
pub struct AdmittedStartup {
    bin_config: ConfigPackage,
    scripts_config: ConfigPackage,
    source: MissionMainSource,
    report: Report,
    state: SessionState,
    completed_world: Option<WorldId>,
    factory_attempted: bool,
}
impl AdmittedStartup {
    /// Consume the shared factory attempt and bind the real world for the scope.
    pub fn begin_disposable_initializers_once<'a>(
        &'a mut self,
        world: &'a mut DisposableWorld,
    ) -> Result<ConstructionScope<'a>, FactoryAdmissionError> {
        self.consume_factory_attempt(world)?;
        Ok(ConstructionScope {
            _world: world,
            source: &self.source,
            phase: Cell::new(ScopePhase::Fresh),
        })
    }

    fn consume_factory_attempt(
        &mut self,
        world: &DisposableWorld,
    ) -> Result<(), FactoryAdmissionError> {
        if self.factory_attempted {
            return Err(FactoryAdmissionError::AlreadyAttempted);
        }
        self.factory_attempted = true;
        let owner = self
            .completed_world
            .as_ref()
            .ok_or(FactoryAdmissionError::MainNotBound)?;
        if *owner != world.owner_id() {
            return Err(FactoryAdmissionError::WrongWorld);
        }
        Ok(())
    }
    /// Stage a null-Hive attempt, then commit its date to this same owner.
    /// A committed evaluator report is not a world/mission readiness signal.
    pub fn run_disposable_null_hive_once(
        &mut self,
        world: &mut DisposableWorld,
        prepare_limits: MissionPrepareLimits,
        execution_limits: MissionLimits,
    ) -> Result<DisposableAttempt, DisposableAttemptError> {
        let snapshot = world.snapshot();
        let [year, month, day, hour, minute] = snapshot.date();
        let run = run_null_hive_world_snapshot(
            MissionDate {
                year,
                month,
                day,
                hour,
                minute,
            },
            |host| self.run_main_once(host, prepare_limits, execution_limits),
        )
        .map_err(DisposableAttemptError::Evaluation)?;
        let mut date_applied = false;
        if let Some(proposal) = run.proposal {
            let d = proposal.proposed;
            world
                .compare_and_apply(&snapshot, [d.year, d.month, d.day, d.hour, d.minute])
                .map_err(DisposableAttemptError::Commit)?;
            date_applied = true;
        }
        if run.report.status == MissionExecutionStatus::Completed && run.report.committed {
            self.completed_world = Some(world.owner_id());
        }
        Ok(DisposableAttempt {
            report: run.report,
            date_applied,
        })
    }
    /// Consume one controlled factory admission on the owner used by completed main.
    /// Same-owner date revisions are permitted by this Rust policy. No effects or
    /// mission handle are produced; constructor and host semantics remain unsupported.
    pub fn admit_disposable_factory_once(
        &mut self,
        world: &DisposableWorld,
        limits: FactoryLimits,
    ) -> Result<FactoryAdmissionOutcome, FactoryAdmissionError> {
        self.consume_factory_attempt(world)?;
        let plan =
            prepare_factory(&self.source, limits).map_err(FactoryAdmissionError::Preparation)?;
        match plan.boundary() {
            dayz_enforce::mission_entry::factory::ConstructionBoundary::UnsupportedConstruction => {
                Ok(FactoryAdmissionOutcome::UnsupportedConstruction)
            }
        }
    }
    /// Prepare an explicitly isolated Rust caller model; not native mission construction.
    pub fn prepare_caller_creation(
        &self,
        profile: CallerProfile,
    ) -> Result<CallerCreationPlan, dispatcher::Error> {
        dispatcher::prepare_caller_creation(self.scripts_config.shared_package().clone(), profile)
    }
    /// Prepare the pinned setter for controlled Rust state; no constructor runs.
    pub fn prepare_dispatcher_plan(&self) -> Result<DispatcherPlan, dispatcher::Error> {
        dispatcher::prepare_dispatcher(self.scripts_config.shared_package().clone())
    }
    /// Admit the pinned factory source without constructing a mission or advancing state.
    pub fn prepare_factory_plan(
        &self,
        limits: FactoryLimits,
    ) -> Result<FactoryPlan<'_>, MissionPrepareError> {
        prepare_factory(&self.source, limits)
    }
    pub fn admission_report(&self) -> &Report {
        &self.report
    }
    pub fn state(&self) -> SessionState {
        self.state
    }
    /// The source-profile result cannot advance into a native startup stage.
    pub fn continuation_status(&self) -> ContinuationStatus {
        if self.state == SessionState::ControlledMainCompleted {
            ContinuationStatus::UnsupportedNextStage
        } else {
            ContinuationStatus::MainNotCompleted
        }
    }
    /// The unchanged C45 admission list details the unsupported boundaries.
    pub fn unsupported_next_stages(&self) -> &[&'static str; 7] {
        &self.report.unsupported_stages
    }
    /// Actual shared-owner checks, not native package or process identity.
    pub fn ownership_is_consistent(&self) -> bool {
        self.scripts_config
            .shared_package()
            .shares_storage_with(self.source.shared_package())
            && !self
                .bin_config
                .shared_package()
                .shares_storage_with(self.source.shared_package())
    }
    /// Consumes the attempt before preparation; returns the original execution report.
    pub fn run_main_once(
        &mut self,
        host: &mut ControlledMissionHost,
        prepare_limits: MissionPrepareLimits,
        execution_limits: MissionLimits,
    ) -> Result<MissionExecutionReport, AttemptError> {
        if self.state != SessionState::Admitted {
            return Err(AttemptError::AlreadyAttempted);
        }
        self.state = SessionState::AttemptFailed;
        let program = prepare_mission_main(&self.source, prepare_limits)
            .map_err(AttemptError::Preparation)?;
        let result = execute_mission_main(&program, host, execution_limits);
        if result.status == MissionExecutionStatus::Completed && result.committed {
            self.state = SessionState::ControlledMainCompleted;
        }
        Ok(result)
    }
}

/// Prepare and retain all admitted owners. No original host operation is invoked.
pub fn admit(bin: Vec<u8>, scripts: Vec<u8>, mission: Vec<u8>) -> Result<AdmittedStartup, Error> {
    if mission.is_empty() || mission.len() > MISSION_LIMIT {
        return Err(fail(Stage::MissionSource, "mission input outside bound"));
    }
    let bin = SharedPinnedPackage::from_bytes(bin, &[BIN_SHA256])
        .map_err(|e| fail(Stage::BinPackage, e))?;
    let scripts = SharedPinnedPackage::from_bytes(scripts, &[SCRIPTS_SHA256])
        .map_err(|e| fail(Stage::ScriptsPackage, e))?;
    let bin_config =
        ConfigPackage::from_shared(bin.clone()).map_err(|e| fail(Stage::BinConfig, e))?;
    let scripts_config =
        ConfigPackage::from_shared(scripts.clone()).map_err(|e| fail(Stage::ScriptsConfig, e))?;
    let bin_decl = declared(
        &bin_config,
        &[b"CfgAddons", b"PreloadAddons", b"DayZ", b"list"],
        "CfgAddons.PreloadAddons.DayZ.list",
        Stage::BinQuery,
    )?;
    let scripts_decl = declared(
        &scripts_config,
        &[b"CfgPatches", b"DZ_Scripts", b"requiredAddons"],
        "CfgPatches.DZ_Scripts.requiredAddons",
        Stage::ScriptsQuery,
    )?;
    let source = MissionMainSource::from_shared(mission, scripts.clone())
        .map_err(|e| fail(Stage::MissionSource, e))?;
    let same = scripts_config
        .shared_package()
        .shares_storage_with(source.shared_package());
    if !same {
        return Err(fail(
            Stage::MissionSource,
            "shared scripts ownership mismatch",
        ));
    }
    let program = prepare_mission_main(&source, MissionPrepareLimits::default())
        .map_err(|e| fail(Stage::MissionPrepare, e))?;
    let report = Report {
        profile: "pinned-offline-startup-input-preflight-v1",
        bin_sha256: bin.actual_sha256(),
        scripts_sha256: scripts.actual_sha256(),
        mission_sha256: source.identity().mission_sha256,
        scripts_shared_owner: same,
        declarations: [bin_decl, scripts_decl],
        mission_prepared_nodes: program.node_count(),
        mission_prepared_functions: program.function_count(),
        mission_prepared_locals: program.local_count(),
        mission_ir_charged_bytes: program.charged_bytes(),
        unsupported_stages: [
            "addon discovery",
            "VFS and mount precedence",
            "config inheritance and merge",
            "complete module loading",
            "native hosts and mission execution",
            "world and economy startup",
            "network and client acceptance",
        ],
    };
    Ok(AdmittedStartup {
        bin_config,
        scripts_config,
        source,
        report,
        state: SessionState::Admitted,
        completed_world: None,
        factory_attempted: false,
    })
}

/// Existing C45 one-shot report, without running controlled main.
pub fn preflight(bin: Vec<u8>, scripts: Vec<u8>, mission: Vec<u8>) -> Result<Report, Error> {
    admit(bin, scripts, mission).map(|session| session.report)
}

pub fn preflight_files(bin: &Path, scripts: &Path, mission: &Path) -> Result<Report, Error> {
    fn load(path: &Path, limit: usize, stage: Stage) -> Result<Vec<u8>, Error> {
        let file = File::open(path).map_err(|e| fail(stage, e))?;
        read_bounded(file, limit).map_err(|e| fail(stage, e))
    }
    let bin = load(bin, PACKAGE_LIMIT, Stage::ReadBin)?;
    let scripts = load(scripts, PACKAGE_LIMIT, Stage::ReadScripts)?;
    let mission = load(mission, MISSION_LIMIT, Stage::ReadMission)?;
    preflight(bin, scripts, mission)
}
