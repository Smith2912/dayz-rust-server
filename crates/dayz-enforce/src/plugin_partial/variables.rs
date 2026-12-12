//! Controlled source-pinned PluginVariables constructor state.
use super::*;

const MEMBER_HASH: [u8; 32] = [
    0x7c, 0x84, 0x74, 0xfb, 0xe0, 0x23, 0xd6, 0xd9, 0x16, 0x40, 0x40, 0xbe, 0xf9, 0x3f, 0x48, 0xc2,
    0xb8, 0x77, 0x61, 0xa3, 0x2a, 0x66, 0x9d, 0xde, 0x4d, 0xea, 0xb9, 0xcd, 0x49, 0x65, 0xdd, 0xaa,
];

#[derive(Debug, Clone, Copy)]
pub enum Policy {
    SourceQualifiedIsolated,
}
#[derive(Debug, Clone, Copy)]
pub struct Limits {
    pub max_phase_objects: usize,
    pub max_entries: usize,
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
}

/// Rust-owned source-derived initial state, not a native instance or lifecycle.
#[derive(Debug)]
pub struct Variables {
    source_type: Rc<PluginType>,
    upstream_lifespan: Rc<lifespan::Lifespan>,
    current_id: i32,
    entries: BTreeMap<i32, String>,
}
impl Variables {
    pub fn source_type(&self) -> &PluginType {
        &self.source_type
    }
    pub fn current_id(&self) -> i32 {
        self.current_id
    }
    pub fn entries(&self) -> &BTreeMap<i32, String> {
        &self.entries
    }
    pub fn lifespan_scope(&self) -> lifespan::ProfileScope {
        self.upstream_lifespan.scope()
    }
    pub fn lifespan_numeric_policy(&self) -> lifespan::Policy {
        self.upstream_lifespan.numeric_policy()
    }
    pub fn lifespan_provenance(&self) -> &str {
        self.upstream_lifespan.provenance()
    }
}
impl PartialManager {
    pub fn variables(&self) -> Option<&Variables> {
        match self.plugins.get("PluginVariables") {
            Some(PluginObject::Variables(v)) => Some(v),
            _ => None,
        }
    }
}
impl PartialSession<'_, '_> {
    /// One terminal attempt after the same retained five-object prefix.
    pub fn construct_variables_once(
        &mut self,
        _policy: Policy,
        limits: Limits,
    ) -> Result<&Variables, Error> {
        if self.variables_attempted {
            return Err(Error::AlreadyAttempted);
        }
        self.variables_attempted = true;
        if !self.sequence_completed || self.lifecycle.is_none() {
            return Err(Error::Prerequisite);
        }
        if limits.max_phase_objects > 64 || limits.max_entries > 64 {
            return Err(Error::InvalidLimits);
        }
        let manager = self.global.as_ref().ok_or(Error::Prerequisite)?;
        let life = match (
            self.phase_objects.as_slice(),
            manager.plugins.get("PluginHorticulture"),
            manager.plugins.get("PluginRepairing"),
            manager.plugins.get("PluginPlayerStatus"),
            manager.plugins.get("PluginMessageManager"),
            manager.plugins.get("PluginLifespan"),
        ) {
            (
                [
                    PluginObject::Horticulture(a),
                    PluginObject::Repairing(b),
                    PluginObject::PlayerStatus(c),
                    PluginObject::MessageManager(d),
                    PluginObject::Lifespan(e),
                ],
                Some(PluginObject::Horticulture(w)),
                Some(PluginObject::Repairing(x)),
                Some(PluginObject::PlayerStatus(y)),
                Some(PluginObject::MessageManager(z)),
                Some(PluginObject::Lifespan(v)),
            ) if Rc::ptr_eq(a, w)
                && Rc::ptr_eq(b, x)
                && Rc::ptr_eq(c, y)
                && Rc::ptr_eq(d, z)
                && Rc::ptr_eq(e, v) =>
            {
                Rc::clone(e)
            }
            _ => return Err(Error::Prerequisite),
        };
        let ty = manager.registry.get(5).ok_or(Error::WrongType)?;
        if ty.name != "PluginVariables"
            || ty.source_chain.len() != 2
            || ty.source_chain[0] != MissionSpan::new(MissionOrigin::PackageMember(2777), 0..43)
            || ty.source_chain[1].origin != MissionOrigin::PackageMember(2718)
            || manager.plugins.contains_key(&ty.name)
        {
            return Err(Error::WrongType);
        }
        let bytes = self
            .plan
            .source()
            .shared_package()
            .package()
            .stored_member_at(2777)
            .map_err(|_| Error::SourceMismatch)?;
        if <[u8; 32]>::from(Sha256::digest(bytes)) != MEMBER_HASH {
            return Err(Error::SourceMismatch);
        }
        if self.phase_objects.len() >= limits.max_phase_objects || limits.max_entries < 2 {
            return Err(Error::Capacity);
        }
        let ty = Rc::clone(ty);
        let mut id = 0_i32;
        let mut entries = BTreeMap::new();
        for name in ["varNote", "varColor"] {
            id = id.checked_add(1).ok_or(Error::Capacity)?;
            entries.insert(id, name.to_owned());
        }
        self.phase_objects
            .try_reserve(1)
            .map_err(|_| Error::Allocation)?;
        let object = Rc::new(Variables {
            source_type: ty,
            upstream_lifespan: life,
            current_id: id,
            entries,
        });
        let manager = self.global.as_mut().ok_or(Error::Prerequisite)?;
        manager.plugins.insert(
            "PluginVariables".into(),
            PluginObject::Variables(Rc::clone(&object)),
        );
        self.phase_objects.push(PluginObject::Variables(object));
        self.sequence_next = Some(MissionSpan::new(
            MissionOrigin::PackageMember(2778),
            4907..4959,
        ));
        Ok(manager
            .variables()
            .expect("controlled object just inserted"))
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
        construction, horticulture,
        lifecycle::LifecyclePolicy,
        message_manager::MessageLimits,
        sequence::{CompileProfile, SequenceLimits, SourceCatalog},
    };
    use dayz_pbo::SharedPinnedPackage;

