//! Pure-Rust `types.xml` Central Economy loot definition parser and validator.

use crate::fast_hash::{FxBuildHasher, FxHashMap, FxHashSet};
use crate::xml::{
    Cursor, LeafText, MAX_XML_BYTES, XmlError, unescape_entities, unescape_entities_into,
    validate_entities,
};
use std::fmt;

pub const MAX_TYPE_COST: u32 = 1000;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TypesXmlError {
    Xml(XmlError),
    WrongRoot { found: String },
    UnexpectedChild { tag: String },
    MissingAttribute { type_name: String, element: &'static str, attr: &'static str },
    MissingField { type_name: String, field: &'static str },
    InvalidNumber { type_name: String, field: &'static str, value: String },
    InvalidFlag { type_name: String, attr: &'static str, value: String },
}

impl fmt::Display for TypesXmlError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Xml(e) => write!(f, "XML parse error: {e}"),
            Self::WrongRoot { found } => write!(f, "expected <types> root, found <{found}>"),
            Self::UnexpectedChild { tag } => write!(f, "unexpected element <{tag}> inside <types>"),
            Self::MissingAttribute {
                type_name,
                element,
                attr,
            } => write!(f, "type '{type_name}': missing attribute '{attr}' on <{element}>"),
            Self::MissingField { type_name, field } => {
                write!(f, "type '{type_name}': missing required element <{field}>")
            }
            Self::InvalidNumber {
                type_name,
                field,
                value,
            } => write!(f, "type '{type_name}': invalid number '{value}' for <{field}>"),
            Self::InvalidFlag {
                type_name,
                attr,
                value,
            } => write!(f, "type '{type_name}': invalid flag '{value}' for '{attr}'"),
        }
    }
}

impl std::error::Error for TypesXmlError {}

