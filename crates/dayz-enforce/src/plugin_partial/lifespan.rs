//! Controlled, bounded Lifespan loader over an explicit ordered config host.
use super::*;

/// The host asserts that root enumeration covers its whole named profile, not
/// a silently selected subset. This does not prove native merged configuration.
pub trait ConfigHost {
    fn provenance(&self) -> &str;
    fn scope(&self) -> ProfileScope;
    fn children_count(&mut self, path: &str) -> Result<usize, HostError>;
    fn child_name(&mut self, path: &str, index: usize) -> Result<String, HostError>;
    fn is_kind_of(&mut self, name: &str, parent: &str) -> Result<bool, HostError>;
    fn text_array(&mut self, path: &str) -> Result<Vec<String>, HostError>;
    fn text(&mut self, path: &str) -> Result<String, HostError>;
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProfileScope {
    /// Caller asserts every child of its explicitly named declared root.
    CompleteDeclaredRoot,
    /// Deliberately filtered source-data slice; not a complete root.
    SelectedSourceSlice,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HostError {
    Missing,
    Unsupported,
    Failed,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Policy {
    CompleteControlledProfile,
    /// Evaluate the source expression with controlled Rust binary32.
    ControlledBinary32,
}
#[derive(Debug, Clone, Copy)]
pub struct Limits {
    pub max_phase_objects: usize,
    pub max_host_calls: usize,
    pub max_children: usize,
    pub max_array_items: usize,
    pub max_records: usize,
    pub max_string_bytes: usize,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Error {
    AlreadyAttempted,
    Prerequisite,
    WrongType,
    SourceMismatch,
    InvalidLimits,
    Capacity,
    Allocation,
    InvalidName,
    EmptyRootUnsupported,
    UnsupportedThreshold,
    Host(HostError),
}
#[derive(Debug, Clone, PartialEq)]
pub struct LifespanLevel {
    pub level: i32,
    pub threshold: f32,
    pub texture: String,
    pub material: String,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BloodyHands {
    pub normal: String,
    pub bloody: String,
}

#[derive(Debug, PartialEq, Eq, PartialOrd, Ord)]
struct PlayerToken;
#[derive(Debug)]
pub struct Lifespan {
    source_type: Rc<PluginType>,
    provenance: String,
    scope: ProfileScope,
    policy: Policy,
    levels: BTreeMap<String, Vec<LifespanLevel>>,
    bloody_hands: BTreeMap<String, BloodyHands>,
    player_levels: BTreeMap<PlayerToken, LifespanLevel>,
    blood_types: BTreeMap<PlayerToken, i32>,
    fake_playtime: i32,
}
impl Lifespan {
    pub fn source_type(&self) -> &PluginType {
        &self.source_type
    }
    pub fn provenance(&self) -> &str {
        &self.provenance
    }
    pub fn scope(&self) -> ProfileScope {
        self.scope
    }
    pub fn numeric_policy(&self) -> Policy {
        self.policy
    }
    pub fn levels(&self) -> &BTreeMap<String, Vec<LifespanLevel>> {
        &self.levels
    }
    pub fn bloody_hands(&self) -> &BTreeMap<String, BloodyHands> {
        &self.bloody_hands
    }
    pub fn player_map_len(&self) -> usize {
        self.player_levels.len()
    }
    pub fn blood_type_map_len(&self) -> usize {
        self.blood_types.len()
    }
    pub fn fake_playtime(&self) -> i32 {
        self.fake_playtime
    }
}
impl PartialManager {
    pub fn lifespan(&self) -> Option<&Lifespan> {
        match self.plugins.get("PluginLifespan") {
            Some(PluginObject::Lifespan(v)) => Some(v),
            _ => None,
        }
    }
}
struct Reader<'a, H> {
    host: &'a mut H,
    limits: Limits,
    calls: usize,
    records: usize,
}
impl<H: ConfigHost> Reader<'_, H> {
    fn call(&mut self) -> Result<(), Error> {
        if self.calls >= self.limits.max_host_calls {
            return Err(Error::Capacity);
        }
        self.calls += 1;
        Ok(())
    }
    fn count(&mut self, path: &str) -> Result<usize, Error> {
        self.call()?;
        let n = self.host.children_count(path).map_err(Error::Host)?;
        if n > self.limits.max_children {
            return Err(Error::Capacity);
        }
        Ok(n)
    }
    fn name(&mut self, path: &str, i: usize) -> Result<String, Error> {
        self.call()?;
        let s = self.host.child_name(path, i).map_err(Error::Host)?;
        self.check_string(&s)?;
        if s.chars().any(char::is_whitespace) {
            return Err(Error::InvalidName);
        }
        Ok(s)
    }
    fn kind(&mut self, name: &str, parent: &str) -> Result<bool, Error> {
        self.call()?;
        self.host.is_kind_of(name, parent).map_err(Error::Host)
    }
    fn text(&mut self, path: &str) -> Result<String, Error> {
        self.call()?;
        let s = self.host.text(path).map_err(Error::Host)?;
        self.check_string(&s)?;
        Ok(s)
    }
    fn array(&mut self, path: &str) -> Result<Vec<String>, Error> {
        self.call()?;
        let a = self.host.text_array(path).map_err(Error::Host)?;
        if a.len() > self.limits.max_array_items {
            return Err(Error::Capacity);
        }
        for s in &a {
            self.check_string(s)?;
        }
        Ok(a)
    }
    fn check_string(&self, s: &str) -> Result<(), Error> {
        if s.len() > self.limits.max_string_bytes {
            Err(Error::Capacity)
        } else {
            Ok(())
        }
    }
    fn path(&self, path: &str, name: &str) -> Result<String, Error> {
        let size = path
            .len()
            .checked_add(1)
            .and_then(|v| v.checked_add(name.len()))
            .ok_or(Error::Capacity)?;
        if size > self.limits.max_string_bytes {
            return Err(Error::Capacity);
        }
        Ok(format!("{path} {name}"))
    }
    fn record(&mut self, n: usize) -> Result<(), Error> {
        self.records = self.records.checked_add(n).ok_or(Error::Capacity)?;
        if self.records > self.limits.max_records {
            return Err(Error::Capacity);
        }
        Ok(())
    }
}

impl PartialSession<'_, '_> {
    pub fn construct_lifespan_once<H: ConfigHost>(
        &mut self,
        policy: Policy,
        host: &mut H,
        limits: Limits,
    ) -> Result<&Lifespan, Error> {
        if self.lifespan_attempted {
            return Err(Error::AlreadyAttempted);
        }
        self.lifespan_attempted = true;
        if !self.sequence_completed || self.lifecycle.is_none() {
            return Err(Error::Prerequisite);
        }
        if limits.max_phase_objects > 64
            || limits.max_host_calls > 1_000_000
            || limits.max_children > 100_000
            || limits.max_array_items > 4096
            || limits.max_records > 100_000
            || limits.max_string_bytes > 65536
        {
            return Err(Error::InvalidLimits);
        }
        let manager = self.global.as_ref().ok_or(Error::Prerequisite)?;
        match (
            self.phase_objects.as_slice(),
            manager.plugins.get("PluginHorticulture"),
            manager.plugins.get("PluginRepairing"),
            manager.plugins.get("PluginPlayerStatus"),
            manager.plugins.get("PluginMessageManager"),
        ) {
            (
                [
                    PluginObject::Horticulture(a),
                    PluginObject::Repairing(b),
                    PluginObject::PlayerStatus(c),
                    PluginObject::MessageManager(d),
                ],
                Some(PluginObject::Horticulture(w)),
                Some(PluginObject::Repairing(x)),
                Some(PluginObject::PlayerStatus(y)),
                Some(PluginObject::MessageManager(z)),
            ) if Rc::ptr_eq(a, w) && Rc::ptr_eq(b, x) && Rc::ptr_eq(c, y) && Rc::ptr_eq(d, z) => {}
            _ => return Err(Error::Prerequisite),
        }
        let ty = manager.registry.get(4).ok_or(Error::WrongType)?;
        if ty.name != "PluginLifespan"
            || ty.source_chain.len() != 2
            || ty.source_chain[0] != MissionSpan::new(MissionOrigin::PackageMember(2765), 439..481)
            || ty.source_chain[1].origin != MissionOrigin::PackageMember(2718)
            || manager.plugins.contains_key(&ty.name)
        {
            return Err(Error::WrongType);
        }
        let package = self.plan.source().shared_package().package();
        for (index, hash) in [
            (
                2765,
                "fb482e0380b33a4fda196b0cf41396b3b469c6ca72d283039fe57d5407393030",
            ),
            (
                256,
                "81adad304e1462b7d027a5feaf69ad0255c5b618ae357a596d8aef525493af98",
            ),
            (
                625,
                "4b701e71f46a88bbe32e1e3c3dd1cac6970de5a42af7312d1bb636f3c86314e9",
            ),
            (
                558,
                "6f319120acfd2b7db0aa64f9d6250276904e54e36b5b28b8ab2c97b6cbbf0f84",
            ),
        ] {
            let raw = package
                .stored_member_at(index)
                .map_err(|_| Error::SourceMismatch)?;
            if format!("{:x}", Sha256::digest(raw)) != hash {
                return Err(Error::SourceMismatch);
            }
        }
        if self.phase_objects.len() >= limits.max_phase_objects {
            return Err(Error::Capacity);
        }
        let provenance = host.provenance();
        if provenance.is_empty() || provenance.len() > limits.max_string_bytes {
            return Err(Error::InvalidLimits);
        }
        let provenance = provenance.to_owned();
        let scope = host.scope();
        let ty = Rc::clone(ty);
        let mut r = Reader {
            host,
            limits,
            calls: 0,
            records: 0,
        };
        let mut levels = BTreeMap::new();
        let mut bloody_hands = BTreeMap::new();
        let root = "CfgVehicles";
        let root_count = r.count(root)?;
        if root_count == 0 {
            return Err(Error::EmptyRootUnsupported);
        }
        for i in 0..root_count {
            let name = r.name(root, i)?;
            if name.is_empty() || name == "access" {
                continue;
            }
            if !r.kind(&name, "SurvivorMale_Base")? && !r.kind(&name, "SurvivorFemale_Base")? {
                continue;
            }
            let class_path = r.path(root, &name)?;
            for j in 0..r.count(&class_path)? {
                let member = r.name(&class_path, j)?;
                let member_path = r.path(&class_path, &member)?;
                if member == "Lifespan" {
                    for k in 0..r.count(&member_path)? {
                        let subsection = r.name(&member_path, k)?;
                        let section_path = r.path(&member_path, &subsection)?;
                        if subsection == "Beard" {
                            for l in 0..r.count(&section_path)? {
                                let field = r.name(&section_path, l)?;
                                let field_path = r.path(&section_path, &field)?;
                                if field == "mat" {
                                    let materials = r.array(&field_path)?;
                                    let count = materials.len() / 2;
                                    if count == 1
                                        || (count > 1
                                            && policy == Policy::CompleteControlledProfile
                                            && !(count - 1).is_power_of_two())
                                    {
                                        return Err(Error::UnsupportedThreshold);
                                    }
                                    r.record(count)?;
                                    let mut set = Vec::new();
                                    set.try_reserve_exact(count)
                                        .map_err(|_| Error::Allocation)?;
                                    for m in 0..count {
                                        // Exact-only policy limits denominators to powers of
                                        // two; binary32 policy deliberately permits rounding.
                                        let threshold = (((m as f32) / ((count - 1) as f32))
                                            * 240.0_f32)
                                            + 0.0_f32;
                                        if !threshold.is_finite() {
                                            return Err(Error::UnsupportedThreshold);
                                        }
                                        set.push(LifespanLevel {
                                            level: m as i32,
                                            threshold,
                                            texture: materials[m * 2].clone(),
                                            material: materials[m * 2 + 1].clone(),
                                        });
                                    }
                                    if !set.is_empty() {
                                        levels.insert(name.clone(), set);
                                    }
                                }
                            }
                        }
                    }
                } else if member == "BloodyHands" {
                    let normal_path = r.path(&member_path, "mat_normal")?;
                    let bloody_path = r.path(&member_path, "mat_blood")?;
                    let normal = r.text(&normal_path)?;
                    let bloody = r.text(&bloody_path)?;
                    r.record(1)?;
                    bloody_hands.insert(name.clone(), BloodyHands { normal, bloody });
                }
            }
        }
        self.phase_objects
            .try_reserve(1)
            .map_err(|_| Error::Allocation)?;
        // This controlled policy creates the player maps only after successful loading.
        let object = Rc::new(Lifespan {
            source_type: ty,
            provenance,
            scope,
            policy,
            levels,
            bloody_hands,
            player_levels: BTreeMap::new(),
            blood_types: BTreeMap::new(),
            fake_playtime: 0,
        });
        let manager = self.global.as_mut().ok_or(Error::Prerequisite)?;
        manager.plugins.insert(
            "PluginLifespan".into(),
            PluginObject::Lifespan(Rc::clone(&object)),
        );
        self.phase_objects.push(PluginObject::Lifespan(object));
        self.sequence_next = Some(MissionSpan::new(
            MissionOrigin::PackageMember(2778),
            4907..4959,
        ));
        Ok(manager.lifespan().expect("controlled object just inserted"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mission_entry::{
        MissionMainSource,
        factory::{FactoryLimits, FactoryPlan, prepare_factory},
    };
    use crate::plugin_partial::{
        construction::{ConstructionLimits, ConstructionPolicy},
        horticulture,
        lifecycle::LifecyclePolicy,
        message_manager::MessageLimits,
        sequence::{CompileProfile, SequenceLimits, SourceCatalog},
    };
    use dayz_pbo::SharedPinnedPackage;

    struct EmptyHorticulture;
    impl horticulture::ConfigHost for EmptyHorticulture {
        fn provenance(&self) -> &str {
            "empty test horticulture"
        }
        fn children_count(&mut self, _: &str) -> Result<usize, horticulture::ConfigError> {
            Ok(0)
        }
        fn child_name(&mut self, _: &str, _: usize) -> Result<String, horticulture::ConfigError> {
            Err(horticulture::ConfigError::Missing)
        }
        fn text(&mut self, _: &str) -> Result<String, horticulture::ConfigError> {
            Err(horticulture::ConfigError::Missing)
        }
    }
    fn ready<'p, 's>(plan: &'p FactoryPlan<'s>) -> PartialSession<'p, 's> {
        let mut s = PartialSession::prepare(plan).unwrap();
        s.run_once(
            super::super::Policy::FreshIsolatedPartial,
            super::super::Limits {
                max_steps: 3,
                fail_before_step: None,
            },
        )
        .unwrap();
        let mut catalog = SourceCatalog::new(plan).unwrap();
        s.register_sequence_once(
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
            &mut catalog,
            SequenceLimits {
                max_calls: 64,
                max_entries: 64,
                max_scan_bytes: 1024 * 1024 * 1024,
            },
        )
        .unwrap();
        s.insert_lifecycle_once(LifecyclePolicy::IsolatedEmptyManager)
            .unwrap();
        s.construct_horticulture_once(
            horticulture::ConstructionPolicy::PinnedSourceIsolated,
            &mut EmptyHorticulture,
            horticulture::ConstructionLimits {
                max_host_calls: 8,
                max_children: 8,
                max_materials: 8,
                max_string_bytes: 128,
            },
        )
        .unwrap();
        let l = ConstructionLimits {
            max_phase_objects: 4,
            max_icon_entries: 7,
        };
        s.construct_repairing_once(ConstructionPolicy::SourceQualifiedIsolated, l)
            .unwrap();
        s.construct_player_status_once(ConstructionPolicy::SourceQualifiedIsolated, l)
            .unwrap();
        s.construct_message_manager_once(
            ConstructionPolicy::SourceQualifiedIsolated,
            MessageLimits {
                max_phase_objects: 4,
                max_channels: 100,
            },
        )
        .unwrap();
        s
    }
    struct Host {
        log: Vec<String>,
        materials: Vec<String>,
        fail_blood: bool,
        scope: ProfileScope,
    }
    impl ConfigHost for Host {
        fn provenance(&self) -> &str {
            if self.scope == ProfileScope::SelectedSourceSlice {
                "selected synthetic slice"
            } else {
                "complete synthetic profile"
            }
        }
        fn scope(&self) -> ProfileScope {
            self.scope
        }
        fn children_count(&mut self, p: &str) -> Result<usize, HostError> {
            self.log.push(format!("count:{p}"));
            match p {
                "CfgVehicles" => Ok(3),
                "CfgVehicles Male" => Ok(0),
                "CfgVehicles Female" => Ok(2),
                "CfgVehicles Female Lifespan" => Ok(1),
                "CfgVehicles Female Lifespan Beard" => Ok(1),
                _ => Err(HostError::Missing),
            }
        }
        fn child_name(&mut self, p: &str, i: usize) -> Result<String, HostError> {
            self.log.push(format!("name:{p}:{i}"));
            match (p, i) {
                ("CfgVehicles", 0) => Ok("access"),
                ("CfgVehicles", 1) => Ok("Male"),
                ("CfgVehicles", 2) => Ok("Female"),
                ("CfgVehicles Female", 0) => Ok("Lifespan"),
                ("CfgVehicles Female", 1) => Ok("BloodyHands"),
                ("CfgVehicles Female Lifespan", 0) => Ok("Beard"),
                ("CfgVehicles Female Lifespan Beard", 0) => Ok("mat"),
                _ => Err(HostError::Missing),
            }
            .map(str::to_owned)
        }
        fn is_kind_of(&mut self, n: &str, p: &str) -> Result<bool, HostError> {
            self.log.push(format!("kind:{n}:{p}"));
            Ok((n == "Male" && p == "SurvivorMale_Base")
                || (n == "Female" && p == "SurvivorFemale_Base"))
        }
        fn text_array(&mut self, p: &str) -> Result<Vec<String>, HostError> {
            self.log.push(format!("array:{p}"));
            Ok(self.materials.clone())
        }
        fn text(&mut self, p: &str) -> Result<String, HostError> {
            self.log.push(format!("text:{p}"));
            if p.ends_with("mat_normal") {
                Ok("normal".into())
            } else if p.ends_with("mat_blood") && !self.fail_blood {
                Ok("blood".into())
            } else {
                Err(HostError::Unsupported)
            }
        }
    }
    #[test]
    #[ignore = "requires pinned original inputs"]
    fn source_order_bounded_data_and_terminal_retention() {
        let root = std::path::PathBuf::from(std::env::var_os("DAYZ_C58_REFERENCE").unwrap());
        let bytes = std::fs::read(root.join("dta/scripts.pbo")).unwrap();
        let hash: [u8; 32] = Sha256::digest(&bytes).into();
        let package = SharedPinnedPackage::from_bytes(bytes, &[hash]).unwrap();
        let mission =
            std::fs::read(root.join("mpmissions/dayzOffline.chernarusplus/init.c")).unwrap();
        let source = MissionMainSource::from_shared(mission, package).unwrap();
        let plan = prepare_factory(&source, FactoryLimits::default()).unwrap();
        let limits = Limits {
            max_phase_objects: 5,
            max_host_calls: 100,
            max_children: 10,
            max_array_items: 16,
            max_records: 16,
            max_string_bytes: 256,
        };
        let mut before = PartialSession::prepare(&plan).unwrap();
        let mut untouched = Host {
            log: Vec::new(),
            materials: Vec::new(),
            fail_blood: false,
            scope: ProfileScope::CompleteDeclaredRoot,
        };
        assert_eq!(
            before
                .construct_lifespan_once(Policy::CompleteControlledProfile, &mut untouched, limits)
                .unwrap_err(),
            Error::Prerequisite
        );
        assert!(untouched.log.is_empty());
        assert_eq!(
            before
                .construct_lifespan_once(Policy::CompleteControlledProfile, &mut untouched, limits)
                .unwrap_err(),
            Error::AlreadyAttempted
        );
        for mode in 0..12 {
            let mut session = ready(&plan);
            let materials = match mode {
                0 => vec!["t0", "m0", "t1", "m1", "ignored-tail"],
                1 => vec![],
                2 => vec!["t0", "m0"],
                9 => vec!["t0", "m0"],
                10 => vec!["t0", "m0", "t1", "m1", "t2", "m2"],
                7 | 8 => vec!["t0", "m0", "t1", "m1", "t2", "m2", "t3", "m3"],
                _ => vec!["t0", "m0", "t1", "m1"],
            }
            .into_iter()
            .map(str::to_owned)
            .collect();
            let mut host = Host {
                log: Vec::new(),
                materials,
                fail_blood: mode == 3,
                scope: if mode == 11 {
                    ProfileScope::SelectedSourceSlice
                } else {
                    ProfileScope::CompleteDeclaredRoot
                },
            };
            if mode == 5 {
                session.global.as_mut().unwrap().registry.swap(4, 5);
            }
            if mode == 6 {
                session
                    .global
                    .as_mut()
                    .unwrap()
                    .plugins
                    .remove("PluginMessageManager");
            }
            let selected_limits = if mode == 4 {
                Limits {
                    max_host_calls: 2,
                    ..limits
                }
            } else {
                limits
            };
            let policy = if mode == 8 || mode == 9 {
                Policy::ControlledBinary32
            } else {
                Policy::CompleteControlledProfile
            };
            let result = session.construct_lifespan_once(policy, &mut host, selected_limits);
            if mode >= 2 && mode != 8 && mode != 10 && mode != 11 {
                let expected = match mode {
                    2 => Error::UnsupportedThreshold,
                    3 => Error::Host(HostError::Unsupported),
                    4 => Error::Capacity,
                    5 => Error::WrongType,
                    6 => Error::Prerequisite,
                    _ => Error::UnsupportedThreshold,
                };
                assert_eq!(result.unwrap_err(), expected);
                assert_eq!(
                    session.global().unwrap().plugin_count(),
                    if mode == 6 { 3 } else { 4 }
                );
                if mode != 6 {
                    assert!(session.global().unwrap().message_manager().is_some());
                }
                assert_eq!(session.next_unsupported().range, 4907..4959);
                assert_eq!(
                    session
                        .construct_lifespan_once(
                            Policy::CompleteControlledProfile,
                            &mut host,
                            limits
                        )
                        .unwrap_err(),
                    Error::AlreadyAttempted
                );
                continue;
            }
            let life = result.unwrap();
            assert_eq!(
                life.provenance(),
                if mode == 11 {
                    "selected synthetic slice"
                } else {
                    "complete synthetic profile"
                }
            );
            assert_eq!(
                life.scope(),
                if mode == 11 {
                    ProfileScope::SelectedSourceSlice
                } else {
                    ProfileScope::CompleteDeclaredRoot
                }
            );
            assert_eq!(life.numeric_policy(), policy);
            assert_eq!(
                life.bloody_hands().get("Female"),
                Some(&BloodyHands {
                    normal: "normal".into(),
                    bloody: "blood".into()
                })
            );
            if mode == 0 {
                assert_eq!(
                    life.levels().get("Female").unwrap(),
                    &vec![
                        LifespanLevel {
                            level: 0,
                            threshold: 0.0,
                            texture: "t0".into(),
                            material: "m0".into()
                        },
                        LifespanLevel {
                            level: 1,
                            threshold: 240.0,
                            texture: "t1".into(),
                            material: "m1".into()
                        },
                    ]
                );
            } else if mode == 11 {
                assert_eq!(life.levels().get("Female").unwrap().len(), 2);
            } else if mode == 10 {
                assert_eq!(
                    life.levels()
                        .get("Female")
                        .unwrap()
                        .iter()
                        .map(|r| r.threshold)
                        .collect::<Vec<_>>(),
                    vec![0.0, 120.0, 240.0]
                );
            } else if mode == 8 {
                let records = life.levels().get("Female").unwrap();
                assert_eq!(
                    records.iter().map(|r| r.threshold).collect::<Vec<_>>(),
                    vec![0.0, 80.0, 160.0, 240.0]
                );
                assert_eq!(
                    records.iter().map(|r| r.level).collect::<Vec<_>>(),
                    vec![0, 1, 2, 3]
                );
                assert_eq!(
                    records
                        .iter()
                        .map(|r| (&*r.texture, &*r.material))
                        .collect::<Vec<_>>(),
                    vec![("t0", "m0"), ("t1", "m1"), ("t2", "m2"), ("t3", "m3")]
                );
            } else {
                assert!(life.levels().is_empty());
            }
            assert_eq!(
                (
                    life.player_map_len(),
                    life.blood_type_map_len(),
                    life.fake_playtime()
                ),
                (0, 0, 0)
            );
            assert_eq!(
                host.log,
                [
                    "count:CfgVehicles",
                    "name:CfgVehicles:0",
                    "name:CfgVehicles:1",
                    "kind:Male:SurvivorMale_Base",
                    "count:CfgVehicles Male",
                    "name:CfgVehicles:2",
                    "kind:Female:SurvivorMale_Base",
                    "kind:Female:SurvivorFemale_Base",
                    "count:CfgVehicles Female",
                    "name:CfgVehicles Female:0",
                    "count:CfgVehicles Female Lifespan",
                    "name:CfgVehicles Female Lifespan:0",
                    "count:CfgVehicles Female Lifespan Beard",
                    "name:CfgVehicles Female Lifespan Beard:0",
                    "array:CfgVehicles Female Lifespan Beard mat",
                    "name:CfgVehicles Female:1",
                    "text:CfgVehicles Female BloodyHands mat_normal",
                    "text:CfgVehicles Female BloodyHands mat_blood"
                ]
            );
            let manager = session.global().unwrap();
            assert!(
                manager
                    .lifespan()
                    .unwrap()
                    .source_type()
                    .same_type(manager.registered_type(4).unwrap())
            );
            let weak = match (
                &session.phase_objects[4],
                manager.plugins.get("PluginLifespan"),
            ) {
                (PluginObject::Lifespan(a), Some(PluginObject::Lifespan(b)))
                    if Rc::ptr_eq(a, b) =>
                {
                    Rc::downgrade(a)
                }
                _ => panic!("mismatched retained object"),
            };
            assert_eq!(manager.plugin_count(), 5);
            drop(session);
            assert!(weak.upgrade().is_none());
        }
    }
}
