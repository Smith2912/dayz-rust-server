//! Typed `cfgplayerspawnpoints.xml` parser, validator, and deterministic fresh-spawn selector.

use crate::xml::{XmlError, XmlNode, parse_xml};
use std::fmt;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SpawnConfigError {
    Xml(XmlError),
    WrongRoot { found: String },
    MissingSection(&'static str),
    MissingField { section: &'static str, field: &'static str },
    MissingAttribute { element: &'static str, attr: &'static str },
    InvalidNumber { field: &'static str, value: String },
    InvalidBool { field: &'static str, value: String },
    Validation(String),
}

impl fmt::Display for SpawnConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Xml(e) => write!(f, "XML parse error: {e}"),
            Self::WrongRoot { found } => {
                write!(f, "expected <playerspawnpoints> root, found <{found}>")
            }
            Self::MissingSection(s) => write!(f, "missing required section <{s}>"),
            Self::MissingField { section, field } => {
                write!(f, "missing required field <{field}> in <{section}>")
            }
            Self::MissingAttribute { element, attr } => {
                write!(f, "missing attribute '{attr}' on <{element}>")
            }
            Self::InvalidNumber { field, value } => {
                write!(f, "invalid numeric value '{value}' for '{field}'")
            }
            Self::InvalidBool { field, value } => {
                write!(f, "invalid boolean value '{value}' for '{field}'")
            }
            Self::Validation(msg) => write!(f, "spawn config validation failed: {msg}"),
        }
    }
}

impl std::error::Error for SpawnConfigError {}

impl From<XmlError> for SpawnConfigError {
    fn from(value: XmlError) -> Self {
        Self::Xml(value)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SpawnSelectError {
    NoFreshSpawnPoints,
    NoValidSpawnPoints,
    InvalidFilter,
}

impl fmt::Display for SpawnSelectError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NoFreshSpawnPoints => f.write_str("no fresh spawn points configured"),
            Self::NoValidSpawnPoints => {
                f.write_str("no fresh spawn points matched bounds/terrain constraints")
            }
            Self::InvalidFilter => f.write_str("invalid spawn selection bounds or slope filter"),
        }
    }
}