impl From<XmlError> for TypesXmlError {
    fn from(value: XmlError) -> Self {
        Self::Xml(value)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TypesValidationError {
    pub type_name: String,
    pub message: String,
}

impl fmt::Display for TypesValidationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.type_name, self.message)
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ItemFlags {
    pub count_in_cargo: bool,
    pub count_in_hoarder: bool,
    pub count_in_map: bool,
    pub count_in_player: bool,
    pub crafted: bool,
    pub deloot: bool,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PartialItemFlags {
    pub count_in_cargo: Option<bool>,
    pub count_in_hoarder: Option<bool>,
    pub count_in_map: Option<bool>,
    pub count_in_player: Option<bool>,
    pub crafted: Option<bool>,
    pub deloot: Option<bool>,
}

impl PartialItemFlags {
    pub fn apply_onto(self, target: &mut ItemFlags) {
        if let Some(v) = self.count_in_cargo {
            target.count_in_cargo = v;
        }
        if let Some(v) = self.count_in_hoarder {
            target.count_in_hoarder = v;
        }
        if let Some(v) = self.count_in_map {
            target.count_in_map = v;
        }
        if let Some(v) = self.count_in_player {
            target.count_in_player = v;
        }
        if let Some(v) = self.crafted {
            target.crafted = v;
        }
        if let Some(v) = self.deloot {
            target.deloot = v;
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PartialItemTypeEntry {
    pub name: String,
    pub nominal: Option<u32>,
    pub lifetime: Option<u32>,
    pub restock: Option<u32>,
    pub min: Option<u32>,
    pub quantmin: Option<i32>,
    pub quantmax: Option<i32>,
    pub cost: Option<u32>,
    pub flags: Option<PartialItemFlags>,
    pub category: Option<Option<String>>,
    pub tags: Vec<String>,
    pub usages: Vec<String>,
    pub values: Vec<String>,
    pub self_closing: bool,
}

impl PartialItemTypeEntry {
    fn into_full_with_defaults(self) -> ItemTypeEntry {
        let mut flags = ItemFlags::default();
        if let Some(pf) = self.flags {
            pf.apply_onto(&mut flags);
        }
        ItemTypeEntry {
            name: self.name,
            nominal: self.nominal.unwrap_or(0),
            lifetime: self.lifetime.unwrap_or(3600),
            restock: self.restock.unwrap_or(0),
            min: self.min.unwrap_or(0),
            quantmin: self.quantmin.unwrap_or(-1),
            quantmax: self.quantmax.unwrap_or(-1),
            cost: self.cost.unwrap_or(100),
            flags,
            category: self.category.flatten(),
            tags: self.tags,
            usages: self.usages,
            values: self.values,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ItemTypeEntry {
    pub name: String,
    pub nominal: u32,
    pub lifetime: u32,
    pub restock: u32,
    pub min: u32,
    pub quantmin: i32,
    pub quantmax: i32,
    pub cost: u32,
    pub flags: ItemFlags,
    pub category: Option<String>,
    pub tags: Vec<String>,
    pub usages: Vec<String>,
    pub values: Vec<String>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct TypesMergeCounts {
    pub added: usize,
    pub overridden: usize,
}

impl TypesMergeCounts {
    pub fn total(self) -> usize {
        self.added + self.overridden
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TypesDatabase {
    entries: Vec<ItemTypeEntry>,
    index: FxHashMap<String, usize>,
}

/// Alias matching DayZ `types.xml` CE configuration naming.
pub type TypesXml = TypesDatabase;

impl TypesDatabase {
    /// Parse `types.xml` into a `TypesDatabase`. Use [`Self::validate`] to check semantic CE rules.
    pub fn parse(xml: &str) -> Result<Self, TypesXmlError> {
        if xml.len() > MAX_XML_BYTES {
            return Err(TypesXmlError::Xml(XmlError::InputTooLarge));
        }
        let trimmed_bom = xml.strip_prefix('\u{feff}').unwrap_or(xml);
        let mut cursor = Cursor::new(trimmed_bom);
        cursor.skip_misc()?;
        if cursor.is_eof() {
            return Err(TypesXmlError::Xml(XmlError::EmptyDocument));
        }
        if cursor.starts_with_bytes(b"</") {
            cursor.pos += 2;
            let name = cursor.read_name().unwrap_or("").to_owned();
            return Err(TypesXmlError::Xml(XmlError::UnexpectedClosingTag(name)));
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
        if root_name != "types" {
            return Err(TypesXmlError::WrongRoot {
                found: root_name.to_owned(),
            });
        }

        // Typical <type> entry is ~340-450 bytes; pre-size cleanly without over-allocating.
        let estimated = (trimmed_bom.len() / 350).clamp(16, 16_384);
        let mut entries = Vec::with_capacity(estimated);
        let mut index = FxHashMap::with_capacity_and_hasher(estimated, FxBuildHasher::default());
        let mut text_buf = String::with_capacity(64);

        if !root_self_closing {
            loop {
                cursor.skip_ws();
                let Some(b) = cursor.peek() else {
                    return Err(TypesXmlError::Xml(XmlError::UnexpectedEof));
                };
                if b == b'<' {
                    match cursor.peek_at(1) {
                        Some(b'/') => {
                            cursor.read_closing_tag_checked("types")?;
                            break;
                        }
                        Some(b'!') if cursor.starts_with_bytes(b"<!--") => {
                            cursor.skip_comment_body()?;
                        }
                        Some(b'!') if cursor.starts_with_bytes(b"<![CDATA[") => {
                            let _ = cursor.read_cdata_slice()?;
                        }
                        _ => {
                            let entry = parse_type_entry_stream(
                                &mut cursor,
                                &mut seen_attrs,
                                &mut text_buf,
                            )?;
                            let idx = entries.len();
                            index.entry(entry.name.clone()).or_insert(idx);
                            entries.push(entry);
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
                return Err(TypesXmlError::Xml(XmlError::MultipleRootElements));
            }
            return Err(TypesXmlError::Xml(XmlError::TrailingContent));
        }

        Ok(Self { entries, index })
    }

    /// Parse and validate `types.xml` in one call.
    pub fn parse_and_validate(xml: &str) -> Result<Self, TypesValidationOrParseError> {
        let db = Self::parse(xml).map_err(TypesValidationOrParseError::Parse)?;
        db.validate().map_err(TypesValidationOrParseError::Validation)?;
        Ok(db)
    }

    pub fn entries(&self) -> &[ItemTypeEntry] {
        &self.entries
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn get(&self, name: &str) -> Option<&ItemTypeEntry> {
        self.index.get(name).map(|&idx| &self.entries[idx])
    }

    pub fn by_category(&self, category: &str) -> Vec<&ItemTypeEntry> {
        self.entries
            .iter()
            .filter(|e| e.category.as_deref() == Some(category))
            .collect()
    }

    pub fn by_usage(&self, usage: &str) -> Vec<&ItemTypeEntry> {
        self.entries
            .iter()
            .filter(|e| e.usages.iter().any(|u| u == usage))
            .collect()
    }

    /// Merge `overlay` into `self` with last-override-wins per item classname, returning
    /// the total count of added + overridden entries applied.
    pub fn merge_overrides(&mut self, overlay: &TypesDatabase) -> usize {
        self.merge_overrides_detailed(overlay).total()
    }

    /// Merge `overlay` into `self` with last-override-wins per item classname, returning
    /// separate `added` and `overridden` counts.
    pub fn merge_overrides_detailed(&mut self, overlay: &TypesDatabase) -> TypesMergeCounts {
        let mut counts = TypesMergeCounts::default();
        self.entries.reserve(overlay.entries.len());
        self.index.reserve(overlay.entries.len());

        for entry in &overlay.entries {
            if let Some(&idx) = self.index.get(&entry.name) {
                self.entries[idx] = entry.clone();
                counts.overridden += 1;
            } else {
                let idx = self.entries.len();
                self.index.insert(entry.name.clone(), idx);
                self.entries.push(entry.clone());
                counts.added += 1;
            }
        }
        counts
    }

    /// Parse a partial `types.xml` overlay fragment (such as a CE mod overlay loaded
    /// via `cfgeconomycore.xml`), allowing any subset of child fields per `<type>`.
    pub fn parse_overlay(xml: &str) -> Result<Vec<PartialItemTypeEntry>, TypesXmlError> {
        if xml.len() > MAX_XML_BYTES {
            return Err(TypesXmlError::Xml(XmlError::InputTooLarge));
        }
        let trimmed_bom = xml.strip_prefix('\u{feff}').unwrap_or(xml);
        let mut cursor = Cursor::new(trimmed_bom);
        cursor.skip_misc()?;
        if cursor.is_eof() {
            return Err(TypesXmlError::Xml(XmlError::EmptyDocument));
        }
        if cursor.starts_with_bytes(b"</") {
            cursor.pos += 2;
            let name = cursor.read_name().unwrap_or("").to_owned();
            return Err(TypesXmlError::Xml(XmlError::UnexpectedClosingTag(name)));
        }

        let mut seen_attrs = Vec::with_capacity(8);
        let (root_name, root_self_closing) =
            cursor.parse_open_tag_with(&mut seen_attrs, |_, raw| validate_entities(raw))?;
        if root_name != "types" {
            return Err(TypesXmlError::WrongRoot {
                found: root_name.to_owned(),
            });
        }

        let estimated = (trimmed_bom.len() / 200).clamp(8, 16_384);
        let mut entries = Vec::with_capacity(estimated);
        let mut text_buf = String::with_capacity(64);

        if !root_self_closing {
            loop {
                cursor.skip_ws();
                let Some(b) = cursor.peek() else {
                    return Err(TypesXmlError::Xml(XmlError::UnexpectedEof));
                };
                if b == b'<' {
                    match cursor.peek_at(1) {
                        Some(b'/') => {
                            cursor.read_closing_tag_checked("types")?;
                            break;
                        }
                        Some(b'!') if cursor.starts_with_bytes(b"<!--") => {
                            cursor.skip_comment_body()?;
                        }
                        Some(b'!') if cursor.starts_with_bytes(b"<![CDATA[") => {
                            let _ = cursor.read_cdata_slice()?;
                        }
                        _ => {
                            let entry = parse_partial_type_entry_stream(
                                &mut cursor,
                                &mut seen_attrs,
                                &mut text_buf,
                                false,
                            )?;
                            entries.push(entry);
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
                return Err(TypesXmlError::Xml(XmlError::MultipleRootElements));
            }
            return Err(TypesXmlError::Xml(XmlError::TrailingContent));
        }
        Ok(entries)
    }

    /// Merge partial `<type>` overlay entries field-by-field into `self`, returning total
    /// added + overridden count.
    pub fn merge_partial_overrides(&mut self, overlays: &[PartialItemTypeEntry]) -> usize {
        self.merge_partial_overrides_detailed(overlays).total()
    }

    /// Merge partial `<type>` overlay entries field-by-field into `self`.
    pub fn merge_partial_overrides_detailed(
        &mut self,
        overlays: &[PartialItemTypeEntry],
    ) -> TypesMergeCounts {
        let mut counts = TypesMergeCounts::default();
        self.entries.reserve(overlays.len());
        self.index.reserve(overlays.len());

        for overlay in overlays {
            if let Some(&idx) = self.index.get(&overlay.name) {
                let target = &mut self.entries[idx];
                if let Some(v) = overlay.nominal {
                    target.nominal = v;
                }
                if let Some(v) = overlay.lifetime {
                    target.lifetime = v;
                }
                if let Some(v) = overlay.restock {
                    target.restock = v;
                }
                if let Some(v) = overlay.min {
                    target.min = v;
                }
                if let Some(v) = overlay.quantmin {
                    target.quantmin = v;
                }
                if let Some(v) = overlay.quantmax {
                    target.quantmax = v;
                }
                if let Some(v) = overlay.cost {
                    target.cost = v;
                }
                if let Some(pf) = overlay.flags {
                    pf.apply_onto(&mut target.flags);
                }
                if let Some(cat) = &overlay.category {
                    target.category = cat.clone();
                }
                if !overlay.tags.is_empty() {
                    target.tags = overlay.tags.clone();
                }
                if !overlay.usages.is_empty() {
                    target.usages = overlay.usages.clone();
                }
                if !overlay.values.is_empty() {
                    target.values = overlay.values.clone();
                }
                counts.overridden += 1;
            } else {
                let idx = self.entries.len();
                self.index.insert(overlay.name.clone(), idx);
                self.entries.push(overlay.clone().into_full_with_defaults());
                counts.added += 1;
            }
        }
        counts
    }

    pub(crate) fn expand_user_lists(&mut self, mission: &crate::mission_economy::MissionEconomy) {
        for item in &mut self.entries {
            for (names, groups) in [
                (&mut item.usages, &mission.usage_groups),
                (&mut item.values, &mission.value_groups),
            ] {
                if names.iter().any(|n| groups.contains_key(n)) {
                    *names = names
                        .drain(..)
                        .flat_map(|n| groups.get(&n).cloned().unwrap_or_else(|| vec![n]))
                        .collect();
                }
            }
        }
    }

    /// Validate Central Economy invariants across all parsed `<type>` entries.
    pub fn validate(&self) -> Result<(), Vec<TypesValidationError>> {
        let mut errors = Vec::new();
        // `self.index` maps every unique entry name to an index; if `index.len() == entries.len()`,
        // all entry names are guaranteed distinct without allocating or hashing a `seen` set.
        let mut seen = if self.index.len() != self.entries.len() {
            Some(FxHashSet::with_capacity_and_hasher(
                self.entries.len(),
                FxBuildHasher::default(),
            ))
        } else {
            None
        };

        for entry in &self.entries {
            let mut push = |msg: String| {
                errors.push(TypesValidationError {
                    type_name: entry.name.clone(),
                    message: msg,
                });
            };

            if entry.name.trim().is_empty() {
                push("type name must not be empty".to_owned());
            } else if let Some(seen_set) = seen.as_mut()
                && !seen_set.insert(entry.name.as_str())
            {
                push("duplicate type name".to_owned());
            }

            if entry.nominal > 0 && entry.min > entry.nominal {
                push(format!(
                    "min ({}) exceeds nominal ({})",
                    entry.min, entry.nominal
                ));
            }

            if entry.cost > MAX_TYPE_COST {
                push(format!(
                    "cost ({}) must be in 0..={MAX_TYPE_COST}",
                    entry.cost
                ));
            }

            let qmin = entry.quantmin;
            let qmax = entry.quantmax;
            let both_disabled = qmin == -1 && qmax == -1;
            let both_percent = (0..=100).contains(&qmin) && (0..=100).contains(&qmax) && qmin <= qmax;
            if !both_disabled && !both_percent {
                push(format!(
                    "invalid quantmin/quantmax pair ({qmin}, {qmax}); must both be -1 or 0..=100 with quantmin <= quantmax"
                ));
            }
        }

        if errors.is_empty() {
            Ok(())
        } else {
            Err(errors)
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TypesValidationOrParseError {
    Parse(TypesXmlError),
    Validation(Vec<TypesValidationError>),
}

impl fmt::Display for TypesValidationOrParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Parse(e) => write!(f, "{e}"),
            Self::Validation(errs) => write!(f, "{} types.xml validation error(s)", errs.len()),
        }
    }
}

impl std::error::Error for TypesValidationOrParseError {}

fn parse_type_entry_stream<'a>(
    cursor: &mut Cursor<'a>,
    seen_attrs: &mut Vec<&'a str>,
    text_buf: &mut String,
) -> Result<ItemTypeEntry, TypesXmlError> {
    let partial = parse_partial_type_entry_stream(cursor, seen_attrs, text_buf, true)?;
    let name = partial.name;
    let missing = |field: &'static str| TypesXmlError::MissingField {
        type_name: name.clone(),
        field,
    };
    if partial.self_closing {
        return Err(missing("nominal"));
    }
    let pf = partial.flags.ok_or_else(|| missing("flags"))?;
    let flags = ItemFlags {
        count_in_cargo: pf.count_in_cargo.unwrap_or(false),
        count_in_hoarder: pf.count_in_hoarder.unwrap_or(false),
        count_in_map: pf.count_in_map.unwrap_or(false),
        count_in_player: pf.count_in_player.unwrap_or(false),
        crafted: pf.crafted.unwrap_or(false),
        deloot: pf.deloot.unwrap_or(false),
    };
    Ok(ItemTypeEntry {
        nominal: partial.nominal.ok_or_else(|| missing("nominal"))?,
        lifetime: partial.lifetime.ok_or_else(|| missing("lifetime"))?,
        restock: partial.restock.ok_or_else(|| missing("restock"))?,
        min: partial.min.ok_or_else(|| missing("min"))?,
        quantmin: partial.quantmin.ok_or_else(|| missing("quantmin"))?,
        quantmax: partial.quantmax.ok_or_else(|| missing("quantmax"))?,
        cost: partial.cost.ok_or_else(|| missing("cost"))?,
        flags,
        name,
        category: partial.category.flatten(),
        tags: partial.tags,
        usages: partial.usages,
        values: partial.values,
    })
}

fn parse_partial_type_entry_stream<'a>(
    cursor: &mut Cursor<'a>,
    seen_attrs: &mut Vec<&'a str>,
    text_buf: &mut String,
    strict_flags: bool,
) -> Result<PartialItemTypeEntry, TypesXmlError> {
    let mut raw_type_name: Option<(&'a str, bool)> = None;
    let (tag_name, self_closing) =
        cursor.parse_open_tag_with_amp(seen_attrs, |attr, raw, has_amp| {
            if has_amp {
                validate_entities(raw)?;
            }
            if attr == "name" {
                raw_type_name = Some((raw, has_amp));
            }
            Ok(())
        })?;

    if tag_name != "type" {
        return Err(TypesXmlError::UnexpectedChild {
            tag: tag_name.to_owned(),
        });
    }

    let name = match raw_type_name {
        Some((raw, false)) => raw.to_owned(),
        Some((raw, true)) => unescape_entities(raw)?,
        None => {
            return Err(TypesXmlError::MissingAttribute {
                type_name: "<unnamed>".to_owned(),
                element: "type",
                attr: "name",
            });
        }
    };

    if self_closing {
        return Ok(PartialItemTypeEntry {
            name,
            nominal: None,
            lifetime: None,
            restock: None,
            min: None,
            quantmin: None,
            quantmax: None,
            cost: None,
            flags: None,
            category: None,
            tags: Vec::new(),
            usages: Vec::new(),
            values: Vec::new(),
            self_closing: true,
        });
    }

    let mut nominal: Option<u32> = None;
    let mut lifetime: Option<u32> = None;
    let mut restock: Option<u32> = None;
    let mut min: Option<u32> = None;
    let mut quantmin: Option<i32> = None;
    let mut quantmax: Option<i32> = None;
    let mut cost: Option<u32> = None;
    let mut flags: Option<PartialItemFlags> = None;
    let mut category: Option<Option<String>> = None;
    let mut tags = Vec::new();
    let mut usages = Vec::new();
    let mut values = Vec::new();

    loop {
        cursor.skip_ws();
        let Some(b) = cursor.peek() else {
            return Err(TypesXmlError::Xml(XmlError::UnexpectedEof));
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
                    let mut raw_attr_name: Option<(&'a str, bool)> = None;
                    let mut flag_attrs: [Option<(&'a str, bool)>; 6] = [None; 6];
                    let (child_name, child_self_closing) =
                        cursor.parse_open_tag_with_amp(seen_attrs, |attr, raw, has_amp| {
                            if has_amp {
                                validate_entities(raw)?;
                            }
                            match attr {
                                "name" | "user" => raw_attr_name = Some((raw, has_amp)),
                                "count_in_cargo" => flag_attrs[0] = Some((raw, has_amp)),
                                "count_in_hoarder" => flag_attrs[1] = Some((raw, has_amp)),
                                "count_in_map" => flag_attrs[2] = Some((raw, has_amp)),
                                "count_in_player" => flag_attrs[3] = Some((raw, has_amp)),
                                "crafted" => flag_attrs[4] = Some((raw, has_amp)),
                                "deloot" => flag_attrs[5] = Some((raw, has_amp)),
                                _ => {}
                            }
                            Ok(())
                        })?;

                    match child_name {
                        "nominal" | "lifetime" | "restock" | "min" | "cost" | "quantmin"
                        | "quantmax" => {
                            let raw_slice: &str = if child_self_closing {
                                ""
                            } else {
                                match cursor.read_leaf_text_fast(child_name, 2, text_buf)? {
                                    LeafText::Borrowed(s) => s,
                                    LeafText::Scratch => text_buf.as_str(),
                                }
                            };
                            let trimmed = fast_trim(raw_slice);
                            match child_name {
                                "nominal" => {
                                    let v = parse_u32_field(&name, "nominal", trimmed)?;
                                    if nominal.is_none() {
                                        nominal = Some(v);
                                    }
                                }
                                "lifetime" => {
                                    let v = parse_u32_field(&name, "lifetime", trimmed)?;
                                    if lifetime.is_none() {
                                        lifetime = Some(v);
                                    }
                                }
                                "restock" => {
                                    let v = parse_u32_field(&name, "restock", trimmed)?;
                                    if restock.is_none() {
                                        restock = Some(v);
                                    }
                                }
                                "min" => {
                                    let v = parse_u32_field(&name, "min", trimmed)?;
                                    if min.is_none() {
                                        min = Some(v);
                                    }
                                }
                                "cost" => {
                                    let v = parse_u32_field(&name, "cost", trimmed)?;
                                    if cost.is_none() {
                                        cost = Some(v);
                                    }
                                }
                                "quantmin" => {
                                    let v = parse_i32_field(&name, "quantmin", trimmed)?;
                                    if quantmin.is_none() {
                                        quantmin = Some(v);
                                    }
                                }
                                "quantmax" => {
                                    let v = parse_i32_field(&name, "quantmax", trimmed)?;
                                    if quantmax.is_none() {
                                        quantmax = Some(v);
                                    }
                                }
                                _ => {}
                            }
                        }
                        "flags" => {
                            if !child_self_closing {
                                cursor.skip_element_body("flags", 2)?;
                            }
                            if flags.is_none() {
                                if strict_flags {
                                    flags = Some(PartialItemFlags {
                                        count_in_cargo: Some(parse_flag_raw(
                                            &name,
                                            "count_in_cargo",
                                            flag_attrs[0],
                                            text_buf,
                                        )?),
                                        count_in_hoarder: Some(parse_flag_raw(
                                            &name,
                                            "count_in_hoarder",
                                            flag_attrs[1],
                                            text_buf,
                                        )?),
                                        count_in_map: Some(parse_flag_raw(
                                            &name,
                                            "count_in_map",
                                            flag_attrs[2],
                                            text_buf,
                                        )?),
                                        count_in_player: Some(parse_flag_raw(
                                            &name,
                                            "count_in_player",
                                            flag_attrs[3],
                                            text_buf,
                                        )?),
                                        crafted: Some(parse_flag_raw(
                                            &name,
                                            "crafted",
                                            flag_attrs[4],
                                            text_buf,
                                        )?),
                                        deloot: Some(parse_flag_raw(
                                            &name,
                                            "deloot",
                                            flag_attrs[5],
                                            text_buf,
                                        )?),
                                    });
                                } else {
                                    flags = Some(PartialItemFlags {
                                        count_in_cargo: flag_attrs[0]
                                            .map(|r| parse_flag_raw(&name, "count_in_cargo", Some(r), text_buf))
                                            .transpose()?,
                                        count_in_hoarder: flag_attrs[1]
                                            .map(|r| parse_flag_raw(&name, "count_in_hoarder", Some(r), text_buf))
                                            .transpose()?,
                                        count_in_map: flag_attrs[2]
                                            .map(|r| parse_flag_raw(&name, "count_in_map", Some(r), text_buf))
                                            .transpose()?,
                                        count_in_player: flag_attrs[3]
                                            .map(|r| parse_flag_raw(&name, "count_in_player", Some(r), text_buf))
                                            .transpose()?,
                                        crafted: flag_attrs[4]
                                            .map(|r| parse_flag_raw(&name, "crafted", Some(r), text_buf))
                                            .transpose()?,
                                        deloot: flag_attrs[5]
                                            .map(|r| parse_flag_raw(&name, "deloot", Some(r), text_buf))
                                            .transpose()?,
                                    });
                                }
                            }
                        }
                        "category" => {
                            if !child_self_closing {
                                cursor.skip_element_body("category", 2)?;
                            }
                            if category.is_none() {
                                let (raw_cat, has_amp) = raw_attr_name.ok_or_else(|| {
                                    TypesXmlError::MissingAttribute {
                                        type_name: name.clone(),
                                        element: "category",
                                        attr: "name",
                                    }
                                })?;
                                let cat = if has_amp {
                                    unescape_entities(raw_cat)?
                                } else {
                                    raw_cat.to_owned()
                                };
                                category = Some(Some(cat));
                            }
                        }
                        "tag" => {
                            if !child_self_closing {
                                cursor.skip_element_body("tag", 2)?;
                            }
                            let (raw_tag, has_amp) =
                                raw_attr_name.ok_or_else(|| TypesXmlError::MissingAttribute {
                                    type_name: name.clone(),
                                    element: "tag",
                                    attr: "name",
                                })?;
                            tags.push(if has_amp {
                                unescape_entities(raw_tag)?
                            } else {
                                raw_tag.to_owned()
                            });
                        }
                        "usage" => {
                            if !child_self_closing {
                                cursor.skip_element_body("usage", 2)?;
                            }
                            let (raw_usage, has_amp) =
                                raw_attr_name.ok_or_else(|| TypesXmlError::MissingAttribute {
                                    type_name: name.clone(),
                                    element: "usage",
                                    attr: "name",
                                })?;
                            usages.push(if has_amp {
                                unescape_entities(raw_usage)?
                            } else {
                                raw_usage.to_owned()
                            });
                        }
                        "value" => {
                            if !child_self_closing {
                                cursor.skip_element_body("value", 2)?;
                            }
                            let (raw_val, has_amp) =
                                raw_attr_name.ok_or_else(|| TypesXmlError::MissingAttribute {
                                    type_name: name.clone(),
                                    element: "value",
                                    attr: "name",
                                })?;
                            values.push(if has_amp {
                                unescape_entities(raw_val)?
                            } else {
                                raw_val.to_owned()
                            });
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

    Ok(PartialItemTypeEntry {
        name,
        nominal,
        lifetime,
        restock,
        min,
        quantmin,
        quantmax,
        cost,
        flags,
        category,
        tags,
        usages,
        values,
        self_closing: false,
    })
}

#[inline]
fn fast_trim(s: &str) -> &str {
    let b = s.as_bytes();
    if b.is_empty() {
        return s;
    }
    let first = b[0];
    let last = b[b.len() - 1];
    if first > b' ' && first < 0x80 && last > b' ' && last < 0x80 {
        return s;
    }
    s.trim()
}

#[inline]
fn parse_u32_field(type_name: &str, field: &'static str, s: &str) -> Result<u32, TypesXmlError> {
    let b = s.as_bytes();
    if !b.is_empty() && b.len() <= 9 {
        let mut val = 0u32;
        let mut ok = true;
        for &ch in b {
            let d = ch.wrapping_sub(b'0');
            if d > 9 {
                ok = false;
                break;
            }
            val = val * 10 + u32::from(d);
        }
        if ok {
            return Ok(val);
        }
    }
    s.parse::<u32>().map_err(|_| TypesXmlError::InvalidNumber {
        type_name: type_name.to_owned(),
        field,
        value: s.to_owned(),
    })
}

#[inline]
fn parse_i32_field(type_name: &str, field: &'static str, s: &str) -> Result<i32, TypesXmlError> {
    let b = s.as_bytes();
    if b == b"-1" {
        return Ok(-1);
    }
    let (neg, digits) = if b.first() == Some(&b'-') {
        (true, &b[1..])
    } else {
        (false, b)
    };
    if !digits.is_empty() && digits.len() <= 9 {
        let mut val = 0i32;
        let mut ok = true;
        for &ch in digits {
            let d = ch.wrapping_sub(b'0');
            if d > 9 {
                ok = false;
                break;
            }
            val = val * 10 + i32::from(d);
        }
        if ok {
            return Ok(if neg { -val } else { val });
        }
    }
    s.parse::<i32>().map_err(|_| TypesXmlError::InvalidNumber {
        type_name: type_name.to_owned(),
        field,
        value: s.to_owned(),
    })
}

#[inline]
fn parse_flag_raw(
    type_name: &str,
    attr: &'static str,
    raw: Option<(&str, bool)>,
    scratch: &mut String,
) -> Result<bool, TypesXmlError> {
    let (raw, has_amp) = raw.ok_or_else(|| TypesXmlError::MissingAttribute {
        type_name: type_name.to_owned(),
        element: "flags",
        attr,
    })?;
    if !has_amp {
        match raw.as_bytes() {
            b"0" => return Ok(false),
            b"1" => return Ok(true),
            _ => {}
        }
    }
    let val_str = if has_amp {
        scratch.clear();
        unescape_entities_into(raw, scratch)?;
        scratch.trim()
    } else {
        fast_trim(raw)
    };
    match val_str {
        "0" => Ok(false),
        "1" => Ok(true),
        _ => Err(TypesXmlError::InvalidFlag {
            type_name: type_name.to_owned(),
            attr,
            value: val_str.to_owned(),
        }),
    }
}
