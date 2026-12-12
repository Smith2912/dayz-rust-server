//! One controlled, incomplete CraftTorch registration; not a crafting runtime.
use super::*;
pub mod fixture_wrapper;
mod init_reader;
pub(crate) use init_reader::read_literal_init;
use serde::Serialize;
use std::{
    cell::{Cell, Ref, RefCell},
    rc::Weak,
};
fn source_matches(raw: &[u8], expected: &str) -> bool {
    format!("{:x}", Sha256::digest(raw)) == expected
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Policy {
    FieldInitBaseDerivedFreshSymbolicBinary32,
}
#[derive(Debug, Clone, Copy)]
pub struct Limits {
    pub max_phase_objects: usize,
    pub max_recipe_entries: usize,
    pub max_name_entries: usize,
    pub max_ingredient_values: usize,
    pub max_result_slots: usize,
    pub max_manager_fixed_slots: usize,
    pub fail_before_publish: bool,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SeedError {
    AlreadyAttempted,
    Prerequisite,
    WrongType,
    SourceMismatch,
    InvalidLimits,
    Capacity,
    Allocation,
    Injected,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ContinuationPolicy {
    FieldInitBaseDerivedSymbolicBinary32,
}
#[derive(Debug, Clone, Copy)]
pub struct ContinuationLimits {
    pub max_recipe_entries: usize,
    pub max_name_entries: usize,
    pub max_total_ingredient_values: usize,
    pub max_total_sound_values: usize,
    pub max_helper_events: usize,
    pub max_result_slots_per_recipe: usize,
    pub max_operations: usize,
    pub fail_before_commit: bool,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ContinuationError {
    AlreadyAttempted,
    MissingSeed,
    BorrowConflict,
    Prerequisite,
    WrongType,
    SourceMismatch,
    InvalidLimits,
    Capacity,
    Allocation,
    Unsupported,
    Injected,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContinuationProgress {
    pub registered_count: usize,
    pub next: MissionSpan,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BatchPolicy {
    PinnedLiteralInitBinary32,
}
#[derive(Debug, Clone, Copy)]
pub struct BatchLimits {
    pub max_member_bytes: usize,
    pub max_init_bytes: usize,
    pub max_body_bytes: usize,
    pub max_tokens: usize,
    pub max_tokens_per_body: usize,
    pub max_operations: usize,
    pub max_string_bytes: usize,
    pub max_recipe_entries: usize,
    pub max_name_entries: usize,
    pub max_total_ingredient_values: usize,
    pub max_total_sound_values: usize,
    pub max_helper_events: usize,
    pub max_result_slots_per_recipe: usize,
    pub fail_before_commit: bool,
}
impl Default for BatchLimits {
    fn default() -> Self {
        Self {
            max_member_bytes: 100_000,
            max_init_bytes: 100_000,
            max_body_bytes: 10_000,
            max_tokens: 100_000,
            max_tokens_per_body: 10_000,
            max_operations: 1080,
            max_string_bytes: 100_000,
            max_recipe_entries: 22,
            max_name_entries: 22,
            max_total_ingredient_values: 316,
            max_total_sound_values: 316,
            max_helper_events: 344,
            max_result_slots_per_recipe: 10,
            fail_before_commit: false,
        }
    }
}
/// Cumulative logical usage; string bytes count each newly owned payload copy,
/// including base name, class identity, map key and helper/state strings. Tokenizer
/// allocation, source buffers, vector capacity and allocator overhead are excluded.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct BatchUsage {
    pub member_bytes: usize,
    pub init_bytes: usize,
    pub max_body_bytes: usize,
    pub tokens: usize,
    pub max_body_tokens: usize,
    pub operations: usize,
    pub string_bytes: usize,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BatchError {
    AlreadyAttempted,
    MissingSeed,
    BorrowConflict,
    Prerequisite,
    WrongType,
    SourceMismatch,
    InvalidLimits,
    Capacity,
    Allocation,
    Unsupported,
    Injected,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BatchProgress {
    pub registered_count: usize,
    pub next: MissionSpan,
    pub usage: BatchUsage,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AnimationBatchPolicy {
    PinnedInitSuccessfulEmptyInsertBinary32,
}
#[derive(Debug, Clone, Copy)]
pub struct AnimationBatchLimits {
    pub batch: BatchLimits,
    pub max_metadata_objects: usize,
    pub max_metadata_per_recipe: usize,
    pub max_metadata_constructor_writes: usize,
    pub max_insert_at_calls: usize,
}
impl Default for AnimationBatchLimits {
    fn default() -> Self {
        Self {
            batch: BatchLimits {
                max_member_bytes: 100_000,
                max_init_bytes: 100_000,
                max_body_bytes: 10_000,
                max_tokens: 100_000,
                max_tokens_per_body: 10_000,
                max_operations: 1101,
                max_string_bytes: 100_000,
                max_recipe_entries: 43,
                max_name_entries: 43,
                max_total_ingredient_values: 614,
                max_total_sound_values: 614,
                max_helper_events: 666,
                max_result_slots_per_recipe: 10,
                fail_before_commit: false,
            },
            max_metadata_objects: 2,
            max_metadata_per_recipe: 1,
            max_metadata_constructor_writes: 6,
            max_insert_at_calls: 2,
        }
    }
}
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct AnimationBatchUsage {
    pub batch: BatchUsage,
    pub metadata_objects: usize,
    pub max_metadata_per_recipe: usize,
    pub metadata_constructor_writes: usize,
    pub insert_at_calls: usize,
    pub loop_bodies: usize,
    pub host_calls: usize,
}
pub type AnimationBatchError = BatchError;
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AnimationBatchProgress {
    pub registered_count: usize,
    pub next: MissionSpan,
    pub usage: AnimationBatchUsage,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PrefixPolicy {
    PinnedNonNullReceiverEmptyInsertBinary32,
}
#[derive(Debug, Clone, Copy)]
pub struct PrefixLimits {
    pub batch: BatchLimits,
    pub max_candidates: usize,
    pub max_metadata_objects: usize,
    pub max_metadata_constructor_writes: usize,
    pub max_insert_at_calls: usize,
    pub max_source_frames: usize,
    pub max_output_arrays: usize,
    pub max_output_slots: usize,
    pub max_output_bytes: usize,
    pub max_pending_requests: usize,
    pub max_pending_helpers: usize,
    pub max_host_calls: usize,
}
impl Default for PrefixLimits {
    fn default() -> Self {
        Self {
            batch: BatchLimits {
                max_member_bytes: 7000,
                max_init_bytes: 2000,
                max_body_bytes: 2000,
                max_tokens: 4000,
                max_tokens_per_body: 4000,
                max_operations: 21,
                max_string_bytes: 4000,
                max_recipe_entries: 43,
                max_name_entries: 43,
                max_total_ingredient_values: 618,
                max_total_sound_values: 618,
                max_helper_events: 670,
                max_result_slots_per_recipe: 10,
                fail_before_commit: false,
            },
            max_candidates: 1,
            max_metadata_objects: 2,
            max_metadata_constructor_writes: 6,
            max_insert_at_calls: 1,
            max_source_frames: 4,
            max_output_arrays: 1,
            max_output_slots: 0,
            max_output_bytes: 0,
            max_pending_requests: 1,
            max_pending_helpers: 1,
            max_host_calls: 0,
        }
    }
}
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PrefixUsage {
    pub batch: BatchUsage,
    pub completed_operations: usize,
    pub entered_operations: usize,
    pub completed_helpers: usize,
    pub pending_helpers: usize,
    pub candidates: usize,
    pub metadata_objects: usize,
    pub metadata_constructor_writes: usize,
    pub insert_at_calls: usize,
    pub source_frames: usize,
    pub output_arrays: usize,
    pub output_slots: usize,
    pub output_bytes: usize,
    pub pending_requests: usize,
    pub host_calls: usize,
}
pub type PrefixError = BatchError;
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PrefixProgress {
    pub active: MissionSpan,
    pub outer: MissionSpan,
    pub usage: PrefixUsage,
}

/// Source-unwritten, explicit source null, and assigned values remain distinct.
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub enum Slot<T> {
    Unwritten,
    Null,
    Value(T),
}
/// No native ItemBase identity can be constructed through this API.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct OpaqueItem {
    _private: (),
}
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct AnimationInfo {
    pub ingredient: String,
    pub animation_id: i32,
    pub item_visible: bool,
}
#[derive(Debug, Serialize)]
struct OpaqueCacheObject {
    _private: (),
}
#[derive(Debug, PartialEq, Eq, PartialOrd, Ord, Serialize)]
struct OpaqueRecipeType {
    _private: (),
}
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct IngredientState {
    pub alternatives: Vec<String>,
    pub sound_categories: Vec<String>,
    pub item: Slot<OpaqueItem>,
    pub sorted: Slot<OpaqueItem>,
    pub min_damage: Slot<f32>,
    pub max_damage: Slot<f32>,
    pub min_quantity: Slot<f32>,
    pub max_quantity: Slot<f32>,
    pub add_health: Slot<f32>,
    pub set_health: Slot<f32>,
    pub add_quantity: Slot<f32>,
    pub destroy: Slot<bool>,
    pub use_soft_skills: Slot<bool>,
}
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ResultState {
    pub item: Slot<String>,
    pub spawn_distance: f32,
    pub set_full_quantity: Slot<bool>,
    pub set_quantity: Slot<f32>,
    pub set_health: Slot<f32>,
    pub inherits_health: Slot<i32>,
    pub inherits_color: Slot<i32>,
    pub to_inventory: Slot<i32>,
    pub use_soft_skills: Slot<bool>,
    pub replaces_ingredient: Slot<i32>,
}
#[derive(Debug, PartialEq, Serialize)]
pub struct RecipeState {
    class_name: String,
    declaration_member: usize,
    declaration_start: usize,
    declaration_end: usize,
    id: Cell<Slot<i32>>,
    pub name: String,
    pub instant: Slot<bool>,
    pub animation_length: f32,
    pub specialty: f32,
    pub uid: i32,
    pub number_of_results: i32,
    pub anywhere_in_inventory: Slot<bool>,
    pub ingredients: [IngredientState; 2],
    pub results: [ResultState; 10],
    pub animation_infos: Vec<AnimationInfo>,
    pub ingredients_to_delete: Vec<OpaqueItem>,
}
pub type CraftTorch = RecipeState;
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub enum HelperEvent {
    InsertIngredient {
        index: usize,
        name: String,
        sound_category: String,
        uid: i32,
        show_item: bool,
    },
    InsertIngredientEx {
        index: usize,
        name: String,
        sound_category: String,
        uid: i32,
        show_item: bool,
    },
    AddResult {
        name: String,
    },
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum RegistrationEvent {
    TestPreviousIndex {
        previous: i32,
        limit: i32,
        exceeded: bool,
    },
    AppendRecipe {
        index: i32,
    },
    AssignManagerIndex {
        index: i32,
    },
    SetRecipeId {
        index: i32,
    },
    ResolveSymbolicClassName {
        name: &'static str,
    },
    InsertName {
        name: &'static str,
        index: i32,
    },
}
#[derive(Debug, Serialize)]
pub struct ManagerScaffold {
    pub max_number_of_recipes: i32,
    pub max_concurrent_recipes: i32,
    pub max_ingredients: i32,
    pub enable_debug_crafting: bool,
    pub registration_index: i32,
    pub resolved_recipes: Vec<Slot<i32>>,
    pub ingredients: Vec<Slot<OpaqueItem>>,
    pub ingredient_bit_mask: Vec<Slot<i32>>,
    pub ingredient_bit_mask_size: Vec<Slot<i32>>,
    pub bits_results: Vec<Slot<i32>>,
    pub ingredient1: Vec<Slot<OpaqueItem>>,
    pub ingredient2: Vec<Slot<OpaqueItem>>,
    pub ingredient3: Vec<Slot<OpaqueItem>>,
    pub sorted_ingredients: Vec<Slot<OpaqueItem>>,
    pub test_timer: Slot<()>,
    pub recipe_timer: Slot<()>,
    pub recipes_matched: Vec<i32>,
    pub cached_items: Vec<String>,
    // Empty typed Rust-owned static maps under the fresh isolated policy.
    recipe_cache: BTreeMap<String, OpaqueCacheObject>,
    initialized_items: BTreeMap<OpaqueRecipeType, bool>,
}
impl ManagerScaffold {
    pub fn recipe_cache_len(&self) -> usize {
        self.recipe_cache.len()
    }
    pub fn initialized_items_len(&self) -> usize {
        self.initialized_items.len()
    }
}
/// A seed is borrowed from its session and cannot escape it.
/// ```compile_fail
/// use dayz_enforce::plugin_partial::{PartialSession,recipes_seed::PartialRecipesSeed};
/// fn escape<'a,'p,'s>(session:&'a PartialSession<'p,'s>)->&'static PartialRecipesSeed {
///     session.partial_recipes_seed().unwrap()
/// }
/// ```
#[derive(Debug)]
pub struct PartialRecipesSeed {
    manager_type: Rc<PluginType>,
    upstream: Rc<objects_interaction::ObjectsInteractionManager>,
    recipe: Rc<CraftTorch>,
    state: RefCell<RecipeManagerState>,
    pre_registration_id: Slot<i32>,
    policy: Policy,
}
#[derive(Debug)]
struct RecipeManagerState {
    list: Vec<Rc<RecipeState>>,
    names: BTreeMap<String, i32>,
    scaffold: ManagerScaffold,
    helper_events: Vec<Vec<HelperEvent>>,
    registration_events: Vec<Vec<RegistrationEvent>>,
    pre_registration_ids: Vec<Slot<i32>>,
    split_frame: Option<Rc<SplitFrame>>,
}
#[derive(Debug)]
struct SplitFrame {
    candidate: Rc<RecipeState>,
    local: Rc<AnimationInfo>,
    output: Rc<Vec<String>>,
    request_output: Weak<Vec<String>>,
    completed: Vec<HelperEvent>,
    pending: HelperEvent,
    path: String,
    frames: Vec<MissionSpan>,
    active: MissionSpan,
    outer: MissionSpan,
}
/// Guarded modeled frame; no native work or response has occurred.
/// ```compile_fail
/// use dayz_enforce::plugin_partial::recipes_seed::{PartialRecipesSeed,SplitFrameView};
/// fn escape(seed:&PartialRecipesSeed)->SplitFrameView<'static> { seed.split_frame_view().unwrap().unwrap() }
/// ```
/// ```compile_fail
/// use dayz_enforce::plugin_partial::{PartialSession,recipes_seed::{PrefixPolicy,PrefixLimits}};
/// fn held(s:&mut PartialSession<'_, '_>,p:PrefixPolicy,l:PrefixLimits) {
///     let frame=s.partial_recipes_seed().unwrap().split_frame_view().unwrap();
///     s.begin_split_prefix_once(p,l).unwrap();
///     drop(frame);
/// }
/// ```
#[derive(Debug)]
pub struct SplitFrameView<'a> {
    frame: Ref<'a, SplitFrame>,
}
/// Borrowed view of the not-yet-invoked native request.
#[derive(Debug)]
pub struct PendingConfigRequestView<'a> {
    frame: &'a SplitFrame,
}
impl PendingConfigRequestView<'_> {
    pub fn path(&self) -> &str {
        &self.frame.path
    }
    pub fn class_name(&self) -> &str {
        &self.frame.local.ingredient
    }
    pub fn parent_name(&self) -> &str {
        &self.frame.candidate.animation_infos[0].ingredient
    }
    pub fn namespace_index(&self) -> usize {
        0
    }
    pub fn source_span(&self) -> &MissionSpan {
        &self.frame.active
    }
    pub fn output(&self) -> &[String] {
        &self.frame.output
    }
    pub fn uses_same_output(&self) -> bool {
        Weak::ptr_eq(
            &self.frame.request_output,
            &Rc::downgrade(&self.frame.output),
        )
    }
}
impl SplitFrameView<'_> {
    pub fn request(&self) -> PendingConfigRequestView<'_> {
        PendingConfigRequestView { frame: &self.frame }
    }
    pub fn candidate(&self) -> &RecipeState {
        &self.frame.candidate
    }
    pub fn local_metadata(&self) -> &AnimationInfo {
        &self.frame.local
    }
    pub fn completed_helpers(&self) -> &[HelperEvent] {
        &self.frame.completed
    }
    pub fn pending_helper(&self) -> &HelperEvent {
        &self.frame.pending
    }
    pub fn output(&self) -> &[String] {
        &self.frame.output
    }
    pub fn request_uses_same_output(&self) -> bool {
        Weak::ptr_eq(
            &self.frame.request_output,
            &Rc::downgrade(&self.frame.output),
        )
    }
    pub fn ingredient_alias(&self) -> &[String] {
        &self.frame.candidate.ingredients[1].alternatives
    }
    pub fn ingredient_alias_slot(&self) -> usize {
        1
    }
    pub fn animation_index(&self) -> usize {
        0
    }
    pub fn request_path(&self) -> &str {
        &self.frame.path
    }
    pub fn request_class(&self) -> &str {
        &self.frame.local.ingredient
    }
    pub fn request_parent(&self) -> &str {
        &self.frame.candidate.animation_infos[0].ingredient
    }
    pub fn namespace_index(&self) -> usize {
        0
    }
    pub fn active(&self) -> &MissionSpan {
        &self.frame.active
    }
    pub fn outer(&self) -> &MissionSpan {
        &self.frame.outer
    }
    pub fn frames(&self) -> &[MissionSpan] {
        &self.frame.frames
    }
}
#[derive(Debug, Clone)]
pub struct SplitFrameProbe {
    frame: Weak<SplitFrame>,
    candidate: Weak<RecipeState>,
    local: Weak<AnimationInfo>,
    output: Weak<Vec<String>>,
}
impl SplitFrameProbe {
    pub fn frame_is_live(&self) -> bool {
        self.frame.strong_count() > 0
    }
    pub fn candidate_is_live(&self) -> bool {
        self.candidate.strong_count() > 0
    }
    pub fn local_is_live(&self) -> bool {
        self.local.strong_count() > 0
    }
    pub fn output_is_live(&self) -> bool {
        self.output.strong_count() > 0
    }
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ViewError {
    BorrowConflict,
}
/// A guarded view cannot outlive its seed.
/// ```compile_fail
/// use dayz_enforce::plugin_partial::recipes_seed::{PartialRecipesSeed, RecipeManagerView};
/// fn escape<'a>(seed:&'a PartialRecipesSeed)->RecipeManagerView<'static> {
///     seed.registration_view().unwrap()
/// }
/// ```
/// A caller cannot continue mutably while retaining a view from that session.
/// ```compile_fail
/// use dayz_enforce::plugin_partial::{PartialSession,recipes_seed::{ContinuationPolicy,ContinuationLimits}};
/// fn hold(s:&mut PartialSession<'_, '_>, p:ContinuationPolicy, l:ContinuationLimits) {
///     let view=s.partial_recipes_seed().unwrap().registration_view().unwrap();
///     s.continue_recipes_once(p,l).unwrap();
///     let _=view.recipe_count();
/// }
/// ```
#[derive(Debug)]
pub struct RecipeManagerView<'a> {
    state: Ref<'a, RecipeManagerState>,
}
impl RecipeManagerView<'_> {
    pub fn recipe_at(&self, index: usize) -> Option<&RecipeState> {
        self.state.list.get(index).map(Rc::as_ref)
    }
    pub fn recipe_count(&self) -> usize {
        self.state.list.len()
    }
    pub fn names(&self) -> &BTreeMap<String, i32> {
        &self.state.names
    }
    pub fn scaffold(&self) -> &ManagerScaffold {
        &self.state.scaffold
    }
    pub fn helper_events(&self, index: usize) -> Option<&[HelperEvent]> {
        self.state.helper_events.get(index).map(Vec::as_slice)
    }
    pub fn registration_events(&self, index: usize) -> Option<&[RegistrationEvent]> {
        self.state.registration_events.get(index).map(Vec::as_slice)
    }
    pub fn current_registration_index(&self) -> i32 {
        self.state.scaffold.registration_index
    }
    pub fn pre_registration_id(&self, index: usize) -> Option<Slot<i32>> {
        self.state.pre_registration_ids.get(index).copied()
    }
}
impl PartialRecipesSeed {
    pub fn manager_type(&self) -> &PluginType {
        &self.manager_type
    }
    pub fn recipe(&self) -> &CraftTorch {
        &self.recipe
    }
    pub fn registration_view(&self) -> Result<RecipeManagerView<'_>, ViewError> {
        self.state
            .try_borrow()
            .map(|state| RecipeManagerView { state })
            .map_err(|_| ViewError::BorrowConflict)
    }
    pub fn recipe_probe(&self, index: usize) -> Result<Option<RecipeProbe>, ViewError> {
        let state = self
            .state
            .try_borrow()
            .map_err(|_| ViewError::BorrowConflict)?;
        Ok(state.list.get(index).map(|r| RecipeProbe(Rc::downgrade(r))))
    }
    pub fn split_frame_view(&self) -> Result<Option<SplitFrameView<'_>>, ViewError> {
        let state = self
            .state
            .try_borrow()
            .map_err(|_| ViewError::BorrowConflict)?;
        match Ref::filter_map(state, |state| state.split_frame.as_deref()) {
            Ok(frame) => Ok(Some(SplitFrameView { frame })),
            Err(_) => Ok(None),
        }
    }
    pub fn split_frame_probe(&self) -> Result<Option<SplitFrameProbe>, ViewError> {
        let state = self
            .state
            .try_borrow()
            .map_err(|_| ViewError::BorrowConflict)?;
        Ok(state.split_frame.as_ref().map(|f| SplitFrameProbe {
            frame: Rc::downgrade(f),
            candidate: Rc::downgrade(&f.candidate),
            local: Rc::downgrade(&f.local),
            output: Rc::downgrade(&f.output),
        }))
    }
    pub fn pre_registration_id(&self) -> Slot<i32> {
        self.pre_registration_id
    }
    pub fn policy(&self) -> Policy {
        self.policy
    }
    pub fn lifespan_scope(&self) -> lifespan::ProfileScope {
        self.upstream.lifespan_scope()
    }
    pub fn lifespan_numeric_policy(&self) -> lifespan::Policy {
        self.upstream.lifespan_numeric_policy()
    }
    pub fn lifespan_provenance(&self) -> &str {
        self.upstream.lifespan_provenance()
    }
}
/// Weak-only diagnostics cannot revive the seed or recipe.
#[derive(Debug, Clone)]
pub struct SeedProbe {
    seed: Weak<PartialRecipesSeed>,
    recipe: Weak<CraftTorch>,
}
#[derive(Debug, Clone)]
pub struct RecipeProbe(Weak<RecipeState>);
impl RecipeProbe {
    pub fn is_live(&self) -> bool {
        self.0.strong_count() > 0
    }
}
impl SeedProbe {
    pub fn seed_is_live(&self) -> bool {
        self.seed.strong_count() > 0
    }
    pub fn recipe_is_live(&self) -> bool {
        self.recipe.strong_count() > 0
    }
}

impl IngredientState {
    fn new() -> Self {
        Self {
            alternatives: Vec::new(),
            sound_categories: Vec::new(),
            item: Slot::Unwritten,
            sorted: Slot::Null,
            min_damage: Slot::Unwritten,
            max_damage: Slot::Unwritten,
            min_quantity: Slot::Unwritten,
            max_quantity: Slot::Unwritten,
            add_health: Slot::Unwritten,
            set_health: Slot::Unwritten,
            add_quantity: Slot::Unwritten,
            destroy: Slot::Unwritten,
            use_soft_skills: Slot::Unwritten,
        }
    }
}
impl ResultState {
    fn new() -> Self {
        Self {
            item: Slot::Unwritten,
            spawn_distance: 0.6_f32,
            set_full_quantity: Slot::Unwritten,
            set_quantity: Slot::Unwritten,
            set_health: Slot::Unwritten,
            inherits_health: Slot::Unwritten,
            inherits_color: Slot::Unwritten,
            to_inventory: Slot::Unwritten,
            use_soft_skills: Slot::Unwritten,
            replaces_ingredient: Slot::Unwritten,
        }
    }
}
impl RecipeState {
    pub fn id(&self) -> Slot<i32> {
        self.id.get()
    }
    pub fn symbolic_class_name(&self) -> &str {
        &self.class_name
    }
    pub fn source_declaration(&self) -> MissionSpan {
        MissionSpan::new(
            MissionOrigin::PackageMember(self.declaration_member),
            self.declaration_start..self.declaration_end,
        )
    }
    fn base(class_name: &str, member: usize, end: usize) -> Self {
        Self {
            class_name: class_name.into(),
            declaration_member: member,
            declaration_start: 0,
            declaration_end: end,
            id: Cell::new(Slot::Unwritten),
            name: "RecipeBase default name".into(),
            instant: Slot::Unwritten,
            animation_length: 1.0,
            specialty: 0.0,
            uid: 59,
            number_of_results: 0,
            anywhere_in_inventory: Slot::Unwritten,
            ingredients: std::array::from_fn(|_| IngredientState::new()),
            results: std::array::from_fn(|_| ResultState::new()),
            animation_infos: Vec::new(),
            ingredients_to_delete: Vec::new(),
        }
    }
    fn insert_ingredient(&mut self, index: usize, name: &str, events: &mut Vec<HelperEvent>) {
        self.ingredients[index].alternatives.push(name.into());
        self.ingredients[index].sound_categories.push(String::new());
        events.push(HelperEvent::InsertIngredient {
            index,
            name: name.into(),
            sound_category: String::new(),
            uid: self.uid,
            show_item: false,
        });
    }
    fn insert_ingredient_ex(
        &mut self,
        index: usize,
        name: &str,
        sound: &str,
        events: &mut Vec<HelperEvent>,
    ) {
        self.ingredients[index].alternatives.push(name.into());
        self.ingredients[index].sound_categories.push(sound.into());
        events.push(HelperEvent::InsertIngredientEx {
            index,
            name: name.into(),
            sound_category: sound.into(),
            uid: self.uid,
            show_item: false,
        });
    }
    fn add_result(&mut self, name: &str, events: &mut Vec<HelperEvent>) {
        self.results[self.number_of_results as usize].item = Slot::Value(name.into());
        self.number_of_results += 1;
        events.push(HelperEvent::AddResult { name: name.into() });
    }
    fn craft_torch_init(&mut self, events: &mut Vec<HelperEvent>) {
        self.name = "#STR_CraftTorch0".into();
        self.instant = Slot::Value(false);
        self.animation_length = 0.5;
        self.specialty = 0.02;
        for i in 0..2 {
            let x = &mut self.ingredients[i];
            x.min_damage = Slot::Value(-1.0);
            x.max_damage = Slot::Value(3.0);
            x.min_quantity = Slot::Value(1.0);
            x.max_quantity = Slot::Value(-1.0);
        }
        self.insert_ingredient(0, "Rag", events);
        {
            let x = &mut self.ingredients[0];
            x.add_health = Slot::Value(0.0);
            x.set_health = Slot::Value(-1.0);
            x.add_quantity = Slot::Value(0.0);
            x.destroy = Slot::Value(false);
            x.use_soft_skills = Slot::Value(false);
        }
        self.insert_ingredient(1, "WoodenStick", events);
        self.insert_ingredient(1, "Ammo_SharpStick", events);
        {
            let x = &mut self.ingredients[1];
            x.add_health = Slot::Value(0.0);
            x.set_health = Slot::Value(-1.0);
            x.add_quantity = Slot::Value(-1.0);
            x.destroy = Slot::Value(false);
            x.use_soft_skills = Slot::Value(false);
        }
        self.add_result("Torch", events);
        let r = &mut self.results[0];
        r.set_full_quantity = Slot::Value(false);
        r.set_quantity = Slot::Value(-1.0);
        r.set_health = Slot::Value(-1.0);
        r.inherits_health = Slot::Value(-2);
        r.inherits_color = Slot::Value(-1);
        r.to_inventory = Slot::Value(-2);
        r.use_soft_skills = Slot::Value(false);
        r.replaces_ingredient = Slot::Value(-1);
    }
    fn craft_fireplace_init(&mut self, events: &mut Vec<HelperEvent>) {
        self.name = "#STR_CraftFireplace0".into();
        self.instant = Slot::Value(false);
        self.animation_length = 1.0;
        self.specialty = 0.02;
        for i in 0..2 {
            let x = &mut self.ingredients[i];
            x.min_damage = Slot::Value(-1.0);
            x.max_damage = Slot::Value(3.0);
            x.min_quantity = Slot::Value(1.0);
            x.max_quantity = Slot::Value(-1.0);
        }
        self.insert_ingredient(0, "WoodenStick", events);
        self.insert_ingredient_ex(0, "Firewood", "FireplaceDeploy_firewood", events);
        for name in [
            "Rag",
            "BandageDressing",
            "Paper",
            "ItemBook",
            "Bark_Birch",
            "Bark_Oak",
            "Bark_Palm",
            "MorsecodeLeaflet_blood",
            "MorsecodeLeaflet_fire",
            "MorsecodeLeaflet_coffee",
        ] {
            self.insert_ingredient(0, name, events);
        }
        {
            let x = &mut self.ingredients[0];
            x.add_health = Slot::Value(0.0);
            x.set_health = Slot::Value(-1.0);
            x.add_quantity = Slot::Value(0.0);
            x.destroy = Slot::Value(false);
            x.use_soft_skills = Slot::Value(false);
        }
        for (name, sound) in [
            ("WoodenStick", "FireplaceDeploy"),
            ("Firewood", "FireplaceDeploy_firewood"),
            ("Rag", "FireplaceDeploy"),
            ("BandageDressing", "FireplaceDeploy"),
            ("Paper", "FireplaceDeploy"),
            ("GiftWrapPaper", "FireplaceDeploy"),
            ("ItemBook", "FireplaceDeploy"),
            ("Bark_Birch", "FireplaceDeploy"),
            ("Bark_Oak", "FireplaceDeploy"),
            ("Bark_Palm", "FireplaceDeploy"),
            ("EyeMask_ColorBase", "FireplaceDeploy"),
            ("MorsecodeLeaflet_blood", "FireplaceDeploy"),
            ("MorsecodeLeaflet_fire", "FireplaceDeploy"),
            ("MorsecodeLeaflet_coffee", "FireplaceDeploy"),
        ] {
            self.insert_ingredient_ex(1, name, sound, events);
        }
        {
            let x = &mut self.ingredients[1];
            x.add_health = Slot::Value(0.0);
            x.set_health = Slot::Value(-1.0);
            x.add_quantity = Slot::Value(0.0);
            x.destroy = Slot::Value(false);
            x.use_soft_skills = Slot::Value(false);
        }
        self.add_result("Fireplace", events);
        let r = &mut self.results[0];
        r.set_full_quantity = Slot::Value(false);
        r.set_quantity = Slot::Value(-1.0);
        r.set_health = Slot::Value(-1.0);
        r.inherits_health = Slot::Value(-2);
        r.inherits_color = Slot::Value(-1);
        r.to_inventory = Slot::Value(-2);
        r.use_soft_skills = Slot::Value(false);
        r.replaces_ingredient = Slot::Value(-1);
    }
}

impl ManagerScaffold {
    fn fresh() -> Self {
        Self {
            max_number_of_recipes: 2048,
            max_concurrent_recipes: 128,
            max_ingredients: 5,
            enable_debug_crafting: false,
            registration_index: 0,
            resolved_recipes: vec![Slot::Unwritten; 128],
            ingredients: vec![Slot::Unwritten; 5],
            ingredient_bit_mask: vec![Slot::Unwritten; 5],
            ingredient_bit_mask_size: vec![Slot::Unwritten; 5],
            bits_results: vec![Slot::Unwritten; 5],
            ingredient1: vec![Slot::Unwritten; 128],
            ingredient2: vec![Slot::Unwritten; 128],
            ingredient3: vec![Slot::Unwritten; 128],
            sorted_ingredients: vec![Slot::Unwritten; 2],
            test_timer: Slot::Unwritten,
            recipe_timer: Slot::Unwritten,
            recipes_matched: Vec::new(),
            cached_items: Vec::new(),
            recipe_cache: BTreeMap::new(),
            initialized_items: BTreeMap::new(),
        }
    }
}

impl PartialSession<'_, '_> {
    pub fn partial_recipes_seed(&self) -> Option<&PartialRecipesSeed> {
        self.recipes_seed.as_deref()
    }
    pub fn recipe_seed_probe(&self) -> Option<SeedProbe> {
        let seed = self.recipes_seed.as_ref()?;
        Some(SeedProbe {
            seed: Rc::downgrade(seed),
            recipe: Rc::downgrade(&seed.recipe),
        })
    }
    /// Begin one incomplete eighth-constructor attempt. No plugin map entry or
    /// phase object is published; success stops before CraftFireplace.
    pub fn begin_first_recipe_once(
        &mut self,
        policy: Policy,
        limits: Limits,
    ) -> Result<&PartialRecipesSeed, SeedError> {
        if self.recipes_seed_attempted {
            return Err(SeedError::AlreadyAttempted);
        }
        self.recipes_seed_attempted = true;
        if !self.sequence_completed || self.lifecycle.is_none() {
            return Err(SeedError::Prerequisite);
        }
        if limits.max_phase_objects > 64
            || limits.max_recipe_entries > 64
            || limits.max_name_entries > 64
            || limits.max_ingredient_values > 64
            || limits.max_result_slots > 64
            || limits.max_manager_fixed_slots > 4096
        {
            return Err(SeedError::InvalidLimits);
        }
        let manager = self.global.as_ref().ok_or(SeedError::Prerequisite)?;
        let upstream = match (
            self.phase_objects.as_slice(),
            manager.plugins.get("PluginHorticulture"),
            manager.plugins.get("PluginRepairing"),
            manager.plugins.get("PluginPlayerStatus"),
            manager.plugins.get("PluginMessageManager"),
            manager.plugins.get("PluginLifespan"),
            manager.plugins.get("PluginVariables"),
            manager.plugins.get("PluginObjectsInteractionManager"),
        ) {
            (
                [
                    PluginObject::Horticulture(a),
                    PluginObject::Repairing(b),
                    PluginObject::PlayerStatus(c),
                    PluginObject::MessageManager(d),
                    PluginObject::Lifespan(e),
                    PluginObject::Variables(f),
                    PluginObject::ObjectsInteraction(g),
                ],
                Some(PluginObject::Horticulture(w)),
                Some(PluginObject::Repairing(x)),
                Some(PluginObject::PlayerStatus(y)),
                Some(PluginObject::MessageManager(z)),
                Some(PluginObject::Lifespan(v)),
                Some(PluginObject::Variables(u)),
                Some(PluginObject::ObjectsInteraction(t)),
            ) if Rc::ptr_eq(a, w)
                && Rc::ptr_eq(b, x)
                && Rc::ptr_eq(c, y)
                && Rc::ptr_eq(d, z)
                && Rc::ptr_eq(e, v)
                && Rc::ptr_eq(f, u)
                && Rc::ptr_eq(g, t) =>
            {
                let types = [
                    a.source_type(),
                    b.source_type(),
                    c.source_type(),
                    d.source_type(),
                    e.source_type(),
                    f.source_type(),
                    g.source_type(),
                ];
                if types
                    .iter()
                    .enumerate()
                    .any(|(i, t)| manager.registered_type(i).is_none_or(|x| !t.same_type(x)))
                {
                    return Err(SeedError::WrongType);
                }
                Rc::clone(g)
            }
            _ => return Err(SeedError::Prerequisite),
        };
        let probe = self.timer_queue_probe();
        let requests = probe.snapshot().ok_or(SeedError::Prerequisite)?;
        if requests.len() != 1
            || !probe.request_targets(&upstream)
            || requests[0].timer_id != upstream.timer_id()
            || !requests[0].target_alive
            || !requests[0].timer_alive
            || requests[0].category != 0
            || requests[0].duration_seconds != 10.0
            || requests[0].method != "Decay"
            || requests[0].has_parameters
            || !requests[0].repeating
            || requests[0].elapsed_seconds != Some(0.0)
            || requests[0].runtime_seconds != Some(0.0)
        {
            return Err(SeedError::Prerequisite);
        }
        let ty = manager.registry.get(7).ok_or(SeedError::WrongType)?;
        if ty.name != "PluginRecipesManager"
            || ty.source_chain.len() != 3
            || ty.source_chain[0] != MissionSpan::new(MissionOrigin::PackageMember(2771), 296..358)
            || ty.source_chain[1] != MissionSpan::new(MissionOrigin::PackageMember(947), 64..116)
            || ty.source_chain[2].origin != MissionOrigin::PackageMember(2718)
            || manager.plugins.contains_key(&ty.name)
        {
            return Err(SeedError::WrongType);
        }
        let package = self.plan.source().shared_package().package();
        for (idx, hash) in [
            (
                117,
                "7ca7b34dba0c6230e07e48fa5e4776f3ba7a87728b9e200c60515537711caa10",
            ),
            (
                758,
                "88211d21144f20828981ba3f9663057c010cdf13ac38babc6648e7d8382f1178",
            ),
            (
                829,
                "8d75ee775771c91ac7e5c1c68958c0ca601c9f6a8ce542ab47bba09e56296664",
            ),
            (
                947,
                "55e2cd3d780d41ea988c604341c5caca651be812639714416fab7ea77497c979",
            ),
            (
                2771,
                "8245733df634257b8ecb19e0f4e06eddaa912d8bcf4a2a11e0e47750a68ec859",
            ),
            (
                34,
                "ec643bbf52113f3ab199affd12c10654a12eaeebfa56c13e2d49f4001433566f",
            ),
            (
                2718,
                "d48aee5c96277e87ea9fbb779fd9286dafe7582365effe7bfc89bf4ea1863f7e",
            ),
        ] {
            let raw = package
                .stored_member_at(idx)
                .map_err(|_| SeedError::SourceMismatch)?;
            if !source_matches(raw, hash) {
                return Err(SeedError::SourceMismatch);
            }
        }
        if self.phase_objects.len() > limits.max_phase_objects
            || limits.max_recipe_entries < 1
            || limits.max_name_entries < 1
            || limits.max_ingredient_values < 3
            || limits.max_result_slots < 10
            || limits.max_manager_fixed_slots < 534
        {
            return Err(SeedError::Capacity);
        }
        let ty = Rc::clone(ty);
        let mut scaffold = ManagerScaffold::fresh();
        let mut recipe = RecipeState::base("CraftTorch", 829, 32);
        let mut helpers = Vec::new();
        helpers
            .try_reserve_exact(4)
            .map_err(|_| SeedError::Allocation)?;
        recipe.ingredients[0]
            .alternatives
            .try_reserve_exact(1)
            .map_err(|_| SeedError::Allocation)?;
        recipe.ingredients[0]
            .sound_categories
            .try_reserve_exact(1)
            .map_err(|_| SeedError::Allocation)?;
        recipe.ingredients[1]
            .alternatives
            .try_reserve_exact(2)
            .map_err(|_| SeedError::Allocation)?;
        recipe.ingredients[1]
            .sound_categories
            .try_reserve_exact(2)
            .map_err(|_| SeedError::Allocation)?;
        recipe.craft_torch_init(&mut helpers);
        let mut registration = Vec::new();
        registration
            .try_reserve_exact(6)
            .map_err(|_| SeedError::Allocation)?;
        let exceeded = scaffold.registration_index >= scaffold.max_number_of_recipes;
        registration.push(RegistrationEvent::TestPreviousIndex {
            previous: scaffold.registration_index,
            limit: scaffold.max_number_of_recipes,
            exceeded,
        });
        // The controlled prior index is 0, so the source Error branch is not reached.
        if exceeded {
            return Err(SeedError::Capacity);
        }
        let mut list = Vec::new();
        list.try_reserve_exact(1)
            .map_err(|_| SeedError::Allocation)?;
        let recipe = Rc::new(recipe);
        let pre_registration_id = recipe.id.get();
        let index = list.len() as i32;
        list.push(Rc::clone(&recipe));
        registration.push(RegistrationEvent::AppendRecipe { index });
        scaffold.registration_index = index;
        registration.push(RegistrationEvent::AssignManagerIndex { index });
        recipe.id.set(Slot::Value(index));
        registration.push(RegistrationEvent::SetRecipeId { index });
        let class_name = "CraftTorch";
        registration.push(RegistrationEvent::ResolveSymbolicClassName { name: class_name });
        let mut names = BTreeMap::new();
        names.insert(class_name.into(), index);
        registration.push(RegistrationEvent::InsertName {
            name: class_name,
            index,
        });
        let seed = Rc::new(PartialRecipesSeed {
            manager_type: ty,
            upstream,
            recipe,
            state: RefCell::new(RecipeManagerState {
                list,
                names,
                scaffold,
                helper_events: vec![helpers],
                registration_events: vec![registration],
                pre_registration_ids: vec![pre_registration_id],
                split_frame: None,
            }),
            pre_registration_id,
            policy,
        });
        if limits.fail_before_publish {
            return Err(SeedError::Injected);
        }
        self.recipes_seed = Some(seed);
        self.sequence_next = Some(MissionSpan::new(
            MissionOrigin::PackageMember(947),
            383..418,
        ));
        Ok(self
            .recipes_seed
            .as_deref()
            .expect("controlled seed just installed"))
    }
}

impl PartialSession<'_, '_> {
    /// One terminal, source-ordered continuation of the existing partial seed.
    /// This does not publish the incomplete eighth plugin or execute callbacks.
    pub fn continue_recipes_once(
        &mut self,
        _policy: ContinuationPolicy,
        limits: ContinuationLimits,
    ) -> Result<ContinuationProgress, ContinuationError> {
        if self.recipes_continuation_attempted {
            return Err(ContinuationError::AlreadyAttempted);
        }
        self.recipes_continuation_attempted = true;
        let seed = Rc::clone(
            self.recipes_seed
                .as_ref()
                .ok_or(ContinuationError::MissingSeed)?,
        );
        if !self.sequence_completed || self.lifecycle.is_none() {
            return Err(ContinuationError::Prerequisite);
        }
        if limits.max_recipe_entries > 4096
            || limits.max_name_entries > 4096
            || limits.max_total_ingredient_values > 100_000
            || limits.max_total_sound_values > 100_000
            || limits.max_helper_events > 100_000
            || limits.max_result_slots_per_recipe > 64
            || limits.max_operations > 4096
        {
            return Err(ContinuationError::InvalidLimits);
        }
        let manager = self
            .global
            .as_ref()
            .ok_or(ContinuationError::Prerequisite)?;
        let seventh = match (
            self.phase_objects.as_slice(),
            manager.plugins.get("PluginHorticulture"),
            manager.plugins.get("PluginRepairing"),
            manager.plugins.get("PluginPlayerStatus"),
            manager.plugins.get("PluginMessageManager"),
            manager.plugins.get("PluginLifespan"),
            manager.plugins.get("PluginVariables"),
            manager.plugins.get("PluginObjectsInteractionManager"),
        ) {
            (
                [
                    PluginObject::Horticulture(a),
                    PluginObject::Repairing(b),
                    PluginObject::PlayerStatus(c),
                    PluginObject::MessageManager(d),
                    PluginObject::Lifespan(e),
                    PluginObject::Variables(f),
                    PluginObject::ObjectsInteraction(g),
                ],
                Some(PluginObject::Horticulture(w)),
                Some(PluginObject::Repairing(x)),
                Some(PluginObject::PlayerStatus(y)),
                Some(PluginObject::MessageManager(z)),
                Some(PluginObject::Lifespan(v)),
                Some(PluginObject::Variables(u)),
                Some(PluginObject::ObjectsInteraction(t)),
            ) if Rc::ptr_eq(a, w)
                && Rc::ptr_eq(b, x)
                && Rc::ptr_eq(c, y)
                && Rc::ptr_eq(d, z)
                && Rc::ptr_eq(e, v)
                && Rc::ptr_eq(f, u)
                && Rc::ptr_eq(g, t)
                && Rc::ptr_eq(g, &seed.upstream) =>
            {
                let types = [
                    a.source_type(),
                    b.source_type(),
                    c.source_type(),
                    d.source_type(),
                    e.source_type(),
                    f.source_type(),
                    g.source_type(),
                ];
                if types
                    .iter()
                    .enumerate()
                    .any(|(i, t)| manager.registered_type(i).is_none_or(|x| !t.same_type(x)))
                {
                    return Err(ContinuationError::WrongType);
                }
                g
            }
            _ => return Err(ContinuationError::Prerequisite),
        };
        let probe = self.timer_queue_probe();
        let requests = probe.snapshot().ok_or(ContinuationError::Prerequisite)?;
        if requests.len() != 1
            || !probe.request_targets(seventh)
            || requests[0].timer_id != seventh.timer_id()
            || !requests[0].target_alive
            || !requests[0].timer_alive
            || requests[0].category != 0
            || requests[0].duration_seconds != 10.0
            || requests[0].method != "Decay"
            || requests[0].has_parameters
            || !requests[0].repeating
            || requests[0].elapsed_seconds != Some(0.0)
            || requests[0].runtime_seconds != Some(0.0)
        {
            return Err(ContinuationError::Prerequisite);
        }
        let ty = manager
            .registry
            .get(7)
            .ok_or(ContinuationError::WrongType)?;
        if !Rc::ptr_eq(ty, &seed.manager_type)
            || ty.name != "PluginRecipesManager"
            || ty.source_chain.len() != 3
            || ty.source_chain[0] != MissionSpan::new(MissionOrigin::PackageMember(2771), 296..358)
            || ty.source_chain[1] != MissionSpan::new(MissionOrigin::PackageMember(947), 64..116)
            || ty.source_chain[2].origin != MissionOrigin::PackageMember(2718)
            || manager.plugins.contains_key(&ty.name)
        {
            return Err(ContinuationError::WrongType);
        }
        if *self.next_unsupported() != MissionSpan::new(MissionOrigin::PackageMember(947), 383..418)
        {
            return Err(ContinuationError::Prerequisite);
        }
        let package = self.plan.source().shared_package().package();
        for (idx, hash) in [
            (
                117,
                "7ca7b34dba0c6230e07e48fa5e4776f3ba7a87728b9e200c60515537711caa10",
            ),
            (
                758,
                "88211d21144f20828981ba3f9663057c010cdf13ac38babc6648e7d8382f1178",
            ),
            (
                790,
                "b650581db47a655bbee2c2867322b02d29d932687ff3c41e124ec1ff2899fcdf",
            ),
            (
                829,
                "8d75ee775771c91ac7e5c1c68958c0ca601c9f6a8ce542ab47bba09e56296664",
            ),
            (
                947,
                "55e2cd3d780d41ea988c604341c5caca651be812639714416fab7ea77497c979",
            ),
            (
                2771,
                "8245733df634257b8ecb19e0f4e06eddaa912d8bcf4a2a11e0e47750a68ec859",
            ),
            (
                34,
                "ec643bbf52113f3ab199affd12c10654a12eaeebfa56c13e2d49f4001433566f",
            ),
            (
                2718,
                "d48aee5c96277e87ea9fbb779fd9286dafe7582365effe7bfc89bf4ea1863f7e",
            ),
        ] {
            let raw = package
                .stored_member_at(idx)
                .map_err(|_| ContinuationError::SourceMismatch)?;
            if !source_matches(raw, hash) {
                return Err(ContinuationError::SourceMismatch);
            }
        }
        let mut state = seed
            .state
            .try_borrow_mut()
            .map_err(|_| ContinuationError::BorrowConflict)?;
        if state.list.len() != 1
            || !Rc::ptr_eq(&state.list[0], &seed.recipe)
            || seed.recipe.id() != Slot::Value(0)
            || state.names.len() != 1
            || state.names.get("CraftTorch") != Some(&0)
            || state.scaffold.registration_index != 0
            || state.helper_events.len() != 1
            || state.registration_events.len() != 1
            || state.pre_registration_ids.as_slice() != [Slot::Unwritten]
        {
            return Err(ContinuationError::Prerequisite);
        }
        if limits.max_recipe_entries < 2
            || limits.max_name_entries < 2
            || limits.max_total_ingredient_values < 29
            || limits.max_total_sound_values < 29
            || limits.max_helper_events < 31
            || limits.max_result_slots_per_recipe < 10
            || limits.max_operations < 63
        {
            return Err(ContinuationError::Capacity);
        }
        let mut recipe = RecipeState::base("CraftFireplace", 790, 42);
        let mut helpers = Vec::new();
        helpers
            .try_reserve_exact(27)
            .map_err(|_| ContinuationError::Allocation)?;
        for (i, n) in [(0, 12), (1, 14)] {
            recipe.ingredients[i]
                .alternatives
                .try_reserve_exact(n)
                .map_err(|_| ContinuationError::Allocation)?;
            recipe.ingredients[i]
                .sound_categories
                .try_reserve_exact(n)
                .map_err(|_| ContinuationError::Allocation)?;
        }
        recipe.craft_fireplace_init(&mut helpers);
        let mut registration = Vec::new();
        registration
            .try_reserve_exact(6)
            .map_err(|_| ContinuationError::Allocation)?;
        let previous = state.scaffold.registration_index;
        let limit = state.scaffold.max_number_of_recipes;
        let exceeded = previous >= limit;
        registration.push(RegistrationEvent::TestPreviousIndex {
            previous,
            limit,
            exceeded,
        });
        if exceeded {
            return Err(ContinuationError::Unsupported);
        }
        // Check duplicate/class/phase and reserve every fallible vector step before publication.
        if state.names.contains_key("CraftFireplace") {
            return Err(ContinuationError::Prerequisite);
        }
        state
            .list
            .try_reserve(1)
            .map_err(|_| ContinuationError::Allocation)?;
        state
            .helper_events
            .try_reserve(1)
            .map_err(|_| ContinuationError::Allocation)?;
        state
            .registration_events
            .try_reserve(1)
            .map_err(|_| ContinuationError::Allocation)?;
        state
            .pre_registration_ids
            .try_reserve(1)
            .map_err(|_| ContinuationError::Allocation)?;
        let name = String::from("CraftFireplace");
        let recipe = Rc::new(recipe);
        let pre_registration_id = recipe.id.get();
        let next = MissionSpan::new(MissionOrigin::PackageMember(947), 422..457);
        if limits.fail_before_commit {
            return Err(ContinuationError::Injected);
        }
        let index = state.list.len() as i32;
        state.list.push(Rc::clone(&recipe));
        registration.push(RegistrationEvent::AppendRecipe { index });
        state.scaffold.registration_index = index;
        registration.push(RegistrationEvent::AssignManagerIndex { index });
        recipe.id.set(Slot::Value(index));
        registration.push(RegistrationEvent::SetRecipeId { index });
        registration.push(RegistrationEvent::ResolveSymbolicClassName {
            name: "CraftFireplace",
        });
        state.names.insert(name, index);
        registration.push(RegistrationEvent::InsertName {
            name: "CraftFireplace",
            index,
        });
        state.helper_events.push(helpers);
        state.registration_events.push(registration);
        state.pre_registration_ids.push(pre_registration_id);
        self.sequence_next = Some(next.clone());
        Ok(ContinuationProgress {
            registered_count: state.list.len(),
            next,
        })
    }
}

impl PartialSession<'_, '_> {
    pub fn continue_recipe_batch_once(
        &mut self,
        _policy: BatchPolicy,
        limits: BatchLimits,
    ) -> Result<BatchProgress, BatchError> {
        if self.recipes_batch_attempted {
            return Err(BatchError::AlreadyAttempted);
        }
        self.recipes_batch_attempted = true;
        let seed = Rc::clone(self.recipes_seed.as_ref().ok_or(BatchError::MissingSeed)?);
        if !self.sequence_completed || self.lifecycle.is_none() {
            return Err(BatchError::Prerequisite);
        }
        if limits.max_member_bytes > 16_000_000
            || limits.max_init_bytes > 16_000_000
            || limits.max_body_bytes > 1_000_000
            || limits.max_tokens > 16_000_000
            || limits.max_tokens_per_body > 1_000_000
            || limits.max_operations > 100_000
            || limits.max_string_bytes > 16_000_000
            || limits.max_recipe_entries > 4096
            || limits.max_name_entries > 4096
            || limits.max_total_ingredient_values > 100_000
            || limits.max_total_sound_values > 100_000
            || limits.max_helper_events > 100_000
            || limits.max_result_slots_per_recipe > 64
        {
            return Err(BatchError::InvalidLimits);
        }
        let manager = self.global.as_ref().ok_or(BatchError::Prerequisite)?;
        let seventh = match (
            self.phase_objects.as_slice(),
            manager.plugins.get("PluginHorticulture"),
            manager.plugins.get("PluginRepairing"),
            manager.plugins.get("PluginPlayerStatus"),
            manager.plugins.get("PluginMessageManager"),
            manager.plugins.get("PluginLifespan"),
            manager.plugins.get("PluginVariables"),
            manager.plugins.get("PluginObjectsInteractionManager"),
        ) {
            (
                [
                    PluginObject::Horticulture(a),
                    PluginObject::Repairing(b),
                    PluginObject::PlayerStatus(c),
                    PluginObject::MessageManager(d),
                    PluginObject::Lifespan(e),
                    PluginObject::Variables(f),
                    PluginObject::ObjectsInteraction(g),
                ],
                Some(PluginObject::Horticulture(w)),
                Some(PluginObject::Repairing(x)),
                Some(PluginObject::PlayerStatus(y)),
                Some(PluginObject::MessageManager(z)),
                Some(PluginObject::Lifespan(v)),
                Some(PluginObject::Variables(u)),
                Some(PluginObject::ObjectsInteraction(t)),
            ) if Rc::ptr_eq(a, w)
                && Rc::ptr_eq(b, x)
                && Rc::ptr_eq(c, y)
                && Rc::ptr_eq(d, z)
                && Rc::ptr_eq(e, v)
                && Rc::ptr_eq(f, u)
                && Rc::ptr_eq(g, t)
                && Rc::ptr_eq(g, &seed.upstream) =>
            {
                let types = [
                    a.source_type(),
                    b.source_type(),
                    c.source_type(),
                    d.source_type(),
                    e.source_type(),
                    f.source_type(),
                    g.source_type(),
                ];
                if types
                    .iter()
                    .enumerate()
                    .any(|(i, t)| manager.registered_type(i).is_none_or(|x| !t.same_type(x)))
                {
                    return Err(BatchError::WrongType);
                }
                g
            }
            _ => return Err(BatchError::Prerequisite),
        };
        let probe = self.timer_queue_probe();
        let requests = probe.snapshot().ok_or(BatchError::Prerequisite)?;
        if requests.len() != 1
            || !probe.request_targets(seventh)
            || requests[0].timer_id != seventh.timer_id()
            || !requests[0].target_alive
            || !requests[0].timer_alive
            || requests[0].category != 0
            || requests[0].duration_seconds != 10.0
            || requests[0].method != "Decay"
            || requests[0].has_parameters
            || !requests[0].repeating
            || requests[0].elapsed_seconds != Some(0.0)
            || requests[0].runtime_seconds != Some(0.0)
        {
            return Err(BatchError::Prerequisite);
        }
        let ty = manager.registry.get(7).ok_or(BatchError::WrongType)?;
        if !Rc::ptr_eq(ty, &seed.manager_type)
            || ty.name != "PluginRecipesManager"
            || ty.source_chain.len() != 3
            || ty.source_chain[0] != MissionSpan::new(MissionOrigin::PackageMember(2771), 296..358)
            || ty.source_chain[1] != MissionSpan::new(MissionOrigin::PackageMember(947), 64..116)
            || ty.source_chain[2].origin != MissionOrigin::PackageMember(2718)
            || manager.plugins.contains_key(&ty.name)
        {
            return Err(BatchError::WrongType);
        }
        if *self.next_unsupported() != MissionSpan::new(MissionOrigin::PackageMember(947), 422..457)
        {
            return Err(BatchError::Prerequisite);
        }
        let package = self.plan.source().shared_package().package();
        for (idx, hash) in [
            (
                117,
                "7ca7b34dba0c6230e07e48fa5e4776f3ba7a87728b9e200c60515537711caa10",
            ),
            (
                758,
                "88211d21144f20828981ba3f9663057c010cdf13ac38babc6648e7d8382f1178",
            ),
            (
                790,
                "b650581db47a655bbee2c2867322b02d29d932687ff3c41e124ec1ff2899fcdf",
            ),
            (
                829,
                "8d75ee775771c91ac7e5c1c68958c0ca601c9f6a8ce542ab47bba09e56296664",
            ),
            (
                947,
                "55e2cd3d780d41ea988c604341c5caca651be812639714416fab7ea77497c979",
            ),
            (
                2771,
                "8245733df634257b8ecb19e0f4e06eddaa912d8bcf4a2a11e0e47750a68ec859",
            ),
            (
                34,
                "ec643bbf52113f3ab199affd12c10654a12eaeebfa56c13e2d49f4001433566f",
            ),
            (
                2718,
                "d48aee5c96277e87ea9fbb779fd9286dafe7582365effe7bfc89bf4ea1863f7e",
            ),
        ] {
            let raw = package
                .stored_member_at(idx)
                .map_err(|_| BatchError::SourceMismatch)?;
            if !source_matches(raw, hash) {
                return Err(BatchError::SourceMismatch);
            }
        }
        let mut state = seed
            .state
            .try_borrow_mut()
            .map_err(|_| BatchError::BorrowConflict)?;
        if state.list.len() != 2
            || !Rc::ptr_eq(&state.list[0], &seed.recipe)
            || state.list[0].id() != Slot::Value(0)
            || state.list[1].id() != Slot::Value(1)
            || state.list[1].symbolic_class_name() != "CraftFireplace"
            || state.names.len() != 2
            || state.names.get("CraftTorch") != Some(&0)
            || state.names.get("CraftFireplace") != Some(&1)
            || state.scaffold.registration_index != 1
            || state.helper_events.len() != 2
            || state.registration_events.len() != 2
            || state.pre_registration_ids.as_slice() != [Slot::Unwritten, Slot::Unwritten]
        {
            return Err(BatchError::Prerequisite);
        }
        if limits.max_recipe_entries < 22
            || limits.max_name_entries < 22
            || limits.max_total_ingredient_values < 316
            || limits.max_total_sound_values < 316
            || limits.max_helper_events < 344
            || limits.max_result_slots_per_recipe < 10
            || limits.max_operations < 1080
        {
            return Err(BatchError::Capacity);
        }
        let mut usage = BatchUsage::default();
        let mut staged = Vec::new();
        staged
            .try_reserve_exact(20)
            .map_err(|_| BatchError::Allocation)?;
        let manager_source = package
            .stored_member_at(947)
            .map_err(|_| BatchError::SourceMismatch)?;
        for selector in &init_reader::SELECTORS {
            let raw = package
                .stored_member_at(selector.member)
                .map_err(|_| BatchError::SourceMismatch)?;
            usage.member_bytes = usage
                .member_bytes
                .checked_add(raw.len())
                .ok_or(BatchError::Capacity)?;
            let init = raw
                .get(selector.init.0..selector.init.1)
                .ok_or(BatchError::SourceMismatch)?;
            let declaration = raw
                .get(selector.declaration.0..selector.declaration.1)
                .ok_or(BatchError::SourceMismatch)?;
            let registration = manager_source
                .get(selector.registration.0..selector.registration.1)
                .ok_or(BatchError::SourceMismatch)?;
            if !source_matches(raw, selector.hash)
                || !declaration
                    .windows(selector.name.len())
                    .any(|b| b == selector.name.as_bytes())
                || !registration
                    .windows(selector.name.len())
                    .any(|b| b == selector.name.as_bytes())
            {
                return Err(BatchError::SourceMismatch);
            }
            usage.init_bytes = usage
                .init_bytes
                .checked_add(init.len())
                .ok_or(BatchError::Capacity)?;
            usage.max_body_bytes = usage.max_body_bytes.max(init.len());
            if usage.member_bytes > limits.max_member_bytes
                || usage.init_bytes > limits.max_init_bytes
                || init.len() > limits.max_body_bytes
            {
                return Err(BatchError::Capacity);
            }
            if state.names.contains_key(selector.name)
                || staged.iter().any(
                    |(name, _, _): &(&'static str, Rc<RecipeState>, Vec<HelperEvent>)| {
                        *name == selector.name
                    },
                )
            {
                return Err(BatchError::Prerequisite);
            }
            let (recipe, events) = init_reader::parse(init, selector, &limits, &mut usage)?;
            usage.operations = usage
                .operations
                .checked_add(6)
                .ok_or(BatchError::Capacity)?;
            if usage.operations > limits.max_operations {
                return Err(BatchError::Capacity);
            }
            usage.string_bytes = usage
                .string_bytes
                .checked_add(selector.name.len())
                .ok_or(BatchError::Capacity)?;
            if usage.string_bytes > limits.max_string_bytes {
                return Err(BatchError::Capacity);
            }
            staged.push((selector.name, Rc::new(recipe), events));
        }
        if usage.operations != 1080 {
            return Err(BatchError::Unsupported);
        }
        let ingredients: usize = staged
            .iter()
            .map(|(_, r, _)| {
                r.ingredients
                    .iter()
                    .map(|i| i.alternatives.len())
                    .sum::<usize>()
            })
            .sum();
        let sounds: usize = staged
            .iter()
            .map(|(_, r, _)| {
                r.ingredients
                    .iter()
                    .map(|i| i.sound_categories.len())
                    .sum::<usize>()
            })
            .sum();
        let helpers: usize = staged.iter().map(|(_, _, e)| e.len()).sum();
        if ingredients != 287 || sounds != 287 || helpers != 313 {
            return Err(BatchError::Unsupported);
        }
        state
            .list
            .try_reserve(20)
            .map_err(|_| BatchError::Allocation)?;
        state
            .helper_events
            .try_reserve(20)
            .map_err(|_| BatchError::Allocation)?;
        state
            .registration_events
            .try_reserve(20)
            .map_err(|_| BatchError::Allocation)?;
        state
            .pre_registration_ids
            .try_reserve(20)
            .map_err(|_| BatchError::Allocation)?;
        let mut prepared = Vec::new();
        prepared
            .try_reserve_exact(20)
            .map_err(|_| BatchError::Allocation)?;
        for (offset, (name, recipe, events)) in staged.into_iter().enumerate() {
            let index = (offset + 2) as i32;
            let previous = index - 1;
            let limit = state.scaffold.max_number_of_recipes;
            if previous >= limit {
                return Err(BatchError::Unsupported);
            }
            let mut trace = Vec::new();
            trace
                .try_reserve_exact(6)
                .map_err(|_| BatchError::Allocation)?;
            trace.push(RegistrationEvent::TestPreviousIndex {
                previous,
                limit,
                exceeded: false,
            });
            trace.push(RegistrationEvent::AppendRecipe { index });
            trace.push(RegistrationEvent::AssignManagerIndex { index });
            trace.push(RegistrationEvent::SetRecipeId { index });
            trace.push(RegistrationEvent::ResolveSymbolicClassName { name });
            trace.push(RegistrationEvent::InsertName { name, index });
            prepared.push((name.to_owned(), recipe, events, trace, index));
        }
        if limits.fail_before_commit {
            return Err(BatchError::Injected);
        }
        let next = MissionSpan::new(MissionOrigin::PackageMember(947), 1355..1387);
        for (name, recipe, events, trace, index) in prepared {
            state.list.push(Rc::clone(&recipe));
            state.scaffold.registration_index = index;
            recipe.id.set(Slot::Value(index));
            state.names.insert(name, index);
            state.helper_events.push(events);
            state.registration_events.push(trace);
            state.pre_registration_ids.push(Slot::Unwritten);
        }
        self.sequence_next = Some(next.clone());
        Ok(BatchProgress {
            registered_count: state.list.len(),
            next,
            usage,
        })
    }
}

impl PartialSession<'_, '_> {
    pub fn continue_recipe_animation_batch_once(
        &mut self,
        _policy: AnimationBatchPolicy,
        animation_limits: AnimationBatchLimits,
    ) -> Result<AnimationBatchProgress, AnimationBatchError> {
        if self.recipes_animation_batch_attempted {
            return Err(BatchError::AlreadyAttempted);
        }
        self.recipes_animation_batch_attempted = true;
        let limits = animation_limits.batch;
        if animation_limits.max_metadata_objects > 4096
            || animation_limits.max_metadata_per_recipe > 64
            || animation_limits.max_metadata_constructor_writes > 16384
            || animation_limits.max_insert_at_calls > 4096
        {
            return Err(BatchError::InvalidLimits);
        }
        let seed = Rc::clone(self.recipes_seed.as_ref().ok_or(BatchError::MissingSeed)?);
        if !self.sequence_completed || self.lifecycle.is_none() {
            return Err(BatchError::Prerequisite);
        }
        if limits.max_member_bytes > 16_000_000
            || limits.max_init_bytes > 16_000_000
            || limits.max_body_bytes > 1_000_000
            || limits.max_tokens > 16_000_000
            || limits.max_tokens_per_body > 1_000_000
            || limits.max_operations > 100_000
            || limits.max_string_bytes > 16_000_000
            || limits.max_recipe_entries > 4096
            || limits.max_name_entries > 4096
            || limits.max_total_ingredient_values > 100_000
            || limits.max_total_sound_values > 100_000
            || limits.max_helper_events > 100_000
            || limits.max_result_slots_per_recipe > 64
        {
            return Err(BatchError::InvalidLimits);
        }
        let manager = self.global.as_ref().ok_or(BatchError::Prerequisite)?;
        let seventh = match (
            self.phase_objects.as_slice(),
            manager.plugins.get("PluginHorticulture"),
            manager.plugins.get("PluginRepairing"),
            manager.plugins.get("PluginPlayerStatus"),
            manager.plugins.get("PluginMessageManager"),
            manager.plugins.get("PluginLifespan"),
            manager.plugins.get("PluginVariables"),
            manager.plugins.get("PluginObjectsInteractionManager"),
        ) {
            (
                [
                    PluginObject::Horticulture(a),
                    PluginObject::Repairing(b),
                    PluginObject::PlayerStatus(c),
                    PluginObject::MessageManager(d),
                    PluginObject::Lifespan(e),
                    PluginObject::Variables(f),
                    PluginObject::ObjectsInteraction(g),
                ],
                Some(PluginObject::Horticulture(w)),
                Some(PluginObject::Repairing(x)),
                Some(PluginObject::PlayerStatus(y)),
                Some(PluginObject::MessageManager(z)),
                Some(PluginObject::Lifespan(v)),
                Some(PluginObject::Variables(u)),
                Some(PluginObject::ObjectsInteraction(t)),
            ) if Rc::ptr_eq(a, w)
                && Rc::ptr_eq(b, x)
                && Rc::ptr_eq(c, y)
                && Rc::ptr_eq(d, z)
                && Rc::ptr_eq(e, v)
                && Rc::ptr_eq(f, u)
                && Rc::ptr_eq(g, t)
                && Rc::ptr_eq(g, &seed.upstream) =>
            {
                let types = [
                    a.source_type(),
                    b.source_type(),
                    c.source_type(),
                    d.source_type(),
                    e.source_type(),
                    f.source_type(),
                    g.source_type(),
                ];
                if types
                    .iter()
                    .enumerate()
                    .any(|(i, t)| manager.registered_type(i).is_none_or(|x| !t.same_type(x)))
                {
                    return Err(BatchError::WrongType);
                }
                g
            }
            _ => return Err(BatchError::Prerequisite),
        };
        let probe = self.timer_queue_probe();
        let requests = probe.snapshot().ok_or(BatchError::Prerequisite)?;
        if requests.len() != 1
            || !probe.request_targets(seventh)
            || requests[0].timer_id != seventh.timer_id()
            || !requests[0].target_alive
            || !requests[0].timer_alive
            || requests[0].category != 0
            || requests[0].duration_seconds != 10.0
            || requests[0].method != "Decay"
            || requests[0].has_parameters
            || !requests[0].repeating
            || requests[0].elapsed_seconds != Some(0.0)
            || requests[0].runtime_seconds != Some(0.0)
        {
            return Err(BatchError::Prerequisite);
        }
        let ty = manager.registry.get(7).ok_or(BatchError::WrongType)?;
        if !Rc::ptr_eq(ty, &seed.manager_type)
            || ty.name != "PluginRecipesManager"
            || ty.source_chain.len() != 3
            || ty.source_chain[0] != MissionSpan::new(MissionOrigin::PackageMember(2771), 296..358)
            || ty.source_chain[1] != MissionSpan::new(MissionOrigin::PackageMember(947), 64..116)
            || ty.source_chain[2].origin != MissionOrigin::PackageMember(2718)
            || manager.plugins.contains_key(&ty.name)
        {
            return Err(BatchError::WrongType);
        }
        if *self.next_unsupported()
            != MissionSpan::new(MissionOrigin::PackageMember(947), 1355..1387)
        {
            return Err(BatchError::Prerequisite);
        }
        let package = self.plan.source().shared_package().package();
        for (idx, hash) in [
            (
                117,
                "7ca7b34dba0c6230e07e48fa5e4776f3ba7a87728b9e200c60515537711caa10",
            ),
            (
                758,
                "88211d21144f20828981ba3f9663057c010cdf13ac38babc6648e7d8382f1178",
            ),
            (
                790,
                "b650581db47a655bbee2c2867322b02d29d932687ff3c41e124ec1ff2899fcdf",
            ),
            (
                829,
                "8d75ee775771c91ac7e5c1c68958c0ca601c9f6a8ce542ab47bba09e56296664",
            ),
            (
                947,
                "55e2cd3d780d41ea988c604341c5caca651be812639714416fab7ea77497c979",
            ),
            (
                2771,
                "8245733df634257b8ecb19e0f4e06eddaa912d8bcf4a2a11e0e47750a68ec859",
            ),
            (
                34,
                "ec643bbf52113f3ab199affd12c10654a12eaeebfa56c13e2d49f4001433566f",
            ),
            (
                2718,
                "d48aee5c96277e87ea9fbb779fd9286dafe7582365effe7bfc89bf4ea1863f7e",
            ),
        ] {
            let raw = package
                .stored_member_at(idx)
                .map_err(|_| BatchError::SourceMismatch)?;
            if !source_matches(raw, hash) {
                return Err(BatchError::SourceMismatch);
            }
        }
        for selector in &init_reader::SELECTORS {
            let raw = package
                .stored_member_at(selector.member)
                .map_err(|_| BatchError::SourceMismatch)?;
            if !source_matches(raw, selector.hash) {
                return Err(BatchError::SourceMismatch);
            }
        }
        let constants = package
            .stored_member_at(117)
            .map_err(|_| BatchError::SourceMismatch)?;
        let mut ids = [0_i32; 2];
        for (index, (a, b, hash, symbol)) in [
            (
                32290,
                32330,
                "fc07524e77747b46aa4cfe6c76765a5f778e1f8c87de2aa99e787b913e5c24ce",
                "CMD_ACTIONFB_CLEANING_WEAPON",
            ),
            (
                31933,
                31972,
                "b050f2718d4da9f634498d9415e2fa093fca8d230322bc932b640b0170f805a4",
                "CMD_ACTIONFB_PATCHING_DUCTTAPE",
            ),
        ]
        .into_iter()
        .enumerate()
        {
            let raw = constants.get(a..b).ok_or(BatchError::SourceMismatch)?;
            if !source_matches(raw, hash) {
                return Err(BatchError::SourceMismatch);
            }
            let text = std::str::from_utf8(raw).map_err(|_| BatchError::SourceMismatch)?;
            let (name, value) = text.split_once('=').ok_or(BatchError::SourceMismatch)?;
            if name.trim() != symbol {
                return Err(BatchError::SourceMismatch);
            }
            ids[index] = value
                .trim()
                .parse()
                .map_err(|_| BatchError::SourceMismatch)?;
        }
        let mut state = seed
            .state
            .try_borrow_mut()
            .map_err(|_| BatchError::BorrowConflict)?;
        if state.list.len() != 22
            || !Rc::ptr_eq(&state.list[0], &seed.recipe)
            || state.names.len() != 22
            || state.scaffold.registration_index != 21
            || state.helper_events.len() != 22
            || state.registration_events.len() != 22
            || state.pre_registration_ids.len() != 22
            || state
                .pre_registration_ids
                .iter()
                .any(|x| *x != Slot::Unwritten)
        {
            return Err(BatchError::Prerequisite);
        }
        for (index, recipe) in state.list.iter().enumerate() {
            let name = match index {
                0 => "CraftTorch",
                1 => "CraftFireplace",
                _ => init_reader::SELECTORS[index - 2].name,
            };
            if recipe.id() != Slot::Value(index as i32)
                || recipe.symbolic_class_name() != name
                || state.names.get(name) != Some(&(index as i32))
                || !recipe.animation_infos.is_empty()
            {
                return Err(BatchError::Prerequisite);
            }
        }
        if limits.max_recipe_entries < 43
            || limits.max_name_entries < 43
            || limits.max_total_ingredient_values < 614
            || limits.max_total_sound_values < 614
            || limits.max_helper_events < 666
            || limits.max_result_slots_per_recipe < 10
            || limits.max_operations < 1101
            || animation_limits.max_metadata_objects < 2
            || animation_limits.max_metadata_per_recipe < 1
            || animation_limits.max_metadata_constructor_writes < 6
            || animation_limits.max_insert_at_calls < 2
        {
            return Err(BatchError::Capacity);
        }
        let mut metadata = init_reader::MetadataUsage::default();
        let mut usage = BatchUsage::default();
        let mut staged = Vec::new();
        staged
            .try_reserve_exact(21)
            .map_err(|_| BatchError::Allocation)?;
        let manager_source = package
            .stored_member_at(947)
            .map_err(|_| BatchError::SourceMismatch)?;
        for selector in &init_reader::ANIMATION_SELECTORS {
            let raw = package
                .stored_member_at(selector.member)
                .map_err(|_| BatchError::SourceMismatch)?;
            usage.member_bytes = usage
                .member_bytes
                .checked_add(raw.len())
                .ok_or(BatchError::Capacity)?;
            let init = raw
                .get(selector.init.0..selector.init.1)
                .ok_or(BatchError::SourceMismatch)?;
            let declaration = raw
                .get(selector.declaration.0..selector.declaration.1)
                .ok_or(BatchError::SourceMismatch)?;
            let registration = manager_source
                .get(selector.registration.0..selector.registration.1)
                .ok_or(BatchError::SourceMismatch)?;
            if !source_matches(raw, selector.hash)
                || !declaration
                    .windows(selector.name.len())
                    .any(|b| b == selector.name.as_bytes())
                || !registration
                    .windows(selector.name.len())
                    .any(|b| b == selector.name.as_bytes())
            {
                return Err(BatchError::SourceMismatch);
            }
            usage.init_bytes = usage
                .init_bytes
                .checked_add(init.len())
                .ok_or(BatchError::Capacity)?;
            usage.max_body_bytes = usage.max_body_bytes.max(init.len());
            if usage.member_bytes > limits.max_member_bytes
                || usage.init_bytes > limits.max_init_bytes
                || init.len() > limits.max_body_bytes
            {
                return Err(BatchError::Capacity);
            }
            if state.names.contains_key(selector.name)
                || staged.iter().any(
                    |(name, _, _): &(&'static str, Rc<RecipeState>, Vec<HelperEvent>)| {
                        *name == selector.name
                    },
                )
            {
                return Err(BatchError::Prerequisite);
            }
            let (recipe, events) = init_reader::parse_animated(
                init,
                selector,
                &animation_limits,
                &mut usage,
                &mut metadata,
                ids,
            )?;
            usage.operations = usage
                .operations
                .checked_add(6)
                .ok_or(BatchError::Capacity)?;
            if usage.operations > limits.max_operations {
                return Err(BatchError::Capacity);
            }
            usage.string_bytes = usage
                .string_bytes
                .checked_add(selector.name.len())
                .ok_or(BatchError::Capacity)?;
            if usage.string_bytes > limits.max_string_bytes {
                return Err(BatchError::Capacity);
            }
            staged.push((selector.name, Rc::new(recipe), events));
        }
        if usage.operations != 1101 {
            return Err(BatchError::Unsupported);
        }
        let ingredients: usize = staged
            .iter()
            .map(|(_, r, _)| {
                r.ingredients
                    .iter()
                    .map(|i| i.alternatives.len())
                    .sum::<usize>()
            })
            .sum();
        let sounds: usize = staged
            .iter()
            .map(|(_, r, _)| {
                r.ingredients
                    .iter()
                    .map(|i| i.sound_categories.len())
                    .sum::<usize>()
            })
            .sum();
        let helpers: usize = staged.iter().map(|(_, _, e)| e.len()).sum();
        if ingredients != 298 || sounds != 298 || helpers != 322 {
            return Err(BatchError::Unsupported);
        }
        if metadata.objects != 2
            || metadata.max_per_recipe != 1
            || metadata.writes != 6
            || metadata.inserts != 2
        {
            return Err(BatchError::Unsupported);
        }
        state
            .list
            .try_reserve(21)
            .map_err(|_| BatchError::Allocation)?;
        state
            .helper_events
            .try_reserve(21)
            .map_err(|_| BatchError::Allocation)?;
        state
            .registration_events
            .try_reserve(21)
            .map_err(|_| BatchError::Allocation)?;
        state
            .pre_registration_ids
            .try_reserve(21)
            .map_err(|_| BatchError::Allocation)?;
        let mut prepared = Vec::new();
        prepared
            .try_reserve_exact(21)
            .map_err(|_| BatchError::Allocation)?;
        for (offset, (name, recipe, events)) in staged.into_iter().enumerate() {
            let index = (offset + 22) as i32;
            let previous = index - 1;
            let limit = state.scaffold.max_number_of_recipes;
            if previous >= limit {
                return Err(BatchError::Unsupported);
            }
            let mut trace = Vec::new();
            trace
                .try_reserve_exact(6)
                .map_err(|_| BatchError::Allocation)?;
            trace.push(RegistrationEvent::TestPreviousIndex {
                previous,
                limit,
                exceeded: false,
            });
            trace.push(RegistrationEvent::AppendRecipe { index });
            trace.push(RegistrationEvent::AssignManagerIndex { index });
            trace.push(RegistrationEvent::SetRecipeId { index });
            trace.push(RegistrationEvent::ResolveSymbolicClassName { name });
            trace.push(RegistrationEvent::InsertName { name, index });
            prepared.push((name.to_owned(), recipe, events, trace, index));
        }
        if limits.fail_before_commit {
            return Err(BatchError::Injected);
        }
        let next = MissionSpan::new(MissionOrigin::PackageMember(947), 2420..2461);
        for (name, recipe, events, trace, index) in prepared {
            state.list.push(Rc::clone(&recipe));
            state.scaffold.registration_index = index;
            recipe.id.set(Slot::Value(index));
            state.names.insert(name, index);
            state.helper_events.push(events);
            state.registration_events.push(trace);
            state.pre_registration_ids.push(Slot::Unwritten);
        }
        self.sequence_next = Some(next.clone());
        Ok(AnimationBatchProgress {
            registered_count: state.list.len(),
            next,
            usage: AnimationBatchUsage {
                batch: usage,
                metadata_objects: metadata.objects,
                max_metadata_per_recipe: metadata.max_per_recipe,
                metadata_constructor_writes: metadata.writes,
                insert_at_calls: metadata.inserts,
                loop_bodies: 0,
                host_calls: 0,
            },
        })
    }
}

impl PartialSession<'_, '_> {
    pub fn begin_split_prefix_once(
        &mut self,
        _policy: PrefixPolicy,
        prefix_limits: PrefixLimits,
    ) -> Result<PrefixProgress, PrefixError> {
        if self.split_prefix_attempted {
            return Err(PrefixError::AlreadyAttempted);
        }
        self.split_prefix_attempted = true;
        let limits = prefix_limits.batch;
        if prefix_limits.max_candidates > 64
            || prefix_limits.max_metadata_objects > 64
            || prefix_limits.max_metadata_constructor_writes > 256
            || prefix_limits.max_insert_at_calls > 64
            || prefix_limits.max_source_frames > 64
            || prefix_limits.max_output_arrays > 64
            || prefix_limits.max_output_slots > 4096
            || prefix_limits.max_output_bytes > 1_000_000
            || prefix_limits.max_pending_requests > 64
            || prefix_limits.max_pending_helpers > 64
            || prefix_limits.max_host_calls > 64
        {
            return Err(PrefixError::InvalidLimits);
        }
        let seed = Rc::clone(self.recipes_seed.as_ref().ok_or(BatchError::MissingSeed)?);
        if !self.sequence_completed || self.lifecycle.is_none() {
            return Err(BatchError::Prerequisite);
        }
        if limits.max_member_bytes > 16_000_000
            || limits.max_init_bytes > 16_000_000
            || limits.max_body_bytes > 1_000_000
            || limits.max_tokens > 16_000_000
            || limits.max_tokens_per_body > 1_000_000
            || limits.max_operations > 100_000
            || limits.max_string_bytes > 16_000_000
            || limits.max_recipe_entries > 4096
            || limits.max_name_entries > 4096
            || limits.max_total_ingredient_values > 100_000
            || limits.max_total_sound_values > 100_000
            || limits.max_helper_events > 100_000
            || limits.max_result_slots_per_recipe > 64
        {
            return Err(BatchError::InvalidLimits);
        }
        let manager = self.global.as_ref().ok_or(BatchError::Prerequisite)?;
        let seventh = match (
            self.phase_objects.as_slice(),
            manager.plugins.get("PluginHorticulture"),
            manager.plugins.get("PluginRepairing"),
            manager.plugins.get("PluginPlayerStatus"),
            manager.plugins.get("PluginMessageManager"),
            manager.plugins.get("PluginLifespan"),
            manager.plugins.get("PluginVariables"),
            manager.plugins.get("PluginObjectsInteractionManager"),
        ) {
            (
                [
                    PluginObject::Horticulture(a),
                    PluginObject::Repairing(b),
                    PluginObject::PlayerStatus(c),
                    PluginObject::MessageManager(d),
                    PluginObject::Lifespan(e),
                    PluginObject::Variables(f),
                    PluginObject::ObjectsInteraction(g),
                ],
                Some(PluginObject::Horticulture(w)),
                Some(PluginObject::Repairing(x)),
                Some(PluginObject::PlayerStatus(y)),
                Some(PluginObject::MessageManager(z)),
                Some(PluginObject::Lifespan(v)),
                Some(PluginObject::Variables(u)),
                Some(PluginObject::ObjectsInteraction(t)),
            ) if Rc::ptr_eq(a, w)
                && Rc::ptr_eq(b, x)
                && Rc::ptr_eq(c, y)
                && Rc::ptr_eq(d, z)
                && Rc::ptr_eq(e, v)
                && Rc::ptr_eq(f, u)
                && Rc::ptr_eq(g, t)
                && Rc::ptr_eq(g, &seed.upstream) =>
            {
                let types = [
                    a.source_type(),
                    b.source_type(),
                    c.source_type(),
                    d.source_type(),
                    e.source_type(),
                    f.source_type(),
                    g.source_type(),
                ];
                if types
                    .iter()
                    .enumerate()
                    .any(|(i, t)| manager.registered_type(i).is_none_or(|x| !t.same_type(x)))
                {
                    return Err(BatchError::WrongType);
                }
                g
            }
            _ => return Err(BatchError::Prerequisite),
        };
        let probe = self.timer_queue_probe();
        let requests = probe.snapshot().ok_or(BatchError::Prerequisite)?;
        if requests.len() != 1
            || !probe.request_targets(seventh)
            || requests[0].timer_id != seventh.timer_id()
            || !requests[0].target_alive
            || !requests[0].timer_alive
            || requests[0].category != 0
            || requests[0].duration_seconds != 10.0
            || requests[0].method != "Decay"
            || requests[0].has_parameters
            || !requests[0].repeating
            || requests[0].elapsed_seconds != Some(0.0)
            || requests[0].runtime_seconds != Some(0.0)
        {
            return Err(BatchError::Prerequisite);
        }
        let ty = manager.registry.get(7).ok_or(BatchError::WrongType)?;
        if !Rc::ptr_eq(ty, &seed.manager_type)
            || ty.name != "PluginRecipesManager"
            || ty.source_chain.len() != 3
            || ty.source_chain[0] != MissionSpan::new(MissionOrigin::PackageMember(2771), 296..358)
            || ty.source_chain[1] != MissionSpan::new(MissionOrigin::PackageMember(947), 64..116)
            || ty.source_chain[2].origin != MissionOrigin::PackageMember(2718)
            || manager.plugins.contains_key(&ty.name)
        {
            return Err(BatchError::WrongType);
        }
        if *self.next_unsupported()
            != MissionSpan::new(MissionOrigin::PackageMember(947), 2420..2461)
        {
            return Err(BatchError::Prerequisite);
        }
        let package = self.plan.source().shared_package().package();
        for (idx, hash) in [
            (
                117,
                "7ca7b34dba0c6230e07e48fa5e4776f3ba7a87728b9e200c60515537711caa10",
            ),
            (
                758,
                "88211d21144f20828981ba3f9663057c010cdf13ac38babc6648e7d8382f1178",
            ),
            (
                790,
                "b650581db47a655bbee2c2867322b02d29d932687ff3c41e124ec1ff2899fcdf",
            ),
            (
                829,
                "8d75ee775771c91ac7e5c1c68958c0ca601c9f6a8ce542ab47bba09e56296664",
            ),
            (
                947,
                "55e2cd3d780d41ea988c604341c5caca651be812639714416fab7ea77497c979",
            ),
            (
                2771,
                "8245733df634257b8ecb19e0f4e06eddaa912d8bcf4a2a11e0e47750a68ec859",
            ),
            (
                34,
                "ec643bbf52113f3ab199affd12c10654a12eaeebfa56c13e2d49f4001433566f",
            ),
            (
                2718,
                "d48aee5c96277e87ea9fbb779fd9286dafe7582365effe7bfc89bf4ea1863f7e",
            ),
        ] {
            let raw = package
                .stored_member_at(idx)
                .map_err(|_| BatchError::SourceMismatch)?;
            if !source_matches(raw, hash) {
                return Err(BatchError::SourceMismatch);
            }
        }

        for selector in init_reader::SELECTORS
            .iter()
            .chain(init_reader::ANIMATION_SELECTORS.iter())
        {
            let raw = package
                .stored_member_at(selector.member)
                .map_err(|_| PrefixError::SourceMismatch)?;
            if !source_matches(raw, selector.hash) {
                return Err(PrefixError::SourceMismatch);
            }
        }
        for (idx, hash) in [
            (
                989,
                "025a2e34d9eb14693c32fc20604a9b634614ceb84cebba8d7bb48463aaaa1e88",
            ),
            (
                256,
                "81adad304e1462b7d027a5feaf69ad0255c5b618ae357a596d8aef525493af98",
            ),
            (
                116,
                "c4d636570b28ceffb4e32334aa60a249f573fbc3416064409ccdfc20135f2913",
            ),
            (
                35,
                "af20692799c41aef141e594842aad4d565c69a2b4b35b3443d32e6220ca56190",
            ),
        ] {
            let raw = package
                .stored_member_at(idx)
                .map_err(|_| PrefixError::SourceMismatch)?;
            if !source_matches(raw, hash) {
                return Err(PrefixError::SourceMismatch);
            }
        }
        let member = package
            .stored_member_at(989)
            .map_err(|_| PrefixError::SourceMismatch)?;
        let init = member.get(48..1755).ok_or(PrefixError::SourceMismatch)?;
        if !source_matches(
            init,
            "18a6ca8e8750a956abb435e43e8118569f0037c81c5f1b73ec9c1e698f39fdf7",
        ) {
            return Err(PrefixError::SourceMismatch);
        }
        let constants = package
            .stored_member_at(117)
            .map_err(|_| PrefixError::SourceMismatch)?;
        let declaration = constants
            .get(32148..32189)
            .ok_or(PrefixError::SourceMismatch)?;
        if !source_matches(
            declaration,
            "0386442e0a8769538ce427c5efba7e07b0f763ea1e7737e08decc475c0800b5c",
        ) {
            return Err(PrefixError::SourceMismatch);
        }
        let decl = std::str::from_utf8(declaration).map_err(|_| PrefixError::SourceMismatch)?;
        let (symbol, value) = decl.split_once('=').ok_or(PrefixError::SourceMismatch)?;
        if symbol.trim() != "CMD_ACTIONFB_SPLITTING_FIREWOOD" {
            return Err(PrefixError::SourceMismatch);
        }
        let uid: i32 = value
            .trim()
            .trim_end_matches(',')
            .trim()
            .parse()
            .map_err(|_| PrefixError::SourceMismatch)?;
        let wrapper = package
            .stored_member_at(256)
            .map_err(|_| PrefixError::SourceMismatch)?;
        let call = wrapper
            .get(51385..51447)
            .ok_or(PrefixError::SourceMismatch)?;
        if !source_matches(
            call,
            "f697e6b065bfec199b166ed152d2aa4e30426f8346983a4a1ee26e0005849bc0",
        ) {
            return Err(PrefixError::SourceMismatch);
        }
        let call = std::str::from_utf8(call).map_err(|_| PrefixError::SourceMismatch)?;
        let namespace = call.split('"').nth(1).ok_or(PrefixError::SourceMismatch)?;
        {
            let state = seed
                .state
                .try_borrow()
                .map_err(|_| PrefixError::BorrowConflict)?;
            if state.split_frame.is_some()
                || state.list.len() != 43
                || !Rc::ptr_eq(&state.list[0], &seed.recipe)
                || state.names.len() != 43
                || state.scaffold.registration_index != 42
                || state.helper_events.len() != 43
                || state.registration_events.len() != 43
                || state.pre_registration_ids.len() != 43
                || state
                    .pre_registration_ids
                    .iter()
                    .any(|id| *id != Slot::Unwritten)
            {
                return Err(PrefixError::Prerequisite);
            }
            for (i, recipe) in state.list.iter().enumerate() {
                let name = match i {
                    0 => "CraftTorch",
                    1 => "CraftFireplace",
                    2..=21 => init_reader::SELECTORS[i - 2].name,
                    _ => init_reader::ANIMATION_SELECTORS[i - 22].name,
                };
                if recipe.id() != Slot::Value(i as i32)
                    || recipe.symbolic_class_name() != name
                    || state.names.get(name) != Some(&(i as i32))
                {
                    return Err(PrefixError::Prerequisite);
                }
            }
        }
        if limits.max_member_bytes < member.len()
            || limits.max_init_bytes < init.len()
            || limits.max_body_bytes < init.len()
            || limits.max_recipe_entries < 43
            || limits.max_name_entries < 43
            || limits.max_total_ingredient_values < 618
            || limits.max_total_sound_values < 618
            || limits.max_helper_events < 670
            || limits.max_result_slots_per_recipe < 10
            || limits.max_operations < 21
            || prefix_limits.max_candidates < 1
            || prefix_limits.max_metadata_objects < 2
            || prefix_limits.max_metadata_constructor_writes < 6
            || prefix_limits.max_insert_at_calls < 1
            || prefix_limits.max_source_frames < 4
            || prefix_limits.max_output_arrays < 1
            || prefix_limits.max_pending_requests < 1
            || prefix_limits.max_pending_helpers < 1
        {
            return Err(PrefixError::Capacity);
        }
        let mut usage = BatchUsage {
            member_bytes: member.len(),
            init_bytes: init.len(),
            max_body_bytes: init.len(),
            ..BatchUsage::default()
        };
        let (candidate, completed, pending, local) =
            init_reader::parse_split(init, &limits, &mut usage, uid)?;
        if candidate.animation_infos.len() != 1
            || completed.len() != 3
            || candidate
                .ingredients
                .iter()
                .map(|x| x.alternatives.len())
                .sum::<usize>()
                != 4
            || candidate
                .ingredients
                .iter()
                .map(|x| x.sound_categories.len())
                .sum::<usize>()
                != 4
        {
            return Err(PrefixError::Unsupported);
        }
        let path_len = namespace
            .len()
            .checked_add(local.ingredient.len())
            .ok_or(PrefixError::Capacity)?;
        usage.string_bytes = usage
            .string_bytes
            .checked_add(path_len)
            .ok_or(PrefixError::Capacity)?;
        if usage.string_bytes > limits.max_string_bytes {
            return Err(PrefixError::Capacity);
        }
        let path = format!("{namespace}{}", local.ingredient);
        let candidate = Rc::new(candidate);
        let local = Rc::new(local);
        let output = Rc::new(Vec::<String>::new());
        let active = MissionSpan::new(MissionOrigin::PackageMember(256), 51385..51447);
        let outer = MissionSpan::new(MissionOrigin::PackageMember(947), 2420..2461);
        let frames = vec![
            outer.clone(),
            MissionSpan::new(MissionOrigin::PackageMember(989), 1663..1755),
            MissionSpan::new(MissionOrigin::PackageMember(758), 5325..5403),
            MissionSpan::new(MissionOrigin::PackageMember(256), 51267..52155),
        ];
        let frame = Rc::new(SplitFrame {
            candidate,
            local,
            request_output: Rc::downgrade(&output),
            output,
            completed,
            pending,
            path,
            frames,
            active: active.clone(),
            outer: outer.clone(),
        });
        let progress = PrefixProgress {
            active: active.clone(),
            outer,
            usage: PrefixUsage {
                batch: usage,
                completed_operations: 20,
                entered_operations: 21,
                completed_helpers: 3,
                pending_helpers: 1,
                candidates: 1,
                metadata_objects: 2,
                metadata_constructor_writes: 6,
                insert_at_calls: 1,
                source_frames: 4,
                output_arrays: 1,
                output_slots: 0,
                output_bytes: 0,
                pending_requests: 1,
                host_calls: 0,
            },
        };
        if limits.fail_before_commit {
            return Err(PrefixError::Injected);
        }
        let mut state = seed
            .state
            .try_borrow_mut()
            .map_err(|_| PrefixError::BorrowConflict)?;
        if state.split_frame.is_some() {
            return Err(PrefixError::Prerequisite);
        }
        state.split_frame = Some(frame);
        self.sequence_next = Some(active);
        Ok(progress)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mission_entry::{
        MissionMainSource,
        factory::{FactoryLimits, FactoryPlan, prepare_factory},
    };
    use crate::plugin_partial::{
        construction, horticulture,
        lifecycle::{CallbackHandle, LifecyclePolicy},
        message_manager::MessageLimits,
        objects_interaction,
        sequence::{CompileProfile, SequenceLimits, SourceCatalog},
    };
    use dayz_pbo::SharedPinnedPackage;
    struct Hort;
    impl horticulture::ConfigHost for Hort {
        fn provenance(&self) -> &str {
            "synthetic horticulture"
        }
        fn children_count(&mut self, _: &str) -> Result<usize, horticulture::ConfigError> {
            Ok(0)
        }
        fn child_name(&mut self, _: &str, _: usize) -> Result<String, horticulture::ConfigError> {
            Err(horticulture::ConfigError::Missing)
        }
        fn text(&mut self, _: &str) -> Result<String, horticulture::ConfigError> {
            Err(horticulture::ConfigError::Missing)
        }
    }
    struct Life;
    impl lifespan::ConfigHost for Life {
        fn provenance(&self) -> &str {
            "synthetic selected slice"
        }
        fn scope(&self) -> lifespan::ProfileScope {
            lifespan::ProfileScope::SelectedSourceSlice
        }
        fn children_count(&mut self, p: &str) -> Result<usize, lifespan::HostError> {
            match p {
                "CfgVehicles" => Ok(1),
                "CfgVehicles Survivor" => Ok(0),
                _ => Err(lifespan::HostError::Missing),
            }
        }
        fn child_name(&mut self, p: &str, i: usize) -> Result<String, lifespan::HostError> {
            if p == "CfgVehicles" && i == 0 {
                Ok("Survivor".into())
            } else {
                Err(lifespan::HostError::Missing)
            }
        }
        fn is_kind_of(&mut self, _: &str, p: &str) -> Result<bool, lifespan::HostError> {
            Ok(p == "SurvivorMale_Base")
        }
        fn text_array(&mut self, _: &str) -> Result<Vec<String>, lifespan::HostError> {
            Err(lifespan::HostError::Missing)
        }
        fn text(&mut self, _: &str) -> Result<String, lifespan::HostError> {
            Err(lifespan::HostError::Missing)
        }
    }
    fn ready<'p, 's>(plan: &'p FactoryPlan<'s>) -> (PartialSession<'p, 's>, CallbackHandle) {
        let mut s = PartialSession::prepare(plan).unwrap();
        s.run_once(
            super::super::Policy::FreshIsolatedPartial,
            super::super::Limits {
                max_steps: 3,
                fail_before_step: None,
            },
        )
        .unwrap();
        let mut c = SourceCatalog::new(plan).unwrap();
        s.register_sequence_once(
            CompileProfile {
                no_gui: true,
                diag_developer: false,
            },
            RoleFacts {
                multiplayer: true,
                client: false,
                server: true,
                debug: false,
            },
            &mut c,
            SequenceLimits {
                max_calls: 64,
                max_entries: 64,
                max_scan_bytes: 1024 * 1024 * 1024,
            },
        )
        .unwrap();
        let handle = s
            .insert_lifecycle_once(LifecyclePolicy::IsolatedEmptyManager)
            .unwrap();
        s.construct_horticulture_once(
            horticulture::ConstructionPolicy::PinnedSourceIsolated,
            &mut Hort,
            horticulture::ConstructionLimits {
                max_host_calls: 8,
                max_children: 8,
                max_materials: 8,
                max_string_bytes: 128,
            },
        )
        .unwrap();
        let l = construction::ConstructionLimits {
            max_phase_objects: 4,
            max_icon_entries: 7,
        };
        s.construct_repairing_once(construction::ConstructionPolicy::SourceQualifiedIsolated, l)
            .unwrap();
        s.construct_player_status_once(
            construction::ConstructionPolicy::SourceQualifiedIsolated,
            l,
        )
        .unwrap();
        s.construct_message_manager_once(
            construction::ConstructionPolicy::SourceQualifiedIsolated,
            MessageLimits {
                max_phase_objects: 4,
                max_channels: 100,
            },
        )
        .unwrap();
        s.construct_lifespan_once(
            lifespan::Policy::ControlledBinary32,
            &mut Life,
            lifespan::Limits {
                max_phase_objects: 5,
                max_host_calls: 8,
                max_children: 4,
                max_array_items: 8,
                max_records: 8,
                max_string_bytes: 128,
            },
        )
        .unwrap();
        s.construct_variables_once(
            variables::Policy::SourceQualifiedIsolated,
            variables::Limits {
                max_phase_objects: 6,
                max_entries: 2,
            },
        )
        .unwrap();
        s.construct_objects_interaction_once(
            objects_interaction::Policy::PendingOnly,
            objects_interaction::Limits {
                max_phase_objects: 7,
                max_pending_requests: 1,
                fail_after_queue_insert: false,
            },
        )
        .unwrap();
        (s, handle)
    }
    #[test]
    #[ignore = "requires pinned original inputs"]
    fn first_recipe_oracle_identity_cursor_and_failures() {
        let root = std::path::PathBuf::from(std::env::var_os("DAYZ_C58_REFERENCE").unwrap());
        let bytes = std::fs::read(root.join("dta/scripts.pbo")).unwrap();
        let hash: [u8; 32] = Sha256::digest(&bytes).into();
        let package = SharedPinnedPackage::from_bytes(bytes, &[hash]).unwrap();
        let mission =
            std::fs::read(root.join("mpmissions/dayzOffline.chernarusplus/init.c")).unwrap();
        let source = MissionMainSource::from_shared(mission, package).unwrap();
        let raw = source
            .shared_package()
            .package()
            .stored_member_at(790)
            .unwrap();
        let expected = "b650581db47a655bbee2c2867322b02d29d932687ff3c41e124ec1ff2899fcdf";
        assert!(source_matches(raw, expected));
        let mut altered = raw.to_vec();
        altered[45] ^= 1;
        assert!(!source_matches(&altered, expected));
        let plan = prepare_factory(&source, FactoryLimits::default()).unwrap();
        let policy = Policy::FieldInitBaseDerivedFreshSymbolicBinary32;
        let limits = Limits {
            max_phase_objects: 7,
            max_recipe_entries: 1,
            max_name_entries: 1,
            max_ingredient_values: 3,
            max_result_slots: 10,
            max_manager_fixed_slots: 534,
            fail_before_publish: false,
        };
        let (mut s, _) = ready(&plan);
        let timer = s.timer_queue_probe();
        let before = timer.snapshot().unwrap();
        s.begin_first_recipe_once(policy, limits).unwrap();
        let seed = s.partial_recipes_seed().unwrap();
        let r = seed.recipe();
        assert_eq!(seed.policy(), policy);
        assert_eq!(seed.manager_type().name(), "PluginRecipesManager");
        assert!(
            seed.manager_type()
                .same_type(s.global().unwrap().registered_type(7).unwrap())
        );
        assert_eq!(
            seed.lifespan_scope(),
            lifespan::ProfileScope::SelectedSourceSlice
        );
        assert_eq!(
            seed.lifespan_numeric_policy(),
            lifespan::Policy::ControlledBinary32
        );
        assert_eq!(seed.lifespan_provenance(), "synthetic selected slice");
        let view = seed.registration_view().unwrap();
        assert_eq!(view.recipe_count(), 1);
        assert_eq!(seed.pre_registration_id(), Slot::Unwritten);
        assert!(std::ptr::eq(seed.recipe(), view.recipe_at(0).unwrap()));
        assert!(view.recipe_at(1).is_none());
        assert_eq!(view.names().get("CraftTorch"), Some(&0));
        assert_eq!(r.id(), Slot::Value(0));
        assert_eq!(r.symbolic_class_name(), "CraftTorch");
        assert_eq!(
            r.source_declaration(),
            MissionSpan::new(MissionOrigin::PackageMember(829), 0..32)
        );
        assert_eq!(r.name, "#STR_CraftTorch0");
        assert_eq!(r.instant, Slot::Value(false));
        assert_eq!(r.uid, 59);
        assert_eq!(r.number_of_results, 1);
        assert_eq!(r.animation_length.to_bits(), 0x3f000000);
        assert_eq!(r.specialty.to_bits(), 0x3ca3d70a);
        assert_eq!(r.anywhere_in_inventory, Slot::Unwritten);
        assert!(r.animation_infos.is_empty() && r.ingredients_to_delete.is_empty());
        assert_eq!(r.ingredients[0].alternatives, ["Rag"]);
        assert_eq!(
            r.ingredients[1].alternatives,
            ["WoodenStick", "Ammo_SharpStick"]
        );
        assert_eq!(r.ingredients[0].sound_categories, [""]);
        assert_eq!(r.ingredients[1].sound_categories, ["", ""]);
        for (i, x) in r.ingredients.iter().enumerate() {
            assert_eq!(x.item, Slot::Unwritten);
            assert_eq!(x.sorted, Slot::Null);
            assert_eq!(
                (x.min_damage, x.max_damage, x.min_quantity, x.max_quantity),
                (
                    Slot::Value(-1.0),
                    Slot::Value(3.0),
                    Slot::Value(1.0),
                    Slot::Value(-1.0)
                )
            );
            assert_eq!(
                (x.add_health, x.set_health, x.add_quantity),
                (
                    Slot::Value(0.0),
                    Slot::Value(-1.0),
                    Slot::Value(if i == 0 { 0.0 } else { -1.0 })
                )
            );
            assert_eq!(
                (x.destroy, x.use_soft_skills),
                (Slot::Value(false), Slot::Value(false))
            );
        }
        for (i, r) in r.results.iter().enumerate() {
            assert_eq!(r.spawn_distance.to_bits(), 0x3f19999a);
            if i == 0 {
                assert_eq!(r.item, Slot::Value("Torch".into()));
                assert_eq!(
                    (r.set_full_quantity, r.set_quantity, r.set_health),
                    (Slot::Value(false), Slot::Value(-1.0), Slot::Value(-1.0))
                );
                assert_eq!(
                    (
                        r.inherits_health,
                        r.inherits_color,
                        r.to_inventory,
                        r.replaces_ingredient
                    ),
                    (
                        Slot::Value(-2),
                        Slot::Value(-1),
                        Slot::Value(-2),
                        Slot::Value(-1)
                    )
                );
                assert_eq!(r.use_soft_skills, Slot::Value(false));
            } else {
                assert_eq!(r.item, Slot::Unwritten);
                assert_eq!(
                    (r.set_full_quantity, r.set_quantity, r.set_health),
                    (Slot::Unwritten, Slot::Unwritten, Slot::Unwritten)
                );
                assert_eq!(
                    (
                        r.inherits_health,
                        r.inherits_color,
                        r.to_inventory,
                        r.replaces_ingredient
                    ),
                    (
                        Slot::Unwritten,
                        Slot::Unwritten,
                        Slot::Unwritten,
                        Slot::Unwritten
                    )
                );
                assert_eq!(r.use_soft_skills, Slot::Unwritten);
            }
        }
        assert_eq!(
            view.helper_events(0).unwrap(),
            [
                HelperEvent::InsertIngredient {
                    index: 0,
                    name: "Rag".into(),
                    sound_category: "".into(),
                    uid: 59,
                    show_item: false
                },
                HelperEvent::InsertIngredient {
                    index: 1,
                    name: "WoodenStick".into(),
                    sound_category: "".into(),
                    uid: 59,
                    show_item: false
                },
                HelperEvent::InsertIngredient {
                    index: 1,
                    name: "Ammo_SharpStick".into(),
                    sound_category: "".into(),
                    uid: 59,
                    show_item: false
                },
                HelperEvent::AddResult {
                    name: "Torch".into()
                }
            ]
        );
        assert_eq!(
            view.registration_events(0).unwrap(),
            [
                RegistrationEvent::TestPreviousIndex {
                    previous: 0,
                    limit: 2048,
                    exceeded: false
                },
                RegistrationEvent::AppendRecipe { index: 0 },
                RegistrationEvent::AssignManagerIndex { index: 0 },
                RegistrationEvent::SetRecipeId { index: 0 },
                RegistrationEvent::ResolveSymbolicClassName { name: "CraftTorch" },
                RegistrationEvent::InsertName {
                    name: "CraftTorch",
                    index: 0
                }
            ]
        );
        let sc = view.scaffold();
        assert_eq!(
            (
                sc.max_number_of_recipes,
                sc.max_concurrent_recipes,
                sc.max_ingredients,
                sc.registration_index
            ),
            (2048, 128, 5, 0)
        );
        assert!(!sc.enable_debug_crafting);
        assert_eq!(
            (sc.test_timer, sc.recipe_timer),
            (Slot::Unwritten, Slot::Unwritten)
        );
        assert!(sc.recipes_matched.is_empty() && sc.cached_items.is_empty());
        assert_eq!((sc.recipe_cache_len(), sc.initialized_items_len()), (0, 0));
        assert_eq!(
            (
                sc.resolved_recipes.len(),
                sc.ingredients.len(),
                sc.ingredient_bit_mask.len(),
                sc.ingredient_bit_mask_size.len(),
                sc.bits_results.len(),
                sc.ingredient1.len(),
                sc.ingredient2.len(),
                sc.ingredient3.len(),
                sc.sorted_ingredients.len()
            ),
            (128, 5, 5, 5, 5, 128, 128, 128, 2)
        );
        assert!(sc.resolved_recipes.iter().all(|x| *x == Slot::Unwritten));
        assert!(
            sc.ingredients
                .iter()
                .chain(&sc.ingredient1)
                .chain(&sc.ingredient2)
                .chain(&sc.ingredient3)
                .chain(&sc.sorted_ingredients)
                .all(|x| *x == Slot::Unwritten)
        );
        assert!(
            sc.ingredient_bit_mask
                .iter()
                .chain(&sc.ingredient_bit_mask_size)
                .chain(&sc.bits_results)
                .all(|x| *x == Slot::Unwritten)
        );
        drop(view);
        let probe = s.recipe_seed_probe().unwrap();
        assert!(probe.seed_is_live() && probe.recipe_is_live());
        assert_eq!(s.global().unwrap().plugin_count(), 7);
        assert_eq!(s.phase_objects.len(), 7);
        assert!(
            !s.global()
                .unwrap()
                .plugins
                .contains_key("PluginRecipesManager")
        );
        assert_eq!(
            *s.next_unsupported(),
            MissionSpan::new(MissionOrigin::PackageMember(947), 383..418)
        );
        assert_eq!(timer.snapshot().unwrap(), before);
        assert_eq!(
            s.begin_first_recipe_once(policy, limits).unwrap_err(),
            SeedError::AlreadyAttempted
        );
        drop(s);
        assert!(!probe.seed_is_live() && !probe.recipe_is_live());
        assert!(timer.snapshot().is_none());
        for mode in 0..6 {
            let (mut bad, handle) = ready(&plan);
            if mode == 2 {
                bad.global.as_mut().unwrap().registry.swap(7, 8);
            }
            if mode == 3 {
                bad.remove_lifecycle(&handle).unwrap();
            }
            if mode == 4 {
                bad.global
                    .as_mut()
                    .unwrap()
                    .plugins
                    .remove("PluginVariables");
            }
            if mode == 5 {
                bad.pending_timers = Rc::new(std::cell::RefCell::new(
                    objects_interaction::PendingQueue::default(),
                ));
            }
            let timer = bad.timer_queue_probe();
            let prior = timer.snapshot().unwrap();
            let l = match mode {
                0 => Limits {
                    fail_before_publish: true,
                    ..limits
                },
                1 => Limits {
                    max_manager_fixed_slots: 533,
                    ..limits
                },
                _ => limits,
            };
            let expected = match mode {
                0 => SeedError::Injected,
                1 => SeedError::Capacity,
                2 => SeedError::WrongType,
                _ => SeedError::Prerequisite,
            };
            assert_eq!(
                bad.begin_first_recipe_once(policy, l).unwrap_err(),
                expected
            );
            assert!(bad.partial_recipes_seed().is_none());
            assert!(bad.recipe_seed_probe().is_none());
            assert_eq!(
                bad.global().unwrap().plugin_count(),
                if mode == 4 { 6 } else { 7 }
            );
            assert_eq!(bad.phase_objects.len(), 7);
            assert_eq!(bad.next_unsupported().range, 4907..4959);
            assert_eq!(timer.snapshot().unwrap(), prior);
            assert_eq!(
                bad.begin_first_recipe_once(policy, limits).unwrap_err(),
                SeedError::AlreadyAttempted
            );
        }
    }

    #[test]
    #[ignore = "requires pinned original inputs"]
    fn fireplace_continuation_keeps_authority_and_budgets() {
        let root = std::path::PathBuf::from(std::env::var_os("DAYZ_C58_REFERENCE").unwrap());
        let bytes = std::fs::read(root.join("dta/scripts.pbo")).unwrap();
        let hash: [u8; 32] = Sha256::digest(&bytes).into();
        let package = SharedPinnedPackage::from_bytes(bytes, &[hash]).unwrap();
        let mission =
            std::fs::read(root.join("mpmissions/dayzOffline.chernarusplus/init.c")).unwrap();
        let source = MissionMainSource::from_shared(mission, package).unwrap();
        let plan = prepare_factory(&source, FactoryLimits::default()).unwrap();
        let initial = Limits {
            max_phase_objects: 7,
            max_recipe_entries: 1,
            max_name_entries: 1,
            max_ingredient_values: 3,
            max_result_slots: 10,
            max_manager_fixed_slots: 534,
            fail_before_publish: false,
        };
        let limits = ContinuationLimits {
            max_recipe_entries: 2,
            max_name_entries: 2,
            max_total_ingredient_values: 29,
            max_total_sound_values: 29,
            max_helper_events: 31,
            max_result_slots_per_recipe: 10,
            max_operations: 63,
            fail_before_commit: false,
        };
        let policy = ContinuationPolicy::FieldInitBaseDerivedSymbolicBinary32;
        let mut no_seed = PartialSession::prepare(&plan).unwrap();
        assert_eq!(
            no_seed.continue_recipes_once(policy, limits).unwrap_err(),
            ContinuationError::MissingSeed
        );
        assert_eq!(
            no_seed.continue_recipes_once(policy, limits).unwrap_err(),
            ContinuationError::AlreadyAttempted
        );
        let (mut s, _) = ready(&plan);
        s.begin_first_recipe_once(Policy::FieldInitBaseDerivedFreshSymbolicBinary32, initial)
            .unwrap();
        let seed_address = s.partial_recipes_seed().unwrap() as *const PartialRecipesSeed;
        let first_address = s.partial_recipes_seed().unwrap().recipe() as *const RecipeState;
        let (scaffold_address, names_address) = {
            let view = s
                .partial_recipes_seed()
                .unwrap()
                .registration_view()
                .unwrap();
            (
                view.scaffold() as *const ManagerScaffold,
                view.names() as *const BTreeMap<String, i32>,
            )
        };
        let old_probe = s.recipe_seed_probe().unwrap();
        let first_probe = s
            .partial_recipes_seed()
            .unwrap()
            .recipe_probe(0)
            .unwrap()
            .unwrap();
        let timer = s.timer_queue_probe();
        let prior = timer.snapshot().unwrap();
        let progress = s.continue_recipes_once(policy, limits).unwrap();
        assert_eq!(progress.registered_count, 2);
        assert_eq!(
            progress.next,
            MissionSpan::new(MissionOrigin::PackageMember(947), 422..457)
        );
        assert_eq!(*s.next_unsupported(), progress.next);
        let seed = s.partial_recipes_seed().unwrap();
        assert_eq!(seed as *const PartialRecipesSeed, seed_address);
        assert_eq!(seed.recipe() as *const RecipeState, first_address);
        assert!(old_probe.seed_is_live() && old_probe.recipe_is_live() && first_probe.is_live());
        let second_probe = seed.recipe_probe(1).unwrap().unwrap();
        let view = seed.registration_view().unwrap();
        assert_eq!(view.scaffold() as *const ManagerScaffold, scaffold_address);
        assert_eq!(view.names() as *const BTreeMap<String, i32>, names_address);
        assert_eq!(view.recipe_count(), 2);
        assert_eq!(
            view.recipe_at(0).unwrap() as *const RecipeState,
            first_address
        );
        assert_eq!(view.names().get("CraftTorch"), Some(&0));
        assert_eq!(view.names().get("CraftFireplace"), Some(&1));
        assert_eq!(view.current_registration_index(), 1);
        assert_eq!(view.pre_registration_id(0), Some(Slot::Unwritten));
        assert_eq!(view.pre_registration_id(1), Some(Slot::Unwritten));
        assert_eq!(view.scaffold().registration_index, 1);
        let r = view.recipe_at(1).unwrap();
        assert_eq!(r.symbolic_class_name(), "CraftFireplace");
        assert_eq!(
            r.source_declaration(),
            MissionSpan::new(MissionOrigin::PackageMember(790), 0..42)
        );
        assert_eq!(r.id(), Slot::Value(1));
        assert_eq!(r.name, "#STR_CraftFireplace0");
        assert_eq!(r.instant, Slot::Value(false));
        assert_eq!(r.uid, 59);
        assert_eq!(r.number_of_results, 1);
        assert_eq!(r.animation_length.to_bits(), 0x3f800000);
        assert_eq!(r.specialty.to_bits(), 0x3ca3d70a);
        assert_eq!(r.anywhere_in_inventory, Slot::Unwritten);
        assert!(r.animation_infos.is_empty() && r.ingredients_to_delete.is_empty());
        assert_eq!(
            r.ingredients[0].alternatives,
            [
                "WoodenStick",
                "Firewood",
                "Rag",
                "BandageDressing",
                "Paper",
                "ItemBook",
                "Bark_Birch",
                "Bark_Oak",
                "Bark_Palm",
                "MorsecodeLeaflet_blood",
                "MorsecodeLeaflet_fire",
                "MorsecodeLeaflet_coffee"
            ]
        );
        assert_eq!(
            r.ingredients[0].sound_categories,
            [
                "",
                "FireplaceDeploy_firewood",
                "",
                "",
                "",
                "",
                "",
                "",
                "",
                "",
                "",
                ""
            ]
        );
        assert_eq!(
            r.ingredients[1].alternatives,
            [
                "WoodenStick",
                "Firewood",
                "Rag",
                "BandageDressing",
                "Paper",
                "GiftWrapPaper",
                "ItemBook",
                "Bark_Birch",
                "Bark_Oak",
                "Bark_Palm",
                "EyeMask_ColorBase",
                "MorsecodeLeaflet_blood",
                "MorsecodeLeaflet_fire",
                "MorsecodeLeaflet_coffee"
            ]
        );
        assert_eq!(
            r.ingredients[1].sound_categories,
            [
                "FireplaceDeploy",
                "FireplaceDeploy_firewood",
                "FireplaceDeploy",
                "FireplaceDeploy",
                "FireplaceDeploy",
                "FireplaceDeploy",
                "FireplaceDeploy",
                "FireplaceDeploy",
                "FireplaceDeploy",
                "FireplaceDeploy",
                "FireplaceDeploy",
                "FireplaceDeploy",
                "FireplaceDeploy",
                "FireplaceDeploy"
            ]
        );
        for x in &r.ingredients {
            assert_eq!(
                (x.item.clone(), x.sorted.clone()),
                (Slot::Unwritten, Slot::Null)
            );
            assert_eq!(
                (x.min_damage, x.max_damage, x.min_quantity, x.max_quantity),
                (
                    Slot::Value(-1.0),
                    Slot::Value(3.0),
                    Slot::Value(1.0),
                    Slot::Value(-1.0)
                )
            );
            assert_eq!(
                (x.add_health, x.set_health, x.add_quantity),
                (Slot::Value(0.0), Slot::Value(-1.0), Slot::Value(0.0))
            );
            assert_eq!(
                (x.destroy, x.use_soft_skills),
                (Slot::Value(false), Slot::Value(false))
            );
        }
        for (i, x) in r.results.iter().enumerate() {
            assert_eq!(x.spawn_distance.to_bits(), 0x3f19999a);
            if i == 0 {
                assert_eq!(x.item, Slot::Value("Fireplace".into()));
                assert_eq!(
                    (x.set_full_quantity, x.set_quantity, x.set_health),
                    (Slot::Value(false), Slot::Value(-1.0), Slot::Value(-1.0))
                );
                assert_eq!(
                    (
                        x.inherits_health,
                        x.inherits_color,
                        x.to_inventory,
                        x.replaces_ingredient
                    ),
                    (
                        Slot::Value(-2),
                        Slot::Value(-1),
                        Slot::Value(-2),
                        Slot::Value(-1)
                    )
                );
                assert_eq!(x.use_soft_skills, Slot::Value(false));
            } else {
                assert_eq!(x.item, Slot::Unwritten);
                assert_eq!(
                    (x.set_full_quantity, x.set_quantity, x.set_health),
                    (Slot::Unwritten, Slot::Unwritten, Slot::Unwritten)
                );
                assert_eq!(
                    (
                        x.inherits_health,
                        x.inherits_color,
                        x.to_inventory,
                        x.replaces_ingredient
                    ),
                    (
                        Slot::Unwritten,
                        Slot::Unwritten,
                        Slot::Unwritten,
                        Slot::Unwritten
                    )
                );
                assert_eq!(x.use_soft_skills, Slot::Unwritten);
            }
        }
        let events = view.helper_events(1).unwrap();
        assert_eq!(events.len(), 27);
        assert_eq!(
            events
                .iter()
                .filter(|x| matches!(x, HelperEvent::InsertIngredient { .. }))
                .count(),
            11
        );
        assert_eq!(
            events
                .iter()
                .filter(|x| matches!(x, HelperEvent::InsertIngredientEx { .. }))
                .count(),
            15
        );
        for (i, event) in events.iter().take(26).enumerate() {
            let (slot, position) = if i < 12 { (0, i) } else { (1, i - 12) };
            let expected_name = &r.ingredients[slot].alternatives[position];
            let expected_sound = &r.ingredients[slot].sound_categories[position];
            let actual = match event {
                HelperEvent::InsertIngredient {
                    index,
                    name,
                    sound_category,
                    uid,
                    show_item,
                } => {
                    assert!(i < 12 && i != 1);
                    (index, name, sound_category, uid, show_item)
                }
                HelperEvent::InsertIngredientEx {
                    index,
                    name,
                    sound_category,
                    uid,
                    show_item,
                } => {
                    assert!(i == 1 || i >= 12);
                    (index, name, sound_category, uid, show_item)
                }
                _ => panic!("unexpected helper"),
            };
            assert_eq!(
                (*actual.0, actual.1, actual.2, *actual.3, *actual.4),
                (slot, expected_name, expected_sound, 59, false)
            );
        }
        assert_eq!(
            events.last(),
            Some(&HelperEvent::AddResult {
                name: "Fireplace".into()
            })
        );
        assert_eq!(
            view.registration_events(1).unwrap(),
            [
                RegistrationEvent::TestPreviousIndex {
                    previous: 0,
                    limit: 2048,
                    exceeded: false
                },
                RegistrationEvent::AppendRecipe { index: 1 },
                RegistrationEvent::AssignManagerIndex { index: 1 },
                RegistrationEvent::SetRecipeId { index: 1 },
                RegistrationEvent::ResolveSymbolicClassName {
                    name: "CraftFireplace"
                },
                RegistrationEvent::InsertName {
                    name: "CraftFireplace",
                    index: 1
                }
            ]
        );
        drop(view);
        assert_eq!(timer.snapshot().unwrap(), prior);
        assert_eq!(s.global().unwrap().plugin_count(), 7);
        assert_eq!(s.phase_objects.len(), 7);
        assert!(
            !s.global()
                .unwrap()
                .plugins
                .contains_key("PluginRecipesManager")
        );
        assert!(second_probe.is_live());
        assert_eq!(
            s.continue_recipes_once(policy, limits).unwrap_err(),
            ContinuationError::AlreadyAttempted
        );
        drop(s);
        assert!(
            !old_probe.seed_is_live()
                && !old_probe.recipe_is_live()
                && !first_probe.is_live()
                && !second_probe.is_live()
        );
        assert!(timer.snapshot().is_none());

        for mode in 0..12 {
            let (mut bad, handle) = ready(&plan);
            bad.begin_first_recipe_once(Policy::FieldInitBaseDerivedFreshSymbolicBinary32, initial)
                .unwrap();
            let old = bad.recipe_seed_probe().unwrap();
            let timer = bad.timer_queue_probe();
            let prior = timer.snapshot().unwrap();
            let old_seed_address = bad.partial_recipes_seed().unwrap() as *const PartialRecipesSeed;
            let first = bad.partial_recipes_seed().unwrap().recipe() as *const RecipeState;
            if mode == 9 {
                bad.remove_lifecycle(&handle).unwrap();
            }
            if mode == 10 {
                bad.global.as_mut().unwrap().registry.swap(7, 8);
            }
            let l = match mode {
                0 => ContinuationLimits {
                    max_recipe_entries: 1,
                    ..limits
                },
                1 => ContinuationLimits {
                    max_name_entries: 1,
                    ..limits
                },
                2 => ContinuationLimits {
                    max_total_ingredient_values: 28,
                    ..limits
                },
                3 => ContinuationLimits {
                    max_total_sound_values: 28,
                    ..limits
                },
                4 => ContinuationLimits {
                    max_helper_events: 30,
                    ..limits
                },
                5 => ContinuationLimits {
                    max_result_slots_per_recipe: 9,
                    ..limits
                },
                6 => ContinuationLimits {
                    max_operations: 62,
                    ..limits
                },
                7 => ContinuationLimits {
                    fail_before_commit: true,
                    ..limits
                },
                _ => limits,
            };
            let held_seed = if mode == 11 {
                Some(Rc::clone(bad.recipes_seed.as_ref().unwrap()))
            } else {
                None
            };
            let held_view = held_seed
                .as_ref()
                .map(|seed| seed.registration_view().unwrap());
            let expected = match mode {
                0..=6 => ContinuationError::Capacity,
                7 => ContinuationError::Injected,
                9 => ContinuationError::Prerequisite,
                10 => ContinuationError::WrongType,
                11 => ContinuationError::BorrowConflict,
                _ => ContinuationError::Capacity,
            };
            if mode == 8 {
                // Deliberately break the prior manager/list identity.
                bad.global
                    .as_mut()
                    .unwrap()
                    .plugins
                    .remove("PluginVariables");
            }
            let expected = if mode == 8 {
                ContinuationError::Prerequisite
            } else {
                expected
            };
            assert_eq!(bad.continue_recipes_once(policy, l).unwrap_err(), expected);
            drop(held_view);
            drop(held_seed);
            assert!(old.seed_is_live() && old.recipe_is_live());
            assert_eq!(
                bad.partial_recipes_seed().unwrap() as *const PartialRecipesSeed,
                old_seed_address
            );
            assert_eq!(
                bad.partial_recipes_seed().unwrap().recipe() as *const RecipeState,
                first
            );
            let view = bad
                .partial_recipes_seed()
                .unwrap()
                .registration_view()
                .unwrap();
            assert_eq!(view.recipe_count(), 1);
            assert_eq!(view.names().get("CraftTorch"), Some(&0));
            assert_eq!(view.current_registration_index(), 0);
            drop(view);
            assert_eq!(timer.snapshot().unwrap(), prior);
            assert_eq!(
                bad.global().unwrap().plugin_count(),
                if mode == 8 { 6 } else { 7 }
            );
            assert_eq!(bad.phase_objects.len(), 7);
            assert_eq!(
                bad.partial_recipes_seed().unwrap().lifespan_scope(),
                lifespan::ProfileScope::SelectedSourceSlice
            );
            assert_eq!(bad.next_unsupported().range, 383..418);
            assert_eq!(
                bad.continue_recipes_once(policy, limits).unwrap_err(),
                ContinuationError::AlreadyAttempted
            );
        }
    }
    #[test]
    #[ignore = "requires pinned original inputs"]
    fn c96_batch_pinned_source_smoke() {
        let root = std::path::PathBuf::from(std::env::var_os("DAYZ_C58_REFERENCE").unwrap());
        let bytes = std::fs::read(root.join("dta/scripts.pbo")).unwrap();
        let hash: [u8; 32] = Sha256::digest(&bytes).into();
        let package = SharedPinnedPackage::from_bytes(bytes, &[hash]).unwrap();
        let mission =
            std::fs::read(root.join("mpmissions/dayzOffline.chernarusplus/init.c")).unwrap();
        let source = MissionMainSource::from_shared(mission, package).unwrap();
        let plan = prepare_factory(&source, FactoryLimits::default()).unwrap();
        let mut no_seed = PartialSession::prepare(&plan).unwrap();
        assert_eq!(
            no_seed
                .continue_recipe_batch_once(BatchPolicy::PinnedLiteralInitBinary32, c96_limits()),
            Err(BatchError::MissingSeed)
        );
        assert_eq!(
            no_seed
                .continue_recipe_batch_once(BatchPolicy::PinnedLiteralInitBinary32, c96_limits()),
            Err(BatchError::AlreadyAttempted)
        );
        let (mut s, _) = ready(&plan);
        s.begin_first_recipe_once(
            Policy::FieldInitBaseDerivedFreshSymbolicBinary32,
            Limits {
                max_phase_objects: 7,
                max_recipe_entries: 1,
                max_name_entries: 1,
                max_ingredient_values: 3,
                max_result_slots: 10,
                max_manager_fixed_slots: 534,
                fail_before_publish: false,
            },
        )
        .unwrap();
        s.continue_recipes_once(
            ContinuationPolicy::FieldInitBaseDerivedSymbolicBinary32,
            ContinuationLimits {
                max_recipe_entries: 2,
                max_name_entries: 2,
                max_total_ingredient_values: 29,
                max_total_sound_values: 29,
                max_helper_events: 31,
                max_result_slots_per_recipe: 10,
                max_operations: 63,
                fail_before_commit: false,
            },
        )
        .unwrap();
        let seed_ptr = s.partial_recipes_seed().unwrap() as *const PartialRecipesSeed;
        let weak0 = s
            .partial_recipes_seed()
            .unwrap()
            .recipe_probe(0)
            .unwrap()
            .unwrap();
        let weak1 = s
            .partial_recipes_seed()
            .unwrap()
            .recipe_probe(1)
            .unwrap()
            .unwrap();
        let queue = s.timer_queue_probe().snapshot().unwrap();
        let (first_ptr, second_ptr, map_ptr, scaffold_ptr) = {
            let v = s
                .partial_recipes_seed()
                .unwrap()
                .registration_view()
                .unwrap();
            (
                v.recipe_at(0).unwrap() as *const RecipeState,
                v.recipe_at(1).unwrap() as *const RecipeState,
                v.names() as *const _,
                v.scaffold() as *const _,
            )
        };
        let limits = c96_limits();
        let result = s
            .continue_recipe_batch_once(BatchPolicy::PinnedLiteralInitBinary32, limits)
            .unwrap();
        eprintln!("C96 usage {:?}", result.usage);

        let oracle_path =
            std::env::var_os("DAYZ_C96_ORACLE").expect("set DAYZ_C96_ORACLE to immutable R12 JSON");
        let oracle_bytes = std::fs::read(oracle_path).unwrap();
        assert!(source_matches(
            &oracle_bytes,
            "ac0fce3c823d497ef73d0c5f175264e89db47c04adcbbfdef385f96d4ef6b7de"
        ));
        let oracle: serde_json::Value = serde_json::from_slice(&oracle_bytes).unwrap();
        let view = s
            .partial_recipes_seed()
            .unwrap()
            .registration_view()
            .unwrap();
        assert_eq!(
            s.partial_recipes_seed().unwrap() as *const PartialRecipesSeed,
            seed_ptr
        );
        assert_eq!(view.recipe_at(0).unwrap() as *const RecipeState, first_ptr);
        assert_eq!(view.recipe_at(1).unwrap() as *const RecipeState, second_ptr);
        assert_eq!(view.names() as *const _, map_ptr);
        assert_eq!(view.scaffold() as *const _, scaffold_ptr);
        assert_eq!(s.timer_queue_probe().snapshot().unwrap(), queue);
        assert!(weak0.is_live() && weak1.is_live());
        for (i, row) in oracle["recipes"].as_array().unwrap().iter().enumerate() {
            let recipe = view.recipe_at(i + 2).unwrap();
            assert_eq!(
                recipe.symbolic_class_name(),
                row["class_name"].as_str().unwrap()
            );
            compare_oracle(&row["registered_recipe_state"], recipe);
            for (path, bits) in row["float32_le_hex_by_field"].as_object().unwrap() {
                let (name, index) = if let Some((name, rest)) = path.split_once('[') {
                    (
                        name,
                        Some(rest.trim_end_matches(']').parse::<usize>().unwrap()),
                    )
                } else {
                    (path.as_str(), None)
                };
                let x = match (name, index) {
                    ("m_AnimationLength", None) => recipe.animation_length,
                    ("m_Specialty", None) => recipe.specialty,
                    ("m_ResultSpawnDistance", Some(i)) => recipe.results[i].spawn_distance,
                    ("m_ResultSetHealth", Some(i)) => match recipe.results[i].set_health {
                        Slot::Value(v) => v,
                        _ => panic!(),
                    },
                    ("m_ResultSetQuantity", Some(i)) => match recipe.results[i].set_quantity {
                        Slot::Value(v) => v,
                        _ => panic!(),
                    },
                    (name, Some(i)) => {
                        let v = &recipe.ingredients[i];
                        match match name {
                            "m_MinDamageIngredient" => v.min_damage,
                            "m_MaxDamageIngredient" => v.max_damage,
                            "m_MinQuantityIngredient" => v.min_quantity,
                            "m_MaxQuantityIngredient" => v.max_quantity,
                            "m_IngredientAddHealth" => v.add_health,
                            "m_IngredientSetHealth" => v.set_health,
                            "m_IngredientAddQuantity" => v.add_quantity,
                            _ => panic!("unexpected float {path}"),
                        } {
                            Slot::Value(x) => x,
                            _ => panic!(),
                        }
                    }
                    _ => panic!("unexpected float {path}"),
                };
                assert_eq!(
                    x.to_le_bytes()
                        .iter()
                        .map(|b| format!("{b:02x}"))
                        .collect::<String>(),
                    bits.as_str().unwrap(),
                    "{path}"
                );
            }
            let raw = source
                .shared_package()
                .package()
                .stored_member_at(row["member"]["member"].as_u64().unwrap() as usize)
                .unwrap();
            let span = row["init"]["span"].as_array().unwrap();
            let init_start = span[0].as_u64().unwrap() as usize;
            let init_end = span[1].as_u64().unwrap() as usize;
            let body = &raw[init_start..init_end];
            let toks = crate::tokenize(body).unwrap();
            let significant: Vec<_> = toks
                .iter()
                .filter(|t| {
                    !matches!(
                        t.kind,
                        crate::Kind::Space
                            | crate::Kind::Newline
                            | crate::Kind::LineComment
                            | crate::Kind::BlockComment
                    )
                })
                .collect();
            let mut statements = Vec::new();
            let mut first = None;
            for token in significant.iter().skip(6) {
                let text = &body[token.span.clone()];
                if text == b"}" {
                    assert!(first.is_none());
                    break;
                }
                if first.is_none() {
                    first = Some(token.span.start + init_start);
                }
                if text == b";" {
                    statements.push((first.take().unwrap(), token.span.end + init_start));
                }
            }
            let expected_ops = row["ordered_init_operations"].as_array().unwrap();
            assert_eq!(statements.len(), expected_ops.len());
            for ((a, b), op) in statements.iter().zip(expected_ops) {
                assert_eq!(
                    (*a, *b),
                    (
                        op["statement"]["span"][0].as_u64().unwrap() as usize,
                        op["statement"]["span"][1].as_u64().unwrap() as usize
                    )
                );
            }
            let mut changed = raw.to_vec();
            changed[0] ^= 1;
            assert!(!source_matches(
                &changed,
                row["member"]["sha256"].as_str().unwrap()
            ));
            let mut prior = 0;
            let mut helper_index = 0;
            for (j, op) in row["ordered_init_operations"]
                .as_array()
                .unwrap()
                .iter()
                .enumerate()
            {
                assert_eq!(op["order"].as_u64().unwrap() as usize, j + 1);
                let span = op["statement"]["span"].as_array().unwrap();
                let a = span[0].as_u64().unwrap() as usize;
                let b = span[1].as_u64().unwrap() as usize;
                assert!(a >= prior && b > a);
                prior = b;
                assert!(source_matches(
                    &raw[a..b],
                    op["statement"]["sha256"].as_str().unwrap()
                ));
                if op["kind"] == "assignment" {
                    let lit = &op["literal"];
                    let sp = lit["anchor"]["span"].as_array().unwrap();
                    let a = sp[0].as_u64().unwrap() as usize;
                    let b = sp[1].as_u64().unwrap() as usize;
                    assert_eq!(&raw[a..b], lit["token"].as_str().unwrap().as_bytes());
                } else {
                    let event = &view.helper_events(i + 2).unwrap()[helper_index];
                    helper_index += 1;
                    let args = op["args"].as_array().unwrap();
                    for arg in args {
                        let sp = arg["anchor"]["span"].as_array().unwrap();
                        let a = sp[0].as_u64().unwrap() as usize;
                        let b = sp[1].as_u64().unwrap() as usize;
                        assert_eq!(&raw[a..b], arg["token"].as_str().unwrap().as_bytes());
                        assert!(source_matches(
                            &raw[a..b],
                            arg["anchor"]["sha256"].as_str().unwrap()
                        ));
                    }
                    match event {
                        HelperEvent::InsertIngredient {
                            index,
                            name,
                            sound_category,
                            uid,
                            show_item,
                        } => {
                            assert_eq!(op["helper"], "InsertIngredient");
                            assert_eq!(*index, args[0]["value"].as_u64().unwrap() as usize);
                            assert_eq!(name, args[1]["value"].as_str().unwrap());
                            assert_eq!(sound_category, "");
                            assert_eq!(*uid, 59);
                            assert!(!show_item);
                        }
                        HelperEvent::AddResult { name } => {
                            assert_eq!(op["helper"], "AddResult");
                            assert_eq!(name, args[0]["value"].as_str().unwrap());
                        }
                        _ => panic!("unexpected helper"),
                    }
                }
            }
            assert_eq!(helper_index, view.helper_events(i + 2).unwrap().len());
            assert_eq!(view.pre_registration_id(i + 2), Some(Slot::Unwritten));
            assert_eq!(
                view.registration_events(i + 2).unwrap(),
                &[
                    RegistrationEvent::TestPreviousIndex {
                        previous: (i + 1) as i32,
                        limit: 2048,
                        exceeded: false
                    },
                    RegistrationEvent::AppendRecipe {
                        index: (i + 2) as i32
                    },
                    RegistrationEvent::AssignManagerIndex {
                        index: (i + 2) as i32
                    },
                    RegistrationEvent::SetRecipeId {
                        index: (i + 2) as i32
                    },
                    RegistrationEvent::ResolveSymbolicClassName {
                        name: init_reader::SELECTORS[i].name
                    },
                    RegistrationEvent::InsertName {
                        name: init_reader::SELECTORS[i].name,
                        index: (i + 2) as i32
                    },
                ]
            );
            assert_eq!(view.current_registration_index(), 21);
            assert_eq!(
                view.names().get(recipe.symbolic_class_name()),
                Some(&((i + 2) as i32))
            );
        }
        drop(view);
        assert_eq!(result.registered_count, 22);
        assert_eq!(
            result.usage,
            BatchUsage {
                member_bytes: 84876,
                init_bytes: 78508,
                max_body_bytes: 5736,
                tokens: 12139,
                max_body_tokens: 880,
                operations: 1080,
                string_bytes: 7776
            }
        );
        assert_eq!(
            result.next,
            MissionSpan::new(MissionOrigin::PackageMember(947), 1355..1387)
        );
        assert_eq!(s.phase_objects.len(), 7);
        let weak_new = s
            .partial_recipes_seed()
            .unwrap()
            .recipe_probe(21)
            .unwrap()
            .unwrap();
        assert!(weak_new.is_live());
        assert_eq!(
            s.partial_recipes_seed()
                .unwrap()
                .registration_view()
                .unwrap()
                .recipe_count(),
            22
        );
        drop(s);
        assert!(!weak0.is_live() && !weak1.is_live() && !weak_new.is_live());
    }
    fn c96_limits() -> BatchLimits {
        BatchLimits {
            max_member_bytes: 84_876,
            max_init_bytes: 78_508,
            max_body_bytes: 5736,
            max_tokens: 12_139,
            max_tokens_per_body: 880,
            max_operations: 1080,
            max_string_bytes: 7776,
            max_recipe_entries: 22,
            max_name_entries: 22,
            max_total_ingredient_values: 316,
            max_total_sound_values: 316,
            max_helper_events: 344,
            max_result_slots_per_recipe: 10,
            fail_before_commit: false,
        }
    }
    fn slot_json<T: serde::Serialize>(value: &Slot<T>) -> Option<serde_json::Value> {
        match value {
            Slot::Unwritten => None,
            Slot::Null => Some(serde_json::Value::Null),
            Slot::Value(v) => Some(serde_json::to_value(v).unwrap()),
        }
    }
    fn expected_at<'a>(
        v: &'a serde_json::Value,
        field: &str,
        index: usize,
    ) -> Option<&'a serde_json::Value> {
        v.get(field).and_then(|x| {
            if x.is_array() {
                x.get(index)
            } else {
                x.get(index.to_string())
            }
        })
    }
    fn check_number(actual: &serde_json::Value, expected: &serde_json::Value) {
        if let (Some(a), Some(b)) = (actual.as_f64(), expected.as_f64()) {
            assert_eq!((a as f32).to_bits(), (b as f32).to_bits());
        } else {
            assert_eq!(actual, expected);
        }
    }
    fn compare_slot<T: serde::Serialize>(
        v: &serde_json::Value,
        name: &str,
        i: usize,
        actual: &Slot<T>,
    ) {
        let a = slot_json(actual);
        let e = expected_at(v, name, i);
        match (a, e) {
            (None, None) => {}
            (Some(a), Some(e)) => check_number(&a, e),
            pair => panic!("slot mismatch {name}[{i}]: {pair:?}"),
        }
    }
    fn compare_oracle(v: &serde_json::Value, r: &RecipeState) {
        for (k, actual) in [
            ("m_Name", serde_json::json!(r.name)),
            ("m_IsInstaRecipe", slot_json(&r.instant).unwrap()),
            ("m_AnimationLength", serde_json::json!(r.animation_length)),
            ("m_Specialty", serde_json::json!(r.specialty)),
            ("m_RecipeUID", serde_json::json!(r.uid)),
            ("m_NumberOfResults", serde_json::json!(r.number_of_results)),
            (
                "m_ID",
                slot_json(&r.id()).unwrap_or(serde_json::Value::Null),
            ),
        ] {
            if k == "m_ID" && v.get(k).is_none() {
                assert_eq!(r.id(), Slot::Unwritten);
            } else {
                check_number(&actual, &v[k]);
            }
        }
        let metadata:Vec<_> = r.animation_infos.iter().map(|x|serde_json::json!({"m_IngredientName":x.ingredient,"m_AnimationUID":x.animation_id,"m_ItemVisible":x.item_visible})).collect();
        assert_eq!(v["m_AnimationInfos"], serde_json::json!(metadata));
        assert_eq!(v["m_IngredientsToBeDeleted"], serde_json::json!([]));
        for (i, x) in r.ingredients.iter().enumerate() {
            assert_eq!(v["m_Ingredients"][i], serde_json::json!(x.alternatives));
            assert_eq!(
                v["m_SoundCategories"][i],
                serde_json::json!(x.sound_categories)
            );
            compare_slot(v, "m_IngredientsSorted", i, &x.sorted);
            compare_slot(v, "m_Items", i, &x.item);
            compare_slot(v, "m_MinDamageIngredient", i, &x.min_damage);
            compare_slot(v, "m_MaxDamageIngredient", i, &x.max_damage);
            compare_slot(v, "m_MinQuantityIngredient", i, &x.min_quantity);
            compare_slot(v, "m_MaxQuantityIngredient", i, &x.max_quantity);
            compare_slot(v, "m_IngredientAddHealth", i, &x.add_health);
            compare_slot(v, "m_IngredientSetHealth", i, &x.set_health);
            compare_slot(v, "m_IngredientAddQuantity", i, &x.add_quantity);
            compare_slot(v, "m_IngredientDestroy", i, &x.destroy);
            compare_slot(v, "m_IngredientUseSoftSkills", i, &x.use_soft_skills);
        }
        for (i, x) in r.results.iter().enumerate() {
            check_number(
                &serde_json::json!(x.spawn_distance),
                expected_at(v, "m_ResultSpawnDistance", i).unwrap(),
            );
            compare_slot(v, "m_ItemsToCreate", i, &x.item);
            compare_slot(v, "m_ResultSetFullQuantity", i, &x.set_full_quantity);
            compare_slot(v, "m_ResultSetQuantity", i, &x.set_quantity);
            compare_slot(v, "m_ResultSetHealth", i, &x.set_health);
            compare_slot(v, "m_ResultInheritsHealth", i, &x.inherits_health);
            compare_slot(v, "m_ResultInheritsColor", i, &x.inherits_color);
            compare_slot(v, "m_ResultToInventory", i, &x.to_inventory);
            compare_slot(v, "m_ResultUseSoftSkills", i, &x.use_soft_skills);
            compare_slot(v, "m_ResultReplacesIngredient", i, &x.replaces_ingredient);
        }
        assert_eq!(
            slot_json(&r.anywhere_in_inventory),
            v.get("m_CanBePerformedAnywhereInInventory").cloned()
        );
    }
    #[test]
    fn c96_reader_rejects_unsupported_and_preserves_order() {
        let sel = &init_reader::SELECTORS[0];
        let limits = c96_limits();
        for text in [
            "override void Init(){ m_Name = \"bad\\\\q\"; }",
            "override void Init(){ m_Name = someCall(); }",
            "override void Init(){ m_Name = \"x\"; unknown(); }",
            "override void Init(){ InsertIngredient(2,\"x\"); }",
            "override void Init(){ InsertIngredient(0,\"x\",59); }",
            "override void Init(){ m_MinDamageIngredient[2] = 0; }",
            "override void Init(){ m_IngredientDestroy[0] = 2; }",
            "override void Init(){ m_ResultToInventory[0] = true; }",
            "override void Init(){ m_ResultToInventory[0] = 2147483648; }",
            "override void Init(){ m_AnimationLength = 1e999; }",
            "override void Init(){ for (;;) {} }",
            "override void Init(){ m_Name = \"x\" }",
            "override void Init(){\n#define X 1\n}",
        ] {
            let mut usage = BatchUsage::default();
            assert!(
                init_reader::parse(text.as_bytes(), sel, &limits, &mut usage).is_err(),
                "accepted {text}"
            );
        }
        let mut usage = BatchUsage::default();
        let text=b"override void Init(){ m_ResultInheritsHealth[0] = 1; m_ResultInheritsHealth[0] = -1; m_IngredientDestroy[0] = 1; m_ResultToInventory[1] = false; m_Specialty = -0.0; }";
        let (r, _) = init_reader::parse(text, sel, &limits, &mut usage).unwrap();
        assert_eq!(r.results[0].inherits_health, Slot::Value(-1));
        assert_eq!(r.results[1].inherits_health, Slot::Unwritten);
        assert_eq!(r.ingredients[0].destroy, Slot::Value(true));
        assert_eq!(r.results[1].to_inventory, Slot::Value(0));
        assert_eq!(r.specialty.to_bits(), (-0.0_f32).to_bits());
        assert_eq!(usage.operations, 5);
    }
    #[test]
    #[ignore = "requires pinned original inputs"]
    fn c96_failure_boundaries_are_terminal_and_atomic() {
        let root = std::path::PathBuf::from(std::env::var_os("DAYZ_C58_REFERENCE").unwrap());
        let bytes = std::fs::read(root.join("dta/scripts.pbo")).unwrap();
        let hash: [u8; 32] = Sha256::digest(&bytes).into();
        let package = SharedPinnedPackage::from_bytes(bytes, &[hash]).unwrap();
        let mission =
            std::fs::read(root.join("mpmissions/dayzOffline.chernarusplus/init.c")).unwrap();
        let source = MissionMainSource::from_shared(mission, package).unwrap();
        let plan = prepare_factory(&source, FactoryLimits::default()).unwrap();
        for case in 0..16 {
            let (mut s, _) = ready(&plan);
            s.begin_first_recipe_once(
                Policy::FieldInitBaseDerivedFreshSymbolicBinary32,
                Limits {
                    max_phase_objects: 7,
                    max_recipe_entries: 1,
                    max_name_entries: 1,
                    max_ingredient_values: 3,
                    max_result_slots: 10,
                    max_manager_fixed_slots: 534,
                    fail_before_publish: false,
                },
            )
            .unwrap();
            s.continue_recipes_once(
                ContinuationPolicy::FieldInitBaseDerivedSymbolicBinary32,
                ContinuationLimits {
                    max_recipe_entries: 2,
                    max_name_entries: 2,
                    max_total_ingredient_values: 29,
                    max_total_sound_values: 29,
                    max_helper_events: 31,
                    max_result_slots_per_recipe: 10,
                    max_operations: 63,
                    fail_before_commit: false,
                },
            )
            .unwrap();
            let seed = Rc::clone(s.recipes_seed.as_ref().unwrap());
            let queue = s.timer_queue_probe().snapshot().unwrap();
            let weak0 = seed.recipe_probe(0).unwrap().unwrap();
            let weak1 = seed.recipe_probe(1).unwrap().unwrap();
            let (seed_ptr, first_ptr, second_ptr, map_ptr, scaffold_ptr) = {
                let v = seed.registration_view().unwrap();
                (
                    Rc::as_ptr(&seed),
                    v.recipe_at(0).unwrap() as *const RecipeState,
                    v.recipe_at(1).unwrap() as *const RecipeState,
                    v.names() as *const _,
                    v.scaffold() as *const _,
                )
            };
            let mut limits = c96_limits();
            match case {
                0 => limits.max_member_bytes -= 1,
                1 => limits.max_init_bytes -= 1,
                2 => limits.max_body_bytes -= 1,
                3 => limits.max_tokens -= 1,
                4 => limits.max_tokens_per_body -= 1,
                5 => limits.max_operations -= 1,
                6 => limits.max_string_bytes -= 1,
                7 => limits.max_recipe_entries -= 1,
                8 => limits.max_name_entries -= 1,
                9 => limits.max_total_ingredient_values -= 1,
                10 => limits.max_total_sound_values -= 1,
                11 => limits.max_helper_events -= 1,
                12 => limits.max_result_slots_per_recipe -= 1,
                13 => limits.fail_before_commit = true,
                14 => limits.max_tokens = usize::MAX,
                _ => {}
            }
            let guard = if case == 15 {
                Some(seed.state.borrow())
            } else {
                None
            };
            let actual = s
                .continue_recipe_batch_once(BatchPolicy::PinnedLiteralInitBinary32, limits)
                .unwrap_err();
            let expected = match case {
                13 => BatchError::Injected,
                14 => BatchError::InvalidLimits,
                15 => BatchError::BorrowConflict,
                _ => BatchError::Capacity,
            };
            assert_eq!(actual, expected, "case {case}");
            drop(guard);
            assert_eq!(
                s.continue_recipe_batch_once(BatchPolicy::PinnedLiteralInitBinary32, c96_limits())
                    .unwrap_err(),
                BatchError::AlreadyAttempted
            );
            let v = seed.registration_view().unwrap();
            assert_eq!(v.recipe_count(), 2);
            assert_eq!(v.current_registration_index(), 1);
            assert_eq!(v.names().len(), 2);
            assert_eq!(Rc::as_ptr(&seed), seed_ptr);
            assert_eq!(v.recipe_at(0).unwrap() as *const _, first_ptr);
            assert_eq!(v.recipe_at(1).unwrap() as *const _, second_ptr);
            assert_eq!(v.names() as *const _, map_ptr);
            assert_eq!(v.scaffold() as *const _, scaffold_ptr);
            assert!(weak0.is_live() && weak1.is_live());
            assert_eq!(s.timer_queue_probe().snapshot().unwrap(), queue);
            assert_eq!(
                *s.next_unsupported(),
                MissionSpan::new(MissionOrigin::PackageMember(947), 422..457)
            );
        }
    }
    fn c97_ready<'p, 's>(plan: &'p FactoryPlan<'s>) -> PartialSession<'p, 's> {
        let (mut s, _) = ready(plan);
        s.begin_first_recipe_once(
            Policy::FieldInitBaseDerivedFreshSymbolicBinary32,
            Limits {
                max_phase_objects: 7,
                max_recipe_entries: 1,
                max_name_entries: 1,
                max_ingredient_values: 3,
                max_result_slots: 10,
                max_manager_fixed_slots: 534,
                fail_before_publish: false,
            },
        )
        .unwrap();
        s.continue_recipes_once(
            ContinuationPolicy::FieldInitBaseDerivedSymbolicBinary32,
            ContinuationLimits {
                max_recipe_entries: 2,
                max_name_entries: 2,
                max_total_ingredient_values: 29,
                max_total_sound_values: 29,
                max_helper_events: 31,
                max_result_slots_per_recipe: 10,
                max_operations: 63,
                fail_before_commit: false,
            },
        )
        .unwrap();
        s.continue_recipe_batch_once(
            BatchPolicy::PinnedLiteralInitBinary32,
            BatchLimits::default(),
        )
        .unwrap();
        s
    }
    #[test]
    #[ignore = "requires pinned original inputs"]
    fn c97_pinned_batch_oracle() {
        let root = std::path::PathBuf::from(std::env::var_os("DAYZ_C58_REFERENCE").unwrap());
        let bytes = std::fs::read(root.join("dta/scripts.pbo")).unwrap();
        let hash: [u8; 32] = Sha256::digest(&bytes).into();
        let package = SharedPinnedPackage::from_bytes(bytes, &[hash]).unwrap();
        let mission =
            std::fs::read(root.join("mpmissions/dayzOffline.chernarusplus/init.c")).unwrap();
        let source = MissionMainSource::from_shared(mission, package).unwrap();
        let plan = prepare_factory(&source, FactoryLimits::default()).unwrap();
        let mut s = c97_ready(&plan);
        let before = {
            let v = s
                .partial_recipes_seed()
                .unwrap()
                .registration_view()
                .unwrap();
            (
                v.scaffold() as *const _,
                v.names() as *const _,
                (0..22)
                    .map(|i| v.recipe_at(i).unwrap() as *const RecipeState)
                    .collect::<Vec<_>>(),
                (0..22)
                    .map(|i| {
                        (
                            v.helper_events(i).unwrap().to_vec(),
                            v.registration_events(i).unwrap().to_vec(),
                        )
                    })
                    .collect::<Vec<_>>(),
            )
        };
        let seed_ptr = s.partial_recipes_seed().unwrap() as *const PartialRecipesSeed;
        let queue = s.timer_queue_probe().snapshot().unwrap();
        let weak = s
            .partial_recipes_seed()
            .unwrap()
            .recipe_probe(21)
            .unwrap()
            .unwrap();
        let result = s
            .continue_recipe_animation_batch_once(
                AnimationBatchPolicy::PinnedInitSuccessfulEmptyInsertBinary32,
                c97_limits(),
            )
            .unwrap();
        eprintln!("C97 usage {:?}", result.usage);
        assert_eq!(
            result.usage,
            AnimationBatchUsage {
                batch: BatchUsage {
                    member_bytes: 86744,
                    init_bytes: 80861,
                    max_body_bytes: 5729,
                    tokens: 12432,
                    max_body_tokens: 880,
                    operations: 1101,
                    string_bytes: 8109
                },
                metadata_objects: 2,
                max_metadata_per_recipe: 1,
                metadata_constructor_writes: 6,
                insert_at_calls: 2,
                loop_bodies: 0,
                host_calls: 0
            }
        );
        assert_eq!(result.registered_count, 43);
        assert_eq!(
            result.next,
            MissionSpan::new(MissionOrigin::PackageMember(947), 2420..2461)
        );
        let oracle = std::fs::read(std::env::var_os("DAYZ_C97_ORACLE").unwrap()).unwrap();
        assert!(source_matches(
            &oracle,
            "b2254df23c467d4a194bef6f41a936ede855be41c5045458ffa35b7ed162fa85"
        ));
        let oracle: serde_json::Value = serde_json::from_slice(&oracle).unwrap();
        let v = s
            .partial_recipes_seed()
            .unwrap()
            .registration_view()
            .unwrap();
        assert_eq!(
            s.partial_recipes_seed().unwrap() as *const PartialRecipesSeed,
            seed_ptr
        );
        assert_eq!(v.scaffold() as *const _, before.0);
        assert_eq!(v.names() as *const _, before.1);
        for (i, p) in before.2.iter().enumerate() {
            assert_eq!(v.recipe_at(i).unwrap() as *const RecipeState, *p);
            assert_eq!(v.helper_events(i).unwrap(), before.3[i].0);
            assert_eq!(v.registration_events(i).unwrap(), before.3[i].1);
        }
        for (i, row) in oracle["recipes"].as_array().unwrap().iter().enumerate() {
            let recipe = v.recipe_at(i + 22).unwrap();
            assert_eq!(
                recipe.symbolic_class_name(),
                row["class_name"].as_str().unwrap()
            );
            compare_oracle(&row["registered_recipe_state"], recipe);
            let selector = &init_reader::ANIMATION_SELECTORS[i];
            assert_eq!(
                selector.member,
                row["member"]["member"].as_u64().unwrap() as usize
            );
            assert_eq!(
                selector.declaration,
                (
                    row["declaration"]["span"][0].as_u64().unwrap() as usize,
                    row["declaration"]["span"][1].as_u64().unwrap() as usize
                )
            );
            assert_eq!(
                selector.init,
                (
                    row["init"]["span"][0].as_u64().unwrap() as usize,
                    row["init"]["span"][1].as_u64().unwrap() as usize
                )
            );
            assert_eq!(
                selector.registration,
                (
                    row["registration"]["span"][0].as_u64().unwrap() as usize,
                    row["registration"]["span"][1].as_u64().unwrap() as usize
                )
            );
            let next = if i + 1 < 21 {
                init_reader::ANIMATION_SELECTORS[i + 1].registration
            } else {
                (2420, 2461)
            };
            assert_eq!(
                next,
                (
                    row["next_registration_cursor"]["anchor"]["span"][0]
                        .as_u64()
                        .unwrap() as usize,
                    row["next_registration_cursor"]["anchor"]["span"][1]
                        .as_u64()
                        .unwrap() as usize
                )
            );

            for (path, bits) in row["float32_le_hex_by_field"].as_object().unwrap() {
                let (name, index) = if let Some((name, rest)) = path.split_once('[') {
                    (
                        name,
                        Some(rest.trim_end_matches(']').parse::<usize>().unwrap()),
                    )
                } else {
                    (path.as_str(), None)
                };
                let x = match (name, index) {
                    ("m_AnimationLength", None) => recipe.animation_length,
                    ("m_Specialty", None) => recipe.specialty,
                    ("m_ResultSpawnDistance", Some(i)) => recipe.results[i].spawn_distance,
                    ("m_ResultSetHealth", Some(i)) => match recipe.results[i].set_health {
                        Slot::Value(v) => v,
                        _ => panic!(),
                    },
                    ("m_ResultSetQuantity", Some(i)) => match recipe.results[i].set_quantity {
                        Slot::Value(v) => v,
                        _ => panic!(),
                    },
                    (name, Some(i)) => {
                        let v = &recipe.ingredients[i];
                        match match name {
                            "m_MinDamageIngredient" => v.min_damage,
                            "m_MaxDamageIngredient" => v.max_damage,
                            "m_MinQuantityIngredient" => v.min_quantity,
                            "m_MaxQuantityIngredient" => v.max_quantity,
                            "m_IngredientAddHealth" => v.add_health,
                            "m_IngredientSetHealth" => v.set_health,
                            "m_IngredientAddQuantity" => v.add_quantity,
                            _ => panic!("unexpected float {path}"),
                        } {
                            Slot::Value(x) => x,
                            _ => panic!(),
                        }
                    }
                    _ => panic!("unexpected float {path}"),
                };
                assert_eq!(
                    x.to_le_bytes()
                        .iter()
                        .map(|b| format!("{b:02x}"))
                        .collect::<String>(),
                    bits.as_str().unwrap(),
                    "{path}"
                );
            }
            let raw = source
                .shared_package()
                .package()
                .stored_member_at(row["member"]["member"].as_u64().unwrap() as usize)
                .unwrap();
            let span = row["init"]["span"].as_array().unwrap();
            let init_start = span[0].as_u64().unwrap() as usize;
            let init_end = span[1].as_u64().unwrap() as usize;
            let body = &raw[init_start..init_end];
            let toks = crate::tokenize(body).unwrap();
            let significant: Vec<_> = toks
                .iter()
                .filter(|t| {
                    !matches!(
                        t.kind,
                        crate::Kind::Space
                            | crate::Kind::Newline
                            | crate::Kind::LineComment
                            | crate::Kind::BlockComment
                    )
                })
                .collect();
            let mut statements = Vec::new();
            let mut first = None;
            for token in significant.iter().skip(6) {
                let text = &body[token.span.clone()];
                if text == b"}" {
                    assert!(first.is_none());
                    break;
                }
                if first.is_none() {
                    first = Some(token.span.start + init_start);
                }
                if text == b";" {
                    statements.push((first.take().unwrap(), token.span.end + init_start));
                }
            }
            let expected_ops = row["ordered_init_operations"].as_array().unwrap();
            assert_eq!(statements.len(), expected_ops.len());
            for ((a, b), op) in statements.iter().zip(expected_ops) {
                assert_eq!(
                    (*a, *b),
                    (
                        op["statement"]["span"][0].as_u64().unwrap() as usize,
                        op["statement"]["span"][1].as_u64().unwrap() as usize
                    )
                );
            }
            let mut changed = raw.to_vec();
            changed[0] ^= 1;
            assert!(!source_matches(
                &changed,
                row["member"]["sha256"].as_str().unwrap()
            ));
            let mut prior = 0;
            let mut helper_index = 0;
            for (j, op) in row["ordered_init_operations"]
                .as_array()
                .unwrap()
                .iter()
                .enumerate()
            {
                assert_eq!(op["order"].as_u64().unwrap() as usize, j + 1);
                let span = op["statement"]["span"].as_array().unwrap();
                let a = span[0].as_u64().unwrap() as usize;
                let b = span[1].as_u64().unwrap() as usize;
                assert!(a >= prior && b > a);
                prior = b;
                assert!(source_matches(
                    &raw[a..b],
                    op["statement"]["sha256"].as_str().unwrap()
                ));
                if op["kind"] == "assignment" {
                    let lit = &op["literal"];
                    let sp = lit["anchor"]["span"].as_array().unwrap();
                    let a = sp[0].as_u64().unwrap() as usize;
                    let b = sp[1].as_u64().unwrap() as usize;
                    assert_eq!(&raw[a..b], lit["token"].as_str().unwrap().as_bytes());
                } else {
                    let event = &v.helper_events(i + 22).unwrap()[helper_index];
                    helper_index += 1;
                    let args = op["args"].as_array().unwrap();
                    for arg in args {
                        let sp = arg["anchor"]["span"].as_array().unwrap();
                        let a = sp[0].as_u64().unwrap() as usize;
                        let b = sp[1].as_u64().unwrap() as usize;
                        assert_eq!(&raw[a..b], arg["token"].as_str().unwrap().as_bytes());
                        assert!(source_matches(
                            &raw[a..b],
                            arg["anchor"]["sha256"].as_str().unwrap()
                        ));
                    }
                    match event {
                        HelperEvent::InsertIngredient {
                            index,
                            name,
                            sound_category,
                            uid,
                            show_item,
                        } => {
                            assert_eq!(op["helper"], "InsertIngredient");
                            assert_eq!(*index, args[0]["value"].as_u64().unwrap() as usize);
                            assert_eq!(name, args[1]["value"].as_str().unwrap());
                            let resolved = &op["resolved_arguments"];
                            assert_eq!(sound_category, resolved["soundCategory"].as_str().unwrap());
                            assert_eq!(*uid, resolved["uid"].as_i64().unwrap() as i32);
                            assert_eq!(*show_item, resolved["showItem"].as_bool().unwrap());
                        }
                        HelperEvent::InsertIngredientEx {
                            index,
                            name,
                            sound_category,
                            uid,
                            show_item,
                        } => {
                            assert_eq!(op["helper"], "InsertIngredientEx");
                            let resolved = &op["resolved_arguments"];
                            assert_eq!(*index, args[0]["value"].as_u64().unwrap() as usize);
                            assert_eq!(name, args[1]["value"].as_str().unwrap());
                            assert_eq!(sound_category, args[2]["value"].as_str().unwrap());
                            assert_eq!(*uid, resolved["uid"].as_i64().unwrap() as i32);
                            assert_eq!(*show_item, resolved["showItem"].as_bool().unwrap());
                        }
                        HelperEvent::AddResult { name } => {
                            assert_eq!(op["helper"], "AddResult");
                            assert_eq!(name, args[0]["value"].as_str().unwrap());
                        }
                    }
                }
            }
            assert_eq!(helper_index, v.helper_events(i + 22).unwrap().len());
            assert_eq!(v.pre_registration_id(i + 22), Some(Slot::Unwritten));
            assert_eq!(
                v.registration_events(i + 22).unwrap(),
                &[
                    RegistrationEvent::TestPreviousIndex {
                        previous: (i + 21) as i32,
                        limit: 2048,
                        exceeded: false
                    },
                    RegistrationEvent::AppendRecipe {
                        index: (i + 22) as i32
                    },
                    RegistrationEvent::AssignManagerIndex {
                        index: (i + 22) as i32
                    },
                    RegistrationEvent::SetRecipeId {
                        index: (i + 22) as i32
                    },
                    RegistrationEvent::ResolveSymbolicClassName {
                        name: init_reader::ANIMATION_SELECTORS[i].name
                    },
                    RegistrationEvent::InsertName {
                        name: init_reader::ANIMATION_SELECTORS[i].name,
                        index: (i + 22) as i32
                    },
                ]
            );

            assert_eq!(
                v.names().get(recipe.symbolic_class_name()),
                Some(&((i + 22) as i32))
            );
        }
        assert_eq!(s.timer_queue_probe().snapshot().unwrap(), queue);
        assert_eq!(s.phase_objects.len(), 7);
        let a = &v.recipe_at(22).unwrap().animation_infos;
        let b = &v.recipe_at(23).unwrap().animation_infos;
        assert_eq!(a.len(), 1);
        assert_eq!(b.len(), 1);
        assert_ne!(&a[0] as *const AnimationInfo, &b[0] as *const AnimationInfo);
        for i in 24..43 {
            assert!(v.recipe_at(i).unwrap().animation_infos.is_empty());
        }
        assert!(weak.is_live());
        let w22 = s
            .partial_recipes_seed()
            .unwrap()
            .recipe_probe(22)
            .unwrap()
            .unwrap();
        let w23 = s
            .partial_recipes_seed()
            .unwrap()
            .recipe_probe(23)
            .unwrap()
            .unwrap();
        assert!(w22.is_live() && w23.is_live());
        drop(v);
        drop(s);
        assert!(!weak.is_live() && !w22.is_live() && !w23.is_live());
    }
    fn c97_limits() -> AnimationBatchLimits {
        AnimationBatchLimits {
            batch: BatchLimits {
                max_member_bytes: 86744,
                max_init_bytes: 80861,
                max_body_bytes: 5729,
                max_tokens: 12432,
                max_tokens_per_body: 880,
                max_operations: 1101,
                max_string_bytes: 8109,
                max_recipe_entries: 43,
                max_name_entries: 43,
                max_total_ingredient_values: 614,
                max_total_sound_values: 614,
                max_helper_events: 666,
                max_result_slots_per_recipe: 10,
                fail_before_commit: false,
            },
            max_metadata_objects: 2,
            max_metadata_per_recipe: 1,
            max_metadata_constructor_writes: 6,
            max_insert_at_calls: 2,
        }
    }
    #[test]
    fn c97_reader_rejects_unknown_and_nonempty_metadata() {
        let sel = &init_reader::ANIMATION_SELECTORS[0];
        let limits = c97_limits();
        for body in [
            "override void Init(){ InsertIngredient(0,\"x\",DayZPlayerConstants.UNKNOWN,true); }",
            "override void Init(){ InsertIngredient(0,\"x\",125,true); }",
            "override void Init(){ InsertIngredient(0,\"x\",DayZPlayerConstants.CMD_ACTIONFB_CLEANING_WEAPON,1); }",
            "override void Init(){ InsertIngredientEx(0,\"x\",\"s\",59); }",
            "override void Init(){ InsertIngredient(0,\"x\",DayZPlayerConstants.CMD_ACTIONFB_CLEANING_WEAPON,true); InsertIngredient(1,\"y\",DayZPlayerConstants.CMD_ACTIONFB_PATCHING_DUCTTAPE,false); }",
        ] {
            let mut usage = BatchUsage::default();
            let mut m = init_reader::MetadataUsage::default();
            assert!(
                init_reader::parse_animated(
                    body.as_bytes(),
                    sel,
                    &limits,
                    &mut usage,
                    &mut m,
                    [125, 120]
                )
                .is_err()
            );
        }
        let body = b"override void Init(){ InsertIngredientEx(0,\"x\",\"s\"); }";
        assert!(init_reader::parse(body, sel, &limits.batch, &mut BatchUsage::default()).is_err());
        let mut m = init_reader::MetadataUsage::default();
        let (recipe, events) = init_reader::parse_animated(
            body,
            sel,
            &limits,
            &mut BatchUsage::default(),
            &mut m,
            [125, 120],
        )
        .unwrap();
        assert_eq!(recipe.ingredients[0].alternatives, ["x"]);
        assert_eq!(recipe.ingredients[0].sound_categories, ["s"]);
        assert!(matches!(
            &events[0],
            HelperEvent::InsertIngredientEx {
                uid: 59,
                show_item: false,
                ..
            }
        ));
        assert_eq!(m.objects, 0);
    }
    #[test]
    #[ignore = "requires pinned original inputs"]
    fn c97_failure_limits_are_terminal_and_atomic() {
        let root = std::path::PathBuf::from(std::env::var_os("DAYZ_C58_REFERENCE").unwrap());
        let bytes = std::fs::read(root.join("dta/scripts.pbo")).unwrap();
        let hash: [u8; 32] = Sha256::digest(&bytes).into();
        let package = SharedPinnedPackage::from_bytes(bytes, &[hash]).unwrap();
        let mission =
            std::fs::read(root.join("mpmissions/dayzOffline.chernarusplus/init.c")).unwrap();
        let source = MissionMainSource::from_shared(mission, package).unwrap();
        let plan = prepare_factory(&source, FactoryLimits::default()).unwrap();
        for case in 0..20 {
            let mut s = c97_ready(&plan);
            let seed = Rc::clone(s.recipes_seed.as_ref().unwrap());
            let queue = s.timer_queue_probe().snapshot().unwrap();
            let (pointers, names, scaffold, events) = {
                let v = seed.registration_view().unwrap();
                (
                    (0..22)
                        .map(|i| v.recipe_at(i).unwrap() as *const RecipeState)
                        .collect::<Vec<_>>(),
                    v.names().clone(),
                    v.scaffold() as *const _,
                    (0..22)
                        .map(|i| {
                            (
                                v.helper_events(i).unwrap().to_vec(),
                                v.registration_events(i).unwrap().to_vec(),
                            )
                        })
                        .collect::<Vec<_>>(),
                )
            };
            let weak = seed.recipe_probe(21).unwrap().unwrap();
            let mut l = c97_limits();
            match case {
                0 => l.batch.max_member_bytes -= 1,
                1 => l.batch.max_init_bytes -= 1,
                2 => l.batch.max_body_bytes -= 1,
                3 => l.batch.max_tokens -= 1,
                4 => l.batch.max_tokens_per_body -= 1,
                5 => l.batch.max_operations -= 1,
                6 => l.batch.max_string_bytes -= 1,
                7 => l.batch.max_recipe_entries -= 1,
                8 => l.batch.max_name_entries -= 1,
                9 => l.batch.max_total_ingredient_values -= 1,
                10 => l.batch.max_total_sound_values -= 1,
                11 => l.batch.max_helper_events -= 1,
                12 => l.batch.max_result_slots_per_recipe -= 1,
                13 => l.max_metadata_objects -= 1,
                14 => l.max_metadata_per_recipe -= 1,
                15 => l.max_metadata_constructor_writes -= 1,
                16 => l.max_insert_at_calls -= 1,
                17 => l.batch.fail_before_commit = true,
                18 => l.max_metadata_objects = usize::MAX,
                _ => {}
            }
            let guard = if case == 19 {
                Some(seed.state.borrow())
            } else {
                None
            };
            let err = s
                .continue_recipe_animation_batch_once(
                    AnimationBatchPolicy::PinnedInitSuccessfulEmptyInsertBinary32,
                    l,
                )
                .unwrap_err();
            drop(guard);
            assert_eq!(
                err,
                match case {
                    17 => BatchError::Injected,
                    18 => BatchError::InvalidLimits,
                    19 => BatchError::BorrowConflict,
                    _ => BatchError::Capacity,
                },
                "case {case}"
            );
            assert_eq!(
                s.continue_recipe_animation_batch_once(
                    AnimationBatchPolicy::PinnedInitSuccessfulEmptyInsertBinary32,
                    c97_limits()
                )
                .unwrap_err(),
                BatchError::AlreadyAttempted
            );
            let v = seed.registration_view().unwrap();
            assert_eq!(v.recipe_count(), 22);
            assert_eq!(v.current_registration_index(), 21);
            assert_eq!(v.names(), &names);
            assert_eq!(v.scaffold() as *const _, scaffold);
            for i in 0..22 {
                assert_eq!(v.recipe_at(i).unwrap() as *const RecipeState, pointers[i]);
                assert_eq!(
                    (
                        v.helper_events(i).unwrap().to_vec(),
                        v.registration_events(i).unwrap().to_vec()
                    ),
                    events[i]
                );
            }
            assert!(weak.is_live());
            assert_eq!(s.timer_queue_probe().snapshot().unwrap(), queue);
            assert_eq!(
                *s.next_unsupported(),
                MissionSpan::new(MissionOrigin::PackageMember(947), 1355..1387)
            );
        }
    }
    fn c98_ready<'p, 's>(plan: &'p FactoryPlan<'s>) -> PartialSession<'p, 's> {
        let mut s = c97_ready(plan);
        s.continue_recipe_animation_batch_once(
            AnimationBatchPolicy::PinnedInitSuccessfulEmptyInsertBinary32,
            AnimationBatchLimits::default(),
        )
        .unwrap();
        s
    }
    #[test]
    #[ignore = "requires pinned original inputs"]
    fn c98_pinned_pending_frame() {
        let root = std::path::PathBuf::from(std::env::var_os("DAYZ_C58_REFERENCE").unwrap());
        let bytes = std::fs::read(root.join("dta/scripts.pbo")).unwrap();
        let hash: [u8; 32] = Sha256::digest(&bytes).into();
        let package = SharedPinnedPackage::from_bytes(bytes, &[hash]).unwrap();
        let mission =
            std::fs::read(root.join("mpmissions/dayzOffline.chernarusplus/init.c")).unwrap();
        let source = MissionMainSource::from_shared(mission, package).unwrap();
        let plan = prepare_factory(&source, FactoryLimits::default()).unwrap();
        let mut s = c98_ready(&plan);
        let original = {
            let v = s
                .partial_recipes_seed()
                .unwrap()
                .registration_view()
                .unwrap();
            (
                v.names() as *const _,
                v.scaffold() as *const _,
                (0..43)
                    .map(|i| v.recipe_at(i).unwrap() as *const RecipeState)
                    .collect::<Vec<_>>(),
            )
        };
        let queue = s.timer_queue_probe().snapshot().unwrap();
        let progress = s
            .begin_split_prefix_once(
                PrefixPolicy::PinnedNonNullReceiverEmptyInsertBinary32,
                c98_limits(),
            )
            .unwrap();
        eprintln!("C98 usage {:?}", progress.usage);
        assert_eq!(
            progress.active,
            MissionSpan::new(MissionOrigin::PackageMember(256), 51385..51447)
        );
        assert_eq!(
            progress.outer,
            MissionSpan::new(MissionOrigin::PackageMember(947), 2420..2461)
        );
        assert_eq!(*s.next_unsupported(), progress.active);
        let oracle = std::fs::read(std::env::var_os("DAYZ_C98_ORACLE").unwrap()).unwrap();
        assert!(source_matches(
            &oracle,
            "a7178f6b27ccab71eaa5b829e9d6de1514575dd0cccf12d663bd9bab7e689fba"
        ));
        let oracle: serde_json::Value = serde_json::from_slice(&oracle).unwrap();
        let seed = s.partial_recipes_seed().unwrap();
        let view = seed.split_frame_view().unwrap().unwrap();
        compare_oracle(
            &oracle["prefix"]["constructed_recipe_state_at_pending_call"],
            view.candidate(),
        );
        let recipe = view.candidate();
        for (path, bits) in oracle["prefix"]["float32_le_hex_by_field"]
            .as_object()
            .unwrap()
        {
            let (name, index) = if let Some((name, rest)) = path.split_once('[') {
                (
                    name,
                    Some(rest.trim_end_matches(']').parse::<usize>().unwrap()),
                )
            } else {
                (path.as_str(), None)
            };
            let x = match (name, index) {
                ("m_AnimationLength", None) => recipe.animation_length,
                ("m_Specialty", None) => recipe.specialty,
                ("m_ResultSpawnDistance", Some(i)) => recipe.results[i].spawn_distance,
                ("m_ResultSetHealth", Some(i)) => match recipe.results[i].set_health {
                    Slot::Value(v) => v,
                    _ => panic!(),
                },
                ("m_ResultSetQuantity", Some(i)) => match recipe.results[i].set_quantity {
                    Slot::Value(v) => v,
                    _ => panic!(),
                },
                (name, Some(i)) => {
                    let v = &recipe.ingredients[i];
                    match match name {
                        "m_MinDamageIngredient" => v.min_damage,
                        "m_MaxDamageIngredient" => v.max_damage,
                        "m_MinQuantityIngredient" => v.min_quantity,
                        "m_MaxQuantityIngredient" => v.max_quantity,
                        "m_IngredientAddHealth" => v.add_health,
                        "m_IngredientSetHealth" => v.set_health,
                        "m_IngredientAddQuantity" => v.add_quantity,
                        _ => panic!("unexpected float {path}"),
                    } {
                        Slot::Value(x) => x,
                        _ => panic!(),
                    }
                }
                _ => panic!("unexpected float {path}"),
            };
            assert_eq!(
                x.to_le_bytes()
                    .iter()
                    .map(|b| format!("{b:02x}"))
                    .collect::<String>(),
                bits.as_str().unwrap(),
                "{path}"
            );
        }
        let raw = source
            .shared_package()
            .package()
            .stored_member_at(989)
            .unwrap();
        let prefix = &raw[48..1755];
        let mut altered = raw.to_vec();
        altered[48] ^= 1;
        assert!(!source_matches(
            &altered,
            "025a2e34d9eb14693c32fc20604a9b634614ceb84cebba8d7bb48463aaaa1e88"
        ));
        let constants = source
            .shared_package()
            .package()
            .stored_member_at(117)
            .unwrap();
        let mut changed_uid = constants[32148..32189].to_vec();
        changed_uid[0] ^= 1;
        assert!(!source_matches(
            &changed_uid,
            "0386442e0a8769538ce427c5efba7e07b0f763ea1e7737e08decc475c0800b5c"
        ));

        let tokens = crate::tokenize(prefix).unwrap();
        let significant: Vec<_> = tokens
            .iter()
            .filter(|t| {
                !matches!(
                    t.kind,
                    crate::Kind::Space
                        | crate::Kind::Newline
                        | crate::Kind::LineComment
                        | crate::Kind::BlockComment
                )
            })
            .collect();
        let mut spans = Vec::new();
        let mut first = None;
        for token in significant.iter().skip(6) {
            let x = &prefix[token.span.clone()];
            if first.is_none() {
                first = Some(token.span.start + 48)
            }
            if x == b";" {
                spans.push((first.take().unwrap(), token.span.end + 48));
            }
        }
        let ops = oracle["prefix"]["ordered_operations"].as_array().unwrap();
        assert_eq!(spans.len(), 21);
        for (i, (span, op)) in spans.iter().zip(ops).enumerate() {
            assert_eq!(op["order"].as_u64().unwrap() as usize, i + 1);
            assert_eq!(
                *span,
                (
                    op["statement"]["span"][0].as_u64().unwrap() as usize,
                    op["statement"]["span"][1].as_u64().unwrap() as usize
                )
            );
            assert!(source_matches(
                &raw[span.0..span.1],
                op["statement"]["sha256"].as_str().unwrap()
            ));
            if op["kind"] == "assignment" {
                let literal = &op["literal"];
                let a = literal["anchor"]["span"][0].as_u64().unwrap() as usize;
                let b = literal["anchor"]["span"][1].as_u64().unwrap() as usize;
                assert_eq!(&raw[a..b], literal["token"].as_str().unwrap().as_bytes());
            } else {
                for arg in op["args"].as_array().unwrap() {
                    let a = arg["anchor"]["span"][0].as_u64().unwrap() as usize;
                    let b = arg["anchor"]["span"][1].as_u64().unwrap() as usize;
                    assert_eq!(&raw[a..b], arg["token"].as_str().unwrap().as_bytes());
                    assert!(source_matches(
                        &raw[a..b],
                        arg["anchor"]["sha256"].as_str().unwrap()
                    ));
                }
            }
        }
        let helpers: Vec<_> = ops.iter().filter(|op| op["kind"] == "helper").collect();
        assert_eq!(helpers.len(), 4);
        for (index, op) in helpers.iter().enumerate() {
            let event = if index < 3 {
                &view.completed_helpers()[index]
            } else {
                view.pending_helper()
            };
            match event {
                HelperEvent::InsertIngredient {
                    index,
                    name,
                    sound_category,
                    uid,
                    show_item,
                } => {
                    let args = op["resolved_arguments"].as_object().unwrap();
                    assert_eq!(*index, args["index"].as_u64().unwrap() as usize);
                    assert_eq!(name, args["ingredient"].as_str().unwrap());
                    assert_eq!(sound_category, args["soundCategory"].as_str().unwrap());
                    assert_eq!(*uid, args["uid"].as_i64().unwrap() as i32);
                    assert_eq!(*show_item, args["showItem"].as_bool().unwrap());
                }
                _ => panic!("unexpected helper"),
            }
        }
        assert_eq!(
            progress.usage,
            PrefixUsage {
                batch: BatchUsage {
                    member_bytes: 6651,
                    init_bytes: 1707,
                    max_body_bytes: 1707,
                    tokens: 301,
                    max_body_tokens: 301,
                    operations: 21,
                    string_bytes: 186
                },
                completed_operations: 20,
                entered_operations: 21,
                completed_helpers: 3,
                pending_helpers: 1,
                candidates: 1,
                metadata_objects: 2,
                metadata_constructor_writes: 6,
                insert_at_calls: 1,
                source_frames: 4,
                output_arrays: 1,
                output_slots: 0,
                output_bytes: 0,
                pending_requests: 1,
                host_calls: 0
            }
        );
        assert_eq!(
            view.frames(),
            &[
                progress.outer.clone(),
                MissionSpan::new(MissionOrigin::PackageMember(989), 1663..1755),
                MissionSpan::new(MissionOrigin::PackageMember(758), 5325..5403),
                MissionSpan::new(MissionOrigin::PackageMember(256), 51267..52155)
            ]
        );

        assert_eq!(view.candidate().id(), Slot::Unwritten);
        assert_eq!(view.request_path(), "CfgVehicles KukriKnife");
        let request = view.request();
        assert_eq!(request.path(), view.request_path());
        assert!(request.uses_same_output());
        assert_eq!(request.source_span(), view.active());
        assert!(request.output().is_empty());
        assert_eq!(view.request_class(), "KukriKnife");
        assert_eq!(view.request_parent(), "Sickle");
        assert_eq!(view.namespace_index(), 0);
        assert!(view.output().is_empty() && view.request_uses_same_output());
        assert_eq!(view.ingredient_alias_slot(), 1);
        assert!(std::ptr::eq(
            view.ingredient_alias(),
            view.candidate().ingredients[1].alternatives.as_slice()
        ));
        assert_eq!(view.animation_index(), 0);
        assert_eq!(view.completed_helpers().len(), 3);
        assert!(matches!(
            view.pending_helper(),
            HelperEvent::InsertIngredient {
                index: 1,
                uid: 123,
                show_item: true,
                ..
            }
        ));
        assert_eq!(view.local_metadata().ingredient, "KukriKnife");
        assert_eq!(view.local_metadata().animation_id, 123);
        assert!(view.local_metadata().item_visible);
        assert!(!std::ptr::eq(
            view.local_metadata(),
            &view.candidate().animation_infos[0]
        ));
        assert_eq!(view.frames().len(), 4);
        let probe = seed.split_frame_probe().unwrap().unwrap();
        assert!(
            probe.frame_is_live()
                && probe.candidate_is_live()
                && probe.local_is_live()
                && probe.output_is_live()
        );
        drop(view);
        let v = seed.registration_view().unwrap();
        assert_eq!(v.recipe_count(), 43);
        assert_eq!(v.current_registration_index(), 42);
        assert_eq!(v.names() as *const _, original.0);
        assert_eq!(v.scaffold() as *const _, original.1);
        assert!(!v.names().contains_key("SplitLongWoodenStick"));
        for (i, p) in original.2.iter().enumerate() {
            assert_eq!(v.recipe_at(i).unwrap() as *const RecipeState, *p);
        }
        drop(v);
        assert_eq!(s.timer_queue_probe().snapshot().unwrap(), queue);
        s.split_prefix_attempted = false; // Internal overwrite-safety check; public retries stay terminal.
        assert_eq!(
            s.begin_split_prefix_once(
                PrefixPolicy::PinnedNonNullReceiverEmptyInsertBinary32,
                c98_limits()
            )
            .unwrap_err(),
            PrefixError::Prerequisite
        );
        assert!(probe.frame_is_live() && probe.output_is_live());
        drop(s);
        assert!(
            !probe.frame_is_live()
                && !probe.candidate_is_live()
                && !probe.local_is_live()
                && !probe.output_is_live()
        );
    }
    fn c98_limits() -> PrefixLimits {
        let mut l = PrefixLimits::default();
        l.batch.max_member_bytes = 6651;
        l.batch.max_init_bytes = 1707;
        l.batch.max_body_bytes = 1707;
        l.batch.max_tokens = 301;
        l.batch.max_tokens_per_body = 301;
        l.batch.max_string_bytes = 186;
        l
    }
    #[test]
    fn c98_reader_isolation_and_malformed_input() {
        let body=b"override void Init(){ InsertIngredient(1,\"Sickle\",DayZPlayerConstants.CMD_ACTIONFB_SPLITTING_FIREWOOD,true); }";
        let mut u = BatchUsage::default();
        assert_eq!(
            init_reader::parse(
                body,
                &init_reader::SELECTORS[0],
                &c98_limits().batch,
                &mut u
            )
            .unwrap_err(),
            BatchError::Unsupported
        );
        let mut u = BatchUsage::default();
        assert!(
            init_reader::parse_split(
                b"override void Init(){ m_Name = \"unfinished\"",
                &c98_limits().batch,
                &mut u,
                123
            )
            .is_err()
        );
        let mut u = BatchUsage::default();
        assert!(init_reader::parse_split(b"override void Init(){ InsertIngredient(1,\"x\",DayZPlayerConstants.UNKNOWN,true);",&c98_limits().batch,&mut u,123).is_err());
    }
    #[test]
    #[ignore = "requires pinned original inputs"]
    fn c98_failure_limits_preserve_prefix() {
        let root = std::path::PathBuf::from(std::env::var_os("DAYZ_C58_REFERENCE").unwrap());
        let bytes = std::fs::read(root.join("dta/scripts.pbo")).unwrap();
        let hash: [u8; 32] = Sha256::digest(&bytes).into();
        let package = SharedPinnedPackage::from_bytes(bytes, &[hash]).unwrap();
        let mission =
            std::fs::read(root.join("mpmissions/dayzOffline.chernarusplus/init.c")).unwrap();
        let source = MissionMainSource::from_shared(mission, package).unwrap();
        let plan = prepare_factory(&source, FactoryLimits::default()).unwrap();
        let mut no_seed = PartialSession::prepare(&plan).unwrap();
        assert_eq!(
            no_seed
                .begin_split_prefix_once(
                    PrefixPolicy::PinnedNonNullReceiverEmptyInsertBinary32,
                    c98_limits()
                )
                .unwrap_err(),
            PrefixError::MissingSeed
        );
        assert_eq!(
            no_seed
                .begin_split_prefix_once(
                    PrefixPolicy::PinnedNonNullReceiverEmptyInsertBinary32,
                    c98_limits()
                )
                .unwrap_err(),
            PrefixError::AlreadyAttempted
        );
        for case in 0..26 {
            let mut s = c98_ready(&plan);
            let seed = Rc::clone(s.recipes_seed.as_ref().unwrap());
            let queue = s.timer_queue_probe().snapshot().unwrap();
            let (pointers, names, scaffold, events) = {
                let v = seed.registration_view().unwrap();
                (
                    (0..43)
                        .map(|i| v.recipe_at(i).unwrap() as *const RecipeState)
                        .collect::<Vec<_>>(),
                    v.names().clone(),
                    v.scaffold() as *const _,
                    (0..43)
                        .map(|i| {
                            (
                                v.helper_events(i).unwrap().to_vec(),
                                v.registration_events(i).unwrap().to_vec(),
                            )
                        })
                        .collect::<Vec<_>>(),
                )
            };
            let mut l = c98_limits();
            match case {
                0 => l.batch.max_member_bytes -= 1,
                1 => l.batch.max_init_bytes -= 1,
                2 => l.batch.max_body_bytes -= 1,
                3 => l.batch.max_tokens -= 1,
                4 => l.batch.max_tokens_per_body -= 1,
                5 => l.batch.max_operations -= 1,
                6 => l.batch.max_string_bytes -= 1,
                7 => l.batch.max_recipe_entries -= 1,
                8 => l.batch.max_name_entries -= 1,
                9 => l.batch.max_total_ingredient_values -= 1,
                10 => l.batch.max_total_sound_values -= 1,
                11 => l.batch.max_helper_events -= 1,
                12 => l.batch.max_result_slots_per_recipe -= 1,
                13 => l.max_candidates -= 1,
                14 => l.max_metadata_objects -= 1,
                15 => l.max_metadata_constructor_writes -= 1,
                16 => l.max_insert_at_calls -= 1,
                17 => l.max_source_frames -= 1,
                18 => l.max_output_arrays -= 1,
                19 => l.max_pending_requests -= 1,
                20 => l.max_pending_helpers -= 1,
                21 => l.batch.fail_before_commit = true,
                22 => l.max_candidates = usize::MAX,
                24 => s.lifecycle = None,
                25 => {
                    s.sequence_next =
                        Some(MissionSpan::new(MissionOrigin::PackageMember(947), 0..1))
                }
                _ => {}
            }
            let prior = s.next_unsupported().clone();
            let guard = if case == 23 {
                Some(seed.state.borrow())
            } else {
                None
            };
            let error = s
                .begin_split_prefix_once(PrefixPolicy::PinnedNonNullReceiverEmptyInsertBinary32, l)
                .unwrap_err();
            drop(guard);
            assert_eq!(
                error,
                match case {
                    21 => PrefixError::Injected,
                    22 => PrefixError::InvalidLimits,
                    23 => PrefixError::BorrowConflict,
                    24 | 25 => PrefixError::Prerequisite,
                    _ => PrefixError::Capacity,
                },
                "case {case}"
            );
            assert_eq!(
                s.begin_split_prefix_once(
                    PrefixPolicy::PinnedNonNullReceiverEmptyInsertBinary32,
                    c98_limits()
                )
                .unwrap_err(),
                PrefixError::AlreadyAttempted
            );
            assert_eq!(*s.next_unsupported(), prior);
            assert!(seed.split_frame_view().unwrap().is_none());
            assert!(seed.split_frame_probe().unwrap().is_none());
            let v = seed.registration_view().unwrap();
            assert_eq!(v.recipe_count(), 43);
            assert_eq!(v.current_registration_index(), 42);
            assert_eq!(v.names(), &names);
            assert_eq!(v.scaffold() as *const _, scaffold);
            for i in 0..43 {
                assert_eq!(v.recipe_at(i).unwrap() as *const RecipeState, pointers[i]);
                assert_eq!(v.helper_events(i).unwrap(), events[i].0);
                assert_eq!(v.registration_events(i).unwrap(), events[i].1);
            }
            drop(v);
            assert_eq!(s.timer_queue_probe().snapshot().unwrap(), queue);
        }
    }
}
