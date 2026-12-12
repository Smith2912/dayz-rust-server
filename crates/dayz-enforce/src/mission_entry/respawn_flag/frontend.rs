//! Closed four-scope field profile. Tokenizer temporaries are explicitly excluded.
use super::*;
use crate::{
    Kind, Token,
    script_slice::{Domain, Node, Role, Type},
};
use std::ops::Range;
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
        3044,
        "5_Mission\\mission\\missionGameplay.c",
        14045438,
        48299,
        [
            51, 135, 183, 131, 178, 244, 72, 20, 39, 72, 107, 76, 104, 191, 12, 186, 27, 70, 166,
            2, 14, 238, 207, 173, 77, 199, 42, 14, 9, 190, 115, 91,
        ],
    ),
];
const NAMES: [&str; 4] = [
    "Mission",
    "MissionBaseWorld",
    "MissionBase",
    "MissionGameplay",
];
const METHODS: [&[u8]; 2] = [b"SetPlayerRespawning", b"IsPlayerRespawning"];
const FIELD: &[u8] = b"m_PlayerRespawning";
fn err(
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
struct Scan<'a> {
    bytes: &'a [u8],
    origin: MissionOrigin,
    tokens: Vec<Token>,
}
impl<'a> Scan<'a> {
    fn new(bytes: &'a [u8], origin: MissionOrigin) -> Result<Self, MissionPrepareError> {
        let mut tokens = crate::tokenize(bytes).map_err(|_| {
            err(
                MissionPrepareErrorKind::SourceSurface,
                origin,
                0..bytes.len(),
                "field source tokenization",
            )
        })?;
        tokens.retain(|t| {
            !matches!(
                t.kind,
                Kind::Space | Kind::Newline | Kind::LineComment | Kind::BlockComment | Kind::Bom
            )
        });
        Ok(Self {
            bytes,
            origin,
            tokens,
        })
    }
    fn word(&self, i: usize) -> &[u8] {
        self.tokens
            .get(i)
            .and_then(|t| self.bytes.get(t.span.clone()))
            .unwrap_or_default()
    }
    fn range(&self, a: usize, z: usize) -> Range<usize> {
        self.tokens[a].span.start..self.tokens[z].span.end
    }
    fn span(&self, a: usize, z: usize) -> MissionSpan {
        MissionSpan::new(self.origin, self.range(a, z))
    }
    fn fail(
        &self,
        kind: MissionPrepareErrorKind,
        i: usize,
        message: &'static str,
    ) -> MissionPrepareError {
        err(
            kind,
            self.origin,
            self.tokens.get(i).map_or(0..0, |t| t.span.clone()),
            message,
        )
    }
    fn close(&self, open: usize) -> Result<usize, MissionPrepareError> {
        let mut d = 0usize;
        for i in open..self.tokens.len() {
            match self.word(i) {
                b"{" => {
                    d += 1;
                    if d > 256 {
                        return Err(self.fail(
                            MissionPrepareErrorKind::Depth,
                            i,
                            "scope nesting guard",
                        ));
                    }
                }
                b"}" => {
                    d = d.checked_sub(1).ok_or_else(|| {
                        self.fail(MissionPrepareErrorKind::Malformed, i, "unmatched brace")
                    })?;
                    if d == 0 {
                        return Ok(i);
                    }
                }
                _ => {}
            }
        }
        Err(self.fail(MissionPrepareErrorKind::Malformed, open, "unclosed scope"))
    }
    fn directive(&self, i: usize, d: &mut usize) -> Result<(), MissionPrepareError> {
        let raw = self.word(i);
        let word = raw
            .strip_prefix(b"#")
            .unwrap_or(raw)
            .trim_ascii_start()
            .split(|b| b.is_ascii_whitespace())
            .next()
            .unwrap_or_default();
        if matches!(word, b"define" | b"undef")
            && raw
                .split(|b| !b.is_ascii_alphanumeric() && *b != b'_')
                .any(|w| {
                    NAMES.iter().any(|n| n.as_bytes() == w)
                        || METHODS.contains(&w)
                        || w == FIELD
                        || w == b"state"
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
                *d += 1;
                if *d > 256 {
                    return Err(self.fail(
                        MissionPrepareErrorKind::Depth,
                        i,
                        "conditional nesting guard",
                    ));
                }
            }
            b"endif" => {
                *d = d.checked_sub(1).ok_or_else(|| {
                    self.fail(MissionPrepareErrorKind::Malformed, i, "unmatched endif")
                })?;
            }
            b"else" | b"elif" if *d == 0 => {
                return Err(self.fail(MissionPrepareErrorKind::Malformed, i, "unmatched branch"));
            }
            _ => {}
        }
        Ok(())
    }
    fn scan(&self, b: &mut Build) -> Result<(), MissionPrepareError> {
        let (mut i, mut conditional) = (0, 0);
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
            let class = NAMES.iter().position(|n| n.as_bytes() == self.word(i + 1));
            let open = (i + 2..self.tokens.len())
                .find(|&p| matches!(self.word(p), b"{" | b";"))
                .ok_or_else(|| {
                    self.fail(MissionPrepareErrorKind::Malformed, i, "class delimiter")
                })?;
            if self.word(open) == b";" {
                if class.is_some() {
                    return Err(self.fail(
                        MissionPrepareErrorKind::Unsupported,
                        i,
                        "selected forward class",
                    ));
                }
                i = open + 1;
                continue;
            }
            let end = self.close(open)?;
            if let Some(c) = class {
                if conditional != 0 || b.classes[c].is_some() {
                    return Err(self.fail(
                        MissionPrepareErrorKind::Name,
                        i,
                        "conditional or duplicate selected class",
                    ));
                }
                let parent = if c == 0 {
                    if open != i + 2 {
                        return Err(self.fail(
                            MissionPrepareErrorKind::Signature,
                            i,
                            "root class header",
                        ));
                    }
                    None
                } else {
                    if open != i + 4
                        || !matches!(self.word(i + 2), b"extends" | b":")
                        || self.word(i + 3) != NAMES[c - 1].as_bytes()
                    {
                        return Err(self.fail(
                            MissionPrepareErrorKind::Signature,
                            i,
                            "actual parent chain differs",
                        ));
                    }
                    Some(NAMES[c - 1])
                };
                b.classes[c] = Some(FlagClassBinding {
                    name: NAMES[c],
                    parent,
                    header: self.span(start, open - 1),
                    scope: self.span(start, end),
                });
                self.members(b, c, open + 1, end)?;
            }
            i = end + 1;
        }
        if conditional != 0 {
            return Err(self.fail(
                MissionPrepareErrorKind::Malformed,
                0,
                "unclosed conditional",
            ));
        }
        Ok(())
    }
    fn members(
        &self,
        b: &mut Build,
        owner: usize,
        mut start: usize,
        end: usize,
    ) -> Result<(), MissionPrepareError> {
        let (mut i, mut conditional) = (start, 0);
        while i < end {
            if self.tokens[i].kind == Kind::Directive {
                self.directive(i, &mut conditional)?;
                i += 1;
                start = i;
                continue;
            }
            if !matches!(self.word(i), b"{" | b";") {
                i += 1;
                continue;
            }
            let close = if self.word(i) == b"{" {
                Some(self.close(i)?)
            } else {
                None
            };
            let candidate = (start..i).find_map(|p| {
                METHODS
                    .iter()
                    .position(|n| *n == self.word(p))
                    .filter(|_| {
                        self.word(p + 1) == b"(" && !(start..p).any(|q| self.word(q) == b"=")
                    })
                    .map(|m| (p, m))
            });
            if let Some((name, m)) = candidate {
                if conditional != 0 {
                    return Err(self.fail(
                        MissionPrepareErrorKind::Unsupported,
                        name,
                        "selected conditional method",
                    ));
                }
                let overriding = self.word(start) == b"override";
                let sig = start + usize::from(overriding);
                let set = m == 0;
                let width = if set { 6 } else { 4 };
                if name != sig + 1
                    || i != sig + width
                    || self.word(sig) != if set { b"void" } else { b"bool" }
                    || self.word(name + 1) != b"("
                    || self.word(i - 1) != b")"
                    || (set && (self.word(name + 2) != b"bool" || self.word(name + 3) != b"state"))
                {
                    return Err(self.fail(
                        MissionPrepareErrorKind::Signature,
                        start,
                        "selected parameter/return signature differs",
                    ));
                }
                if owner == 0 {
                    if overriding || close.is_some() || b.prototypes[m].is_some() {
                        return Err(self.fail(
                            MissionPrepareErrorKind::Signature,
                            start,
                            "base declaration differs or ambiguous",
                        ));
                    }
                    b.prototypes[m] = Some(self.span(start, i));
                } else {
                    if owner != 3 || !overriding || b.methods[m].is_some() {
                        return Err(self.fail(
                            MissionPrepareErrorKind::Signature,
                            start,
                            "override owner or ambiguity",
                        ));
                    }
                    let z = close.ok_or_else(|| {
                        self.fail(
                            MissionPrepareErrorKind::Unsupported,
                            i,
                            "override body absent",
                        )
                    })?;
                    let good = if set {
                        z == i + 5
                            && self.word(i + 1) == FIELD
                            && self.word(i + 2) == b"="
                            && self.word(i + 3) == b"state"
                            && self.word(i + 4) == b";"
                    } else {
                        z == i + 4
                            && self.word(i + 1) == b"return"
                            && self.word(i + 2) == FIELD
                            && self.word(i + 3) == b";"
                    };
                    if !good || (i + 1..z).any(|p| self.tokens[p].kind == Kind::Directive) {
                        return Err(self.fail(
                            MissionPrepareErrorKind::Unsupported,
                            i,
                            "unsupported selected field body, including dead syntax",
                        ));
                    }
                    b.methods[m] = Some(FlagMethodBinding {
                        method: if set {
                            RespawnFlagMethod::Set
                        } else {
                            RespawnFlagMethod::Get
                        },
                        callable: self.span(start, z),
                        body: self.span(i, z),
                        statement: self.span(i + 1, z - 1),
                        operand: self
                            .span(i + if set { 3 } else { 2 }, i + if set { 3 } else { 2 }),
                        destination: if set {
                            Some(self.span(i + 1, i + 1))
                        } else {
                            None
                        },
                        parameter: if set {
                            Some(self.span(name + 3, name + 3))
                        } else {
                            None
                        },
                        base_signature: MissionSpan::new(self.origin, 0..0),
                        root: m * 3,
                    });
                }
            } else if (start..i).any(|p| self.word(p) == FIELD) {
                if owner != 3
                    || conditional != 0
                    || close.is_some()
                    || i != start + 3
                    || self.word(start) != b"protected"
                    || self.word(start + 1) != b"bool"
                    || self.word(start + 2) != FIELD
                    || b.field.is_some()
                {
                    return Err(self.fail(
                        MissionPrepareErrorKind::Type,
                        start,
                        "selected field declaration differs or ambiguous",
                    ));
                }
                b.field = Some(FlagFieldBinding {
                    name: "m_PlayerRespawning",
                    declaration: self.span(start, i),
                    name_span: self.span(start + 2, start + 2),
                });
            }
            i = close.map_or(i + 1, |c| c + 1);
            start = i;
        }
        if conditional != 0 {
            return Err(self.fail(
                MissionPrepareErrorKind::Malformed,
                end,
                "unclosed class conditional",
            ));
        }
        Ok(())
    }
}
struct Build {
    classes: [Option<FlagClassBinding>; 4],
    field: Option<FlagFieldBinding>,
    methods: [Option<FlagMethodBinding>; 2],
    prototypes: [Option<MissionSpan>; 2],
}
fn lower(
    units: &[(&[u8], MissionOrigin)],
    limits: FlagPrepareLimits,
) -> Result<(Build, Program), MissionPrepareError> {
    let limits = limits.bounded();
    let fail = |k, m| err(k, MissionOrigin::PackageMember(3044), 0..0, m);
    if limits.max_nodes < 6 {
        return Err(fail(
            MissionPrepareErrorKind::Nodes,
            "six source nodes required",
        ));
    }
    if limits.max_depth < 3 {
        return Err(fail(
            MissionPrepareErrorKind::Depth,
            "three source depths required",
        ));
    }
    let fixed = size_of::<RespawnFlagProgram<'_>>();
    let minimum = fixed
        .checked_add(6 * size_of::<Node>())
        .and_then(|n| n.checked_add(4 * size_of::<usize>()))
        .ok_or_else(|| {
            fail(
                MissionPrepareErrorKind::Memory,
                "preparation charge overflow",
            )
        })?;
    if minimum > limits.max_memory_bytes {
        return Err(fail(
            MissionPrepareErrorKind::Memory,
            "preparation memory admission",
        ));
    }
    let mut b = Build {
        classes: std::array::from_fn(|_| None),
        field: None,
        methods: std::array::from_fn(|_| None),
        prototypes: std::array::from_fn(|_| None),
    };
    for &(bytes, origin) in units {
        Scan::new(bytes, origin)?.scan(&mut b)?;
    }
    if b.classes.iter().any(Option::is_none)
        || b.field.is_none()
        || b.methods.iter().any(Option::is_none)
        || b.prototypes.iter().any(Option::is_none)
    {
        return Err(fail(
            MissionPrepareErrorKind::Name,
            "selected field/method/class/base declaration missing",
        ));
    }
    let (mut nodes, mut edges) = (Vec::new(), Vec::new());
    nodes
        .try_reserve_exact(6)
        .map_err(|_| fail(MissionPrepareErrorKind::Allocation, "node allocation"))?;
    edges
        .try_reserve_exact(4)
        .map_err(|_| fail(MissionPrepareErrorKind::Allocation, "edge allocation"))?;
    let charged = fixed
        .checked_add(
            nodes
                .capacity()
                .checked_mul(size_of::<Node>())
                .ok_or_else(|| fail(MissionPrepareErrorKind::Memory, "node charge overflow"))?,
        )
        .and_then(|n| n.checked_add(edges.capacity().checked_mul(size_of::<usize>())?))
        .ok_or_else(|| fail(MissionPrepareErrorKind::Memory, "IR charge overflow"))?;
    if charged > limits.max_memory_bytes {
        return Err(fail(
            MissionPrepareErrorKind::Memory,
            "actual IR capacity admission",
        ));
    }
    for m in 0..2 {
        let method = b.methods[m].as_mut().expect("checked");
        method.base_signature = b.prototypes[m].clone().expect("checked");
        let root = nodes.len();
        let e = edges.len();
        edges.extend([root + 1, root + 2]);
        nodes.push(Node {
            role: Role::Block,
            span: method.body.range.clone(),
            children: e..e + 1,
            ty: Type::Unit,
        });
        nodes.push(Node {
            role: if m == 0 {
                Role::FieldStore(0)
            } else {
                Role::Return
            },
            span: method.statement.range.clone(),
            children: e + 1..e + 2,
            ty: if m == 0 { Type::Unit } else { Type::Bool },
        });
        nodes.push(Node {
            role: if m == 0 {
                Role::Argument(0)
            } else {
                Role::FieldRead(0)
            },
            span: method.operand.range.clone(),
            children: e + 2..e + 2,
            ty: Type::Bool,
        });
    }
    Ok((
        b,
        Program {
            nodes,
            edges,
            depth: 3,
            charged,
            domain: Domain::Flag,
            locals: 0,
            span: 0..0,
        },
    ))
}
fn verified_member<'a>(
    package: &'a dayz_pbo::Package,
    m: &MissionMemberIdentity,
) -> Result<&'a [u8], MissionPrepareError> {
    let fail = || {
        err(
            MissionPrepareErrorKind::Identity,
            MissionOrigin::PackageMember(m.index),
            0..0,
            "original field member pin differs",
        )
    };
    let e = package.archive().entries.get(m.index).ok_or_else(fail)?;
    let raw = package.stored_member_at(m.index).map_err(|_| fail())?;
    if e.name != m.name
        || e.file_offset != m.package_span.start
        || raw.len() != m.package_span.len()
        || e.method != 0
        || e.original_size != 0
        || <[u8; 32]>::from(Sha256::digest(raw)) != m.sha256
    {
        return Err(fail());
    }
    Ok(raw)
}
pub(super) fn prepare(
    source: &MissionMainSource,
    limits: FlagPrepareLimits,
) -> Result<RespawnFlagProgram<'_>, MissionPrepareError> {
    let package = source.shared_package().package();
    let members = MEMBERS.map(|(index, name, start, len, sha256)| MissionMemberIdentity {
        index,
        name,
        package_span: start..start + len,
        sha256,
    });
    let mut windows = [&[][..]; 4];
    for (i, m) in members.iter().enumerate() {
        windows[i] = verified_member(package, m)?;
    }
    if source.shared_package().actual_sha256() != source::PACKAGE_SHA {
        return Err(err(
            MissionPrepareErrorKind::Identity,
            MissionOrigin::MissionFile,
            0..0,
            "original package pin differs",
        ));
    }
    let units = std::array::from_fn::<_, 4, _>(|i| {
        (windows[i], MissionOrigin::PackageMember(members[i].index))
    });
    let (mut b, core) = lower(&units, limits)?;
    Ok(RespawnFlagProgram {
        source,
        core,
        classes: b.classes.map(|c| c.expect("checked")),
        members,
        field: b.field.take().expect("checked"),
        methods: b.methods.map(|m| m.expect("checked")),
    })
}
#[cfg(test)]
mod tests {
    use super::*;
    const BASE: &str = "class Mission {void SetPlayerRespawning(bool state);bool IsPlayerRespawning();} class MissionBaseWorld extends Mission {} class MissionBase extends MissionBaseWorld {} class MissionGameplay extends MissionBase {protected bool m_PlayerRespawning;override void SetPlayerRespawning(bool state){m_PlayerRespawning = state;}override bool IsPlayerRespawning(){return m_PlayerRespawning;}}";
    #[test]
    fn c27_private_names_types_ownership_dead_syntax() {
        let parse = |s: &str| {
            lower(
                &[(s.as_bytes(), MissionOrigin::MissionFile)],
                FlagPrepareLimits::default(),
            )
        };
        assert!(parse(BASE).is_ok());
        for (a, z) in [
            ("= state;", "= other;"),
            ("protected bool", "protected int"),
            ("return m_PlayerRespawning;", "return other;"),
            (
                "return m_PlayerRespawning;",
                "return m_PlayerRespawning; bad();",
            ),
            ("bool state)", "int state)"),
            ("override void", "void"),
            (
                "extends MissionBase {protected",
                "extends Mission {protected",
            ),
            (
                "protected bool m_PlayerRespawning;",
                "protected bool m_PlayerRespawning;protected bool m_PlayerRespawning;",
            ),
            (
                "m_PlayerRespawning = state;",
                "m_PlayerRespawning = state; if(false){bad();}",
            ),
            (
                "class MissionGameplay",
                "\n#ifdef UNKNOWN\nclass MissionGameplay",
            ),
        ] {
            assert!(parse(&BASE.replace(a, z)).is_err(), "{a} => {z}");
        }
    }
}

