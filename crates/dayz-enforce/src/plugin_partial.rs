//! Source-pinned partial manager state under an isolated Rust-only policy.
//! Source-selected symbolic registration and a session-owned controlled
//! callback and a controlled Horticulture object are supported. No scheduler,
//! original VM, native construction or readiness is modeled.
use crate::mission_entry::{MissionOrigin, MissionSpan, factory::FactoryPlan};
use sha2::{Digest, Sha256};
use std::{collections::BTreeMap, fmt, rc::Rc};
pub mod construction;
pub mod horticulture;
pub mod lifecycle;
pub mod lifespan;
pub mod message_manager;
pub mod objects_interaction;
pub mod recipes_seed;
pub mod sequence;
pub mod variables;

const MEMBER_HASH: [u8; 32] = [
    0x86, 0x75, 0x1f, 0x97, 0x32, 0x10, 0x85, 0x1a, 0xe7, 0x72, 0x64, 0x61, 0xfa, 0x77, 0xd0, 0xf4,
    0x51, 0x81, 0x3e, 0x16, 0x7e, 0x37, 0xd7, 0xa9, 0x71, 0x62, 0xff, 0x9a, 0xd6, 0xf5, 0x29, 0xc1,
];
const CTOR_HASH: [u8; 32] = [
    0x03, 0xf4, 0xa6, 0xd6, 0xef, 0xb1, 0x5a, 0x50, 0x49, 0xdd, 0x25, 0xf8, 0xd3, 0x05, 0xdc, 0x36,
    0x0b, 0xbf, 0x04, 0x36, 0x79, 0x67, 0xe7, 0xb1, 0x0f, 0x74, 0xb4, 0x9e, 0x72, 0xfd, 0xc7, 0x94,
];
const INIT_HASH: [u8; 32] = [
    0xa5, 0x16, 0xbf, 0x8d, 0xb3, 0x29, 0xde, 0xe8, 0x45, 0x77, 0xaa, 0x5d, 0xb2, 0xed, 0x2d, 0x41,
    0xf3, 0x3c, 0xe7, 0x0b, 0x83, 0xe8, 0x12, 0x4e, 0x88, 0x85, 0x4a, 0xd6, 0xda, 0xf0, 0x18, 0xc8,
];
const MISSION_HASH: [u8; 32] = [
    0xc1, 0xa1, 0x81, 0xd4, 0xac, 0xe0, 0x0e, 0x01, 0x8f, 0xe9, 0x26, 0xf1, 0x23, 0x8a, 0xa1, 0x24,
    0x9d, 0x3c, 0x4b, 0x75, 0xda, 0x91, 0x01, 0x08, 0x49, 0xe4, 0x33, 0x50, 0xca, 0x2c, 0x2c, 0x41,
];
const REGISTER_HASH: [u8; 32] = [
    0x43, 0xb2, 0xe5, 0xac, 0xf5, 0x71, 0x1e, 0x4d, 0x03, 0xa8, 0x96, 0x9d, 0xfa, 0x45, 0x05, 0x05,
    0x06, 0x89, 0x8b, 0x03, 0x8d, 0x9a, 0xc8, 0xca, 0xc9, 0x7f, 0x07, 0xa5, 0xc7, 0x90, 0xca, 0x34,
];
const FIRST_CALL: &[u8] = b"RegisterPlugin( \"PluginHorticulture\",\t\t\t\t\t\t\ttrue, \ttrue );";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Policy {
    FreshIsolatedPartial,
}
#[derive(Debug, Clone, Copy)]
pub struct Limits {
    /// At most three logical steps, not a physical memory or allocator bound.
    pub max_steps: usize,
    /// Optional zero-based failure point, for an explicit controlled policy.
    pub fail_before_step: Option<usize>,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Error {
    Identity,
    SourceMismatch,
    AlreadyAttempted,
    InvalidLimits,
    Resource { completed: usize },
    Injected { completed: usize },
}
impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{self:?}")
    }
}
impl std::error::Error for Error {}

/// Source spans refer to member 2778. Their order is source-local, not VM order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Provenance {
    pub constructor: MissionSpan,
    pub helper: MissionSpan,
    /// C84's pre-registration boundary; use `next_unsupported()` for current state.
    pub next_unsupported: MissionSpan,
    pub first_registration: MissionSpan,
    pub register_helper: MissionSpan,
    pub second_registration: MissionSpan,
}

