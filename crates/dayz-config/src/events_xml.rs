//! Pure-Rust streaming `db/events.xml` Central Economy event parser and validator.

use crate::fast_hash::{FxBuildHasher, FxHashMap, FxHashSet};
use crate::xml::{
    Cursor, MAX_XML_BYTES, XmlError, unescape_entities, unescape_entities_into, validate_entities,
};
use std::fmt;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EventsXmlError {
    Xml(XmlError),
    WrongRoot { found: String },
    UnexpectedChild { section: &'static str, tag: String },
    MissingAttribute {
        event_name: String,
        element: &'static str,
        attr: &'static str,
    },
    MissingField {
        event_name: String,
        field: &'static str,
    },
    InvalidNumber {
        event_name: String,
        field: &'static str,
        value: String,
    },
    InvalidFlag {
        event_name: String,
        attr: &'static str,
        value: String,
    },
    Validation {
        event_name: String,
        message: String,
    },
}

impl fmt::Display for EventsXmlError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Xml(e) => write!(f, "XML parse error: {e}"),
            Self::WrongRoot { found } => write!(f, "expected <events> root, found <{found}>"),
            Self::UnexpectedChild { section, tag } => {
                write!(f, "unexpected element <{tag}> inside <{section}>")
            }
            Self::MissingAttribute {
                event_name,
                element,
                attr,
            } => write!(
                f,
                "event '{event_name}': missing attribute '{attr}' on <{element}>"
            ),
            Self::MissingField { event_name, field } => {
                write!(f, "event '{event_name}': missing required field <{field}>")
            }
            Self::InvalidNumber {
                event_name,
                field,
                value,
            } => write!(
                f,
                "event '{event_name}': invalid number '{value}' for '{field}'"
            ),
            Self::InvalidFlag {
                event_name,
                attr,
                value,
            } => write!(
                f,
                "event '{event_name}': invalid flag '{value}' for '{attr}'"
            ),
            Self::Validation {
                event_name,
                message,
            } => write!(f, "event '{event_name}': {message}"),
        }
    }
}

impl std::error::Error for EventsXmlError {}

