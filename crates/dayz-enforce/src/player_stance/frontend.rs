//! One-pass bounded scanner for the selected original PlayerBase source body.
//! No token Vec, source/member copy, preprocessing, or general expression parser.
use super::*;
use crate::{
    mission_entry::MissionOrigin,
    script_slice::{Domain, Node, Role, Type},
};
use sha2::{Digest, Sha256};
use std::ops::Range;
const PACKAGE_SHA: [u8; 32] = [
    255, 10, 215, 238, 82, 151, 199, 93, 167, 67, 100, 86, 154, 131, 11, 192, 34, 51, 21, 192, 19,
    21, 121, 160, 193, 26, 120, 117, 214, 76, 178, 226,
];
const MEMBER_SHA: [u8; 32] = [
    62, 147, 26, 126, 169, 145, 47, 167, 86, 50, 195, 23, 27, 107, 193, 131, 129, 225, 75, 147, 31,
    235, 146, 149, 32, 21, 98, 158, 135, 62, 3, 46,
];
const MEMBER_INDEX: usize = 2607;
const MEMBER_NAME: &str = "4_World\\Entities\\ManBase\\PlayerBase.c";
const MEMBER_OFFSET: usize = 9935061;
const MEMBER_LEN: usize = 287070;
const ORIGIN: MissionOrigin = MissionOrigin::PackageMember(MEMBER_INDEX);
#[derive(Clone, Copy, PartialEq, Eq)]
enum TokenKind {
    Word,
    Number,
    Symbol,
    Quoted,
    Directive,
}
#[derive(Clone, Copy)]
struct Token {
    start: usize,
    end: usize,
    kind: TokenKind,
}
impl Token {
    const EMPTY: Self = Self {
        start: 0,
        end: 0,
        kind: TokenKind::Symbol,
    };
    fn range(self) -> Range<usize> {
        self.start..self.end
    }
}
struct Scan<'a> {
    bytes: &'a [u8],
    cursor: usize,
    line_start: bool,
    tokens: usize,
    max_tokens: usize,
}
#[derive(Debug, Clone)]
struct Parsed {
    class_header: Range<usize>,
    class_scope: Range<usize>,
    callable: Range<usize>,
    signature: Range<usize>,
    parameters: [Range<usize>; 2],
    operators: [Range<usize>; 3],
    body: Range<usize>,
    nodes: [Range<usize>; 9],
    tokens: usize,
}
fn fail(
    kind: StancePrepareErrorKind,
    span: Range<usize>,
    message: &'static str,
) -> StancePrepareError {
    StancePrepareError {
        kind,
        span: Some(MissionSpan::new(ORIGIN, span)),
        message,
    }
}
fn word_start(b: u8) -> bool {
    b.is_ascii_alphabetic() || b == b'_'
}
fn word_cont(b: u8) -> bool {
    word_start(b) || b.is_ascii_digit()
}
impl<'a> Scan<'a> {
    fn word(&self, t: Token) -> &'a [u8] {
        &self.bytes[t.start..t.end]
    }
    fn token(&mut self, start: usize, kind: TokenKind) -> Result<Token, StancePrepareError> {
        self.tokens = self.tokens.checked_add(1).ok_or_else(|| {
            fail(
                StancePrepareErrorKind::ScanTokens,
                start..self.cursor,
                "token count overflow",
            )
        })?;
        if self.tokens > self.max_tokens {
            return Err(fail(
                StancePrepareErrorKind::ScanTokens,
                start..self.cursor,
                "scan token limit",
            ));
        }
        Ok(Token {
            start,
            end: self.cursor,
            kind,
        })
    }
    fn next(&mut self) -> Result<Option<Token>, StancePrepareError> {
        loop {
            if self.cursor >= self.bytes.len() {
                return Ok(None);
            }
            let start = self.cursor;
            let b = self.bytes[start];
            if b == b'\n' {
                self.cursor += 1;
                self.line_start = true;
                continue;
            }
            if b.is_ascii_whitespace() {
                self.cursor += 1;
                continue;
            }
            if self.bytes[start..].starts_with(b"//") {
                self.cursor += 2;
                while self.cursor < self.bytes.len() && self.bytes[self.cursor] != b'\n' {
                    self.cursor += 1;
                }
                continue;
            }
            if self.bytes[start..].starts_with(b"/*") {
                self.cursor += 2;
                let mut closed = false;
                while self.cursor + 1 < self.bytes.len() {
                    if self.bytes[self.cursor] == b'\n' {
                        self.line_start = true;
                    }
                    if &self.bytes[self.cursor..self.cursor + 2] == b"*/" {
                        self.cursor += 2;
                        closed = true;
                        break;
                    }
                    self.cursor += 1;
                }
                if !closed {
                    return Err(fail(
                        StancePrepareErrorKind::Source,
                        start..self.cursor,
                        "unterminated comment",
                    ));
                }
                continue;
            }
            if b == b'#' && self.line_start {
                self.cursor += 1;
                while self.cursor < self.bytes.len() {
                    if self.bytes[self.cursor] == b'\n' {
                        let prev = if self.cursor > start && self.bytes[self.cursor - 1] == b'\r' {
                            self.cursor.saturating_sub(2)
                        } else {
                            self.cursor.saturating_sub(1)
                        };
                        if self.bytes[prev] != b'\\' {
                            break;
                        }
                    }
                    self.cursor += 1;
                }
                self.line_start = false;
                return self.token(start, TokenKind::Directive).map(Some);
            }
            if b == b'"' || b == b'\'' {
                self.cursor += 1;
                let mut closed = false;
                while self.cursor < self.bytes.len() {
                    if self.bytes[self.cursor] == b'\\' {
                        self.cursor = (self.cursor + 2).min(self.bytes.len());
                    } else if self.bytes[self.cursor] == b {
                        self.cursor += 1;
                        closed = true;
                        break;
                    } else {
                        self.cursor += 1;
                    }
                }
                if !closed {
                    return Err(fail(
                        StancePrepareErrorKind::Source,
                        start..self.cursor,
                        "unterminated quote",
                    ));
                }
                self.line_start = false;
                return self.token(start, TokenKind::Quoted).map(Some);
            }
            if word_start(b) {
                self.cursor += 1;
                while self.cursor < self.bytes.len() && word_cont(self.bytes[self.cursor]) {
                    self.cursor += 1;
                }
                self.line_start = false;
                return self.token(start, TokenKind::Word).map(Some);
            }
            if b.is_ascii_digit() {
                self.cursor += 1;
                while self.cursor < self.bytes.len()
                    && (word_cont(self.bytes[self.cursor]) || self.bytes[self.cursor] == b'.')
                {
                    self.cursor += 1;
                }
                self.line_start = false;
                return self.token(start, TokenKind::Number).map(Some);
            }
            if b.is_ascii_punctuation() {
                self.cursor += 1;
                self.line_start = false;
                return self.token(start, TokenKind::Symbol).map(Some);
            }
            return Err(fail(
                StancePrepareErrorKind::Source,
                start..start + 1,
                "unexpected source byte",
            ));
        }
    }
    fn required(&mut self) -> Result<Token, StancePrepareError> {
        self.next()?.ok_or_else(|| {
            fail(
                StancePrepareErrorKind::Source,
                self.cursor..self.cursor,
                "unexpected source end",
            )
        })
    }
}
fn selected_macro(raw: &[u8]) -> bool {
    raw.split(|b| !word_cont(*b)).any(|w| {
        matches!(
            w,
            b"PlayerBase" | b"ManBase" | b"IsStance" | b"stance" | b"stanceMask" | b"bool" | b"int"
        )
    })
}
fn directive(scan: &Scan<'_>, t: Token, depth: &mut usize) -> Result<(), StancePrepareError> {
    let line = scan
        .word(t)
        .strip_prefix(b"#")
        .unwrap_or(scan.word(t))
        .trim_ascii_start();
    let op = line
        .split(|b| b.is_ascii_whitespace())
        .next()
        .unwrap_or_default();
    if matches!(op, b"define" | b"undef") && selected_macro(line) {
        return Err(fail(
            StancePrepareErrorKind::Unsupported,
            t.range(),
            "directive affects selected binding",
        ));
    }
    match op {
        b"if" | b"ifdef" | b"ifndef" => {
            *depth = depth.checked_add(1).ok_or_else(|| {
                fail(
                    StancePrepareErrorKind::Depth,
                    t.range(),
                    "conditional nesting overflow",
                )
            })?;
            if *depth > 256 {
                return Err(fail(
                    StancePrepareErrorKind::Depth,
                    t.range(),
                    "conditional nesting cap",
                ));
            }
        }
        b"endif" => {
            *depth = depth.checked_sub(1).ok_or_else(|| {
                fail(StancePrepareErrorKind::Source, t.range(), "unmatched endif")
            })?;
        }
        b"else" | b"elif" if *depth == 0 => {
            return Err(fail(
                StancePrepareErrorKind::Source,
                t.range(),
                "unmatched branch",
            ));
        }
        _ => {}
    }
    Ok(())
}
#[derive(Debug)]
struct Selected {
    callable: Range<usize>,
    signature: Range<usize>,
    parameters: [Range<usize>; 2],
    operators: [Range<usize>; 3],
    body: Range<usize>,
    nodes: [Range<usize>; 9],
}
fn selected(
    scan: &mut Scan<'_>,
    first: Token,
    name: Token,
) -> Result<Selected, StancePrepareError> {
    // `bool` is checked by the class member scope before this routine.
    let mut ts = [Token::EMPTY; 25];
    ts[0] = name;
    for token in ts.iter_mut().skip(1) {
        *token = scan.required()?;
        if token.kind == TokenKind::Directive {
            return Err(fail(
                StancePrepareErrorKind::Unsupported,
                token.range(),
                "directive in selected callable",
            ));
        }
    }
    let expected: [&[u8]; 25] = [
        b"IsStance",
        b"(",
        b"int",
        b"stance",
        b",",
        b"int",
        b"stanceMask",
        b")",
        b"{",
        b"return",
        b"(",
        b"(",
        b"1",
        b"<",
        b"<",
        b"stance",
        b")",
        b"&",
        b"stanceMask",
        b")",
        b"!",
        b"=",
        b"0",
        b";",
        b"}",
    ];
    for (t, w) in ts.iter().zip(expected) {
        if scan.word(*t) != w {
            return Err(fail(
                StancePrepareErrorKind::Unsupported,
                t.range(),
                "selected signature/body differs or has unsupported syntax",
            ));
        }
    }
    if ts[13].end != ts[14].start || ts[20].end != ts[21].start {
        return Err(fail(
            StancePrepareErrorKind::Unsupported,
            ts[13].start..ts[21].end,
            "compound operator bytes must be adjacent",
        ));
    }
    let body = ts[8].start..ts[24].end;
    let nodes = [
        body.clone(),
        ts[9].start..ts[23].end,
        ts[10].start..ts[22].end,
        ts[11].start..ts[18].end,
        ts[12].start..ts[15].end,
        ts[12].range(),
        ts[15].range(),
        ts[18].range(),
        ts[22].range(),
    ];
    Ok(Selected {
        callable: first.start..ts[24].end,
        signature: first.start..ts[7].end,
        parameters: [ts[3].range(), ts[6].range()],
        operators: [
            ts[13].start..ts[14].end,
            ts[17].range(),
            ts[20].start..ts[21].end,
        ],
        body,
        nodes,
    })
}
fn scan_member(bytes: &[u8], max_tokens: usize) -> Result<Parsed, StancePrepareError> {
    let mut scan = Scan {
        bytes,
        cursor: 0,
        line_start: true,
        tokens: 0,
        max_tokens,
    };
    let (mut depth, mut conditional) = (0usize, 0usize);
    let (mut in_class, mut classes, mut methods) = (false, 0usize, 0usize);
    let (mut class_start, mut class_header, mut class_scope) = (0usize, 0..0, 0..0);
    let (mut first, mut member_tokens) = (Token::EMPTY, 0usize);
    let mut selected_method: Option<Selected> = None;
    while let Some(t) = scan.next()? {
        if t.kind == TokenKind::Directive {
            directive(&scan, t, &mut conditional)?;
            if in_class && depth == 1 {
                member_tokens = 0;
            }
            continue;
        }
        let w = scan.word(t);
        if depth == 0 && w == b"class" {
            let name = scan.required()?;
            if scan.word(name) == b"PlayerBase" {
                if conditional != 0 || classes != 0 {
                    return Err(fail(
                        StancePrepareErrorKind::Unsupported,
                        t.range(),
                        "conditional or duplicate PlayerBase",
                    ));
                }
                let parent_keyword = scan.required()?;
                let parent = scan.required()?;
                let open = scan.required()?;
                if scan.word(parent_keyword) != b"extends"
                    || scan.word(parent) != b"ManBase"
                    || scan.word(open) != b"{"
                {
                    return Err(fail(
                        StancePrepareErrorKind::Unsupported,
                        t.start..open.end,
                        "selected class header differs",
                    ));
                }
                class_start = t.start;
                class_header = t.start..parent.end;
                classes += 1;
                in_class = true;
                depth = 1;
                member_tokens = 0;
            }
            continue;
        }
        if in_class && depth == 1 && w == b"IsStance" {
            if conditional != 0 || methods != 0 || member_tokens != 1 || scan.word(first) != b"bool"
            {
                return Err(fail(
                    StancePrepareErrorKind::Unsupported,
                    t.range(),
                    "ambiguous or malformed stance method",
                ));
            }
            selected_method = Some(selected(&mut scan, first, t)?);
            methods += 1;
            member_tokens = 0;
            continue;
        }
        if w == b"{" {
            depth = depth.checked_add(1).ok_or_else(|| {
                fail(
                    StancePrepareErrorKind::Depth,
                    t.range(),
                    "scope depth overflow",
                )
            })?;
            if depth > 256 {
                return Err(fail(
                    StancePrepareErrorKind::Depth,
                    t.range(),
                    "scope nesting cap",
                ));
            }
            continue;
        }
        if w == b"}" {
            depth = depth.checked_sub(1).ok_or_else(|| {
                fail(
                    StancePrepareErrorKind::Source,
                    t.range(),
                    "unmatched closing brace",
                )
            })?;
            if in_class && depth == 0 {
                class_scope = class_start..t.end;
                in_class = false;
                member_tokens = 0;
            } else if in_class && depth == 1 {
                member_tokens = 0;
            }
            continue;
        }
        if in_class && depth == 1 {
            if w == b";" {
                member_tokens = 0;
            } else {
                if member_tokens == 0 {
                    first = t;
                }
                member_tokens = member_tokens.checked_add(1).ok_or_else(|| {
                    fail(
                        StancePrepareErrorKind::ScanTokens,
                        t.range(),
                        "member token overflow",
                    )
                })?;
            }
        }
    }
    if depth != 0 || conditional != 0 {
        return Err(fail(
            StancePrepareErrorKind::Source,
            scan.cursor..scan.cursor,
            "unterminated scope or directive",
        ));
    }
    if classes != 1 || methods != 1 {
        return Err(fail(
            StancePrepareErrorKind::Source,
            0..bytes.len(),
            "selected class/method missing",
        ));
    }
    let selected_method = selected_method.ok_or_else(|| {
        fail(
            StancePrepareErrorKind::Source,
            0..bytes.len(),
            "selected method missing",
        )
    })?;
    Ok(Parsed {
        class_header,
        class_scope,
        callable: selected_method.callable,
        signature: selected_method.signature,
        parameters: selected_method.parameters,
        operators: selected_method.operators,
        body: selected_method.body,
        nodes: selected_method.nodes,
        tokens: scan.tokens,
    })
}
fn prepare_window<'s>(
    source: &'s SharedPinnedPackage,
    member: MissionMemberIdentity,
    raw: &[u8],
    limits: StancePrepareLimits,
) -> Result<PlayerStanceProgram<'s>, StancePrepareError> {
    let limits = limits.bounded();
    for (v, k) in [
        (limits.max_nodes, StancePrepareErrorKind::Nodes),
        (limits.max_depth, StancePrepareErrorKind::Depth),
        (limits.max_memory_bytes, StancePrepareErrorKind::Memory),
        (limits.max_scan_bytes, StancePrepareErrorKind::ScanBytes),
        (limits.max_scan_tokens, StancePrepareErrorKind::ScanTokens),
        (
            limits.max_scan_memory_bytes,
            StancePrepareErrorKind::ScanMemory,
        ),
    ] {
        if v == 0 {
            return Err(fail(k, 0..0, "zero preparation limit"));
        }
    }
    if limits.max_nodes < 9 {
        return Err(fail(
            StancePrepareErrorKind::Nodes,
            0..0,
            "nine source nodes required",
        ));
    }
    if limits.max_depth < 6 {
        return Err(fail(
            StancePrepareErrorKind::Depth,
            0..0,
            "six source depths required",
        ));
    }
    if raw.len() > limits.max_scan_bytes {
        return Err(fail(
            StancePrepareErrorKind::ScanBytes,
            0..raw.len(),
            "source window scan byte limit",
        ));
    }
    // All scanner state, selected token scratch and SHA-256 state are fixed stack
    // values; no tokenizer Vec or other scan heap allocation exists. This explicit
    // logical cap includes both fixed token/expected-word arrays, parsed/output
    // ranges and a fixed allowance for lexical iterator/scalar scratch. It
    // excludes the input package and physical Rust stack/allocator/RSS.
    let scan_memory = size_of::<Scan<'_>>()
        .checked_add(size_of::<Parsed>())
        .and_then(|n| n.checked_add(size_of::<Selected>()))
        .and_then(|n| n.checked_add(size_of::<Option<Selected>>()))
        .and_then(|n| n.checked_add(size_of::<[Token; 25]>()))
        .and_then(|n| n.checked_add(size_of::<[&[u8]; 25]>()))
        .and_then(|n| n.checked_add(size_of::<[Range<usize>; 9]>()))
        .and_then(|n| n.checked_add(size_of::<[Range<usize>; 12]>()))
        .and_then(|n| n.checked_add(size_of::<Sha256>()))
        .and_then(|n| n.checked_add(8 * size_of::<Token>()))
        .ok_or_else(|| {
            fail(
                StancePrepareErrorKind::ScanMemory,
                0..0,
                "scan scratch overflow",
            )
        })?;
    if scan_memory > limits.max_scan_memory_bytes {
        return Err(fail(
            StancePrepareErrorKind::ScanMemory,
            0..0,
            "fixed scan scratch limit",
        ));
    }
    if <[u8; 32]>::from(Sha256::digest(raw)) != MEMBER_SHA {
        return Err(fail(
            StancePrepareErrorKind::Identity,
            0..raw.len(),
            "member digest differs",
        ));
    }
    let parsed = scan_member(raw, limits.max_scan_tokens)?;
    let fixed = size_of::<PlayerStanceProgram<'_>>();
    let minimum = fixed
        .checked_add(9 * size_of::<Node>())
        .and_then(|n| n.checked_add(size_of::<[usize; 8]>()))
        .ok_or_else(|| fail(StancePrepareErrorKind::Memory, 0..0, "IR byte overflow"))?;
    if minimum > limits.max_memory_bytes {
        return Err(fail(
            StancePrepareErrorKind::Memory,
            parsed.body.clone(),
            "IR memory limit",
        ));
    }
    let (mut nodes, mut edges) = (Vec::new(), Vec::new());
    nodes.try_reserve_exact(9).map_err(|_| {
        fail(
            StancePrepareErrorKind::Allocation,
            parsed.body.clone(),
            "node allocation",
        )
    })?;
    edges.try_reserve_exact(8).map_err(|_| {
        fail(
            StancePrepareErrorKind::Allocation,
            parsed.body.clone(),
            "edge allocation",
        )
    })?;
    let charged = fixed
        .checked_add(
            nodes
                .capacity()
                .checked_mul(size_of::<Node>())
                .ok_or_else(|| {
                    fail(
                        StancePrepareErrorKind::Memory,
                        parsed.body.clone(),
                        "node capacity overflow",
                    )
                })?,
        )
        .and_then(|n| n.checked_add(edges.capacity().checked_mul(size_of::<usize>())?))
        .ok_or_else(|| {
            fail(
                StancePrepareErrorKind::Memory,
                parsed.body.clone(),
                "IR capacity overflow",
            )
        })?;
    if charged > limits.max_memory_bytes {
        return Err(fail(
            StancePrepareErrorKind::Memory,
            parsed.body.clone(),
            "actual IR capacity limit",
        ));
    }
    edges.extend_from_slice(&[1, 2, 3, 8, 4, 7, 5, 6]);
    let roles = [
        Role::Block,
        Role::Return,
        Role::StanceNotEqual,
        Role::StanceBitAnd,
        Role::StanceShift,
        Role::DecimalI32(1),
        Role::Argument(0),
        Role::Argument(1),
        Role::DecimalI32(0),
    ];
    let child_ranges = [0..1, 1..2, 2..4, 4..6, 6..8, 8..8, 8..8, 8..8, 8..8];
    for (i, role) in roles.into_iter().enumerate() {
        nodes.push(Node {
            role,
            span: parsed.nodes[i].clone(),
            children: child_ranges[i].clone(),
            ty: if i == 0 {
                Type::Unit
            } else if i <= 2 {
                Type::Bool
            } else {
                Type::I32
            },
        });
    }
    Ok(PlayerStanceProgram {
        source,
        core: Program {
            nodes,
            edges,
            depth: 6,
            charged,
            domain: Domain::Stance,
            locals: 0,
            span: parsed.body.clone(),
        },
        member,
        class_header: MissionSpan::new(ORIGIN, parsed.class_header),
        class_scope: MissionSpan::new(ORIGIN, parsed.class_scope),
        callable: MissionSpan::new(ORIGIN, parsed.callable),
        signature: MissionSpan::new(ORIGIN, parsed.signature),
        parameters: parsed.parameters.map(|span| MissionSpan::new(ORIGIN, span)),
        operators: parsed.operators.map(|span| MissionSpan::new(ORIGIN, span)),
        body: MissionSpan::new(ORIGIN, parsed.body),
        scan_tokens: parsed.tokens,
        scan_bytes: raw.len(),
        scan_memory_bytes: scan_memory,
    })
}
fn valid_member_metadata(e: &dayz_pbo::Entry, raw_len: usize) -> bool {
    e.name == MEMBER_NAME
        && e.file_offset == MEMBER_OFFSET
        && e.stored_size == MEMBER_LEN as u32
        && e.original_size == 0
        && e.method == 0
        && e.reserved == 0
        && e.timestamp == 1_791_553_671
        && raw_len == MEMBER_LEN
}
pub(super) fn prepare(
    source: &SharedPinnedPackage,
    limits: StancePrepareLimits,
) -> Result<PlayerStanceProgram<'_>, StancePrepareError> {
    if source.actual_sha256() != PACKAGE_SHA {
        return Err(fail(
            StancePrepareErrorKind::Identity,
            0..0,
            "package digest differs",
        ));
    }
    let package = source.package();
    let e = package
        .archive()
        .entries
        .get(MEMBER_INDEX)
        .ok_or_else(|| fail(StancePrepareErrorKind::Identity, 0..0, "member missing"))?;
    let raw = package
        .stored_member_at(MEMBER_INDEX)
        .map_err(|_| fail(StancePrepareErrorKind::Identity, 0..0, "member unavailable"))?;
    if !package.archive().checksum_verified
        || package.bytes_len() != 14_366_572
        || !valid_member_metadata(e, raw.len())
    {
        return Err(fail(
            StancePrepareErrorKind::Identity,
            0..raw.len(),
            "member metadata differs",
        ));
    }
    let member = MissionMemberIdentity {
        index: MEMBER_INDEX,
        name: MEMBER_NAME,
        package_span: MEMBER_OFFSET..MEMBER_OFFSET + MEMBER_LEN,
        sha256: MEMBER_SHA,
    };
    prepare_window(source, member, raw, limits)
}

