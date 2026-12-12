//! One partial, caller-seeded Rust bool cell; no native MissionGameplay object.
//! Source/lexer temporaries, native stack, allocator overhead and RSS are excluded
//! from the explicit logical capacity charges, as in the existing VM profiles.
use super::*;
use crate::script_slice::Program;
use std::mem::size_of;
mod frontend;
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum RespawnFlagMethod {
    Set,
    Get,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum FlagArguments {
    None,
    Bool(bool),
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct FlagPrepareLimits {
    pub max_nodes: usize,
    pub max_depth: usize,
    pub max_memory_bytes: usize,
}
impl Default for FlagPrepareLimits {
    fn default() -> Self {
        Self {
            max_nodes: 32,
            max_depth: 16,
            max_memory_bytes: 65536,
        }
    }
}
impl FlagPrepareLimits {
    pub(crate) fn bounded(self) -> Self {
        Self {
            max_nodes: self.max_nodes.min(256),
            max_depth: self.max_depth.min(64),
            max_memory_bytes: self.max_memory_bytes.min(1048576),
        }
    }
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct FlagLimits {
    pub max_steps: usize,
    pub max_depth: usize,
    pub max_trace_events: usize,
    pub max_memory_bytes: usize,
}
impl Default for FlagLimits {
    fn default() -> Self {
        Self {
            max_steps: 32,
            max_depth: 16,
            max_trace_events: 64,
            max_memory_bytes: 65536,
        }
    }
}
impl FlagLimits {
    pub(crate) fn bounded(self) -> Self {
        Self {
            max_steps: self.max_steps.min(4096),
            max_depth: self.max_depth.min(128),
            max_trace_events: self.max_trace_events.min(8192),
            max_memory_bytes: self.max_memory_bytes.min(4194304),
        }
    }
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct FlagClassBinding {
    pub name: &'static str,
    pub parent: Option<&'static str>,
    pub header: MissionSpan,
    pub scope: MissionSpan,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct FlagFieldBinding {
    pub name: &'static str,
    pub declaration: MissionSpan,
    pub name_span: MissionSpan,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct FlagMethodBinding {
    pub method: RespawnFlagMethod,
    pub callable: MissionSpan,
    pub body: MissionSpan,
    pub statement: MissionSpan,
    pub operand: MissionSpan,
    pub destination: Option<MissionSpan>,
    pub parameter: Option<MissionSpan>,
    pub base_signature: MissionSpan,
    pub(crate) root: usize,
}
/// Borrows the immutable original source, including the shared package windows.
/// ```compile_fail
/// use dayz_enforce::mission_entry::{MissionMainSource,respawn_flag::*};
/// fn bad(source:MissionMainSource)->RespawnFlagProgram<'static>{
/// prepare_respawn_flag(&source,FlagPrepareLimits::default()).unwrap()
/// }
/// ```
#[derive(Debug)]
pub struct RespawnFlagProgram<'s> {
    pub(crate) source: &'s MissionMainSource,
    pub(crate) core: Program,
    pub(crate) classes: [FlagClassBinding; 4],
    pub(crate) members: [MissionMemberIdentity; 4],
    pub(crate) field: FlagFieldBinding,
    pub(crate) methods: [FlagMethodBinding; 2],
}
impl RespawnFlagProgram<'_> {
    pub fn source(&self) -> &MissionMainSource {
        self.source
    }
    pub fn classes(&self) -> &[FlagClassBinding; 4] {
        &self.classes
    }
    pub fn members(&self) -> &[MissionMemberIdentity; 4] {
        &self.members
    }
    pub fn field(&self) -> &FlagFieldBinding {
        &self.field
    }
    pub fn methods(&self) -> &[FlagMethodBinding; 2] {
        &self.methods
    }
    pub fn node_count(&self) -> usize {
        self.core.nodes.len()
    }
    pub fn edge_count(&self) -> usize {
        self.core.edges.len()
    }
    pub fn max_depth(&self) -> usize {
        self.core.depth
    }
    pub fn charged_bytes(&self) -> usize {
        self.core.charged
    }
}
/// A source binding cannot outlive its program.
/// ```compile_fail
/// use dayz_enforce::mission_entry::{MissionMainSource,respawn_flag::*};
/// fn bad(s:&MissionMainSource)->ResolvedFlagMethod<'_, '_>{
/// let p=prepare_respawn_flag(s,FlagPrepareLimits::default()).unwrap();
/// bind_respawn_flag(&p,RespawnFlagMethod::Set).unwrap()
/// }
/// ```
#[derive(Debug)]
pub struct ResolvedFlagMethod<'p, 's> {
    pub(crate) program: &'p RespawnFlagProgram<'s>,
    pub(crate) index: usize,
}
impl ResolvedFlagMethod<'_, '_> {
    pub fn program(&self) -> &RespawnFlagProgram<'_> {
        self.program
    }
    pub fn method(&self) -> &FlagMethodBinding {
        &self.program.methods[self.index]
    }
    pub fn charged_bytes(&self) -> usize {
        self.program.charged_bytes() + size_of::<Self>()
    }
}
/// The mandatory seed describes only this partial Rust script field image.
/// ```compile_fail
/// use dayz_enforce::mission_entry::{MissionMainSource,respawn_flag::*};
/// fn bad(s:&MissionMainSource)->RespawnFlagState<'_, '_>{
/// let p=prepare_respawn_flag(s,FlagPrepareLimits::default()).unwrap();
/// RespawnFlagState::new(&p,false)
/// }
/// ```
#[derive(Debug)]
pub struct RespawnFlagState<'p, 's> {
    pub(crate) program: &'p RespawnFlagProgram<'s>,
    pub(crate) value: bool,
}
impl<'p, 's> RespawnFlagState<'p, 's> {
    pub fn new(program: &'p RespawnFlagProgram<'s>, initial: bool) -> Self {
        Self {
            program,
            value: initial,
        }
    }
    pub fn value(&self) -> bool {
        self.value
    }
    pub fn charged_bytes(&self) -> usize {
        size_of::<Self>()
    }
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum FlagStage {
    Admission,
    Execution,
    Completed,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum FlagValue {
    Unit,
    Bool(bool),
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum FlagSourceRole {
    Block,
    FieldStore,
    ParameterRead,
    Return,
    FieldRead,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub enum FlagTraceEvent {
    SourceVisit {
        node_id: usize,
        role: FlagSourceRole,
        span: MissionSpan,
        depth: usize,
        step: usize,
    },
    FieldWrite {
        destination: MissionSpan,
        statement: MissionSpan,
        before: bool,
        after: bool,
        after_step: usize,
    },
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct FlagReport {
    pub method: RespawnFlagMethod,
    pub stage: FlagStage,
    pub status: MissionExecutionStatus,
    pub before: bool,
    pub working: bool,
    pub after: bool,
    pub committed: bool,
    pub value: Option<FlagValue>,
    pub return_span: Option<MissionSpan>,
    pub steps: usize,
    pub max_depth: usize,
    pub frames: usize,
    pub host_calls: usize,
    pub field_writes: usize,
    pub trace: Vec<FlagTraceEvent>,
    pub trace_capacity: usize,
    pub charged_bytes: usize,
    pub error: Option<MissionExecutionError>,
}
pub fn prepare_respawn_flag(
    source: &MissionMainSource,
    limits: FlagPrepareLimits,
) -> Result<RespawnFlagProgram<'_>, MissionPrepareError> {
    frontend::prepare(source, limits)
}
pub fn bind_respawn_flag<'p, 's>(
    program: &'p RespawnFlagProgram<'s>,
    method: RespawnFlagMethod,
) -> Result<ResolvedFlagMethod<'p, 's>, MissionExecutionError> {
    let index = usize::from(method == RespawnFlagMethod::Get);
    program
        .core
        .charged
        .checked_add(size_of::<ResolvedFlagMethod<'_, '_>>())
        .ok_or_else(|| {
            exec_error(
                MissionExecutionErrorKind::Memory,
                None,
                "binding charge overflow",
            )
        })?;
    if program.methods[index].method != method {
        return Err(exec_error(
            MissionExecutionErrorKind::InvalidProgram,
            None,
            "sealed method unavailable",
        ));
    }
    Ok(ResolvedFlagMethod { program, index })
}
pub fn execute_respawn_flag(
    binding: &ResolvedFlagMethod<'_, '_>,
    state: &mut RespawnFlagState<'_, '_>,
    args: FlagArguments,
    limits: FlagLimits,
) -> FlagReport {
    crate::script_slice::runtime::execute_flag(binding, state, args, limits)
}
pub(crate) fn exec_error(
    kind: MissionExecutionErrorKind,
    span: Option<MissionSpan>,
    message: &'static str,
) -> MissionExecutionError {
    MissionExecutionError {
        kind,
        span,
        operation: None,
        message,
    }
}
pub(crate) fn failed(
    binding: &ResolvedFlagMethod<'_, '_>,
    before: bool,
    error: MissionExecutionError,
) -> FlagReport {
    FlagReport {
        method: binding.method().method,
        stage: FlagStage::Admission,
        status: MissionExecutionStatus::Failed,
        before,
        working: before,
        after: before,
        committed: false,
        value: None,
        return_span: None,
        steps: 0,
        max_depth: 0,
        frames: 0,
        host_calls: 0,
        field_writes: 0,
        trace: Vec::new(),
        trace_capacity: 0,
        charged_bytes: 0,
        error: Some(error),
    }
}
