//! Source-bound array.RemoveItem preparation and public array projection.
pub use super::runtime::execute_remove_item;
use super::*;
const ARRAY_BODY: Range<usize> = 12694..12807;
const ARRAY_PROTOTYPES: [Range<usize>; 2] = [10006..10030, 11730..11773];
const ARRAY_SHA: [u8; 32] = [
    226, 172, 119, 235, 60, 90, 3, 19, 74, 139, 125, 248, 186, 88, 13, 239, 128, 78, 239, 57, 242,
    206, 238, 15, 4, 166, 61, 237, 64, 157, 41, 145,
];
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoveItemIdentity {
    pub definition_index: usize,
    pub body_span: Range<usize>,
    pub body_sha256: [u8; 32],
    pub prototype_spans: [Range<usize>; 2],
}
#[derive(Debug)]
pub struct RemoveItemProgram<'s> {
    source: &'s ReplaceKeySource,
    identity: RemoveItemIdentity,
    pub(super) core: Program,
}
impl RemoveItemProgram<'_> {
    pub fn source(&self) -> &ReplaceKeySource {
        self.source
    }
    pub fn identity(&self) -> &RemoveItemIdentity {
        &self.identity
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
    pub fn local_slot_count(&self) -> usize {
        self.core.locals
    }
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ArrayError {
    InvalidLimit,
    Entries,
    Allocation,
}
impl fmt::Display for ArrayError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "controlled array: {self:?}")
    }
}
impl std::error::Error for ArrayError {}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ControlledIntArray {
    pub(super) values: Vec<i32>,
    pub(super) limit: usize,
}
impl ControlledIntArray {
    pub fn try_from_values(values: Vec<i32>, max_entries: usize) -> Result<Self, ArrayError> {
        let limit = max_entries.min(MAX_ENTRIES);
        if limit == 0 {
            return Err(ArrayError::InvalidLimit);
        }
        if values.len() > limit {
            return Err(ArrayError::Entries);
        }
        let mut bounded = Vec::new();
        bounded
            .try_reserve_exact(values.len())
            .map_err(|_| ArrayError::Allocation)?;
        bounded.extend_from_slice(&values);
        Ok(Self {
            values: bounded,
            limit,
        })
    }
    pub fn values(&self) -> &[i32] {
        &self.values
    }
    pub fn entry_limit(&self) -> usize {
        self.limit
    }
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RemoveItemArgs {
    pub value: i32,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ArrayHostOperation {
    Find,
    RemoveOrdered,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ArraySourceRole {
    Block,
    LocalInit(usize),
    If,
    CompareGe,
    ArgumentValue,
    LocalRead(usize),
    DecimalI32(i32),
    ExprStmt,
    Call(ArrayHostOperation),
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ArrayTraceEvent {
    SourceVisit {
        role: ArraySourceRole,
        span: Range<usize>,
        depth: usize,
        step: usize,
    },
    HostCall {
        operation: ArrayHostOperation,
        args: [Value; 2],
        argc: usize,
        result: Option<Value>,
        span: Range<usize>,
        after_step: usize,
        call_depth: usize,
    },
    LocalStore {
        slot: usize,
        value: Value,
        span: Range<usize>,
        after_step: usize,
    },
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArrayExecutionReport {
    pub status: ExecutionStatus,
    pub return_value: Option<Value>,
    pub completion_span: Option<Range<usize>>,
    pub steps: usize,
    pub max_depth: usize,
    pub host_calls: usize,
    pub trace: Vec<ArrayTraceEvent>,
    pub committed: bool,
    pub peak_entries: usize,
    pub charged_bytes: usize,
    pub error: Option<ExecutionError>,
}
fn word<'a>(bytes: &'a [u8], r: &Range<usize>) -> &'a [u8] {
    bytes.get(r.clone()).unwrap_or_default()
}
fn plain(bytes: &[u8], t: &sig::TypeSyntax, w: &[u8]) -> bool {
    word(bytes, &t.name) == w && t.arguments.is_empty()
}
fn shape(
    bytes: &[u8],
    f: &sig::CallableSurface,
    result: &[u8],
    arg_type: &[u8],
    arg_name: &[u8],
    prefixes: &[&[u8]],
) -> bool {
    plain(bytes, &f.result, result)
        && f.tilde.is_none()
        && f.prefix_words.len() == prefixes.len()
        && f.prefix_words
            .iter()
            .zip(prefixes)
            .all(|(r, w)| word(bytes, r) == *w)
        && f.parameters.len() == 1
        && f.parameters.iter().all(|p| {
            plain(bytes, &p.type_syntax, arg_type)
                && word(bytes, &p.name) == arg_name
                && p.prefix_word.is_none()
                && p.empty_array_suffix.is_none()
                && p.default_atom.is_none()
        })
}
fn verify(report: &sig::SignatureReport<'_>) -> Result<(), PrepareError> {
    let bytes = report.source().bytes();
    let mut index = 0;
    for d in report.declarations() {
        match d {
            sig::DeclarationSurface::Function(f) => {
                if matches!(f.ending, sig::Ending::Definition { .. }) {
                    if index == 8 {
                        return Err(prep(
                            PrepareErrorKind::Identity,
                            f.full.clone(),
                            "array method selection is global function",
                        ));
                    }
                    index += 1;
                }
            }
            sig::DeclarationSurface::Class(c) => {
                for member in &c.members {
                    if let sig::MemberSurface::Callable(f) = member
                        && let sig::Ending::Definition { body } = &f.ending
                    {
                        if index == 8 {
                            if word(bytes, &c.name) != b"array"
                                || c.base.is_some()
                                || c.generic_parameters.len() != 1
                                || word(bytes, &c.generic_parameters[0]) != b"T"
                                || word(bytes, &f.name) != b"RemoveItem"
                                || *body != ARRAY_BODY
                                || !shape(bytes, f, b"void", b"T", b"value", &[])
                            {
                                return Err(prep(
                                    PrepareErrorKind::Identity,
                                    f.full.clone(),
                                    "array function identity differs",
                                ));
                            }
                            for (i, (name, result, typ, param, prefixes)) in [
                                (
                                    b"Find".as_slice(),
                                    b"int".as_slice(),
                                    b"T".as_slice(),
                                    b"value".as_slice(),
                                    &[b"proto".as_slice()][..],
                                ),
                                (
                                    b"RemoveOrdered".as_slice(),
                                    b"void".as_slice(),
                                    b"int".as_slice(),
                                    b"index".as_slice(),
                                    &[b"proto".as_slice(), b"native".as_slice()][..],
                                ),
                            ]
                            .into_iter()
                            .enumerate()
                            {
                                let mut matches = c.members.iter().filter_map(|m| match m {
                                    sig::MemberSurface::Callable(p)
                                        if word(bytes, &p.name) == name =>
                                    {
                                        Some(p)
                                    }
                                    _ => None,
                                });
                                let first = matches.next();
                                if matches.next().is_some()
                                    || first.is_none_or(|p| {
                                        p.full != ARRAY_PROTOTYPES[i]
                                            || !matches!(p.ending, sig::Ending::Prototype { .. })
                                            || !shape(bytes, p, result, typ, param, prefixes)
                                    })
                                {
                                    return Err(prep(
                                        PrepareErrorKind::Identity,
                                        ARRAY_PROTOTYPES[i].clone(),
                                        "array prototype identity differs",
                                    ));
                                }
                            }
                            return Ok(());
                        }
                        index += 1;
                    }
                }
            }
            _ => {}
        }
    }
    Err(prep(
        PrepareErrorKind::Selection,
        ARRAY_BODY,
        "array definition8 absent",
    ))
}
pub fn prepare_remove_item(
    source: &ReplaceKeySource,
    limits: PrepareLimits,
) -> Result<RemoveItemProgram<'_>, PrepareError> {
    let limits = PrepareLimits {
        max_nodes: limits.max_nodes.min(4096),
        max_depth: limits.max_depth.min(128),
    };
    if limits.max_nodes == 0 {
        return Err(prep(
            PrepareErrorKind::LimitNodes,
            ARRAY_BODY,
            "zero preparation node limit",
        ));
    }
    if limits.max_depth == 0 {
        return Err(prep(
            PrepareErrorKind::LimitDepth,
            ARRAY_BODY,
            "zero preparation depth limit",
        ));
    }
    let bytes = source.bytes();
    let hash: [u8; 32] = Sha256::digest(
        bytes
            .get(ARRAY_BODY)
            .ok_or_else(|| prep(PrepareErrorKind::Identity, ARRAY_BODY, "array body missing"))?,
    )
    .into();
    if hash != ARRAY_SHA
        || bytes.get(ARRAY_PROTOTYPES[0].clone()) != Some(b"proto int Find(T value);".as_slice())
        || bytes.get(ARRAY_PROTOTYPES[1].clone())
            != Some(b"proto native void RemoveOrdered(int index);".as_slice())
    {
        return Err(prep(
            PrepareErrorKind::Identity,
            ARRAY_BODY,
            "array source pins differ",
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
            ARRAY_BODY,
            "source member unavailable",
        )
    })?;
    let report = sig::parse_signature_declarations(member, declarations::Limits::default());
    if !report.is_success() {
        return Err(prep(
            PrepareErrorKind::SourceSurface,
            ARRAY_BODY,
            "source surface not parsed",
        ));
    }
    verify(&report)?;
    let parsed = ast::parse_conditional_definition_body(
        &report,
        8,
        BodyLimits {
            max_nodes: 4096,
            max_depth: 128,
            ..BodyLimits::default()
        },
    );
    if !parsed.is_success() || parsed.body_span() != Some(&ARRAY_BODY) {
        return Err(prep(
            PrepareErrorKind::Selection,
            ARRAY_BODY,
            "actual array AST unavailable",
        ));
    }
    let body = parsed.body().ok_or_else(|| {
        prep(
            PrepareErrorKind::Selection,
            ARRAY_BODY,
            "missing actual array body",
        )
    })?;
    let core = lowering::lower_array(bytes, body, limits, parsed.node_count())?;
    if core.nodes.len() != 12 || core.depth != 6 || core.locals != 1 {
        return Err(prep(
            PrepareErrorKind::Identity,
            ARRAY_BODY,
            "array AST/frame pins differ",
        ));
    }
    Ok(RemoveItemProgram {
        source,
        identity: RemoveItemIdentity {
            definition_index: 8,
            body_span: ARRAY_BODY,
            body_sha256: hash,
            prototype_spans: ARRAY_PROTOTYPES,
        },
        core,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn array_discards_excess_input_capacity() {
        let mut v = Vec::with_capacity(100000);
        v.extend([2, 1, 2]);
        let a = ControlledIntArray::try_from_values(v, usize::MAX).unwrap();
        assert_eq!(a.values.capacity(), 3);
        assert_eq!(a.values(), &[2, 1, 2]);
        assert_eq!(a.entry_limit(), 4096);
    }
}
