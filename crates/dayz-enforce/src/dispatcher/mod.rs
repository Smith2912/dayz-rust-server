//! Controlled Rust-owned dispatcher references and source-qualified assignment.
//! No original VM constructor, method dispatch or native ABI is modeled.
use crate::{Kind, Token, tokenize};
use dayz_pbo::SharedPinnedPackage;
use sha2::{Digest, Sha256};
use std::{
    fmt,
    ops::Range,
    rc::{Rc, Weak},
};

const PACKAGE_SHA: [u8; 32] = [
    255, 10, 215, 238, 82, 151, 199, 93, 167, 67, 100, 86, 154, 131, 11, 192, 34, 51, 21, 192, 19,
    21, 121, 160, 193, 26, 120, 117, 214, 76, 178, 226,
];
const MEMBER_SHA: [u8; 32] = [
    0x9e, 0x7f, 0xa0, 0xca, 0x12, 0xe6, 0xa8, 0xe3, 0x21, 0x39, 0x01, 0x80, 0xf0, 0xe9, 0x65, 0x67,
    0x8a, 0xa5, 0x95, 0x3e, 0x19, 0xbc, 0x1c, 0xa6, 0xe5, 0x85, 0x0a, 0x3e, 0xbd, 0x6c, 0x67, 0x29,
];
const MEMBER_INDEX: usize = 483;
const CALLER_SHA: [u8; 32] = [
    0x4b, 0x35, 0xb0, 0x68, 0x16, 0xdb, 0x22, 0x5b, 0x09, 0x15, 0x39, 0xa5, 0x40, 0x17, 0x24, 0x91,
    0x6b, 0x93, 0xfe, 0x9a, 0xc1, 0x7e, 0x99, 0x90, 0x07, 0x1e, 0x3f, 0x4a, 0x4d, 0xeb, 0x05, 0x9e,
];
const MISSION_SHA: [u8; 32] = [
    0xc1, 0xa1, 0x81, 0xd4, 0xac, 0xe0, 0x0e, 0x01, 0x8f, 0xe9, 0x26, 0xf1, 0x23, 0x8a, 0xa1, 0x24,
    0x9d, 0x3c, 0x4b, 0x75, 0xda, 0x91, 0x01, 0x08, 0x49, 0xe4, 0x33, 0x50, 0xca, 0x2c, 0x2c, 0x41,
];
const MAX_LIVE: usize = 1024;
const MAX_TOKENS: usize = 4096;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ErrorKind {
    Identity,
    Source,
    Unsupported,
    Resource,
    Foreign,
}
#[derive(Debug)]
pub struct Error {
    pub kind: ErrorKind,
    pub message: &'static str,
}
impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:?}: {}", self.kind, self.message)
    }
}
impl std::error::Error for Error {}
fn fail(kind: ErrorKind, message: &'static str) -> Error {
    Error { kind, message }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Provenance {
    pub member_index: usize,
    pub package_span: Range<usize>,
    pub callable: Range<usize>,
    pub assignment: Range<usize>,
    pub member_sha256: [u8; 32],
}
#[derive(Debug, Clone, Copy)]
enum Operation {
    AssignParameterToGlobal,
}
/// Immutable source-derived assignment program; no execution occurs in prepare.
#[derive(Debug)]
pub struct DispatcherPlan {
    shared: SharedPinnedPackage,
    provenance: Provenance,
    operation: Operation,
}
impl DispatcherPlan {
    pub fn provenance(&self) -> &Provenance {
        &self.provenance
    }
    pub fn shared_package(&self) -> &SharedPinnedPackage {
        &self.shared
    }
    /// Execute the parsed script assignment on Rust-owned session state only.
    pub fn execute(
        &self,
        session: &mut DispatcherSession,
        input: Option<&DispatcherRef>,
    ) -> Result<(), Error> {
        match self.operation {
            Operation::AssignParameterToGlobal => session.assign(input),
        }
    }
}
fn scan(source: &[u8]) -> Result<(Range<usize>, Range<usize>), Error> {
    let tokens = tokenize(source).map_err(|_| fail(ErrorKind::Source, "tokenization failed"))?;
    if tokens.len() > MAX_TOKENS {
        return Err(fail(ErrorKind::Resource, "token limit"));
    }
    let mut ids = Vec::new();
    ids.try_reserve_exact(tokens.len())
        .map_err(|_| fail(ErrorKind::Resource, "index allocation"))?;
    for (index, token) in tokens.iter().enumerate() {
        if token.kind == Kind::Directive {
            return Err(fail(
                ErrorKind::Unsupported,
                "source directives unsupported",
            ));
        }
        if !matches!(
            token.kind,
            Kind::Bom | Kind::Space | Kind::Newline | Kind::LineComment | Kind::BlockComment
        ) {
            ids.push(index);
        }
    }
    let word = |i: usize| -> &[u8] { &source[tokens[ids[i]].span.clone()] };
    let mut depth = 0usize;
    let mut found = None;
    for i in 0..ids.len() {
        let token: &Token = &tokens[ids[i]];
        if depth == 0
            && token.kind == Kind::Identifier
            && word(i) == b"SetDispatcher"
            && found.replace(i).is_some()
        {
            return Err(fail(ErrorKind::Source, "ambiguous SetDispatcher"));
        }
        match word(i) {
            b"{" => {
                depth = depth
                    .checked_add(1)
                    .ok_or_else(|| fail(ErrorKind::Resource, "scope depth"))?;
            }
            b"}" => {
                depth = depth
                    .checked_sub(1)
                    .ok_or_else(|| fail(ErrorKind::Source, "unmatched closing brace"))?;
            }
            _ => {}
        }
        if depth > 64 {
            return Err(fail(ErrorKind::Resource, "scope depth"));
        }
    }
    if depth != 0 {
        return Err(fail(ErrorKind::Source, "unclosed scope"));
    }
    let name = found.ok_or_else(|| fail(ErrorKind::Source, "SetDispatcher missing"))?;
    if name == 0 || name + 8 >= ids.len() {
        return Err(fail(ErrorKind::Source, "incomplete setter"));
    }
    let start = name - 1;
    let expected: [&[u8]; 10] = [
        b"void",
        b"SetDispatcher",
        b"(",
        b"Dispatcher",
        b"dispatcher",
        b")",
        b"{",
        b"g_Dispatcher",
        b"=",
        b"dispatcher",
    ];
    for (i, wanted) in expected.iter().enumerate() {
        if word(start + i) != *wanted {
            return Err(fail(ErrorKind::Unsupported, "setter surface unsupported"));
        }
    }
    if start + 11 >= ids.len() || word(start + 10) != b";" || word(start + 11) != b"}" {
        return Err(fail(
            ErrorKind::Unsupported,
            "setter must contain exactly one assignment",
        ));
    }
    let span = |n: usize| tokens[ids[start + n]].span.clone();
    Ok((span(0).start..span(11).end, span(7).start..span(10).end))
}
/// Admit the exact original PBO and parse the actual setter's one assignment.
pub fn prepare_dispatcher(shared: SharedPinnedPackage) -> Result<DispatcherPlan, Error> {
    if shared.actual_sha256() != PACKAGE_SHA {
        return Err(fail(ErrorKind::Identity, "scripts package digest"));
    }
    let package = shared.package();
    let entry = package
        .archive()
        .entries
        .get(MEMBER_INDEX)
        .ok_or_else(|| fail(ErrorKind::Identity, "dispatcher member missing"))?;
    if entry.name != "3_Game\\tools\\Dispatcher.c"
        || entry.file_offset != 2898958
        || entry.stored_size != 1035
        || entry.method != 0
    {
        return Err(fail(ErrorKind::Identity, "dispatcher member metadata"));
    }
    let raw = package
        .stored_member_at(MEMBER_INDEX)
        .map_err(|_| fail(ErrorKind::Identity, "dispatcher member unavailable"))?;
    if <[u8; 32]>::from(Sha256::digest(raw)) != MEMBER_SHA {
        return Err(fail(ErrorKind::Identity, "dispatcher member digest"));
    }
    let (callable, assignment) = scan(raw)?;
    let provenance = Provenance {
        member_index: MEMBER_INDEX,
        package_span: entry.file_offset..entry.file_offset + entry.stored_size as usize,
        callable,
        assignment,
        member_sha256: MEMBER_SHA,
    };
    Ok(DispatcherPlan {
        shared,
        provenance,
        operation: Operation::AssignParameterToGlobal,
    })
}

/// Caller assertion for an isolated model containing only the pinned class declarations.
/// This is not detection of the active server's sources or preprocessor profile.
#[derive(Debug, Clone, Copy)]
pub enum CallerProfile {
    IsolatedPinnedDeclarations,
}

/// Source-pinned, limited interpretation of the first MissionBase statement.
/// It represents no source-declared instance fields and runs no VM or host methods.
#[derive(Debug)]
pub struct CallerCreationPlan {
    setter: DispatcherPlan,
}
impl CallerCreationPlan {
    /// Allocate a controlled nominal caller and install it using the source-parsed setter.
    /// A capacity error leaves the existing global unchanged. This does not continue the mission.
    pub fn execute(&self, session: &mut DispatcherSession) -> Result<DispatcherRef, Error> {
        let caller = session.create_kind(ObjectKind::IsolatedPinnedCaller)?;
        self.setter.execute(session, Some(&caller))?;
        Ok(caller)
    }
}

/// Admit only the exact pinned base, derived class and MissionBase statement. The explicit
/// profile is a caller-supplied isolation assumption, not evidence of the active module set.
pub fn prepare_caller_creation(
    shared: SharedPinnedPackage,
    _profile: CallerProfile,
) -> Result<CallerCreationPlan, Error> {
    let setter = prepare_dispatcher(shared.clone())?;
    for (index, name, offset, size, digest) in [
        (
            3035,
            "5_Mission\\mission\\DispatcherCaller.c",
            13973001,
            2788,
            CALLER_SHA,
        ),
        (
            3043,
            "5_Mission\\mission\\missionBase.c",
            14032607,
            12831,
            MISSION_SHA,
        ),
    ] {
        let package = shared.package();
        let entry = package
            .archive()
            .entries
            .get(index)
            .ok_or_else(|| fail(ErrorKind::Identity, "caller source missing"))?;
        if entry.name != name
            || entry.file_offset != offset
            || entry.stored_size != size
            || entry.method != 0
        {
            return Err(fail(ErrorKind::Identity, "caller source metadata"));
        }
        let raw = package
            .stored_member_at(index)
            .map_err(|_| fail(ErrorKind::Identity, "caller source unavailable"))?;
        if <[u8; 32]>::from(Sha256::digest(raw)) != digest {
            return Err(fail(ErrorKind::Identity, "caller source digest"));
        }
        if index == 3043
            && raw.get(530..566) != Some(b"SetDispatcher(new DispatcherCaller);".as_slice())
        {
            return Err(fail(ErrorKind::Source, "mission statement mismatch"));
        }
    }
    Ok(CallerCreationPlan { setter })
}

#[derive(Debug)]
struct Owner;
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ObjectKind {
    Opaque,
    IsolatedPinnedCaller,
}
#[derive(Debug)]
struct DispatcherObject {
    owner: Rc<Owner>,
    kind: ObjectKind,
}
/// Strong Rust reference to a session-created dispatcher capability, not a native object.
#[derive(Debug, Clone)]
pub struct DispatcherRef {
    inner: Rc<DispatcherObject>,
}
impl DispatcherRef {
    pub fn same_object(&self, other: &Self) -> bool {
        Rc::ptr_eq(&self.inner, &other.inner)
    }
    /// True only for the explicit isolated source model, not for a native object.
    pub fn is_isolated_pinned_caller(&self) -> bool {
        self.inner.kind == ObjectKind::IsolatedPinnedCaller
    }
}
/// Single-threaded session owning one global strong reference. No method dispatch exists.
#[derive(Debug)]
pub struct DispatcherSession {
    owner: Rc<Owner>,
    maximum: usize,
    live: Vec<Weak<DispatcherObject>>,
    global: Option<DispatcherRef>,
}
impl DispatcherSession {
    pub fn new(maximum: usize) -> Result<Self, Error> {
        if !(1..=MAX_LIVE).contains(&maximum) {
            return Err(fail(ErrorKind::Resource, "capacity must be 1..=1024"));
        }
        Ok(Self {
            owner: Rc::new(Owner),
            maximum,
            live: Vec::new(),
            global: None,
        })
    }
    /// Create only a controlled Rust dispatcher capability; no source constructor runs.
    pub fn create(&mut self) -> Result<DispatcherRef, Error> {
        self.create_kind(ObjectKind::Opaque)
    }
    fn create_kind(&mut self, kind: ObjectKind) -> Result<DispatcherRef, Error> {
        self.live.retain(|item| item.strong_count() != 0);
        if self.live.len() == self.maximum {
            return Err(fail(ErrorKind::Resource, "capacity full"));
        }
        self.live
            .try_reserve(1)
            .map_err(|_| fail(ErrorKind::Resource, "registry allocation"))?;
        let inner = Rc::new(DispatcherObject {
            owner: self.owner.clone(),
            kind,
        });
        self.live.push(Rc::downgrade(&inner));
        Ok(DispatcherRef { inner })
    }
    /// Clone the session's strong global reference, if present.
    pub fn global(&self) -> Option<DispatcherRef> {
        self.global.clone()
    }
    fn assign(&mut self, input: Option<&DispatcherRef>) -> Result<(), Error> {
        if let Some(value) = input
            && !Rc::ptr_eq(&value.inner.owner, &self.owner)
        {
            return Err(fail(ErrorKind::Foreign, "foreign dispatcher"));
        }
        self.global = input.cloned();
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn setter_parser_rejects_ambiguous_and_unsupported_surfaces() {
        let valid = b"// SetDispatcher\nvoid SetDispatcher(Dispatcher dispatcher) { g_Dispatcher = dispatcher; }";
        let (callable, assignment) = scan(valid).unwrap();
        assert_eq!(
            &valid[callable],
            b"void SetDispatcher(Dispatcher dispatcher) { g_Dispatcher = dispatcher; }"
        );
        assert_eq!(&valid[assignment], b"g_Dispatcher = dispatcher;");
        assert!(scan(b"void SetDispatcher(Dispatcher dispatcher){ g_Dispatcher = dispatcher; } void SetDispatcher(Dispatcher dispatcher){ g_Dispatcher = dispatcher; }").is_err());
        assert!(scan(b"#if SERVER\nvoid SetDispatcher(Dispatcher dispatcher){ g_Dispatcher = dispatcher; }\n#endif").is_err());
        assert!(
            scan(
                b"void SetDispatcher(Dispatcher dispatcher){ g_Dispatcher = dispatcher; Extra(); }"
            )
            .is_err()
        );
        assert!(
            scan(b"void SetDispatcher(Dispatcher dispatcher){ g_Dispatcher = other; }").is_err()
        );
    }
    #[test]
    fn rust_reference_ownership_replacement_and_isolation() {
        let mut a = DispatcherSession::new(2).unwrap();
        let mut b = DispatcherSession::new(1).unwrap();
        let first = a.create().unwrap();
        let second = a.create().unwrap();
        let foreign = b.create().unwrap();
        assert!(a.create().is_err());
        a.assign(Some(&first)).unwrap();
        let held = a.global().unwrap();
        assert!(held.same_object(&first));
        assert_eq!(
            a.assign(Some(&foreign)).unwrap_err().kind,
            ErrorKind::Foreign
        );
        assert!(a.global().unwrap().same_object(&first));
        a.assign(Some(&second)).unwrap();
        assert!(a.global().unwrap().same_object(&second));
        drop(first);
        drop(held);
        let replacement = a.create().unwrap();
        a.assign(None).unwrap();
        assert!(a.global().is_none());
        drop(second);
        drop(replacement);
        assert!(a.create().is_ok());
        assert!(b.global().is_none());
        assert!(DispatcherSession::new(0).is_err());
        assert!(DispatcherSession::new(1025).is_err());
    }
    #[test]
    fn mismatched_package_rejected_before_source_preparation() {
        let mut bytes = b"other.c\0".to_vec();
        for field in [0u32, 0, 0, 0, 1] {
            bytes.extend(field.to_le_bytes());
        }
        bytes.extend([0; 21]);
        bytes.push(b'x');
        let digest: [u8; 32] = Sha256::digest(&bytes).into();
        let shared = SharedPinnedPackage::from_bytes(bytes, &[digest]).unwrap();
        assert_eq!(
            prepare_dispatcher(shared).unwrap_err().kind,
            ErrorKind::Identity
        );
    }
    #[test]
    #[ignore = "requires pinned scripts PBO"]
    fn pinned_caller_creation_is_controlled_and_capacity_failure_is_atomic() {
        let root = std::path::PathBuf::from(
            std::env::var_os("DAYZ_C64_REFERENCE").expect("reference root"),
        );
        let bytes = std::fs::read(root.join("dta/scripts.pbo")).unwrap();
        let shared = SharedPinnedPackage::from_bytes(bytes, &[PACKAGE_SHA]).unwrap();
        let plan =
            prepare_caller_creation(shared, CallerProfile::IsolatedPinnedDeclarations).unwrap();
        let mut session = DispatcherSession::new(1).unwrap();
        let caller = plan.execute(&mut session).unwrap();
        assert!(caller.is_isolated_pinned_caller());
        assert!(session.global().unwrap().same_object(&caller));
        assert_eq!(
            plan.execute(&mut session).unwrap_err().kind,
            ErrorKind::Resource
        );
        assert!(session.global().unwrap().same_object(&caller));
        drop(caller);
        session.assign(None).unwrap();
        let plain = session.create().unwrap();
        assert!(!plain.is_isolated_pinned_caller());
    }
    #[test]
    fn references_outlive_owner_without_cross_session_authority() {
        let mut a = DispatcherSession::new(1).unwrap();
        let object = a.create().unwrap();
        let weak = Rc::downgrade(&object.inner);
        a.assign(Some(&object)).unwrap();
        a.assign(Some(&object)).unwrap();
        drop(a);
        assert!(weak.upgrade().is_some());
        let mut b = DispatcherSession::new(1).unwrap();
        assert_eq!(
            b.assign(Some(&object)).unwrap_err().kind,
            ErrorKind::Foreign
        );
        assert!(b.global().is_none());
        drop(object);
        assert!(weak.upgrade().is_none());
    }
    #[test]
    #[ignore = "requires pinned scripts PBO"]
    fn pinned_setter_assignment_and_strong_lifetime() {
        let root = std::path::PathBuf::from(
            std::env::var_os("DAYZ_C64_REFERENCE").expect("reference root"),
        );
        let bytes = std::fs::read(root.join("dta/scripts.pbo")).unwrap();
        let shared = SharedPinnedPackage::from_bytes(bytes, &[PACKAGE_SHA]).unwrap();
        let plan = prepare_dispatcher(shared.clone()).unwrap();
        assert!(plan.shared_package().shares_storage_with(&shared));
        assert_eq!(plan.provenance().callable, 783..859);
        let raw = shared.package().stored_member_at(MEMBER_INDEX).unwrap();
        assert_eq!(
            &raw[plan.provenance().assignment.clone()],
            b"g_Dispatcher = dispatcher;"
        );
        let mut a = DispatcherSession::new(1).unwrap();
        let mut b = DispatcherSession::new(1).unwrap();
        let x = a.create().unwrap();
        let y = b.create().unwrap();
        plan.execute(&mut a, Some(&x)).unwrap();
        drop(x);
        assert!(a.global().is_some());
        assert!(a.create().is_err());
        assert_eq!(
            plan.execute(&mut a, Some(&y)).unwrap_err().kind,
            ErrorKind::Foreign
        );
        assert!(a.global().is_some());
        plan.execute(&mut a, None).unwrap();
        assert!(a.global().is_none());
        assert!(a.create().is_ok());
        assert!(b.global().is_none());
    }
}
