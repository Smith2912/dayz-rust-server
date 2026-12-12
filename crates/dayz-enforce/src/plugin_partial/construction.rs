//! Ordered, controlled construction of source-qualified partial plugin objects.
//! These Rust objects are not native Spawn, VM initialization or readiness.
use super::*;

const REPAIR_HASH: [u8; 32] = [
    0xdc, 0xba, 0x7e, 0xcc, 0xfc, 0x91, 0x82, 0xe1, 0x11, 0x0f, 0x4e, 0x55, 0x42, 0xc2, 0xa4, 0x93,
    0xf2, 0x9d, 0xec, 0x11, 0x38, 0xbd, 0xef, 0xaf, 0x6c, 0x8c, 0x11, 0x9f, 0xcb, 0xbc, 0x0b, 0xbc,
];
const STATUS_HASH: [u8; 32] = [
    0xea, 0xfa, 0xc5, 0x94, 0xc7, 0x20, 0x91, 0x54, 0x26, 0x14, 0x0e, 0xd7, 0xf6, 0x71, 0xc6, 0x4f,
    0x71, 0xd7, 0x40, 0x8b, 0xa7, 0x98, 0xd9, 0x16, 0xe5, 0x2d, 0xb1, 0xc9, 0x20, 0x76, 0x7d, 0x03,
];
const HUD_CONSTANTS_HASH: [u8; 32] = [
    0x29, 0x82, 0x6b, 0x6f, 0xdd, 0x95, 0x88, 0xe0, 0x96, 0xd8, 0x3b, 0x2f, 0x60, 0xf1, 0x4a, 0x81,
    0x6d, 0x01, 0x0f, 0xdc, 0xad, 0x0e, 0x68, 0xc5, 0xf4, 0x1c, 0x13, 0x95, 0x72, 0x3d, 0x8d, 0xc8,
];
const TOOLS_HASH: [u8; 32] = [
    0x60, 0x05, 0x0a, 0x00, 0x79, 0xa4, 0x34, 0x56, 0x8b, 0x23, 0x10, 0x66, 0x26, 0x08, 0xb5, 0xa3,
    0x29, 0x59, 0xad, 0xe1, 0x9c, 0xfc, 0xc7, 0xcc, 0x25, 0x93, 0xf5, 0x59, 0x74, 0xcd, 0x2a, 0x84,
];
const ICONS: [(i32, &str); 7] = [
    (2, "iconHunger"),
    (1, "iconThirsty"),
    (6, "iconHealth"),
    (13, "iconBacteria"),
    (11, "iconBlood"),
    (7, "iconTemperature"),
    (5, "iconFracture"),
];

#[derive(Debug, Clone, Copy)]
pub enum ConstructionPolicy {
    SourceQualifiedIsolated,
}

