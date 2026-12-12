//! Controlled Horticulture material construction from explicit config reads.
use super::*;

const HORT_HASH: [u8; 32] = [
    0x1b, 0x98, 0x5a, 0x43, 0xaa, 0xc0, 0xe6, 0xbb, 0xed, 0x92, 0x40, 0x34, 0x7a, 0x07, 0x66, 0xe8,
    0x51, 0x90, 0x0e, 0xc8, 0x92, 0x80, 0x6e, 0x13, 0xa2, 0xdf, 0x4b, 0xb8, 0x6c, 0x05, 0x6d, 0x38,
];
const MATERIAL_HASH: [u8; 32] = [
    0x16, 0xde, 0x86, 0xe3, 0xf3, 0x9c, 0xf5, 0x46, 0x71, 0xa0, 0x72, 0xad, 0xe8, 0x6d, 0x29, 0x7d,
    0xf7, 0xf6, 0x0d, 0x2a, 0x4b, 0x7e, 0x28, 0x6e, 0x8a, 0x7a, 0x6b, 0x74, 0x7f, 0x5a, 0xae, 0xe1,
];

/// A concrete host must return errors for unavailable or unsupported data;
/// it must not invent native missing-value behavior. Paths use the exact
/// space-separated strings passed by the source.
pub trait ConfigHost {
    /// Caller-supplied source description, not independently authenticated.
    fn provenance(&self) -> &str;
    fn children_count(&mut self, path: &str) -> Result<usize, ConfigError>;
    fn child_name(&mut self, path: &str, index: usize) -> Result<String, ConfigError>;
    fn text(&mut self, path: &str) -> Result<String, ConfigError>;
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConfigError {
    Missing,
    Unsupported,
    Failed,
}
#[derive(Debug, Clone, Copy)]
pub enum ConstructionPolicy {
    PinnedSourceIsolated,
}
#[derive(Debug, Clone, Copy)]
pub struct ConstructionLimits {
    pub max_host_calls: usize,
    pub max_children: usize,
    pub max_materials: usize,
    pub max_string_bytes: usize,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConstructionError {
    AlreadyAttempted,
    LifecycleIncomplete,
    WrongType,
    SourceMismatch,
    InvalidLimits,
    Capacity,
    Allocation,
    InvalidName,
    Config(ConfigError),
}
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PlantMaterialHealth {
    pub infested_tex: String,
    pub infested_mat: String,
    pub healthy_tex: String,
    pub healthy_mat: String,
}
#[derive(Debug)]
pub struct Horticulture {
    source_type: Rc<PluginType>,
    config_provenance: String,
    materials: Vec<(String, PlantMaterialHealth)>,
}
impl Horticulture {
    pub fn config_provenance(&self) -> &str {
        &self.config_provenance
    }
    pub fn source_type(&self) -> &PluginType {
        &self.source_type
    }
    pub fn material(&self, name: &str) -> Option<&PlantMaterialHealth> {
        self.materials
            .iter()
            .find(|(n, _)| n == name)
            .map(|(_, v)| v)
    }
    pub fn materials(&self) -> &[(String, PlantMaterialHealth)] {
        &self.materials
    }
}
impl PartialManager {
    pub fn horticulture(&self) -> Option<&Horticulture> {
        match self.plugins.get("PluginHorticulture") {
            Some(PluginObject::Horticulture(v)) => Some(v),
            _ => None,
        }
    }
}

struct Reader<'a, H> {
    host: &'a mut H,
    limits: ConstructionLimits,
    calls: usize,
}
impl<H: ConfigHost> Reader<'_, H> {
    fn call(&mut self) -> Result<(), ConstructionError> {
        if self.calls >= self.limits.max_host_calls {
            return Err(ConstructionError::Capacity);
        }
        self.calls += 1;
        Ok(())
    }
    fn count(&mut self, p: &str) -> Result<usize, ConstructionError> {
        self.call()?;
        let n = self
            .host
            .children_count(p)
            .map_err(ConstructionError::Config)?;
        if n > self.limits.max_children {
            return Err(ConstructionError::Capacity);
        }
        Ok(n)
    }
    fn name(&mut self, p: &str, i: usize) -> Result<String, ConstructionError> {
        self.call()?;
        let n = self
            .host
            .child_name(p, i)
            .map_err(ConstructionError::Config)?;
        if n.len() > self.limits.max_string_bytes {
            return Err(ConstructionError::Capacity);
        }
        if n.is_empty() || n.chars().any(char::is_whitespace) {
            return Err(ConstructionError::InvalidName);
        }
        Ok(n)
    }
    fn text(&mut self, p: &str) -> Result<String, ConstructionError> {
        self.call()?;
        let v = self.host.text(p).map_err(ConstructionError::Config)?;
        if v.len() > self.limits.max_string_bytes {
            return Err(ConstructionError::Capacity);
        }
        Ok(v)
    }
    fn path(&self, p: &str, child: &str) -> Result<String, ConstructionError> {
        let size = p
            .len()
            .checked_add(1)
            .and_then(|x| x.checked_add(child.len()))
            .ok_or(ConstructionError::Capacity)?;
        if size > self.limits.max_string_bytes {
            return Err(ConstructionError::Capacity);
        }
        Ok(format!("{p} {child}"))
    }
}

