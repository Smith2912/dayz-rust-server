//! Pure-Rust streaming `db/messages.xml` scheduled server message parser and validator.

use crate::xml::{Cursor, MAX_XML_BYTES, XmlError, validate_entities};
use std::fmt;
use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};

const MAX_MESSAGES_FILE_BYTES: usize = 4 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MessagesXmlError {
    Xml(XmlError),
    WrongRoot {
        found: String,
    },
    UnexpectedChild {
        section: &'static str,
        tag: String,
    },
    MissingField {
        index: usize,
        field: &'static str,
    },
    InvalidNumber {
        index: usize,
        field: &'static str,
        value: String,
    },
    InvalidFlag {
        index: usize,
        field: &'static str,
        value: String,
    },
    Validation {
        index: usize,
        message: String,
    },
    Io {
        path: PathBuf,
        message: String,
    },
}

impl fmt::Display for MessagesXmlError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Xml(e) => write!(f, "XML parse error: {e}"),
            Self::WrongRoot { found } => write!(f, "expected <messages> root, found <{found}>"),
            Self::UnexpectedChild { section, tag } => {
                write!(f, "unexpected element <{tag}> inside <{section}>")
            }
            Self::MissingField { index, field } => {
                write!(f, "message[{index}]: missing required element <{field}>")
            }
            Self::InvalidNumber {
                index,
                field,
                value,
            } => write!(
                f,
                "message[{index}]: invalid number '{value}' for <{field}>"
            ),
            Self::InvalidFlag {
                index,
                field,
                value,
            } => write!(f, "message[{index}]: invalid flag '{value}' for <{field}>"),
            Self::Validation { index, message } => write!(f, "message[{index}]: {message}"),
            Self::Io { path, message } => {
                write!(f, "I/O error at '{}': {message}", path.display())
            }
        }
    }
}

impl std::error::Error for MessagesXmlError {}

