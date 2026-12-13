//! Bounded pure-Rust XML DOM parser for DayZ mission configuration files.

use std::fmt;

pub(crate) const MAX_XML_BYTES: usize = 16 * 1024 * 1024;
pub(crate) const MAX_XML_DEPTH: usize = 64;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum XmlError {
    InputTooLarge,
    EmptyDocument,
    UnexpectedEof,
    MaxDepthExceeded,
    MalformedDeclaration,
    MalformedComment,
    MalformedTag,
    MalformedAttribute,
    DuplicateAttribute(String),
    MismatchedClosingTag { expected: String, found: String },
    UnexpectedClosingTag(String),
    TrailingContent,
    MultipleRootElements,
    UnknownEntity(String),
}

impl fmt::Display for XmlError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InputTooLarge => f.write_str("XML input exceeds maximum size"),
            Self::EmptyDocument => f.write_str("XML document contains no root element"),
            Self::UnexpectedEof => f.write_str("unexpected end of XML input"),
            Self::MaxDepthExceeded => f.write_str("XML nesting exceeds maximum depth"),
            Self::MalformedDeclaration => f.write_str("malformed XML declaration"),
            Self::MalformedComment => f.write_str("unterminated XML comment"),
            Self::MalformedTag => f.write_str("malformed XML tag"),
            Self::MalformedAttribute => f.write_str("malformed XML attribute"),
            Self::DuplicateAttribute(name) => write!(f, "duplicate XML attribute '{name}'"),
            Self::MismatchedClosingTag { expected, found } => {
                write!(f, "mismatched closing tag: expected </{expected}>, found </{found}>")
            }
            Self::UnexpectedClosingTag(tag) => write!(f, "unexpected closing tag </{tag}>"),
            Self::TrailingContent => f.write_str("unexpected content after root element"),
            Self::MultipleRootElements => f.write_str("multiple root XML elements"),
            Self::UnknownEntity(ent) => write!(f, "unsupported XML entity '&{ent};'"),
        }
    }
}

impl std::error::Error for XmlError {}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct XmlNode {
    pub name: String,
    pub attributes: Vec<(String, String)>,
    pub children: Vec<XmlNode>,
    pub text: String,
}

impl XmlNode {
    pub fn attr(&self, key: &str) -> Option<&str> {
        self.attributes
            .iter()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v.as_str())
    }

    pub fn child(&self, name: &str) -> Option<&XmlNode> {
        self.children.iter().find(|c| c.name == name)
    }

    pub fn children_named<'a>(&'a self, name: &'a str) -> impl Iterator<Item = &'a XmlNode> {
        self.children.iter().filter(move |c| c.name == name)
    }

    pub fn trimmed_text(&self) -> &str {
        self.text.trim()
    }
}

const NAME_CHAR_LUT: [bool; 256] = {
    let mut lut = [false; 256];
    let mut i = 0usize;
    while i < 256 {
        let b = i as u8;
        lut[i] = b.is_ascii_alphanumeric() || b == b'_' || b == b'-' || b == b':' || b == b'.';
        i += 1;
    }
    lut
};

const WS_LUT: [bool; 256] = {
    let mut lut = [false; 256];
    lut[b' ' as usize] = true;
    lut[b'\t' as usize] = true;
    lut[b'\n' as usize] = true;
    lut[b'\r' as usize] = true;
    lut[0x0C] = true; // ASCII form feed matched by u8::is_ascii_whitespace
    lut
};

pub(crate) enum LeafText<'a> {
    Borrowed(&'a str),
    Scratch,
}

pub(crate) struct Cursor<'a> {
    pub(crate) src: &'a str,
    pub(crate) bytes: &'a [u8],
    pub(crate) pos: usize,
}

impl<'a> Cursor<'a> {
    pub(crate) fn new(src: &'a str) -> Self {
        Self {
            src,
            bytes: src.as_bytes(),
            pos: 0,
        }
    }

