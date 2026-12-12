//! Pure-Rust streaming `env/*_territories.xml` parser and validator.

use crate::xml::{
    Cursor, MAX_XML_BYTES, XmlError, unescape_entities, unescape_entities_into, validate_entities,
};
use std::fmt;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TerritoryXmlError {
    Xml(XmlError),
    WrongRoot { found: String },
    UnexpectedChild { section: &'static str, tag: String },
    MissingAttribute { element: &'static str, attr: &'static str },
    InvalidNumber {
        element: &'static str,
        attr: &'static str,
        value: String,
    },
    Validation(String),
}

impl fmt::Display for TerritoryXmlError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Xml(e) => write!(f, "XML parse error: {e}"),
            Self::WrongRoot { found } => {
                write!(f, "expected <territory-type> root, found <{found}>")
            }
            Self::UnexpectedChild { section, tag } => {
                write!(f, "unexpected element <{tag}> inside <{section}>")
            }
            Self::MissingAttribute { element, attr } => {
                write!(f, "missing attribute '{attr}' on <{element}>")
            }
            Self::InvalidNumber {
                element,
                attr,
                value,
            } => write!(
                f,
                "invalid number '{value}' for attribute '{attr}' on <{element}>"
            ),
            Self::Validation(msg) => write!(f, "territory validation failed: {msg}"),
        }
    }
}

impl std::error::Error for TerritoryXmlError {}

