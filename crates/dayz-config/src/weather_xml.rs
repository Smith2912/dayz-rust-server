//! Pure-Rust streaming `cfgweather.xml` parser and fail-closed validator.

use crate::xml::{
    Cursor, MAX_XML_BYTES, XmlError, unescape_entities_into, validate_entities,
};
use std::fmt;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WeatherXmlError {
    Xml(XmlError),
    WrongRoot { found: String },
    UnexpectedChild { section: &'static str, tag: String },
    MissingAttribute { element: &'static str, attr: &'static str },
    InvalidNumber { element: &'static str, attr: &'static str, value: String },
    InvalidBool { element: &'static str, attr: &'static str, value: String },
    Validation { section: &'static str, message: String },
}

impl fmt::Display for WeatherXmlError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Xml(e) => write!(f, "XML parse error: {e}"),
            Self::WrongRoot { found } => write!(f, "expected <weather> root, found <{found}>"),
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
            Self::InvalidBool {
                element,
                attr,
                value,
            } => write!(
                f,
                "invalid boolean '{value}' for attribute '{attr}' on <{element}>"
            ),
            Self::Validation { section, message } => write!(f, "{section}: {message}"),
        }
    }
}

impl std::error::Error for WeatherXmlError {}

impl From<XmlError> for WeatherXmlError {
    fn from(value: XmlError) -> Self {
        Self::Xml(value)
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct WeatherCurrent {
    pub actual: f32,
    pub time: f32,
    pub duration: f32,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct WeatherRange {
    pub min: f32,
    pub max: f32,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct WeatherThresholds {
    pub min: f32,
    pub max: f32,
    pub end: f32,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct WeatherPhenomenonConfig {
    pub current: WeatherCurrent,
    pub limits: WeatherRange,
    pub timelimits: WeatherRange,
    pub changelimits: WeatherRange,
    pub thresholds: Option<WeatherThresholds>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct StormConfig {
    pub density: f32,
    pub threshold: f32,
    pub timeout: f32,
}

impl Default for StormConfig {
    fn default() -> Self {
        Self {
            density: 1.0,
            threshold: 0.9,
            timeout: 45.0,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct WeatherConfig {
    pub reset: bool,
    pub enable: bool,
    pub overcast: WeatherPhenomenonConfig,
    pub fog: WeatherPhenomenonConfig,
    pub rain: WeatherPhenomenonConfig,
    pub wind_magnitude: WeatherPhenomenonConfig,
    pub wind_direction: WeatherPhenomenonConfig,
    pub snowfall: WeatherPhenomenonConfig,
    pub storm: StormConfig,
}

impl Default for WeatherConfig {
    fn default() -> Self {
        Self {
            reset: false,
            enable: false,
            overcast: WeatherPhenomenonConfig {
                current: WeatherCurrent {
                    actual: 0.45,
                    time: 120.0,
                    duration: 240.0,
                },
                limits: WeatherRange { min: 0.0, max: 1.0 },
                timelimits: WeatherRange {
                    min: 600.0,
                    max: 900.0,
                },
                changelimits: WeatherRange { min: 0.0, max: 1.0 },
                thresholds: None,
            },
            fog: WeatherPhenomenonConfig {
                current: WeatherCurrent {
                    actual: 0.05,
                    time: 120.0,
                    duration: 240.0,
                },
                limits: WeatherRange {
                    min: 0.02,
                    max: 0.08,
                },
                timelimits: WeatherRange {
                    min: 900.0,
                    max: 900.0,
                },
                changelimits: WeatherRange { min: 0.0, max: 1.0 },
                thresholds: None,
            },
            rain: WeatherPhenomenonConfig {
                current: WeatherCurrent {
                    actual: 0.0,
                    time: 60.0,
                    duration: 120.0,
                },
                limits: WeatherRange { min: 0.0, max: 1.0 },
                timelimits: WeatherRange {
                    min: 60.0,
                    max: 120.0,
                },
                changelimits: WeatherRange { min: 0.0, max: 1.0 },
                thresholds: Some(WeatherThresholds {
                    min: 0.6,
                    max: 1.0,
                    end: 60.0,
                }),
            },
            wind_magnitude: WeatherPhenomenonConfig {
                current: WeatherCurrent {
                    actual: 8.0,
                    time: 120.0,
                    duration: 240.0,
                },
                limits: WeatherRange {
                    min: 0.0,
                    max: 20.0,
                },
                timelimits: WeatherRange {
                    min: 120.0,
                    max: 240.0,
                },
                changelimits: WeatherRange {
                    min: 0.0,
                    max: 20.0,
                },
                thresholds: None,
            },
            wind_direction: WeatherPhenomenonConfig {
                current: WeatherCurrent {
                    actual: 0.0,
                    time: 120.0,
                    duration: 240.0,
                },
                #[allow(clippy::approx_constant)]
                limits: WeatherRange {
                    min: -3.14,
                    max: 3.14,
                },
                timelimits: WeatherRange {
                    min: 60.0,
                    max: 120.0,
                },
                changelimits: WeatherRange {
                    min: -1.0,
                    max: 1.0,
                },
                thresholds: None,
            },
            snowfall: WeatherPhenomenonConfig {
                current: WeatherCurrent {
                    actual: 0.0,
                    time: 0.0,
                    duration: 32768.0,
                },
                limits: WeatherRange { min: 0.0, max: 0.0 },
                timelimits: WeatherRange {
                    min: 300.0,
                    max: 3600.0,
                },
                changelimits: WeatherRange { min: 0.0, max: 0.0 },
                thresholds: Some(WeatherThresholds {
                    min: 1.0,
                    max: 1.0,
                    end: 120.0,
                }),
            },
            storm: StormConfig::default(),
        }
    }
}

impl WeatherConfig {
    /// Parse and validate `cfgweather.xml` using the streaming `xml::Cursor`.
    pub fn parse(xml: &str) -> Result<Self, WeatherXmlError> {
        if xml.len() > MAX_XML_BYTES {
            return Err(WeatherXmlError::Xml(XmlError::InputTooLarge));
        }
        let trimmed_bom = xml.strip_prefix('\u{feff}').unwrap_or(xml);
        let mut cursor = Cursor::new(trimmed_bom);
        cursor.skip_misc()?;
        if cursor.is_eof() {
            return Err(WeatherXmlError::Xml(XmlError::EmptyDocument));
        }
        if cursor.starts_with_bytes(b"</") {
            cursor.pos += 2;
            let name = cursor.read_name().unwrap_or("").to_owned();
            return Err(WeatherXmlError::Xml(XmlError::UnexpectedClosingTag(name)));
        }

        let mut seen_attrs = Vec::with_capacity(8);
        let mut raw_reset: Option<&str> = None;
        let mut raw_enable: Option<&str> = None;
        let (root_name, root_self_closing) =
            cursor.parse_open_tag_with(&mut seen_attrs, |attr, raw| {
                validate_entities(raw)?;
                match attr {
                    "reset" => raw_reset = Some(raw),
                    "enable" => raw_enable = Some(raw),
                    _ => {}
                }
                Ok(())
            })?;

        if root_name != "weather" {
            return Err(WeatherXmlError::WrongRoot {
                found: root_name.to_owned(),
            });
        }

        // Per cfgweather.xml comments: reset defaults false, enable defaults true.
        let mut cfg = Self {
            enable: true,
            ..Self::default()
        };
        let mut scratch = String::with_capacity(32);

        if let Some(raw) = raw_reset {
            cfg.reset = parse_weather_bool("weather", "reset", raw, &mut scratch)?;
        }
        if let Some(raw) = raw_enable {
            cfg.enable = parse_weather_bool("weather", "enable", raw, &mut scratch)?;
        }

        if !root_self_closing {
            loop {
                cursor.skip_ws();
                let Some(b) = cursor.peek() else {
                    return Err(WeatherXmlError::Xml(XmlError::UnexpectedEof));
                };
                if b == b'<' {
                    match cursor.peek_at(1) {
                        Some(b'/') => {
                            cursor.read_closing_tag_checked("weather")?;
                            break;
                        }
                        Some(b'!') if cursor.starts_with_bytes(b"<!--") => {
                            cursor.skip_comment_body()?;
                        }
                        Some(b'!') if cursor.starts_with_bytes(b"<![CDATA[") => {
                            let _ = cursor.read_cdata_slice()?;
                        }
                        _ => {
                            let mut storm_attrs = [None; 3];
                            let (child_name, child_self_closing) =
                                cursor.parse_open_tag_with(&mut seen_attrs, |attr, raw| {
                                    validate_entities(raw)?;
                                    match attr {
                                        "density" => storm_attrs[0] = Some(raw),
                                        "threshold" => storm_attrs[1] = Some(raw),
                                        "timeout" => storm_attrs[2] = Some(raw),
                                        _ => {}
                                    }
                                    Ok(())
                                })?;

                            match child_name {
                                "overcast" => {
                                    parse_phenomenon_stream(
                                        &mut cursor,
                                        "overcast",
                                        child_self_closing,
                                        &mut seen_attrs,
                                        &mut scratch,
                                        &mut cfg.overcast,
                                    )?;
                                }
                                "fog" => {
                                    parse_phenomenon_stream(
                                        &mut cursor,
                                        "fog",
                                        child_self_closing,
                                        &mut seen_attrs,
                                        &mut scratch,
                                        &mut cfg.fog,
                                    )?;
                                }
                                "rain" => {
                                    parse_phenomenon_stream(
                                        &mut cursor,
                                        "rain",
                                        child_self_closing,
                                        &mut seen_attrs,
                                        &mut scratch,
                                        &mut cfg.rain,
                                    )?;
                                }
                                "windMagnitude" => {
                                    parse_phenomenon_stream(
                                        &mut cursor,
                                        "windMagnitude",
                                        child_self_closing,
                                        &mut seen_attrs,
                                        &mut scratch,
                                        &mut cfg.wind_magnitude,
                                    )?;
                                }
                                "windDirection" => {
                                    parse_phenomenon_stream(
                                        &mut cursor,
                                        "windDirection",
                                        child_self_closing,
                                        &mut seen_attrs,
                                        &mut scratch,
                                        &mut cfg.wind_direction,
                                    )?;
                                }
                                "snowfall" => {
                                    parse_phenomenon_stream(
                                        &mut cursor,
                                        "snowfall",
                                        child_self_closing,
                                        &mut seen_attrs,
                                        &mut scratch,
                                        &mut cfg.snowfall,
                                    )?;
                                }
                                "storm" => {
                                    if !child_self_closing {
                                        cursor.skip_element_body("storm", 2)?;
                                    }
                                    cfg.storm = StormConfig {
                                        density: parse_opt_f32_or_default(
                                            "storm",
                                            "density",
                                            storm_attrs[0],
                                            cfg.storm.density,
                                            &mut scratch,
                                        )?,
                                        threshold: parse_opt_f32_or_default(
                                            "storm",
                                            "threshold",
                                            storm_attrs[1],
                                            cfg.storm.threshold,
                                            &mut scratch,
                                        )?,
                                        timeout: parse_opt_f32_or_default(
                                            "storm",
                                            "timeout",
                                            storm_attrs[2],
                                            cfg.storm.timeout,
                                            &mut scratch,
                                        )?,
                                    };
                                }
                                other => {
                                    return Err(WeatherXmlError::UnexpectedChild {
                                        section: "weather",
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
                return Err(WeatherXmlError::Xml(XmlError::MultipleRootElements));
            }
            return Err(WeatherXmlError::Xml(XmlError::TrailingContent));
        }

        cfg.validate()?;
        Ok(cfg)
    }

    /// Validate all weather ranges and constraints fail-closed.
    pub fn validate(&self) -> Result<(), WeatherXmlError> {
        validate_phenomenon("overcast", &self.overcast, Some((0.0, 1.0)))?;
        validate_phenomenon("fog", &self.fog, Some((0.0, 1.0)))?;
        validate_phenomenon("rain", &self.rain, Some((0.0, 1.0)))?;
        validate_phenomenon("windMagnitude", &self.wind_magnitude, Some((0.0, f32::MAX)))?;
        validate_phenomenon(
            "windDirection",
            &self.wind_direction,
            Some((-std::f32::consts::PI - 0.01, std::f32::consts::PI + 0.01)),
        )?;
        validate_phenomenon("snowfall", &self.snowfall, Some((0.0, 1.0)))?;

        if !self.storm.density.is_finite() || !(0.0..=1.0).contains(&self.storm.density) {
            return Err(WeatherXmlError::Validation {
                section: "storm",
                message: format!("density ({}) must be in 0.0..=1.0", self.storm.density),
            });
        }
        if !self.storm.threshold.is_finite() || !(0.0..=1.0).contains(&self.storm.threshold) {
            return Err(WeatherXmlError::Validation {
                section: "storm",
                message: format!("threshold ({}) must be in 0.0..=1.0", self.storm.threshold),
            });
        }
        if !self.storm.timeout.is_finite() || self.storm.timeout < 0.0 {
            return Err(WeatherXmlError::Validation {
                section: "storm",
                message: format!("timeout ({}) must be finite and >= 0.0", self.storm.timeout),
            });
        }

        Ok(())
    }
}

fn parse_phenomenon_stream<'a>(
    cursor: &mut Cursor<'a>,
    section: &'static str,
    self_closing: bool,
    seen_attrs: &mut Vec<&'a str>,
    scratch: &mut String,
    target: &mut WeatherPhenomenonConfig,
) -> Result<(), WeatherXmlError> {
    if self_closing {
        return Ok(());
    }

    loop {
        cursor.skip_ws();
        let Some(b) = cursor.peek() else {
            return Err(WeatherXmlError::Xml(XmlError::UnexpectedEof));
        };
        if b == b'<' {
            match cursor.peek_at(1) {
                Some(b'/') => {
                    cursor.read_closing_tag_checked(section)?;
                    return Ok(());
                }
                Some(b'!') if cursor.starts_with_bytes(b"<!--") => {
                    cursor.skip_comment_body()?;
                }
                Some(b'!') if cursor.starts_with_bytes(b"<![CDATA[") => {
                    let _ = cursor.read_cdata_slice()?;
                }
                _ => {
                    let mut raw_actual: Option<&'a str> = None;
                    let mut raw_time: Option<&'a str> = None;
                    let mut raw_duration: Option<&'a str> = None;
                    let mut raw_min: Option<&'a str> = None;
                    let mut raw_max: Option<&'a str> = None;
                    let mut raw_end: Option<&'a str> = None;

                    let (child_name, child_self_closing) =
                        cursor.parse_open_tag_with(seen_attrs, |attr, raw| {
                            validate_entities(raw)?;
                            match attr {
                                "actual" => raw_actual = Some(raw),
                                "time" => raw_time = Some(raw),
                                "duration" => raw_duration = Some(raw),
                                "min" => raw_min = Some(raw),
                                "max" => raw_max = Some(raw),
                                "end" => raw_end = Some(raw),
                                _ => {}
                            }
                            Ok(())
                        })?;

                    if !child_self_closing {
                        cursor.skip_element_body(child_name, 3)?;
                    }

                    match child_name {
                        "current" => {
                            target.current = WeatherCurrent {
                                actual: parse_req_f32("current", "actual", raw_actual, scratch)?,
                                time: parse_req_f32("current", "time", raw_time, scratch)?,
                                duration: parse_req_f32(
                                    "current",
                                    "duration",
                                    raw_duration,
                                    scratch,
                                )?,
                            };
                        }
                        "limits" => {
                            target.limits = WeatherRange {
                                min: parse_req_f32("limits", "min", raw_min, scratch)?,
                                max: parse_req_f32("limits", "max", raw_max, scratch)?,
                            };
                        }
                        "timelimits" => {
                            target.timelimits = WeatherRange {
                                min: parse_req_f32("timelimits", "min", raw_min, scratch)?,
                                max: parse_req_f32("timelimits", "max", raw_max, scratch)?,
                            };
                        }
                        "changelimits" => {
                            target.changelimits = WeatherRange {
                                min: parse_req_f32("changelimits", "min", raw_min, scratch)?,
                                max: parse_req_f32("changelimits", "max", raw_max, scratch)?,
                            };
                        }
                        "thresholds" => {
                            target.thresholds = Some(WeatherThresholds {
                                min: parse_req_f32("thresholds", "min", raw_min, scratch)?,
                                max: parse_req_f32("thresholds", "max", raw_max, scratch)?,
                                end: parse_req_f32("thresholds", "end", raw_end, scratch)?,
                            });
                        }
                        other => {
                            return Err(WeatherXmlError::UnexpectedChild {
                                section,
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

fn validate_phenomenon(
    section: &'static str,
    p: &WeatherPhenomenonConfig,
    domain: Option<(f32, f32)>,
) -> Result<(), WeatherXmlError> {
    let check_finite = |name: &'static str, v: f32| -> Result<(), WeatherXmlError> {
        if !v.is_finite() {
            return Err(WeatherXmlError::Validation {
                section,
                message: format!("{name} must be finite"),
            });
        }
        Ok(())
    };

    check_finite("current.actual", p.current.actual)?;
    check_finite("current.time", p.current.time)?;
    check_finite("current.duration", p.current.duration)?;
    check_finite("limits.min", p.limits.min)?;
    check_finite("limits.max", p.limits.max)?;
    check_finite("timelimits.min", p.timelimits.min)?;
    check_finite("timelimits.max", p.timelimits.max)?;
    check_finite("changelimits.min", p.changelimits.min)?;
    check_finite("changelimits.max", p.changelimits.max)?;

    if p.limits.min > p.limits.max {
        return Err(WeatherXmlError::Validation {
            section,
            message: format!("limits.min ({}) exceeds limits.max ({})", p.limits.min, p.limits.max),
        });
    }
    if let Some((dom_min, dom_max)) = domain
        && (p.limits.min < dom_min || p.limits.max > dom_max)
    {
        return Err(WeatherXmlError::Validation {
            section,
            message: format!(
                "limits ({}..={}) exceed valid domain ({dom_min}..={dom_max})",
                p.limits.min, p.limits.max
            ),
        });
    }
    if p.current.actual < p.limits.min || p.current.actual > p.limits.max {
        return Err(WeatherXmlError::Validation {
            section,
            message: format!(
                "current.actual ({}) is outside limits ({}..={})",
                p.current.actual, p.limits.min, p.limits.max
            ),
        });
    }
    if p.current.time < 0.0 || p.current.duration < 0.0 {
        return Err(WeatherXmlError::Validation {
            section,
            message: "current.time and current.duration must be >= 0.0".to_owned(),
        });
    }
    if p.timelimits.min < 0.0 || p.timelimits.min > p.timelimits.max {
        return Err(WeatherXmlError::Validation {
            section,
            message: format!(
                "invalid timelimits ({}..={})",
                p.timelimits.min, p.timelimits.max
            ),
        });
    }
    if p.changelimits.min > p.changelimits.max {
        return Err(WeatherXmlError::Validation {
            section,
            message: format!(
                "invalid changelimits ({}..={})",
                p.changelimits.min, p.changelimits.max
            ),
        });
    }
    if let Some(t) = p.thresholds {
        check_finite("thresholds.min", t.min)?;
        check_finite("thresholds.max", t.max)?;
        check_finite("thresholds.end", t.end)?;
        if t.min < 0.0 || t.max > 1.0 || t.min > t.max || t.end < 0.0 {
            return Err(WeatherXmlError::Validation {
                section,
                message: format!(
                    "invalid thresholds (min={}, max={}, end={})",
                    t.min, t.max, t.end
                ),
            });
        }
    }
    Ok(())
}

fn parse_req_f32(
    element: &'static str,
    attr: &'static str,
    raw: Option<&str>,
    scratch: &mut String,
) -> Result<f32, WeatherXmlError> {
    let raw = raw.ok_or(WeatherXmlError::MissingAttribute { element, attr })?;
    parse_f32_raw(element, attr, raw, scratch)
}

fn parse_opt_f32_or_default(
    element: &'static str,
    attr: &'static str,
    raw: Option<&str>,
    default: f32,
    scratch: &mut String,
) -> Result<f32, WeatherXmlError> {
    match raw {
        Some(r) => parse_f32_raw(element, attr, r, scratch),
        None => Ok(default),
    }
}

fn parse_f32_raw(
    element: &'static str,
    attr: &'static str,
    raw: &str,
    scratch: &mut String,
) -> Result<f32, WeatherXmlError> {
    let s = if raw.as_bytes().contains(&b'&') {
        scratch.clear();
        unescape_entities_into(raw, scratch)?;
        scratch.trim()
    } else {
        raw.trim()
    };
    let val = s
        .parse::<f32>()
        .map_err(|_| WeatherXmlError::InvalidNumber {
            element,
            attr,
            value: s.to_owned(),
        })?;
    if !val.is_finite() {
        return Err(WeatherXmlError::InvalidNumber {
            element,
            attr,
            value: s.to_owned(),
        });
    }
    Ok(val)
}

fn parse_weather_bool(
    element: &'static str,
    attr: &'static str,
    raw: &str,
    scratch: &mut String,
) -> Result<bool, WeatherXmlError> {
    let s = if raw.as_bytes().contains(&b'&') {
        scratch.clear();
        unescape_entities_into(raw, scratch)?;
        scratch.trim()
    } else {
        raw.trim()
    };
    if s == "1" || s.eq_ignore_ascii_case("true") || s.eq_ignore_ascii_case("yes") {
        Ok(true)
    } else if s == "0" || s.eq_ignore_ascii_case("false") || s.eq_ignore_ascii_case("no") {
        Ok(false)
    } else {
        Err(WeatherXmlError::InvalidBool {
            element,
            attr,
            value: s.to_owned(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_partial_weather_with_defaults_and_bool_variants() {
        let xml = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
        <weather reset="yes" enable="false">
            <overcast>
                <current actual="0.6" time="60" duration="180" />
                <limits min="0.1" max="0.9" />
            </overcast>
            <storm density="0.5" threshold="0.8" timeout="30" />
        </weather>"#;

        let cfg = WeatherConfig::parse(xml).unwrap();
        assert!(cfg.reset);
        assert!(!cfg.enable);
        assert_eq!(cfg.overcast.current.actual, 0.6);
        assert_eq!(cfg.overcast.limits.min, 0.1);
        assert_eq!(cfg.overcast.limits.max, 0.9);
        assert_eq!(cfg.fog.current.actual, 0.05);
        assert_eq!(cfg.storm.density, 0.5);
        assert_eq!(cfg.storm.timeout, 30.0);
    }

    #[test]
    fn rejects_invalid_weather_inputs_fail_closed() {
        assert!(matches!(
            WeatherConfig::parse("<notweather/>"),
            Err(WeatherXmlError::WrongRoot { .. })
        ));
        assert!(matches!(
            WeatherConfig::parse("<weather><bogus/></weather>"),
            Err(WeatherXmlError::UnexpectedChild {
                section: "weather",
                ..
            })
        ));
        assert!(matches!(
            WeatherConfig::parse("<weather reset=\"maybe\"/>"),
            Err(WeatherXmlError::InvalidBool { .. })
        ));
        assert!(matches!(
            WeatherConfig::parse(
                "<weather><overcast><current actual=\"1.5\" time=\"0\" duration=\"0\"/></overcast></weather>"
            ),
            Err(WeatherXmlError::Validation {
                section: "overcast",
                ..
            })
        ));
        assert!(matches!(
            WeatherConfig::parse(
                "<weather><rain><limits min=\"0.8\" max=\"0.2\"/></rain></weather>"
            ),
            Err(WeatherXmlError::Validation {
                section: "rain",
                ..
            })
        ));
        assert!(matches!(
            WeatherConfig::parse("<weather><storm density=\"1.2\" threshold=\"0.5\" timeout=\"10\"/></weather>"),
            Err(WeatherXmlError::Validation {
                section: "storm",
                ..
            })
        ));
    }
}