    #[inline]
    pub(crate) fn is_eof(&self) -> bool {
        self.pos >= self.bytes.len()
    }

    #[inline]
    pub(crate) fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }

    #[inline]
    pub(crate) fn peek_at(&self, offset: usize) -> Option<u8> {
        self.bytes.get(self.pos + offset).copied()
    }

    #[inline]
    pub(crate) fn rest_bytes(&self) -> &'a [u8] {
        &self.bytes[self.pos..]
    }

    #[inline]
    pub(crate) fn starts_with_bytes(&self, pat: &[u8]) -> bool {
        self.rest_bytes().starts_with(pat)
    }

    #[inline]
    pub(crate) fn find_bytes(&self, pat: &[u8]) -> Option<usize> {
        if pat.is_empty() {
            return Some(0);
        }
        let haystack = self.rest_bytes();
        let first = pat[0];
        let mut idx = 0usize;
        while let Some(rel) = haystack[idx..].iter().position(|&b| b == first) {
            let start = idx + rel;
            if haystack[start..].starts_with(pat) {
                return Some(start);
            }
            idx = start + 1;
        }
        None
    }

    #[inline]
    pub(crate) fn skip_ws(&mut self) {
        let bytes = self.bytes;
        let len = bytes.len();
        let mut p = self.pos;
        while p < len && WS_LUT[bytes[p] as usize] {
            p += 1;
        }
        self.pos = p;
    }

    pub(crate) fn skip_misc(&mut self) -> Result<(), XmlError> {
        loop {
            self.skip_ws();
            if self.starts_with_bytes(b"<!--") {
                self.pos += 4;
                if let Some(end) = self.find_bytes(b"-->") {
                    self.pos += end + 3;
                } else {
                    return Err(XmlError::MalformedComment);
                }
            } else if self.starts_with_bytes(b"<?") {
                self.pos += 2;
                if let Some(end) = self.find_bytes(b"?>") {
                    self.pos += end + 2;
                } else {
                    return Err(XmlError::MalformedDeclaration);
                }
            } else {
                break;
            }
        }
        Ok(())
    }

    #[inline]
    pub(crate) fn read_name(&mut self) -> Result<&'a str, XmlError> {
        let bytes = self.bytes;
        let len = bytes.len();
        let start = self.pos;
        let mut p = start;
        while p < len && NAME_CHAR_LUT[bytes[p] as usize] {
            p += 1;
        }
        if p == start {
            return Err(XmlError::MalformedTag);
        }
        self.pos = p;
        Ok(&self.src[start..p])
    }

    /// Reads a quoted attribute value in a single pass, returning `(raw_slice, has_ampersand)`.
    #[inline]
    pub(crate) fn read_attr_value_raw_checked(&mut self) -> Result<(&'a str, bool), XmlError> {
        let bytes = self.bytes;
        let quote = *bytes.get(self.pos).ok_or(XmlError::UnexpectedEof)?;
        if quote != b'"' && quote != b'\'' {
            return Err(XmlError::MalformedAttribute);
        }
        let start = self.pos + 1;
        let len = bytes.len();
        let mut p = start;
        let mut has_amp = false;
        while p < len {
            let b = bytes[p];
            if b == quote {
                self.pos = p + 1;
                return Ok((&self.src[start..p], has_amp));
            }
            if b == b'<' {
                self.pos = start;
                return Err(XmlError::MalformedAttribute);
            }
            if b == b'&' {
                has_amp = true;
            }
            p += 1;
        }
        self.pos = start;
        Err(XmlError::UnexpectedEof)
    }

    fn read_attr_value(&mut self) -> Result<String, XmlError> {
        let (raw, has_amp) = self.read_attr_value_raw_checked()?;
        if !has_amp {
            Ok(raw.to_owned())
        } else {
            unescape_entities(raw)
        }
    }

    #[inline]
    pub(crate) fn scan_text_until_tag(&mut self) -> &'a str {
        let start = self.pos;
        let rest = &self.bytes[start..];
        let len = rest.iter().position(|&b| b == b'<').unwrap_or(rest.len());
        self.pos = start + len;
        &self.src[start..self.pos]
    }

    pub(crate) fn skip_comment_body(&mut self) -> Result<(), XmlError> {
        self.pos += 4;
        if let Some(end) = self.find_bytes(b"-->") {
            self.pos += end + 3;
            Ok(())
        } else {
            Err(XmlError::MalformedComment)
        }
    }

    pub(crate) fn read_cdata_slice(&mut self) -> Result<&'a str, XmlError> {
        self.pos += 9;
        if let Some(end) = self.find_bytes(b"]]>") {
            let slice = &self.src[self.pos..self.pos + end];
            self.pos += end + 3;
            Ok(slice)
        } else {
            Err(XmlError::UnexpectedEof)
        }
    }

    #[inline]
    pub(crate) fn read_closing_tag_checked(&mut self, expected: &str) -> Result<(), XmlError> {
        self.pos += 2;
        let close_name = self.read_name()?;
        self.skip_ws();
        if self.peek() != Some(b'>') {
            return Err(XmlError::MalformedTag);
        }
        self.pos += 1;
        if close_name != expected {
            return Err(XmlError::MismatchedClosingTag {
                expected: expected.to_owned(),
                found: close_name.to_owned(),
            });
        }
        Ok(())
    }

    /// Parse `<tag attr1="v1" ...>` after `<` has been confirmed, returning `(name, self_closing)`
    /// and invoking `on_attr(attr_name, raw_attr_value, has_amp)` after checking duplicate attributes.
    #[inline]
    pub(crate) fn parse_open_tag_with_amp<F>(
        &mut self,
        seen_attrs: &mut Vec<&'a str>,
        mut on_attr: F,
    ) -> Result<(&'a str, bool), XmlError>
    where
        F: FnMut(&'a str, &'a str, bool) -> Result<(), XmlError>,
    {
        if self.peek() != Some(b'<')
            || matches!(self.peek_at(1), Some(b'/' | b'!' | b'?'))
        {
            return Err(XmlError::MalformedTag);
        }
        self.pos += 1;
        let name = self.read_name()?;
        // Fast path for zero-attribute tags like `<nominal>` or `<flags/>`.
        match self.peek() {
            Some(b'>') => {
                self.pos += 1;
                return Ok((name, false));
            }
            Some(b'/') if self.peek_at(1) == Some(b'>') => {
                self.pos += 2;
                return Ok((name, true));
            }
            _ => {}
        }

        seen_attrs.clear();

        loop {
            let before_ws = self.pos;
            self.skip_ws();
            let Some(next) = self.peek() else {
                return Err(XmlError::UnexpectedEof);
            };
            if next == b'/' && self.peek_at(1) == Some(b'>') {
                self.pos += 2;
                return Ok((name, true));
            }
            if next == b'>' {
                self.pos += 1;
                return Ok((name, false));
            }
            if self.pos == before_ws {
                return Err(XmlError::MalformedAttribute);
            }
            let attr_name = self.read_name().map_err(|_| XmlError::MalformedAttribute)?;
            self.skip_ws();
            if self.peek() != Some(b'=') {
                return Err(XmlError::MalformedAttribute);
            }
            self.pos += 1;
            self.skip_ws();
            let (raw_val, has_amp) = self.read_attr_value_raw_checked()?;
            if !seen_attrs.is_empty() && seen_attrs.contains(&attr_name) {
                return Err(XmlError::DuplicateAttribute(attr_name.to_owned()));
            }
            seen_attrs.push(attr_name);
            on_attr(attr_name, raw_val, has_amp)?;
        }
    }

    /// Parse `<tag attr1="v1" ...>` after `<` has been confirmed, returning `(name, self_closing)`
    /// and invoking `on_attr(attr_name, raw_attr_value)` after checking duplicate attributes.
    #[inline]
    pub(crate) fn parse_open_tag_with<F>(
        &mut self,
        seen_attrs: &mut Vec<&'a str>,
        mut on_attr: F,
    ) -> Result<(&'a str, bool), XmlError>
    where
        F: FnMut(&'a str, &'a str) -> Result<(), XmlError>,
    {
        self.parse_open_tag_with_amp(seen_attrs, |attr, raw, _| on_attr(attr, raw))
    }

    pub(crate) fn skip_element_body(&mut self, name: &str, depth: usize) -> Result<(), XmlError> {
        if depth > MAX_XML_DEPTH {
            return Err(XmlError::MaxDepthExceeded);
        }
        let mut attr_scratch = Vec::new();
        loop {
            let Some(b) = self.peek() else {
                return Err(XmlError::UnexpectedEof);
            };
            if b == b'<' {
                match self.peek_at(1) {
                    Some(b'/') => {
                        self.read_closing_tag_checked(name)?;
                        return Ok(());
                    }
                    Some(b'!') if self.starts_with_bytes(b"<!--") => {
                        self.skip_comment_body()?;
                    }
                    Some(b'!') if self.starts_with_bytes(b"<![CDATA[") => {
                        let _ = self.read_cdata_slice()?;
                    }
                    _ => {
                        if depth + 1 > MAX_XML_DEPTH {
                            return Err(XmlError::MaxDepthExceeded);
                        }
                        let (child_name, self_closing) =
                            self.parse_open_tag_with_amp(&mut attr_scratch, |_, raw, has_amp| {
                                if has_amp {
                                    validate_entities(raw)
                                } else {
                                    Ok(())
                                }
                            })?;
                        if !self_closing {
                            self.skip_element_body(child_name, depth + 1)?;
                        }
                    }
                }
            } else {
                let raw = self.scan_text_until_tag();
                validate_entities(raw)?;
            }
        }
    }

    /// Zero-copy fast path for simple leaf elements (`<tag>text</tag>`) without nested nodes/comments.
    /// Falls back to [`Self::read_leaf_text_into`] for complex content or entity unescaping.
    #[inline]
    pub(crate) fn read_leaf_text_fast(
        &mut self,
        expected_tag: &str,
        depth: usize,
        out: &mut String,
    ) -> Result<LeafText<'a>, XmlError> {
        let bytes = self.bytes;
        let len = bytes.len();
        let start = self.pos;
        let mut p = start;
        let mut has_amp = false;
        while p < len {
            let b = bytes[p];
            if b == b'<' {
                if bytes.get(p + 1) == Some(&b'/') {
                    let raw = &self.src[start..p];
                    self.pos = p;
                    // Validate closing tag directly.
                    let tag_bytes = expected_tag.as_bytes();
                    let after_slash = p + 2;
                    let after_tag = after_slash + tag_bytes.len();
                    if bytes.get(after_slash..after_tag) == Some(tag_bytes)
                        && bytes.get(after_tag) == Some(&b'>')
                    {
                        self.pos = after_tag + 1;
                    } else {
                        self.read_closing_tag_checked(expected_tag)?;
                    }
                    if !has_amp {
                        return Ok(LeafText::Borrowed(raw));
                    }
                    out.clear();
                    unescape_entities_into(raw, out)?;
                    return Ok(LeafText::Scratch);
                }
                // Nested element, comment, or CDATA: fall back to full reader from `start`.
                self.pos = start;
                out.clear();
                self.read_leaf_text_into(expected_tag, depth, out)?;
                return Ok(LeafText::Scratch);
            }
            if b == b'&' {
                has_amp = true;
            }
            p += 1;
        }
        Err(XmlError::UnexpectedEof)
    }

    pub(crate) fn read_leaf_text_into(
        &mut self,
        expected_tag: &str,
        depth: usize,
        out: &mut String,
    ) -> Result<(), XmlError> {
        let mut seen = Vec::new();
        loop {
            let Some(b) = self.peek() else {
                return Err(XmlError::UnexpectedEof);
            };
            if b == b'<' {
                match self.peek_at(1) {
                    Some(b'/') => {
                        self.read_closing_tag_checked(expected_tag)?;
                        return Ok(());
                    }
                    Some(b'!') if self.starts_with_bytes(b"<!--") => {
                        self.skip_comment_body()?;
                    }
                    Some(b'!') if self.starts_with_bytes(b"<![CDATA[") => {
                        out.push_str(self.read_cdata_slice()?);
                    }
                    _ => {
                        if depth + 1 > MAX_XML_DEPTH {
                            return Err(XmlError::MaxDepthExceeded);
                        }
                        let (child, self_closing) =
                            self.parse_open_tag_with_amp(&mut seen, |_, raw, has_amp| {
                                if has_amp {
                                    validate_entities(raw)
                                } else {
                                    Ok(())
                                }
                            })?;
                        if !self_closing {
                            self.skip_element_body(child, depth + 1)?;
                        }
                    }
                }
            } else {
                let raw = self.scan_text_until_tag();
                unescape_entities_into(raw, out)?;
            }
        }
    }

    fn parse_element(&mut self, depth: usize) -> Result<XmlNode, XmlError> {
        if depth > MAX_XML_DEPTH {
            return Err(XmlError::MaxDepthExceeded);
        }
        if self.peek() != Some(b'<')
            || matches!(self.peek_at(1), Some(b'/' | b'!' | b'?'))
        {
            return Err(XmlError::MalformedTag);
        }
        self.pos += 1;
        let name = self.read_name()?.to_owned();
        let mut attributes = Vec::new();
        let self_closing;

        loop {
            let before_ws = self.pos;
            self.skip_ws();
            let Some(next) = self.peek() else {
                return Err(XmlError::UnexpectedEof);
            };
            if next == b'/' && self.peek_at(1) == Some(b'>') {
                self.pos += 2;
                self_closing = true;
                break;
            }
            if next == b'>' {
                self.pos += 1;
                self_closing = false;
                break;
            }
            if self.pos == before_ws {
                return Err(XmlError::MalformedAttribute);
            }
            let attr_name = self.read_name().map_err(|_| XmlError::MalformedAttribute)?.to_owned();
            self.skip_ws();
            if self.peek() != Some(b'=') {
                return Err(XmlError::MalformedAttribute);
            }
            self.pos += 1;
            self.skip_ws();
            let attr_val = self.read_attr_value()?;
            if attributes.iter().any(|(k, _)| k == &attr_name) {
                return Err(XmlError::DuplicateAttribute(attr_name));
            }
            attributes.push((attr_name, attr_val));
        }

        let mut children = Vec::new();
        let mut text = String::new();
        if self_closing {
            return Ok(XmlNode {
                name,
                attributes,
                children,
                text,
            });
        }

        loop {
            let Some(b) = self.peek() else {
                return Err(XmlError::UnexpectedEof);
            };
            if b == b'<' {
                match self.peek_at(1) {
                    Some(b'/') => {
                        self.read_closing_tag_checked(&name)?;
                        break;
                    }
                    Some(b'!') if self.starts_with_bytes(b"<!--") => {
                        self.skip_comment_body()?;
                    }
                    Some(b'!') if self.starts_with_bytes(b"<![CDATA[") => {
                        let cdata = self.read_cdata_slice()?;
                        text.push_str(cdata);
                    }
                    _ => {
                        children.push(self.parse_element(depth + 1)?);
                    }
                }
            } else {
                let raw = self.scan_text_until_tag();
                unescape_entities_into(raw, &mut text)?;
            }
        }

        Ok(XmlNode {
            name,
            attributes,
            children,
            text,
        })
    }
}

