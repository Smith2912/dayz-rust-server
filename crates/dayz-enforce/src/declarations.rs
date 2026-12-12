//! Bounded declaration surfaces, not an Enforce compiler, type checker or VM.
//!
//! Sources borrow their actual Package member. The package digest supplied to
//! `MemberSource::from_package` is **caller-asserted provenance**: this module
//! neither authenticates it nor recomputes it. The member digest is computed from
//! the borrowed bytes. Native-data callers must hash and pin the original file.
use crate::{ErrorKind, Kind, Token, tokenize};
use dayz_pbo::Package;
use sha2::{Digest, Sha256};
use std::ops::Range;

pub mod signatures;

#[derive(Debug)]
pub struct MemberSource<'a> {
    bytes: &'a [u8],
    name: &'a str,
    directory_index: usize,
    package_sha256: [u8; 32],
    member_sha256: [u8; 32],
}

impl<'a> MemberSource<'a> {
    /// The supplied package digest is caller-asserted, not verified here.
    /// Member bytes/name are borrowed from the same immutable Package directory.
    pub fn from_package(
        package: &'a Package,
        directory_index: usize,
        package_sha256: [u8; 32],
    ) -> Result<Self, dayz_pbo::Error> {
        let bytes = package.stored_member_at(directory_index)?;
        Ok(Self {
            bytes,
            name: &package.archive().entries[directory_index].name,
            directory_index,
            package_sha256,
            member_sha256: Sha256::digest(bytes).into(),
        })
    }

    pub fn bytes(&self) -> &'a [u8] {
        self.bytes
    }
    pub fn name(&self) -> &'a str {
        self.name
    }
    pub fn directory_index(&self) -> usize {
        self.directory_index
    }
    /// Caller-asserted provenance, not an authenticated package identity.
    pub fn package_sha256(&self) -> &[u8; 32] {
        &self.package_sha256
    }
    pub fn member_sha256(&self) -> &[u8; 32] {
        &self.member_sha256
    }
    pub fn len(&self) -> usize {
        self.bytes.len()
    }
    pub fn is_empty(&self) -> bool {
        self.bytes.is_empty()
    }
}

/// Engineering ceilings, not recovered native limits. Tokens include trivia.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limits {
    pub max_bytes: usize,
    pub max_tokens: usize,
    pub max_nodes: usize,
    pub max_depth: usize,
    pub max_diagnostics: usize,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            max_bytes: 1_048_576,
            max_tokens: 300_000,
            max_nodes: 65_536,
            max_depth: 128,
            max_diagnostics: 64,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ParseStatus {
    ParsedSurface,
    NeedsPreprocessing,
    UnsupportedSyntax,
    LexicalError,
    MalformedDelimiters,
    LimitExceeded,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LimitKind {
    Bytes,
    Tokens,
    Nodes,
    Depth,
    Diagnostics,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DiagnosticReason {
    Limit(LimitKind),
    PreprocessingRequired,
    Lexical(ErrorKind),
    Unsupported,
    Malformed,
}

/// A member-relative half-open span into the report's identified source.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Diagnostic {
    pub span: Range<usize>,
    pub reason: DiagnosticReason,
    pub message: &'static str,
}

#[derive(Debug)]
pub struct DeclarationReport<'a> {
    source: MemberSource<'a>,
    status: ParseStatus,
    declarations: Vec<Declaration>,
    diagnostics: Vec<Diagnostic>,
}