/// A sealed factory plan owns the pinned package; this session cannot outlive it.
/// It owns a fresh private partial global and cannot address another session's state.
/// ```compile_fail
/// use dayz_enforce::{mission_entry::factory::FactoryPlan, plugin_partial::PartialSession};
/// fn escape<'s>(plan: FactoryPlan<'s>) -> PartialSession<'static, 's> {
///     PartialSession::prepare(&plan).unwrap()
/// }
/// ```
#[derive(Debug)]
pub struct PartialSession<'p, 's> {
    plan: &'p FactoryPlan<'s>,
    provenance: Provenance,
    consumed: bool,
    first_registration_attempted: bool,
    sequence_attempted: bool,
    sequence_next: Option<MissionSpan>,
    sequence_completed: bool,
    lifecycle_attempted: bool,
    lifecycle: Option<lifecycle::Callback>,
    horticulture_attempted: bool,
    phase_objects: Vec<PluginObject>,
    repairing_attempted: bool,
    player_status_attempted: bool,
    message_manager_attempted: bool,
    lifespan_attempted: bool,
    variables_attempted: bool,
    objects_interaction_attempted: bool,
    recipes_seed_attempted: bool,
    recipes_continuation_attempted: bool,
    recipes_batch_attempted: bool,
    recipes_animation_batch_attempted: bool,
    split_prefix_attempted: bool,
    recipes_seed: Option<Rc<recipes_seed::PartialRecipesSeed>>,
    pending_timers: Rc<std::cell::RefCell<objects_interaction::PendingQueue>>,
    global: Option<PartialManager>,
}
#[derive(Debug)]
pub struct PluginType {
    name: String,
    declaration: Option<MissionSpan>,
    source_chain: Vec<MissionSpan>,
}
impl PluginType {
    /// A controlled host identity, not a native typename or constructible plugin.
    pub fn name(&self) -> &str {
        &self.name
    }
    pub fn source_declaration(&self) -> Option<&MissionSpan> {
        self.declaration.as_ref()
    }
    /// Leaf-to-base declarations for source-qualified catalog entries.
    /// Empty for the legacy caller-asserted C85 catalog.
    pub fn source_chain(&self) -> &[MissionSpan] {
        &self.source_chain
    }
    pub fn same_type(&self, other: &Self) -> bool {
        std::ptr::eq(self, other)
    }
}
/// A caller-owned controlled catalog. Defining a type is an explicit host
/// assertion; it does not load source or provide a plugin constructor.
#[derive(Debug, Default)]
pub struct TypeCatalog {
    horticulture: Option<Rc<PluginType>>,
}
impl TypeCatalog {
    pub fn new() -> Self {
        Self::default()
    }
    pub fn define_horticulture(&mut self) -> Result<(), CatalogError> {
        if self.horticulture.is_some() {
            return Err(CatalogError::AlreadyDefined);
        }
        self.horticulture = Some(Rc::new(PluginType {
            name: "PluginHorticulture".into(),
            declaration: None,
            source_chain: Vec::new(),
        }));
        Ok(())
    }
    pub fn horticulture(&self) -> Option<&PluginType> {
        self.horticulture.as_deref()
    }
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CatalogError {
    AlreadyDefined,
}
/// Caller-supplied stable controlled facts, not detected engine state. Using
/// these values collapses any repeated original predicate calls to fixed facts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RoleFacts {
    pub multiplayer: bool,
    pub client: bool,
    pub server: bool,
    pub debug: bool,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RegistrationLimits {
    pub max_entries: usize,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RegistrationPolicy {
    PinnedFirstWithControlledCatalog,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RegistrationError {
    AlreadyAttempted,
    NoManager,
    InvalidLimit,
    Capacity,
    UnresolvedType,
    Allocation,
    /// Unreachable for the pinned true/true/default-true call.
    Filtered,
}
#[derive(Debug, Clone)]
enum PluginObject {
    Horticulture(Rc<horticulture::Horticulture>),
    Repairing(Rc<construction::Repairing>),
    PlayerStatus(Rc<construction::PlayerStatus>),
    MessageManager(Rc<message_manager::MessageManager>),
    Lifespan(Rc<lifespan::Lifespan>),
    Variables(Rc<variables::Variables>),
    ObjectsInteraction(Rc<objects_interaction::ObjectsInteractionManager>),
    #[cfg(test)]
    Fixture,
}
/// Rust-owned symbolic registry and controlled partial object map.
#[derive(Debug)]
pub struct PartialManager {
    registry: Vec<Rc<PluginType>>,
    plugins: BTreeMap<String, PluginObject>,
    identity: Rc<()>,
}
impl PartialManager {
    pub fn registered_count(&self) -> usize {
        self.registry.len()
    }
    pub fn plugin_count(&self) -> usize {
        self.plugins.len()
    }
    pub fn registered_type(&self, index: usize) -> Option<&PluginType> {
        self.registry.get(index).map(Rc::as_ref)
    }
    pub fn boundary(&self) -> &'static str {
        if !self.plugins.is_empty() {
            "controlled Horticulture object retained; remaining spawn pass and OnInit unsupported"
        } else if self.registry.is_empty() {
            "before Init and its first RegisterPlugin; manager initialization incomplete"
        } else {
            "controlled registration is partial; remaining Init and plugin initialization unsupported"
        }
    }
    /// Controlled Rust identity only, not a native object or global handle.
    pub fn same_object(&self, other: &Self) -> bool {
        Rc::ptr_eq(&self.identity, &other.identity)
    }
}
impl<'p, 's> PartialSession<'p, 's> {
    /// Verify the exact member, its source-local constructor/helper and call site.
    pub fn prepare(plan: &'p FactoryPlan<'s>) -> Result<Self, Error> {
        let package = plan.source().shared_package().package();
        let entry = package.archive().entries.get(2778).ok_or(Error::Identity)?;
        if entry.name != "4_World\\Plugins\\PluginManager.c"
            || entry.file_offset != 11482230
            || entry.stored_size != 10199
            || entry.method != 0
        {
            return Err(Error::Identity);
        }
        let b = package
            .stored_member_at(2778)
            .map_err(|_| Error::Identity)?;
        if <[u8; 32]>::from(Sha256::digest(b)) != MEMBER_HASH
            || <[u8; 32]>::from(Sha256::digest(&b[292..418])) != CTOR_HASH
            || <[u8; 32]>::from(Sha256::digest(&b[8974..9121])) != INIT_HASH
            || <[u8; 32]>::from(Sha256::digest(&b[6652..7199])) != REGISTER_HASH
        {
            return Err(Error::Identity);
        }
        let m = package
            .stored_member_at(3043)
            .map_err(|_| Error::Identity)?;
        if <[u8; 32]>::from(Sha256::digest(m)) != MISSION_HASH
            || m.get(574..594) != Some(b"PluginManagerInit();".as_slice())
            || b.get(1256..1314) != Some(FIRST_CALL)
        {
            return Err(Error::SourceMismatch);
        }
        Ok(Self {
            plan,
            provenance: Provenance {
                constructor: MissionSpan::new(MissionOrigin::PackageMember(2778), 292..418),
                helper: MissionSpan::new(MissionOrigin::PackageMember(2778), 8974..9121),
                next_unsupported: MissionSpan::new(MissionOrigin::PackageMember(2778), 9069..9086),
                first_registration: MissionSpan::new(
                    MissionOrigin::PackageMember(2778),
                    1256..1314,
                ),
                register_helper: MissionSpan::new(MissionOrigin::PackageMember(2778), 6652..7199),
                second_registration: MissionSpan::new(
                    MissionOrigin::PackageMember(2778),
                    1318..1374,
                ),
            },
            consumed: false,
            first_registration_attempted: false,
            sequence_attempted: false,
            sequence_next: None,
            sequence_completed: false,
            lifecycle_attempted: false,
            lifecycle: None,
            horticulture_attempted: false,
            phase_objects: Vec::new(),
            repairing_attempted: false,
            player_status_attempted: false,
            message_manager_attempted: false,
            lifespan_attempted: false,
            variables_attempted: false,
            objects_interaction_attempted: false,
            recipes_seed_attempted: false,
            recipes_continuation_attempted: false,
            recipes_batch_attempted: false,
            recipes_animation_batch_attempted: false,
            split_prefix_attempted: false,
            recipes_seed: None,
            pending_timers: Rc::new(std::cell::RefCell::new(
                objects_interaction::PendingQueue::default(),
            )),
            global: None,
        })
    }
    pub fn source_plan(&self) -> &'p FactoryPlan<'s> {
        self.plan
    }
    pub fn provenance(&self) -> &Provenance {
        &self.provenance
    }
    /// First unmodeled source call for the current controlled session state.
    pub fn next_unsupported(&self) -> &MissionSpan {
        if let Some(ref span) = self.sequence_next {
            return span;
        }
        if self.global.as_ref().is_some_and(|g| !g.registry.is_empty()) {
            &self.provenance.second_registration
        } else {
            &self.provenance.next_unsupported
        }
    }
    pub fn global(&self) -> Option<&PartialManager> {
        self.global.as_ref()
    }
    pub fn consumed(&self) -> bool {
        self.consumed
    }
    /// Execute only the pinned first call with explicit controlled facts and
    /// caller-owned type resolution. Errors consume this registration attempt.
    pub fn register_first_once(
        &mut self,
        _policy: RegistrationPolicy,
        facts: RoleFacts,
        catalog: &TypeCatalog,
        limits: RegistrationLimits,
    ) -> Result<&PluginType, RegistrationError> {
        if self.first_registration_attempted {
            return Err(RegistrationError::AlreadyAttempted);
        }
        self.first_registration_attempted = true;
        let global = self.global.as_mut().ok_or(RegistrationError::NoManager)?;
        if limits.max_entries > 1 {
            return Err(RegistrationError::InvalidLimit);
        }
        // Both explicit source flags and the default release flag are true.
        // Thus each role/debug gate is bypassed for every supplied combination.
        if !passes_registration(facts, true, true, true) {
            return Err(RegistrationError::Filtered);
        }
        if global.registry.len() >= limits.max_entries {
            return Err(RegistrationError::Capacity);
        }
        let resolved = catalog
            .horticulture
            .as_ref()
            .ok_or(RegistrationError::UnresolvedType)?;
        global
            .registry
            .try_reserve_exact(1)
            .map_err(|_| RegistrationError::Allocation)?;
        global.registry.push(Rc::clone(resolved));
        Ok(global.registry.last().expect("inserted above").as_ref())
    }
    /// Own the isolated partial global and stop before calling `Init`/RegisterPlugin.
    /// Local failures publish no partial global; this is Rust policy, not VM rollback.
    pub fn run_once(&mut self, _policy: Policy, limits: Limits) -> Result<&PartialManager, Error> {
        if self.consumed {
            return Err(Error::AlreadyAttempted);
        }
        self.consumed = true;
        if limits.max_steps > 3 || limits.fail_before_step.is_some_and(|i| i >= 3) {
            return Err(Error::InvalidLimits);
        }
        check(0, limits)?;
        let registry = Vec::new();
        check(1, limits)?;
        let plugins = BTreeMap::new();
        check(2, limits)?;
        self.global = Some(PartialManager {
            registry,
            plugins,
            identity: Rc::new(()),
        });
        Ok(self.global.as_ref().expect("installed above"))
    }
}
fn passes_registration(facts: RoleFacts, client: bool, server: bool, release: bool) -> bool {
    if !client && facts.multiplayer && facts.client {
        return false;
    }
    if !server && facts.multiplayer && facts.server {
        return false;
    }
    if !release && !facts.debug {
        return false;
    }
    true
}
fn check(step: usize, limits: Limits) -> Result<(), Error> {
    if limits.fail_before_step == Some(step) {
        return Err(Error::Injected { completed: step });
    }
    if step >= limits.max_steps {
        return Err(Error::Resource { completed: step });
    }
    Ok(())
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
    fn first_registration_uses_controlled_catalog_and_is_terminal() {
        let root = std::path::PathBuf::from(
            std::env::var_os("DAYZ_C58_REFERENCE").expect("reference root"),
        );
        let bytes = std::fs::read(root.join("dta/scripts.pbo")).unwrap();
        let hash: [u8; 32] = Sha256::digest(&bytes).into();
        let package = SharedPinnedPackage::from_bytes(bytes, &[hash]).unwrap();
        let mission =
            std::fs::read(root.join("mpmissions/dayzOffline.chernarusplus/init.c")).unwrap();
        let source = MissionMainSource::from_shared(mission, package).unwrap();
        let plan = prepare_factory(&source, FactoryLimits::default()).unwrap();
        let base = Limits {
            max_steps: 3,
            fail_before_step: None,
        };
        let profile = RegistrationPolicy::PinnedFirstWithControlledCatalog;
        let limits = RegistrationLimits { max_entries: 1 };
        let mut catalog = TypeCatalog::new();
        catalog.define_horticulture().unwrap();
        assert_eq!(
            catalog.define_horticulture().unwrap_err(),
            CatalogError::AlreadyDefined
        );
        let weak = Rc::downgrade(catalog.horticulture.as_ref().unwrap());
        for bits in 0..16 {
            let facts = RoleFacts {
                multiplayer: bits & 1 != 0,
                client: bits & 2 != 0,
                server: bits & 4 != 0,
                debug: bits & 8 != 0,
            };
            let mut session = PartialSession::prepare(&plan).unwrap();
            session
                .run_once(Policy::FreshIsolatedPartial, base)
                .unwrap();
            let selected = session
                .register_first_once(profile, facts, &catalog, limits)
                .unwrap();
            assert_eq!(selected.name(), "PluginHorticulture");
            assert!(selected.same_type(catalog.horticulture().unwrap()));
            assert_eq!(session.global().unwrap().registered_count(), 1);
            assert_eq!(session.global().unwrap().plugin_count(), 0);
            assert_eq!(session.next_unsupported().range, 1318..1374);
            assert!(
                session
                    .global()
                    .unwrap()
                    .boundary()
                    .contains("remaining Init")
            );
            assert_eq!(
                session
                    .register_first_once(profile, facts, &catalog, limits)
                    .unwrap_err(),
                RegistrationError::AlreadyAttempted
            );
        }
        let facts = RoleFacts {
            multiplayer: true,
            client: false,
            server: true,
            debug: false,
        };
        let mut session = PartialSession::prepare(&plan).unwrap();
        assert_eq!(
            session
                .register_first_once(profile, facts, &catalog, limits)
                .unwrap_err(),
            RegistrationError::NoManager
        );
        session
            .run_once(Policy::FreshIsolatedPartial, base)
            .unwrap();
        assert_eq!(
            session
                .register_first_once(profile, facts, &catalog, limits)
                .unwrap_err(),
            RegistrationError::AlreadyAttempted
        );
        for (catalog_present, max_entries, expected) in [
            (false, 1, RegistrationError::UnresolvedType),
            (true, 0, RegistrationError::Capacity),
            (true, 2, RegistrationError::InvalidLimit),
        ] {
            let mut s = PartialSession::prepare(&plan).unwrap();
            s.run_once(Policy::FreshIsolatedPartial, base).unwrap();
            let empty = TypeCatalog::new();
            let use_catalog = if catalog_present { &catalog } else { &empty };
            assert_eq!(
                s.register_first_once(
                    profile,
                    facts,
                    use_catalog,
                    RegistrationLimits { max_entries }
                )
                .unwrap_err(),
                expected
            );
            assert_eq!(s.global().unwrap().registered_count(), 0);
            assert_eq!(
                s.register_first_once(profile, facts, &catalog, limits)
                    .unwrap_err(),
                RegistrationError::AlreadyAttempted
            );
        }
        let mut retained = PartialSession::prepare(&plan).unwrap();
        retained
            .run_once(Policy::FreshIsolatedPartial, base)
            .unwrap();
        retained
            .register_first_once(profile, facts, &catalog, limits)
            .unwrap();
        drop(catalog);
        assert!(weak.upgrade().is_some());
        assert_eq!(
            retained
                .global()
                .unwrap()
                .registered_type(0)
                .unwrap()
                .name(),
            "PluginHorticulture"
        );
        drop(retained);
        assert!(weak.upgrade().is_none());
        let raw = source
            .shared_package()
            .package()
            .stored_member_at(2778)
            .unwrap();
        assert_eq!(&raw[plan_register_span(&plan)], &raw[6652..7199]);
    }
    fn plan_register_span(plan: &FactoryPlan<'_>) -> std::ops::Range<usize> {
        PartialSession::prepare(plan)
            .unwrap()
            .provenance()
            .register_helper
            .range
            .clone()
    }
    #[test]
    #[ignore = "requires pinned original inputs"]
    fn source_pinned_partial_global_failures_isolation_and_drop() {
        let root = std::path::PathBuf::from(
            std::env::var_os("DAYZ_C58_REFERENCE").expect("reference root"),
        );
        let bytes = std::fs::read(root.join("dta/scripts.pbo")).unwrap();
        let mut altered = bytes.clone();
        altered[11482230 + 320] ^= 1;
        let altered_hash: [u8; 32] = Sha256::digest(&altered).into();
        let altered_package = SharedPinnedPackage::from_bytes(altered, &[altered_hash]);
        let hash: [u8; 32] = Sha256::digest(&bytes).into();
        let package = SharedPinnedPackage::from_bytes(bytes, &[hash]).unwrap();
        let mission =
            std::fs::read(root.join("mpmissions/dayzOffline.chernarusplus/init.c")).unwrap();
        if let Ok(package) = altered_package {
            assert!(MissionMainSource::from_shared(mission.clone(), package).is_err());
        }
        let mut changed = mission.clone();
        changed[0] ^= 1;
        assert!(MissionMainSource::from_shared(changed, package.clone()).is_err());
        let source = MissionMainSource::from_shared(mission, package).unwrap();
        let plan = prepare_factory(&source, FactoryLimits::default()).unwrap();
        let mut session = PartialSession::prepare(&plan).unwrap();
        assert!(std::ptr::eq(session.source_plan().source(), &source));
        assert!(session.global().is_none());
        let good = Limits {
            max_steps: 3,
            fail_before_step: None,
        };
        let state = session
            .run_once(Policy::FreshIsolatedPartial, good)
            .unwrap();
        assert_eq!(state.registered_count(), 0);
        assert_eq!(state.plugin_count(), 0);
        assert!(state.boundary().contains("incomplete"));
        let weak = Rc::downgrade(&state.identity);
        assert!(
            session
                .global()
                .unwrap()
                .same_object(session.global().unwrap())
        );
        assert_eq!(
            session
                .run_once(Policy::FreshIsolatedPartial, good)
                .unwrap_err(),
            Error::AlreadyAttempted
        );
        let mut other = PartialSession::prepare(&plan).unwrap();
        other.run_once(Policy::FreshIsolatedPartial, good).unwrap();
        assert!(
            !session
                .global()
                .unwrap()
                .same_object(other.global().unwrap())
        );
        drop(session);
        assert!(weak.upgrade().is_none());
        for step in 0..3 {
            let mut limited = PartialSession::prepare(&plan).unwrap();
            assert_eq!(
                limited
                    .run_once(
                        Policy::FreshIsolatedPartial,
                        Limits {
                            max_steps: step,
                            fail_before_step: None
                        }
                    )
                    .unwrap_err(),
                Error::Resource { completed: step }
            );
            assert!(limited.global().is_none());
            assert_eq!(
                limited
                    .run_once(Policy::FreshIsolatedPartial, good)
                    .unwrap_err(),
                Error::AlreadyAttempted
            );
            let mut fault = PartialSession::prepare(&plan).unwrap();
            assert_eq!(
                fault
                    .run_once(
                        Policy::FreshIsolatedPartial,
                        Limits {
                            max_steps: 3,
                            fail_before_step: Some(step)
                        }
                    )
                    .unwrap_err(),
                Error::Injected { completed: step }
            );
            assert!(fault.global().is_none());
        }
        let mut invalid = PartialSession::prepare(&plan).unwrap();
        assert_eq!(
            invalid
                .run_once(
                    Policy::FreshIsolatedPartial,
                    Limits {
                        max_steps: 4,
                        fail_before_step: None
                    }
                )
                .unwrap_err(),
            Error::InvalidLimits
        );
        assert!(invalid.consumed() && invalid.global().is_none());
        let span = &other.provenance().first_registration;
        let raw = source
            .shared_package()
            .package()
            .stored_member_at(2778)
            .unwrap();
        assert!(raw[span.range.clone()].starts_with(b"RegisterPlugin( \"PluginHorticulture\""));
        assert_eq!(
            &raw[other.provenance().next_unsupported.range.clone()],
            b"g_Plugins.Init();"
        );
    }
}