#[cfg(test)]
mod tests {
    use super::*;
    const SOURCE: &str = "class PlayerBase extends ManBase { bool IsStance(int stance, int stanceMask) { return ((1 << stance) & stanceMask) != 0; } void Other() { IsStance(0,0); } }";
    fn scan(s: &str) -> Result<Parsed, StancePrepareError> {
        scan_member(s.as_bytes(), 300000)
    }
    #[test]
    fn selected_scope_grammar_and_directive_mutations_reject() {
        let parsed = scan(SOURCE).unwrap();
        assert_eq!(parsed.nodes.len(), 9);
        assert_eq!(parsed.body.end, parsed.callable.end);
        for (a, b) in [
            ("extends ManBase", "extends Other"),
            ("int stance,", "bool stance,"),
            ("<< stance", "< < stance"),
            ("& stanceMask", "&& stanceMask"),
            ("!= 0", "! = 0"),
            ("stanceMask) !=", "other) !="),
            ("!= 0;", "!= 0; ignored();"),
            ("bool IsStance", "void IsStance"),
            ("class PlayerBase", "#ifdef X\nclass PlayerBase"),
            (
                "class PlayerBase",
                "#define IsStance Other\nclass PlayerBase",
            ),
        ] {
            assert!(
                scan(&SOURCE.replace(a, b)).is_err(),
                "accepted mutation {a} -> {b}"
            );
        }
        assert!(scan(&format!("{SOURCE} {SOURCE}")).is_err());
        assert!(scan(&SOURCE.replace("void Other()", "bool IsStance(int stance, int stanceMask) { return ((1 << stance) & stanceMask) != 0; } void Other()" )).is_err());
    }
    #[test]
    fn scanner_token_budget_and_unrelated_quoted_braces() {
        let s = SOURCE.replace("void Other()", "string x = \"}} {{ //\"; void Other()");
        let n = scan(&s).unwrap().tokens;
        assert!(scan_member(s.as_bytes(), n).is_ok());
        assert_eq!(
            scan_member(s.as_bytes(), n - 1).unwrap_err().kind,
            StancePrepareErrorKind::ScanTokens
        );
    }
}

