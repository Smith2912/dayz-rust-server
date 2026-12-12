//! Source-only admission of a factory; no object construction or host dispatch.
use super::predicates::{
    MissionClass, MissionPredicateProgram, PredicatePrepareLimits, prepare_mission_predicates,
};
use super::{
    MissionMainSource, MissionOrigin, MissionPrepareError, MissionPrepareErrorKind, MissionSpan,
};
use crate::{Kind, Token, tokenize};
use serde::Serialize;
use std::{mem::size_of, ops::Range};
pub mod controlled;

#[derive(Debug, Clone, Copy)]
pub struct FactoryLimits {
    pub max_tokens: usize,
    pub max_memory_bytes: usize,
}
impl Default for FactoryLimits {
    fn default() -> Self {
        Self {
            max_tokens: 65536,
            max_memory_bytes: 4 * 1024 * 1024,
        }
    }
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum ConstructionBoundary {
    UnsupportedConstruction,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct FactoryProvenance {
    pub callable: MissionSpan,
    pub return_type: MissionSpan,
    pub parameter: MissionSpan,
    pub body: MissionSpan,
    pub return_statement: MissionSpan,
    pub new_expression: MissionSpan,
    pub target: MissionSpan,
}
/// A declaration in the pinned source, not a scheduled or executed operation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct FieldInitializer {
    pub owner: MissionClass,
    pub field: &'static str,
    /// Source declares `const`; its allocation/storage semantics are not inferred.
    pub declared_const: bool,
    pub declaration: MissionSpan,
    pub expression: MissionSpan,
    /// Source guard only; no active compile profile is inferred.
    pub source_guard: Option<&'static str>,
}
/// Immutable source-bound plan. It cannot create or own a mission.
/// ```compile_fail
/// use dayz_enforce::mission_entry::{MissionMainSource, factory::*};
/// fn dangling(source: MissionMainSource) -> FactoryPlan<'static> {
///     prepare_factory(&source, FactoryLimits::default()).unwrap()
/// }
/// ```
#[derive(Debug)]
pub struct FactoryPlan<'s> {
    source: &'s MissionMainSource,
    predicates: MissionPredicateProgram<'s>,
    provenance: FactoryProvenance,
    chain: [MissionClass; 5],
    initializers: Vec<FieldInitializer>,
    charged_bytes: usize,
}
impl<'s> FactoryPlan<'s> {
    pub fn source(&self) -> &'s MissionMainSource {
        self.source
    }
    pub fn provenance(&self) -> &FactoryProvenance {
        &self.provenance
    }
    pub fn class_chain(&self) -> &[MissionClass; 5] {
        &self.chain
    }
    pub fn members(&self) -> &[super::MissionMemberIdentity; 4] {
        self.predicates.members()
    }
    /// Selected pinned class-scope initializer declarations, grouped by source class.
    /// Their iteration order is not a VM construction or initialization schedule.
    pub fn field_initializers(&self) -> &[FieldInitializer] {
        &self.initializers
    }
    pub fn boundary(&self) -> ConstructionBoundary {
        ConstructionBoundary::UnsupportedConstruction
    }
    pub fn charged_bytes(&self) -> usize {
        self.charged_bytes
    }
}