    struct EmptyHorticulture;
    impl horticulture::ConfigHost for EmptyHorticulture {
        fn provenance(&self) -> &str {
            "synthetic horticulture"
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
    struct SyntheticLifespan {
        scope: lifespan::ProfileScope,
    }
    impl lifespan::ConfigHost for SyntheticLifespan {
        fn provenance(&self) -> &str {
            "synthetic explicitly scoped profile"
        }
        fn scope(&self) -> lifespan::ProfileScope {
            self.scope
        }
        fn children_count(&mut self, p: &str) -> Result<usize, lifespan::HostError> {
            match p {
                "CfgVehicles" => Ok(1),
                "CfgVehicles Survivor" => Ok(0),
                _ => Err(lifespan::HostError::Missing),
            }
        }
        fn child_name(&mut self, p: &str, i: usize) -> Result<String, lifespan::HostError> {
            if p == "CfgVehicles" && i == 0 {
                Ok("Survivor".into())
            } else {
                Err(lifespan::HostError::Missing)
            }
        }
        fn is_kind_of(&mut self, _: &str, p: &str) -> Result<bool, lifespan::HostError> {
            Ok(p == "SurvivorMale_Base")
        }
        fn text_array(&mut self, _: &str) -> Result<Vec<String>, lifespan::HostError> {
            Err(lifespan::HostError::Missing)
        }
        fn text(&mut self, _: &str) -> Result<String, lifespan::HostError> {
            Err(lifespan::HostError::Missing)
        }
    }
    fn ready<'p, 's>(
        plan: &'p FactoryPlan<'s>,
        scope: lifespan::ProfileScope,
        numeric: lifespan::Policy,
    ) -> PartialSession<'p, 's> {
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
        let l = construction::ConstructionLimits {
            max_phase_objects: 4,
            max_icon_entries: 7,
        };
        s.construct_repairing_once(construction::ConstructionPolicy::SourceQualifiedIsolated, l)
            .unwrap();
        s.construct_player_status_once(
            construction::ConstructionPolicy::SourceQualifiedIsolated,
            l,
        )
        .unwrap();
        s.construct_message_manager_once(
            construction::ConstructionPolicy::SourceQualifiedIsolated,
            MessageLimits {
                max_phase_objects: 4,
                max_channels: 100,
            },
        )
        .unwrap();
        s.construct_lifespan_once(
            numeric,
            &mut SyntheticLifespan { scope },
            lifespan::Limits {
                max_phase_objects: 5,
                max_host_calls: 8,
                max_children: 4,
                max_array_items: 8,
                max_records: 8,
                max_string_bytes: 128,
            },
        )
        .unwrap();
        s
    }
    #[test]
    #[ignore = "requires pinned original inputs"]
    fn ordered_variables_preserve_scope_identity_and_failure_state() {
        let root = std::path::PathBuf::from(std::env::var_os("DAYZ_C58_REFERENCE").unwrap());
        let bytes = std::fs::read(root.join("dta/scripts.pbo")).unwrap();
        let hash: [u8; 32] = Sha256::digest(&bytes).into();
        let package = SharedPinnedPackage::from_bytes(bytes, &[hash]).unwrap();
        let mission =
            std::fs::read(root.join("mpmissions/dayzOffline.chernarusplus/init.c")).unwrap();
        let source = MissionMainSource::from_shared(mission, package).unwrap();
        let plan = prepare_factory(&source, FactoryLimits::default()).unwrap();
        let limits = Limits {
            max_phase_objects: 6,
            max_entries: 2,
        };
        let policy = Policy::SourceQualifiedIsolated;
        let mut before = PartialSession::prepare(&plan).unwrap();
        assert_eq!(
            before.construct_variables_once(policy, limits).unwrap_err(),
            Error::Prerequisite
        );
        assert_eq!(
            before.construct_variables_once(policy, limits).unwrap_err(),
            Error::AlreadyAttempted
        );

        for (scope, numeric) in [
            (
                lifespan::ProfileScope::SelectedSourceSlice,
                lifespan::Policy::ControlledBinary32,
            ),
            (
                lifespan::ProfileScope::CompleteDeclaredRoot,
                lifespan::Policy::CompleteControlledProfile,
            ),
        ] {
            let mut s = ready(&plan, scope, numeric);
            s.construct_variables_once(policy, limits).unwrap();
            let manager = s.global().unwrap();
            let v = manager.variables().unwrap();
            assert_eq!(v.current_id(), 2);
            assert_eq!(
                v.entries()
                    .iter()
                    .map(|(k, v)| (*k, v.as_str()))
                    .collect::<Vec<_>>(),
                [(1, "varNote"), (2, "varColor")]
            );
            assert!(
                v.source_type()
                    .same_type(manager.registered_type(5).unwrap())
            );
            assert_eq!(v.lifespan_scope(), scope);
            assert_eq!(v.lifespan_numeric_policy(), numeric);
            assert_eq!(
                v.lifespan_provenance(),
                "synthetic explicitly scoped profile"
            );
            match manager.plugins.get("PluginLifespan") {
                Some(PluginObject::Lifespan(life)) => {
                    assert!(Rc::ptr_eq(life, &v.upstream_lifespan))
                }
                _ => panic!("missing retained Lifespan"),
            }
            assert_eq!(manager.plugin_count(), 6);
            assert_eq!(manager.registered_count(), 11);
            assert_eq!(s.next_unsupported().range, 4907..4959);
            let weak = match (&s.phase_objects[5], manager.plugins.get("PluginVariables")) {
                (PluginObject::Variables(a), Some(PluginObject::Variables(b)))
                    if Rc::ptr_eq(a, b) =>
                {
                    Rc::downgrade(a)
                }
                _ => panic!("object identity mismatch"),
            };
            assert_eq!(
                s.construct_variables_once(policy, limits).unwrap_err(),
                Error::AlreadyAttempted
            );
            drop(s);
            assert!(weak.upgrade().is_none());
        }
        let mut limited = ready(
            &plan,
            lifespan::ProfileScope::SelectedSourceSlice,
            lifespan::Policy::ControlledBinary32,
        );
        assert_eq!(
            limited
                .construct_variables_once(
                    policy,
                    Limits {
                        max_phase_objects: 6,
                        max_entries: 1
                    }
                )
                .unwrap_err(),
            Error::Capacity
        );
        assert_eq!(limited.global().unwrap().plugin_count(), 5);
        assert!(limited.global().unwrap().lifespan().is_some());
        assert_eq!(limited.next_unsupported().range, 4907..4959);
        assert_eq!(
            limited
                .construct_variables_once(policy, limits)
                .unwrap_err(),
            Error::AlreadyAttempted
        );

        let mut phase_limited = ready(
            &plan,
            lifespan::ProfileScope::SelectedSourceSlice,
            lifespan::Policy::ControlledBinary32,
        );
        assert_eq!(
            phase_limited
                .construct_variables_once(
                    policy,
                    Limits {
                        max_phase_objects: 5,
                        max_entries: 2
                    }
                )
                .unwrap_err(),
            Error::Capacity
        );
        assert_eq!(phase_limited.global().unwrap().plugin_count(), 5);
        assert_eq!(phase_limited.next_unsupported().range, 4907..4959);

        let mut wrong = ready(
            &plan,
            lifespan::ProfileScope::SelectedSourceSlice,
            lifespan::Policy::ControlledBinary32,
        );
        wrong.global.as_mut().unwrap().registry.swap(5, 6);
        assert_eq!(
            wrong.construct_variables_once(policy, limits).unwrap_err(),
            Error::WrongType
        );
        assert_eq!(wrong.global().unwrap().plugin_count(), 5);

        let mut missing = ready(
            &plan,
            lifespan::ProfileScope::SelectedSourceSlice,
            lifespan::Policy::ControlledBinary32,
        );
        missing
            .global
            .as_mut()
            .unwrap()
            .plugins
            .remove("PluginLifespan");
        assert_eq!(
            missing
                .construct_variables_once(policy, limits)
                .unwrap_err(),
            Error::Prerequisite
        );
        assert_eq!(missing.phase_objects.len(), 5);
    }
}