impl std::error::Error for SpawnSelectError {}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SpawnParams {
    pub min_dist_infected: f32,
    pub max_dist_infected: f32,
    pub min_dist_player: f32,
    pub max_dist_player: f32,
    pub min_dist_static: f32,
    pub max_dist_static: f32,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GeneratorParams {
    pub grid_density: u32,
    pub grid_width: f32,
    pub grid_height: f32,
    pub min_dist_static: f32,
    pub max_dist_static: f32,
    pub min_steepness: f32,
    pub max_steepness: f32,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GroupParams {
    pub enable_groups: bool,
    pub groups_as_regular: bool,
    pub lifetime: f32,
    pub counter: i32,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SpawnPos {
    pub x: f32,
    pub z: f32,
    pub y: Option<f32>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct SpawnGroup {
    pub name: String,
    pub positions: Vec<SpawnPos>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct SpawnModeConfig {
    pub spawn_params: SpawnParams,
    pub generator_params: GeneratorParams,
    pub group_params: Option<GroupParams>,
    pub groups: Vec<SpawnGroup>,
    pub ungrouped_positions: Vec<SpawnPos>,
}

impl SpawnModeConfig {
    /// Iterate over all spawn positions in declared order as `(Option<&str>, SpawnPos)` without allocating.
    pub fn iter_positions(&self) -> impl Iterator<Item = (Option<&str>, SpawnPos)> + '_ {
        self.groups
            .iter()
            .flat_map(|group| {
                group
                    .positions
                    .iter()
                    .copied()
                    .map(move |pos| (Some(group.name.as_str()), pos))
            })
            .chain(self.ungrouped_positions.iter().copied().map(|pos| (None, pos)))
    }

    /// Collect all spawn positions in declared order as `(Option<&str>, SpawnPos)`.
    pub fn all_positions(&self) -> Vec<(Option<&str>, SpawnPos)> {
        let mut out = Vec::with_capacity(self.position_count());
        out.extend(self.iter_positions());
        out
    }

    pub fn position_count(&self) -> usize {
        self.groups.iter().map(|g| g.positions.len()).sum::<usize>()
            + self.ungrouped_positions.len()
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct PlayerSpawnPointsConfig {
    pub fresh: SpawnModeConfig,
    pub hop: Option<SpawnModeConfig>,
    pub travel: Option<SpawnModeConfig>,
}

/// Optional world-space bounding box filter for spawn selection.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SpawnBounds {
    pub min_x: f32,
    pub min_z: f32,
    pub max_x: f32,
    pub max_z: f32,
}

impl SpawnBounds {
    pub fn is_valid(&self) -> bool {
        self.min_x.is_finite()
            && self.max_x.is_finite()
            && self.min_z.is_finite()
            && self.max_z.is_finite()
            && self.min_x <= self.max_x
            && self.min_z <= self.max_z
    }

    pub fn contains(&self, x: f32, z: f32) -> bool {
        x.is_finite()
            && z.is_finite()
            && x >= self.min_x
            && x <= self.max_x
            && z >= self.min_z
            && z <= self.max_z
    }
}

/// Terrain height and slope returned by a caller-supplied terrain query closure.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SpawnTerrainProbe {
    pub height: f32,
    pub slope_degrees: f32,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct SpawnSelectOptions {
    pub bounds: Option<SpawnBounds>,
    pub group_filter: Option<String>,
    /// Maximum allowed terrain slope in degrees `[0, 90]`. If `None`, uses
    /// `fresh.generator_params.max_steepness.abs().min(90.0)` when probing terrain.
    pub max_slope_degrees: Option<f32>,
    /// Optional minimum elevation (e.g. sea-level clearance).
    pub min_height: Option<f32>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct SelectedSpawn {
    pub group_name: Option<String>,
    pub x: f32,
    pub y: f32,
    pub z: f32,
    pub slope_degrees: Option<f32>,
    pub candidate_index: usize,
    pub total_candidates: usize,
}

pub type SpawnCandidate<'a> = (Option<&'a str>, SpawnPos, Option<SpawnTerrainProbe>);

impl PlayerSpawnPointsConfig {
    /// Parse and validate `cfgplayerspawnpoints.xml`.
    pub fn parse(xml: &str) -> Result<Self, SpawnConfigError> {
        let root = parse_xml(xml)?;
        if root.name != "playerspawnpoints" {
            return Err(SpawnConfigError::WrongRoot { found: root.name });
        }
        let fresh_node = root
            .child("fresh")
            .ok_or(SpawnConfigError::MissingSection("fresh"))?;
        let fresh = parse_mode(fresh_node)?;
        let hop = root.child("hop").map(parse_mode).transpose()?;
        let travel = root.child("travel").map(parse_mode).transpose()?;

        let cfg = Self { fresh, hop, travel };
        cfg.validate()?;
        Ok(cfg)
    }

    /// Validate numeric ranges, bounds consistency, and non-empty fresh spawns.
    pub fn validate(&self) -> Result<(), SpawnConfigError> {
        validate_mode("fresh", &self.fresh, true)?;
        if let Some(hop) = &self.hop {
            validate_mode("hop", hop, false)?;
        }
        if let Some(travel) = &self.travel {
            validate_mode("travel", travel, false)?;
        }
        Ok(())
    }

    /// Deterministically select a fresh-spawn point without querying terrain elevation/slope.
    pub fn select_fresh_spawn(
        &self,
        seed: u64,
        options: &SpawnSelectOptions,
    ) -> Result<SelectedSpawn, SpawnSelectError> {
        select_from_mode(&self.fresh, seed, options, None::<&mut fn(f32, f32) -> Option<SpawnTerrainProbe>>)
    }

    /// Deterministically select a fresh-spawn point, filtering candidates by bounds and
    /// a terrain query closure returning `Option<SpawnTerrainProbe>` (`None` = out of terrain bounds).
    pub fn select_fresh_spawn_with_terrain<F>(
        &self,
        seed: u64,
        options: &SpawnSelectOptions,
        mut probe: F,
    ) -> Result<SelectedSpawn, SpawnSelectError>
    where
        F: FnMut(f32, f32) -> Option<SpawnTerrainProbe>,
    {
        select_from_mode(&self.fresh, seed, options, Some(&mut probe))
    }

    /// Return all fresh-spawn candidates passing `options` and optional terrain probe.
    pub fn filter_fresh_candidates<F>(
        &self,
        options: &SpawnSelectOptions,
        mut probe: Option<F>,
    ) -> Result<Vec<SpawnCandidate<'_>>, SpawnSelectError>
    where
        F: FnMut(f32, f32) -> Option<SpawnTerrainProbe>,
    {
        let probe_ref = probe
            .as_mut()
            .map(|f| f as &mut dyn FnMut(f32, f32) -> Option<SpawnTerrainProbe>);
        filter_mode_candidates(&self.fresh, options, probe_ref)
    }
}

fn select_from_mode<F>(
    mode: &SpawnModeConfig,
    seed: u64,
    options: &SpawnSelectOptions,
    probe: Option<&mut F>,
) -> Result<SelectedSpawn, SpawnSelectError>
where
    F: FnMut(f32, f32) -> Option<SpawnTerrainProbe>,
{
    let dyn_probe = probe.map(|f| f as &mut dyn FnMut(f32, f32) -> Option<SpawnTerrainProbe>);
    let candidates = filter_mode_candidates(mode, options, dyn_probe)?;
    let total_candidates = candidates.len();
    let idx = (splitmix64(seed) as usize) % total_candidates;
    let (group_name, pos, terrain) = &candidates[idx];
    let (y, slope_degrees) = match terrain {
        Some(t) => (t.height, Some(t.slope_degrees)),
        None => (pos.y.unwrap_or(0.0), None),
    };
    Ok(SelectedSpawn {
        group_name: group_name.map(str::to_owned),
        x: pos.x,
        y,
        z: pos.z,
        slope_degrees,
        candidate_index: idx,
        total_candidates,
    })
}

fn filter_mode_candidates<'a>(
    mode: &'a SpawnModeConfig,
    options: &SpawnSelectOptions,
    mut probe: Option<&mut dyn FnMut(f32, f32) -> Option<SpawnTerrainProbe>>,
) -> Result<Vec<SpawnCandidate<'a>>, SpawnSelectError> {
    if mode.position_count() == 0 {
        return Err(SpawnSelectError::NoFreshSpawnPoints);
    }
    if let Some(bounds) = options.bounds
        && !bounds.is_valid()
    {
        return Err(SpawnSelectError::InvalidFilter);
    }
    if let Some(max_slope) = options.max_slope_degrees
        && (!max_slope.is_finite() || !(0.0..=90.0).contains(&max_slope))
    {
        return Err(SpawnSelectError::InvalidFilter);
    }
    if let Some(min_h) = options.min_height
        && !min_h.is_finite()
    {
        return Err(SpawnSelectError::InvalidFilter);
    }

    let max_slope = options
        .max_slope_degrees
        .unwrap_or_else(|| mode.generator_params.max_steepness.abs().clamp(0.0, 90.0));
    let min_slope = mode.generator_params.min_steepness;

    let mut valid = Vec::new();
    for (group_name, pos) in mode.iter_positions() {
        if let Some(filter_group) = options.group_filter.as_deref()
            && group_name != Some(filter_group)
        {
            continue;
        }
        if !pos.x.is_finite() || !pos.z.is_finite() {
            continue;
        }
        if let Some(bounds) = options.bounds
            && !bounds.contains(pos.x, pos.z)
        {
            continue;
        }
        let terrain = if let Some(ref mut query) = probe {
            let Some(sample) = query(pos.x, pos.z) else {
                continue;
            };
            if !sample.height.is_finite() || !sample.slope_degrees.is_finite() {
                continue;
            }
            if sample.slope_degrees > max_slope || sample.slope_degrees < min_slope {
                continue;
            }
            if let Some(min_h) = options.min_height
                && sample.height < min_h
            {
                continue;
            }
            Some(sample)
        } else {
            if let (Some(min_h), Some(y)) = (options.min_height, pos.y)
                && y < min_h
            {
                continue;
            }
            None
        };
        valid.push((group_name, pos, terrain));
    }

    if valid.is_empty() {
        return Err(SpawnSelectError::NoValidSpawnPoints);
    }
    Ok(valid)
}

fn splitmix64(mut x: u64) -> u64 {
    x = x.wrapping_add(0x9e37_79b9_7f4a_7c15);
    x = (x ^ (x >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    x ^ (x >> 31)
}

fn parse_mode(node: &XmlNode) -> Result<SpawnModeConfig, SpawnConfigError> {
    let sp = node
        .child("spawn_params")
        .ok_or(SpawnConfigError::MissingSection("spawn_params"))?;
    let gp = node
        .child("generator_params")
        .ok_or(SpawnConfigError::MissingSection("generator_params"))?;
    let grp = node.child("group_params").map(parse_group_params).transpose()?;
    let bubbles = node
        .child("generator_posbubbles")
        .ok_or(SpawnConfigError::MissingSection("generator_posbubbles"))?;

    let mut groups = Vec::new();
    let mut ungrouped_positions = Vec::new();
    for child in &bubbles.children {
        if child.name == "group" {
            let name = child
                .attr("name")
                .ok_or(SpawnConfigError::MissingAttribute {
                    element: "group",
                    attr: "name",
                })?
                .to_owned();
            let mut positions = Vec::new();
            for pos_node in child.children_named("pos") {
                positions.push(parse_pos(pos_node)?);
            }
            groups.push(SpawnGroup { name, positions });
        } else if child.name == "pos" {
            ungrouped_positions.push(parse_pos(child)?);
        }
    }

    Ok(SpawnModeConfig {
        spawn_params: parse_spawn_params(sp)?,
        generator_params: parse_generator_params(gp)?,
        group_params: grp,
        groups,
        ungrouped_positions,
    })
}

fn parse_spawn_params(node: &XmlNode) -> Result<SpawnParams, SpawnConfigError> {
    Ok(SpawnParams {
        min_dist_infected: req_f32(node, "spawn_params", "min_dist_infected")?,
        max_dist_infected: req_f32(node, "spawn_params", "max_dist_infected")?,
        min_dist_player: req_f32(node, "spawn_params", "min_dist_player")?,
        max_dist_player: req_f32(node, "spawn_params", "max_dist_player")?,
        min_dist_static: req_f32(node, "spawn_params", "min_dist_static")?,
        max_dist_static: req_f32(node, "spawn_params", "max_dist_static")?,
    })
}

fn parse_generator_params(node: &XmlNode) -> Result<GeneratorParams, SpawnConfigError> {
    Ok(GeneratorParams {
        grid_density: req_u32(node, "generator_params", "grid_density")?,
        grid_width: req_f32(node, "generator_params", "grid_width")?,
        grid_height: req_f32(node, "generator_params", "grid_height")?,
        min_dist_static: req_f32(node, "generator_params", "min_dist_static")?,
        max_dist_static: req_f32(node, "generator_params", "max_dist_static")?,
        min_steepness: req_f32(node, "generator_params", "min_steepness")?,
        max_steepness: req_f32(node, "generator_params", "max_steepness")?,
    })
}

fn parse_group_params(node: &XmlNode) -> Result<GroupParams, SpawnConfigError> {
    Ok(GroupParams {
        enable_groups: req_bool(node, "group_params", "enablegroups")?,
        groups_as_regular: req_bool(node, "group_params", "groups_as_regular")?,
        lifetime: req_f32(node, "group_params", "lifetime")?,
        counter: req_i32(node, "group_params", "counter")?,
    })
}

fn parse_pos(node: &XmlNode) -> Result<SpawnPos, SpawnConfigError> {
    let x_str = node.attr("x").ok_or(SpawnConfigError::MissingAttribute {
        element: "pos",
        attr: "x",
    })?;
    let z_str = node.attr("z").ok_or(SpawnConfigError::MissingAttribute {
        element: "pos",
        attr: "z",
    })?;
    let x = parse_finite_f32("x", x_str)?;
    let z = parse_finite_f32("z", z_str)?;
    let y = node
        .attr("y")
        .map(|s| parse_finite_f32("y", s))
        .transpose()?;
    Ok(SpawnPos { x, z, y })
}

fn req_text<'a>(
    parent: &'a XmlNode,
    section: &'static str,
    field: &'static str,
) -> Result<&'a str, SpawnConfigError> {
    let child = parent
        .child(field)
        .ok_or(SpawnConfigError::MissingField { section, field })?;
    Ok(child.trimmed_text())
}

fn parse_finite_f32(field: &'static str, s: &str) -> Result<f32, SpawnConfigError> {
    let v = s
        .trim()
        .parse::<f32>()
        .map_err(|_| SpawnConfigError::InvalidNumber {
            field,
            value: s.to_owned(),
        })?;
    if !v.is_finite() {
        return Err(SpawnConfigError::InvalidNumber {
            field,
            value: s.to_owned(),
        });
    }
    Ok(v)
}

fn req_f32(
    parent: &XmlNode,
    section: &'static str,
    field: &'static str,
) -> Result<f32, SpawnConfigError> {
    parse_finite_f32(field, req_text(parent, section, field)?)
}

fn req_u32(
    parent: &XmlNode,
    section: &'static str,
    field: &'static str,
) -> Result<u32, SpawnConfigError> {
    let s = req_text(parent, section, field)?;
    s.parse::<u32>()
        .map_err(|_| SpawnConfigError::InvalidNumber {
            field,
            value: s.to_owned(),
        })
}

fn req_i32(
    parent: &XmlNode,
    section: &'static str,
    field: &'static str,
) -> Result<i32, SpawnConfigError> {
    let s = req_text(parent, section, field)?;
    s.parse::<i32>()
        .map_err(|_| SpawnConfigError::InvalidNumber {
            field,
            value: s.to_owned(),
        })
}

fn req_bool(
    parent: &XmlNode,
    section: &'static str,
    field: &'static str,
) -> Result<bool, SpawnConfigError> {
    let s = req_text(parent, section, field)?;
    if s.eq_ignore_ascii_case("true") || s == "1" {
        Ok(true)
    } else if s.eq_ignore_ascii_case("false") || s == "0" {
        Ok(false)
    } else {
        Err(SpawnConfigError::InvalidBool {
            field,
            value: s.to_owned(),
        })
    }
}

fn validate_mode(
    name: &'static str,
    mode: &SpawnModeConfig,
    require_nonempty: bool,
) -> Result<(), SpawnConfigError> {
    let sp = &mode.spawn_params;
    if sp.min_dist_infected < 0.0 || sp.min_dist_infected > sp.max_dist_infected {
        return Err(SpawnConfigError::Validation(format!(
            "{name}: invalid infected distance range ({}..{})",
            sp.min_dist_infected, sp.max_dist_infected
        )));
    }
    if sp.min_dist_player < 0.0 || sp.min_dist_player > sp.max_dist_player {
        return Err(SpawnConfigError::Validation(format!(
            "{name}: invalid player distance range ({}..{})",
            sp.min_dist_player, sp.max_dist_player
        )));
    }
    if sp.min_dist_static < 0.0 || sp.min_dist_static > sp.max_dist_static {
        return Err(SpawnConfigError::Validation(format!(
            "{name}: invalid spawn static distance range ({}..{})",
            sp.min_dist_static, sp.max_dist_static
        )));
    }

    let gp = &mode.generator_params;
    if gp.grid_density == 0 || gp.grid_width <= 0.0 || gp.grid_height <= 0.0 {
        return Err(SpawnConfigError::Validation(format!(
            "{name}: grid_density, grid_width, and grid_height must be > 0"
        )));
    }
    if gp.min_dist_static < 0.0 || gp.min_dist_static > gp.max_dist_static {
        return Err(SpawnConfigError::Validation(format!(
            "{name}: invalid generator static distance range ({}..{})",
            gp.min_dist_static, gp.max_dist_static
        )));
    }
    if gp.min_steepness < -90.0
        || gp.max_steepness > 90.0
        || gp.min_steepness > gp.max_steepness
    {
        return Err(SpawnConfigError::Validation(format!(
            "{name}: invalid steepness range ({}..{})",
            gp.min_steepness, gp.max_steepness
        )));
    }
    if let Some(grp) = &mode.group_params
        && grp.lifetime < 0.0
    {
        return Err(SpawnConfigError::Validation(format!(
            "{name}: group lifetime must be >= 0"
        )));
    }
    for group in &mode.groups {
        if group.name.trim().is_empty() {
            return Err(SpawnConfigError::Validation(format!(
                "{name}: spawn group name cannot be empty"
            )));
        }
    }
    if require_nonempty && mode.position_count() == 0 {
        return Err(SpawnConfigError::Validation(format!(
            "{name}: must contain at least one spawn position"
        )));
    }
    Ok(())
}
