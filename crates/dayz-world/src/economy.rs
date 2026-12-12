//! Central Economy initial loot spawner generating deterministic static world
//! loot entries and `CreateVehicle(35)` messages across spawn bubbles.

use crate::entity::{EntityKind, NetworkObjectSpec};
use crate::replication_wire::CreateVehicleMsg;
use crate::terrain::{TerrainHeightfield, WorldBounds};
use crate::wire_codec::{encode_ground_create_location, quat_from_yaw};
use std::collections::HashMap;
use std::fmt;

const MAX_PLACEMENT_ATTEMPTS: usize = 8;
const DEFAULT_MAX_TOTAL_ITEMS: usize = 4096;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EconomyError {
    InvalidPolicy(&'static str),
    NoSpawnBubbles,
    NoEligibleItems,
    InvalidTypesXml(&'static str),
}

impl fmt::Display for EconomyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidPolicy(msg) => write!(f, "invalid CE spawn policy: {msg}"),
            Self::NoSpawnBubbles => f.write_str("no spawn bubbles available for loot placement"),
            Self::NoEligibleItems => f.write_str("no eligible loot types to spawn"),
            Self::InvalidTypesXml(msg) => write!(f, "invalid modded types.xml: {msg}"),
        }
    }
}

impl std::error::Error for EconomyError {}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct LootFlags {
    pub count_in_cargo: bool,
    pub count_in_hoarder: bool,
    pub count_in_map: bool,
    pub count_in_player: bool,
    pub crafted: bool,
    pub deloot: bool,
}

/// CE loot type specification (mirrors `types.xml` `<type>` entries without requiring `dayz-config`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LootTypeSpec {
    pub name: String,
    pub nominal: u32,
    pub min: u32,
    pub lifetime: u32,
    pub restock: u32,
    pub quantmin: i32,
    pub quantmax: i32,
    pub cost: u32,
    pub flags: LootFlags,
    pub category: Option<String>,
    pub usages: Vec<String>,
    pub values: Vec<String>,
}