#[inline]
pub(crate) fn validate_entities(raw: &str) -> Result<(), XmlError> {
    if !raw.as_bytes().contains(&b'&') {
        return Ok(());
    }
    let mut rest = raw;
    while let Some(amp) = rest.find('&') {
        let after_amp = &rest[amp + 1..];
        let semi = after_amp
            .find(';')
            .ok_or_else(|| XmlError::UnknownEntity(after_amp.to_owned()))?;
        let entity = &after_amp[..semi];
        let _ = decode_entity_char(entity)?;
        rest = &after_amp[semi + 1..];
    }
    Ok(())
}

#[inline]
pub(crate) fn unescape_entities(raw: &str) -> Result<String, XmlError> {
    if !raw.as_bytes().contains(&b'&') {
        return Ok(raw.to_owned());
    }
    let mut out = String::with_capacity(raw.len());
    unescape_entities_into(raw, &mut out)?;
    Ok(out)
}

#[inline]
pub(crate) fn unescape_entities_into(raw: &str, out: &mut String) -> Result<(), XmlError> {
    if !raw.as_bytes().contains(&b'&') {
        out.push_str(raw);
        return Ok(());
    }
    let mut rest = raw;
    while let Some(amp) = rest.find('&') {
        out.push_str(&rest[..amp]);
        let after_amp = &rest[amp + 1..];
        let semi = after_amp
            .find(';')
            .ok_or_else(|| XmlError::UnknownEntity(after_amp.to_owned()))?;
        let entity = &after_amp[..semi];
        out.push(decode_entity_char(entity)?);
        rest = &after_amp[semi + 1..];
    }
    out.push_str(rest);
    Ok(())
}

