//! Closed source-bound PlayerBase stance expression. No native PlayerBase object,
//! stance constants, movement, integer-width or Enforce overflow claim.
use crate::{
    mission_entry::{MissionMemberIdentity, MissionSpan},
    script_slice::Program,
};
use dayz_pbo::SharedPinnedPackage;
use serde::Serialize;
use std::{fmt, mem::size_of};
mod frontend;
/// Scan bytes cap the unique borrowed member window; digest verification and
/// streaming lexical scan each read it. Scan tokens count meaningful tokens,
/// including directives/quoted literals but excluding whitespace and comments.
/// Scan memory charges fixed scanner state, arrays and a scalar/iterator
/// allowance; there is no token Vec. Input, physical Rust stack, allocator
/// overhead and RSS remain outside these logical charges.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct StancePrepareLimits {
    pub max_nodes: usize,
    pub max_depth: usize,
    pub max_memory_bytes: usize,
    pub max_scan_bytes: usize,
    pub max_scan_tokens: usize,
    pub max_scan_memory_bytes: usize,
}
impl Default for StancePrepareLimits {
    fn default() -> Self {
        Self {
            max_nodes: 32,
            max_depth: 16,
            max_memory_bytes: 65536,
            max_scan_bytes: 300000,
            max_scan_tokens: 300000,
            max_scan_memory_bytes: 4096,
        }
    }
}
impl StancePrepareLimits {
    pub(crate) fn bounded(self) -> Self {
        Self {
            max_nodes: self.max_nodes.min(256),
            max_depth: self.max_depth.min(64),
            max_memory_bytes: self.max_memory_bytes.min(1048576),
            max_scan_bytes: self.max_scan_bytes.min(1048576),
            max_scan_tokens: self.max_scan_tokens.min(1048576),
            max_scan_memory_bytes: self.max_scan_memory_bytes.min(65536),
        }
    }
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct StanceLimits {
    pub max_steps: usize,
    pub max_depth: usize,
    pub max_trace_events: usize,
    pub max_memory_bytes: usize,
}
impl Default for StanceLimits {
    fn default() -> Self {
        Self {
            max_steps: 32,
            max_depth: 16,
            max_trace_events: 32,
            max_memory_bytes: 65536,
        }
    }
}
impl StanceLimits {
    pub(crate) fn bounded(self) -> Self {
        Self {
            max_steps: self.max_steps.min(4096),
            max_depth: self.max_depth.min(128),
            max_trace_events: self.max_trace_events.min(8192),
            max_memory_bytes: self.max_memory_bytes.min(4194304),
        }
    }
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum StancePrepareErrorKind {
    Identity,
    Source,
    Unsupported,
    Nodes,
    Depth,
    Memory,
    ScanBytes,
    ScanTokens,
    ScanMemory,
    Allocation,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct StancePrepareError {
    pub kind: StancePrepareErrorKind,
    pub span: Option<MissionSpan>,
    pub message: &'static str,
}
impl fmt::Display for StancePrepareError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:?} at {:?}: {}", self.kind, self.span, self.message)
    }
}
impl std::error::Error for StancePrepareError {}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum StanceErrorKind {
    InputOutOfDomain,
    Steps,
    Depth,
    TraceEvents,
    Memory,
    Allocation,
    Type,
    InvalidProgram,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct StanceError {
    pub kind: StanceErrorKind,
    pub span: Option<MissionSpan>,
    pub message: &'static str,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum StanceStage {
    Admission,
    Execution,
    Completed,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum StanceSourceRole {
    Block,
    Return,
    NotEqual,
    BitAnd,
    ShiftLeft,
    LiteralOne,
    ArgumentStance,
    ArgumentMask,
    LiteralZero,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct StanceSourceVisit {
    pub node_id: usize,
    pub role: StanceSourceRole,
    pub span: MissionSpan,
    pub depth: usize,
    pub step: usize,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct StanceReport {
    pub stage: StanceStage,
    pub value: Option<bool>,
    pub return_span: Option<MissionSpan>,
    pub steps: usize,
    pub max_depth: usize,
    pub frames: usize,
    pub host_calls: usize,
    pub field_writes: usize,
    pub trace: Vec<StanceSourceVisit>,
    pub trace_capacity: usize,
    pub charged_bytes: usize,
    pub error: Option<StanceError>,
}
/// The original member stays borrowed from its immutable shared package.
/// ```compile_fail
/// use dayz_pbo::SharedPinnedPackage;
/// use dayz_enforce::player_stance::*;
/// fn bad(source:SharedPinnedPackage)->PlayerStanceProgram<'static>{
/// prepare_player_stance(&source,StancePrepareLimits::default()).unwrap()
/// }
/// ```
#[derive(Debug)]
pub struct PlayerStanceProgram<'s> {
    pub(crate) source: &'s SharedPinnedPackage,
    pub(crate) core: Program,
    pub(crate) member: MissionMemberIdentity,
    pub(crate) class_header: MissionSpan,
    pub(crate) class_scope: MissionSpan,
    pub(crate) callable: MissionSpan,
    pub(crate) signature: MissionSpan,
    pub(crate) parameters: [MissionSpan; 2],
    pub(crate) operators: [MissionSpan; 3],
    pub(crate) body: MissionSpan,
    pub(crate) scan_tokens: usize,
    pub(crate) scan_bytes: usize,
    pub(crate) scan_memory_bytes: usize,
}
impl PlayerStanceProgram<'_> {
    pub fn source(&self) -> &SharedPinnedPackage {
        self.source
    }
    pub fn member(&self) -> &MissionMemberIdentity {
        &self.member
    }
    pub fn class_header(&self) -> &MissionSpan {
        &self.class_header
    }
    pub fn class_scope(&self) -> &MissionSpan {
        &self.class_scope
    }
    pub fn callable(&self) -> &MissionSpan {
        &self.callable
    }
    pub fn signature(&self) -> &MissionSpan {
        &self.signature
    }
    pub fn parameters(&self) -> &[MissionSpan; 2] {
        &self.parameters
    }
    /// Operators in source order: shift, bitwise AND, inequality.
    pub fn operators(&self) -> &[MissionSpan; 3] {
        &self.operators
    }
    pub fn body(&self) -> &MissionSpan {
        &self.body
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
    pub fn scan_bytes(&self) -> usize {
        self.scan_bytes
    }
    pub fn scan_tokens(&self) -> usize {
        self.scan_tokens
    }
    pub fn scan_memory_bytes(&self) -> usize {
        self.scan_memory_bytes
    }
}
pub fn prepare_player_stance(
    source: &SharedPinnedPackage,
    limits: StancePrepareLimits,
) -> Result<PlayerStanceProgram<'_>, StancePrepareError> {
    frontend::prepare(source, limits)
}
pub fn execute_player_stance(
    program: &PlayerStanceProgram<'_>,
    stance: i32,
    mask: i32,
    limits: StanceLimits,
) -> StanceReport {
    crate::script_slice::runtime::execute_stance(program, stance, mask, limits)
}
pub(crate) fn error(
    kind: StanceErrorKind,
    span: Option<MissionSpan>,
    message: &'static str,
) -> StanceError {
    StanceError {
        kind,
        span,
        message,
    }
}
pub(crate) fn failed(
    kind: StanceErrorKind,
    span: Option<MissionSpan>,
    message: &'static str,
) -> StanceReport {
    StanceReport {
        stage: StanceStage::Admission,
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
        error: Some(error(kind, span, message)),
    }
}
const _: () = {
    assert!(size_of::<i32>() == 4);
};

#[cfg(test)]
mod clamp_tests {
    use super::*;
    #[test]
    fn preparation_and_execution_maxima_are_clamped() {
        let p = StancePrepareLimits {
            max_nodes: usize::MAX,
            max_depth: usize::MAX,
            max_memory_bytes: usize::MAX,
            max_scan_bytes: usize::MAX,
            max_scan_tokens: usize::MAX,
            max_scan_memory_bytes: usize::MAX,
        }
        .bounded();
        assert_eq!(
            (
                p.max_nodes,
                p.max_depth,
                p.max_memory_bytes,
                p.max_scan_bytes,
                p.max_scan_tokens,
                p.max_scan_memory_bytes
            ),
            (256, 64, 1048576, 1048576, 1048576, 65536)
        );
        let e = StanceLimits {
            max_steps: usize::MAX,
            max_depth: usize::MAX,
            max_trace_events: usize::MAX,
            max_memory_bytes: usize::MAX,
        }
        .bounded();
        assert_eq!(
            (
                e.max_steps,
                e.max_depth,
                e.max_trace_events,
                e.max_memory_bytes
            ),
            (4096, 128, 8192, 4194304)
        );
    }
}