/// Spatial spawn bubble metadata (from map spawn bubbles / town/military zones).
#[derive(Debug, Clone, PartialEq)]
pub struct LootSpawnBubble {
    pub name: String,
    pub center: [f32; 2],
    pub radius: f32,
    pub usages: Vec<String>,
    pub tiers: Vec<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct LootSpawnPolicy {
    pub seed: u64,
    pub max_total_items: usize,
    pub max_slope_degrees: f32,
    pub min_elevation: f32,
    pub include_deloot: bool,
    pub include_crafted: bool,
}

impl Default for LootSpawnPolicy {
    fn default() -> Self {
        Self {
            seed: 0x4345_5F53_5041_574E,
            max_total_items: DEFAULT_MAX_TOTAL_ITEMS,
            max_slope_degrees: 45.0,
            min_elevation: 0.5,
            include_deloot: false,
            include_crafted: false,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct SpawnedLootItem {
    pub type_name: String,
    pub bubble_name: String,
    pub position: [f32; 3],
    pub yaw_radians: f32,
    pub orientation: [f32; 9],
    pub quantity_pct: Option<u8>,
    pub lifetime_secs: u32,
    pub category: Option<String>,
}

impl SpawnedLootItem {
    /// Convert into a `NetworkObjectSpec` for registration in [`crate::entity::EntityRegistry`].
    pub fn to_object_spec(&self) -> NetworkObjectSpec {
        NetworkObjectSpec {
            kind: EntityKind::Item,
            shape: self.type_name.clone(),
            position: self.position,
            orientation: self.orientation,
            scale: 1.0,
            parent_net_id: None,
            local: true,
            initial_flags: 0,
        }
    }

    /// Convert into a Stage 5 `CreateVehicle(35)` wire message.
    pub fn to_create_vehicle_msg(&self, object_id: u64) -> CreateVehicleMsg {
        let create_location =
            encode_ground_create_location(self.position, quat_from_yaw(self.yaw_radians));
        CreateVehicleMsg {
            object_id,
            is_static_creation: Some(false),
            is_destroyed: Some(false),
            is_custom_primary: Some(false),
            creation_position: Some(self.position),
            creation_orientation: Some(self.orientation),
            creation_scale: Some(1.0),
            list: Some(0),
            entity_type: Some(self.type_name.clone()),
            shape: Some(String::new()),
            create_location: Some(create_location),
            ..Default::default()
        }
    }
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct EconomySpawnPlan {
    pub items: Vec<SpawnedLootItem>,
    pub skipped_unplaceable: usize,
    pub truncated_by_cap: usize,
}

/// Summary returned after registering modded [`LootTypeSpec`] or `types.xml` overlays.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CeMergeOutcome {
    pub total: usize,
    pub added: usize,
    pub overridden: usize,
}

/// Merge modded [`LootTypeSpec`] entries into `base` (case-insensitive by `name`, last-wins
/// overriding in place while appending unseen types in deterministic input order).
pub fn register_modded_loot_types(
    base: &mut Vec<LootTypeSpec>,
    overlays: impl IntoIterator<Item = LootTypeSpec>,
) -> CeMergeOutcome {
    let mut index_by_name: HashMap<String, usize> = HashMap::with_capacity(base.len());
    for (idx, item) in base.iter().enumerate() {
        let trimmed = item.name.trim();
        if !trimmed.is_empty() {
            index_by_name.entry(trimmed.to_ascii_lowercase()).or_insert(idx);
        }
    }

    let mut added = 0usize;
    let mut overridden = 0usize;
    for mut item in overlays {
        let trimmed = item.name.trim();
        if trimmed.is_empty() {
            continue;
        }
        if trimmed.len() != item.name.len() {
            item.name = trimmed.to_owned();
        }
        let key = item.name.to_ascii_lowercase();
        if let Some(&idx) = index_by_name.get(&key) {
            base[idx] = item;
            overridden += 1;
        } else {
            let idx = base.len();
            base.push(item);
            index_by_name.insert(key, idx);
            added += 1;
        }
    }

    CeMergeOutcome {
        total: base.len(),
        added,
        overridden,
    }
}

/// Parse a DayZ `types.xml` (or modded `types.xml` overlay) document into [`LootTypeSpec`]
/// entries using a fail-closed pure-`std` scanner.
pub fn parse_modded_types_xml(xml: &str) -> Result<Vec<LootTypeSpec>, EconomyError> {
    let cleaned = strip_xml_comments(xml)?;
    let lower = cleaned.to_ascii_lowercase();
    let Some(types_open_rel) = find_tag_start(&lower, "<types") else {
        return Err(EconomyError::InvalidTypesXml("missing <types> root element"));
    };
    let Some(types_body_start_rel) = cleaned[types_open_rel..].find('>') else {
        return Err(EconomyError::InvalidTypesXml("unclosed <types> opening tag"));
    };
    let types_open_tag = &cleaned[types_open_rel..=types_open_rel + types_body_start_rel];
    if types_open_tag.ends_with("/>") {
        return Ok(Vec::new());
    }
    let body_start = types_open_rel + types_body_start_rel + 1;
    let Some(types_close_rel) = lower[body_start..].find("</types>") else {
        return Err(EconomyError::InvalidTypesXml("missing </types> closing tag"));
    };
    let body = &cleaned[body_start..body_start + types_close_rel];
    let body_lower = &lower[body_start..body_start + types_close_rel];

    let mut out = Vec::new();
    let mut cursor = 0usize;
    while let Some(rel_start) = find_tag_start(&body_lower[cursor..], "<type") {
        let tag_start = cursor + rel_start;
        let Some(tag_end_rel) = body[tag_start..].find('>') else {
            return Err(EconomyError::InvalidTypesXml("unclosed <type> opening tag"));
        };
        let tag_end = tag_start + tag_end_rel;
        let open_tag = &body[tag_start..=tag_end];
        let name = extract_xml_attr(open_tag, "name")
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or(EconomyError::InvalidTypesXml("<type> missing non-empty name attribute"))?
            .to_owned();

        let (inner, next_cursor) = if open_tag.ends_with("/>") {
            ("", tag_end + 1)
        } else {
            let content_start = tag_end + 1;
            let Some(close_rel) = body_lower[content_start..].find("</type>") else {
                return Err(EconomyError::InvalidTypesXml("missing </type> closing tag"));
            };
            (
                &body[content_start..content_start + close_rel],
                content_start + close_rel + "</type>".len(),
            )
        };

        out.push(parse_single_type_block(name, inner)?);
        cursor = next_cursor;
    }

    Ok(out)
}

/// Parse a modded `types.xml` string and merge its entries into `base`.
pub fn register_modded_types_xml(
    base: &mut Vec<LootTypeSpec>,
    xml: &str,
) -> Result<CeMergeOutcome, EconomyError> {
    let parsed = parse_modded_types_xml(xml)?;
    Ok(register_modded_loot_types(base, parsed))
}

/// Return world-appropriate loot spawn bubbles inside `bounds`: uses ChernarusPlus hubs when
/// targeting ChernarusPlus (fitting within `bounds`), or scaled quadrant bubbles for custom maps.
pub fn default_loot_bubbles_for_bounds(
    world_name: &str,
    bounds: WorldBounds,
) -> Vec<LootSpawnBubble> {
    let norm = world_name.trim().to_ascii_lowercase();
    let is_chernarus = norm.is_empty() || norm == "chernarus" || norm == "chernarusplus";
    if is_chernarus {
        let matching: Vec<LootSpawnBubble> = default_chernarus_loot_bubbles()
            .into_iter()
            .filter(|b| bounds.contains(b.center[0], b.center[1]))
            .collect();
        if !matching.is_empty() {
            return matching;
        }
    }

    let w = bounds.width().max(1.0);
    let d = bounds.depth().max(1.0);
    let r_town = (w.min(d) * 0.03).clamp(15.0, 140.0);
    let r_mil = (w.min(d) * 0.035).clamp(15.0, 160.0);
    vec![
        LootSpawnBubble {
            name: "CoastTown".to_owned(),
            center: [bounds.min_x + w * 0.28, bounds.min_z + d * 0.22],
            radius: r_town,
            usages: vec!["Coast".to_owned(), "Town".to_owned(), "Medic".to_owned()],
            tiers: vec!["Tier1".to_owned()],
        },
        LootSpawnBubble {
            name: "CentralTown".to_owned(),
            center: [bounds.min_x + w * 0.50, bounds.min_z + d * 0.50],
            radius: r_town,
            usages: vec![
                "Town".to_owned(),
                "Police".to_owned(),
                "Industrial".to_owned(),
                "Farm".to_owned(),
            ],
            tiers: vec!["Tier2".to_owned(), "Tier3".to_owned()],
        },
        LootSpawnBubble {
            name: "InlandMilitary".to_owned(),
            center: [bounds.min_x + w * 0.72, bounds.min_z + d * 0.76],
            radius: r_mil,
            usages: vec!["Military".to_owned(), "Medic".to_owned()],
            tiers: vec!["Tier3".to_owned(), "Tier4".to_owned()],
        },
    ]
}

/// Representative vanilla ChernarusPlus loot spawn bubbles across coast, towns, and military zones.
pub fn default_chernarus_loot_bubbles() -> Vec<LootSpawnBubble> {
    vec![
        LootSpawnBubble {
            name: "Chernogorsk".to_owned(),
            center: [6640.0, 2580.0],
            radius: 120.0,
            usages: vec!["Town".to_owned(), "Medic".to_owned(), "Police".to_owned(), "Coast".to_owned()],
            tiers: vec!["Tier1".to_owned()],
        },
        LootSpawnBubble {
            name: "Elektrozavodsk".to_owned(),
            center: [10420.0, 2260.0],
            radius: 120.0,
            usages: vec!["Town".to_owned(), "Medic".to_owned(), "Police".to_owned(), "Coast".to_owned()],
            tiers: vec!["Tier1".to_owned()],
        },
        LootSpawnBubble {
            name: "Berezino".to_owned(),
            center: [12850.0, 9650.0],
            radius: 140.0,
            usages: vec!["Town".to_owned(), "Medic".to_owned(), "Industrial".to_owned(), "Coast".to_owned()],
            tiers: vec!["Tier1".to_owned(), "Tier2".to_owned()],
        },
        LootSpawnBubble {
            name: "BalotaAirfield".to_owned(),
            center: [4920.0, 2450.0],
            radius: 110.0,
            usages: vec!["Military".to_owned(), "Medic".to_owned()],
            tiers: vec!["Tier2".to_owned()],
        },
        LootSpawnBubble {
            name: "StarySobor".to_owned(),
            center: [6150.0, 7730.0],
            radius: 100.0,
            usages: vec!["Town".to_owned(), "Military".to_owned(), "Farm".to_owned()],
            tiers: vec!["Tier2".to_owned(), "Tier3".to_owned()],
        },
        LootSpawnBubble {
            name: "NWAF".to_owned(),
            center: [4520.0, 10250.0],
            radius: 180.0,
            usages: vec!["Military".to_owned()],
            tiers: vec!["Tier3".to_owned(), "Tier4".to_owned()],
        },
        LootSpawnBubble {
            name: "Tisy".to_owned(),
            center: [1680.0, 14120.0],
            radius: 140.0,
            usages: vec!["Military".to_owned()],
            tiers: vec!["Tier4".to_owned()],
        },
    ]
}

/// Deterministic Central Economy initial world loot spawner.
#[derive(Debug, Default, Clone, Copy)]
pub struct CentralEconomySpawner;

impl CentralEconomySpawner {
    /// Generate an initial world loot spawn plan from CE `types` + `bubbles` + optional `terrain`.
    pub fn spawn_initial_loot(
        types: &[LootTypeSpec],
        bubbles: &[LootSpawnBubble],
        terrain: Option<&TerrainHeightfield>,
        policy: &LootSpawnPolicy,
    ) -> Result<EconomySpawnPlan, EconomyError> {
        if !policy.max_slope_degrees.is_finite()
            || !(0.0..=90.0).contains(&policy.max_slope_degrees)
        {
            return Err(EconomyError::InvalidPolicy("max_slope_degrees must be in 0..=90"));
        }
        if !policy.min_elevation.is_finite() {
            return Err(EconomyError::InvalidPolicy("min_elevation must be finite"));
        }
        let valid_bubbles: Vec<&LootSpawnBubble> = bubbles
            .iter()
            .filter(|b| {
                b.center[0].is_finite()
                    && b.center[1].is_finite()
                    && b.radius.is_finite()
                    && b.radius >= 0.0
            })
            .collect();
        if valid_bubbles.is_empty() {
            return Err(EconomyError::NoSpawnBubbles);
        }

        let eligible: Vec<&LootTypeSpec> = types
            .iter()
            .filter(|t| {
                !t.name.trim().is_empty()
                    && t.nominal > 0
                    && t.flags.count_in_map
                    && (policy.include_crafted || !t.flags.crafted)
                    && (policy.include_deloot || !t.flags.deloot)
            })
            .collect();
        if eligible.is_empty() {
            return Err(EconomyError::NoEligibleItems);
        }

        let mut rng = policy.seed;
        let mut plan = EconomySpawnPlan::default();

        for spec in eligible {
            let matching_bubbles = match_bubbles_for_type(spec, &valid_bubbles);
            for _ in 0..spec.nominal {
                if plan.items.len() >= policy.max_total_items {
                    plan.truncated_by_cap += 1;
                    continue;
                }
                let bubble_idx = (next_u64(&mut rng) as usize) % matching_bubbles.len();
                let bubble = matching_bubbles[bubble_idx];

                if let Some((pos, yaw)) =
                    place_in_bubble(bubble, terrain, policy, &mut rng)
                {
                    let quantity_pct = sample_quantity(spec.quantmin, spec.quantmax, &mut rng);
                    let (sin_y, cos_y) = yaw.sin_cos();
                    let orientation = [cos_y, 0.0, -sin_y, 0.0, 1.0, 0.0, sin_y, 0.0, cos_y];
                    plan.items.push(SpawnedLootItem {
                        type_name: spec.name.clone(),
                        bubble_name: bubble.name.clone(),
                        position: pos,
                        yaw_radians: yaw,
                        orientation,
                        quantity_pct,
                        lifetime_secs: spec.lifetime,
                        category: spec.category.clone(),
                    });
                } else {
                    plan.skipped_unplaceable += 1;
                }
            }
        }

        Ok(plan)
    }
}

fn match_bubbles_for_type<'a>(
    spec: &LootTypeSpec,
    bubbles: &[&'a LootSpawnBubble],
) -> Vec<&'a LootSpawnBubble> {
    let exact: Vec<&'a LootSpawnBubble> = bubbles
        .iter()
        .copied()
        .filter(|b| {
            let usage_ok = spec.usages.is_empty()
                || spec.usages.iter().any(|u| b.usages.iter().any(|bu| bu == u));
            let tier_ok = spec.values.is_empty()
                || spec.values.iter().any(|v| b.tiers.iter().any(|bt| bt == v));
            usage_ok && tier_ok
        })
        .collect();
    if !exact.is_empty() {
        return exact;
    }
    let usage_only: Vec<&'a LootSpawnBubble> = bubbles
        .iter()
        .copied()
        .filter(|b| spec.usages.is_empty() || spec.usages.iter().any(|u| b.usages.iter().any(|bu| bu == u)))
        .collect();
    if !usage_only.is_empty() {
        return usage_only;
    }
    bubbles.to_vec()
}

fn place_in_bubble(
    bubble: &LootSpawnBubble,
    terrain: Option<&TerrainHeightfield>,
    policy: &LootSpawnPolicy,
    rng: &mut u64,
) -> Option<([f32; 3], f32)> {
    for _ in 0..MAX_PLACEMENT_ATTEMPTS {
        let r_frac = next_unit_f32(rng).sqrt();
        let theta = next_unit_f32(rng) * std::f32::consts::TAU;
        let x = bubble.center[0] + bubble.radius * r_frac * theta.cos();
        let z = bubble.center[1] + bubble.radius * r_frac * theta.sin();
        let yaw = next_unit_f32(rng) * std::f32::consts::TAU;

        match terrain {
            Some(tf) => {
                if let Ok(sample) = tf.sample_surface(x, z)
                    && sample.height >= policy.min_elevation
                    && sample.slope_degrees <= policy.max_slope_degrees
                {
                    return Some(([x, sample.height, z], yaw));
                }
            }
            None => return Some(([x, 0.0, z], yaw)),
        }
    }
    None
}

fn sample_quantity(quantmin: i32, quantmax: i32, rng: &mut u64) -> Option<u8> {
    if quantmin < 0 || quantmax < quantmin {
        return None;
    }
    let lo = quantmin.clamp(0, 100) as u32;
    let hi = quantmax.clamp(lo as i32, 100) as u32;
    let span = hi - lo + 1;
    let val = lo + ((next_u64(rng) as u32) % span);
    Some(val as u8)
}

fn next_u64(state: &mut u64) -> u64 {
    *state = state.wrapping_add(0x9e37_79b9_7f4a_7c15);
    let mut z = *state;
    z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    z ^ (z >> 31)
}

fn next_unit_f32(state: &mut u64) -> f32 {
    let bits = (next_u64(state) >> 40) as u32;
    (bits as f32) / ((1u32 << 24) as f32)
}

fn strip_xml_comments(xml: &str) -> Result<String, EconomyError> {
    let mut out = String::with_capacity(xml.len());
    let mut rest = xml;
    while let Some(start) = rest.find("<!--") {
        out.push_str(&rest[..start]);
        let after_start = &rest[start + 4..];
        let Some(end) = after_start.find("-->") else {
            return Err(EconomyError::InvalidTypesXml("unclosed XML comment"));
        };
        rest = &after_start[end + 3..];
    }
    out.push_str(rest);
    Ok(out)
}

fn find_tag_start(haystack_lower: &str, needle_lower: &str) -> Option<usize> {
    let mut offset = 0usize;
    while let Some(pos) = haystack_lower[offset..].find(needle_lower) {
        let abs = offset + pos;
        let next = haystack_lower.as_bytes().get(abs + needle_lower.len()).copied();
        if matches!(next, Some(b'>' | b'/' | b' ' | b'\t' | b'\r' | b'\n')) {
            return Some(abs);
        }
        offset = abs + needle_lower.len();
    }
    None
}

fn extract_xml_attr<'a>(tag: &'a str, attr_name: &str) -> Option<&'a str> {
    let lower = tag.to_ascii_lowercase();
    let needle = format!("{}=\"", attr_name.to_ascii_lowercase());
    let mut offset = 0usize;
    while let Some(pos) = lower[offset..].find(&needle) {
        let abs = offset + pos;
        if abs > 0 && lower.as_bytes()[abs - 1].is_ascii_alphanumeric() {
            offset = abs + needle.len();
            continue;
        }
        let val_start = abs + needle.len();
        if let Some(val_end) = tag[val_start..].find('"') {
            return Some(&tag[val_start..val_start + val_end]);
        }
        return None;
    }
    let needle_sq = format!("{}='", attr_name.to_ascii_lowercase());
    offset = 0;
    while let Some(pos) = lower[offset..].find(&needle_sq) {
        let abs = offset + pos;
        if abs > 0 && lower.as_bytes()[abs - 1].is_ascii_alphanumeric() {
            offset = abs + needle_sq.len();
            continue;
        }
        let val_start = abs + needle_sq.len();
        if let Some(val_end) = tag[val_start..].find('\'') {
            return Some(&tag[val_start..val_start + val_end]);
        }
        return None;
    }
    None
}

fn parse_xml_text_u32(inner: &str, inner_lower: &str, tag: &str) -> Result<Option<u32>, EconomyError> {
    let Some(txt) = extract_xml_element_text(inner, inner_lower, tag)? else {
        return Ok(None);
    };
    txt.trim()
        .parse::<u32>()
        .map(Some)
        .map_err(|_| EconomyError::InvalidTypesXml("invalid unsigned integer value in <type>"))
}

fn parse_xml_text_i32(inner: &str, inner_lower: &str, tag: &str) -> Result<Option<i32>, EconomyError> {
    let Some(txt) = extract_xml_element_text(inner, inner_lower, tag)? else {
        return Ok(None);
    };
    txt.trim()
        .parse::<i32>()
        .map(Some)
        .map_err(|_| EconomyError::InvalidTypesXml("invalid signed integer value in <type>"))
}

fn extract_xml_element_text<'a>(
    inner: &'a str,
    inner_lower: &str,
    tag: &str,
) -> Result<Option<&'a str>, EconomyError> {
    let open = format!("<{}", tag.to_ascii_lowercase());
    let Some(start) = find_tag_start(inner_lower, &open) else {
        return Ok(None);
    };
    let Some(gt_rel) = inner[start..].find('>') else {
        return Err(EconomyError::InvalidTypesXml("unclosed child tag in <type>"));
    };
    let content_start = start + gt_rel + 1;
    let close = format!("</{}>", tag.to_ascii_lowercase());
    let Some(close_rel) = inner_lower[content_start..].find(&close) else {
        return Err(EconomyError::InvalidTypesXml("missing closing child tag in <type>"));
    };
    Ok(Some(&inner[content_start..content_start + close_rel]))
}