impl From<XmlError> for EventsXmlError {
    fn from(value: XmlError) -> Self {
        Self::Xml(value)
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct EventFlags {
    pub deletable: bool,
    pub init_random: bool,
    pub remove_damaged: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EventChildDef {
    pub loot_max: u32,
    pub loot_min: u32,
    pub max: u32,
    pub min: u32,
    pub type_name: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EventDef {
    pub name: String,
    pub nominal: u32,
    pub min: u32,
    pub max: u32,
    pub lifetime: u32,
    pub restock: u32,
    pub safe_radius: u32,
    pub distance_radius: u32,
    pub cleanup_radius: u32,
    pub secondary: Option<String>,
    pub flags: EventFlags,
    pub position: String,
    pub limit: String,
    pub active: bool,
    pub children: Vec<EventChildDef>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct EventsConfig {
    events: Vec<EventDef>,
    index: FxHashMap<String, usize>,
}

impl EventsConfig {
    /// Parse `db/events.xml` into an [`EventsConfig`].
    pub fn parse(xml: &str) -> Result<Self, EventsXmlError> {
        Self::parse_with_base(xml, None)
    }

    /// Missing fields inherit from the named event. Explicit children replace the list,
    /// with attributes inherited by child type. Validate before mutating the database.
    pub fn merge_partial_xml(&mut self, xml: &str) -> Result<usize, EventsXmlError> {
        let overlay = Self::parse_with_base(xml, Some(self))?;
        overlay.validate()?;
        Ok(self.merge_overrides(&overlay))
    }

    fn parse_with_base(xml: &str, base: Option<&Self>) -> Result<Self, EventsXmlError> {
        if xml.len() > MAX_XML_BYTES {
            return Err(EventsXmlError::Xml(XmlError::InputTooLarge));
        }
        let trimmed_bom = xml.strip_prefix('\u{feff}').unwrap_or(xml);
        let mut cursor = Cursor::new(trimmed_bom);
        cursor.skip_misc()?;
        if cursor.is_eof() {
            return Err(EventsXmlError::Xml(XmlError::EmptyDocument));
        }
        if cursor.starts_with_bytes(b"</") {
            cursor.pos += 2;
            let name = cursor.read_name().unwrap_or("").to_owned();
            return Err(EventsXmlError::Xml(XmlError::UnexpectedClosingTag(name)));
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
        if root_name != "events" {
            return Err(EventsXmlError::WrongRoot {
                found: root_name.to_owned(),
            });
        }

        let estimated = (trimmed_bom.len() / 512).clamp(8, 2048);
        let mut events = Vec::with_capacity(estimated);
        let mut index = FxHashMap::with_capacity_and_hasher(estimated, FxBuildHasher::default());
        let mut text_buf = String::with_capacity(64);

        if !root_self_closing {
            loop {
                cursor.skip_ws();
                let Some(b) = cursor.peek() else {
                    return Err(EventsXmlError::Xml(XmlError::UnexpectedEof));
                };
                if b == b'<' {
                    match cursor.peek_at(1) {
                        Some(b'/') => {
                            cursor.read_closing_tag_checked("events")?;
                            break;
                        }
                        Some(b'!') if cursor.starts_with_bytes(b"<!--") => {
                            cursor.skip_comment_body()?;
                        }
                        Some(b'!') if cursor.starts_with_bytes(b"<![CDATA[") => {
                            let _ = cursor.read_cdata_slice()?;
                        }
                        _ => {
                            let event = parse_event_stream(
                                &mut cursor,
                                &mut seen_attrs,
                                &mut text_buf,
                                base,
                            )?;
                            let idx = events.len();
                            index.entry(event.name.clone()).or_insert(idx);
                            events.push(event);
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
                return Err(EventsXmlError::Xml(XmlError::MultipleRootElements));
            }
            return Err(EventsXmlError::Xml(XmlError::TrailingContent));
        }

        Ok(Self { events, index })
    }

    /// Parse and validate `db/events.xml` in one call.
    pub fn parse_and_validate(xml: &str) -> Result<Self, EventsXmlError> {
        let cfg = Self::parse(xml)?;
        cfg.validate()?;
        Ok(cfg)
    }

    pub fn events(&self) -> &[EventDef] {
        &self.events
    }

    pub fn len(&self) -> usize {
        self.events.len()
    }

    pub fn is_empty(&self) -> bool {
        self.events.is_empty()
    }

    pub fn get(&self, name: &str) -> Option<&EventDef> {
        self.index.get(name).map(|&idx| &self.events[idx])
    }

    pub fn active_events(&self) -> impl Iterator<Item = &EventDef> {
        self.events.iter().filter(|e| e.active)
    }

    /// Merge `overlay` into `self` with last-override-wins per event name, returning
    /// the number of added + overridden events.
    pub fn merge_overrides(&mut self, overlay: &EventsConfig) -> usize {
        let mut applied = 0usize;
        self.events.reserve(overlay.events.len());
        self.index.reserve(overlay.events.len());
        for ev in &overlay.events {
            if let Some(&idx) = self.index.get(&ev.name) {
                self.events[idx] = ev.clone();
            } else {
                let idx = self.events.len();
                self.index.insert(ev.name.clone(), idx);
                self.events.push(ev.clone());
            }
            applied += 1;
        }
        applied
    }

    /// Validate Central Economy event invariants across all parsed `<event>` entries.
    pub fn validate(&self) -> Result<(), EventsXmlError> {
        let mut seen = if self.index.len() != self.events.len() {
            Some(FxHashSet::with_capacity_and_hasher(
                self.events.len(),
                FxBuildHasher::default(),
            ))
        } else {
            None
        };
        for ev in &self.events {
            if ev.name.trim().is_empty() {
                return Err(EventsXmlError::Validation {
                    event_name: ev.name.clone(),
                    message: "event name must not be empty".to_owned(),
                });
            }
            if let Some(seen_set) = seen.as_mut()
                && !seen_set.insert(ev.name.as_str())
            {
                return Err(EventsXmlError::Validation {
                    event_name: ev.name.clone(),
                    message: "duplicate event name".to_owned(),
                });
            }
            if ev.max > 0 && ev.min > ev.max {
                return Err(EventsXmlError::Validation {
                    event_name: ev.name.clone(),
                    message: format!("min ({}) exceeds max ({})", ev.min, ev.max),
                });
            }
            if ev.position.trim().is_empty() {
                return Err(EventsXmlError::Validation {
                    event_name: ev.name.clone(),
                    message: "position must not be empty".to_owned(),
                });
            }
            if ev.limit.trim().is_empty() {
                return Err(EventsXmlError::Validation {
                    event_name: ev.name.clone(),
                    message: "limit must not be empty".to_owned(),
                });
            }
            for child in &ev.children {
                if child.type_name.trim().is_empty() {
                    return Err(EventsXmlError::Validation {
                        event_name: ev.name.clone(),
                        message: "child type attribute must not be empty".to_owned(),
                    });
                }
                if child.max > 0 && child.min > child.max {
                    return Err(EventsXmlError::Validation {
                        event_name: ev.name.clone(),
                        message: format!(
                            "child '{}' min ({}) exceeds max ({})",
                            child.type_name, child.min, child.max
                        ),
                    });
                }
                if child.loot_max > 0 && child.loot_min > child.loot_max {
                    return Err(EventsXmlError::Validation {
                        event_name: ev.name.clone(),
                        message: format!(
                            "child '{}' lootmin ({}) exceeds lootmax ({})",
                            child.type_name, child.loot_min, child.loot_max
                        ),
                    });
                }
            }
        }
        Ok(())
    }
}

fn parse_event_stream<'a>(
    cursor: &mut Cursor<'a>,
    seen_attrs: &mut Vec<&'a str>,
    text_buf: &mut String,
    base: Option<&EventsConfig>,
) -> Result<EventDef, EventsXmlError> {
    let mut raw_name: Option<&'a str> = None;
    let (tag_name, self_closing) = cursor.parse_open_tag_with(seen_attrs, |attr, raw| {
        validate_entities(raw)?;
        if attr == "name" {
            raw_name = Some(raw);
        }
        Ok(())
    })?;

    if tag_name != "event" {
        return Err(EventsXmlError::UnexpectedChild {
            section: "events",
            tag: tag_name.to_owned(),
        });
    }

    let name = match raw_name {
        Some(raw) => unescape_entities(raw)?,
        None => {
            return Err(EventsXmlError::MissingAttribute {
                event_name: "<unnamed>".to_owned(),
                element: "event",
                attr: "name",
            });
        }
    };

    let base = base.and_then(|cfg| cfg.get(&name));
    if self_closing {
        if let Some(event) = base {
            return Ok(event.clone());
        }
        return Err(EventsXmlError::MissingField {
            event_name: name,
            field: "nominal",
        });
    }

    let mut nominal: Option<u32> = None;
    let mut min: Option<u32> = None;
    let mut max: Option<u32> = None;
    let mut lifetime: Option<u32> = None;
    let mut restock: Option<u32> = None;
    let mut safe_radius: Option<u32> = None;
    let mut distance_radius: Option<u32> = None;
    let mut cleanup_radius: Option<u32> = None;
    let mut secondary: Option<String> = None;
    let mut flags: Option<EventFlags> = None;
    let mut position: Option<String> = None;
    let mut limit: Option<String> = None;
    let mut active: Option<bool> = None;
    let mut children = Vec::new();
    let mut has_children = false;

    loop {
        cursor.skip_ws();
        let Some(b) = cursor.peek() else {
            return Err(EventsXmlError::Xml(XmlError::UnexpectedEof));
        };
        if b == b'<' {
            match cursor.peek_at(1) {
                Some(b'/') => {
                    cursor.read_closing_tag_checked("event")?;
                    break;
                }
                Some(b'!') if cursor.starts_with_bytes(b"<!--") => {
                    cursor.skip_comment_body()?;
                }
                Some(b'!') if cursor.starts_with_bytes(b"<![CDATA[") => {
                    let _ = cursor.read_cdata_slice()?;
                }
                _ => {
                    let mut flag_attrs: [Option<&'a str>; 3] = [None; 3];
                    let (child_name, child_self_closing) =
                        cursor.parse_open_tag_with(seen_attrs, |attr, raw| {
                            validate_entities(raw)?;
                            match attr {
                                "deletable" => flag_attrs[0] = Some(raw),
                                "init_random" => flag_attrs[1] = Some(raw),
                                "remove_damaged" => flag_attrs[2] = Some(raw),
                                _ => {}
                            }
                            Ok(())
                        })?;

                    match child_name {
                        "nominal" | "min" | "max" | "lifetime" | "restock" | "saferadius"
                        | "distanceradius" | "cleanupradius" | "active" => {
                            text_buf.clear();
                            if !child_self_closing {
                                cursor.read_leaf_text_into(child_name, 2, text_buf)?;
                            }
                            let trimmed = text_buf.trim();
                            match child_name {
                                "nominal" => {
                                    let v = parse_u32_field(&name, "nominal", trimmed)?;
                                    if nominal.is_none() {
                                        nominal = Some(v);
                                    }
                                }
                                "min" => {
                                    let v = parse_u32_field(&name, "min", trimmed)?;
                                    if min.is_none() {
                                        min = Some(v);
                                    }
                                }
                                "max" => {
                                    let v = parse_u32_field(&name, "max", trimmed)?;
                                    if max.is_none() {
                                        max = Some(v);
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
                                "saferadius" => {
                                    let v = parse_u32_field(&name, "saferadius", trimmed)?;
                                    if safe_radius.is_none() {
                                        safe_radius = Some(v);
                                    }
                                }
                                "distanceradius" => {
                                    let v = parse_u32_field(&name, "distanceradius", trimmed)?;
                                    if distance_radius.is_none() {
                                        distance_radius = Some(v);
                                    }
                                }
                                "cleanupradius" => {
                                    let v = parse_u32_field(&name, "cleanupradius", trimmed)?;
                                    if cleanup_radius.is_none() {
                                        cleanup_radius = Some(v);
                                    }
                                }
                                "active" => {
                                    let b = parse_flag_str(&name, "active", trimmed)?;
                                    if active.is_none() {
                                        active = Some(b);
                                    }
                                }
                                _ => {}
                            }
                        }
                        "position" => {
                            text_buf.clear();
                            if !child_self_closing {
                                cursor.read_leaf_text_into("position", 2, text_buf)?;
                            }
                            if position.is_none() {
                                position = Some(text_buf.trim().to_owned());
                            }
                        }
                        "limit" => {
                            text_buf.clear();
                            if !child_self_closing {
                                cursor.read_leaf_text_into("limit", 2, text_buf)?;
                            }
                            if limit.is_none() {
                                limit = Some(text_buf.trim().to_owned());
                            }
                        }
                        "secondary" => {
                            text_buf.clear();
                            if !child_self_closing {
                                cursor.read_leaf_text_into("secondary", 2, text_buf)?;
                            }
                            if secondary.is_none() {
                                secondary = Some(text_buf.trim().to_owned());
                            }
                        }
                        "flags" => {
                            if !child_self_closing {
                                cursor.skip_element_body("flags", 2)?;
                            }
                            if flags.is_none() {
                                flags = Some(EventFlags {
                                    deletable: parse_flag_raw(
                                        &name,
                                        "deletable",
                                        flag_attrs[0].or_else(|| {
                                            base.map(|e| if e.flags.deletable { "1" } else { "0" })
                                        }),
                                        text_buf,
                                    )?,
                                    init_random: parse_flag_raw(
                                        &name,
                                        "init_random",
                                        flag_attrs[1].or_else(|| {
                                            base.map(
                                                |e| if e.flags.init_random { "1" } else { "0" },
                                            )
                                        }),
                                        text_buf,
                                    )?,
                                    remove_damaged: parse_flag_raw(
                                        &name,
                                        "remove_damaged",
                                        flag_attrs[2].or_else(|| {
                                            base.map(
                                                |e| if e.flags.remove_damaged { "1" } else { "0" },
                                            )
                                        }),
                                        text_buf,
                                    )?,
                                });
                            }
                        }
                        "children" => {
                            has_children = true;
                            if !child_self_closing {
                                parse_children_stream(
                                    cursor,
                                    &name,
                                    seen_attrs,
                                    text_buf,
                                    &mut children,
                                    base,
                                )?;
                            }
                        }
                        other => {
                            return Err(EventsXmlError::UnexpectedChild {
                                section: "event",
                                tag: other.to_owned(),
                            });
                        }
                    }
                }
            }
        } else {
            let raw = cursor.scan_text_until_tag();
            validate_entities(raw)?;
        }
    }

    let missing = |field: &'static str| EventsXmlError::MissingField {
        event_name: name.clone(),
        field,
    };

    Ok(EventDef {
        nominal: nominal
            .or_else(|| base.map(|e| e.nominal))
            .ok_or_else(|| missing("nominal"))?,
        min: min
            .or_else(|| base.map(|e| e.min))
            .ok_or_else(|| missing("min"))?,
        max: max
            .or_else(|| base.map(|e| e.max))
            .ok_or_else(|| missing("max"))?,
        lifetime: lifetime
            .or_else(|| base.map(|e| e.lifetime))
            .ok_or_else(|| missing("lifetime"))?,
        restock: restock
            .or_else(|| base.map(|e| e.restock))
            .ok_or_else(|| missing("restock"))?,
        safe_radius: safe_radius
            .or_else(|| base.map(|e| e.safe_radius))
            .ok_or_else(|| missing("saferadius"))?,
        distance_radius: distance_radius
            .or_else(|| base.map(|e| e.distance_radius))
            .ok_or_else(|| missing("distanceradius"))?,
        cleanup_radius: cleanup_radius
            .or_else(|| base.map(|e| e.cleanup_radius))
            .ok_or_else(|| missing("cleanupradius"))?,
        secondary: secondary
            .or_else(|| base.and_then(|e| e.secondary.clone()))
            .filter(|v| !v.is_empty()),
        flags: flags
            .or_else(|| base.map(|e| e.flags))
            .ok_or_else(|| missing("flags"))?,
        position: position
            .or_else(|| base.map(|e| e.position.clone()))
            .ok_or_else(|| missing("position"))?,
        limit: limit
            .or_else(|| base.map(|e| e.limit.clone()))
            .ok_or_else(|| missing("limit"))?,
        active: active
            .or_else(|| base.map(|e| e.active))
            .ok_or_else(|| missing("active"))?,
        children: if has_children {
            children
        } else {
            base.map(|e| e.children.clone()).unwrap_or_default()
        },
        name,
    })
}

fn parse_children_stream<'a>(
    cursor: &mut Cursor<'a>,
    event_name: &str,
    seen_attrs: &mut Vec<&'a str>,
    text_buf: &mut String,
    out: &mut Vec<EventChildDef>,
    base: Option<&EventDef>,
) -> Result<(), EventsXmlError> {
    loop {
        cursor.skip_ws();
        let Some(b) = cursor.peek() else {
            return Err(EventsXmlError::Xml(XmlError::UnexpectedEof));
        };
        if b == b'<' {
            match cursor.peek_at(1) {
                Some(b'/') => {
                    cursor.read_closing_tag_checked("children")?;
                    return Ok(());
                }
                Some(b'!') if cursor.starts_with_bytes(b"<!--") => {
                    cursor.skip_comment_body()?;
                }
                Some(b'!') if cursor.starts_with_bytes(b"<![CDATA[") => {
                    let _ = cursor.read_cdata_slice()?;
                }
                _ => {
                    let mut attrs: [Option<&'a str>; 5] = [None; 5];
                    let (tag_name, self_closing) =
                        cursor.parse_open_tag_with(seen_attrs, |attr, raw| {
                            validate_entities(raw)?;
                            match attr {
                                "lootmax" => attrs[0] = Some(raw),
                                "lootmin" => attrs[1] = Some(raw),
                                "max" => attrs[2] = Some(raw),
                                "min" => attrs[3] = Some(raw),
                                "type" => attrs[4] = Some(raw),
                                _ => {}
                            }
                            Ok(())
                        })?;
                    if tag_name != "child" {
                        return Err(EventsXmlError::UnexpectedChild {
                            section: "children",
                            tag: tag_name.to_owned(),
                        });
                    }
                    if !self_closing {
                        cursor.skip_element_body("child", 3)?;
                    }
                    let raw_type = attrs[4].ok_or_else(|| EventsXmlError::MissingAttribute {
                        event_name: event_name.to_owned(),
                        element: "child",
                        attr: "type",
                    })?;
                    let type_name = unescape_entities(raw_type)?;
                    let old =
                        base.and_then(|e| e.children.iter().find(|c| c.type_name == type_name));
                    let mut field = |key, raw: Option<&str>, inherited: Option<u32>| {
                        if raw.is_none()
                            && let Some(v) = inherited
                        {
                            return Ok(v);
                        }
                        parse_child_u32(event_name, key, raw, text_buf)
                    };
                    let loot_max = field("lootmax", attrs[0], old.map(|c| c.loot_max))?;
                    let loot_min = field("lootmin", attrs[1], old.map(|c| c.loot_min))?;
                    let max = field("max", attrs[2], old.map(|c| c.max))?;
                    let min = field("min", attrs[3], old.map(|c| c.min))?;
                    out.push(EventChildDef {
                        loot_max,
                        loot_min,
                        max,
                        min,
                        type_name,
                    });
                }
            }
        } else {
            let raw = cursor.scan_text_until_tag();
            validate_entities(raw)?;
        }
    }
}

fn parse_u32_field(event_name: &str, field: &'static str, s: &str) -> Result<u32, EventsXmlError> {
    s.parse::<u32>().map_err(|_| EventsXmlError::InvalidNumber {
        event_name: event_name.to_owned(),
        field,
        value: s.to_owned(),
    })
}

fn parse_child_u32(
    event_name: &str,
    attr: &'static str,
    raw: Option<&str>,
    scratch: &mut String,
) -> Result<u32, EventsXmlError> {
    let raw = raw.ok_or_else(|| EventsXmlError::MissingAttribute {
        event_name: event_name.to_owned(),
        element: "child",
        attr,
    })?;
    let val_str = if raw.as_bytes().contains(&b'&') {
        scratch.clear();
        unescape_entities_into(raw, scratch)?;
        scratch.trim()
    } else {
        raw.trim()
    };
    parse_u32_field(event_name, attr, val_str)
}

fn parse_flag_raw(
    event_name: &str,
    attr: &'static str,
    raw: Option<&str>,
    scratch: &mut String,
) -> Result<bool, EventsXmlError> {
    let raw = raw.ok_or_else(|| EventsXmlError::MissingAttribute {
        event_name: event_name.to_owned(),
        element: "flags",
        attr,
    })?;
    let val_str = if raw.as_bytes().contains(&b'&') {
        scratch.clear();
        unescape_entities_into(raw, scratch)?;
        scratch.trim()
    } else {
        raw.trim()
    };
    parse_flag_str(event_name, attr, val_str)
}

fn parse_flag_str(
    event_name: &str,
    attr: &'static str,
    val_str: &str,
) -> Result<bool, EventsXmlError> {
    match val_str {
        "0" => Ok(false),
        "1" => Ok(true),
        _ => Err(EventsXmlError::InvalidFlag {
            event_name: event_name.to_owned(),
            attr,
            value: val_str.to_owned(),
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_validates_events_with_secondary_and_weighted_children() {
        let xml = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
        <events>
            <event name="StaticHeliCrash">
                <nominal>3</nominal>
                <min>2</min>
                <max>3</max>
                <lifetime>2520</lifetime>
                <restock>0</restock>
                <saferadius>1000</saferadius>
                <distanceradius>1000</distanceradius>
                <cleanupradius>1000</cleanupradius>
                <secondary>InfectedArmy</secondary>
                <flags deletable="1" init_random="0" remove_damaged="0"/>
                <position>fixed</position>
                <limit>child</limit>
                <active>1</active>
                <children>
                    <child lootmax="0" lootmin="0" max="0" min="100" type="Wreck_UH1Y"/>
                </children>
            </event>
        </events>"#;

        let cfg = EventsConfig::parse_and_validate(xml).unwrap();
        assert_eq!(cfg.len(), 1);
        let heli = cfg.get("StaticHeliCrash").unwrap();
        assert_eq!(heli.secondary.as_deref(), Some("InfectedArmy"));
        assert!(heli.flags.deletable);
        assert!(heli.active);
        assert_eq!(heli.children.len(), 1);
        assert_eq!(heli.children[0].type_name, "Wreck_UH1Y");
        assert_eq!(cfg.active_events().count(), 1);
    }

    #[test]
    fn rejects_invalid_events_fail_closed() {
        assert!(matches!(
            EventsConfig::parse("<wrong/>"),
            Err(EventsXmlError::WrongRoot { .. })
        ));
        assert!(matches!(
            EventsConfig::parse("<events><bogus/></events>"),
            Err(EventsXmlError::UnexpectedChild {
                section: "events",
                ..
            })
        ));
        let bad_bounds = r#"<events><event name="Bad">
            <nominal>1</nominal><min>5</min><max>2</max><lifetime>10</lifetime><restock>0</restock>
            <saferadius>0</saferadius><distanceradius>0</distanceradius><cleanupradius>0</cleanupradius>
            <flags deletable="0" init_random="0" remove_damaged="0"/>
            <position>fixed</position><limit>mixed</limit><active>1</active><children/>
        </event></events>"#;
        assert!(matches!(
            EventsConfig::parse_and_validate(bad_bounds),
            Err(EventsXmlError::Validation { .. })
        ));
    }
}