impl<'a> DeclarationReport<'a> {
    pub fn source(&self) -> &MemberSource<'a> {
        &self.source
    }
    pub fn status(&self) -> ParseStatus {
        self.status
    }
    pub fn declarations(&self) -> &[Declaration] {
        &self.declarations
    }
    pub fn diagnostics(&self) -> &[Diagnostic] {
        &self.diagnostics
    }
    /// Only the bounded surface was recognized; bodies/values remain opaque.
    pub fn is_success(&self) -> bool {
        self.status == ParseStatus::ParsedSurface
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Declaration {
    Class(Class),
    Enum(Enum),
    Constant(Constant),
}

impl Declaration {
    pub fn full(&self) -> &Range<usize> {
        match self {
            Self::Class(c) => &c.full,
            Self::Enum(e) => &e.full,
            Self::Constant(c) => &c.full,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BaseSpelling {
    Colon,
    Extends,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Base {
    pub spelling: BaseSpelling,
    pub name: Range<usize>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Class {
    pub name: Range<usize>,
    pub generic_parameters: Vec<Range<usize>>,
    pub base: Option<Base>,
    pub body: Range<usize>,
    pub members: Vec<ClassMember>,
    pub full: Range<usize>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClassMember {
    Field(Field),
    Method(Method),
}

impl ClassMember {
    pub fn full(&self) -> &Range<usize> {
        match self {
            Self::Field(f) => &f.full,
            Self::Method(m) => &m.full,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Field {
    pub type_name: Range<usize>,
    pub name: Range<usize>,
    pub full: Range<usize>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Parameter {
    pub type_name: Range<usize>,
    pub name: Range<usize>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Method {
    pub is_override: bool,
    pub return_type: Range<usize>,
    pub name: Range<usize>,
    pub parameters: Vec<Parameter>,
    pub body: Range<usize>,
    pub full: Range<usize>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EnumEntry {
    pub name: Range<usize>,
    pub initializer: Option<Range<usize>>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Enum {
    pub name: Range<usize>,
    pub entries: Vec<EnumEntry>,
    pub full: Range<usize>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Constant {
    pub type_name: Range<usize>,
    pub name: Range<usize>,
    pub value: Range<usize>,
    pub full: Range<usize>,
}

type Parsed<T> = Result<T, Diagnostic>;

fn status(reason: &DiagnosticReason) -> ParseStatus {
    match reason {
        DiagnosticReason::Limit(_) => ParseStatus::LimitExceeded,
        DiagnosticReason::PreprocessingRequired => ParseStatus::NeedsPreprocessing,
        DiagnosticReason::Lexical(_) => ParseStatus::LexicalError,
        DiagnosticReason::Unsupported => ParseStatus::UnsupportedSyntax,
        DiagnosticReason::Malformed => ParseStatus::MalformedDelimiters,
    }
}

fn failed(
    source: MemberSource<'_>,
    limits: Limits,
    diagnostic: Diagnostic,
) -> DeclarationReport<'_> {
    DeclarationReport {
        source,
        status: status(&diagnostic.reason),
        declarations: Vec::new(),
        diagnostics: if limits.max_diagnostics == 0 {
            Vec::new()
        } else {
            vec![diagnostic]
        },
    }
}

/// Order: zero/byte budgets, lexer, whole-member directives, token budget, parser.
/// The unchanged lexer allocates tokens before token-budget rejection; the byte
/// ceiling bounds that allocation. No preprocessing or active-branch guess occurs.
pub fn parse_declarations(source: MemberSource<'_>, limits: Limits) -> DeclarationReport<'_> {
    for (kind, limit) in [
        (LimitKind::Bytes, limits.max_bytes),
        (LimitKind::Tokens, limits.max_tokens),
        (LimitKind::Nodes, limits.max_nodes),
        (LimitKind::Depth, limits.max_depth),
        (LimitKind::Diagnostics, limits.max_diagnostics),
    ] {
        if limit == 0 {
            return failed(
                source,
                limits,
                Diagnostic {
                    span: 0..0,
                    reason: DiagnosticReason::Limit(kind),
                    message: "zero budget",
                },
            );
        }
    }
    if source.len() > limits.max_bytes {
        let span = limits.max_bytes..source.len();
        return failed(
            source,
            limits,
            Diagnostic {
                span,
                reason: DiagnosticReason::Limit(LimitKind::Bytes),
                message: "member byte budget exceeded",
            },
        );
    }
    let mut tokens = match tokenize(source.bytes()) {
        Ok(tokens) => tokens,
        Err(error) => {
            let end = (error.offset + 1).min(source.len());
            return failed(
                source,
                limits,
                Diagnostic {
                    span: error.offset..end,
                    reason: DiagnosticReason::Lexical(error.kind),
                    message: "existing tokenizer rejected source",
                },
            );
        }
    };
    if let Some(token) = tokens.iter().find(|t| t.kind == Kind::Directive) {
        let span = token.span.clone();
        return failed(
            source,
            limits,
            Diagnostic {
                span,
                reason: DiagnosticReason::PreprocessingRequired,
                message: "whole member requires preprocessing",
            },
        );
    }
    if tokens.len() > limits.max_tokens {
        let span = tokens[limits.max_tokens].span.clone();
        return failed(
            source,
            limits,
            Diagnostic {
                span,
                reason: DiagnosticReason::Limit(LimitKind::Tokens),
                message: "token budget including trivia exceeded",
            },
        );
    }
    // Reuse the token buffer; no detached source text or second token allocation.
    tokens.retain(|t| {
        !matches!(
            t.kind,
            Kind::Bom | Kind::Space | Kind::Newline | Kind::LineComment | Kind::BlockComment
        )
    });
    let result = Parser {
        bytes: source.bytes(),
        tokens,
        cursor: 0,
        limits,
        nodes: 0,
        depth: 0,
    }
    .parse();
    match result {
        Ok(declarations) => DeclarationReport {
            source,
            status: ParseStatus::ParsedSurface,
            declarations,
            diagnostics: Vec::new(),
        },
        Err(diagnostic) => failed(source, limits, diagnostic),
    }
}

struct Parser<'a> {
    bytes: &'a [u8],
    tokens: Vec<Token>,
    cursor: usize,
    limits: Limits,
    nodes: usize,
    depth: usize,
}

impl Parser<'_> {
    fn span(&self) -> Range<usize> {
        self.tokens
            .get(self.cursor)
            .map_or(self.bytes.len()..self.bytes.len(), |t| t.span.clone())
    }
    fn at(&self, text: &[u8]) -> bool {
        self.tokens
            .get(self.cursor)
            .is_some_and(|t| &self.bytes[t.span.clone()] == text)
    }
    fn bump(&mut self) -> Range<usize> {
        let span = self.span();
        self.cursor += 1;
        span
    }
    fn diagnostic(&self, reason: DiagnosticReason, message: &'static str) -> Diagnostic {
        Diagnostic {
            span: self.span(),
            reason,
            message,
        }
    }
    fn unsupported(&self, message: &'static str) -> Diagnostic {
        self.diagnostic(DiagnosticReason::Unsupported, message)
    }
    fn malformed(&self, message: &'static str) -> Diagnostic {
        self.diagnostic(DiagnosticReason::Malformed, message)
    }
    fn is_closer(&self) -> bool {
        self.at(b")") || self.at(b"]") || self.at(b"}")
    }
    fn expect(&mut self, text: &[u8]) -> Parsed<Range<usize>> {
        if self.at(text) {
            return Ok(self.bump());
        }
        if self.cursor == self.tokens.len() || self.is_closer() {
            Err(self.malformed("missing or mismatched delimiter"))
        } else {
            Err(self.unsupported("unsupported declaration syntax"))
        }
    }
    fn identifier(&mut self) -> Parsed<Range<usize>> {
        let Some(token) = self.tokens.get(self.cursor) else {
            return Err(self.malformed("truncated declaration"));
        };
        let text = &self.bytes[token.span.clone()];
        if token.kind != Kind::Identifier
            || matches!(
                text,
                b"class"
                    | b"enum"
                    | b"const"
                    | b"extends"
                    | b"override"
                    | b"typedef"
                    | b"modded"
                    | b"proto"
                    | b"native"
                    | b"external"
                    | b"volatile"
                    | b"owned"
                    | b"private"
                    | b"protected"
                    | b"public"
                    | b"static"
                    | b"ref"
                    | b"autoptr"
                    | b"out"
                    | b"inout"
            )
        {
            return Err(if self.is_closer() {
                self.malformed("unexpected closing delimiter")
            } else {
                self.unsupported(
                    "expected a simple identifier; modifiers and complex types unsupported",
                )
            });
        }
        Ok(self.bump())
    }
    /// Every declaration, member, parameter, generic name, base and enum entry
    /// consumes one node, before allocation/push. Ranges themselves are not nodes.
    fn node(&mut self) -> Parsed<()> {
        if self.nodes == self.limits.max_nodes {
            return Err(self.diagnostic(
                DiagnosticReason::Limit(LimitKind::Nodes),
                "AST node budget exceeded",
            ));
        }
        self.nodes += 1;
        Ok(())
    }
    fn enter(&mut self) -> Parsed<()> {
        if self.depth == self.limits.max_depth {
            return Err(self.diagnostic(
                DiagnosticReason::Limit(LimitKind::Depth),
                "delimiter/header depth exceeded",
            ));
        }
        self.depth += 1;
        Ok(())
    }
    fn optional_semicolon(&mut self, end: usize) -> usize {
        if self.at(b";") { self.bump().end } else { end }
    }
    fn parse(mut self) -> Parsed<Vec<Declaration>> {
        let mut declarations = Vec::new();
        while self.cursor < self.tokens.len() {
            self.node()?;
            let declaration = if self.at(b"class") {
                Declaration::Class(self.class()?)
            } else if self.at(b"enum") {
                Declaration::Enum(self.enumeration()?)
            } else if self.at(b"const") {
                Declaration::Constant(self.constant()?)
            } else if self.is_closer() {
                return Err(self.malformed("unmatched closing delimiter"));
            } else {
                return Err(
                    self.unsupported("only class, enum and const declarations are supported")
                );
            };
            declarations.push(declaration);
        }
        Ok(declarations)
    }
    fn class(&mut self) -> Parsed<Class> {
        let start = self.expect(b"class")?.start;
        let name = self.identifier()?;
        let mut generic_parameters = Vec::new();
        if self.at(b"<") {
            self.enter()?;
            self.bump();
            loop {
                self.expect(b"Class")?;
                self.node()?;
                generic_parameters.push(self.identifier()?);
                if self.at(b">") {
                    self.bump();
                    break;
                }
                self.expect(b",")?;
            }
            self.depth -= 1;
        }
        let base = if self.at(b":") || self.at(b"extends") {
            self.node()?;
            let spelling = if self.at(b":") {
                BaseSpelling::Colon
            } else {
                BaseSpelling::Extends
            };
            self.bump();
            Some(Base {
                spelling,
                name: self.identifier()?,
            })
        } else {
            None
        };
        self.enter()?;
        let body_start = self.expect(b"{")?.start;
        let mut members = Vec::new();
        while !self.at(b"}") {
            if self.cursor == self.tokens.len() {
                return Err(self.malformed("unclosed class body"));
            }
            self.node()?;
            members.push(self.member()?);
        }
        let body_end = self.expect(b"}")?.end;
        self.depth -= 1;
        let end = self.optional_semicolon(body_end);
        Ok(Class {
            name,
            generic_parameters,
            base,
            body: body_start..body_end,
            members,
            full: start..end,
        })
    }
    fn member(&mut self) -> Parsed<ClassMember> {
        let start = self.span().start;
        let is_override = self.at(b"override");
        if is_override {
            self.bump();
        }
        let type_name = self.identifier()?;
        let name = self.identifier()?;
        if self.at(b";") && !is_override {
            let end = self.bump().end;
            return Ok(ClassMember::Field(Field {
                type_name,
                name,
                full: start..end,
            }));
        }
        self.enter()?;
        self.expect(b"(")?;
        let mut parameters = Vec::new();
        if !self.at(b")") {
            loop {
                self.node()?;
                let type_name = self.identifier()?;
                let name = self.identifier()?;
                parameters.push(Parameter { type_name, name });
                if self.at(b")") {
                    break;
                }
                self.expect(b",")?;
                if self.at(b")") {
                    return Err(self.unsupported("trailing parameter commas are unsupported"));
                }
            }
        }
        self.expect(b")")?;
        self.depth -= 1;
        if !self.at(b"{") {
            return Err(if self.is_closer() || self.cursor == self.tokens.len() {
                self.malformed("missing method body")
            } else {
                self.unsupported("only methods with opaque braced bodies are supported")
            });
        }
        let body = self.body()?;
        let end = body.end;
        Ok(ClassMember::Method(Method {
            is_override,
            return_type: type_name,
            name,
            parameters,
            body,
            full: start..end,
        }))
    }
    fn enumeration(&mut self) -> Parsed<Enum> {
        let start = self.expect(b"enum")?.start;
        let name = self.identifier()?;
        self.enter()?;
        self.expect(b"{")?;
        let mut entries = Vec::new();
        while !self.at(b"}") {
            self.node()?;
            let name = self.identifier()?;
            let initializer = if self.at(b"=") {
                self.bump();
                Some(self.initializer(true)?)
            } else {
                None
            };
            entries.push(EnumEntry { name, initializer });
            if self.at(b"}") {
                break;
            }
            self.expect(b",")?;
        }
        let end = self.expect(b"}")?.end;
        self.depth -= 1;
        let end = self.optional_semicolon(end);
        Ok(Enum {
            name,
            entries,
            full: start..end,
        })
    }
    fn constant(&mut self) -> Parsed<Constant> {
        let start = self.expect(b"const")?.start;
        let type_name = self.identifier()?;
        let name = self.identifier()?;
        self.expect(b"=")?;
        let value = self.initializer(false)?;
        let end = self.expect(b";")?.end;
        Ok(Constant {
            type_name,
            name,
            value,
            full: start..end,
        })
    }
    fn push_delimiter(&self, stack: &mut Vec<u8>, closer: u8) -> Parsed<()> {
        if stack.len() >= self.limits.max_depth - self.depth {
            return Err(self.diagnostic(
                DiagnosticReason::Limit(LimitKind::Depth),
                "opaque delimiter depth exceeded",
            ));
        }
        stack.push(closer);
        Ok(())
    }
    fn opener(&self) -> Option<u8> {
        if self.at(b"(") {
            Some(b')')
        } else if self.at(b"[") {
            Some(b']')
        } else if self.at(b"{") {
            Some(b'}')
        } else {
            None
        }
    }
    /// Braces and all nested (), [] and {} are checked without parsing statements.
    fn body(&mut self) -> Parsed<Range<usize>> {
        let start = self.span().start;
        let mut stack = Vec::new();
        self.push_delimiter(&mut stack, b'}')?;
        self.expect(b"{")?;
        while self.cursor < self.tokens.len() {
            if let Some(closer) = self.opener() {
                self.push_delimiter(&mut stack, closer)?;
            } else if self.is_closer() {
                if stack.pop() != Some(self.bytes[self.span().start]) {
                    return Err(self.malformed("mismatched opaque body delimiter"));
                }
                if stack.is_empty() {
                    return Ok(start..self.bump().end);
                }
            }
            self.bump();
        }
        Err(self.malformed("unclosed opaque body delimiter"))
    }
    /// Significant endpoints trim trivia, but the single range retains interior
    /// trivia. Angle punctuation is opaque here; no expression/type evaluation.
    fn initializer(&mut self, in_enum: bool) -> Parsed<Range<usize>> {
        let start = self.span().start;
        let mut end = None;
        let mut stack = Vec::new();
        while self.cursor < self.tokens.len() {
            if stack.is_empty() {
                if (in_enum && (self.at(b",") || self.at(b"}"))) || (!in_enum && self.at(b";")) {
                    break;
                }
                if !in_enum && self.at(b",") {
                    return Err(self.unsupported(
                        "multiple constant declarators or ambiguous initializer unsupported",
                    ));
                }
            }
            if let Some(closer) = self.opener() {
                self.push_delimiter(&mut stack, closer)?;
            } else if self.is_closer() && stack.pop() != Some(self.bytes[self.span().start]) {
                return Err(self.malformed("mismatched initializer delimiter"));
            }
            // A top-level semicolon cannot terminate an enum initializer.
            if in_enum && stack.is_empty() && self.at(b";") {
                return Err(self.unsupported("unsupported enum initializer separator"));
            }
            end = Some(self.bump().end);
        }
        if !stack.is_empty() || self.cursor == self.tokens.len() {
            return Err(self.malformed("unterminated initializer"));
        }
        match end {
            Some(end) => Ok(start..end),
            None => Err(self.unsupported("empty initializer")),
        }
    }
}
