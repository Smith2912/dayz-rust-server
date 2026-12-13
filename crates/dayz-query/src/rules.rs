//! Unsplit A2S_RULES framing and a bounded DayZ browser-v2 metadata decoder.
//! Rules are byte strings, not necessarily UTF-8. They are never instructions.
use crate::{MAX_DATAGRAM, MAX_STRING};
use serde::Serialize;
use std::fmt;

pub const MAX_RULES: usize = 1024;
/// Maximum browser-v2 rule chunks allowed by `SteamLayerWrap.dll` (64 slots, signed `int8` keys).
pub const MAX_RULES_PAGES: u8 = 64;
pub const FLAG_MOD_LIST_OVERFLOWED: u8 = 0x01;
pub const FLAG_SIGNATURE_LIST_OVERFLOWED: u8 = 0x02;
pub const FLAG_EXPANSION_TERRAIN: u8 = 0x04;
pub const FLAG_DESCRIPTION_OVERFLOWED: u8 = 0x08;
pub const VALID_GLOBAL_FLAGS_MASK: u8 =
    FLAG_MOD_LIST_OVERFLOWED | FLAG_SIGNATURE_LIST_OVERFLOWED | FLAG_EXPANSION_TERRAIN | FLAG_DESCRIPTION_OVERFLOWED;
