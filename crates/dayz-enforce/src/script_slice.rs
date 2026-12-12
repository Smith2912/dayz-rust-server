//! Execution of pinned source functions against an explicit Rust-owned host.
//!
//! This is not a native Enforce VM/ABI or DayZ parity claim. Source/parser memory,
//! caller input allocation and allocator/OS overhead are outside execution charges.
use crate::{
    bodies::{BodyLimits, conditionals as ast},
    declarations::{self, signatures as sig},
};
use dayz_pbo::{Package, SharedPackageError, SharedPackageErrorKind, SharedPinnedPackage};
use sha2::{Digest, Sha256};
use std::{fmt, mem::size_of, ops::Range};
mod lowering;
mod remove_item;
pub(crate) mod runtime;
pub use remove_item::*;
pub use runtime::execute_replace_key;
const MEMBER_NAME: &str = "1_Core\\proto\\EnScript.c";
const BODY: Range<usize> = 21830..21959;
const PROTOTYPES: [Range<usize>; 4] = [21166..21196, 19871..19898, 20788..20827, 20875..20903];
const PROTOTYPE_TEXT: [&[u8]; 4] = [
    b"proto bool Contains(TKey key);",
    b"proto TValue Get(TKey key);",
    b"proto void Set(TKey key, TValue value);",
    b"proto void Remove(TKey key);",
];
const MAX_ENTRIES: usize = 4096;
const PACKAGE_SHA: [u8; 32] = [
    255, 10, 215, 238, 82, 151, 199, 93, 167, 67, 100, 86, 154, 131, 11, 192, 34, 51, 21, 192, 19,
    21, 121, 160, 193, 26, 120, 117, 214, 76, 178, 226,
];
const MEMBER_SHA: [u8; 32] = [
    236, 100, 59, 191, 82, 17, 63, 58, 177, 153, 175, 253, 18, 193, 6, 84, 161, 46, 174, 235, 250,
    86, 193, 62, 45, 73, 244, 0, 20, 51, 86, 111,
];
const BODY_SHA: [u8; 32] = [
    154, 101, 243, 22, 66, 47, 197, 70, 62, 237, 27, 182, 82, 108, 118, 71, 245, 138, 165, 54, 181,
    198, 59, 9, 21, 11, 122, 23, 207, 14, 103, 252,
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceIdentity {
    pub package_sha256: [u8; 32],
    pub member_sha256: [u8; 32],
    pub body_sha256: [u8; 32],
    pub member_index: usize,
    pub member_name: &'static str,
    pub body_span: Range<usize>,
    pub prototype_spans: [Range<usize>; 4],
}
#[derive(Debug)]
pub struct ReplaceKeySource {
    shared: SharedPinnedPackage,
    identity: SourceIdentity,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SourceErrorKind {
    Bytes,
    PackageDigest,
    PackageFormat,
    MemberIdentity,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceError {
    pub kind: SourceErrorKind,
    pub message: &'static str,
}
impl fmt::Display for SourceError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:?}: {}", self.kind, self.message)
    }
}
impl std::error::Error for SourceError {}
impl ReplaceKeySource {
    pub fn from_bytes(bytes: Vec<u8>) -> Result<Self, SourceError> {
        let shared =
            SharedPinnedPackage::from_bytes(bytes, &[PACKAGE_SHA]).map_err(legacy_shared_error)?;
        Self::from_shared(shared)
    }
    pub fn from_shared(shared: SharedPinnedPackage) -> Result<Self, SourceError> {
        let digest = shared.actual_sha256();
        if digest != PACKAGE_SHA {
            return Err(SourceError {
                kind: SourceErrorKind::PackageDigest,
                message: "actual package digest differs from pinned source",
            });
        }
        let identity = verify_member(shared.package(), digest)?;
        Ok(Self { shared, identity })
    }
    pub fn shared_package(&self) -> &SharedPinnedPackage {
        &self.shared
    }
    pub fn identity(&self) -> &SourceIdentity {
        &self.identity
    }
    fn bytes(&self) -> &[u8] {
        self.shared
            .package()
            .stored_member_at(34)
            .expect("immutable verified member")
    }
}
fn legacy_shared_error(error: SharedPackageError) -> SourceError {
    let (kind, message) = match error.kind {
        SharedPackageErrorKind::Bytes => (SourceErrorKind::Bytes, "source input must be 1..=16MiB"),
        SharedPackageErrorKind::PackageFormat => (
            SourceErrorKind::PackageFormat,
            "pinned package format/checksum rejected",
        ),
        // Fixed one-digest admission cannot yield Policy; retain a total, nonpanicking
        // compatibility mapping without widening the old public error enum.
        SharedPackageErrorKind::PackageDigest | SharedPackageErrorKind::Policy => (
            SourceErrorKind::PackageDigest,
            "actual package digest differs from pinned source",
        ),
    };
    SourceError { kind, message }
}

