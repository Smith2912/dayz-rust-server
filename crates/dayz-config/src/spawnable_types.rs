//! Pure-Rust streaming `cfgspawnabletypes.xml` parser and overlay merger.

use crate::fast_hash::{FxBuildHasher, FxHashMap};
use crate::xml::{
    Cursor, MAX_XML_BYTES, XmlError, unescape_entities, unescape_entities_into, validate_entities,
};
use std::fmt;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SpawnableTypesXmlError {
    Xml(XmlError),
    WrongRoot { found: String },
    UnexpectedChild { section: &'static str, tag: String },
    MissingAttribute {
        type_name: String,
        element: &'static str,
        attr: &'static str,
    },
    InvalidFloat {
        type_name: String,
        element: &'static str,
        attr: &'static str,
        value: String,
    },
}

impl fmt::Display for SpawnableTypesXmlError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Xml(e) => write!(f, "XML parse error: {e}"),
            Self::WrongRoot { found } => {
                write!(f, "expected <spawnabletypes> root, found <{found}>")
            }
            Self::UnexpectedChild { section, tag } => {
                write!(f, "unexpected element <{tag}> inside <{section}>")
            }
            Self::MissingAttribute {
                type_name,
                element,
                attr,
            } => write!(
                f,
                "spawnable type '{type_name}': missing attribute '{attr}' on <{element}>"
            ),
            Self::InvalidFloat {
                type_name,
                element,
                attr,
                value,
            } => write!(
                f,
                "spawnable type '{type_name}': invalid float '{value}' for {element}@{attr}"
            ),
        }
    }
}

impl std::error::Error for SpawnableTypesXmlError {}

