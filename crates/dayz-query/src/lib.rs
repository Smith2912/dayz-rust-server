//! Bounded Source A2S_INFO wire codec, checked against captured DayZ replies.
//!
//! Query metadata is separate from DayZ game transport and Steam authentication.
//! The shared socket classifier issues challenges. The host owns the listener.
use serde::Serialize;
use std::fmt;

pub mod probe;
pub mod responder;
pub mod rules;

pub const MAX_DATAGRAM: usize = 65_507;
pub const MAX_STRING: usize = 4096;
pub const INFO_REQUEST: &[u8; 25] = b"\xff\xff\xff\xffTSource Engine Query\0";
const KNOWN_EXTRA_FLAGS: u8 = 0xf1;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ErrorKind {
    Truncated,
    InvalidHeader,
    SplitPacketUnsupported,
    UnsupportedType(u8),
    UnsupportedAppLayout(u16),
    UnterminatedString,
    StringTooLong,
    InvalidUtf8,
    NulInString,
    InvalidBoolean(u8),
    UnknownExtraFlags(u8),
    TrailingData,
    DatagramTooLarge,
    InvalidRequest,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Error {
    pub offset: usize,
    pub kind: ErrorKind,
}
impl fmt::Display for Error {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(out, "{:?} at datagram byte {}", self.kind, self.offset)
    }
}
impl std::error::Error for Error {}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Info {
    pub protocol: u8,
    pub name: String,
    pub map: String,
    pub folder: String,
    pub game: String,
    /// The wire's 16-bit value; do not substitute the optional full game ID.
    pub app_id: u16,
    pub players: u8,
    pub max_players: u8,
    pub bots: u8,
    pub server_type: u8,
    pub environment: u8,
    pub password_protected: bool,
    /// The advertised query secure flag, not proof of effective BattlEye state.
    pub secure: bool,
    pub version: String,
    /// None means the EDF byte was absent; Some(default()) preserves EDF zero.
    pub extra: Option<Extra>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Extra {
    pub game_port: Option<u16>,
    pub steam_id: Option<u64>,
    pub spectator: Option<Spectator>,
    pub keywords: Option<String>,
    pub game_id: Option<u64>,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Spectator {
    pub port: u16,
    pub name: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "type", content = "data", rename_all = "snake_case")]
pub enum Reply {
    Challenge([u8; 4]),
    Info(Box<Info>),
}

struct Reader<'a> {
    data: &'a [u8],
    offset: usize,
}
impl Reader<'_> {
    fn error(&self, kind: ErrorKind) -> Error {
        Error {
            offset: self.offset,
            kind,
        }
    }
    fn take(&mut self, count: usize) -> Result<&[u8], Error> {
        let end = self
            .offset
            .checked_add(count)
            .ok_or_else(|| self.error(ErrorKind::Truncated))?;
        let bytes = self
            .data
            .get(self.offset..end)
            .ok_or_else(|| self.error(ErrorKind::Truncated))?;
        self.offset = end;
        Ok(bytes)
    }
    fn byte(&mut self) -> Result<u8, Error> {
        Ok(self.take(1)?[0])
    }
    fn u16(&mut self) -> Result<u16, Error> {
        let bytes = self.take(2)?;
        Ok(u16::from_le_bytes([bytes[0], bytes[1]]))
    }
    fn u64(&mut self) -> Result<u64, Error> {
        let bytes = self.take(8)?;
        Ok(u64::from_le_bytes(
            bytes.try_into().expect("exactly eight bytes"),
        ))
    }
    fn boolean(&mut self) -> Result<bool, Error> {
        match self.byte()? {
            0 => Ok(false),
            1 => Ok(true),
            value => Err(Error {
                offset: self.offset - 1,
                kind: ErrorKind::InvalidBoolean(value),
            }),
        }
    }
    fn string(&mut self) -> Result<String, Error> {
        let rest = &self.data[self.offset..];
        let searchable = &rest[..rest.len().min(MAX_STRING + 1)];
        let length = searchable
            .iter()
            .position(|&byte| byte == 0)
            .ok_or_else(|| {
                self.error(if rest.len() > MAX_STRING {
                    ErrorKind::StringTooLong
                } else {
                    ErrorKind::UnterminatedString
                })
            })?;
        let value = std::str::from_utf8(&rest[..length])
            .map_err(|_| self.error(ErrorKind::InvalidUtf8))?
            .to_owned();
        self.offset += length + 1;
        Ok(value)
    }
    fn finish(&self) -> Result<(), Error> {
        if self.offset == self.data.len() {
            Ok(())
        } else {
            Err(self.error(ErrorKind::TrailingData))
        }
    }
}

