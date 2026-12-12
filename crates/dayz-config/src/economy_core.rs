//! Pure-Rust streaming `cfgeconomycore.xml` parser and CE override descriptor.

use crate::xml::{
    Cursor, MAX_XML_BYTES, XmlError, unescape_entities, validate_entities,
};
use std::collections::HashMap;
use std::fmt;
use std::fs::File;
use std::io::Read;
use std::path::{Component, Path, PathBuf};

const MAX_ECONOMY_CORE_BYTES: usize = 2 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EconomyCoreXmlError {
    Xml(XmlError),
    WrongRoot {
        found: String,
    },
    UnexpectedChild {
        section: &'static str,
        tag: String,
    },
    MissingAttribute {
        element: &'static str,
        attr: &'static str,
    },
    InvalidCeFileType {
        value: String,
    },
    InvalidPath {
        element: &'static str,
        attr: &'static str,
        value: String,
    },
    Io {
        path: PathBuf,
        message: String,
    },
}

impl fmt::Display for EconomyCoreXmlError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Xml(e) => write!(f, "XML parse error: {e}"),
            Self::WrongRoot { found } => {
                write!(f, "expected <economycore> root, found <{found}>")
            }
            Self::UnexpectedChild { section, tag } => {
                write!(f, "unexpected element <{tag}> inside <{section}>")
            }
            Self::MissingAttribute { element, attr } => {
                write!(f, "missing attribute '{attr}' on <{element}>")
            }
            Self::InvalidCeFileType { value } => {
                write!(
                    f,
                    "invalid <file type='{value}'> (expected types, spawnabletypes, events, or globals)"
                )
            }
            Self::InvalidPath {
                element,
                attr,
                value,
            } => write!(
                f,
                "invalid relative path '{value}' for '{attr}' on <{element}>"
            ),
            Self::Io { path, message } => {
                write!(f, "I/O error at '{}': {message}", path.display())
            }
        }
    }
}

impl std::error::Error for EconomyCoreXmlError {}

