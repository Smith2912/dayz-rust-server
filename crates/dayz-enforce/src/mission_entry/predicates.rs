//! Sealed nominal source-class method resolution, without constructing objects.
//! This bounded profile executes only actual host-free bool bodies. Source class
//! selectors are not live mission objects, native handles or vtables.
use super::*;
use crate::script_slice::Program;
use std::mem::size_of;
mod frontend;
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum MissionClass {
    Mission,
    MissionBaseWorld,
    MissionBase,
    MissionServer,
    CustomMission,
}
impl MissionClass {
    pub(crate) const ALL: [Self; 5] = [
        Self::Mission,
        Self::MissionBaseWorld,
        Self::MissionBase,
        Self::MissionServer,
        Self::CustomMission,
    ];
    pub(crate) fn word(self) -> &'static [u8] {
        match self {
            Self::Mission => b"Mission",
            Self::MissionBaseWorld => b"MissionBaseWorld",
            Self::MissionBase => b"MissionBase",
            Self::MissionServer => b"MissionServer",
            Self::CustomMission => b"CustomMission",
        }
    }
    pub(crate) fn from_word(word: &[u8]) -> Option<Self> {
        Self::ALL.into_iter().find(|c| c.word() == word)
    }
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum MissionPredicate {
    IsServer,
    IsPaused,
}
impl MissionPredicate {
    pub(crate) fn from_word(word: &[u8]) -> Option<Self> {
        match word {
            b"IsServer" => Some(Self::IsServer),
            b"IsPaused" => Some(Self::IsPaused),
            _ => None,
        }
    }
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct PredicatePrepareLimits {
    pub max_nodes: usize,
    pub max_depth: usize,
    pub max_memory_bytes: usize,
}
impl Default for PredicatePrepareLimits {
    fn default() -> Self {
        Self {
            max_nodes: 32,
            max_depth: 16,
            max_memory_bytes: 65536,
        }
    }
}
impl PredicatePrepareLimits {
    pub(crate) fn bounded(self) -> Self {
        Self {
            max_nodes: self.max_nodes.min(256),
            max_depth: self.max_depth.min(64),
            max_memory_bytes: self.max_memory_bytes.min(1048576),
        }
    }
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct PredicateLimits {
    pub max_steps: usize,
    pub max_depth: usize,
    pub max_resolution_hops: usize,
    pub max_trace_events: usize,
    pub max_memory_bytes: usize,
}
impl Default for PredicateLimits {
    fn default() -> Self {
        Self {
            max_steps: 32,
            max_depth: 16,
            max_resolution_hops: 5,
            max_trace_events: 32,
            max_memory_bytes: 65536,
        }
    }
}
impl PredicateLimits {
    pub(crate) fn bounded(self) -> Self {
        Self {
            max_steps: self.max_steps.min(4096),
            max_depth: self.max_depth.min(128),
            max_resolution_hops: self.max_resolution_hops.min(5),
            max_trace_events: self.max_trace_events.min(8192),
            max_memory_bytes: self.max_memory_bytes.min(4194304),
        }
    }
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PredicateClassBinding {
    pub class: MissionClass,
    pub parent: Option<MissionClass>,
    pub header: MissionSpan,
    pub scope: MissionSpan,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PredicateMethodBinding {
    pub owner: MissionClass,
    pub predicate: MissionPredicate,
    pub callable: MissionSpan,
    pub body: MissionSpan,
    pub return_span: MissionSpan,
    pub override_declared: bool,
    pub(crate) root: usize,
}
/// The prepared class program borrows its immutable original source.
/// ```compile_fail
/// use dayz_enforce::mission_entry::{MissionMainSource,predicates::*};
/// fn dangling(source:MissionMainSource)->MissionPredicateProgram<'static>{
///   prepare_mission_predicates(&source,PredicatePrepareLimits::default()).unwrap()
/// }
/// ```
#[derive(Debug)]
pub struct MissionPredicateProgram<'s> {
    pub(crate) source: &'s MissionMainSource,
    pub(crate) core: Program,
    pub(crate) classes: Vec<PredicateClassBinding>,
    pub(crate) methods: Vec<PredicateMethodBinding>,
    pub(crate) members: [MissionMemberIdentity; 4],
}
impl MissionPredicateProgram<'_> {
    pub fn source(&self) -> &MissionMainSource {
        self.source
    }
    pub fn classes(&self) -> &[PredicateClassBinding] {
        &self.classes
    }
    pub fn methods(&self) -> &[PredicateMethodBinding] {
        &self.methods
    }
    pub fn members(&self) -> &[MissionMemberIdentity; 4] {
        &self.members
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
/// A sealed source binding cannot outlive the prepared program.
/// ```compile_fail
/// use dayz_enforce::mission_entry::{MissionMainSource,predicates::*};
/// fn dangling(source:&MissionMainSource)->ResolvedMissionPredicate<'_, '_>{
///  let program=prepare_mission_predicates(source,PredicatePrepareLimits::default()).unwrap();
///  bind_mission_predicate(&program,MissionClass::CustomMission,MissionPredicate::IsServer,PredicateLimits::default()).unwrap()
/// }
/// ```
#[derive(Debug)]
pub struct ResolvedMissionPredicate<'p, 's> {
    pub(crate) program: &'p MissionPredicateProgram<'s>,
    receiver: MissionClass,
    predicate: MissionPredicate,
    pub(crate) method_index: usize,
    chain: [MissionClass; 5],
    hops: usize,
    charged: usize,
}
impl ResolvedMissionPredicate<'_, '_> {
    pub fn receiver(&self) -> MissionClass {
        self.receiver
    }
    pub fn predicate(&self) -> MissionPredicate {
        self.predicate
    }
    pub fn method(&self) -> &PredicateMethodBinding {
        &self.program.methods[self.method_index]
    }
    pub fn resolution_chain(&self) -> &[MissionClass] {
        &self.chain[..self.hops]
    }
    pub fn charged_bytes(&self) -> usize {
        self.charged
    }
    pub fn program(&self) -> &MissionPredicateProgram<'_> {
        self.program
    }
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum PredicateStage {
    Binding,
    Admission,
    Execution,
    Completed,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum PredicateSourceRole {
    Block,
    Return,
    Boolean(bool),
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PredicateSourceVisit {
    pub node_id: usize,
    pub role: PredicateSourceRole,
    pub span: MissionSpan,
    pub depth: usize,
    pub step: usize,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct MissionPredicateReport {
    pub stage: PredicateStage,
    pub status: MissionExecutionStatus,
    pub receiver: MissionClass,
    pub predicate: MissionPredicate,
    pub declaring_class: MissionClass,
    pub resolution_chain: [MissionClass; 5],
    pub resolution_hops: usize,
    pub body: MissionSpan,
    pub value: Option<bool>,
    pub return_span: Option<MissionSpan>,
    pub steps: usize,
    pub max_depth: usize,
    pub frames: usize,
    pub host_calls: usize,
    pub state_writes: usize,
    pub trace: Vec<PredicateSourceVisit>,
    pub trace_capacity: usize,
    pub charged_bytes: usize,
    pub error: Option<MissionExecutionError>,
}
pub fn prepare_mission_predicates(
    source: &MissionMainSource,
    limits: PredicatePrepareLimits,
) -> Result<MissionPredicateProgram<'_>, MissionPrepareError> {
    frontend::prepare(source, limits)
}
pub fn bind_mission_predicate<'p, 's>(
    program: &'p MissionPredicateProgram<'s>,
    receiver: MissionClass,
    predicate: MissionPredicate,
    limits: PredicateLimits,
) -> Result<ResolvedMissionPredicate<'p, 's>, MissionExecutionError> {
    let limits = limits.bounded();
    let charged = program
        .core
        .charged
        .checked_add(size_of::<ResolvedMissionPredicate<'_, '_>>())
        .ok_or_else(|| {
            exec_error(
                MissionExecutionErrorKind::Memory,
                None,
                "binding memory overflow",
            )
        })?;
    if limits.max_memory_bytes == 0 || charged > limits.max_memory_bytes {
        return Err(exec_error(
            MissionExecutionErrorKind::Memory,
            None,
            "binding memory admission",
        ));
    }
    let (method_index, chain, hops) = resolve(
        &program.classes,
        &program.methods,
        receiver,
        predicate,
        limits.max_resolution_hops,
    )?;
    Ok(ResolvedMissionPredicate {
        program,
        receiver,
        predicate,
        method_index,
        chain,
        hops,
        charged,
    })
}
pub(crate) fn resolve(
    classes: &[PredicateClassBinding],
    methods: &[PredicateMethodBinding],
    receiver: MissionClass,
    predicate: MissionPredicate,
    max_hops: usize,
) -> Result<(usize, [MissionClass; 5], usize), MissionExecutionError> {
    let mut chain = [MissionClass::Mission; 5];
    let mut current = receiver;
    for hops in 0..5 {
        let class = classes.iter().find(|c| c.class == current).ok_or_else(|| {
            exec_error(
                MissionExecutionErrorKind::InvalidProgram,
                None,
                "binding class missing",
            )
        })?;
        if hops >= max_hops {
            return Err(exec_error(
                MissionExecutionErrorKind::Depth,
                Some(class.header.clone()),
                "binding stage: resolution-hop limit",
            ));
        }
        if chain[..hops].contains(&current) {
            return Err(exec_error(
                MissionExecutionErrorKind::InvalidProgram,
                Some(class.header.clone()),
                "binding class cycle",
            ));
        }
        chain[hops] = current;
        if let Some(method_index) = methods
            .iter()
            .position(|m| m.owner == current && m.predicate == predicate)
        {
            return Ok((method_index, chain, hops + 1));
        }
        current = class.parent.ok_or_else(|| {
            exec_error(
                MissionExecutionErrorKind::InvalidProgram,
                Some(class.header.clone()),
                "binding method missing",
            )
        })?;
    }
    Err(exec_error(
        MissionExecutionErrorKind::Depth,
        None,
        "binding stage: resolution-hop hard cap",
    ))
}

pub fn execute_mission_predicate(
    binding: &ResolvedMissionPredicate<'_, '_>,
    limits: PredicateLimits,
) -> MissionPredicateReport {
    crate::script_slice::runtime::execute_predicate(binding, limits)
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
pub(crate) fn failed_report(
    binding: &ResolvedMissionPredicate<'_, '_>,
    stage: PredicateStage,
    error: MissionExecutionError,
) -> MissionPredicateReport {
    MissionPredicateReport {
        stage,
        status: MissionExecutionStatus::Failed,
        receiver: binding.receiver,
        predicate: binding.predicate,
        declaring_class: binding.method().owner,
        resolution_chain: binding.chain,
        resolution_hops: binding.hops,
        body: binding.method().body.clone(),
        value: None,
        return_span: None,
        steps: 0,
        max_depth: 0,
        frames: 0,
        host_calls: 0,
        state_writes: 0,
        trace: Vec::new(),
        trace_capacity: 0,
        charged_bytes: 0,
        error: Some(error),
    }
}
pub(crate) fn admit(
    binding: &ResolvedMissionPredicate<'_, '_>,
    limits: PredicateLimits,
) -> Result<(), MissionExecutionError> {
    if limits.max_resolution_hops < binding.hops {
        let class = binding
            .resolution_chain()
            .get(limits.max_resolution_hops)
            .and_then(|class| binding.program.classes.iter().find(|c| c.class == *class));
        return Err(exec_error(
            MissionExecutionErrorKind::Depth,
            class.map(|c| c.header.clone()),
            "execution admission: sealed resolution-hop limit",
        ));
    }
    if limits.max_memory_bytes == 0 || binding.charged > limits.max_memory_bytes {
        return Err(exec_error(
            MissionExecutionErrorKind::Memory,
            Some(binding.method().body.clone()),
            "execution admission: sealed binding memory",
        ));
    }
    Ok(())
}