// The member and complete mission digests are already checked by predicate
// preparation. These selected declarations are a closed pinned-source profile,
// not a parser for changed or preprocessed Enforce programs.
fn field_initializers(
    source: &MissionMainSource,
    predicates: &MissionPredicateProgram<'_>,
) -> Result<Vec<FieldInitializer>, MissionPrepareError> {
    const FIELDS: &[(MissionClass, &str, Option<&str>)] = &[
        (MissionClass::Mission, "m_OnInputDeviceChanged", None),
        (MissionClass::Mission, "m_OnInputPresetChanged", None),
        (MissionClass::Mission, "m_OnInputDeviceConnected", None),
        (MissionClass::Mission, "m_OnInputDeviceDisconnected", None),
        (MissionClass::Mission, "m_OnModMenuVisibilityChanged", None),
        (MissionClass::Mission, "m_OnTimeChanged", None),
        (MissionClass::Mission, "m_TimeStamp", Some("FEATURE_CURSOR")),
        (
            MissionClass::Mission,
            "m_SuppressNextFrame",
            Some("DEVELOPER"),
        ),
        (MissionClass::MissionBase, "m_DummyPlayers", None),
        (
            MissionClass::MissionServer,
            "SCHEDULER_PLAYERS_PER_TICK",
            None,
        ),
        (MissionClass::MissionServer, "m_ArtyBarrageTimer", None),
        (MissionClass::MissionServer, "m_PlayArty", None),
        (MissionClass::MissionServer, "m_ArtyDelay", None),
        (
            MissionClass::MissionServer,
            "m_MinSimultaneousStrikes",
            None,
        ),
        (
            MissionClass::MissionServer,
            "m_MaxSimultaneousStrikes",
            None,
        ),
        (MissionClass::MissionServer, "CHERNARUS_STRIKE_POS", None),
        (MissionClass::MissionServer, "LIVONIA_STRIKE_POS", None),
    ];
    let mut result = Vec::new();
    result.try_reserve_exact(FIELDS.len()).map_err(|_| {
        err(
            MissionPrepareErrorKind::Allocation,
            0..0,
            "initializer inventory allocation",
        )
    })?;
    for &(owner, field, source_guard) in FIELDS {
        let binding = predicates
            .classes()
            .iter()
            .find(|c| c.class == owner)
            .ok_or_else(|| {
                err(
                    MissionPrepareErrorKind::Name,
                    0..0,
                    "initializer class missing",
                )
            })?;
        let origin = binding.scope.origin;
        let raw = match origin {
            MissionOrigin::MissionFile => source.bytes.as_slice(),
            MissionOrigin::PackageMember(index) => source
                .shared_package()
                .package()
                .stored_member_at(index)
                .map_err(|_| {
                    err(
                        MissionPrepareErrorKind::Identity,
                        0..0,
                        "initializer member missing",
                    )
                })?,
        };
        let scope = raw.get(binding.scope.range.clone()).ok_or_else(|| {
            err(
                MissionPrepareErrorKind::Malformed,
                0..0,
                "initializer scope unavailable",
            )
        })?;
        let needle = field.as_bytes();
        let pos = scope
            .windows(needle.len())
            .enumerate()
            .find_map(|(pos, w)| {
                if w != needle {
                    return None;
                }
                let after = pos + needle.len();
                let suffix = scope.get(after..)?;
                let next = suffix.iter().position(|b| !b.is_ascii_whitespace())?;
                (suffix[next] == b'=' && suffix.get(next + 1) != Some(&b'=')).then_some(pos)
            })
            .ok_or_else(|| {
                err(
                    MissionPrepareErrorKind::Name,
                    0..0,
                    "initializer declaration missing",
                )
            })?;
        let start = scope[..pos]
            .iter()
            .rposition(|b| *b == b'\n')
            .map_or(0, |p| p + 1);
        let after = pos + needle.len();
        let eq = scope[after..]
            .iter()
            .position(|b| !b.is_ascii_whitespace())
            .map(|p| after + p)
            .ok_or_else(|| {
                err(
                    MissionPrepareErrorKind::Malformed,
                    0..0,
                    "initializer missing equals",
                )
            })?;
        if scope[eq] != b'=' || scope[eq + 1..].is_empty() {
            return Err(err(
                MissionPrepareErrorKind::Unsupported,
                0..0,
                "initializer surface unsupported",
            ));
        }
        let semicolon = scope[eq + 1..]
            .iter()
            .position(|b| *b == b';')
            .map(|p| eq + 1 + p)
            .ok_or_else(|| {
                err(
                    MissionPrepareErrorKind::Malformed,
                    0..0,
                    "initializer missing terminator",
                )
            })?;
        let expr_start = scope[eq + 1..semicolon]
            .iter()
            .position(|b| !b.is_ascii_whitespace())
            .map(|p| eq + 1 + p)
            .ok_or_else(|| {
                err(
                    MissionPrepareErrorKind::Malformed,
                    0..0,
                    "empty initializer",
                )
            })?;
        let base = binding.scope.range.start;
        result.push(FieldInitializer {
            owner,
            field,
            declared_const: matches!(
                field,
                "SCHEDULER_PLAYERS_PER_TICK" | "CHERNARUS_STRIKE_POS" | "LIVONIA_STRIKE_POS"
            ),
            declaration: MissionSpan::new(origin, base + start..base + semicolon + 1),
            expression: MissionSpan::new(origin, base + expr_start..base + semicolon),
            source_guard,
        });
    }
    Ok(result)
}
fn err(
    kind: MissionPrepareErrorKind,
    span: Range<usize>,
    message: &'static str,
) -> MissionPrepareError {
    MissionPrepareError {
        kind,
        span: Some(MissionSpan::new(MissionOrigin::MissionFile, span)),
        message,
    }
}
fn parse(
    bytes: &[u8],
    limits: FactoryLimits,
    base_charge: usize,
) -> Result<(FactoryProvenance, usize), MissionPrepareError> {
    let max_tokens = limits.max_tokens.min(65536);
    let max_memory = limits.max_memory_bytes.min(4 * 1024 * 1024);
    if max_tokens == 0 || max_memory == 0 {
        return Err(err(
            MissionPrepareErrorKind::Memory,
            0..0,
            "factory budget is zero",
        ));
    }
    // Tokenization allocates before its bounded logical charge can be verified;
    // source length is separately pinned to <=64 KiB by MissionMainSource.
    let tokens = tokenize(bytes).map_err(|e| {
        err(
            MissionPrepareErrorKind::Malformed,
            e.offset..e.offset.saturating_add(1),
            "factory tokenization failed",
        )
    })?;
    if tokens.len() > max_tokens {
        return Err(err(
            MissionPrepareErrorKind::Nodes,
            0..bytes.len(),
            "factory token limit",
        ));
    }
    let token_charge = tokens
        .capacity()
        .checked_mul(size_of::<Token>())
        .ok_or_else(|| {
            err(
                MissionPrepareErrorKind::Memory,
                0..0,
                "factory charge overflow",
            )
        })?;
    let index_charge = tokens
        .len()
        .checked_mul(size_of::<usize>())
        .ok_or_else(|| {
            err(
                MissionPrepareErrorKind::Memory,
                0..0,
                "factory charge overflow",
            )
        })?;
    let charge = base_charge
        .checked_add(size_of::<FactoryPlan<'_>>())
        .and_then(|v| v.checked_add(token_charge))
        .and_then(|v| v.checked_add(index_charge))
        .ok_or_else(|| {
            err(
                MissionPrepareErrorKind::Memory,
                0..0,
                "factory charge overflow",
            )
        })?;
    if charge > max_memory {
        return Err(err(
            MissionPrepareErrorKind::Memory,
            0..0,
            "factory memory limit",
        ));
    }
    let mut ids = Vec::new();
    ids.try_reserve_exact(tokens.len()).map_err(|_| {
        err(
            MissionPrepareErrorKind::Allocation,
            0..0,
            "factory index allocation",
        )
    })?;
    let actual_index_charge = ids
        .capacity()
        .checked_mul(size_of::<usize>())
        .ok_or_else(|| {
            err(
                MissionPrepareErrorKind::Memory,
                0..0,
                "factory charge overflow",
            )
        })?;
    let charge = charge
        .checked_sub(index_charge)
        .and_then(|v| v.checked_add(actual_index_charge))
        .ok_or_else(|| {
            err(
                MissionPrepareErrorKind::Memory,
                0..0,
                "factory charge overflow",
            )
        })?;
    if charge > max_memory {
        return Err(err(
            MissionPrepareErrorKind::Memory,
            0..0,
            "factory memory limit",
        ));
    }
    for (i, token) in tokens.iter().enumerate() {
        // No preprocessor is implemented: any directive may affect the factory
        // or its surrounding declarations, so reject the entire mission surface.
        if token.kind == Kind::Directive {
            return Err(err(
                MissionPrepareErrorKind::Unsupported,
                token.span.clone(),
                "factory mission directives unsupported",
            ));
        }
        if !matches!(
            token.kind,
            Kind::Bom | Kind::Space | Kind::Newline | Kind::LineComment | Kind::BlockComment
        ) {
            ids.push(i);
        }
    }
    let word = |i: usize| -> &[u8] { &bytes[tokens[ids[i]].span.clone()] };
    let mut depth = 0usize;
    let mut factory_index = None;
    for i in 0..ids.len() {
        let token = &tokens[ids[i]];
        if depth == 0
            && token.kind == Kind::Identifier
            && word(i) == b"CreateCustomMission"
            && factory_index.replace(i).is_some()
        {
            return Err(err(
                MissionPrepareErrorKind::Name,
                token.span.clone(),
                "ambiguous factory",
            ));
        }
        match word(i) {
            b"{" => {
                depth = depth.checked_add(1).ok_or_else(|| {
                    err(
                        MissionPrepareErrorKind::Depth,
                        token.span.clone(),
                        "scope overflow",
                    )
                })?;
            }
            b"}" => {
                depth = depth.checked_sub(1).ok_or_else(|| {
                    err(
                        MissionPrepareErrorKind::Malformed,
                        token.span.clone(),
                        "unmatched closing brace",
                    )
                })?;
            }
            _ => {}
        }
        if depth > 256 {
            return Err(err(
                MissionPrepareErrorKind::Depth,
                token.span.clone(),
                "scope depth limit",
            ));
        }
    }
    if depth != 0 {
        return Err(err(
            MissionPrepareErrorKind::Malformed,
            bytes.len()..bytes.len(),
            "unclosed scope",
        ));
    }
    let i = factory_index
        .ok_or_else(|| err(MissionPrepareErrorKind::Name, 0..0, "factory not found"))?;
    if i == 0 || i + 12 >= ids.len() {
        return Err(err(
            MissionPrepareErrorKind::Signature,
            tokens[ids[i]].span.clone(),
            "factory signature incomplete",
        ));
    }
    let expected: [&[u8]; 14] = [
        b"Mission",
        b"CreateCustomMission",
        b"(",
        b"string",
        b"path",
        b")",
        b"{",
        b"return",
        b"new",
        b"CustomMission",
        b"(",
        b")",
        b";",
        b"}",
    ];
    let start = i - 1;
    for (n, expected_word) in expected.iter().enumerate() {
        if word(start + n) != *expected_word {
            return Err(err(
                MissionPrepareErrorKind::Unsupported,
                tokens[ids[start + n]].span.clone(),
                "factory surface unsupported",
            ));
        }
    }
    let t = |n: usize| tokens[ids[start + n]].span.clone();
    let span = |range| MissionSpan::new(MissionOrigin::MissionFile, range);
    Ok((
        FactoryProvenance {
            callable: span(t(0).start..t(13).end),
            return_type: span(t(0)),
            parameter: span(t(3).start..t(4).end),
            body: span(t(6).start..t(13).end),
            return_statement: span(t(7).start..t(12).end),
            new_expression: span(t(8).start..t(11).end),
            target: span(t(9)),
        },
        charge,
    ))
}
/// Admit the pinned source and nominal chain only; no invocation or constructed object.
pub fn prepare_factory(
    source: &MissionMainSource,
    limits: FactoryLimits,
) -> Result<FactoryPlan<'_>, MissionPrepareError> {
    let predicates = prepare_mission_predicates(source, PredicatePrepareLimits::default())?;
    let (provenance, base_charge) = parse(&source.bytes, limits, predicates.charged_bytes())?;
    let mut chain = [MissionClass::CustomMission; 5];
    let mut current = Some(MissionClass::CustomMission);
    for slot in &mut chain {
        let class = current.ok_or_else(|| {
            err(
                MissionPrepareErrorKind::Name,
                provenance.target.range.clone(),
                "class chain ended early",
            )
        })?;
        *slot = class;
        current = predicates
            .classes()
            .iter()
            .find(|c| c.class == class)
            .ok_or_else(|| {
                err(
                    MissionPrepareErrorKind::Name,
                    provenance.target.range.clone(),
                    "class not admitted",
                )
            })?
            .parent;
    }
    if current.is_some() {
        return Err(err(
            MissionPrepareErrorKind::Depth,
            provenance.target.range.clone(),
            "class chain exceeds bound",
        ));
    }
    let initializers = field_initializers(source, &predicates)?;
    let charged_bytes = base_charge
        .checked_add(
            initializers
                .capacity()
                .checked_mul(size_of::<FieldInitializer>())
                .ok_or_else(|| {
                    err(
                        MissionPrepareErrorKind::Memory,
                        0..0,
                        "initializer charge overflow",
                    )
                })?,
        )
        .ok_or_else(|| {
            err(
                MissionPrepareErrorKind::Memory,
                0..0,
                "initializer charge overflow",
            )
        })?;
    if charged_bytes > limits.max_memory_bytes.min(4 * 1024 * 1024) {
        return Err(err(
            MissionPrepareErrorKind::Memory,
            0..0,
            "initializer inventory memory limit",
        ));
    }
    Ok(FactoryPlan {
        source,
        predicates,
        provenance,
        chain,
        initializers,
        charged_bytes,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn factory_surface_and_adversarial_inputs() {
        let valid = b"// CreateCustomMission\nMission CreateCustomMission(string path) { return new CustomMission(); }";
        let limits = FactoryLimits::default();
        let (p, _) = parse(valid, limits, 0).unwrap();
        assert_eq!(&valid[p.target.range], b"CustomMission");
        assert!(parse(b"Mission CreateCustomMission(string path) { return new CustomMission(); } Mission CreateCustomMission(string path) { return new CustomMission(); }", limits, 0).is_err());
        assert!(
            parse(
                b"Mission CreateCustomMission(string path) { return new Other(); }",
                limits,
                0
            )
            .is_err()
        );
        assert!(
            parse(
                b"Mission CreateCustomMission(string path) { return new CustomMission();",
                limits,
                0
            )
            .is_err()
        );
        assert!(parse(b"Mission CreateCustomMission(string path) { #if SERVER\n return new CustomMission(); }", limits, 0).is_err());
        assert!(
            parse(
                valid,
                FactoryLimits {
                    max_tokens: 1,
                    ..limits
                },
                0
            )
            .is_err()
        );
        assert!(
            parse(
                valid,
                FactoryLimits {
                    max_memory_bytes: 1,
                    ..limits
                },
                0
            )
            .is_err()
        );
        let (_, charge) = parse(valid, limits, 0).unwrap();
        assert!(
            parse(
                valid,
                FactoryLimits {
                    max_memory_bytes: charge,
                    ..limits
                },
                0
            )
            .is_ok()
        );
        assert!(
            parse(
                valid,
                FactoryLimits {
                    max_memory_bytes: charge - 1,
                    ..limits
                },
                0
            )
            .is_err()
        );
        let count = tokenize(valid).unwrap().len();
        assert!(
            parse(
                valid,
                FactoryLimits {
                    max_tokens: count,
                    ..limits
                },
                0
            )
            .is_ok()
        );
        assert!(
            parse(
                valid,
                FactoryLimits {
                    max_tokens: count - 1,
                    ..limits
                },
                0
            )
            .is_err()
        );
    }
    #[test]
    fn enclosing_and_other_directives_fail_closed() {
        let limits = FactoryLimits::default();
        for source in [
            &b"#if SERVER\nMission CreateCustomMission(string path) { return new CustomMission(); }\n#endif\n"[..],
            &b"#if OTHER\nvoid Other() {}\n#endif\nMission CreateCustomMission(string path) { return new CustomMission(); }"[..],
            &b"Mission CreateCustomMission(string path) {\n#ifdef SERVER\nreturn new CustomMission();\n#endif\n}"[..],
        ] {
            let error = parse(source, limits, 0).unwrap_err();
            assert_eq!(error.kind, MissionPrepareErrorKind::Unsupported);
            assert!(error.span.is_some());
        }
        let harmless = b"// #if SERVER\nvoid Noise() { string x = \"#ifdef SERVER\"; }\nMission CreateCustomMission(string path) { return new CustomMission(); }";
        assert!(parse(harmless, limits, 0).is_ok());
    }
    #[test]
    #[ignore = "requires explicitly supplied pinned reference source"]
    fn pinned_factory_plan_and_rejection() {
        use dayz_pbo::SharedPinnedPackage;
        let root = std::path::PathBuf::from(
            std::env::var_os("DAYZ_C58_REFERENCE").expect("reference root"),
        );
        let pbo = std::fs::read(root.join("dta/scripts.pbo")).unwrap();
        let original =
            std::fs::read(root.join("mpmissions/dayzOffline.chernarusplus/init.c")).unwrap();
        let mut altered_pbo = pbo.clone();
        altered_pbo[14032607 + 249] ^= 1;
        use sha2::{Digest, Sha256};
        let altered_hash: [u8; 32] = Sha256::digest(&altered_pbo).into();
        if let Ok(altered_package) = SharedPinnedPackage::from_bytes(altered_pbo, &[altered_hash]) {
            assert!(MissionMainSource::from_shared(original.clone(), altered_package).is_err());
        }
        let package =
            SharedPinnedPackage::from_bytes(pbo, &[super::super::source::PACKAGE_SHA]).unwrap();
        let mut bad = original.clone();
        bad[0] ^= 1;
        assert!(MissionMainSource::from_shared(bad, package.clone()).is_err());
        let source = MissionMainSource::from_shared(original.clone(), package.clone()).unwrap();
        let plan = prepare_factory(&source, FactoryLimits::default()).unwrap();
        assert!(std::ptr::eq(plan.source(), &source));
        assert!(plan.source().shared_package().shares_storage_with(&package));
        drop(package);
        assert_eq!(
            plan.source().identity().package_sha256,
            super::super::source::PACKAGE_SHA
        );
        assert_eq!(
            plan.boundary(),
            ConstructionBoundary::UnsupportedConstruction
        );
        assert_eq!(
            plan.class_chain(),
            &[
                MissionClass::CustomMission,
                MissionClass::MissionServer,
                MissionClass::MissionBase,
                MissionClass::MissionBaseWorld,
                MissionClass::Mission
            ]
        );
        assert_eq!(
            &original[plan.provenance().new_expression.range.clone()],
            b"new CustomMission()"
        );
        assert_eq!(plan.provenance().callable.range.start, 2712);
        assert_eq!(plan.provenance().callable.range.end, 2788);
        assert_eq!(plan.members().len(), 4);
        let fields = plan.field_initializers();
        assert_eq!(fields.len(), 17);
        for field in fields {
            let MissionOrigin::PackageMember(index) = field.declaration.origin else {
                panic!("expected package field")
            };
            let bytes = source
                .shared_package()
                .package()
                .stored_member_at(index)
                .unwrap();
            let declaration = &bytes[field.declaration.range.clone()];
            let expr = &bytes[field.expression.range.clone()];
            assert!(
                declaration
                    .windows(field.field.len())
                    .any(|w| w == field.field.as_bytes())
            );
            assert!(!expr.is_empty());
            if field.field.starts_with("m_On") {
                assert_eq!(expr, b"new ScriptInvoker()");
            }
            if field.field == "m_DummyPlayers" {
                assert_eq!(expr, b"new array<PlayerBase>");
            }
        }
        assert_eq!(
            fields
                .iter()
                .find(|f| f.field == "m_TimeStamp")
                .unwrap()
                .source_guard,
            Some("FEATURE_CURSOR")
        );
        assert_eq!(
            fields
                .iter()
                .find(|f| f.field == "m_SuppressNextFrame")
                .unwrap()
                .source_guard,
            Some("DEVELOPER")
        );
        assert_eq!(fields.iter().filter(|f| f.declared_const).count(), 3);
        for (name, wanted) in [
            ("m_TimeStamp", &b"0"[..]),
            ("m_SuppressNextFrame", &b"true"[..]),
        ] {
            let field = fields.iter().find(|f| f.field == name).unwrap();
            let MissionOrigin::PackageMember(index) = field.expression.origin else {
                panic!("package field")
            };
            let bytes = source
                .shared_package()
                .package()
                .stored_member_at(index)
                .unwrap();
            assert_eq!(&bytes[field.expression.range.clone()], wanted);
        }
        assert!(
            prepare_factory(
                &source,
                FactoryLimits {
                    max_memory_bytes: plan.charged_bytes() - 1,
                    ..FactoryLimits::default()
                }
            )
            .is_err()
        );
        assert!(
            prepare_factory(
                &source,
                FactoryLimits {
                    max_tokens: 1,
                    ..FactoryLimits::default()
                }
            )
            .is_err()
        );
        assert!(
            prepare_factory(
                &source,
                FactoryLimits {
                    max_memory_bytes: 1,
                    ..FactoryLimits::default()
                }
            )
            .is_err()
        );
    }
}
