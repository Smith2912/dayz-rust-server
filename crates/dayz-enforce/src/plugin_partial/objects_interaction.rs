//! Same-session, pending-only timer request and controlled object construction.
use super::*;
use std::{cell::RefCell, rc::Weak};

const OBJECT_HASH: [u8; 32] = [
    0x17, 0x0c, 0xd5, 0x32, 0xb9, 0xb5, 0xf6, 0xaa, 0x9a, 0xcb, 0x6b, 0x49, 0x2d, 0xac, 0x42, 0xfa,
    0x8d, 0x35, 0x72, 0x16, 0x34, 0xe8, 0x4e, 0x14, 0x0c, 0xc6, 0x43, 0x7f, 0x8f, 0x66, 0x87, 0xd5,
];
const TOOLS_HASH: [u8; 32] = [
    0x60, 0x05, 0x0a, 0x00, 0x79, 0xa4, 0x34, 0x56, 0x8b, 0x23, 0x10, 0x66, 0x26, 0x08, 0xb5, 0xa3,
    0x29, 0x59, 0xad, 0xe1, 0x9c, 0xfc, 0xc7, 0xcc, 0x25, 0x93, 0xf5, 0x59, 0x74, 0xcd, 0x2a, 0x84,
];
#[derive(Debug, Clone, Copy)]
pub enum Policy {
    PendingOnly,
}
#[derive(Debug, Clone, Copy)]
pub struct Limits {
    pub max_phase_objects: usize,
    pub max_pending_requests: usize,
    /// Controlled failure after actual queue insertion, before publication.
    pub fail_after_queue_insert: bool,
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
    InjectedAfterInsert,
}