fn verify_member(
    package: &Package,
    package_sha256: [u8; 32],
) -> Result<SourceIdentity, SourceError> {
    let bad = || SourceError {
        kind: SourceErrorKind::MemberIdentity,
        message: "member, body or prototype identity differs",
    };
    let e = package.archive().entries.get(34).ok_or_else(bad)?;
    if !package.archive().checksum_verified
        || package.bytes_len() != 14366572
        || e.name != MEMBER_NAME
        || e.file_offset != 421315
        || e.stored_size != 25008
        || e.original_size != 0
        || e.method != 0
    {
        return Err(bad());
    }
    let bytes = package.stored_member_at(34).map_err(|_| bad())?;
    let member_sha256: [u8; 32] = Sha256::digest(bytes).into();
    let body_sha256: [u8; 32] = Sha256::digest(bytes.get(BODY).ok_or_else(bad)?).into();
    if member_sha256 != MEMBER_SHA || body_sha256 != BODY_SHA {
        return Err(bad());
    }
    for (span, text) in PROTOTYPES.iter().zip(PROTOTYPE_TEXT) {
        if bytes.get(span.clone()) != Some(text) {
            return Err(bad());
        }
    }
    Ok(SourceIdentity {
        package_sha256,
        member_sha256,
        body_sha256,
        member_index: 34,
        member_name: MEMBER_NAME,
        body_span: BODY,
        prototype_spans: PROTOTYPES,
    })
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PrepareLimits {
    pub max_nodes: usize,
    pub max_depth: usize,
}
impl Default for PrepareLimits {
    fn default() -> Self {
        Self {
            max_nodes: 64,
            max_depth: 16,
        }
    }
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PrepareErrorKind {
    SourceSurface,
    Selection,
    Identity,
    UnsupportedNode,
    Name,
    Call,
    Type,
    ReturnFlow,
    LimitNodes,
    LimitDepth,
    Allocation,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PrepareError {
    pub kind: PrepareErrorKind,
    pub span: Range<usize>,
    pub message: &'static str,
}
impl fmt::Display for PrepareError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:?} at {:?}: {}", self.kind, self.span, self.message)
    }
}
impl std::error::Error for PrepareError {}
fn prep(kind: PrepareErrorKind, span: Range<usize>, message: &'static str) -> PrepareError {
    PrepareError {
        kind,
        span,
        message,
    }
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Value {
    Unit,
    Bool(bool),
    I32(i32),
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ArgSlot {
    OldKey,
    NewKey,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HostOperation {
    Contains,
    Get,
    Set,
    Remove,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SourceRole {
    Block,
    If,
    ExprStmt,
    Return,
    Argument(ArgSlot),
    Boolean(bool),
    Call(HostOperation),
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Type {
    Unit,
    Bool,
    I32,
    Hive,
    Game,
    World,
    Place,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Domain {
    Map,
    Array,
    Mission,
    Predicate,
    Flag,
    Stance,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Operation {
    Map(HostOperation),
    Array(ArrayHostOperation),
    Mission(crate::mission_entry::MissionHostOperation),
}
impl Operation {
    fn domain(self) -> Domain {
        match self {
            Self::Map(_) => Domain::Map,
            Self::Array(_) => Domain::Array,
            Self::Mission(_) => Domain::Mission,
        }
    }
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Role {
    Block,
    If,
    ExprStmt,
    Return,
    Argument(usize),
    Boolean(bool),
    Call(Operation),
    LocalInit(usize),
    LocalRead(usize),
    DecimalI32(i32),
    CompareGe,
    MissionDecl(usize),
    Binary(crate::mission_entry::MissionBinary),
    ScriptCall(usize),
    GlobalRead,
    LocalPlace(usize),
    FieldRead(usize),
    FieldStore(usize),
    StanceShift,
    StanceBitAnd,
    StanceNotEqual,
}
#[derive(Debug)]
pub(crate) struct Node {
    pub(crate) role: Role,
    pub(crate) span: Range<usize>,
    pub(crate) children: Range<usize>,
    pub(crate) ty: Type,
}
#[derive(Debug)]
pub(crate) struct Program {
    pub(crate) nodes: Vec<Node>,
    pub(crate) edges: Vec<usize>,
    pub(crate) depth: usize,
    pub(crate) charged: usize,
    pub(crate) domain: Domain,
    pub(crate) locals: usize,
    pub(crate) span: Range<usize>,
}
#[derive(Debug)]
pub struct ReplaceKeyProgram<'s> {
    source: &'s ReplaceKeySource,
    core: Program,
}
impl ReplaceKeyProgram<'_> {
    pub fn source(&self) -> &ReplaceKeySource {
        self.source
    }
    pub fn node_count(&self) -> usize {
        self.core.nodes.len()
    }
    pub fn max_depth(&self) -> usize {
        self.core.depth
    }
    pub fn charged_bytes(&self) -> usize {
        self.core.charged
    }
}
pub fn prepare_replace_key(
    source: &ReplaceKeySource,
    limits: PrepareLimits,
) -> Result<ReplaceKeyProgram<'_>, PrepareError> {
    let limits = PrepareLimits {
        max_nodes: limits.max_nodes.min(4096),
        max_depth: limits.max_depth.min(128),
    };
    if limits.max_nodes == 0 {
        return Err(prep(
            PrepareErrorKind::LimitNodes,
            BODY,
            "zero preparation node limit",
        ));
    }
    if limits.max_depth == 0 {
        return Err(prep(
            PrepareErrorKind::LimitDepth,
            BODY,
            "zero preparation depth limit",
        ));
    }
    let member = declarations::MemberSource::from_package(
        source.shared_package().package(),
        34,
        source.identity.package_sha256,
    )
    .map_err(|_| {
        prep(
            PrepareErrorKind::Identity,
            BODY,
            "verified member unavailable",
        )
    })?;
    let report = sig::parse_signature_declarations(member, declarations::Limits::default());
    if !report.is_success() {
        return Err(prep(
            PrepareErrorKind::SourceSurface,
            BODY,
            "source surface not parsed",
        ));
    }
    lowering::verify_identity(&report)?;
    // Existing frontends remain unchanged. Their bounded temporary allocations are
    // preparation memory, not execution memory. Apply caller limits in the lowerer.
    let parsed = ast::parse_conditional_definition_body(
        &report,
        27,
        BodyLimits {
            max_nodes: 4096,
            max_depth: 128,
            ..BodyLimits::default()
        },
    );
    if !parsed.is_success() || parsed.body_span() != Some(&BODY) {
        return Err(prep(
            PrepareErrorKind::Selection,
            BODY,
            "pinned guarded body unavailable",
        ));
    }
    let body = parsed
        .body()
        .ok_or_else(|| prep(PrepareErrorKind::Selection, BODY, "missing actual AST"))?;
    let program = lowering::lower(source, body, limits, parsed.node_count())?;
    if program.node_count() != 17 || program.max_depth() != 7 {
        return Err(prep(
            PrepareErrorKind::Identity,
            BODY,
            "actual AST node/depth pin differs",
        ));
    }
    Ok(program)
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MapError {
    InvalidLimit,
    UnsortedOrDuplicate,
    Entries,
    Allocation,
}
impl fmt::Display for MapError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "controlled map: {self:?}")
    }
}
impl std::error::Error for MapError {}
#[derive(Debug, PartialEq, Eq)]
pub struct ControlledIntMap {
    pairs: Vec<(i32, i32)>,
    limit: usize,
}
impl ControlledIntMap {
    pub fn try_from_sorted_pairs(
        pairs: Vec<(i32, i32)>,
        max_entries: usize,
    ) -> Result<Self, MapError> {
        let limit = max_entries.min(MAX_ENTRIES);
        if limit == 0 {
            return Err(MapError::InvalidLimit);
        }
        if pairs.len() > limit {
            return Err(MapError::Entries);
        }
        if pairs.windows(2).any(|p| p[0].0 >= p[1].0) {
            return Err(MapError::UnsortedOrDuplicate);
        }
        let mut bounded = Vec::new();
        bounded
            .try_reserve_exact(pairs.len())
            .map_err(|_| MapError::Allocation)?;
        bounded.extend_from_slice(&pairs);
        Ok(Self {
            pairs: bounded,
            limit,
        })
    }
    pub fn pairs(&self) -> &[(i32, i32)] {
        &self.pairs
    }
    pub fn entry_limit(&self) -> usize {
        self.limit
    }
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReplaceKeyArgs {
    pub old_key: i32,
    pub new_key: i32,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ExecutionLimits {
    pub max_steps: usize,
    pub max_depth: usize,
    pub max_host_calls: usize,
    pub max_entries: usize,
    pub max_trace_events: usize,
    pub max_memory_bytes: usize,
}
impl Default for ExecutionLimits {
    fn default() -> Self {
        Self {
            max_steps: 64,
            max_depth: 16,
            max_host_calls: 8,
            max_entries: 64,
            max_trace_events: 96,
            max_memory_bytes: 65536,
        }
    }
}
impl ExecutionLimits {
    fn bounded(self) -> Self {
        Self {
            max_steps: self.max_steps.min(4096),
            max_depth: self.max_depth.min(128),
            max_host_calls: self.max_host_calls.min(64),
            max_entries: self.max_entries.min(MAX_ENTRIES),
            max_trace_events: self.max_trace_events.min(8192),
            max_memory_bytes: self.max_memory_bytes.min(4194304),
        }
    }
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TraceEvent {
    SourceVisit {
        role: SourceRole,
        span: Range<usize>,
        depth: usize,
        step: usize,
    },
    HostCall {
        operation: HostOperation,
        args: [Value; 2],
        argc: usize,
        result: Option<Value>,
        span: Range<usize>,
        after_step: usize,
        call_depth: usize,
    },
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExecutionStatus {
    Completed,
    Failed,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExecutionErrorKind {
    Steps,
    Depth,
    HostCalls,
    Entries,
    TraceEvents,
    Memory,
    Allocation,
    MissingKey,
    Type,
    InvalidProgram,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExecutionError {
    pub kind: ExecutionErrorKind,
    pub span: Range<usize>,
    pub message: &'static str,
}
impl fmt::Display for ExecutionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:?} at {:?}: {}", self.kind, self.span, self.message)
    }
}
impl std::error::Error for ExecutionError {}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExecutionReport {
    pub status: ExecutionStatus,
    pub return_value: Option<bool>,
    pub return_span: Option<Range<usize>>,
    pub steps: usize,
    pub max_depth: usize,
    pub host_calls: usize,
    pub trace: Vec<TraceEvent>,
    pub committed: bool,
    pub peak_map_entries: usize,
    pub charged_bytes: usize,
    pub error: Option<ExecutionError>,
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn map_discards_excess_input_capacity() {
        let mut input = Vec::with_capacity(100000);
        input.push((1, 10));
        let m = ControlledIntMap::try_from_sorted_pairs(input, usize::MAX).unwrap();
        assert_eq!(m.pairs.capacity(), 1);
        assert_eq!(m.entry_limit(), 4096);
    }
    #[test]
    fn public_limit_requests_clamp_without_overflow() {
        let bounded = ExecutionLimits {
            max_steps: usize::MAX,
            max_depth: usize::MAX,
            max_host_calls: usize::MAX,
            max_entries: usize::MAX,
            max_trace_events: usize::MAX,
            max_memory_bytes: usize::MAX,
        }
        .bounded();
        assert_eq!(
            bounded,
            ExecutionLimits {
                max_steps: 4096,
                max_depth: 128,
                max_host_calls: 64,
                max_entries: 4096,
                max_trace_events: 8192,
                max_memory_bytes: 4194304
            }
        );
    }
}

#[cfg(test)]
mod c20_owner_tests {
    use super::*;
    #[test]
    fn legacy_shared_error_mapping_is_exact_and_total() {
        for (kind, want, message) in [
            (
                SharedPackageErrorKind::Bytes,
                SourceErrorKind::Bytes,
                "source input must be 1..=16MiB",
            ),
            (
                SharedPackageErrorKind::PackageDigest,
                SourceErrorKind::PackageDigest,
                "actual package digest differs from pinned source",
            ),
            (
                SharedPackageErrorKind::Policy,
                SourceErrorKind::PackageDigest,
                "actual package digest differs from pinned source",
            ),
            (
                SharedPackageErrorKind::PackageFormat,
                SourceErrorKind::PackageFormat,
                "pinned package format/checksum rejected",
            ),
        ] {
            assert_eq!(
                legacy_shared_error(SharedPackageError {
                    kind,
                    message: "shared message"
                }),
                SourceError {
                    kind: want,
                    message
                }
            );
        }
    }
    #[test]
    #[ignore = "requires explicit DAYZ_C20_SCRIPTS_PBO"]
    fn actual_member_reader_borrows_shared_window() {
        let bytes = std::fs::read(std::env::var_os("DAYZ_C20_SCRIPTS_PBO").unwrap()).unwrap();
        let pointer = bytes.as_ptr();
        let shared = SharedPinnedPackage::from_bytes(bytes, &[PACKAGE_SHA]).unwrap();
        let source = ReplaceKeySource::from_shared(shared.clone()).unwrap();
        assert!(source.shared_package().shares_storage_with(&shared));
        assert_eq!(source.bytes().as_ptr(), pointer.wrapping_add(421315));
        assert_eq!(
            source.bytes().as_ptr(),
            shared.package().stored_member_at(34).unwrap().as_ptr()
        );
        drop(shared);
        assert_eq!(source.bytes().len(), 25008);
    }
}

// Private compact values share legacy Value's width. Public legacy values and
// their projections remain closed to mission handles and mutable places.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CoreValue {
    Unit,
    Bool(bool),
    I32(i32),
    NullHive,
    Hive(u32),
    Game(u32),
    World(u32),
    Place(u32),
}
impl From<Value> for CoreValue {
    fn from(v: Value) -> Self {
        match v {
            Value::Unit => Self::Unit,
            Value::Bool(b) => Self::Bool(b),
            Value::I32(n) => Self::I32(n),
        }
    }
}
impl TryFrom<CoreValue> for Value {
    type Error = ();
    fn try_from(v: CoreValue) -> Result<Self, ()> {
        match v {
            CoreValue::Unit => Ok(Self::Unit),
            CoreValue::Bool(b) => Ok(Self::Bool(b)),
            CoreValue::I32(n) => Ok(Self::I32(n)),
            _ => Err(()),
        }
    }
}
impl From<CoreValue> for crate::mission_entry::MissionValue {
    fn from(v: CoreValue) -> Self {
        match v {
            CoreValue::Unit => Self::Unit,
            CoreValue::Bool(b) => Self::Bool(b),
            CoreValue::I32(n) => Self::I32(n),
            CoreValue::NullHive => Self::NullHive,
            CoreValue::Hive(n) => Self::Hive(n),
            CoreValue::Game(n) => Self::Game(n),
            CoreValue::World(n) => Self::World(n),
            CoreValue::Place(n) => Self::OutPlace(n),
        }
    }
}