impl From<XmlError> for TerritoryXmlError {
    fn from(value: XmlError) -> Self {
        Self::Xml(value)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct TerritoryZone {
    pub name: String,
    pub smin: u32,
    pub smax: u32,
    pub dmin: u32,
    pub dmax: u32,
    pub x: f32,
    pub z: f32,
    pub r: f32,
}

#[derive(Debug, Clone, PartialEq)]
pub struct TerritoryGroup {
    pub color: u32,
    pub zones: Vec<TerritoryZone>,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct TerritoriesConfig {
    pub groups: Vec<TerritoryGroup>,
}

impl TerritoriesConfig {
    /// Parse an `env/*_territories.xml` document using streaming `xml::Cursor`.
    pub fn parse(xml: &str) -> Result<Self, TerritoryXmlError> {
        if xml.len() > MAX_XML_BYTES {
            return Err(TerritoryXmlError::Xml(XmlError::InputTooLarge));
        }
        let trimmed_bom = xml.strip_prefix('\u{feff}').unwrap_or(xml);
        let mut cursor = Cursor::new(trimmed_bom);
        cursor.skip_misc()?;
        if cursor.is_eof() {
            return Err(TerritoryXmlError::Xml(XmlError::EmptyDocument));
        }
        if cursor.starts_with_bytes(b"</") {
            cursor.pos += 2;
            let name = cursor.read_name().unwrap_or("").to_owned();
            return Err(TerritoryXmlError::Xml(XmlError::UnexpectedClosingTag(name)));
        }

        let mut seen_attrs = Vec::with_capacity(8);
        let (root_name, root_self_closing) =
            cursor.parse_open_tag_with(&mut seen_attrs, |_, raw| validate_entities(raw))?;
        if root_name != "territory-type" {
            return Err(TerritoryXmlError::WrongRoot {
                found: root_name.to_owned(),
            });
        }

        let mut groups = Vec::new();
        let mut scratch = String::with_capacity(32);

        if !root_self_closing {
            loop {
                cursor.skip_ws();
                let Some(b) = cursor.peek() else {
                    return Err(TerritoryXmlError::Xml(XmlError::UnexpectedEof));
                };
                if b == b'<' {
                    match cursor.peek_at(1) {
                        Some(b'/') => {
                            cursor.read_closing_tag_checked("territory-type")?;
                            break;
                        }
                        Some(b'!') if cursor.starts_with_bytes(b"<!--") => {
                            cursor.skip_comment_body()?;
                        }
                        Some(b'!') if cursor.starts_with_bytes(b"<![CDATA[") => {
                            let _ = cursor.read_cdata_slice()?;
                        }
                        _ => {
                            let group = parse_territory_group_stream(
                                &mut cursor,
                                &mut seen_attrs,
                                &mut scratch,
                            )?;
                            groups.push(group);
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
                return Err(TerritoryXmlError::Xml(XmlError::MultipleRootElements));
            }
            return Err(TerritoryXmlError::Xml(XmlError::TrailingContent));
        }

        Ok(Self { groups })
    }

    /// Parse and validate `*_territories.xml` in one call.
    pub fn parse_and_validate(xml: &str) -> Result<Self, TerritoryXmlError> {
        let cfg = Self::parse(xml)?;
        cfg.validate()?;
        Ok(cfg)
    }

    pub fn total_zones(&self) -> usize {
        self.groups.iter().map(|g| g.zones.len()).sum()
    }

    pub fn iter_zones(&self) -> impl Iterator<Item = (u32, &TerritoryZone)> {
        self.groups
            .iter()
            .flat_map(|g| g.zones.iter().map(move |z| (g.color, z)))
    }

    /// Validate all parsed territory zones fail-closed.
    pub fn validate(&self) -> Result<(), TerritoryXmlError> {
        for group in &self.groups {
            for zone in &group.zones {
                if zone.name.trim().is_empty() {
                    return Err(TerritoryXmlError::Validation(
                        "zone name must not be empty".to_owned(),
                    ));
                }
                if zone.smin > zone.smax {
                    return Err(TerritoryXmlError::Validation(format!(
                        "zone '{}': smin ({}) exceeds smax ({})",
                        zone.name, zone.smin, zone.smax
                    )));
                }
                if zone.dmin > zone.dmax {
                    return Err(TerritoryXmlError::Validation(format!(
                        "zone '{}': dmin ({}) exceeds dmax ({})",
                        zone.name, zone.dmin, zone.dmax
                    )));
                }
                if !zone.x.is_finite() || !zone.z.is_finite() {
                    return Err(TerritoryXmlError::Validation(format!(
                        "zone '{}': coordinates must be finite",
                        zone.name
                    )));
                }
                if !zone.r.is_finite() || zone.r <= 0.0 {
                    return Err(TerritoryXmlError::Validation(format!(
                        "zone '{}': radius ({}) must be finite and > 0",
                        zone.name, zone.r
                    )));
                }
            }
        }
        Ok(())
    }
}

fn parse_territory_group_stream<'a>(
    cursor: &mut Cursor<'a>,
    seen_attrs: &mut Vec<&'a str>,
    scratch: &mut String,
) -> Result<TerritoryGroup, TerritoryXmlError> {
    let mut raw_color: Option<&'a str> = None;
    let (tag_name, self_closing) = cursor.parse_open_tag_with(seen_attrs, |attr, raw| {
        validate_entities(raw)?;
        if attr == "color" {
            raw_color = Some(raw);
        }
        Ok(())
    })?;
    if tag_name != "territory" {
        return Err(TerritoryXmlError::UnexpectedChild {
            section: "territory-type",
            tag: tag_name.to_owned(),
        });
    }
    let color = parse_req_u32("territory", "color", raw_color, scratch)?;
    let mut zones = Vec::new();

    if !self_closing {
        loop {
            cursor.skip_ws();
            let Some(b) = cursor.peek() else {
                return Err(TerritoryXmlError::Xml(XmlError::UnexpectedEof));
            };
            if b == b'<' {
                match cursor.peek_at(1) {
                    Some(b'/') => {
                        cursor.read_closing_tag_checked("territory")?;
                        break;
                    }
                    Some(b'!') if cursor.starts_with_bytes(b"<!--") => {
                        cursor.skip_comment_body()?;
                    }
                    Some(b'!') if cursor.starts_with_bytes(b"<![CDATA[") => {
                        let _ = cursor.read_cdata_slice()?;
                    }
                    _ => {
                        let mut attrs: [Option<&'a str>; 8] = [None; 8];
                        let (child_name, child_self_closing) =
                            cursor.parse_open_tag_with(seen_attrs, |attr, raw| {
                                validate_entities(raw)?;
                                match attr {
                                    "name" => attrs[0] = Some(raw),
                                    "smin" => attrs[1] = Some(raw),
                                    "smax" => attrs[2] = Some(raw),
                                    "dmin" => attrs[3] = Some(raw),
                                    "dmax" => attrs[4] = Some(raw),
                                    "x" => attrs[5] = Some(raw),
                                    "z" => attrs[6] = Some(raw),
                                    "r" => attrs[7] = Some(raw),
                                    _ => {}
                                }
                                Ok(())
                            })?;
                        if child_name != "zone" {
                            return Err(TerritoryXmlError::UnexpectedChild {
                                section: "territory",
                                tag: child_name.to_owned(),
                            });
                        }
                        if !child_self_closing {
                            cursor.skip_element_body("zone", 3)?;
                        }
                        let raw_name = attrs[0].ok_or(TerritoryXmlError::MissingAttribute {
                            element: "zone",
                            attr: "name",
                        })?;
                        let zone_name = unescape_entities(raw_name)?;
                        let smin = parse_req_u32("zone", "smin", attrs[1], scratch)?;
                        let smax = parse_req_u32("zone", "smax", attrs[2], scratch)?;
                        let dmin = parse_req_u32("zone", "dmin", attrs[3], scratch)?;
                        let dmax = parse_req_u32("zone", "dmax", attrs[4], scratch)?;
                        let x = parse_req_f32("zone", "x", attrs[5], scratch)?;
                        let z = parse_req_f32("zone", "z", attrs[6], scratch)?;
                        let r = parse_req_f32("zone", "r", attrs[7], scratch)?;
                        zones.push(TerritoryZone {
                            name: zone_name,
                            smin,
                            smax,
                            dmin,
                            dmax,
                            x,
                            z,
                            r,
                        });
                    }
                }
            } else {
                let raw = cursor.scan_text_until_tag();
                validate_entities(raw)?;
            }
        }
    }

    Ok(TerritoryGroup { color, zones })
}

fn trim_attr<'a>(raw: &'a str, scratch: &'a mut String) -> Result<&'a str, TerritoryXmlError> {
    if raw.as_bytes().contains(&b'&') {
        scratch.clear();
        unescape_entities_into(raw, scratch)?;
        Ok(scratch.trim())
    } else {
        Ok(raw.trim())
    }
}

fn parse_req_u32(
    element: &'static str,
    attr: &'static str,
    raw: Option<&str>,
    scratch: &mut String,
) -> Result<u32, TerritoryXmlError> {
    let raw = raw.ok_or(TerritoryXmlError::MissingAttribute { element, attr })?;
    let s = trim_attr(raw, scratch)?;
    s.parse::<u32>()
        .map_err(|_| TerritoryXmlError::InvalidNumber {
            element,
            attr,
            value: s.to_owned(),
        })
}

fn parse_req_f32(
    element: &'static str,
    attr: &'static str,
    raw: Option<&str>,
    scratch: &mut String,
) -> Result<f32, TerritoryXmlError> {
    let raw = raw.ok_or(TerritoryXmlError::MissingAttribute { element, attr })?;
    let s = trim_attr(raw, scratch)?;
    let val = s
        .parse::<f32>()
        .map_err(|_| TerritoryXmlError::InvalidNumber {
            element,
            attr,
            value: s.to_owned(),
        })?;
    if !val.is_finite() {
        return Err(TerritoryXmlError::InvalidNumber {
            element,
            attr,
            value: s.to_owned(),
        });
    }
    Ok(val)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_and_validates_territory_groups_and_zones() {
        let xml = r#"<?xml version="1.0" encoding="UTF-8"?>
        <territory-type>
            <territory color="2193199729">
                <zone name="InfectedVillageTier1" smin="0" smax="0" dmin="8" dmax="12" x="12913.3" z="8020" r="80"/>
                <zone name="InfectedCity" smin="1" smax="3" dmin="4" dmax="8" x="6500" z="2500" r="100"/>
            </territory>
        </territory-type>"#;

        let cfg = TerritoriesConfig::parse_and_validate(xml).unwrap();
        assert_eq!(cfg.groups.len(), 1);
        assert_eq!(cfg.total_zones(), 2);
        assert_eq!(cfg.groups[0].color, 2193199729);
        assert_eq!(cfg.iter_zones().count(), 2);
    }

    #[test]
    fn rejects_invalid_territories_fail_closed() {
        assert!(matches!(
            TerritoriesConfig::parse("<wrong/>"),
            Err(TerritoryXmlError::WrongRoot { .. })
        ));
        assert!(matches!(
            TerritoriesConfig::parse("<territory-type><territory color=\"1\"><zone name=\"z\" smin=\"2\" smax=\"1\" dmin=\"0\" dmax=\"1\" x=\"10\" z=\"10\" r=\"50\"/></territory></territory-type>").and_then(|c| c.validate()),
            Err(TerritoryXmlError::Validation(_))
        ));
        assert!(matches!(
            TerritoriesConfig::parse("<territory-type><territory color=\"1\"><zone name=\"z\" smin=\"0\" smax=\"0\" dmin=\"0\" dmax=\"0\" x=\"10\" z=\"10\" r=\"0\"/></territory></territory-type>").and_then(|c| c.validate()),
            Err(TerritoryXmlError::Validation(_))
        ));
    }
}