/// Decode one complete, unsplit datagram. Unknown layouts fail explicitly.
pub fn decode_reply(data: &[u8]) -> Result<Reply, Error> {
    if data.len() > MAX_DATAGRAM {
        return Err(Error {
            offset: 0,
            kind: ErrorKind::DatagramTooLarge,
        });
    }
    let mut r = Reader { data, offset: 0 };
    match r.take(4)? {
        b"\xff\xff\xff\xff" => (),
        b"\xfe\xff\xff\xff" => {
            return Err(Error {
                offset: 0,
                kind: ErrorKind::SplitPacketUnsupported,
            });
        }
        _ => {
            return Err(Error {
                offset: 0,
                kind: ErrorKind::InvalidHeader,
            });
        }
    }
    let reply = match r.byte()? {
        0x41 => Reply::Challenge(r.take(4)?.try_into().expect("exactly four bytes")),
        0x49 => {
            let protocol = r.byte()?;
            let name = r.string()?;
            let map = r.string()?;
            let folder = r.string()?;
            let game = r.string()?;
            let app_id = r.u16()?;
            // The Ship inserts additional fields before version. That variant
            // is outside the measured DayZ contract and must not misparse.
            if app_id == 2400 {
                return Err(r.error(ErrorKind::UnsupportedAppLayout(app_id)));
            }
            let players = r.byte()?;
            let max_players = r.byte()?;
            let bots = r.byte()?;
            let server_type = r.byte()?;
            let environment = r.byte()?;
            let password_protected = r.boolean()?;
            let secure = r.boolean()?;
            let version = r.string()?;
            let extra = if r.offset == data.len() {
                None
            } else {
                let flags = r.byte()?;
                if flags & !KNOWN_EXTRA_FLAGS != 0 {
                    return Err(r.error(ErrorKind::UnknownExtraFlags(flags)));
                }
                Some(Extra {
                    game_port: if flags & 0x80 != 0 {
                        Some(r.u16()?)
                    } else {
                        None
                    },
                    steam_id: if flags & 0x10 != 0 {
                        Some(r.u64()?)
                    } else {
                        None
                    },
                    spectator: if flags & 0x40 != 0 {
                        Some(Spectator {
                            port: r.u16()?,
                            name: r.string()?,
                        })
                    } else {
                        None
                    },
                    keywords: if flags & 0x20 != 0 {
                        Some(r.string()?)
                    } else {
                        None
                    },
                    game_id: if flags & 0x01 != 0 {
                        Some(r.u64()?)
                    } else {
                        None
                    },
                })
            };
            Reply::Info(Box::new(Info {
                protocol,
                name,
                map,
                folder,
                game,
                app_id,
                players,
                max_players,
                bots,
                server_type,
                environment,
                password_protected,
                secure,
                version,
                extra,
            }))
        }
        kind => {
            return Err(Error {
                offset: 4,
                kind: ErrorKind::UnsupportedType(kind),
            });
        }
    };
    r.finish()?;
    Ok(reply)
}

fn write_string(out: &mut Vec<u8>, value: &str) -> Result<(), Error> {
    let kind = if value.len() > MAX_STRING {
        Some(ErrorKind::StringTooLong)
    } else if value.as_bytes().contains(&0) {
        Some(ErrorKind::NulInString)
    } else {
        None
    };
    if let Some(kind) = kind {
        return Err(Error {
            offset: out.len(),
            kind,
        });
    }
    out.extend_from_slice(value.as_bytes());
    out.push(0);
    Ok(())
}