impl From<XmlError> for SpawnableTypesXmlError {
    fn from(value: XmlError) -> Self {
        Self::Xml(value)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct SpawnableItemChance {
    pub name: String,
    pub chance: f32,
}

#[derive(Debug, Clone, PartialEq)]
pub struct SpawnableItemGroup {
    pub chance: f32,
    pub preset: Option<String>,
    pub items: Vec<SpawnableItemChance>,
    has_explicit_chance: bool,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct RandomPresetsConfig {
    cargo: FxHashMap<String, (f32, Vec<SpawnableItemChance>)>,
    attachments: FxHashMap<String, (f32, Vec<SpawnableItemChance>)>,
}

impl RandomPresetsConfig {
    /// Parse `cfgrandompresets.xml` (`<randompresets>` -> `<cargo>` / `<attachments>`).
    pub fn parse_str(xml: &str) -> Result<Self, SpawnableTypesXmlError> {
        if xml.len() > MAX_XML_BYTES {
            return Err(SpawnableTypesXmlError::Xml(XmlError::InputTooLarge));
        }
        let trimmed_bom = xml.strip_prefix('\u{feff}').unwrap_or(xml);
        let mut cursor = Cursor::new(trimmed_bom);
        cursor.skip_misc()?;
        if cursor.is_eof() {
            return Err(SpawnableTypesXmlError::Xml(XmlError::EmptyDocument));
        }
        if cursor.starts_with_bytes(b"</") {
            cursor.pos += 2;
            let name = cursor.read_name().unwrap_or("").to_owned();
            return Err(SpawnableTypesXmlError::Xml(
                XmlError::UnexpectedClosingTag(name),
            ));
        }

        let mut seen_attrs = Vec::with_capacity(8);
        let (root_name, root_self_closing) =
            cursor.parse_open_tag_with_amp(&mut seen_attrs, |_, raw, has_amp| {
                if has_amp {
                    validate_entities(raw)
                } else {
                    Ok(())
                }
            })?;
        if root_name != "randompresets" {
            return Err(SpawnableTypesXmlError::WrongRoot {
                found: root_name.to_owned(),
            });
        }

        let mut out = Self::default();
        let mut scratch = String::with_capacity(64);
        if !root_self_closing {
            loop {
                cursor.skip_ws();
                let Some(b) = cursor.peek() else {
                    return Err(SpawnableTypesXmlError::Xml(XmlError::UnexpectedEof));
                };
                if b == b'<' {
                    match cursor.peek_at(1) {
                        Some(b'/') => {
                            cursor.read_closing_tag_checked("randompresets")?;
                            break;
                        }
                        Some(b'!') if cursor.starts_with_bytes(b"<!--") => {
                            cursor.skip_comment_body()?;
                        }
                        Some(b'!') if cursor.starts_with_bytes(b"<![CDATA[") => {
                            let _ = cursor.read_cdata_slice()?;
                        }
                        _ => {
                            let mut raw_name: Option<&str> = None;
                            let mut raw_chance: Option<&str> = None;
                            let (tag_name, self_closing) =
                                cursor.parse_open_tag_with(&mut seen_attrs, |attr, raw| {
                                    validate_entities(raw)?;
                                    match attr {
                                        "name" => raw_name = Some(raw),
                                        "chance" => raw_chance = Some(raw),
                                        _ => {}
                                    }
                                    Ok(())
                                })?;
                            match tag_name {
                                "cargo" | "attachments" => {
                                    let is_attachments = tag_name == "attachments";
                                    let group_tag: &'static str = if is_attachments {
                                        "attachments"
                                    } else {
                                        "cargo"
                                    };
                                    let preset_name = match raw_name {
                                        Some(raw) => unescape_entities(raw)?,
                                        None => {
                                            return Err(SpawnableTypesXmlError::MissingAttribute {
                                                type_name: "<preset>".to_owned(),
                                                element: group_tag,
                                                attr: "name",
                                            });
                                        }
                                    };
                                    let chance = match raw_chance {
                                        Some(raw) => parse_f32_attr(
                                            &preset_name,
                                            group_tag,
                                            "chance",
                                            raw,
                                            &mut scratch,
                                        )?,
                                        None => 1.0,
                                    };
                                    let items = if self_closing {
                                        Vec::new()
                                    } else {
                                        parse_spawnable_group_body(
                                            &mut cursor,
                                            &preset_name,
                                            group_tag,
                                            chance,
                                            true,
                                            &mut seen_attrs,
                                            &mut scratch,
                                        )?
                                        .items
                                    };
                                    let map = if is_attachments {
                                        &mut out.attachments
                                    } else {
                                        &mut out.cargo
                                    };
                                    map.insert(preset_name, (chance, items));
                                }
                                other => {
                                    if !self_closing {
                                        cursor.skip_element_body(other, 1)?;
                                    }
                                }
                            }
                        }
                    }
                } else {
                    let raw = cursor.scan_text_until_tag();
                    validate_entities(raw)?;
                }
            }
        }
        cursor.skip_misc()?;
        if !cursor.is_eof() {
            if cursor.peek() == Some(b'<') && cursor.peek_at(1) != Some(b'/') {
                return Err(SpawnableTypesXmlError::Xml(
                    XmlError::MultipleRootElements,
                ));
            }
            return Err(SpawnableTypesXmlError::Xml(XmlError::TrailingContent));
        }
        Ok(out)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct SpawnableTypeDef {
    pub name: String,
    pub hoarder: bool,
    pub damage_min: Option<f32>,
    pub damage_max: Option<f32>,
    pub tags: Vec<String>,
    pub attachments: Vec<SpawnableItemGroup>,
    pub cargo: Vec<SpawnableItemGroup>,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct SpawnableTypesConfig {
    entries: Vec<SpawnableTypeDef>,
    index: FxHashMap<String, usize>,
}

impl SpawnableTypesConfig {
    /// Parse `cfgspawnabletypes.xml` using streaming `xml::Cursor`.
    pub fn parse_str(xml: &str) -> Result<Self, SpawnableTypesXmlError> {
        if xml.len() > MAX_XML_BYTES {
            return Err(SpawnableTypesXmlError::Xml(XmlError::InputTooLarge));
        }
        let trimmed_bom = xml.strip_prefix('\u{feff}').unwrap_or(xml);
        let mut cursor = Cursor::new(trimmed_bom);
        cursor.skip_misc()?;
        if cursor.is_eof() {
            return Err(SpawnableTypesXmlError::Xml(XmlError::EmptyDocument));
        }
        if cursor.starts_with_bytes(b"</") {
            cursor.pos += 2;
            let name = cursor.read_name().unwrap_or("").to_owned();
            return Err(SpawnableTypesXmlError::Xml(
                XmlError::UnexpectedClosingTag(name),
            ));
        }

        let mut seen_attrs = Vec::with_capacity(8);
        let (root_name, root_self_closing) =
            cursor.parse_open_tag_with_amp(&mut seen_attrs, |_, raw, has_amp| {
                if has_amp {
                    validate_entities(raw)
                } else {
                    Ok(())
                }
            })?;
        if root_name != "spawnabletypes" {
            return Err(SpawnableTypesXmlError::WrongRoot {
                found: root_name.to_owned(),
            });
        }

        let estimated = (trimmed_bom.len() / 256).clamp(8, 8192);
        let mut entries = Vec::with_capacity(estimated);
        let mut index = FxHashMap::with_capacity_and_hasher(estimated, FxBuildHasher::default());
        let mut scratch = String::with_capacity(64);

        if !root_self_closing {
            loop {
                cursor.skip_ws();
                let Some(b) = cursor.peek() else {
                    return Err(SpawnableTypesXmlError::Xml(XmlError::UnexpectedEof));
                };
                if b == b'<' {
                    match cursor.peek_at(1) {
                        Some(b'/') => {
                            cursor.read_closing_tag_checked("spawnabletypes")?;
                            break;
                        }
                        Some(b'!') if cursor.starts_with_bytes(b"<!--") => {
                            cursor.skip_comment_body()?;
                        }
                        Some(b'!') if cursor.starts_with_bytes(b"<![CDATA[") => {
                            let _ = cursor.read_cdata_slice()?;
                        }
                        _ => {
                            let entry = parse_spawnable_type_stream(
                                &mut cursor,
                                &mut seen_attrs,
                                &mut scratch,
                            )?;
                            if let Some(&idx) = index.get(&entry.name) {
                                entries[idx] = entry;
                            } else {
                                let idx = entries.len();
                                index.insert(entry.name.clone(), idx);
                                entries.push(entry);
                            }
                        }
                    }
                } else {
                    let raw = cursor.scan_text_until_tag();
                    validate_entities(raw)?;
                }
            }
        }

        cursor.skip_misc()?;
        if !cursor.is_eof() {
            if cursor.peek() == Some(b'<') && cursor.peek_at(1) != Some(b'/') {
                return Err(SpawnableTypesXmlError::Xml(
                    XmlError::MultipleRootElements,
                ));
            }
            return Err(SpawnableTypesXmlError::Xml(XmlError::TrailingContent));
        }

        for entry in &entries {
            validate_damage(entry)?;
        }
        Ok(Self { entries, index })
    }

    pub fn entries(&self) -> &[SpawnableTypeDef] {
        &self.entries
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn get(&self, classname: &str) -> Option<&SpawnableTypeDef> {
        self.index.get(classname).map(|&idx| &self.entries[idx])
    }

    /// Preserve sections omitted by a partial CE file. An explicit empty group clears that list.
    pub fn merge_partial_xml(&mut self, xml: &str) -> Result<usize, SpawnableTypesXmlError> {
        let mut patch = Self::parse_str(xml)?;
        for entry in &mut patch.entries {
            if let Some(old) = self.get(&entry.name) {
                entry.hoarder |= old.hoarder;
                entry.damage_min = entry.damage_min.or(old.damage_min);
                entry.damage_max = entry.damage_max.or(old.damage_max);
                if entry.tags.is_empty() {
                    entry.tags.clone_from(&old.tags);
                }
                if entry.cargo.is_empty() {
                    entry.cargo.clone_from(&old.cargo);
                }
                if entry.attachments.is_empty() {
                    entry.attachments.clone_from(&old.attachments);
                }
            }
            validate_damage(entry)?;
            entry
                .attachments
                .retain(|g| !g.items.is_empty() || g.preset.is_some());
            entry
                .cargo
                .retain(|g| !g.items.is_empty() || g.preset.is_some());
        }
        Ok(self.merge_overrides(&patch))
    }

    /// Merge `overlay` into `self` with last-override-wins per item classname.
    pub fn merge_overrides(&mut self, overlay: &SpawnableTypesConfig) -> usize {
        let mut applied = 0usize;
        self.entries.reserve(overlay.entries.len());
        self.index.reserve(overlay.entries.len());
        for entry in &overlay.entries {
            if let Some(&idx) = self.index.get(&entry.name) {
                self.entries[idx] = entry.clone();
            } else {
                let idx = self.entries.len();
                self.index.insert(entry.name.clone(), idx);
                self.entries.push(entry.clone());
            }
            applied += 1;
        }
        applied
    }

    /// Resolve `preset="..."` groups in `cfgspawnabletypes.xml` using `cfgrandompresets.xml`.
    /// Returns the number of groups populated from presets.
    pub fn resolve_random_presets(&mut self, presets: &RandomPresetsConfig) -> usize {
        let mut resolved = 0usize;
        for entry in &mut self.entries {
            for group in &mut entry.attachments {
                let Some(name) = group.preset.as_deref() else {
                    continue;
                };
                if !group.items.is_empty() {
                    continue;
                }
                if let Some((preset_chance, items)) =
                    presets.attachments.get(name).or_else(|| presets.cargo.get(name))
                {
                    if !group.has_explicit_chance {
                        group.chance = *preset_chance;
                    }
                    group.items.clone_from(items);
                    resolved += 1;
                }
            }
            for group in &mut entry.cargo {
                let Some(name) = group.preset.as_deref() else {
                    continue;
                };
                if !group.items.is_empty() {
                    continue;
                }
                if let Some((preset_chance, items)) =
                    presets.cargo.get(name).or_else(|| presets.attachments.get(name))
                {
                    if !group.has_explicit_chance {
                        group.chance = *preset_chance;
                    }
                    group.items.clone_from(items);
                    resolved += 1;
                }
            }
        }
        resolved
    }

    /// Deterministically roll attachment classnames configured for `classname`.
    pub fn default_attachments_for(&self, classname: &str, seed: u64) -> Vec<String> {
        let Some(def) = self.get(classname) else {
            return Vec::new();
        };
        roll_groups(&def.attachments, seed ^ 0xA77A_C400_0000_0001)
    }

    /// Deterministically roll cargo classnames configured for `classname`.
    pub fn default_cargo_for(&self, classname: &str, seed: u64) -> Vec<String> {
        let Some(def) = self.get(classname) else {
            return Vec::new();
        };
        roll_groups(&def.cargo, seed ^ 0xCA46_0000_0000_0002)
    }
}

fn next_roll01(state: &mut u64) -> f32 {
    *state = state.wrapping_add(0x9E37_79B9_7F4A_7C15);
    let mut z = *state;
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^= z >> 31;
    let mant = (z >> 40) as u32;
    (mant as f32) / ((1u32 << 24) as f32)
}

fn roll_groups(groups: &[SpawnableItemGroup], seed: u64) -> Vec<String> {
    let mut out = Vec::new();
    let mut rng = seed.wrapping_add(1);
    for group in groups {
        let group_roll = next_roll01(&mut rng);
        if group_roll > group.chance.clamp(0.0, 1.0) || group.items.is_empty() {
            continue;
        }
        let sum_chance: f32 = group.items.iter().map(|i| i.chance.max(0.0)).sum();
        if group.items.len() > 1 && sum_chance <= 1.001 {
            let pick = next_roll01(&mut rng);
            let mut accum = 0.0f32;
            for item in &group.items {
                accum += item.chance.clamp(0.0, 1.0);
                if pick < accum {
                    out.push(item.name.clone());
                    break;
                }
            }
        } else {
            for item in &group.items {
                if next_roll01(&mut rng) <= item.chance.clamp(0.0, 1.0) {
                    out.push(item.name.clone());
                }
            }
        }
    }
    out
}

fn parse_spawnable_type_stream<'a>(
    cursor: &mut Cursor<'a>,
    seen_attrs: &mut Vec<&'a str>,
    scratch: &mut String,
) -> Result<SpawnableTypeDef, SpawnableTypesXmlError> {
    let mut raw_name: Option<&'a str> = None;
    let (tag_name, self_closing) = cursor.parse_open_tag_with(seen_attrs, |attr, raw| {
        validate_entities(raw)?;
        if attr == "name" {
            raw_name = Some(raw);
        }
        Ok(())
    })?;

    if tag_name != "type" {
        return Err(SpawnableTypesXmlError::UnexpectedChild {
            section: "spawnabletypes",
            tag: tag_name.to_owned(),
        });
    }

    let name = match raw_name {
        Some(raw) => unescape_entities(raw)?,
        None => {
            return Err(SpawnableTypesXmlError::MissingAttribute {
                type_name: "<unnamed>".to_owned(),
                element: "type",
                attr: "name",
            });
        }
    };

    let mut def = SpawnableTypeDef {
        name: name.clone(),
        hoarder: false,
        damage_min: None,
        damage_max: None,
        tags: Vec::new(),
        attachments: Vec::new(),
        cargo: Vec::new(),
    };

    if self_closing {
        return Ok(def);
    }

    loop {
        cursor.skip_ws();
        let Some(b) = cursor.peek() else {
            return Err(SpawnableTypesXmlError::Xml(XmlError::UnexpectedEof));
        };
        if b == b'<' {
            match cursor.peek_at(1) {
                Some(b'/') => {
                    cursor.read_closing_tag_checked("type")?;
                    break;
                }
                Some(b'!') if cursor.starts_with_bytes(b"<!--") => {
                    cursor.skip_comment_body()?;
                }
                Some(b'!') if cursor.starts_with_bytes(b"<![CDATA[") => {
                    let _ = cursor.read_cdata_slice()?;
                }
                _ => {
                    let mut raw_attr_name: Option<&'a str> = None;
                    let mut raw_chance: Option<&'a str> = None;
                    let mut raw_preset = None;
                    let mut raw_min: Option<&'a str> = None;
                    let mut raw_max: Option<&'a str> = None;
                    let (child_name, child_self_closing) =
                        cursor.parse_open_tag_with(seen_attrs, |attr, raw| {
                            validate_entities(raw)?;
                            match attr {
                                "name" => raw_attr_name = Some(raw),
                                "chance" => raw_chance = Some(raw),
                                "preset" => raw_preset = Some(raw),
                                "min" => raw_min = Some(raw),
                                "max" => raw_max = Some(raw),
                                _ => {}
                            }
                            Ok(())
                        })?;

                    match child_name {
                        "hoarder" => {
                            if !child_self_closing {
                                cursor.skip_element_body("hoarder", 2)?;
                            }
                            def.hoarder = true;
                        }
                        "tag" => {
                            if !child_self_closing {
                                cursor.skip_element_body("tag", 2)?;
                            }
                            if let Some(raw_tag) = raw_attr_name {
                                def.tags.push(unescape_entities(raw_tag)?);
                            }
                        }
                        "damage" => {
                            if !child_self_closing {
                                cursor.skip_element_body("damage", 2)?;
                            }
                            if let Some(raw) = raw_min {
                                def.damage_min = Some(parse_f32_attr(&name, "damage", "min", raw, scratch)?);
                            }
                            if let Some(raw) = raw_max {
                                def.damage_max = Some(parse_f32_attr(&name, "damage", "max", raw, scratch)?);
                            }
                        }
                        "attachments" | "cargo" => {
                            let group_tag: &'static str = if child_name == "attachments" {
                                "attachments"
                            } else {
                                "cargo"
                            };
                            let has_explicit_chance = raw_chance.is_some();
                            let group_chance = match raw_chance {
                                Some(raw) => parse_f32_attr(&name, group_tag, "chance", raw, scratch)?,
                                None => 1.0,
                            };
                            let mut group = if child_self_closing {
                                SpawnableItemGroup {
                                    chance: group_chance,
                                    preset: None,
                                    items: Vec::new(),
                                    has_explicit_chance,
                                }
                            } else {
                                parse_spawnable_group_body(
                                    cursor,
                                    &name,
                                    group_tag,
                                    group_chance,
                                    has_explicit_chance,
                                    seen_attrs,
                                    scratch,
                                )?
                            };
                            if let Some(raw) = raw_preset {
                                group.preset = Some(unescape_entities(raw)?);
                            }
                            if group_tag == "attachments" {
                                def.attachments.push(group);
                            } else {
                                def.cargo.push(group);
                            }
                        }
                        other => {
                            if !child_self_closing {
                                cursor.skip_element_body(other, 2)?;
                            }
                        }
                    }
                }
            }
        } else {
            let raw = cursor.scan_text_until_tag();
            validate_entities(raw)?;
        }
    }

    Ok(def)
}

fn parse_spawnable_group_body<'a>(
    cursor: &mut Cursor<'a>,
    type_name: &str,
    group_tag: &'static str,
    chance: f32,
    has_explicit_chance: bool,
    seen_attrs: &mut Vec<&'a str>,
    scratch: &mut String,
) -> Result<SpawnableItemGroup, SpawnableTypesXmlError> {
    let mut group = SpawnableItemGroup {
        chance,
        preset: None,
        items: Vec::new(),
        has_explicit_chance,
    };
    loop {
        cursor.skip_ws();
        let Some(b) = cursor.peek() else {
            return Err(SpawnableTypesXmlError::Xml(XmlError::UnexpectedEof));
        };
        if b == b'<' {
            match cursor.peek_at(1) {
                Some(b'/') => {
                    cursor.read_closing_tag_checked(group_tag)?;
                    break;
                }
                Some(b'!') if cursor.starts_with_bytes(b"<!--") => {
                    cursor.skip_comment_body()?;
                }
                Some(b'!') if cursor.starts_with_bytes(b"<![CDATA[") => {
                    let _ = cursor.read_cdata_slice()?;
                }
                _ => {
                    let mut raw_name: Option<&'a str> = None;
                    let mut raw_chance: Option<&'a str> = None;
                    let (child_name, child_self_closing) =
                        cursor.parse_open_tag_with(seen_attrs, |attr, raw| {
                            validate_entities(raw)?;
                            match attr {
                                "name" => raw_name = Some(raw),
                                "chance" => raw_chance = Some(raw),
                                _ => {}
                            }
                            Ok(())
                        })?;
                    if !child_self_closing {
                        cursor.skip_element_body(child_name, 3)?;
                    }
                    match child_name {
                        "item" => {
                            let item_name = raw_name.ok_or_else(|| {
                                SpawnableTypesXmlError::MissingAttribute {
                                    type_name: type_name.to_owned(),
                                    element: "item",
                                    attr: "name",
                                }
                            })?;
                            let item_chance = match raw_chance {
                                Some(raw) => parse_f32_attr(type_name, "item", "chance", raw, scratch)?,
                                None => 1.0,
                            };
                            group.items.push(SpawnableItemChance {
                                name: unescape_entities(item_name)?,
                                chance: item_chance,
                            });
                        }
                        "preset" => {
                            if let Some(raw_preset) = raw_name {
                                group.preset = Some(unescape_entities(raw_preset)?);
                            }
                        }
                        _ => {}
                    }
                }
            }
        } else {
            let raw = cursor.scan_text_until_tag();
            validate_entities(raw)?;
        }
    }
    Ok(group)
}

fn validate_damage(entry: &SpawnableTypeDef) -> Result<(), SpawnableTypesXmlError> {
    let lo = entry.damage_min.unwrap_or(0.0);
    let hi = entry.damage_max.unwrap_or(1.0);
    if !(0.0..=1.0).contains(&lo) || !(lo..=1.0).contains(&hi) {
        return Err(SpawnableTypesXmlError::InvalidFloat {
            type_name: entry.name.clone(),
            element: "damage",
            attr: "min/max",
            value: format!("{lo}..{hi}"),
        });
    }
    Ok(())
}

fn parse_f32_attr(
    type_name: &str,
    element: &'static str,
    attr: &'static str,
    raw: &str,
    scratch: &mut String,
) -> Result<f32, SpawnableTypesXmlError> {
    let val_str = if raw.as_bytes().contains(&b'&') {
        scratch.clear();
        unescape_entities_into(raw, scratch)?;
        scratch.trim()
    } else {
        raw.trim()
    };
    val_str
        .parse::<f32>()
        .ok()
        .filter(|v| v.is_finite())
        .ok_or_else(|| SpawnableTypesXmlError::InvalidFloat {
            type_name: type_name.to_owned(),
            element,
            attr,
            value: val_str.to_owned(),
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_merges_and_rolls_spawnable_types() {
        let base_xml = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes" ?>
<spawnabletypes>
  <type name="M4A1">
    <attachments chance="1.00">
      <item name="M4_RISHndgrd" chance="1.00" />
    </attachments>
    <attachments chance="1.00">
      <item name="Mag_STANAG_30Rnd" chance="0.50" />
      <item name="Mag_STANAGCoupled_30Rnd" chance="0.50" />
    </attachments>
  </type>
  <type name="Bag_Alice">
    <cargo chance="1.00">
      <item name="BandageDressing" chance="1.00" />
    </cargo>
  </type>
</spawnabletypes>"#;

        let overlay_xml = r#"<spawnabletypes>
  <type name="Bag_Alice">
    <damage min="0.1" max="0.4" />
    <cargo chance="1.00">
      <item name="WaterBottle" chance="1.00" />
    </cargo>
  </type>
  <type name="CustomModBox">
    <hoarder />
  </type>
</spawnabletypes>"#;

        let mut cfg = SpawnableTypesConfig::parse_str(base_xml).expect("parse base");
        let overlay = SpawnableTypesConfig::parse_str(overlay_xml).expect("parse overlay");
        assert_eq!(cfg.merge_overrides(&overlay), 2);
        assert_eq!(cfg.len(), 3);

        let att = cfg.default_attachments_for("M4A1", 42);
        assert_eq!(att.len(), 2);
        assert_eq!(att[0], "M4_RISHndgrd");
        assert!(att[1] == "Mag_STANAG_30Rnd" || att[1] == "Mag_STANAGCoupled_30Rnd");

        let bag_cargo = cfg.default_cargo_for("Bag_Alice", 42);
        assert_eq!(bag_cargo, vec!["WaterBottle"]);
        assert!(cfg.get("CustomModBox").expect("custom").hoarder);

        // Resolve cfgrandompresets.xml cargo + attachments (inheriting preset chance when omitted, keeping override when explicit)
        let preset_spawnable_xml = r#"<spawnabletypes>
  <type name="ZmbM_PatrolNormal_Autumn">
    <cargo preset="foodVillage" />
    <attachments preset="hatVillage" chance="1.0" />
  </type>
</spawnabletypes>"#;
        let random_presets_xml = r#"<randompresets>
  <cargo chance="1.0" name="foodVillage">
    <item name="Apple" chance="1.0" />
  </cargo>
  <attachments chance="0.1" name="hatVillage">
    <item name="RadarCap_Black" chance="1.0" />
  </attachments>
</randompresets>"#;
        let mut st_with_presets = SpawnableTypesConfig::parse_str(preset_spawnable_xml).unwrap();
        let presets = RandomPresetsConfig::parse_str(random_presets_xml).unwrap();
        assert_eq!(st_with_presets.resolve_random_presets(&presets), 2);
        assert_eq!(
            st_with_presets.default_cargo_for("ZmbM_PatrolNormal_Autumn", 7),
            vec!["Apple"]
        );
        assert_eq!(
            st_with_presets.default_attachments_for("ZmbM_PatrolNormal_Autumn", 7),
            vec!["RadarCap_Black"]
        );
        assert!(
            (st_with_presets.get("ZmbM_PatrolNormal_Autumn").unwrap().attachments[0].chance - 1.0)
                .abs()
                < 1e-6
        );
    }
}
