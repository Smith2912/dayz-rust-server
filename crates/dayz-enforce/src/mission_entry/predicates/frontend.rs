//! Closed source scopes and class linking; no expected owner/result data input.
use super::*;
use crate::{
    Kind, Token,
    script_slice::{Domain, Node, Role, Type},
};
use sha2::{Digest, Sha256};
use std::ops::Range;
const SCOPE_NESTING: usize = 256;
const MISSION_SHA: [u8; 32] = [
    115, 101, 143, 202, 69, 173, 225, 197, 77, 126, 231, 41, 179, 31, 120, 243, 194, 123, 70, 40,
    47, 253, 61, 80, 61, 16, 181, 36, 184, 162, 10, 251,
];
const PACKAGE_SHA: [u8; 32] = [
    255, 10, 215, 238, 82, 151, 199, 93, 167, 67, 100, 86, 154, 131, 11, 192, 34, 51, 21, 192, 19,
    21, 121, 160, 193, 26, 120, 117, 214, 76, 178, 226,
];
const MEMBERS: [(usize, &str, usize, usize, [u8; 32]); 4] = [
    (
        243,
        "3_Game\\gameplay.c",
        1503454,
        44446,
        [
            156, 64, 108, 48, 21, 161, 65, 197, 103, 233, 67, 144, 139, 31, 76, 198, 179, 195, 155,
            32, 133, 76, 55, 77, 62, 130, 38, 187, 206, 170, 63, 39,
        ],
    ),
    (
        628,
        "4_World\\Classes\\MissionBaseWorld.c",
        3884091,
        121,
        [
            190, 92, 68, 136, 20, 33, 235, 176, 118, 133, 254, 90, 19, 193, 67, 26, 46, 202, 219,
            219, 106, 8, 255, 221, 130, 235, 240, 156, 154, 80, 213, 104,
        ],
    ),
    (
        3043,
        "5_Mission\\mission\\missionBase.c",
        14032607,
        12831,
        [
            193, 161, 129, 212, 172, 224, 14, 1, 143, 233, 38, 241, 35, 138, 161, 36, 157, 60, 75,
            117, 218, 145, 1, 8, 73, 228, 51, 80, 202, 44, 44, 65,
        ],
    ),
    (
        3046,
        "5_Mission\\mission\\missionServer.c",
        14098413,
        30674,
        [
            140, 108, 55, 202, 100, 28, 160, 217, 18, 145, 134, 101, 160, 218, 88, 13, 124, 33, 16,
            181, 79, 223, 2, 35, 230, 242, 9, 125, 171, 142, 43, 88,
        ],
    ),
];
#[derive(Clone, Copy)]
struct Unit<'a> {
    origin: MissionOrigin,
    bytes: &'a [u8],
}
fn error(
    kind: MissionPrepareErrorKind,
    origin: MissionOrigin,
    range: Range<usize>,
    message: &'static str,
) -> MissionPrepareError {
    MissionPrepareError {
        kind,
        span: Some(MissionSpan::new(origin, range)),
        message,
    }
}
struct Build {
    limits: PredicatePrepareLimits,
    classes: Vec<PredicateClassBinding>,
    methods: Vec<PredicateMethodBinding>,
    nodes: Vec<Node>,
    edges: Vec<usize>,
    peak: usize,
}
impl Build {
    fn charge(&mut self, extra: usize, span: MissionSpan) -> Result<(), MissionPrepareError> {
        let bytes = size_of::<MissionPredicateProgram<'_>>()
            .checked_add(
                self.classes
                    .capacity()
                    .checked_mul(size_of::<PredicateClassBinding>())
                    .ok_or_else(|| {
                        error(
                            MissionPrepareErrorKind::Memory,
                            span.origin,
                            span.range.clone(),
                            "class bytes overflow",
                        )
                    })?,
            )
            .and_then(|n| {
                n.checked_add(
                    self.methods
                        .capacity()
                        .checked_mul(size_of::<PredicateMethodBinding>())?,
                )
            })
            .and_then(|n| n.checked_add(self.nodes.capacity().checked_mul(size_of::<Node>())?))
            .and_then(|n| n.checked_add(self.edges.capacity().checked_mul(size_of::<usize>())?))
            .and_then(|n| n.checked_add(extra))
            .ok_or_else(|| {
                error(
                    MissionPrepareErrorKind::Memory,
                    span.origin,
                    span.range.clone(),
                    "predicate preparation bytes overflow",
                )
            })?;
        if bytes > self.limits.max_memory_bytes {
            return Err(error(
                MissionPrepareErrorKind::Memory,
                span.origin,
                span.range,
                "predicate preparation capacity limit",
            ));
        }
        self.peak = self.peak.max(bytes);
        Ok(())
    }
    fn add_class(&mut self, class: PredicateClassBinding) -> Result<(), MissionPrepareError> {
        let span = class.header.clone();
        if self.classes.iter().any(|c| c.class == class.class) {
            return Err(error(
                MissionPrepareErrorKind::Name,
                span.origin,
                span.range,
                "duplicate selected class",
            ));
        }
        if self.classes.len() >= 5 {
            return Err(error(
                MissionPrepareErrorKind::Name,
                span.origin,
                span.range,
                "class hard cap",
            ));
        }
        self.charge(size_of::<PredicateClassBinding>(), span.clone())?;
        self.classes.try_reserve_exact(1).map_err(|_| {
            error(
                MissionPrepareErrorKind::Allocation,
                span.origin,
                span.range.clone(),
                "class allocation",
            )
        })?;
        self.charge(0, span)?;
        self.classes.push(class);
        Ok(())
    }
    fn add_method(
        &mut self,
        mut method: PredicateMethodBinding,
        literal: bool,
        literal_span: Range<usize>,
    ) -> Result<(), MissionPrepareError> {
        let span = method.body.clone();
        if self
            .methods
            .iter()
            .any(|m| m.owner == method.owner && m.predicate == method.predicate)
        {
            return Err(error(
                MissionPrepareErrorKind::Name,
                span.origin,
                span.range,
                "ambiguous selected method",
            ));
        }
        if self.methods.len() >= 10 {
            return Err(error(
                MissionPrepareErrorKind::Functions,
                span.origin,
                span.range,
                "method hard cap",
            ));
        }
        if self
            .nodes
            .len()
            .checked_add(3)
            .is_none_or(|n| n > self.limits.max_nodes)
        {
            return Err(error(
                MissionPrepareErrorKind::Nodes,
                span.origin,
                span.range,
                "predicate source node limit",
            ));
        }
        if self.limits.max_depth < 3 {
            return Err(error(
                MissionPrepareErrorKind::Depth,
                span.origin,
                span.range,
                "predicate AST depth limit",
            ));
        }
        self.charge(
            size_of::<PredicateMethodBinding>() + 3 * size_of::<Node>() + 2 * size_of::<usize>(),
            span.clone(),
        )?;
        self.methods.try_reserve_exact(1).map_err(|_| {
            error(
                MissionPrepareErrorKind::Allocation,
                span.origin,
                span.range.clone(),
                "method allocation",
            )
        })?;
        self.nodes.try_reserve_exact(3).map_err(|_| {
            error(
                MissionPrepareErrorKind::Allocation,
                span.origin,
                span.range.clone(),
                "predicate node allocation",
            )
        })?;
        self.edges.try_reserve_exact(2).map_err(|_| {
            error(
                MissionPrepareErrorKind::Allocation,
                span.origin,
                span.range.clone(),
                "predicate edge allocation",
            )
        })?;
        self.charge(0, span.clone())?;
        let root = self.nodes.len();
        let edge = self.edges.len();
        method.root = root;
        self.edges.extend_from_slice(&[root + 1, root + 2]);
        self.nodes.push(Node {
            role: Role::Block,
            span: span.range.clone(),
            children: edge..edge + 1,
            ty: Type::Unit,
        });
        self.nodes.push(Node {
            role: Role::Return,
            span: method.return_span.range.clone(),
            children: edge + 1..edge + 2,
            ty: Type::Bool,
        });
        self.nodes.push(Node {
            role: Role::Boolean(literal),
            span: literal_span,
            children: edge + 2..edge + 2,
            ty: Type::Bool,
        });
        self.methods.push(method);
        Ok(())
    }
    fn link(&self) -> Result<(), MissionPrepareError> {
        for class in MissionClass::ALL {
            let def = self
                .classes
                .iter()
                .find(|c| c.class == class)
                .ok_or_else(|| {
                    error(
                        MissionPrepareErrorKind::Name,
                        MissionOrigin::MissionFile,
                        0..0,
                        "missing selected class",
                    )
                })?;
            if (class == MissionClass::Mission) != def.parent.is_none() {
                return Err(error(
                    MissionPrepareErrorKind::Name,
                    def.header.origin,
                    def.header.range.clone(),
                    "selected hierarchy must end at Mission",
                ));
            }
            let mut seen = [MissionClass::Mission; 5];
            let mut current = Some(class);
            let mut count = 0;
            while let Some(c) = current {
                if count >= 5 || seen[..count].contains(&c) {
                    return Err(error(
                        MissionPrepareErrorKind::Name,
                        def.header.origin,
                        def.header.range.clone(),
                        "selected hierarchy cycle",
                    ));
                }
                seen[count] = c;
                count += 1;
                current = self
                    .classes
                    .iter()
                    .find(|d| d.class == c)
                    .ok_or_else(|| {
                        error(
                            MissionPrepareErrorKind::Name,
                            def.header.origin,
                            def.header.range.clone(),
                            "unresolved selected base",
                        )
                    })?
                    .parent;
            }
        }
        for predicate in [MissionPredicate::IsServer, MissionPredicate::IsPaused] {
            if !self
                .methods
                .iter()
                .any(|m| m.owner == MissionClass::Mission && m.predicate == predicate)
            {
                return Err(error(
                    MissionPrepareErrorKind::Name,
                    MissionOrigin::PackageMember(243),
                    0..0,
                    "root predicate declaration missing",
                ));
            }
        }
        for method in &self.methods {
            let class = self
                .classes
                .iter()
                .find(|c| c.class == method.owner)
                .ok_or_else(|| {
                    error(
                        MissionPrepareErrorKind::Name,
                        method.callable.origin,
                        method.callable.range.clone(),
                        "method owner missing",
                    )
                })?;
            let mut parent = class.parent;
            let mut inherited = false;
            for _ in 0..5 {
                let Some(c) = parent else { break };
                if self
                    .methods
                    .iter()
                    .any(|m| m.owner == c && m.predicate == method.predicate)
                {
                    inherited = true;
                    break;
                }
                parent = self
                    .classes
                    .iter()
                    .find(|d| d.class == c)
                    .and_then(|d| d.parent);
            }
            if method.override_declared != inherited {
                return Err(error(
                    MissionPrepareErrorKind::Signature,
                    method.callable.origin,
                    method.callable.range.clone(),
                    "override requires matching inherited bool signature",
                ));
            }
        }
        Ok(())
    }
}
struct Scan<'a> {
    unit: Unit<'a>,
    tokens: Vec<Token>,
}
impl<'a> Scan<'a> {
    fn new(unit: Unit<'a>) -> Result<Self, MissionPrepareError> {
        let mut tokens = crate::tokenize(unit.bytes).map_err(|_| {
            error(
                MissionPrepareErrorKind::SourceSurface,
                unit.origin,
                0..unit.bytes.len(),
                "predicate source tokenization",
            )
        })?;
        tokens.retain(|t| {
            !matches!(
                t.kind,
                Kind::Space | Kind::Newline | Kind::LineComment | Kind::BlockComment | Kind::Bom
            )
        });
        Ok(Self { unit, tokens })
    }
    fn word(&self, i: usize) -> &[u8] {
        self.tokens
            .get(i)
            .and_then(|t| self.unit.bytes.get(t.span.clone()))
            .unwrap_or_default()
    }
    fn span(&self, i: usize) -> Range<usize> {
        self.tokens
            .get(i)
            .map_or(self.unit.bytes.len()..self.unit.bytes.len(), |t| {
                t.span.clone()
            })
    }
    fn fail(
        &self,
        kind: MissionPrepareErrorKind,
        i: usize,
        message: &'static str,
    ) -> MissionPrepareError {
        error(kind, self.unit.origin, self.span(i), message)
    }
    fn directive(&self, i: usize, depth: &mut usize) -> Result<(), MissionPrepareError> {
        let bytes = self.word(i);
        let word = bytes
            .strip_prefix(b"#")
            .unwrap_or(bytes)
            .trim_ascii_start()
            .split(|b| b.is_ascii_whitespace())
            .next()
            .unwrap_or_default();
        if matches!(word, b"define" | b"undef")
            && bytes
                .split(|b| !b.is_ascii_alphanumeric() && *b != b'_')
                .any(|word| {
                    MissionClass::from_word(word).is_some()
                        || MissionPredicate::from_word(word).is_some()
                })
        {
            return Err(self.fail(
                MissionPrepareErrorKind::Unsupported,
                i,
                "directive changes selected binding",
            ));
        }
        match word {
            b"if" | b"ifdef" | b"ifndef" => {
                *depth += 1;
                if *depth > SCOPE_NESTING {
                    return Err(self.fail(
                        MissionPrepareErrorKind::Depth,
                        i,
                        "source conditional nesting guard",
                    ));
                }
            }
            b"endif" => {
                if *depth == 0 {
                    return Err(self.fail(
                        MissionPrepareErrorKind::Malformed,
                        i,
                        "unmatched source endif",
                    ));
                }
                *depth -= 1
            }
            b"else" | b"elif" if *depth == 0 => {
                return Err(self.fail(
                    MissionPrepareErrorKind::Malformed,
                    i,
                    "unmatched conditional branch",
                ));
            }
            _ => {}
        }
        Ok(())
    }
    fn close(&self, open: usize) -> Result<usize, MissionPrepareError> {
        let mut depth = 0;
        for i in open..self.tokens.len() {
            match self.word(i) {
                b"{" => {
                    depth += 1;
                    if depth > SCOPE_NESTING {
                        return Err(self.fail(
                            MissionPrepareErrorKind::Depth,
                            i,
                            "fixed source scope nesting guard",
                        ));
                    }
                }
                b"}" => {
                    if depth == 0 {
                        return Err(self.fail(
                            MissionPrepareErrorKind::Malformed,
                            i,
                            "unmatched source brace",
                        ));
                    }
                    depth -= 1;
                    if depth == 0 {
                        return Ok(i);
                    }
                }
                _ => {}
            }
        }
        Err(self.fail(
            MissionPrepareErrorKind::Malformed,
            open,
            "unclosed source scope",
        ))
    }
    fn scan(&self, b: &mut Build) -> Result<(), MissionPrepareError> {
        let mut i = 0;
        let mut conditional = 0;
        while i < self.tokens.len() {
            if self.tokens[i].kind == Kind::Directive {
                self.directive(i, &mut conditional)?;
                i += 1;
                continue;
            }
            if self.word(i) == b"{" {
                i = self.close(i)? + 1;
                continue;
            }
            if self.word(i) != b"class" {
                i += 1;
                continue;
            }
            let start = i;
            let class = MissionClass::from_word(self.word(i + 1));
            i += 2;
            let open = (i..self.tokens.len())
                .find(|&p| matches!(self.word(p), b"{" | b";"))
                .ok_or_else(|| {
                    self.fail(
                        MissionPrepareErrorKind::Malformed,
                        start,
                        "class delimiter missing",
                    )
                })?;
            if self.word(open) == b";" {
                if class.is_some() {
                    return Err(self.fail(
                        MissionPrepareErrorKind::Unsupported,
                        start,
                        "selected forward class declaration",
                    ));
                }
                i = open + 1;
                continue;
            }
            let end = self.close(open)?;
            if let Some(class) = class {
                if conditional != 0 {
                    return Err(self.fail(
                        MissionPrepareErrorKind::Unsupported,
                        start,
                        "selected class under conditional directive",
                    ));
                }
                let parent = if i == open {
                    None
                } else {
                    if i + 2 != open || !matches!(self.word(i), b"extends" | b":") {
                        return Err(self.fail(
                            MissionPrepareErrorKind::Signature,
                            i,
                            "selected class header shape",
                        ));
                    }
                    Some(MissionClass::from_word(self.word(i + 1)).ok_or_else(|| {
                        self.fail(
                            MissionPrepareErrorKind::Name,
                            i + 1,
                            "unknown selected base",
                        )
                    })?)
                };
                let header = MissionSpan::new(
                    self.unit.origin,
                    self.span(start).start..self.span(open - 1).end,
                );
                b.add_class(PredicateClassBinding {
                    class,
                    parent,
                    header,
                    scope: MissionSpan::new(
                        self.unit.origin,
                        self.span(start).start..self.span(end).end,
                    ),
                })?;
                self.members(b, class, open + 1, end)?;
            }
            i = end + 1;
        }
        if conditional != 0 {
            return Err(self.fail(
                MissionPrepareErrorKind::Malformed,
                self.tokens.len(),
                "unterminated source conditional",
            ));
        }
        Ok(())
    }
    fn members(
        &self,
        b: &mut Build,
        owner: MissionClass,
        mut start: usize,
        end: usize,
    ) -> Result<(), MissionPrepareError> {
        let mut i = start;
        let mut conditional = 0;
        while i < end {
            if self.tokens[i].kind == Kind::Directive {
                self.directive(i, &mut conditional)?;
                i += 1;
                start = i;
                continue;
            }
            if self.word(i) != b"{" && self.word(i) != b";" {
                i += 1;
                continue;
            }
            let candidate = (start..i).find_map(|p| {
                if self.tokens[p].kind == Kind::Identifier
                    && self.word(p + 1) == b"("
                    && !(start..p).any(|q| self.word(q) == b"=")
                {
                    MissionPredicate::from_word(self.word(p)).map(|m| (p, m))
                } else {
                    None
                }
            });
            let close = if self.word(i) == b"{" {
                Some(self.close(i)?)
            } else {
                None
            };
            if let Some((name, predicate)) = candidate {
                if conditional != 0 {
                    return Err(self.fail(
                        MissionPrepareErrorKind::Unsupported,
                        name,
                        "selected method under conditional directive",
                    ));
                }
                let override_declared = self.word(start) == b"override";
                let signature = start + usize::from(override_declared);
                if signature + 4 != i
                    || self.word(signature) != b"bool"
                    || signature + 1 != name
                    || self.word(name + 1) != b"("
                    || self.word(name + 2) != b")"
                {
                    return Err(self.fail(
                        MissionPrepareErrorKind::Signature,
                        start,
                        "selected bool zero-argument method signature",
                    ));
                }
                let close = close.ok_or_else(|| {
                    self.fail(
                        MissionPrepareErrorKind::Unsupported,
                        i,
                        "selected prototype has no executable body",
                    )
                })?;
                // This explicit pure-body profile has real Block/Return/Bool nodes. Any
                // field/this/argument/call/operator or unused invalid body is rejected.
                if close != i + 4
                    || self.word(i + 1) != b"return"
                    || !matches!(self.word(i + 2), b"true" | b"false")
                    || self.word(i + 3) != b";"
                {
                    return Err(self.fail(
                        MissionPrepareErrorKind::Unsupported,
                        i,
                        "selected body must return actual bool literal",
                    ));
                }
                let literal = self.word(i + 2) == b"true";
                b.add_method(
                    PredicateMethodBinding {
                        owner,
                        predicate,
                        callable: MissionSpan::new(
                            self.unit.origin,
                            self.span(start).start..self.span(close).end,
                        ),
                        body: MissionSpan::new(
                            self.unit.origin,
                            self.span(i).start..self.span(close).end,
                        ),
                        return_span: MissionSpan::new(
                            self.unit.origin,
                            self.span(i + 1).start..self.span(i + 3).end,
                        ),
                        override_declared,
                        root: 0,
                    },
                    literal,
                    self.span(i + 2),
                )?;
            }
            i = close.map_or(i + 1, |c| c + 1);
            start = i;
        }
        if conditional != 0 {
            return Err(self.fail(
                MissionPrepareErrorKind::Malformed,
                end,
                "unterminated class conditional",
            ));
        }
        Ok(())
    }
}
fn lower(units: &[Unit<'_>], limits: PredicatePrepareLimits) -> Result<Build, MissionPrepareError> {
    let limits = limits.bounded();
    for (n, k) in [
        (limits.max_nodes, MissionPrepareErrorKind::Nodes),
        (limits.max_depth, MissionPrepareErrorKind::Depth),
        (limits.max_memory_bytes, MissionPrepareErrorKind::Memory),
    ] {
        if n == 0 {
            return Err(error(
                k,
                MissionOrigin::MissionFile,
                0..0,
                "zero predicate prepare limit",
            ));
        }
    }
    let mut b = Build {
        limits,
        classes: Vec::new(),
        methods: Vec::new(),
        nodes: Vec::new(),
        edges: Vec::new(),
        peak: 0,
    };
    b.charge(0, MissionSpan::new(MissionOrigin::MissionFile, 0..0))?;
    for &unit in units {
        Scan::new(unit)?.scan(&mut b)?;
    }
    b.link()?;
    Ok(b)
}
fn verified_member<'a>(
    package: &'a dayz_pbo::Package,
    m: &MissionMemberIdentity,
) -> Result<&'a [u8], MissionPrepareError> {
    let e = package.archive().entries.get(m.index).ok_or_else(|| {
        error(
            MissionPrepareErrorKind::Identity,
            MissionOrigin::PackageMember(m.index),
            0..0,
            "predicate member missing",
        )
    })?;
    let raw = package.stored_member_at(m.index).map_err(|_| {
        error(
            MissionPrepareErrorKind::Identity,
            MissionOrigin::PackageMember(m.index),
            0..0,
            "predicate member unavailable",
        )
    })?;
    if e.name != m.name
        || e.file_offset != m.package_span.start
        || raw.len() != m.package_span.len()
        || e.method != 0
        || e.original_size != 0
        || <[u8; 32]>::from(Sha256::digest(raw)) != m.sha256
    {
        return Err(error(
            MissionPrepareErrorKind::Identity,
            MissionOrigin::PackageMember(m.index),
            0..raw.len(),
            "predicate member pin differs",
        ));
    }
    Ok(raw)
}
pub(super) fn prepare(
    source: &MissionMainSource,
    limits: PredicatePrepareLimits,
) -> Result<MissionPredicateProgram<'_>, MissionPrepareError> {
    if source.shared_package().actual_sha256() != PACKAGE_SHA
        || <[u8; 32]>::from(Sha256::digest(&source.bytes)) != MISSION_SHA
    {
        return Err(error(
            MissionPrepareErrorKind::Identity,
            MissionOrigin::MissionFile,
            0..source.bytes.len(),
            "predicate original source identity",
        ));
    }
    let members = MEMBERS.map(|(index, name, offset, len, sha256)| MissionMemberIdentity {
        index,
        name,
        package_span: offset..offset + len,
        sha256,
    });
    let package = source.shared_package().package();
    let mut windows = [&[][..]; 4];
    for (i, m) in members.iter().enumerate() {
        let raw = verified_member(package, m)?;
        windows[i] = raw;
    }
    let units = [
        Unit {
            origin: MissionOrigin::PackageMember(members[0].index),
            bytes: windows[0],
        },
        Unit {
            origin: MissionOrigin::PackageMember(members[1].index),
            bytes: windows[1],
        },
        Unit {
            origin: MissionOrigin::PackageMember(members[2].index),
            bytes: windows[2],
        },
        Unit {
            origin: MissionOrigin::PackageMember(members[3].index),
            bytes: windows[3],
        },
        Unit {
            origin: MissionOrigin::MissionFile,
            bytes: &source.bytes,
        },
    ];
    let b = lower(&units, limits)?;
    Ok(MissionPredicateProgram {
        source,
        core: Program {
            nodes: b.nodes,
            edges: b.edges,
            depth: 3,
            charged: b.peak,
            domain: Domain::Predicate,
            locals: 0,
            span: 0..0,
        },
        classes: b.classes,
        methods: b.methods,
        members,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    const BASE: &str = "class Mission { bool IsServer(){return false;} bool IsPaused(){return false;} } class MissionBaseWorld extends Mission {} class MissionBase extends MissionBaseWorld {} class MissionServer extends MissionBase { override bool IsServer(){return true;} } class CustomMission:MissionServer {}";
    fn parse(text: &str, limits: PredicatePrepareLimits) -> Result<Build, MissionPrepareError> {
        lower(
            &[Unit {
                origin: MissionOrigin::MissionFile,
                bytes: text.as_bytes(),
            }],
            limits,
        )
    }
    fn result(text: &str) -> (MissionClass, Vec<MissionClass>, bool) {
        let b = parse(text, PredicatePrepareLimits::default()).unwrap();
        let (idx, chain, hops) = resolve(
            &b.classes,
            &b.methods,
            MissionClass::CustomMission,
            MissionPredicate::IsServer,
            5,
        )
        .unwrap();
        let method = &b.methods[idx];
        let (owner, root, origin) = (method.owner, method.root, method.body.origin);
        let core = Program {
            nodes: b.nodes,
            edges: b.edges,
            depth: 3,
            charged: b.peak,
            domain: Domain::Predicate,
            locals: 0,
            span: 0..0,
        };
        let (value, trace) =
            crate::script_slice::runtime::execute_c25_private_predicate(&core, root, origin);
        assert_eq!(trace.len(), 3);
        assert_eq!(trace[2].role, PredicateSourceRole::Boolean(value.unwrap()));
        (owner, chain[..hops].to_vec(), value.unwrap())
    }
    #[test]
    fn changed_private_name_parent_and_literal_drive_real_binding_and_same_evaluator() {
        assert_eq!(
            result(BASE),
            (
                MissionClass::MissionServer,
                vec![MissionClass::CustomMission, MissionClass::MissionServer],
                true
            )
        );
        let name = BASE.replace(
            "override bool IsServer(){return true;}",
            "bool Other(){return true;}",
        );
        assert_eq!(result(&name).0, MissionClass::Mission);
        assert!(!result(&name).2);
        let parent = BASE.replace("CustomMission:MissionServer", "CustomMission:MissionBase");
        assert_eq!(result(&parent).0, MissionClass::Mission);
        assert!(!result(&parent).2);
        let literal = BASE.replace("return true;", "return false;");
        assert_eq!(result(&literal).0, MissionClass::MissionServer);
        assert!(!result(&literal).2);
    }
    #[test]
    fn source_scope_ignores_strings_comments_and_nested_bodies_and_preparation_depth_is_ast_only() {
        let noise = "bool dummy = IsServer(); void Noise(){ string text=\"bool IsServer(){return true;}\"; /* bool IsPaused(){return true;} */ if(true){if(true){if(true){}}} }";
        let text = BASE.replace(
            "class CustomMission:MissionServer {}",
            &format!("class CustomMission:MissionServer {{{noise}}}"),
        );
        let b = parse(
            &text,
            PredicatePrepareLimits {
                max_depth: 3,
                ..PredicatePrepareLimits::default()
            },
        )
        .unwrap();
        assert_eq!(b.nodes.len(), 9);
        assert_eq!(b.methods.len(), 3);
        assert!(result(&text).2);
    }
    #[test]
    fn malformed_ambiguous_unknown_cycles_overrides_and_dead_body_fail_before_program() {
        let cases=[
   (BASE.replace("class MissionBaseWorld extends Mission","class MissionBaseWorld extends Missing"),MissionPrepareErrorKind::Name),
   (BASE.replace("MissionBaseWorld extends Mission","MissionBaseWorld extends MissionBase"),MissionPrepareErrorKind::Name),
   (format!("{BASE} class Mission {{}}"),MissionPrepareErrorKind::Name),
   (format!("class Mission; {BASE}"),MissionPrepareErrorKind::Unsupported),
   (format!("#define IsServer Other\n{BASE}"),MissionPrepareErrorKind::Unsupported),
   (BASE.replace("override bool IsServer(){return true;}","override bool IsServer(){return true;} override bool IsServer(){return false;}"),MissionPrepareErrorKind::Name),
   (BASE.replace("override bool IsServer()","bool IsServer()"),MissionPrepareErrorKind::Signature),
   (BASE.replace("override bool IsServer()","override int IsServer()"),MissionPrepareErrorKind::Signature),
   (BASE.replace("override bool IsServer()","override bool IsServer(int arg)"),MissionPrepareErrorKind::Signature),
   (BASE.replace("bool IsPaused(){return false;}","override bool IsPaused(){return false;}"),MissionPrepareErrorKind::Signature),
   (BASE.replace("bool IsPaused(){return false;}","bool IsPaused(){Danger();return false;}"),MissionPrepareErrorKind::Unsupported),
   (BASE.replace("bool IsPaused(){return false;}","bool IsPaused();"),MissionPrepareErrorKind::Unsupported),
   (BASE.replace("bool IsPaused(){return false;}","bool IsPaused(){return unknown;}"),MissionPrepareErrorKind::Unsupported),
   (BASE.replace("bool IsPaused(){return false;}","bool IsPaused(){if(false){Danger();}return false;}"),MissionPrepareErrorKind::Unsupported),
   (BASE.replace("class CustomMission:MissionServer {}","\n#ifdef SERVER\nclass CustomMission:MissionServer {}\n#endif\n"),MissionPrepareErrorKind::Unsupported),
   (BASE.replace("override bool IsServer(){return true;}","\n#ifdef SERVER\noverride bool IsServer(){return true;}\n#endif\n"),MissionPrepareErrorKind::Unsupported),
  ];
        for (text, kind) in cases {
            let error = match parse(&text, PredicatePrepareLimits::default()) {
                Err(e) => e,
                Ok(_) => panic!("incorrectly prepared {text}"),
            };
            assert_eq!(error.kind, kind, "{text}: {error:?}");
            assert!(error.span.is_some());
        }
    }
}

#[cfg(test)]
mod identity_tests {
    use super::*;
    #[test]
    #[ignore = "requires explicit DAYZ_C25_MISSION_INIT and DAYZ_C25_SCRIPTS_PBO"]
    fn four_new_member_pin_guards_reject_wrong_identity_and_retain_the_window() {
        let bytes = std::fs::read(std::env::var_os("DAYZ_C25_SCRIPTS_PBO").unwrap()).unwrap();
        let pointer = bytes.as_ptr();
        let shared = dayz_pbo::SharedPinnedPackage::from_bytes(bytes, &[PACKAGE_SHA]).unwrap();
        for (index, name, offset, len, sha256) in MEMBERS {
            let m = MissionMemberIdentity {
                index,
                name,
                package_span: offset..offset + len,
                sha256,
            };
            let raw = verified_member(shared.package(), &m).unwrap();
            assert_eq!(raw.as_ptr(), pointer.wrapping_add(offset));
            let mut wrong = m.clone();
            wrong.sha256[0] ^= 1;
            assert_eq!(
                verified_member(shared.package(), &wrong).unwrap_err().kind,
                MissionPrepareErrorKind::Identity
            );
            let mut wrong = m.clone();
            wrong.index = usize::MAX;
            assert_eq!(
                verified_member(shared.package(), &wrong).unwrap_err().kind,
                MissionPrepareErrorKind::Identity
            );
            let mut wrong = m.clone();
            wrong.package_span.start += 1;
            assert_eq!(
                verified_member(shared.package(), &wrong).unwrap_err().kind,
                MissionPrepareErrorKind::Identity
            );
        }
        let mission = std::fs::read(std::env::var_os("DAYZ_C25_MISSION_INIT").unwrap()).unwrap();
        let mut source = MissionMainSource::from_shared(mission, shared).unwrap();
        source.bytes[0] ^= 1;
        assert_eq!(
            prepare(&source, PredicatePrepareLimits::default())
                .unwrap_err()
                .kind,
            MissionPrepareErrorKind::Identity
        );
    }
}