impl From<XmlError> for MessagesXmlError {
    fn from(value: XmlError) -> Self {
        Self::Xml(value)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServerMessageRule {
    /// Countdown deadline in minutes (`DayZServer_x64.exe` `<deadline>`).
    pub deadline: Option<u32>,
    /// Initial delay in minutes (`DayZServer_x64.exe` `<delay>`).
    pub delay: Option<u32>,
    /// Repeat interval in minutes (`DayZServer_x64.exe` `<repeat>`).
    pub repeat: Option<u32>,
    /// Optional wall-clock target time string (`<time>`).
    pub time: Option<String>,
    pub on_connect: bool,
    pub shutdown: bool,
    pub text: String,
}

impl ServerMessageRule {
    /// Expand `#name` and `#tmin` placeholders without allocating when absent.
    pub fn format_text(&self, server_name: &str, remaining_minutes: Option<u32>) -> String {
        self.format_text_with_port(server_name, remaining_minutes, None)
    }

    /// Expand `#name`, `#tmin`, and `#port` placeholders without allocating when absent.
    pub fn format_text_with_port(
        &self,
        server_name: &str,
        remaining_minutes: Option<u32>,
        port: Option<u16>,
    ) -> String {
        let has_name = self.text.contains("#name");
        let has_tmin = self.text.contains("#tmin");
        let has_port = port.is_some() && self.text.contains("#port");
        if !has_name && !has_tmin && !has_port {
            return self.text.clone();
        }
        let mut out = self.text.clone();
        if has_name {
            out = out.replace("#name", server_name);
        }
        if has_tmin {
            let mins = remaining_minutes.unwrap_or(0).to_string();
            out = out.replace("#tmin", &mins);
        }
        if let Some(p) = port
            && has_port
        {
            out = out.replace("#port", &p.to_string());
        }
        out
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MessagesConfig {
    pub messages: Vec<ServerMessageRule>,
}

impl MessagesConfig {
    /// Parse and validate a `db/messages.xml` string using streaming `xml::Cursor`.
    pub fn parse_str(xml: &str) -> Result<Self, MessagesXmlError> {
        if xml.len() > MAX_XML_BYTES {
            return Err(MessagesXmlError::Xml(XmlError::InputTooLarge));
        }
        let trimmed_bom = xml.strip_prefix('\u{feff}').unwrap_or(xml);
        let mut cursor = Cursor::new(trimmed_bom);
        cursor.skip_misc()?;
        if cursor.is_eof() {
            return Err(MessagesXmlError::Xml(XmlError::EmptyDocument));
        }
        if cursor.starts_with_bytes(b"</") {
            cursor.pos += 2;
            let name = cursor.read_name().unwrap_or("").to_owned();
            return Err(MessagesXmlError::Xml(XmlError::UnexpectedClosingTag(name)));
        }

        let mut seen_attrs = Vec::with_capacity(4);
        let (root_name, root_self_closing) =
            cursor.parse_open_tag_with(&mut seen_attrs, |_, raw| validate_entities(raw))?;
        if root_name != "messages" {
            return Err(MessagesXmlError::WrongRoot {
                found: root_name.to_owned(),
            });
        }

        let mut messages = Vec::new();
        let mut text_buf = String::with_capacity(128);

        if !root_self_closing {
            loop {
                cursor.skip_ws();
                let Some(b) = cursor.peek() else {
                    return Err(MessagesXmlError::Xml(XmlError::UnexpectedEof));
                };
                if b == b'<' {
                    match cursor.peek_at(1) {
                        Some(b'/') => {
                            cursor.read_closing_tag_checked("messages")?;
                            break;
                        }
                        Some(b'!') if cursor.starts_with_bytes(b"<!--") => {
                            cursor.skip_comment_body()?;
                        }
                        Some(b'!') if cursor.starts_with_bytes(b"<![CDATA[") => {
                            let _ = cursor.read_cdata_slice()?;
                        }
                        _ => {
                            let idx = messages.len();
                            let rule = parse_message_rule_stream(
                                &mut cursor,
                                idx,
                                &mut seen_attrs,
                                &mut text_buf,
                            )?;
                            messages.push(rule);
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
                return Err(MessagesXmlError::Xml(XmlError::MultipleRootElements));
            }
            return Err(MessagesXmlError::Xml(XmlError::TrailingContent));
        }

        let cfg = Self { messages };
        cfg.validate()?;
        Ok(cfg)
    }

    /// Read and parse `db/messages.xml` from disk with bounded UTF-8 loading.
    pub fn from_file(path: impl AsRef<Path>) -> Result<Self, MessagesXmlError> {
        let p = path.as_ref();
        let file = File::open(p).map_err(|e| MessagesXmlError::Io {
            path: p.to_path_buf(),
            message: e.to_string(),
        })?;
        let mut buf = Vec::new();
        file.take((MAX_MESSAGES_FILE_BYTES as u64).saturating_add(1))
            .read_to_end(&mut buf)
            .map_err(|e| MessagesXmlError::Io {
                path: p.to_path_buf(),
                message: e.to_string(),
            })?;
        if buf.len() > MAX_MESSAGES_FILE_BYTES {
            return Err(MessagesXmlError::Io {
                path: p.to_path_buf(),
                message: format!("file exceeds maximum size ({MAX_MESSAGES_FILE_BYTES} bytes)"),
            });
        }
        let text = String::from_utf8(buf).map_err(|_| MessagesXmlError::Io {
            path: p.to_path_buf(),
            message: "file is not valid UTF-8".to_owned(),
        })?;
        Self::parse_str(&text)
    }

    pub fn validate(&self) -> Result<(), MessagesXmlError> {
        for (index, msg) in self.messages.iter().enumerate() {
            if msg.text.trim().is_empty() {
                return Err(MessagesXmlError::Validation {
                    index,
                    message: "message <text> must not be empty".to_owned(),
                });
            }
        }
        Ok(())
    }

    pub fn rules(&self) -> &[ServerMessageRule] {
        &self.messages
    }

    pub fn len(&self) -> usize {
        self.messages.len()
    }

    pub fn is_empty(&self) -> bool {
        self.messages.is_empty()
    }
}

fn parse_message_rule_stream<'a>(
    cursor: &mut Cursor<'a>,
    index: usize,
    seen_attrs: &mut Vec<&'a str>,
    text_buf: &mut String,
) -> Result<ServerMessageRule, MessagesXmlError> {
    let (tag_name, self_closing) =
        cursor.parse_open_tag_with(seen_attrs, |_, raw| validate_entities(raw))?;
    if tag_name != "message" {
        return Err(MessagesXmlError::UnexpectedChild {
            section: "messages",
            tag: tag_name.to_owned(),
        });
    }
    if self_closing {
        return Err(MessagesXmlError::MissingField {
            index,
            field: "text",
        });
    }

    let mut deadline: Option<u32> = None;
    let mut delay: Option<u32> = None;
    let mut repeat: Option<u32> = None;
    let mut time: Option<String> = None;
    let mut on_connect: Option<bool> = None;
    let mut shutdown: Option<bool> = None;
    let mut text: Option<String> = None;

    loop {
        cursor.skip_ws();
        let Some(b) = cursor.peek() else {
            return Err(MessagesXmlError::Xml(XmlError::UnexpectedEof));
        };
        if b == b'<' {
            match cursor.peek_at(1) {
                Some(b'/') => {
                    cursor.read_closing_tag_checked("message")?;
                    break;
                }
                Some(b'!') if cursor.starts_with_bytes(b"<!--") => {
                    cursor.skip_comment_body()?;
                }
                Some(b'!') if cursor.starts_with_bytes(b"<![CDATA[") => {
                    let _ = cursor.read_cdata_slice()?;
                }
                _ => {
                    let (child_name, child_self_closing) =
                        cursor.parse_open_tag_with(seen_attrs, |_, raw| validate_entities(raw))?;
                    match child_name {
                        "deadline" | "delay" | "repeat" | "time" | "onconnect" | "shutdown"
                        | "text" => {
                            text_buf.clear();
                            if !child_self_closing {
                                cursor.read_leaf_text_into(child_name, 2, text_buf)?;
                            }
                            let trimmed = text_buf.trim();
                            match child_name {
                                "deadline" => {
                                    let v = parse_u32_field(index, "deadline", trimmed)?;
                                    if deadline.is_none() {
                                        deadline = Some(v);
                                    }
                                }
                                "delay" => {
                                    let v = parse_u32_field(index, "delay", trimmed)?;
                                    if delay.is_none() {
                                        delay = Some(v);
                                    }
                                }
                                "repeat" => {
                                    let v = parse_u32_field(index, "repeat", trimmed)?;
                                    if repeat.is_none() {
                                        repeat = Some(v);
                                    }
                                }
                                "time" if time.is_none() => {
                                    time = Some(trimmed.to_owned());
                                }
                                "time" => {}
                                "onconnect" => {
                                    let v = parse_bool_field(index, "onconnect", trimmed)?;
                                    if on_connect.is_none() {
                                        on_connect = Some(v);
                                    }
                                }
                                "shutdown" => {
                                    let v = parse_bool_field(index, "shutdown", trimmed)?;
                                    if shutdown.is_none() {
                                        shutdown = Some(v);
                                    }
                                }
                                "text" if text.is_none() => {
                                    text = Some(text_buf.trim().to_owned());
                                }
                                "text" => {}
                                _ => {}
                            }
                        }
                        other => {
                            return Err(MessagesXmlError::UnexpectedChild {
                                section: "message",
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

    let text = text.ok_or(MessagesXmlError::MissingField {
        index,
        field: "text",
    })?;

    Ok(ServerMessageRule {
        deadline,
        delay,
        repeat,
        time,
        on_connect: on_connect.unwrap_or(false),
        shutdown: shutdown.unwrap_or(false),
        text,
    })
}

fn parse_u32_field(
    index: usize,
    field: &'static str,
    raw: &str,
) -> Result<u32, MessagesXmlError> {
    raw.parse::<u32>()
        .map_err(|_| MessagesXmlError::InvalidNumber {
            index,
            field,
            value: raw.to_owned(),
        })
}

fn parse_bool_field(
    index: usize,
    field: &'static str,
    raw: &str,
) -> Result<bool, MessagesXmlError> {
    if raw == "1" || raw.eq_ignore_ascii_case("true") {
        Ok(true)
    } else if raw == "0" || raw.eq_ignore_ascii_case("false") {
        Ok(false)
    } else {
        Err(MessagesXmlError::InvalidFlag {
            index,
            field,
            value: raw.to_owned(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_messages_and_expands_placeholders() {
        let xml = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
        <messages>
            <!-- Restart notice -->
            <message>
                <deadline>600</deadline>
                <shutdown>1</shutdown>
                <text>#name will shutdown in #tmin minutes.</text>
            </message>
            <message>
                <delay>2</delay>
                <repeat>15</repeat>
                <onconnect>1</onconnect>
                <text>Welcome to #name</text>
            </message>
            <message>
                <time>04:00</time>
                <repeat>30</repeat>
                <text>Static rule on port #port without name/tmin</text>
            </message>
        </messages>"#;

        let cfg = MessagesConfig::parse_str(xml).unwrap();
        assert_eq!(cfg.len(), 3);
        assert!(cfg.rules()[0].shutdown);
        assert_eq!(cfg.rules()[0].deadline, Some(600));
        assert_eq!(
            cfg.rules()[0].format_text("Chernarus Alpha", Some(12)),
            "Chernarus Alpha will shutdown in 12 minutes."
        );
        assert!(cfg.rules()[1].on_connect);
        assert_eq!(cfg.rules()[1].delay, Some(2));
        assert_eq!(cfg.rules()[1].repeat, Some(15));
        assert_eq!(
            cfg.rules()[1].format_text("Chernarus Alpha", None),
            "Welcome to Chernarus Alpha"
        );
        assert_eq!(cfg.rules()[2].time.as_deref(), Some("04:00"));
        assert_eq!(
            cfg.rules()[2].format_text_with_port("Chernarus Alpha", Some(5), Some(29402)),
            "Static rule on port 29402 without name/tmin"
        );
    }

    #[test]
    fn rejects_invalid_messages_xml_fail_closed() {
        assert!(matches!(
            MessagesConfig::parse_str("<wrong/>"),
            Err(MessagesXmlError::WrongRoot { .. })
        ));
        assert!(matches!(
            MessagesConfig::parse_str("<messages><message><delay>5</delay></message></messages>"),
            Err(MessagesXmlError::MissingField {
                index: 0,
                field: "text"
            })
        ));
        assert!(matches!(
            MessagesConfig::parse_str("<messages><message><text>   </text></message></messages>"),
            Err(MessagesXmlError::Validation { index: 0, .. })
        ));
        assert!(matches!(
            MessagesConfig::parse_str(
                "<messages><message><repeat>abc</repeat><text>Hi</text></message></messages>"
            ),
            Err(MessagesXmlError::InvalidNumber {
                index: 0,
                field: "repeat",
                ..
            })
        ));
    }
}
