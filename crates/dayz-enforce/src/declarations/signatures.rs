//! Explicit opt-in signature/alias syntax, not native bindings or type checking.
//! Prefixes, ref/out/owned words, defaults and tilde names preserve spelling only.
//! Sources retain Package borrowing; package SHA remains caller-asserted provenance.
use super::{
    Base, BaseSpelling, Constant, Diagnostic, DiagnosticReason, Enum, Field, Kind, LimitKind,
    Limits, MemberSource, ParseStatus, Parsed, Parser, status,
};
use crate::tokenize;
use std::ops::Range;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SignatureProfile {
    SignatureSurfaceV1,
}

#[derive(Debug)]
pub struct SignatureReport<'a> {
    source: MemberSource<'a>,
    status: ParseStatus,
    declarations: Vec<DeclarationSurface>,
    diagnostics: Vec<Diagnostic>,
}

impl<'a> SignatureReport<'a> {
    pub fn source(&self) -> &MemberSource<'a> {
        &self.source
    }
    pub fn status(&self) -> ParseStatus {
        self.status
    }
    pub fn declarations(&self) -> &[DeclarationSurface] {
        &self.declarations
    }
    pub fn diagnostics(&self) -> &[Diagnostic] {
        &self.diagnostics
    }
    pub fn is_success(&self) -> bool {
        self.status == ParseStatus::ParsedSurface
    }
    pub fn profile(&self) -> SignatureProfile {
        SignatureProfile::SignatureSurfaceV1
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DeclarationSurface {
    Class(ClassSurface),
    Enum(Enum),
    Constant(Constant),
    Function(CallableSurface),
    TypeAlias(TypeAlias),
}

impl DeclarationSurface {
    pub fn full(&self) -> &Range<usize> {
        match self {
            Self::Class(c) => &c.full,
            Self::Enum(e) => &e.full,
            Self::Constant(c) => &c.full,
            Self::Function(f) => &f.full,
            Self::TypeAlias(a) => &a.full,
        }
    }
    pub fn name(&self) -> &Range<usize> {
        match self {
            Self::Class(c) => &c.name,
            Self::Enum(e) => &e.name,
            Self::Constant(c) => &c.name,
            Self::Function(f) => &f.name,
            Self::TypeAlias(a) => &a.name,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClassSurface {
    pub name: Range<usize>,
    pub generic_parameters: Vec<Range<usize>>,
    pub base: Option<Base>,
    pub body: Range<usize>,
    pub members: Vec<MemberSurface>,
    pub full: Range<usize>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MemberSurface {
    Field(Field),
    Callable(CallableSurface),
}

impl MemberSurface {
    pub fn full(&self) -> &Range<usize> {
        match self {
            Self::Field(f) => &f.full,
            Self::Callable(c) => &c.full,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TypeSyntax {
    pub full: Range<usize>,
    pub name: Range<usize>,
    pub arguments: Vec<TypeArgument>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TypeArgument {
    pub full: Range<usize>,
    pub ref_word: Option<Range<usize>>,
    pub name: Range<usize>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TypeAlias {
    pub target: TypeSyntax,
    pub empty_array_suffix: Option<Range<usize>>,
    pub name: Range<usize>,
    pub full: Range<usize>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParameterSurface {
    pub full: Range<usize>,
    pub prefix_word: Option<Range<usize>>,
    pub type_syntax: TypeSyntax,
    pub name: Range<usize>,
    pub empty_array_suffix: Option<Range<usize>>,
    pub default_atom: Option<Range<usize>>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Ending {
    Prototype { semicolon: Range<usize> },
    Definition { body: Range<usize> },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CallableSurface {
    pub prefix_words: Vec<Range<usize>>,
    pub result: TypeSyntax,
    pub tilde: Option<Range<usize>>,
    pub name: Range<usize>,
    pub parameters: Vec<ParameterSurface>,
    pub ending: Ending,
    pub full: Range<usize>,
}

fn failure(
    source: MemberSource<'_>,
    limits: Limits,
    diagnostic: Diagnostic,
) -> SignatureReport<'_> {
    SignatureReport {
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

/// Preserves strict admission ordering without routing strict C2 into this profile.
/// Lexing allocates before the trivia-inclusive token rejection; byte intake is
/// bounded. Any failure has no declaration tree, including failures after a prefix.
pub fn parse_signature_declarations(
    source: MemberSource<'_>,
    limits: Limits,
) -> SignatureReport<'_> {
    for (kind, limit) in [
        (LimitKind::Bytes, limits.max_bytes),
        (LimitKind::Tokens, limits.max_tokens),
        (LimitKind::Nodes, limits.max_nodes),
        (LimitKind::Depth, limits.max_depth),
        (LimitKind::Diagnostics, limits.max_diagnostics),
    ] {
        if limit == 0 {
            return failure(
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
        return failure(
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
            return failure(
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
        return failure(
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
        return failure(
            source,
            limits,
            Diagnostic {
                span,
                reason: DiagnosticReason::Limit(LimitKind::Tokens),
                message: "token budget including trivia exceeded",
            },
        );
    }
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
    .sig_parse();
    match result {
        Ok(declarations) => SignatureReport {
            source,
            status: ParseStatus::ParsedSurface,
            declarations,
            diagnostics: Vec::new(),
        },
        Err(diagnostic) => failure(source, limits, diagnostic),
    }
}

// Complete frozen prefix whitelist, not normalized semantic modifier flags.
const PREFIXES: &[&[&[u8]]] = &[
    &[],
    &[b"static"],
    &[b"private"],
    &[b"override"],
    &[b"proto", b"native", b"external"],
    &[b"proto", b"native", b"owned", b"external"],
    &[b"proto", b"external", b"static"],
    &[b"proto", b"external"],
    &[b"proto", b"static"],
    &[b"private", b"proto", b"static"],
    &[b"proto", b"volatile"],
    &[b"proto", b"native"],
    &[b"static", b"proto", b"native"],
    &[b"static", b"proto"],
    &[b"proto"],
    &[b"proto", b"owned"],
];

impl Parser<'_> {
    fn sig_parse(mut self) -> Parsed<Vec<DeclarationSurface>> {
        let mut declarations = Vec::new();
        while self.cursor < self.tokens.len() {
            self.node()?;
            let declaration = if self.at(b"class") {
                DeclarationSurface::Class(self.sig_class()?)
            } else if self.at(b"enum") {
                DeclarationSurface::Enum(self.enumeration()?)
            } else if self.at(b"const") {
                DeclarationSurface::Constant(self.constant()?)
            } else if self.at(b"typedef") {
                DeclarationSurface::TypeAlias(self.sig_alias()?)
            } else if self.is_closer() {
                return Err(self.malformed("unmatched closing delimiter"));
            } else {
                DeclarationSurface::Function(self.sig_callable(false)?)
            };
            declarations.push(declaration);
        }
        Ok(declarations)
    }

    fn sig_class(&mut self) -> Parsed<ClassSurface> {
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
            // Only the unchanged two-identifier/semicolon field form. Look ahead
            // before charging TypeSyntax: reused C2 fields have no new type node.
            let simple_field = self
                .tokens
                .get(self.cursor)
                .is_some_and(|t| t.kind == Kind::Identifier)
                && self
                    .tokens
                    .get(self.cursor + 1)
                    .is_some_and(|t| t.kind == Kind::Identifier)
                && self
                    .tokens
                    .get(self.cursor + 2)
                    .is_some_and(|t| &self.bytes[t.span.clone()] == b";");
            let member = if simple_field {
                let start = self.span().start;
                let type_name = self.identifier()?;
                let name = self.identifier()?;
                let end = self.expect(b";")?.end;
                MemberSurface::Field(Field {
                    type_name,
                    name,
                    full: start..end,
                })
            } else {
                MemberSurface::Callable(self.sig_callable(true)?)
            };
            members.push(member);
        }
        let body_end = self.expect(b"}")?.end;
        self.depth -= 1;
        let end = self.optional_semicolon(body_end);
        Ok(ClassSurface {
            name,
            generic_parameters,
            base,
            body: body_start..body_end,
            members,
            full: start..end,
        })
    }

    fn sig_type(&mut self) -> Parsed<TypeSyntax> {
        self.node()?;
        let name = self.sig_identifier()?;
        let start = name.start;
        let mut end = name.end;
        let mut arguments = Vec::new();
        if self.at(b"<") {
            self.enter()?;
            self.bump();
            loop {
                if arguments.len() == 2 {
                    return Err(self.unsupported("at most two shallow type arguments"));
                }
                self.node()?;
                let start = self.span().start;
                let ref_word = if self.at(b"ref") {
                    self.node()?;
                    Some(self.bump())
                } else {
                    None
                };
                let name = self.sig_identifier()?;
                let full = start..name.end;
                arguments.push(TypeArgument {
                    full,
                    ref_word,
                    name,
                });
                if self.at(b">") {
                    end = self.bump().end;
                    break;
                }
                self.expect(b",")?;
            }
            self.depth -= 1;
        }
        Ok(TypeSyntax {
            full: start..end,
            name,
            arguments,
        })
    }

    fn sig_identifier(&mut self) -> Parsed<Range<usize>> {
        // notnull is additionally reserved by this opt-in parameter grammar.
        if self.at(b"notnull") {
            return Err(self.unsupported("notnull is a parameter-prefix word only"));
        }
        self.identifier()
    }

    fn sig_empty_array(&mut self) -> Parsed<Range<usize>> {
        self.node()?;
        self.enter()?;
        let start = self.expect(b"[")?.start;
        let end = self.expect(b"]")?.end;
        self.depth -= 1;
        Ok(start..end)
    }

    fn sig_alias(&mut self) -> Parsed<TypeAlias> {
        let start = self.expect(b"typedef")?.start;
        let target = self.sig_type()?;
        let empty_array_suffix = if self.at(b"[") {
            if !target.arguments.is_empty() {
                return Err(self.unsupported("generic alias target plus array suffix unsupported"));
            }
            Some(self.sig_empty_array()?)
        } else {
            None
        };
        let name = self.sig_identifier()?;
        let end = self.expect(b";")?.end;
        Ok(TypeAlias {
            target,
            empty_array_suffix,
            name,
            full: start..end,
        })
    }

    fn sig_prefix(&mut self) -> Parsed<Vec<Range<usize>>> {
        let mut words = Vec::new();
        while [
            b"proto".as_slice(),
            b"native",
            b"owned",
            b"external",
            b"static",
            b"private",
            b"volatile",
            b"override",
        ]
        .iter()
        .any(|word| self.at(word))
        {
            if words.len() == 4 {
                return Err(self.unsupported("unlisted qualifier sequence"));
            }
            self.node()?;
            words.push(self.bump());
        }
        if !PREFIXES.iter().any(|allowed| {
            words
                .iter()
                .map(|s| &self.bytes[s.clone()])
                .eq(allowed.iter().copied())
        }) {
            return Err(self.unsupported("unlisted qualifier sequence"));
        }
        Ok(words)
    }

    fn sig_parameter(&mut self) -> Parsed<ParameterSurface> {
        let start = self.span().start;
        let prefix_word = if self.at(b"out") || self.at(b"inout") || self.at(b"notnull") {
            self.node()?;
            Some(self.bump())
        } else {
            None
        };
        let type_syntax = self.sig_type()?;
        if self.at(b")") || self.at(b",") {
            return Err(self.unsupported("parameters require an explicit name"));
        }
        let name = self.sig_identifier()?;
        let empty_array_suffix = if self.at(b"[") {
            Some(self.sig_empty_array()?)
        } else {
            None
        };
        let mut end = empty_array_suffix.as_ref().map_or(name.end, |s| s.end);
        let default_atom = if self.at(b"=") {
            self.bump();
            if !(self.at(b"false") || self.at(b"\"\"")) {
                return Err(
                    self.unsupported("only raw false and empty quoted defaults are supported")
                );
            }
            self.node()?;
            let atom = self.bump();
            end = atom.end;
            Some(atom)
        } else {
            None
        };
        Ok(ParameterSurface {
            full: start..end,
            prefix_word,
            type_syntax,
            name,
            empty_array_suffix,
            default_atom,
        })
    }

    fn sig_callable(&mut self, in_class: bool) -> Parsed<CallableSurface> {
        let start = self.span().start;
        let prefix_words = self.sig_prefix()?;
        if !in_class
            && prefix_words
                .iter()
                .any(|s| &self.bytes[s.clone()] == b"override")
        {
            return Err(self.unsupported("override is class-method syntax only"));
        }
        let result = self.sig_type()?;
        let tilde = if self.at(b"~") {
            if !in_class {
                return Err(self.unsupported("tilde names are class-member syntax only"));
            }
            Some(self.bump())
        } else {
            None
        };
        let name = self.sig_identifier()?;
        self.enter()?;
        self.expect(b"(")?;
        let mut parameters = Vec::new();
        if !self.at(b")") {
            loop {
                self.node()?;
                parameters.push(self.sig_parameter()?);
                if self.at(b")") {
                    break;
                }
                self.expect(b",")?;
                if self.at(b")") {
                    return Err(self.unsupported("trailing parameter commas unsupported"));
                }
            }
        }
        self.expect(b")")?;
        self.depth -= 1;
        let has_proto = prefix_words
            .iter()
            .any(|s| &self.bytes[s.clone()] == b"proto");
        let private_tilde_exception = in_class
            && tilde.is_some()
            && &self.bytes[result.name.clone()] == b"void"
            && result.arguments.is_empty()
            && prefix_words.len() == 1
            && &self.bytes[prefix_words[0].clone()] == b"private";
        let ending = if self.at(b";") {
            if !has_proto && !private_tilde_exception {
                return Err(self.unsupported("ordinary non-proto prototypes unsupported"));
            }
            self.node()?;
            Ending::Prototype {
                semicolon: self.bump(),
            }
        } else if self.at(b"{") {
            if has_proto {
                return Err(self.unsupported("proto declarations cannot have bodies"));
            }
            self.node()?;
            Ending::Definition { body: self.body()? }
        } else {
            return Err(if self.is_closer() || self.cursor == self.tokens.len() {
                self.malformed("missing callable ending")
            } else {
                self.unsupported("expected prototype semicolon or braced definition")
            });
        };
        let end = match &ending {
            Ending::Prototype { semicolon } => semicolon.end,
            Ending::Definition { body } => body.end,
        };
        Ok(CallableSurface {
            prefix_words,
            result,
            tilde,
            name,
            parameters,
            ending,
            full: start..end,
        })
    }
}
