//! Source-parsed registration sequence. No plugin is spawned or initialized.
use super::*;
use crate::{Kind, Token, tokenize};

const INIT_BODY_HASH: [u8; 32] = [
    0x1e, 0x8a, 0x6d, 0x0d, 0x2e, 0x4d, 0x55, 0x24, 0x2f, 0x47, 0x9c, 0x78, 0x2e, 0x4e, 0xaa, 0x1d,
    0xa4, 0x29, 0x0a, 0xad, 0x46, 0x19, 0xfb, 0x81, 0xe1, 0x27, 0xae, 0x8a, 0x79, 0xa9, 0x86, 0xa0,
];
const BASE_HASH: [u8; 32] = [
    0xd4, 0x8a, 0xee, 0x5c, 0x96, 0x27, 0x7e, 0x87, 0xea, 0x9f, 0xbb, 0x77, 0x9f, 0xd9, 0x28, 0x6d,
    0xaf, 0xe7, 0x58, 0x23, 0x65, 0xef, 0xfe, 0x7b, 0xfc, 0x89, 0xbf, 0x4e, 0xa1, 0x86, 0x3f, 0x7e,
];
const MAX_CALLS: usize = 64;
const MAX_SCAN_BYTES: usize = 1024 * 1024 * 1024;

/// Caller-supplied compile conditions for this controlled profile, not detected runtime flags.
#[derive(Debug, Clone, Copy)]
pub struct CompileProfile {
    pub no_gui: bool,
    pub diag_developer: bool,
}
#[derive(Debug, Clone, Copy)]
pub struct SequenceLimits {
    pub max_calls: usize,
    pub max_entries: usize,
    pub max_scan_bytes: usize,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SequenceErrorKind {
    AlreadyAttempted,
    NoManager,
    LegacyRegistration,
    WrongSource,
    InvalidLimit,
    Source,
    UnsupportedDirective,
    ConditionalDeclaration,
    AmbiguousType,
    UnresolvedType,
    UnsupportedInheritance,
    InheritanceCycle,
    InheritanceDepth,
    Capacity,
    ScanLimit,
    Allocation,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SequenceError {
    pub kind: SequenceErrorKind,
    pub completed_calls: usize,
    pub next: Option<MissionSpan>,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SequenceProgress {
    pub calls_processed: usize,
    pub registered: usize,
}

#[derive(Debug)]
struct Call {
    name: String,
    client: bool,
    server: bool,
    release: bool,
    disabled_diag: bool,
    span: MissionSpan,
}
fn err(kind: SequenceErrorKind) -> SequenceError {
    SequenceError {
        kind,
        completed_calls: 0,
        next: None,
    }
}
fn word<'a>(b: &'a [u8], t: &Token) -> &'a [u8] {
    &b[t.span.clone()]
}
fn significant(t: &Token) -> bool {
    !matches!(
        t.kind,
        Kind::Bom | Kind::Space | Kind::Newline | Kind::LineComment | Kind::BlockComment
    )
}

fn parse_calls(
    raw: &[u8],
    profile: CompileProfile,
) -> Result<(Vec<Call>, MissionSpan), SequenceError> {
    let body = raw
        .get(936..4587)
        .ok_or_else(|| err(SequenceErrorKind::Source))?;
    if <[u8; 32]>::from(Sha256::digest(body)) != INIT_BODY_HASH {
        return Err(err(SequenceErrorKind::Source));
    }
    let tokens = tokenize(body).map_err(|_| err(SequenceErrorKind::Source))?;
    let t: Vec<_> = tokens.into_iter().filter(significant).collect();
    let w = |i: usize| -> &[u8] { t.get(i).map(|x| word(body, x)).unwrap_or(b"") };
    if [w(0), w(1), w(2), w(3), w(4)] != [&b"void"[..], b"Init", b"(", b")", b"{"] {
        return Err(err(SequenceErrorKind::Source));
    }
    let mut calls = Vec::new();
    let mut i = 5;
    let mut guards: Vec<(bool, bool)> = Vec::new();
    while i < t.len() {
        if t[i].kind == Kind::Directive {
            let d = std::str::from_utf8(w(i))
                .map_err(|_| err(SequenceErrorKind::Source))?
                .trim();
            match d {
                "#ifdef NO_GUI" => guards.push((profile.no_gui, false)),
                "#ifdef DIAG_DEVELOPER" => guards.push((profile.diag_developer, false)),
                "#else" => {
                    let g = guards
                        .last_mut()
                        .ok_or_else(|| err(SequenceErrorKind::Source))?;
                    if g.1 {
                        return Err(err(SequenceErrorKind::Source));
                    }
                    g.0 = !g.0;
                    g.1 = true;
                }
                "#endif" => {
                    guards.pop().ok_or_else(|| err(SequenceErrorKind::Source))?;
                }
                _ => return Err(err(SequenceErrorKind::UnsupportedDirective)),
            }
            if guards.len() > 8 {
                return Err(err(SequenceErrorKind::Source));
            }
            i += 1;
            continue;
        }
        if w(i) == b"g_Game" {
            let expected: [&[u8]; 14] = [
                b"g_Game",
                b".",
                b"GetUpdateQueue",
                b"(",
                b"CALL_CATEGORY_GAMEPLAY",
                b")",
                b".",
                b"Insert",
                b"(",
                b"MainOnUpdate",
                b")",
                b";",
                b"}",
                b"",
            ];
            for (n, e) in expected.iter().enumerate() {
                if w(i + n) != *e {
                    return Err(err(SequenceErrorKind::Source));
                }
            }
            if !guards.is_empty() {
                return Err(err(SequenceErrorKind::Source));
            }
            return Ok((
                calls,
                MissionSpan::new(
                    MissionOrigin::PackageMember(2778),
                    936 + t[i].span.start..936 + t[i + 11].span.end,
                ),
            ));
        }
        let kind = w(i);
        if !matches!(
            kind,
            b"RegisterPlugin" | b"RegisterPluginDiag" | b"RegisterPluginDebug"
        ) || w(i + 1) != b"("
            || t.get(i + 2).is_none_or(|v| v.kind != Kind::DoubleQuoted)
            || w(i + 3) != b","
            || w(i + 5) != b","
            || w(i + 7) != b")"
            || w(i + 8) != b";"
        {
            return Err(err(SequenceErrorKind::Source));
        }
        let parse_bool = |x: &[u8]| match x {
            b"true" => Ok(true),
            b"false" => Ok(false),
            _ => Err(err(SequenceErrorKind::Source)),
        };
        let client = parse_bool(w(i + 4))?;
        let server = parse_bool(w(i + 6))?;
        let quoted = w(i + 2);
        let name = std::str::from_utf8(&quoted[1..quoted.len() - 1])
            .map_err(|_| err(SequenceErrorKind::Source))?;
        if name.is_empty()
            || name.len() > 96
            || !name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
        {
            return Err(err(SequenceErrorKind::Source));
        }
        if guards.iter().all(|g| g.0) {
            if calls.len() == MAX_CALLS {
                return Err(err(SequenceErrorKind::Capacity));
            }
            calls
                .try_reserve(1)
                .map_err(|_| err(SequenceErrorKind::Allocation))?;
            calls.push(Call {
                name: name.to_owned(),
                client,
                server,
                release: kind != b"RegisterPluginDebug",
                disabled_diag: kind == b"RegisterPluginDiag" && !profile.diag_developer,
                span: MissionSpan::new(
                    MissionOrigin::PackageMember(2778),
                    936 + t[i].span.start..936 + t[i + 8].span.end,
                ),
            });
        }
        i += 9;
    }
    Err(err(SequenceErrorKind::Source))
}

/// Isolated pinned-source catalog; a resolved name is not constructible or a native typename.
/// ```compile_fail
/// use dayz_enforce::{mission_entry::factory::FactoryPlan, plugin_partial::sequence::SourceCatalog};
/// fn escape<'s>(plan: FactoryPlan<'s>) -> SourceCatalog<'static, 's> {
///     SourceCatalog::new(&plan).unwrap()
/// }
/// ```
#[derive(Debug)]
pub struct SourceCatalog<'p, 's> {
    plan: &'p FactoryPlan<'s>,
    types: BTreeMap<String, Rc<PluginType>>,
    declarations: BTreeMap<String, (MissionSpan, String)>,
    scanned: usize,
}
impl<'p, 's> SourceCatalog<'p, 's> {
    pub fn new(plan: &'p FactoryPlan<'s>) -> Result<Self, SequenceError> {
        let base = plan
            .source()
            .shared_package()
            .package()
            .stored_member_at(2718)
            .map_err(|_| err(SequenceErrorKind::Source))?;
        if <[u8; 32]>::from(Sha256::digest(base)) != BASE_HASH {
            return Err(err(SequenceErrorKind::Source));
        }
        Ok(Self {
            plan,
            types: BTreeMap::new(),
            declarations: BTreeMap::new(),
            scanned: 0,
        })
    }
    pub fn len(&self) -> usize {
        self.types.len()
    }
    pub fn is_empty(&self) -> bool {
        self.types.is_empty()
    }
    fn resolve(&mut self, name: &str, max_scan: usize) -> Result<Rc<PluginType>, SequenceError> {
        if let Some(t) = self.types.get(name) {
            return Ok(Rc::clone(t));
        }
        if self.types.len() >= MAX_CALLS {
            return Err(err(SequenceErrorKind::Capacity));
        }
        let mut current = name.to_owned();
        let mut visited = Vec::new();
        let mut chain = Vec::new();
        while current != "PluginBase" {
            if visited.contains(&current) {
                return Err(err(SequenceErrorKind::InheritanceCycle));
            }
            if visited.len() >= 16 {
                return Err(err(SequenceErrorKind::InheritanceDepth));
            }
            visited.push(current.clone());
            let (span, parent) = self.find_declaration(&current, max_scan)?;
            chain.push(span);
            current = parent;
        }
        let base = self
            .plan
            .source()
            .shared_package()
            .package()
            .stored_member_at(2718)
            .map_err(|_| err(SequenceErrorKind::Source))?;
        let tokens = tokenize(base).map_err(|_| err(SequenceErrorKind::Source))?;
        let t: Vec<_> = tokens.into_iter().filter(significant).collect();
        let i = t
            .windows(3)
            .position(|v| {
                word(base, &v[0]) == b"class"
                    && word(base, &v[1]) == b"PluginBase"
                    && word(base, &v[2]) == b"{"
            })
            .ok_or_else(|| err(SequenceErrorKind::Source))?;
        chain.push(MissionSpan::new(
            MissionOrigin::PackageMember(2718),
            t[i].span.start..t[i + 2].span.end,
        ));
        let declaration = chain
            .first()
            .cloned()
            .ok_or_else(|| err(SequenceErrorKind::Source))?;
        let result = Rc::new(PluginType {
            name: name.to_owned(),
            declaration: Some(declaration),
            source_chain: chain,
        });
        self.types.insert(name.to_owned(), Rc::clone(&result));
        Ok(result)
    }
    fn find_declaration(
        &mut self,
        name: &str,
        max_scan: usize,
    ) -> Result<(MissionSpan, String), SequenceError> {
        if let Some(found) = self.declarations.get(name) {
            return Ok(found.clone());
        }
        let package = self.plan.source().shared_package().package();
        let mut found: Option<(MissionSpan, String)> = None;
        for (idx, entry) in package.archive().entries.iter().enumerate() {
            if !entry.name.to_ascii_lowercase().ends_with(".c") {
                continue;
            }
            if entry.method != 0 {
                return Err(err(SequenceErrorKind::Source));
            }
            self.scanned = self
                .scanned
                .checked_add(entry.stored_size as usize)
                .ok_or_else(|| err(SequenceErrorKind::ScanLimit))?;
            if self.scanned > max_scan {
                return Err(err(SequenceErrorKind::ScanLimit));
            }
            let raw = package
                .stored_member_at(idx)
                .map_err(|_| err(SequenceErrorKind::Source))?;
            if !raw.windows(name.len()).any(|x| x == name.as_bytes()) {
                continue;
            }
            let tokens = tokenize(raw).map_err(|_| err(SequenceErrorKind::Source))?;
            let t: Vec<_> = tokens.into_iter().filter(significant).collect();
            let mut conditional = 0usize;
            let mut unsupported_directive = false;
            let mut scope_depth = 0usize;
            for i in 0..t.len() {
                let w = word(raw, &t[i]);
                if t[i].kind == Kind::Directive {
                    let d = std::str::from_utf8(w)
                        .map_err(|_| err(SequenceErrorKind::Source))?
                        .trim();
                    if d.starts_with("#if") {
                        conditional += 1;
                    } else if d.starts_with("#endif") {
                        conditional = conditional
                            .checked_sub(1)
                            .ok_or_else(|| err(SequenceErrorKind::Source))?;
                    } else if !d.starts_with("#else") && !d.starts_with("#elif") {
                        unsupported_directive = true;
                    }
                }
                if w == b"{" {
                    scope_depth = scope_depth
                        .checked_add(1)
                        .ok_or_else(|| err(SequenceErrorKind::Source))?;
                }
                if w == b"}" {
                    scope_depth = scope_depth
                        .checked_sub(1)
                        .ok_or_else(|| err(SequenceErrorKind::Source))?;
                }
                if w != b"class" || t.get(i + 1).is_none_or(|v| word(raw, v) != name.as_bytes()) {
                    continue;
                }
                if scope_depth != 0 {
                    return Err(err(SequenceErrorKind::UnsupportedInheritance));
                }
                if conditional != 0 {
                    return Err(err(SequenceErrorKind::ConditionalDeclaration));
                }
                if unsupported_directive {
                    return Err(err(SequenceErrorKind::UnsupportedDirective));
                }
                if i > 0 && word(raw, &t[i - 1]) == b"modded" {
                    return Err(err(SequenceErrorKind::UnsupportedInheritance));
                }
                if t.get(i + 2)
                    .is_none_or(|v| !matches!(word(raw, v), b"extends" | b":"))
                    || t.get(i + 3).is_none_or(|v| v.kind != Kind::Identifier)
                    || t.get(i + 4).is_none_or(|v| word(raw, v) != b"{")
                {
                    return Err(err(SequenceErrorKind::UnsupportedInheritance));
                }
                if found.is_some() {
                    return Err(err(SequenceErrorKind::AmbiguousType));
                }
                let parent = std::str::from_utf8(word(raw, &t[i + 3]))
                    .map_err(|_| err(SequenceErrorKind::Source))?
                    .to_owned();
                found = Some((
                    MissionSpan::new(
                        MissionOrigin::PackageMember(idx),
                        t[i].span.start..t[i + 4].span.end,
                    ),
                    parent,
                ));
            }
        }
        let found = found.ok_or_else(|| err(SequenceErrorKind::UnresolvedType))?;
        self.declarations.insert(name.to_owned(), found.clone());
        Ok(found)
    }
}

impl PartialSession<'_, '_> {
    /// Execute selected source registration calls only. This is an isolated
    /// pinned-source policy; it does not execute the queue or plugin lifecycle.
    /// On failure prior entries remain in the private partial manager and the
    /// one sequence attempt is consumed; there is no native rollback claim.
    pub fn register_sequence_once(
        &mut self,
        profile: CompileProfile,
        facts: RoleFacts,
        catalog: &mut SourceCatalog<'_, '_>,
        limits: SequenceLimits,
    ) -> Result<SequenceProgress, SequenceError> {
        if self.sequence_attempted {
            return Err(err(SequenceErrorKind::AlreadyAttempted));
        }
        self.sequence_attempted = true;
        if self.first_registration_attempted {
            return Err(err(SequenceErrorKind::LegacyRegistration));
        }
        self.first_registration_attempted = true;
        if !std::ptr::eq(self.plan, catalog.plan) {
            return Err(err(SequenceErrorKind::WrongSource));
        }
        if self.global.is_none() {
            return Err(err(SequenceErrorKind::NoManager));
        }
        if limits.max_calls > MAX_CALLS
            || limits.max_entries > MAX_CALLS
            || limits.max_scan_bytes > MAX_SCAN_BYTES
        {
            return Err(err(SequenceErrorKind::InvalidLimit));
        }
        let raw = self
            .plan
            .source()
            .shared_package()
            .package()
            .stored_member_at(2778)
            .map_err(|_| err(SequenceErrorKind::Source))?;
        let (calls, queue) = parse_calls(raw, profile)?;
        for (i, call) in calls.iter().enumerate() {
            self.sequence_next = Some(call.span.clone());
            let failed = |kind| SequenceError {
                kind,
                completed_calls: i,
                next: Some(call.span.clone()),
            };
            if i >= limits.max_calls {
                return Err(failed(SequenceErrorKind::Capacity));
            }
            // The source call remains present, but the non-DIAG helper returns
            // without resolving or inserting a type.
            if call.disabled_diag {
                continue;
            }
            if !passes_registration(facts, call.client, call.server, call.release) {
                continue;
            }
            let manager = self
                .global
                .as_mut()
                .ok_or_else(|| failed(SequenceErrorKind::NoManager))?;
            if manager.registry.len() >= limits.max_entries {
                return Err(failed(SequenceErrorKind::Capacity));
            }
            let resolved = catalog
                .resolve(&call.name, limits.max_scan_bytes)
                .map_err(|e| failed(e.kind))?;
            manager
                .registry
                .try_reserve_exact(1)
                .map_err(|_| failed(SequenceErrorKind::Allocation))?;
            manager.registry.push(resolved);
        }
        self.sequence_next = Some(queue);
        self.sequence_completed = true;
        Ok(SequenceProgress {
            calls_processed: calls.len(),
            registered: self.global.as_ref().map_or(0, |g| g.registry.len()),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mission_entry::{
        MissionMainSource,
        factory::{FactoryLimits, prepare_factory},
    };
    use dayz_pbo::SharedPinnedPackage;
    #[test]
    #[ignore = "requires pinned original inputs"]
    fn pinned_registration_sequence_and_resolution_are_bounded() {
        let root = std::path::PathBuf::from(
            std::env::var_os("DAYZ_C58_REFERENCE").expect("reference root"),
        );
        let bytes = std::fs::read(root.join("dta/scripts.pbo")).unwrap();
        let hash: [u8; 32] = Sha256::digest(&bytes).into();
        let shared = SharedPinnedPackage::from_bytes(bytes, &[hash]).unwrap();
        let mission =
            std::fs::read(root.join("mpmissions/dayzOffline.chernarusplus/init.c")).unwrap();
        let source = MissionMainSource::from_shared(mission, shared).unwrap();
        let plan = prepare_factory(&source, FactoryLimits::default()).unwrap();
        let raw = source
            .shared_package()
            .package()
            .stored_member_at(2778)
            .unwrap();
        for (profile, facts, expected) in [
            (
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
                11,
            ),
            (
                CompileProfile {
                    no_gui: true,
                    diag_developer: false,
                },
                RoleFacts {
                    multiplayer: true,
                    client: false,
                    server: true,
                    debug: true,
                },
                23,
            ),
            (
                CompileProfile {
                    no_gui: true,
                    diag_developer: true,
                },
                RoleFacts {
                    multiplayer: true,
                    client: false,
                    server: true,
                    debug: true,
                },
                31,
            ),
            (
                CompileProfile {
                    no_gui: false,
                    diag_developer: true,
                },
                RoleFacts {
                    multiplayer: true,
                    client: false,
                    server: true,
                    debug: true,
                },
                32,
            ),
            (
                CompileProfile {
                    no_gui: true,
                    diag_developer: false,
                },
                RoleFacts {
                    multiplayer: false,
                    client: true,
                    server: false,
                    debug: false,
                },
                13,
            ),
            (
                CompileProfile {
                    no_gui: true,
                    diag_developer: false,
                },
                RoleFacts {
                    multiplayer: false,
                    client: true,
                    server: false,
                    debug: true,
                },
                29,
            ),
        ] {
            let (calls, _) = parse_calls(raw, profile).unwrap();
            assert_eq!(
                calls
                    .iter()
                    .filter(|c| !c.disabled_diag
                        && passes_registration(facts, c.client, c.server, c.release))
                    .count(),
                expected
            );
        }
        let (release, queue) = parse_calls(
            raw,
            CompileProfile {
                no_gui: true,
                diag_developer: false,
            },
        )
        .unwrap();
        assert_eq!(release[0].name, "PluginHorticulture");
        assert_eq!(release[1].name, "PluginRepairing");
        let presence = release
            .iter()
            .find(|c| c.name == "PluginPresenceNotifier")
            .unwrap();
        assert!(!passes_registration(
            RoleFacts {
                multiplayer: true,
                client: false,
                server: true,
                debug: false
            },
            presence.client,
            presence.server,
            presence.release
        ));
        assert!(passes_registration(
            RoleFacts {
                multiplayer: false,
                client: false,
                server: true,
                debug: false
            },
            presence.client,
            presence.server,
            presence.release
        ));
        let debug_call = release
            .iter()
            .find(|c| c.name == "PluginConfigViewer")
            .unwrap();
        assert!(!passes_registration(
            RoleFacts {
                multiplayer: true,
                client: false,
                server: true,
                debug: false
            },
            debug_call.client,
            debug_call.server,
            debug_call.release
        ));
        assert!(passes_registration(
            RoleFacts {
                multiplayer: true,
                client: false,
                server: true,
                debug: true
            },
            debug_call.client,
            debug_call.server,
            debug_call.release
        ));
        assert_eq!(
            release
                .iter()
                .filter(|c| c.name == "PluginConfigEmotesProfile")
                .count(),
            2
        );
        assert!(
            release
                .iter()
                .find(|c| c.name == "PluginKeyBinding")
                .unwrap()
                .disabled_diag
        );
        assert!(raw[queue.range.clone()].starts_with(b"g_Game.GetUpdateQueue"));
        let (diag, _) = parse_calls(
            raw,
            CompileProfile {
                no_gui: true,
                diag_developer: true,
            },
        )
        .unwrap();
        assert_eq!(
            diag.iter().filter(|c| c.name == "PluginKeyBinding").count(),
            1
        );
        assert!(
            !diag
                .iter()
                .find(|c| c.name == "PluginKeyBinding")
                .unwrap()
                .server
        );
        let (gui, _) = parse_calls(
            raw,
            CompileProfile {
                no_gui: false,
                diag_developer: true,
            },
        )
        .unwrap();
        assert!(
            gui.iter()
                .find(|c| c.name == "PluginKeyBinding")
                .unwrap()
                .server
        );
        assert!(
            parse_calls(
                b"modified",
                CompileProfile {
                    no_gui: true,
                    diag_developer: false
                }
            )
            .is_err()
        );
        let mut session = PartialSession::prepare(&plan).unwrap();
        session
            .run_once(
                Policy::FreshIsolatedPartial,
                Limits {
                    max_steps: 3,
                    fail_before_step: None,
                },
            )
            .unwrap();
        let mut catalog = SourceCatalog::new(&plan).unwrap();
        let facts = RoleFacts {
            multiplayer: true,
            client: false,
            server: true,
            debug: false,
        };
        let limits = SequenceLimits {
            max_calls: 64,
            max_entries: 64,
            max_scan_bytes: MAX_SCAN_BYTES,
        };
        let result = session.register_sequence_once(
            CompileProfile {
                no_gui: true,
                diag_developer: false,
            },
            facts,
            &mut catalog,
            limits,
        );
        let progress = result.unwrap();
        assert_eq!(progress.calls_processed, 43);
        assert_eq!(progress.registered, 11);
        use super::super::lifecycle::{LifecycleError, LifecyclePolicy};
        let handle = session
            .insert_lifecycle_once(LifecyclePolicy::IsolatedEmptyManager)
            .unwrap();
        assert!(handle.is_live());
        assert_eq!(session.dispatch_lifecycle(&handle), Ok(()));
        assert_eq!(
            session
                .insert_lifecycle_once(LifecyclePolicy::IsolatedEmptyManager)
                .unwrap_err(),
            LifecycleError::AlreadyAttempted
        );
        assert_eq!(session.global().unwrap().registered_count(), 11);
        assert_eq!(
            session.next_unsupported(),
            &MissionSpan::new(MissionOrigin::PackageMember(2778), 4686..5306)
        );
        let first = session.global().unwrap().registered_type(0).unwrap();
        assert_eq!(first.name(), "PluginHorticulture");
        assert!(first.source_chain().len() >= 2);
        let entries = session.global().unwrap();
        let recipes = (0..entries.registered_count())
            .filter_map(|i| entries.registered_type(i))
            .find(|x| x.name() == "PluginRecipesManager")
            .unwrap();
        assert_eq!(recipes.source_chain().len(), 3);
        let emotes = (0..entries.registered_count())
            .filter_map(|i| entries.registered_type(i))
            .find(|x| x.name() == "PluginConfigEmotesProfile")
            .unwrap();
        assert_eq!(emotes.source_chain().len(), 4);
        assert_eq!(session.global().unwrap().plugin_count(), 0);
        assert_eq!(
            session
                .register_sequence_once(
                    CompileProfile {
                        no_gui: true,
                        diag_developer: false
                    },
                    facts,
                    &mut catalog,
                    limits
                )
                .unwrap_err()
                .kind,
            SequenceErrorKind::AlreadyAttempted
        );
        let mut limited = PartialSession::prepare(&plan).unwrap();
        assert_eq!(
            limited
                .insert_lifecycle_once(LifecyclePolicy::IsolatedEmptyManager)
                .unwrap_err(),
            LifecycleError::SequenceIncomplete
        );
        assert_eq!(
            limited
                .insert_lifecycle_once(LifecyclePolicy::IsolatedEmptyManager)
                .unwrap_err(),
            LifecycleError::AlreadyAttempted
        );
        limited
            .run_once(
                Policy::FreshIsolatedPartial,
                Limits {
                    max_steps: 3,
                    fail_before_step: None,
                },
            )
            .unwrap();
        let mut other = SourceCatalog::new(&plan).unwrap();
        let failure = limited
            .register_sequence_once(
                CompileProfile {
                    no_gui: true,
                    diag_developer: false,
                },
                facts,
                &mut other,
                SequenceLimits {
                    max_calls: 64,
                    max_entries: 0,
                    max_scan_bytes: MAX_SCAN_BYTES,
                },
            )
            .unwrap_err();
        assert_eq!(failure.kind, SequenceErrorKind::Capacity);
        assert_eq!(limited.global().unwrap().registered_count(), 0);
        let mut partial = PartialSession::prepare(&plan).unwrap();
        partial
            .run_once(
                Policy::FreshIsolatedPartial,
                Limits {
                    max_steps: 3,
                    fail_before_step: None,
                },
            )
            .unwrap();
        let mut partial_catalog = SourceCatalog::new(&plan).unwrap();
        let stop = partial
            .register_sequence_once(
                CompileProfile {
                    no_gui: true,
                    diag_developer: false,
                },
                facts,
                &mut partial_catalog,
                SequenceLimits {
                    max_calls: 64,
                    max_entries: 3,
                    max_scan_bytes: MAX_SCAN_BYTES,
                },
            )
            .unwrap_err();
        assert_eq!(stop.kind, SequenceErrorKind::Capacity);
        assert_eq!(stop.completed_calls, 3);
        assert_eq!(partial.global().unwrap().registered_count(), 3);
        let boundary_before = partial.next_unsupported().clone();
        assert_eq!(
            partial
                .insert_lifecycle_once(LifecyclePolicy::IsolatedEmptyManager)
                .unwrap_err(),
            LifecycleError::SequenceIncomplete
        );
        assert_eq!(*partial.next_unsupported(), boundary_before);
        assert!(
            raw[stop.next.unwrap().range].starts_with(b"RegisterPlugin( \"PluginMessageManager\"")
        );
        let drop_handle = {
            let mut owned = PartialSession::prepare(&plan).unwrap();
            owned
                .run_once(
                    Policy::FreshIsolatedPartial,
                    Limits {
                        max_steps: 3,
                        fail_before_step: None,
                    },
                )
                .unwrap();
            let mut owner_catalog = SourceCatalog::new(&plan).unwrap();
            owned
                .register_sequence_once(
                    CompileProfile {
                        no_gui: true,
                        diag_developer: false,
                    },
                    facts,
                    &mut owner_catalog,
                    limits,
                )
                .unwrap();
            let fresh = owned
                .insert_lifecycle_once(LifecyclePolicy::IsolatedEmptyManager)
                .unwrap();
            assert_eq!(
                owned.dispatch_lifecycle(&handle),
                Err(LifecycleError::WrongCallback)
            );
            assert!(fresh.is_live());
            fresh
        };
        assert!(!drop_handle.is_live());
        session.remove_lifecycle(&handle).unwrap();
        assert!(!handle.is_live());
        assert_eq!(
            session.dispatch_lifecycle(&handle),
            Err(LifecycleError::NoCallback)
        );
        assert_eq!(
            session.remove_lifecycle(&handle),
            Err(LifecycleError::NoCallback)
        );
        let mut scan_limited = PartialSession::prepare(&plan).unwrap();
        scan_limited
            .run_once(
                Policy::FreshIsolatedPartial,
                Limits {
                    max_steps: 3,
                    fail_before_step: None,
                },
            )
            .unwrap();
        let mut scan_catalog = SourceCatalog::new(&plan).unwrap();
        assert_eq!(
            scan_limited
                .register_sequence_once(
                    CompileProfile {
                        no_gui: true,
                        diag_developer: false
                    },
                    facts,
                    &mut scan_catalog,
                    SequenceLimits {
                        max_calls: 64,
                        max_entries: 64,
                        max_scan_bytes: 0
                    }
                )
                .unwrap_err()
                .kind,
            SequenceErrorKind::ScanLimit
        );
        assert_eq!(scan_limited.global().unwrap().registered_count(), 0);
        let other_bytes =
            std::fs::read(root.join("mpmissions/dayzOffline.chernarusplus/init.c")).unwrap();
        let other_source =
            MissionMainSource::from_shared(other_bytes, source.shared_package().clone()).unwrap();
        let other_plan = prepare_factory(&other_source, FactoryLimits::default()).unwrap();
        let mut wrong_catalog = SourceCatalog::new(&other_plan).unwrap();
        let mut wrong_session = PartialSession::prepare(&plan).unwrap();
        wrong_session
            .run_once(
                Policy::FreshIsolatedPartial,
                Limits {
                    max_steps: 3,
                    fail_before_step: None,
                },
            )
            .unwrap();
        assert_eq!(
            wrong_session
                .register_sequence_once(
                    CompileProfile {
                        no_gui: true,
                        diag_developer: false
                    },
                    facts,
                    &mut wrong_catalog,
                    limits
                )
                .unwrap_err()
                .kind,
            SequenceErrorKind::WrongSource
        );
        assert_eq!(wrong_session.global().unwrap().registered_count(), 0);
        let mut debug_session = PartialSession::prepare(&plan).unwrap();
        debug_session
            .run_once(
                Policy::FreshIsolatedPartial,
                Limits {
                    max_steps: 3,
                    fail_before_step: None,
                },
            )
            .unwrap();
        let mut debug_catalog = SourceCatalog::new(&plan).unwrap();
        let debug_result = debug_session.register_sequence_once(
            CompileProfile {
                no_gui: true,
                diag_developer: false,
            },
            RoleFacts {
                multiplayer: false,
                client: true,
                server: false,
                debug: true,
            },
            &mut debug_catalog,
            limits,
        );
        let error = debug_result.unwrap_err();
        assert_eq!(error.kind, SequenceErrorKind::ConditionalDeclaration);
        let next = error.next.unwrap();
        assert!(
            raw[next.range.clone()]
                .starts_with(b"RegisterPluginDebug( \"PluginUndergroundTriggerManager\"")
        );
        assert_eq!(debug_session.next_unsupported(), &next);
        let registered = debug_session.global().unwrap();
        let duplicates: Vec<_> = (0..registered.registered_count())
            .filter_map(|i| registered.registered_type(i))
            .filter(|t| t.name() == "PluginConfigEmotesProfile")
            .collect();
        assert_eq!(duplicates.len(), 2);
        assert!(duplicates[0].same_type(duplicates[1]));
        assert_eq!(registered.plugin_count(), 0);
    }
}