impl PartialSession<'_, '_> {
    /// Construct only the first registered Horticulture entry. The session
    /// remains before the next spawn-pass entry; OnInit is not admitted.
    pub fn construct_horticulture_once<H: ConfigHost>(
        &mut self,
        _policy: ConstructionPolicy,
        host: &mut H,
        limits: ConstructionLimits,
    ) -> Result<&Horticulture, ConstructionError> {
        if self.horticulture_attempted {
            return Err(ConstructionError::AlreadyAttempted);
        }
        self.horticulture_attempted = true;
        if !self.sequence_completed || self.lifecycle.is_none() {
            return Err(ConstructionError::LifecycleIncomplete);
        }
        if limits.max_host_calls > 1_000_000
            || limits.max_children > 4096
            || limits.max_materials > 4096
            || limits.max_string_bytes > 65536
        {
            return Err(ConstructionError::InvalidLimits);
        }
        let provenance = host.provenance();
        if provenance.is_empty() || provenance.len() > limits.max_string_bytes {
            return Err(ConstructionError::InvalidLimits);
        }
        let config_provenance = provenance.to_owned();
        let package = self.plan.source().shared_package().package();
        for (i, expected) in [(2760, HORT_HASH), (629, MATERIAL_HASH)] {
            let bytes = package
                .stored_member_at(i)
                .map_err(|_| ConstructionError::SourceMismatch)?;
            if <[u8; 32]>::from(Sha256::digest(bytes)) != expected {
                return Err(ConstructionError::SourceMismatch);
            }
        }
        let manager = self
            .global
            .as_ref()
            .ok_or(ConstructionError::LifecycleIncomplete)?;
        let ty = manager
            .registry
            .first()
            .ok_or(ConstructionError::WrongType)?;
        if ty.name != "PluginHorticulture"
            || ty.source_chain.len() != 2
            || ty.source_chain[0] != MissionSpan::new(MissionOrigin::PackageMember(2760), 0..46)
            || ty.source_chain[1].origin != MissionOrigin::PackageMember(2718)
            || manager.plugins.contains_key(&ty.name)
        {
            return Err(ConstructionError::WrongType);
        }
        let ty = Rc::clone(ty);
        let mut reader = Reader {
            host,
            limits,
            calls: 0,
        };
        let mut materials: Vec<(String, PlantMaterialHealth)> = Vec::new();
        let root = "CfgHorticulture";
        for i in 0..reader.count(root)? {
            let class = reader.name(root, i)?;
            let class_path = reader.path(root, &class)?;
            for j in 0..reader.count(&class_path)? {
                let subclass = reader.name(&class_path, j)?;
                let subclass_path = reader.path(&class_path, &subclass)?;
                let count = reader.count(&subclass_path)?;
                let index = if class == "Plants" {
                    let existing = materials.iter().position(|(name, _)| name == &subclass);
                    let index = if let Some(idx) = existing {
                        materials[idx].1 = PlantMaterialHealth::default();
                        idx
                    } else {
                        if materials.len() >= limits.max_materials {
                            return Err(ConstructionError::Capacity);
                        }
                        materials
                            .try_reserve(1)
                            .map_err(|_| ConstructionError::Allocation)?;
                        materials.push((subclass, PlantMaterialHealth::default()));
                        materials.len() - 1
                    };
                    Some(index)
                } else {
                    None
                };
                for k in 0..count {
                    let variable = reader.name(&subclass_path, k)?;
                    let variable_path = reader.path(&subclass_path, &variable)?;
                    if let Some(idx) = index {
                        let value = reader.text(&variable_path)?;
                        let m = &mut materials[idx].1;
                        match variable.as_str() {
                            "infestedTex" => m.infested_tex = value,
                            "infestedMat" => m.infested_mat = value,
                            "healthyTex" => m.healthy_tex = value,
                            "healthyMat" => m.healthy_mat = value,
                            _ => {}
                        }
                    }
                }
            }
        }
        self.phase_objects
            .try_reserve(1)
            .map_err(|_| ConstructionError::Allocation)?;
        let object = Rc::new(Horticulture {
            source_type: ty,
            config_provenance,
            materials,
        });
        let manager = self
            .global
            .as_mut()
            .ok_or(ConstructionError::LifecycleIncomplete)?;
        manager.plugins.insert(
            "PluginHorticulture".into(),
            PluginObject::Horticulture(Rc::clone(&object)),
        );
        self.phase_objects.push(PluginObject::Horticulture(object));
        // The next iteration starts with GetPluginByType; do not skip it or
        // enter the later OnInit loop.
        self.sequence_next = Some(MissionSpan::new(
            MissionOrigin::PackageMember(2778),
            4907..4959,
        ));
        Ok(manager.horticulture().expect("inserted controlled object"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mission_entry::{
        MissionMainSource,
        factory::{FactoryLimits, prepare_factory},
    };
    use crate::plugin_partial::{
        lifecycle::{LifecycleError, LifecyclePolicy},
        sequence::{CompileProfile, SequenceLimits, SourceCatalog},
    };
    use dayz_pbo::SharedPinnedPackage;

    #[derive(Default)]
    struct Host {
        calls: Vec<String>,
        fail_at: Option<usize>,
    }
    impl Host {
        fn log(&mut self, text: String) -> Result<(), ConfigError> {
            self.calls.push(text);
            if self.fail_at == Some(self.calls.len()) {
                Err(ConfigError::Missing)
            } else {
                Ok(())
            }
        }
    }
    impl ConfigHost for Host {
        fn provenance(&self) -> &str {
            "controlled fixture"
        }
        fn children_count(&mut self, p: &str) -> Result<usize, ConfigError> {
            self.log(format!("count:{p}"))?;
            match p {
                "CfgHorticulture" => Ok(2),
                "CfgHorticulture Plants" => Ok(1),
                "CfgHorticulture Plants Tomato" => Ok(3),
                "CfgHorticulture Other" => Ok(1),
                "CfgHorticulture Other Thing" => Ok(1),
                _ => Err(ConfigError::Missing),
            }
        }
        fn child_name(&mut self, p: &str, i: usize) -> Result<String, ConfigError> {
            self.log(format!("name:{p}:{i}"))?;
            match (p, i) {
                ("CfgHorticulture", 0) => Ok("Plants"),
                ("CfgHorticulture", 1) => Ok("Other"),
                ("CfgHorticulture Plants", 0) => Ok("Tomato"),
                ("CfgHorticulture Plants Tomato", 0) => Ok("healthyTex"),
                ("CfgHorticulture Plants Tomato", 1) => Ok("unknown"),
                ("CfgHorticulture Plants Tomato", 2) => Ok("infestedMat"),
                ("CfgHorticulture Other", 0) => Ok("Thing"),
                ("CfgHorticulture Other Thing", 0) => Ok("ignored"),
                _ => Err(ConfigError::Missing),
            }
            .map(str::to_owned)
        }
        fn text(&mut self, p: &str) -> Result<String, ConfigError> {
            self.log(format!("text:{p}"))?;
            match p {
                "CfgHorticulture Plants Tomato healthyTex" => Ok("healthy"),
                "CfgHorticulture Plants Tomato unknown" => Ok("unused"),
                "CfgHorticulture Plants Tomato infestedMat" => Ok("sick"),
                _ => Err(ConfigError::Missing),
            }
            .map(str::to_owned)
        }
    }

    #[test]
    fn reader_limits_stop_before_unbounded_host_access() {
        let mut host = Host::default();
        let limits = ConstructionLimits {
            max_host_calls: 1,
            max_children: 1,
            max_materials: 1,
            max_string_bytes: 128,
        };
        let mut reader = Reader {
            host: &mut host,
            limits,
            calls: 0,
        };
        assert_eq!(
            reader.count("CfgHorticulture"),
            Err(ConstructionError::Capacity)
        );
        assert_eq!(
            reader.count("CfgHorticulture"),
            Err(ConstructionError::Capacity)
        );
        assert_eq!(host.calls, ["count:CfgHorticulture"]);
    }

    #[test]
    #[ignore = "requires pinned original inputs"]
    fn actual_owned_materials_order_failure_and_session_lifetime() {
        let root = std::path::PathBuf::from(std::env::var_os("DAYZ_C58_REFERENCE").unwrap());
        let bytes = std::fs::read(root.join("dta/scripts.pbo")).unwrap();
        let hash: [u8; 32] = Sha256::digest(&bytes).into();
        let package = SharedPinnedPackage::from_bytes(bytes, &[hash]).unwrap();
        let mission =
            std::fs::read(root.join("mpmissions/dayzOffline.chernarusplus/init.c")).unwrap();
        let source = MissionMainSource::from_shared(mission, package).unwrap();
        let plan = prepare_factory(&source, FactoryLimits::default()).unwrap();
        let limits = ConstructionLimits {
            max_host_calls: 100,
            max_children: 10,
            max_materials: 4,
            max_string_bytes: 128,
        };
        let mut before = PartialSession::prepare(&plan).unwrap();
        let mut untouched = Host::default();
        assert_eq!(
            before
                .construct_horticulture_once(
                    ConstructionPolicy::PinnedSourceIsolated,
                    &mut untouched,
                    limits
                )
                .unwrap_err(),
            ConstructionError::LifecycleIncomplete
        );
        assert_eq!(
            before
                .construct_horticulture_once(
                    ConstructionPolicy::PinnedSourceIsolated,
                    &mut untouched,
                    limits
                )
                .unwrap_err(),
            ConstructionError::AlreadyAttempted
        );
        assert!(untouched.calls.is_empty());
        for fail in [false, true] {
            let mut s = PartialSession::prepare(&plan).unwrap();
            s.run_once(
                Policy::FreshIsolatedPartial,
                Limits {
                    max_steps: 3,
                    fail_before_step: None,
                },
            )
            .unwrap();
            let mut cat = SourceCatalog::new(&plan).unwrap();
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
            let callback = s
                .insert_lifecycle_once(LifecyclePolicy::IsolatedEmptyManager)
                .unwrap();
            let mut host = Host {
                fail_at: if fail { Some(8) } else { None },
                ..Host::default()
            };
            let result = s.construct_horticulture_once(
                ConstructionPolicy::PinnedSourceIsolated,
                &mut host,
                limits,
            );
            if fail {
                assert_eq!(
                    result.unwrap_err(),
                    ConstructionError::Config(ConfigError::Missing)
                );
                assert_eq!(s.global().unwrap().plugin_count(), 0);
                assert_eq!(s.next_unsupported().range, 4686..5306);
                assert_eq!(
                    s.construct_horticulture_once(
                        ConstructionPolicy::PinnedSourceIsolated,
                        &mut host,
                        limits
                    )
                    .unwrap_err(),
                    ConstructionError::AlreadyAttempted
                );
                continue;
            }
            let object = result.unwrap();
            assert_eq!(
                object.material("Tomato").unwrap(),
                &PlantMaterialHealth {
                    infested_tex: "".into(),
                    infested_mat: "sick".into(),
                    healthy_tex: "healthy".into(),
                    healthy_mat: "".into(),
                }
            );
            assert_eq!(object.materials().len(), 1);
            assert_eq!(
                host.calls,
                [
                    "count:CfgHorticulture",
                    "name:CfgHorticulture:0",
                    "count:CfgHorticulture Plants",
                    "name:CfgHorticulture Plants:0",
                    "count:CfgHorticulture Plants Tomato",
                    "name:CfgHorticulture Plants Tomato:0",
                    "text:CfgHorticulture Plants Tomato healthyTex",
                    "name:CfgHorticulture Plants Tomato:1",
                    "text:CfgHorticulture Plants Tomato unknown",
                    "name:CfgHorticulture Plants Tomato:2",
                    "text:CfgHorticulture Plants Tomato infestedMat",
                    "name:CfgHorticulture:1",
                    "count:CfgHorticulture Other",
                    "name:CfgHorticulture Other:0",
                    "count:CfgHorticulture Other Thing",
                    "name:CfgHorticulture Other Thing:0"
                ]
            );
            assert!(
                s.global()
                    .unwrap()
                    .horticulture()
                    .unwrap()
                    .source_type()
                    .same_type(s.global().unwrap().registered_type(0).unwrap())
            );
            assert_eq!(s.global().unwrap().plugin_count(), 1);
            assert_eq!(s.global().unwrap().registered_count(), 11);
            assert_eq!(s.next_unsupported().range, 4907..4959);
            assert_eq!(
                s.dispatch_lifecycle(&callback),
                Err(LifecycleError::NonEmptyManagerUnsupported)
            );
            let w = match &s.phase_objects[0] {
                PluginObject::Horticulture(v) => Rc::downgrade(v),
                _ => panic!("wrong phase object"),
            };
            drop(cat);
            assert!(w.upgrade().is_some());
            drop(s);
            assert!(w.upgrade().is_none());
        }
    }
}
