//! Original mission admission and a deliberately bounded, controlled MissionEntryV1.
//! No native ABI, economy, world boot, native ordering or native rollback claim.
//! Source/input capacity, tokenizer temporaries, allocator and OS overhead are
//! separate from charged IR and execution capacities. Sources retain their owners.
use crate::script_slice::{Program, Type};
use dayz_pbo::SharedPinnedPackage;
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::{fmt, ops::Range};
pub mod factory;
mod frontend;
pub mod predicates;
pub mod respawn_flag;
mod source;
pub use source::MissionMainSource;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum MissionOrigin {
    MissionFile,
    PackageMember(usize),
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct MissionSpan {
    pub origin: MissionOrigin,
    pub range: Range<usize>,
}
impl MissionSpan {
    pub(crate) fn new(origin: MissionOrigin, range: Range<usize>) -> Self {
        Self { origin, range }
    }
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct MissionMemberIdentity {
    pub index: usize,
    pub name: &'static str,
    pub package_span: Range<usize>,
    pub sha256: [u8; 32],
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct MissionSourceIdentity {
    pub mission_sha256: [u8; 32],
    pub mission_bytes: usize,
    pub package_sha256: [u8; 32],
    pub members: [MissionMemberIdentity; 5],
    pub bindings: [MissionSpan; 11],
    pub main_span: MissionSpan,
    pub getter_span: MissionSpan,
}
macro_rules! error_type {
 ($name:ident,$kind:ident,[$($variant:ident),+])=>{
  #[derive(Debug,Clone,Copy,PartialEq,Eq,Serialize)] pub enum $kind { $($variant),+ }
  #[derive(Debug,Clone,PartialEq,Eq,Serialize)] pub struct $name { pub kind:$kind,pub span:Option<MissionSpan>,pub message:&'static str }
  impl fmt::Display for $name { fn fmt(&self,f:&mut fmt::Formatter<'_>)->fmt::Result {write!(f,"{:?} at {:?}: {}",self.kind,self.span,self.message)} }
  impl std::error::Error for $name {}
 };
}
error_type!(
    MissionSourceError,
    MissionSourceErrorKind,
    [
        Bytes,
        MissionIdentity,
        PackageIdentity,
        MemberIdentity,
        Allocation
    ]
);
error_type!(
    MissionPrepareError,
    MissionPrepareErrorKind,
    [
        Identity,
        SourceSurface,
        Signature,
        Malformed,
        Unsupported,
        Name,
        Type,
        OutPlace,
        Nodes,
        Depth,
        Functions,
        Locals,
        Memory,
        Allocation
    ]
);
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum MissionExecutionErrorKind {
    Environment,
    Receiver,
    HostFailure,
    Steps,
    Depth,
    Frames,
    HostCalls,
    TraceEvents,
    Memory,
    Allocation,
    InvalidProgram,
    Type,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct MissionExecutionError {
    pub kind: MissionExecutionErrorKind,
    pub span: Option<MissionSpan>,
    pub operation: Option<MissionHostOperation>,
    pub message: &'static str,
}
impl fmt::Display for MissionExecutionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:?} at {:?}: {}", self.kind, self.span, self.message)
    }
}
impl std::error::Error for MissionExecutionError {}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct MissionDate {
    pub year: i32,
    pub month: i32,
    pub day: i32,
    pub hour: i32,
    pub minute: i32,
}
impl MissionDate {
    pub(crate) fn values(self) -> [i32; 5] {
        [self.year, self.month, self.day, self.hour, self.minute]
    }
    pub(crate) fn from_values(v: [i32; 5]) -> Self {
        Self {
            year: v[0],
            month: v[1],
            day: v[2],
            hour: v[3],
            minute: v[4],
        }
    }
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct MissionHostSnapshot {
    pub date: MissionDate,
    pub init_offline_count: u32,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum MissionHostOperation {
    CreateHive,
    InitOffline,
    GetWorld,
    GetDate,
    SetDate,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ControlledMissionHost {
    pub(crate) state: MissionHostSnapshot,
    pub(crate) hive: bool,
    pub(crate) fault: Option<MissionHostOperation>,
    pub(crate) valid_environment: bool,
}
impl ControlledMissionHost {
    pub fn new(date: MissionDate, hive_available: bool) -> Self {
        Self {
            state: MissionHostSnapshot {
                date,
                init_offline_count: 0,
            },
            hive: hive_available,
            fault: None,
            valid_environment: true,
        }
    }
    pub fn with_fault_before(mut self, fault: Option<MissionHostOperation>) -> Self {
        self.fault = fault;
        self
    }
    pub fn snapshot(&self) -> MissionHostSnapshot {
        self.state
    }
}

/// A proposed atomic replacement of the caller's disposable-world date.
/// The world owner must verify snapshot identity/version and commit it itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WorldDateProposal {
    pub observed: MissionDate,
    pub proposed: MissionDate,
}

/// The evaluator report describes the private fixture transaction, not world publication.
#[derive(Debug)]
pub struct NullHiveSnapshotRun {
    pub report: MissionExecutionReport,
    pub proposal: Option<WorldDateProposal>,
}

#[derive(Debug)]
pub enum NullHiveSnapshotError<E> {
    /// Preserves the runner's original preparation or one-attempt error.
    Runner(E),
    /// The supplied runner did not preserve the null-Hive snapshot contract.
    InvalidRunnerReport,
}

/// Run exactly one caller-supplied attempt against a staged five-integer snapshot.
/// The runner may be `AdmittedStartup::run_main_once`; its one-attempt and error
/// semantics remain its own. A proposal is returned only on completed execution
/// with a successful source SetDate. No world callback or commit occurs here.
pub fn run_null_hive_world_snapshot<E>(
    observed: MissionDate,
    run_once: impl FnOnce(&mut ControlledMissionHost) -> Result<MissionExecutionReport, E>,
) -> Result<NullHiveSnapshotRun, NullHiveSnapshotError<E>> {
    let mut host = ControlledMissionHost::new(observed, false);
    let report = run_once(&mut host).map_err(NullHiveSnapshotError::Runner)?;
    if host.hive
        || host.snapshot().init_offline_count != 0
        || report.caller != host.snapshot()
        || report.trace.iter().any(|event| {
            matches!(
                event,
                MissionTraceEvent::HostCall {
                    operation: MissionHostOperation::InitOffline,
                    ..
                } | MissionTraceEvent::HostCall {
                    operation: MissionHostOperation::CreateHive,
                    result: Some(MissionValue::Hive(_)),
                    ..
                }
            )
        })
    {
        return Err(NullHiveSnapshotError::InvalidRunnerReport);
    }
    let set_date = report.trace.iter().any(|event| {
        matches!(
            event,
            MissionTraceEvent::HostCall {
                operation: MissionHostOperation::SetDate,
                result: Some(MissionValue::Unit),
                ..
            }
        )
    });
    let proposal =
        if report.status == MissionExecutionStatus::Completed && report.committed && set_date {
            Some(WorldDateProposal {
                observed,
                proposed: host.snapshot().date,
            })
        } else {
            None
        };
    Ok(NullHiveSnapshotRun { report, proposal })
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct MissionPrepareLimits {
    pub max_nodes: usize,
    pub max_depth: usize,
    pub max_functions: usize,
    pub max_locals: usize,
    pub max_memory_bytes: usize,
}
impl Default for MissionPrepareLimits {
    fn default() -> Self {
        Self {
            max_nodes: 256,
            max_depth: 32,
            max_functions: 2,
            max_locals: 8,
            max_memory_bytes: 1048576,
        }
    }
}
impl MissionPrepareLimits {
    pub(crate) fn bounded(self) -> Self {
        Self {
            max_nodes: self.max_nodes.min(1024),
            max_depth: self.max_depth.min(128),
            max_functions: self.max_functions.min(2),
            max_locals: self.max_locals.min(16),
            max_memory_bytes: self.max_memory_bytes.min(4194304),
        }
    }
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct MissionLimits {
    pub max_steps: usize,
    pub max_depth: usize,
    pub max_frames: usize,
    pub max_host_calls: usize,
    pub max_trace_events: usize,
    pub max_memory_bytes: usize,
}
impl Default for MissionLimits {
    fn default() -> Self {
        Self {
            max_steps: 256,
            max_depth: 32,
            max_frames: 4,
            max_host_calls: 32,
            max_trace_events: 512,
            max_memory_bytes: 1048576,
        }
    }
}
impl MissionLimits {
    pub(crate) fn bounded(self) -> Self {
        Self {
            max_steps: self.max_steps.min(4096),
            max_depth: self.max_depth.min(128),
            max_frames: self.max_frames.min(8),
            max_host_calls: self.max_host_calls.min(64),
            max_trace_events: self.max_trace_events.min(8192),
            max_memory_bytes: self.max_memory_bytes.min(4194304),
        }
    }
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum MissionValue {
    Unit,
    Bool(bool),
    I32(i32),
    NullHive,
    Hive(u32),
    Game(u32),
    World(u32),
    OutPlace(u32),
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum MissionLocalCell {
    Unreached,
    Value(MissionValue),
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum MissionBinary {
    Equal,
    Less,
    Greater,
    Add,
    And,
    Or,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum MissionSourceRole {
    Block,
    If,
    ExprStmt,
    Return,
    LocalDeclaration,
    LocalRead(usize),
    OutPlace(usize),
    DecimalI32(i32),
    Boolean(bool),
    Binary(MissionBinary),
    ScriptCall(usize),
    GlobalRead,
    HostCall(MissionHostOperation),
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum MissionWriteKind {
    Default,
    Initializer,
    Out,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub enum MissionTraceEvent {
    SourceVisit {
        node_id: usize,
        role: MissionSourceRole,
        span: MissionSpan,
        depth: usize,
        source_depth: usize,
        step: usize,
        function: usize,
    },
    HostCall {
        operation: MissionHostOperation,
        receiver: Option<MissionValue>,
        args: [MissionValue; 5],
        argc: usize,
        result: Option<MissionValue>,
        out_values: Option<[i32; 5]>,
        span: MissionSpan,
        after_step: usize,
        call_depth: usize,
    },
    LocalWrite {
        slot: usize,
        value: MissionValue,
        kind: MissionWriteKind,
        span: MissionSpan,
        after_step: usize,
        batch: Option<usize>,
    },
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum MissionExecutionStatus {
    Completed,
    Failed,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct MissionExecutionReport {
    pub source_identity: MissionSourceIdentity,
    pub status: MissionExecutionStatus,
    pub return_value: Option<MissionValue>,
    pub completion_span: Option<MissionSpan>,
    pub error: Option<MissionExecutionError>,
    pub steps: usize,
    pub max_depth: usize,
    pub max_frames: usize,
    pub script_calls: usize,
    pub host_calls: usize,
    pub trace_capacity: usize,
    pub trace: Vec<MissionTraceEvent>,
    pub final_cells: [MissionLocalCell; 8],
    pub working: MissionHostSnapshot,
    pub caller: MissionHostSnapshot,
    pub committed: bool,
    pub charged_bytes: usize,
}
#[derive(Debug)]
pub struct MissionMainProgram<'s> {
    pub(crate) source: &'s MissionMainSource,
    pub(crate) core: Program,
    pub(crate) code: MissionCode,
}
impl MissionMainProgram<'_> {
    pub fn source(&self) -> &MissionMainSource {
        self.source
    }
    pub fn node_count(&self) -> usize {
        self.core.nodes.len()
    }
    pub fn max_depth(&self) -> usize {
        self.core.depth
    }
    pub fn function_count(&self) -> usize {
        self.code.functions.len()
    }
    pub fn local_count(&self) -> usize {
        self.core.locals
    }
    /// Preparation high-water bytes: wrapper, actual IR/metadata capacities and
    /// transient child/height vectors. Execution conservatively retains this
    /// admitted prefix. Source bytes, tokenizer storage and native Rust stack/
    /// allocator/OS overhead remain outside these logical capacity budgets.
    pub fn charged_bytes(&self) -> usize {
        self.core.charged
    }
}
#[derive(Debug)]
pub(crate) struct MissionFunction {
    pub root: usize,
    pub nodes: Range<usize>,
    pub origin: MissionOrigin,
    pub result: Type,
}
#[derive(Debug)]
pub(crate) struct MissionDeclaration {
    pub slot: usize,
    pub ty: Type,
    pub initializer: Option<usize>,
    pub span: Range<usize>,
}
#[derive(Debug)]
pub(crate) struct MissionCode {
    pub functions: [MissionFunction; 2],
    pub groups: Vec<Range<usize>>,
    pub declarations: Vec<MissionDeclaration>,
}
impl MissionCode {
    pub(crate) fn function_for(&self, id: usize) -> Option<usize> {
        self.functions.iter().position(|f| f.nodes.contains(&id))
    }
}
pub fn prepare_mission_main(
    source: &MissionMainSource,
    limits: MissionPrepareLimits,
) -> Result<MissionMainProgram<'_>, MissionPrepareError> {
    frontend::prepare(source, limits)
}
pub fn execute_mission_main(
    program: &MissionMainProgram<'_>,
    host: &mut ControlledMissionHost,
    limits: MissionLimits,
) -> MissionExecutionReport {
    crate::script_slice::runtime::execute_mission(program, host, limits)
}
