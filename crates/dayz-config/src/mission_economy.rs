//! Additional mission inputs shared by the CE loader and live server.
use crate::{
    beta_config::{BetaConfigError as Error, read_bounded_utf8},
    economy_core::{CeFileType, EconomyCoreConfig, validate_safe_rel_path},
    xml::{MAX_XML_BYTES, XmlNode, parse_xml},
};
use serde_json::Value;
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
};

fn invalid(path: &Path, message: impl ToString) -> Error {
    Error::InvalidField {
        field: "mission economy",
        message: format!("{}: {}", path.display(), message.to_string()),
    }
}

fn document(path: &Path, root: &str) -> Result<XmlNode, Error> {
    let text = read_bounded_utf8(path, MAX_XML_BYTES)?;
    let node = parse_xml(&text).map_err(|e| invalid(path, e))?;
    if node.name != root {
        return Err(invalid(path, format!("expected <{root}>")));
    }
    Ok(node)
}

fn required<'a>(path: &Path, node: &'a XmlNode, key: &str) -> Result<&'a str, Error> {
    node.attr(key)
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| invalid(path, format!("missing {key} on <{}>", node.name)))
}

fn number(path: &Path, node: &XmlNode, key: &str, default: Option<f32>) -> Result<f32, Error> {
    if node.attr(key).is_none()
        && let Some(n) = default
    {
        return Ok(n);
    }
    required(path, node, key)?
        .parse::<f32>()
        .ok()
        .filter(|n| n.is_finite())
        .ok_or_else(|| invalid(path, format!("invalid {key}")))
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct EventSite {
    pub x: f32,
    pub z: f32,
    pub y: Option<f32>,
    pub angle_deg: f32,
    pub group: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct GroupChild {
    pub class: String,
    pub offset: [f32; 3],
    pub angle_deg: f32,
    pub loot_min: u32,
    pub loot_max: u32,
    pub deloot: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct EffectArea {
    pub name: String,
    pub class: String,
    pub position: [f32; 3],
    pub radius: f32,
    pub above: f32,
    pub below: f32,
}

#[derive(Debug, Clone, PartialEq)]
pub struct UndergroundTrigger {
    pub position: [f32; 3],
    pub orientation: [f32; 3],
    pub size: [f32; 3],
}

impl UndergroundTrigger {
    pub fn contains(&self, p: [f32; 3]) -> bool {
        let [mut x, mut y, mut z] = std::array::from_fn(|i| p[i] - self.position[i]);
        // Transform into the trigger's local yaw/pitch/roll frame.
        let [yaw, pitch, roll] = self.orientation.map(f32::to_radians);
        let (s, c) = yaw.sin_cos();
        (x, z) = (x * c - z * s, z * c + x * s);
        let (s, c) = pitch.sin_cos();
        (y, z) = (y * c + z * s, z * c - y * s);
        let (s, c) = roll.sin_cos();
        (x, y) = (x * c + y * s, y * c - x * s);
        [x, y, z]
            .iter()
            .zip(self.size)
            .all(|(v, size)| v.abs() <= size * 0.5)
    }
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct MissionEconomy {
    pub globals: BTreeMap<String, Value>,
    pub limits: BTreeMap<String, Vec<String>>,
    pub usage_groups: BTreeMap<String, Vec<String>>,
    pub value_groups: BTreeMap<String, Vec<String>>,
    pub environment: Option<XmlNode>,
    pub territory_files: Vec<PathBuf>,
    pub sites: BTreeMap<String, Vec<EventSite>>,
    pub zones: BTreeMap<String, XmlNode>,
    pub groups: BTreeMap<String, Vec<GroupChild>>,
    pub areas: Vec<EffectArea>,
    pub safe_positions: Vec<[f32; 2]>,
    pub underground: Vec<UndergroundTrigger>,
    pub gameplay: Value,
    pub gameplay_enabled: bool,
}

impl MissionEconomy {
    pub fn global(&self, name: &str, default: f32) -> f32 {
        self.globals
            .get(name)
            .and_then(Value::as_f64)
            .map(|n| n as f32)
            .unwrap_or(default)
    }

    pub fn ambient_temp(&self, month: usize, hour: f32) -> Option<f32> {
        if !self.gameplay_enabled {
            return None;
        }
        let world = &self.gameplay["WorldsData"];
        let i = month.checked_sub(1)?;
        let lo = world["environmentMinTemps"][i].as_f64()? as f32;
        let hi = world["environmentMaxTemps"][i].as_f64()? as f32;
        Some(lo + (hi - lo) * (0.5 + 0.5 * ((hour - 14.) * std::f32::consts::PI / 12.).cos()))
    }

    pub(crate) fn load(dir: &Path, core: &EconomyCoreConfig, enabled: bool) -> Result<Self, Error> {
        let mut out = Self {
            gameplay_enabled: enabled,
            ..Self::default()
        };
        out.read_globals(dir, core)?;
        out.read_limits(dir)?;
        out.read_environment(dir)?;
        out.read_sites(dir)?;
        out.read_json(dir)?;
        Ok(out)
    }

    fn read_globals(&mut self, dir: &Path, core: &EconomyCoreConfig) -> Result<(), Error> {
        let base = dir.join("db/globals.xml");
        let mut vars = BTreeMap::new();
        for path in base.exists().then_some(base).into_iter().chain(
            core.files_of_type(CeFileType::Globals)
                .into_iter()
                .map(|p| dir.join(p)),
        ) {
            for node in document(&path, "variables")?.children {
                if node.name != "var" {
                    return Err(invalid(&path, "expected var"));
                }
                let name = required(&path, &node, "name")?.to_owned();
                let typ = node
                    .attr("type")
                    .map(str::to_owned)
                    .or_else(|| vars.get(&name).cloned())
                    .ok_or_else(|| invalid(&path, "missing global type"))?;
                let raw = required(&path, &node, "value")?;
                let value = match typ.as_str() {
                    "0" => Value::from(raw.parse::<i64>().map_err(|e| invalid(&path, e))?),
                    "1" => Value::from(number(&path, &node, "value", None)? as f64),
                    "2" => Value::from(raw),
                    _ => return Err(invalid(&path, "invalid global type")),
                };
                vars.insert(name.clone(), typ);
                self.globals.insert(name, value);
            }
        }
        let lo = self.global("LootDamageMin", 0.);
        let hi = self.global("LootDamageMax", lo);
        if !(0.0..=1.0).contains(&lo) || !(lo..=1.0).contains(&hi) {
            return Err(invalid(dir, "invalid LootDamage range"));
        }
        for key in [
            "LootSpawnAvoidance",
            "CleanupAvoidance",
            "RespawnLimit",
            "RespawnTypes",
            "WorldWetTempUpdate",
        ] {
            if self
                .globals
                .get(key)
                .is_some_and(|v| v.as_f64().is_none_or(|n| n < 0.))
            {
                return Err(invalid(dir, format!("invalid {key}")));
            }
        }
        Ok(())
    }

    fn read_limits(&mut self, dir: &Path) -> Result<(), Error> {
        for name in ["cfglimitsdefinition.xml", "cfglimitsdefinitionuser.xml"] {
            let path = dir.join(name);
            if !path.exists() {
                continue;
            }
            let user = name.contains("user");
            for section in document(&path, if user { "user_lists" } else { "lists" })?.children {
                for item in section.children {
                    let key = required(&path, &item, "name")?.to_owned();
                    if !user {
                        self.limits.entry(item.name).or_default().push(key);
                    } else {
                        let groups = match section.name.as_str() {
                            "usageflags" => &mut self.usage_groups,
                            "valueflags" => &mut self.value_groups,
                            _ => return Err(invalid(&path, "unexpected user list")),
                        };
                        let values = item
                            .children
                            .iter()
                            .map(|v| required(&path, v, "name").map(str::to_owned))
                            .collect::<Result<Vec<_>, _>>()?;
                        groups.insert(key, values);
                    }
                }
            }
        }
        Ok(())
    }

    fn read_environment(&mut self, dir: &Path) -> Result<(), Error> {
        let path = dir.join("cfgenvironment.xml");
        if path.exists() {
            let env = document(&path, "env")?;
            for file in env
                .children_named("territories")
                .flat_map(|n| n.children_named("file"))
            {
                let rel = required(&path, file, "path")?.replace('\\', "/");
                validate_safe_rel_path("file", "path", &rel)?;
                self.territory_files.push(PathBuf::from(rel));
            }
            self.territory_files.sort();
            self.territory_files.dedup();
            self.environment = Some(env);
        }
        Ok(())
    }

    fn read_sites(&mut self, dir: &Path) -> Result<(), Error> {
        let path = dir.join("cfgeventspawns.xml");
        if path.exists() {
            for event in document(&path, "eventposdef")?.children {
                if event.name != "event" {
                    return Err(invalid(&path, "expected event"));
                }
                let name = required(&path, &event, "name")?.to_owned();
                let sites = self.sites.entry(name.clone()).or_default();
                for n in event.children {
                    if n.name == "zone" {
                        self.zones.insert(name.clone(), n);
                        continue;
                    }
                    if n.name != "pos" {
                        return Err(invalid(&path, "expected pos or zone"));
                    }
                    sites.push(EventSite {
                        x: number(&path, &n, "x", None)?,
                        z: number(&path, &n, "z", None)?,
                        y: n.attr("y")
                            .map(|_| number(&path, &n, "y", None))
                            .transpose()?,
                        angle_deg: number(&path, &n, "a", Some(0.))?,
                        group: n.attr("group").map(str::to_owned),
                    });
                }
            }
        }
        let path = dir.join("cfgeventgroups.xml");
        if path.exists() {
            for group in document(&path, "eventgroupdef")?.children {
                if group.name != "group" {
                    return Err(invalid(&path, "expected group"));
                }
                let entries = self
                    .groups
                    .entry(required(&path, &group, "name")?.to_owned())
                    .or_default();
                for n in group.children {
                    if n.name != "child" {
                        return Err(invalid(&path, "expected child"));
                    }
                    let loot = |k| {
                        n.attr(k)
                            .unwrap_or("0")
                            .parse::<u32>()
                            .map_err(|e| invalid(&path, e))
                    };
                    let (loot_min, loot_max) = (loot("lootmin")?, loot("lootmax")?);
                    if loot_min > loot_max {
                        return Err(invalid(&path, "invalid loot range"));
                    }
                    entries.push(GroupChild {
                        class: required(&path, &n, "type")?.to_owned(),
                        offset: [
                            number(&path, &n, "x", None)?,
                            number(&path, &n, "y", Some(0.))?,
                            number(&path, &n, "z", None)?,
                        ],
                        angle_deg: number(&path, &n, "a", Some(0.))?,
                        loot_min,
                        loot_max,
                        deloot: match n.attr("deloot") {
                            Some("1" | "true") => true,
                            None | Some("0" | "false") => false,
                            _ => return Err(invalid(&path, "invalid deloot flag")),
                        },
                    });
                }
            }
        }
        Ok(())
    }

    fn read_json(&mut self, dir: &Path) -> Result<(), Error> {
        for name in [
            "cfgEffectArea.json",
            "cfgundergroundtriggers.json",
            "cfggameplay.json",
        ] {
            let mut path = dir.join(name);
            if !path.exists() {
                path = dir.join(name.to_ascii_lowercase());
            }
            if !path.exists() {
                continue;
            }
            let raw = read_bounded_utf8(&path, MAX_XML_BYTES)?;
            let json: Value = serde_json::from_str(raw.trim_start_matches('\u{feff}'))
                .map_err(|e| invalid(&path, e))?;
            if !json.is_object() {
                return Err(invalid(&path, "expected JSON object"));
            }
            let array = |key: &str| {
                json[key]
                    .as_array()
                    .ok_or_else(|| invalid(&path, format!("expected array {key}")))
            };
            let vector = |v: &Value| -> Result<[f32; 3], Error> {
                serde_json::from_value::<[f32; 3]>(v.clone())
                    .ok()
                    .filter(|a| a.iter().all(|n| n.is_finite()))
                    .ok_or_else(|| invalid(&path, "invalid 3D vector"))
            };
            match name {
                "cfgEffectArea.json" => {
                    for area in array("Areas")? {
                        let data = &area["Data"];
                        let dim = |k: &str, default: f32| -> Result<f32, Error> {
                            if data.get(k).is_none() {
                                return Ok(default);
                            }
                            data[k]
                                .as_f64()
                                .map(|v| v as f32)
                                .filter(|v| v.is_finite() && *v >= 0.)
                                .ok_or_else(|| invalid(&path, k))
                        };
                        let radius = dim("Radius", 0.)?;
                        if radius <= 0. {
                            return Err(invalid(&path, "invalid effect radius"));
                        }
                        self.areas.push(EffectArea {
                            name: area["AreaName"].as_str().unwrap_or_default().to_owned(),
                            class: area["Type"]
                                .as_str()
                                .unwrap_or("ContaminatedArea_Static")
                                .to_owned(),
                            position: vector(&data["Pos"])?,
                            radius,
                            above: dim("PosHeight", 25.)?,
                            below: dim("NegHeight", 10.)?,
                        });
                    }
                    if json.get("SafePositions").is_some() {
                        for p in array("SafePositions")? {
                            let pos: [f32; 2] =
                                serde_json::from_value(p.clone()).map_err(|e| invalid(&path, e))?;
                            if !pos.iter().all(|n| n.is_finite()) {
                                return Err(invalid(&path, "invalid safe position"));
                            }
                            self.safe_positions.push(pos);
                        }
                    }
                }
                "cfgundergroundtriggers.json" => {
                    for trigger in array("Triggers")? {
                        let size = vector(&trigger["Size"])?;
                        if size.iter().any(|n| *n <= 0.) {
                            return Err(invalid(&path, "invalid trigger size"));
                        }
                        self.underground.push(UndergroundTrigger {
                            position: vector(&trigger["Position"])?,
                            orientation: trigger
                                .get("Orientation")
                                .map(vector)
                                .transpose()?
                                .unwrap_or_default(),
                            size,
                        });
                    }
                }
                _ => {
                    for key in ["environmentMinTemps", "environmentMaxTemps"] {
                        if let Some(v) = json["WorldsData"].get(key)
                            && !v.as_array().is_some_and(|a| {
                                a.len() == 12
                                    && a.iter()
                                        .all(|n| n.as_f64().is_some_and(|v| (v as f32).is_finite()))
                            })
                        {
                            return Err(invalid(&path, key));
                        }
                    }
                    self.gameplay = json;
                }
            }
        }
        Ok(())
    }
}