#[inline]
fn decode_entity_char(entity: &str) -> Result<char, XmlError> {
    match entity {
        "amp" => Ok('&'),
        "lt" => Ok('<'),
        "gt" => Ok('>'),
        "quot" => Ok('"'),
        "apos" => Ok('\''),
        _ if entity.starts_with("#x") || entity.starts_with("#X") => {
            let code = u32::from_str_radix(&entity[2..], 16)
                .map_err(|_| XmlError::UnknownEntity(entity.to_owned()))?;
            char::from_u32(code).ok_or_else(|| XmlError::UnknownEntity(entity.to_owned()))
        }
        _ if entity.starts_with('#') => {
            let code = entity[1..]
                .parse::<u32>()
                .map_err(|_| XmlError::UnknownEntity(entity.to_owned()))?;
            char::from_u32(code).ok_or_else(|| XmlError::UnknownEntity(entity.to_owned()))
        }
        _ => Err(XmlError::UnknownEntity(entity.to_owned())),
    }
}

/// Parse an XML string into a single root [`XmlNode`].
pub fn parse_xml(input: &str) -> Result<XmlNode, XmlError> {
    if input.len() > MAX_XML_BYTES {
        return Err(XmlError::InputTooLarge);
    }
    let trimmed_bom = input.strip_prefix('\u{feff}').unwrap_or(input);
    let mut cursor = Cursor::new(trimmed_bom);
    cursor.skip_misc()?;
    if cursor.is_eof() {
        return Err(XmlError::EmptyDocument);
    }
    if cursor.starts_with_bytes(b"</") {
        cursor.pos += 2;
        let name = cursor.read_name().unwrap_or("").to_owned();
        return Err(XmlError::UnexpectedClosingTag(name));
    }
    let root = cursor.parse_element(0)?;
    cursor.skip_misc()?;
    if !cursor.is_eof() {
        if cursor.peek() == Some(b'<') && cursor.peek_at(1) != Some(b'/') {
            return Err(XmlError::MultipleRootElements);
        }
        return Err(XmlError::TrailingContent);
    }
    Ok(root)
}