#[cfg(test)]
mod identity_tests {
    use super::*;
    #[test]
    #[ignore = "requires original DAYZ_C33_SCRIPTS_PBO"]
    fn changed_original_member_is_rejected_before_parsing() {
        let bytes = std::fs::read(std::env::var_os("DAYZ_C33_SCRIPTS_PBO").unwrap()).unwrap();
        let shared = SharedPinnedPackage::from_bytes(bytes, &[PACKAGE_SHA]).unwrap();
        let raw = shared.package().stored_member_at(MEMBER_INDEX).unwrap();
        let original = &shared.package().archive().entries[MEMBER_INDEX];
        assert!(valid_member_metadata(original, raw.len()));
        for mutation in 0..8 {
            let mut e = dayz_pbo::Entry {
                name: original.name.clone(),
                method: original.method,
                original_size: original.original_size,
                reserved: original.reserved,
                timestamp: original.timestamp,
                stored_size: original.stored_size,
                file_offset: original.file_offset,
            };
            match mutation {
                0 => e.name.push('x'),
                1 => e.file_offset += 1,
                2 => e.stored_size += 1,
                3 => e.original_size = 1,
                4 => e.method = 1,
                5 => e.reserved = 1,
                6 => e.timestamp += 1,
                _ => {}
            }
            let len = if mutation == 7 {
                raw.len() - 1
            } else {
                raw.len()
            };
            assert!(!valid_member_metadata(&e, len));
        }
        let mut changed = raw.to_vec();
        changed[126180] ^= 1;
        let m = MissionMemberIdentity {
            index: MEMBER_INDEX,
            name: MEMBER_NAME,
            package_span: MEMBER_OFFSET..MEMBER_OFFSET + MEMBER_LEN,
            sha256: MEMBER_SHA,
        };
        assert_eq!(
            prepare_window(&shared, m, &changed, StancePrepareLimits::default())
                .unwrap_err()
                .kind,
            StancePrepareErrorKind::Identity
        );
    }
}
