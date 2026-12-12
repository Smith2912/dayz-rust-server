//! One fixed two-policy parser. Token allocation is byte-bounded before max_tokens.
use super::conditionals::{Block, Call, Expression, Statement};
use super::{BodyDiagnostic, BodyDiagnosticReason, BodyLimitKind, BodyLimits, BodyStatus};
use crate::declarations::{
    ParseStatus,
    signatures::{DeclarationSurface, Ending, MemberSurface, SignatureReport},
};
use crate::{Kind, Token, tokenize};
use std::ops::Range;
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Mode {
    NamesOnly,
    GuardedConditionals,
}
pub(super) struct Outcome {
    pub status: BodyStatus,
    pub span: Option<Range<usize>>,
    pub body: Option<Block>,
    pub diagnostics: Vec<BodyDiagnostic>,
    pub nodes: usize,
    pub depth: usize,
}
impl Outcome {
    fn reject(&mut self, status: BodyStatus, diagnostic: BodyDiagnostic, limit: usize) {
        self.status = status;
        if limit > 0 {
            self.diagnostics.push(diagnostic);
        }
    }
}
fn selected_body(report: &SignatureReport<'_>, index: usize) -> Option<Range<usize>> {
    let mut seen = 0;
    for declaration in report.declarations() {
        match declaration {
            DeclarationSurface::Function(f) => {
                if let Ending::Definition { body } = &f.ending {
                    if seen == index {
                        return Some(body.clone());
                    }
                    seen += 1;
                }
            }
            DeclarationSurface::Class(c) => {
                for member in &c.members {
                    if let MemberSurface::Callable(f) = member
                        && let Ending::Definition { body } = &f.ending
                    {
                        if seen == index {
                            return Some(body.clone());
                        }
                        seen += 1;
                    }
                }
            }
            _ => {}
        }
    }
    None
}
fn diagnostic(
    span: Range<usize>,
    reason: BodyDiagnosticReason,
    message: &'static str,
) -> BodyDiagnostic {
    BodyDiagnostic {
        span,
        reason,
        message,
    }
}