pub const VALID_DLC_MASK: u16 = 0x0007;
pub const MOD_FLAG_OPTIONAL_DLC: u8 = 0x01;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ErrorKind {
    TooLarge,
    Truncated,
    InvalidHeader,
    SplitUnsupported,
    WrongType(u8),
    TooManyRules,
    UnterminatedField,
    FieldTooLong,
    NulInField,
    TrailingData,
    MissingPages,
    PageMetadata,
    MissingPage(u8),
    ConflictingPage(u8),
    BadEscape,
    UnsupportedVersion(u8),
    UnsupportedFlags(u8),
    UnsupportedDlc(u16),
    UnsupportedIdWidth(u8),
    InvalidUtf8,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Error {
    pub layer: &'static str,
    pub offset: usize,
    pub kind: ErrorKind,
}
impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:?} at {} byte {}", self.kind, self.layer, self.offset)
    }
}
impl std::error::Error for Error {}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Rule {
    pub key: Vec<u8>,
    pub value: Vec<u8>,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Rules {
    pub entries: Vec<Rule>,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Mod {
    pub hash: u32,
    pub flags: u8,
    pub id_width: u8,
    pub workshop_id: u64,
    pub name: String,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DayzMetadata {
    pub version: u8,
    pub flags: u8,
    pub dlc_mask: u16,
    pub dlc_hashes: Vec<u32>,
    pub mods: Vec<Mod>,
    pub signatures: Vec<String>,
    /// Preserve an absent suffix versus an explicitly empty description.
    pub description: Option<String>,
}
struct Cursor<'a> {
    bytes: &'a [u8],
    pos: usize,
    layer: &'static str,
}
impl Cursor<'_> {
    fn error(&self, kind: ErrorKind) -> Error {
        Error {
            layer: self.layer,
            offset: self.pos,
            kind,
        }
    }
    fn take(&mut self, length: usize) -> Result<&[u8], Error> {
        let end = self
            .pos
            .checked_add(length)
            .ok_or_else(|| self.error(ErrorKind::Truncated))?;
        let value = self
            .bytes
            .get(self.pos..end)
            .ok_or_else(|| self.error(ErrorKind::Truncated))?;
        self.pos = end;
        Ok(value)
    }
    fn byte(&mut self) -> Result<u8, Error> {
        Ok(self.take(1)?[0])
    }
    fn u16(&mut self) -> Result<u16, Error> {
        Ok(u16::from_le_bytes(
            self.take(2)?.try_into().expect("two bytes"),
        ))
    }
    fn u32(&mut self) -> Result<u32, Error> {
        Ok(u32::from_le_bytes(
            self.take(4)?.try_into().expect("four bytes"),
        ))
    }
    fn field(&mut self) -> Result<Vec<u8>, Error> {
        let rest = &self.bytes[self.pos..];
        let length = rest[..rest.len().min(MAX_STRING + 1)]
            .iter()
            .position(|b| *b == 0)
            .ok_or_else(|| {
                self.error(if rest.len() > MAX_STRING {
                    ErrorKind::FieldTooLong
                } else {
                    ErrorKind::UnterminatedField
                })
            })?;
        let value = rest[..length].to_vec();
        self.pos += length + 1;
        Ok(value)
    }
    fn short_string(&mut self) -> Result<String, Error> {
        let length = self.byte()? as usize;
        let start = self.pos;
        let value = self.take(length)?;
        std::str::from_utf8(value)
            .map(str::to_owned)
            .map_err(|_| Error {
                layer: self.layer,
                offset: start,
                kind: ErrorKind::InvalidUtf8,
            })
    }
    fn finish(&self) -> Result<(), Error> {
        if self.pos == self.bytes.len() {
            Ok(())
        } else {
            Err(self.error(ErrorKind::TrailingData))
        }
    }
}

pub fn decode_rules(bytes: &[u8]) -> Result<Rules, Error> {
    if bytes.len() > MAX_DATAGRAM {
        return Err(Error {
            layer: "rules",
            offset: 0,
            kind: ErrorKind::TooLarge,
        });
    }
    let mut c = Cursor {
        bytes,
        pos: 0,
        layer: "rules",
    };
    match c.take(4)? {
        b"\xff\xff\xff\xff" => (),
        b"\xfe\xff\xff\xff" => return Err(c.error(ErrorKind::SplitUnsupported)),
        _ => return Err(c.error(ErrorKind::InvalidHeader)),
    }
    let kind = c.byte()?;
    if kind != 0x45 {
        return Err(c.error(ErrorKind::WrongType(kind)));
    }
    let count = c.u16()? as usize;
    if count > MAX_RULES {
        return Err(c.error(ErrorKind::TooManyRules));
    }
    let mut entries = Vec::with_capacity(count);
    for _ in 0..count {
        entries.push(Rule {
            key: c.field()?,
            value: c.field()?,
        });
    }
    c.finish()?;
    Ok(Rules { entries })
}

pub fn encode_rules_into(rules: &Rules, out: &mut Vec<u8>) -> Result<(), Error> {
    if rules.entries.len() > MAX_RULES {
        return Err(Error {
            layer: "rules",
            offset: 0,
            kind: ErrorKind::TooManyRules,
        });
    }
    let est_len = rules
        .entries
        .iter()
        .fold(7usize, |acc, r| {
            acc.saturating_add(r.key.len())
                .saturating_add(r.value.len())
                .saturating_add(2)
        })
        .min(MAX_DATAGRAM);
    out.clear();
    out.reserve(est_len);
    out.extend_from_slice(b"\xff\xff\xff\xffE");
    out.extend_from_slice(&(rules.entries.len() as u16).to_le_bytes());
    for rule in &rules.entries {
        for field in [&rule.key, &rule.value] {
            let kind = if field.len() > MAX_STRING {
                Some(ErrorKind::FieldTooLong)
            } else if field.contains(&0) {
                Some(ErrorKind::NulInField)
            } else {
                None
            };
            if let Some(kind) = kind {
                return Err(Error {
                    layer: "rules",
                    offset: out.len(),
                    kind,
                });
            }
            if out.len() + field.len() + 1 > MAX_DATAGRAM {
                return Err(Error {
                    layer: "rules",
                    offset: out.len(),
                    kind: ErrorKind::TooLarge,
                });
            }
            out.extend_from_slice(field);
            out.push(0);
        }
    }
    Ok(())
}

pub fn encode_rules(rules: &Rules) -> Result<Vec<u8>, Error> {
    let mut out = Vec::new();
    encode_rules_into(rules, &mut out)?;
    Ok(out)
}

/// Initial RULES challenge uses FF FF FF FF; subsequent tokens stay opaque.
pub fn rules_request(challenge: Option<[u8; 4]>) -> [u8; 9] {
    let mut request = [0xff; 9];
    request[4] = 0x56;
    if let Some(challenge) = challenge {
        request[5..].copy_from_slice(&challenge);
    }
    request
}

/// Assemble numbered carrier pages before unescaping, including escapes split
/// across pages. Ordinary outer rules remain available in the Rules value.
pub fn decode_dayz_v2(rules: &Rules) -> Result<DayzMetadata, Error> {
    let page_error = |kind| Error {
        layer: "pages",
        offset: 0,
        kind,
    };
    if rules.entries.len() > MAX_RULES {
        return Err(page_error(ErrorKind::TooManyRules));
    }
    for rule in &rules.entries {
        for field in [&rule.key, &rule.value] {
            if field.len() > MAX_STRING {
                return Err(page_error(ErrorKind::FieldTooLong));
            }
            if field.contains(&0) {
                return Err(page_error(ErrorKind::NulInField));
            }
        }
    }
    let count = rules
        .entries
        .iter()
        .find(|r| r.key.len() == 2 && r.key[0] == 1 && r.key[1] != 0)
        .map(|r| r.key[1])
        .ok_or_else(|| page_error(ErrorKind::MissingPages))?;
    if count > MAX_RULES_PAGES {
        return Err(page_error(ErrorKind::PageMetadata));
    }
    let mut pages: [Option<&[u8]>; MAX_RULES_PAGES as usize] = [None; MAX_RULES_PAGES as usize];
    for rule in &rules.entries {
        if rule.key.len() != 2 {
            continue;
        }
        let index = rule.key[0];
        if index == 0 || index > count || rule.key[1] != count {
            return Err(page_error(ErrorKind::PageMetadata));
        }
        let slot = &mut pages[(index - 1) as usize];
        if let Some(previous) = *slot
            && previous != rule.value.as_slice()
        {
            return Err(page_error(ErrorKind::ConflictingPage(index)));
        }
        *slot = Some(rule.value.as_slice());
    }
    let mut total_encoded_len = 0usize;
    for index in 1..=count {
        let page = pages[(index - 1) as usize]
            .ok_or_else(|| page_error(ErrorKind::MissingPage(index)))?;
        total_encoded_len += page.len();
        if total_encoded_len > MAX_DATAGRAM {
            return Err(page_error(ErrorKind::TooLarge));
        }
    }
    // Single-pass unescaping across ordered page slices, handling escapes split across pages.
    let mut payload = Vec::with_capacity(total_encoded_len);
    let mut pending_escape = false;
    let mut offset = 0usize;
    for page in &pages[..usize::from(count)] {
        let page = page.unwrap();
        for &byte in page {
            if pending_escape {
                let replacement = match byte {
                    1 => 1,
                    2 => 0,
                    3 => 255,
                    _ => {
                        return Err(Error {
                            layer: "pages",
                            offset: offset - 1,
                            kind: ErrorKind::BadEscape,
                        });
                    }
                };
                payload.push(replacement);
                pending_escape = false;
            } else if byte == 1 {
                pending_escape = true;
            } else {
                payload.push(byte);
            }
            offset += 1;
        }
    }
    if pending_escape {
        return Err(Error {
            layer: "pages",
            offset: offset - 1,
            kind: ErrorKind::BadEscape,
        });
    }
    let mut c = Cursor {
        bytes: &payload,
        pos: 0,
        layer: "browser-v2",
    };
    let version = c.byte()?;
    if !(1..=2).contains(&version) {
        return Err(c.error(ErrorKind::UnsupportedVersion(version)));
    }
    let flags = c.byte()?;
    if (flags & !VALID_GLOBAL_FLAGS_MASK) != 0 {
        return Err(c.error(ErrorKind::UnsupportedFlags(flags)));
    }
    let dlc_mask = c.u16()?;
    if (dlc_mask & !VALID_DLC_MASK) != 0 {
        return Err(c.error(ErrorKind::UnsupportedDlc(dlc_mask)));
    }
    let mut dlc_hashes = Vec::new();
    for bit in 0..3 {
        if (dlc_mask & (1 << bit)) != 0 {
            dlc_hashes.push(c.u32()?);
        }
    }
    let mods = if (flags & FLAG_MOD_LIST_OVERFLOWED) == 0 {
        let mod_count = c.byte()? as usize;
        let mut mods = Vec::with_capacity(mod_count);
        for _ in 0..mod_count {
            let hash = c.u32()?;
            let packed = c.byte()?;
            let mod_flags = packed >> 4;
            let id_width = packed & 0x0F;
            if ![1, 4, 8].contains(&id_width) {
                return Err(c.error(ErrorKind::UnsupportedIdWidth(id_width)));
            }
            let mut id = [0; 8];
            id[..id_width as usize].copy_from_slice(c.take(id_width as usize)?);
            let name = c.short_string()?;
            mods.push(Mod {
                hash,
                flags: mod_flags,
                id_width,
                workshop_id: u64::from_le_bytes(id),
                name,
            });
        }
        mods
    } else {
        Vec::new()
    };
    let signatures = if (flags & (FLAG_MOD_LIST_OVERFLOWED | FLAG_SIGNATURE_LIST_OVERFLOWED)) == 0 {
        let count = c.byte()? as usize;
        let mut signatures = Vec::with_capacity(count);
        for _ in 0..count {
            signatures.push(c.short_string()?);
        }
        signatures
    } else {
        Vec::new()
    };
    let description = if version >= 2
        && (flags & FLAG_DESCRIPTION_OVERFLOWED) == 0
        && c.pos < payload.len()
    {
        Some(c.short_string()?)
    } else {
        None
    };
    c.finish()?;
    Ok(DayzMetadata {
        version,
        flags,
        dlc_mask,
        dlc_hashes,
        mods,
        signatures,
        description,
    })
}