fn parse_flag_attr(tag: &str, attr: &str, default: bool) -> Result<bool, EconomyError> {
    let Some(raw) = extract_xml_attr(tag, attr) else {
        return Ok(default);
    };
    match raw.trim() {
        "1" | "true" | "TRUE" => Ok(true),
        "0" | "false" | "FALSE" => Ok(false),
        _ => Err(EconomyError::InvalidTypesXml("invalid boolean flag attribute")),
    }
}

fn parse_single_type_block(name: String, inner: &str) -> Result<LootTypeSpec, EconomyError> {
    let inner_lower = inner.to_ascii_lowercase();
    let nominal = parse_xml_text_u32(inner, &inner_lower, "nominal")?.unwrap_or(0);
    let min = parse_xml_text_u32(inner, &inner_lower, "min")?.unwrap_or(0);
    let lifetime = parse_xml_text_u32(inner, &inner_lower, "lifetime")?.unwrap_or(14_400);
    let restock = parse_xml_text_u32(inner, &inner_lower, "restock")?.unwrap_or(0);
    let quantmin = parse_xml_text_i32(inner, &inner_lower, "quantmin")?.unwrap_or(-1);
    let quantmax = parse_xml_text_i32(inner, &inner_lower, "quantmax")?.unwrap_or(-1);
    let cost = parse_xml_text_u32(inner, &inner_lower, "cost")?.unwrap_or(100);

    let mut flags = LootFlags {
        count_in_map: true,
        ..Default::default()
    };
    if let Some(flags_start) = find_tag_start(&inner_lower, "<flags") {
        let Some(flags_end_rel) = inner[flags_start..].find('>') else {
            return Err(EconomyError::InvalidTypesXml("unclosed <flags> tag"));
        };
        let tag = &inner[flags_start..=flags_start + flags_end_rel];
        flags = LootFlags {
            count_in_cargo: parse_flag_attr(tag, "count_in_cargo", false)?,
            count_in_hoarder: parse_flag_attr(tag, "count_in_hoarder", false)?,
            count_in_map: parse_flag_attr(tag, "count_in_map", true)?,
            count_in_player: parse_flag_attr(tag, "count_in_player", false)?,
            crafted: parse_flag_attr(tag, "crafted", false)?,
            deloot: parse_flag_attr(tag, "deloot", false)?,
        };
    }

    let category = collect_tag_name_attrs(inner, &inner_lower, "category")?
        .into_iter()
        .next();
    let usages = collect_tag_name_attrs(inner, &inner_lower, "usage")?;
    let values = collect_tag_name_attrs(inner, &inner_lower, "value")?;

    Ok(LootTypeSpec {
        name,
        nominal,
        min,
        lifetime,
        restock,
        quantmin,
        quantmax,
        cost,
        flags,
        category,
        usages,
        values,
    })
}

fn collect_tag_name_attrs(
    inner: &str,
    inner_lower: &str,
    tag_name: &str,
) -> Result<Vec<String>, EconomyError> {
    let needle = format!("<{}", tag_name.to_ascii_lowercase());
    let mut cursor = 0usize;
    let mut out = Vec::new();
    while let Some(rel) = find_tag_start(&inner_lower[cursor..], &needle) {
        let abs = cursor + rel;
        let Some(end_rel) = inner[abs..].find('>') else {
            return Err(EconomyError::InvalidTypesXml("unclosed attribute tag in <type>"));
        };
        let tag = &inner[abs..=abs + end_rel];
        if let Some(val) = extract_xml_attr(tag, "name") {
            let trimmed = val.trim();
            if !trimmed.is_empty() {
                out.push(trimmed.to_owned());
            }
        }
        cursor = abs + end_rel + 1;
    }
    Ok(out)
}