#[cfg(test)]
mod pin_tests {
    use super::*;
    #[test]
    #[ignore = "requires explicit DAYZ_C27_SCRIPTS_PBO"]
    fn c27_private_original_member_identity_guards() {
        let bytes = std::fs::read(std::env::var_os("DAYZ_C27_SCRIPTS_PBO").unwrap()).unwrap();
        let shared =
            dayz_pbo::SharedPinnedPackage::from_bytes(bytes, &[source::PACKAGE_SHA]).unwrap();
        for (index, name, start, len, sha256) in MEMBERS {
            let m = MissionMemberIdentity {
                index,
                name,
                package_span: start..start + len,
                sha256,
            };
            let raw = verified_member(shared.package(), &m).unwrap();
            assert_eq!(
                raw.as_ptr(),
                shared.package().stored_member_at(index).unwrap().as_ptr()
            );
            for n in 0..4 {
                let mut bad = m.clone();
                match n {
                    0 => bad.sha256[0] ^= 1,
                    1 => bad.index = usize::MAX,
                    2 => bad.package_span.start += 1,
                    _ => bad.name = "wrong",
                };
                assert_eq!(
                    verified_member(shared.package(), &bad).unwrap_err().kind,
                    MissionPrepareErrorKind::Identity
                );
            }
        }
    }
}