/// Not a native Object or a constructible game object.
#[derive(Debug)]
struct OpaqueUnboundObject;
#[derive(Debug)]
struct PendingRequest {
    id: u64,
    target: Weak<ObjectsInteractionManager>,
    timer: Weak<OwnedTimer>,
    category: i32,
    duration_seconds: f32,
    method: &'static str,
    has_parameters: bool,
    repeating: bool,
}
#[derive(Debug, Default)]
pub(super) struct PendingQueue {
    next_id: u64,
    requests: Vec<PendingRequest>,
}
#[derive(Debug)]
struct OwnedTimer {
    id: u64,
    queue: Weak<RefCell<PendingQueue>>,
    target: Weak<ObjectsInteractionManager>,
    category: i32,
    duration_seconds: f32,
    method: &'static str,
    has_parameters: bool,
    repeating: bool,
    elapsed_seconds: f32,
    runtime_seconds: f32,
}
impl Drop for OwnedTimer {
    fn drop(&mut self) {
        if let Some(queue) = self.queue.upgrade() {
            queue
                .borrow_mut()
                .requests
                .retain(|entry| entry.id != self.id);
        }
    }
}
#[derive(Debug)]
pub struct ObjectsInteractionManager {
    source_type: Rc<PluginType>,
    upstream_variables: Rc<variables::Variables>,
    locked_objects: Vec<OpaqueUnboundObject>,
    decay: Vec<f32>,
    timer: Rc<OwnedTimer>,
}
impl ObjectsInteractionManager {
    pub fn source_type(&self) -> &PluginType {
        &self.source_type
    }
    pub fn locked_object_count(&self) -> usize {
        self.locked_objects.len()
    }
    pub fn decay_count(&self) -> usize {
        self.decay.len()
    }
    pub fn timer_id(&self) -> u64 {
        self.timer.id
    }
    pub fn lifespan_scope(&self) -> lifespan::ProfileScope {
        self.upstream_variables.lifespan_scope()
    }
    pub fn lifespan_numeric_policy(&self) -> lifespan::Policy {
        self.upstream_variables.lifespan_numeric_policy()
    }
    pub fn lifespan_provenance(&self) -> &str {
        self.upstream_variables.lifespan_provenance()
    }
}
/// Snapshot has no owning reference to timer, queue, or target.
#[derive(Debug, Clone, PartialEq)]
pub struct RequestSnapshot {
    pub timer_id: u64,
    pub category: i32,
    pub duration_seconds: f32,
    pub method: &'static str,
    pub has_parameters: bool,
    pub repeating: bool,
    pub target_alive: bool,
    pub timer_alive: bool,
    pub elapsed_seconds: Option<f32>,
    pub runtime_seconds: Option<f32>,
}
/// Weak-only diagnostic access: it cannot keep the queue or target alive.
#[derive(Debug, Clone)]
pub struct TimerQueueProbe(Weak<RefCell<PendingQueue>>);
impl TimerQueueProbe {
    pub fn snapshot(&self) -> Option<Vec<RequestSnapshot>> {
        let queue = self.0.upgrade()?;
        let queue = queue.borrow();
        Some(
            queue
                .requests
                .iter()
                .map(|request| {
                    let timer = request.timer.upgrade();
                    RequestSnapshot {
                        timer_id: request.id,
                        category: request.category,
                        duration_seconds: request.duration_seconds,
                        method: request.method,
                        has_parameters: request.has_parameters,
                        repeating: request.repeating,
                        target_alive: request.target.strong_count() > 0,
                        timer_alive: timer.is_some(),
                        elapsed_seconds: timer.as_ref().map(|t| t.elapsed_seconds),
                        runtime_seconds: timer.as_ref().map(|t| t.runtime_seconds),
                    }
                })
                .collect(),
        )
    }
    pub fn request_targets(&self, target: &ObjectsInteractionManager) -> bool {
        let Some(queue) = self.0.upgrade() else {
            return false;
        };
        let queue = queue.borrow();
        queue.requests.iter().any(|r| {
            r.id == target.timer.id
                && std::ptr::eq(r.target.as_ptr(), target)
                && std::ptr::eq(r.timer.as_ptr(), Rc::as_ptr(&target.timer))
                && std::ptr::eq(target.timer.target.as_ptr(), target)
                && r.category == target.timer.category
                && r.duration_seconds == target.timer.duration_seconds
                && r.method == target.timer.method
                && r.has_parameters == target.timer.has_parameters
                && r.repeating == target.timer.repeating
        })
    }
}
impl PartialManager {
    pub fn objects_interaction(&self) -> Option<&ObjectsInteractionManager> {
        match self.plugins.get("PluginObjectsInteractionManager") {
            Some(PluginObject::ObjectsInteraction(v)) => Some(v),
            _ => None,
        }
    }
}
impl PartialSession<'_, '_> {
    pub fn timer_queue_probe(&self) -> TimerQueueProbe {
        TimerQueueProbe(Rc::downgrade(&self.pending_timers))
    }
    pub fn construct_objects_interaction_once(
        &mut self,
        _policy: Policy,
        limits: Limits,
    ) -> Result<&ObjectsInteractionManager, Error> {
        if self.objects_interaction_attempted {
            return Err(Error::AlreadyAttempted);
        }
        self.objects_interaction_attempted = true;
        if !self.sequence_completed || self.lifecycle.is_none() {
            return Err(Error::Prerequisite);
        }
        if limits.max_phase_objects > 64 || limits.max_pending_requests > 64 {
            return Err(Error::InvalidLimits);
        }
        let manager = self.global.as_ref().ok_or(Error::Prerequisite)?;
        let previous = match (
            self.phase_objects.as_slice(),
            manager.plugins.get("PluginHorticulture"),
            manager.plugins.get("PluginRepairing"),
            manager.plugins.get("PluginPlayerStatus"),
            manager.plugins.get("PluginMessageManager"),
            manager.plugins.get("PluginLifespan"),
            manager.plugins.get("PluginVariables"),
        ) {
            (
                [
                    PluginObject::Horticulture(a),
                    PluginObject::Repairing(b),
                    PluginObject::PlayerStatus(c),
                    PluginObject::MessageManager(d),
                    PluginObject::Lifespan(e),
                    PluginObject::Variables(f),
                ],
                Some(PluginObject::Horticulture(w)),
                Some(PluginObject::Repairing(x)),
                Some(PluginObject::PlayerStatus(y)),
                Some(PluginObject::MessageManager(z)),
                Some(PluginObject::Lifespan(v)),
                Some(PluginObject::Variables(u)),
            ) if Rc::ptr_eq(a, w)
                && Rc::ptr_eq(b, x)
                && Rc::ptr_eq(c, y)
                && Rc::ptr_eq(d, z)
                && Rc::ptr_eq(e, v)
                && Rc::ptr_eq(f, u) =>
            {
                let types = [
                    a.source_type(),
                    b.source_type(),
                    c.source_type(),
                    d.source_type(),
                    e.source_type(),
                    f.source_type(),
                ];
                if types
                    .iter()
                    .enumerate()
                    .any(|(i, t)| manager.registered_type(i).is_none_or(|v| !t.same_type(v)))
                {
                    return Err(Error::WrongType);
                }
                Rc::clone(f)
            }
            _ => return Err(Error::Prerequisite),
        };
        let ty = manager.registry.get(6).ok_or(Error::WrongType)?;
        if ty.name != "PluginObjectsInteractionManager"
            || ty.source_chain.len() != 2
            || ty.source_chain[0] != MissionSpan::new(MissionOrigin::PackageMember(2767), 0..59)
            || ty.source_chain[1].origin != MissionOrigin::PackageMember(2718)
            || manager.plugins.contains_key(&ty.name)
        {
            return Err(Error::WrongType);
        }
        let package = self.plan.source().shared_package().package();
        for (idx, hash) in [(2767, OBJECT_HASH), (493, TOOLS_HASH)] {
            let raw = package
                .stored_member_at(idx)
                .map_err(|_| Error::SourceMismatch)?;
            if <[u8; 32]>::from(Sha256::digest(raw)) != hash {
                return Err(Error::SourceMismatch);
            }
        }
        if self.phase_objects.len() >= limits.max_phase_objects {
            return Err(Error::Capacity);
        }
        self.phase_objects
            .try_reserve(1)
            .map_err(|_| Error::Allocation)?;
        let ty = Rc::clone(ty);
        let mut queue = self.pending_timers.borrow_mut();
        if queue.requests.len() >= limits.max_pending_requests {
            return Err(Error::Capacity);
        }
        queue
            .requests
            .try_reserve(1)
            .map_err(|_| Error::Allocation)?;
        let id = queue.next_id.checked_add(1).ok_or(Error::Capacity)?;
        let object = Rc::new_cyclic(|target| ObjectsInteractionManager {
            source_type: ty,
            upstream_variables: previous,
            locked_objects: Vec::new(),
            decay: Vec::new(),
            timer: Rc::new(OwnedTimer {
                id,
                queue: Rc::downgrade(&self.pending_timers),
                target: target.clone(),
                category: 0,
                duration_seconds: 10.0,
                method: "Decay",
                has_parameters: false,
                repeating: true,
                elapsed_seconds: 0.0,
                runtime_seconds: 0.0,
            }),
        });
        queue.next_id = id;
        queue.requests.push(PendingRequest {
            id,
            target: Rc::downgrade(&object),
            timer: Rc::downgrade(&object.timer),
            category: 0,
            duration_seconds: 10.0,
            method: "Decay",
            has_parameters: false,
            repeating: true,
        });
        drop(queue);
        if limits.fail_after_queue_insert {
            drop(object);
            return Err(Error::InjectedAfterInsert);
        }
        let manager = self.global.as_mut().ok_or(Error::Prerequisite)?;
        manager.plugins.insert(
            "PluginObjectsInteractionManager".into(),
            PluginObject::ObjectsInteraction(Rc::clone(&object)),
        );
        self.phase_objects
            .push(PluginObject::ObjectsInteraction(object));
        self.sequence_next = Some(MissionSpan::new(
            MissionOrigin::PackageMember(2778),
            4907..4959,
        ));
        Ok(manager
            .objects_interaction()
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
        lifecycle::{CallbackHandle, LifecyclePolicy},
        message_manager::MessageLimits,
        sequence::{CompileProfile, SequenceLimits, SourceCatalog},
    };
    use dayz_pbo::SharedPinnedPackage;
    struct Hort;
    impl horticulture::ConfigHost for Hort {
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
    struct Life;
    impl lifespan::ConfigHost for Life {
        fn provenance(&self) -> &str {
            "synthetic selected slice"
        }
        fn scope(&self) -> lifespan::ProfileScope {
            lifespan::ProfileScope::SelectedSourceSlice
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
    fn ready<'p, 's>(plan: &'p FactoryPlan<'s>) -> (PartialSession<'p, 's>, CallbackHandle) {
        let mut s = PartialSession::prepare(plan).unwrap();
        s.run_once(
            super::super::Policy::FreshIsolatedPartial,
            super::super::Limits {
                max_steps: 3,
                fail_before_step: None,
            },
        )
        .unwrap();
        let mut cat = SourceCatalog::new(plan).unwrap();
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
            &mut cat,
            SequenceLimits {
                max_calls: 64,
                max_entries: 64,
                max_scan_bytes: 1024 * 1024 * 1024,
            },
        )
        .unwrap();
        let handle = s
            .insert_lifecycle_once(LifecyclePolicy::IsolatedEmptyManager)
            .unwrap();
        s.construct_horticulture_once(
            horticulture::ConstructionPolicy::PinnedSourceIsolated,
            &mut Hort,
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
            lifespan::Policy::ControlledBinary32,
            &mut Life,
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
        s.construct_variables_once(
            variables::Policy::SourceQualifiedIsolated,
            variables::Limits {
                max_phase_objects: 6,
                max_entries: 2,
            },
        )
        .unwrap();
        (s, handle)
    }
    #[test]
    #[ignore = "requires pinned original inputs"]
    fn owned_request_identity_rollback_and_teardown() {
        let root = std::path::PathBuf::from(std::env::var_os("DAYZ_C58_REFERENCE").unwrap());
        let bytes = std::fs::read(root.join("dta/scripts.pbo")).unwrap();
        let hash: [u8; 32] = Sha256::digest(&bytes).into();
        let package = SharedPinnedPackage::from_bytes(bytes, &[hash]).unwrap();
        let mission =
            std::fs::read(root.join("mpmissions/dayzOffline.chernarusplus/init.c")).unwrap();
        let source = MissionMainSource::from_shared(mission, package).unwrap();
        let plan = prepare_factory(&source, FactoryLimits::default()).unwrap();
        let policy = Policy::PendingOnly;
        let limits = Limits {
            max_phase_objects: 7,
            max_pending_requests: 1,
            fail_after_queue_insert: false,
        };
        let (mut s, _) = ready(&plan);
        let probe = s.timer_queue_probe();
        assert!(probe.snapshot().unwrap().is_empty());
        s.construct_objects_interaction_once(policy, limits)
            .unwrap();
        let m = s.global().unwrap();
        let o = m.objects_interaction().unwrap();
        assert!(o.source_type().same_type(m.registered_type(6).unwrap()));
        assert_eq!((o.locked_object_count(), o.decay_count()), (0, 0));
        assert_ne!(
            (&o.locked_objects as *const _) as *const (),
            (&o.decay as *const _) as *const ()
        );
        assert_eq!(
            o.lifespan_scope(),
            lifespan::ProfileScope::SelectedSourceSlice
        );
        assert_eq!(
            o.lifespan_numeric_policy(),
            lifespan::Policy::ControlledBinary32
        );
        assert_eq!(o.lifespan_provenance(), "synthetic selected slice");
        assert!(probe.request_targets(o));
        assert_eq!(
            probe.snapshot().unwrap(),
            vec![RequestSnapshot {
                timer_id: o.timer_id(),
                category: 0,
                duration_seconds: 10.0,
                method: "Decay",
                has_parameters: false,
                repeating: true,
                target_alive: true,
                timer_alive: true,
                elapsed_seconds: Some(0.0),
                runtime_seconds: Some(0.0),
            }]
        );
        let weak = match (
            &s.phase_objects[6],
            m.plugins.get("PluginObjectsInteractionManager"),
        ) {
            (PluginObject::ObjectsInteraction(a), Some(PluginObject::ObjectsInteraction(b)))
                if Rc::ptr_eq(a, b) =>
            {
                Rc::downgrade(a)
            }
            _ => panic!("manager and phase objects differ"),
        };
        assert_eq!(m.plugin_count(), 7);
        assert_eq!(s.next_unsupported().range, 4907..4959);
        assert_eq!(
            s.construct_objects_interaction_once(policy, limits)
                .unwrap_err(),
            Error::AlreadyAttempted
        );
        s.global
            .as_mut()
            .unwrap()
            .plugins
            .remove("PluginObjectsInteractionManager");
        s.phase_objects.pop();
        assert!(weak.upgrade().is_none());
        assert!(probe.snapshot().unwrap().is_empty());
        drop(s);
        assert!(probe.snapshot().is_none());

        let (mut live, _) = ready(&plan);
        let live_probe = live.timer_queue_probe();
        live.construct_objects_interaction_once(policy, limits)
            .unwrap();
        let live_weak = match &live.phase_objects[6] {
            PluginObject::ObjectsInteraction(v) => Rc::downgrade(v),
            _ => panic!("missing live object"),
        };
        assert_eq!(live_probe.snapshot().unwrap().len(), 1);
        drop(live);
        assert!(live_weak.upgrade().is_none());
        assert!(live_probe.snapshot().is_none());

        for mode in 0..8 {
            let (mut failed, handle) = ready(&plan);
            let p = failed.timer_queue_probe();
            if mode == 3 {
                failed.remove_lifecycle(&handle).unwrap();
            }
            if mode == 4 {
                failed.global.as_mut().unwrap().registry.swap(6, 7);
            }
            if mode == 5 {
                failed
                    .global
                    .as_mut()
                    .unwrap()
                    .plugins
                    .remove("PluginVariables");
            }
            if mode == 6 {
                failed.global.as_mut().unwrap().registry.swap(0, 1);
            }
            let limit = match mode {
                0 => Limits {
                    fail_after_queue_insert: true,
                    ..limits
                },
                1 => Limits {
                    max_pending_requests: 0,
                    ..limits
                },
                2 => Limits {
                    max_phase_objects: 6,
                    ..limits
                },
                7 => Limits {
                    max_pending_requests: 65,
                    ..limits
                },
                _ => limits,
            };
            let expected = match mode {
                0 => Error::InjectedAfterInsert,
                1 | 2 => Error::Capacity,
                3 | 5 => Error::Prerequisite,
                4 | 6 => Error::WrongType,
                _ => Error::InvalidLimits,
            };
            assert_eq!(
                failed
                    .construct_objects_interaction_once(policy, limit)
                    .unwrap_err(),
                expected
            );
            assert!(p.snapshot().unwrap().is_empty());
            assert_eq!(
                failed.global().unwrap().plugin_count(),
                if mode == 5 { 5 } else { 6 }
            );
            if mode != 5 {
                assert!(failed.global().unwrap().variables().is_some());
            }
            assert_eq!(failed.next_unsupported().range, 4907..4959);
            assert_eq!(
                failed
                    .construct_objects_interaction_once(policy, limits)
                    .unwrap_err(),
                Error::AlreadyAttempted
            );
            drop(failed);
            assert!(p.snapshot().is_none());
        }
    }
}