pub(super) fn parse(
    report: &SignatureReport<'_>,
    definition_index: usize,
    limits: BodyLimits,
    mode: Mode,
) -> Outcome {
    let mut result = Outcome {
        status: BodyStatus::InvalidSelection,
        span: None,
        body: None,
        diagnostics: Vec::new(),
        nodes: 0,
        depth: 0,
    };
    for (value, kind) in [
        (limits.max_diagnostics, BodyLimitKind::Diagnostics),
        (limits.max_bytes, BodyLimitKind::Bytes),
        (limits.max_tokens, BodyLimitKind::Tokens),
        (limits.max_nodes, BodyLimitKind::Nodes),
        (limits.max_depth, BodyLimitKind::Depth),
    ] {
        if value == 0 {
            result.reject(
                BodyStatus::ResourceLimit,
                diagnostic(0..0, BodyDiagnosticReason::Limit(kind), "zero body limit"),
                limits.max_diagnostics,
            );
            return result;
        }
    }
    if report.status() != ParseStatus::ParsedSurface {
        result.reject(
            BodyStatus::InvalidSelection,
            diagnostic(
                0..0,
                BodyDiagnosticReason::SourceNotParsed(report.status()),
                "source declaration report is not parsed",
            ),
            limits.max_diagnostics,
        );
        return result;
    }
    let Some(span) = selected_body(report, definition_index) else {
        result.reject(
            BodyStatus::InvalidSelection,
            diagnostic(
                0..0,
                BodyDiagnosticReason::SelectionOutOfRange,
                "definition index is out of range",
            ),
            limits.max_diagnostics,
        );
        return result;
    };
    let source = report.source().bytes();
    if span.start >= span.end
        || source
            .get(span.clone())
            .is_none_or(|s| s.first() != Some(&b'{') || s.last() != Some(&b'}'))
    {
        result.reject(
            BodyStatus::InvalidSelection,
            diagnostic(
                0..0,
                BodyDiagnosticReason::InvalidBodyRange,
                "invalid original definition range",
            ),
            limits.max_diagnostics,
        );
        return result;
    }
    result.span = Some(span.clone());
    if source.len() > limits.max_bytes {
        result.reject(
            BodyStatus::ResourceLimit,
            diagnostic(
                span,
                BodyDiagnosticReason::Limit(BodyLimitKind::Bytes),
                "whole member byte limit",
            ),
            limits.max_diagnostics,
        );
        return result;
    }
    let tokens = match tokenize(source) {
        Ok(tokens) => tokens,
        Err(error) => {
            let end = error.offset.saturating_add(1).min(source.len());
            result.reject(
                BodyStatus::MalformedBody,
                diagnostic(
                    error.offset..end,
                    BodyDiagnosticReason::Lexical(error.kind),
                    "whole member lexical error",
                ),
                limits.max_diagnostics,
            );
            return result;
        }
    };
    if tokens.len() > limits.max_tokens {
        result.reject(
            BodyStatus::ResourceLimit,
            diagnostic(
                tokens[limits.max_tokens].span.clone(),
                BodyDiagnosticReason::Limit(BodyLimitKind::Tokens),
                "whole member token limit including trivia",
            ),
            limits.max_diagnostics,
        );
        return result;
    }
    let first = tokens.partition_point(|t| t.span.end <= span.start);
    let end = tokens.partition_point(|t| t.span.start < span.end);
    let selected = &tokens[first..end];
    if selected.first().is_none_or(|t| t.span.start != span.start)
        || selected.last().is_none_or(|t| t.span.end != span.end)
    {
        result.reject(
            BodyStatus::InvalidSelection,
            diagnostic(
                span,
                BodyDiagnosticReason::InvalidBodyRange,
                "body range crosses a token boundary",
            ),
            limits.max_diagnostics,
        );
        return result;
    }
    let mut parser = Parser {
        source,
        tokens: selected,
        cursor: 0,
        span,
        limits,
        mode,
        nodes: 0,
        depth: 0,
    };
    match parser.block(1) {
        Ok(body) => {
            parser.skip();
            if parser.cursor != parser.tokens.len() {
                let error = parser.malformed("trailing body tokens");
                result.reject(error.0, error.1, limits.max_diagnostics);
                return result;
            }
            result.status = BodyStatus::ParsedBody;
            result.nodes = parser.nodes;
            result.depth = parser.depth;
            result.body = Some(body);
        }
        Err(error) => {
            result.reject(error.0, error.1, limits.max_diagnostics);
        }
    }
    result
}