/// Bounds logical retained objects, not allocator overhead or process RSS.
#[derive(Debug, Clone, Copy)]
pub struct ConstructionLimits {
    pub max_phase_objects: usize,
    pub max_icon_entries: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConstructionError {
    AlreadyAttempted,
    Prerequisite,
    WrongType,
    SourceMismatch,
    InvalidLimits,
    Capacity,
    Allocation,
}

/// No derived fields/constructor are declared in the pinned Repairing member.
/// This is a Rust owned object, not proof that its base construction is inert.
#[derive(Debug)]
pub struct Repairing {
    source_type: Rc<PluginType>,
}
impl Repairing {
    pub fn source_type(&self) -> &PluginType {
        &self.source_type
    }
}

/// Logical multimap state with explicitly controlled empty backing policy.
#[derive(Debug)]
pub struct PlayerStatus {
    source_type: Rc<PluginType>,
    labels: Vec<(i32, Vec<String>)>,
    index_colors: Vec<(i32, Vec<i32>)>,
    icons: Vec<(i32, Vec<&'static str>)>,
}
impl PlayerStatus {
    pub fn source_type(&self) -> &PluginType {
        &self.source_type
    }
    pub fn label_key_count(&self) -> usize {
        self.labels.len()
    }
    pub fn index_color_key_count(&self) -> usize {
        self.index_colors.len()
    }
    pub fn icon_mappings(&self) -> &[(i32, Vec<&'static str>)] {
        &self.icons
    }
}

impl PartialManager {
    pub fn player_status(&self) -> Option<&PlayerStatus> {
        match self.plugins.get("PluginPlayerStatus") {
            Some(PluginObject::PlayerStatus(v)) => Some(v),
            _ => None,
        }
    }
    pub fn repairing(&self) -> Option<&Repairing> {
        match self.plugins.get("PluginRepairing") {
            Some(PluginObject::Repairing(v)) => Some(v),
            _ => None,
        }
    }
}

impl PartialSession<'_, '_> {
    /// A consumed one-attempt policy. The first Horticulture object must still
    /// be the identical object in both the manager and spawn-pass list.
    pub fn construct_repairing_once(
        &mut self,
        _policy: ConstructionPolicy,
        limits: ConstructionLimits,
    ) -> Result<&Repairing, ConstructionError> {
        if self.repairing_attempted {
            return Err(ConstructionError::AlreadyAttempted);
        }
        self.repairing_attempted = true;
        if !self.sequence_completed || self.lifecycle.is_none() {
            return Err(ConstructionError::Prerequisite);
        }
        if limits.max_phase_objects > 64 || limits.max_icon_entries > 64 {
            return Err(ConstructionError::InvalidLimits);
        }
        let manager = self
            .global
            .as_ref()
            .ok_or(ConstructionError::Prerequisite)?;
        match (
            self.phase_objects.as_slice(),
            manager.plugins.get("PluginHorticulture"),
        ) {
            ([PluginObject::Horticulture(a)], Some(PluginObject::Horticulture(b)))
                if Rc::ptr_eq(a, b) => {}
            _ => return Err(ConstructionError::Prerequisite),
        }
        let ty = manager
            .registry
            .get(1)
            .ok_or(ConstructionError::WrongType)?;
        if ty.name != "PluginRepairing"
            || ty.source_chain.len() != 2
            || ty.source_chain[0] != MissionSpan::new(MissionOrigin::PackageMember(2772), 0..43)
            || ty.source_chain[1].origin != MissionOrigin::PackageMember(2718)
            || manager.plugins.contains_key(&ty.name)
        {
            return Err(ConstructionError::WrongType);
        }
        let raw = self
            .plan
            .source()
            .shared_package()
            .package()
            .stored_member_at(2772)
            .map_err(|_| ConstructionError::SourceMismatch)?;
        if <[u8; 32]>::from(Sha256::digest(raw)) != REPAIR_HASH {
            return Err(ConstructionError::SourceMismatch);
        }
        if self.phase_objects.len() >= limits.max_phase_objects {
            return Err(ConstructionError::Capacity);
        }
        let ty = Rc::clone(ty);
        self.phase_objects
            .try_reserve(1)
            .map_err(|_| ConstructionError::Allocation)?;
        let object = Rc::new(Repairing { source_type: ty });
        let manager = self
            .global
            .as_mut()
            .ok_or(ConstructionError::Prerequisite)?;
        manager.plugins.insert(
            "PluginRepairing".into(),
            PluginObject::Repairing(Rc::clone(&object)),
        );
        self.phase_objects.push(PluginObject::Repairing(object));
        self.sequence_next = Some(MissionSpan::new(
            MissionOrigin::PackageMember(2778),
            4907..4959,
        ));
        Ok(manager
            .repairing()
            .expect("controlled object just inserted"))
    }
}

impl PartialSession<'_, '_> {
    /// Require both retained preceding objects; never skip a failed Repairing
    /// attempt or execute the later OnInit loop.
    pub fn construct_player_status_once(
        &mut self,
        _policy: ConstructionPolicy,
        limits: ConstructionLimits,
    ) -> Result<&PlayerStatus, ConstructionError> {
        if self.player_status_attempted {
            return Err(ConstructionError::AlreadyAttempted);
        }
        self.player_status_attempted = true;
        if !self.sequence_completed || self.lifecycle.is_none() {
            return Err(ConstructionError::Prerequisite);
        }
        if limits.max_phase_objects > 64 || limits.max_icon_entries > 64 {
            return Err(ConstructionError::InvalidLimits);
        }
        let manager = self
            .global
            .as_ref()
            .ok_or(ConstructionError::Prerequisite)?;
        match (
            self.phase_objects.as_slice(),
            manager.plugins.get("PluginHorticulture"),
            manager.plugins.get("PluginRepairing"),
        ) {
            (
                [PluginObject::Horticulture(a), PluginObject::Repairing(b)],
                Some(PluginObject::Horticulture(c)),
                Some(PluginObject::Repairing(d)),
            ) if Rc::ptr_eq(a, c) && Rc::ptr_eq(b, d) => {}
            _ => return Err(ConstructionError::Prerequisite),
        }
        let ty = manager
            .registry
            .get(2)
            .ok_or(ConstructionError::WrongType)?;
        if ty.name != "PluginPlayerStatus"
            || ty.source_chain.len() != 2
            || ty.source_chain[0] != MissionSpan::new(MissionOrigin::PackageMember(2769), 0..46)
            || ty.source_chain[1].origin != MissionOrigin::PackageMember(2718)
            || manager.plugins.contains_key(&ty.name)
        {
            return Err(ConstructionError::WrongType);
        }
        let package = self.plan.source().shared_package().package();
        for (idx, hash) in [
            (2769, STATUS_HASH),
            (1620, HUD_CONSTANTS_HASH),
            (493, TOOLS_HASH),
        ] {
            let raw = package
                .stored_member_at(idx)
                .map_err(|_| ConstructionError::SourceMismatch)?;
            if <[u8; 32]>::from(Sha256::digest(raw)) != hash {
                return Err(ConstructionError::SourceMismatch);
            }
        }
        if self.phase_objects.len() >= limits.max_phase_objects
            || limits.max_icon_entries < ICONS.len()
        {
            return Err(ConstructionError::Capacity);
        }
        let ty = Rc::clone(ty);
        let mut icons = Vec::new();
        icons
            .try_reserve_exact(ICONS.len())
            .map_err(|_| ConstructionError::Allocation)?;
        for (key, icon) in ICONS {
            let mut values = Vec::new();
            values
                .try_reserve_exact(1)
                .map_err(|_| ConstructionError::Allocation)?;
            values.push(icon);
            icons.push((key, values));
        }
        self.phase_objects
            .try_reserve(1)
            .map_err(|_| ConstructionError::Allocation)?;
        let object = Rc::new(PlayerStatus {
            source_type: ty,
            labels: Vec::new(),
            index_colors: Vec::new(),
            icons,
        });
        let manager = self
            .global
            .as_mut()
            .ok_or(ConstructionError::Prerequisite)?;
        manager.plugins.insert(
            "PluginPlayerStatus".into(),
            PluginObject::PlayerStatus(Rc::clone(&object)),
        );
        self.phase_objects.push(PluginObject::PlayerStatus(object));
        self.sequence_next = Some(MissionSpan::new(
            MissionOrigin::PackageMember(2778),
            4907..4959,
        ));
        Ok(manager
            .player_status()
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
        horticulture::{self, ConfigError, ConfigHost},
        lifecycle::LifecyclePolicy,
        sequence::{CompileProfile, SequenceLimits, SourceCatalog},
    };
    use dayz_pbo::SharedPinnedPackage;

    struct EmptyHost;
    impl ConfigHost for EmptyHost {
        fn provenance(&self) -> &str {
            "test empty declared root"
        }
        fn children_count(&mut self, path: &str) -> Result<usize, ConfigError> {
            if path == "CfgHorticulture" {
                Ok(0)
            } else {
                Err(ConfigError::Missing)
            }
        }
        fn child_name(&mut self, _: &str, _: usize) -> Result<String, ConfigError> {
            Err(ConfigError::Missing)
        }
        fn text(&mut self, _: &str) -> Result<String, ConfigError> {
            Err(ConfigError::Missing)
        }
    }
    fn ready<'p, 's>(plan: &'p FactoryPlan<'s>) -> PartialSession<'p, 's> {
        let mut session = PartialSession::prepare(plan).unwrap();
        session
            .run_once(
                Policy::FreshIsolatedPartial,
                Limits {
                    max_steps: 3,
                    fail_before_step: None,
                },
            )
            .unwrap();
        let mut cat = SourceCatalog::new(plan).unwrap();
        session
            .register_sequence_once(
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
                &mut cat,
                SequenceLimits {
                    max_calls: 64,
                    max_entries: 64,
                    max_scan_bytes: 1024 * 1024 * 1024,
                },
            )
            .unwrap();
        session
            .insert_lifecycle_once(LifecyclePolicy::IsolatedEmptyManager)
            .unwrap();
        session
    }
    fn horticulture(session: &mut PartialSession<'_, '_>) {
        session
            .construct_horticulture_once(
                horticulture::ConstructionPolicy::PinnedSourceIsolated,
                &mut EmptyHost,
                horticulture::ConstructionLimits {
                    max_host_calls: 8,
                    max_children: 8,
                    max_materials: 8,
                    max_string_bytes: 128,
                },
            )
            .unwrap();
    }

    #[test]
    #[ignore = "requires pinned original inputs"]
    fn repairing_is_ordered_retained_bounded_and_session_owned() {
        let root = std::path::PathBuf::from(std::env::var_os("DAYZ_C58_REFERENCE").unwrap());
        let bytes = std::fs::read(root.join("dta/scripts.pbo")).unwrap();
        let hash: [u8; 32] = Sha256::digest(&bytes).into();
        let package = SharedPinnedPackage::from_bytes(bytes, &[hash]).unwrap();
        let mission =
            std::fs::read(root.join("mpmissions/dayzOffline.chernarusplus/init.c")).unwrap();
        let source = MissionMainSource::from_shared(mission, package).unwrap();
        let plan = prepare_factory(&source, FactoryLimits::default()).unwrap();
        let policy = ConstructionPolicy::SourceQualifiedIsolated;
        let limits = ConstructionLimits {
            max_phase_objects: 3,
            max_icon_entries: 7,
        };

        let mut before = PartialSession::prepare(&plan).unwrap();
        assert_eq!(
            before.construct_repairing_once(policy, limits).unwrap_err(),
            ConstructionError::Prerequisite
        );
        assert_eq!(
            before.construct_repairing_once(policy, limits).unwrap_err(),
            ConstructionError::AlreadyAttempted
        );

        let mut session = ready(&plan);
        horticulture(&mut session);
        session.construct_repairing_once(policy, limits).unwrap();
        let manager = session.global().unwrap();
        assert!(
            manager
                .repairing()
                .unwrap()
                .source_type()
                .same_type(manager.registered_type(1).unwrap())
        );
        assert_eq!(manager.registered_count(), 11);
        assert_eq!(manager.plugin_count(), 2);
        assert_eq!(session.next_unsupported().range, 4907..4959);
        let weak = match (
            &session.phase_objects[1],
            manager.plugins.get("PluginRepairing"),
        ) {
            (PluginObject::Repairing(a), Some(PluginObject::Repairing(b))) if Rc::ptr_eq(a, b) => {
                Rc::downgrade(a)
            }
            _ => panic!("map and ordered phase list differ"),
        };
        assert_eq!(
            session
                .construct_repairing_once(policy, limits)
                .unwrap_err(),
            ConstructionError::AlreadyAttempted
        );
        session
            .construct_player_status_once(policy, limits)
            .unwrap();
        let manager = session.global().unwrap();
        let status = manager.player_status().unwrap();
        assert!(
            status
                .source_type()
                .same_type(manager.registered_type(2).unwrap())
        );
        assert_eq!(status.label_key_count(), 0);
        assert_eq!(status.index_color_key_count(), 0);
        assert_eq!(
            status.icon_mappings(),
            [
                (2, vec!["iconHunger"]),
                (1, vec!["iconThirsty"]),
                (6, vec!["iconHealth"]),
                (13, vec!["iconBacteria"]),
                (11, vec!["iconBlood"]),
                (7, vec!["iconTemperature"]),
                (5, vec!["iconFracture"]),
            ]
        );
        let status_weak = match (
            &session.phase_objects[2],
            manager.plugins.get("PluginPlayerStatus"),
        ) {
            (PluginObject::PlayerStatus(a), Some(PluginObject::PlayerStatus(b)))
                if Rc::ptr_eq(a, b) =>
            {
                Rc::downgrade(a)
            }
            _ => panic!("map and ordered phase list differ"),
        };
        assert_eq!(manager.plugin_count(), 3);
        assert_eq!(session.next_unsupported().range, 4907..4959);
        assert_eq!(
            session
                .construct_player_status_once(policy, limits)
                .unwrap_err(),
            ConstructionError::AlreadyAttempted
        );
        let message_limits = super::super::message_manager::MessageLimits {
            max_phase_objects: 4,
            max_channels: 100,
        };
        session
            .construct_message_manager_once(policy, message_limits)
            .unwrap();
        let manager = session.global().unwrap();
        let message = manager.message_manager().unwrap();
        assert!(
            message
                .source_type()
                .same_type(manager.registered_type(3).unwrap())
        );
        assert_eq!(message.channels_used(), 0);
        assert_eq!(message.channel_count(), 100);
        for index in 0..100 {
            assert_eq!(message.channel_receiver_count(index), Some(0));
        }
        assert_eq!(message.channel_receiver_count(100), None);
        let message_weak = match (
            &session.phase_objects[3],
            manager.plugins.get("PluginMessageManager"),
        ) {
            (PluginObject::MessageManager(a), Some(PluginObject::MessageManager(b)))
                if Rc::ptr_eq(a, b) =>
            {
                Rc::downgrade(a)
            }
            _ => panic!("message map and phase objects differ"),
        };
        assert_eq!(manager.plugin_count(), 4);
        assert_eq!(manager.registered_count(), 11);
        assert_eq!(session.next_unsupported().range, 4907..4959);
        assert_eq!(
            session
                .construct_message_manager_once(policy, message_limits)
                .unwrap_err(),
            ConstructionError::AlreadyAttempted
        );
        drop(session);
        assert!(weak.upgrade().is_none());
        assert!(status_weak.upgrade().is_none());
        assert!(message_weak.upgrade().is_none());

        let mut limited = ready(&plan);
        horticulture(&mut limited);
        assert_eq!(
            limited
                .construct_repairing_once(
                    policy,
                    ConstructionLimits {
                        max_phase_objects: 1,
                        max_icon_entries: 7,
                    }
                )
                .unwrap_err(),
            ConstructionError::Capacity
        );
        assert_eq!(limited.global().unwrap().plugin_count(), 1);
        assert!(limited.global().unwrap().horticulture().is_some());
        assert_eq!(
            limited
                .construct_player_status_once(policy, limits)
                .unwrap_err(),
            ConstructionError::Prerequisite
        );
        assert_eq!(
            limited
                .construct_repairing_once(policy, limits)
                .unwrap_err(),
            ConstructionError::AlreadyAttempted
        );

        let mut wrong = ready(&plan);
        horticulture(&mut wrong);
        wrong.global.as_mut().unwrap().registry.swap(1, 2);
        assert_eq!(
            wrong.construct_repairing_once(policy, limits).unwrap_err(),
            ConstructionError::WrongType
        );
        assert_eq!(wrong.global().unwrap().plugin_count(), 1);
        assert_eq!(
            wrong
                .construct_player_status_once(policy, limits)
                .unwrap_err(),
            ConstructionError::Prerequisite
        );

        let mut status_limited = ready(&plan);
        horticulture(&mut status_limited);
        status_limited
            .construct_repairing_once(policy, limits)
            .unwrap();
        assert_eq!(
            status_limited
                .construct_player_status_once(
                    policy,
                    ConstructionLimits {
                        max_phase_objects: 3,
                        max_icon_entries: 6
                    }
                )
                .unwrap_err(),
            ConstructionError::Capacity
        );
        assert_eq!(status_limited.global().unwrap().plugin_count(), 2);
        assert!(status_limited.global().unwrap().repairing().is_some());
        assert_eq!(
            status_limited
                .construct_player_status_once(policy, limits)
                .unwrap_err(),
            ConstructionError::AlreadyAttempted
        );
        assert_eq!(
            status_limited
                .construct_message_manager_once(policy, message_limits)
                .unwrap_err(),
            ConstructionError::Prerequisite
        );

        let mut wrong_status = ready(&plan);
        horticulture(&mut wrong_status);
        wrong_status
            .construct_repairing_once(policy, limits)
            .unwrap();
        wrong_status.global.as_mut().unwrap().registry.swap(2, 3);
        assert_eq!(
            wrong_status
                .construct_player_status_once(policy, limits)
                .unwrap_err(),
            ConstructionError::WrongType
        );
        assert_eq!(wrong_status.global().unwrap().plugin_count(), 2);
        let mut message_limited = ready(&plan);
        horticulture(&mut message_limited);
        message_limited
            .construct_repairing_once(policy, limits)
            .unwrap();
        message_limited
            .construct_player_status_once(policy, limits)
            .unwrap();
        assert_eq!(
            message_limited
                .construct_message_manager_once(
                    policy,
                    super::super::message_manager::MessageLimits {
                        max_phase_objects: 4,
                        max_channels: 99
                    }
                )
                .unwrap_err(),
            ConstructionError::Capacity
        );
        assert_eq!(message_limited.global().unwrap().plugin_count(), 3);
        assert!(message_limited.global().unwrap().player_status().is_some());
        assert_eq!(message_limited.next_unsupported().range, 4907..4959);
        assert_eq!(
            message_limited
                .construct_message_manager_once(policy, message_limits)
                .unwrap_err(),
            ConstructionError::AlreadyAttempted
        );

        let mut wrong_message = ready(&plan);
        horticulture(&mut wrong_message);
        wrong_message
            .construct_repairing_once(policy, limits)
            .unwrap();
        wrong_message
            .construct_player_status_once(policy, limits)
            .unwrap();
        wrong_message.global.as_mut().unwrap().registry.swap(3, 4);
        assert_eq!(
            wrong_message
                .construct_message_manager_once(policy, message_limits)
                .unwrap_err(),
            ConstructionError::WrongType
        );
        assert_eq!(wrong_message.global().unwrap().plugin_count(), 3);

        let mut missing_predecessor = ready(&plan);
        horticulture(&mut missing_predecessor);
        missing_predecessor
            .construct_repairing_once(policy, limits)
            .unwrap();
        missing_predecessor
            .construct_player_status_once(policy, limits)
            .unwrap();
        missing_predecessor
            .global
            .as_mut()
            .unwrap()
            .plugins
            .remove("PluginRepairing");
        assert_eq!(
            missing_predecessor
                .construct_message_manager_once(policy, message_limits)
                .unwrap_err(),
            ConstructionError::Prerequisite
        );
        assert_eq!(missing_predecessor.phase_objects.len(), 3);
        assert_eq!(missing_predecessor.next_unsupported().range, 4907..4959);

        let mut phase_limited = ready(&plan);
        horticulture(&mut phase_limited);
        phase_limited
            .construct_repairing_once(policy, limits)
            .unwrap();
        phase_limited
            .construct_player_status_once(policy, limits)
            .unwrap();
        assert_eq!(
            phase_limited
                .construct_message_manager_once(
                    policy,
                    super::super::message_manager::MessageLimits {
                        max_phase_objects: 3,
                        max_channels: 100
                    }
                )
                .unwrap_err(),
            ConstructionError::Capacity
        );
        assert_eq!(phase_limited.global().unwrap().plugin_count(), 3);
    }
}