impl From<XmlError> for EconomyCoreXmlError {
    fn from(value: XmlError) -> Self {
        Self::Xml(value)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CeFileType {
    Types,
    SpawnableTypes,
    Events,
    Globals,
}

impl CeFileType {
    pub fn parse_str(raw: &str) -> Result<Self, EconomyCoreXmlError> {
        let trimmed = raw.trim();
        if trimmed.eq_ignore_ascii_case("types") {
            Ok(Self::Types)
        } else if trimmed.eq_ignore_ascii_case("spawnabletypes") {
            Ok(Self::SpawnableTypes)
        } else if trimmed.eq_ignore_ascii_case("events") {
            Ok(Self::Events)
        } else if trimmed.eq_ignore_ascii_case("globals") {
            Ok(Self::Globals)
        } else {
            Err(EconomyCoreXmlError::InvalidCeFileType {
                value: trimmed.to_owned(),
            })
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CeOverrideFile {
    pub name: String,
    pub file_type: CeFileType,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CeOverrideFolder {
    pub folder: String,
    pub files: Vec<CeOverrideFile>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EconomyRootClass {
    pub name: String,
    pub act: Option<String>,
    pub report_memory_lod: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct EconomyCoreConfig {
    pub root_classes: Vec<EconomyRootClass>,
    pub defaults: HashMap<String, String>,
    pub ce_folders: Vec<CeOverrideFolder>,
}

impl EconomyCoreConfig {
    /// Parse and validate `cfgeconomycore.xml` using streaming `xml::Cursor`.
    pub fn parse_str(xml: &str) -> Result<Self, EconomyCoreXmlError> {
        if xml.len() > MAX_XML_BYTES {
            return Err(EconomyCoreXmlError::Xml(XmlError::InputTooLarge));
        }
        let trimmed_bom = xml.strip_prefix('\u{feff}').unwrap_or(xml);
        let mut cursor = Cursor::new(trimmed_bom);
        cursor.skip_misc()?;
        if cursor.is_eof() {
            return Err(EconomyCoreXmlError::Xml(XmlError::EmptyDocument));
        }
        if cursor.starts_with_bytes(b"</") {
            cursor.pos += 2;
            let name = cursor.read_name().unwrap_or("").to_owned();
            return Err(EconomyCoreXmlError::Xml(XmlError::UnexpectedClosingTag(name)));
        }

        let mut seen_attrs = Vec::with_capacity(8);
        let (root_name, root_self_closing) =
            cursor.parse_open_tag_with(&mut seen_attrs, |_, raw| validate_entities(raw))?;
        if root_name != "economycore" {
            return Err(EconomyCoreXmlError::WrongRoot {
                found: root_name.to_owned(),
            });
        }

        let mut cfg = Self::default();
        if !root_self_closing {
            loop {
                cursor.skip_ws();
                let Some(b) = cursor.peek() else {
                    return Err(EconomyCoreXmlError::Xml(XmlError::UnexpectedEof));
                };
                if b == b'<' {
                    match cursor.peek_at(1) {
                        Some(b'/') => {
                            cursor.read_closing_tag_checked("economycore")?;
                            break;
                        }
                        Some(b'!') if cursor.starts_with_bytes(b"<!--") => {
                            cursor.skip_comment_body()?;
                        }
                        Some(b'!') if cursor.starts_with_bytes(b"<![CDATA[") => {
                            let _ = cursor.read_cdata_slice()?;
                        }
                        _ => {
                            let mut folder_raw: Option<&str> = None;
                            let (child_name, child_self_closing) =
                                cursor.parse_open_tag_with(&mut seen_attrs, |attr, raw| {
                                    validate_entities(raw)?;
                                    if attr == "folder" {
                                        folder_raw = Some(raw);
                                    }
                                    Ok(())
                                })?;

                            match child_name {
                                "classes" => {
                                    if !child_self_closing {
                                        parse_classes_stream(
                                            &mut cursor,
                                            &mut seen_attrs,
                                            &mut cfg.root_classes,
                                        )?;
                                    }
                                }
                                "defaults" => {
                                    if !child_self_closing {
                                        parse_defaults_stream(
                                            &mut cursor,
                                            &mut seen_attrs,
                                            &mut cfg.defaults,
                                        )?;
                                    }
                                }
                                "ce" => {
                                    let raw_folder = folder_raw.ok_or(
                                        EconomyCoreXmlError::MissingAttribute {
                                            element: "ce",
                                            attr: "folder",
                                        },
                                    )?;
                                    let folder = unescape_entities(raw_folder)?;
                                    let mut files = Vec::new();
                                    if !child_self_closing {
                                        parse_ce_folder_stream(
                                            &mut cursor,
                                            &mut seen_attrs,
                                            &mut files,
                                        )?;
                                    }
                                    cfg.ce_folders.push(CeOverrideFolder { folder, files });
                                }
                                other => {
                                    return Err(EconomyCoreXmlError::UnexpectedChild {
                                        section: "economycore",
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
        }

        cursor.skip_misc()?;
        if !cursor.is_eof() {
            if cursor.peek() == Some(b'<') && cursor.peek_at(1) != Some(b'/') {
                return Err(EconomyCoreXmlError::Xml(XmlError::MultipleRootElements));
            }
            return Err(EconomyCoreXmlError::Xml(XmlError::TrailingContent));
        }

        cfg.validate()?;
        Ok(cfg)
    }

    pub fn from_file(path: impl AsRef<Path>) -> Result<Self, EconomyCoreXmlError> {
        let p = path.as_ref();
        let file = File::open(p).map_err(|e| EconomyCoreXmlError::Io {
            path: p.to_path_buf(),
            message: e.to_string(),
        })?;
        let mut buf = Vec::new();
        file.take((MAX_ECONOMY_CORE_BYTES as u64).saturating_add(1))
            .read_to_end(&mut buf)
            .map_err(|e| EconomyCoreXmlError::Io {
                path: p.to_path_buf(),
                message: e.to_string(),
            })?;
        if buf.len() > MAX_ECONOMY_CORE_BYTES {
            return Err(EconomyCoreXmlError::Io {
                path: p.to_path_buf(),
                message: format!(
                    "file exceeds maximum size ({MAX_ECONOMY_CORE_BYTES} bytes)"
                ),
            });
        }
        let text = String::from_utf8(buf).map_err(|_| EconomyCoreXmlError::Io {
            path: p.to_path_buf(),
            message: "file is not valid UTF-8".to_owned(),
        })?;
        Self::parse_str(&text)
    }

    /// Validate all `<ce folder="...">` and `<file name="...">` relative paths fail-closed.
    pub fn validate(&self) -> Result<(), EconomyCoreXmlError> {
        for ce in &self.ce_folders {
            validate_safe_rel_path("ce", "folder", &ce.folder)?;
            for file in &ce.files {
                validate_safe_rel_path("file", "name", &file.name)?;
            }
        }
        Ok(())
    }

    pub fn ce_folders(&self) -> &[CeOverrideFolder] {
        &self.ce_folders
    }

    pub fn default_value(&self, key: &str) -> Option<&str> {
        self.defaults.get(key).map(String::as_str)
    }

    /// Collect relative `<folder>/<name>` paths for all `<ce>` entries matching `kind`.
    pub fn files_of_type(&self, kind: CeFileType) -> Vec<PathBuf> {
        let mut out = Vec::new();
        for ce in &self.ce_folders {
            for f in &ce.files {
                if f.file_type == kind {
                    out.push(
                        Path::new(&ce.folder.replace('\\', "/")).join(f.name.replace('\\', "/")),
                    );
                }
            }
        }
        out
    }
}

fn parse_classes_stream<'a>(
    cursor: &mut Cursor<'a>,
    seen_attrs: &mut Vec<&'a str>,
    out: &mut Vec<EconomyRootClass>,
) -> Result<(), EconomyCoreXmlError> {
    loop {
        cursor.skip_ws();
        let Some(b) = cursor.peek() else {
            return Err(EconomyCoreXmlError::Xml(XmlError::UnexpectedEof));
        };
        if b == b'<' {
            match cursor.peek_at(1) {
                Some(b'/') => {
                    cursor.read_closing_tag_checked("classes")?;
                    return Ok(());
                }
                Some(b'!') if cursor.starts_with_bytes(b"<!--") => {
                    cursor.skip_comment_body()?;
                }
                Some(b'!') if cursor.starts_with_bytes(b"<![CDATA[") => {
                    let _ = cursor.read_cdata_slice()?;
                }
                _ => {
                    let mut raw_name: Option<&str> = None;
                    let mut raw_act: Option<&str> = None;
                    let mut raw_lod: Option<&str> = None;
                    let (tag, self_closing) =
                        cursor.parse_open_tag_with(seen_attrs, |attr, raw| {
                            validate_entities(raw)?;
                            match attr {
                                "name" => raw_name = Some(raw),
                                "act" => raw_act = Some(raw),
                                "reportMemoryLOD" => raw_lod = Some(raw),
                                _ => {}
                            }
                            Ok(())
                        })?;
                    if tag != "rootclass" {
                        return Err(EconomyCoreXmlError::UnexpectedChild {
                            section: "classes",
                            tag: tag.to_owned(),
                        });
                    }
                    if !self_closing {
                        cursor.skip_element_body("rootclass", 3)?;
                    }
                    let name = unescape_entities(raw_name.ok_or(
                        EconomyCoreXmlError::MissingAttribute {
                            element: "rootclass",
                            attr: "name",
                        },
                    )?)?;
                    let act = raw_act.map(unescape_entities).transpose()?;
                    let report_memory_lod = raw_lod.map(unescape_entities).transpose()?;
                    out.push(EconomyRootClass {
                        name,
                        act,
                        report_memory_lod,
                    });
                }
            }
        } else {
            let raw = cursor.scan_text_until_tag();
            validate_entities(raw)?;
        }
    }
}

fn parse_defaults_stream<'a>(
    cursor: &mut Cursor<'a>,
    seen_attrs: &mut Vec<&'a str>,
    out: &mut HashMap<String, String>,
) -> Result<(), EconomyCoreXmlError> {
    loop {
        cursor.skip_ws();
        let Some(b) = cursor.peek() else {
            return Err(EconomyCoreXmlError::Xml(XmlError::UnexpectedEof));
        };
        if b == b'<' {
            match cursor.peek_at(1) {
                Some(b'/') => {
                    cursor.read_closing_tag_checked("defaults")?;
                    return Ok(());
                }
                Some(b'!') if cursor.starts_with_bytes(b"<!--") => {
                    cursor.skip_comment_body()?;
                }
                Some(b'!') if cursor.starts_with_bytes(b"<![CDATA[") => {
                    let _ = cursor.read_cdata_slice()?;
                }
                _ => {
                    let mut raw_name: Option<&str> = None;
                    let mut raw_val: Option<&str> = None;
                    let (tag, self_closing) =
                        cursor.parse_open_tag_with(seen_attrs, |attr, raw| {
                            validate_entities(raw)?;
                            match attr {
                                "name" => raw_name = Some(raw),
                                "value" => raw_val = Some(raw),
                                _ => {}
                            }
                            Ok(())
                        })?;
                    if tag != "default" {
                        return Err(EconomyCoreXmlError::UnexpectedChild {
                            section: "defaults",
                            tag: tag.to_owned(),
                        });
                    }
                    if !self_closing {
                        cursor.skip_element_body("default", 3)?;
                    }
                    let name = unescape_entities(raw_name.ok_or(
                        EconomyCoreXmlError::MissingAttribute {
                            element: "default",
                            attr: "name",
                        },
                    )?)?;
                    let value = unescape_entities(raw_val.ok_or(
                        EconomyCoreXmlError::MissingAttribute {
                            element: "default",
                            attr: "value",
                        },
                    )?)?;
                    out.insert(name, value);
                }
            }
        } else {
            let raw = cursor.scan_text_until_tag();
            validate_entities(raw)?;
        }
    }
}

fn parse_ce_folder_stream<'a>(
    cursor: &mut Cursor<'a>,
    seen_attrs: &mut Vec<&'a str>,
    out: &mut Vec<CeOverrideFile>,
) -> Result<(), EconomyCoreXmlError> {
    loop {
        cursor.skip_ws();
        let Some(b) = cursor.peek() else {
            return Err(EconomyCoreXmlError::Xml(XmlError::UnexpectedEof));
        };
        if b == b'<' {
            match cursor.peek_at(1) {
                Some(b'/') => {
                    cursor.read_closing_tag_checked("ce")?;
                    return Ok(());
                }
                Some(b'!') if cursor.starts_with_bytes(b"<!--") => {
                    cursor.skip_comment_body()?;
                }
                Some(b'!') if cursor.starts_with_bytes(b"<![CDATA[") => {
                    let _ = cursor.read_cdata_slice()?;
                }
                _ => {
                    let mut raw_name: Option<&str> = None;
                    let mut raw_type: Option<&str> = None;
                    let (tag, self_closing) =
                        cursor.parse_open_tag_with(seen_attrs, |attr, raw| {
                            validate_entities(raw)?;
                            match attr {
                                "name" => raw_name = Some(raw),
                                "type" => raw_type = Some(raw),
                                _ => {}
                            }
                            Ok(())
                        })?;
                    if tag != "file" {
                        return Err(EconomyCoreXmlError::UnexpectedChild {
                            section: "ce",
                            tag: tag.to_owned(),
                        });
                    }
                    if !self_closing {
                        cursor.skip_element_body("file", 3)?;
                    }
                    let name = unescape_entities(raw_name.ok_or(
                        EconomyCoreXmlError::MissingAttribute {
                            element: "file",
                            attr: "name",
                        },
                    )?)?;
                    let type_str = unescape_entities(raw_type.ok_or(
                        EconomyCoreXmlError::MissingAttribute {
                            element: "file",
                            attr: "type",
                        },
                    )?)?;
                    let file_type = CeFileType::parse_str(&type_str)?;
                    out.push(CeOverrideFile { name, file_type });
                }
            }
        } else {
            let raw = cursor.scan_text_until_tag();
            validate_entities(raw)?;
        }
    }
}

pub(crate) fn validate_safe_rel_path(
    element: &'static str,
    attr: &'static str,
    raw: &str,
) -> Result<(), EconomyCoreXmlError> {
    let invalid = || EconomyCoreXmlError::InvalidPath {
        element,
        attr,
        value: raw.to_owned(),
    };
    if raw.trim().is_empty() || raw.chars().any(char::is_control) {
        return Err(invalid());
    }
    let normalized = raw.replace('\\', "/");
    if normalized.contains(':') {
        return Err(invalid());
    }
    let path = Path::new(&normalized);
    if path.is_absolute() {
        return Err(invalid());
    }
    let mut has_normal = false;
    for comp in path.components() {
        match comp {
            Component::Normal(_) => has_normal = true,
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(invalid());
            }
        }
    }
    if !has_normal {
        return Err(invalid());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_classes_defaults_and_ce_override_folders() {
        let xml = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
        <economycore>
            <classes>
                <rootclass name="DefaultWeapon" />
                <rootclass name="SurvivorBase" act="character" reportMemoryLOD="no" />
            </classes>
            <defaults>
                <default name="dyn_radius" value="30" />
                <default name="save_types_startup" value="true" />
            </defaults>
            <ce folder="mod_ce">
                <file name="cf_types.xml" type="types" />
                <file name="vpp_spawnable.xml" type="spawnabletypes" />
                <file name="mod_events.xml" type="events" />
                <file name="mod_globals.xml" type="globals" />
            </ce>
        </economycore>"#;

        let cfg = EconomyCoreConfig::parse_str(xml).unwrap();
        assert_eq!(cfg.root_classes.len(), 2);
        assert_eq!(cfg.root_classes[1].act.as_deref(), Some("character"));
        assert_eq!(cfg.default_value("dyn_radius"), Some("30"));
        assert_eq!(cfg.ce_folders().len(), 1);
        assert_eq!(
            cfg.files_of_type(CeFileType::Types),
            vec![Path::new("mod_ce").join("cf_types.xml")]
        );
        assert_eq!(
            cfg.files_of_type(CeFileType::Globals),
            vec![Path::new("mod_ce").join("mod_globals.xml")]
        );
    }

    #[test]
    fn rejects_invalid_ce_type_or_traversal_paths() {
        assert!(matches!(
            EconomyCoreConfig::parse_str("<wrong/>"),
            Err(EconomyCoreXmlError::WrongRoot { .. })
        ));
        assert!(matches!(
            EconomyCoreConfig::parse_str(
                "<economycore><ce folder=\"../escape\"><file name=\"a.xml\" type=\"types\"/></ce></economycore>"
            ),
            Err(EconomyCoreXmlError::InvalidPath {
                element: "ce",
                attr: "folder",
                ..
            })
        ));
        assert!(matches!(
            EconomyCoreConfig::parse_str(
                "<economycore><ce folder=\"mod_ce\"><file name=\"a.xml\" type=\"unknown\"/></ce></economycore>"
            ),
            Err(EconomyCoreXmlError::InvalidCeFileType { .. })
        ));
    }
}