type Failure = (BodyStatus, BodyDiagnostic);
type Parsed<T> = Result<T, Failure>;
struct ParsedExpression {
    value: Expression,
    height: usize,
}
struct Parser<'a> {
    source: &'a [u8],
    tokens: &'a [Token],
    cursor: usize,
    span: Range<usize>,
    limits: BodyLimits,
    mode: Mode,
    nodes: usize,
    depth: usize,
}
fn trivia(kind: Kind) -> bool {
    matches!(
        kind,
        Kind::Bom | Kind::Space | Kind::Newline | Kind::LineComment | Kind::BlockComment
    )
}
fn excluded(word: &[u8]) -> bool {
    matches!(
        word,
        b"if"
            | b"else"
            | b"for"
            | b"foreach"
            | b"while"
            | b"do"
            | b"switch"
            | b"case"
            | b"default"
            | b"break"
            | b"continue"
            | b"return"
            | b"new"
            | b"delete"
            | b"class"
            | b"enum"
            | b"typedef"
            | b"proto"
            | b"native"
            | b"override"
            | b"static"
            | b"private"
            | b"protected"
            | b"ref"
            | b"out"
            | b"inout"
            | b"owned"
            | b"external"
            | b"autoptr"
            | b"const"
            | b"try"
            | b"catch"
            | b"finally"
            | b"throw"
            | b"goto"
            | b"this"
            | b"super"
            | b"true"
            | b"false"
            | b"null"
            | b"void"
            | b"bool"
            | b"int"
            | b"float"
            | b"string"
            | b"vector"
            | b"typename"
            | b"auto"
    )
}
fn simple_type(word: &[u8]) -> bool {
    !excluded(word)
        || matches!(
            word,
            b"bool" | b"int" | b"float" | b"string" | b"vector" | b"typename"
        )
}
impl Parser<'_> {
    fn skip(&mut self) {
        while self.cursor < self.tokens.len() && trivia(self.tokens[self.cursor].kind) {
            self.cursor += 1;
        }
    }
    fn peek(&self, ordinal: usize) -> Option<&Token> {
        self.tokens[self.cursor..]
            .iter()
            .filter(|t| !trivia(t.kind))
            .nth(ordinal)
    }
    fn text(&self, ordinal: usize) -> Option<&[u8]> {
        self.peek(ordinal).map(|t| &self.source[t.span.clone()])
    }
    fn at(&self, text: &[u8]) -> bool {
        self.text(0) == Some(text)
    }
    fn here(&self) -> Range<usize> {
        self.peek(0)
            .map_or(self.span.end..self.span.end, |t| t.span.clone())
    }
    fn unsupported(&self, message: &'static str) -> Failure {
        (
            BodyStatus::UnsupportedBodySyntax,
            diagnostic(self.here(), BodyDiagnosticReason::Unsupported, message),
        )
    }
    fn malformed(&self, message: &'static str) -> Failure {
        (
            BodyStatus::MalformedBody,
            diagnostic(self.here(), BodyDiagnosticReason::Malformed, message),
        )
    }
    fn known_excluded(&self) -> bool {
        self.peek(0).is_some_and(|t| match t.kind {
            Kind::Identifier => {
                excluded(&self.source[t.span.clone()])
                    && !(self.mode == Mode::GuardedConditionals
                        && matches!(&self.source[t.span.clone()], b"true" | b"false"))
            }
            Kind::Number => {
                self.mode == Mode::NamesOnly
                    || !self.source[t.span.clone()].iter().all(u8::is_ascii_digit)
            }
            Kind::DoubleQuoted | Kind::SingleQuoted | Kind::Directive => true,
            Kind::Symbol => !matches!(&self.source[t.span.clone()], b";" | b"," | b")" | b"}"),
            _ => false,
        })
    }
    fn name(&self, ordinal: usize) -> bool {
        self.peek(ordinal)
            .is_some_and(|t| t.kind == Kind::Identifier && !excluded(&self.source[t.span.clone()]))
    }
    fn bump(&mut self) -> Range<usize> {
        self.skip();
        let span = self.tokens[self.cursor].span.clone();
        self.cursor += 1;
        span
    }
    fn expect(&mut self, text: &[u8], message: &'static str) -> Parsed<Range<usize>> {
        if self.at(text) {
            Ok(self.bump())
        } else if self.known_excluded() {
            Err(self.unsupported("excluded body syntax"))
        } else {
            Err(self.malformed(message))
        }
    }
    fn node(&mut self, depth: usize) -> Parsed<()> {
        if depth > self.limits.max_depth.min(128) {
            return Err((
                BodyStatus::ResourceLimit,
                diagnostic(
                    self.here(),
                    BodyDiagnosticReason::Limit(BodyLimitKind::Depth),
                    "body depth limit (hard ceiling128)",
                ),
            ));
        }
        let next = self.nodes.checked_add(1).ok_or_else(|| {
            (
                BodyStatus::ResourceLimit,
                diagnostic(
                    self.here(),
                    BodyDiagnosticReason::Limit(BodyLimitKind::Nodes),
                    "body node count overflow",
                ),
            )
        })?;
        if next > self.limits.max_nodes {
            return Err((
                BodyStatus::ResourceLimit,
                diagnostic(
                    self.here(),
                    BodyDiagnosticReason::Limit(BodyLimitKind::Nodes),
                    "body node limit",
                ),
            ));
        }
        self.nodes = next;
        self.depth = self.depth.max(depth);
        Ok(())
    }

    fn depth_error(&self) -> Failure {
        (
            BodyStatus::ResourceLimit,
            diagnostic(
                self.here(),
                BodyDiagnosticReason::Limit(BodyLimitKind::Depth),
                "body depth limit (hard ceiling128)",
            ),
        )
    }
    fn child_depth(&self, depth: usize) -> Parsed<usize> {
        let next = depth.checked_add(1).ok_or_else(|| self.depth_error())?;
        if next > self.limits.max_depth.min(128) {
            return Err(self.depth_error());
        }
        Ok(next)
    }
    fn subtree_depth(&mut self, depth: usize, height: usize) -> Parsed<()> {
        let maximum = depth
            .checked_add(height.checked_sub(1).ok_or_else(|| self.depth_error())?)
            .ok_or_else(|| self.depth_error())?;
        if maximum > self.limits.max_depth.min(128) {
            return Err(self.depth_error());
        }
        self.depth = self.depth.max(maximum);
        Ok(())
    }
    fn mandatory(&mut self, text: &[u8], message: &'static str) -> Parsed<Range<usize>> {
        if self.at(text) {
            Ok(self.bump())
        } else {
            Err(self.malformed(message))
        }
    }
    fn operator_excluded(&self) -> bool {
        matches!(
            self.text(0),
            Some(
                b"+" | b"-"
                    | b"*"
                    | b"/"
                    | b"%"
                    | b">"
                    | b"<"
                    | b"="
                    | b"!"
                    | b"&"
                    | b"|"
                    | b"^"
                    | b"?"
                    | b":"
                    | b"."
                    | b"["
                    | b"]"
            )
        )
    }
    fn block(&mut self, depth: usize) -> Parsed<Block> {
        self.node(depth)?;
        let open = self.mandatory(b"{", "missing mandatory opening block brace")?;
        let mut statements = Vec::new();
        while !self.at(b"}") {
            if self.peek(0).is_none() {
                return Err(self.malformed("missing closing body brace"));
            }
            let statement_depth = self.child_depth(depth)?;
            statements.push(self.statement(statement_depth)?);
        }
        let close = self.bump();
        Ok(Block {
            span: open.start..close.end,
            statements,
        })
    }
    fn statement(&mut self, depth: usize) -> Parsed<Statement> {
        self.node(depth)?;
        if self.mode == Mode::GuardedConditionals && self.at(b"if") {
            let keyword = self.bump();
            let open = self.mandatory(b"(", "missing mandatory if opening parenthesis")?;
            let child = self.child_depth(depth)?;
            let condition = self.expression(child)?.value;
            let close = self.mandatory(b")", "missing mandatory if closing parenthesis")?;
            // Required brace errors intentionally outrank generic keyword exclusion.
            if !self.at(b"{") {
                return Err(self.malformed("missing mandatory if block brace"));
            }
            let then_block = self.block(child)?;
            return Ok(Statement::If {
                span: keyword.start..then_block.span.end,
                keyword,
                open,
                condition,
                close,
                then_block,
            });
        }
        if self.at(b"return") {
            let keyword = self.bump();
            let child = self.child_depth(depth)?;
            let value = self.expression(child)?.value;
            let semicolon = self.expect(b";", "missing return semicolon")?;
            return Ok(Statement::Return {
                span: keyword.start..semicolon.end,
                keyword,
                value,
                semicolon,
            });
        }
        let local = self.peek(0).is_some_and(|t| {
            t.kind == Kind::Identifier && simple_type(&self.source[t.span.clone()])
        }) && self.name(1);
        if local {
            let type_name = self.bump();
            let name = self.bump();
            if self.at(b";") {
                return Err(self.unsupported("uninitialized local is outside BodySurfaceV1"));
            }
            let equals = self.expect(b"=", "missing local initializer equals")?;
            let child = self.child_depth(depth)?;
            let value = self.expression(child)?.value;
            let semicolon = self.expect(b";", "missing local semicolon")?;
            return Ok(Statement::Local {
                span: type_name.start..semicolon.end,
                type_name,
                name,
                equals,
                value,
                semicolon,
            });
        }
        if !self.name(0) {
            return Err(self.unsupported("unsupported body statement"));
        }
        if self.text(1) == Some(b"=") {
            let target = self.bump();
            let equals = self.bump();
            let child = self.child_depth(depth)?;
            let value = self.expression(child)?.value;
            let semicolon = self.expect(b";", "missing assignment semicolon")?;
            return Ok(Statement::Assign {
                span: target.start..semicolon.end,
                target,
                equals,
                value,
                semicolon,
            });
        }
        if self.text(1) != Some(b"(") {
            return Err(self.unsupported("only direct-name call statements are supported"));
        }
        let child = self.child_depth(depth)?;
        let value = self.expression(child)?.value;
        let Expression::Call(call) = value else {
            return Err(self.unsupported("only direct-name call statements are supported"));
        };
        let semicolon = self.expect(b";", "missing call semicolon")?;
        Ok(Statement::ExprStmt {
            span: call.span.start..semicolon.end,
            call,
            semicolon,
        })
    }
    fn expression(&mut self, depth: usize) -> Parsed<ParsedExpression> {
        let mut left = self.primary(depth)?;
        if self.mode == Mode::NamesOnly {
            return Ok(left);
        }
        if self.at(b">") && self.text(1) == Some(b"=") {
            let first = self.here();
            let second = self
                .peek(1)
                .map(|t| t.span.clone())
                .ok_or_else(|| self.malformed("missing comparison operator"))?;
            if first.end != second.start {
                return Err(self.unsupported("comparison operator bytes must be adjacent"));
            }
            self.bump();
            self.bump();
            self.node(depth)?;
            // Cached heights account for EVERY left descendant when wrapping it.
            // No recursive rescan/relabel or artificial extra NamesOnly level.
            let lifted = left
                .height
                .checked_add(1)
                .ok_or_else(|| self.depth_error())?;
            self.subtree_depth(depth, lifted)?;
            let child = self.child_depth(depth)?;
            let right = self.primary(child)?;
            let height = left
                .height
                .max(right.height)
                .checked_add(1)
                .ok_or_else(|| self.depth_error())?;
            self.subtree_depth(depth, height)?;
            let start = expression_span(&left.value).start;
            let end = expression_span(&right.value).end;
            left = ParsedExpression {
                value: Expression::CompareGe {
                    span: start..end,
                    left: Box::new(left.value),
                    operator: first.start..second.end,
                    right: Box::new(right.value),
                },
                height,
            };
            if self.at(b">") && self.text(1) == Some(b"=") {
                return Err(self.unsupported("chained comparisons are outside GuardedBodyV1"));
            }
        }
        if self.operator_excluded() {
            return Err(self.unsupported("excluded body syntax"));
        }
        Ok(left)
    }
    fn primary(&mut self, depth: usize) -> Parsed<ParsedExpression> {
        self.node(depth)?;
        if self.mode == Mode::GuardedConditionals {
            if self.at(b"true") || self.at(b"false") {
                return Ok(ParsedExpression {
                    value: Expression::Boolean { span: self.bump() },
                    height: 1,
                });
            }
            if self.peek(0).is_some_and(|t| {
                t.kind == Kind::Number && self.source[t.span.clone()].iter().all(u8::is_ascii_digit)
            }) {
                return Ok(ParsedExpression {
                    value: Expression::Decimal { span: self.bump() },
                    height: 1,
                });
            }
        }
        if !self.name(0) {
            return Err(if self.known_excluded() {
                self.unsupported("unsupported body expression")
            } else {
                self.malformed("missing body operand or argument")
            });
        }
        let callee = self.bump();
        if !self.at(b"(") {
            return Ok(ParsedExpression {
                value: Expression::Name { span: callee },
                height: 1,
            });
        }
        let open = self.bump();
        let mut args = Vec::new();
        let mut commas = Vec::new();
        let mut height = 1;
        if !self.at(b")") {
            loop {
                let child = self.child_depth(depth)?;
                let arg = self.expression(child)?;
                height = height.max(
                    arg.height
                        .checked_add(1)
                        .ok_or_else(|| self.depth_error())?,
                );
                args.push(arg.value);
                if self.at(b")") {
                    break;
                }
                commas.push(self.expect(b",", "missing argument comma or close")?);
            }
        }
        let close = self.expect(b")", "missing call close")?;
        Ok(ParsedExpression {
            value: Expression::Call(Call {
                span: callee.start..close.end,
                callee,
                open,
                args,
                commas,
                close,
            }),
            height,
        })
    }
}
fn expression_span(e: &Expression) -> &Range<usize> {
    match e {
        Expression::Name { span }
        | Expression::Boolean { span }
        | Expression::Decimal { span }
        | Expression::CompareGe { span, .. } => span,
        Expression::Call(c) => &c.span,
    }
}