fn reply_encoded_len(reply: &Reply) -> usize {
    match reply {
        Reply::Challenge(_) => 9,
        Reply::Info(info) => {
            let mut len = 4 + 2
                + info.name.len() + 1
                + info.map.len() + 1
                + info.folder.len() + 1
                + info.game.len() + 1
                + 2
                + 7
                + info.version.len() + 1;
            if let Some(extra) = &info.extra {
                len += 1;
                if extra.game_port.is_some() {
                    len += 2;
                }
                if extra.steam_id.is_some() {
                    len += 8;
                }
                if let Some(spectator) = &extra.spectator {
                    len += 2 + spectator.name.len() + 1;
                }
                if let Some(keywords) = &extra.keywords {
                    len += keywords.len() + 1;
                }
                if extra.game_id.is_some() {
                    len += 8;
                }
            }
            len
        }
    }
}

/// Encode metadata into a reusable caller-owned buffer without redundant reallocations.
pub fn encode_reply_into(reply: &Reply, out: &mut Vec<u8>) -> Result<(), Error> {
    out.clear();
    let est = reply_encoded_len(reply).min(MAX_DATAGRAM + 1);
    out.reserve(est);
    out.extend_from_slice(&[0xff; 4]);
    match reply {
        Reply::Challenge(challenge) => {
            out.push(0x41);
            out.extend_from_slice(challenge);
        }
        Reply::Info(info) => {
            if info.app_id == 2400 {
                return Err(Error {
                    offset: 0,
                    kind: ErrorKind::UnsupportedAppLayout(info.app_id),
                });
            }
            out.extend_from_slice(&[0x49, info.protocol]);
            for value in [&info.name, &info.map, &info.folder, &info.game] {
                write_string(out, value)?;
            }
            out.extend_from_slice(&info.app_id.to_le_bytes());
            out.extend_from_slice(&[
                info.players,
                info.max_players,
                info.bots,
                info.server_type,
                info.environment,
                u8::from(info.password_protected),
                u8::from(info.secure),
            ]);
            write_string(out, &info.version)?;
            if let Some(extra) = &info.extra {
                let flags = if extra.game_port.is_some() { 0x80 } else { 0 }
                    | if extra.steam_id.is_some() { 0x10 } else { 0 }
                    | if extra.spectator.is_some() { 0x40 } else { 0 }
                    | if extra.keywords.is_some() { 0x20 } else { 0 }
                    | if extra.game_id.is_some() { 0x01 } else { 0 };
                out.push(flags);
                if let Some(port) = extra.game_port {
                    out.extend_from_slice(&port.to_le_bytes());
                }
                if let Some(id) = extra.steam_id {
                    out.extend_from_slice(&id.to_le_bytes());
                }
                if let Some(spectator) = &extra.spectator {
                    out.extend_from_slice(&spectator.port.to_le_bytes());
                    write_string(out, &spectator.name)?;
                }
                if let Some(keywords) = &extra.keywords {
                    write_string(out, keywords)?;
                }
                if let Some(id) = extra.game_id {
                    out.extend_from_slice(&id.to_le_bytes());
                }
            }
        }
    }
    if out.len() > MAX_DATAGRAM {
        return Err(Error {
            offset: out.len(),
            kind: ErrorKind::DatagramTooLarge,
        });
    }
    Ok(())
}

/// Encode metadata only. This does not host a query or game service.
pub fn encode_reply(reply: &Reply) -> Result<Vec<u8>, Error> {
    let mut out = Vec::new();
    encode_reply_into(reply, &mut out)?;
    Ok(out)
}

/// The query challenge is opaque public-query data, not a Steam auth ticket.
pub fn info_request(challenge: Option<[u8; 4]>) -> Vec<u8> {
    let mut request = Vec::with_capacity(if challenge.is_some() { 29 } else { 25 });
    request.extend_from_slice(INFO_REQUEST);
    if let Some(challenge) = challenge {
        request.extend_from_slice(&challenge);
    }
    request
}
pub fn decode_info_request(data: &[u8]) -> Result<Option<[u8; 4]>, Error> {
    if !data.starts_with(INFO_REQUEST) {
        return Err(Error {
            offset: 0,
            kind: ErrorKind::InvalidRequest,
        });
    }
    match data.len() {
        25 => Ok(None),
        29 => Ok(Some(data[25..29].try_into().expect("exactly four bytes"))),
        _ => Err(Error {
            offset: 25,
            kind: ErrorKind::InvalidRequest,
        }),
    }
}
